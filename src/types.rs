//! Static types, structures, and functions with several definitions.
//!
//! These are shared by the compiler, which uses them to choose a definition
//! when it knows the types of the arguments, and by the runtime, which
//! chooses by the values when it does not.

use crate::runtime::Global;
use crate::value::{self, Value};
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

/// The static type of an expression, a variable, a parameter or a field.
#[derive(Clone, Copy)]
pub enum Ty {
    /// Not known until run time: a tagged value.
    Any,
    Int,
    Float,
    Bool,
    /// One character: its Unicode number, held as an int is.
    Char,
    Str,
    Struct(&'static StructDef),
    /// `Node?`: a struct, or `none`. Held as the struct's address, 0 for none.
    Maybe(&'static StructDef),
    /// `vec2`, `vec3`, `vec4`: that many `f32`s.
    Vec(u8),
    /// A quaternion: x, y, z, w as `f32`s.
    Quat,
    /// `mat2`, `mat3`, `mat4`: a square matrix of `f32`s, column after column.
    Mat(u8),
    /// `[T]`: a growable array. The element type comes from `array_of`, so
    /// that two array types are the same exactly when the pointers are.
    Array(&'static Ty),
    Image,
    /// `[K: V]`: a hash map, from `map_of`, so that two map types are the
    /// same exactly when the pointers are.
    Map(&'static (Ty, Ty)),
    /// `int?`, `[float]?`: a value of a type that is not a struct, or `none`,
    /// from `or_none`. Held as a tagged value, as `any` is, and checked.
    Or(&'static Ty),
    /// `fn(int) -> int`: a function, from `fn_of`. Held as a tagged value;
    /// calling it converts the arguments and checks the result.
    Fn(&'static FnTy),
}

/// The parameters and result of a function type; `ret` is none for `fn(int)`.
#[derive(PartialEq)]
pub struct FnTy {
    pub params: Vec<Ty>,
    pub ret: Option<Ty>,
}

/// The type of a value of `ty` or none. `ty` is not a struct, whose
/// `Node?` is `Ty::Maybe`, nor `any` or a type that is already this.
pub fn or_none(ty: Ty) -> Ty {
    static KNOWN: Mutex<Vec<&'static Ty>> = Mutex::new(Vec::new());
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = known.iter().find(|t| ***t == ty) {
        return Ty::Or(found);
    }
    let kept: &'static Ty = Box::leak(Box::new(ty));
    known.push(kept);
    Ty::Or(kept)
}

/// The type of a function with these parameters and result.
pub fn fn_of(params: Vec<Ty>, ret: Option<Ty>) -> Ty {
    static KNOWN: Mutex<Vec<&'static FnTy>> = Mutex::new(Vec::new());
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    let sig = FnTy { params, ret };
    if let Some(found) = known.iter().find(|t| ***t == sig) {
        return Ty::Fn(found);
    }
    let kept: &'static FnTy = Box::leak(Box::new(sig));
    known.push(kept);
    Ty::Fn(kept)
}

impl PartialEq for Ty {
    fn eq(&self, other: &Ty) -> bool {
        match (self, other) {
            (Ty::Struct(a), Ty::Struct(b)) | (Ty::Maybe(a), Ty::Maybe(b)) => std::ptr::eq(*a, *b),
            (Ty::Array(a), Ty::Array(b)) => std::ptr::eq(*a, *b),
            (Ty::Map(a), Ty::Map(b)) => std::ptr::eq(*a, *b),
            (Ty::Or(a), Ty::Or(b)) => std::ptr::eq(*a, *b),
            (Ty::Fn(a), Ty::Fn(b)) => std::ptr::eq(*a, *b),
            (Ty::Vec(a), Ty::Vec(b)) | (Ty::Mat(a), Ty::Mat(b)) => a == b,
            _ => std::mem::discriminant(self) == std::mem::discriminant(other),
        }
    }
}

/// The type of an array of `elem`.
pub fn array_of(elem: Ty) -> Ty {
    static KNOWN: Mutex<Vec<&'static Ty>> = Mutex::new(Vec::new());
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = known.iter().find(|t| ***t == elem) {
        return Ty::Array(found);
    }
    let kept: &'static Ty = Box::leak(Box::new(elem));
    known.push(kept);
    Ty::Array(kept)
}

/// The type of a map from `key` to `value`.
pub fn map_of(key: Ty, value: Ty) -> Ty {
    static KNOWN: Mutex<Vec<&'static (Ty, Ty)>> = Mutex::new(Vec::new());
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = known.iter().find(|t| t.0 == key && t.1 == value) {
        return Ty::Map(found);
    }
    let kept: &'static (Ty, Ty) = Box::leak(Box::new((key, value)));
    known.push(kept);
    Ty::Map(kept)
}

/// `Ty::Map(types)` kept for good, for a `Kind` to point to.
pub fn map_ty(types: &'static (Ty, Ty)) -> &'static Ty {
    static KNOWN: Mutex<Vec<&'static Ty>> = Mutex::new(Vec::new());
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(found) = known.iter().find(|t| matches!(t, Ty::Map(k) if std::ptr::eq(*k, types))) {
        return found;
    }
    let kept: &'static Ty = Box::leak(Box::new(Ty::Map(types)));
    known.push(kept);
    kept
}

/// Whether a case with parameters `new` takes the place of one with `old`:
/// the same types, where a struct or enum may be one defined again since,
/// in the same module with the same name. A function sent again after its
/// struct changed then replaces the old one rather than being added beside it.
pub fn same_params(new: &[Ty], old: &[Ty]) -> bool {
    fn same(new: Ty, old: Ty) -> bool {
        let again = |n: &StructDef, o: &StructDef| std::ptr::eq(n, o) || (n.name == o.name && n.module == o.module && !o.current.load(std::sync::atomic::Ordering::Acquire));
        match (new, old) {
            (Ty::Struct(n), Ty::Struct(o)) | (Ty::Maybe(n), Ty::Maybe(o)) => again(n, o),
            (Ty::Array(n), Ty::Array(o)) => same(*n, *o),
            (Ty::Map(n), Ty::Map(o)) => same(n.0, o.0) && same(n.1, o.1),
            (n, o) => n == o,
        }
    }
    new.len() == old.len() && new.iter().zip(old).all(|(n, o)| same(*n, *o))
}

/// How well an argument suits a parameter.
pub enum Fit {
    /// It does; a higher score is a closer fit.
    Yes(u8),
    /// Not known until the code runs.
    Maybe,
    No,
}

impl Ty {
    pub fn name(self) -> String {
        match self {
            Ty::Any => "any".into(),
            Ty::Int => "int".into(),
            Ty::Float => "float".into(),
            Ty::Bool => "bool".into(),
            Ty::Char => "char".into(),
            Ty::Str => "str".into(),
            Ty::Struct(def) => def.name.clone(),
            Ty::Maybe(def) => format!("{}?", def.name),
            Ty::Vec(n) => format!("vec{n}"),
            Ty::Quat => "quat".into(),
            Ty::Mat(n) => format!("mat{n}"),
            Ty::Array(elem) => format!("[{}]", elem.name()),
            Ty::Image => "image".into(),
            Ty::Map((k, v)) => format!("[{}: {}]", k.name(), v.name()),
            Ty::Or(ty) => format!("{}?", ty.name()),
            Ty::Fn(sig) => {
                let params: Vec<String> = sig.params.iter().map(|p| p.name()).collect();
                match sig.ret {
                    Some(ret) => format!("fn({}) -> {}", params.join(", "), ret.name()),
                    None => format!("fn({})", params.join(", ")),
                }
            }
        }
    }

    /// Whether a value of this type is held as a tagged value: `any`, `int?`
    /// and a function type.
    pub fn tagged(self) -> bool {
        matches!(self, Ty::Any | Ty::Or(_) | Ty::Fn(_))
    }

    /// The type of a value.
    pub fn of(v: Value) -> Ty {
        match v.tag {
            value::INT => Ty::Int,
            value::FLOAT => Ty::Float,
            value::BOOL => Ty::Bool,
            value::CHAR => Ty::Char,
            value::STR => Ty::Str,
            value::STRUCT => Ty::Struct(v.as_struct().def),
            value::VEC2..=value::VEC4 => Ty::Vec((v.tag - value::VEC2) as u8 + 2),
            value::QUAT => Ty::Quat,
            value::MAT2..=value::MAT4 => Ty::Mat((v.tag - value::MAT2) as u8 + 2),
            value::ARRAY => Ty::Array(v.as_array().elem),
            value::IMAGE => Ty::Image,
            value::MAP => Ty::Map(v.as_map().types),
            _ => Ty::Any,
        }
    }

    /// The value an array element or a local of this type holds, from its 8 bytes.
    pub fn value_from(self, bits: u64) -> Value {
        match self {
            Ty::Maybe(_) if bits == 0 => Value::NONE,
            ty => Value { tag: ty.tag(), bits },
        }
    }

    /// Whether a struct field of this type keeps its floats in its own
    /// 16 bytes, not in an object of their own: a vec2, vec3, vec4, quat or mat2.
    pub fn inline(self) -> bool {
        matches!(self, Ty::Vec(_) | Ty::Quat | Ty::Mat(2))
    }

    /// How many `f32`s a vector, quaternion or matrix has; 0 for other types.
    pub fn floats(self) -> u32 {
        match self {
            Ty::Vec(n) => n as u32,
            Ty::Quat => 4,
            Ty::Mat(n) => (n * n) as u32,
            _ => 0,
        }
    }

    /// The bytes an element of this type takes in an array.
    pub fn stride(self) -> usize {
        match self {
            Ty::Any | Ty::Or(_) | Ty::Fn(_) => 16,
            Ty::Bool => 1,
            Ty::Vec(_) | Ty::Quat | Ty::Mat(_) => self.floats() as usize * 4,
            _ => 8,
        }
    }

    /// The run-time tag of a value of this type. Not meaningful for `Any`.
    pub fn tag(self) -> u64 {
        match self {
            Ty::Any => value::NONE,
            Ty::Int => value::INT,
            Ty::Float => value::FLOAT,
            Ty::Bool => value::BOOL,
            Ty::Char => value::CHAR,
            Ty::Str => value::STR,
            Ty::Struct(_) | Ty::Maybe(_) => value::STRUCT,
            Ty::Vec(n) => value::VEC2 + n as u64 - 2,
            Ty::Quat => value::QUAT,
            Ty::Mat(n) => value::MAT2 + n as u64 - 2,
            Ty::Array(_) => value::ARRAY,
            Ty::Image => value::IMAGE,
            Ty::Map(_) => value::MAP,
            Ty::Or(ty) => ty.tag(),
            Ty::Fn(_) => value::FN,
        }
    }

    pub fn kind(self) -> Kind {
        if let Ty::Or(ty) = self {
            return Kind { maybe: true, ..ty.kind() };
        }
        Kind {
            tag: self.tag(),
            def: if let Ty::Struct(def) | Ty::Maybe(def) = self { Some(def) } else { None },
            elem: match self {
                Ty::Array(elem) => Some(elem),
                Ty::Map(types) => Some(map_ty(types)),
                _ => None,
            },
            maybe: matches!(self, Ty::Maybe(_)),
        }
    }

    /// Whether a value can be given where this type is declared. An int fits a float.
    pub fn fit_value(self, v: Value) -> Option<u8> {
        match self {
            Ty::Any => Some(0),
            Ty::Float if v.tag == value::INT => Some(1),
            Ty::Struct(def) => (v.tag == value::STRUCT && def.admits(v.as_struct().def)).then_some(2),
            Ty::Maybe(def) => (v.tag == value::NONE || (v.tag == value::STRUCT && def.admits(v.as_struct().def))).then_some(2),
            Ty::Array(elem) => (v.tag == value::ARRAY && std::ptr::eq(v.as_array().elem, elem)).then_some(2),
            Ty::Map(types) => (v.tag == value::MAP && std::ptr::eq(v.as_map().types, types)).then_some(2),
            Ty::Or(_) if v.tag == value::NONE => Some(2),
            Ty::Or(ty) => ty.fit_value(v),
            ty => (v.tag == ty.tag()).then_some(2),
        }
    }

    /// The same question for an argument of a static type.
    pub fn fit_ty(self, arg: Ty) -> Fit {
        match (self, arg) {
            (Ty::Any, _) => Fit::Yes(0),
            (_, Ty::Any) => Fit::Maybe,
            (Ty::Float, Ty::Int) => Fit::Yes(1),
            // A `Node` is always a `Node?`; a `Node?` is a `Node` unless it is none.
            (Ty::Maybe(a), Ty::Struct(b)) if std::ptr::eq(a, b) => Fit::Yes(1),
            (Ty::Struct(a), Ty::Maybe(b)) if std::ptr::eq(a, b) => Fit::Maybe,
            // A `Circle` is a `Shape`; a `Shape` may be a `Circle`.
            (Ty::Struct(a) | Ty::Maybe(a), Ty::Struct(b)) if a.admits(b) => Fit::Yes(1),
            (Ty::Maybe(a), Ty::Maybe(b)) if a.admits(b) => Fit::Yes(1),
            (Ty::Struct(a) | Ty::Maybe(a), Ty::Struct(b) | Ty::Maybe(b)) if b.admits(a) => Fit::Maybe,
            (param, arg) if param == arg => Fit::Yes(2),
            // An `int` is always an `int?`; an `int?` is an `int` unless it is none.
            (Ty::Or(ty), arg) => match ty.fit_ty(arg) {
                Fit::Yes(n) => Fit::Yes(n.min(1)),
                other => other,
            },
            (param, Ty::Or(ty)) => match param.fit_ty(*ty) {
                Fit::No => Fit::No,
                _ => Fit::Maybe,
            },
            // Whether a function takes the arguments is found when it is called.
            (Ty::Fn(_), Ty::Fn(_)) => Fit::Maybe,
            _ => Fit::No,
        }
    }
}

/// What kind of value something is, for an error message: a tag, and for a struct, which one.
#[derive(Clone, Copy)]
pub struct Kind {
    pub tag: u64,
    pub def: Option<&'static StructDef>,
    /// For an array, the type of its elements; for a map, the map's own type.
    pub elem: Option<&'static Ty>,
    /// For a struct that is wanted: whether none would do as well, as for `Node?`.
    pub maybe: bool,
}

impl Kind {
    pub fn of(v: Value) -> Kind {
        Kind {
            tag: v.tag,
            def: if v.tag == value::STRUCT { Some(v.as_struct().def) } else { None },
            elem: match v.tag {
                value::ARRAY => Some(v.as_array().elem),
                value::MAP => Some(map_ty(v.as_map().types)),
                _ => None,
            },
            maybe: false,
        }
    }

    /// A vector, quaternion or matrix.
    pub fn is_floats(self) -> bool {
        (value::VEC2..=value::MAT4).contains(&self.tag)
    }

    pub fn is_struct(self) -> bool {
        self.tag == value::STRUCT
    }

    /// As a phrase: "an int", "a Color".
    pub fn a(self) -> String {
        if self.maybe && self.def.is_none() {
            return format!("{} or none", Kind { maybe: false, ..self }.a());
        }
        match (self.tag, self.def) {
            (value::NONE, _) => "none".into(),
            (value::BOOL, _) => "a bool".into(),
            (value::INT, _) => "an int".into(),
            (value::FLOAT, _) => "a float".into(),
            (value::STR, _) => "a str".into(),
            (value::CHAR, _) => "a char".into(),
            (value::FN, _) => "a function".into(),
            (value::TUPLE, _) => "a tuple".into(),
            (value::PTR, _) => "a ptr".into(),
            (value::THREAD, _) => "a thread".into(),
            (value::CHANNEL, _) => "a channel".into(),
            (value::MUTEX, _) => "a mutex".into(),
            (value::STRUCT, Some(def)) => {
                let article = if def.name.starts_with(['A', 'E', 'I', 'O', 'U']) { "an" } else { "a" };
                let or_none = if self.maybe { " or none" } else { "" };
                if def.current.load(std::sync::atomic::Ordering::Acquire) {
                    format!("{article} {}{or_none}", def.name)
                } else {
                    format!("{article} {} as it was defined earlier{or_none}", def.name)
                }
            }
            (value::ARRAY, _) => match self.elem {
                Some(elem) => {
                    let name = elem.name();
                    format!("{} [{name}] array", if name.starts_with(['a', 'i']) { "an" } else { "a" })
                }
                None => "an array".into(),
            },
            (value::IMAGE, _) => "an image".into(),
            (value::SYNTAX, _) => "a tree".into(),
            (value::MAP, _) => match self.elem {
                Some(Ty::Map((Ty::Any, Ty::Any))) | None => "a map".into(),
                Some(ty) => format!("a {} map", ty.name()),
            },
            _ if self.is_floats() => format!("a {}", self.name()),
            _ => "an internal value".into(),
        }
    }

    /// As a type name: "int", "Color".
    pub fn name(self) -> String {
        match (self.def, self.elem) {
            (Some(def), _) => def.name.clone(),
            (_, Some(ty @ Ty::Map(_))) => ty.name(),
            (_, Some(elem)) => format!("[{}]", elem.name()),
            _ => Value { tag: self.tag, bits: 0 }.type_name().to_string(),
        }
    }
}

/// A value set once, after what holds it has been shared. Until then it reads as empty.
pub struct Late<T>(std::sync::OnceLock<T>, T);

impl<T: Default> Late<T> {
    pub fn new() -> Self {
        Late(std::sync::OnceLock::new(), T::default())
    }

    pub fn set(&self, v: T) {
        let _ = self.0.set(v);
    }

    pub fn is_set(&self) -> bool {
        self.0.get().is_some()
    }
}

impl<'a, T> IntoIterator for &'a Late<Vec<T>> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl<T> std::ops::Deref for Late<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0.get().unwrap_or(&self.1)
    }
}

pub struct StructDef {
    pub name: String,
    /// The module that defines it.
    pub module: String,
    /// Set once its declaration has been read. A struct named by another
    /// struct's field before its own declaration has none until then.
    pub fields: Late<Vec<(String, Ty)>>,
    /// The C type of each field, for one that has one.
    pub c: Late<Vec<Option<crate::ffi::CType>>>,
    /// The struct as C lays it out, worked out when first asked for; or why it cannot be.
    pub layout: std::sync::OnceLock<Result<crate::cstruct::Layout, String>>,
    /// The default of each field as written, for one that has one. A
    /// definition with the same fields and other defaults replaces these.
    pub defaults: std::sync::Mutex<Vec<Option<String>>>,
    /// What the `///` lines say about the struct, and about each field. A
    /// definition with the same fields and other words replaces these.
    pub docs: std::sync::Mutex<(Option<String>, Vec<Option<String>>)>,
    /// For each default, its value if it is written out (`0`, `"mesh"`,
    /// `none`), or else a function of no arguments that gives it. Set when
    /// the definition runs.
    pub thunks: std::sync::Mutex<Vec<crate::value::Value>>,
    /// False once the struct has been defined again with other fields. Values
    /// made before that keep this definition.
    pub current: AtomicBool,
    /// An enum, not a struct: it has no fields and no values of its own, and
    /// a value of any of its `variants` is one of it.
    pub enumeration: bool,
    /// For an enum, its kinds, each a struct; set once its declaration has been read.
    pub variants: Late<Vec<&'static StructDef>>,
    /// For a kind of an enum, the enum.
    pub owner: std::sync::OnceLock<&'static StructDef>,
    /// The definition that took this one's place, with other fields, and the
    /// one this took the place of: values are brought over along these.
    pub newer: std::sync::OnceLock<&'static StructDef>,
    pub older: std::sync::OnceLock<&'static StructDef>,
}

impl StructDef {
    /// A struct whose fields are set later.
    pub fn new(name: &str, module: &str) -> &'static StructDef {
        Box::leak(Box::new(Self::fresh(name, module)))
    }

    /// An enum whose kinds are set later.
    pub fn new_enum(name: &str, module: &str) -> &'static StructDef {
        let def = Box::leak(Box::new(StructDef { enumeration: true, ..Self::fresh(name, module) }));
        def.fields.set(Vec::new());
        def.c.set(Vec::new());
        def
    }

    fn fresh(name: &str, module: &str) -> StructDef {
        StructDef {
            name: name.to_string(),
            module: module.to_string(),
            fields: Late::new(),
            c: Late::new(),
            layout: std::sync::OnceLock::new(),
            defaults: Default::default(),
            docs: Default::default(),
            thunks: Default::default(),
            current: AtomicBool::new(true),
            enumeration: false,
            variants: Late::new(),
            owner: std::sync::OnceLock::new(),
            newer: std::sync::OnceLock::new(),
            older: std::sync::OnceLock::new(),
        }
    }

    /// Whether a value of `other` is a value of this type: the same struct,
    /// or a kind of this enum.
    pub fn admits(&self, other: &StructDef) -> bool {
        std::ptr::eq(self, other) || (self.enumeration && other.owner.get().is_some_and(|o| std::ptr::eq(*o, self)))
    }

    /// A kind of an enum with no fields, such as `Empty`: a single value, written without brackets.
    pub fn unit(&self) -> bool {
        self.owner.get().is_some() && self.fields.is_empty()
    }

    pub fn field(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|(n, _)| n == name)
    }

    /// The declaration, as `describe` shows it.
    pub fn heading(&self) -> String {
        if self.enumeration {
            let kinds: Vec<String> = self.variants.iter().map(|v| v.kind_heading()).collect();
            return format!("enum {} {{ {} }}", self.name, kinds.join(", "));
        }
        if let Some(owner) = self.owner.get() {
            return owner.heading();
        }
        format!("struct {} {{ {} }}", self.name, self.field_headings().join(", "))
    }

    /// A kind of an enum as its declaration writes it: `Circle(r: float)`, or `Empty`.
    fn kind_heading(&self) -> String {
        if self.fields.is_empty() { self.name.clone() } else { format!("{}({})", self.name, self.field_headings().join(", ")) }
    }

    fn field_headings(&self) -> Vec<String> {
        let defaults = self.defaults();
        let fields: Vec<String> = self
            .fields
            .iter()
            .zip(&self.c)
            .map(|((name, ty), c)| match c {
                // A C type that Rhom holds as something wider, or as any value, is shown as it was written.
                Some(c) if !matches!(c, crate::ffi::CType::Floats(_) | crate::ffi::CType::I64 | crate::ffi::CType::F64) && c.name() != ty.name() => format!("{name}: {}", c.name()),
                _ if *ty == Ty::Any => name.clone(),
                _ => format!("{name}: {}", ty.name()),
            })
            .zip(&defaults)
            .map(|(field, default)| match default {
                Some(text) => format!("{field} = {text}"),
                None => field,
            })
            .collect();
        fields
    }

    /// What the `///` lines say about the struct, then a line for each field they describe.
    pub fn doc(&self) -> Option<String> {
        let (doc, fields) = self.docs.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let fields: Vec<String> = self.fields.iter().zip(fields).filter_map(|((name, _), d)| Some(format!("{name}: {}", d?.replace('\n', "\n    ")))).collect();
        match (doc, fields.is_empty()) {
            (doc, true) => doc,
            (None, false) => Some(fields.join("\n")),
            (Some(doc), false) => Some(format!("{doc}\n\n{}", fields.join("\n"))),
        }
    }

    /// The default of a field, worked out now, if the field has one. It may be an error.
    pub fn default_value(&self, index: usize) -> Option<crate::value::Value> {
        self.defaults.lock().unwrap_or_else(|e| e.into_inner()).get(index)?.as_ref()?;
        let held = self.thunks.lock().unwrap_or_else(|e| e.into_inner()).get(index).copied()?;
        Some(if held.tag == crate::value::FN { crate::runtime::call(held, &[]) } else { held })
    }

    pub fn defaults(&self) -> Vec<Option<String>> {
        self.defaults.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// A struct value on the heap. It is never changed: assigning to a field
/// makes a new one. Compiled code reads `fields` by offset.
#[repr(C)]
pub struct StructObj {
    pub def: &'static StructDef,
    pub pad: crate::value::Pad,
    /// As many values as the definition has fields.
    pub fields: *const Value,
}

const _: () = assert!(std::mem::offset_of!(StructObj, fields) == 8);

/// One definition of a function.
pub struct Case {
    pub owner: &'static Generic,
    pub params: Vec<Ty>,
    /// Takes any number of arguments (a built-in such as `print`).
    pub variadic: bool,
    pub ret: Ty,
    /// `fn area(r: float) -> float`
    pub heading: String,
    pub doc: Option<String>,
    /// Holds the function value once the definition has run.
    pub cell: &'static Global,
    /// Identifies the machine type of the typed entry; 0 if nothing is typed.
    pub signature: u64,
    /// What the compiler expected when it compiled the definition: how many
    /// cases the function would then have, and its stamp.
    pub predicted: (usize, u64),
    /// The source text the definition is in; 0 for a built-in.
    pub source: u32,
    /// The definition takes the place of the one the function had, whatever
    /// its parameters were: one of the two has defaults.
    pub replaces: bool,
    /// The names of the parameters, for a call that names its values. None for a built-in.
    pub names: Vec<String>,
    /// The default of each parameter as written, for one that has one.
    pub defaults: Vec<Option<String>>,
    /// For each default, its value if it is written out, or else a function
    /// of no arguments that gives it. Set when the definition runs.
    pub thunks: Mutex<Vec<crate::value::Value>>,
    /// The definition as written, and the module it is in: a caller may
    /// compile a copy of it in its own code, to be inlined. None for a built-in.
    pub written: Option<Box<(crate::ast::FnDef, String)>>,
}

impl Case {
    /// The default of a parameter, worked out now, if the parameter has one. It may be an error.
    pub fn default_value(&self, index: usize) -> Option<crate::value::Value> {
        self.defaults.get(index)?.as_ref()?;
        let held = self.thunks.lock().unwrap_or_else(|e| e.into_inner()).get(index).copied()?;
        Some(if held.tag == crate::value::FN { crate::runtime::call(held, &[]) } else { held })
    }

    pub fn has_defaults(&self) -> bool {
        self.defaults.iter().any(Option::is_some)
    }
}

/// A function name with its definitions.
pub struct Generic {
    pub name: String,
    /// The name's cell. It holds the function value if there is one
    /// definition, and otherwise a dispatcher that chooses among them.
    pub global: &'static Global,
    /// An operator: its built-in behaviour is not a case, so its cell always holds a dispatcher.
    pub operator: bool,
    pub state: Mutex<GenericState>,
}

pub struct GenericState {
    pub cases: Vec<&'static Case>,
    /// Identifies this set of definitions. A call compiled to go straight to
    /// one case checks that the function value in the name's cell still
    /// carries this stamp. 0 means there is no typed case to go straight to.
    pub stamp: u64,
}

impl Generic {
    pub fn state(&self) -> std::sync::MutexGuard<'_, GenericState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn headings(&self) -> Vec<String> {
        self.state().cases.iter().map(|c| c.heading.clone()).collect()
    }
}

pub enum Choice {
    One(&'static Case),
    /// It depends on values not known until the code runs.
    Maybe,
    /// Two cases fit and neither is the more specific.
    Ambiguous(&'static Case, &'static Case),
    None,
}

/// The most specific case for `n` arguments. `fit` says how well argument `i`
/// suits a parameter type. A case is more specific than another if it fits at
/// least as closely at every argument and more closely at one.
pub fn choose(cases: &[&'static Case], n: usize, fit: impl Fn(Ty, usize) -> Fit) -> Choice {
    let mut maybe = false;
    let mut fits: Vec<(&'static Case, Vec<u8>)> = Vec::new();
    'cases: for case in cases.iter().filter(|c| c.variadic || c.params.len() == n) {
        let mut scores = Vec::with_capacity(n);
        let mut certain = true;
        for i in 0..n {
            match fit(if case.variadic { Ty::Any } else { case.params[i] }, i) {
                Fit::Yes(score) => scores.push(score),
                Fit::Maybe => certain = false,
                Fit::No => continue 'cases,
            }
        }
        if certain {
            fits.push((case, scores));
        } else {
            maybe = true;
        }
    }
    if maybe {
        return Choice::Maybe;
    }
    let beats = |a: &(&'static Case, Vec<u8>), b: &(&'static Case, Vec<u8>)| {
        a.1.iter().zip(&b.1).all(|(x, y)| x >= y) && (a.1.iter().zip(&b.1).any(|(x, y)| x > y) || (!a.0.variadic && b.0.variadic))
    };
    let best = fits.iter().find(|a| fits.iter().all(|b| std::ptr::eq(a.0, b.0) || beats(a, b)));
    match (best, fits.len()) {
        (Some(best), _) => Choice::One(best.0),
        (None, 0) => Choice::None,
        (None, _) => Choice::Ambiguous(fits[0].0, fits[1].0),
    }
}
