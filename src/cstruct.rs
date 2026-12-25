//! Structs as C lays them out, and as C passes them.
//!
//! A Rhom struct is a row of tagged values. A struct whose fields all have
//! C types also has a C layout: sizes, offsets and padding as a C compiler
//! would give the same declaration. Nothing is kept in that layout; a value
//! is packed into it when it goes to C and unpacked when it comes back.
//!
//! - `Layout` is the size and the offsets, and `classify` says how the
//!   machine passes such a struct by value: in registers, piece by piece, or
//!   as a pointer to a copy.
//! - `Packer` builds the bytes. What a field points at (a nested struct, an
//!   array of structs, the text of a `cstr`) goes in the same block, after
//!   the struct, so one `free` gives it all back.

use crate::ffi::{self, pointer, CType, Place};
use crate::gc;
use crate::graphics::Entry;
use crate::runtime::{self, fail};
use crate::types::{Kind, StructDef, Ty};
use crate::value::*;
use std::ffi::c_void;

/// One number in a struct, as the machine sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Leaf {
    /// An int or a pointer of this many bytes.
    Int(usize),
    F32,
    F64,
}

pub struct Layout {
    pub size: usize,
    pub align: usize,
    /// Where each field starts.
    pub offsets: Vec<usize>,
    /// Every number in the struct and in the structs inside it, with where it starts.
    pub leaves: Vec<(usize, Leaf)>,
}

fn round_up(n: usize, to: usize) -> usize {
    n.div_ceil(to) * to
}

/// (size, alignment) of a field, and its numbers at offsets from its start.
fn measure(ty: &CType) -> Result<(usize, usize, Vec<(usize, Leaf)>), String> {
    let int = |n| Ok((n, n, vec![(0, Leaf::Int(n))]));
    match ty {
        CType::I8 | CType::U8 | CType::Bool => int(1),
        CType::I16 | CType::U16 => int(2),
        CType::I32 | CType::U32 => int(4),
        CType::I64 | CType::U64 | CType::CStr | CType::Ptr(_) | CType::Callback(_) => int(8),
        CType::F32 => Ok((4, 4, vec![(0, Leaf::F32)])),
        CType::F64 => Ok((8, 8, vec![(0, Leaf::F64)])),
        CType::Floats(n) => Ok((*n as usize * 4, 4, (0..*n as usize).map(|i| (i * 4, Leaf::F32)).collect())),
        CType::Struct(def) => {
            let l = layout(def.0)?;
            Ok((l.size, l.align, l.leaves.clone()))
        }
        CType::Void => Err("void has no size".into()),
    }
}

/// The C layout of a struct, or why it has none.
pub fn layout(def: &'static StructDef) -> Result<&'static Layout, String> {
    def.layout
        .get_or_init(|| {
            if def.fields.is_empty() {
                return Err(format!("`{}` has no fields, and C has no struct without fields", def.name));
            }
            let mut l = Layout { size: 0, align: 1, offsets: Vec::new(), leaves: Vec::new() };
            for ((name, ty), c) in def.fields.iter().zip(&def.c) {
                let Some(c) = c else {
                    let is = if *ty == Ty::Any { "has no type".to_string() } else { format!("is {}", ty.kind().a()) };
                    return Err(format!("`{}` has no C layout, because its field `{name}` {is}", def.name));
                };
                let (size, align, leaves) = measure(c)?;
                let at = round_up(l.size, align);
                l.offsets.push(at);
                l.leaves.extend(leaves.into_iter().map(|(o, leaf)| (at + o, leaf)));
                l.size = at + size;
                l.align = l.align.max(align);
            }
            l.size = round_up(l.size, l.align);
            Ok(l)
        })
        .as_ref()
        .map_err(String::clone)
}

pub const LAYOUT_HINT: &str = "give every field a C type: i8 to i64, u8 to u64, f32, f64, int, float, bool, a vector or matrix, cstr, ptr<T>, or a struct made the same way";

// How the machine passes a struct by value

/// A part of a struct as it travels in a register.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Piece {
    I64,
    F32,
    F64,
    /// Two `f32`s in one register (x86-64).
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))]
    F32x2,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Pass {
    /// In registers: each piece is loaded from the struct at its offset.
    /// `array` says that the pieces are alike and travel as one array, which
    /// is how ARM64 keeps a struct from being split between registers and the stack.
    Parts { pieces: Vec<(Piece, usize)>, array: bool },
    /// As a pointer to a copy; a result is written where a hidden first argument points.
    Memory,
}

/// ARM64 (AAPCS64, and Apple's version of it).
#[cfg(not(target_arch = "x86_64"))]
pub fn classify(l: &Layout) -> Pass {
    // Up to four floats of one kind and nothing else: one float register each.
    let first = l.leaves[0].1;
    if l.leaves.len() <= 4 && matches!(first, Leaf::F32 | Leaf::F64) && l.leaves.iter().all(|(_, leaf)| *leaf == first) {
        let (piece, size) = if first == Leaf::F32 { (Piece::F32, 4) } else { (Piece::F64, 8) };
        return Pass::Parts { pieces: (0..l.leaves.len()).map(|i| (piece, i * size)).collect(), array: true };
    }
    if l.size <= 16 {
        return Pass::Parts { pieces: (0..l.size.div_ceil(8)).map(|i| (Piece::I64, i * 8)).collect(), array: true };
    }
    Pass::Memory
}

/// x86-64 (System V). Not yet run on such a machine.
#[cfg(target_arch = "x86_64")]
pub fn classify(l: &Layout) -> Pass {
    if l.size > 16 {
        return Pass::Memory;
    }
    let mut pieces = Vec::new();
    for start in (0..l.size).step_by(8) {
        let inside: Vec<Leaf> = l.leaves.iter().filter(|(o, _)| (start..start + 8).contains(o)).map(|(_, leaf)| *leaf).collect();
        let piece = if inside.iter().any(|leaf| matches!(leaf, Leaf::Int(_))) {
            Piece::I64
        } else if inside.contains(&Leaf::F64) {
            Piece::F64
        } else if inside.len() == 2 {
            Piece::F32x2
        } else {
            Piece::F32
        };
        pieces.push((piece, start));
    }
    Pass::Parts { pieces, array: false }
}

/// The bytes a struct is given when it is loaded or stored piece by piece: whole words, and two at least.
pub fn padded(l: &Layout) -> usize {
    round_up(l.size, 8).max(16)
}

// Packing

/// A struct's bytes while they are made, and after them what its fields point at.
pub struct Packer {
    bytes: Vec<u8>,
    /// (where a pointer is, where in the block it points).
    inside: Vec<(usize, usize)>,
}

impl Packer {
    pub fn new() -> Packer {
        Packer { bytes: Vec::new(), inside: Vec::new() }
    }

    fn reserve(&mut self, size: usize, align: usize) -> usize {
        let at = round_up(self.bytes.len(), align);
        self.bytes.resize(at + size, 0);
        at
    }

    fn put(&mut self, at: usize, bytes: &[u8]) {
        self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
    }

    /// Whether anything was added after the first `size` bytes.
    fn only(&self, size: usize) -> bool {
        self.bytes.len() <= size && self.inside.is_empty()
    }

    /// The block, from `calloc`: whole words, and with its inner pointers set.
    pub fn finish(self) -> (*mut u8, usize) {
        let n = round_up(self.bytes.len(), 16).max(16);
        unsafe {
            let p = libc::calloc(n, 1) as *mut u8;
            std::ptr::copy_nonoverlapping(self.bytes.as_ptr(), p, self.bytes.len());
            for (at, target) in self.inside {
                (p.add(at) as *mut usize).write_unaligned(p as usize + target);
            }
            (p, n)
        }
    }
}

/// A complaint about a field's value: the message and a hint.
type Wrong = (String, Option<&'static str>);

fn wrong(def: &StructDef, i: usize, wants: &str, v: Value) -> Wrong {
    let c = def.c[i].as_ref().map_or(String::new(), CType::name);
    (format!("field `{}` of `{}` is declared `{c}`, so it must be {wants}, but it is {}", def.fields[i].0, def.name, Kind::of(v).a()), None)
}

fn no_layout(e: String) -> Wrong {
    let hint = hint(&e);
    (e, Some(hint))
}

/// What to do about a struct that has no layout.
pub fn hint(why: &str) -> &'static str {
    if why.contains("has no fields") { "give the struct at least one field" } else { LAYOUT_HINT }
}

/// Write a struct value at `at`, which has room for it.
pub fn pack_struct(p: &mut Packer, at: usize, def: &'static StructDef, v: Value) -> Result<(), Wrong> {
    let l = layout(def).map_err(no_layout)?;
    for (i, field) in v.fields().iter().enumerate() {
        pack_field(p, at + l.offsets[i], def, i, *field)?;
    }
    Ok(())
}

/// Structs one after another, as C sees an array of them. Gives where they start in the block.
fn pack_row(p: &mut Packer, def: &'static StructDef, items: &[Value]) -> Result<usize, Wrong> {
    let l = layout(def).map_err(no_layout)?;
    let at = p.reserve(l.size * items.len(), l.align.max(8));
    for (i, item) in items.iter().enumerate() {
        if item.tag != STRUCT || !std::ptr::eq(item.as_struct().def, def) {
            return Err((format!("element {i} of the array is {}, but the others are `{}`", Kind::of(*item).a(), def.name), Some("C reads an array of structs as one struct after another, all of the same kind")));
        }
        pack_struct(p, at + i * l.size, def, *item)?;
    }
    Ok(at)
}

/// The struct that a value would be packed as, if it is a struct or an array of them.
fn packable(v: Value) -> Option<&'static StructDef> {
    match v.tag {
        STRUCT => Some(v.as_struct().def),
        ARRAY if v.as_array().len > 0 => {
            let first = v.as_array().get(0);
            (first.tag == STRUCT).then(|| first.as_struct().def)
        }
        _ => None,
    }
}

/// Pack a struct, or an array of structs, at the end of the block.
fn pack_pointee(p: &mut Packer, v: Value) -> Result<usize, Wrong> {
    if v.tag == STRUCT {
        return pack_row(p, v.as_struct().def, &[v]);
    }
    let a = v.as_array();
    let items: Vec<Value> = (0..a.len as usize).map(|i| a.get(i)).collect();
    pack_row(p, items[0].as_struct().def, &items)
}

fn pack_field(p: &mut Packer, at: usize, def: &'static StructDef, i: usize, v: Value) -> Result<(), Wrong> {
    let c = def.c[i].as_ref().expect("a struct with a layout has a C type for every field");
    let number = match v.tag {
        INT => Some(v.bits as i64 as f64),
        FLOAT => Some(f64::from_bits(v.bits)),
        _ => None,
    };
    match c {
        CType::F32 => p.put(at, &(number.ok_or_else(|| wrong(def, i, "a number", v))? as f32).to_le_bytes()),
        CType::F64 => p.put(at, &number.ok_or_else(|| wrong(def, i, "a number", v))?.to_le_bytes()),
        CType::Bool => {
            if v.tag != BOOL {
                return Err(wrong(def, i, "a bool", v));
            }
            p.put(at, &[v.bits as u8]);
        }
        CType::Floats(n) => {
            if !v.is_floats() || v.as_floats().len() != *n as usize {
                return Err(wrong(def, i, &format!("a value of {n} floats"), v));
            }
            for (k, x) in v.as_floats().iter().enumerate() {
                p.put(at + k * 4, &x.to_le_bytes());
            }
        }
        CType::Struct(inner) => {
            if v.tag != STRUCT || !std::ptr::eq(v.as_struct().def, inner.0) {
                return Err(wrong(def, i, &Ty::Struct(inner.0).kind().a(), v));
            }
            pack_struct(p, at, inner.0, v)?;
        }
        CType::CStr => match v.tag {
            STR => {
                let text = p.reserve(v.as_str().len() + 1, 1);
                p.put(text, v.as_str().as_bytes());
                p.inside.push((at, text));
            }
            NONE => {}
            PTR => p.put(at, &v.bits.to_le_bytes()),
            _ => return Err(wrong(def, i, "a str, or `none` for no text", v)),
        },
        CType::Ptr(pointee) => {
            let addr = match v.tag {
                PTR => v.bits,
                NONE => 0,
                IMAGE => v.as_image().data as u64,
                VEC2..=MAT4 => v.bits,
                STRUCT | ARRAY if packable(v).is_some() => {
                    let found = packable(v).unwrap();
                    if pointee.is_some_and(|d| !std::ptr::eq(d.0, found)) {
                        return Err(wrong(def, i, &format!("a ptr, or {} or an array of them", Ty::Struct(pointee.unwrap().0).kind().a()), v));
                    }
                    let target = pack_pointee(p, v)?;
                    p.inside.push((at, target));
                    return Ok(());
                }
                ARRAY => v.as_array().data as u64,
                _ => return Err(wrong(def, i, "a ptr, `none`, a struct, an array, an image, a vector or a matrix", v)),
            };
            p.put(at, &addr.to_le_bytes());
        }
        CType::Callback(sig) => {
            let what = format!("field `{}` of `{}`", def.fields[i].0, def.name);
            let addr = ffi::callback(v, &**sig, &what)?;
            p.put(at, &(addr as u64).to_le_bytes());
        }
        CType::Void => unreachable!("a field is not void"),
        int => {
            if v.tag != INT {
                return Err(wrong(def, i, "an int", v));
            }
            let (bits, _) = int.int().unwrap();
            p.put(at, &v.bits.to_le_bytes()[..bits as usize / 8]);
        }
    }
    Ok(())
}

/// The struct at an address, as a Rhom value.
pub unsafe fn unpack(addr: usize, def: &'static StructDef) -> Value {
    let l = layout(def).expect("only a struct with a layout is read from C's memory");
    let mut fields = Vec::with_capacity(def.fields.len());
    for (i, (_, ty)) in def.fields.iter().enumerate() {
        let at = addr + l.offsets[i];
        macro_rules! read {
            ($t:ty) => {
                (at as *const $t).read_unaligned()
            };
        }
        fields.push(match def.c[i].as_ref().unwrap() {
            CType::I8 => Value::int(read!(i8) as i64),
            CType::I16 => Value::int(read!(i16) as i64),
            CType::I32 => Value::int(read!(i32) as i64),
            CType::I64 | CType::U64 => Value::int(read!(i64)),
            CType::U8 => Value::int(read!(u8) as i64),
            CType::U16 => Value::int(read!(u16) as i64),
            CType::U32 => Value::int(read!(u32) as i64),
            CType::F32 => Value::float(read!(f32) as f64),
            CType::F64 => Value::float(read!(f64)),
            CType::Bool => Value::bool(read!(u8) != 0),
            CType::Floats(n) => Value::floats(ty.tag(), std::slice::from_raw_parts(at as *const f32, *n as usize)),
            CType::Struct(inner) => unpack(at, inner.0),
            CType::CStr => ffi::rhom_from_cstr(read!(u64)),
            CType::Ptr(_) | CType::Callback(_) => pointer(read!(usize)),
            CType::Void => Value::NONE,
        });
    }
    Value::structure(def, fields)
}

// What compiled code calls

/// Packed bytes that live as long as the program can reach this object: what
/// a struct given to C points at for the length of the call.
pub struct PackedObj {
    pub data: *mut u8,
}

pub unsafe fn free(addr: usize) {
    let packed = Box::from_raw(addr as *mut PackedObj);
    libc::free(packed.data as *mut c_void);
}

fn packed(p: Packer) -> Value {
    let (data, bytes) = p.finish();
    gc::register(Value { tag: PACKED, bits: leak(PackedObj { data }) as u64 }, bytes + 16)
}

/// An argument that C takes as a struct or as a pointer: a struct, or an
/// array of structs, becomes packed bytes; anything else is passed on.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_pack(tag: u64, bits: u64, place: *const Place, at: u64) -> Value {
    let v = Value { tag, bits };
    let place = unsafe { &*place };
    let what = || format!("parameter `{}` of `{}`", place.param, place.function);
    let found = packable(v);
    if place.by_value {
        let def = place.def.expect("a struct parameter names its struct").0;
        if v.tag != STRUCT || !std::ptr::eq(v.as_struct().def, def) {
            let hint = format!("make one with `{}(...)`", def.name);
            return fail(format!("{} must be {}, but this is {}", what(), Ty::Struct(def).kind().a(), Kind::of(v).a()), at, Some(&hint));
        }
    } else {
        let Some(found) = found else { return v };
        if let Some(def) = place.def.filter(|d| !std::ptr::eq(d.0, found)) {
            return fail(format!("{} points at `{}`, but this is {}", what(), def.0.name, Kind::of(v).a()), at, Some("give a ptr, `none`, that struct, or an array of them"));
        }
    }
    let mut p = Packer::new();
    match pack_pointee(&mut p, v) {
        Ok(_) => packed(p),
        Err((msg, hint)) => fail(format!("{} cannot go to C: {msg}", what()), at, hint),
    }
}

/// The struct that C returned or passed, read from where compiled code stored it.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_unpack(addr: u64, def: *const StructDef) -> Value {
    unsafe { unpack(addr as usize, &*def) }
}

/// A struct that a Rhom function returns to C: its bytes are written at
/// `out`. What its fields point at is kept until this thread's next such result.
pub fn give_back(def: &'static StructDef, v: Value, out: *mut u8) -> Result<(), String> {
    thread_local! {
        static KEPT: std::cell::Cell<*mut u8> = const { std::cell::Cell::new(std::ptr::null_mut()) };
    }
    if v.tag != STRUCT || !std::ptr::eq(v.as_struct().def, def) {
        return Err(format!("C expects {} from this function, but it gave {}", Ty::Struct(def).kind().a(), Kind::of(v).a()));
    }
    let mut p = Packer::new();
    pack_pointee(&mut p, v).map_err(|(msg, _)| msg)?;
    let (data, _) = p.finish();
    unsafe {
        std::ptr::copy_nonoverlapping(data, out, layout(def).unwrap().size);
        libc::free(KEPT.replace(data) as *mut c_void);
    }
    Ok(())
}

// Built-in functions

fn named(name: &str, v: Value) -> Result<&'static StructDef, Value> {
    let def = match v.tag {
        STRUCT => Some(v.as_struct().def),
        _ => runtime::struct_def(v),
    };
    let def = def.ok_or_else(|| fail(format!("`{name}` needs the name of a struct, but it was given {}", Kind::of(v).a()), 0, Some("give the struct's name, as in `size_of(Rect)`")))?;
    layout(def).map_err(|e| fail(e.clone(), 0, Some(hint(&e))))?;
    Ok(def)
}

unsafe extern "C" fn builtin_size_of(_: *const Closure, _: u64, argv: *const Value) -> Value {
    match named("size_of", *argv) {
        Ok(def) => Value::int(layout(def).unwrap().size as i64),
        Err(e) => e,
    }
}

unsafe extern "C" fn builtin_pack(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let v = *argv;
    if packable(v).is_none() {
        return fail(format!("`pack` needs a struct or an array of structs, but it was given {}", Kind::of(v).a()), 0, Some("for an array of numbers use `.ptr`; for other memory use `alloc`"));
    }
    let mut p = Packer::new();
    match pack_pointee(&mut p, v) {
        Ok(_) => pointer(p.finish().0 as usize),
        Err((msg, hint)) => fail(msg, 0, hint),
    }
}

unsafe extern "C" fn builtin_read_struct(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let p = ffi::address("read_struct", *argv)?;
        let def = named("read_struct", *argv.add(1))?;
        let i = ffi::index("read_struct", argv, 2)?;
        Ok(unpack(p.wrapping_add((i * layout(def).unwrap().size as isize) as usize), def))
    })()
    .unwrap_or_else(|e| e)
}

unsafe extern "C" fn builtin_write_struct(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let at = ffi::address("write_struct", *argv)?;
        let i = ffi::index("write_struct", argv, 1)?;
        let v = *argv.add(2);
        if v.tag != STRUCT {
            return Err(fail(format!("`write_struct` stores a struct, but it was given {}", Kind::of(v).a()), 0, None));
        }
        let def = named("write_struct", v)?;
        let size = layout(def).unwrap().size;
        let mut p = Packer::new();
        p.reserve(size, 1);
        pack_struct(&mut p, 0, def, v).map_err(|(msg, hint)| fail(msg, 0, hint))?;
        if !p.only(size) {
            return Err(fail(
                format!("`write_struct` cannot store this `{}`: one of its fields holds a str, a struct or an array of structs, which would need memory of its own", def.name),
                0,
                Some("`pack` the value the field points at, store that ptr in the field, and `free` it when C is done with it"),
            ));
        }
        std::ptr::copy_nonoverlapping(p.bytes.as_ptr(), (at as *mut u8).offset(i * size as isize), size);
        Ok(Value::NONE)
    })()
    .unwrap_or_else(|e| e)
}

pub fn builtins() -> Vec<Entry> {
    vec![
        ("size_of", "fn size_of(struct)", "The bytes a struct takes in C's memory, as in `size_of(Rect)`.", 1, builtin_size_of),
        ("pack", "fn pack(value)", "A struct, or an array of structs, copied to new memory as C lays it out. Gives a ptr; `free` it when C is done with it.", 1, builtin_pack),
        ("read_struct", "fn read_struct(p, struct, i)", "The i-th struct at a ptr, as a value: `read_struct(p, Rect, 0)`.", 3, builtin_read_struct),
        ("write_struct", "fn write_struct(p, i, value)", "Store a struct as the i-th one at a ptr.", 3, builtin_write_struct),
    ]
}
