//! Functions that compiled code calls, and the built-in functions.
//!
//! Compiled code reaches these by absolute address. Every helper returns a
//! `Value`, and a helper that takes a `Value` takes at most six machine words
//! in all, so that on both x86-64 and ARM64 a `Value` can be passed from
//! generated code as two plain integers.
//!
//! Errors: a helper that fails records what went wrong (`raise`) and returns
//! the `ERROR` marker. The messages are written for students; see "Error
//! messages" in docs/design.md.

use crate::diag::{nearest, Pos};
use crate::gc;
use crate::graphics;
use crate::types::{choose, Case, Choice, Fit, Generic, Kind, StructDef, Ty};
use crate::value::*;
use std::collections::HashMap;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

/// Binary operators, by the code that generated code passes to `rhom_binary`.
pub const BINARY_OPS: &[&str] = &["+", "-", "*", "/", "%", "==", "!=", "<", "<=", ">", ">=", "++", "&", "|", "^", "<<", ">>", ">>>"];
pub const UNARY_OPS: &[&str] = &["-", "!"];

/// A global name's cell. A definition stores a pointer to a new immutable
/// `Value`, so redefinition is one atomic pointer swap. Null means the name
/// has been referred to but not yet defined.
#[repr(C)]
pub struct Global {
    pub cell: AtomicPtr<Value>,
    pub name: String,
    /// The type a `var x: T` declares, which assignments are checked
    /// against when they run; null for none. It may change while code that
    /// assigns to the name is compiled, so it is not compiled into that code.
    pub ty: AtomicPtr<Ty>,
}

impl Global {
    pub fn new(name: &str) -> &'static Global {
        let global: &'static Global = Box::leak(Box::new(Global { cell: AtomicPtr::new(std::ptr::null_mut()), name: name.to_string(), ty: AtomicPtr::new(std::ptr::null_mut()) }));
        // Whatever a name holds is reachable.
        gc::add_global(global);
        global
    }

    /// Declare the type that what is assigned must fit, or none.
    pub fn declare(&self, ty: Option<Ty>) {
        let kept = ty.map_or(std::ptr::null_mut(), |ty| Box::leak(Box::new(ty)) as *mut Ty);
        self.ty.store(kept, Ordering::Release);
    }

    pub fn declared(&self) -> Option<Ty> {
        let ty = self.ty.load(Ordering::Acquire);
        (!ty.is_null()).then(|| unsafe { *ty })
    }

    pub fn set(&self, v: Value) {
        self.cell.store(leak(v) as *mut Value, Ordering::Release);
    }

    pub fn get(&self) -> Option<Value> {
        let current = self.cell.load(Ordering::Acquire);
        if current.is_null() { None } else { Some(unsafe { *current }) }
    }

    /// Make the name undefined again.
    pub fn clear(&self) {
        self.cell.store(std::ptr::null_mut(), Ordering::Release);
    }
}

// Where an error happened, in one word that compiled code can carry

/// A source id and a position, in the low 56 bits. The top 8 are free for an operator code.
pub fn pack(source: u32, pos: Pos) -> u64 {
    (source as u64 & 0xf_ffff) << 36 | (pos.line as u64 & 0xff_ffff) << 12 | (pos.col as u64 & 0xfff)
}

pub fn unpack(at: u64) -> (u32, Pos) {
    ((at >> 36 & 0xf_ffff) as u32, Pos { line: (at >> 12 & 0xff_ffff) as u32, col: (at & 0xfff) as u32 })
}

const POSITION: u64 = !(0xff << 56);

// Errors

/// An error raised while code runs.
#[derive(Clone, Debug, Default)]
pub struct Raised {
    pub msg: String,
    /// Packed source and position, or 0 when not yet known.
    pub at: u64,
    pub hint: Option<String>,
    /// The global name that was not defined. The image suggests a near match.
    pub unbound: Option<String>,
    /// The function that was called wrongly. The image shows how it is defined.
    pub callee: Option<String>,
    pub interrupted: bool,
    /// Not an error: the code stopped at a safe point, interrupted or at a
    /// step, and goes on as if nothing happened when the break says so.
    pub paused: bool,
    /// The functions that were running, innermost first, each with the packed position it had reached.
    pub trace: Vec<(String, u64)>,
    /// The code cannot go on from this error with a value in its place.
    pub fatal: bool,
    /// The break prompt has already shown this error.
    pub broke: bool,
    /// The error happened on another thread, whose functions these were. It
    /// is reported again on the thread that waited for it.
    pub elsewhere: Option<Vec<(String, u64)>>,
}

/// What the break prompt answers: a value to continue with, or `None` to abort.
pub type BreakHandler = Box<dyn FnMut(&Raised, &[LiveFrame]) -> Option<Value>>;

/// Where a thread's output goes instead of standard output: see `set_output_sink`.
pub type OutputSink = Box<dyn FnMut(&str)>;

/// Where a thread's `input()` reads a line instead of standard input, given
/// the prompt: see `set_input_source`.
pub type InputSource = Box<dyn FnMut(&str) -> Option<String>>;

thread_local! {
    /// The innermost frame record of this thread.
    static FRAMES: Cell<*mut FrameRecord> = const { Cell::new(std::ptr::null_mut()) };
    static BREAK: RefCell<Option<BreakHandler>> = const { RefCell::new(None) };
    /// How many evaluations are nested on this thread: more than one inside a break prompt.
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    /// The operators of the image this thread is evaluating in.
    static OPERATORS: Cell<*const Operators> = const { Cell::new(std::ptr::null()) };
    static LAST_ERROR: RefCell<Option<Raised>> = const { RefCell::new(None) };
    /// The frame that `,restart` chose: when the error reaches it, it calls its function again.
    static RESTART: Cell<*mut FrameRecord> = const { Cell::new(std::ptr::null_mut()) };
    /// The epoch in which this thread's evaluation began.
    static BEGAN: Cell<u64> = const { Cell::new(0) };
    /// When set, `print` appends here and not to standard output.
    static CAPTURED: RefCell<Option<String>> = const { RefCell::new(None) };
    /// When set, and nothing is being captured, `print` hands its text here
    /// as it is printed: an editor's Swank connection shows it at once.
    static SINK: RefCell<Option<OutputSink>> = const { RefCell::new(None) };
    /// When set, `input()` asks it for a line: an editor's Swank connection asks its user.
    static INPUT: RefCell<Option<InputSource>> = const { RefCell::new(None) };
    /// What this thread is stepping to, and how many frames it had then: see `step`.
    static STEPPING: Cell<Option<(Step, usize)>> = const { Cell::new(None) };
    /// How many `try`s this thread is inside. While it is more than 0 an error
    /// goes to the `try`, so it does not stop at the break prompt.
    static TRYING: Cell<u32> = const { Cell::new(0) };
}

/// Report an error from the place it happened. Every frame is still there, so
/// this is where the backtrace is taken and where the break prompt runs.
/// Returns the marker that makes compiled code unwind, or the value that the
/// break prompt gave to continue with.
pub fn raise(mut error: Raised) -> Value {
    let mut frames = live_frames();
    // The function that an `extern fn` becomes has no place of its own: an
    // error in what it was given is at the call.
    if unpack(error.at).1.line == 0 && frames.len() > 1 && unpack(frames[0].at).1.line == 0 {
        frames.remove(0);
    }
    if !error.interrupted && error.elsewhere.is_none() {
        match frames.first_mut() {
            // An error found by code that does not know where it is, such as a
            // built-in, happened at the call its caller was making.
            Some(top) if unpack(error.at).1.line == 0 => error.at = top.at,
            Some(top) => top.at = error.at,
            None => {}
        }
    }
    if !error.interrupted {
        error.trace = error.elsewhere.take().unwrap_or_default();
        error.trace.extend(frames.iter().map(|f| (f.info.name.clone(), f.at)));
        // The handler is taken while it runs, so an error at the break prompt does not break again.
        let handler = if TRYING.get() == 0 { BREAK.with(|b| b.borrow_mut().take()) } else { None };
        if let Some(mut handler) = handler {
            let answer = handler(&error, &frames);
            BREAK.with(|b| *b.borrow_mut() = Some(handler));
            error.broke = true;
            if let (Some(v), false) = (answer, error.fatal) {
                return v;
            }
        }
    }
    LAST_ERROR.with(|e| *e.borrow_mut() = Some(error));
    Value { tag: ERROR, bits: 0 }
}

/// Install this thread's break prompt, or remove it. Without one an error unwinds and is reported.
/// The function `while_waiting` was given: called while the program waits
/// for the programmer.
fn waiting_hook() -> &'static Global {
    static HOOK: std::sync::OnceLock<&'static Global> = std::sync::OnceLock::new();
    HOOK.get_or_init(|| Global::new("while_waiting"))
}

/// Whether there is something to call while waiting.
pub fn has_waiting_hook() -> bool {
    !waiting_hook().cell.load(std::sync::atomic::Ordering::Acquire).is_null()
}

/// Call what `while_waiting` was given. The caller has entered an
/// evaluation. An error in it is dropped, and does not stop at a break
/// prompt: this runs under a prompt already.
pub fn call_waiting_hook() {
    let at = waiting_hook().cell.load(std::sync::atomic::Ordering::Acquire);
    if at.is_null() {
        return;
    }
    let f = unsafe { *at };
    let handler = BREAK.with(|b| b.borrow_mut().take());
    if call(f, &[]).tag == ERROR {
        take_error();
    }
    BREAK.with(|b| *b.borrow_mut() = handler);
}

unsafe extern "C" fn builtin_while_waiting(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let f = *argv;
    let cell = match f.tag {
        NONE => std::ptr::null_mut(),
        FN => Box::into_raw(Box::new(f)),
        _ => return unusable("while_waiting", "a function of no arguments, or none", f),
    };
    waiting_hook().cell.store(cell, std::sync::atomic::Ordering::Release);
    Value::NONE
}

pub fn set_break_handler(handler: Option<BreakHandler>) {
    BREAK.with(|b| *b.borrow_mut() = handler);
}

// Frames
//
// A compiled function links a record into its thread's list on entry and
// unlinks it on return (see "How the debugger sees a frame" in the design).

pub struct LocalInfo {
    pub name: String,
    pub ty: Ty,
    /// The slot holds a pointer to the value on the heap, as an `any`.
    pub boxed: bool,
}

/// What is known about a function when it is compiled.
pub struct FrameInfo {
    pub name: String,
    pub module: String,
    /// Filled in while the function is compiled; a local's index is its place in `FrameRecord::slots`.
    pub locals: Mutex<Vec<LocalInfo>>,
    /// The name of a function defined with `fn name`, which `,restart` calls again.
    pub again: Option<&'static Global>,
    /// Whether the function was compiled to keep its locals for the break prompt.
    pub kept: bool,
}

/// On the stack of a running function. Compiled code writes it by offset.
#[repr(C)]
pub struct FrameRecord {
    prev: *mut FrameRecord,
    pad0: crate::value::Pad,
    info: *const FrameInfo,
    pad1: crate::value::Pad,
    /// Where the function is: stored before each call it makes.
    at: u64,
    /// The address of each local's stack slot, or null before the local is declared.
    slots: *const *mut u8,
    pad3: crate::value::Pad,
    /// The values the function may still need, for the collector. A slot that
    /// has not been written yet holds whatever was on the stack.
    nroots: u64,
    roots: *const Value,
}

const _: () = assert!(std::mem::offset_of!(FrameRecord, at) == 16 && std::mem::offset_of!(FrameRecord, nroots) == 32 && std::mem::offset_of!(FrameRecord, roots) == 40);

/// The address of this thread's list head, for the collector.
pub fn frames_head() -> *const Cell<*mut FrameRecord> {
    FRAMES.with(|f| f as *const Cell<*mut FrameRecord>)
}

/// Every root slot of a list of frames. The thread that owns them must be stopped.
pub fn frame_roots(mut record: *mut FrameRecord, mut f: impl FnMut(Value)) {
    while !record.is_null() {
        let r = unsafe { &*record };
        for i in 0..r.nroots as usize {
            f(unsafe { std::ptr::read_unaligned(r.roots.add(i)) });
        }
        record = r.prev;
    }
}

/// The address of this thread's list head, for a function to link its record.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_frames() -> Value {
    Value { tag: NONE, bits: FRAMES.with(|f| f.as_ptr()) as u64 }
}

pub struct LiveFrame {
    pub info: &'static FrameInfo,
    pub at: u64,
    record: *mut FrameRecord,
}

pub struct LiveLocal {
    pub name: String,
    pub ty: Ty,
    pub boxed: bool,
    /// The address of the stack slot.
    pub slot: u64,
}

impl LiveFrame {
    /// Make the error that is being unwound call this frame's function again,
    /// in its current definition, with the arguments it was given, when it gets here.
    pub fn restart(&self) {
        RESTART.with(|r| r.set(self.record));
    }
}

/// Whether the error being unwound is to call the function of `record` again;
/// if it is, the error is forgotten.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_restart_wanted(record: u64) -> Value {
    let wanted = RESTART.with(|r| r.get()) as u64 == record && record != 0;
    if wanted {
        RESTART.with(|r| r.set(std::ptr::null_mut()));
        LAST_ERROR.with(|e| e.borrow_mut().take());
    }
    // Compiled code takes every result as a value, and reads this one's bits.
    Value { tag: NONE, bits: wanted as u64 }
}

/// Call the function a name holds now, for `,restart`.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_again(global: u64, argc: u64, argv: *const Value) -> Value {
    let global = unsafe { &*(global as *const Global) };
    match global.get() {
        Some(f) if f.tag == FN => call(f, unsafe { args(argc, argv) }),
        _ => fail(format!("`{}` is no longer defined, so it cannot be called again", global.name), 0, Some("define it again at the break prompt before `,restart`")),
    }
}

/// The frames of this thread, innermost first.
pub fn live_frames() -> Vec<LiveFrame> {
    let mut frames = Vec::new();
    let mut record = FRAMES.with(|f| f.get());
    while !record.is_null() {
        let r = unsafe { &*record };
        frames.push(LiveFrame { info: unsafe { &*r.info }, at: r.at, record });
        record = r.prev;
    }
    frames
}

impl LiveFrame {
    /// The locals declared so far. Where a name was declared twice, the later one.
    pub fn locals(&self) -> Vec<LiveLocal> {
        let slots = unsafe { (*self.record).slots };
        let mut out: Vec<LiveLocal> = Vec::new();
        if slots.is_null() {
            return out;
        }
        let infos = self.info.locals.lock().unwrap_or_else(|e| e.into_inner());
        for (i, info) in infos.iter().enumerate() {
            let slot = unsafe { *slots.add(i) };
            if !slot.is_null() {
                out.retain(|l| l.name != info.name);
                out.push(LiveLocal { name: info.name.clone(), ty: info.ty, boxed: info.boxed, slot: slot as u64 });
            }
        }
        out
    }
}

impl LiveLocal {
    pub fn value(&self) -> Value {
        let slot = self.slot as *const u8;
        unsafe {
            if self.boxed {
                return **(slot as *const *const Value);
            }
            match self.ty {
                Ty::Any | Ty::Or(_) | Ty::Fn(_) => *(slot as *const Value),
                Ty::Bool => Value::bool(*slot & 1 != 0),
                ty if ty.floats() > 0 => Value::floats(ty.tag(), std::slice::from_raw_parts(slot as *const f32, ty.floats() as usize)),
                ty => ty.value_from(*(slot as *const u64)),
            }
        }
    }
}

pub(crate) fn fail(msg: String, at: u64, hint: Option<&str>) -> Value {
    raise(Raised { msg, at: at & POSITION, hint: hint.map(str::to_string), ..Raised::default() })
}

pub fn take_error() -> Raised {
    LAST_ERROR.with(|e| e.borrow_mut().take()).unwrap_or_else(|| Raised { msg: "an error was lost".into(), ..Raised::default() })
}

// Safe points and interrupts

/// Non-zero asks every thread to call `rhom_safepoint` at its next safe
/// point: a function entry or a loop back-edge. Bit 0 is an interrupt and
/// bit 1 (`gc::COLLECT`) a collection.
#[export_name = "rhom_safepoint_flag"]
pub static SAFEPOINT: AtomicU32 = AtomicU32::new(0);
const INTERRUPT: u32 = 1;
/// Some thread is stepping: see `step`. Bit 1 is `gc::COLLECT`.
const STEP: u32 = 4;
/// How many threads are stepping; the flag is lowered when none is.
static STEPPERS: AtomicU32 = AtomicU32::new(0);

/// Where a step stops: at the next safe point (a function entered, a
/// loop's next turn); at the next one in this function or a caller, so a
/// call is stepped over; or at the next one in a caller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    Into,
    Over,
    Out,
}

/// Stop this thread at a step, `depth` being how many of its frames
/// there were where it was asked for: the break that asked goes on, and
/// the break comes back at the step's safe point.
pub fn step(mode: Step, depth: usize) {
    if STEPPING.replace(Some((mode, depth))).is_none() {
        STEPPERS.fetch_add(1, Ordering::AcqRel);
    }
    SAFEPOINT.fetch_or(STEP, Ordering::AcqRel);
}

/// This thread steps no more.
fn stop_stepping() {
    if STEPPING.take().is_some() && STEPPERS.fetch_sub(1, Ordering::AcqRel) == 1 {
        SAFEPOINT.fetch_and(!STEP, Ordering::AcqRel);
    }
}

/// The break handler, for a stop that is not an error: an interrupt or a
/// step. The code goes on when the handler gives a value; when it gives
/// none, or there is no handler, the evaluation is given up as interrupted.
fn pause(msg: &str) -> Value {
    let frames = live_frames();
    let mut stop = Raised {
        msg: msg.to_string(),
        at: frames.first().map_or(0, |f| f.at),
        interrupted: true,
        paused: true,
        fatal: true,
        trace: frames.iter().map(|f| (f.info.name.clone(), f.at)).collect(),
        ..Raised::default()
    };
    let handler = if TRYING.get() == 0 { BREAK.with(|b| b.borrow_mut().take()) } else { None };
    if let Some(mut handler) = handler {
        let answer = handler(&stop, &frames);
        BREAK.with(|b| *b.borrow_mut() = Some(handler));
        if answer.is_some() {
            return Value::NONE;
        }
        stop.broke = true;
    }
    // Given up: reported as an interrupt always was, with no place of its own.
    let given_up = Raised { msg: "interrupted".into(), interrupted: true, fatal: true, broke: stop.broke, ..Raised::default() };
    LAST_ERROR.with(|e| *e.borrow_mut() = Some(given_up));
    Value { tag: ERROR, bits: 0 }
}

// An interrupt stops every evaluation that is running when it is requested,
// and no later one. Each interrupt starts a new epoch; an evaluation that
// began in an earlier epoch stops at its next safe point.
static EPOCH: AtomicU64 = AtomicU64::new(0);
/// Evaluations now running.
static RUNNING: AtomicU32 = AtomicU32::new(0);
/// Evaluations still to notice the latest interrupt. When it reaches zero the flag is lowered.
static UNNOTICED: AtomicU32 = AtomicU32::new(0);

/// Whether this is the only evaluation: no other thread runs code, and no
/// function is stopped at a break prompt, so no code is in the middle of using a value.
pub fn alone() -> bool {
    DEPTH.get() == 1 && RUNNING.load(Ordering::Acquire) == 1
}

/// Stop all running evaluations. Only touches atomics, so a signal handler may call it.
pub fn interrupt() {
    let running = RUNNING.load(Ordering::Acquire);
    if running > 0 {
        EPOCH.fetch_add(1, Ordering::AcqRel);
        UNNOTICED.store(running, Ordering::Release);
        SAFEPOINT.fetch_or(INTERRUPT, Ordering::AcqRel);
    }
}

/// Whether this thread's evaluation began before the latest interrupt. Asking counts as noticing.
fn interrupted() -> bool {
    let now = EPOCH.load(Ordering::Acquire);
    if BEGAN.get() == now {
        return false;
    }
    BEGAN.set(now);
    let left = UNNOTICED.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| Some(n.saturating_sub(1)));
    if left.is_ok_and(|before| before <= 1) {
        SAFEPOINT.fetch_and(!INTERRUPT, Ordering::AcqRel);
    }
    true
}

pub type Operators = HashMap<String, &'static Generic>;

/// What an evaluation puts back when it ends.
pub struct Evaluation {
    frames: *mut FrameRecord,
    operators: *const Operators,
    /// This evaluation made the thread one that the collector waits for.
    activated: bool,
}

/// Called around the run of each top-level form. An evaluation may be nested
/// in another, at a break prompt; it then starts with no frames of its own.
pub fn enter_eval(operators: *const Operators) -> Evaluation {
    let activated = gc::activate();
    let saved = Evaluation { frames: FRAMES.replace(std::ptr::null_mut()), operators: OPERATORS.replace(operators), activated };
    // The frames of the evaluation around this one still hold values.
    gc::suspend(saved.frames);
    if DEPTH.get() == 0 {
        TRYING.set(0);
        RESTART.with(|r| r.set(std::ptr::null_mut()));
        BEGAN.set(EPOCH.load(Ordering::Acquire));
        RUNNING.fetch_add(1, Ordering::AcqRel);
    }
    DEPTH.set(DEPTH.get() + 1);
    saved
}

pub fn leave_eval(saved: Evaluation) {
    FRAMES.set(saved.frames);
    gc::resume();
    OPERATORS.set(saved.operators);
    DEPTH.set(DEPTH.get() - 1);
    if DEPTH.get() == 0 {
        RUNNING.fetch_sub(1, Ordering::AcqRel);
        interrupted();
        stop_stepping();
    }
    if saved.activated {
        gc::deactivate();
    }
}

/// Whether this thread is inside an evaluation.
pub fn evaluating() -> bool {
    DEPTH.get() > 0
}

/// The operators of the image this thread is evaluating in, for a thread it starts.
pub fn operators() -> *const Operators {
    OPERATORS.get()
}

/// Whether this thread's evaluation has been interrupted; a blocked operation asks while it waits.
pub fn stop_requested() -> Option<Value> {
    (SAFEPOINT.load(Ordering::Acquire) & INTERRUPT != 0 && interrupted())
        .then(|| raise(Raised { msg: "interrupted".into(), interrupted: true, fatal: true, ..Raised::default() }))
}

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_safepoint() -> Value {
    gc::safepoint();
    let flags = SAFEPOINT.load(Ordering::Acquire);
    if flags & INTERRUPT != 0 && interrupted() {
        stop_stepping();
        return pause("interrupted");
    }
    if flags & STEP != 0 {
        if let Some((mode, depth)) = STEPPING.get() {
            let now = live_frames().len();
            let reached = match mode {
                Step::Into => true,
                Step::Over => now <= depth,
                Step::Out => now < depth,
            };
            if reached {
                stop_stepping();
                return pause("step");
            }
        }
    }
    Value::NONE
}

/// Collect what this thread prints from now on, for a client that cannot see standard output.
pub fn capture_output() {
    CAPTURED.with(|c| *c.borrow_mut() = Some(String::new()));
}

/// Send what this thread prints to `sink` as it is printed, or (with
/// `None`) to standard output again.
pub fn set_output_sink(sink: Option<OutputSink>) {
    SINK.with(|s| *s.borrow_mut() = sink);
}

/// Read this thread's `input()` lines from `source`, or (with `None`) from
/// standard input again.
pub fn set_input_source(source: Option<InputSource>) {
    INPUT.with(|i| *i.borrow_mut() = source);
}

/// A line from this thread's input source, given the prompt: `None` when
/// there is no source; `Some(None)` when it has no more lines.
pub fn read_from_source(prompt: &str) -> Option<Option<String>> {
    let mut source = INPUT.with(|i| i.borrow_mut().take())?;
    let line = source(prompt);
    INPUT.with(|i| *i.borrow_mut() = Some(source));
    Some(line)
}

/// Stop collecting, and return what was printed.
pub fn take_output() -> String {
    CAPTURED.with(|c| c.borrow_mut().take()).unwrap_or_default()
}

// Operators

fn numbers(a: Value, b: Value) -> Option<(f64, f64)> {
    let num = |v: Value| match v.tag {
        INT => Some(v.bits as i64 as f64),
        FLOAT => Some(f64::from_bits(v.bits)),
        _ => None,
    };
    Some((num(a)?, num(b)?))
}

pub fn equal(a: Value, b: Value) -> bool {
    // Pairs still to compare, not calls within calls: two linked lists are as deep as they are long.
    let mut work = vec![(a, b)];
    // Pairs of arrays and maps already taken up, so that one that holds itself is not compared for ever.
    let mut met = std::collections::HashSet::new();
    while let Some((a, b)) = work.pop() {
        let same = match (a.tag, b.tag) {
            (INT, INT) | (BOOL, BOOL) | (CHAR, CHAR) | (FN, FN) => a.bits == b.bits,
            (NONE, NONE) => true,
            (PTR, PTR) | (THREAD, THREAD) | (CHANNEL, CHANNEL) | (MUTEX, MUTEX) => a.bits == b.bits,
            // The null pointer is C's `none`.
            (PTR, NONE) | (NONE, PTR) => a.bits == b.bits,
            (STR, STR) => a.as_str() == b.as_str(),
            (TUPLE, TUPLE) => {
                let (x, y) = (a.as_tuple(), b.as_tuple());
                work.extend(x.iter().copied().zip(y.iter().copied()).rev());
                x.len() == y.len()
            }
            (STRUCT, STRUCT) => {
                let alike = std::ptr::eq(a.as_struct().def, b.as_struct().def);
                if alike {
                    work.extend(a.fields().into_iter().zip(b.fields()).rev());
                }
                alike
            }
            (VEC2..=MAT4, _) => a.tag == b.tag && a.as_floats() == b.as_floats(),
            (ARRAY, ARRAY) | (MAP, MAP) if !met.insert((a.bits, b.bits)) => true,
            (ARRAY, ARRAY) => {
                let (x, y) = (a.as_array(), b.as_array());
                if x.len == y.len {
                    work.extend((0..x.len as usize).rev().map(|i| (x.get(i), y.get(i))));
                }
                x.len == y.len
            }
            (IMAGE, IMAGE) => a.bits == b.bits,
            // Two maps are equal when they have the same keys, each with an equal value.
            (MAP, MAP) => {
                let (x, y) = (a.as_map(), b.as_map());
                x.entries.len() == y.entries.len()
                    && x.entries.iter().all(|(k, v)| match y.get(*k) {
                        Some(w) => {
                            work.push((*v, w));
                            true
                        }
                        None => false,
                    })
            }
            _ => numbers(a, b).is_some_and(|(x, y)| x == y),
        };
        if !same {
            return false;
        }
    }
    true
}

/// The message and hint for an operator that has no definition for these
/// types. The compiler uses it too, when it knows the types in advance.
pub fn no_binary(op: &str, a: Kind, b: Kind) -> (String, Option<String>) {
    let same = a.tag == b.tag && (!a.is_struct() || std::ptr::eq(a.def.unwrap(), b.def.unwrap()));
    let msg = if same {
        let two = match a.tag {
            NONE => "`none` values".to_string(),
            BOOL => "bools".into(),
            INT => "ints".into(),
            FLOAT => "floats".into(),
            STR => "strs".into(),
            CHAR => "chars".into(),
            FN => "functions".into(),
            TUPLE => "tuples".into(),
            ARRAY => "arrays".into(),
            _ => format!("{}s", a.name()),
        };
        format!("`{op}` is not defined for two {two}")
    } else {
        format!("`{op}` is not defined for {} and {}", a.a(), b.a())
    };
    let either = |tag| a.tag == tag || b.tag == tag;
    let hint = if matches!(op, "==" | "!=") && either(CHAR) && either(STR) {
        "a char is written in single quotes, as in `c == 'a'`; `str(c)` makes a str of a char, and `s[0]` is the first char of a str".to_string()
    } else if op == "+" && either(CHAR) && (either(STR) || a.tag == b.tag) {
        "to join chars and strs use `++`; `c + 1` is the char after c".into()
    } else if either(CHAR) && !either(STR) && !either(NONE) && op != "++" {
        "a char can be compared with a char, and moved by an int: `c + 1`; `c - '0'` is the value of a digit, and `ord(c)` the char's number".into()
    } else if op == "+" && a.tag == STR && b.tag == STR {
        "to join two strings use `++`".to_string()
    } else if op == "+" && either(STR) {
        "to join text use `++`, and turn the other value into text with `str(...)`".into()
    } else if op == "++" && either(ARRAY) {
        "`++` joins two arrays; to add one value to an array use `push(array, value)`".into()
    } else if op == "++" && !either(STR) && !either(CHAR) {
        "`++` joins strs and arrays; to add one to a number write `x += 1` (a line that ends with `++` carries on to the next)".into()
    } else if op == "++" {
        "`++` joins two strings; turn the other value into text with `str(...)`".into()
    } else if BITWISE.contains(&op) && a.tag == BOOL && b.tag == BOOL {
        "for bools use `&&` and `||`; `^` of two bools is `a != b`".into()
    } else if BITWISE.contains(&op) {
        "bit operators work on ints; `int(...)` makes an int from a float, dropping the part after the point".into()
    } else if either(NONE) {
        "one side is `none`: perhaps a map has no such key, a function ended without giving a value, or an `if` has no `else`".into()
    } else if either(ARRAY) {
        "arithmetic does not work on a whole array; go through it with `for`, or use `map`".into()
    } else if a.is_floats() || b.is_floats() {
        match (a.tag, b.tag) {
            _ if matches!(op, "<" | "<=" | ">" | ">=") => "vectors have no order; compare their lengths, or one part: `a.x < b.x`".into(),
            (VEC2..=VEC4, VEC2..=VEC4) => "the two vectors must have the same number of parts".into(),
            (MAT2..=MAT4, VEC2..=VEC4) => "a matrix multiplies a vector with as many parts as the matrix has columns".into(),
            (VEC2..=VEC4, MAT2..=MAT4) => "write the matrix on the left: `m * v`".into(),
            _ => "a vector works with another of its size, or with a number, which is used for every part".into(),
        }
    } else if either(STRUCT) {
        format!("an operator is a function, so you can define it for your type: `fn {op}(a: {}, b: {}) {{ ... }}`", a.name(), b.name())
    } else if either(FN) {
        "one side is a function itself; to use its result, call it: `name(...)`".into()
    } else if either(STR) {
        "a str is text, not a number; `int(...)` or `float(...)` reads a number from text".into()
    } else if either(BOOL) {
        "a bool is `true` or `false` and cannot be used as a number".into()
    } else if either(TUPLE) {
        "take the tuple apart first: `let (a, b) = pair`".into()
    } else {
        return (msg, None);
    };
    (msg, Some(hint))
}

pub fn no_unary(op: &str, kind: Kind) -> (String, Option<String>) {
    let hint = match (op, kind.tag) {
        (_, STRUCT) => Some(format!("an operator is a function, so you can define it for your type: `fn {op}(a: {}) {{ ... }}`", kind.name())),
        ("!", INT | FLOAT) => Some("`!` works on a bool; to test a number compare it: `n == 0`".into()),
        ("!", NONE) => Some("to test for `none` write `x == none`".into()),
        ("!", VEC2..=MAT4) => Some("`!` works on a bool".into()),
        ("-", ARRAY) => Some("arithmetic does not work on a whole array; go through it with `for`, or use `map`".into()),
        (_, CHAR) => Some("`ord(c)` is a char's number, which arithmetic works on; `c + 1` is the char after c".into()),
        ("-", STR) => Some("a str is text, not a number; `int(...)` or `float(...)` reads a number from text".into()),
        _ => None,
    };
    (format!("`{op}` is not defined for {}", kind.a()), hint)
}

/// `op_at` is the operator's index in `BINARY_OPS` in the top 8 bits, over the packed position.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_binary(op_at: u64, a: Value, b: Value) -> Value {
    let op = BINARY_OPS[(op_at >> 56) as usize];
    let undefined = || {
        let (msg, hint) = no_binary(op, Kind::of(a), Kind::of(b));
        fail(msg, op_at, hint.as_deref())
    };
    // For a struct the operator is whatever the program has defined. Without a
    // definition, two structs are still equal when their fields are.
    if a.tag == STRUCT || b.tag == STRUCT {
        if let Some(v) = user_operator(op, &[a, b]) {
            return v;
        }
        return match op {
            "==" => Value::bool(equal(a, b)),
            "!=" => match user_operator("==", &[a, b]) {
                Some(v) if v.tag == BOOL => Value::bool(v.bits == 0),
                Some(v) => v,
                None => Value::bool(!equal(a, b)),
            },
            _ => undefined(),
        };
    }
    match op {
        // A char and a str are never equal, which is said rather than answered with false.
        "==" | "!=" if matches!((a.tag, b.tag), (CHAR, STR) | (STR, CHAR)) => return undefined(),
        "==" => return Value::bool(equal(a, b)),
        "!=" => return Value::bool(!equal(a, b)),
        "++" => {
            return match (a.tag, b.tag) {
                (STR, STR) => Value::str(format!("{}{}", a.as_str(), b.as_str())),
                (STR, CHAR) => Value::str(format!("{}{}", a.as_str(), b.as_char())),
                (CHAR, STR) => Value::str(format!("{}{}", a.as_char(), b.as_str())),
                (CHAR, CHAR) => Value::str(format!("{}{}", a.as_char(), b.as_char())),
                _ => graphics::concat_arrays(a, b).unwrap_or_else(undefined),
            }
        }
        _ => {}
    }
    if a.is_floats() || b.is_floats() {
        return graphics::binary(op, a, b).unwrap_or_else(undefined);
    }
    if a.tag == CHAR || b.tag == CHAR {
        return char_binary(op, a, b, op_at).unwrap_or_else(undefined);
    }
    if let (STR, STR, "<" | "<=" | ">" | ">=") = (a.tag, b.tag, op) {
        let (x, y) = (a.as_str(), b.as_str());
        return Value::bool(match op {
            "<" => x < y,
            "<=" => x <= y,
            ">" => x > y,
            _ => x >= y,
        });
    }
    if let (INT, INT) = (a.tag, b.tag) {
        let (x, y) = (a.bits as i64, b.bits as i64);
        if matches!(op, "/" | "%") && y == 0 {
            return rhom_division_by_zero(op_at);
        }
        if matches!(op, "<<" | ">>" | ">>>") && !(0..64).contains(&y) {
            return rhom_bad_shift(y as u64, op_at);
        }
        return match op {
            "&" => Value::int(x & y),
            "|" => Value::int(x | y),
            "^" => Value::int(x ^ y),
            "<<" => Value::int(x << y),
            ">>" => Value::int(x >> y),
            ">>>" => Value::int(((x as u64) >> y) as i64),
            "+" => x.checked_add(y).map_or_else(|| rhom_int_overflow(x as u64, y as u64, op_at & ((1 << 56) - 1)), Value::int),
            "-" => x.checked_sub(y).map_or_else(|| rhom_int_overflow(x as u64, y as u64, (1 << 56) | (op_at & ((1 << 56) - 1))), Value::int),
            "*" => x.checked_mul(y).map_or_else(|| rhom_int_overflow(x as u64, y as u64, (2 << 56) | (op_at & ((1 << 56) - 1))), Value::int),
            "/" => Value::int(x.wrapping_div(y)),
            "%" => Value::int(x.wrapping_rem(y)),
            "<" => Value::bool(x < y),
            "<=" => Value::bool(x <= y),
            ">" => Value::bool(x > y),
            _ => Value::bool(x >= y),
        };
    }
    // An int meeting a float is converted to float. Bits are an int's only.
    let Some((x, y)) = numbers(a, b).filter(|_| !BITWISE.contains(&op)) else { return undefined() };
    match op {
        "+" => Value::float(x + y),
        "-" => Value::float(x - y),
        "*" => Value::float(x * y),
        "/" => Value::float(x / y),
        "%" => Value::float(x % y),
        "<" => Value::bool(x < y),
        "<=" => Value::bool(x <= y),
        ">" => Value::bool(x > y),
        _ => Value::bool(x >= y),
    }
}

/// An operator with a char on one side: two chars are compared, or taken
/// apart to give the distance between them; a char is moved by an int.
fn char_binary(op: &str, a: Value, b: Value, op_at: u64) -> Option<Value> {
    let moved = |c: Value, by: i64| {
        let code = (c.bits as i64).checked_add(by);
        Some(match code.and_then(|n| u32::try_from(n).ok()).and_then(char::from_u32) {
            Some(c) => Value::char(c),
            None => fail(
                format!("{} moved by {by} is not a character", c.repr()),
                op_at,
                Some("characters are numbered from 0 to 1114111; `ord(c)` gives a char's number"),
            ),
        })
    };
    match (a.tag, b.tag, op) {
        (CHAR, CHAR, "<") => Some(Value::bool(a.bits < b.bits)),
        (CHAR, CHAR, "<=") => Some(Value::bool(a.bits <= b.bits)),
        (CHAR, CHAR, ">") => Some(Value::bool(a.bits > b.bits)),
        (CHAR, CHAR, ">=") => Some(Value::bool(a.bits >= b.bits)),
        (CHAR, CHAR, "-") => Some(Value::int(a.bits as i64 - b.bits as i64)),
        (CHAR, INT, "+") => moved(a, b.bits as i64),
        (INT, CHAR, "+") => moved(b, a.bits as i64),
        (CHAR, INT, "-") => moved(a, (b.bits as i64).checked_neg()?),
        _ => None,
    }
}

/// The operators on the bits of ints.
pub const BITWISE: [&str; 6] = ["&", "|", "^", "<<", ">>", ">>>"];

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_bad_shift(by: u64, at: u64) -> Value {
    fail(
        format!("an int has 64 bits, so it can be shifted by 0 to 63 places, but this is {}", by as i64),
        at,
        Some("check the number on the right of the shift"),
    )
}

/// An int's arithmetic gave a number too big for 64 bits. The top byte of
/// `op_at` says which: 0 for `+`, 1 for `-`, 2 for `*`, 3 for negating y.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_int_overflow(x: u64, y: u64, op_at: u64) -> Value {
    let (x, y) = (x as i64, y as i64);
    let sum = match op_at >> 56 {
        0 => format!("{x} + {y}"),
        1 => format!("{x} - {y}"),
        2 => format!("{x} * {y}"),
        _ => format!("-({y})"),
    };
    fail(
        format!("{sum} does not fit in an int"),
        op_at & ((1 << 56) - 1),
        Some("an int holds whole numbers from -9223372036854775808 to 9223372036854775807; for bigger numbers use floats, as in `float(a) * b`"),
    )
}

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_division_by_zero(at: u64) -> Value {
    fail("an int cannot be divided by zero".into(), at, Some("check that the number on the right is not 0 before dividing"))
}

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_unary(op_at: u64, v: Value) -> Value {
    let op = UNARY_OPS[(op_at >> 56) as usize];
    if v.tag == STRUCT {
        if let Some(result) = user_operator(op, &[v]) {
            return result;
        }
    }
    match (op, v.tag) {
        ("-", INT) => (v.bits as i64).checked_neg().map_or_else(|| rhom_int_overflow(0, v.bits, (3 << 56) | (op_at & ((1 << 56) - 1))), Value::int),
        ("-", FLOAT) => Value::float(-f64::from_bits(v.bits)),
        ("-", VEC2..=MAT4) => graphics::negate(v),
        ("!", BOOL) => Value::bool(v.bits == 0),
        _ => {
            let (msg, hint) = no_unary(op, Kind::of(v));
            fail(msg, op_at, hint.as_deref())
        }
    }
}

// Other helpers for compiled code

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_global_set(global: *const Global, v: Value) -> Value {
    unsafe { &*global }.set(v);
    Value::NONE
}

/// `x = v` for a global: v must fit the type that `var x: T` declares now.
/// An int given to a float is converted.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_global_assign(global: *const Global, v: Value, at: u64) -> Value {
    let global = unsafe { &*global };
    let v = match global.declared() {
        Some(ty) if ty.fit_value(v).is_none() => return wrong_type(v, &format!("`{}`", global.name), ty.kind(), at),
        Some(Ty::Float) if v.tag == INT => Value::float(v.bits as i64 as f64),
        Some(Ty::Or(Ty::Float)) if v.tag == INT => Value::float(v.bits as i64 as f64),
        _ => v,
    };
    global.set(v);
    Value::NONE
}

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_unbound(global: *const Global, at: u64) -> Value {
    let name = unsafe { &*global }.name.clone();
    raise(Raised { msg: format!("`{name}` is not defined"), at, unbound: Some(name), ..Raised::default() })
}

/// `x.f(y)` where no function `f` was known when the code was compiled:
/// `f(x, y)` if there is one now, or else the function in x's field `f`.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub unsafe extern "C" fn rhom_method(global: *const Global, argc: u64, argv: *const Value, at: u64) -> Value {
    let global = &*global;
    let args = std::slice::from_raw_parts(argv, argc as usize);
    if let Some(f) = global.get() {
        return if f.tag == FN { call(f, args) } else { rhom_not_callable(f, at) };
    }
    let x = args[0];
    if x.tag == STRUCT {
        if let Some(i) = x.as_struct().def.field(&global.name) {
            let f = x.fields()[i];
            return if f.tag == FN { call(f, &args[1..]) } else { rhom_not_callable(f, at) };
        }
    }
    // `s.chars()` for `s.chars`: a part that is read, not called.
    if crate::graphics::field(x, &global.name).is_ok_and(|found| found.is_some()) {
        let name = &global.name;
        return fail(format!("`{name}` is a part of {} that is read, not a function", Kind::of(x).a()), at, Some(&format!("write `.{name}` without the brackets")));
    }
    rhom_unbound(global, at)
}

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_not_callable(v: Value, at: u64) -> Value {
    let hint = match v.tag {
        NONE => "the name holds `none`; check where it was given its value",
        _ => "only a function can be followed by `(...)`; check the name before the bracket",
    };
    fail(format!("this is {}, and only a function can be called", Kind::of(v).a()), at, Some(hint))
}

/// The message and hint for a condition that is not a bool. The compiler uses it too.
pub fn not_bool(kind: Kind) -> (String, &'static str) {
    let hint = match kind.tag {
        INT | FLOAT => "compare the number with something, for example `n != 0`",
        NONE => "to test for `none` write `x != none`",
        STR => "compare the text with something, for example `s != \"\"`",
        CHAR => "compare the char with something, for example `c == 'a'`",
        FN => "this is a function itself; to use its result, call it: `name(...)`",
        _ => "use a comparison such as `==` or `<`, which gives true or false",
    };
    (format!("a condition must be true or false, but this is {}", kind.a()), hint)
}

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_not_bool(v: Value, at: u64) -> Value {
    let (msg, hint) = not_bool(Kind::of(v));
    fail(msg, at, Some(hint))
}

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_arity(closure: *const Closure, argc: u64, argv: *const Value) -> Value {
    let c = unsafe { &*closure };
    // Fewer values than parameters: the rest may have defaults.
    let f = Value { tag: FN, bits: closure as u64 };
    if let Some(case) = case_of(f).filter(|case| case.has_defaults() && (argc as usize) < case.params.len()) {
        let args = unsafe { args(argc, argv) };
        return call_named(case, f, args, &vec![None; args.len()], 0);
    }
    let name = if c.name.is_null() { None } else { Some(unsafe { &*c.name }.clone()) };
    let shown = name.as_ref().map_or("this function".to_string(), |n| format!("`{n}`"));
    let plural = |n: u64| if n == 1 { "" } else { "s" };
    raise(Raised {
        msg: format!("{shown} takes {} argument{}, but this call gives it {argc}", c.arity, plural(c.arity)),
        callee: name,
        ..Raised::default()
    })
}

/// A value of the wrong type where a type was declared. `what` names the
/// place, as in "parameter `r` of `area`"; `want_at` is the wanted type's tag
/// in the top 8 bits, over the packed position.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_expected(v: Value, what: *const String, want_at: u64) -> Value {
    wrong_type(v, unsafe { &*what }, Kind { tag: want_at >> 56, def: None, elem: None, maybe: false }, want_at & POSITION)
}

/// The same, where an array type was declared.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_expected_array(v: Value, what: *const String, ty: *const Ty, at: u64) -> Value {
    wrong_type(v, unsafe { &*what }, unsafe { *ty }.kind(), at)
}

/// The same, where a struct was declared.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_expected_struct(v: Value, what: *const String, def: *const StructDef, at: u64) -> Value {
    if let Some(done) = bring_over(v, unsafe { &*def }, unsafe { &*what }, at) {
        return done;
    }
    wrong_type(v, unsafe { &*what }, Kind { tag: STRUCT, def: Some(unsafe { &*def }), elem: None, maybe: false }, at)
}

/// A value made before its struct was defined again, where the new
/// definition is wanted: the value brought over, or the error saying why it cannot be.
fn bring_over(v: Value, want: &'static StructDef, what: &str, at: u64) -> Option<Value> {
    if !crate::migrate::upgradable(v, want) {
        return None;
    }
    Some(match crate::migrate::upgrade(v) {
        Ok(new) => new,
        Err(why) => {
            let what = what.split_once('\n').map_or(what, |(name, _)| name);
            let old = v.as_struct().def;
            let msg = format!("{what} must be {}, but this is a `{}` made before `{}` was defined again, and it cannot be brought over: {why}", Kind { tag: STRUCT, def: Some(want), elem: None, maybe: false }.a(), old.name, old.name);
            raise(Raised { msg, at: at & POSITION, hint: Some("give the field a default, as in `field: int = 0`, or make the value again".into()), ..Raised::default() })
        }
    })
}

fn wrong_type(v: Value, what: &str, want: Kind, at: u64) -> Value {
    let (msg, hint) = expected(what, want, Kind::of(v));
    let what = what.split_once('\n').map_or(what, |(name, _)| name);
    // "parameter `r` of `area`" names the function that was called.
    let callee = what.rsplit_once(" of `").map(|(_, name)| name.trim_end_matches('`').to_string());
    raise(Raised { msg, at, hint, callee, ..Raised::default() })
}

/// The same, where `Node?` was declared: a Node or none.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_expected_maybe(v: Value, what: *const String, def: *const StructDef, at: u64) -> Value {
    if let Some(done) = bring_over(v, unsafe { &*def }, unsafe { &*what }, at) {
        return done;
    }
    wrong_type(v, unsafe { &*what }, Kind { tag: STRUCT, def: Some(unsafe { &*def }), elem: None, maybe: true }, at)
}

/// A `Node?` that is none, where a `Node` is wanted: `what` names the place.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_was_none(what: *const String, def: *const StructDef, at: u64) -> Value {
    let what = unsafe { &*what };
    let def = unsafe { &*def };
    let what = what.split_once('\n').map_or(what.as_str(), |(name, _)| name);
    let msg = format!("{what} must be {}, but this is none", Kind { tag: STRUCT, def: Some(def), elem: None, maybe: false }.a());
    let hint = format!("a `{0}?` may be none; check it first, as in `if x != none {{ ... }}`, or declare the place `{0}?` too", def.name);
    let callee = what.rsplit_once(" of `").map(|(_, name)| name.trim_end_matches('`').to_string());
    raise(Raised { msg, at, hint: Some(hint), callee, ..Raised::default() })
}

/// Reading a field of a `Node?` that is none.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_none_field(name: *const String, def: *const StructDef, at: u64) -> Value {
    let (name, def) = unsafe { (&*name, &*def) };
    let msg = format!("this is none, not {}, so it has no field `{name}`", Kind { tag: STRUCT, def: Some(def), elem: None, maybe: false }.a());
    let hint = format!("it is a `{}?`, which may be none; check it first, as in `if x != none {{ ... }}`", def.name);
    raise(Raised { msg, at, hint: Some(hint), ..Raised::default() })
}

/// Whether a value is an instance of a struct, in `bits`.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_instance(v: Value, def: *const StructDef) -> Value {
    Value { tag: NONE, bits: (v.tag == STRUCT && unsafe { &*def }.admits(v.as_struct().def)) as u64 }
}

/// A value of the wrong type came back where compiled code relies on the
/// type: from `,return` at the break prompt, or from a user-defined operator.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_bad_substitute(v: Value, what: *const String, want: *const String) -> Value {
    let (what, want) = unsafe { (&*what, &*want) };
    raise(Raised { msg: format!("{what} must be {want}, but it is {}", Kind::of(v).a()), fatal: true, ..Raised::default() })
}

/// The message and hint for a value of one type where another was declared.
/// The compiler uses it too, when it knows the type in advance.
pub fn expected(what: &str, want: Kind, found: Kind) -> (String, Option<String>) {
    // A `var` whose type was taken from its first value comes with the line
    // it was declared on, after a line break: the hint is about that.
    if let Some((name, line)) = what.split_once('\n') {
        let fix = match (want.tag, found.tag) {
            (INT, FLOAT) => format!("start it as a float, as in `var {0} = 0.0`, or declare `var {0}: any = ...` if it is to hold any value", name.trim_matches('`')),
            _ => format!("declare `var {}: any = ...` if it is to hold any value", name.trim_matches('`')),
        };
        let hint = format!("{name} is {} because its first value, on line {line}, is one; {fix}", want.a());
        return (format!("{name} must be {}, but this is {}", want.a(), found.a()), Some(hint));
    }
    let stale = |kind: Kind| kind.def.is_some_and(|d| !d.current.load(Ordering::Acquire));
    let hint = match (want.tag, found.tag) {
        (STRUCT, STRUCT) if stale(want) => Some(format!(
            "`{0}` was defined again after the code here was compiled; send the definition of the function again, so that it uses the new `{0}`",
            want.name()
        )),
        (STRUCT, STRUCT) if stale(found) => Some(format!("`{0}` was defined again after this value was made; make the value again", found.name())),
        (_, NONE) => Some("the value is `none`: perhaps a map has no such key, a function ended without giving a value, or an `if` has no `else`".into()),
        (INT, FLOAT) => Some("a float is not turned into an int automatically; `int(...)` drops the part after the point".into()),
        (INT | FLOAT, STR) => Some("to read a number from text use `int(...)` or `float(...)`".into()),
        (INT, CHAR) => Some("`ord(c)` is a char's number, and `c - '0'` the value of a digit".into()),
        (CHAR, STR) => Some("a char is written in single quotes: `'a'`; `s[0]` is the first char of a str".into()),
        (CHAR, INT) => Some("`chr(n)` is the char with a number".into()),
        (STR, _) => Some("turn the value into text with `str(...)`".into()),
        (BOOL, INT | FLOAT) => Some("compare the number with something, for example `n != 0`".into()),
        (_, FN) => Some("this is a function itself; to use its result, call it: `name(...)`".into()),
        (STRUCT, _) if want.def.is_some_and(|d| d.enumeration) => Some(enum_made(want.def.unwrap()).1),
        (STRUCT, STRUCT) if found.def.is_some_and(|d| d.owner.get().is_some()) => {
            Some(format!("`{0}` is a kind of `{1}`, which is not a {2}", found.name(), found.def.unwrap().owner.get().unwrap().name, want.name()))
        }
        (STRUCT, _) => Some(format!("make one with `{}(...)`", want.name())),
        (ARRAY, ARRAY) if found.elem.is_some_and(|e| *e == Ty::Any) => Some(format!(
            "this array can hold values of any type; make it with `{0}()` and `push`, or `{0}(n, value)`, so that it holds only {1} values",
            want.name(),
            want.elem.map_or(String::new(), |e| e.name())
        )),
        (ARRAY, ARRAY) => Some("the two arrays hold different types of element".into()),
        (ARRAY, _) => Some("an array is written `[a, b, c]`".into()),
        (IMAGE, _) => Some("make one with `image(width, height)`".into()),
        (VEC2..=VEC4, INT | FLOAT) => Some(format!("make one with `{0}(...)`; `{0}(k)` gives every part the value k", want.name())),
        (VEC2..=VEC4, VEC2..=VEC4) => Some(format!("`{}(v)` cuts a longer vector short; add parts with `{0}(v, ...)`", want.name())),
        (VEC2..=MAT4, _) => Some(format!("make one with `{}(...)`", want.name())),
        (INT | FLOAT, VEC2..=VEC4) => Some("take one part of the vector, as in `v.x`, or its `length(v)`".into()),
        _ => None,
    };
    (format!("{what} must be {}, but this is {}", want.a(), found.a()), hint)
}

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_tuple(n: u64, items: *const Value) -> Value {
    Value::tuple(unsafe { std::slice::from_raw_parts(items, n as usize) }.to_vec())
}

/// For patterns: `bits` is a pointer to the items if `v` is a tuple of `n`, or 0.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_tuple_items(v: Value, n: u64) -> Value {
    let items = if v.tag == TUPLE && v.as_tuple().len() as u64 == n { v.as_tuple().as_ptr() as u64 } else { 0 };
    Value { tag: NONE, bits: items }
}

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_no_match(v: Value, at: u64) -> Value {
    raise(Raised {
        msg: format!("none of the patterns of this `match` fits the value {}", v.repr()),
        at,
        hint: Some("add a last arm `_ => ...` to say what happens for every other value".into()),
        fatal: true,
        ..Raised::default()
    })
}

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_no_fit(v: Value, at: u64) -> Value {
    let hint = match v.tag {
        TUPLE => "the pattern and the tuple must have the same number of parts, and any literal in the pattern must be equal",
        _ => "the pattern on the left takes a tuple apart, so the right side must be a tuple",
    };
    raise(Raised {
        msg: format!("the value {} does not fit the pattern on the left of `=`", v.repr()),
        at,
        hint: Some(hint.into()),
        fatal: true,
        ..Raised::default()
    })
}

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_closure(code: u64, arity: u64, name: *const String, ncaptures: u64, captures: *const Value, typed: u64, signature: u64) -> Value {
    let captures = unsafe { std::slice::from_raw_parts(captures, ncaptures as usize) }.to_vec();
    let closure = Closure::new(unsafe { crate::value::code_at(code) }, arity, name, typed as usize as *const (), signature);
    Value::closure(closure, captures)
}

/// Move a captured `var` to the heap; `bits` is the pointer.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_box(v: Value) -> Value {
    Value::boxed(v)
}

/// An id for a typed signature, such as "int,float->any". Two functions with
/// the same id have typed entries of the same machine type, so a caller
/// compiled against one may call the other. Ids start at 1.
pub fn signature_id(text: &str) -> u64 {
    static TABLE: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut table = TABLE.lock().unwrap_or_else(|e| e.into_inner());
    let at = table.iter().position(|s| s == text).unwrap_or_else(|| {
        table.push(text.to_string());
        table.len() - 1
    });
    at as u64 + 1
}

// Functions with several definitions

fn defined(cases: &[&'static Case]) -> Vec<&'static Case> {
    cases.iter().copied().filter(|c| c.cell.get().is_some()).collect()
}

/// The case for these arguments.
fn pick_case(cases: &[&'static Case], args: &[Value]) -> Choice {
    choose(&defined(cases), args.len(), |ty, i| match ty.fit_value(args[i]) {
        Some(fit) => Fit::Yes(fit),
        // A value made before its struct was defined again fits as well as a conversion; the case's entry brings it over.
        None => match ty {
            Ty::Struct(def) | Ty::Maybe(def) if crate::migrate::upgradable(args[i], def) => Fit::Yes(1),
            _ => Fit::No,
        },
    })
}

/// Call a function value.
pub fn call(f: Value, args: &[Value]) -> Value {
    let closure = f.as_closure();
    unsafe { (closure.code)(closure, args.len() as u64, args.as_ptr()) }
}

/// The types of some arguments, as a phrase: "(an int, a str)".
fn kinds(args: &[Value]) -> String {
    if args.is_empty() {
        return "no arguments".into();
    }
    format!("({})", args.iter().map(|v| Kind::of(*v).a()).collect::<Vec<_>>().join(", "))
}

fn ambiguous(name: &str, a: &Case, b: &Case, args: &[Value]) -> Value {
    fail(
        format!("two definitions of `{name}` fit {} equally well: `{}` and `{}`", kinds(args), a.heading, b.heading),
        0,
        Some("add a definition whose parameters have exactly these types"),
    )
}

/// What the cell of a function with several definitions holds: it chooses a
/// definition by the arguments. Its captures are the cases and the function.
unsafe extern "C" fn dispatch(c: *const Closure, argc: u64, argv: *const Value) -> Value {
    let cases = &*((*(*c).captures).bits as *const Vec<&'static Case>);
    let generic = &*((*(*c).captures.add(1)).bits as *const Generic);
    let args = args(argc, argv);
    match pick_case(cases, args) {
        Choice::One(case) => call(case.cell.get().unwrap(), args),
        Choice::Ambiguous(a, b) => ambiguous(&generic.name, a, b, args),
        _ => {
            let name = &generic.name;
            // A struct without its own definition, or a built-in type that can be indexed.
            if name == "[]" {
                return graphics::index(args);
            }
            if name == "[]=" {
                return graphics::index_set(args);
            }
            let right_count = defined(cases).iter().any(|c| c.variadic || c.params.len() == args.len());
            let msg = if right_count {
                format!("no definition of `{name}` takes {}", kinds(args))
            } else {
                format!("no definition of `{name}` takes {} argument{}", args.len(), if args.len() == 1 { "" } else { "s" })
            };
            raise(Raised { msg, callee: Some(name.clone()), ..Raised::default() })
        }
    }
}

pub fn dispatcher(generic: &'static Generic, cases: Vec<&'static Case>, stamp: u64) -> Value {
    let captures = vec![Value { tag: NONE, bits: leak(cases) as u64 }, Value { tag: NONE, bits: generic as *const Generic as u64 }];
    let closure = Closure::new(dispatch, VARIADIC, leak(generic.name.clone()), std::ptr::null(), stamp);
    Value::closure(closure, captures)
}

/// A stamp for a new set of definitions. These never collide with a `signature_id`.
pub fn fresh_stamp() -> u64 {
    STAMP.fetch_add(1, Ordering::AcqRel)
}

static STAMP: AtomicU64 = AtomicU64::new(1 << 40);

/// Make every stamp from now on at least `floor`: a built program's own
/// stamps must not be ones its code was compiled with.
pub fn stamps_from(floor: u64) {
    STAMP.fetch_max(floor, Ordering::AcqRel);
}

/// A `fn` definition has run: add its case to the function, or replace the
/// case with the same parameter types, and update the name's cell.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_define(case: *const Case, f: Value, defaults: *const Value) -> Value {
    let case: &'static Case = unsafe { &*case };
    let thunks = unsafe { std::slice::from_raw_parts(defaults, case.params.len()) }.to_vec();
    // A default is kept for as long as the image lives.
    thunks.iter().filter(|v| v.tag == FN).for_each(|v| crate::gc::pin(*v));
    *case.thunks.lock().unwrap_or_else(|e| e.into_inner()) = thunks;
    named(f, case);
    let generic = case.owner;
    let mut state = generic.state();
    case.cell.set(f);
    if case.replaces {
        state.cases.clear();
    }
    match state.cases.iter().position(|c| c.variadic == case.variadic && crate::types::same_params(&case.params, &c.params)) {
        Some(i) => state.cases[i] = case,
        None => state.cases.push(case),
    }
    if state.cases.len() == 1 && !generic.operator {
        generic.global.set(f);
        state.stamp = case.signature;
    } else {
        // The compiler's stamp holds if nothing else changed the function in between.
        state.stamp = if state.cases.len() == case.predicted.0 && case.predicted.1 != 0 { case.predicted.1 } else { fresh_stamp() };
        generic.global.set(dispatcher(generic, state.cases.clone(), state.stamp));
    }
    Value::NONE
}

/// The definition behind each function value that a `fn name(...)` made, by the value's address.
static DEFINED: Mutex<Option<HashMap<u64, usize>>> = Mutex::new(None);

/// Record the definition behind a function value, so that a call can name its values.
pub fn named(f: Value, case: &'static Case) {
    DEFINED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).insert(f.bits, case as *const Case as usize);
}

/// The definition of a function value, if the value is a function with one
/// definition, made with `fn name(...)`. Only such a function has
/// parameter names and defaults that a call can use.
fn case_of(f: Value) -> Option<&'static Case> {
    if f.tag != FN {
        return None;
    }
    let found = *DEFINED.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(&f.bits)?;
    let case: &'static Case = unsafe { &*(found as *const Case) };
    // The address may since have gone to another function.
    let current = case.cell.get().is_some_and(|held| held.tag == FN && held.bits == f.bits);
    (current && case.owner.state().cases.len() == 1).then_some(case)
}

/// Call a function with values in the order written: unnamed ones for the
/// first parameters, then named ones. A parameter given no value takes its default.
fn call_named(case: &'static Case, f: Value, args: &[Value], names: &[Option<String>], at: u64) -> Value {
    let name = &case.owner.name;
    let wrong = |msg: String, hint: Option<String>| raise(Raised { msg, at: at & POSITION, hint, callee: Some(name.clone()), ..Raised::default() });
    let n = case.params.len();
    let unnamed = names.iter().take_while(|n| n.is_none()).count();
    if names[unnamed..].iter().any(|n| n.is_none()) {
        return wrong(UNNAMED_AFTER_NAMED.0.into(), Some(UNNAMED_AFTER_NAMED.1.into()));
    }
    if unnamed > n {
        return wrong(format!("`{name}` takes {n} argument{}, but this call gives it {unnamed}", if n == 1 { "" } else { "s" }), None);
    }
    let mut given: Vec<Option<Value>> = vec![None; n];
    for (i, (v, wanted)) in args.iter().zip(names).enumerate() {
        let index = match wanted {
            None => i,
            Some(wanted) => match case.names.iter().position(|p| p == wanted) {
                Some(index) => index,
                None => {
                    let hint = match nearest(wanted, case.names.iter().map(String::as_str)) {
                        Some(near) => format!("did you mean `{near}`?"),
                        None if n == 0 => format!("`{name}` takes no arguments"),
                        None => format!("the parameters of `{name}` are: {}", case.names.join(", ")),
                    };
                    return wrong(format!("`{name}` has no parameter `{wanted}`"), Some(hint));
                }
            },
        };
        if given[index].is_some() {
            return wrong(format!("the parameter `{}` of `{name}` is given twice", case.names[index]), Some("give each parameter one value; a value without a name goes to the parameters in order, from the first".into()));
        }
        given[index] = Some(*v);
    }
    let missing: Vec<String> = (0..n).filter(|i| given[*i].is_none() && case.defaults[*i].is_none()).map(|i| format!("`{}`", case.names[i])).collect();
    if let [first @ .., last] = &missing[..] {
        let list = if first.is_empty() { last.clone() } else { format!("{} and {last}", first.join(", ")) };
        let param = missing[0].trim_matches('`');
        // A built-in is not the program's to give defaults to.
        let or_default = if case.source == 0 { String::new() } else { format!(", or give the parameter a default where the function is defined: `{param} = ...`") };
        return wrong(format!("`{name}` needs a value for {list}"), Some(format!("give it, in its place or by name as in `{name}({param}: ...)`{or_default}")));
    }
    let mut full = Vec::with_capacity(n);
    for (i, v) in given.into_iter().enumerate() {
        let v = v.unwrap_or_else(|| case.default_value(i).unwrap_or(Value::NONE));
        if v.tag == ERROR {
            return v;
        }
        full.push(v);
    }
    call(f, &full)
}

/// What the program has defined for an operator and these values, if anything.
fn user_operator(op: &str, args: &[Value]) -> Option<Value> {
    let operators = OPERATORS.get();
    if operators.is_null() {
        return None;
    }
    let generic = unsafe { &*operators }.get(op)?;
    let cases = generic.state().cases.clone();
    match pick_case(&cases, args) {
        Choice::One(case) => Some(call(case.cell.get()?, args)),
        Choice::Ambiguous(a, b) => Some(ambiguous(op, a, b, args)),
        _ => None,
    }
}

// Structs

/// "`Point` has 2 fields (x, y), but this gives it 3 values"
pub fn wrong_field_count(def: &StructDef, given: usize) -> String {
    let names: Vec<&str> = def.fields.iter().map(|f| f.0.as_str()).collect();
    let n = names.len();
    let fields = match n {
        0 => "no fields".to_string(),
        1 => format!("1 field ({})", names[0]),
        _ => format!("{n} fields ({})", names.join(", ")),
    };
    format!("`{}` has {fields}, but this gives it {given} value{}", def.name, if given == 1 { "" } else { "s" })
}

pub fn no_field(def: &StructDef, name: &str) -> (String, String) {
    let names: Vec<&str> = def.fields.iter().map(|f| f.0.as_str()).collect();
    let hint = match nearest(name, names.iter().copied()) {
        Some(near) => format!("did you mean `{near}`?"),
        None if names.is_empty() => format!("`{}` has no fields", def.name),
        None => format!("the fields of `{}` are: {}", def.name, names.join(", ")),
    };
    (format!("`{}` has no field `{name}`", def.name), hint)
}

pub fn no_fields(kind: Kind, name: &str) -> (String, String) {
    if kind.tag == STR {
        return (format!("a str has no `{name}`"), "a str has `.len`, its length in bytes, and `.chars`, how many characters it has".into());
    }
    (
        format!("this is {}, which has no fields", kind.a()),
        format!("only a struct has fields; to call a function `{name}` on the value, add the brackets: `.{name}()`"),
    )
}

/// A value for a field, converted if it is an int for a float, or the error.
fn field_value(def: &StructDef, index: usize, v: Value, at: u64) -> Result<Value, Value> {
    let (name, ty) = &def.fields[index];
    match ty.fit_value(v) {
        Some(1) => Ok(Value::float(v.bits as i64 as f64)),
        Some(_) => Ok(v),
        None => {
            let (msg, hint) = expected(&format!("field `{name}` of `{}`", def.name), ty.kind(), Kind::of(v));
            Err(raise(Raised { msg, at, hint, callee: Some(def.name.clone()), ..Raised::default() }))
        }
    }
}

/// The function that a struct's name holds: it makes a value from one argument per field.
unsafe extern "C" fn construct(c: *const Closure, argc: u64, argv: *const Value) -> Value {
    let def: &'static StructDef = &*((*(*c).captures).bits as *const StructDef);
    let args = args(argc, argv);
    let named = vec![None; args.len()];
    make(def, args, &named, 0)
}

/// Make a struct from values in the order written: unnamed ones for the
/// first fields, then named ones. A field given no value takes its default.
fn make(def: &'static StructDef, args: &[Value], names: &[Option<String>], at: u64) -> Value {
    if def.enumeration {
        let (msg, hint) = enum_made(def);
        return raise(Raised { msg, at: at & POSITION, hint: Some(hint), callee: Some(def.name.clone()), ..Raised::default() });
    }
    let wrong = |msg: String, hint: Option<String>| raise(Raised { msg, at: at & POSITION, hint, callee: Some(def.name.clone()), ..Raised::default() });
    let mut given: Vec<Option<Value>> = vec![None; def.fields.len()];
    let unnamed = names.iter().take_while(|n| n.is_none()).count();
    if names[unnamed..].iter().any(|n| n.is_none()) {
        return wrong(UNNAMED_AFTER_NAMED.0.into(), Some(UNNAMED_AFTER_NAMED.1.into()));
    }
    if unnamed > def.fields.len() {
        return wrong(wrong_field_count(def, unnamed), None);
    }
    for (i, (v, name)) in args.iter().zip(names).enumerate() {
        let index = match name {
            None => i,
            Some(name) => match def.field(name) {
                Some(index) => index,
                None => {
                    let (msg, hint) = no_field(def, name);
                    return wrong(msg, Some(hint));
                }
            },
        };
        if given[index].is_some() {
            let (msg, hint) = given_twice(def, index);
            return wrong(msg, Some(hint));
        }
        given[index] = Some(*v);
    }
    let defaults = def.defaults();
    let missing: Vec<usize> = (0..given.len()).filter(|i| given[*i].is_none() && defaults[*i].is_none()).collect();
    if !missing.is_empty() {
        let (msg, hint) = needs_values(def, &missing);
        return wrong(msg, Some(hint));
    }
    let mut fields = Vec::with_capacity(given.len());
    for (i, v) in given.into_iter().enumerate() {
        let v = match v {
            Some(v) => v,
            None => {
                let v = def.default_value(i).unwrap_or(Value::NONE);
                if v.tag == ERROR {
                    return v;
                }
                v
            }
        };
        match field_value(def, i, v, at) {
            Ok(v) => fields.push(v),
            Err(e) => return e,
        }
    }
    Value::structure(def, fields)
}

pub const UNNAMED_AFTER_NAMED: (&str, &str) = ("a value without a name comes after a named one", "write the values without names first, in order, then the named ones");

pub fn given_twice(def: &StructDef, index: usize) -> (String, String) {
    (format!("the field `{}` of `{}` is given twice", def.fields[index].0, def.name), "give each field one value; a value without a name goes to the fields in order, from the first".to_string())
}

/// The report for fields that were given no value and have no default.
pub fn needs_values(def: &StructDef, missing: &[usize]) -> (String, String) {
    let names: Vec<String> = missing.iter().map(|i| format!("`{}`", def.fields[*i].0)).collect();
    let list = match &names[..] {
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
        [] => String::new(),
    };
    let field = &def.fields[missing[0]].0;
    (format!("`{}` needs a value for {list}", def.name), format!("give it by name, as in `{}({field}: ...)`, or give the field a default where the struct is defined: `{field} = ...`", def.name))
}

/// `Rect(1, w: 3)` where what `Rect` is will only be known when the code runs.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_make_named(f: Value, names: *const Vec<Option<String>>, argv: *const Value, at: u64) -> Value {
    let names = unsafe { &*names };
    let args = unsafe { std::slice::from_raw_parts(argv, names.len()) };
    if let Some(def) = struct_def(f) {
        return make(def, args, names, at);
    }
    if let Some(case) = case_of(f) {
        return call_named(case, f, args, names, at);
    }
    if names.iter().all(|n| n.is_none()) {
        // No names after all: an ordinary call.
        return if f.tag == FN { call(f, args) } else { rhom_not_callable(f, at) };
    }
    let (msg, hint) = match f.tag {
        FN => (format!("{} does not take named values", if f.as_closure().name.is_null() { "this function".to_string() } else { format!("`{}`", unsafe { &*f.as_closure().name }) }), "names are for a struct, and for a function that has one definition and a fixed number of parameters; give the values in order, without names"),
        _ => (format!("named values are for a struct or a function, but this is {}", Kind::of(f).a()), "check the name before the brackets"),
    };
    fail(msg, at, Some(hint))
}

/// The value of the default of a field, for the compiler's own construction of a struct.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_default(def: *const StructDef, index: u64) -> Value {
    let def: &'static StructDef = unsafe { &*def };
    match def.default_value(index as usize) {
        Some(v) => v,
        None => fail(format!("internal error: field {index} of `{}` has no default", def.name), 0, None),
    }
}

/// The struct that a value makes, if the value is what a struct's name holds.
pub fn struct_def(v: Value) -> Option<&'static StructDef> {
    if v.tag != FN || v.as_closure().code as usize != construct as *const () as usize {
        return None;
    }
    Some(unsafe { &*((*v.as_closure().captures).bits as *const StructDef) })
}

/// A `struct` definition has run: its name now holds the function that makes one.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_define_struct(def: *const StructDef, global: *const Global, defaults: *const Value) -> Value {
    let def: &'static StructDef = unsafe { &*def };
    let thunks = unsafe { std::slice::from_raw_parts(defaults, def.fields.len()) }.to_vec();
    // A default is kept for as long as the image lives.
    thunks.iter().filter(|v| v.tag == FN).for_each(|v| crate::gc::pin(*v));
    *def.thunks.lock().unwrap_or_else(|e| e.into_inner()) = thunks;
    let inner = Value { tag: NONE, bits: def as *const StructDef as u64 };
    unsafe { &*global }.set(Value::function(construct, def.fields.len() as u64, Some(&def.name), vec![inner]));
    // Defined again with other fields: bring over the old values that no typed code holds.
    if def.older.get().is_some() {
        if let Some(line) = crate::migrate::sweep(def).report(&def.name) {
            say(&line);
        }
    }
    Value::NONE
}

// Errors that the program raises and handles

/// The struct that `try` gives for an error: `Error(message, hint, line)`.
/// Every image shares it; it is made before any program runs, so its defaults are kept for good.
pub fn error_def() -> &'static StructDef {
    static DEF: std::sync::OnceLock<&'static StructDef> = std::sync::OnceLock::new();
    DEF.get_or_init(|| {
        let def = StructDef::new("Error", crate::ast::PRELUDE);
        def.fields.set(vec![("message".into(), Ty::Str), ("hint".into(), Ty::Str), ("line".into(), Ty::Int)]);
        def.c.set(vec![None, None, None]);
        *def.defaults.lock().unwrap_or_else(|e| e.into_inner()) = vec![None, Some("\"\"".into()), Some("0".into())];
        *def.thunks.lock().unwrap_or_else(|e| e.into_inner()) = vec![Value::NONE, Value::str(String::new()), Value::int(0)];
        *def.docs.lock().unwrap_or_else(|e| e.into_inner()) = (
            Some("What went wrong, as `try` gives it: the message, the hint (\"\" if there is none), and the line it happened on (0 if that is not known).".into()),
            Vec::new(),
        );
        def
    })
}

/// The start of a `try`: errors go to it from now on. Returns how many there were before.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_try_begin() -> Value {
    let before = TRYING.get();
    TRYING.set(before + 1);
    Value { tag: NONE, bits: before as u64 }
}

/// The end of a `try`, or a `return` or `break` out of one.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_try_end(before: u64) -> Value {
    TRYING.set(before as u32);
    Value::NONE
}

/// An error reached a `try`: it becomes an `Error`. An interrupt is not
/// caught: it goes on to stop the program.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_try_caught(before: u64) -> Value {
    TRYING.set(before as u32);
    let error = take_error();
    if error.interrupted {
        LAST_ERROR.with(|e| *e.borrow_mut() = Some(error));
        return Value { tag: ERROR, bits: 0 };
    }
    let line = unpack(error.at).1.line as i64;
    Value::structure(error_def(), vec![Value::str(error.msg), Value::str(error.hint.unwrap_or_default()), Value::int(line)])
}

/// `error(message)`, `error(message, hint)`
unsafe extern "C" fn builtin_error(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    let args = args(argc, argv);
    let text = |v: &Value| if v.tag == STR { v.as_str().to_string() } else { v.display() };
    match args {
        [message] => raise(Raised { msg: text(message), ..Raised::default() }),
        [message, hint] => raise(Raised { msg: text(message), hint: Some(text(hint)), ..Raised::default() }),
        _ => fail(
            format!("`error` takes a message, and perhaps a hint, but this call gives it {} values", args.len()),
            0,
            Some("write `error(\"the file is empty\")`, or `error(\"the file is empty\", \"give it a file with a line in it\")`"),
        ),
    }
}

/// `assert(condition)`, `assert(condition, message)`
unsafe extern "C" fn builtin_assert(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    let args = args(argc, argv);
    let (cond, message) = match args {
        [cond] => (*cond, None),
        [cond, message] => (*cond, Some(*message)),
        _ => {
            return fail(
                format!("`assert` takes a condition, and perhaps a message, but this call gives it {} values", args.len()),
                0,
                Some("write `assert(n > 0)`, or `assert(n > 0, \"n must be positive\")`"),
            )
        }
    };
    match (cond.tag, cond.bits) {
        (BOOL, 1) => Value::NONE,
        (BOOL, _) => {
            let msg = match message {
                Some(m) if m.tag == STR => format!("assert failed: {}", m.as_str()),
                Some(m) => format!("assert failed: {}", m.display()),
                None => "assert failed: the condition is false".into(),
            };
            raise(Raised { msg, hint: Some("the condition given to `assert` is false here; look at the values it uses, at the break prompt with `,locals`".into()), ..Raised::default() })
        }
        _ => fail(
            format!("`assert` checks a condition, which is true or false, but this is {}", Kind::of(cond).a()),
            0,
            Some("compare the value with something, for example `assert(n != 0)`"),
        ),
    }
}

/// A kind of an enum with no fields: its name holds its one value.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_define_unit(def: *const StructDef, global: *const Global) -> Value {
    let def: &'static StructDef = unsafe { &*def };
    unsafe { &*global }.set(Value::structure(def, Vec::new()));
    Value::NONE
}

/// An enum's name: a type, which makes no value itself.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_define_enum(def: *const StructDef, global: *const Global) -> Value {
    let def: &'static StructDef = unsafe { &*def };
    let inner = Value { tag: NONE, bits: def as *const StructDef as u64 };
    unsafe { &*global }.set(Value::function(no_value_of_enum, VARIADIC, Some(&def.name), vec![inner]));
    Value::NONE
}

unsafe extern "C" fn no_value_of_enum(c: *const Closure, _: u64, _: *const Value) -> Value {
    let def: &'static StructDef = &*((*(*c).captures).bits as *const StructDef);
    let (msg, hint) = enum_made(def);
    raise(Raised { msg, hint: Some(hint), callee: Some(def.name.clone()), ..Raised::default() })
}

/// The message and hint for trying to make a value of an enum itself.
pub fn enum_made(def: &StructDef) -> (String, String) {
    let kinds: Vec<String> = def.variants.iter().map(|v| if v.fields.is_empty() { format!("`{}`", v.name) } else { format!("`{}(...)`", v.name) }).collect();
    let list = match kinds.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} or {last}", rest.join(", ")),
        None => String::new(),
    };
    (format!("`{}` is an enum, so a value of it is one of its kinds", def.name), format!("make one of them: {list}"))
}

/// Make a struct from values the compiler has already checked.
/// A struct from compiled code, which has put each field as the struct keeps it: see `Value::slot`.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_struct(def: *const StructDef, slots: *const Value) -> Value {
    let def: &'static StructDef = unsafe { &*def };
    Value::from_slots(def, unsafe { std::slice::from_raw_parts(slots, def.fields.len()) }.to_vec())
}

/// Read a field of a value whose type is not known until now.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_field(v: Value, name: *const String, at: u64) -> Value {
    let name = unsafe { &*name };
    if v.tag != STRUCT {
        let (msg, hint) = match graphics::field(v, name) {
            Ok(Some(found)) => return found,
            Ok(None) => no_fields(Kind::of(v), name),
            Err(e) => e,
        };
        return fail(msg, at, Some(&hint));
    }
    match v.as_struct().def.field(name) {
        Some(i) => v.fields()[i],
        // A field that only a newer definition has: the value brought over has it.
        None if v.as_struct().def.newer.get().is_some() && crate::migrate::latest(v.as_struct().def).field(name).is_some() => match crate::migrate::upgrade(v) {
            Ok(new) => rhom_field(new, name, at),
            Err(why) => {
                let def = v.as_struct().def;
                fail(format!("this `{}` was made before `{}` was defined again with the field `{name}`, and it cannot be brought over: {why}", def.name, def.name), at, Some("give the field a default, as in `field: int = 0`, or make the value again"))
            }
        },
        None => {
            let (msg, hint) = no_field(v.as_struct().def, name);
            fail(msg, at, Some(&hint))
        }
    }
}

/// A copy of a struct with one field changed. The compiler has checked the value.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_with(object: u64, index: u64, v: Value) -> Value {
    let object = Value { tag: STRUCT, bits: object };
    let def = object.as_struct().def;
    let mut slots = object.slots().to_vec();
    slots[index as usize] = Value::slot(def.fields[index as usize].1, v);
    Value::from_slots(def, slots)
}

/// The same, for a value whose type is not known until now.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_with_named(object: Value, name: *const String, v: Value, at: u64) -> Value {
    let name = unsafe { &*name };
    if object.tag != STRUCT {
        let (msg, hint) = match graphics::with_field(object, name, v) {
            Ok(Some(changed)) => return changed,
            Ok(None) => no_fields(Kind::of(object), name),
            Err(e) => e,
        };
        return fail(msg, at, Some(&hint));
    }
    let def = object.as_struct().def;
    let Some(i) = def.field(name) else {
        let (msg, hint) = no_field(def, name);
        return fail(msg, at, Some(&hint));
    };
    match field_value(def, i, v, at) {
        Ok(v) => rhom_with(object.bits, i as u64, v),
        Err(e) => e,
    }
}

// Built-in functions. Each has the generic entry signature.

unsafe fn args<'a>(argc: u64, argv: *const Value) -> &'a [Value] {
    if argc == 0 { &[] } else { std::slice::from_raw_parts(argv, argc as usize) }
}

/// The error for a built-in given a value it cannot use. The caller adds the position.
pub(crate) fn unusable(name: &str, needs: &str, v: Value) -> Value {
    let hint = if v.tag == STR && needs == "a number" { Some("to read a number from text use `int(...)` or `float(...)`") } else { None };
    fail(format!("`{name}` needs {needs}, but it was given {}", Kind::of(v).a()), 0, hint)
}

unsafe extern "C" fn builtin_print(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    let text: Vec<String> = args(argc, argv).iter().map(Value::display).collect();
    say(&text.join(" "));
    Value::NONE
}

/// Write a line where `print` writes.
pub(crate) fn say(line: &str) {
    write_out(&format!("{line}\n"));
}

/// Write text where `print` writes, as it is: `printf` adds no line break.
pub(crate) fn write_out(text: &str) {
    CAPTURED.with(|c| match c.borrow_mut().as_mut() {
        Some(captured) => captured.push_str(text),
        None if SINK.with(|s| s.borrow().is_some()) => SINK.with(|s| {
            if let Some(sink) = s.borrow_mut().as_mut() {
                sink(text);
            }
        }),
        None => {
            use std::io::Write;
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(text.as_bytes());
            let _ = out.flush();
        }
    });
}

// Strings in typed code. The compiler calls these where it knows the types,
// so they skip `rhom_binary`'s search for the operator and the boxing of a
// generic call. Each gives what the general path gives for the same values.

/// `a ++ b` for two strs: the addresses of their objects.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub unsafe extern "C" fn rhom_str_concat(a: u64, b: u64) -> Value {
    let (a, b) = (Value { tag: STR, bits: a }.as_str(), Value { tag: STR, bits: b }.as_str());
    let mut joined = String::with_capacity(a.len() + b.len());
    joined.push_str(a);
    joined.push_str(b);
    Value::str(joined)
}

/// `str(n)` for an int.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_int_str(n: u64) -> Value {
    // The digits are written from the end of a buffer that holds the longest
    // int, -9223372036854775808, which is 20 bytes.
    let n = n as i64;
    let mut buf = [0u8; 20];
    let mut at = buf.len();
    let mut rest = n.unsigned_abs();
    loop {
        at -= 1;
        buf[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if n < 0 {
        at -= 1;
        buf[at] = b'-';
    }
    // Only ASCII digits and a sign were written.
    Value::str(unsafe { std::str::from_utf8_unchecked(&buf[at..]) }.to_string())
}

/// `str(x)` for a float, given as its bits.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_float_str(bits: u64) -> Value {
    Value::str(Value::float(f64::from_bits(bits)).display())
}

unsafe extern "C" fn builtin_int(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let v = *argv;
    match v.tag {
        INT => v,
        FLOAT => {
            let x = f64::from_bits(v.bits);
            if x.is_finite() && x.abs() < 9.2e18 {
                Value::int(x.trunc() as i64)
            } else {
                fail(format!("`int` cannot make an int from {}", v.display()), 0, Some("the float is too large for an int, or is not a number"))
            }
        }
        STR => match v.as_str().trim().parse::<i64>() {
            Ok(n) => Value::int(n),
            Err(_) => fail(
                format!("`int` cannot read {} as a whole number", v.repr()),
                0,
                Some("the text must be digits only, with an optional `-` in front; for a number with a point use `float(...)`"),
            ),
        },
        CHAR => fail(
            format!("`int` of the char {} could mean two things", v.repr()),
            0,
            Some("`ord(c)` is the char's number, 97 for 'a'; `c - '0'` is the value of a digit, 7 for '7'"),
        ),
        _ => unusable("int", "a number or a str", v),
    }
}

unsafe extern "C" fn builtin_float(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let v = *argv;
    match v.tag {
        FLOAT => v,
        INT => Value::float(v.bits as i64 as f64),
        STR => match v.as_str().trim().parse::<f64>() {
            Ok(x) => Value::float(x),
            Err(_) => fail(format!("`float` cannot read {} as a number", v.repr()), 0, Some("the text must be a number such as \"3\", \"-0.5\" or \"1e6\"")),
        },
        _ => unusable("float", "a number or a str", v),
    }
}

/// Seconds since the first call, for timing.
/// When the program started, for `clock` and `ticks`.
fn started() -> std::time::Instant {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    *START.get_or_init(std::time::Instant::now)
}

unsafe extern "C" fn builtin_clock(_: *const Closure, _: u64, _: *const Value) -> Value {
    Value::float(started().elapsed().as_secs_f64())
}

/// `ticks()`: nanoseconds since the program started, as an int, for timing short things.
unsafe extern "C" fn builtin_ticks(_: *const Closure, _: u64, _: *const Value) -> Value {
    Value::int(started().elapsed().as_nanos() as i64)
}

/// `time()`: seconds since the start of 1970, by the computer's clock.
unsafe extern "C" fn builtin_time(_: *const Closure, _: u64, _: *const Value) -> Value {
    Value::float(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()))
}

/// `date()`: the local date and time as text, "2026-12-22 14:05:09"; `date(t)` for a `time()`.
unsafe extern "C" fn builtin_date(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    let seconds = match args(argc, argv) {
        [] => std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64),
        [t] if t.tag == FLOAT => f64::from_bits(t.bits) as i64,
        [t] if t.tag == INT => t.bits as i64,
        [t] => return unusable("date", "a number of seconds, as `time()` gives", *t),
        _ => return fail(format!("`date` takes no value, or a time, but it was given {argc} values"), 0, Some("`date()` is now; `date(time())` is the same")),
    };
    let mut tm: libc::tm = std::mem::zeroed();
    let t = seconds as libc::time_t;
    libc::localtime_r(&t, &mut tm);
    Value::str(format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec))
}

/// Functions of one number that give a float.
macro_rules! float_functions {
    ($($code:ident, $name:literal, $f:expr;)*) => {
        $(unsafe extern "C" fn $code(_: *const Closure, _: u64, argv: *const Value) -> Value {
            let f: fn(f64) -> f64 = $f;
            graphics::componentwise($name, &[*argv], |x| f(x[0]))
        })*
    };
}

float_functions! {
    builtin_sqrt, "sqrt", f64::sqrt;
    builtin_sin, "sin", f64::sin;
    builtin_cos, "cos", f64::cos;
    builtin_tan, "tan", f64::tan;
    builtin_asin, "asin", f64::asin;
    builtin_acos, "acos", f64::acos;
    builtin_atan, "atan", f64::atan;
    builtin_exp, "exp", f64::exp;
    builtin_log, "log", f64::ln;
    builtin_floor, "floor", f64::floor;
    builtin_ceil, "ceil", f64::ceil;
    builtin_round, "round", f64::round;
    builtin_radians, "radians", f64::to_radians;
    builtin_degrees, "degrees", f64::to_degrees;
}

unsafe extern "C" fn builtin_atan2(_: *const Closure, _: u64, argv: *const Value) -> Value {
    graphics::componentwise("atan2", std::slice::from_raw_parts(argv, 2), |x| x[0].atan2(x[1]))
}

unsafe extern "C" fn builtin_pow(_: *const Closure, _: u64, argv: *const Value) -> Value {
    graphics::componentwise("pow", std::slice::from_raw_parts(argv, 2), |x| x[0].powf(x[1]))
}

/// The smaller or larger of two numbers. Two ints give an int.
unsafe fn pick(name: &str, argv: *const Value, larger: bool) -> Value {
    let (a, b) = (*argv, *argv.add(1));
    if a.tag == INT && b.tag == INT {
        return Value::int(if larger { (a.bits as i64).max(b.bits as i64) } else { (a.bits as i64).min(b.bits as i64) });
    }
    graphics::componentwise(name, &[a, b], |x| if larger { x[0].max(x[1]) } else { x[0].min(x[1]) })
}

unsafe extern "C" fn builtin_min(_: *const Closure, _: u64, argv: *const Value) -> Value {
    pick("min", argv, false)
}

unsafe extern "C" fn builtin_max(_: *const Closure, _: u64, argv: *const Value) -> Value {
    pick("max", argv, true)
}

unsafe extern "C" fn builtin_abs(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let v = *argv;
    match v.tag {
        INT => Value::int((v.bits as i64).wrapping_abs()),
        _ => graphics::componentwise("abs", &[v], |x| x[0].abs()),
    }
}

/// `sign(x)`: -1, 0 or 1, of the type of x.
unsafe extern "C" fn builtin_sign(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let v = *argv;
    match v.tag {
        INT => Value::int((v.bits as i64).signum()),
        _ => graphics::componentwise("sign", &[v], |x| if x[0] > 0.0 { 1.0 } else if x[0] < 0.0 { -1.0 } else { 0.0 }),
    }
}

/// `fract(x)`: what is left of x above the whole number below it.
unsafe extern "C" fn builtin_fract(_: *const Closure, _: u64, argv: *const Value) -> Value {
    graphics::componentwise("fract", &[*argv], |x| x[0] - x[0].floor())
}

pub struct Builtin {
    pub name: &'static str,
    /// The heading, as `describe` and error notes show it.
    pub heading: &'static str,
    pub doc: &'static str,
    /// How many arguments it takes, or `VARIADIC`.
    pub arity: u64,
    pub value: Value,
}

/// Constants of the prelude.
pub const CONSTANTS: &[(&str, f64, &str)] = &[
    ("PI", std::f64::consts::PI, "The ratio of a circle's circumference to its diameter."),
    ("TAU", std::f64::consts::TAU, "A full turn in radians: 2 * PI."),
];

/// The functions of the prelude: in scope everywhere, with no import.
pub fn builtins() -> Vec<Builtin> {
    // A built-in is reached through a checking entry that holds the real
    // code as its one capture, so the built-ins themselves can trust argc.
    unsafe extern "C" fn checked(c: *const Closure, argc: u64, argv: *const Value) -> Value {
        if (*c).arity != VARIADIC && (*c).arity != argc {
            return rhom_arity(c, argc, argv);
        }
        let code = crate::value::code_at((*(*c).captures).bits);
        code(c, argc, argv)
    }
    let table: Vec<(&str, &str, &str, u64, Code)> = vec![
        ("print", "fn print(values...)", "Print the values on one line, separated by spaces.", VARIADIC, builtin_print),
        ("error", "fn error(message, hint)", "Stop with an error that says `message`, and `hint` if it is given. At the prompt it stops at the break prompt, as any error does; inside `try` it goes to the `catch`.", VARIADIC, builtin_error),
        ("assert", "fn assert(condition, message)", "Stop with an error if the condition is false; `message`, if given, says what was expected.", VARIADIC, builtin_assert),
        ("int", "fn int(value)", "An int from a float (the fraction is dropped) or from text.", 1, builtin_int),
        ("float", "fn float(value)", "A float from an int or from text.", 1, builtin_float),
        ("clock", "fn clock()", "Seconds since the program started, as a float, for timing.", 0, builtin_clock),
        ("ticks", "fn ticks()", "Nanoseconds since the program started, as an int, for timing short things: `let t = ticks()`, then `ticks() - t`.", 0, builtin_ticks),
        ("time", "fn time()", "Seconds since the start of 1970 by the computer's clock, as a float.", 0, builtin_time),
        ("date", "fn date(t)", "The local date and time as text, as in \"2026-12-22 14:05:09\": now, or at `t`, seconds as `time()` gives them.", VARIADIC, builtin_date),
        ("while_waiting", "fn while_waiting(f)", "Call f, a function of no arguments, about twenty times a second whenever the program is stopped and waiting for the programmer: at the prompt, at the break prompt after an error, or between sends from an editor. It is how a window stays alive while its program is stopped; `import sdl` sets it. There is one such function; `none` takes it away.", 1, builtin_while_waiting),
        ("abs", "fn abs(x)", "A number without its sign.", 1, builtin_abs),
        ("sign", "fn sign(x)", "-1, 0 or 1 as x is below, at or above zero; each part of a vector.", 1, builtin_sign),
        ("fract", "fn fract(x)", "The part of x after the point: `x - floor(x)`, so `fract(-0.25)` is 0.75.", 1, builtin_fract),
        ("min", "fn min(a, b)", "The smaller of two numbers.", 2, builtin_min),
        ("max", "fn max(a, b)", "The larger of two numbers.", 2, builtin_max),
        ("sqrt", "fn sqrt(x)", "The square root of a number.", 1, builtin_sqrt),
        ("pow", "fn pow(x, y)", "x raised to the power y.", 2, builtin_pow),
        ("exp", "fn exp(x)", "e raised to the power x.", 1, builtin_exp),
        ("log", "fn log(x)", "The natural logarithm of x.", 1, builtin_log),
        ("sin", "fn sin(angle)", "The sine of an angle in radians.", 1, builtin_sin),
        ("cos", "fn cos(angle)", "The cosine of an angle in radians.", 1, builtin_cos),
        ("tan", "fn tan(angle)", "The tangent of an angle in radians.", 1, builtin_tan),
        ("asin", "fn asin(x)", "The angle in radians whose sine is x.", 1, builtin_asin),
        ("acos", "fn acos(x)", "The angle in radians whose cosine is x.", 1, builtin_acos),
        ("atan", "fn atan(x)", "The angle in radians whose tangent is x.", 1, builtin_atan),
        ("atan2", "fn atan2(y, x)", "The angle in radians of the point (x, y), from -PI to PI.", 2, builtin_atan2),
        ("radians", "fn radians(degrees)", "An angle in degrees, converted to radians.", 1, builtin_radians),
        ("degrees", "fn degrees(radians)", "An angle in radians, converted to degrees.", 1, builtin_degrees),
        ("floor", "fn floor(x)", "The nearest whole number below x, as a float.", 1, builtin_floor),
        ("ceil", "fn ceil(x)", "The nearest whole number above x, as a float.", 1, builtin_ceil),
        ("round", "fn round(x)", "The nearest whole number to x, as a float.", 1, builtin_round),
    ];
    table
        .into_iter()
        .chain(graphics::builtins())
        .chain(crate::threads::builtins())
        .chain(crate::ffi::builtins())
        .chain(crate::cstruct::builtins())
        .chain(crate::model::builtins())
        .chain(crate::random::builtins())
        .chain(crate::text::builtins())
        .chain(crate::io::builtins())
        .chain(crate::map::builtins())
        .chain(crate::syntax::builtins())
        .chain(crate::prelude::introspection())
        .map(|(name, heading, doc, arity, code)| {
            let inner = Value { tag: NONE, bits: code as *const () as u64 };
            Builtin { name, heading, doc, arity, value: Value::function(checked, arity, Some(name), vec![inner]) }
        })
        .collect()
}
