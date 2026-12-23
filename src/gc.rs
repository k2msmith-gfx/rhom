//! The garbage collector: precise, non-moving, mark and sweep.
//!
//! - **Objects.** Every heap object that a running program makes is entered
//!   in a table with its tag. Objects made while nothing is being evaluated
//!   (the built-ins) or while a form is compiled (constants) are not in the
//!   table and are never freed.
//! - **Roots.** The cells of the globals; the root slots of every frame
//!   record on every thread (compiled code keeps each heap value it may still
//!   need in one, see `codegen`); values that runtime code holds across a
//!   call into compiled code (`Temp`); and pinned values.
//! - **When.** A collection runs only when every thread that is evaluating
//!   has stopped at a safe point or is waiting in a blocking operation.
//!   Allocating never collects: it counts bytes and raises the safe-point
//!   flag, so runtime code may hold fresh objects in its own variables until
//!   it next calls compiled code.
//! - **Pinning.** Objects never move, so an address stays good for as long as
//!   the object is reachable. `pin` makes it reachable from outside the
//!   program, which is what a pointer given to C will need.
//!
//! A root slot may hold a value from an earlier use of the stack. Each is
//! checked against the table, so the worst a stale one does is keep an object
//! alive until the slot is written again.

use crate::graphics::{ArrayObj, ImageObj};
use crate::runtime::{frame_roots, FrameRecord, Global, SAFEPOINT};
use crate::threads;
use crate::types::{StructObj, Ty};
use crate::value::*;
use std::cell::{Cell, UnsafeCell};
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};

/// The bit of `SAFEPOINT` that asks for a collection.
pub const COLLECT: u32 = 2;

/// A collection is asked for when this much has been allocated since the
/// last, or as much as was in use after the last if that is more. Kept small
/// enough that the table of fresh objects, and the memory they free, stay in
/// the cache: at 32 MB a program that makes many short strings ran twice as slowly.
const MINIMUM: usize = 4 << 20;

/// `RHOM_GC_EVERY` (bytes) asks for a collection each time that much has
/// been allocated, however much is in use. A small number collects at almost
/// every safe point, which is how the collector is tested.
fn every() -> Option<usize> {
    static EVERY: OnceLock<Option<usize>> = OnceLock::new();
    *EVERY.get_or_init(|| std::env::var("RHOM_GC_EVERY").ok().and_then(|s| s.parse().ok()))
}

fn minimum() -> usize {
    every().unwrap_or(MINIMUM)
}

/// A thread tells the others how much it has allocated in steps of this size.
fn step() -> usize {
    minimum().min(256 << 10)
}

struct Obj {
    tag: u8,
    marked: bool,
}

/// What an object costs beyond its own bytes: the allocator's and this table's share.
const OVERHEAD: usize = 48;

/// Addresses are spread well enough by one multiplication.
#[derive(Default)]
struct AddressHasher(u64);

impl Hasher for AddressHasher {
    fn write(&mut self, _: &[u8]) {
        unreachable!("only addresses are hashed")
    }

    fn write_usize(&mut self, address: usize) {
        self.0 = (address as u64 >> 3).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

type Heap = HashMap<usize, Obj, BuildHasherDefault<AddressHasher>>;

/// What the collector knows of a thread. The thread writes it only while it
/// is evaluating, and the collector reads it only while the thread is stopped.
pub struct ThreadData {
    /// The address of the thread's innermost frame record.
    frames: *const Cell<*mut FrameRecord>,
    /// The frames of evaluations that a nested one (at a break prompt) has set aside.
    suspended: Vec<*mut FrameRecord>,
    /// Values that runtime code holds while it calls compiled code.
    temps: Vec<Value>,
    /// Objects made since the last collection, not yet in the table.
    fresh: Vec<(usize, u8)>,
    bytes: usize,
    /// Evaluating: it may touch the heap, and a collection waits for it.
    active: bool,
    /// Compiling: what is made now is kept for good.
    permanent: u32,
}

struct State {
    heap: Heap,
    threads: Vec<*mut ThreadData>,
    globals: Vec<&'static Global>,
    /// Pinned values, with how many times each was pinned.
    pinned: HashMap<(u64, u64), usize>,
    /// Threads that are evaluating and have not stopped for the collector.
    active: usize,
    collecting: bool,
    /// Allocation since the last collection that asks for the next.
    threshold: usize,
    stats: Stats,
}

unsafe impl Send for State {}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Stats {
    pub collections: u64,
    /// After the last collection.
    pub live_objects: usize,
    pub live_bytes: usize,
    /// By the last collection.
    pub freed_objects: usize,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
static CHANGED: Condvar = Condvar::new();
/// Bytes allocated since the last collection, as far as threads have reported.
static ALLOCATED: AtomicUsize = AtomicUsize::new(0);
static THRESHOLD: AtomicUsize = AtomicUsize::new(0);

struct Locked(MutexGuard<'static, Option<State>>);

impl std::ops::Deref for Locked {
    type Target = State;
    fn deref(&self) -> &State {
        self.0.as_ref().unwrap()
    }
}

impl std::ops::DerefMut for Locked {
    fn deref_mut(&mut self) -> &mut State {
        self.0.as_mut().unwrap()
    }
}

fn state() -> Locked {
    let mut guard = STATE.lock().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(|| State {
        heap: Heap::default(),
        threads: Vec::new(),
        globals: Vec::new(),
        pinned: HashMap::new(),
        active: 0,
        collecting: false,
        threshold: minimum(),
        stats: Stats::default(),
    });
    Locked(guard)
}

fn wait(locked: Locked) -> Locked {
    Locked(CHANGED.wait(locked.0).unwrap_or_else(|e| e.into_inner()))
}

// Threads

/// Owns a thread's entry in the collector's list; leaving the thread removes it.
struct Registered(UnsafeCell<*mut ThreadData>);

impl Drop for Registered {
    fn drop(&mut self) {
        let data = unsafe { *self.0.get() };
        if data.is_null() {
            return;
        }
        let mut st = state();
        while st.collecting {
            st = wait(st);
        }
        let mut data = unsafe { Box::from_raw(data) };
        if data.active {
            st.active -= 1;
        }
        st.heap.extend(data.fresh.drain(..).map(|(addr, tag)| (addr, Obj { tag, marked: false })));
        let gone: *mut ThreadData = &mut *data;
        st.threads.retain(|t| *t != gone);
        CHANGED.notify_all();
    }
}

thread_local! {
    static THIS_THREAD: Registered = const { Registered(UnsafeCell::new(std::ptr::null_mut())) };
}

/// This thread's data, made and listed on first use.
fn thread() -> &'static mut ThreadData {
    THIS_THREAD.with(|t| unsafe {
        let slot = t.0.get();
        if (*slot).is_null() {
            let data = Box::into_raw(Box::new(ThreadData {
                frames: crate::runtime::frames_head(),
                suspended: Vec::new(),
                temps: Vec::new(),
                fresh: Vec::new(),
                bytes: 0,
                active: false,
                permanent: 0,
            }));
            state().threads.push(data);
            *slot = data;
        }
        &mut **slot
    })
}

/// Start evaluating on this thread. Returns false if it already was.
pub fn activate() -> bool {
    let t = thread();
    if t.active {
        return false;
    }
    let mut st = state();
    while st.collecting {
        st = wait(st);
    }
    st.active += 1;
    t.active = true;
    true
}

pub fn deactivate() {
    let t = thread();
    debug_assert!(t.active);
    let mut st = state();
    t.active = false;
    st.active -= 1;
    CHANGED.notify_all();
}

/// While this lives the thread counts as evaluating, so nothing it can reach is freed.
pub struct Active(bool);

pub fn active() -> Active {
    Active(activate())
}

impl Drop for Active {
    fn drop(&mut self) {
        if self.0 {
            deactivate();
        }
    }
}

/// While this lives the thread is waiting for something outside the program
/// and does not touch the heap, so a collection need not wait for it.
pub struct Waiting(bool);

pub fn waiting() -> Waiting {
    let was = thread().active;
    if was {
        deactivate();
    }
    Waiting(was)
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if self.0 {
            activate();
        }
    }
}

/// A nested evaluation sets the frames of the one around it aside; they are still roots.
pub fn suspend(frames: *mut FrameRecord) {
    thread().suspended.push(frames);
}

pub fn resume() {
    thread().suspended.pop();
}

/// Values that runtime code holds across calls into compiled code. Dropping it lets them go.
pub struct Temp(usize);

impl Temp {
    pub fn new() -> Temp {
        Temp(thread().temps.len())
    }

    pub fn keep(&self, v: Value) -> Value {
        thread().temps.push(v);
        v
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        thread().temps.truncate(self.0);
    }
}

// Roots outside any thread

/// Every global's cell.
pub fn globals() -> Vec<&'static Global> {
    state().globals.clone()
}

pub fn add_global(global: &'static Global) {
    state().globals.push(global);
}

/// Keep a value reachable until it is unpinned as many times.
pub fn pin(v: Value) {
    *state().pinned.entry((v.tag, v.bits)).or_insert(0) += 1;
}

pub fn unpin(v: Value) {
    let mut st = state();
    if let Some(count) = st.pinned.get_mut(&(v.tag, v.bits)) {
        *count -= 1;
        if *count == 0 {
            st.pinned.remove(&(v.tag, v.bits));
        }
    }
}

// Allocation

/// Enter a new object in the collector's books. `bytes` is roughly what it takes.
pub fn register(v: Value, bytes: usize) -> Value {
    let t = thread();
    if !t.active || t.permanent > 0 {
        return v;
    }
    t.fresh.push((v.bits as usize, v.tag as u8));
    t.bytes += bytes + OVERHEAD;
    if t.bytes >= step() {
        let total = ALLOCATED.fetch_add(t.bytes, Ordering::AcqRel) + t.bytes;
        t.bytes = 0;
        if total >= THRESHOLD.load(Ordering::Acquire).max(minimum()) {
            SAFEPOINT.fetch_or(COLLECT, Ordering::AcqRel);
        }
    }
    v
}

/// While this lives, what the thread makes is kept for good: a compiler's constants.
pub struct Permanent;

pub fn permanent() -> Permanent {
    thread().permanent += 1;
    Permanent
}

impl Drop for Permanent {
    fn drop(&mut self) {
        thread().permanent -= 1;
    }
}

/// An array's storage grew by this much.
pub fn grew(bytes: usize) {
    thread().bytes += bytes;
}

// Collection

/// At a safe point: collect if one was asked for, or wait while another thread does.
pub fn safepoint() {
    if SAFEPOINT.load(Ordering::Acquire) & COLLECT == 0 {
        return;
    }
    collect_as_active();
}

/// Collect now, whatever has been allocated. The thread may be evaluating or not.
pub fn collect() -> Stats {
    SAFEPOINT.fetch_or(COLLECT, Ordering::AcqRel);
    if thread().active {
        collect_as_active()
    } else {
        let _evaluating = active();
        collect_as_active()
    }
}

fn collect_as_active() -> Stats {
    let mut st = state();
    st.active -= 1;
    CHANGED.notify_all();
    if st.collecting {
        // Another thread collects; this one has stopped for it.
        while st.collecting {
            st = wait(st);
        }
    } else if SAFEPOINT.load(Ordering::Acquire) & COLLECT != 0 {
        st.collecting = true;
        while st.active > 0 {
            st = wait(st);
        }
        run(&mut st);
        SAFEPOINT.fetch_and(!COLLECT, Ordering::AcqRel);
        st.collecting = false;
    }
    st.active += 1;
    CHANGED.notify_all();
    st.stats
}

fn is_heap(tag: u64) -> bool {
    matches!(tag, STR | FN | TUPLE | BOX | STRUCT | VEC2..=IMAGE | THREAD | CHANNEL | MUTEX | PACKED | MAP | SYNTAX)
}

/// Roughly the bytes an object takes.
fn size(v: Value) -> usize {
    unsafe {
        match v.tag {
            STR => 24 + v.as_str().len(),
            TUPLE => 24 + v.as_tuple().len() * 16,
            FN => 56 + v.as_closure().ncaptures as usize * 16,
            BOX => 16,
            STRUCT => 16 + v.as_struct().def.fields.len() * 16,
            VEC2..=MAT4 => float_count(v.tag) * 4,
            ARRAY => 32 + (*(v.bits as *const ArrayObj)).cap as usize * (*(v.bits as *const ArrayObj)).elem.stride(),
            IMAGE => 24 + (v.as_image().width * v.as_image().height * 16) as usize,
            MAP => crate::map::size(v),
            _ => 64,
        }
    }
}

/// The values an object holds, pushed for marking.
fn children(v: Value, out: &mut Vec<Value>) {
    unsafe {
        match v.tag {
            TUPLE => out.extend(v.as_tuple()),
            FN => {
                let c = v.as_closure();
                if c.ncaptures > 0 {
                    out.extend(std::slice::from_raw_parts(c.captures, c.ncaptures as usize));
                }
            }
            BOX => out.push(*(v.bits as *const Value)),
            // A field that keeps floats in its slot holds nothing of the heap.
            STRUCT => out.extend(v.slots().iter().zip(&v.as_struct().def.fields).filter(|(_, (_, ty))| !ty.inline()).map(|(slot, _)| *slot)),
            ARRAY => {
                let a = &*(v.bits as *const ArrayObj);
                let n = a.len as usize;
                if a.data.is_null() {
                    return;
                }
                match *a.elem {
                    Ty::Any | Ty::Or(_) | Ty::Fn(_) => out.extend(std::slice::from_raw_parts(a.data as *const Value, n)),
                    elem @ (Ty::Str | Ty::Struct(_) | Ty::Array(_) | Ty::Image | Ty::Map(_)) => {
                        out.extend(std::slice::from_raw_parts(a.data as *const u64, n).iter().map(|bits| Value { tag: elem.tag(), bits: *bits }))
                    }
                    // A `[Node?]` holds 0 for none.
                    Ty::Maybe(_) => out.extend(std::slice::from_raw_parts(a.data as *const u64, n).iter().filter(|b| **b != 0).map(|bits| Value { tag: STRUCT, bits: *bits })),
                    _ => {}
                }
            }
            THREAD | CHANNEL | MUTEX => threads::children(v, out),
            MAP => crate::map::children(v, out),
            _ => {}
        }
    }
}

/// Give an object's memory back.
unsafe fn free(tag: u64, addr: usize) {
    let slice = |ptr: *const Value, n: usize| {
        if n > 0 {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr as *mut Value, n)));
        }
    };
    match tag {
        STR => drop(Box::from_raw(addr as *mut String)),
        TUPLE => drop(Box::from_raw(addr as *mut Vec<Value>)),
        FN => {
            let c = Box::from_raw(addr as *mut Closure);
            slice(c.captures, c.ncaptures as usize);
        }
        BOX => drop(Box::from_raw(addr as *mut Value)),
        STRUCT => {
            let s = Box::from_raw(addr as *mut StructObj);
            slice(s.fields, s.def.fields.len());
        }
        VEC2..=MAT4 => drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(addr as *mut f32, float_count(tag)))),
        ARRAY => {
            let mut a = Box::from_raw(addr as *mut ArrayObj);
            a.release();
        }
        IMAGE => {
            let img = Box::from_raw(addr as *mut ImageObj);
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(img.data, (img.width * img.height * 4) as usize)));
        }
        THREAD | CHANNEL | MUTEX => threads::free(tag, addr),
        PACKED => crate::cstruct::free(addr),
        MAP => crate::map::free(addr),
        SYNTAX => crate::syntax::free(addr),
        _ => {}
    }
}

fn run(st: &mut State) {
    // Every thread is stopped, so their lists can be read.
    let mut pending: Vec<Value> = Vec::new();
    for t in st.threads.clone() {
        let t = unsafe { &mut *t };
        st.heap.extend(t.fresh.drain(..).map(|(addr, tag)| (addr, Obj { tag, marked: false })));
        pending.extend(&t.temps);
        for head in t.suspended.iter().copied().chain(std::iter::once(unsafe { (*t.frames).get() })) {
            frame_roots(head, |v| pending.push(v));
        }
    }
    for global in &st.globals {
        let cell = global.cell.load(Ordering::Acquire);
        if !cell.is_null() {
            pending.push(unsafe { *cell });
        }
    }
    pending.extend(st.pinned.keys().map(|(tag, bits)| Value { tag: *tag, bits: *bits }));

    // Mark. A value is followed only if the table has an object of its tag at its address.
    let (mut live_objects, mut live_bytes) = (0, 0);
    while let Some(v) = pending.pop() {
        if !is_heap(v.tag) {
            continue;
        }
        match st.heap.get_mut(&(v.bits as usize)) {
            Some(obj) if obj.tag as u64 == v.tag && !obj.marked => obj.marked = true,
            _ => continue,
        }
        live_objects += 1;
        live_bytes += size(v) + OVERHEAD;
        children(v, &mut pending);
    }

    // Sweep.
    let before = st.heap.len();
    st.heap.retain(|addr, obj| {
        if obj.marked {
            obj.marked = false;
            true
        } else {
            unsafe { free(obj.tag as u64, *addr) };
            false
        }
    });
    st.stats = Stats { collections: st.stats.collections + 1, live_objects, live_bytes, freed_objects: before - live_objects };
    // The heap may double before the next collection, unless the collector is being tested.
    st.threshold = every().unwrap_or(MINIMUM.max(live_bytes));
    THRESHOLD.store(st.threshold, Ordering::Release);
    ALLOCATED.store(0, Ordering::Release);
}
