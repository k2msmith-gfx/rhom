//! Threads: `spawn` and `join`, channels, locks, and the parallel loops.
//!
//! These are OS threads. Each one that runs Rhom code is an evaluation of
//! its own (`runtime::enter_eval`): it has its own frames, it stops for the
//! collector at its safe points, and an interrupt stops it.
//!
//! A thread that waits (for a thread to end, a value to arrive, a lock to
//! come free) tells the collector so, and does not hold it up. It wakes
//! every little while to see whether it has been interrupted.
//!
//! None of the locks here is held while Rhom code runs or while a thread
//! waits for the collector, so the collector may take them.

use crate::gc;
use crate::graphics::{self, ArrayObj, Entry};
use crate::runtime::{self, call, enter_eval, fail, leave_eval, raise, stop_requested, take_error, unusable, Operators, Raised};
use crate::types::{Kind, Ty};
use crate::value::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::thread::ThreadId;
use std::time::Duration;

/// How long a waiting thread sleeps before it looks for an interrupt.
const TICK: Duration = Duration::from_millis(50);

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Wait until `ready` says so of what `m` guards. Gives an error if the evaluation is interrupted first.
fn wait_until<T>(m: &Mutex<T>, changed: &Condvar, ready: impl Fn(&T) -> bool) -> Result<(), Value> {
    loop {
        {
            // The lock is given up before the thread counts as evaluating again.
            let _waiting = gc::waiting();
            let guard = locked(m);
            let (guard, _) = changed.wait_timeout_while(guard, TICK, |state| !ready(state)).unwrap_or_else(|e| e.into_inner());
            if ready(&guard) {
                return Ok(());
            }
        }
        if let Some(stopped) = stop_requested() {
            return Err(stopped);
        }
    }
}

// Threads

pub struct ThreadObj {
    function: Value,
    /// The result, or the error that stopped the thread.
    outcome: Mutex<Option<Result<Value, Raised>>>,
    ended: Condvar,
}

unsafe fn object<T>(v: Value) -> &'static T {
    &*(v.bits as *const T)
}

unsafe extern "C" fn builtin_spawn(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let f = *argv;
    if f.tag != FN {
        return fail(
            format!("`spawn` needs a function to run, but it was given {}", Kind::of(f).a()),
            0,
            Some("give the work as a function: `spawn(fn() { render(scene) })`"),
        );
    }
    let thread = gc::register(Value { tag: THREAD, bits: leak(ThreadObj { function: f, outcome: Mutex::new(None), ended: Condvar::new() }) as u64 }, 96);
    // The thread keeps itself, and so its function, until it ends.
    gc::pin(thread);
    let operators = runtime::operators() as usize;
    let jit = crate::ffi::current() as usize;
    let started = std::thread::Builder::new().spawn(move || {
        let evaluation = enter_eval(operators as *const Operators);
        crate::ffi::enter(jit as *const crate::ffi::Jit);
        let obj: &ThreadObj = unsafe { object(thread) };
        let result = call(obj.function, &[]);
        let outcome = if result.tag == ERROR {
            let error = take_error();
            if !error.interrupted {
                eprintln!("rhom: a thread stopped with an error: {} (`join` it to see where)", error.msg);
            }
            Err(error)
        } else {
            Ok(result)
        };
        *locked(&obj.outcome) = Some(outcome);
        obj.ended.notify_all();
        leave_eval(evaluation);
        gc::unpin(thread);
    });
    match started {
        Ok(_) => thread,
        Err(e) => {
            gc::unpin(thread);
            if cfg!(target_arch = "wasm32") {
                return fail("`spawn` needs another thread, and a program built for wasm has only one".into(), 0, Some("`parallel_for` and `pmap` work there, one piece of work after another; a program built with `rhom build --native` has threads"));
            }
            fail(format!("the system would not start another thread: {e}"), 0, Some("`parallel_for` and `pmap` share a few threads among many pieces of work"))
        }
    }
}

unsafe extern "C" fn builtin_join(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    if argc == 2 {
        return crate::text::join_text(argv);
    }
    if argc != 1 {
        return fail(format!("`join` takes a thread, or an array of strs and a separator, but it was given {argc} values"), 0, Some("`join(worker)` waits for a thread; `join(parts, \", \")` puts strs together"));
    }
    let thread = *argv;
    if thread.tag != THREAD {
        return fail(format!("`join` needs a thread, which `spawn` gives, but it was given {}", Kind::of(thread).a()), 0, Some("keep what `spawn` gives: `let worker = spawn(f)`, then `join(worker)`"));
    }
    let obj: &ThreadObj = object(thread);
    if let Err(stopped) = wait_until(&obj.outcome, &obj.ended, Option::is_some) {
        return stopped;
    }
    let outcome = locked(&obj.outcome).clone();
    match outcome {
        Some(Ok(v)) => v,
        Some(Err(error)) => raise_again(Raised { msg: format!("the thread stopped with an error: {}", error.msg), ..error }),
        None => Value::NONE,
    }
}

// Channels

pub struct ChannelObj {
    queue: Mutex<VecDeque<Value>>,
    arrived: Condvar,
}

unsafe extern "C" fn builtin_channel(_: *const Closure, _: u64, _: *const Value) -> Value {
    gc::register(Value { tag: CHANNEL, bits: leak(ChannelObj { queue: Mutex::new(VecDeque::new()), arrived: Condvar::new() }) as u64 }, 96)
}

unsafe fn channel_arg(name: &str, v: Value) -> Result<&'static ChannelObj, Value> {
    if v.tag == CHANNEL {
        Ok(object(v))
    } else {
        Err(fail(format!("`{name}` needs a channel, but it was given {}", Kind::of(v).a()), 0, Some("make one with `let ch = channel()`; then `send(ch, value)` in one thread and `recv(ch)` in another")))
    }
}

unsafe extern "C" fn builtin_send(_: *const Closure, _: u64, argv: *const Value) -> Value {
    match channel_arg("send", *argv) {
        Ok(ch) => {
            locked(&ch.queue).push_back(*argv.add(1));
            ch.arrived.notify_one();
            Value::NONE
        }
        Err(e) => e,
    }
}

unsafe extern "C" fn builtin_recv(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let ch = match channel_arg("recv", *argv) {
        Ok(ch) => ch,
        Err(e) => return e,
    };
    loop {
        if let Err(stopped) = wait_until(&ch.queue, &ch.arrived, |q| !q.is_empty()) {
            return stopped;
        }
        // Another thread may have taken it meanwhile.
        if let Some(v) = locked(&ch.queue).pop_front() {
            return v;
        }
    }
}

// Locks

pub struct MutexObj {
    holder: Mutex<Option<ThreadId>>,
    released: Condvar,
}

unsafe extern "C" fn builtin_mutex(_: *const Closure, _: u64, _: *const Value) -> Value {
    gc::register(Value { tag: MUTEX, bits: leak(MutexObj { holder: Mutex::new(None), released: Condvar::new() }) as u64 }, 96)
}

unsafe extern "C" fn builtin_lock(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let (m, f) = (*argv, *argv.add(1));
    const HOW: &str = "make a lock with `let m = mutex()`, then `lock(m, fn() { ... })` runs the function while no other thread holds `m`";
    if m.tag != MUTEX {
        return fail(format!("`lock` needs a mutex, but it was given {}", Kind::of(m).a()), 0, Some(HOW));
    }
    if f.tag != FN {
        return fail(format!("`lock` needs a function to run while it holds the mutex, but it was given {}", Kind::of(f).a()), 0, Some(HOW));
    }
    let obj: &MutexObj = object(m);
    let me = std::thread::current().id();
    if *locked(&obj.holder) == Some(me) {
        return fail("this thread already holds the mutex, so it would wait for itself for ever".into(), 0, Some("a function run by `lock` must not lock the same mutex again"));
    }
    loop {
        if let Err(stopped) = wait_until(&obj.holder, &obj.released, Option::is_none) {
            return stopped;
        }
        let mut holder = locked(&obj.holder);
        if holder.is_none() {
            *holder = Some(me);
            break;
        }
    }
    let result = call(f, &[]);
    *locked(&obj.holder) = None;
    obj.released.notify_one();
    result
}

// Parallel loops

/// Run `work(i)` for each i in `from..to` on several threads. Returns the first error.
fn in_parallel(from: i64, to: i64, work: impl Fn(i64) -> Value + Sync) -> Option<Raised> {
    let count = to - from;
    if count <= 0 {
        return None;
    }
    // A program built for wasm has one thread, which does the work in turn.
    if cfg!(target_arch = "wasm32") {
        return (from..to).any(|i| work(i).tag == ERROR).then(take_error);
    }
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get() as i64).min(count);
    // Small pieces, so that a thread whose pieces are quick takes more of them.
    let piece = (count / (threads * 8)).max(1);
    let next = AtomicI64::new(from);
    let stop = AtomicBool::new(false);
    let failure: Mutex<Option<Raised>> = Mutex::new(None);
    let operators = runtime::operators() as usize;
    let jit = crate::ffi::current() as usize;
    {
        // This thread only waits; its frames still hold what the work uses.
        let _waiting = gc::waiting();
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    let evaluation = enter_eval(operators as *const Operators);
                    crate::ffi::enter(jit as *const crate::ffi::Jit);
                    'work: while !stop.load(Ordering::Acquire) {
                        let start = next.fetch_add(piece, Ordering::AcqRel);
                        if start >= to {
                            break;
                        }
                        for i in start..(start + piece).min(to) {
                            if work(i).tag == ERROR {
                                stop.store(true, Ordering::Release);
                                locked(&failure).get_or_insert(take_error());
                                break 'work;
                            }
                        }
                    }
                    leave_eval(evaluation);
                });
            }
        });
    }
    failure.into_inner().unwrap_or_else(|e| e.into_inner())
}

/// Report in this thread an error that stopped one of its workers.
fn raise_again(error: Raised) -> Value {
    let elsewhere = if error.interrupted { None } else { Some(error.trace.clone()) };
    raise(Raised { elsewhere, trace: Vec::new(), broke: false, fatal: true, ..error })
}

unsafe extern "C" fn builtin_parallel_for(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let (from, to, f) = (*argv, *argv.add(1), *argv.add(2));
    const HOW: &str = "`parallel_for(0, n, fn(i) { ... })` calls the function with each int from 0 up to but not including n";
    for v in [from, to] {
        if v.tag != INT {
            return fail(format!("`parallel_for` needs two ints, where to start and where to stop, but it was given {}", Kind::of(v).a()), 0, Some(HOW));
        }
    }
    if f.tag != FN {
        return fail(format!("`parallel_for` needs a function to call with each int, but it was given {}", Kind::of(f).a()), 0, Some(HOW));
    }
    match in_parallel(from.bits as i64, to.bits as i64, |i| call(f, &[Value::int(i)])) {
        Some(error) => raise_again(error),
        None => Value::NONE,
    }
}

unsafe extern "C" fn builtin_pmap(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let (xs, f) = (*argv, *argv.add(1));
    if xs.tag != ARRAY {
        return unusable("pmap", "an array", xs);
    }
    if f.tag != FN {
        return unusable("pmap", "a function to apply", f);
    }
    let held = gc::Temp::new();
    let items: Vec<Value> = xs.as_array().values().into_iter().map(|v| held.keep(v)).collect();
    if items.is_empty() {
        return graphics::array_from(*xs.as_array().elem, &[]).unwrap_or_else(|e| e);
    }
    // The results go straight into an array that the collector can see.
    let mut results = ArrayObj::new(Ty::Any);
    results.reserve(items.len() as u64);
    results.len = items.len() as u64;
    let out = results.data as usize;
    held.keep(Value::array(results));
    let failure = in_parallel(0, items.len() as i64, |i| {
        let r = call(f, &[items[i as usize]]);
        if r.tag != ERROR {
            unsafe { *(out as *mut Value).add(i as usize) = r };
        }
        r
    });
    if let Some(error) = failure {
        return raise_again(error);
    }
    let values = unsafe { std::slice::from_raw_parts(out as *const Value, items.len()) };
    graphics::array_from(graphics::infer(values), values).unwrap_or_else(|e| e)
}

unsafe extern "C" fn builtin_sleep(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let seconds = match (*argv).tag {
        INT => (*argv).bits as i64 as f64,
        FLOAT => f64::from_bits((*argv).bits),
        _ => return unusable("sleep", "a number of seconds", *argv),
    };
    let mut left = Duration::try_from_secs_f64(seconds).unwrap_or(Duration::ZERO);
    while !left.is_zero() {
        let nap = left.min(TICK);
        {
            let _waiting = gc::waiting();
            std::thread::sleep(nap);
        }
        left -= nap;
        if let Some(stopped) = stop_requested() {
            return stopped;
        }
    }
    Value::NONE
}

unsafe extern "C" fn builtin_gc(_: *const Closure, _: u64, _: *const Value) -> Value {
    Value::int(gc::collect().live_objects as i64)
}

// For the collector

/// The values an object of this module holds.
pub fn children(v: Value, out: &mut Vec<Value>) {
    unsafe {
        match v.tag {
            THREAD => {
                let t: &ThreadObj = object(v);
                out.push(t.function);
                if let Some(Ok(result)) = *locked(&t.outcome) {
                    out.push(result);
                }
            }
            CHANNEL => out.extend(locked(&object::<ChannelObj>(v).queue).iter()),
            _ => {}
        }
    }
}

/// # Safety
/// Nothing may refer to the object.
pub unsafe fn free(tag: u64, addr: usize) {
    match tag {
        THREAD => drop(Box::from_raw(addr as *mut ThreadObj)),
        CHANNEL => drop(Box::from_raw(addr as *mut ChannelObj)),
        MUTEX => drop(Box::from_raw(addr as *mut MutexObj)),
        _ => {}
    }
}

pub fn builtins() -> Vec<Entry> {
    vec![
        ("spawn", "fn spawn(f)", "Start a thread that calls f with no arguments. Gives the thread, for `join`.", 1, builtin_spawn),
        ("join", "fn join(thread)", "Wait for a thread to end, and give what its function returned. `join(parts, sep)` instead puts an array of strs together with sep between them.", VARIADIC, builtin_join),
        ("channel", "fn channel()", "A queue between threads: `send(ch, value)` puts a value in, `recv(ch)` takes the oldest out.", 0, builtin_channel),
        ("send", "fn send(channel, value)", "Put a value into a channel. It does not wait.", 2, builtin_send),
        ("recv", "fn recv(channel)", "Take the oldest value out of a channel, waiting until there is one.", 1, builtin_recv),
        ("mutex", "fn mutex()", "A lock, for `lock`: only one thread at a time can hold it.", 0, builtin_mutex),
        ("lock", "fn lock(mutex, f)", "Wait until no other thread holds the mutex, call f while holding it, and give what f returned.", 2, builtin_lock),
        ("parallel_for", "fn parallel_for(from, to, f)", "Call f(i) for each int from `from` up to but not including `to`, on all the processor's cores. The calls run in no particular order.", 3, builtin_parallel_for),
        ("pmap", "fn pmap(array, f)", "Like `map`, with the calls spread over all the processor's cores. The results are in the order of the array.", 2, builtin_pmap),
        ("sleep", "fn sleep(seconds)", "Do nothing for this many seconds.", 1, builtin_sleep),
        ("gc", "fn gc()", "Free the memory the program can no longer reach, now, and give the number of objects still in use. Rhom does this by itself; this is for measuring.", 0, builtin_gc),
    ]
}
