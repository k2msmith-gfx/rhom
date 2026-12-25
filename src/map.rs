//! Maps at run time: `[K: V]`, a hash map that keeps its keys in the order
//! they were first put in.
//!
//! A map is a reference, like an array: a pointer to an object that changes
//! in place. Keys and values are kept as tagged values whatever the map's
//! type; the type is checked when something is put in. A key is hashed by
//! its contents, so two strs with the same text are the same key, and an int
//! and a float that are equal (`1` and `1.0`) are too, as `==` says.

use crate::gc;
use crate::runtime::{equal, fail, unusable};
use crate::types::{map_of, Kind, Ty};
use crate::value::*;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

pub struct MapObj {
    /// The key and value types; `Ty::Any` for either where the map mixes types.
    pub types: &'static (Ty, Ty),
    /// In the order the keys were first put in.
    pub entries: Vec<(Value, Value)>,
    /// From a key's hash to the entries whose keys have it.
    index: HashMap<u64, Vec<usize>>,
}

impl MapObj {
    pub fn new(types: &'static (Ty, Ty)) -> MapObj {
        MapObj { types, entries: Vec::new(), index: HashMap::new() }
    }

    fn find(&self, key: Value) -> Option<usize> {
        let h = hash(key)?;
        self.index.get(&h)?.iter().copied().find(|i| equal(self.entries[*i].0, key))
    }

    pub fn get(&self, key: Value) -> Option<Value> {
        self.find(key).map(|i| self.entries[i].1)
    }

    /// Put a key and value in, which `fit` has checked.
    fn put(&mut self, key: Value, v: Value) {
        match self.find(key) {
            Some(i) => self.entries[i].1 = v,
            None => {
                let h = hash(key).expect("a key is checked before it is put in");
                self.index.entry(h).or_default().push(self.entries.len());
                self.entries.push((key, v));
            }
        }
    }

    fn take(&mut self, key: Value) -> Option<Value> {
        let i = self.find(key)?;
        let (_, v) = self.entries.remove(i);
        self.reindex();
        Some(v)
    }

    fn reindex(&mut self) {
        self.index.clear();
        for (i, (k, _)) in self.entries.iter().enumerate() {
            self.index.entry(hash(*k).unwrap()).or_default().push(i);
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.index.clear();
    }

    /// A key and value as this map keeps them, or the error that one of them does not fit it.
    fn fit(&self, key: Value, v: Value) -> Result<(Value, Value), Value> {
        Ok((fit_one(self, self.types.0, key, "a key")?, fit_one(self, self.types.1, v, "a value")?))
    }

    /// A key to look up, as this map keeps its keys. One of another type
    /// than the map's keys could never be found, so it is an error.
    fn key(&self, key: Value) -> Result<Value, Value> {
        fit_one(self, self.types.0, key, "a key")
    }

    fn me(&self) -> Value {
        Value { tag: MAP, bits: self as *const MapObj as u64 }
    }
}

fn fit_one(map: &MapObj, ty: Ty, v: Value, what: &str) -> Result<Value, Value> {
    if what == "a key" {
        key_ok(v)?;
    }
    match (ty, v.tag) {
        (Ty::Float, INT) => Ok(Value::float(v.bits as i64 as f64)),
        (ty, _) if ty.fit_value(v).is_some() => Ok(v),
        (ty, _) => {
            let (k, val) = *map.types;
            let hint = match (ty, v.tag) {
                (Ty::Str, CHAR) if what == "a key" => "a char is not a str: `'a'` and `\"a\"` are different keys. Turn the char into a str with `str(c)`".to_string(),
                (Ty::Char, STR) if what == "a key" => "a str is not a char: `\"a\"` and `'a'` are different keys. A char is written with single quotes, and `s[0]` is the first char of a str".to_string(),
                _ => format!(
                    "this map's keys are {}s and its values {}s; a map made with `[any: any]` holds keys and values of any type",
                    k.name(),
                    val.name()
                ),
            };
            Err(fail(format!("{what} of {} must be {}, but this is {}", Kind::of(map.me()).a(), ty.kind().a(), Kind::of(v).a()), 0, Some(&hint)))
        }
    }
}

/// Whether a value can be a key: one whose contents cannot change later.
fn key_ok(v: Value) -> Result<(), Value> {
    if hash(v).is_some() {
        return Ok(());
    }
    let hint = match v.tag {
        ARRAY => "an array can change after it is put in, so it cannot be a key; a tuple can, as in `(x, y)`",
        MAP => "a map can change after it is put in, so it cannot be a key",
        _ => "a key can be an int, a float, a str, a bool, a tuple, a vector or a struct",
    };
    Err(fail(format!("{} cannot be the key of a map", Kind::of(v).a()), 0, Some(hint)))
}

/// A value's hash by its contents, or `None` for one that cannot be a key.
pub fn hash(v: Value) -> Option<u64> {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    feed(v, &mut h)?;
    Some(h.finish())
}

fn feed(v: Value, h: &mut impl Hasher) -> Option<()> {
    match v.tag {
        INT => (INT, v.bits).hash(h),
        // A float that is a whole number is the same key as the int, as `1 == 1.0`.
        FLOAT => {
            let x = f64::from_bits(v.bits);
            if x.fract() == 0.0 && x.abs() < 9.0e18 {
                (INT, x as i64 as u64).hash(h)
            } else {
                // 0.0 and -0.0 are equal, so they hash alike.
                (FLOAT, if x == 0.0 { 0 } else { v.bits }).hash(h)
            }
        }
        NONE | BOOL | CHAR | FN | PTR | THREAD | CHANNEL | MUTEX | IMAGE => (v.tag, v.bits).hash(h),
        STR => (STR, v.as_str()).hash(h),
        TUPLE => {
            TUPLE.hash(h);
            for item in v.as_tuple() {
                feed(*item, h)?;
            }
        }
        STRUCT => {
            (STRUCT, v.as_struct().def as *const _ as usize).hash(h);
            for field in v.fields() {
                feed(field, h)?;
            }
        }
        VEC2..=MAT4 => {
            v.tag.hash(h);
            for x in v.as_floats() {
                // 0.0 and -0.0 are equal, so they hash alike.
                (if *x == 0.0 { 0 } else { x.to_bits() }).hash(h);
            }
        }
        _ => return None,
    }
    Some(())
}

impl Value {
    pub fn map(m: MapObj) -> Value {
        let bytes = 64 + m.entries.capacity() * 40;
        gc::register(Value { tag: MAP, bits: leak(m) as u64 }, bytes)
    }

    #[allow(clippy::mut_from_ref)]
    pub fn as_map(&self) -> &'static mut MapObj {
        debug_assert_eq!(self.tag, MAP);
        unsafe { &mut *(self.bits as *mut MapObj) }
    }
}

/// `["a": 1, "b": 2]`. `types` is the map's type, which the compiler worked out.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_map(types: *const (Ty, Ty), n: u64, items: *const Value) -> Value {
    let types: &'static (Ty, Ty) = unsafe { &*types };
    let items = if n == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(items, 2 * n as usize) } };
    let mut m = MapObj::new(types);
    for pair in items.chunks(2) {
        match m.fit(pair[0], pair[1]) {
            Ok((k, v)) => m.put(k, v),
            Err(e) => return e,
        }
    }
    Value::map(m)
}

/// Whether a value is a map of this type.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_is_map(v: Value, types: *const (Ty, Ty)) -> Value {
    Value { tag: NONE, bits: (v.tag == MAP && std::ptr::eq(v.as_map().types, types)) as u64 }
}

/// `m[k]`: the value, or `none` if the map has no such key.
pub fn get(m: Value, key: Value) -> Value {
    let m = m.as_map();
    match m.key(key) {
        Ok(key) => m.get(key).unwrap_or(Value::NONE),
        Err(e) => e,
    }
}

/// `m[k] = v`
pub fn set(m: Value, key: Value, v: Value) -> Value {
    let m = m.as_map();
    match m.fit(key, v) {
        Ok((k, v)) => {
            m.put(k, v);
            Value::NONE
        }
        Err(e) => e,
    }
}

/// For compiled code, which marks where it is before the call.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_map_get(m: u64, key: Value) -> Value {
    get(Value { tag: MAP, bits: m }, key)
}

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_map_set(m: u64, key: Value, v: Value) -> Value {
    set(Value { tag: MAP, bits: m }, key, v)
}

/// For a `for` loop: entry `i` as a `(key, value)` tuple.
pub fn item(m: Value, i: u64) -> Value {
    match m.as_map().entries.get(i as usize) {
        Some((k, v)) => Value::tuple(vec![*k, *v]),
        None => Value::NONE,
    }
}

/// `m.len`, `m.keys`, `m.values`.
pub fn member(m: Value, name: &str) -> Option<Value> {
    let obj = m.as_map();
    Some(match name {
        "len" => Value::int(obj.entries.len() as i64),
        "keys" => crate::graphics::array_from(obj.types.0, &obj.entries.iter().map(|e| e.0).collect::<Vec<_>>()).unwrap_or_else(|e| e),
        "values" => crate::graphics::array_from(obj.types.1, &obj.entries.iter().map(|e| e.1).collect::<Vec<_>>()).unwrap_or_else(|e| e),
        _ => return None,
    })
}

pub fn no_member(name: &str) -> (String, String) {
    (
        format!("a map has no `{name}`"),
        format!("a map has `.len`, `.keys` and `.values`; to look up the key \"{name}\", write `m[\"{name}\"]`"),
    )
}

/// Whether two maps have the same keys, each with an equal value.
pub fn same(a: Value, b: Value) -> bool {
    let (x, y) = (a.as_map(), b.as_map());
    x.entries.len() == y.entries.len() && x.entries.iter().all(|(k, v)| y.get(*k).is_some_and(|w| equal(*v, w)))
}

/// `["a": 1, "b": 2]`, and `[:]` for an empty map.
pub fn repr(m: Value) -> String {
    let entries = &m.as_map().entries;
    if entries.is_empty() {
        return "[:]".into();
    }
    let items: Vec<String> = entries.iter().map(|(k, v)| format!("{}: {}", k.repr(), v.repr())).collect();
    format!("[{}]", items.join(", "))
}

/// The values a map holds, for the collector.
pub fn children(m: Value, out: &mut Vec<Value>) {
    for (k, v) in &m.as_map().entries {
        out.push(*k);
        out.push(*v);
    }
}

pub fn size(m: Value) -> usize {
    64 + m.as_map().entries.capacity() * 40
}

pub unsafe fn free(addr: usize) {
    drop(Box::from_raw(addr as *mut MapObj));
}

// Built-in functions. `remove`, `clear`, `copy` and `len` are shared with
// arrays, which call here for a map.

unsafe fn map_arg(name: &str, argv: *const Value) -> Result<&'static mut MapObj, Value> {
    let v = *argv;
    if v.tag == MAP { Ok(v.as_map()) } else { Err(unusable(name, "a map as its first argument", v)) }
}

unsafe extern "C" fn builtin_has(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let m = map_arg("has", argv)?;
        let key = *argv.add(1);
        let key = m.key(key)?;
        Ok(Value::bool(m.find(key).is_some()))
    })()
    .unwrap_or_else(|e| e)
}

unsafe extern "C" fn builtin_get(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let m = map_arg("get", argv)?;
        let key = *argv.add(1);
        let key = m.key(key)?;
        Ok(m.get(key).unwrap_or(*argv.add(2)))
    })()
    .unwrap_or_else(|e| e)
}

unsafe extern "C" fn builtin_keys(_: *const Closure, _: u64, argv: *const Value) -> Value {
    map_arg("keys", argv).map_or_else(|e| e, |m| member(m.me(), "keys").unwrap())
}

unsafe extern "C" fn builtin_values(_: *const Closure, _: u64, argv: *const Value) -> Value {
    map_arg("values", argv).map_or_else(|e| e, |m| member(m.me(), "values").unwrap())
}

/// `remove(m, key)`: the value it had, or `none`.
pub fn remove(m: Value, key: Value) -> Value {
    let m = m.as_map();
    match m.key(key) {
        Ok(key) => m.take(key).unwrap_or(Value::NONE),
        Err(e) => e,
    }
}

pub fn clear(m: Value) -> Value {
    m.as_map().clear();
    Value::NONE
}

pub fn copy(m: Value) -> Value {
    let old = m.as_map();
    let mut new = MapObj::new(old.types);
    new.entries = old.entries.clone();
    new.reindex();
    Value::map(new)
}

/// The map type of `[K: V]`, kept for good.
pub fn types_of(key: Ty, value: Ty) -> &'static (Ty, Ty) {
    let Ty::Map(kept) = map_of(key, value) else { unreachable!() };
    kept
}

pub fn builtins() -> Vec<crate::graphics::Entry> {
    vec![
        ("has", "fn has(map, key)", "Whether a map has a key.", 2, builtin_has),
        ("get", "fn get(map, key, default)", "The value a map has for a key, or `default` if it has none.", 3, builtin_get),
        ("keys", "fn keys(map)", "A new array of a map's keys, in the order they were put in: the same as `m.keys`.", 1, builtin_keys),
        ("values", "fn values(map)", "A new array of a map's values, in the order their keys were put in: the same as `m.values`.", 1, builtin_values),
    ]
}
