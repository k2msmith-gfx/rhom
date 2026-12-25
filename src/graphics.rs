//! Vectors, matrices, quaternions, arrays and images at run time.
//!
//! Typed code works on these unboxed and mostly inline (see `codegen`). This
//! is what runs when the types are not known until the code runs, and it
//! holds the built-in functions that typed code does not inline.
//!
//! A vector, quaternion or matrix as an `any` is a pointer to its `f32`s. An
//! array and an image are references: a pointer to an object that changes in
//! place. Neither is safe to change from two threads at once.

use crate::gc;
use crate::runtime::{call, fail, raise, unusable, Raised};
use crate::types::{array_of, Kind, Ty};
use crate::value::*;
use std::alloc::{alloc_zeroed, dealloc, realloc, Layout};

// Arrays

/// A growable array. Compiled code reads `data` and `len` by offset.
#[repr(C)]
pub struct ArrayObj {
    pub data: *mut u8,
    pub pad: crate::value::Pad,
    pub len: u64,
    pub cap: u64,
    /// The type of every element; `Ty::Any` for an array that mixes types.
    pub elem: &'static Ty,
}

impl ArrayObj {
    pub fn new(elem: Ty) -> ArrayObj {
        let Ty::Array(elem) = array_of(elem) else { unreachable!() };
        ArrayObj { data: std::ptr::null_mut(), pad: crate::value::PAD, len: 0, cap: 0, elem }
    }

    fn stride(&self) -> usize {
        self.elem.stride()
    }

    pub(crate) fn reserve(&mut self, total: u64) {
        if total <= self.cap {
            return;
        }
        let cap = total.max(self.cap * 2).max(4);
        let layout = |n: u64| Layout::from_size_align(n as usize * self.stride(), 16).unwrap();
        unsafe {
            self.data = if self.data.is_null() { alloc_zeroed(layout(cap)) } else { realloc(self.data, layout(self.cap), layout(cap).size()) };
        }
        gc::grew((cap - self.cap) as usize * self.stride());
        self.cap = cap;
    }

    /// Give the elements' memory back. Only the collector calls this.
    pub fn release(&mut self) {
        if !self.data.is_null() {
            unsafe { dealloc(self.data, Layout::from_size_align(self.cap as usize * self.stride(), 16).unwrap()) };
            self.data = std::ptr::null_mut();
        }
    }

    pub fn get(&self, i: usize) -> Value {
        debug_assert!(i < self.len as usize);
        unsafe {
            let at = self.data.add(i * self.stride());
            match *self.elem {
                Ty::Any | Ty::Or(_) | Ty::Fn(_) => *(at as *const Value),
                Ty::Bool => Value::bool(*at != 0),
                ty if ty.floats() > 0 => Value::floats(ty.tag(), std::slice::from_raw_parts(at as *const f32, ty.floats() as usize)),
                ty => ty.value_from(*(at as *const u64)),
            }
        }
    }

    /// Store a value that `fit` has accepted for this array.
    pub(crate) fn put(&mut self, i: usize, v: Value) {
        unsafe {
            let at = self.data.add(i * self.stride());
            match *self.elem {
                Ty::Any | Ty::Or(_) | Ty::Fn(_) => *(at as *mut Value) = v,
                Ty::Bool => *at = v.bits as u8,
                ty if ty.floats() > 0 => std::ptr::copy_nonoverlapping(v.bits as *const f32, at as *mut f32, ty.floats() as usize),
                _ => *(at as *mut u64) = v.bits,
            }
        }
    }

    /// The value as this array stores it, or an error if its type is not the array's.
    fn fit(&self, v: Value) -> Result<Value, Value> {
        match (*self.elem, v.tag) {
            (Ty::Float, INT) => Ok(Value::float(v.bits as i64 as f64)),
            (elem, _) if elem.fit_value(v).is_some() => Ok(v),
            (elem, _) => {
                let hint = format!("this array holds only {0} values; an array made with `[any]()` can hold values of any type", elem.name());
                Err(fail(format!("an element of {} must be {}, but this is {}", Kind::of(Value::array_ref(self)).a(), elem.kind().a(), Kind::of(v).a()), 0, Some(&hint)))
            }
        }
    }

    fn push(&mut self, v: Value) {
        self.reserve(self.len + 1);
        self.len += 1;
        self.put(self.len as usize - 1, v);
    }

    pub(crate) fn values(&self) -> Vec<Value> {
        (0..self.len as usize).map(|i| self.get(i)).collect()
    }
}

impl Value {
    pub fn array(a: ArrayObj) -> Value {
        let bytes = 32 + a.cap as usize * a.stride();
        gc::register(Value { tag: ARRAY, bits: leak(a) as u64 }, bytes)
    }

    fn array_ref(a: &ArrayObj) -> Value {
        Value { tag: ARRAY, bits: a as *const ArrayObj as u64 }
    }
}

/// The element type for an array of these values, where the program did not say.
pub(crate) fn infer(values: &[Value]) -> Ty {
    let Some(first) = values.first().map(|v| Ty::of(*v)) else { return Ty::Any };
    if values.iter().all(|v| Ty::of(*v) == first) {
        first
    } else if values.iter().all(|v| matches!(v.tag, INT | FLOAT)) {
        Ty::Float
    } else {
        Ty::Any
    }
}

pub(crate) fn array_from(elem: Ty, values: &[Value]) -> Result<Value, Value> {
    let mut a = ArrayObj::new(elem);
    a.reserve(values.len() as u64);
    for v in values {
        let v = a.fit(*v)?;
        a.push(v);
    }
    Ok(Value::array(a))
}

/// An array literal. `elem` is null where the compiler does not know the type of the elements.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_array(elem: *const Ty, n: u64, items: *const Value) -> Value {
    let values = if n == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(items, n as usize) } };
    let elem = if elem.is_null() { infer(values) } else { unsafe { *elem } };
    array_from(elem, values).unwrap_or_else(|e| e)
}

/// The value an element has when none is given.
fn zero(ty: Ty) -> Option<Value> {
    Some(match ty {
        Ty::Any | Ty::Or(_) => Value::NONE,
        Ty::Int => Value::int(0),
        Ty::Float => Value::float(0.0),
        Ty::Bool => Value::bool(false),
        Ty::Char => Value::char('\0'),
        Ty::Str => Value::str(String::new()),
        Ty::Quat => Value::floats(QUAT, &[0.0, 0.0, 0.0, 1.0]),
        Ty::Mat(n) => identity(n as usize),
        Ty::Vec(_) => Value::floats(ty.tag(), &vec![0.0; ty.floats() as usize]),
        Ty::Maybe(_) => Value::NONE,
        Ty::Struct(_) | Ty::Array(_) | Ty::Image | Ty::Map(_) | Ty::Fn(_) => return None,
    })
}

/// `[float](n, 0.0)`: an array of `n` elements, each `fill`. `given` says how many arguments there were.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_array_filled(elem: *const Ty, given: u64, n: Value, fill: Value) -> Value {
    let elem = unsafe { *elem };
    let mut a = ArrayObj::new(elem);
    if given == 0 {
        return Value::array(a);
    }
    if n.tag != INT || (n.bits as i64) < 0 {
        return fail(format!("the length of an array must be an int that is not negative, but this is {}", if n.tag == INT { n.display() } else { Kind::of(n).a() }), 0, None);
    }
    let fill = if given == 1 {
        match zero(elem) {
            Some(v) => v,
            None => {
                let hint = format!("give the value that every element starts with: `[{0}](n, value)`", elem.name());
                return fail(format!("{} has no value to start from", elem.kind().a()), 0, Some(&hint));
            }
        }
    } else {
        fill
    };
    let fill = match a.fit(fill) {
        Ok(v) => v,
        Err(e) => return e,
    };
    a.reserve(n.bits);
    for _ in 0..n.bits {
        a.push(fill);
    }
    Value::array(a)
}

fn out_of_range_text(what: &str, i: i64, len: u64) -> (String, String) {
    let hint = match len {
        0 => format!("the {what} is empty"),
        1 => format!("the only index of this {what} is 0"),
        _ => format!("the indices of this {what} go from 0 to {}", len - 1),
    };
    (format!("index {i} is out of range for {} of length {len}", if what == "array" { "an array".to_string() } else { format!("a {what}") }), hint)
}

fn out_of_range(what: &str, i: i64, len: u64) -> Value {
    let (msg, hint) = out_of_range_text(what, i, len);
    fail(msg, 0, Some(&hint))
}

/// Compiled code found an index out of range. The top byte of `what_at` is 0
/// for an array, 1 for a vector, 2 for a matrix.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_out_of_range(i: u64, len: u64, what_at: u64) -> Value {
    let what = ["array", "vector", "matrix"][(what_at >> 56) as usize];
    let (msg, hint) = out_of_range_text(what, i as i64, len);
    // The code that follows relies on the index, so there is no going on with another value.
    raise(Raised { msg, at: what_at & ((1 << 56) - 1), hint: Some(hint), fatal: true, ..Raised::default() })
}

/// Whether a value is an array of elements of a type, in `bits`.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_is_array(v: Value, elem: *const Ty) -> Value {
    Value { tag: NONE, bits: (v.tag == ARRAY && std::ptr::eq(v.as_array().elem, elem)) as u64 }
}

/// A range was given a step of 0.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_zero_step(at: u64) -> Value {
    raise(Raised { msg: "the step of a range cannot be 0".into(), at, hint: Some("the loop would never end; use a step such as 1 or -1".into()), fatal: true, ..Raised::default() })
}

fn index_of(v: Value, len: u64, what: &str) -> Result<usize, Value> {
    if v.tag != INT {
        return Err(fail(format!("an index must be an int, but this is {}", Kind::of(v).a()), 0, if v.tag == FLOAT { Some("`int(...)` drops the part after the point") } else { None }));
    }
    let i = v.bits as i64;
    if i < 0 || i as u64 >= len {
        return Err(out_of_range(what, i, len));
    }
    Ok(i as usize)
}

/// Byte `i` of a str, if a character starts there. Places in a str count bytes,
/// as `find` and `s.len` do, so one inside a character such as "é" is an error.
fn char_start(s: &str, i: usize) -> Result<usize, Value> {
    if s.is_char_boundary(i) {
        return Ok(i);
    }
    let start = (0..i).rev().find(|b| s.is_char_boundary(*b)).unwrap_or(0);
    let c = s[start..].chars().next().unwrap();
    Err(fail(
        format!("place {i} of this str is inside the character \"{c}\", which takes {} bytes from place {start}", c.len_utf8()),
        0,
        Some("places in a str count bytes, as `find` and `s.len` do; `for c in s` goes through its characters"),
    ))
}

/// One end of a slice: none for the start or the end of x.
fn slice_end(v: Value, none: u64, len: u64, which: &str) -> Result<u64, Value> {
    match v.tag {
        NONE => Ok(none),
        INT if (0..=len as i64).contains(&(v.bits as i64)) => Ok(v.bits),
        INT => Err(fail(
            format!("the {which} of a slice, {}, is outside 0 to {len}, the length", v.bits as i64),
            0,
            Some(&format!("a slice `x[a..b]` needs 0 <= a <= b <= {len} here; `x[a..]` goes to the end")),
        )),
        _ => Err(fail(format!("the {which} of a slice must be an int, but this is {}", Kind::of(v).a()), 0, if v.tag == FLOAT { Some("`int(...)` drops the part after the point") } else { None })),
    }
}

/// `x[a..b]`: the elements of an array, or the text of a str, from a up to but
/// not including b. A new array or str; x is not changed.
pub fn slice(x: Value, from: Value, to: Value) -> Result<Value, Value> {
    let len = match x.tag {
        ARRAY => x.as_array().len,
        STR => x.as_str().len() as u64,
        _ => return Err(fail(format!("this is {}, which cannot be sliced", Kind::of(x).a()), 0, Some("arrays and strs can be sliced, as in `a[1..3]`"))),
    };
    let (a, b) = (slice_end(from, 0, len, "start")?, slice_end(to, len, len, "end")?);
    if a > b {
        return Err(fail(format!("the start of a slice, {a}, is after its end, {b}"), 0, Some("in `x[a..b]` a comes first: `x[1..3]` is the elements at 1 and 2")));
    }
    if x.tag == STR {
        let s = x.as_str();
        return Ok(Value::str(s[char_start(s, a as usize)?..char_start(s, b as usize)?].to_string()));
    }
    let array = x.as_array();
    let items: Vec<Value> = (a..b).map(|i| array.get(i as usize)).collect();
    array_from(*array.elem, &items)
}

unsafe extern "C" fn builtin_slice(_: *const Closure, _: u64, argv: *const Value) -> Value {
    slice(*argv, *argv.add(1), *argv.add(2)).unwrap_or_else(|e| e)
}

/// The value a `for` loop goes through: a str's characters, as an array of chars.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_for_start(v: Value, at: u64) -> Value {
    match v.tag {
        STR => {
            let chars: Vec<Value> = v.as_str().chars().map(Value::char).collect();
            array_from(Ty::Char, &chars).unwrap_or_else(|e| e)
        }
        // An array or a map is gone through as it is; anything else is an error.
        _ => {
            let checked = rhom_for_length(v, at);
            if checked.tag == ERROR { checked } else { v }
        }
    }
}

fn wrong_index_count(what: &str, takes: &str, given: usize) -> Value {
    fail(format!("{what} is indexed with {takes}, but this gives {given}"), 0, None)
}

/// `a[i]`, `v[i]`, `m[c, r]`, `img[x, y]` for a value that is not a struct with its own `[]`.
pub fn index(args: &[Value]) -> Value {
    let (object, indices) = (args[0], &args[1..]);
    let one = |what: &str| if indices.len() == 1 { Ok(indices[0]) } else { Err(wrong_index_count(what, "one index", indices.len())) };
    let result = (|| match object.tag {
        ARRAY => {
            let a = object.as_array();
            Ok(a.get(index_of(one("an array")?, a.len, "array")?))
        }
        VEC2..=QUAT => {
            let xs = object.as_floats();
            Ok(Value::float(xs[index_of(one("a vector")?, xs.len() as u64, "vector")?] as f64))
        }
        MAT2..=MAT4 => {
            let n = (object.tag - MAT2) as usize + 2;
            let xs = object.as_floats();
            match indices {
                [c] => {
                    let c = index_of(*c, n as u64, "matrix")?;
                    Ok(Value::floats(VEC2 + n as u64 - 2, &xs[c * n..c * n + n]))
                }
                [c, r] => Ok(Value::float(xs[index_of(*c, n as u64, "matrix")? * n + index_of(*r, n as u64, "matrix")?] as f64)),
                _ => Err(wrong_index_count("a matrix", "a column, or a column and a row", indices.len())),
            }
        }
        IMAGE => {
            let img = object.as_image();
            let [x, y] = indices else { return Err(wrong_index_count("an image", "two indices, x and y", indices.len())) };
            let at = img.pixel(*x, *y)?;
            Ok(Value::floats(VEC4, unsafe { std::slice::from_raw_parts(at, 4) }))
        }
        STR => {
            let s = object.as_str();
            let i = index_of(one("a str")?, s.len() as u64, "str")?;
            Ok(Value::char(s[char_start(s, i)?..].chars().next().unwrap()))
        }
        MAP => match indices {
            [k] => Ok(crate::map::get(object, *k)),
            _ => Err(fail(format!("a map is looked up with one key, but this gives {}", indices.len()), 0, Some("write `m[key]`; for a key of two parts use a tuple, `m[(x, y)]`"))),
        },
        _ => {
            let hint = match object.tag {
                STRUCT => "to index a struct, define `fn [](...)` for it",
                TUPLE => "a tuple's parts are read with `t.0`, `t.1`, ...",
                _ => "arrays, strs, maps, vectors, matrices and images can be indexed",
            };
            Err(fail(format!("this is {}, which cannot be indexed", Kind::of(object).a()), 0, Some(hint)))
        }
    })();
    result.unwrap_or_else(|e| e)
}

/// `a[i] = v`, `img[x, y] = c`.
pub fn index_set(args: &[Value]) -> Value {
    let (object, indices, v) = (args[0], &args[1..args.len() - 1], args[args.len() - 1]);
    let result = (|| match object.tag {
        ARRAY => {
            let a = object.as_array();
            let [i] = indices else { return Err(wrong_index_count("an array", "one index", indices.len())) };
            let i = index_of(*i, a.len, "array")?;
            let v = a.fit(v)?;
            a.put(i, v);
            Ok(Value::NONE)
        }
        IMAGE => {
            let img = object.as_image();
            let [x, y] = indices else { return Err(wrong_index_count("an image", "two indices, x and y", indices.len())) };
            let at = img.pixel(*x, *y)?;
            let rgba = match v.tag {
                VEC3 => [v.as_floats()[0], v.as_floats()[1], v.as_floats()[2], 1.0],
                VEC4 => v.as_floats().try_into().unwrap(),
                _ => return Err(fail(format!("a pixel must be a vec3 or a vec4, but this is {}", Kind::of(v).a()), 0, Some("a colour is `vec3(red, green, blue)` with parts from 0 to 1"))),
            };
            unsafe { std::ptr::copy_nonoverlapping(rgba.as_ptr(), at, 4) };
            Ok(Value::NONE)
        }
        MAP => match indices {
            [k] => Ok(crate::map::set(object, *k, v)),
            _ => Err(fail(format!("a map is given a value with one key, but this gives {}", indices.len()), 0, Some("write `m[key] = value`; for a key of two parts use a tuple, `m[(x, y)]`"))),
        },
        VEC2..=MAT4 => Err(fail(
            format!("a part of {} cannot be assigned by index here", Kind::of(object).a()),
            0,
            Some("assign by name, as in `v.x = 1.0`, or give the variable its type (`var v: vec3 = ...`) so that the compiler knows it is not an array"),
        )),
        _ => {
            let hint = if object.tag == STRUCT { "to assign by index to a struct, define `fn []=(...)` for it" } else { "arrays, maps and images can be assigned by index" };
            Err(fail(format!("this is {}, which cannot be assigned by index", Kind::of(object).a()), 0, Some(hint)))
        }
    })();
    result.unwrap_or_else(|e| e)
}

/// For a `for` loop over a value whose type is not known: its length, or an error.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_for_length(v: Value, at: u64) -> Value {
    match v.tag {
        ARRAY => Value::int(v.as_array().len as i64),
        MAP => Value::int(v.as_map().entries.len() as i64),
        _ => fail(
            format!("`for` goes through an array, a str, a map or a range, but this is {}", Kind::of(v).a()),
            at,
            Some(if v.tag == INT { "to count, use a range: `for i in 0..n { ... }`" } else { "use an array, or a range such as `0..n`" }),
        ),
    }
}

/// Element `i` of an array in a `for` loop, or `none` if the array has become shorter.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_for_item(v: Value, i: u64) -> Value {
    if v.tag == MAP {
        return crate::map::item(v, i);
    }
    let a = v.as_array();
    if i < a.len { a.get(i as usize) } else { Value::NONE }
}

fn concat(a: Value, b: Value) -> Value {
    let (x, y) = (a.as_array(), b.as_array());
    let elem = if std::ptr::eq(x.elem, y.elem) { *x.elem } else { Ty::Any };
    let all: Vec<Value> = x.values().into_iter().chain(y.values()).collect();
    array_from(elem, &all).unwrap_or_else(|e| e)
}

unsafe fn array_arg(name: &str, argv: *const Value) -> Result<&'static mut ArrayObj, Value> {
    let v = *argv;
    if v.tag == ARRAY { Ok(v.as_array()) } else { Err(unusable(name, "an array as its first argument", v)) }
}

unsafe extern "C" fn builtin_push(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let a = array_arg("push", argv)?;
        let v = a.fit(*argv.add(1))?;
        a.push(v);
        Ok(Value::NONE)
    })()
    .unwrap_or_else(|e| e)
}

unsafe extern "C" fn builtin_pop(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let a = array_arg("pop", argv)?;
        if a.len == 0 {
            return Err(fail("`pop` takes the last element of an array, but this array is empty".into(), 0, Some("check `a.len > 0` first")));
        }
        let v = a.get(a.len as usize - 1);
        a.len -= 1;
        Ok(v)
    })()
    .unwrap_or_else(|e| e)
}

unsafe extern "C" fn builtin_insert(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let a = array_arg("insert", argv)?;
        // Inserting at the length appends.
        let i = index_of(*argv.add(1), a.len + 1, "array")?;
        let v = a.fit(*argv.add(2))?;
        a.reserve(a.len + 1);
        let stride = a.stride();
        std::ptr::copy(a.data.add(i * stride), a.data.add((i + 1) * stride), (a.len as usize - i) * stride);
        a.len += 1;
        a.put(i, v);
        Ok(Value::NONE)
    })()
    .unwrap_or_else(|e| e)
}

unsafe extern "C" fn builtin_remove(_: *const Closure, _: u64, argv: *const Value) -> Value {
    if (*argv).tag == MAP {
        return crate::map::remove(*argv, *argv.add(1));
    }
    (|| {
        let a = array_arg("remove", argv)?;
        let i = index_of(*argv.add(1), a.len, "array")?;
        let v = a.get(i);
        let stride = a.stride();
        std::ptr::copy(a.data.add((i + 1) * stride), a.data.add(i * stride), (a.len as usize - i - 1) * stride);
        a.len -= 1;
        Ok(v)
    })()
    .unwrap_or_else(|e| e)
}

unsafe extern "C" fn builtin_clear(_: *const Closure, _: u64, argv: *const Value) -> Value {
    if (*argv).tag == MAP {
        return crate::map::clear(*argv);
    }
    array_arg("clear", argv).map_or_else(|e| e, |a| {
        a.len = 0;
        Value::NONE
    })
}

unsafe extern "C" fn builtin_copy(_: *const Closure, _: u64, argv: *const Value) -> Value {
    if (*argv).tag == MAP {
        return crate::map::copy(*argv);
    }
    array_arg("copy", argv).and_then(|a| array_from(*a.elem, &a.values())).unwrap_or_else(|e| e)
}

/// `len(x)`, which `x.len()` calls: the same as `x.len`.
unsafe extern "C" fn builtin_len(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let v = *argv;
    match v.tag {
        ARRAY => Value::int(v.as_array().len as i64),
        STR => Value::int(v.as_str().len() as i64),
        MAP => Value::int(v.as_map().entries.len() as i64),
        _ => fail(
            format!("`len` is the length of an array, a map or a str, but this is {}", Kind::of(v).a()),
            0,
            Some("an image has `.width` and `.height`; a struct has the fields it was declared with"),
        ),
    }
}

unsafe extern "C" fn builtin_reverse(_: *const Closure, _: u64, argv: *const Value) -> Value {
    array_arg("reverse", argv)
        .and_then(|a| {
            let mut values = a.values();
            values.reverse();
            array_from(*a.elem, &values)
        })
        .unwrap_or_else(|e| e)
}

/// `sum(a)`: the elements added up. Ints give an int, numbers a float,
/// vectors a vector, and an empty array 0.
unsafe extern "C" fn builtin_sum(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let a = array_arg("sum", argv)?;
        let values = a.values();
        let mut total = match values.first() {
            Some(first) => *first,
            None => return Ok(if *a.elem == Ty::Float { Value::float(0.0) } else { Value::int(0) }),
        };
        for (i, v) in values.iter().enumerate() {
            let next = match (total.tag, v.tag) {
                _ if i == 0 => Some(total),
                (INT, INT) => (total.bits as i64).checked_add(v.bits as i64).map(Value::int),
                (INT | FLOAT, INT | FLOAT) => {
                    let f = |x: Value| if x.tag == INT { x.bits as i64 as f64 } else { f64::from_bits(x.bits) };
                    Some(Value::float(f(total) + f(*v)))
                }
                (x, y) if x == y && v.is_floats() => binary("+", total, *v),
                _ => None,
            };
            if i == 0 && !matches!(v.tag, INT | FLOAT) && !v.is_floats() {
                return Err(fail(format!("`sum` adds numbers or vectors, but element 0 is {}", Kind::of(*v).a()), 0, Some("to join strs use `join(array, \"\")`; for anything else write a loop")));
            }
            total = match next {
                Some(t) => t,
                None if total.tag == INT && v.tag == INT => return Err(fail("the sum is too large for an int".to_string(), 0, Some("an array of floats has no such limit: `map(a, float)`"))),
                None => return Err(fail(format!("`sum` cannot add {} to {}, at element {i}", Kind::of(*v).a(), Kind::of(total).a()), 0, Some("every element must be a number, or every one a vector of the same size"))),
            };
        }
        Ok(total)
    })()
    .unwrap_or_else(|e| e)
}

/// `zip(a, b)`: an array of pairs `(a[i], b[i])`, as long as the shorter.
unsafe extern "C" fn builtin_zip(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let a = array_arg("zip", argv)?.values();
        let second = *argv.add(1);
        if second.tag != ARRAY {
            return Err(unusable("zip", "an array as its second argument", second));
        }
        let pairs: Vec<Value> = a.iter().zip(second.as_array().values()).map(|(x, y)| Value::tuple(vec![*x, y])).collect();
        array_from(infer(&pairs), &pairs)
    })()
    .unwrap_or_else(|e| e)
}

/// `enumerate(a)`: an array of pairs `(i, a[i])`.
unsafe extern "C" fn builtin_enumerate(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let a = array_arg("enumerate", argv)?.values();
        let pairs: Vec<Value> = a.iter().enumerate().map(|(i, x)| Value::tuple(vec![Value::int(i as i64), *x])).collect();
        array_from(infer(&pairs), &pairs)
    })()
    .unwrap_or_else(|e| e)
}

/// `sort(a)` and `sort(a, before)`: a new array in order. Without a
/// function, numbers go from small to large and strs as a dictionary has
/// them; `before(x, y)` says whether x comes before y. Elements that are
/// equal keep their order.
unsafe extern "C" fn builtin_sort(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    (|| {
        if argc == 0 || argc > 2 {
            return Err(fail(
                format!("`sort` takes an array, and perhaps a function, but it was given {argc} values"),
                0,
                Some("`sort(a)` puts numbers or strs in order; `sort(a, fn(x, y) { x.age < y.age })` puts them in the order the function says"),
            ));
        }
        let a = array_arg("sort", argv)?;
        let values = a.values();
        let held = gc::Temp::new();
        let sorted = if argc == 2 {
            let f = function_arg("sort", *argv.add(1))?;
            let mut failed = None;
            let out = merge_sort(values, &mut |x, y| {
                if failed.is_some() {
                    return false;
                }
                let r = call(f, &[held.keep(x), held.keep(y)]);
                match r.tag {
                    BOOL => r.bits != 0,
                    ERROR => {
                        failed = Some(r);
                        false
                    }
                    _ => {
                        failed = Some(fail(
                            format!("the function given to `sort` must give a bool, but it gave {}", Kind::of(r).a()),
                            0,
                            Some("it says whether its first value comes before its second, as in `fn(x, y) { x < y }`"),
                        ));
                        false
                    }
                }
            });
            if let Some(e) = failed {
                return Err(e);
            }
            out
        } else if values.iter().all(|v| v.tag == INT) {
            merge_sort(values, &mut |x, y| (x.bits as i64) < (y.bits as i64))
        } else if values.iter().all(|v| matches!(v.tag, INT | FLOAT)) {
            let number = |v: Value| if v.tag == INT { v.bits as i64 as f64 } else { f64::from_bits(v.bits) };
            merge_sort(values, &mut |x, y| number(x).total_cmp(&number(y)).is_lt())
        } else if values.iter().all(|v| v.tag == CHAR) {
            merge_sort(values, &mut |x, y| x.bits < y.bits)
        } else if values.iter().all(|v| v.tag == STR) {
            merge_sort(values, &mut |x, y| x.as_str() < y.as_str())
        } else {
            let odd = values.iter().find(|v| !matches!(v.tag, INT | FLOAT | STR | CHAR)).copied().unwrap_or(values[0]);
            return Err(fail(
                format!("`sort` alone puts numbers, strs or chars in order, but this array has {}", Kind::of(odd).a()),
                0,
                Some("give `sort` a function that says which of two comes first: `sort(a, fn(x, y) { x.age < y.age })`"),
            ));
        };
        array_from(*a.elem, &sorted)
    })()
    .unwrap_or_else(|e| e)
}

/// A stable merge sort that only asks `before`, so a function that is not a
/// consistent order gives some order, never a failure.
fn merge_sort(values: Vec<Value>, before: &mut dyn FnMut(Value, Value) -> bool) -> Vec<Value> {
    if values.len() <= 1 {
        return values;
    }
    let mut right = values;
    let left = right.drain(..right.len() / 2).collect();
    let (left, right) = (merge_sort(left, before), merge_sort(right, before));
    let mut out = Vec::with_capacity(left.len() + right.len());
    let (mut i, mut j) = (0, 0);
    while i < left.len() && j < right.len() {
        // The right one goes first only if it is strictly before, so equal ones keep their order.
        if before(right[j], left[i]) {
            out.push(right[j]);
            j += 1;
        } else {
            out.push(left[i]);
            i += 1;
        }
    }
    out.extend_from_slice(&left[i..]);
    out.extend_from_slice(&right[j..]);
    out
}

unsafe fn function_arg(name: &str, v: Value) -> Result<Value, Value> {
    if v.tag == FN { Ok(v) } else { Err(unusable(name, "a function to apply", v)) }
}

unsafe extern "C" fn builtin_map(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let a = array_arg("map", argv)?;
        let f = function_arg("map", *argv.add(1))?;
        let mut out = Vec::with_capacity(a.len as usize);
        let held = gc::Temp::new();
        for v in a.values() {
            let r = held.keep(call(f, &[held.keep(v)]));
            if r.tag == ERROR {
                return Err(r);
            }
            out.push(r);
        }
        array_from(if out.is_empty() { *a.elem } else { infer(&out) }, &out)
    })()
    .unwrap_or_else(|e| e)
}

unsafe extern "C" fn builtin_filter(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let a = array_arg("filter", argv)?;
        let f = function_arg("filter", *argv.add(1))?;
        let mut out = Vec::new();
        let held = gc::Temp::new();
        for v in a.values() {
            let keep = call(f, &[held.keep(v)]);
            match keep.tag {
                ERROR => return Err(keep),
                BOOL => {
                    if keep.bits != 0 {
                        out.push(v)
                    }
                }
                _ => return Err(fail(format!("the function given to `filter` must answer true or false, but it gave {}", Kind::of(keep).a()), 0, None)),
            }
        }
        array_from(*a.elem, &out)
    })()
    .unwrap_or_else(|e| e)
}

unsafe extern "C" fn builtin_fold(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let a = array_arg("fold", argv)?;
        let f = function_arg("fold", *argv.add(2))?;
        let mut acc = *argv.add(1);
        let held = gc::Temp::new();
        held.keep(acc);
        for v in a.values() {
            held.keep(v);
            acc = held.keep(call(f, &[acc, v]));
            if acc.tag == ERROR {
                return Err(acc);
            }
        }
        Ok(acc)
    })()
    .unwrap_or_else(|e| e)
}

// Vectors, quaternions and matrices

fn num(v: Value) -> Option<f64> {
    match v.tag {
        INT => Some(v.bits as i64 as f64),
        FLOAT => Some(f64::from_bits(v.bits)),
        _ => None,
    }
}

fn vec_tag(n: usize) -> u64 {
    VEC2 + n as u64 - 2
}

fn mat_size(tag: u64) -> usize {
    (tag - MAT2) as usize + 2
}

fn is_vec(v: Value) -> bool {
    (VEC2..=VEC4).contains(&v.tag)
}

fn is_mat(v: Value) -> bool {
    (MAT2..=MAT4).contains(&v.tag)
}

fn identity(n: usize) -> Value {
    let mut m = vec![0.0f32; n * n];
    (0..n).for_each(|i| m[i * n + i] = 1.0);
    Value::floats(MAT2 + n as u64 - 2, &m)
}

/// Compiled code boxes a vector, quaternion or matrix: copy its floats to the heap.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_floats(tag: u64, xs: *const f32) -> Value {
    Value::floats(tag, unsafe { std::slice::from_raw_parts(xs, float_count(tag)) })
}

/// Which parts a name such as `xy`, `zyx` or `rgb` selects from a vector of `n` parts.
pub fn swizzle(n: usize, name: &str) -> Option<Vec<u32>> {
    if name.is_empty() || name.len() > 4 {
        return None;
    }
    ["xyzw", "rgba"].iter().find_map(|set| name.chars().map(|c| set.find(c).filter(|i| *i < n).map(|i| i as u32)).collect())
}

/// The error for a name after the dot that a vector does not have.
pub fn no_swizzle(kind: Kind, n: usize, name: &str) -> (String, String) {
    let parts = &"xyzw"[..n];
    let colours = &"rgba"[..n];
    (
        format!("{} has no part `{name}`", kind.a()),
        format!("its parts are {} (or {}), and they can be combined, as in `.{}`", parts.chars().map(|c| c.to_string()).collect::<Vec<_>>().join(", "), colours, &parts[..2]),
    )
}

/// `v.name` for a value that is not a struct: `Ok(None)` if this kind of value has nothing after a dot.
pub fn field(v: Value, name: &str) -> Result<Option<Value>, (String, String)> {
    // `.ptr` and `.bytes`, for C.
    if let Some(found) = crate::ffi::member(v, name) {
        return Ok(Some(found));
    }
    match v.tag {
        TUPLE => tuple_part(v, name).map(|i| Some(v.as_tuple()[i])),
        VEC2..=QUAT => {
            let xs = v.as_floats();
            match swizzle(xs.len(), name) {
                Some(parts) if v.tag == QUAT && parts.len() > 1 => Err((format!("a quat has no part `{name}`"), "its parts are x, y, z and w, one at a time".into())),
                Some(parts) if parts.len() == 1 => Ok(Some(Value::float(xs[parts[0] as usize] as f64))),
                Some(parts) => Ok(Some(Value::floats(vec_tag(parts.len()), &parts.iter().map(|i| xs[*i as usize]).collect::<Vec<_>>()))),
                None => Err(no_swizzle(Kind::of(v), xs.len(), name)),
            }
        }
        ARRAY if name == "len" => Ok(Some(Value::int(v.as_array().len as i64))),
        MAP => match crate::map::member(v, name) {
            Some(found) => Ok(Some(found)),
            None => Err(crate::map::no_member(name)),
        },
        STR => match crate::text::member(v.as_str(), name) {
            Some(found) => Ok(Some(found)),
            None => Err((format!("a str has no `{name}`"), "a str has `.len`, its length in bytes, and `.chars`, how many characters it has".into())),
        },
        IMAGE if name == "width" => Ok(Some(Value::int(v.as_image().width as i64))),
        IMAGE if name == "height" => Ok(Some(Value::int(v.as_image().height as i64))),
        ARRAY | IMAGE => Err(no_member(Kind::of(v), name)),
        SYNTAX => crate::syntax::member(v, name).map(Some),
        _ => Ok(None),
    }
}

/// The error for a name after the dot that an array or an image does not have.
pub fn no_member(kind: Kind, name: &str) -> (String, String) {
    if kind.tag == ARRAY {
        (format!("an array has no `{name}`"), format!("an array has `.len`; to call a function `{name}` on it, add the brackets: `.{name}()`"))
    } else {
        (format!("an image has no `{name}`"), format!("an image has `.width` and `.height`; to call a function `{name}` on it, add the brackets: `.{name}()`"))
    }
}

/// A copy of a vector with the parts that `name` selects replaced.
/// Which part of a tuple `t.0`, `t.1` names.
fn tuple_part(t: Value, name: &str) -> Result<usize, (String, String)> {
    let n = t.as_tuple().len();
    let parts = if n == 1 { "its one part is `.0`".to_string() } else { format!("its parts are `.0` to `.{}`", n - 1) };
    match name.parse::<usize>() {
        Ok(i) if i < n => Ok(i),
        Ok(i) => Err((format!("this tuple has {n} part{}, so it has no part {i}", if n == 1 { "" } else { "s" }), parts)),
        Err(_) => Err((format!("a tuple has no field `{name}`"), format!("{parts}, or take it apart with `let (a, b) = t`"))),
    }
}

pub fn with_field(v: Value, name: &str, new: Value) -> Result<Option<Value>, (String, String)> {
    // A tuple is a value: `t.0 = x` gives the variable a new tuple.
    if v.tag == TUPLE {
        let i = tuple_part(v, name)?;
        let mut parts = v.as_tuple().to_vec();
        parts[i] = new;
        return Ok(Some(Value::tuple(parts)));
    }
    if !(VEC2..=QUAT).contains(&v.tag) {
        return Ok(None);
    }
    let mut xs = v.as_floats().to_vec();
    let Some(parts) = swizzle(xs.len(), name) else { return Err(no_swizzle(Kind::of(v), xs.len(), name)) };
    if (1..parts.len()).any(|i| parts[..i].contains(&parts[i])) {
        return Err((format!("`{name}` names a part twice, so it cannot be assigned"), "name each part once, as in `.xy`".into()));
    }
    let wrong = |want: String| (format!("`.{name}` must be given {want}, but this is {}", Kind::of(new).a()), "the value on the right must have as many parts as are named".to_string());
    match (parts.len(), num(new)) {
        (1, Some(x)) => xs[parts[0] as usize] = x as f32,
        (1, None) => return Err(wrong("a number".into())),
        (n, _) if new.tag == vec_tag(n) => parts.iter().zip(new.as_floats()).for_each(|(i, x)| xs[*i as usize] = *x),
        (n, _) => return Err(wrong(format!("a vec{n}"))),
    }
    Ok(Some(Value::floats(v.tag, &xs)))
}

fn cross(a: &[f32], b: &[f32]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

fn mat_vec(n: usize, m: &[f32], v: &[f32]) -> Vec<f32> {
    (0..n).map(|r| (0..n).map(|c| m[c * n + r] * v[c]).sum()).collect()
}

fn quat_mul(a: &[f32], b: &[f32]) -> [f32; 4] {
    let c = cross(a, b);
    [a[3] * b[0] + b[3] * a[0] + c[0], a[3] * b[1] + b[3] * a[1] + c[1], a[3] * b[2] + b[3] * a[2] + c[2], a[3] * b[3] - dot(&a[..3], &b[..3])]
}

fn quat_rotate(q: &[f32], v: &[f32]) -> [f32; 3] {
    let t = cross(q, v).map(|x| 2.0 * x);
    let u = cross(q, &t);
    [v[0] + q[3] * t[0] + u[0], v[1] + q[3] * t[1] + u[1], v[2] + q[3] * t[2] + u[2]]
}

/// An arithmetic operator where a vector, quaternion or matrix is involved.
/// `None` if the operator is not defined for these two values.
pub fn binary(op: &str, a: Value, b: Value) -> Option<Value> {
    let apply = |x: f32, y: f32| match op {
        "+" => x + y,
        "-" => x - y,
        "*" => x * y,
        _ => x / y,
    };
    if !matches!(op, "+" | "-" | "*" | "/") {
        return None;
    }
    let each = |tag: u64, xs: &[f32], ys: &[f32]| Some(Value::floats(tag, &xs.iter().zip(ys).map(|(x, y)| apply(*x, *y)).collect::<Vec<_>>()));
    match (a.is_floats(), b.is_floats()) {
        (true, true) => {
            let (xs, ys) = (a.as_floats(), b.as_floats());
            match (a.tag, b.tag, op) {
                (QUAT, QUAT, "*") => Some(Value::floats(QUAT, &quat_mul(xs, ys))),
                (QUAT, VEC3, "*") => Some(Value::floats(VEC3, &quat_rotate(xs, ys))),
                (MAT2..=MAT4, MAT2..=MAT4, "*") if a.tag == b.tag => {
                    let n = mat_size(a.tag);
                    Some(Value::floats(a.tag, &(0..n).flat_map(|c| mat_vec(n, xs, &ys[c * n..c * n + n])).collect::<Vec<_>>()))
                }
                (MAT2..=MAT4, VEC2..=VEC4, "*") if mat_size(a.tag) == ys.len() => Some(Value::floats(b.tag, &mat_vec(ys.len(), xs, ys))),
                (MAT2..=MAT4, _, "*" | "/") | (QUAT, _, "/") => None,
                _ if a.tag == b.tag => each(a.tag, xs, ys),
                _ => None,
            }
        }
        (true, false) => {
            let y = num(b)? as f32;
            let xs = a.as_floats();
            each(a.tag, xs, &vec![y; xs.len()])
        }
        (false, true) => {
            let x = num(a)? as f32;
            let ys = b.as_floats();
            // A number cannot be divided by a matrix or a quaternion.
            if op == "/" && !is_vec(b) {
                return None;
            }
            each(b.tag, &vec![x; ys.len()], ys)
        }
        (false, false) => None,
    }
}

pub fn negate(v: Value) -> Value {
    Value::floats(v.tag, &v.as_floats().iter().map(|x| -x).collect::<Vec<_>>())
}

pub fn concat_arrays(a: Value, b: Value) -> Option<Value> {
    (a.tag == ARRAY && b.tag == ARRAY).then(|| concat(a, b))
}

/// A function of numbers applied to numbers, or part by part to vectors of
/// one size. A number among vectors is used for every part.
pub fn componentwise(name: &str, args: &[Value], f: impl Fn(&[f64]) -> f64) -> Value {
    let shape = args.iter().find(|v| v.is_floats()).map(|v| v.tag);
    for v in args {
        let fine = num(*v).is_some() || shape == Some(v.tag);
        if !fine {
            let needs = match (shape, v.is_floats()) {
                (Some(tag), true) => format!("vectors of one size, but it was given {} and", Kind { tag, def: None, elem: None, maybe: false }.a()),
                (_, _) if args.len() == 1 => "a number or a vector, but it was given".to_string(),
                _ => "numbers or vectors, but it was given".to_string(),
            };
            let hint = if v.tag == STR { Some("to read a number from text use `int(...)` or `float(...)`") } else { None };
            return fail(format!("`{name}` needs {needs} {}", Kind::of(*v).a()), 0, hint);
        }
    }
    let part = |v: &Value, i: usize| num(*v).unwrap_or_else(|| v.as_floats()[i] as f64);
    match shape {
        None => Value::float(f(&args.iter().map(|v| part(v, 0)).collect::<Vec<_>>())),
        Some(tag) => {
            let out: Vec<f32> = (0..float_count(tag)).map(|i| f(&args.iter().map(|v| part(v, i)).collect::<Vec<_>>()) as f32).collect();
            Value::floats(tag, &out)
        }
    }
}

/// The numbers in some constructor arguments, with vectors spread out.
fn spread(name: &str, args: &[Value]) -> Result<Vec<f32>, Value> {
    let mut out = Vec::new();
    for v in args {
        match (num(*v), v.is_floats()) {
            (Some(x), _) => out.push(x as f32),
            (None, true) => out.extend(v.as_floats()),
            _ => {
                let hint = if v.tag == STR { Some("to read a number from text use `float(...)`") } else { None };
                return Err(fail(format!("`{name}` is made from numbers and vectors, but it was given {}", Kind::of(*v).a()), 0, hint));
            }
        }
    }
    Ok(out)
}

fn wrong_parts(name: &str, n: usize, given: usize) -> Value {
    let example: Vec<String> = (1..=n).map(|i| i.to_string()).collect();
    fail(
        format!("`{name}` needs {n} numbers, or one number for every part, but it was given {given}"),
        0,
        Some(&format!("for example `{name}({})` or `{name}(0)`; a vector counts for as many numbers as it has parts", example.join(", "))),
    )
}

unsafe fn make_vec(name: &str, n: usize, argc: u64, argv: *const Value) -> Value {
    let args = std::slice::from_raw_parts(argv, argc as usize);
    let xs = match spread(name, args) {
        Ok(xs) => xs,
        Err(e) => return e,
    };
    match (xs.len(), args) {
        (1, _) => Value::floats(vec_tag(n), &vec![xs[0]; n]),
        (len, _) if len == n => Value::floats(vec_tag(n), &xs),
        // A longer vector is cut short: `vec3(v4)`.
        (len, [one]) if len > n && is_vec(*one) => Value::floats(vec_tag(n), &xs[..n]),
        (len, _) => wrong_parts(name, n, len),
    }
}

unsafe extern "C" fn builtin_vec2(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    make_vec("vec2", 2, argc, argv)
}

unsafe extern "C" fn builtin_vec3(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    make_vec("vec3", 3, argc, argv)
}

unsafe extern "C" fn builtin_vec4(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    make_vec("vec4", 4, argc, argv)
}

unsafe extern "C" fn builtin_quat(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    let args = std::slice::from_raw_parts(argv, argc as usize);
    match spread("quat", args) {
        Ok(xs) if xs.len() == 4 => Value::floats(QUAT, &xs),
        Ok(xs) if xs.is_empty() => Value::floats(QUAT, &[0.0, 0.0, 0.0, 1.0]),
        Ok(xs) => fail(format!("`quat` needs 4 numbers (x, y, z, w), but it was given {}", xs.len()), 0, Some("for a rotation about an axis use `axis_angle(axis, angle)`")),
        Err(e) => e,
    }
}

fn quat_to_mat3(q: &[f32]) -> [f32; 9] {
    let (x, y, z, w) = (q[0], q[1], q[2], q[3]);
    [
        1.0 - 2.0 * (y * y + z * z),
        2.0 * (x * y + z * w),
        2.0 * (x * z - y * w),
        2.0 * (x * y - z * w),
        1.0 - 2.0 * (x * x + z * z),
        2.0 * (y * z + x * w),
        2.0 * (x * z + y * w),
        2.0 * (y * z - x * w),
        1.0 - 2.0 * (x * x + y * y),
    ]
}

/// A matrix of size `n` from the top-left of one of size `from`; the rest is the identity.
fn resize(from: usize, m: &[f32], n: usize) -> Vec<f32> {
    let mut out = identity(n).as_floats().to_vec();
    for c in 0..from.min(n) {
        for r in 0..from.min(n) {
            out[c * n + r] = m[c * from + r];
        }
    }
    out
}

unsafe fn make_mat(name: &str, n: usize, argc: u64, argv: *const Value) -> Value {
    let args = std::slice::from_raw_parts(argv, argc as usize);
    let tag = MAT2 + n as u64 - 2;
    match args {
        [] => return identity(n),
        [m] if is_mat(*m) => return Value::floats(tag, &resize(mat_size(m.tag), m.as_floats(), n)),
        [q] if q.tag == QUAT && n >= 3 => return Value::floats(tag, &resize(3, &quat_to_mat3(q.as_floats()), n)),
        _ => {}
    }
    let xs = match spread(name, args) {
        Ok(xs) => xs,
        Err(e) => return e,
    };
    if xs.len() == 1 {
        // One number goes down the diagonal: `mat4(1)` is the identity.
        return Value::floats(tag, &identity(n).as_floats().iter().map(|i| i * xs[0]).collect::<Vec<_>>());
    }
    if xs.len() != n * n {
        return fail(
            format!("`{name}` needs {} numbers, column after column, but it was given {}", n * n, xs.len()),
            0,
            Some(&format!("`{name}()` is the identity; `{name}(a, b, ...)` takes {n} vec{n} columns or {} numbers", n * n)),
        );
    }
    Value::floats(tag, &xs)
}

unsafe extern "C" fn builtin_mat2(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    make_mat("mat2", 2, argc, argv)
}

unsafe extern "C" fn builtin_mat3(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    make_mat("mat3", 3, argc, argv)
}

unsafe extern "C" fn builtin_mat4(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    make_mat("mat4", 4, argc, argv)
}

/// The arguments of a built-in, each checked to be of the kind the function needs.
/// `kinds` has one letter per argument: `v` a vector, `3` a vec3, `n` a number, `m` a matrix, `q` a quat.
unsafe fn typed_args(name: &str, kinds: &str, argv: *const Value) -> Result<Vec<Value>, Value> {
    let args = std::slice::from_raw_parts(argv, kinds.len());
    for (i, (v, kind)) in args.iter().zip(kinds.chars()).enumerate() {
        let (fine, needs) = match kind {
            'v' => (is_vec(*v), "a vector"),
            '3' => (v.tag == VEC3, "a vec3"),
            'n' => (num(*v).is_some(), "a number"),
            'm' => (is_mat(*v), "a matrix"),
            _ => (v.tag == QUAT, "a quat"),
        };
        if !fine {
            let place = if kinds.len() == 1 { String::new() } else { format!(" as argument {}", i + 1) };
            let hint = match (kind, num(*v).is_some()) {
                ('v' | '3', true) => Some("make a vector with `vec3(x, y, z)`"),
                _ => None,
            };
            return Err(fail(format!("`{name}` needs {needs}{place}, but it was given {}", Kind::of(*v).a()), 0, hint));
        }
    }
    if kinds.starts_with("vv") && args[0].tag != args[1].tag {
        return Err(fail(format!("`{name}` needs two vectors of one size, but it was given {} and {}", Kind::of(args[0]).a(), Kind::of(args[1]).a()), 0, None));
    }
    Ok(args.to_vec())
}

fn length(xs: &[f32]) -> f32 {
    dot(xs, xs).sqrt()
}

fn normalized(xs: &[f32]) -> Vec<f32> {
    let len = length(xs);
    xs.iter().map(|x| x / len).collect()
}

unsafe extern "C" fn builtin_dot(_: *const Closure, _: u64, argv: *const Value) -> Value {
    typed_args("dot", "vv", argv).map_or_else(|e| e, |a| Value::float(dot(a[0].as_floats(), a[1].as_floats()) as f64))
}

unsafe extern "C" fn builtin_cross(_: *const Closure, _: u64, argv: *const Value) -> Value {
    typed_args("cross", "33", argv).map_or_else(|e| e, |a| Value::floats(VEC3, &cross(a[0].as_floats(), a[1].as_floats())))
}

unsafe extern "C" fn builtin_length(_: *const Closure, _: u64, argv: *const Value) -> Value {
    if (*argv).tag == ARRAY {
        return fail("`length` is the length of a vector; an array has `.len`".into(), 0, Some("write `a.len` for the number of elements"));
    }
    if (*argv).tag == QUAT {
        return Value::float(length((*argv).as_floats()) as f64);
    }
    typed_args("length", "v", argv).map_or_else(|e| e, |a| Value::float(length(a[0].as_floats()) as f64))
}

unsafe extern "C" fn builtin_normalize(_: *const Closure, _: u64, argv: *const Value) -> Value {
    if (*argv).tag == QUAT {
        return Value::floats(QUAT, &normalized((*argv).as_floats()));
    }
    typed_args("normalize", "v", argv).map_or_else(|e| e, |a| Value::floats(a[0].tag, &normalized(a[0].as_floats())))
}

unsafe extern "C" fn builtin_distance(_: *const Closure, _: u64, argv: *const Value) -> Value {
    typed_args("distance", "vv", argv).map_or_else(|e| e, |a| {
        let d: Vec<f32> = a[0].as_floats().iter().zip(a[1].as_floats()).map(|(x, y)| x - y).collect();
        Value::float(length(&d) as f64)
    })
}

unsafe extern "C" fn builtin_reflect(_: *const Closure, _: u64, argv: *const Value) -> Value {
    typed_args("reflect", "vv", argv).map_or_else(|e| e, |a| {
        let (i, n) = (a[0].as_floats(), a[1].as_floats());
        let d = 2.0 * dot(n, i);
        Value::floats(a[0].tag, &i.iter().zip(n).map(|(i, n)| i - d * n).collect::<Vec<_>>())
    })
}

unsafe extern "C" fn builtin_refract(_: *const Closure, _: u64, argv: *const Value) -> Value {
    typed_args("refract", "vvn", argv).map_or_else(|e| e, |a| {
        let (i, n, eta) = (a[0].as_floats(), a[1].as_floats(), num(a[2]).unwrap() as f32);
        let d = dot(n, i);
        let k = 1.0 - eta * eta * (1.0 - d * d);
        // No refracted ray: the light is reflected inside.
        let out: Vec<f32> = if k < 0.0 { vec![0.0; i.len()] } else { i.iter().zip(n).map(|(i, n)| eta * i - (eta * d + k.sqrt()) * n).collect() };
        Value::floats(a[0].tag, &out)
    })
}

unsafe extern "C" fn builtin_mix(_: *const Closure, _: u64, argv: *const Value) -> Value {
    componentwise("mix", std::slice::from_raw_parts(argv, 3), |x| x[0] + (x[1] - x[0]) * x[2])
}

unsafe extern "C" fn builtin_clamp(_: *const Closure, _: u64, argv: *const Value) -> Value {
    componentwise("clamp", std::slice::from_raw_parts(argv, 3), |x| x[0].max(x[1]).min(x[2]))
}

unsafe extern "C" fn builtin_smoothstep(_: *const Closure, _: u64, argv: *const Value) -> Value {
    componentwise("smoothstep", std::slice::from_raw_parts(argv, 3), |x| {
        let t = ((x[2] - x[0]) / (x[1] - x[0])).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    })
}

unsafe extern "C" fn builtin_transpose(_: *const Closure, _: u64, argv: *const Value) -> Value {
    typed_args("transpose", "m", argv).map_or_else(|e| e, |a| {
        let (n, m) = (mat_size(a[0].tag), a[0].as_floats());
        Value::floats(a[0].tag, &(0..n * n).map(|i| m[(i % n) * n + i / n]).collect::<Vec<_>>())
    })
}

/// Gauss-Jordan elimination on a column-major matrix. Returns the determinant and the inverse.
fn invert(n: usize, m: &[f32]) -> (f64, Vec<f32>) {
    let mut a: Vec<f64> = m.iter().map(|x| *x as f64).collect();
    let mut inv: Vec<f64> = identity(n).as_floats().iter().map(|x| *x as f64).collect();
    let mut det = 1.0;
    // Entry (row r, column c) is at c * n + r.
    for i in 0..n {
        let pivot = (i..n).max_by(|x, y| a[i * n + x].abs().total_cmp(&a[i * n + y].abs())).unwrap();
        if a[i * n + pivot] == 0.0 {
            return (0.0, inv.iter().map(|x| *x as f32).collect());
        }
        if pivot != i {
            for c in 0..n {
                a.swap(c * n + i, c * n + pivot);
                inv.swap(c * n + i, c * n + pivot);
            }
            det = -det;
        }
        let p = a[i * n + i];
        det *= p;
        for c in 0..n {
            a[c * n + i] /= p;
            inv[c * n + i] /= p;
        }
        for r in (0..n).filter(|r| *r != i) {
            let k = a[i * n + r];
            for c in 0..n {
                a[c * n + r] -= k * a[c * n + i];
                inv[c * n + r] -= k * inv[c * n + i];
            }
        }
    }
    (det, inv.iter().map(|x| *x as f32).collect())
}

unsafe extern "C" fn builtin_inverse(_: *const Closure, _: u64, argv: *const Value) -> Value {
    if (*argv).tag == QUAT {
        return builtin_conjugate(std::ptr::null(), 1, argv);
    }
    typed_args("inverse", "m", argv).map_or_else(|e| e, |a| match invert(mat_size(a[0].tag), a[0].as_floats()) {
        (det, _) if det == 0.0 => fail("this matrix has no inverse".into(), 0, Some("its determinant is 0: it flattens space, so what it does cannot be undone")),
        (_, inv) => Value::floats(a[0].tag, &inv),
    })
}

unsafe extern "C" fn builtin_determinant(_: *const Closure, _: u64, argv: *const Value) -> Value {
    typed_args("determinant", "m", argv).map_or_else(|e| e, |a| Value::float(invert(mat_size(a[0].tag), a[0].as_floats()).0))
}

unsafe extern "C" fn builtin_translate(_: *const Closure, _: u64, argv: *const Value) -> Value {
    typed_args("translate", "3", argv).map_or_else(|e| e, |a| {
        let mut m = identity(4).as_floats().to_vec();
        m[12..15].copy_from_slice(a[0].as_floats());
        Value::floats(MAT4, &m)
    })
}

unsafe extern "C" fn builtin_scale(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let v = *argv;
    let s = match (num(v), v.tag) {
        (Some(k), _) => [k as f32; 3],
        (None, VEC3) => v.as_floats().try_into().unwrap(),
        _ => return unusable("scale", "a number or a vec3", v),
    };
    let mut m = identity(4).as_floats().to_vec();
    (0..3).for_each(|i| m[i * 5] = s[i]);
    Value::floats(MAT4, &m)
}

fn axis_angle(axis: &[f32], angle: f32) -> [f32; 4] {
    let a = normalized(axis);
    let (s, c) = (angle / 2.0).sin_cos();
    [a[0] * s, a[1] * s, a[2] * s, c]
}

unsafe extern "C" fn builtin_axis_angle(_: *const Closure, _: u64, argv: *const Value) -> Value {
    typed_args("axis_angle", "3n", argv).map_or_else(|e| e, |a| Value::floats(QUAT, &axis_angle(a[0].as_floats(), num(a[1]).unwrap() as f32)))
}

unsafe extern "C" fn builtin_rotate(_: *const Closure, _: u64, argv: *const Value) -> Value {
    typed_args("rotate", "n3", argv).map_or_else(|e| e, |a| Value::floats(MAT4, &resize(3, &quat_to_mat3(&axis_angle(a[1].as_floats(), num(a[0]).unwrap() as f32)), 4)))
}

unsafe extern "C" fn builtin_conjugate(_: *const Closure, _: u64, argv: *const Value) -> Value {
    typed_args("conjugate", "q", argv).map_or_else(|e| e, |a| {
        let q = a[0].as_floats();
        Value::floats(QUAT, &[-q[0], -q[1], -q[2], q[3]])
    })
}

unsafe extern "C" fn builtin_look_at(_: *const Closure, _: u64, argv: *const Value) -> Value {
    typed_args("look_at", "333", argv).map_or_else(|e| e, |a| {
        let (eye, target, up) = (a[0].as_floats(), a[1].as_floats(), a[2].as_floats());
        let f = normalized(&[target[0] - eye[0], target[1] - eye[1], target[2] - eye[2]]);
        let s = normalized(&cross(&f, up));
        let u = cross(&s, &f);
        Value::floats(MAT4, &[s[0], u[0], -f[0], 0.0, s[1], u[1], -f[1], 0.0, s[2], u[2], -f[2], 0.0, -dot(&s, eye), -dot(&u, eye), dot(&f, eye), 1.0])
    })
}

unsafe extern "C" fn builtin_perspective(_: *const Closure, _: u64, argv: *const Value) -> Value {
    typed_args("perspective", "nnnn", argv).map_or_else(|e| e, |a| {
        let [fovy, aspect, near, far] = [0, 1, 2, 3].map(|i| num(a[i]).unwrap() as f32);
        let f = 1.0 / (fovy / 2.0).tan();
        let mut m = [0.0f32; 16];
        m[0] = f / aspect;
        m[5] = f;
        // Depth from 0 at near to 1 at far, as WebGPU, Metal, Vulkan and
        // Direct3D have it, and as glam's `perspective_rh` does.
        m[10] = far / (near - far);
        m[11] = -1.0;
        m[14] = far * near / (near - far);
        Value::floats(MAT4, &m)
    })
}

unsafe extern "C" fn builtin_ortho(_: *const Closure, _: u64, argv: *const Value) -> Value {
    typed_args("ortho", "nnnnnn", argv).map_or_else(|e| e, |a| {
        let [l, r, b, t, n, f] = [0, 1, 2, 3, 4, 5].map(|i| num(a[i]).unwrap() as f32);
        let mut m = identity(4).as_floats().to_vec();
        m[0] = 2.0 / (r - l);
        m[5] = 2.0 / (t - b);
        // Depth from 0 to 1, as glam's `orthographic_rh` does.
        m[10] = 1.0 / (n - f);
        m[12] = -(r + l) / (r - l);
        m[13] = -(t + b) / (t - b);
        m[14] = n / (n - f);
        Value::floats(MAT4, &m)
    })
}

// Images

/// A grid of pixels, each four `f32`s: red, green, blue and alpha, from 0 to 1.
#[repr(C)]
pub struct ImageObj {
    pub width: u64,
    pub height: u64,
    pub data: *mut f32,
}

impl ImageObj {
    /// The address of the pixel at (x, y), or an error if there is none.
    fn pixel(&self, x: Value, y: Value) -> Result<*mut f32, Value> {
        self.pixel_at(x, y, 0)
    }

    fn pixel_at(&self, x: Value, y: Value, pos: u64) -> Result<*mut f32, Value> {
        if x.tag != INT || y.tag != INT {
            let v = if x.tag != INT { x } else { y };
            return Err(fail(format!("a pixel is found by two ints, x and y, but this is {}", Kind::of(v).a()), 0, if v.tag == FLOAT { Some("`int(...)` drops the part after the point") } else { None }));
        }
        self.at(x.bits as i64, y.bits as i64, pos)
    }

    fn at(&self, x: i64, y: i64, pos: u64) -> Result<*mut f32, Value> {
        if x < 0 || y < 0 || x as u64 >= self.width || y as u64 >= self.height {
            let hint = format!("x goes from 0 to {} and y from 0 to {}; (0, 0) is the top left", self.width as i64 - 1, self.height as i64 - 1);
            return Err(fail(format!("the pixel ({x}, {y}) is outside this image of {} by {}", self.width, self.height), pos, Some(&hint)));
        }
        Ok(unsafe { self.data.add((y as u64 * self.width + x as u64) as usize * 4) })
    }
}

unsafe extern "C" fn builtin_image(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let (w, h) = (*argv, *argv.add(1));
    let size = |v: Value| (v.tag == INT && (1..=32768).contains(&(v.bits as i64))).then_some(v.bits);
    let (Some(width), Some(height)) = (size(w), size(h)) else {
        let v = if size(w).is_none() { w } else { h };
        return fail(format!("the width and height of an image must be ints from 1 to 32768, but this is {}", if v.tag == INT { v.display() } else { Kind::of(v).a() }), 0, None);
    };
    // Black, and opaque.
    let mut pixels = vec![0.0f32; (width * height * 4) as usize];
    pixels.chunks_exact_mut(4).for_each(|p| p[3] = 1.0);
    gc::register(Value { tag: IMAGE, bits: leak(ImageObj { width, height, data: leak_slice(pixels) }) as u64 }, (width * height * 16) as usize)
}

/// Compiled code reads a pixel into `out` (four floats).
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_pixel_get(img: u64, x: u64, y: u64, out: *mut f32, at: u64) -> Value {
    match unsafe { &*(img as *const ImageObj) }.at(x as i64, y as i64, at) {
        Ok(at) => {
            unsafe { std::ptr::copy_nonoverlapping(at, out, 4) };
            Value::NONE
        }
        Err(e) => e,
    }
}

/// Compiled code writes a pixel from `rgba` (four floats).
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_pixel_set(img: u64, x: u64, y: u64, rgba: *const f32, at: u64) -> Value {
    match unsafe { &*(img as *const ImageObj) }.at(x as i64, y as i64, at) {
        Ok(at) => {
            unsafe { std::ptr::copy_nonoverlapping(rgba, at, 4) };
            Value::NONE
        }
        Err(e) => e,
    }
}

/// The image as a PNG file: 8 bits per channel, compressed.
fn png(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    use image::ImageEncoder;
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Default, FilterType::Adaptive)
        .write_image(rgb, width, height, image::ExtendedColorType::Rgb8)
        .expect("writing a PNG into memory does not fail");
    out
}

unsafe extern "C" fn builtin_save(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let (img, path) = (*argv, *argv.add(1));
    if img.tag != IMAGE {
        return unusable("save", "an image as its first argument", img);
    }
    if path.tag != STR {
        return unusable("save", "the name of a file as its second argument", path);
    }
    let (img, path) = (img.as_image(), path.as_str());
    let pixels = std::slice::from_raw_parts(img.data, (img.width * img.height * 4) as usize);
    let rgb: Vec<u8> = pixels.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).map(|x| (x.clamp(0.0, 1.0) * 255.0 + 0.5) as u8).collect();
    let bytes = if path.ends_with(".png") {
        png(img.width as u32, img.height as u32, &rgb)
    } else if path.ends_with(".ppm") {
        let mut out = format!("P6\n{} {}\n255\n", img.width, img.height).into_bytes();
        out.extend(rgb);
        out
    } else {
        return fail(format!("`save` writes .png and .ppm files, but the name is {path:?}"), 0, Some("end the name with `.png`"));
    };
    // The folders it names are made, as `target/renders/scene.png` needs.
    if let Some(dir) = std::path::Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()) {
        if let Err(e) = std::fs::create_dir_all(dir) {
            return fail(format!("the folder {} cannot be made for {path}: {e}", dir.display()), 0, None);
        }
    }
    // Written under another name first, so that a viewer never sees half a file.
    let partial = format!("{path}.part");
    match std::fs::write(&partial, bytes).and_then(|_| std::fs::rename(&partial, path)) {
        Ok(()) => Value::NONE,
        Err(e) => crate::io::no_directory("written", path, &e).unwrap_or_else(|| fail(format!("the file {path} cannot be written: {e}"), 0, None)),
    }
}

/// (name, heading, doc, arity, code)
pub type Entry = (&'static str, &'static str, &'static str, u64, Code);

pub fn builtins() -> Vec<Entry> {
    vec![
        ("vec2", "fn vec2(parts...)", "A vector of 2 numbers: `vec2(x, y)`, or `vec2(k)` for both the same.", VARIADIC, builtin_vec2),
        ("vec3", "fn vec3(parts...)", "A vector of 3 numbers: `vec3(x, y, z)`, `vec3(k)`, or `vec3(v2, z)`.", VARIADIC, builtin_vec3),
        ("vec4", "fn vec4(parts...)", "A vector of 4 numbers: `vec4(x, y, z, w)`, `vec4(k)`, or `vec4(v3, w)`.", VARIADIC, builtin_vec4),
        ("quat", "fn quat(x, y, z, w)", "A quaternion from its four parts; `quat()` is no rotation.", VARIADIC, builtin_quat),
        ("mat2", "fn mat2(parts...)", "A 2 by 2 matrix: `mat2()` is the identity, `mat2(k)` has k on the diagonal, or give the columns.", VARIADIC, builtin_mat2),
        ("mat3", "fn mat3(parts...)", "A 3 by 3 matrix: `mat3()` is the identity; from columns, 9 numbers, a quat, or another matrix.", VARIADIC, builtin_mat3),
        ("mat4", "fn mat4(parts...)", "A 4 by 4 matrix: `mat4()` is the identity; from columns, 16 numbers, a quat, or another matrix.", VARIADIC, builtin_mat4),
        ("dot", "fn dot(a, b)", "The dot product of two vectors.", 2, builtin_dot),
        ("cross", "fn cross(a, b)", "The cross product of two vec3s: a vector at right angles to both.", 2, builtin_cross),
        ("length", "fn length(v)", "The length of a vector.", 1, builtin_length),
        ("normalize", "fn normalize(v)", "The vector of length 1 in the direction of v.", 1, builtin_normalize),
        ("distance", "fn distance(a, b)", "The distance between two points.", 2, builtin_distance),
        ("reflect", "fn reflect(v, normal)", "v bounced off a surface with the given normal, which must have length 1.", 2, builtin_reflect),
        ("refract", "fn refract(v, normal, ratio)", "v bent on entering a surface; ratio is the refractive index outside over inside.", 3, builtin_refract),
        ("mix", "fn mix(a, b, t)", "Between a and b: a when t is 0, b when t is 1.", 3, builtin_mix),
        ("clamp", "fn clamp(x, low, high)", "x kept between low and high.", 3, builtin_clamp),
        ("smoothstep", "fn smoothstep(edge0, edge1, x)", "0 below edge0, 1 above edge1, and a smooth curve between.", 3, builtin_smoothstep),
        ("transpose", "fn transpose(m)", "The matrix with its rows and columns exchanged.", 1, builtin_transpose),
        ("inverse", "fn inverse(m)", "The matrix (or quat) that undoes m.", 1, builtin_inverse),
        ("determinant", "fn determinant(m)", "The determinant of a matrix.", 1, builtin_determinant),
        ("translate", "fn translate(offset)", "The mat4 that moves points by a vec3.", 1, builtin_translate),
        ("rotate", "fn rotate(angle, axis)", "The mat4 that turns points by an angle in radians about an axis.", 2, builtin_rotate),
        ("scale", "fn scale(factor)", "The mat4 that scales points by a number, or by a vec3 of one number per axis.", 1, builtin_scale),
        ("look_at", "fn look_at(eye, target, up)", "The mat4 of a camera at eye that looks at target.", 3, builtin_look_at),
        ("perspective", "fn perspective(fov, aspect, near, far)", "The mat4 of a perspective view; fov is the vertical angle in radians. Depth goes from 0 at near to 1 at far.", 4, builtin_perspective),
        ("ortho", "fn ortho(left, right, bottom, top, near, far)", "The mat4 of a view without perspective. Depth goes from 0 at near to 1 at far.", 6, builtin_ortho),
        ("axis_angle", "fn axis_angle(axis, angle)", "The quat that turns by an angle in radians about an axis.", 2, builtin_axis_angle),
        ("conjugate", "fn conjugate(q)", "The quat that turns the other way.", 1, builtin_conjugate),
        ("push", "fn push(array, value)", "Add a value to the end of an array.", 2, builtin_push),
        ("pop", "fn pop(array)", "Take the last value off an array and return it.", 1, builtin_pop),
        ("insert", "fn insert(array, index, value)", "Put a value into an array before the element at index.", 3, builtin_insert),
        ("remove", "fn remove(array, index)", "Take the element at index out of an array and return it. For a map, `remove(m, key)` takes the key out and returns its value, or none.", 2, builtin_remove),
        ("clear", "fn clear(array)", "Remove every element of an array, or every key of a map.", 1, builtin_clear),
        ("copy", "fn copy(array)", "A new array with the same elements, or a new map with the same keys and values.", 1, builtin_copy),
        ("slice", "fn slice(x, from, to)", "The elements of an array, or the text of a str, from `from` up to but not including `to`; `none` for either end means the start or the end. The same as `x[from..to]`.", 3, builtin_slice),
        ("len", "fn len(x)", "How many elements an array has, how many keys a map has, or how many bytes a str has: the same as `x.len`.", 1, builtin_len),
        ("reverse", "fn reverse(array)", "A new array with the elements in the opposite order.", 1, builtin_reverse),
        ("sum", "fn sum(array)", "The elements added up: an int for ints, a float for numbers, a vector for vectors, and 0 for an empty array.", 1, builtin_sum),
        ("zip", "fn zip(a, b)", "An array of the pairs `(a[i], b[i])`, as long as the shorter array. Use it as `for (x, y) in zip(xs, ys)`.", 2, builtin_zip),
        ("enumerate", "fn enumerate(array)", "An array of the pairs `(i, array[i])`. Use it as `for (i, x) in enumerate(xs)`.", 1, builtin_enumerate),
        ("sort", "fn sort(array, before)", "A new array in order: numbers from small to large, strs as a dictionary has them. `before(x, y)`, if given, says whether x comes before y, as in `sort(people, fn(a, b) { a.age < b.age })`.", VARIADIC, builtin_sort),
        ("map", "fn map(array, f)", "A new array of f(x) for each element x.", 2, builtin_map),
        ("filter", "fn filter(array, f)", "A new array of the elements x for which f(x) is true.", 2, builtin_filter),
        ("fold", "fn fold(array, start, f)", "Combine the elements into one value: f(f(start, a), b) and so on.", 3, builtin_fold),
        ("image", "fn image(width, height)", "A new black image. `img[x, y]` reads and assigns a pixel; (0, 0) is the top left.", 2, builtin_image),
        ("save", "fn save(image, path)", "Write an image to a .png or .ppm file, making the folders its name needs. Colour parts run from 0 to 1.", 2, builtin_save),
    ]
}

/// The type a built-in gives for arguments of these types, where that is certain.
/// The compiler uses it to keep typed code typed across a call that it does not inline.
pub fn result_type(name: &str, args: &[Ty]) -> Option<Ty> {
    let number = |t: &Ty| matches!(t, Ty::Int | Ty::Float);
    let known = args.iter().all(|t| !t.tagged() && !matches!(t, Ty::Struct(_)));
    if !known {
        return None;
    }
    let shape = args.iter().copied().find(|t| t.floats() > 0);
    Some(match (name, args) {
        ("vec2", _) => Ty::Vec(2),
        ("vec3", _) => Ty::Vec(3),
        ("vec4", _) => Ty::Vec(4),
        ("quat" | "axis_angle" | "conjugate", _) => Ty::Quat,
        ("mat2", _) => Ty::Mat(2),
        ("mat3", _) => Ty::Mat(3),
        ("mat4" | "translate" | "rotate" | "scale" | "look_at" | "perspective" | "ortho", _) => Ty::Mat(4),
        ("dot" | "length" | "distance" | "determinant", _) => Ty::Float,
        ("cross", _) => Ty::Vec(3),
        ("normalize" | "reflect" | "refract" | "transpose" | "inverse", [first, ..]) if first.floats() > 0 => *first,
        ("mix" | "clamp" | "smoothstep", _) => shape.unwrap_or(Ty::Float),
        ("sqrt" | "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "exp" | "log" | "floor" | "ceil" | "round" | "radians" | "degrees" | "pow" | "atan2", _) => {
            shape.unwrap_or(Ty::Float)
        }
        ("abs" | "min" | "max" | "sign", _) if args.iter().all(|t| *t == Ty::Int) => Ty::Int,
        ("abs" | "min" | "max" | "sign", _) if args.iter().all(|t| number(t) || t.floats() > 0) => shape.unwrap_or(Ty::Float),
        ("fract", [t]) if number(t) || t.floats() > 0 => shape.unwrap_or(Ty::Float),
        ("sum", [Ty::Array(elem)]) if matches!(**elem, Ty::Int | Ty::Float) || elem.floats() > 0 => **elem,
        ("copy" | "reverse" | "filter" | "sort", [array @ Ty::Array(_), ..]) => *array,
        ("copy", [map @ Ty::Map(_)]) => *map,
        ("len", [Ty::Array(_) | Ty::Str | Ty::Map(_)]) => Ty::Int,
        ("has", [Ty::Map(_), _]) => Ty::Bool,
        ("keys", [Ty::Map((k, _))]) => array_of(*k),
        ("values", [Ty::Map((_, v))]) => array_of(*v),
        ("split", [Ty::Str, Ty::Str]) => array_of(Ty::Str),
        ("trim" | "upper" | "lower", [Ty::Str]) | ("replace", [Ty::Str, Ty::Str, Ty::Str]) | ("join", [_, Ty::Str]) => Ty::Str,
        ("starts_with" | "ends_with" | "contains", [Ty::Str, Ty::Str]) => Ty::Bool,
        ("find", [Ty::Str, Ty::Str]) => Ty::Int,
        ("pop" | "remove", [Ty::Array(elem), ..]) => **elem,
        ("image", _) => Ty::Image,
        ("str", _) => Ty::Str,
        ("clock" | "time", []) => Ty::Float,
        ("ticks", []) => Ty::Int,
        ("format" | "date" | "doc" | "signature", _) => Ty::Str,
        ("apropos", _) => array_of(Ty::Str),
        ("read_file", _) => Ty::Str,
        ("chr", [Ty::Int]) => Ty::Char,
        ("lines", [Ty::Str]) | ("args", []) => array_of(Ty::Str),
        ("ord", [Ty::Str | Ty::Char]) => Ty::Int,
        ("slice", [array @ Ty::Array(_), ..]) => *array,
        ("slice", [Ty::Str, ..]) => Ty::Str,
        ("[]", [Ty::Str, Ty::Int]) => Ty::Char,
        ("random", []) => Ty::Float,
        ("random", [Ty::Int, Ty::Int]) => Ty::Int,
        ("random", [a, b]) if number(a) && number(b) => Ty::Float,
        ("float", [t]) if number(t) => Ty::Float,
        ("int", [t]) if number(t) => Ty::Int,
        _ => return None,
    })
}
