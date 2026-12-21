//! Functions that compiled code calls, and the built-in functions.
//!
//! Compiled code reaches these by absolute address. Every helper returns a
//! `Value` and takes at most six machine words of arguments, so that on both
//! x86-64 and ARM64 the arguments travel in registers and a `Value` can be
//! passed from generated code as two plain integers.

use crate::value::*;
use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicPtr, AtomicU32, AtomicU64, Ordering};

/// Binary operators, by the code that generated code passes to `rhom_binary`.
pub const BINARY_OPS: &[&str] = &["+", "-", "*", "/", "%", "==", "!=", "<", "<=", ">", ">=", "++"];
pub const UNARY_OPS: &[&str] = &["-", "!"];

/// A global name's cell. A definition stores a pointer to a new immutable
/// `Value`, so redefinition is one atomic pointer swap. Null means the name
/// has been referred to but not yet defined.
#[repr(C)]
pub struct Global {
    pub cell: AtomicPtr<Value>,
    pub name: String,
}

impl Global {
    pub fn set(&self, v: Value) {
        self.cell.store(leak(v) as *mut Value, Ordering::Release);
    }
}

/// Record an error and return the marker that makes compiled code unwind.
pub fn fail(msg: String) -> Value {
    LAST_ERROR.with(|e| *e.borrow_mut() = Some(msg));
    Value { tag: ERROR, bits: 0 }
}

pub fn take_error() -> String {
    LAST_ERROR.with(|e| e.borrow_mut().take()).unwrap_or_else(|| "unknown error".into())
}

fn at_line(line: u64) -> String {
    if line == 0 { String::new() } else { format!(" (line {line})") }
}

/// Non-zero asks every thread to call `rhom_safepoint` at its next safe
/// point: a function entry or a loop back-edge. Today the only request is an
/// interrupt; the collector and redefinition will use the same points.
pub static SAFEPOINT: AtomicU32 = AtomicU32::new(0);

// An interrupt stops every evaluation that is running when it is requested,
// and no later one. Each interrupt starts a new epoch; an evaluation that
// began in an earlier epoch stops at its next safe point.
static EPOCH: AtomicU64 = AtomicU64::new(0);
/// Evaluations now running.
static RUNNING: AtomicU32 = AtomicU32::new(0);
/// Evaluations still to notice the latest interrupt. When it reaches zero the flag is lowered.
static UNNOTICED: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static LAST_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
    /// The epoch in which this thread's evaluation began.
    static BEGAN: Cell<u64> = const { Cell::new(0) };
    /// When set, `print` appends here and not to standard output.
    static CAPTURED: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Stop all running evaluations. Only touches atomics, so a signal handler may call it.
pub fn interrupt() {
    let running = RUNNING.load(Ordering::Acquire);
    if running > 0 {
        EPOCH.fetch_add(1, Ordering::AcqRel);
        UNNOTICED.store(running, Ordering::Release);
        SAFEPOINT.store(1, Ordering::Release);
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
        SAFEPOINT.store(0, Ordering::Release);
    }
    true
}

/// Called around the run of each top-level form.
pub fn enter_eval() {
    BEGAN.set(EPOCH.load(Ordering::Acquire));
    RUNNING.fetch_add(1, Ordering::AcqRel);
}

pub fn leave_eval() {
    RUNNING.fetch_sub(1, Ordering::AcqRel);
    interrupted();
}

pub extern "C" fn rhom_safepoint() -> Value {
    if interrupted() { fail("interrupted".into()) } else { Value::NONE }
}

/// Collect what this thread prints from now on, for a client that cannot see standard output.
pub fn capture_output() {
    CAPTURED.with(|c| *c.borrow_mut() = Some(String::new()));
}

/// Stop collecting, and return what was printed.
pub fn take_output() -> String {
    CAPTURED.with(|c| c.borrow_mut().take()).unwrap_or_default()
}

fn numbers(a: Value, b: Value) -> Option<(f64, f64)> {
    let num = |v: Value| match v.tag {
        INT => Some(v.bits as i64 as f64),
        FLOAT => Some(f64::from_bits(v.bits)),
        _ => None,
    };
    Some((num(a)?, num(b)?))
}

pub fn equal(a: Value, b: Value) -> bool {
    match (a.tag, b.tag) {
        (INT, INT) | (BOOL, BOOL) | (FN, FN) => a.bits == b.bits,
        (NONE, NONE) => true,
        (STR, STR) => a.as_str() == b.as_str(),
        (TUPLE, TUPLE) => {
            let (x, y) = (a.as_tuple(), b.as_tuple());
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| equal(*p, *q))
        }
        _ => numbers(a, b).is_some_and(|(x, y)| x == y),
    }
}

/// `op_line` is the operator's index in `BINARY_OPS`, plus the source line shifted left 8.
pub extern "C" fn rhom_binary(op_line: u64, a: Value, b: Value) -> Value {
    let op = BINARY_OPS[(op_line & 0xff) as usize];
    let line = op_line >> 8;
    let undefined = || {
        fail(format!("no definition of {op}({}, {}){}", a.type_name(), b.type_name(), at_line(line)))
    };
    match op {
        "==" => return Value::bool(equal(a, b)),
        "!=" => return Value::bool(!equal(a, b)),
        "++" => {
            return match (a.tag, b.tag) {
                (STR, STR) => Value::str(format!("{}{}", a.as_str(), b.as_str())),
                _ => undefined(),
            }
        }
        _ => {}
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
            return fail(format!("division by zero{}", at_line(line)));
        }
        return match op {
            "+" => Value::int(x.wrapping_add(y)),
            "-" => Value::int(x.wrapping_sub(y)),
            "*" => Value::int(x.wrapping_mul(y)),
            "/" => Value::int(x.wrapping_div(y)),
            "%" => Value::int(x.wrapping_rem(y)),
            "<" => Value::bool(x < y),
            "<=" => Value::bool(x <= y),
            ">" => Value::bool(x > y),
            _ => Value::bool(x >= y),
        };
    }
    // An int meeting a float is converted to float.
    let Some((x, y)) = numbers(a, b) else { return undefined() };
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

pub extern "C" fn rhom_unary(op_line: u64, a: Value) -> Value {
    let op = UNARY_OPS[(op_line & 0xff) as usize];
    match (op, a.tag) {
        ("-", INT) => Value::int((a.bits as i64).wrapping_neg()),
        ("-", FLOAT) => Value::float(-f64::from_bits(a.bits)),
        ("!", BOOL) => Value::bool(a.bits == 0),
        _ => fail(format!("no definition of {op}({}){}", a.type_name(), at_line(op_line >> 8))),
    }
}

pub extern "C" fn rhom_global_set(global: *const Global, v: Value) -> Value {
    unsafe { &*global }.set(v);
    Value::NONE
}

pub extern "C" fn rhom_unbound(global: *const Global, line: u64) -> Value {
    fail(format!("`{}` is not defined{}", unsafe { &*global }.name, at_line(line)))
}

pub extern "C" fn rhom_not_callable(v: Value, line: u64) -> Value {
    fail(format!("cannot call a value of type {}{}", v.type_name(), at_line(line)))
}

pub extern "C" fn rhom_not_bool(v: Value, line: u64) -> Value {
    fail(format!("a condition must be a bool, not {}{}", v.type_name(), at_line(line)))
}

pub extern "C" fn rhom_arity(closure: *const Closure, argc: u64) -> Value {
    let c = unsafe { &*closure };
    let name = if c.name.is_null() { "a function".to_string() } else { format!("`{}`", unsafe { &*c.name }) };
    let s = if c.arity == 1 { "" } else { "s" };
    fail(format!("{name} takes {} argument{s} but was called with {argc}", c.arity))
}

pub extern "C" fn rhom_tuple(n: u64, items: *const Value) -> Value {
    Value::tuple(unsafe { std::slice::from_raw_parts(items, n as usize) }.to_vec())
}

/// For patterns: `bits` is a pointer to the items if `v` is a tuple of `n`, or 0.
pub extern "C" fn rhom_tuple_items(v: Value, n: u64) -> Value {
    let items = if v.tag == TUPLE && v.as_tuple().len() as u64 == n { v.as_tuple().as_ptr() as u64 } else { 0 };
    Value { tag: NONE, bits: items }
}

pub extern "C" fn rhom_closure(code: u64, arity: u64, name: *const String, ncaptures: u64, captures: *const Value) -> Value {
    let captures = unsafe { std::slice::from_raw_parts(captures, ncaptures as usize) }.to_vec();
    let closure = Closure {
        code: unsafe { std::mem::transmute::<u64, Code>(code) },
        arity,
        captures: captures.leak().as_ptr(),
        name,
    };
    Value { tag: FN, bits: leak(closure) as u64 }
}

/// Move a captured `var` to the heap; `bits` is the pointer.
pub extern "C" fn rhom_box(v: Value) -> Value {
    Value { tag: BOX, bits: leak(v) as u64 }
}

pub extern "C" fn rhom_fail(msg: *const String, line: u64) -> Value {
    fail(format!("{}{}", unsafe { &*msg }, at_line(line)))
}

// Built-in functions. Each has the generic entry signature.

unsafe fn args<'a>(argc: u64, argv: *const Value) -> &'a [Value] {
    if argc == 0 { &[] } else { std::slice::from_raw_parts(argv, argc as usize) }
}

unsafe extern "C" fn builtin_print(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    let text: Vec<String> = args(argc, argv).iter().map(Value::display).collect();
    let line = text.join(" ");
    CAPTURED.with(|c| match c.borrow_mut().as_mut() {
        Some(captured) => {
            captured.push_str(&line);
            captured.push('\n');
        }
        None => println!("{line}"),
    });
    Value::NONE
}

unsafe extern "C" fn builtin_str(_: *const Closure, _: u64, argv: *const Value) -> Value {
    Value::str((*argv).display())
}

/// Seconds since the first call, for timing.
unsafe extern "C" fn builtin_clock(_: *const Closure, _: u64, _: *const Value) -> Value {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    Value::float(START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64())
}

unsafe extern "C" fn builtin_sqrt(_: *const Closure, _: u64, argv: *const Value) -> Value {
    match numbers(*argv, *argv) {
        Some((x, _)) => Value::float(x.sqrt()),
        None => fail(format!("no definition of sqrt({})", (*argv).type_name())),
    }
}

unsafe extern "C" fn builtin_abs(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let v = *argv;
    match v.tag {
        INT => Value::int((v.bits as i64).wrapping_abs()),
        FLOAT => Value::float(f64::from_bits(v.bits).abs()),
        _ => fail(format!("no definition of abs({})", v.type_name())),
    }
}

/// Name, arity and code of each built-in. The arity is checked by the wrapper below.
pub fn builtins() -> Vec<(&'static str, Value)> {
    let table: [(&str, u64, Code); 5] = [
        ("print", VARIADIC, builtin_print),
        ("str", 1, builtin_str),
        ("clock", 0, builtin_clock),
        ("sqrt", 1, builtin_sqrt),
        ("abs", 1, builtin_abs),
    ];
    // A built-in is reached through a checking entry that holds the real
    // code as its one capture, so the built-ins themselves can trust argc.
    unsafe extern "C" fn checked(c: *const Closure, argc: u64, argv: *const Value) -> Value {
        if (*c).arity != VARIADIC && (*c).arity != argc {
            return rhom_arity(c, argc);
        }
        let code = std::mem::transmute::<u64, Code>((*(*c).captures).bits);
        code(c, argc, argv)
    }
    table
        .into_iter()
        .map(|(name, arity, code)| {
            let inner = Value { tag: NONE, bits: code as *const () as u64 };
            (name, Value::function(checked, arity, Some(name), vec![inner]))
        })
        .collect()
}
