//! What an image keeps while it compiles a program to be built ahead of time
//! (`rhom build`).
//!
//! Such an image runs the program's forms as any image does, to learn what
//! they define. Its compiler works a little differently (`Codegen` is given
//! the `Capture`):
//!
//! - code names a runtime function by its name, not its address (`rtabi`);
//! - where code would hold the address of something the image keeps for
//!   good -- a global's cell, a struct definition, a text -- it reads the
//!   address from a table instead, by the object's number.
//!
//! So the same code can be linked into another program, whose start fills
//! the table with objects of its own (`frozen`). The capture keeps each
//! form's code, the objects by number, and the order the forms ran in, which
//! is the order the built program runs them in.

use crate::ffi::{CSig, Place};
use crate::runtime::{FrameInfo, Global};
use crate::types::{Case, StructDef, Ty};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// Something that compiled code refers to by address.
#[derive(Clone, Copy)]
pub enum Object {
    Global(&'static Global),
    Struct(&'static StructDef),
    Case(&'static Case),
    Frame(&'static FrameInfo),
    Ty(&'static Ty),
    MapTy(&'static (Ty, Ty)),
    Names(&'static Vec<Option<String>>),
    Str(&'static String),
    /// The function value that a name held when the code was compiled,
    /// which a copy of the function's code is checked against.
    Held(&'static Global),
    /// A C function: the built program finds its address when it starts.
    CFn(&'static CFn),
    /// The signature of a function that C calls.
    Sig(&'static CSig),
    /// Which parameter of a C function a value is given for.
    Place(&'static Place),
}

/// A C function that the program calls.
pub struct CFn {
    pub name: String,
    /// The library it was found in, by its number among those the program
    /// opened; none for one found in the process.
    pub lib: Option<u32>,
}

/// A library the program opened with `lib`.
#[derive(Clone)]
pub struct Lib {
    /// As the program names it: "SDL3", or a path.
    pub name: String,
    /// The file it was opened from when the program was built.
    pub found: String,
}

impl Object {
    fn key(&self) -> (u8, usize) {
        match *self {
            Object::Global(x) => (0, x as *const Global as usize),
            Object::Struct(x) => (1, x as *const StructDef as usize),
            Object::Case(x) => (2, x as *const Case as usize),
            Object::Frame(x) => (3, x as *const FrameInfo as usize),
            Object::Ty(x) => (4, x as *const Ty as usize),
            Object::MapTy(x) => (5, x as *const (Ty, Ty) as usize),
            Object::Names(x) => (6, x as *const Vec<Option<String>> as usize),
            Object::Str(x) => (7, x as *const String as usize),
            Object::Held(x) => (8, x as *const Global as usize),
            Object::CFn(x) => (9, x as *const CFn as usize),
            Object::Sig(x) => (10, x as *const CSig as usize),
            Object::Place(x) => (11, x as *const Place as usize),
        }
    }
}

/// A type whose values compiled code may refer to by address.
pub trait Kept {
    fn object(&'static self) -> Object;
}

macro_rules! kept {
    ($($ty:ty => $kind:ident,)*) => {
        $(impl Kept for $ty {
            fn object(&'static self) -> Object {
                Object::$kind(self)
            }
        })*
    };
}

kept! {
    Global => Global,
    StructDef => Struct,
    Case => Case,
    FrameInfo => Frame,
    Ty => Ty,
    (Ty, Ty) => MapTy,
    Vec<Option<String>> => Names,
}

impl Kept for Place {
    fn object(&'static self) -> Object {
        Object::Place(self)
    }
}

impl Kept for CSig {
    fn object(&'static self) -> Object {
        Object::Sig(self)
    }
}

/// One piece of compiled code: the forms that were compiled together.
pub struct Run {
    /// The symbol of the form's entry.
    pub symbol: String,
    /// Before it runs, each of these table entries (first) is given the
    /// function value that a global holds (second, the global's number).
    pub holds: Vec<(u32, u32)>,
}

#[derive(Default)]
struct Inner {
    objects: Vec<Object>,
    found: HashMap<(u8, usize), u32>,
    texts: HashMap<String, u32>,
    /// LLVM bitcode, one module for each group of forms.
    modules: Vec<Vec<u8>>,
    runs: Vec<Run>,
    /// The `Held` entries of the group being compiled, by global.
    held: HashMap<usize, u32>,
    holds: Vec<(u32, u32)>,
    /// The libraries opened, in order, each with its handle in this process.
    libs: Vec<(usize, Lib)>,
    /// What is known of the C function at each address: its name and its library's handle.
    c_functions: HashMap<u64, (String, Option<usize>)>,
    /// The table entry of the C function at each address.
    c_entries: HashMap<u64, u32>,
}

/// What kind of program the code is kept for.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum For {
    /// WebAssembly: one thread, and no C.
    Wasm,
    /// This machine.
    Native,
}

pub struct Capture {
    pub target: For,
    /// The address of each object in this process, where the code that the
    /// JIT compiles reads it. It never moves.
    table: Box<[AtomicU64]>,
    inner: Mutex<Inner>,
}

/// How many objects a program may refer to: the table cannot grow, since
/// compiled code holds its address.
const ROOM: usize = 1 << 21;

impl Capture {
    pub fn new(target: For) -> &'static Capture {
        let table: Box<[AtomicU64]> = (0..ROOM).map(|_| AtomicU64::new(0)).collect();
        Box::leak(Box::new(Capture { target, table, inner: Mutex::new(Inner::default()) }))
    }

    fn inner(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Where the table is, for the JIT.
    pub fn table_address(&self) -> usize {
        self.table.as_ptr() as usize
    }

    fn add(&self, inner: &mut Inner, object: Object, address: u64) -> u32 {
        let index = inner.objects.len();
        assert!(index < ROOM, "the program refers to more than {ROOM} objects");
        inner.objects.push(object);
        self.table[index].store(address, Ordering::Release);
        index as u32
    }

    /// The number of an object, which is given one when first asked for.
    pub fn number(&self, object: Object) -> u32 {
        let mut inner = self.inner();
        let key = object.key();
        if let Some(found) = inner.found.get(&key) {
            return *found;
        }
        let index = self.add(&mut inner, object, key.1 as u64);
        inner.found.insert(key, index);
        index
    }

    /// The number of a text. The same text has the same number.
    pub fn text(&self, s: &str) -> u32 {
        let mut inner = self.inner();
        if let Some(found) = inner.texts.get(s) {
            return *found;
        }
        let kept: &'static String = Box::leak(Box::new(s.to_string()));
        let index = self.add(&mut inner, Object::Str(kept), kept as *const String as u64);
        inner.texts.insert(s.to_string(), index);
        index
    }

    /// The number of the entry for the function value that `global` holds
    /// now, `bits`, in the group of forms being compiled.
    pub fn held(&self, global: &'static Global, bits: u64) -> u32 {
        let of = self.number(Object::Global(global));
        let mut inner = self.inner();
        if let Some(found) = inner.held.get(&(global as *const Global as usize)) {
            return *found;
        }
        let index = self.add(&mut inner, Object::Held(global), bits);
        inner.held.insert(global as *const Global as usize, index);
        inner.holds.push((index, of));
        index
    }

    /// The program opened a library.
    pub fn opened(&self, handle: usize, name: &str, found: &str) {
        self.inner().libs.push((handle, Lib { name: name.to_string(), found: found.to_string() }));
    }

    /// The program declared a C function, found at `address`.
    pub fn declared(&self, address: usize, name: &str, library: Option<usize>) {
        self.inner().c_functions.insert(address as u64, (name.to_string(), library));
    }

    /// The number of the entry that holds the address of a C function,
    /// which in this process is `address`.
    pub fn c_function(&self, address: u64) -> u32 {
        let mut inner = self.inner();
        if let Some(found) = inner.c_entries.get(&address) {
            return *found;
        }
        let (name, library) = inner.c_functions.get(&address).cloned().expect("a C function that the image declared");
        let lib = library.and_then(|handle| inner.libs.iter().position(|(h, _)| *h == handle)).map(|i| i as u32);
        let kept: &'static CFn = Box::leak(Box::new(CFn { name, lib }));
        let index = self.add(&mut inner, Object::CFn(kept), address);
        inner.c_entries.insert(address, index);
        index
    }

    /// A group of forms is about to be compiled.
    pub fn begin(&self) {
        let mut inner = self.inner();
        inner.held.clear();
        inner.holds.clear();
    }

    /// The group compiled: keep its code, as bitcode.
    pub fn compiled(&self, bitcode: Vec<u8>) {
        self.inner().modules.push(bitcode);
    }

    /// An entry of the group is about to run; `first` for the group's first.
    pub fn running(&self, symbol: &str, first: bool) {
        let mut inner = self.inner();
        let holds = if first { std::mem::take(&mut inner.holds) } else { Vec::new() };
        inner.runs.push(Run { symbol: symbol.to_string(), holds });
    }


    /// Everything kept, for the build: the objects by number, each group's bitcode, and the runs in order.
    pub fn take(&self) -> (Vec<Object>, Vec<Vec<u8>>, Vec<Run>, Vec<Lib>) {
        let mut inner = self.inner();
        let libs = inner.libs.iter().map(|(_, lib)| lib.clone()).collect();
        (inner.objects.clone(), std::mem::take(&mut inner.modules), std::mem::take(&mut inner.runs), libs)
    }
}
