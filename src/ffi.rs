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
use crate::jit::Jit;
use crate::runtime::{self, call, enter_eval, fail, leave_eval, take_error, unpack, Operators};
use crate::types::Kind;
use crate::value::*;
use inkwell::context::{Context, ContextRef};
use inkwell::types::{BasicMetadataTypeEnum, BasicType, BasicTypeEnum, FunctionType};
use inkwell::values::BasicMetadataValueEnum;
use inkwell::AddressSpace;
use llvm_sys::orc2::LLVMOrcCreateNewThreadSafeContextFromLLVMContext;
use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr, CString};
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
    Ptr,
    /// A pointer to a function with this signature.
    Callback(Box<CSig>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct CSig {
    pub params: Vec<CType>,
    pub ret: CType,
}

pub const C_TYPES: &str = "i8, i16, i32, i64, u8, u16, u32, u64, f32, f64, int (i64), float (f64), bool, cstr, ptr<T>, and `fn(...) -> ...` for a function that C calls";

impl CType {
    /// The C type that an annotation of an `extern fn` names.
    pub fn from_type(ty: &Type) -> Result<CType, String> {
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
                ("ptr", 0 | 1) => CType::Ptr,
                _ => return Err(format!("`{ty}` cannot be passed to C yet")),
            },
            Type::Fn(params, ret) => {
                let params = params.iter().map(CType::from_type).collect::<Result<Vec<_>, _>>()?;
                let ret = ret.as_ref().map_or(Ok(CType::Void), |t| CType::from_type(t))?;
                if params.iter().chain([&ret]).any(|t| matches!(t, CType::Callback(_))) || params.contains(&CType::Void) || ret == CType::CStr {
                    return Err(format!("`{ty}` cannot be passed to C yet"));
                }
                CType::Callback(Box::new(CSig { params, ret }))
            }
            _ => return Err(format!("`{ty}` cannot be passed to C yet")),
        })
    }

    /// The Rhom type of a parameter or result with this C type, as an annotation.
    pub fn rhom(&self) -> Option<&'static str> {
        match self {
            CType::I8 | CType::I16 | CType::I32 | CType::I64 | CType::U8 | CType::U16 | CType::U32 | CType::U64 => Some("int"),
            CType::F32 | CType::F64 => Some("float"),
            CType::Bool => Some("bool"),
            // A pointer may be given as several kinds of value, so it is checked when the call is made.
            CType::Void | CType::CStr | CType::Ptr | CType::Callback(_) => None,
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

    /// The type as machine code passes it. An int narrower than 32 bits
    /// travels as 32, extended by whoever passes it, which suits every
    /// platform's rules.
    pub fn llvm<'c>(&self, ctx: ContextRef<'c>) -> Option<BasicTypeEnum<'c>> {
        Some(match self {
            CType::Void => return None,
            CType::I64 | CType::U64 => ctx.i64_type().into(),
            CType::F32 => ctx.f32_type().into(),
            CType::F64 => ctx.f64_type().into(),
            CType::CStr | CType::Ptr | CType::Callback(_) => ctx.ptr_type(AddressSpace::default()).into(),
            _ => ctx.i32_type().into(),
        })
    }
}

impl CSig {
    pub fn llvm<'c>(&self, ctx: ContextRef<'c>) -> FunctionType<'c> {
        let params: Vec<BasicMetadataTypeEnum> = self.params.iter().map(|p| p.llvm(ctx).unwrap().into()).collect();
        match self.ret.llvm(ctx) {
            Some(ret) => ret.fn_type(&params, false),
            None => ctx.void_type().fn_type(&params, false),
        }
    }
}

// Libraries

/// Open a shared library. `name` is a path, or a name such as "SDL3", which
/// is looked for as `libSDL3.dylib` or `libSDL3.so` in the directories of
/// `RHOM_LIBRARY_PATH`, then wherever the system looks, then among the
/// system's frameworks.
pub fn open(name: &str) -> Result<usize, String> {
    let mut tries = Vec::new();
    if name.contains('/') {
        tries.push(name.to_string());
    } else {
        let files = [format!("lib{name}.dylib"), format!("lib{name}.so"), name.to_string()];
        for dir in std::env::var("RHOM_LIBRARY_PATH").unwrap_or_default().split(':').filter(|d| !d.is_empty()) {
            tries.extend(files.iter().map(|f| format!("{dir}/{f}")));
        }
        tries.extend(files);
        tries.push(format!("/System/Library/Frameworks/{name}.framework/{name}"));
    }
    for path in &tries {
        let c = CString::new(path.as_str()).map_err(|_| "the name of a library cannot hold a zero byte".to_string())?;
        let handle = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) };
        if !handle.is_null() {
            return Ok(handle as usize);
        }
    }
    Err(format!("looked for {}", tries.join(", ")))
}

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
}

/// A str given for a `cstr`: a copy that ends in a zero byte. Anything else is passed on.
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
pub extern "C" fn rhom_address(tag: u64, bits: u64, place: *const Place, at: u64) -> Value {
    let v = Value { tag, bits };
    let place = unsafe { &*place };
    pointer(match tag {
        PTR => bits as usize,
        NONE => 0,
        STR if place.cstr => v.as_str().as_ptr() as usize,
        ARRAY => v.as_array().data as usize,
        IMAGE => v.as_image().data as usize,
        VEC2..=MAT4 => bits as usize,
        _ => {
            let (wants, hint) = if place.cstr {
                ("a str", "C reads the text up to its end; `none` gives it a null pointer")
            } else {
                ("a ptr", "a ptr comes from a C function, from `alloc`, or from an array, image, vector or matrix, which give the address of their elements; `none` is the null pointer")
            };
            return fail(format!("parameter `{}` of `{}` must be {wants}, but this is {}", place.param, place.function, Kind::of(v).a()), at, Some(hint));
        }
    })
}

/// A new str with the text that C gave, or `none` for a null pointer.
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
pub extern "C" fn rhom_callback(tag: u64, bits: u64, sig: *const CSig, place: *const Place, at: u64) -> Value {
    let v = Value { tag, bits };
    let place = unsafe { &*place };
    match tag {
        PTR => return v,
        NONE => return pointer(0),
        FN => {}
        _ => {
            return fail(
                format!("parameter `{}` of `{}` must be a function for C to call, but this is {}", place.param, place.function, Kind::of(v).a()),
                at,
                Some("give a function, as in `fn(window, key) { ... }`, or `none` for no function"),
            )
        }
    }
    let sig_ref = unsafe { &*sig };
    let arity = v.as_closure().arity;
    if arity != VARIADIC && arity as usize != sig_ref.params.len() {
        let n = sig_ref.params.len();
        return fail(
            format!("C calls parameter `{}` of `{}` with {n} argument{}, but this function takes {arity}", place.param, place.function, if n == 1 { "" } else { "s" }),
            at,
            Some("give a function with one parameter for each argument that C passes"),
        );
    }
    let mut made = CALLBACKS.lock().unwrap_or_else(|e| e.into_inner());
    let made = made.get_or_insert_with(HashMap::new);
    if let Some(addr) = made.get(&(bits, sig as usize)) {
        return pointer(*addr);
    }
    let jit = current();
    if jit.is_null() {
        return fail("a function cannot be given to C from here".into(), at, None);
    }
    // C may call it at any time from now on, so the function is kept for good.
    gc::pin(v);
    let callback = leak(Callback { function: v, sig: sig_ref.clone(), operators: runtime::operators(), jit });
    match trampoline(unsafe { &*jit }, callback) {
        Ok(addr) => {
            made.insert((bits, sig as usize), addr);
            pointer(addr)
        }
        Err(e) => fail(format!("internal error: making a function for C to call: {e}"), at, None),
    }
}

/// Compile the machine code that C calls: it puts each argument in a word and calls `rhom_callback_run`.
fn trampoline(jit: &Jit, callback: *const Callback) -> Result<usize, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = format!("rhom_callback_{}", NEXT.fetch_add(1, Ordering::Relaxed));
    let sig = unsafe { &(*callback).sig };
    let err = |e: inkwell::builder::BuilderError| e.to_string();
    unsafe {
        // ORC adopts the context, as in `Image::run`.
        let owned = Context::create();
        let raw = owned.raw();
        std::mem::forget(owned);
        let tsctx = LLVMOrcCreateNewThreadSafeContextFromLLVMContext(raw);
        let ctx = ContextRef::new(raw);
        let module = ctx.create_module(&name);
        let b = ctx.create_builder();
        let (i64t, i32t) = (ctx.i64_type(), ctx.i32_type());
        let ptr_t = ctx.ptr_type(AddressSpace::default());
        let f = module.add_function(&name, sig.llvm(ctx), None);
        b.position_at_end(ctx.append_basic_block(f, "entry"));
        let words = b.build_array_alloca(i64t, i64t.const_int(sig.params.len().max(1) as u64, false), "args").map_err(err)?;
        for (i, ty) in sig.params.iter().enumerate() {
            let arg = f.get_nth_param(i as u32).unwrap();
            let word = match ty {
                CType::F32 => {
                    let bits = b.build_bit_cast(arg, i32t, "bits").map_err(err)?.into_int_value();
                    b.build_int_z_extend(bits, i64t, "word").map_err(err)?
                }
                CType::F64 => b.build_bit_cast(arg, i64t, "word").map_err(err)?.into_int_value(),
                CType::CStr | CType::Ptr | CType::Callback(_) => b.build_ptr_to_int(arg.into_pointer_value(), i64t, "word").map_err(err)?,
                _ => {
                    // Only the type's own bits are trusted.
                    let (bits, signed) = ty.int().unwrap();
                    let narrow = b.build_int_truncate_or_bit_cast(arg.into_int_value(), ctx.custom_width_int_type(std::num::NonZeroU32::new(bits).unwrap()).map_err(|e| e.to_string())?, "narrow").map_err(err)?;
                    if signed { b.build_int_s_extend_or_bit_cast(narrow, i64t, "word") } else { b.build_int_z_extend_or_bit_cast(narrow, i64t, "word") }.map_err(err)?
                }
            };
            let slot = b.build_in_bounds_gep(i64t, words, &[i64t.const_int(i as u64, false)], "slot").map_err(err)?;
            b.build_store(slot, word).map_err(err)?;
        }
        let run = b.build_int_to_ptr(i64t.const_int(rhom_callback_run as *const () as u64, false), ptr_t, "run").map_err(err)?;
        let args: [BasicMetadataValueEnum; 2] = [i64t.const_int(callback as u64, false).into(), words.into()];
        let result = b
            .build_indirect_call(i64t.fn_type(&[i64t.into(), ptr_t.into()], false), run, &args, "result")
            .map_err(err)?
            .try_as_basic_value()
            .unwrap_basic()
            .into_int_value();
        match &sig.ret {
            CType::Void => b.build_return(None),
            CType::F32 => {
                let bits = b.build_int_truncate(result, i32t, "bits").map_err(err)?;
                b.build_return(Some(&b.build_bit_cast(bits, ctx.f32_type(), "f").map_err(err)?))
            }
            CType::F64 => b.build_return(Some(&b.build_bit_cast(result, ctx.f64_type(), "f").map_err(err)?)),
            CType::CStr | CType::Ptr | CType::Callback(_) => b.build_return(Some(&b.build_int_to_ptr(result, ptr_t, "p").map_err(err)?)),
            CType::I64 | CType::U64 => b.build_return(Some(&result)),
            // `rhom_callback_run` has extended it as its type says.
            _ => b.build_return(Some(&b.build_int_truncate(result, i32t, "r").map_err(err)?)),
        }
        .map_err(err)?;
        jit.add(module, tsctx, &name)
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
        CType::Ptr | CType::Callback(_) => pointer(word as usize),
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
        CType::Ptr | CType::Callback(_) if v.tag == PTR => v.bits,
        CType::Void | CType::CStr | CType::Ptr | CType::Callback(_) => 0,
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
pub extern "C" fn rhom_callback_run(callback: *const Callback, words: *const u64) -> u64 {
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

unsafe fn address(name: &str, v: Value) -> Result<usize, Value> {
    match v.tag {
        PTR if v.bits != 0 => Ok(v.bits as usize),
        PTR => Err(fail(format!("`{name}` was given the null pointer, which points at nothing"), 0, Some("a C function gives the null pointer when it fails; check for it with `p == none`"))),
        ARRAY => Ok(v.as_array().data as usize),
        IMAGE => Ok(v.as_image().data as usize),
        VEC2..=MAT4 => Ok(v.bits as usize),
        _ => Err(fail(format!("`{name}` needs a ptr, but it was given {}", Kind::of(v).a()), 0, Some("a ptr comes from a C function or from `alloc`"))),
    }
}

unsafe fn index(name: &str, argv: *const Value, at: usize) -> Result<isize, Value> {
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
        ("write_u8", "fn write_u8(p, i, value)", "Store an int as the i-th byte at a ptr.", 3, builtin_write_u8),
        ("write_i32", "fn write_i32(p, i, value)", "Store an int as the i-th 32-bit int at a ptr.", 3, builtin_write_i32),
        ("write_i64", "fn write_i64(p, i, value)", "Store an int as the i-th 64-bit int at a ptr.", 3, builtin_write_i64),
        ("write_f32", "fn write_f32(p, i, value)", "Store a number as the i-th 32-bit float at a ptr.", 3, builtin_write_f32),
        ("write_f64", "fn write_f64(p, i, value)", "Store a number as the i-th 64-bit float at a ptr.", 3, builtin_write_f64),
        ("write_ptr", "fn write_ptr(p, i, value)", "Store a ptr as the i-th pointer at a ptr.", 3, builtin_write_ptr),
    ]
}
