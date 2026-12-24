//! Swank, SLIME's protocol, over TCP: `rhom --swank 127.0.0.1:4005`.
//!
//! An editor that drives an SBCL through Swank -- rayed (~/devel/rayed) --
//! drives a Rhom image the same way: its debugger shows a break with its
//! frames, their locals and the restarts, its inspector opens a value, M-.
//! finds a definition. The wire is SLIME's: six hexadecimal digits giving
//! the length in UTF-8 octets, then one s-expression, both ways.
//!
//! ```text
//! (:emacs-rex (rhom:eval "1 + 2" "main" "<repl>") "main" :repl-thread 7)
//! (:return (:ok (:values ("3") :module "main")) 7)
//! ```
//!
//! A request names a thread. `t` asks for a fresh one: a question such as
//! completion answers at once, even while code runs. `:repl-thread`, or the
//! number 1, is the connection's worker, where sends are evaluated, one at
//! a time, with a break handler: an error there stops in a break, sent as
//! `(:debug ...)`, and the worker then serves the debugger's requests --
//! the frames' locals, an evaluation in a frame, a restart -- from inside
//! the failed operation, until one lets it go on or give up.
//!
//! The PACKAGE of a request is a Rhom module. Swank's own calls are
//! answered where Rhom has the same thing (the debugger, the inspector,
//! describe, find-definitions); what an editor builds from Lisp syntax
//! has calls of Rhom's own: `rhom:eval`, `rhom:completions`,
//! `rhom:signature`. A call Rhom does not know is answered `(:abort ...)`.
//!
//! What a Swank client reads: keywords in either case; strings escape only
//! `"` and `\`, so a newline goes as itself; thread ids are integers.

use crate::gc;
use crate::image::Image;
use crate::runtime::{self, LiveFrame, Raised};
use crate::session::{read_datum, Datum};
use crate::value::{Value, ARRAY, MAP, STRUCT, TUPLE};
use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

/// The worker's thread id, as the client sees it.
const WORKER: i64 = 1;
/// The thread id of a send run on the process's main thread: see `lend_main_thread`.
const MAIN_THREAD: i64 = 2;

/// The version of Swank the client is written against (SLIME 2.32).
const SWANK_VERSION: &str = "2.32";

/// Start serving in the background. Returns the address bound, which matters when the port asked for is 0.
pub fn serve(image: Arc<Image>, addr: &str) -> std::io::Result<SocketAddr> {
    let addr = if addr.contains(':') { addr.to_string() } else { format!("127.0.0.1:{addr}") };
    let listener = TcpListener::bind(&addr)?;
    let bound = listener.local_addr()?;
    thread::spawn(move || {
        // A client may connect only to see that the port listens, and close.
        for stream in listener.incoming().flatten() {
            let image = image.clone();
            thread::spawn(move || connection(image, stream));
        }
    });
    Ok(bound)
}

/// A string as a Swank client reads one: only `"` and `\` escaped.
pub fn lq(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn list_of(items: impl IntoIterator<Item = String>) -> String {
    let items: Vec<String> = items.into_iter().collect();
    if items.is_empty() { "nil".into() } else { format!("({})", items.join(" ")) }
}

/// The writing half of a connection, shared by every thread that answers.
struct Out(Mutex<TcpStream>);

impl Out {
    fn send(&self, text: &str) {
        let mut w = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let bytes = text.as_bytes();
        let mut framed = format!("{:06x}", bytes.len().min(0xff_ffff)).into_bytes();
        framed.extend_from_slice(bytes);
        let _ = w.write_all(&framed).and_then(|()| w.flush());
    }

    fn ret(&self, answer: Result<String, String>, id: i64) {
        match answer {
            Ok(v) => self.send(&format!("(:return (:ok {v}) {id})")),
            Err(why) => self.send(&format!("(:return (:abort {}) {id})", lq(&why))),
        }
    }

    fn output(&self, text: &str) {
        if !text.is_empty() {
            self.send(&format!("(:write-string {} nil)", lq(text)));
        }
    }
}

/// A symbol's name without its package, in lower case: `SWANK:AUTODOC` is
/// `autodoc`, `COMMON-LISP:T` is `t`; a keyword keeps its colon.
fn name(d: &Datum) -> Option<String> {
    match d {
        Datum::Symbol(s) if s.starts_with(':') => Some(s.to_ascii_lowercase()),
        Datum::Symbol(s) => Some(s.rsplit(':').next().unwrap_or(s).to_ascii_lowercase()),
        _ => None,
    }
}

fn text_of(d: Option<&Datum>) -> Option<&str> {
    match d {
        Some(Datum::Str(s)) => Some(s),
        _ => None,
    }
}

fn int_of(d: Option<&Datum>) -> Option<i64> {
    match d {
        Some(Datum::Int(n)) => Some(*n),
        _ => None,
    }
}

/// The module a request's PACKAGE names; Lisp's own package names mean `main`.
fn module_of(package: &str) -> String {
    if package.is_empty() || package.eq_ignore_ascii_case("COMMON-LISP-USER") || package.eq_ignore_ascii_case("CL-USER") {
        "main".into()
    } else {
        package.to_string()
    }
}

/// What every thread of a connection shares.
struct Shared {
    image: Arc<Image>,
    out: Arc<Out>,
    inspector: Mutex<Inspector>,
}

enum Job {
    Rex { form: Datum, package: String, id: i64 },
    /// The answer to a question the worker asked: `(:emacs-return 1 TAG V)`.
    Answer { tag: i64, text: Option<String> },
}

fn connection(image: Arc<Image>, mut stream: TcpStream) {
    let _ = stream.set_nodelay(true);
    let Ok(writer) = stream.try_clone() else { return };
    let out = Arc::new(Out(Mutex::new(writer)));
    let shared = Arc::new(Shared { image, out: out.clone(), inspector: Mutex::new(Inspector::default()) });
    let (jobs, queue) = mpsc::channel::<Job>();
    // What the client sends to thread 2: a break's requests, while a send runs on the main thread.
    let (main_jobs, main_queue) = mpsc::channel::<Job>();
    {
        let shared = shared.clone();
        thread::spawn(move || worker(shared, queue, main_queue));
    }
    let mut first = true;
    loop {
        let mut head = [0u8; 6];
        if stream.read_exact(&mut head).is_err() {
            break;
        }
        let Some(len) = std::str::from_utf8(&head).ok().and_then(|h| usize::from_str_radix(h, 16).ok()) else { break };
        let mut body = vec![0u8; len];
        if stream.read_exact(&mut body).is_err() {
            break;
        }
        let text = String::from_utf8_lossy(&body).into_owned();
        // `~/.slime-secret`'s line comes first, unframed as a datum.
        if std::mem::take(&mut first) && !text.trim_start().starts_with('(') {
            continue;
        }
        let Ok((Datum::List(msg), _)) = read_datum(&text) else { continue };
        match msg.first().and_then(name).as_deref() {
            Some(":emacs-rex") if msg.len() == 5 => {
                let form = msg[1].clone();
                let package = text_of(msg.get(2)).unwrap_or("").to_string();
                let Some(id) = int_of(msg.get(4)) else { continue };
                if name(&msg[3]).as_deref() == Some("t") {
                    let shared = shared.clone();
                    thread::spawn(move || {
                        let out = shared.out.clone();
                        runtime::set_output_sink(Some(Box::new(move |t: &str| out.output(t))));
                        let answer = {
                            let _active = gc::active();
                            answer(&shared, &form, &module_of(&package), None)
                        };
                        shared.out.ret(answer, id);
                    });
                } else if int_of(msg.get(3)) == Some(MAIN_THREAD) {
                    let _ = main_jobs.send(Job::Rex { form, package, id });
                } else {
                    let _ = jobs.send(Job::Rex { form, package, id });
                }
            }
            Some(":emacs-interrupt") => runtime::interrupt(),
            Some(":emacs-return" | ":emacs-return-string") if msg.len() == 4 => {
                if let Some(tag) = int_of(msg.get(2)) {
                    let to = if int_of(msg.get(1)) == Some(MAIN_THREAD) { &main_jobs } else { &jobs };
                    let _ = to.send(Job::Answer { tag, text: text_of(msg.get(3)).map(String::from) });
                }
            }
            // `(:emacs-pong ...)`, `(:write-done ...)`: nothing to do.
            _ => {}
        }
    }
}

/// The worker's own state, which its break handler shares.
struct Worker {
    shared: Arc<Shared>,
    /// The thread id the client knows it by: WORKER, or MAIN_THREAD.
    thread: i64,
    queue: mpsc::Receiver<Job>,
    /// The ids of the requests being run on this thread, innermost last.
    running: RefCell<Vec<i64>>,
    next_tag: Cell<i64>,
    /// How many breaks deep it is: a break's own evaluation may break again.
    level: Cell<i64>,
    /// `throw-to-toplevel` was asked at an inner break: every break leaves.
    unwinding: Cell<bool>,
}

/// The process's first thread, once it has nothing else to do: see `lend_main_thread`.
type MainJob = Box<dyn FnOnce() + Send>;
static MAIN: Mutex<Option<mpsc::Sender<MainJob>>> = Mutex::new(None);
static MAIN_BUSY: AtomicBool = AtomicBool::new(false);
/// How long a send waits for the one before it on the main thread: past
/// this, that one is a program that keeps the thread, and sends run beside it.
const MAIN_PATIENCE: std::time::Duration = std::time::Duration::from_secs(2);

/// Give this thread -- the process's first, with its program done or never
/// given -- to the Swank workers: a send runs here when it is free. On macOS
/// a window opens only on this thread, so a program an editor sends that
/// opens one (gpu.open, a canvas) works. While a send keeps it busy -- a
/// window's loop -- the next sends run on their worker, as alongside a
/// program `rhom run` started, so a new definition reaches the loop.
pub fn lend_main_thread() -> ! {
    let (tx, rx) = mpsc::channel::<MainJob>();
    *MAIN.lock().unwrap() = Some(tx);
    // Each job frees the thread itself, before its answer is sent.
    // Between sends a window the program has open stays alive.
    while let Ok(job) = crate::image::wait_for(&rx) {
        job();
    }
    loop {
        thread::park();
    }
}

/// The main thread, taken for one send, when it has been lent and is free.
fn free_main_thread() -> Option<mpsc::Sender<MainJob>> {
    let main = MAIN.lock().unwrap();
    let tx = main.as_ref()?;
    MAIN_BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).ok()?;
    Some(tx.clone())
}

fn worker(shared: Arc<Shared>, queue: mpsc::Receiver<Job>, main_queue: mpsc::Receiver<Job>) {
    let fresh = |thread, queue| Worker { shared: shared.clone(), thread, queue, running: RefCell::new(Vec::new()), next_tag: Cell::new(0), level: Cell::new(0), unwinding: Cell::new(false) };
    let mut w = fresh(WORKER, queue);
    // The worker a send on the main thread runs as: away while one runs there,
    // so the sends after it -- new definitions for a window's loop -- run here.
    let mut on_main = Some(fresh(MAIN_THREAD, main_queue));
    let (home, returned) = mpsc::channel::<Worker>();
    // When the send on the main thread began.
    let mut away_since = std::time::Instant::now();
    while let Ok(job) = w.queue.recv() {
        if let Job::Rex { form, package, id } = job {
            // Sends run in the order they came: this one waits for the one on
            // the main thread -- a definition, say -- unless that one has run
            // for long enough to be a program that keeps it (a window's loop).
            if on_main.is_none() {
                let left = MAIN_PATIENCE.saturating_sub(away_since.elapsed());
                on_main = returned.recv_timeout(left).ok();
            }
            let main = if on_main.is_some() { free_main_thread() } else { None };
            match (main, on_main.take()) {
                (Some(main), Some(m)) => {
                    let home = home.clone();
                    away_since = std::time::Instant::now();
                    let job: MainJob = Box::new(move || {
                        let (m, answer) = run_rex_quietly(m, &form, &package, id);
                        let out = m.shared.out.clone();
                        // The thread is free, and the worker home, before the client
                        // hears the answer: a send it makes then has the main thread.
                        MAIN_BUSY.store(false, Ordering::Release);
                        let _ = home.send(m);
                        out.ret(answer, id);
                    });
                    if main.send(job).is_err() {
                        MAIN_BUSY.store(false, Ordering::Release);
                    }
                }
                (_, m) => {
                    on_main = m;
                    w = run_rex(w, &form, &package, id);
                }
            }
        }
    }
}

/// Run one request on this thread, with the worker's output and break
/// handler, and answer it; the worker is handed back for the next.
fn run_rex(w: Worker, form: &Datum, package: &str, id: i64) -> Worker {
    let (w, answer) = run_rex_quietly(w, form, package, id);
    w.shared.out.ret(answer, id);
    w
}

/// `run_rex`, the answer given back to be sent by the caller.
fn run_rex_quietly(w: Worker, form: &Datum, package: &str, id: i64) -> (Worker, Result<String, String>) {
    let out = w.shared.out.clone();
    runtime::set_output_sink(Some(Box::new(move |t: &str| out.output(t))));
    let w = Rc::new(w);
    w.unwinding.set(false);
    {
        let w = w.clone();
        runtime::set_break_handler(Some(Box::new(move |error, frames| break_loop(&w, error, frames))));
    }
    {
        // `input()` asks in the editor's minibuffer, its prompt and the line
        // given written to the output as a terminal would show them.
        let w = w.clone();
        runtime::set_input_source(Some(Box::new(move |prompt: &str| {
            let line = ask(&w, if prompt.is_empty() { "input: " } else { prompt }, "the code is waiting for a line of input");
            w.shared.out.output(&format!("{prompt}{}\n", line.as_deref().unwrap_or("")));
            line
        })));
    }
    w.running.borrow_mut().push(id);
    let answer = answer(&w.shared, form, &module_of(package), None);
    w.running.borrow_mut().pop();
    runtime::set_break_handler(None);
    runtime::set_input_source(None);
    runtime::set_output_sink(None);
    (Rc::try_unwrap(w).ok().expect("the break handler is gone, and with it its share of the worker"), answer)
}

/// A break the worker is in: the functions still running.
struct Break<'a> {
    frames: &'a [LiveFrame],
}

/// The break: tell the client, then serve its requests here, inside the
/// failed operation, until one of them ends it. Returns the value to go on
/// with, or `None` to give up the evaluation (or call a frame again).
fn break_loop(w: &Rc<Worker>, error: &Raised, frames: &[LiveFrame]) -> Option<Value> {
    let level = w.level.get() + 1;
    w.level.set(level);
    // What the break evaluates may break again, a level deeper. (The runtime
    // puts this break's own handler back when it returns.)
    {
        let inner = w.clone();
        runtime::set_break_handler(Some(Box::new(move |error, frames| break_loop(&inner, error, frames))));
    }
    let answer = serve_break(w, error, frames, level);
    w.level.set(level - 1);
    answer
}

fn serve_break(w: &Worker, error: &Raised, frames: &[LiveFrame], level: i64) -> Option<Value> {
    let out = w.shared.out.clone();
    let image = &w.shared.image;
    let b = Break { frames };
    let restarts = restart_names(error);
    let stepped = error.paused && error.msg == "step";
    let mut message = if stepped { "stopped at a step".to_string() } else { error.msg.clone() };
    if let Some(hint) = &error.hint {
        message.push_str(&format!("\nhint: {hint}"));
    }
    if error.paused {
        message.push_str("\nThe code can go on (c), or go on a step: into the next call or loop turn (s), over a call (x), out of this function (o).");
    }
    let place = frames.first().map_or("?".to_string(), |f| image.place(f.at));
    let what = if stepped { "step" } else if error.paused { "interrupted" } else { "error" };
    let pending: Vec<String> = w.running.borrow().iter().rev().map(i64::to_string).collect();
    out.send(&format!(
        "(:debug {} {level} ({} {} nil) {} {} {})",
        w.thread,
        lq(&message),
        lq(&format!("   [{what} at {place}]")),
        list_of(restarts.iter().map(|(n, d)| format!("({} {})", lq(n), lq(d)))),
        frames_list(image, frames, 0, 20),
        list_of(pending),
    ));
    out.send(&format!("(:debug-activate {} {level} nil)", w.thread));
    let leave = |id: i64, reply: Result<String, String>| {
        out.send(&format!("(:debug-return {} {level} nil)", w.thread));
        out.ret(reply, id);
    };
    let go_on = |id: i64, step: Option<(runtime::Step, usize)>| {
        if let Some((mode, frame)) = step {
            runtime::step(mode, frames.len() - frame.min(frames.len()));
        }
        leave(id, Ok("nil".into()));
        Some(Value::NONE)
    };
    loop {
        if w.unwinding.get() {
            out.send(&format!("(:debug-return {} {level} nil)", w.thread));
            return None;
        }
        // While the programmer thinks, the collector need not wait for this
        // thread, and a window the program has open stays alive.
        let job = crate::image::wait_for(&w.queue);
        let Ok(job) = job else { return None };
        let Job::Rex { form, package, id } = job else { continue };
        let Datum::List(items) = &form else {
            out.ret(Err("a request is a list".into()), id);
            continue;
        };
        let call = items.first().and_then(name).unwrap_or_default();
        let frame = |k: usize| int_of(items.get(k)).and_then(|n| frames.get(n as usize));
        match call.as_str() {
            "invoke-nth-restart-for-emacs" => {
                let chosen = int_of(items.get(2)).and_then(|n| restarts.get(n as usize)).map(|(n, _)| n.as_str());
                match chosen {
                    Some("RETURN") => match ask_value(w, frames) {
                        Some(v) => {
                            leave(id, Ok("nil".into()));
                            return Some(v);
                        }
                        None => out.ret(Err("no value was given".into()), id),
                    },
                    Some("CONTINUE") => return go_on(id, None),
                    Some(_) => {
                        leave(id, Ok("nil".into()));
                        return None;
                    }
                    None => out.ret(Err("there is no such restart".into()), id),
                }
            }
            "throw-to-toplevel" | "sldb-abort" => {
                // Out of every break, not only this one.
                w.unwinding.set(level > 1 && call == "throw-to-toplevel");
                leave(id, Ok("nil".into()));
                return None;
            }
            "sldb-continue" if error.paused => return go_on(id, None),
            "sldb-step" | "sldb-next" | "sldb-out" if error.paused => {
                let mode = match call.as_str() {
                    "sldb-step" => runtime::Step::Into,
                    "sldb-next" => runtime::Step::Over,
                    _ => runtime::Step::Out,
                };
                return go_on(id, Some((mode, int_of(items.get(1)).unwrap_or(0).max(0) as usize)));
            }
            "sldb-continue" | "sldb-step" | "sldb-next" | "sldb-out" => {
                out.output("the code cannot go on from an error, or step from one: give a value to go on with (RETURN), or give up. To step, interrupt a send while it runs (C-c C-b), then step from there\n");
                out.ret(Ok("nil".into()), id);
            }
            "restart-frame" => match frame(1) {
                Some(f) if f.info.again.is_some() => {
                    f.restart();
                    leave(id, Ok(lq(&format!("calling {} again", f.info.name))));
                    return None;
                }
                Some(f) => {
                    out.output(&format!("frame {} cannot be called again; only a function defined with `fn name` can\n", f.info.name));
                    out.ret(Ok("nil".into()), id);
                }
                None => out.ret(Ok("nil".into()), id),
            },
            "sldb-return-from-frame" => {
                let code = text_of(items.get(2)).unwrap_or("");
                match int_of(items.get(1)) {
                    _ if error.fatal => {
                        out.output("the code cannot go on from this error with a value\n");
                        out.ret(Ok("nil".into()), id);
                    }
                    Some(0) => match image.eval_in_frame(code, &frames[0]) {
                        Ok(v) => {
                            leave(id, Ok(lq(&v.repr())));
                            return Some(v);
                        }
                        Err(d) => {
                            out.output(&format!("{}\n", image.render(&d)));
                            out.ret(Ok("nil".into()), id);
                        }
                    },
                    _ => {
                        out.output("only frame 0, the operation that failed, can be given a value to go on with; a frame above it can be called again\n");
                        out.ret(Ok("nil".into()), id);
                    }
                }
            }
            _ => {
                w.running.borrow_mut().push(id);
                let answer = answer(&w.shared, &form, &module_of(&package), Some(&b));
                w.running.borrow_mut().pop();
                out.ret(answer, id);
            }
        }
    }
}

/// The restarts a break offers, as Swank names them: the quit restart starred.
fn restart_names(error: &Raised) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if error.paused {
        out.push(("CONTINUE".to_string(), "Go on running.".to_string()));
    } else if !error.fatal {
        out.push(("RETURN".to_string(), "Go on, with a value you give in place of what failed.".to_string()));
    }
    out.push(("*ABORT".to_string(), "Give up the evaluation.".to_string()));
    out
}

/// Ask the client for a value, as `(:read-from-minibuffer ...)`, and
/// evaluate it in the failed operation's frame. `None` when none is given,
/// or it does not evaluate (the client is told why).
fn ask_value(w: &Worker, frames: &[LiveFrame]) -> Option<Value> {
    let code = ask(w, "A value to go on with: ", "the break is waiting for a value")?;
    match w.shared.image.eval_in_frame(&code, frames.first()?) {
        Ok(v) => Some(v),
        Err(d) => {
            w.shared.out.output(&format!("{}\n", w.shared.image.render(&d)));
            None
        }
    }
}

/// Ask the client a question in its minibuffer, `(:read-from-minibuffer
/// ...)`, and wait for the answer: `None` when it is cancelled. A request
/// that comes meanwhile is refused with `busy`.
fn ask(w: &Worker, prompt: &str, busy: &str) -> Option<String> {
    let out = &w.shared.out;
    let tag = w.next_tag.get() + 1;
    w.next_tag.set(tag);
    out.send(&format!("(:read-from-minibuffer {} {tag} {} \"\")", w.thread, lq(prompt)));
    loop {
        let job = crate::image::wait_for(&w.queue).ok()?;
        match job {
            Job::Answer { tag: t, text } if t == tag => return text,
            Job::Answer { .. } => {}
            Job::Rex { id, .. } => out.ret(Err(busy.into()), id),
        }
    }
}

fn frames_list(image: &Image, frames: &[LiveFrame], from: usize, to: usize) -> String {
    list_of(frames.iter().enumerate().skip(from).take(to.saturating_sub(from)).map(|(i, f)| {
        let restartable = if f.info.again.is_some() { " (:restartable t)" } else { "" };
        format!("({i} {}{restartable})", lq(&format!("{}  at {}", f.info.name, image.place(f.at))))
    }))
}

/// Where a packed position is, as a Swank location: the file and the
/// character it is at, the line's text as the snippet that finds it again
/// should the file have changed since.
fn location(image: &Image, at: u64) -> String {
    match image.source_place(at) {
        Some((name, line, col)) => file_location(&name, line, col),
        None => format!("(:error {})", lq("no place is known for that")),
    }
}

fn file_location(name: &str, line: u32, col: u32) -> String {
    let path = std::path::Path::new(name);
    let Ok(text) = std::fs::read_to_string(path) else {
        // Sent from an editor's buffer with no file: the buffer, by its name.
        if !name.starts_with('<') {
            return format!("(:location (:buffer {}) (:line {line} {}) nil)", lq(name), col.saturating_sub(1));
        }
        return format!("(:error {})", lq(&format!("`{name}` is not a file: it was typed, not loaded from one")));
    };
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut offset = 0;
    let mut snippet = "";
    for (i, l) in text.split('\n').enumerate() {
        if i + 1 == line as usize {
            offset += l.chars().count().min(col.saturating_sub(1) as usize);
            snippet = l.trim();
            break;
        }
        offset += l.chars().count() + 1;
    }
    format!("(:location (:file {}) (:position {}) (:snippet {}))", lq(&path.to_string_lossy()), offset + 1, lq(snippet))
}

/// A value shown on one line, cut short when long.
fn short(v: &Value) -> String {
    let text = v.repr().replace('\n', " ");
    if text.chars().count() > 120 { format!("{}…", text.chars().take(120).collect::<String>()) } else { text }
}

/// The inspector: the values opened, in order, and where in them it is.
#[derive(Default)]
struct Inspector {
    history: Vec<Value>,
    at: usize,
    parts: Vec<Value>,
}

impl Inspector {
    /// Open V (pinned by the caller, and from now on this inspector's to unpin).
    fn open(&mut self, v: Value) -> String {
        if !self.history.is_empty() {
            for dropped in self.history.drain(self.at + 1..) {
                gc::unpin(dropped);
            }
        }
        self.history.push(v);
        self.at = self.history.len() - 1;
        self.page()
    }

    fn reset(&mut self) {
        for v in self.history.drain(..) {
            gc::unpin(v);
        }
        self.at = 0;
        self.parts.clear();
    }

    /// The page for the value it is at: `(:title T :id 0 :content (ITEMS LEN 0 LEN))`.
    fn page(&mut self) -> String {
        let Some(&v) = self.history.get(self.at) else { return "nil".into() };
        let content = self.content(v);
        format!("(:title {} :id 0 :content {content})", lq(&format!("{} {}", v.type_name(), short(&v))))
    }

    fn content(&mut self, v: Value) -> String {
        const MOST: usize = 500;
        let mut items = vec![lq(&format!("A {}\n\n", v.type_name()))];
        self.parts.clear();
        let part = |items: &mut Vec<String>, label: String, x: Value, parts: &mut Vec<Value>| {
            items.push(lq(&label));
            items.push(format!("(:value {} {})", lq(&short(&x)), parts.len()));
            items.push(lq("\n"));
            parts.push(x);
        };
        let mut parts = Vec::new();
        match v.tag {
            STRUCT => {
                let names: Vec<String> = v.as_struct().def.fields.iter().map(|(n, _)| n.clone()).collect();
                for (n, x) in names.into_iter().zip(v.fields()) {
                    part(&mut items, format!("{n}: "), x, &mut parts);
                }
            }
            TUPLE => {
                for (i, x) in v.as_tuple().iter().enumerate() {
                    part(&mut items, format!("{i}: "), *x, &mut parts);
                }
            }
            ARRAY => {
                let a = v.as_array();
                for i in 0..(a.len as usize).min(MOST) {
                    part(&mut items, format!("[{i}] "), a.get(i), &mut parts);
                }
                if a.len as usize > MOST {
                    items.push(lq(&format!("… and {} more\n", a.len as usize - MOST)));
                }
            }
            MAP => {
                for (k, x) in v.as_map().entries.iter().take(MOST) {
                    part(&mut items, format!("{}: ", short(k)), *x, &mut parts);
                }
            }
            _ => items.push(lq(&format!("{}\n", v.repr()))),
        }
        // The parts stay reachable while the value they belong to is open.
        self.parts = parts;
        let n = items.len();
        format!("(({}) {n} 0 {n})", items.join(" "))
    }
}

/// Answer one request: the value for `(:ok V)`, or the reason for `(:abort ...)`.
/// In a break, `b` is it, and a frame's locals can be read.
fn answer(shared: &Shared, form: &Datum, module: &str, b: Option<&Break>) -> Result<String, String> {
    let image = &shared.image;
    let Datum::List(items) = form else { return Err("a request is a list".into()) };
    let call = items.first().and_then(name).unwrap_or_default();
    let text = |k: usize| text_of(items.get(k)).unwrap_or("");
    let int = |k: usize| int_of(items.get(k));
    let frame = |k: usize| -> Result<&LiveFrame, String> {
        let b = b.ok_or("there is no break")?;
        int(k).and_then(|n| b.frames.get(n as usize)).ok_or_else(|| "there is no such frame".to_string())
    };
    let inspect = |v: Value| shared.inspector.lock().unwrap_or_else(|e| e.into_inner()).open(v);
    match call.as_str() {
        "connection-info" => Ok(format!(
            "(:pid {} :style :spawn :encoding (:coding-systems (\"utf-8-unix\")) :lisp-implementation (:type \"Rhom\" :name \"rhom\" :version {}) :package (:name \"main\" :prompt \"main\") :version {})",
            std::process::id(),
            lq(env!("CARGO_PKG_VERSION")),
            lq(SWANK_VERSION)
        )),
        "swank-require" => Ok("nil".into()),
        "create-repl" => Ok("(\"main\" \"main\")".into()),

        // (rhom:eval TEXT MODULE NAME): evaluate the forms of TEXT in
        // MODULE (from NAME's file when MODULE is ""), as from a file called
        // NAME. Gives (:values (LAST) :module M), or (:error REPORT :module M)
        // for an error that did not stop in a break; gives up (an abort)
        // when a break was left without a value.
        "eval" => {
            let name = if text(3).is_empty() { "<eval>" } else { text(3) };
            let mut module = match text(2) {
                "" if name.starts_with('<') => module.to_string(),
                "" => image.adopt_file(std::path::Path::new(name)),
                m => m.to_string(),
            };
            let (values, failure) = image.eval_each(text(1), name, &mut module);
            match failure {
                None => Ok(format!("(:values {} :module {})", list_of(values.last().map(|v| lq(v))), lq(&module))),
                Some(d) if d.broke => Err("given up at the break".into()),
                Some(d) if d.interrupted => Err("interrupted".into()),
                Some(d) => Ok(format!("(:error {} :module {})", lq(&image.render(&d)), lq(&module))),
            }
        }
        // (rhom:module-for PATH): the module a file's sends are compiled in.
        "module-for" => Ok(lq(&image.module_for(std::path::Path::new(text(1))))),
        // (rhom:stop-windows): before a program is run again, close the window
        // the last run left open. Its loop is told to end, as the close button
        // would: `gpu.stop()`, and SDL_EVENT_QUIT pushed to SDL's queue, which
        // every SDL loop reads (`sdl.push_quit`). The loop then closes its
        // window on the main thread. Gives "stopped", "none" (nothing was
        // running there), or "running" when the main thread is still busy
        // after a few seconds: a program that does not listen.
        "stop-windows" => {
            if !MAIN_BUSY.load(Ordering::Acquire) {
                return Ok(lq("none"));
            }
            if image.is_defined("gpu", "stop") {
                let _ = image.eval_in("stop()", "<stop>", "gpu");
            }
            if image.is_defined("sdl", "push_quit") {
                let _ = image.eval_in("push_quit()", "<stop>", "sdl");
            }
            let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while MAIN_BUSY.load(Ordering::Acquire) && std::time::Instant::now() < until {
                thread::sleep(std::time::Duration::from_millis(20));
            }
            Ok(lq(if MAIN_BUSY.load(Ordering::Acquire) { "running" } else { "stopped" }))
        }
        // (rhom:fast) says whether the image compiles fast code, as under
        // `-O`, without the locals the debugger shows; (rhom:fast t) and
        // (rhom:fast nil) switch it, compiling again what is defined.
        "fast" => {
            match items.get(1) {
                None => {}
                Some(Datum::List(l)) if l.is_empty() => image.set_fast(false).map_err(|d| image.render(&d))?,
                Some(d) => image.set_fast(name(d).as_deref() != Some("nil")).map_err(|d| image.render(&d))?,
            }
            Ok(if image.fast() { "t" } else { "nil" }.into())
        }
        "completions" => Ok(list_of(image.names(if text(2).is_empty() { module } else { text(2) }, text(1)).iter().map(|n| lq(n)))),
        "signature" => {
            let module = if text(2).is_empty() { module } else { text(2) };
            Ok(image.describe(module, text(1)).and_then(|d| d.signature).map_or("nil".into(), |s| lq(&s)))
        }
        "apropos" => Ok(list_of(image.apropos(module, text(1)).iter().map(|n| lq(n)))),
        "describe-symbol" | "describe-function" => match image.describe(module, text(1)) {
            None => Ok(lq(&format!("`{}` is not defined in the module {module}", text(1)))),
            Some(d) => {
                let mut s = format!("{} is a {}\n", text(1), d.kind);
                if let Some(sig) = d.signature {
                    s.push_str(&format!("\n{sig}\n"));
                }
                if let Some(doc) = d.doc {
                    s.push_str(&format!("\n{doc}\n"));
                }
                s.push_str(&format!("\nIts value: {}\n", d.value));
                Ok(lq(&s))
            }
        },
        "find-definitions-for-emacs" => Ok(list_of(
            image.definition_sites(module, text(1)).into_iter().map(|(m, what, file, line, col)| format!("({} {})", lq(&format!("{what}  ({m})")), file_location(&file, line, col))),
        )),
        // (swank:xref :calls "area"): who calls it, and the other kinds `uses_of` knows.
        "xref" => match items.get(1).and_then(name).as_deref() {
            Some(kind @ (":calls" | ":calls-who" | ":references" | ":sets")) => Ok(list_of(
                image.uses_of(&kind[1..], text(2)).into_iter().map(|(m, what, file, line, col)| format!("({} {})", lq(&format!("{what}  ({m})")), file_location(&file, line, col))),
            )),
            _ => Ok(":not-implemented".into()),
        },

        // The inspector.
        "init-inspector" => {
            shared.inspector.lock().unwrap_or_else(|e| e.into_inner()).reset();
            let v = image.eval_value(text(1), "<inspect>", module).map_err(|d| image.render(&d))?;
            Ok(inspect(v))
        }
        "inspect-nth-part" => {
            let part = shared.inspector.lock().unwrap_or_else(|e| e.into_inner()).parts.get(int(1).unwrap_or(-1) as usize).copied();
            let v = part.ok_or("there is no such part")?;
            gc::pin(v);
            Ok(inspect(v))
        }
        "inspector-pop" | "inspector-next" => {
            let mut i = shared.inspector.lock().unwrap_or_else(|e| e.into_inner());
            let to = if call == "inspector-pop" { i.at.checked_sub(1) } else { Some(i.at + 1).filter(|&n| n < i.history.len()) };
            match to {
                Some(n) => {
                    i.at = n;
                    Ok(i.page())
                }
                None => Ok("nil".into()),
            }
        }
        "inspector-reinspect" => Ok(shared.inspector.lock().unwrap_or_else(|e| e.into_inner()).page()),
        "inspector-range" => {
            let mut i = shared.inspector.lock().unwrap_or_else(|e| e.into_inner());
            match i.history.get(i.at).copied() {
                Some(v) => Ok(i.content(v)),
                None => Ok("nil".into()),
            }
        }
        "inspector-call-nth-action" => Ok("nil".into()),
        "quit-inspector" => {
            shared.inspector.lock().unwrap_or_else(|e| e.into_inner()).reset();
            Ok("nil".into())
        }

        // In a break.
        "backtrace" => {
            let b = b.ok_or("there is no break")?;
            Ok(frames_list(image, b.frames, int(1).unwrap_or(0) as usize, int(2).map_or(usize::MAX, |n| n as usize)))
        }
        "frame-locals-and-catch-tags" => {
            let f = frame(1)?;
            let locals = f.locals();
            let shown = locals.iter().enumerate().map(|(i, l)| format!("(:name {} :id {i} :value {})", lq(&l.name), lq(&short(&l.value()))));
            // Code compiled without its locals: one line in their place says why.
            let why = (!f.info.kept).then(|| match image.sealed(&f.info.module) {
                Some(_) => format!("its module `{}` is sealed: take `seal` out of its file and reload it, then r", f.info.module),
                None => "compiled as fast code: turn Fast code off, then r".to_string(),
            });
            let why = why.map(|w| format!("(:name \"(no variables)\" :id {} :value {})", locals.len(), lq(&w)));
            Ok(format!("({} nil)", list_of(shown.chain(why))))
        }
        "frame-source-location" => Ok(location(image, frame(1)?.at)),
        "frame-package-name" => Ok(lq(&frame(1)?.info.module)),
        "eval-string-in-frame" => {
            let f = frame(2)?;
            let v = image.eval_in_frame(text(1), f).map_err(|d| image.render(&d))?;
            Ok(lq(&v.repr()))
        }
        "inspect-in-frame" => {
            let f = frame(2)?;
            let v = image.eval_in_frame(text(1), f).map_err(|d| image.render(&d))?;
            shared.inspector.lock().unwrap_or_else(|e| e.into_inner()).reset();
            gc::pin(v);
            Ok(inspect(v))
        }
        "inspect-frame-var" => {
            let f = frame(1)?;
            let local = f.locals().into_iter().nth(int(2).unwrap_or(-1) as usize).ok_or("there is no such variable")?;
            let v = local.value();
            shared.inspector.lock().unwrap_or_else(|e| e.into_inner()).reset();
            gc::pin(v);
            Ok(inspect(v))
        }
        "listener-eval" => {
            // In a break, a line is evaluated in the failed operation's frame.
            let out = &shared.out;
            let shown = match b {
                Some(b) => image.eval_in_frame(text(1), &b.frames[0]).map(|v| (v.tag != crate::value::NONE).then(|| v.repr())).map_err(|d| image.render(&d)),
                None => image.eval_in(text(1), "<repl>", module).map_err(|d| image.render(&d)),
            };
            match shown {
                Ok(Some(v)) => out.send(&format!("(:write-string {} :repl-result)", lq(&format!("{v}\n")))),
                Ok(None) => {}
                Err(report) => out.output(&format!("{report}\n")),
            }
            Ok("nil".into())
        }
        other => Err(format!("Rhom's Swank does not answer `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::tests::image;
    use std::time::Duration;

    /// A client of the wire, for the tests.
    struct Client {
        stream: TcpStream,
        next: i64,
        seen: Vec<String>,
    }

    impl Client {
        fn connect(addr: SocketAddr) -> Client {
            let stream = TcpStream::connect(addr).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            Client { stream, next: 0, seen: Vec::new() }
        }
        fn write(&mut self, text: &str) {
            let mut framed = format!("{:06X}", text.len()).into_bytes();
            framed.extend_from_slice(text.as_bytes());
            self.stream.write_all(&framed).unwrap();
        }
        fn message(&mut self) -> String {
            let mut head = [0u8; 6];
            if let Err(e) = self.stream.read_exact(&mut head) {
                panic!("no message came ({e}); before: {:?}", self.seen);
            }
            let len = usize::from_str_radix(std::str::from_utf8(&head).unwrap(), 16).unwrap();
            let mut body = vec![0u8; len];
            self.stream.read_exact(&mut body).unwrap();
            String::from_utf8(body).unwrap()
        }
        fn rex(&mut self, form: &str, thread: &str) -> i64 {
            self.next += 1;
            let id = self.next;
            self.write(&format!("(:EMACS-REX {form} \"main\" {thread} {id})"));
            id
        }
        /// Messages until the answer to ID, which is returned; the rest are kept in `seen`.
        fn until_return(&mut self, id: i64) -> String {
            loop {
                let m = self.message();
                if m.starts_with("(:return") && m.ends_with(&format!(" {id})")) {
                    return m;
                }
                self.seen.push(m);
            }
        }
        fn until(&mut self, prefix: &str) -> String {
            loop {
                let m = self.message();
                if m.starts_with(prefix) {
                    return m;
                }
                self.seen.push(m);
            }
        }
        fn ask(&mut self, form: &str) -> String {
            let id = self.rex(form, "COMMON-LISP:T");
            self.until_return(id)
        }
    }

    #[test]
    fn an_editor_interrupts_steps_breaks_twice_asks_and_cross_references() {
        let (_turn, image) = image();
        let addr = serve(Arc::new(image), "127.0.0.1:0").unwrap();
        let mut c = Client::connect(addr);
        let src = "fn count(n) {\n    var i = 0\n    while i < n { i = i + 1 }\n    i\n}\nfn spin() {\n    var k = 0\n    while true {\n        k = k + 1\n        count(3)\n    }\n}\nvar turns = 0\nfn tally() { turns = turns + 1 }";
        let id = c.rex(&format!("(RHOM::EVAL {} \"main\" \"<s>\")", lq(src)), ":REPL-THREAD");
        assert!(c.until_return(id).contains("(:values (\"tally\")"));

        // An interrupt stops the send in a break it can go on from.
        let run = c.rex("(RHOM::EVAL \"spin()\" \"main\" \"<s>\")", ":REPL-THREAD");
        let interrupt = |c: &mut Client| {
            std::thread::sleep(Duration::from_millis(150));
            c.write("(:EMACS-INTERRUPT :REPL-THREAD)");
            c.until("(:debug ")
        };
        let debug = interrupt(&mut c);
        assert!(debug.starts_with("(:debug 1 1 (\"interrupted\n") && debug.contains("[interrupted at <s>:") && debug.contains("((\"CONTINUE\" \"Go on running.\") (\"*ABORT\""), "{debug}");
        let k = c.rex("(SWANK:INVOKE-NTH-RESTART-FOR-EMACS 1 0)", "1");
        assert_eq!(c.until_return(k), format!("(:return (:ok nil) {k})"));
        // It went on: the next interrupt finds it running.
        interrupt(&mut c);
        // A step stops at the next function entered or loop turn; out of
        // `count` it stops in `spin`, at its loop.
        let k = c.rex("(SWANK:SLDB-STEP 0)", "1");
        c.until_return(k);
        let debug = c.until("(:debug ");
        assert!(debug.contains("(\"stopped at a step\n") && debug.contains("[step at <s>:"), "{debug}");
        let mut debug = debug;
        while !debug.contains("((0 \"spin  at <s>:") {
            let k = c.rex("(SWANK:SLDB-OUT 0)", "1");
            c.until_return(k);
            debug = c.until("(:debug ");
        }
        // An error in what the break evaluates breaks again, a level deeper;
        // giving that up goes back to the first.
        let inner = c.rex("(SWANK:EVAL-STRING-IN-FRAME \"count(\\\"x\\\")\" 0 \"main\")", "1");
        let debug = c.until("(:debug ");
        assert!(debug.starts_with("(:debug 1 2 ") && debug.contains("(\"RETURN\""), "{debug}");
        let k = c.rex("(SWANK:INVOKE-NTH-RESTART-FOR-EMACS 2 1)", "1");
        c.until_return(k);
        assert!(c.seen.iter().any(|m| m == "(:debug-return 1 2 nil)"), "{:?}", c.seen);
        assert!(c.until_return(inner).starts_with("(:return (:abort "));
        let k = c.rex("(SWANK:FRAME-LOCALS-AND-CATCH-TAGS 0)", "1");
        assert!(c.until_return(k).contains(":name \"k\""), "still in the first break");
        // From an error, the code cannot step.
        let k = c.rex("(SWANK:THROW-TO-TOPLEVEL)", "1");
        c.until_return(k);
        assert_eq!(c.until_return(run), format!("(:return (:abort \"given up at the break\") {run})"));

        // input() asks in the editor's minibuffer, with the program's prompt.
        let id = c.rex("(RHOM::EVAL \"let who = input(\\\"name? \\\")\n\\\"hi \\\" ++ who\" \"main\" \"<s>\")", ":REPL-THREAD");
        let asked = c.until("(:read-from-minibuffer ");
        assert!(asked.starts_with("(:read-from-minibuffer 1 ") && asked.ends_with(" \"name? \" \"\")"), "{asked}");
        let tag = asked.split(' ').nth(2).unwrap().to_string();
        c.write(&format!("(:EMACS-RETURN 1 {tag} \"Ann\")"));
        assert!(c.until_return(id).contains("(:values (\"\\\"hi Ann\\\"\")"));
        assert!(c.seen.iter().any(|m| m == "(:write-string \"name? Ann\n\" nil)"), "{:?}", c.seen);

        // Cross-references.
        let callers = c.ask("(SWANK:XREF :CALLS \"count\")");
        assert!(callers.contains("(\"fn spin  (main)\" (:location (:buffer \"<s>\")") || callers.contains("(\"fn spin  (main)\" (:error "), "{callers}");
        assert!(!callers.contains("fn count"), "{callers}");
        let calls = c.ask("(SWANK:XREF :CALLS-WHO \"spin\")");
        assert!(calls.contains("\"calls count  (main)\""), "{calls}");
        // count's `var i` is its own: a local is not the image's to cross-reference.
        let sets = c.ask("(SWANK:XREF :SETS \"i\")");
        assert!(sets.contains("(:ok nil)"), "{sets}");
        let sets = c.ask("(SWANK:XREF :SETS \"turns\")");
        assert!(sets.contains("\"fn tally  (main)\"") && !sets.contains("spin"), "{sets}");
        assert!(c.ask("(SWANK:XREF :MACROEXPANDS \"count\")").contains(":not-implemented"));
    }

    #[test]
    fn strings_as_a_swank_client_reads_them() {
        assert_eq!(lq("a \"b\" \\ c\nd"), "\"a \\\"b\\\" \\\\ c\nd\"");
        assert_eq!(name(&Datum::Symbol("SWANK:AUTODOC".into())).as_deref(), Some("autodoc"));
        assert_eq!(name(&Datum::Symbol("COMMON-LISP:T".into())).as_deref(), Some("t"));
        assert_eq!(name(&Datum::Symbol(":REPL-THREAD".into())).as_deref(), Some(":repl-thread"));
    }

    #[test]
    fn an_editor_drives_the_image_over_swank() {
        let (_turn, image) = image();
        let addr = serve(Arc::new(image), "127.0.0.1:0").unwrap();
        // A probe that only sees the port listen does no harm.
        drop(TcpStream::connect(addr).unwrap());
        let mut c = Client::connect(addr);
        // The secret comes first, as one frame that is no datum.
        c.write("not-a-real-secret");
        let info = c.ask("(SWANK:CONNECTION-INFO)");
        assert!(info.contains(":version \"2.32\"") && info.contains(":type \"Rhom\""), "{info}");
        assert_eq!(c.ask("(SWANK:SWANK-REQUIRE (COMMON-LISP:QUOTE (:SWANK-REPL)))"), "(:return (:ok nil) 2)");
        assert_eq!(c.ask("(SWANK-REPL:CREATE-REPL COMMON-LISP:NIL)"), "(:return (:ok (\"main\" \"main\")) 3)");

        // A send, its output streamed before its answer.
        let id = c.rex("(RHOM:EVAL \"/// Circle area.\nfn area(r) {\n    let k = 3\n    k * r\n}\nprint(\\\"hi\\\")\narea(2)\" \"main\" \"shapes.rhom\")", ":REPL-THREAD");
        assert_eq!(c.until_return(id), format!("(:return (:ok (:values (\"6\") :module \"main\")) {id})"));
        assert!(c.seen.iter().any(|m| m == "(:write-string \"hi\n\" nil)"), "{:?}", c.seen);
        // A compile error does not break: its report comes back.
        let id = c.rex("(RHOM:EVAL \"1 +* 2\" \"main\" \"<e>\")", ":REPL-THREAD");
        let r = c.until_return(id);
        assert!(r.starts_with("(:return (:ok (:error \"") && r.contains("hint"), "{r}");

        assert_eq!(c.ask("(RHOM:COMPLETIONS \"are\" \"main\")"), format!("(:return (:ok (\"area\")) {})", c.next));
        assert_eq!(c.ask("(RHOM:SIGNATURE \"area\" \"main\")"), format!("(:return (:ok \"fn area(r)\") {})", c.next));
        let d = c.ask("(SWANK:DESCRIBE-SYMBOL \"area\")");
        assert!(d.contains("Circle area."), "{d}");
        assert_eq!(c.ask("(SWANK:FROBNICATE)"), format!("(:return (:abort \"Rhom's Swank does not answer `frobnicate`\") {})", c.next));

        // The inspector.
        c.ask("(RHOM:EVAL \"struct P { x: int, y: int }\nvar ps = [P(1, 2), P(3, 4)]\" \"main\" \"<e>\")");
        let page = c.ask("(SWANK:INIT-INSPECTOR \"ps\")");
        assert!(page.contains(":title \"array [P(1, 2), P(3, 4)]\"") && page.contains("(:value \"P(3, 4)\" 1)"), "{page}");
        // The content is (ITEMS LENGTH START END), the items a list of their own.
        assert!(page.contains(":content ((\"A array\n\n\" ") && page.contains(" \"\n\") 7 0 7)))"), "{page}");
        let page = c.ask("(SWANK:INSPECT-NTH-PART 1)");
        assert!(page.contains("\"y: \" (:value \"4\" 1)"), "{page}");
        let page = c.ask("(SWANK:INSPECTOR-POP)");
        assert!(page.contains(":title \"array"), "{page}");

        // A break: the debugger's questions answered from inside it, then a value to go on with.
        let send = c.rex("(RHOM:EVAL \"area(\\\"x\\\") + 1\" \"main\" \"<e>\")", ":REPL-THREAD");
        let debug = c.until("(:debug ");
        assert!(debug.starts_with("(:debug 1 1 (\"`*` is not defined for an int and a str"), "{debug}");
        assert!(debug.contains("((\"RETURN\" ") && debug.contains("(\"*ABORT\" ") && debug.contains("(0 \"area  at shapes.rhom:4:") && debug.ends_with(&format!(" ({send}))")), "{debug}");
        let id = c.rex("(SWANK:FRAME-LOCALS-AND-CATCH-TAGS 0)", "1");
        assert_eq!(c.until_return(id), format!("(:return (:ok (((:name \"r\" :id 0 :value \"\\\"x\\\"\") (:name \"k\" :id 1 :value \"3\")) nil)) {id})"));
        let id = c.rex("(SWANK:EVAL-STRING-IN-FRAME \"k + 1\" 0 \"main\" 1 200)", "1");
        assert_eq!(c.until_return(id), format!("(:return (:ok \"4\") {id})"));
        let id = c.rex("(SWANK:FRAME-SOURCE-LOCATION 0)", "1");
        // Sent from a buffer with no file: the buffer, at the line and column.
        let place = c.until_return(id);
        assert!(place.contains("(:location (:buffer \"shapes.rhom\") (:line 4 6) nil)"), "{place}");
        let id = c.rex("(SWANK:BACKTRACE 0 60)", "1");
        assert!(c.until_return(id).contains("(1 \"top level  at <e>:1:1\")"));
        // A question on a thread of its own answers while the break waits.
        assert!(c.ask("(RHOM:SIGNATURE \"area\" \"main\")").contains("fn area(r)"));
        let restart = c.rex("(SWANK:INVOKE-NTH-RESTART-FOR-EMACS 1 0)", "1");
        let question = c.until("(:read-from-minibuffer 1 ");
        let tag: i64 = question.split(' ').nth(2).unwrap().parse().unwrap();
        c.write(&format!("(:EMACS-RETURN 1 {tag} \"k * 10\")"));
        assert_eq!(c.until("(:debug-return"), "(:debug-return 1 1 nil)");
        assert_eq!(c.until_return(restart), format!("(:return (:ok nil) {restart})"));
        assert_eq!(c.until_return(send), format!("(:return (:ok (:values (\"31\") :module \"main\")) {send})"));

        // Giving up.
        let send = c.rex("(RHOM:EVAL \"area(\\\"x\\\")\" \"main\" \"<e>\")", ":REPL-THREAD");
        c.until("(:debug ");
        let abort = c.rex("(SWANK:INVOKE-NTH-RESTART-FOR-EMACS 1 1)", "1");
        c.until("(:debug-return");
        c.until_return(abort);
        assert_eq!(c.until_return(send), format!("(:return (:abort \"given up at the break\") {send})"));

        // Calling a frame again, as it is defined now.
        let send = c.rex("(RHOM:EVAL \"fn twice(x) { area(x) * 2 }\ntwice(\\\"x\\\")\" \"main\" \"<e>\")", ":REPL-THREAD");
        c.until("(:debug ");
        c.ask("(RHOM:EVAL \"fn area(r) { 5 }\" \"main\" \"<e>\")");
        let again = c.rex("(SWANK:RESTART-FRAME 1)", "1");
        c.until("(:debug-return");
        assert_eq!(c.until_return(again), format!("(:return (:ok \"calling twice again\") {again})"));
        assert_eq!(c.until_return(send), format!("(:return (:ok (:values (\"10\") :module \"main\")) {send})"));
    }

    #[test]
    fn definitions_have_places_in_their_files() {
        let (_turn, image) = image();
        let dir = std::env::temp_dir().join(format!("rhom-swank-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("geo.rhom");
        let src = "// shapes\n\npub fn gap(a, b) {\n    b - a\n}\n";
        std::fs::write(&file, src).unwrap();
        let image = Arc::new(image);
        let shared = Shared { image: image.clone(), out: Arc::new(Out(Mutex::new(TcpStream::connect(serve(image.clone(), "127.0.0.1:0").unwrap()).unwrap()))), inspector: Mutex::new(Inspector::default()) };
        let path = file.to_string_lossy().into_owned();
        let module = image.module_for(&file);
        assert_eq!(module, "geo");
        let eval = Datum::List(vec![Datum::Symbol("RHOM:EVAL".into()), Datum::Str(src.into()), Datum::Str("".into()), Datum::Str(path.clone())]);
        assert!(answer(&shared, &eval, "main", None).unwrap().contains(":module \"geo\""));
        let find = Datum::List(vec![Datum::Symbol("SWANK:FIND-DEFINITIONS-FOR-EMACS".into()), Datum::Str("geo.gap".into())]);
        let found = answer(&shared, &find, "main", None).unwrap();
        // `pub` is at line 3, column 1: the 12th character, 1-based.
        let abs = std::path::absolute(&file).unwrap();
        assert_eq!(found, format!("((\"fn gap  (geo)\" (:location (:file {}) (:position 12) (:snippet \"pub fn gap(a, b) {{\"))))", lq(&abs.to_string_lossy())));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
