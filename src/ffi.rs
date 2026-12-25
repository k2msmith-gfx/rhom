//! Calling C, and being called by it.
//!
//! - `lib` opens a shared library; `extern fn` finds a function in it (or in
//!   the process, if no library is named) and declares its C types.
//! - An `extern fn` is compiled as a Rhom function whose body is the call
//!   (`ast::ExprKind::CCall`), so it has a name, typed and generic entries
//!   and error reports like any other function.
//! - A Rhom function given where C expects a function pointer becomes a
//!   trampoline: a small piece of machine code with the C signature, which
//!   packs its arguments and calls `rhom_callback_run`.
//!
//! A pointer is a value with the tag `PTR`; its bits are the address. Where
//! C wants a pointer, an array, an image, a vector or a matrix gives the
//! address of its elements, and `none` gives null. Objects do not move, so
//! the address is good while the program can still reach the value.

use crate::ast::Type;
use crate::gc;
use crate::graphics::Entry;
#[cfg(feature = "compiler")]
pub use crate::jit::Jit;
use crate::runtime::{self, call, enter_eval, fail, leave_eval, take_error, unpack, Operators};
use crate::cstruct;
#[cfg(feature = "compiler")]
use crate::cstruct::{Pass, Piece};
use crate::types::{Kind, StructDef};
use crate::value::*;
host! {
    use inkwell::context::{Context, ContextRef};
    use inkwell::attributes::{Attribute, AttributeLoc};
    use inkwell::types::{AnyType, BasicMetadataTypeEnum, BasicType, BasicTypeEnum, FunctionType};
    use inkwell::values::{AggregateValue, BasicMetadataValueEnum, CallSiteValue, FunctionValue};
    use inkwell::AddressSpace;
    use llvm_sys::orc2::LLVMOrcCreateNewThreadSafeContextFromLLVMContext;
}

/// A program compiled for wasm has no JIT: this stands where one is named.
#[cfg(not(feature = "compiler"))]
pub struct Jit;
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
#[cfg(not(target_arch = "wasm32"))]
use std::ffi::CString;
#[cfg(feature = "compiler")]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// A type as C sees it.
#[derive(Debug, Clone, PartialEq)]
pub enum CType {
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
    /// `char *`: a Rhom str is copied, with the zero byte that ends it.
    CStr,
    /// A pointer; to that struct, if it names one.
    Ptr(Option<Def>),
    /// A pointer to a function with this signature.
    Callback(Box<CSig>),
    /// A vector, quaternion or matrix inside a struct: that many `f32`s.
    Floats(u8),
    /// A struct with a C layout, by value.
    Struct(Def),
}

/// A struct definition, compared by which definition it is.
#[derive(Clone, Copy)]
pub struct Def(pub &'static StructDef);

impl PartialEq for Def {
    fn eq(&self, other: &Def) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}

impl std::fmt::Debug for Def {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", self.0.name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CSig {
    pub params: Vec<CType>,
    pub ret: CType,
}

pub const C_TYPES: &str = "i8, i16, i32, i64, u8, u16, u32, u64, f32, f64, int (i64), float (f64), bool, cstr, ptr<T>, a struct whose fields have C types, and `fn(...) -> ...` for a function that C calls";

impl CType {
    /// The C type that an annotation of an `extern fn` names.
    /// `structs` finds a struct by the name it has where the annotation is written.
    pub fn from_type(ty: &Type, structs: &dyn Fn(&str) -> Option<&'static StructDef>) -> Result<CType, String> {
        Ok(match ty {
            Type::Name(name, args) => match (name.as_str(), args.len()) {
                ("i8", 0) => CType::I8,
                ("i16", 0) => CType::I16,
                ("i32", 0) => CType::I32,
                ("i64" | "int", 0) => CType::I64,
                ("u8", 0) => CType::U8,
                ("u16", 0) => CType::U16,
                ("u32", 0) => CType::U32,
                ("u64", 0) => CType::U64,
                ("f32", 0) => CType::F32,
                ("f64" | "float", 0) => CType::F64,
                ("bool", 0) => CType::Bool,
                ("cstr", 0) => CType::CStr,
                ("void", 0) => CType::Void,
                ("ptr", 0) => CType::Ptr(None),
                ("ptr", 1) => CType::Ptr(match &args[0] {
                    Type::Name(pointee, inner) if inner.is_empty() => structs(pointee).map(Def),
                    _ => None,
                }),
                ("vec2", 0) => CType::Floats(2),
                ("vec3", 0) => CType::Floats(3),
                ("vec4" | "quat" | "mat2", 0) => CType::Floats(4),
                ("mat3", 0) => CType::Floats(9),
                ("mat4", 0) => CType::Floats(16),
                (_, 0) => match structs(name) {
                    Some(def) => CType::Struct(Def(def)),
                    None => return Err(format!("`{ty}` cannot be passed to C")),
                },
                _ => return Err(format!("`{ty}` cannot be passed to C")),
            },
            Type::Fn(params, ret) => {
                let params = params.iter().map(|t| CType::from_type(t, structs)).collect::<Result<Vec<_>, _>>()?;
                let ret = ret.as_ref().map_or(Ok(CType::Void), |t| CType::from_type(t, structs))?;
                if params.iter().chain([&ret]).any(|t| matches!(t, CType::Callback(_) | CType::Floats(_))) || params.contains(&CType::Void) || ret == CType::CStr {
                    return Err(format!("`{ty}` cannot be passed to C yet"));
                }
                for t in params.iter().chain([&ret]) {
                    if let CType::Struct(def) = t {
                        crate::cstruct::layout(def.0)?;
                    }
                }
                CType::Callback(Box::new(CSig { params, ret }))
            }
            _ => return Err(format!("`{ty}` cannot be passed to C")),
        })
    }

    /// The type as it is written.
    pub fn name(&self) -> String {
        match self {
            CType::Void => "void".into(),
            CType::I8 => "i8".into(),
            CType::I16 => "i16".into(),
            CType::I32 => "i32".into(),
            CType::I64 => "i64".into(),
            CType::U8 => "u8".into(),
            CType::U16 => "u16".into(),
            CType::U32 => "u32".into(),
            CType::U64 => "u64".into(),
            CType::F32 => "f32".into(),
            CType::F64 => "f64".into(),
            CType::Bool => "bool".into(),
            CType::CStr => "cstr".into(),
            CType::Ptr(None) => "ptr".into(),
            CType::Ptr(Some(def)) => format!("ptr<{}>", def.0.name),
            CType::Callback(sig) => {
                let params: Vec<String> = sig.params.iter().map(CType::name).collect();
                let ret = if sig.ret == CType::Void { String::new() } else { format!(" -> {}", sig.ret.name()) };
                format!("fn({}){ret}", params.join(", "))
            }
            CType::Floats(n) => format!("{n} floats"),
            CType::Struct(def) => def.0.name.clone(),
        }
    }

    /// The Rhom type of a parameter or result with this C type, as an annotation.
    pub fn rhom(&self) -> Option<&'static str> {
        match self {
            CType::I8 | CType::I16 | CType::I32 | CType::I64 | CType::U8 | CType::U16 | CType::U32 | CType::U64 => Some("int"),
            CType::F32 | CType::F64 => Some("float"),
            CType::Bool => Some("bool"),
            // A pointer may be given as several kinds of value, so it is checked when the call is made.
            _ => None,
        }
    }

    /// (bits, signed) of an integer type.
    pub fn int(&self) -> Option<(u32, bool)> {
        Some(match self {
            CType::I8 => (8, true),
            CType::I16 => (16, true),
            CType::I32 => (32, true),
            CType::I64 => (64, true),
            CType::U8 | CType::Bool => (8, false),
            CType::U16 => (16, false),
            CType::U32 => (32, false),
            CType::U64 => (64, false),
            _ => return None,
        })
    }

    #[cfg(feature = "compiler")]
    /// The type as machine code passes it. An int narrower than 32 bits
    /// travels as 32, extended by whoever passes it, which suits every
    /// platform's rules.
    pub fn llvm<'c>(&self, ctx: ContextRef<'c>) -> Option<BasicTypeEnum<'c>> {
        Some(match self {
            CType::Void => return None,
            CType::I64 | CType::U64 => ctx.i64_type().into(),
            CType::F32 => ctx.f32_type().into(),
            CType::F64 => ctx.f64_type().into(),
            CType::CStr | CType::Ptr(_) | CType::Callback(_) => ctx.ptr_type(AddressSpace::default()).into(),
            CType::Struct(_) | CType::Floats(_) => unreachable!("a struct is passed as `CSig::lower` says"),
            _ => ctx.i32_type().into(),
        })
    }
}

#[cfg(feature = "compiler")]
impl Piece {
    pub fn llvm<'c>(self, ctx: ContextRef<'c>) -> BasicTypeEnum<'c> {
        match self {
            Piece::I64 => ctx.i64_type().into(),
            Piece::F32 => ctx.f32_type().into(),
            Piece::F64 => ctx.f64_type().into(),
            Piece::F32x2 => ctx.f32_type().vec_type(2).into(),
        }
    }
}

#[cfg(feature = "compiler")]
/// The one type that pieces travel as when they are a function's result, or an argument that is an array.
pub fn pieces_type<'c>(ctx: ContextRef<'c>, pieces: &[(Piece, usize)], array: bool) -> BasicTypeEnum<'c> {
    let types: Vec<BasicTypeEnum> = pieces.iter().map(|(p, _)| p.llvm(ctx)).collect();
    if array {
        types[0].array_type(types.len() as u32).into()
    } else if types.len() == 1 {
        types[0]
    } else {
        ctx.struct_type(&types, false).into()
    }
}

#[cfg(feature = "compiler")]
/// A C signature as the machine passes it.
pub struct Lowered<'c> {
    pub ty: FunctionType<'c>,
    /// How each struct parameter is passed; `None` for other parameters.
    pub params: Vec<Option<Pass>>,
    /// How a struct result comes back.
    pub ret: Option<Pass>,
    /// (machine parameter, "sret" or "byval", bytes): what must be said of pointers that stand for structs.
    marks: Vec<(u32, &'static str, usize)>,
}

#[cfg(feature = "compiler")]
impl<'c> Lowered<'c> {
    fn attributes(&self, ctx: ContextRef<'c>) -> Vec<(AttributeLoc, Attribute)> {
        self.marks
            .iter()
            .map(|(i, kind, bytes)| {
                let ty = ctx.i8_type().array_type(*bytes as u32).as_any_type_enum();
                (AttributeLoc::Param(*i), ctx.create_type_attribute(Attribute::get_named_enum_kind_id(kind), ty))
            })
            .collect()
    }

    pub fn mark_call(&self, ctx: ContextRef<'c>, call: CallSiteValue<'c>) {
        for (at, attribute) in self.attributes(ctx) {
            call.add_attribute(at, attribute);
        }
    }

    pub fn mark_function(&self, ctx: ContextRef<'c>, f: FunctionValue<'c>) {
        for (at, attribute) in self.attributes(ctx) {
            f.add_attribute(at, attribute);
        }
    }
}

#[cfg(feature = "compiler")]
impl CSig {
    pub fn lower<'c>(&self, ctx: ContextRef<'c>) -> Lowered<'c> {
        let ptr_t = ctx.ptr_type(AddressSpace::default());
        let layout = |def: &Def| cstruct::layout(def.0).expect("a struct in a C signature has a layout");
        let mut types: Vec<BasicMetadataTypeEnum> = Vec::new();
        let mut marks = Vec::new();
        let ret = if let CType::Struct(def) = &self.ret { Some(cstruct::classify(layout(def))) } else { None };
        if ret == Some(Pass::Memory) {
            marks.push((0, "sret", layout(match &self.ret { CType::Struct(def) => def, _ => unreachable!() }).size));
            types.push(ptr_t.into());
        }
        // x86-64 has six registers for ints and eight for floats; a struct
        // that does not fit in what is left goes on the stack whole.
        #[cfg(target_arch = "x86_64")]
        let (mut ints, mut floats) = (6 - types.len() as i32, 8);
        let mut params = Vec::new();
        for p in &self.params {
            let CType::Struct(def) = p else {
                #[cfg(target_arch = "x86_64")]
                if matches!(p, CType::F32 | CType::F64) {
                    floats -= 1
                } else {
                    ints -= 1
                }
                types.push(p.llvm(ctx).unwrap().into());
                params.push(None);
                continue;
            };
            #[allow(unused_mut)]
            let mut pass = cstruct::classify(layout(def));
            #[cfg(target_arch = "x86_64")]
            if let Pass::Parts { pieces, .. } = &pass {
                let n = pieces.iter().filter(|(p, _)| *p == Piece::I64).count() as i32;
                let f = pieces.len() as i32 - n;
                if n > ints.max(0) || f > floats.max(0) {
                    pass = Pass::Memory;
                } else {
                    ints -= n;
                    floats -= f;
                }
            }
            match &pass {
                Pass::Parts { pieces, array: true } => types.push(pieces_type(ctx, pieces, true).into()),
                Pass::Parts { pieces, array: false } => types.extend(pieces.iter().map(|(p, _)| BasicMetadataTypeEnum::from(p.llvm(ctx)))),
                Pass::Memory => {
                    // ARM64 passes a pointer to a copy; x86-64 puts the copy itself on the stack.
                    if cfg!(target_arch = "x86_64") {
                        marks.push((types.len() as u32, "byval", layout(def).size));
                    }
                    types.push(ptr_t.into());
                }
            }
            params.push(Some(pass));
        }
        let ty = match (&ret, self.ret.clone()) {
            (Some(Pass::Parts { pieces, array }), _) => pieces_type(ctx, pieces, *array).fn_type(&types, false),
            (Some(Pass::Memory), _) | (None, CType::Void) => ctx.void_type().fn_type(&types, false),
            (None, scalar) => scalar.llvm(ctx).unwrap().fn_type(&types, false),
        };
        Lowered { ty, params, ret, marks }
    }
}

// Libraries

#[cfg(all(not(target_arch = "wasm32"), not(feature = "compiler")))]
/// Open a shared library. `name` is a path, or a name such as "SDL3", which
/// is looked for as `libSDL3.dylib` or `libSDL3.so` in the directories of
/// `RHOM_LIBRARY_PATH`, then beside the program and in its `lib`, then in
/// those `RHOM_LIBRARY_PATH` held when rhom was built, then
/// wherever the system looks, then among the system's frameworks.
pub fn open(name: &str) -> Result<usize, String> {
    open_found(name).map(|(handle, _)| handle)
}

#[cfg(not(target_arch = "wasm32"))]
/// The same, with the path it was opened from.
pub fn open_found(name: &str) -> Result<(usize, String), String> {
    let mut tries = Vec::new();
    if name.contains('/') {
        tries.push(name.to_string());
    } else {
        let files = [format!("lib{name}.dylib"), format!("lib{name}.so"), name.to_string()];
        // The dev shell sets it to its SDL3 and wgpu; a rhom built there
        // keeps that, so one started outside it -- by an editor, from a plain
        // terminal -- finds them too.
        let now = std::env::var("RHOM_LIBRARY_PATH").unwrap_or_default();
        let built = option_env!("RHOM_LIBRARY_PATH").unwrap_or_default();
        for dir in now.split(':').filter(|d| !d.is_empty()) {
            tries.extend(files.iter().map(|f| format!("{dir}/{f}")));
        }
        // Beside the program itself, so that a program can be handed over
        // with its libraries: before the places of the machine it was built on.
        if let Some(beside) = std::env::current_exe().ok().and_then(|exe| exe.parent().map(|d| d.to_path_buf())) {
            for dir in [beside.clone(), beside.join("lib"), beside.join("../lib")] {
                tries.extend(files.iter().map(|f| format!("{}/{f}", dir.display())));
            }
        }
        for dir in built.split(':').filter(|d| !d.is_empty()) {
            tries.extend(files.iter().map(|f| format!("{dir}/{f}")));
        }
        tries.extend(files);
        tries.push(format!("/System/Library/Frameworks/{name}.framework/{name}"));
    }
    for path in &tries {
        let c = CString::new(path.as_str()).map_err(|_| "the name of a library cannot hold a zero byte".to_string())?;
        let handle = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
        if !handle.is_null() {
            return Ok((handle as usize, path.clone()));
        }
    }
    Err(format!("looked for {}", tries.join(", ")))
}

#[cfg(not(target_arch = "wasm32"))]
/// The address of a function in a library, or in the process and everything it has loaded.
pub fn symbol(library: Option<usize>, name: &str) -> Option<usize> {
    let c = CString::new(name).ok()?;
    let handle = library.map_or(libc::RTLD_DEFAULT, |h| h as *mut c_void);
    let addr = unsafe { libc::dlsym(handle, c.as_ptr()) };
    (!addr.is_null()).then_some(addr as usize)
}

// What compiled code calls around a C call

pub fn pointer(addr: usize) -> Value {
    Value { tag: PTR, bits: addr as u64 }
}

/// Which argument of which function a value is, for an error: packed by the compiler.
#[repr(C)]
pub struct Place {
    pub function: String,
    pub param: String,
    pub cstr: bool,
    /// The struct that the parameter is, or points at.
    pub def: Option<Def>,
    /// The parameter is a struct, not a pointer to one.
    pub by_value: bool,
}

/// A str given for a `cstr`: a copy that ends in a zero byte. Anything else is passed on.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_cstr(tag: u64, bits: u64) -> Value {
    let v = Value { tag, bits };
    if tag != STR {
        return v;
    }
    let mut copy = String::with_capacity(v.as_str().len() + 1);
    copy.push_str(v.as_str());
    copy.push('\0');
    Value::str(copy)
}

/// The address to give C for a value.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_address(tag: u64, bits: u64, place: *const Place, at: u64) -> Value {
    let v = Value { tag, bits };
    let place = unsafe { &*place };
    pointer(match tag {
        PTR => bits as usize,
        NONE => 0,
        STR if place.cstr => v.as_str().as_ptr() as usize,
        PACKED => unsafe { (*(bits as *const cstruct::PackedObj)).data as usize },
        ARRAY => v.as_array().data as usize,
        IMAGE => v.as_image().data as usize,
        VEC2..=MAT4 => bits as usize,
        _ => {
            let (wants, hint) = if place.cstr {
                ("a str", "C reads the text up to its end; `none` gives it a null pointer")
            } else {
                ("a ptr", "a ptr comes from a C function, from `alloc`, or from an array, image, vector or matrix, which give the address of their elements; a struct with C types is copied for the call; `none` is the null pointer")
            };
            return fail(format!("parameter `{}` of `{}` must be {wants}, but this is {}", place.param, place.function, Kind::of(v).a()), at, Some(hint));
        }
    })
}

/// A new str with the text that C gave, or `none` for a null pointer.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_from_cstr(addr: u64) -> Value {
    if addr == 0 {
        return Value::NONE;
    }
    Value::str(unsafe { CStr::from_ptr(addr as *const c_char) }.to_string_lossy().into_owned())
}

// Callbacks

thread_local! {
    /// The JIT of the image this thread is evaluating in, to compile trampolines.
    static JIT: Cell<*const Jit> = const { Cell::new(std::ptr::null()) };
}

/// Set this thread's JIT; returns the one before.
pub fn enter(jit: *const Jit) -> *const Jit {
    JIT.replace(jit)
}

pub fn current() -> *const Jit {
    JIT.get()
}

/// A Rhom function that C may call, for as long as the image lives.
pub struct Callback {
    function: Value,
    sig: CSig,
    operators: *const Operators,
    jit: *const Jit,
}

static CALLBACKS: Mutex<Option<HashMap<(u64, usize), usize>>> = Mutex::new(None);

/// The function pointer to give C for a value: a trampoline for a function, or a pointer as it is.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_callback(tag: u64, bits: u64, sig: *const CSig, place: *const Place, at: u64) -> Value {
    let place = unsafe { &*place };
    match callback(Value { tag, bits }, sig, &format!("parameter `{}` of `{}`", place.param, place.function)) {
        Ok(addr) => pointer(addr),
        Err((msg, hint)) => fail(msg, at, hint),
    }
}

/// The same, for `what`: a parameter or a field. `sig` must stay where it is for good.
pub fn callback(v: Value, sig: *const CSig, what: &str) -> Result<usize, (String, Option<&'static str>)> {
    match v.tag {
        PTR => return Ok(v.bits as usize),
        NONE => return Ok(0),
        FN => {}
        _ => {
            return Err((format!("{what} must be a function for C to call, but this is {}", Kind::of(v).a()), Some("give a function, as in `fn(window, key) { ... }`, or `none` for no function")))
        }
    }
    let sig_ref = unsafe { &*sig };
    let arity = v.as_closure().arity;
    if arity != VARIADIC && arity as usize != sig_ref.params.len() {
        let n = sig_ref.params.len();
        return Err((
            format!("C calls {what} with {n} argument{}, but this function takes {arity}", if n == 1 { "" } else { "s" }),
            Some("give a function with one parameter for each argument that C passes"),
        ));
    }
    let mut made = CALLBACKS.lock().unwrap_or_else(|e| e.into_inner());
    let made = made.get_or_insert_with(HashMap::new);
    if let Some(addr) = made.get(&(v.bits, sig as usize)) {
        return Ok(*addr);
    }
    let jit = current();
    // A built program has no JIT to ask for.
    if cfg!(feature = "compiler") && jit.is_null() {
        return Err(("a function cannot be given to C from here".into(), None));
    }
    // C may call it at any time from now on, so the function is kept for good.
    gc::pin(v);
    let callback = leak(Callback { function: v, sig: sig_ref.clone(), operators: runtime::operators(), jit });
    #[cfg(feature = "compiler")]
    let trampoline = trampoline(unsafe { &*jit }, callback).map_err(|e| (format!("internal error: making a function for C to call: {e}"), None));
    // The machine code that C calls is made by the JIT, which a built program
    // has not got: the build made some for each kind of function, to share out.
    #[cfg(not(feature = "compiler"))]
    let trampoline = pooled(callback, what);
    let addr = trampoline?;
    made.insert((v.bits, sig as usize), addr);
    Ok(addr)
}

/// How many functions of one C signature a built program can give to C.
pub const POOL: usize = 64;

/// The trampolines of a built program: for each C signature the program
/// can give a function for, `POOL` pieces of machine code (`code`) that
/// each call the callback in its own slot (`slots`).
#[cfg(not(feature = "compiler"))]
pub struct Pools {
    pub sigs: Vec<&'static CSig>,
    pub slots: *mut u64,
    pub code: *const usize,
}

#[cfg(not(feature = "compiler"))]
unsafe impl Send for Pools {}

#[cfg(not(feature = "compiler"))]
static POOLS: Mutex<Option<Pools>> = Mutex::new(None);

/// A built program, starting: here are its trampolines.
#[cfg(not(feature = "compiler"))]
pub fn set_pools(pools: Pools) {
    *POOLS.lock().unwrap_or_else(|e| e.into_inner()) = Some(pools);
}

/// A trampoline of the built program for a callback: the next free one for its signature.
#[cfg(not(feature = "compiler"))]
fn pooled(callback: *const Callback, what: &str) -> Result<usize, (String, Option<&'static str>)> {
    let pools = POOLS.lock().unwrap_or_else(|e| e.into_inner());
    let wanted = unsafe { &(*callback).sig };
    let found = pools.as_ref().and_then(|pools| Some((pools, pools.sigs.iter().position(|sig| *sig == wanted)?)));
    let Some((pools, kind)) = found else {
        return Err((format!("{what} cannot be given a function in this built program"), Some("run the program with `rhom`, which can")));
    };
    for i in kind * POOL..(kind + 1) * POOL {
        let slot = unsafe { pools.slots.add(i) };
        if unsafe { *slot } == 0 {
            unsafe { *slot = callback as u64 };
            return Ok(unsafe { *pools.code.add(i) });
        }
    }
    Err((
        format!("{what} was given a function, and a built program can give C at most {POOL} different functions of one kind"),
        Some("define the function once, with `fn name`, and give that each time; a `fn(...) { ... }` written where it is given is a new function at each call"),
    ))
}

#[cfg(feature = "compiler")]
/// Compile the machine code that C calls: it puts each argument in a word and calls `rhom_callback_run`.
fn trampoline(jit: &Jit, callback: *const Callback) -> Result<usize, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = format!("rhom_callback_{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let sig = unsafe { &(*callback).sig };
    unsafe {
        // ORC adopts the context, as in `Image::run`.
        let owned = Context::create();
        let raw = owned.raw();
        std::mem::forget(owned);
        let tsctx = LLVMOrcCreateNewThreadSafeContextFromLLVMContext(raw);
        let ctx = ContextRef::new(raw);
        let module = ctx.create_module(&name);
        let i64t = ctx.i64_type();
        let ptr_t = ctx.ptr_type(AddressSpace::default());
        trampoline_into(ctx, &module, &name, sig, |_| Ok(i64t.const_int(callback as u64, false)), |b| {
            b.build_int_to_ptr(i64t.const_int(rhom_callback_run as *const () as u64, false), ptr_t, "run").map_err(|e| e.to_string())
        })?;
        jit.add(module, tsctx, &name)
    }
}

#[cfg(feature = "compiler")]
/// Write a trampoline for `sig` into a module. `callback` gives the code
/// that finds the callback to run, as a word, and `run` the address of
/// `rhom_callback_run`.
pub fn trampoline_into<'c>(
    ctx: ContextRef<'c>,
    module: &inkwell::module::Module<'c>,
    name: &str,
    sig: &CSig,
    callback: impl FnOnce(&inkwell::builder::Builder<'c>) -> Result<inkwell::values::IntValue<'c>, String>,
    run: impl FnOnce(&inkwell::builder::Builder<'c>) -> Result<inkwell::values::PointerValue<'c>, String>,
) -> Result<FunctionValue<'c>, String> {
    let err = |e: inkwell::builder::BuilderError| e.to_string();
    unsafe {
        let b = ctx.create_builder();
        let (i64t, i32t) = (ctx.i64_type(), ctx.i32_type());
        let ptr_t = ctx.ptr_type(AddressSpace::default());
        let low = sig.lower(ctx);
        let f = module.add_function(name, low.ty, None);
        low.mark_function(ctx, f);
        b.position_at_end(ctx.append_basic_block(f, "entry"));
        // Room for a struct while it is read or written piece by piece.
        let room = |def: &Def| b.build_array_alloca(i64t, i64t.const_int(cstruct::padded(cstruct::layout(def.0).unwrap()) as u64 / 8, false), "struct");
        let at = |base, offset: usize| b.build_in_bounds_gep(ctx.i8_type(), base, &[i64t.const_int(offset as u64, false)], "at");
        let words = b.build_array_alloca(i64t, i64t.const_int(sig.params.len().max(1) as u64, false), "args").map_err(err)?;
        // A struct result that comes back in memory is written where the hidden first parameter points.
        let mut next = if low.ret == Some(Pass::Memory) { 1 } else { 0 };
        let mut take = || {
            next += 1;
            f.get_nth_param(next - 1).unwrap()
        };
        for (i, ty) in sig.params.iter().enumerate() {
            let word = match (ty, &low.params[i]) {
                (CType::Struct(_), Some(Pass::Memory)) => b.build_ptr_to_int(take().into_pointer_value(), i64t, "word").map_err(err)?,
                (CType::Struct(def), Some(Pass::Parts { pieces, array })) => {
                    let buf = room(def).map_err(err)?;
                    if *array {
                        b.build_store(buf, take()).map_err(err)?;
                    } else {
                        for (_, offset) in pieces {
                            b.build_store(at(buf, *offset).map_err(err)?, take()).map_err(err)?;
                        }
                    }
                    b.build_ptr_to_int(buf, i64t, "word").map_err(err)?
                }
                (CType::F32, _) => {
                    let bits = b.build_bit_cast(take(), i32t, "bits").map_err(err)?.into_int_value();
                    b.build_int_z_extend(bits, i64t, "word").map_err(err)?
                }
                (CType::F64, _) => b.build_bit_cast(take(), i64t, "word").map_err(err)?.into_int_value(),
                (CType::CStr | CType::Ptr(_) | CType::Callback(_), _) => b.build_ptr_to_int(take().into_pointer_value(), i64t, "word").map_err(err)?,
                _ => {
                    // Only the type's own bits are trusted.
                    let (bits, signed) = ty.int().unwrap();
                    let narrow = b.build_int_truncate_or_bit_cast(take().into_int_value(), ctx.custom_width_int_type(std::num::NonZeroU32::new(bits).unwrap()).map_err(|e| e.to_string())?, "narrow").map_err(err)?;
                    if signed { b.build_int_s_extend_or_bit_cast(narrow, i64t, "word") } else { b.build_int_z_extend_or_bit_cast(narrow, i64t, "word") }.map_err(err)?
                }
            };
            let slot = b.build_in_bounds_gep(i64t, words, &[i64t.const_int(i as u64, false)], "slot").map_err(err)?;
            b.build_store(slot, word).map_err(err)?;
        }
        let out = match (&sig.ret, &low.ret) {
            (_, Some(Pass::Memory)) => f.get_nth_param(0).unwrap().into_pointer_value(),
            (CType::Struct(def), _) => room(def).map_err(err)?,
            _ => ptr_t.const_null(),
        };
        let run = run(&b)?;
        let args: [BasicMetadataValueEnum; 3] = [callback(&b)?.into(), words.into(), out.into()];
        let result = b
            .build_indirect_call(i64t.fn_type(&[i64t.into(), ptr_t.into(), ptr_t.into()], false), run, &args, "result")
            .map_err(err)?
            .try_as_basic_value()
            .unwrap_basic()
            .into_int_value();
        match (&sig.ret, &low.ret) {
            (_, Some(Pass::Memory)) | (CType::Void, _) => b.build_return(None),
            (_, Some(Pass::Parts { pieces, array })) => {
                let ty = pieces_type(ctx, pieces, *array);
                if *array || pieces.len() == 1 {
                    b.build_return(Some(&b.build_load(ty, out, "struct").map_err(err)?))
                } else {
                    let mut whole = ty.into_struct_type().get_undef().as_aggregate_value_enum();
                    for (i, (piece, offset)) in pieces.iter().enumerate() {
                        let part = b.build_load(piece.llvm(ctx), at(out, *offset).map_err(err)?, "part").map_err(err)?;
                        whole = b.build_insert_value(whole, part, i as u32, "whole").map_err(err)?;
                    }
                    b.build_return(Some(&whole))
                }
            }
            (CType::F32, _) => {
                let bits = b.build_int_truncate(result, i32t, "bits").map_err(err)?;
                b.build_return(Some(&b.build_bit_cast(bits, ctx.f32_type(), "f").map_err(err)?))
            }
            (CType::F64, _) => b.build_return(Some(&b.build_bit_cast(result, ctx.f64_type(), "f").map_err(err)?)),
            (CType::CStr | CType::Ptr(_) | CType::Callback(_), _) => b.build_return(Some(&b.build_int_to_ptr(result, ptr_t, "p").map_err(err)?)),
            (CType::I64 | CType::U64, _) => b.build_return(Some(&result)),
            // `rhom_callback_run` has extended it as its type says.
            _ => b.build_return(Some(&b.build_int_truncate(result, i32t, "r").map_err(err)?)),
        }
        .map_err(err)?;
        Ok(f)
    }
}

/// A word that C passed or returned, as a value.
unsafe fn from_c(ty: &CType, word: u64) -> Value {
    match ty {
        CType::Void => Value::NONE,
        CType::F32 => Value::float(f32::from_bits(word as u32) as f64),
        CType::F64 => Value::float(f64::from_bits(word)),
        CType::Bool => Value::bool(word & 0xff != 0),
        CType::CStr => rhom_from_cstr(word),
        CType::Ptr(_) | CType::Callback(_) => pointer(word as usize),
        // The trampoline gives the address of the struct.
        CType::Struct(def) => cstruct::unpack(word as usize, def.0),
        CType::Floats(_) => Value::NONE,
        _ => Value::int(word as i64),
    }
}

/// A value as the word to return to C; 0 where the value is not of the type.
fn to_c(ty: &CType, v: Value) -> u64 {
    let number = match v.tag {
        INT => Some(v.bits as i64 as f64),
        FLOAT => Some(f64::from_bits(v.bits)),
        _ => None,
    };
    match ty {
        CType::F32 => (number.unwrap_or(0.0) as f32).to_bits() as u64,
        CType::F64 => number.unwrap_or(0.0).to_bits(),
        CType::Ptr(_) | CType::Callback(_) if v.tag == PTR => v.bits,
        CType::Void | CType::CStr | CType::Ptr(_) | CType::Callback(_) | CType::Struct(_) | CType::Floats(_) => 0,
        _ => {
            let n = match v.tag {
                INT | BOOL => v.bits as i64,
                FLOAT => f64::from_bits(v.bits) as i64,
                _ => 0,
            };
            let (bits, signed) = ty.int().unwrap();
            let shift = 64 - bits;
            (if signed { n << shift >> shift } else { ((n as u64) << shift >> shift) as i64 }) as u64
        }
    }
}

/// What a trampoline calls: run the Rhom function with the arguments that C passed.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_callback_run(callback: *const Callback, words: *const u64, out: *mut u8) -> u64 {
    let cb = unsafe { &*callback };
    // C may call from a thread that is not evaluating: one of its own, or
    // this one after the Rhom code that gave the function has returned.
    let evaluation = (!runtime::evaluating()).then(|| (enter_eval(cb.operators), enter(cb.jit)));
    let held = gc::Temp::new();
    let args: Vec<Value> = cb.sig.params.iter().enumerate().map(|(i, ty)| held.keep(unsafe { from_c(ty, *words.add(i)) })).collect();
    let result = call(cb.function, &args);
    let word = if result.tag == ERROR {
        let error = take_error();
        if !error.broke && !error.interrupted {
            let (_, pos) = unpack(error.at);
            eprintln!("rhom: a function that C called stopped with an error at line {}: {}", pos.line, error.msg);
        }
        if let CType::Struct(def) = &cb.sig.ret {
            unsafe { std::ptr::write_bytes(out, 0, cstruct::layout(def.0).unwrap().size) };
        }
        0
    } else if let CType::Struct(def) = &cb.sig.ret {
        if let Err(e) = cstruct::give_back(def.0, result, out) {
            eprintln!("rhom: {e}");
            unsafe { std::ptr::write_bytes(out, 0, cstruct::layout(def.0).unwrap().size) };
        }
        0
    } else {
        to_c(&cb.sig.ret, result)
    };
    drop(held);
    if let Some((evaluation, jit)) = evaluation {
        enter(jit);
        leave_eval(evaluation);
    }
    word
}

// Memory that C and Rhom share

pub unsafe fn address(name: &str, v: Value) -> Result<usize, Value> {
    match v.tag {
        PTR if v.bits != 0 => Ok(v.bits as usize),
        PTR => Err(fail(format!("`{name}` was given the null pointer, which points at nothing"), 0, Some("a C function gives the null pointer when it fails; check for it with `p == none`"))),
        ARRAY => Ok(v.as_array().data as usize),
        IMAGE => Ok(v.as_image().data as usize),
        VEC2..=MAT4 => Ok(v.bits as usize),
        _ => Err(fail(format!("`{name}` needs a ptr, but it was given {}", Kind::of(v).a()), 0, Some("a ptr comes from a C function or from `alloc`"))),
    }
}

pub unsafe fn index(name: &str, argv: *const Value, at: usize) -> Result<isize, Value> {
    let v = *argv.add(at);
    if v.tag == INT { Ok(v.bits as i64 as isize) } else { Err(fail(format!("`{name}` needs an int that says which element, but it was given {}", Kind::of(v).a()), 0, None)) }
}

macro_rules! memory {
    ($read:ident, $write:ident, $ty:ty, $name:literal, $to_value:expr, $from_value:expr) => {
        unsafe extern "C" fn $read(_: *const Closure, _: u64, argv: *const Value) -> Value {
            (|| {
                let p = address(concat!("read_", $name), *argv)? as *const $ty;
                let i = index(concat!("read_", $name), argv, 1)?;
                let to_value: fn($ty) -> Value = $to_value;
                Ok(to_value(p.offset(i).read_unaligned()))
            })()
            .unwrap_or_else(|e| e)
        }

        unsafe extern "C" fn $write(_: *const Closure, _: u64, argv: *const Value) -> Value {
            (|| {
                let p = address(concat!("write_", $name), *argv)? as *mut $ty;
                let i = index(concat!("write_", $name), argv, 1)?;
                let from_value: fn(Value) -> Option<$ty> = $from_value;
                let v = *argv.add(2);
                match from_value(v) {
                    Some(x) => {
                        p.offset(i).write_unaligned(x);
                        Ok(Value::NONE)
                    }
                    None => Err(fail(format!(concat!("`write_", $name, "` cannot store {} as ", $name), Kind::of(v).a()), 0, None)),
                }
            })()
            .unwrap_or_else(|e| e)
        }
    };
}

fn as_int(v: Value) -> Option<i64> {
    (v.tag == INT).then_some(v.bits as i64)
}

fn as_float(v: Value) -> Option<f64> {
    match v.tag {
        INT => Some(v.bits as i64 as f64),
        FLOAT => Some(f64::from_bits(v.bits)),
        _ => None,
    }
}

memory!(builtin_read_u8, builtin_write_u8, u8, "u8", |x| Value::int(x as i64), |v| as_int(v).map(|n| n as u8));
memory!(builtin_read_i32, builtin_write_i32, i32, "i32", |x| Value::int(x as i64), |v| as_int(v).map(|n| n as i32));
memory!(builtin_read_i64, builtin_write_i64, i64, "i64", Value::int, as_int);
memory!(builtin_read_f32, builtin_write_f32, f32, "f32", |x| Value::float(x as f64), |v| as_float(v).map(|x| x as f32));
memory!(builtin_read_f64, builtin_write_f64, f64, "f64", Value::float, as_float);
memory!(builtin_read_ptr, builtin_write_ptr, usize, "ptr", pointer, |v| match v.tag {
    PTR => Some(v.bits as usize),
    NONE => Some(0),
    _ => None,
});

unsafe extern "C" fn builtin_alloc(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let n = *argv;
    if n.tag != INT || (n.bits as i64) < 0 {
        return fail(format!("`alloc` needs the number of bytes, an int that is not negative, but it was given {}", if n.tag == INT { n.display() } else { Kind::of(n).a() }), 0, None);
    }
    pointer(libc::calloc(n.bits.max(1) as usize, 1) as usize)
}

unsafe extern "C" fn builtin_free(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let p = *argv;
    match p.tag {
        PTR => {
            libc::free(p.bits as *mut c_void);
            Value::NONE
        }
        NONE => Value::NONE,
        _ => fail(format!("`free` needs a ptr that `alloc` gave, but it was given {}", Kind::of(p).a()), 0, Some("only memory from `alloc` is freed by hand; Rhom frees its own values by itself")),
    }
}

unsafe extern "C" fn builtin_offset(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let p = address("offset", *argv)?;
        let v = *argv.add(1);
        if v.tag != INT {
            return Err(fail(format!("`offset` needs the number of bytes to move by, an int, but it was given {}", Kind::of(v).a()), 0, None));
        }
        Ok(pointer(p.wrapping_add(v.bits as usize)))
    })()
    .unwrap_or_else(|e| e)
}

unsafe extern "C" fn builtin_read_str(_: *const Closure, _: u64, argv: *const Value) -> Value {
    match address("read_str", *argv) {
        Ok(p) => rhom_from_cstr(p as u64),
        Err(e) => e,
    }
}

unsafe extern "C" fn builtin_read_text(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let p = address("read_text", *argv)?;
        let n = *argv.add(1);
        if n.tag != INT || (n.bits as i64) < 0 {
            return Err(fail(format!("`read_text` needs the number of bytes to read, but it was given {}", if n.tag == INT { "a negative number".to_string() } else { Kind::of(n).a() }), 0, Some("C gives the length beside the ptr; for text that ends at a zero byte use `read_str(p)`")));
        }
        let bytes = std::slice::from_raw_parts(p as *const u8, n.bits as usize);
        Ok(Value::str(String::from_utf8_lossy(bytes).into_owned()))
    })()
    .unwrap_or_else(|e| e)
}

/// `.ptr` and `.bytes` of a value whose elements C can read.
pub fn member(v: Value, name: &str) -> Option<Value> {
    let (addr, bytes) = match v.tag {
        ARRAY => (v.as_array().data as usize, v.as_array().len as usize * v.as_array().elem.stride()),
        IMAGE => (v.as_image().data as usize, (v.as_image().width * v.as_image().height * 16) as usize),
        VEC2..=MAT4 => (v.bits as usize, float_count(v.tag) * 4),
        _ => return None,
    };
    match name {
        "ptr" => Some(pointer(addr)),
        "bytes" => Some(Value::int(bytes as i64)),
        _ => None,
    }
}

pub fn builtins() -> Vec<Entry> {
    vec![
        ("alloc", "fn alloc(bytes)", "Memory for C, all zero, that stays until `free`. Gives a ptr.", 1, builtin_alloc),
        ("free", "fn free(p)", "Give back memory that `alloc` gave.", 1, builtin_free),
        ("offset", "fn offset(p, bytes)", "The ptr that many bytes further on.", 2, builtin_offset),
        ("read_u8", "fn read_u8(p, i)", "The i-th byte at a ptr, as an int.", 2, builtin_read_u8),
        ("read_i32", "fn read_i32(p, i)", "The i-th 32-bit int at a ptr.", 2, builtin_read_i32),
        ("read_i64", "fn read_i64(p, i)", "The i-th 64-bit int at a ptr.", 2, builtin_read_i64),
        ("read_f32", "fn read_f32(p, i)", "The i-th 32-bit float at a ptr.", 2, builtin_read_f32),
        ("read_f64", "fn read_f64(p, i)", "The i-th 64-bit float at a ptr.", 2, builtin_read_f64),
        ("read_ptr", "fn read_ptr(p, i)", "The i-th pointer at a ptr.", 2, builtin_read_ptr),
        ("read_str", "fn read_str(p)", "The text that a ptr from C points at, up to its zero byte, as a str.", 1, builtin_read_str),
        ("read_text", "fn read_text(p, bytes)", "That many bytes of text at a ptr, as a str, for C text that comes with its length.", 2, builtin_read_text),
        ("write_u8", "fn write_u8(p, i, value)", "Store an int as the i-th byte at a ptr.", 3, builtin_write_u8),
        ("write_i32", "fn write_i32(p, i, value)", "Store an int as the i-th 32-bit int at a ptr.", 3, builtin_write_i32),
        ("write_i64", "fn write_i64(p, i, value)", "Store an int as the i-th 64-bit int at a ptr.", 3, builtin_write_i64),
        ("write_f32", "fn write_f32(p, i, value)", "Store a number as the i-th 32-bit float at a ptr.", 3, builtin_write_f32),
        ("write_f64", "fn write_f64(p, i, value)", "Store a number as the i-th 64-bit float at a ptr.", 3, builtin_write_f64),
        ("write_ptr", "fn write_ptr(p, i, value)", "Store a ptr as the i-th pointer at a ptr.", 3, builtin_write_ptr),
    ]
}
