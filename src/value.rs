//! The run-time representation of an `any` value: a tag and 64 bits.
//!
//! Ints and floats are held in full, with no allocation. Strings, tuples and
//! functions are pointers to heap objects. There is no collector yet: heap
//! objects are leaked (the precise collector is stage 5 of the plan).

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

/// Two machine words, so the C ABI passes and returns it in registers.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Value {
    pub tag: u64,
    pub bits: u64,
}

/// The generic entry point of every function, compiled or built in.
pub type Code = unsafe extern "C" fn(*const Closure, u64, *const Value) -> Value;

/// A function value. Compiled code reads `code` and `captures` by offset.
#[repr(C)]
pub struct Closure {
    pub code: Code,
    pub arity: u64,
    pub captures: *const Value,
    /// Null for an anonymous function.
    pub name: *const String,
    /// The typed entry: takes and returns unboxed values. Null for a built-in.
    pub typed: *const (),
    /// Identifies the typed entry's machine type (`runtime::signature_id`), or
    /// 0 if no parameter or result is typed. A typed caller checks this before
    /// using `typed`, so it stays correct when the function is redefined.
    pub signature: u64,
}

/// `Closure::arity` of a built-in that takes any number of arguments.
pub const VARIADIC: u64 = u64::MAX;

use crate::types::{StructDef, StructObj};

pub fn leak<T>(x: T) -> *const T {
    Box::leak(Box::new(x))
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

    pub fn str(s: String) -> Value {
        Value { tag: STR, bits: leak(s) as u64 }
    }

    pub fn tuple(items: Vec<Value>) -> Value {
        Value { tag: TUPLE, bits: leak(items) as u64 }
    }

    pub fn function(code: Code, arity: u64, name: Option<&str>, captures: Vec<Value>) -> Value {
        let closure = Closure {
            code,
            arity,
            captures: captures.leak().as_ptr(),
            name: name.map_or(std::ptr::null(), |n| leak(n.to_string())),
            typed: std::ptr::null(),
            signature: 0,
        };
        Value { tag: FN, bits: leak(closure) as u64 }
    }

    pub fn structure(def: &'static StructDef, fields: Vec<Value>) -> Value {
        debug_assert_eq!(fields.len(), def.fields.len());
        Value { tag: STRUCT, bits: leak(StructObj { def, fields: fields.leak().as_ptr() }) as u64 }
    }

    // The accessors below trust the tag: heap objects are never freed, so a
    // pointer taken from a correctly tagged value is always valid.

    pub fn as_str(&self) -> &'static str {
        debug_assert_eq!(self.tag, STR);
        unsafe { &*(self.bits as *const String) }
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

    pub fn fields(&self) -> &'static [Value] {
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
            _ => "internal",
        }
    }

    /// The value as source text, as the REPL prints it.
    pub fn repr(&self) -> String {
        match self.tag {
            STR => format!("{:?}", self.as_str()),
            TUPLE => {
                let items: Vec<String> = self.as_tuple().iter().map(Value::repr).collect();
                // `(x,)` keeps a one-element tuple distinct from grouping.
                if items.len() == 1 { format!("({},)", items[0]) } else { format!("({})", items.join(", ")) }
            }
            // A struct is shown as the call that makes it.
            STRUCT => {
                let items: Vec<String> = self.fields().iter().map(Value::repr).collect();
                format!("{}({})", self.as_struct().def.name, items.join(", "))
            }
            _ => self.display(),
        }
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
            FN => {
                let name = self.as_closure().name;
                if name.is_null() { "<fn>".into() } else { format!("<fn {}>", unsafe { &*name }) }
            }
            TUPLE | STRUCT => self.repr(),
            _ => "<internal>".into(),
        }
    }
}
