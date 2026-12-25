//! What a program built ahead of time knows about itself when it starts.
//!
//! Code compiled in an image refers to things the image keeps for good: the
//! cell of a global, a struct's definition, a function's cases, a text. A
//! built program has no image, so the build writes down each such object
//! (`freeze`, in the image that builds), and the program makes them again
//! when it starts (`thaw`), before any of its code runs. Its code finds them
//! through a table, by number (`aot`).
//!
//! What is written is what the compiler decided: names, types, fields, the
//! parameters of each definition. What running the program decides -- the
//! value of a global, the definitions a function has so far -- is not: the
//! program's forms run again, in the order they ran in the image, and do
//! that again.
//!
//! The built-in names are not written either. Both sides make them with
//! `prelude::build`, and one is named by its place there.

// The half that reads is the built program's: the image that builds only writes.
#![cfg_attr(feature = "compiler", allow(dead_code))]

use crate::ffi::{CSig, CType, Def};
use crate::prelude::Made;
use crate::runtime::{FrameInfo, Global, LocalInfo};
use crate::types::{array_of, fn_of, map_of, or_none, Case, Generic, GenericState, StructDef, Ty};
use std::sync::Mutex;

// Bytes

pub struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Reader<'a> {
        Reader { bytes, at: 0 }
    }

    fn take(&mut self, n: usize) -> &'a [u8] {
        let part = &self.bytes[self.at..self.at + n];
        self.at += n;
        part
    }
}

/// Something that is written as bytes and read back.
pub trait Wire: Sized {
    fn put(&self, out: &mut Vec<u8>);
    fn get(r: &mut Reader) -> Self;
}

impl Wire for u8 {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(*self);
    }
    fn get(r: &mut Reader) -> u8 {
        r.take(1)[0]
    }
}

impl Wire for bool {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(*self as u8);
    }
    fn get(r: &mut Reader) -> bool {
        r.take(1)[0] != 0
    }
}

impl Wire for u32 {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
    fn get(r: &mut Reader) -> u32 {
        u32::from_le_bytes(r.take(4).try_into().unwrap())
    }
}

impl Wire for u64 {
    fn put(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
    fn get(r: &mut Reader) -> u64 {
        u64::from_le_bytes(r.take(8).try_into().unwrap())
    }
}

impl Wire for String {
    fn put(&self, out: &mut Vec<u8>) {
        (self.len() as u32).put(out);
        out.extend_from_slice(self.as_bytes());
    }
    fn get(r: &mut Reader) -> String {
        let n = u32::get(r) as usize;
        String::from_utf8_lossy(r.take(n)).into_owned()
    }
}

impl<T: Wire> Wire for Option<T> {
    fn put(&self, out: &mut Vec<u8>) {
        self.is_some().put(out);
        if let Some(x) = self {
            x.put(out);
        }
    }
    fn get(r: &mut Reader) -> Option<T> {
        bool::get(r).then(|| T::get(r))
    }
}

impl<T: Wire> Wire for Vec<T> {
    fn put(&self, out: &mut Vec<u8>) {
        (self.len() as u32).put(out);
        self.iter().for_each(|x| x.put(out));
    }
    fn get(r: &mut Reader) -> Vec<T> {
        (0..u32::get(r)).map(|_| T::get(r)).collect()
    }
}

impl<T: Wire> Wire for Box<T> {
    fn put(&self, out: &mut Vec<u8>) {
        (**self).put(out);
    }
    fn get(r: &mut Reader) -> Box<T> {
        Box::new(T::get(r))
    }
}

impl<A: Wire, B: Wire> Wire for (A, B) {
    fn put(&self, out: &mut Vec<u8>) {
        self.0.put(out);
        self.1.put(out);
    }
    fn get(r: &mut Reader) -> (A, B) {
        let a = A::get(r);
        (a, B::get(r))
    }
}

impl<A: Wire, B: Wire, C: Wire> Wire for (A, B, C) {
    fn put(&self, out: &mut Vec<u8>) {
        self.0.put(out);
        self.1.put(out);
        self.2.put(out);
    }
    fn get(r: &mut Reader) -> (A, B, C) {
        let a = A::get(r);
        let b = B::get(r);
        (a, b, C::get(r))
    }
}

/// An enum on the wire: a byte that says which variant, then its parts in order.
macro_rules! wire_enum {
    ($ty:ident { $($tag:literal => $variant:ident $(($($part:ident),*))? $({ $($field:ident),* })?,)* }) => {
        impl Wire for $ty {
            fn put(&self, out: &mut Vec<u8>) {
                match self {
                    $($ty::$variant $(($($part),*))? $({ $($field),* })? => {
                        out.push($tag);
                        $($($part.put(out);)*)?
                        $($($field.put(out);)*)?
                    })*
                }
            }
            fn get(r: &mut Reader) -> $ty {
                match u8::get(r) {
                    $($tag => $ty::$variant $(($({ let $part = Wire::get(r); $part }),*))? $({ $($field: Wire::get(r)),* })?,)*
                    other => panic!("a built program whose description is damaged: {} {other}", stringify!($ty)),
                }
            }
        }
    };
}

macro_rules! wire_struct {
    ($ty:ident { $($field:ident),* }) => {
        impl Wire for $ty {
            fn put(&self, out: &mut Vec<u8>) {
                $(self.$field.put(out);)*
            }
            fn get(r: &mut Reader) -> $ty {
                $ty { $($field: Wire::get(r)),* }
            }
        }
    };
}

// What is written

/// A type. A struct is named by its number in `Snapshot::structs`.
#[derive(Debug, PartialEq)]
pub enum TyD {
    Any,
    Int,
    Float,
    Bool,
    Char,
    Str,
    Struct(u32),
    Maybe(u32),
    Vec(u8),
    Quat,
    Mat(u8),
    Array(Box<TyD>),
    Image,
    Map(Box<TyD>, Box<TyD>),
    Or(Box<TyD>),
    Fn(Vec<TyD>, Option<Box<TyD>>),
}

wire_enum!(TyD {
    0 => Any,
    1 => Int,
    2 => Float,
    3 => Bool,
    4 => Char,
    5 => Str,
    6 => Struct(def),
    7 => Maybe(def),
    8 => Vec(n),
    9 => Quat,
    10 => Mat(n),
    11 => Array(elem),
    12 => Image,
    13 => Map(key, value),
    14 => Or(ty),
    15 => Fn(params, ret),
});

/// The C type of a struct's field.
#[derive(Debug, Clone, PartialEq)]
pub enum CTypeD {
    Void,
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    F32,
    F64,
    Bool,
    CStr,
    Ptr(Option<u32>),
    Callback(Vec<CTypeD>, Box<CTypeD>),
    Floats(u8),
    Struct(u32),
}

wire_enum!(CTypeD {
    0 => Void,
    1 => I8,
    2 => I16,
    3 => I32,
    4 => I64,
    5 => U8,
    6 => U16,
    7 => U32,
    8 => U64,
    9 => F32,
    10 => F64,
    11 => Bool,
    12 => CStr,
    13 => Ptr(def),
    14 => Callback(params, ret),
    15 => Floats(n),
    16 => Struct(def),
});

/// A global's cell.
#[derive(Debug, PartialEq)]
pub enum GlobalD {
    /// The cell of a name of the prelude, by the name's place there.
    Prelude(u32),
    /// The cell of a definition of a built-in function: the name's place, and which definition.
    PreludeCase(u32, u32),
    New { name: String, ty: Option<TyD> },
}

wire_enum!(GlobalD {
    0 => Prelude(entry),
    1 => PreludeCase(entry, case),
    2 => New { name, ty },
});

#[derive(Debug, PartialEq)]
pub struct StructD {
    pub name: String,
    pub module: String,
    pub enumeration: bool,
    /// None for a struct that was named and never declared.
    pub fields: Option<Vec<(String, TyD)>>,
    pub c: Option<Vec<Option<CTypeD>>>,
    pub defaults: Vec<Option<String>>,
    pub doc: Option<String>,
    pub field_docs: Vec<Option<String>>,
    pub current: bool,
    pub variants: Option<Vec<u32>>,
    pub owner: Option<u32>,
    pub newer: Option<u32>,
    pub older: Option<u32>,
}

wire_struct!(StructD { name, module, enumeration, fields, c, defaults, doc, field_docs, current, variants, owner, newer, older });

#[derive(Debug, PartialEq)]
pub enum StructRefD {
    /// A struct of the prelude (`Error`), by its name's place there.
    Prelude(u32),
    New(Box<StructD>),
}

wire_enum!(StructRefD {
    0 => Prelude(entry),
    1 => New(def),
});

#[derive(Debug, PartialEq)]
pub enum GenericD {
    Prelude(u32),
    New { name: String, global: u32, operator: bool },
}

wire_enum!(GenericD {
    0 => Prelude(entry),
    1 => New { name, global, operator },
});

#[derive(Debug, PartialEq)]
pub struct CaseD {
    pub owner: u32,
    pub params: Vec<TyD>,
    pub variadic: bool,
    pub ret: TyD,
    pub heading: String,
    pub doc: Option<String>,
    pub cell: u32,
    pub signature: u64,
    pub predicted: (u64, u64),
    pub source: u32,
    pub replaces: bool,
    pub names: Vec<String>,
    pub defaults: Vec<Option<String>>,
}

wire_struct!(CaseD { owner, params, variadic, ret, heading, doc, cell, signature, predicted, source, replaces, names, defaults });

#[derive(Debug, PartialEq)]
pub enum CaseRefD {
    /// A definition of a built-in function: the name's place in the prelude, and which definition.
    Prelude(u32, u32),
    New(Box<CaseD>),
}

wire_enum!(CaseRefD {
    0 => Prelude(entry, case),
    1 => New(case),
});

/// An entry of the table that compiled code reads.
#[derive(Debug, PartialEq)]
pub enum ObjectD {
    Global(u32),
    Struct(u32),
    Case(u32),
    Frame { name: String, module: String, locals: Vec<(String, TyD, bool)>, again: Option<u32>, kept: bool },
    /// A type on its own.
    Ty(TyD),
    /// The type of an array's elements, as `array_of` keeps it: one address for each type.
    Elem(TyD),
    MapTy(TyD, TyD),
    Names(Vec<Option<String>>),
    Str(String),
    /// Filled in while the program starts (`Snapshot::runs`).
    Held,
    /// A C function, found when the program starts: its name, and its
    /// library among `Snapshot::libs`, or none to look in the whole process.
    CFn { name: String, lib: Option<u32> },
    /// The signature of a function that C calls.
    Sig(Vec<CTypeD>, CTypeD),
    /// Which parameter of a C function a value is given for.
    Place { function: String, param: String, cstr: bool, def: Option<u32>, by_value: bool },
}

wire_enum!(ObjectD {
    0 => Global(global),
    1 => Struct(def),
    2 => Case(case),
    3 => Frame { name, module, locals, again, kept },
    4 => Ty(ty),
    5 => Elem(ty),
    6 => MapTy(key, value),
    7 => Names(names),
    8 => Str(text),
    9 => Held,
    10 => CFn { name, lib },
    11 => Sig(params, ret),
    12 => Place { function, param, cstr, def, by_value },
});

#[derive(Debug, PartialEq, Default)]
pub struct Snapshot {
    pub globals: Vec<GlobalD>,
    pub structs: Vec<StructRefD>,
    pub generics: Vec<GenericD>,
    pub cases: Vec<CaseRefD>,
    pub objects: Vec<ObjectD>,
    /// For each piece of code the program runs when it starts, in order:
    /// the table entries to fill in first, each (entry, global), with the
    /// function value the global then holds.
    pub runs: Vec<Vec<(u32, u32)>>,
    /// Every source text, with its name, for the place of an error.
    pub sources: Vec<(String, String)>,
    /// The global that holds the program's `main`, if it has one.
    pub main: Option<u32>,
    /// The stamps of the image that built the program are all below this.
    pub stamps: u64,
    /// The text of each `quote`, by the number its code knows it by; none
    /// for one that the program cannot make again.
    pub quotes: Vec<Option<String>>,
    /// The libraries the program opens, in order: each as the program names
    /// it, and the file it was found in when the program was built.
    pub libs: Vec<(String, String)>,
    /// Each signature of a function the program may give to C. The build
    /// wrote trampolines for each, in this order (`link`).
    pub callbacks: Vec<(Vec<CTypeD>, CTypeD)>,
}

wire_struct!(Snapshot { globals, structs, generics, cases, objects, runs, sources, main, stamps, quotes, libs, callbacks });

/// What the bytes of a snapshot start with: it is read only by the runtime it was written for.
const MAGIC: &[u8; 8] = b"rhom\0w02";

impl Snapshot {
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        self.put(&mut out);
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Snapshot, String> {
        if bytes.len() < MAGIC.len() || &bytes[..MAGIC.len()] != MAGIC {
            return Err("this program was built by another version of rhom than its runtime".to_string());
        }
        let bytes = bytes.to_vec();
        std::panic::catch_unwind(move || Snapshot::get(&mut Reader::new(&bytes[MAGIC.len()..]))).map_err(|_| "the description of this program is damaged".to_string())
    }
}

// Making the objects again

/// The objects of a snapshot, made in this process.
pub struct Thawed {
    /// The address of each object of the table, by number; 0 for one that is filled in later.
    pub table: Vec<u64>,
    /// Each global, by its number in the snapshot.
    pub globals: Vec<&'static Global>,
    /// The names of the globals the program defines, for the hint when a name is unbound.
    pub names: Vec<String>,
    /// The table entries that wait for the address of a C function: each
    /// with the function's name and its library, as `ObjectD::CFn` has them.
    pub foreign: Vec<(u32, String, Option<u32>)>,
    /// The signatures of `Snapshot::callbacks`.
    pub callbacks: Vec<&'static CSig>,
}

fn leak<T>(x: T) -> &'static T {
    Box::leak(Box::new(x))
}

/// Make the objects of a snapshot. `prelude` is this process's own.
pub fn thaw(snapshot: &Snapshot, prelude: &[Made]) -> Thawed {
    // Structs first, without their fields: a field's type may name any of them.
    let structs: Vec<&'static StructDef> = snapshot
        .structs
        .iter()
        .map(|s| match s {
            StructRefD::Prelude(entry) => prelude[*entry as usize].strukt.expect("a struct of the prelude"),
            StructRefD::New(d) if d.enumeration => StructDef::new_enum(&d.name, &d.module),
            StructRefD::New(d) => StructDef::new(&d.name, &d.module),
        })
        .collect();
    fn ty(d: &TyD, structs: &[&'static StructDef]) -> Ty {
        match d {
            TyD::Any => Ty::Any,
            TyD::Int => Ty::Int,
            TyD::Float => Ty::Float,
            TyD::Bool => Ty::Bool,
            TyD::Char => Ty::Char,
            TyD::Str => Ty::Str,
            TyD::Struct(def) => Ty::Struct(structs[*def as usize]),
            TyD::Maybe(def) => Ty::Maybe(structs[*def as usize]),
            TyD::Vec(n) => Ty::Vec(*n),
            TyD::Quat => Ty::Quat,
            TyD::Mat(n) => Ty::Mat(*n),
            TyD::Array(elem) => array_of(ty(elem, structs)),
            TyD::Image => Ty::Image,
            TyD::Map(key, value) => map_of(ty(key, structs), ty(value, structs)),
            TyD::Or(inner) => or_none(ty(inner, structs)),
            TyD::Fn(params, ret) => fn_of(params.iter().map(|p| ty(p, structs)).collect(), ret.as_ref().map(|r| ty(r, structs))),
        }
    }
    fn ctype(d: &CTypeD, structs: &[&'static StructDef]) -> CType {
        match d {
            CTypeD::Void => CType::Void,
            CTypeD::I8 => CType::I8,
            CTypeD::I16 => CType::I16,
            CTypeD::I32 => CType::I32,
            CTypeD::I64 => CType::I64,
            CTypeD::U8 => CType::U8,
            CTypeD::U16 => CType::U16,
            CTypeD::U32 => CType::U32,
            CTypeD::U64 => CType::U64,
            CTypeD::F32 => CType::F32,
            CTypeD::F64 => CType::F64,
            CTypeD::Bool => CType::Bool,
            CTypeD::CStr => CType::CStr,
            CTypeD::Ptr(def) => CType::Ptr(def.map(|d| Def(structs[d as usize]))),
            CTypeD::Callback(params, ret) => CType::Callback(Box::new(CSig { params: params.iter().map(|p| ctype(p, structs)).collect(), ret: ctype(ret, structs) })),
            CTypeD::Floats(n) => CType::Floats(*n),
            CTypeD::Struct(def) => CType::Struct(Def(structs[*def as usize])),
        }
    }
    let mut names = Vec::new();
    let globals: Vec<&'static Global> = snapshot
        .globals
        .iter()
        .map(|g| match g {
            GlobalD::Prelude(entry) => prelude[*entry as usize].global,
            GlobalD::PreludeCase(entry, case) => prelude[*entry as usize].cases[*case as usize].cell,
            GlobalD::New { name, ty: declared } => {
                let global = Global::new(name);
                global.declare(declared.as_ref().map(|d| ty(d, &structs)));
                names.push(name.clone());
                global
            }
        })
        .collect();
    for (def, d) in structs.iter().zip(&snapshot.structs) {
        let StructRefD::New(d) = d else { continue };
        if let Some(fields) = &d.fields {
            def.fields.set(fields.iter().map(|(name, t)| (name.clone(), ty(t, &structs))).collect());
        }
        if let Some(c) = &d.c {
            def.c.set(c.iter().map(|c| c.as_ref().map(|c| ctype(c, &structs))).collect());
        }
        *def.defaults.lock().unwrap_or_else(|e| e.into_inner()) = d.defaults.clone();
        *def.docs.lock().unwrap_or_else(|e| e.into_inner()) = (d.doc.clone(), d.field_docs.clone());
        def.current.store(d.current, std::sync::atomic::Ordering::Release);
        if let Some(variants) = &d.variants {
            def.variants.set(variants.iter().map(|v| structs[*v as usize]).collect());
        }
        let _ = d.owner.map(|o| def.owner.set(structs[o as usize]));
        let _ = d.newer.map(|o| def.newer.set(structs[o as usize]));
        let _ = d.older.map(|o| def.older.set(structs[o as usize]));
    }
    let generics: Vec<&'static Generic> = snapshot
        .generics
        .iter()
        .map(|g| match g {
            GenericD::Prelude(entry) => prelude[*entry as usize].generic.expect("a function of the prelude"),
            GenericD::New { name, global, operator } => {
                leak(Generic { name: name.clone(), global: globals[*global as usize], operator: *operator, state: Mutex::new(GenericState { cases: Vec::new(), stamp: 0 }) })
            }
        })
        .collect();
    let cases: Vec<&'static Case> = snapshot
        .cases
        .iter()
        .map(|c| match c {
            CaseRefD::Prelude(entry, case) => prelude[*entry as usize].cases[*case as usize],
            CaseRefD::New(d) => leak(Case {
                owner: generics[d.owner as usize],
                params: d.params.iter().map(|p| ty(p, &structs)).collect(),
                variadic: d.variadic,
                ret: ty(&d.ret, &structs),
                heading: d.heading.clone(),
                doc: d.doc.clone(),
                cell: globals[d.cell as usize],
                signature: d.signature,
                predicted: (d.predicted.0 as usize, d.predicted.1),
                source: d.source,
                replaces: d.replaces,
                names: d.names.clone(),
                defaults: d.defaults.clone(),
                thunks: Default::default(),
                // A built program compiles nothing, so it keeps no definition as written.
                written: None,
            }),
        })
        .collect();
    let mut foreign = Vec::new();
    let table = snapshot
        .objects
        .iter()
        .enumerate()
        .map(|(number, o)| match o {
            ObjectD::Global(global) => globals[*global as usize] as *const Global as usize,
            ObjectD::Struct(def) => structs[*def as usize] as *const StructDef as usize,
            ObjectD::Case(case) => cases[*case as usize] as *const Case as usize,
            ObjectD::Frame { name, module, locals, again, kept } => {
                let locals = locals.iter().map(|(name, t, boxed)| LocalInfo { name: name.clone(), ty: ty(t, &structs), boxed: *boxed }).collect();
                leak(FrameInfo { name: name.clone(), module: module.clone(), locals: Mutex::new(locals), again: again.map(|g| globals[g as usize]), kept: *kept }) as *const FrameInfo as usize
            }
            ObjectD::Ty(t) => leak(ty(t, &structs)) as *const Ty as usize,
            ObjectD::Elem(t) => match array_of(ty(t, &structs)) {
                Ty::Array(elem) => elem as *const Ty as usize,
                _ => unreachable!(),
            },
            ObjectD::MapTy(key, value) => match map_of(ty(key, &structs), ty(value, &structs)) {
                Ty::Map(types) => types as *const (Ty, Ty) as usize,
                _ => unreachable!(),
            },
            ObjectD::Names(names) => leak(names.clone()) as *const Vec<Option<String>> as usize,
            ObjectD::Str(text) => leak(text.clone()) as *const String as usize,
            ObjectD::Held => 0,
            ObjectD::CFn { name, lib } => {
                foreign.push((number as u32, name.clone(), *lib));
                0
            }
            ObjectD::Sig(params, ret) => leak(CSig { params: params.iter().map(|p| ctype(p, &structs)).collect(), ret: ctype(ret, &structs) }) as *const CSig as usize,
            ObjectD::Place { function, param, cstr, def, by_value } => {
                leak(crate::ffi::Place { function: function.clone(), param: param.clone(), cstr: *cstr, def: def.map(|d| Def(structs[d as usize])), by_value: *by_value }) as *const crate::ffi::Place as usize
            }
        } as u64)
        .collect();
    let callbacks = snapshot.callbacks.iter().map(|(params, ret)| leak(CSig { params: params.iter().map(|p| ctype(p, &structs)).collect(), ret: ctype(ret, &structs) })).collect();
    crate::runtime::stamps_from(snapshot.stamps);
    #[cfg(not(feature = "compiler"))]
    crate::syntax::restore_templates(&snapshot.quotes);
    Thawed { table, globals, names, foreign, callbacks }
}

// Writing them down

host! {
    use crate::aot::Object;
    use std::collections::HashMap;

    /// Gives each object a number as it is first met, and writes it down.
    struct Freezer<'a> {
        prelude: &'a [Made],
        snapshot: Snapshot,
        globals: HashMap<usize, u32>,
        structs: HashMap<usize, u32>,
        generics: HashMap<usize, u32>,
        cases: HashMap<usize, u32>,
        /// The signatures of `Snapshot::callbacks`, as the compiler has them.
        callbacks: Vec<CSig>,
    }

    impl Freezer<'_> {
        fn global(&mut self, global: &'static Global) -> u32 {
            let key = global as *const Global as usize;
            if let Some(found) = self.globals.get(&key) {
                return *found;
            }
            let entry = self.prelude.iter().position(|m| std::ptr::eq(m.global, global));
            let cell = self.prelude.iter().enumerate().find_map(|(i, m)| Some((i, m.cases.iter().position(|c| std::ptr::eq(c.cell, global))?)));
            let d = match (entry, cell) {
                (Some(entry), _) => GlobalD::Prelude(entry as u32),
                (None, Some((entry, case))) => GlobalD::PreludeCase(entry as u32, case as u32),
                (None, None) => GlobalD::New { name: global.name.clone(), ty: global.declared().map(|t| self.ty(t)) },
            };
            let index = self.snapshot.globals.len() as u32;
            self.snapshot.globals.push(d);
            self.globals.insert(key, index);
            index
        }

        fn strukt(&mut self, def: &'static StructDef) -> u32 {
            let key = def as *const StructDef as usize;
            if let Some(found) = self.structs.get(&key) {
                return *found;
            }
            // Its number is known before its fields are read: a field may be of its own type.
            let index = self.snapshot.structs.len() as u32;
            self.structs.insert(key, index);
            let entry = self.prelude.iter().position(|m| m.strukt.is_some_and(|s| std::ptr::eq(s, def)));
            self.snapshot.structs.push(StructRefD::Prelude(entry.unwrap_or(0) as u32));
            if entry.is_some() {
                return index;
            }
            let (doc, field_docs) = def.docs.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let d = StructD {
                name: def.name.clone(),
                module: def.module.clone(),
                enumeration: def.enumeration,
                fields: def.fields.is_set().then(|| def.fields.iter().map(|(name, t)| (name.clone(), self.ty(*t))).collect()),
                c: def.c.is_set().then(|| def.c.iter().map(|c| c.as_ref().map(|c| self.ctype(c))).collect()),
                defaults: def.defaults.lock().unwrap_or_else(|e| e.into_inner()).clone(),
                doc,
                field_docs,
                current: def.current.load(std::sync::atomic::Ordering::Acquire),
                variants: def.variants.is_set().then(|| def.variants.iter().map(|v| self.strukt(v)).collect()),
                owner: def.owner.get().map(|o| self.strukt(o)),
                newer: def.newer.get().map(|o| self.strukt(o)),
                older: def.older.get().map(|o| self.strukt(o)),
            };
            self.snapshot.structs[index as usize] = StructRefD::New(Box::new(d));
            index
        }

        fn generic(&mut self, generic: &'static Generic) -> u32 {
            let key = generic as *const Generic as usize;
            if let Some(found) = self.generics.get(&key) {
                return *found;
            }
            let d = match self.prelude.iter().position(|m| m.generic.is_some_and(|g| std::ptr::eq(g, generic))) {
                Some(entry) => GenericD::Prelude(entry as u32),
                None => GenericD::New { name: generic.name.clone(), global: self.global(generic.global), operator: generic.operator },
            };
            let index = self.snapshot.generics.len() as u32;
            self.snapshot.generics.push(d);
            self.generics.insert(key, index);
            index
        }

        fn case(&mut self, case: &'static Case) -> u32 {
            let key = case as *const Case as usize;
            if let Some(found) = self.cases.get(&key) {
                return *found;
            }
            let built_in = self.prelude.iter().enumerate().find_map(|(i, m)| Some((i, m.cases.iter().position(|c| std::ptr::eq(*c, case))?)));
            let d = match built_in {
                Some((entry, case)) => CaseRefD::Prelude(entry as u32, case as u32),
                None => CaseRefD::New(Box::new(CaseD {
                    owner: self.generic(case.owner),
                    params: case.params.iter().map(|p| self.ty(*p)).collect(),
                    variadic: case.variadic,
                    ret: self.ty(case.ret),
                    heading: case.heading.clone(),
                    doc: case.doc.clone(),
                    cell: self.global(case.cell),
                    signature: case.signature,
                    predicted: (case.predicted.0 as u64, case.predicted.1),
                    source: case.source,
                    replaces: case.replaces,
                    names: case.names.clone(),
                    defaults: case.defaults.clone(),
                })),
            };
            let index = self.snapshot.cases.len() as u32;
            self.snapshot.cases.push(d);
            self.cases.insert(key, index);
            index
        }

        fn ty(&mut self, ty: Ty) -> TyD {
            match ty {
                Ty::Any => TyD::Any,
                Ty::Int => TyD::Int,
                Ty::Float => TyD::Float,
                Ty::Bool => TyD::Bool,
                Ty::Char => TyD::Char,
                Ty::Str => TyD::Str,
                Ty::Struct(def) => TyD::Struct(self.strukt(def)),
                Ty::Maybe(def) => TyD::Maybe(self.strukt(def)),
                Ty::Vec(n) => TyD::Vec(n),
                Ty::Quat => TyD::Quat,
                Ty::Mat(n) => TyD::Mat(n),
                Ty::Array(elem) => TyD::Array(Box::new(self.ty(*elem))),
                Ty::Image => TyD::Image,
                Ty::Map((key, value)) => TyD::Map(Box::new(self.ty(*key)), Box::new(self.ty(*value))),
                Ty::Or(inner) => TyD::Or(Box::new(self.ty(*inner))),
                Ty::Fn(sig) => TyD::Fn(sig.params.iter().map(|p| self.ty(*p)).collect(), sig.ret.map(|r| Box::new(self.ty(r)))),
            }
        }

        /// A signature that C may call a function of the program through:
        /// the build writes trampolines for each one, once.
        fn callback(&mut self, sig: &CSig) -> (Vec<CTypeD>, CTypeD) {
            let d = (sig.params.iter().map(|p| self.ctype(p)).collect::<Vec<_>>(), self.ctype(&sig.ret));
            if !self.snapshot.callbacks.contains(&d) {
                self.snapshot.callbacks.push((d.0.clone(), d.1.clone()));
                self.callbacks.push(sig.clone());
            }
            d
        }

        fn ctype(&mut self, c: &CType) -> CTypeD {
            match c {
                CType::Void => CTypeD::Void,
                CType::I8 => CTypeD::I8,
                CType::I16 => CTypeD::I16,
                CType::I32 => CTypeD::I32,
                CType::I64 => CTypeD::I64,
                CType::U8 => CTypeD::U8,
                CType::U16 => CTypeD::U16,
                CType::U32 => CTypeD::U32,
                CType::U64 => CTypeD::U64,
                CType::F32 => CTypeD::F32,
                CType::F64 => CTypeD::F64,
                CType::Bool => CTypeD::Bool,
                CType::CStr => CTypeD::CStr,
                CType::Ptr(def) => CTypeD::Ptr(def.map(|d| self.strukt(d.0))),
                CType::Callback(sig) => {
                    let (params, ret) = self.callback(sig);
                    CTypeD::Callback(params, Box::new(ret))
                }
                CType::Floats(n) => CTypeD::Floats(*n),
                CType::Struct(def) => CTypeD::Struct(self.strukt(def.0)),
            }
        }

        fn object(&mut self, object: Object) -> ObjectD {
            match object {
                Object::Global(global) => ObjectD::Global(self.global(global)),
                Object::Struct(def) => ObjectD::Struct(self.strukt(def)),
                Object::Case(case) => ObjectD::Case(self.case(case)),
                Object::Frame(info) => ObjectD::Frame {
                    name: info.name.clone(),
                    module: info.module.clone(),
                    locals: info.locals.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|l| (l.name.clone(), self.ty(l.ty), l.boxed)).collect(),
                    again: info.again.map(|g| self.global(g)),
                    kept: info.kept,
                },
                // The element type of an array is the one that `array_of` keeps.
                Object::Ty(ty) => match array_of(*ty) {
                    Ty::Array(kept) if std::ptr::eq(kept, ty) => ObjectD::Elem(self.ty(*ty)),
                    _ => ObjectD::Ty(self.ty(*ty)),
                },
                Object::MapTy(types) => ObjectD::MapTy(self.ty(types.0), self.ty(types.1)),
                Object::Names(names) => ObjectD::Names(names.clone()),
                Object::Str(text) => ObjectD::Str(text.clone()),
                Object::Held(_) => ObjectD::Held,
                Object::CFn(function) => ObjectD::CFn { name: function.name.clone(), lib: function.lib },
                Object::Sig(sig) => {
                    let (params, ret) = self.callback(sig);
                    ObjectD::Sig(params, ret)
                }
                Object::Place(place) => ObjectD::Place {
                    function: place.function.clone(),
                    param: place.param.clone(),
                    cstr: place.cstr,
                    def: place.def.map(|d| self.strukt(d.0)),
                    by_value: place.by_value,
                },
            }
        }
    }

    /// Write down the objects that compiled code refers to, by number, and
    /// what they refer to in turn. `prelude` is the image's own, `runs` the
    /// entries to fill in before each piece of code, and `main` the global
    /// of the program's `main`.
    pub fn freeze(
        objects: &[Object],
        prelude: &[Made],
        runs: Vec<Vec<(u32, u32)>>,
        sources: Vec<(String, String)>,
        main: Option<&'static Global>,
        libs: Vec<crate::aot::Lib>,
    ) -> (Snapshot, Vec<CSig>) {
        let mut freezer = Freezer { prelude, snapshot: Snapshot::default(), globals: HashMap::new(), structs: HashMap::new(), generics: HashMap::new(), cases: HashMap::new(), callbacks: Vec::new() };
        for object in objects {
            let d = freezer.object(*object);
            freezer.snapshot.objects.push(d);
        }
        // An entry to fill in names its global by the global's number in the
        // table; the program wants the global itself.
        let global_of = |freezer: &Freezer, entry: u32| match freezer.snapshot.objects[entry as usize] {
            ObjectD::Global(global) => global,
            _ => unreachable!("an entry that holds a function is filled in from a global"),
        };
        let runs = runs.into_iter().map(|holds| holds.into_iter().map(|(entry, global)| (entry, global_of(&freezer, global))).collect()).collect();
        let main = main.map(|g| freezer.global(g));
        let libs = libs.into_iter().map(|lib| (lib.name, lib.found)).collect();
        (Snapshot { runs, sources, main, libs, stamps: crate::runtime::fresh_stamp(), quotes: crate::syntax::templates_written(), ..freezer.snapshot }, freezer.callbacks)
    }
}
