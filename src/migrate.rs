//! Values of a struct that was defined again with other fields (see
//! "Struct changes" in the design).
//!
//! A struct value never changes, so bringing one over to the new
//! definition makes a new value: the fields of the same name keep their
//! values, and new fields take their defaults. Code compiled for the old
//! definition reads fields by position, so a value it can reach by type is
//! left as it is. What is replaced at once, when the new definition runs,
//! is what no code holds by type: the values of globals, and what arrays,
//! maps, tuples and fields that may hold anything hold. An array or map
//! made for the old struct, such as `[Point(1, 2)]`, is made one for the new
//! struct if every value in it can be brought over and no code can be using
//! it by its old type: nothing holds it in a typed field or a closure, and no
//! function is running, at a break prompt or on another thread. Any other old
//! value is brought over when it meets code that wants the new definition: a
//! typed parameter, a dispatch, or a field that only the new one has.

use crate::gc;
use crate::types::{Kind, StructDef, Ty};
use crate::value::{Value, ARRAY, ERROR, MAP, STRUCT, TUPLE};
use std::collections::{HashMap, HashSet};

/// The newest definition of a struct.
pub fn latest(mut def: &'static StructDef) -> &'static StructDef {
    while let Some(newer) = def.newer.get() {
        def = newer;
    }
    def
}

/// Whether `v` is a value of an older definition of a struct, or of a kind of an enum, that `want` admits now.
pub fn upgradable(v: Value, want: &StructDef) -> bool {
    v.tag == STRUCT && v.as_struct().def.newer.get().is_some() && want.admits(latest(v.as_struct().def))
}

/// A value of an older definition as a value of the newest one; or why it cannot be.
pub fn upgrade(v: Value) -> Result<Value, String> {
    upgrade_in(v, None)
}

/// An array or map of an older struct that becomes one of the newest, once
/// the value that holds it has been brought over: the container, its new
/// type, and its values brought over.
enum Retype {
    Array(Value, &'static Ty, Vec<Value>),
    Map(Value, &'static (Ty, Ty), Vec<Value>),
}

/// The same, during a sweep, which may change the type of an array or a map
/// that the value holds in a typed field, if no other typed code holds it.
fn upgrade_in(v: Value, mut sweep: Option<&mut Sweep>) -> Result<Value, String> {
    let old = v.as_struct().def;
    let new = latest(old);
    let values = v.fields();
    // The defaults are functions that may let a collection run.
    let temp = gc::Temp::new();
    temp.keep(v);
    let mut fields = Vec::with_capacity(new.fields.len());
    let mut retypes = Vec::new();
    for (i, (name, ty)) in new.fields.iter().enumerate() {
        let kept = old.field(name).map(|j| {
            let x = values[j];
            if x.tag == STRUCT && x.as_struct().def.newer.get().is_some() { upgrade(x).unwrap_or(x) } else { x }
        });
        let planned = match (kept, sweep.as_deref_mut()) {
            (Some(x), Some(sweep)) if ty.fit_value(x).is_none() => sweep.plan(x, *ty).transpose()?,
            _ => None,
        };
        let value = match kept.map(|x| (x, ty.fit_value(x))) {
            Some((x, Some(1))) => Value::float(x.bits as i64 as f64),
            Some((x, Some(_))) => x,
            Some((x, None)) if planned.is_some() => {
                retypes.extend(planned);
                x
            }
            // A field whose type changed takes its default, if it has one.
            Some((x, None)) => match new.default_value(i) {
                Some(d) => d,
                None if Kind::of(x).a() == ty.kind().a() => return Err(format!("its field `{name}` holds {} made for the old definition, which code compiled for it may still be using, and the field has no default", Kind::of(x).a())),
                None => return Err(format!("its field `{name}` holds {}, which is not {}, and the field has no default", Kind::of(x).a(), ty.kind().a())),
            },
            None => match new.default_value(i) {
                Some(d) => d,
                None => return Err(format!("the field `{name}` is new and has no default")),
            },
        };
        if value.tag == ERROR {
            return Err(format!("the default of `{name}` stopped with an error"));
        }
        fields.push(temp.keep(value));
    }
    // Everything can be brought over: now the arrays and maps change their types.
    for retype in retypes {
        match retype {
            Retype::Array(a, elem, items) => {
                let array = a.as_array();
                array.elem = elem;
                for (i, item) in items.into_iter().enumerate() {
                    array.put(i, item);
                }
            }
            Retype::Map(m, types, values) => {
                let map = m.as_map();
                map.types = types;
                for (entry, value) in map.entries.iter_mut().zip(values) {
                    entry.1 = value;
                }
            }
        }
    }
    Ok(Value::structure(new, fields))
}

/// What a sweep did: how many values it brought over, and why others could not be.
#[derive(Default)]
pub struct Sweep {
    pub brought: usize,
    pub failed: Vec<String>,
    /// What each struct or tuple already looked at became, if it changed.
    seen: HashMap<u64, Option<Value>>,
    temp: Option<gc::Temp>,
    /// Arrays and maps that typed code may hold, so their types stay.
    held: HashSet<u64>,
    /// Whether arrays and maps may change their types at all.
    retype: bool,
}

/// After `def` has been defined again, in place of an older definition:
/// bring over the old values that no typed code holds.
pub fn sweep(def: &'static StructDef) -> Sweep {
    let mut sweep = Sweep { temp: Some(gc::Temp::new()), ..Sweep::default() };
    if def.older.get().is_none() {
        return sweep;
    }
    let globals = gc::globals();
    sweep.retype = crate::runtime::alone() && !def.enumeration && def.owner.get().is_none();
    if sweep.retype {
        let mut seen = HashSet::new();
        for global in &globals {
            if let Some(v) = global.get() {
                held_by_type(v, def, false, &mut seen, &mut sweep.held);
            }
        }
    }
    for global in globals {
        if let Some(v) = global.get() {
            if let Some(new) = sweep.visit(v, def) {
                global.set(new);
            }
        }
    }
    sweep.temp = None;
    sweep
}

impl Sweep {
    /// The value that takes the place of `v`, if one does. Arrays and maps change in place.
    ///
    /// What `v` holds is looked at first, and that is done with a list of
    /// work and not with calls within calls: a linked list of a million
    /// values is a million values deep, and would overflow the stack.
    fn visit(&mut self, v: Value, def: &'static StructDef) -> Option<Value> {
        let holder = |v: Value| matches!(v.tag, STRUCT | ARRAY | MAP | TUPLE);
        if !holder(v) {
            return None;
        }
        // `false`: look at the value. `true`: what it holds has been looked at, so finish it.
        let mut work = vec![(v, false)];
        'work: while let Some((v, inside_done)) = work.pop() {
            if inside_done {
                let new = self.finish(v);
                self.seen.insert(v.bits, new);
                continue 'work;
            }
            if !holder(v) || self.seen.contains_key(&v.bits) {
                continue 'work;
            }
            // A value may hold itself: until it is finished, nothing takes its place.
            self.seen.insert(v.bits, None);
            let new = 'new: {
                match v.tag {
                    STRUCT if !std::ptr::eq(v.as_struct().def, def) && std::ptr::eq(latest(v.as_struct().def), def) => match upgrade_in(v, Some(self)) {
                        Ok(new) => {
                            self.brought += 1;
                            Some(self.keep(new))
                        }
                        Err(why) => {
                            self.failed.push(why);
                            None
                        }
                    },
                    STRUCT => {
                        work.push((v, true));
                        let s = v.as_struct().def;
                        for (slot, (_, ty)) in v.slots().iter().zip(&s.fields).rev() {
                            if *ty == Ty::Any {
                                work.push((*slot, false));
                            }
                        }
                        continue 'work;
                    }
                    TUPLE => {
                        work.push((v, true));
                        work.extend(v.as_tuple().iter().rev().map(|item| (*item, false)));
                        continue 'work;
                    }
                ARRAY if self.retype && old_struct(*v.as_array().elem, def) && !self.held.contains(&v.bits) => {
                    let array = v.as_array();
                    let mut items = Vec::with_capacity(array.len as usize);
                    for i in 0..array.len as usize {
                        let item = array.get(i);
                        let brought = if item.tag == STRUCT && !std::ptr::eq(item.as_struct().def, def) { upgrade(item) } else { Ok(item) };
                        match brought {
                            Ok(new) => items.push(self.keep(new)),
                            Err(why) => {
                                self.failed.push(why);
                                break 'new None;
                            }
                        }
                    }
                    let Ty::Array(elem) = crate::types::array_of(new_type(*array.elem, def)) else { unreachable!() };
                    array.elem = elem;
                    for (i, item) in items.into_iter().enumerate() {
                        array.put(i, item);
                    }
                    self.brought += array.len as usize;
                    None
                }
                MAP if self.retype && old_struct(v.as_map().types.1, def) && !self.held.contains(&v.bits) => {
                    let map = v.as_map();
                    let mut values = Vec::with_capacity(map.entries.len());
                    for (_, item) in &map.entries {
                        let brought = if item.tag == STRUCT && !std::ptr::eq(item.as_struct().def, def) { upgrade(*item) } else { Ok(*item) };
                        match brought {
                            Ok(new) => values.push(self.keep(new)),
                            Err(why) => {
                                self.failed.push(why);
                                break 'new None;
                            }
                        }
                    }
                    let Ty::Map(types) = crate::types::map_of(map.types.0, new_type(map.types.1, def)) else { unreachable!() };
                    map.types = types;
                    for (entry, value) in map.entries.iter_mut().zip(values) {
                        entry.1 = value;
                    }
                    self.brought += map.entries.len();
                    None
                }
                    ARRAY => {
                        let array = v.as_array();
                        if *array.elem == Ty::Any {
                            work.push((v, true));
                            for i in (0..array.len as usize).rev() {
                                work.push((array.get(i), false));
                            }
                        }
                        continue 'work;
                    }
                    MAP => {
                        let map = v.as_map();
                        if map.types.1 == Ty::Any {
                            work.push((v, true));
                            work.extend(map.entries.iter().rev().map(|entry| (entry.1, false)));
                        }
                        continue 'work;
                    }
                    _ => None,
                }
            };
            self.seen.insert(v.bits, new);
        }
        self.seen.get(&v.bits).copied().flatten()
    }

    /// What has taken the place of a value that was looked at, if anything has.
    fn replaced(&self, v: Value) -> Option<Value> {
        if !matches!(v.tag, STRUCT | ARRAY | MAP | TUPLE) {
            return None;
        }
        self.seen.get(&v.bits).copied().flatten()
    }

    /// Once everything `v` holds has been looked at: put what was replaced
    /// in its place. A struct or a tuple never changes, so it is made again.
    fn finish(&mut self, v: Value) -> Option<Value> {
        match v.tag {
            STRUCT => {
                let s = v.as_struct().def;
                let mut slots = v.slots().to_vec();
                let mut changed = false;
                for (i, (_, ty)) in s.fields.iter().enumerate() {
                    if *ty == Ty::Any {
                        if let Some(new) = self.replaced(slots[i]) {
                            slots[i] = new;
                            changed = true;
                        }
                    }
                }
                changed.then(|| self.keep(Value::from_slots(s, slots)))
            }
            TUPLE => {
                let mut items = v.as_tuple().to_vec();
                let mut changed = false;
                for item in items.iter_mut() {
                    if let Some(new) = self.replaced(*item) {
                        *item = new;
                        changed = true;
                    }
                }
                changed.then(|| self.keep(Value::tuple(items)))
            }
            ARRAY => {
                let array = v.as_array();
                for i in 0..array.len as usize {
                    if let Some(new) = self.replaced(array.get(i)) {
                        unsafe { *(array.data as *mut Value).add(i) = new };
                    }
                }
                None
            }
            MAP => {
                let map = v.as_map();
                for i in 0..map.entries.len() {
                    if let Some(new) = self.replaced(map.entries[i].1) {
                        map.entries[i].1 = new;
                    }
                }
                None
            }
            _ => None,
        }
    }

    /// How an array or map in a field becomes one of the type `want`, if it
    /// is one made for an older struct that no other typed code holds.
    fn plan(&mut self, x: Value, want: Ty) -> Option<Result<Retype, String>> {
        if !self.retype || self.held.contains(&x.bits) {
            return None;
        }
        let brought = |items: Vec<Value>| -> Result<Vec<Value>, String> {
            items.into_iter().map(|item| if item.tag == STRUCT && item.as_struct().def.newer.get().is_some() { upgrade(item) } else { Ok(item) }).collect()
        };
        match (x.tag, want) {
            (ARRAY, Ty::Array(elem)) if newer_type(*x.as_array().elem, *elem) => {
                let array = x.as_array();
                let items = (0..array.len as usize).map(|i| array.get(i)).collect();
                Some(brought(items).map(|items| Retype::Array(x, elem, items.into_iter().map(|v| self.keep(v)).collect())))
            }
            (MAP, Ty::Map(types)) if x.as_map().types.0 == types.0 && newer_type(x.as_map().types.1, types.1) => {
                let values = x.as_map().entries.iter().map(|e| e.1).collect();
                Some(brought(values).map(|values| Retype::Map(x, types, values.into_iter().map(|v| self.keep(v)).collect())))
            }
            _ => None,
        }
    }

    fn keep(&self, v: Value) -> Value {
        self.temp.as_ref().map_or(v, |t| t.keep(v))
    }

    /// A line for the prompt, if anything was brought over or could not be.
    pub fn report(&self, name: &str) -> Option<String> {
        let values = |n: usize| if n == 1 { "1 value".to_string() } else { format!("{n} values") };
        match (self.brought, self.failed.first()) {
            (0, None) => None,
            (n, None) => Some(format!("note: {} of `{name}` brought over to its new definition", values(n))),
            (0, Some(why)) => Some(format!(
                "note: {} of `{name}` kept the old definition, because {why}; give the field a default, as in `field: int = 0`, to bring them over",
                values(self.failed.len())
            )),
            (n, Some(why)) => Some(format!(
                "note: {} of `{name}` brought over to its new definition; {} kept the old one, because {why}; give the field a default, as in `field: int = 0`, to bring them over",
                values(n),
                values(self.failed.len())
            )),
        }
    }
}

/// Whether `ty` is an older definition of the plain struct `def`, or that or none.
fn old_struct(ty: Ty, def: &'static StructDef) -> bool {
    matches!(ty, Ty::Struct(d) | Ty::Maybe(d) if !std::ptr::eq(d, def) && std::ptr::eq(latest(d), def))
}

/// `ty` with the new definition in place of the old.
fn new_type(ty: Ty, def: &'static StructDef) -> Ty {
    match ty {
        Ty::Maybe(_) => Ty::Maybe(def),
        _ => Ty::Struct(def),
    }
}

/// Mark the arrays and maps that typed code may hold: those reached through
/// a typed field, a typed array or map, or a closure's captures. `typed`
/// says whether `v` itself was reached so.
fn held_by_type(v: Value, def: &'static StructDef, typed: bool, seen: &mut HashSet<(u64, bool)>, held: &mut HashSet<u64>) {
    // A list of work, not calls within calls: a linked list of a million
    // values is a million values deep.
    let mut work = vec![(v, typed)];
    while let Some((v, typed)) = work.pop() {
        if !matches!(v.tag, STRUCT | ARRAY | MAP | TUPLE | crate::value::FN) || !seen.insert((v.bits, typed)) {
            continue;
        }
        match v.tag {
            STRUCT => {
                // A value that the sweep brings over is replaced, so what it holds is not held by its old type.
                let replaced = v.as_struct().def.newer.get().is_some_and(|_| std::ptr::eq(latest(v.as_struct().def), def));
                for (slot, (_, ty)) in v.slots().iter().zip(&v.as_struct().def.fields) {
                    if !ty.inline() {
                        work.push((*slot, typed || (*ty != Ty::Any && !replaced)));
                    }
                }
            }
            TUPLE => work.extend(v.as_tuple().iter().map(|item| (*item, typed))),
            ARRAY => {
                if typed {
                    held.insert(v.bits);
                }
                let array = v.as_array();
                if !array.elem.inline() && array.elem.floats() == 0 && *array.elem != Ty::Bool {
                    for i in 0..array.len as usize {
                        work.push((array.get(i), typed || *array.elem != Ty::Any));
                    }
                }
            }
            MAP => {
                if typed {
                    held.insert(v.bits);
                }
                let map = v.as_map();
                for (key, value) in &map.entries {
                    work.push((*key, true));
                    work.push((*value, typed || map.types.1 != Ty::Any));
                }
            }
            _ => {
                let c = v.as_closure();
                if c.ncaptures > 0 {
                    for capture in unsafe { std::slice::from_raw_parts(c.captures, c.ncaptures as usize) } {
                        work.push((*capture, true));
                    }
                }
            }
        }
    }
}

/// Whether `new` is the newest definition of the older struct `old`, with
/// the same `?` or not.
fn newer_type(old: Ty, new: Ty) -> bool {
    match (old, new) {
        (Ty::Struct(o), Ty::Struct(n)) | (Ty::Maybe(o), Ty::Maybe(n)) => !std::ptr::eq(o, n) && std::ptr::eq(latest(o), n),
        _ => false,
    }
}
