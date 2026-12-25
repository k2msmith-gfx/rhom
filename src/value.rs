//! The run-time representation of an `any` value: a tag and 64 bits.
//!
//! Ints and floats are held in full, with no allocation. Strings, tuples and
//! functions are pointers to heap objects, which the collector (`gc`) frees
//! when the program can no longer reach them. Every constructor here enters
//! its object in the collector's books.

pub const NONE: u64 = 0;
pub const BOOL: u64 = 1;
pub const INT: u64 = 2;
pub const FLOAT: u64 = 3;
pub const STR: u64 = 4;
pub const FN: u64 = 5;
pub const TUPLE: u64 = 6;
/// Internal: a pointer to a heap `Value`, for a `var` that a closure captured.
pub const BOX: u64 = 7;
/// Internal: returned in place of a value while an error unwinds. The message
/// is held by the runtime.
pub const ERROR: u64 = 8;
/// A struct value: a pointer to a `types::StructObj`.
pub const STRUCT: u64 = 9;

/// A vector, quaternion or matrix: a pointer to its `f32`s on the heap.
pub const VEC2: u64 = 10;
pub const VEC3: u64 = 11;
pub const VEC4: u64 = 12;
pub const QUAT: u64 = 13;
pub const MAT2: u64 = 14;
pub const MAT3: u64 = 15;
pub const MAT4: u64 = 16;
/// A pointer to a `graphics::ArrayObj`.
pub const ARRAY: u64 = 17;
/// A pointer to a `graphics::ImageObj`.
pub const IMAGE: u64 = 18;
/// Pointers to the objects of `threads`.
pub const THREAD: u64 = 19;
pub const CHANNEL: u64 = 20;
pub const MUTEX: u64 = 21;
/// An address in C's memory, or of something given to C. Not a heap object.
pub const PTR: u64 = 22;
/// Internal: a pointer to a `cstruct::PackedObj`, the bytes of a struct while C has them.
pub const PACKED: u64 = 23;
/// A pointer to a `map::MapObj`.
pub const MAP: u64 = 24;
/// A syntax tree, for macros: a pointer to a `syntax::SyntaxObj`.
pub const SYNTAX: u64 = 25;
/// One character: its Unicode number, held in the value itself.
pub const CHAR: u64 = 26;

/// How many `f32`s a value with this tag holds.
pub fn float_count(tag: u64) -> usize {
    match tag {
        VEC2 => 2,
        VEC3 => 3,
        VEC4 | QUAT | MAT2 => 4,
        MAT3 => 9,
        MAT4 => 16,
        _ => 0,
    }
}

/// An `f32` as it is printed: `0.1`, `2.0`.
pub fn show_f32(x: f32) -> String {
    format!("{x:?}")
}

/// A char as it is written: `'a'`, `'\n'`, `'\''`.
pub fn show_char(c: char) -> String {
    match c {
        '\n' => "'\\n'".into(),
        '\t' => "'\\t'".into(),
        '\r' => "'\\r'".into(),
        '\0' => "'\\0'".into(),
        '\\' => "'\\\\'".into(),
        '\'' => "'\\''".into(),
        c => format!("'{c}'"),
    }
}

/// Two machine words, so the C ABI passes and returns it in registers.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Value {
    pub tag: u64,
    pub bits: u64,
}

/// Compiled code reads a heap object by offset, taking each field to be 8
/// bytes (`Codegen::word`). Where pointers are 4 bytes, as in wasm, a `Pad`
/// after a pointer keeps the fields that follow it where the code expects
/// them. It is empty where pointers are 8 bytes.
pub type Pad = [u32; (8 - std::mem::size_of::<usize>()) / 4];
pub const PAD: Pad = [0; (8 - std::mem::size_of::<usize>()) / 4];

/// The generic entry point of every function, compiled or built in.
pub type Code = unsafe extern "C" fn(*const Closure, u64, *const Value) -> Value;

/// A function value. Compiled code reads `code` and `captures` by offset.
#[repr(C)]
pub struct Closure {
    pub code: Code,
    pub pad0: Pad,
    pub arity: u64,
    pub captures: *const Value,
    pub pad2: Pad,
    /// Null for an anonymous function.
    pub name: *const String,
    pub pad3: Pad,
    /// The typed entry: takes and returns unboxed values. Null for a built-in.
    pub typed: *const (),
    pub pad4: Pad,
    /// Identifies the typed entry's machine type (`runtime::signature_id`), or
    /// 0 if no parameter or result is typed. A typed caller checks this before
    /// using `typed`, so it stays correct when the function is redefined.
    pub signature: u64,
    /// How many values `captures` points to.
    pub ncaptures: u64,
}

const _: () = assert!(std::mem::offset_of!(Closure, captures) == 16 && std::mem::offset_of!(Closure, typed) == 32 && std::mem::offset_of!(Closure, signature) == 40);

impl Closure {
    /// A function value's record, before its captures are given (`Value::closure`).
    pub fn new(code: Code, arity: u64, name: *const String, typed: *const (), signature: u64) -> Closure {
        Closure { code, pad0: PAD, arity, captures: std::ptr::null(), pad2: PAD, name, pad3: PAD, typed, pad4: PAD, signature, ncaptures: 0 }
    }
}

/// The code at an address that a value or a closure holds as a word.
///
/// # Safety
/// The address must be that of a function's generic entry.
pub unsafe fn code_at(addr: u64) -> Code {
    std::mem::transmute::<usize, Code>(addr as usize)
}

/// `Closure::arity` of a built-in that takes any number of arguments.
pub const VARIADIC: u64 = u64::MAX;

use crate::gc;
use crate::graphics::{ArrayObj, ImageObj};
use crate::types::{StructDef, StructObj, Ty};

/// Put something on the heap for good, or until the collector frees the object it belongs to.
pub fn leak<T>(x: T) -> *const T {
    Box::leak(Box::new(x))
}

/// Values on the heap, in exactly the space they need (so that they can be freed as a boxed slice).
pub fn leak_slice<T>(xs: Vec<T>) -> *mut T {
    Box::leak(xs.into_boxed_slice()).as_mut_ptr()
}

impl Value {
    pub const NONE: Value = Value { tag: NONE, bits: 0 };

    pub fn bool(b: bool) -> Value {
        Value { tag: BOOL, bits: b as u64 }
    }

    pub fn int(n: i64) -> Value {
        Value { tag: INT, bits: n as u64 }
    }

    pub fn float(x: f64) -> Value {
        Value { tag: FLOAT, bits: x.to_bits() }
    }

    pub fn char(c: char) -> Value {
        Value { tag: CHAR, bits: c as u64 }
    }

    pub fn str(s: String) -> Value {
        let bytes = 24 + s.len();
        gc::register(Value { tag: STR, bits: leak(s) as u64 }, bytes)
    }

    pub fn tuple(items: Vec<Value>) -> Value {
        let bytes = 24 + items.len() * 16;
        gc::register(Value { tag: TUPLE, bits: leak(items) as u64 }, bytes)
    }

    pub fn function(code: Code, arity: u64, name: Option<&str>, captures: Vec<Value>) -> Value {
        let name = name.map_or(std::ptr::null(), |n| leak(n.to_string()));
        Value::closure(Closure::new(code, arity, name, std::ptr::null(), 0), captures)
    }

    /// A function value with these captures. The name is not freed with it.
    pub fn closure(mut closure: Closure, captures: Vec<Value>) -> Value {
        let bytes = 64 + captures.len() * 16;
        closure.ncaptures = captures.len() as u64;
        closure.captures = leak_slice(captures);
        gc::register(Value { tag: FN, bits: leak(closure) as u64 }, bytes)
    }

    /// A captured `var`'s place on the heap.
    pub fn boxed(v: Value) -> Value {
        gc::register(Value { tag: BOX, bits: leak(v) as u64 }, 16)
    }

    /// A struct of these fields, which must fit its definition.
    pub fn structure(def: &'static StructDef, fields: Vec<Value>) -> Value {
        debug_assert_eq!(fields.len(), def.fields.len());
        let slots = fields.into_iter().zip(&def.fields).map(|(v, (_, ty))| Value::slot(*ty, v)).collect();
        Value::from_slots(def, slots)
    }

    /// A struct of fields as it keeps them, from `slot`.
    pub fn from_slots(def: &'static StructDef, slots: Vec<Value>) -> Value {
        let bytes = 16 + slots.len() * 16;
        gc::register(Value { tag: STRUCT, bits: leak(StructObj { def, pad: PAD, fields: leak_slice(slots) }) as u64 }, bytes)
    }

    /// A field's value as its struct keeps it: a vec2, vec3, vec4, quat or
    /// mat2 field has its floats in the 16 bytes themselves.
    pub fn slot(ty: Ty, v: Value) -> Value {
        if !ty.inline() || v.tag != ty.tag() {
            return v;
        }
        let mut raw = [0f32; 4];
        raw[..float_count(v.tag)].copy_from_slice(v.as_floats());
        unsafe { std::mem::transmute::<[f32; 4], Value>(raw) }
    }

    /// The value that a slot keeps, for a field of type `ty`.
    pub fn unslot(ty: Ty, slot: Value) -> Value {
        if !ty.inline() {
            return slot;
        }
        let raw = unsafe { std::mem::transmute::<Value, [f32; 4]>(slot) };
        Value::floats(ty.tag(), &raw[..float_count(ty.tag())])
    }

    // The accessors below trust the tag. The references they give are good
    // for as long as the value is reachable, not for good as their type says.

    pub fn as_str(&self) -> &'static str {
        debug_assert_eq!(self.tag, STR);
        unsafe { &*(self.bits as *const String) }
    }

    pub fn as_char(&self) -> char {
        debug_assert_eq!(self.tag, CHAR);
        char::from_u32(self.bits as u32).unwrap_or('\u{fffd}')
    }

    pub fn as_tuple(&self) -> &'static [Value] {
        debug_assert_eq!(self.tag, TUPLE);
        unsafe { &*(self.bits as *const Vec<Value>) }
    }

    pub fn as_closure(&self) -> &'static Closure {
        debug_assert_eq!(self.tag, FN);
        unsafe { &*(self.bits as *const Closure) }
    }

    pub fn as_struct(&self) -> &'static StructObj {
        debug_assert_eq!(self.tag, STRUCT);
        unsafe { &*(self.bits as *const StructObj) }
    }

    /// A vector, quaternion or matrix with the given tag.
    pub fn floats(tag: u64, xs: &[f32]) -> Value {
        debug_assert_eq!(xs.len(), float_count(tag));
        gc::register(Value { tag, bits: leak_slice(xs.to_vec()) as u64 }, xs.len() * 4)
    }

    pub fn as_floats(&self) -> &'static [f32] {
        unsafe { std::slice::from_raw_parts(self.bits as *const f32, float_count(self.tag)) }
    }

    pub fn is_floats(&self) -> bool {
        (VEC2..=MAT4).contains(&self.tag)
    }

    #[allow(clippy::mut_from_ref)]
    pub fn as_array(&self) -> &'static mut ArrayObj {
        debug_assert_eq!(self.tag, ARRAY);
        unsafe { &mut *(self.bits as *mut ArrayObj) }
    }

    pub fn as_image(&self) -> &'static ImageObj {
        debug_assert_eq!(self.tag, IMAGE);
        unsafe { &*(self.bits as *const ImageObj) }
    }

    /// A struct's fields as values. One whose floats are kept in its slot is made again.
    pub fn fields(&self) -> Vec<Value> {
        let def = self.as_struct().def;
        self.slots().iter().zip(&def.fields).map(|(slot, (_, ty))| Value::unslot(*ty, *slot)).collect()
    }

    /// A struct's fields as it keeps them; see `slot`.
    pub fn slots(&self) -> &'static [Value] {
        let s = self.as_struct();
        unsafe { std::slice::from_raw_parts(s.fields, s.def.fields.len()) }
    }

    pub fn type_name(&self) -> &'static str {
        match self.tag {
            NONE => "none",
            BOOL => "bool",
            INT => "int",
            FLOAT => "float",
            STR => "str",
            FN => "fn",
            TUPLE => "tuple",
            STRUCT => self.as_struct().def.name.as_str(),
            VEC2 => "vec2",
            VEC3 => "vec3",
            VEC4 => "vec4",
            QUAT => "quat",
            MAT2 => "mat2",
            MAT3 => "mat3",
            MAT4 => "mat4",
            ARRAY => "array",
            IMAGE => "image",
            THREAD => "thread",
            CHANNEL => "channel",
            MUTEX => "mutex",
            PTR => "ptr",
            MAP => "map",
            SYNTAX => "tree",
            CHAR => "char",
            _ => "internal",
        }
    }

    /// The value as source text, as the REPL prints it.
    ///
    /// What a value holds is written from a list of work, not by calls
    /// within calls: a linked list of a million values is a million values
    /// deep, and would overflow the stack.
    pub fn repr(&self) -> String {
        enum Step {
            Show(Value),
            Text(&'static str),
            /// The array or map has been written, so it may be written again elsewhere.
            Done(u64),
        }
        /// The values, with `between` between them, then `close`: pushed so that they come off in order.
        fn items(work: &mut Vec<Step>, values: impl DoubleEndedIterator<Item = Value> + ExactSizeIterator, close: &'static str) {
            work.push(Step::Text(close));
            let n = values.len();
            for (i, v) in values.rev().enumerate() {
                work.push(Step::Show(v));
                if i + 1 < n {
                    work.push(Step::Text(", "));
                }
            }
        }
        let mut out = String::new();
        let mut work = vec![Step::Show(*self)];
        // The arrays and maps being written: one that holds itself is shown as `[...]`.
        let mut open = std::collections::HashSet::new();
        while let Some(step) = work.pop() {
            let v = match step {
                Step::Show(v) => v,
                Step::Text(text) => {
                    out.push_str(text);
                    continue;
                }
                Step::Done(bits) => {
                    open.remove(&bits);
                    continue;
                }
            };
            match v.tag {
                STR => out.push_str(&format!("{:?}", v.as_str())),
                CHAR => out.push_str(&show_char(v.as_char())),
                TUPLE => {
                    let t = v.as_tuple();
                    out.push('(');
                    // `(x,)` keeps a one-element tuple distinct from grouping.
                    items(&mut work, t.iter().copied(), if t.len() == 1 { ",)" } else { ")" });
                }
                // A struct is shown as the call that makes it.
                // A kind of an enum with no fields is shown by its name.
                STRUCT if v.as_struct().def.unit() => out.push_str(&v.as_struct().def.name),
                STRUCT => {
                    out.push_str(&v.as_struct().def.name);
                    out.push('(');
                    items(&mut work, v.fields().into_iter(), ")");
                }
                // A vector is shown as the call that makes it; a matrix column after column.
                VEC2..=MAT4 => {
                    let shown: Vec<String> = v.as_floats().iter().map(|x| show_f32(*x)).collect();
                    out.push_str(&format!("{}({})", v.type_name(), shown.join(", ")));
                }
                ARRAY | MAP if !open.insert(v.bits) => out.push_str("[...]"),
                ARRAY => {
                    let a = v.as_array();
                    out.push('[');
                    work.push(Step::Done(v.bits));
                    items(&mut work, (0..a.len as usize).map(|i| a.get(i)), "]");
                }
                MAP => {
                    let entries = &v.as_map().entries;
                    work.push(Step::Done(v.bits));
                    // `["a": 1, "b": 2]`, and `[:]` for an empty map.
                    if entries.is_empty() {
                        out.push_str("[:]");
                        continue;
                    }
                    out.push('[');
                    work.push(Step::Text("]"));
                    for (i, (key, value)) in entries.iter().enumerate().rev() {
                        work.push(Step::Show(*value));
                        work.push(Step::Text(": "));
                        work.push(Step::Show(*key));
                        if i > 0 {
                            work.push(Step::Text(", "));
                        }
                    }
                }
                IMAGE => out.push_str(&format!("<image {}x{}>", v.as_image().width, v.as_image().height)),
                SYNTAX => out.push_str(&crate::syntax::repr(v)),
                _ => out.push_str(&v.display()),
            }
        }
        out
    }

    /// The value as `print` and `str` show it: a string without its quotes.
    pub fn display(&self) -> String {
        match self.tag {
            NONE => "none".into(),
            BOOL => (self.bits != 0).to_string(),
            INT => (self.bits as i64).to_string(),
            // Debug formatting keeps the `.0` that tells a float from an int.
            FLOAT => format!("{:?}", f64::from_bits(self.bits)),
            STR => self.as_str().to_string(),
            CHAR => self.as_char().to_string(),
            FN => {
                let name = self.as_closure().name;
                if name.is_null() { "<fn>".into() } else { format!("<fn {}>", unsafe { &*name }) }
            }
            TUPLE | STRUCT | VEC2..=IMAGE | MAP | SYNTAX => self.repr(),
            THREAD => "<thread>".into(),
            CHANNEL => "<channel>".into(),
            MUTEX => "<mutex>".into(),
            PTR if self.bits == 0 => "<ptr null>".into(),
            PTR => format!("<ptr {:#x}>", self.bits),
            _ => "<internal>".into(),
        }
    }
}
