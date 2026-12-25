//! The names every program starts with: the built-in functions, the
//! operators, `Error` and the constants.
//!
//! The image makes them when it starts, and so does a program compiled ahead
//! of time (`start`). Both get them here, in the same order, which is how a
//! compiled program finds the built-in that its code was compiled against:
//! by its place in `Prelude::entries` (see `frozen`).

use crate::ast::PRELUDE;
use crate::runtime::{self, Global, Operators};
use crate::types::{Case, Generic, GenericState, StructDef, Ty};
use crate::value::{leak, Value, VARIADIC};
use std::sync::Mutex;

/// One name of the prelude.
pub struct Entry {
    pub name: String,
    pub global: &'static Global,
    /// Set when the name is a function or an operator.
    pub generic: Option<&'static Generic>,
    /// Set when the name is a struct.
    pub strukt: Option<&'static StructDef>,
}

pub struct Prelude {
    pub entries: Vec<Entry>,
    /// The operators, which the runtime looks in for a program's definitions for its structs.
    pub operators: Operators,
}

/// A name of the prelude as it was made: what `frozen` finds a built-in by.
pub struct Made {
    pub global: &'static Global,
    pub generic: Option<&'static Generic>,
    pub strukt: Option<&'static StructDef>,
    /// The definitions the function had when it was made.
    pub cases: Vec<&'static Case>,
}

impl Prelude {
    pub fn made(&self) -> Vec<Made> {
        self.entries.iter().map(|e| Made { global: e.global, generic: e.generic, strukt: e.strukt, cases: e.generic.map_or(Vec::new(), |g| g.state().cases.clone()) }).collect()
    }
}

/// Make the names of the prelude. Each call makes new ones: an image has its own.
pub fn build() -> Prelude {
    let mut entries = Vec::new();
    let function = |name: &str, global, operator| -> &'static Generic {
        unsafe { &*leak(Generic { name: name.to_string(), global, operator, state: Mutex::new(GenericState { cases: Vec::new(), stamp: 0 }) }) }
    };
    for b in runtime::builtins() {
        let global = Global::new(b.name);
        global.set(b.value);
        let generic = function(b.name, global, false);
        let variadic = b.arity == VARIADIC;
        let cell = Global::new(b.name);
        cell.set(b.value);
        // A built-in's parameters are named in its heading: `fn image(width, height)`.
        let inside = b.heading.split_once('(').and_then(|(_, rest)| rest.rsplit_once(')')).map_or("", |(inside, _)| inside);
        let names: Vec<String> = inside.split(',').map(|p| p.split(':').next().unwrap_or("").trim().to_string()).filter(|p| !p.is_empty()).collect();
        let names = if !variadic && names.len() == b.arity as usize { names } else { Vec::new() };
        let named = !names.is_empty();
        let case: &'static Case = unsafe {
            &*leak(Case {
                owner: generic,
                params: vec![Ty::Any; if variadic { 0 } else { b.arity as usize }],
                variadic,
                ret: Ty::Any,
                heading: b.heading.to_string(),
                doc: Some(b.doc.to_string()),
                cell,
                signature: 0,
                predicted: (1, 0),
                source: 0,
                replaces: false,
                defaults: vec![None; names.len()],
                names,
                thunks: Default::default(),
                written: None,
            })
        };
        if named {
            runtime::named(b.value, case);
        }
        generic.state().cases.push(case);
        entries.push(Entry { name: b.name.to_string(), global, generic: Some(generic), strukt: None });
    }
    // An operator has no cases until a program defines one for a struct.
    let mut operators = Operators::new();
    for op in runtime::BINARY_OPS.iter().chain(&["!", "[]", "[]="]) {
        let global = Global::new(op);
        let generic = function(op, global, true);
        let stamp = runtime::fresh_stamp();
        generic.state().stamp = stamp;
        global.set(runtime::dispatcher(generic, Vec::new(), stamp));
        operators.insert(op.to_string(), generic);
        entries.push(Entry { name: op.to_string(), global, generic: Some(generic), strukt: None });
    }
    // `Error`, which `try` gives, is a struct of the prelude.
    let error = runtime::error_def();
    let global = Global::new("Error");
    let thunks = error.thunks.lock().unwrap_or_else(|e| e.into_inner()).clone();
    runtime::rhom_define_struct(error, global, thunks.as_ptr());
    entries.push(Entry { name: "Error".to_string(), global, generic: None, strukt: Some(error) });
    for (name, value, _) in runtime::CONSTANTS {
        let global = Global::new(name);
        global.set(Value::float(*value));
        entries.push(Entry { name: name.to_string(), global, generic: None, strukt: None });
    }
    debug_assert_eq!(PRELUDE, "");
    Prelude { entries, operators }
}

#[cfg(feature = "compiler")]
pub use crate::image::{expand_here, introspection};

// A built program has no image to ask. The names are still there, in the
// same places, so that the prelude is the one the program was compiled with.
#[cfg(not(feature = "compiler"))]
mod compiled {
    use crate::ast::Expr;
    use crate::runtime::fail;
    use crate::value::{Closure, Value};

    const HINT: &str = "a program built with `rhom build` has left the image behind; run it with `rhom` to ask the image";

    unsafe extern "C" fn no_image(c: *const Closure, _: u64, _: *const Value) -> Value {
        let name = if (*c).name.is_null() { "this" } else { (*(*c).name).as_str() };
        fail(format!("`{name}` asks the image, and a built program has none"), 0, Some(HINT))
    }

    pub fn introspection() -> Vec<crate::graphics::Entry> {
        vec![("doc", "fn doc(f)", "", 1, no_image), ("signature", "fn signature(f)", "", 1, no_image), ("apropos", "fn apropos(text)", "", 1, no_image)]
    }

    pub fn expand_here(_: &Expr) -> Result<Expr, Value> {
        Err(fail("`expand` asks the image, and a built program has none".into(), 0, Some(HINT)))
    }
}

#[cfg(not(feature = "compiler"))]
pub use compiled::{expand_here, introspection};
