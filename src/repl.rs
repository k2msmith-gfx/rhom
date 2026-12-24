//! The terminal prompt: a client of `Session` (see "REPL" in docs/design.md),
//! and the break prompt, which runs where an error happened.
//!
//! Not yet: line editing, history and completion.

use crate::image::Image;
use crate::runtime::{self, LiveFrame, Raised};
use crate::session::Session;
use crate::value::{Value, NONE};
use std::io::{self, BufRead, IsTerminal, Write};
use std::sync::{Arc, Mutex};

/// Ctrl-C stops the running code at its next safe point.
pub fn interrupt_on_ctrl_c() {
    extern "C" fn on_sigint(_: libc::c_int) {
        runtime::interrupt();
    }
    unsafe {
        libc::signal(libc::SIGINT, on_sigint as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
}

const HELP: &str = "  ,load FILE   evaluate a file
  ,time EXPR   evaluate, and print how long it ran
  ,doc NAME    how a function or struct is defined, and what its `///` lines say
  ,sig NAME    how a function or struct is defined
  ,apropos T   the names that contain T, each with its definition
  ,help        this list
  ,quit        leave (so does Ctrl-D)
Anything else is evaluated. Ctrl-C stops running code.
  in a.b       work in the module a.b
  reload a.b   evaluate the module's file again; its `var`s keep their values
  reset a.b    give the module's `var`s their starting values again
  seal a.b     let the module's functions call each other directly";

const BREAK_HELP: &str = "  ,frames       the functions that are running, innermost first (also ,bt)
  ,frame N      select a frame; what you type is evaluated there
  ,locals       the variables of the selected frame
  ,return EXPR  go on, with the value of EXPR in place of what failed
  ,restart N    call the function of frame N again, as it is defined now, with the arguments it was given
  ,abort        give up the evaluation and go back to the prompt (so does Ctrl-D)
After Ctrl-C or a step, the code can go on:
  ,continue     go on running
  ,step         go on, and stop at the next function called or loop turn
  ,next         the same, but over the functions this one calls
  ,out          go on, and stop when this function has returned
Anything else is evaluated in the selected frame: its variables can be read and assigned.";

/// The break prompt. It runs inside the operation that failed, so every
/// function is still there. `read` shows a prompt and returns a line, or
/// `None` at the end of input. Returns the value to go on with, or `None` to
/// give up the evaluation.
pub fn break_prompt(image: &Image, error: &Raised, frames: &[LiveFrame], out: &mut dyn Write, read: &mut dyn FnMut(&str) -> Option<String>) -> Option<Value> {
    let trace = image.backtrace(&error.trace);
    let show_frames = |out: &mut dyn Write| {
        for line in &trace {
            let _ = writeln!(out, "  {line}");
        }
    };
    let _ = writeln!(out, "break: {}", if error.paused && error.msg == "step" { "stopped at a step" } else { &error.msg });
    show_frames(out);
    if let Some(hint) = &error.hint {
        let _ = writeln!(out, "  hint: {hint}");
    }
    if error.paused {
        let _ = writeln!(out, "  ,continue goes on; ,step ,next ,out go on a step; ,abort gives up");
    }
    let mut selected = 0;
    loop {
        let line = read(&format!("break[{selected}]> "))?;
        let line = line.trim();
        let (name, arg) = line.split_once(char::is_whitespace).map_or((line, ""), |(n, a)| (n, a.trim()));
        // A form is evaluated in the selected frame, with its locals in scope.
        let eval = |code: &str, out: &mut dyn Write| match frames.get(selected) {
            Some(frame) => image.eval_in_frame(code, frame).map_err(|d| {
                let _ = writeln!(out, "{}", image.render(&d));
            }),
            None => {
                let _ = writeln!(out, "error: no function is running here");
                Err(())
            }
        };
        match name {
            "" => {}
            ",abort" => return None,
            ",continue" | ",step" | ",next" | ",out" if !error.paused => {
                let _ = writeln!(out, "error: the code cannot go on from an error; `{name}` is for a stop after Ctrl-C or a step. Use ,return EXPR or ,abort");
            }
            ",continue" => return Some(Value::NONE),
            ",step" | ",next" | ",out" => {
                let mode = match name {
                    ",step" => runtime::Step::Into,
                    ",next" => runtime::Step::Over,
                    _ => runtime::Step::Out,
                };
                runtime::step(mode, frames.len());
                return Some(Value::NONE);
            }
            ",restart" => match arg.parse::<usize>() {
                Ok(n) if n < frames.len() => {
                    if frames[n].info.again.is_some() {
                        frames[n].restart();
                        return None;
                    }
                    let _ = writeln!(out, "error: frame {n} is {}, which cannot be called again; only a function defined with `fn name` can", if n + 1 == frames.len() { "the top level" } else { "a function without a name" });
                }
                _ => {
                    let _ = writeln!(out, "error: `,restart` needs the number of a frame, from 0 to {}, as `,frames` shows them", frames.len().saturating_sub(1));
                }
            },
            ",help" => {
                let _ = writeln!(out, "{BREAK_HELP}");
            }
            ",frames" | ",bt" => show_frames(out),
            ",frame" => match arg.parse::<usize>() {
                Ok(n) if n < frames.len() => {
                    selected = n;
                    let _ = writeln!(out, "  {}", trace[n]);
                }
                _ => {
                    let _ = writeln!(out, "error: `,frame` needs a number from 0 to {}", frames.len().saturating_sub(1));
                }
            },
            ",locals" => {
                let locals = frames.get(selected).map(LiveFrame::locals).unwrap_or_default();
                for local in &locals {
                    let _ = writeln!(out, "  {} = {}", local.name, local.value().repr());
                }
                match frames.get(selected) {
                    // Compiled without its locals: say why, and how to see them.
                    Some(frame) if !frame.info.kept => {
                        let (name, module) = (&frame.info.name, &frame.info.module);
                        let _ = match image.sealed(module) {
                            Some(file) => {
                                let file = file.map_or(String::new(), |f| format!(" of {}", f.display()));
                                writeln!(out, "  `{name}` is in the sealed module `{module}`, so its variables are not kept; to see them, take `seal` out of the file{file}, `reload {module}`, then `,restart {selected}`")
                            }
                            None => writeln!(out, "  this code was compiled fast, without its variables, as `rhom -O` does; run it without -O to see them (in rayed: turn Fast code off, then `,restart {selected}`)"),
                        };
                    }
                    _ if locals.is_empty() => {
                        let _ = writeln!(out, "  this frame has no variables to show");
                    }
                    _ => {}
                }
            }
            ",return" if error.fatal => {
                let _ = writeln!(out, "error: the code cannot go on from this error with a value; use ,abort");
            }
            ",return" if arg.is_empty() => {
                let _ = writeln!(out, "error: `,return` needs a value, as in `,return 0`");
            }
            ",return" => {
                if let Ok(v) = eval(arg, out) {
                    return Some(v);
                }
            }
            _ if name.starts_with(',') => {
                let _ = writeln!(out, "error: unknown command `{name}`; try ,help");
            }
            _ => {
                if let Ok(v) = eval(line, out) {
                    // A definition shows its name, as at the prompt.
                    match crate::image::defined_name(line) {
                        Some(name) => {
                            let _ = writeln!(out, "{name}");
                        }
                        _ if v.tag != NONE => {
                            let _ = writeln!(out, "{}", v.repr());
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

/// A line from the terminal, as `read_line` gives it. While the programmer
/// types, the program's `while_waiting` function is called, so a window
/// the program has open stays alive. For that the line is read on another
/// thread, which once started reads every line after it.
fn read_line(line: &mut String) -> io::Result<usize> {
    use std::sync::mpsc;
    static READER: Mutex<Option<(mpsc::Sender<()>, mpsc::Receiver<io::Result<String>>)>> = Mutex::new(None);
    let mut reader = READER.lock().unwrap();
    if reader.is_none() && !runtime::has_waiting_hook() {
        let _waiting = crate::gc::waiting();
        return io::stdin().lock().read_line(line);
    }
    let (ask, lines) = reader.get_or_insert_with(|| {
        let (ask, asked) = mpsc::channel::<()>();
        let (give, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for () in asked {
                let mut text = String::new();
                let read = io::stdin().lock().read_line(&mut text).map(|_| text);
                if give.send(read).is_err() {
                    break;
                }
            }
        });
        (ask, lines)
    });
    ask.send(()).map_err(io::Error::other)?;
    let text = crate::image::wait_for(lines).map_err(io::Error::other)??;
    line.push_str(&text);
    Ok(text.len())
}

/// From now on, an error on this thread stops at the break prompt on the terminal.
pub fn break_on_errors(image: Arc<Image>) {
    let prompts = io::stdin().is_terminal();
    runtime::set_break_handler(Some(Box::new(move |error, frames| {
        let mut read = |prompt: &str| {
            if prompts {
                print!("{prompt}");
                io::stdout().flush().ok();
            }
            let mut line = String::new();
            match read_line(&mut line) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some(line),
            }
        };
        break_prompt(&image, error, frames, &mut io::stdout(), &mut read)
    })));
}

fn show(session: &Session, code: &str, name: &str) {
    let answer = session.eval(code, name, false);
    for value in &answer.values {
        println!("{value}");
    }
    if let Some(e) = answer.error.as_ref().filter(|_| !answer.broke) {
        eprintln!("error: {e}");
    }
}

/// Run a comma command. These belong to this client, not to the language. Returns false to leave.
fn command(session: &Session, line: &str) -> bool {
    let (name, arg) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    match (name, arg.trim()) {
        (",quit", _) => return false,
        (",help", _) => println!("{HELP}"),
        (",load", path) if !path.is_empty() => match std::fs::read_to_string(path) {
            Ok(src) => {
                // A file of a package brings the packages it needs, as `rhom run` does.
                let dir = std::path::Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
                match session.image.adopt_package(dir, true) {
                    Ok(Some(name)) => println!("in the package `{name}`"),
                    Ok(None) => {}
                    Err(d) => eprintln!("{}", session.image.render(&d)),
                }
                show(session, &src, path)
            }
            Err(e) => eprintln!("error: {path}: {e}"),
        },
        (",time", code) if !code.is_empty() => {
            // The time is the run's alone: compiling the line takes a few
            // milliseconds whatever it calls, and would hide a short run.
            let (start, ran) = (std::time::Instant::now(), crate::image::Image::run_seconds());
            show(session, code, "<repl>");
            let run = (crate::image::Image::run_seconds() - ran) * 1000.0;
            let rest = start.elapsed().as_secs_f64() * 1000.0 - run;
            println!("{run:.3} ms (and {rest:.1} ms to compile and print)");
        }
        (",doc", word) if !word.is_empty() => match session.image.describe(&session.module(), word) {
            Some(d) => {
                println!("{}", d.signature.unwrap_or(d.value));
                if let Some(doc) = d.doc {
                    println!("\n{doc}");
                }
            }
            None => eprintln!("error: `{word}` is not defined"),
        },
        (",sig", word) if !word.is_empty() => match session.image.describe(&session.module(), word) {
            Some(d) => println!("{}", d.signature.unwrap_or(d.value)),
            None => eprintln!("error: `{word}` is not defined"),
        },
        (",apropos", text) if !text.is_empty() => {
            let found = session.image.apropos(&session.module(), text);
            if found.is_empty() {
                println!("no name contains \"{text}\"");
            }
            let width = found.iter().map(|n| n.len()).max().unwrap_or(0).min(24);
            for name in found {
                // Each name with the first line of its definition, or what kind of value it is.
                let shown = session.image.describe(&session.module(), &name).map(|d| d.signature.map_or(d.kind.to_string(), |s| s.lines().next().unwrap_or("").to_string())).unwrap_or_default();
                println!("  {name:width$}  {shown}");
            }
        }
        (",load" | ",time" | ",doc" | ",sig" | ",apropos", _) => eprintln!("error: `{name}` needs an argument"),
        _ => eprintln!("error: unknown command `{name}`; try ,help"),
    }
    true
}

pub fn run(session: &Session) {
    let stdin = io::stdin();
    let interactive = stdin.is_terminal();
    if interactive {
        println!("rhom {}  (,help for commands)", env!("CARGO_PKG_VERSION"));
        interrupt_on_ctrl_c();
        break_on_errors(session.image.clone());
    }
    let mut pending = String::new();
    loop {
        if interactive {
            // The continuation prompt lines up under the module prompt.
            let module = session.module();
            let lead = if pending.is_empty() { module } else { ".".repeat(module.len()) };
            print!("{lead}> ");
            io::stdout().flush().ok();
        }
        let mut line = String::new();
        match read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if pending.is_empty() && line.starts_with(',') {
            if !command(session, line.trim()) {
                return;
            }
            continue;
        }
        pending.push_str(&line);
        if !line.ends_with('\n') {
            pending.push('\n');
        }
        // An empty line gives up on an unfinished form, so a typo cannot trap the prompt.
        if Session::framing(&pending) == "incomplete" && !line.trim().is_empty() {
            continue;
        }
        show(session, &pending, "<repl>");
        pending.clear();
    }
    if interactive {
        println!();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    /// Run `src` with a break prompt that is given `lines`. Returns the result and what the prompt wrote.
    fn with_break_prompt(image: &Arc<Image>, src: &str, lines: &[&str]) -> (Result<Option<String>, String>, String) {
        let written = Arc::new(Mutex::new(Vec::<u8>::new()));
        let mut lines: VecDeque<String> = lines.iter().map(|l| l.to_string()).collect();
        let (prompt_image, out) = (image.clone(), written.clone());
        runtime::set_break_handler(Some(Box::new(move |error, frames| {
            let mut out = out.lock().unwrap();
            break_prompt(&prompt_image, error, frames, &mut *out, &mut |_| lines.pop_front())
        })));
        let result = image.eval(src, "test.rhom").map_err(|d| format!("{} (shown at the break prompt: {})", d.msg, d.broke));
        runtime::set_break_handler(None);
        let text = String::from_utf8(written.lock().unwrap().clone()).unwrap();
        (result, text)
    }

    #[test]
    fn the_break_prompt_inspects_changes_and_continues() {
        let (_turn, image) = crate::image::tests::image();
        let image = Arc::new(image);
        image.eval("fn area(r) {\n    let k = 3\n    k * r * r\n}\nfn total(a, b) { area(a) + area(b) }", "shapes.rhom").unwrap();
        // The failing `k * r` is given the value 6, after `r` is given the value 2: the code goes on from there.
        let (result, text) = with_break_prompt(&image, "total(1, \"two\")", &[",locals", "k + 1", ",frame 1", ",locals", "a + 10", ",frame 0", "r = 2", ",return k * r"]);
        assert_eq!(result, Ok(Some("15".to_string())));
        assert_eq!(
            text,
            "break: `*` is not defined for an int and a str\n  [0] area       at shapes.rhom:3:7\n  [1] total      at shapes.rhom:5:28\n  [2] top level  at test.rhom:1:1\n  hint: a str is text, not a number; `int(...)` or `float(...)` reads a number from text\n  r = \"two\"\n  k = 3\n4\n  [1] total      at shapes.rhom:5:28\n  a = 1\n  b = \"two\"\n11\n  [0] area       at shapes.rhom:3:7\n"
        );
        // `,abort` gives up: the error unwinds, already shown. The end of input does the same.
        let (result, text) = with_break_prompt(&image, "total(1, \"two\")", &["nonsense +", ",frame 7", ",abort"]);
        assert_eq!(result, Err("`*` is not defined for an int and a str (shown at the break prompt: true)".to_string()));
        assert!(text.ends_with("error: expected an expression, found end of input\n  at <break>:1:11\n  1 | nonsense +\n    |           ^\n  hint: the line ends after `+`, which needs a value on its right\nerror: `,frame` needs a number from 0 to 2\n"), "{text}");
        assert!(with_break_prompt(&image, "total(1, \"two\")", &[]).0.is_err());
        // A typed function: the value given must have the type the code relies on.
        image.eval("fn ratio(a: int, b: int) -> int { a / b }", "shapes.rhom").unwrap();
        assert_eq!(with_break_prompt(&image, "ratio(7, 0)", &[",locals", ",return a"]), (Ok(Some("7".to_string())), "break: an int cannot be divided by zero\n  [0] ratio      at shapes.rhom:1:37\n  [1] top level  at test.rhom:1:1\n  hint: check that the number on the right is not 0 before dividing\n  a = 7\n  b = 0\n".to_string()));
        // A value of another type is an error of its own, which can only be aborted.
        let (result, text) = with_break_prompt(&image, "ratio(7, 0)", &[",return \"lots\"", ",return 3"]);
        assert!(result.is_err() && text.ends_with("use ,abort\n"), "{text}");
        assert!(text.contains("break: the value given to `,return` must be an int, but it is a str"), "{text}");
        // An error that leaves nothing to go on with can only be aborted.
        let (result, text) = with_break_prompt(&image, "let (a, b) = 5", &[",return 1"]);
        assert!(result.is_err() && text.ends_with("error: the code cannot go on from this error with a value; use ,abort\n"), "{text}");
        // Vectors are shown, read and given like any other value.
        image.eval("fn tilt(v: vec3, k) -> vec3 {\n    let up = vec3(0, 1, 0)\n    v + up * k\n}", "shapes.rhom").unwrap();
        let (result, text) = with_break_prompt(&image, "tilt(vec3(1), \"a\")", &[",locals", "up.y + v.x", ",return up * 9"]);
        assert_eq!(result, Ok(Some("vec3(1.0, 10.0, 1.0)".to_string())));
        assert!(text.ends_with("  v = vec3(1.0, 1.0, 1.0)\n  k = \"a\"\n  up = vec3(0.0, 1.0, 0.0)\n2.0\n"), "{text}");
        // Without a break prompt the same error is reported with its backtrace.
        let d = image.eval("ratio(7, 0)", "test.rhom").unwrap_err();
        assert!(!d.broke && d.trace.len() == 2);
    }
    #[test]
    fn ctrl_c_stops_at_the_break_prompt_which_steps_and_goes_on() {
        let (_turn, image) = crate::image::tests::image();
        let image = Arc::new(image);
        // Nearly all the time goes in `count`'s loop, so that is where Ctrl-C stops it.
        image.eval("fn count(n) {\n    var i = 0\n    while i < n { i = i + 1 }\n    i\n}\nfn spin(turns) {\n    var k = 0\n    while k < turns {\n        k = k + 1\n        count(40000000)\n    }\n    k\n}", "spin.rhom").unwrap();
        let interrupter = std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(100));
            runtime::interrupt();
        });
        // A step in `count` stops at its loop's next turn; out of it, at `spin`'s loop; then it goes on to the end.
        let (result, text) = with_break_prompt(&image, "spin(3)", &[",step", ",out", ",locals", ",continue"]);
        interrupter.join().unwrap();
        assert_eq!(result, Ok(Some("3".into())), "{text}");
        let breaks: Vec<&str> = text.lines().filter(|l| l.starts_with("break: ") || l.starts_with("  [0] ")).collect();
        assert_eq!(breaks[..2], ["break: interrupted", "  [0] count      at spin.rhom:3:13"], "{text}");
        assert_eq!(breaks[2..4], ["break: stopped at a step", "  [0] count      at spin.rhom:3:13"], "{text}");
        assert_eq!(breaks[4..6], ["break: stopped at a step", "  [0] spin       at spin.rhom:8:13"], "{text}");
        assert!(text.contains("  k = "), "{text}");
        // An error cannot be stepped from.
        let (result, text) = with_break_prompt(&image, "count(\"x\")", &[",continue", ",abort"]);
        assert!(result.is_err() && text.contains("error: the code cannot go on from an error"), "{text}");
    }

    #[test]
    fn an_error_in_try_does_not_break() {
        let (_turn, image) = crate::image::tests::image();
        let image = Arc::new(image);
        image.eval("fn check(n) {\n    if n < 0 { error(\"n is negative\") }\n    n\n}", "checks.rhom").unwrap();
        // `error` stops at the break prompt like any error; `,return` gives the call to `error` a value, and `check` goes on.
        let (result, text) = with_break_prompt(&image, "check(-2) + 1", &[",locals", ",return 10"]);
        assert_eq!(result, Ok(Some("-1".to_string())));
        assert!(text.starts_with("break: n is negative\n  [0] check      at checks.rhom:2:16\n"), "{text}");
        // Inside `try` it goes to the `catch`, and the prompt is not shown.
        let (result, text) = with_break_prompt(&image, "try check(-2) catch e { e.message }", &[",return 10"]);
        assert_eq!((result, text), (Ok(Some("\"n is negative\"".to_string())), String::new()));
        // A `try` that is left by `return` or `break` no longer catches what comes after.
        image.eval("fn first(xs) {\n    for x in xs { try { if x > 0 { return x } } catch { 0 } }\n    0\n}\nfn quit() {\n    while true { try { break } catch { 0 } }\n}", "checks.rhom").unwrap();
        let (result, text) = with_break_prompt(&image, "quit()\nfirst([0, 4]) + check(-1)", &[",return 1"]);
        assert_eq!(result, Ok(Some("3".to_string())));
        assert!(text.starts_with("break: n is negative"), "{text}");
    }

    #[test]
    fn restarting_a_frame() {
        let (_turn, image) = crate::image::tests::image();
        let image = Arc::new(image);
        image.eval("var calls = 0\nfn area(r) {\n    calls += 1\n    3 * r * r\n}\nfn total(a, b) { area(a) + area(b) }\nfn ratio(a: int, b: int) -> int { a / b }\nfn ratios(n: int) -> int { ratio(n, 0) + 1 }", "shapes.rhom").unwrap();
        // Fix `area` at the break prompt, then call it again with the arguments it was given.
        let (result, text) = with_break_prompt(&image, "total(1, \"two\")", &["fn area(r) { if r == \"two\" { 2 } else { r } }", ",restart 0"]);
        assert_eq!((result, text.lines().last()), (Ok(Some("5".to_string())), Some("area")));
        // A frame further out: `total` runs again from its start.
        image.eval("fn area(r) {\n    calls += 1\n    3 * r * r\n}\ncalls = 0", "shapes.rhom").unwrap();
        let (result, _) = with_break_prompt(&image, "total(1, \"two\")", &["fn area(r) { calls += 1\n if r == \"two\" { 2 } else { r } }", ",restart 1"]);
        // Two calls before the error, two after.
        assert_eq!(result, Ok(Some("3".to_string())));
        assert_eq!(image.eval("calls", "t.rhom").unwrap(), Some("4".to_string()));
        // Typed code: the new definition may have other types, and the result is checked against the old.
        let (result, _) = with_break_prompt(&image, "ratios(6)", &["fn ratio(a: int, b: int) -> int { if b == 0 { a } else { a / b } }", ",restart 0"]);
        assert_eq!(result, Ok(Some("7".to_string())));
        image.eval("fn ratio(a: int, b: int) -> int { a / b }", "shapes.rhom").unwrap();
        let (result, text) = with_break_prompt(&image, "ratios(6)", &["fn ratio(a: int, b: int) -> str { \"many\" }", ",restart 0", ",abort"]);
        assert!(result.is_err() && text.contains("break: the result of the call made again by `,restart` must be an int, but this is a str"), "{text}");
        // An error in the call made again breaks again.
        image.eval("fn ratio(a: int, b: int) -> int { a / b }", "shapes.rhom").unwrap();
        let (result, text) = with_break_prompt(&image, "ratios(6)", &[",restart 0", ",return 2"]);
        assert_eq!(result, Ok(Some("3".to_string())));
        assert_eq!(text.matches("break: an int cannot be divided by zero").count(), 2, "{text}");
        // The top level and functions without names cannot be called again.
        let (result, text) = with_break_prompt(&image, "(fn(x) { x / 0 })(1)", &[",restart 0", ",restart 1", ",restart 9", ",abort"]);
        assert!(result.is_err(), "{text}");
        assert!(text.contains("error: frame 0 is a function without a name, which cannot be called again; only a function defined with `fn name` can\nerror: frame 1 is the top level, which cannot be called again"), "{text}");
        assert!(text.contains("error: `,restart` needs the number of a frame, from 0 to 1"), "{text}");
    }

    #[test]
    fn a_struct_defined_again_at_the_break_prompt() {
        let (_turn, image) = crate::image::tests::image();
        let image = Arc::new(image);
        image.eval("struct Point { x: float, y: float }\nvar pts = [Point(1, 2), Point(3, 4)]\nfn sum(ps: [Point], k) -> float {\n    let m = 1.0 * k\n    var t = 0.0\n    for q in ps { t += q.y * m }\n    t\n}", "t.rhom").unwrap();
        // `sum` is running, with `pts` as a `[Point]` of the old definition: the array keeps its type,
        // so the code goes on reading it safely; a value it does not hold by type is brought over.
        let (result, text) = with_break_prompt(&image, "sum(pts, \"k\")", &["struct Point { z: float = 1.0, y: float, x: float }", "pts", "Point(y: 0, x: 5).z", ",return 2.0"]);
        assert_eq!(result, Ok(Some("12.0".to_string())));
        assert!(text.ends_with("Point\n[Point(1.0, 2.0), Point(3.0, 4.0)]\n1.0\n"), "{text}");
        // Once nothing runs, defining it again brings the array over.
        assert_eq!(image.eval("struct Point { z: float = 1.0, y: float, x: float }\npts", "t.rhom").unwrap(), Some("[Point(1.0, 2.0, 1.0), Point(1.0, 4.0, 3.0)]".to_string()));
    }

    #[test]
    fn inlined_functions_stay_live() {
        let (_turn, image) = crate::image::tests::image();
        let image = Arc::new(image);
        image.eval("fn sq(x: int) -> int { x * x }\nfn check(i: int) -> int { if i == 3 { error(\"at three\") }\n0 }\nfn total(n: int) -> int {\n    var t = 0\n    var i = 0\n    while i < n {\n        t += sq(i) + check(i)\n        i += 1\n    }\n    t\n}\nfn even(n: int) -> bool { if n == 0 { true } else { odd(n - 1) } }\nfn odd(n: int) -> bool { if n == 0 { false } else { even(n - 1) } }", "loop.rhom").unwrap();
        // `total` has `sq` and `check` in its own code. Stopped part way, `sq` is defined again:
        // the loop that is running uses the new one for the rest, as it would through the name.
        let (result, text) = with_break_prompt(&image, "total(6)", &[",frames", "fn sq(x: int) -> int { 100 }", ",return 0"]);
        // `sq(3)` ran before `check(3)` stopped; the two passes after it use the new `sq` (55 if they did not).
        assert_eq!(result, Ok(Some((1 + 4 + 9 + 100 + 100).to_string())));
        assert!(text.starts_with("break: at three\n  [0] check      at loop.rhom:2:39\n  [1] total      at loop.rhom:8:22\n"), "{text}");
        // Then `total` is compiled again with the new `sq`, quietly.
        assert_eq!(image.eval("total(3)", "t.rhom").unwrap(), Some("300".to_string()));
        // Functions that call each other are not copied into each other without end.
        assert_eq!(image.eval("(even(10), odd(7), even(7))", "t.rhom").unwrap(), Some("(true, true, false)".to_string()));
        image.eval("fn odd(n: int) -> bool { n % 2 == 1 }", "loop.rhom").unwrap();
        assert_eq!(image.eval("(even(10), even(7))", "t.rhom").unwrap(), Some("(true, false)".to_string()));
    }

    #[test]
    fn locals_of_a_sealed_module() {
        let (_turn, image) = crate::image::tests::image();
        let image = Arc::new(image);
        let dir = std::env::temp_dir().join(format!("rhom-test-sealed-locals-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("geo.rhom"), "seal\npub fn ratio(a: int, b: int) -> int {\n    let k = a + 1\n    k / b\n}\n").unwrap();
        std::fs::write(dir.join("app.rhom"), "import geo\n").unwrap();
        image.load_program(&dir.join("app.rhom")).unwrap();
        // The sealed module keeps no variables: `,locals` says so and how to see them.
        let (_, text) = with_break_prompt(&image, "import geo\ngeo.ratio(1, 0)", &[",locals", ",frame 1", ",locals", ",abort"]);
        assert!(text.contains("  `ratio` is in the sealed module `geo`, so its variables are not kept; to see them, take `seal` out of the file of "), "{text}");
        assert!(text.contains("`reload geo`, then `,restart 0`\n"), "{text}");
        // Unsealed and reloaded, `,restart` runs it again with its variables kept.
        std::fs::write(dir.join("geo.rhom"), "pub fn ratio(a: int, b: int) -> int {\n    let k = a + 1\n    k / b\n}\n").unwrap();
        let (_, text) = with_break_prompt(&image, "import geo\ngeo.ratio(1, 0)", &["reload geo", ",restart 0", ",locals", ",abort"]);
        assert!(text.ends_with("  a = 1\n  b = 0\n  k = 2\n"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fast_code_switched_in_a_running_image() {
        let (_turn, image) = crate::image::tests::image();
        let image = Arc::new(image);
        image.eval("fn ratio(a: int, b: int) -> int {\n    let k = a + 1\n    k / b\n}\nfn twice(x: int) -> int { ratio(x, 1) * 2 }", "t.rhom").unwrap();
        // What is defined already is compiled again fast, as -O compiles it.
        image.set_fast(true).unwrap();
        assert!(image.fast());
        assert_eq!(image.eval("twice(4)", "t.rhom").unwrap(), Some("10".to_string()));
        let (_, text) = with_break_prompt(&image, "ratio(1, 0)", &[",locals", ",abort"]);
        assert!(text.contains("this code was compiled fast, without its variables, as `rhom -O` does"), "{text}");
        // And back: its variables are kept again.
        image.set_fast(false).unwrap();
        let (_, text) = with_break_prompt(&image, "ratio(1, 0)", &[",locals", ",abort"]);
        assert!(text.ends_with("  a = 1\n  b = 0\n  k = 2\n"), "{text}");
    }

    #[test]
    fn definitions_at_the_break_prompt() {
        let (_turn, image) = crate::image::tests::image();
        let image = Arc::new(image);
        image.eval("enum Shape { Circle(r: float), Empty }\nfn size(s: Shape) {\n    var m = [\"a\": 1]\n    m[\"b\"] + 1\n}", "t.rhom").unwrap();
        // A definition shows its name; maps and enums are shown and used in the frame.
        let (result, text) = with_break_prompt(&image, "size(Circle(2))", &[",locals", "m[\"b\"] = 2", "enum Shape { Circle(r: float), Empty }", "fn twice(x) { x * 2 }", "twice(m[\"b\"]) + s.r", ",return 0"]);
        assert_eq!(result, Ok(Some("0".to_string())));
        assert!(text.ends_with("  s = Circle(2.0)\n  m = [\"a\": 1]\nShape\ntwice\n6.0\n"), "{text}");
    }
}
