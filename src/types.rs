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
    Str,
    Struct(&'static StructDef),
}

impl PartialEq for Ty {
    fn eq(&self, other: &Ty) -> bool {
        match (self, other) {
            (Ty::Struct(a), Ty::Struct(b)) => std::ptr::eq(*a, *b),
            _ => std::mem::discriminant(self) == std::mem::discriminant(other),
        }
    }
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
            Ty::Str => "str".into(),
            Ty::Struct(def) => def.name.clone(),
        }
    }

    /// The run-time tag of a value of this type. Not meaningful for `Any`.
    pub fn tag(self) -> u64 {
        match self {
            Ty::Any => value::NONE,
            Ty::Int => value::INT,
            Ty::Float => value::FLOAT,
            Ty::Bool => value::BOOL,
            Ty::Str => value::STR,
            Ty::Struct(_) => value::STRUCT,
        }
    }

    pub fn kind(self) -> Kind {
        Kind { tag: self.tag(), def: if let Ty::Struct(def) = self { Some(def) } else { None } }
    }

    /// Whether a value can be given where this type is declared. An int fits a float.
    pub fn fit_value(self, v: Value) -> Option<u8> {
        match self {
            Ty::Any => Some(0),
            Ty::Float if v.tag == value::INT => Some(1),
            Ty::Struct(def) => (v.tag == value::STRUCT && std::ptr::eq(v.as_struct().def, def)).then_some(2),
            ty => (v.tag == ty.tag()).then_some(2),
        }
    }

    /// The same question for an argument of a static type.
    pub fn fit_ty(self, arg: Ty) -> Fit {
        match (self, arg) {
            (Ty::Any, _) => Fit::Yes(0),
            (_, Ty::Any) => Fit::Maybe,
            (Ty::Float, Ty::Int) => Fit::Yes(1),
            (param, arg) if param == arg => Fit::Yes(2),
            _ => Fit::No,
        }
    }
}

/// What kind of value something is, for an error message: a tag, and for a struct, which one.
#[derive(Clone, Copy)]
pub struct Kind {
    pub tag: u64,
    pub def: Option<&'static StructDef>,
}

impl Kind {
    pub fn of(v: Value) -> Kind {
        Kind { tag: v.tag, def: if v.tag == value::STRUCT { Some(v.as_struct().def) } else { None } }
    }

    pub fn is_struct(self) -> bool {
        self.tag == value::STRUCT
    }

    /// As a phrase: "an int", "a Color".
    pub fn a(self) -> String {
        match (self.tag, self.def) {
            (value::NONE, _) => "none".into(),
            (value::BOOL, _) => "a bool".into(),
            (value::INT, _) => "an int".into(),
            (value::FLOAT, _) => "a float".into(),
            (value::STR, _) => "a str".into(),
            (value::FN, _) => "a function".into(),
            (value::TUPLE, _) => "a tuple".into(),
            (value::STRUCT, Some(def)) => {
                let article = if def.name.starts_with(['A', 'E', 'I', 'O', 'U']) { "an" } else { "a" };
                if def.current.load(std::sync::atomic::Ordering::Acquire) {
                    format!("{article} {}", def.name)
                } else {
                    format!("{article} {} as it was defined earlier", def.name)
                }
            }
            _ => "an internal value".into(),
        }
    }

    /// As a type name: "int", "Color".
    pub fn name(self) -> String {
        match self.def {
            Some(def) => def.name.clone(),
            None => Value { tag: self.tag, bits: 0 }.type_name().to_string(),
        }
    }
}

pub struct StructDef {
    pub name: String,
    /// The module that defines it.
    pub module: String,
    pub fields: Vec<(String, Ty)>,
    /// False once the struct has been defined again with other fields. Values
    /// made before that keep this definition.
    pub current: AtomicBool,
}

impl StructDef {
    pub fn field(&self, name: &str) -> Option<usize> {
        self.fields.iter().position(|(n, _)| n == name)
    }

    /// The declaration, as `describe` shows it.
    pub fn heading(&self) -> String {
        let fields: Vec<String> = self
            .fields
            .iter()
            .map(|(name, ty)| if *ty == Ty::Any { name.clone() } else { format!("{name}: {}", ty.name()) })
            .collect();
        format!("struct {} {{ {} }}", self.name, fields.join(", "))
    }
}

/// A struct value on the heap. It is never changed: assigning to a field
/// makes a new one. Compiled code reads `fields` by offset.
#[repr(C)]
pub struct StructObj {
    pub def: &'static StructDef,
    /// As many values as the definition has fields.
    pub fields: *const Value,
}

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
