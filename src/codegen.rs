//! Syntax tree to LLVM IR.
//!
//! One top-level form becomes one module. Inside it the form is the body of a
//! function of no arguments, and each `fn` is a further function.
//!
//! Every function is compiled twice over:
//!
//! - a typed entry `(closure, params...) -> { failed, result }`, which holds
//!   the function's code. A parameter or result with a type annotation is an
//!   unboxed machine value here; one without is an `any`, the pair `{ tag, bits }`.
//! - a generic entry `(closure, argc, argv) -> Value`, which checks and
//!   unboxes its arguments, calls the typed entry and boxes the result. Any
//!   caller can use it knowing nothing about the function.
//!
//! Each expression is compiled to a value with a static type (`Ty`). Where
//! the types are known, arithmetic is machine arithmetic. Where a value is
//! `any`, the work is a call into `runtime`, by absolute address.
//!
//! - A global name is read through its cell on every use, so a redefinition
//!   is seen by the next call.
//! - A function may have several definitions (cases). Where the types of the
//!   arguments decide the case, the call goes straight to its typed entry,
//!   after checking that the function in the name's cell still carries the
//!   stamp it had when the call was compiled. If the function has changed
//!   since, the call goes through the generic entry, which is always right.
//! - An error is reported by a runtime call at the place it happens, with
//!   every frame still present. The call returns the `ERROR` marker, and then
//!   every function returns `failed` (or the marker) to its caller; or it
//!   returns a value given at the break prompt, and the code goes on with it.
//! - The typed entry links a frame record into its thread's list, so that
//!   the runtime can list the running functions and their locals.
//! - The record also holds the function's root slots, where the collector
//!   finds the heap values the function may still need. Each result of a
//!   call into the runtime and each expression whose value may be on the
//!   heap is stored in a slot of its own, and stays there until the
//!   function returns. So a caller keeps the arguments of every call it
//!   makes, and a function needs no slots for its parameters. Nothing is
//!   collected except at a safe point, so a value needs no slot before the
//!   next call.

use crate::ast::*;
use crate::diag::{nearest, Diagnostic, Pos};
use crate::ffi::CType;
use crate::runtime::{self as rt, FrameInfo, Global, LiveLocal, LocalInfo, BINARY_OPS, UNARY_OPS};
use crate::graphics as gfx;
use crate::types::{array_of, choose, fn_of, map_of, or_none, Case, Choice, Generic, GenericState, StructDef, Ty};
use crate::value::{self, leak};
use inkwell::basic_block::BasicBlock;
use inkwell::builder::{Builder, BuilderError};
use inkwell::context::ContextRef;
use inkwell::module::Module;
use inkwell::types::{BasicMetadataTypeEnum, BasicType, BasicTypeEnum, FloatType, FunctionType, IntType, PointerType, StructType};
use inkwell::values::{BasicMetadataValueEnum, BasicValue, BasicValueEnum, FunctionValue, IntValue, PointerValue, StructValue};
use inkwell::{AddressSpace, AtomicOrdering, FloatPredicate, IntPredicate};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Mutex;

impl From<BuilderError> for Diagnostic {
    fn from(e: BuilderError) -> Self {
        Diagnostic::new(format!("internal compiler error: {e}"), Pos::default())
    }
}

type R<T> = Result<T, Diagnostic>;

mod foreign;
mod vector;

// The image's names

pub struct GlobalInfo {
    pub global: &'static Global,
    /// Defined with `var`, so assignment is allowed.
    pub mutable: bool,
    /// The type a `var x: T` declares, which what is assigned to it must fit.
    pub ty: Option<Ty>,
    /// A definition of the name has been compiled; before that it has only been mentioned.
    pub declared: bool,
    /// Marked `pub`: other modules may use it.
    pub public: bool,
    /// Set when the name is a function defined with `fn`.
    pub generic: Option<&'static Generic>,
    /// Set when the name is a struct.
    pub strukt: Option<&'static StructDef>,
}

#[derive(Default)]
pub struct ModuleInfo {
    pub names: HashMap<String, GlobalInfo>,
    /// `import a.b as c` lets this module write `c.name`: "c" -> "a.b".
    pub qualifiers: HashMap<String, String>,
    /// `import a.b { x }` lets this module write `x`: "x" -> "a.b".
    pub imported: HashMap<String, String>,
    /// Its file is being evaluated now, so not all its names exist yet.
    pub loading: bool,
    /// Sealed with `seal`: its functions call each other without checking
    /// that the callee is still the one they were compiled with, and a
    /// function of it is defined again only by reloading the whole module.
    pub sealed: bool,
    pub file: Option<PathBuf>,
    /// The names its file defined when it was last loaded.
    pub file_names: HashSet<String>,
    /// The top-level `var` forms of its file, for `reset`.
    pub vars: Vec<(Expr, u32)>,
}

/// The module of the built-in names, which every module sees.
pub const PRELUDE: &str = "";

/// Every module's names. An entry is created on first mention, so code may
/// refer to a function that is defined later.
#[derive(Default)]
pub struct Globals {
    pub modules: HashMap<String, ModuleInfo>,
    /// Structs that a text declares and the image does not have yet, by
    /// module and name, so that two structs can refer to each other.
    pub ahead: HashMap<(String, String), &'static StructDef>,
    /// Kinds that an enum had and lost when it was defined again, by module
    /// and name, with the enum, so that a use of one can say so.
    pub gone: HashMap<(String, String), &'static StructDef>,
}

impl Globals {
    /// Make ready the structs that `forms` declare in `module`, so that a
    /// field of one may name another that comes later.
    pub fn expect_structs(&mut self, module: &str, forms: &[Expr]) {
        for form in forms {
            let form = match &form.kind {
                ExprKind::Pub(inner) => inner,
                _ => form,
            };
            // A struct with a macro on the line before it is as likely to be defined.
            let form = crate::syntax::declared(form).unwrap_or(form);
            let mut expect = |name: &str, make: fn(&str, &str) -> &'static StructDef| {
                let key = (module.to_string(), name.to_string());
                if self.get(module, name).and_then(|g| g.strukt).is_none() && !self.ahead.contains_key(&key) {
                    self.ahead.insert(key, make(name, module));
                }
            };
            match &form.kind {
                ExprKind::Struct(decl) => expect(&decl.name, StructDef::new),
                ExprKind::Enum(decl) => {
                    expect(&decl.name, StructDef::new_enum);
                    decl.variants.iter().for_each(|(v, _)| expect(&v.name, StructDef::new));
                }
                _ => {}
            }
        }
    }

    /// The enum that had `name` as a kind, if the kind went when the enum was defined again and the name has not been defined since.
    pub fn gone_kind(&self, module: &str, name: &str) -> Option<&'static StructDef> {
        if self.get(module, name).is_some_and(|g| g.declared) {
            return None;
        }
        self.gone.get(&(module.to_string(), name.to_string())).copied()
    }

    pub fn module(&mut self, name: &str) -> &mut ModuleInfo {
        self.modules.entry(name.to_string()).or_default()
    }

    pub fn info(&mut self, module: &str, name: &str) -> &mut GlobalInfo {
        self.module(module).names.entry(name.to_string()).or_insert_with(|| GlobalInfo {
            global: Global::new(name),
            mutable: false,
            ty: None,
            declared: false,
            public: false,
            generic: None,
            strukt: None,
        })
    }

    pub fn get(&self, module: &str, name: &str) -> Option<&GlobalInfo> {
        self.modules.get(module)?.names.get(name)
    }

    /// The module whose `name` is meant when the name is written in `module`:
    /// its own definition, then an import, then the prelude. A name not yet
    /// defined anywhere is taken to be one the module will define.
    pub fn home_of(&self, module: &str, name: &str) -> String {
        let declared = |m: &str| self.get(m, name).is_some_and(|g| g.declared);
        if declared(module) {
            return module.to_string();
        }
        if let Some(from) = self.modules.get(module).and_then(|m| m.imported.get(name)) {
            return from.clone();
        }
        if declared(PRELUDE) {
            return PRELUDE.to_string();
        }
        module.to_string()
    }

    /// The module that holds `name` when it is written `q.name`, where `q` stands for `module`.
    pub fn qualified(&self, module: &str, name: &str) -> String {
        if self.get(module, name).is_some_and(|g| g.declared) || !self.get(PRELUDE, name).is_some_and(|g| g.declared) {
            module.to_string()
        } else {
            PRELUDE.to_string()
        }
    }

    /// The names that can be written in a module, without the operators.
    pub fn visible(&self, module: &str) -> Vec<String> {
        let declared = |m: &str| {
            self.modules.get(m).into_iter().flat_map(|m| m.names.iter().filter(|(_, g)| g.declared).map(|(n, _)| n.clone())).collect::<Vec<_>>()
        };
        let imported = self.modules.get(module).into_iter().flat_map(|m| m.imported.keys().cloned());
        let mut names: Vec<String> = declared(module).into_iter().chain(imported).chain(declared(PRELUDE)).filter(|n| !is_operator(n)).collect();
        names.sort();
        names.dedup();
        names
    }

    /// Check that `module.name` may be used from the module `from`.
    pub fn check_export(&self, from: &str, module: &str, name: &str, pos: Pos) -> R<()> {
        let loading = self.modules.get(module).is_some_and(|m| m.loading);
        match self.get(module, name) {
            Some(g) if g.declared && (g.public || module == from) => Ok(()),
            // A module that gives a built-in function a definition for its own type has
            // no function of its own by that name: the name means the built-in.
            None | Some(GlobalInfo { declared: false, .. }) if !loading && self.get(PRELUDE, name).is_some_and(|g| g.declared && g.generic.is_some()) => Ok(()),
            Some(g) if g.declared => Err(Diagnostic::new(format!("`{name}` is private to the module `{module}`"), pos)
                .hint(format!("to use it from other modules, write `pub` before its definition in `{module}`"))),
            // Two modules may import each other; the name may be defined further down the file.
            _ if loading => Ok(()),
            _ => {
                let public: Vec<&str> =
                    self.modules.get(module).into_iter().flat_map(|m| m.names.iter().filter(|(_, g)| g.declared && g.public).map(|(n, _)| n.as_str())).collect();
                let d = Diagnostic::new(format!("the module `{module}` has no name `{name}`"), pos);
                Err(match nearest(name, public.iter().copied()) {
                    Some(near) => d.hint(format!("did you mean `{near}`?")),
                    None => d,
                })
            }
        }
    }
}

/// `+`, `[]` and the like, as opposed to a name made of letters.
pub fn is_operator(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_alphabetic() || c == '_')
}

// The compiler

/// A compiled expression: its static type and its LLVM value.
#[derive(Clone, Copy)]
struct TV<'c> {
    ty: Ty,
    v: BasicValueEnum<'c>,
}

#[derive(Clone, Copy)]
struct Local<'c> {
    /// A stack slot holding the value, or for `boxed`, holding a pointer to it on the heap.
    ptr: PointerValue<'c>,
    /// A `var` that some closure captures lives on the heap, as an `any`, shared with the closure.
    boxed: bool,
    mutable: bool,
    ty: Ty,
    /// For a `var` whose type was taken from its first value, where it was
    /// declared, so that an error can say where the type came from.
    first: Option<Pos>,
}

/// A `try` that the code being compiled is inside.
#[derive(Clone, Copy)]
struct Catch<'c> {
    /// Where an error goes.
    block: BasicBlock<'c>,
    /// Holds how many `try`s the thread was inside before this one.
    before: PointerValue<'c>,
    /// How many loops the code was inside when the `try` began.
    loops: usize,
}

#[derive(Clone, Copy)]
struct Loop<'c> {
    continue_to: BasicBlock<'c>,
    break_to: BasicBlock<'c>,
    /// Where `break value` stores the value of a `loop`.
    result: Option<PointerValue<'c>>,
}

/// A function's frame record, and what it needs to unlink it.
#[derive(Clone, Copy)]
struct Record<'c> {
    record: PointerValue<'c>,
    /// The thread's list head, and what it held when the function was entered.
    head: PointerValue<'c>,
    prev: PointerValue<'c>,
    info: &'static FrameInfo,
}

/// The function being compiled.
struct Frame<'c> {
    function: FunctionValue<'c>,
    /// Positioned in the entry block, so that every alloca runs once per call
    /// however deep in a loop the code that needs it is.
    allocas: Builder<'c>,
    start: BasicBlock<'c>,
    scopes: Vec<HashMap<String, Local<'c>>>,
    loops: Vec<Loop<'c>>,
    /// Names that nested functions capture. A `var` with one of these names is boxed.
    captured: HashSet<String>,
    /// The form itself, where `let`, `fn` and `struct` define globals.
    top: bool,
    /// The result type of a typed entry, or `None` in a generic entry. It decides how an error is returned.
    ret: Option<Ty>,
    /// The function as error messages name it: "`area`" or "this function".
    shown: String,
    /// A typed entry has a frame record; a generic entry does not.
    record: Option<Record<'c>>,
    /// How many root slots the function uses so far, and a stand-in for
    /// their array, which is made when the count is known.
    roots: Cell<u64>,
    roots_at: Option<PointerValue<'c>>,
    /// Paths such as `node.left` that a test has shown are not none here,
    /// each with the slot of the local it starts from.
    narrowed: Vec<(String, PointerValue<'c>)>,
    /// For a function defined with `fn name`: the block that every error
    /// leaving it goes through, where `,restart` calls the name again.
    failed: Option<BasicBlock<'c>>,
    /// The `try`s the code is inside, innermost last. An error goes to the
    /// innermost one rather than leaving the function.
    catches: Vec<Catch<'c>>,
}

pub struct Codegen<'c, 'g> {
    ctx: ContextRef<'c>,
    pub module: Module<'c>,
    b: Builder<'c>,
    globals: &'g mut Globals,
    value_ty: StructType<'c>,
    i64t: IntType<'c>,
    bool_t: IntType<'c>,
    f64t: FloatType<'c>,
    f32t: FloatType<'c>,
    ptr_t: PointerType<'c>,
    code_ty: FunctionType<'c>,
    frames: Vec<Frame<'c>>,
    /// The image's id for the source text being compiled, for positions in errors.
    source: u32,
    form_id: u32,
    next_fn: u32,
    /// The module the form belongs to.
    home: String,
    /// The form is marked `pub`.
    public: bool,
    /// The definition being compiled, so that a function can call itself by its typed entry.
    pending: Option<&'static Case>,
    /// Record where each local lives, for the break prompt. It costs speed:
    /// a local whose address is recorded stays in memory.
    locals: bool,
    /// The locals of a stopped frame, which a form typed at the break prompt can read and assign.
    frame_locals: Vec<LiveLocal>,
    /// The name of the function that `define` is compiling, for its frame record.
    again: Option<&'static rt::Global>,
    /// The structs and enums that the form being compiled relies on, by
    /// name or by layout. When one of them is defined again, the image
    /// compiles the form again.
    pub used: RefCell<Vec<&'static StructDef>>,
    /// The functions the form has a copy of, with the function value each
    /// name held: when a name holds another, the form is compiled again.
    pub inlined: RefCell<Vec<(&'static rt::Global, u64)>>,
    /// The copies made in this module, by case.
    copies: HashMap<usize, FunctionValue<'c>>,
    /// The functions whose copies are being compiled, outermost first.
    copying: Vec<usize>,
    /// The struct whose fields are being read, so that a field can be of its own type, as in `left: Node?`.
    defining: Option<&'static StructDef>,
}

type Any<'c> = StructValue<'c>;

/// An `any` as a compiled expression.
/// Whether the indices of `x[...]` are a range, `x[a..b]`, which is a slice.
fn is_slice(args: &[Expr]) -> bool {
    matches!(args, [Expr { kind: ExprKind::Binary { op: ".." | "..=", .. }, .. }])
}

fn any<'c>(v: Any<'c>) -> TV<'c> {
    TV { ty: Ty::Any, v: v.into() }
}

/// What comes back from the break prompt's `,return` in place of a failed operation.
const RETURNED: &str = "the value given to `,return`";

impl<'c, 'g> Codegen<'c, 'g> {
    pub fn new(ctx: ContextRef<'c>, globals: &'g mut Globals, form_id: u32, source: u32, home: &str, locals: bool, frame_locals: Vec<LiveLocal>) -> Self {
        let i64t = ctx.i64_type();
        let ptr_t = ctx.ptr_type(AddressSpace::default());
        let value_ty = ctx.struct_type(&[i64t.into(), i64t.into()], false);
        Codegen {
            module: ctx.create_module(&format!("form{form_id}")),
            b: ctx.create_builder(),
            code_ty: value_ty.fn_type(&[ptr_t.into(), i64t.into(), ptr_t.into()], false),
            bool_t: ctx.bool_type(),
            f64t: ctx.f64_type(),
            f32t: ctx.f32_type(),
            ctx,
            globals,
            value_ty,
            i64t,
            ptr_t,
            frames: Vec::new(),
            source,
            form_id,
            next_fn: 0,
            home: home.to_string(),
            public: false,
            pending: None,
            locals,
            frame_locals,
            again: None,
            used: RefCell::new(Vec::new()),
            inlined: RefCell::new(Vec::new()),
            copies: HashMap::new(),
            copying: Vec::new(),
            defining: None,
        }
    }

    /// Compile a top-level form. Returns the symbol of its generic entry, to look up and call.
    /// Compile one more form into the same LLVM module, under its own id.
    pub fn another(&mut self, form: &Expr, form_id: u32) -> R<String> {
        self.form_id = form_id;
        self.form(form)
    }

    /// Note that the code relies on the structs in a type.
    fn uses(&self, ty: Ty) {
        match ty {
            Ty::Struct(def) | Ty::Maybe(def) => {
                let mut used = self.used.borrow_mut();
                for def in std::iter::once(def).chain(def.owner.get().copied()) {
                    if !used.iter().any(|d| std::ptr::eq(*d, def)) {
                        used.push(def);
                    }
                }
            }
            Ty::Array(elem) => self.uses(*elem),
            Ty::Map((key, value)) => {
                self.uses(*key);
                self.uses(*value);
            }
            _ => {}
        }
    }

    pub fn form(&mut self, form: &Expr) -> R<String> {
        self.public = false;
        let form = match &form.kind {
            ExprKind::Pub(inner) => {
                self.public = true;
                inner
            }
            _ => form,
        };
        let symbol = format!("rhom_form_{}", self.form_id);
        self.function(&symbol, "this form", &[], &[], Ty::Any, form, &[], true).map_err(|mut d| {
            d.source = self.source;
            d
        })?;
        Ok(symbol)
    }

    /// Give up the module; the builders are dropped first, as ORC requires.
    pub fn into_module(self) -> Module<'c> {
        self.module
    }

    // Types

    fn lty(&self, ty: Ty) -> BasicTypeEnum<'c> {
        match ty {
            Ty::Any | Ty::Or(_) | Ty::Fn(_) => self.value_ty.into(),
            // A str, a struct, an array and an image are pointers to heap objects.
            Ty::Int | Ty::Char | Ty::Str | Ty::Struct(_) | Ty::Maybe(_) | Ty::Array(_) | Ty::Image | Ty::Map(_) => self.i64t.into(),
            Ty::Float => self.f64t.into(),
            Ty::Bool => self.bool_t.into(),
            // A vector, a quaternion and a matrix are SIMD vectors of floats.
            Ty::Vec(_) | Ty::Quat | Ty::Mat(_) => self.f32t.vec_type(ty.floats()).into(),
        }
    }

    /// What a typed entry returns: whether it failed, and its result.
    fn typed_result(&self, ret: Ty) -> StructType<'c> {
        self.ctx.struct_type(&[self.bool_t.into(), self.lty(ret)], false)
    }

    fn typed_entry(&self, params: &[Ty], ret: Ty) -> FunctionType<'c> {
        let mut all: Vec<BasicMetadataTypeEnum> = vec![self.ptr_t.into()];
        all.extend(params.iter().map(|t| BasicMetadataTypeEnum::from(self.lty(*t))));
        self.typed_result(ret).fn_type(&all, false)
    }

    /// The module that `q.` refers to here, if `q` names an import and not a variable.
    fn qualifier(&self, q: &str) -> Option<String> {
        if self.lookup(q).is_some() || self.globals.get(&self.home, q).is_some_and(|g| g.declared) {
            return None;
        }
        self.globals.modules.get(&self.home)?.qualifiers.get(q).cloned()
    }

    /// The struct a type name refers to here, if it is one.
    fn struct_named(&self, name: &str, pos: Pos) -> R<Option<&'static StructDef>> {
        let (module, name) = match name.rsplit_once('.') {
            Some((q, name)) => {
                let Some(module) = self.qualifier(q) else {
                    return Err(Diagnostic::new(format!("`{q}` is not a module imported here"), pos)
                        .hint(format!("import the module at the top of the file; then `{q}.{name}` names its type")));
                };
                self.globals.check_export(if q.starts_with('%') { &module } else { &self.home }, &module, name, pos)?;
                (module, name)
            }
            None => {
                if let Some(def) = self.defining.filter(|d| d.name == name) {
                    return Ok(Some(def));
                }
                (self.globals.home_of(&self.home, name), name)
            }
        };
        let found = self.globals.get(&module, name).and_then(|g| g.strukt);
        // A field may name a struct that the same text declares further on.
        let ahead = || self.defining.and_then(|_| self.globals.ahead.get(&(self.home.clone(), name.to_string())).copied());
        // While a declaration is read, a name it declares means the new definition.
        let def = ahead().or(found);
        if let Some(def) = def {
            self.uses(Ty::Struct(def));
        }
        Ok(def)
    }

    /// The type an annotation names.
    fn annotation(&self, ty: &Type, pos: Pos) -> R<Ty> {
        const KNOWN: [(&str, Ty); 14] = [
            ("int", Ty::Int),
            ("char", Ty::Char),
            ("float", Ty::Float),
            ("bool", Ty::Bool),
            ("str", Ty::Str),
            ("any", Ty::Any),
            ("vec2", Ty::Vec(2)),
            ("vec3", Ty::Vec(3)),
            ("vec4", Ty::Vec(4)),
            ("mat2", Ty::Mat(2)),
            ("mat3", Ty::Mat(3)),
            ("mat4", Ty::Mat(4)),
            ("quat", Ty::Quat),
            ("image", Ty::Image),
        ];
        const TYPES: &str = "int, float, bool, str, any, vec2, vec3, vec4, mat2, mat3, mat4, quat, image, arrays such as [float], maps such as [str: int], and the structs you define";
        if let Type::Array(elem) = ty {
            return Ok(array_of(self.annotation(elem, pos)?));
        }
        if let Type::Map(key, value) = ty {
            let k = self.annotation(key, pos)?;
            if matches!(k, Ty::Array(_) | Ty::Map(_) | Ty::Image) {
                return Err(Diagnostic::new(format!("{} cannot be the key of a map", k.kind().a()), pos)
                    .hint("a key must not change after it is put in: use an int, a str, a tuple, a vector or a struct"));
            }
            return Ok(map_of(k, self.annotation(value, pos)?));
        }
        if let Type::Optional(inner) = ty {
            return match self.annotation(inner, pos)? {
                Ty::Struct(def) => Ok(Ty::Maybe(def)),
                Ty::Maybe(_) | Ty::Or(_) => Err(Diagnostic::new(format!("`{ty}` says twice that it may be none"), pos).hint(format!("write `{inner}`"))),
                Ty::Any => Err(Diagnostic::new("`any?` says that an `any` may be none, which it always may".to_string(), pos).hint("write `any`")),
                other => Ok(or_none(other)),
            };
        }
        // `fn(int, float) -> str`: a function that is called with an int and a float.
        if let Type::Fn(params, ret) = ty {
            let params = params.iter().map(|p| self.annotation(p, pos)).collect::<R<Vec<Ty>>>()?;
            let ret = ret.as_ref().map(|r| self.annotation(r, pos)).transpose()?;
            return Ok(fn_of(params, ret));
        }
        let text = ty.to_string();
        if let Some((_, known)) = KNOWN.iter().find(|(name, _)| *name == text) {
            return Ok(*known);
        }
        if let Type::Name(name, args) = ty {
            if args.is_empty() {
                if let Some(def) = self.struct_named(name, pos)? {
                    return Ok(Ty::Struct(def));
                }
            }
        }
        if matches!(ty, Type::Name(name, _) if name == "ptr") || text == "cstr" {
            return Err(Diagnostic::new(format!("`{text}` is a type for an `extern fn` or a field of a struct only"), pos)
                .hint("in a Rhom function leave the parameter without a type: a ptr or a function is passed as it is"));
        }
        let visible = self.globals.visible(&self.home);
        let structs = visible.iter().filter(|n| self.struct_named(n, pos).is_ok_and(|s| s.is_some())).map(String::as_str);
        let other = match text.as_str() {
            "string" | "String" | "text" | "char" => Some("str"),
            "integer" | "Int" | "long" | "number" => Some("int"),
            "i64" | "i8" | "i16" | "i32" | "u8" | "u16" | "u32" | "u64" | "f32" | "f64" => {
                let plain = if text.starts_with('f') { "float" } else { "int" };
                return Err(Diagnostic::new(format!("`{text}` is a type for an `extern fn` or a field of a struct only"), pos).hint(format!("here write `{plain}`: Rhom has one kind of {plain}, and `{text}` says how C stores it")));
            }
            "double" | "Float" | "real" => Some("float"),
            "boolean" | "Bool" => Some("bool"),
            "vec" | "vector" | "Vec3" | "vec3d" | "color" | "colour" | "point" => Some("vec3"),
            "matrix" | "mat" | "Mat4" => Some("mat4"),
            "array" | "list" | "Array" | "List" => Some("[float]"),
            _ => nearest(&text, KNOWN.iter().map(|(name, _)| *name).chain(structs)),
        };
        let hint = match other {
            Some(name) => format!("did you mean `{name}`? The types are {TYPES}"),
            None => format!("the types are {TYPES}; a struct must be defined before it is used as a type"),
        };
        Err(Diagnostic::new(format!("`{text}` is not a type that Rhom has"), pos).hint(hint))
    }

    fn annotated(&self, ty: &Option<Type>, pos: Pos) -> R<Ty> {
        ty.as_ref().map_or(Ok(Ty::Any), |t| self.annotation(t, pos))
    }

    // Small pieces

    fn frame(&mut self) -> &mut Frame<'c> {
        self.frames.last_mut().unwrap()
    }

    fn int(&self, n: u64) -> IntValue<'c> {
        self.i64t.const_int(n, false)
    }

    /// The address of something the image keeps for good, as a constant.
    fn addr<T>(&self, x: &'static T) -> IntValue<'c> {
        self.int(x as *const T as u64)
    }

    fn text(&self, s: &str) -> IntValue<'c> {
        self.int(leak(s.to_string()) as u64)
    }

    /// A position, as the word that runtime helpers take.
    fn loc(&self, pos: Pos) -> IntValue<'c> {
        self.int(rt::pack(self.source, pos))
    }

    /// A position with an operator or type code in its top byte.
    fn loc_with(&self, pos: Pos, code: u64) -> IntValue<'c> {
        self.int(rt::pack(self.source, pos) | code << 56)
    }

    fn any_const(&self, tag: u64, bits: u64) -> Any<'c> {
        self.ctx.const_struct(&[self.int(tag).into(), self.int(bits).into()], false)
    }

    fn none(&self) -> TV<'c> {
        TV { ty: Ty::Any, v: self.any_const(value::NONE, 0).into() }
    }

    fn tag(&self, v: Any<'c>) -> R<IntValue<'c>> {
        Ok(self.b.build_extract_value(v, 0, "tag")?.into_int_value())
    }

    fn bits(&self, v: Any<'c>) -> R<IntValue<'c>> {
        Ok(self.b.build_extract_value(v, 1, "bits")?.into_int_value())
    }

    /// A value as the two words a runtime helper takes.
    fn words(&self, v: Any<'c>) -> R<[IntValue<'c>; 2]> {
        Ok([self.tag(v)?, self.bits(v)?])
    }

    fn make(&self, tag: IntValue<'c>, bits: IntValue<'c>) -> R<Any<'c>> {
        let v = self.b.build_insert_value(self.value_ty.get_undef(), tag, 0, "v")?.into_struct_value();
        Ok(self.b.build_insert_value(v, bits, 1, "v")?.into_struct_value())
    }

    /// A typed value as an `any`.
    fn boxed(&self, tv: TV<'c>) -> R<Any<'c>> {
        let bits = match tv.ty {
            Ty::Any | Ty::Or(_) | Ty::Fn(_) => return Ok(tv.v.into_struct_value()),
            // 0 is none.
            Ty::Maybe(_) => {
                let bits = tv.v.into_int_value();
                let none = self.b.build_int_compare(IntPredicate::EQ, bits, self.int(0), "is_none")?;
                let tag = self.b.build_select(none, self.int(value::NONE), self.int(value::STRUCT), "tag")?.into_int_value();
                return self.make(tag, bits);
            }
            Ty::Int | Ty::Char | Ty::Str | Ty::Struct(_) | Ty::Array(_) | Ty::Image | Ty::Map(_) => tv.v.into_int_value(),
            Ty::Float => self.b.build_bit_cast(tv.v, self.i64t, "bits")?.into_int_value(),
            Ty::Bool => self.b.build_int_z_extend(tv.v.into_int_value(), self.i64t, "bits")?,
            // The floats are copied to the heap.
            Ty::Vec(_) | Ty::Quat | Ty::Mat(_) => {
                let slot = self.alloca(self.lty(tv.ty), "floats")?;
                self.b.build_store(slot, tv.v)?;
                self.bits(self.rt(gfx::rhom_floats as *const () as usize, &[self.int(tv.ty.tag()), self.to_int(slot)?])?)?
            }
        };
        self.make(self.int(tv.ty.tag()), bits)
    }

    /// The payload of an `any` that is known to hold a value of type `ty`.
    fn unboxed(&self, v: Any<'c>, ty: Ty) -> R<BasicValueEnum<'c>> {
        let bits = self.bits(v)?;
        Ok(match ty {
            Ty::Any | Ty::Or(_) | Ty::Fn(_) => v.into(),
            // none's bits are 0, which is what a `Node?` holds for it.
            Ty::Int | Ty::Char | Ty::Str | Ty::Struct(_) | Ty::Maybe(_) | Ty::Array(_) | Ty::Image | Ty::Map(_) => bits.into(),
            Ty::Vec(_) | Ty::Quat | Ty::Mat(_) => self.load_floats(self.to_ptr(bits)?, ty)?,
            Ty::Float => self.b.build_bit_cast(bits, self.f64t, "f")?,
            Ty::Bool => self.b.build_int_compare(IntPredicate::NE, bits, self.int(0), "b")?.into(),
        })
    }

    fn to_ptr(&self, addr: IntValue<'c>) -> R<PointerValue<'c>> {
        Ok(self.b.build_int_to_ptr(addr, self.ptr_t, "p")?)
    }

    fn to_int(&self, ptr: PointerValue<'c>) -> R<IntValue<'c>> {
        Ok(self.b.build_ptr_to_int(ptr, self.i64t, "a")?)
    }

    fn load_any(&self, ptr: PointerValue<'c>) -> R<Any<'c>> {
        Ok(self.b.build_load(self.value_ty, ptr, "v")?.into_struct_value())
    }

    fn load_ptr(&self, ptr: PointerValue<'c>) -> R<PointerValue<'c>> {
        Ok(self.b.build_load(self.ptr_t, ptr, "p")?.into_pointer_value())
    }

    /// The address of element `i` of an array of values.
    fn item(&self, base: PointerValue<'c>, i: usize) -> R<PointerValue<'c>> {
        Ok(unsafe { self.b.build_in_bounds_gep(self.value_ty, base, &[self.int(i as u64)], "item")? })
    }

    /// The address of word `i` of a heap object or a frame record (see
    /// `value::Closure`, `types::StructObj` and `runtime::FrameRecord`).
    fn word(&self, object: PointerValue<'c>, i: u64) -> R<PointerValue<'c>> {
        Ok(unsafe { self.b.build_in_bounds_gep(self.i64t, object, &[self.int(i)], "field")? })
    }

    /// A stack slot, allocated in the entry block.
    fn alloca(&self, ty: impl BasicType<'c>, name: &str) -> R<PointerValue<'c>> {
        Ok(self.frames.last().unwrap().allocas.build_alloca(ty, name)?)
    }

    /// A stack array of `n` values (at least one), allocated in the entry block.
    fn array(&self, n: usize, name: &str) -> R<PointerValue<'c>> {
        let n = self.int(n.max(1) as u64);
        Ok(self.frames.last().unwrap().allocas.build_array_alloca(self.value_ty, n, name)?)
    }

    fn block(&self, name: &str) -> BasicBlock<'c> {
        self.ctx.append_basic_block(self.frames.last().unwrap().function, name)
    }

    fn at(&self, block: BasicBlock<'c>) {
        self.b.position_at_end(block);
    }

    fn here(&self) -> BasicBlock<'c> {
        self.b.get_insert_block().unwrap()
    }

    /// Branch on `cond` to two new blocks, and continue in the first. Returns the second.
    fn split(&self, cond: IntValue<'c>, yes: &str, no: &str) -> R<BasicBlock<'c>> {
        let (yes, no) = (self.block(yes), self.block(no));
        self.b.build_conditional_branch(cond, yes, no)?;
        self.at(yes);
        Ok(no)
    }

    /// After a `break`, `continue` or `return`: somewhere for the code that follows it to go.
    fn after_jump(&self) -> TV<'c> {
        self.at(self.block("dead"));
        self.none()
    }

    /// Call a runtime helper. Every argument is one machine word, so a value is passed as two.
    fn rt(&self, addr: usize, args: &[IntValue<'c>]) -> R<Any<'c>> {
        let params: Vec<BasicMetadataTypeEnum> = args.iter().map(|_| self.i64t.into()).collect();
        let args: Vec<BasicMetadataValueEnum> = args.iter().map(|a| (*a).into()).collect();
        let f = self.to_ptr(self.int(addr as u64))?;
        let call = self.b.build_indirect_call(self.value_ty.fn_type(&params, false), f, &args, "rt")?;
        let result = call.try_as_basic_value().unwrap_basic().into_struct_value();
        // It may be a new heap object.
        if addr != rt::rhom_safepoint as *const () as usize && addr != rt::rhom_frames as *const () as usize {
            self.keep(result)?;
        }
        Ok(result)
    }

    // Roots

    /// Store a value in a root slot of its own, where the collector will find it.
    fn keep(&self, v: Any<'c>) -> R<()> {
        let frame = self.frames.last().unwrap();
        let Some(roots) = frame.roots_at else { return Ok(()) };
        let i = frame.roots.get();
        frame.roots.set(i + 1);
        self.b.build_store(self.item(roots, i as usize)?, v)?;
        Ok(())
    }

    /// Keep a compiled value, if its type is one that lives on the heap.
    fn root(&self, tv: TV<'c>) -> R<()> {
        match tv.ty {
            // A constant, such as the `none` that a statement gives, is not on the heap.
            ty if ty.tagged() && tv.v.into_struct_value().is_const() => Ok(()),
            Ty::Str if tv.v.into_int_value().is_const() => Ok(()),
            ty if ty.tagged() => self.keep(tv.v.into_struct_value()),
            Ty::Str | Ty::Struct(_) | Ty::Array(_) | Ty::Image | Ty::Map(_) => self.keep(self.make(self.int(tv.ty.tag()), tv.v.into_int_value())?),
            Ty::Maybe(_) => self.keep(self.boxed(tv)?),
            _ => Ok(()),
        }
    }

    // Frame records

    /// At the start of a typed entry: put its record at the head of the thread's list.
    fn link(&mut self, name: &str) -> R<()> {
        let info: &'static FrameInfo = Box::leak(Box::new(FrameInfo { name: name.to_string(), module: self.home.clone(), locals: Mutex::new(Vec::new()), again: self.again.take(), kept: self.locals }));
        let record = self.alloca(self.i64t.array_type(6), "frame")?;
        let head = self.to_ptr(self.bits(self.rt(rt::rhom_frames as *const () as usize, &[])?)?)?;
        let prev = self.load_ptr(head)?;
        self.b.build_store(self.word(record, 0)?, prev)?;
        self.b.build_store(self.word(record, 1)?, self.addr(info))?;
        self.b.build_store(self.word(record, 2)?, self.int(0))?;
        self.b.build_store(head, record)?;
        self.frame().record = Some(Record { record, head, prev, info });
        self.frame().roots_at = Some(self.alloca(self.value_ty, "roots_standin")?);
        Ok(())
    }

    /// Before a return: take the record off the list.
    fn unlink(&self) -> R<()> {
        if let Some(r) = self.frames.last().unwrap().record {
            self.b.build_store(r.head, r.prev)?;
        }
        Ok(())
    }

    /// Before a call: note in the record where the function is.
    fn mark(&self, pos: Pos) -> R<()> {
        if let Some(r) = self.frames.last().unwrap().record {
            self.b.build_store(self.word(r.record, 2)?, self.loc(pos))?;
        }
        Ok(())
    }

    /// Note in the record where a local lives.
    fn register(&self, name: &str, local: Local<'c>) -> R<()> {
        let Some(r) = self.frames.last().unwrap().record else { return Ok(()) };
        if !self.locals {
            return Ok(());
        }
        let index = {
            let mut locals = r.info.locals.lock().unwrap_or_else(|e| e.into_inner());
            locals.push(LocalInfo { name: name.to_string(), ty: local.ty, boxed: local.boxed });
            locals.len() as u64 - 1
        };
        let slots = self.load_ptr(self.word(r.record, 3)?)?;
        let slot = unsafe { self.b.build_in_bounds_gep(self.ptr_t, slots, &[self.int(index)], "slot")? };
        self.b.build_store(slot, local.ptr)?;
        Ok(())
    }

    // Leaving a function

    /// Return to the caller saying that an error was raised. The runtime holds the error.
    fn ret_error(&self) -> R<()> {
        // Inside a `try`, the error goes to its `catch`.
        if let Some(catch) = self.frames.last().unwrap().catches.last() {
            self.b.build_unconditional_branch(catch.block)?;
            return Ok(());
        }
        if let Some(failed) = self.frames.last().unwrap().failed {
            self.b.build_unconditional_branch(failed)?;
            return Ok(());
        }
        self.unlink()?;
        match self.frames.last().unwrap().ret {
            Some(ret) => {
                let failed = self.ctx.const_struct(&[self.bool_t.const_int(1, false).into(), self.lty(ret).const_zero()], false);
                self.b.build_return(Some(&failed))?;
            }
            None => {
                self.b.build_return(Some(&self.any_const(value::ERROR, 0)))?;
            }
        }
        Ok(())
    }

    /// For a function defined with `fn name`, the block that every error
    /// leaving it goes through. If `,restart` chose this frame, it calls the
    /// function again, as the name now defines it, with the arguments this
    /// call was given; otherwise it leaves with the error.
    fn restart_block(&mut self, ptys: &[Ty], rty: Ty) -> R<()> {
        let Some(record) = self.frame().record else { return Ok(()) };
        let Some(global) = record.info.again else { return Ok(()) };
        let back = self.here();
        let failed = self.block("failed");
        self.at(failed);
        self.unlink()?;
        let wanted = self.rt(rt::rhom_restart_wanted as *const () as usize, &[self.to_int(record.record)?])?;
        let wanted = self.b.build_int_compare(IntPredicate::NE, self.bits(wanted)?, self.int(0), "wanted")?;
        let leave = self.split(wanted, "again", "leave")?;
        let again = self.here();
        let error = self.ctx.const_struct(&[self.bool_t.const_int(1, false).into(), self.lty(rty).const_zero()], false);
        self.at(leave);
        self.b.build_return(Some(&error))?;
        self.at(again);
        let function = self.frame().function;
        let argv = self.array(ptys.len(), "again_args")?;
        for (i, ty) in ptys.iter().enumerate() {
            let arg = TV { ty: *ty, v: function.get_nth_param(i as u32 + 1).unwrap() };
            let boxed = self.boxed(arg)?;
            self.root(any(boxed))?;
            self.b.build_store(self.item(argv, i)?, boxed)?;
        }
        let args = [self.addr(global), self.int(ptys.len() as u64), self.to_int(argv)?];
        let result = self.rt(rt::rhom_again as *const () as usize, &args)?;
        let is_error = self.b.build_int_compare(IntPredicate::EQ, self.tag(result)?, self.int(value::ERROR), "is_error")?;
        let again_failed = self.split(self.b.build_not(is_error, "fine")?, "fine", "again_failed")?;
        let fine = self.here();
        self.at(again_failed);
        self.b.build_return(Some(&error))?;
        self.at(fine);
        // The function may have been defined again with another result type.
        self.frame().failed = None;
        let v = self.coerce(any(result), rty, "the result of the call made again by `,restart`", Pos::default())?;
        let ok = self.typed_result(rty).const_zero();
        let ok = self.b.build_insert_value(ok, v, 1, "result")?.into_struct_value();
        self.b.build_return(Some(&ok))?;
        self.frame().failed = Some(failed);
        self.at(back);
        Ok(())
    }

    /// Return a result from a typed entry.
    fn ret_ok(&self, v: BasicValueEnum<'c>, ret: Ty) -> R<()> {
        self.unlink()?;
        let ok = self.typed_result(ret).const_zero();
        let result = self.b.build_insert_value(ok, v, 1, "result")?.into_struct_value();
        self.b.build_return(Some(&result))?;
        Ok(())
    }

    /// The result of a helper or generic call: leave the function if it is the error marker.
    fn check(&self, v: Any<'c>) -> R<Any<'c>> {
        let is_error = self.b.build_int_compare(IntPredicate::EQ, self.tag(v)?, self.int(value::ERROR), "is_error")?;
        self.unwind_if_not(self.b.build_not(is_error, "fine")?)?;
        Ok(v)
    }

    /// Continue if `fine`; otherwise leave the function with the error.
    fn unwind_if_not(&self, fine: IntValue<'c>) -> R<()> {
        let unwind = self.split(fine, "ok", "unwind")?;
        let ok = self.here();
        self.at(unwind);
        self.ret_error()?;
        self.at(ok);
        Ok(())
    }

    /// Whether a value is of a type, or can be given where the type is declared (an int for a float).
    fn fits(&self, tag: IntValue<'c>, bits: IntValue<'c>, ty: Ty) -> R<IntValue<'c>> {
        let is = |t: u64| self.b.build_int_compare(IntPredicate::EQ, tag, self.int(t), "is");
        Ok(match ty {
            Ty::Any => self.bool_t.const_int(1, false),
            Ty::Float => self.b.build_or(is(value::FLOAT)?, is(value::INT)?, "fits")?,
            Ty::Struct(def) => {
                let answer = self.rt(rt::rhom_instance as *const () as usize, &[tag, bits, self.addr(def)])?;
                self.b.build_int_compare(IntPredicate::NE, self.bits(answer)?, self.int(0), "fits")?
            }
            Ty::Maybe(def) => {
                let answer = self.rt(rt::rhom_instance as *const () as usize, &[tag, bits, self.addr(def)])?;
                let instance = self.b.build_int_compare(IntPredicate::NE, self.bits(answer)?, self.int(0), "instance")?;
                self.b.build_or(instance, is(value::NONE)?, "fits")?
            }
            Ty::Array(elem) => {
                let answer = self.rt(gfx::rhom_is_array as *const () as usize, &[tag, bits, self.addr(elem)])?;
                self.b.build_int_compare(IntPredicate::NE, self.bits(answer)?, self.int(0), "fits")?
            }
            Ty::Map(types) => {
                let answer = self.rt(crate::map::rhom_is_map as *const () as usize, &[tag, bits, self.addr(types)])?;
                self.b.build_int_compare(IntPredicate::NE, self.bits(answer)?, self.int(0), "fits")?
            }
            Ty::Or(ty) => self.b.build_or(is(value::NONE)?, self.fits(tag, bits, *ty)?, "fits")?,
            ty => is(ty.tag())?,
        })
    }

    /// An `any` that `fits` a type, as a value of the type.
    fn from_any(&self, v: Any<'c>, ty: Ty) -> R<BasicValueEnum<'c>> {
        // An `int?` that holds an int keeps it, as `any` would.
        if ty.tagged() {
            return Ok(v.into());
        }
        if ty != Ty::Float {
            return self.unboxed(v, ty);
        }
        let [tag, bits] = self.words(v)?;
        let is_int = self.b.build_int_compare(IntPredicate::EQ, tag, self.int(value::INT), "is_int")?;
        let from_int = self.b.build_signed_int_to_float(bits, self.f64t, "from_int")?;
        let as_float = self.b.build_bit_cast(bits, self.f64t, "as_float")?.into_float_value();
        Ok(self.b.build_select(is_int, from_int, as_float, "f")?)
    }

    /// What a helper that raised an error returned: the error marker, and the
    /// function is left; or a value to go on with, which must be of the type
    /// the code here relies on. `what` names the value if it is not.
    fn recover(&self, v: Any<'c>, ty: Ty, what: &str) -> R<BasicValueEnum<'c>> {
        let v = self.check(v)?;
        if ty == Ty::Any {
            return Ok(v.into());
        }
        let [tag, bits] = self.words(v)?;
        let bad = self.split(self.fits(tag, bits, ty)?, "ok", "bad_value")?;
        let ok = self.here();
        self.at(bad);
        self.rt(rt::rhom_bad_substitute as *const () as usize, &[tag, bits, self.text(what), self.text(&ty.kind().a())])?;
        self.ret_error()?;
        self.at(ok);
        self.from_any(v, ty)
    }

    /// If `fine`, the value that `normal` computes. Otherwise call a helper
    /// that raises an error; the code then unwinds, or goes on with the value
    /// given at the break prompt in place of the normal one.
    fn raise_or(
        &self,
        fine: IntValue<'c>,
        helper: usize,
        args: &[IntValue<'c>],
        ty: Ty,
        normal: impl FnOnce(&Self) -> R<BasicValueEnum<'c>>,
    ) -> R<BasicValueEnum<'c>> {
        let (ok, bad, end) = (self.block("ok"), self.block("raise"), self.block("end"));
        self.b.build_conditional_branch(fine, ok, bad)?;
        self.at(bad);
        let given = self.recover(self.rt(helper, args)?, ty, RETURNED)?;
        let bad_end = self.here();
        self.b.build_unconditional_branch(end)?;
        self.at(ok);
        let usual = normal(self)?;
        let ok_end = self.here();
        self.b.build_unconditional_branch(end)?;
        self.at(end);
        let phi = self.b.build_phi(self.lty(ty), "v")?;
        phi.add_incoming(&[(&usual, ok_end), (&given, bad_end)]);
        Ok(phi.as_basic_value())
    }

    /// A safe point: test the flag, and call the runtime if it is set. The
    /// record notes `pos` only then, for a break or a step that stops here.
    fn safepoint(&self, pos: Pos) -> R<()> {
        let flag = self.to_ptr(self.int(&rt::SAFEPOINT as *const _ as u64))?;
        let i32t = self.ctx.i32_type();
        let set = self.b.build_load(i32t, flag, "safepoint")?;
        // Another thread sets the flag, so the load must not be moved out of a loop.
        if let Some(load) = set.as_instruction_value() {
            let _ = load.set_volatile(true);
        }
        let quiet = self.b.build_int_compare(IntPredicate::EQ, set.into_int_value(), i32t.const_zero(), "quiet")?;
        let slow = self.split(quiet, "cont", "safepoint")?;
        let cont = self.here();
        self.at(slow);
        self.mark(pos)?;
        self.check(self.rt(rt::rhom_safepoint as *const () as usize, &[])?)?;
        self.b.build_unconditional_branch(cont)?;
        self.at(cont);
        Ok(())
    }

    // Conversions between static types

    /// `tv` as a value of type `to`. `what` names the place for the error message,
    /// as in "parameter `r` of `area`". An `any` is checked when the code runs; a
    /// value of a known wrong type is an error now.
    fn coerce(&self, tv: TV<'c>, to: Ty, what: &str, pos: Pos) -> R<BasicValueEnum<'c>> {
        self.uses(tv.ty);
        self.uses(to);
        match (tv.ty, to) {
            (from, to) if from == to => Ok(tv.v),
            (_, Ty::Any) => Ok(self.boxed(tv)?.into()),
            // An `int` is an `int?` as it is, and a `float?` takes an int as a float.
            (from, Ty::Or(inner)) if !from.tagged() => {
                if matches!(inner.fit_ty(from), crate::types::Fit::No) {
                    let (msg, hint) = rt::expected(what, to.kind(), from.kind());
                    let d = Diagnostic::new(msg, pos);
                    return Err(match hint {
                        Some(hint) => d.hint(hint),
                        None => d,
                    });
                }
                let v = self.coerce(tv, *inner, what, pos)?;
                Ok(self.boxed(TV { ty: *inner, v })?.into())
            }
            // An `int?` or a function is checked as `any` is.
            (Ty::Or(_) | Ty::Fn(_), to) => self.coerce(TV { ty: Ty::Any, v: tv.v }, to, what, pos),
            (Ty::Int, Ty::Float) => Ok(self.b.build_signed_int_to_float(tv.v.into_int_value(), self.f64t, "f")?.into()),
            // A `Node` is a `Node?` as it is; a `Node?` is a `Node` once it is known not to be none.
            (Ty::Struct(a), Ty::Maybe(b)) if std::ptr::eq(a, b) => Ok(tv.v),
            // A `Circle` is a `Shape` as it is.
            (Ty::Struct(a), Ty::Struct(b) | Ty::Maybe(b)) | (Ty::Maybe(a), Ty::Maybe(b)) if b.admits(a) => Ok(tv.v),
            // A `Shape` is a `Circle` only if the code finds it is one when it runs.
            (Ty::Struct(a) | Ty::Maybe(a), Ty::Struct(b) | Ty::Maybe(b)) if !std::ptr::eq(a, b) && a.admits(b) => self.coerce(any(self.boxed(tv)?), to, what, pos),
            (Ty::Maybe(a), Ty::Struct(b)) if std::ptr::eq(a, b) => {
                let bits = tv.v.into_int_value();
                let fine = self.b.build_int_compare(IntPredicate::NE, bits, self.int(0), "not_none")?;
                let args = [self.text(what), self.addr(b), self.loc(pos)];
                self.raise_or(fine, rt::rhom_was_none as *const () as usize, &args, to, |_| Ok(bits.into()))
            }
            (Ty::Any, to) => {
                let v = tv.v.into_struct_value();
                let [tag, bits] = self.words(v)?;
                let fits = self.fits(tag, bits, to)?;
                let what = self.text(what);
                let (helper, args) = match to {
                    Ty::Struct(def) => (rt::rhom_expected_struct as *const () as usize, vec![tag, bits, what, self.addr(def), self.loc(pos)]),
                    Ty::Maybe(def) => (rt::rhom_expected_maybe as *const () as usize, vec![tag, bits, what, self.addr(def), self.loc(pos)]),
                    Ty::Array(_) | Ty::Map(_) | Ty::Or(_) | Ty::Fn(_) => {
                        let ty: &'static Ty = Box::leak(Box::new(to));
                        (rt::rhom_expected_array as *const () as usize, vec![tag, bits, what, self.addr(ty), self.loc(pos)])
                    }
                    _ => (rt::rhom_expected as *const () as usize, vec![tag, bits, what, self.loc_with(pos, to.tag())]),
                };
                self.raise_or(fits, helper, &args, to, |cg| cg.from_any(v, to))
            }
            (from, to) => {
                let (msg, hint) = rt::expected(what, to.kind(), from.kind());
                let d = Diagnostic::new(msg, pos);
                Err(match hint {
                    Some(hint) => d.hint(hint),
                    None => d,
                })
            }
        }
    }

    /// The condition of an `if`, `while`, `&&` or `||`, as an i1. Anything but a bool is an error.
    /// `x` or `x.a.b`, where x is a local that never changes, as text with
    /// the slot of x: a path that keeps its value while x is in scope.
    fn path(&self, e: &Expr) -> Option<(String, PointerValue<'c>)> {
        let mut root = e;
        while let ExprKind::Field { object, .. } = &root.kind {
            root = object;
        }
        let ExprKind::Name(name) = &root.kind else { return None };
        let local = self.lookup(name).filter(|l| !l.mutable && !l.boxed)?;
        Some((e.shown(), local.ptr))
    }

    /// The paths that are not none when `cond` is `holds`: after
    /// `node.left != none` is true, or `node.left == none` false.
    fn not_none_when(&self, cond: &Expr, holds: bool) -> Vec<(String, PointerValue<'c>)> {
        match &cond.kind {
            ExprKind::Binary { op: op @ ("==" | "!="), left, right } if (*op == "!=") == holds => {
                let tested = match (&left.kind, &right.kind) {
                    (_, ExprKind::None) => left,
                    (ExprKind::None, _) => right,
                    _ => return Vec::new(),
                };
                self.path(tested).into_iter().collect()
            }
            // Both sides of a true `&&` hold, and neither side of a false `||`.
            ExprKind::Binary { op: op @ ("&&" | "||"), left, right } if (*op == "&&") == holds => {
                let mut paths = self.not_none_when(left, holds);
                paths.extend(self.not_none_when(right, holds));
                paths
            }
            ExprKind::Unary { op: "!", expr } => self.not_none_when(expr, !holds),
            _ => Vec::new(),
        }
    }

    /// Compile with `paths` known not to be none.
    fn narrowed<T>(&mut self, paths: Vec<(String, PointerValue<'c>)>, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        let before = self.frame().narrowed.len();
        self.frame().narrowed.extend(paths);
        let r = f(self);
        self.frame().narrowed.truncate(before);
        r
    }

    fn condition(&mut self, e: &Expr) -> R<IntValue<'c>> {
        let tv = self.expr(e)?;
        match tv.ty {
            Ty::Bool => Ok(tv.v.into_int_value()),
            ty if ty.tagged() => {
                let v = tv.v.into_struct_value();
                let [tag, bits] = self.words(v)?;
                let is_bool = self.b.build_int_compare(IntPredicate::EQ, tag, self.int(value::BOOL), "is_bool")?;
                let cond = self.raise_or(is_bool, rt::rhom_not_bool as *const () as usize, &[tag, bits, self.loc(e.pos)], Ty::Bool, |cg| {
                    Ok(cg.b.build_int_compare(IntPredicate::NE, bits, cg.int(0), "cond")?.into())
                })?;
                Ok(cond.into_int_value())
            }
            other => {
                let (msg, hint) = rt::not_bool(other.kind());
                Err(Diagnostic::new(msg, e.pos).hint(hint))
            }
        }
    }

    // Variables

    fn lookup(&self, name: &str) -> Option<Local<'c>> {
        self.frames.last()?.scopes.iter().rev().find_map(|s| s.get(name)).copied()
    }

    fn read_local(&self, local: Local<'c>) -> R<TV<'c>> {
        let v = if local.boxed {
            // The heap cell holds an `any`, but only values of the variable's type are ever stored in it.
            self.unboxed(self.load_any(self.load_ptr(local.ptr)?)?, local.ty)?
        } else {
            self.b.build_load(self.lty(local.ty), local.ptr, "v")?
        };
        Ok(TV { ty: local.ty, v })
    }

    /// Store a value that already has the local's type.
    fn write_local(&self, local: Local<'c>, v: BasicValueEnum<'c>) -> R<()> {
        if local.boxed {
            self.b.build_store(self.load_ptr(local.ptr)?, self.boxed(TV { ty: local.ty, v })?)?;
        } else {
            self.b.build_store(local.ptr, v)?;
        }
        Ok(())
    }

    fn declare(&mut self, name: &str, tv: TV<'c>, mutable: bool) -> R<()> {
        let boxed = mutable && self.frame().captured.contains(name);
        let ptr = if boxed {
            let slot = self.alloca(self.ptr_t, name)?;
            let heap = self.rt(rt::rhom_box as *const () as usize, &self.words(self.boxed(tv)?)?)?;
            self.b.build_store(slot, self.to_ptr(self.bits(heap)?)?)?;
            slot
        } else {
            let slot = self.alloca(self.lty(tv.ty), name)?;
            self.b.build_store(slot, tv.v)?;
            slot
        };
        let local = Local { ptr, boxed, mutable, ty: tv.ty, first: None };
        self.frame().scopes.last_mut().unwrap().insert(name.to_string(), local);
        self.register(name, local)
    }

    /// The current value of a global, read through its cell.
    fn read_cell(&self, global: &'static Global, pos: Pos) -> R<Any<'c>> {
        let addr = self.addr(global);
        // `cell` is the first field of `Global`, so the global's address is the cell's.
        let current = self.load_ptr(self.to_ptr(addr)?)?;
        if let Some(load) = current.as_instruction_value() {
            // Another thread may redefine the global at any time.
            let _ = load.set_atomic_ordering(AtomicOrdering::Acquire);
            let _ = load.set_volatile(true);
        }
        let bound = self.b.build_is_not_null(current, "bound")?;
        let v = self.raise_or(bound, rt::rhom_unbound as *const () as usize, &[addr, self.loc(pos)], Ty::Any, |cg| Ok(cg.load_any(current)?.into()))?;
        Ok(v.into_struct_value())
    }

    fn read_global(&mut self, home: &str, name: &str, pos: Pos) -> R<Any<'c>> {
        let global = self.globals.info(home, name).global;
        self.read_cell(global, pos)
    }

    fn write_global(&self, global: &'static Global, v: Any<'c>) -> R<()> {
        let [tag, bits] = self.words(v)?;
        self.rt(rt::rhom_global_set as *const () as usize, &[self.addr(global), tag, bits])?;
        Ok(())
    }

    /// Store values into a stack array, as arguments, tuple items or fields.
    fn values(&self, items: &[TV<'c>]) -> R<PointerValue<'c>> {
        let array = self.array(items.len(), "values")?;
        for (i, item) in items.iter().enumerate() {
            self.b.build_store(self.item(array, i)?, self.boxed(*item)?)?;
        }
        Ok(array)
    }

    fn exprs(&mut self, items: &[Expr]) -> R<Vec<TV<'c>>> {
        items.iter().map(|e| self.expr(e)).collect()
    }

    // Functions

    /// Start compiling a function: its entry block for allocas, and a start block for its code.
    fn enter(&mut self, function: FunctionValue<'c>, ret: Option<Ty>, shown: &str, captured: HashSet<String>, top: bool) {
        let entry = self.ctx.append_basic_block(function, "entry");
        let start = self.ctx.append_basic_block(function, "start");
        let allocas = self.ctx.create_builder();
        allocas.position_at_end(entry);
        self.frames.push(Frame {
            function,
            allocas,
            start,
            scopes: vec![HashMap::new()],
            loops: Vec::new(),
            captured,
            top,
            ret,
            shown: shown.to_string(),
            record: None,
            roots: Cell::new(0),
            roots_at: None,
            narrowed: Vec::new(),
            catches: Vec::new(),
            failed: None,
        });
        self.at(start);
    }

    fn leave(&mut self) -> R<()> {
        let frame = self.frames.pop().unwrap();
        if let Some(r) = frame.record {
            // How many locals there are is only known now. The entry block runs first, so
            // the array for their addresses is made there, and starts out empty.
            let n = r.info.locals.lock().unwrap_or_else(|e| e.into_inner()).len() as u64;
            let slots = if n == 0 {
                self.ptr_t.const_null()
            } else {
                let slots = frame.allocas.build_array_alloca(self.ptr_t, self.int(n), "slots")?;
                for i in 0..n {
                    let slot = unsafe { frame.allocas.build_in_bounds_gep(self.ptr_t, slots, &[self.int(i)], "slot")? };
                    frame.allocas.build_store(slot, self.ptr_t.const_null())?;
                }
                slots
            };
            let field = unsafe { frame.allocas.build_in_bounds_gep(self.i64t, r.record, &[self.int(3)], "slots_field")? };
            frame.allocas.build_store(field, slots)?;
            // The same for the root slots. They start out as whatever is on the stack.
            let n = frame.roots.get();
            let roots = frame.allocas.build_array_alloca(self.value_ty, self.int(n.max(1)), "roots")?;
            let standin = frame.roots_at.unwrap();
            standin.replace_all_uses_with(roots);
            standin.as_instruction().unwrap().erase_from_basic_block();
            let field = unsafe { frame.allocas.build_in_bounds_gep(self.i64t, r.record, &[self.int(4)], "nroots_field")? };
            frame.allocas.build_store(field, self.int(n))?;
            let field = unsafe { frame.allocas.build_in_bounds_gep(self.i64t, r.record, &[self.int(5)], "roots_field")? };
            frame.allocas.build_store(field, roots)?;
        }
        frame.allocas.build_unconditional_branch(frame.start)?;
        Ok(())
    }

    /// Compile a function: its typed entry, which holds the code, and its generic entry.
    /// `captures` are the enclosing function's locals that the body uses. Returns (generic, typed).
    #[allow(clippy::too_many_arguments)]
    fn function(
        &mut self,
        symbol: &str,
        shown: &str,
        params: &[Param],
        ptys: &[Ty],
        rty: Ty,
        body: &Expr,
        captures: &[(String, Local<'c>)],
        top: bool,
    ) -> R<(FunctionValue<'c>, FunctionValue<'c>)> {
        let resume_at = self.b.get_insert_block();

        // The typed entry.
        let typed = self.module.add_function(&format!("{symbol}_typed"), self.typed_entry(ptys, rty), None);
        self.enter(typed, Some(rty), shown, captured_names(body), top);
        self.link(if top { "top level" } else { shown.trim_matches('`') })?;
        // The parameters need no root slots: whoever calls a function keeps its arguments.
        // Its captures do, if the name it was called by is redefined meanwhile, so
        // a closure reads them before it lets a collection run.
        if captures.is_empty() {
            self.safepoint(body.pos)?;
        }
        if top {
            // At the break prompt, the locals of the stopped frame are in scope, where they live.
            for local in std::mem::take(&mut self.frame_locals) {
                let ptr = self.to_ptr(self.int(local.slot))?;
                // Any of them can be assigned from there, a `let` too: it is a tool for trying a fix.
                self.frame().scopes[0].insert(local.name, Local { ptr, boxed: local.boxed, mutable: true, ty: local.ty, first: None });
            }
        }
        if !captures.is_empty() {
            let closure = typed.get_nth_param(0).unwrap().into_pointer_value();
            let base = self.load_ptr(self.word(closure, 2)?)?;
            for (i, (name, outer)) in captures.iter().enumerate() {
                let v = self.load_any(self.item(base, i)?)?;
                self.keep(v)?;
                let local = if outer.boxed {
                    // The capture is the pointer to the shared heap cell.
                    let slot = self.alloca(self.ptr_t, name)?;
                    self.b.build_store(slot, self.to_ptr(self.bits(v)?)?)?;
                    Local { ptr: slot, boxed: true, mutable: true, ty: outer.ty, first: outer.first }
                } else {
                    let slot = self.alloca(self.lty(outer.ty), name)?;
                    self.b.build_store(slot, self.unboxed(v, outer.ty)?)?;
                    Local { ptr: slot, boxed: false, mutable: false, ty: outer.ty, first: outer.first }
                };
                self.frame().scopes[0].insert(name.clone(), local);
                self.register(name, local)?;
            }
            self.safepoint(body.pos)?;
        }
        for (i, p) in params.iter().enumerate() {
            let v = typed.get_nth_param(i as u32 + 1).unwrap();
            self.declare(&p.name, TV { ty: ptys[i], v }, p.mutable)?;
        }
        self.restart_block(ptys, rty)?;
        let result = match &body.kind {
            ExprKind::Let { mutable, pattern, ty, value } if top => {
                let declared = ty.as_ref().map(|t| self.annotation(t, body.pos)).transpose()?;
                let tv = self.let_value(value, declared)?;
                self.bind(pattern, tv, *mutable, true, declared, body.pos)?;
                self.none()
            }
            ExprKind::Fn(def) if top && def.name.is_some() => self.define(def, body.pos)?,
            ExprKind::Struct(decl) if top => self.define_struct(decl)?,
            ExprKind::Enum(decl) if top => self.define_enum(decl, body.pos)?,
            _ => self.expr(body)?,
        };
        let result = self.coerce(result, rty, &format!("the result of {shown}"), body.pos)?;
        self.ret_ok(result, rty)?;
        self.leave()?;

        // The generic entry.
        let generic = self.module.add_function(symbol, self.code_ty, None);
        self.enter(generic, None, shown, HashSet::new(), false);
        let closure = generic.get_nth_param(0).unwrap().into_pointer_value();
        let argc = generic.get_nth_param(1).unwrap().into_int_value();
        let argv = generic.get_nth_param(2).unwrap().into_pointer_value();
        let right_count = self.b.build_int_compare(IntPredicate::EQ, argc, self.int(params.len() as u64), "right_count")?;
        let wrong_count = self.split(right_count, "ok", "arity")?;
        let ok = self.here();
        self.at(wrong_count);
        // Either the error marker, or a value given at the break prompt to stand for the call.
        let instead = self.rt(rt::rhom_arity as *const () as usize, &[self.to_int(closure)?, argc, self.to_int(argv)?])?;
        self.b.build_return(Some(&instead))?;
        self.at(ok);
        let mut args: Vec<BasicMetadataValueEnum> = vec![closure.into()];
        for (i, p) in params.iter().enumerate() {
            let v = any(self.load_any(self.item(argv, i)?)?);
            // The position is not known here; the runtime takes the place of the call from the caller's frame.
            args.push(self.coerce(v, ptys[i], &format!("parameter `{}` of {shown}", p.name), Pos::default())?.into());
        }
        let outcome = self.b.build_call(typed, &args, "outcome")?.try_as_basic_value().unwrap_basic().into_struct_value();
        let failed = self.b.build_extract_value(outcome, 0, "failed")?.into_int_value();
        self.unwind_if_not(self.b.build_not(failed, "fine")?)?;
        let result = TV { ty: rty, v: self.b.build_extract_value(outcome, 1, "result")? };
        self.b.build_return(Some(&self.boxed(result)?))?;
        self.leave()?;

        if let Some(block) = resume_at {
            self.at(block);
        }
        Ok((generic, typed))
    }

    /// The types in a function's heading, and the id of its typed entry's
    /// machine type (0 if nothing is typed).
    fn signature_of(&self, def: &FnDef, pos: Pos) -> R<(Vec<Ty>, Ty, u64)> {
        let ptys = def.params.iter().map(|p| self.annotated(&p.ty, p.pos)).collect::<R<Vec<Ty>>>()?;
        let rty = self.annotated(&def.ret, pos)?;
        if rty == Ty::Any && ptys.iter().all(|t| *t == Ty::Any) {
            return Ok((ptys, rty, 0));
        }
        // Two structs of one name are different types, so a struct is named by its address.
        fn name(t: &Ty) -> String {
            match t {
                Ty::Struct(def) => format!("{}@{:p}", def.name, *def),
                Ty::Maybe(def) => format!("{}@{:p}?", def.name, *def),
                Ty::Array(elem) => format!("[{}]", name(elem)),
                Ty::Map((k, v)) => format!("[{}: {}]", name(k), name(v)),
                t => t.name(),
            }
        }
        let text = format!("{}->{}", ptys.iter().map(name).collect::<Vec<_>>().join(","), name(&rty));
        Ok((ptys, rty, rt::signature_id(&text)))
    }

    /// Compile a function's code, then emit the creation of its function value.
    fn closure(&mut self, def: &FnDef, ptys: &[Ty], rty: Ty, id: u64) -> R<Any<'c>> {
        let shown = def.name.as_ref().map_or("this function".to_string(), |n| format!("`{n}`"));
        let captures: Vec<(String, Local<'c>)> =
            free_names(def).into_iter().filter_map(|n| self.lookup(&n).map(|local| (n, local))).collect();
        let symbol = format!("rhom_fn_{}_{}", self.form_id, self.next_fn);
        self.next_fn += 1;
        let (generic, typed) = self.function(&symbol, &shown, &def.params, ptys, rty, &def.body, &captures, false)?;

        let array = self.array(captures.len(), "captures")?;
        for (i, (_, local)) in captures.iter().enumerate() {
            let v = if local.boxed {
                self.make(self.int(value::BOX), self.to_int(self.load_ptr(local.ptr)?)?)?
            } else {
                self.boxed(self.read_local(*local)?)?
            };
            self.b.build_store(self.item(array, i)?, v)?;
        }
        let name = def.name.as_ref().map_or(0, |n| leak(n.clone()) as u64);
        let args = [
            self.to_int(generic.as_global_value().as_pointer_value())?,
            self.int(def.params.len() as u64),
            self.int(name),
            self.int(captures.len() as u64),
            self.to_int(array)?,
            self.to_int(typed.as_global_value().as_pointer_value())?,
            self.int(id),
        ];
        self.rt(rt::rhom_closure as *const () as usize, &args)
    }

    /// The function that a top-level `fn name` adds a definition to.
    fn generic_for(&mut self, name: &str, ptys: &[Ty], pos: Pos) -> R<&'static Generic> {
        let operator = is_operator(name);
        let any_struct = ptys.iter().any(|t| matches!(t, Ty::Struct(_)));
        let own_struct = ptys.iter().any(|t| matches!(t, Ty::Struct(def) if def.module == self.home));
        if operator {
            let n = ptys.len();
            let (fits, needs) = match name {
                "-" => (n == 1 || n == 2, "one parameter (for `-a`) or two (for `a - b`)"),
                "!" => (n == 1, "one parameter"),
                "[]" => (n >= 2, "the value that is indexed and at least one index"),
                "[]=" => (n >= 3, "the value that is indexed, at least one index, and the new value"),
                _ => (n == 2, "two parameters, the left side and the right side"),
            };
            if !fits {
                return Err(Diagnostic::new(format!("a definition of `{name}` takes {needs}"), pos));
            }
            if !any_struct {
                return Err(Diagnostic::new(format!("a definition of `{name}` needs a parameter whose type is a struct"), pos)
                    .hint(format!("what `{name}` does for the built-in types cannot be changed; define it for a type of your own, as in `fn {name}(a: Color, b: Color)`")));
            }
        }
        let mut home = if operator { PRELUDE.to_string() } else { self.globals.home_of(&self.home, name) };
        let existing = self.globals.get(&home, name);
        if existing.is_some_and(|g| g.declared && g.strukt.is_some()) && home == self.home {
            return Err(Diagnostic::new(format!("`{name}` is a struct, so a function cannot have its name"), pos).hint("give the function another name"));
        }
        // A function of the prelude or of another module: this definition joins
        // it, which is how a new type takes part in existing functions.
        if let Some(theirs) = existing.and_then(|g| g.generic).filter(|_| home != self.home) {
            if operator || own_struct {
                return Ok(theirs);
            }
            // Any other definition of a built-in's name is a new function of this
            // module, which the module then means by the name.
            if home != PRELUDE {
                return Err(Diagnostic::new(format!("`{name}` is a function of the module `{home}`, and this definition would change what it does"), pos).hint(format!(
                    "give your function another name. To make `{name}` work for a struct of this module, give a parameter that struct's type"
                )));
            }
        }
        home = self.home.clone();
        let public = self.public;
        let info = self.globals.info(&home, name);
        info.declared = true;
        info.mutable = false;
        info.public |= public;
        info.strukt = None;
        let global = info.global;
        Ok(*info.generic.get_or_insert_with(|| {
            Box::leak(Box::new(Generic { name: name.to_string(), global, operator: false, state: Mutex::new(GenericState { cases: Vec::new(), stamp: 0 }) }))
        }))
    }

    /// The case that a definition will add to its function, or put in place of the one with the same parameter types.
    fn prepare(&self, generic: &'static Generic, ptys: &[Ty], rty: Ty, id: u64, def: &FnDef, replaces: bool) -> &'static Case {
        let state = generic.state();
        let existing = state.cases.iter().copied().find(|c| !replaces && !c.variadic && crate::types::same_params(ptys, &c.params));
        // The same signature again: callers compiled against the old case can go on using its cell.
        let same = existing.filter(|c| c.signature == id && c.ret == rty);
        let after = if replaces { 1 } else { state.cases.len() + existing.is_none() as usize };
        let predicted = if after == 1 && !generic.operator {
            (1, id)
        } else {
            (after, if same.is_some() && state.stamp != 0 { state.stamp } else { rt::fresh_stamp() })
        };
        Box::leak(Box::new(Case {
            owner: generic,
            params: ptys.to_vec(),
            variadic: false,
            ret: rty,
            heading: def.to_string(),
            doc: def.doc.clone(),
            cell: same.map_or_else(|| Global::new(&generic.name), |c| c.cell),
            signature: id,
            predicted,
            source: self.source,
            replaces,
            names: def.params.iter().map(|p| p.name.clone()).collect(),
            defaults: def.params.iter().map(|p| p.default.as_ref().map(Expr::shown)).collect(),
            thunks: Default::default(),
            written: Some(Box::new((def.clone(), self.home.clone()))),
        }))
    }

    /// The defaults of some fields or parameters, as values for the runtime:
    /// a default that is written out is its own value, any other is a
    /// function of no arguments, and `none` stands where there is no default.
    fn default_values(&mut self, params: &[Param]) -> R<Vec<TV<'c>>> {
        let mut made = Vec::new();
        for param in params {
            made.push(match &param.default {
                Some(default) if matches!(default.kind, ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Char(_) | ExprKind::Bool(_) | ExprKind::None) => {
                    let value = self.expr(default)?;
                    any(self.boxed(value)?)
                }
                Some(default) => {
                    // `[]` and `[:]` take their element types from the declaration, as after `let`.
                    let body = match (&default.kind, &param.ty) {
                        (ExprKind::Array(_) | ExprKind::Map(_), Some(ty)) => {
                            let at = |kind| Expr { kind, pos: default.pos };
                            let name = format!("default of `{}`", param.name);
                            at(ExprKind::Block(vec![
                                at(ExprKind::Let { mutable: false, pattern: Pattern::Bind(name.clone()), ty: Some(ty.clone()), value: Box::new(default.clone()) }),
                                at(ExprKind::Name(name)),
                            ]))
                        }
                        _ => default.clone(),
                    };
                    let thunk = Expr { kind: ExprKind::Fn(Box::new(FnDef { name: None, doc: None, params: Vec::new(), ret: None, body })), pos: default.pos };
                    let value = self.expr(&thunk)?;
                    any(self.boxed(value)?)
                }
                None => self.none(),
            });
        }
        Ok(made)
    }

    /// A top-level `fn name`.
    fn define(&mut self, def: &FnDef, pos: Pos) -> R<TV<'c>> {
        let name = def.name.clone().unwrap();
        let (ptys, rty, id) = self.signature_of(def, pos)?;
        let generic = self.generic_for(&name, &ptys, pos)?;
        // Defaults and named values are for a function with one definition:
        // with several, which one a call means would depend on what it leaves out.
        // So a definition sent again with other parameters takes the old one's
        // place, and two definitions in one text are a mistake.
        let replaces = {
            let state = generic.state();
            let others: Vec<&&Case> = state.cases.iter().filter(|c| c.variadic || !crate::types::same_params(&ptys, &c.params)).collect();
            let with_default = def.params.iter().find(|p| p.default.is_some());
            if let Some(param) = with_default.filter(|_| generic.operator) {
                return Err(Diagnostic::new(format!("`{name}` is an operator, and the parameters of an operator cannot have defaults"), param.pos).hint(format!("take `= ...` away from `{}`", param.name)));
            }
            let involved = with_default.is_some() || others.iter().any(|c| c.has_defaults());
            let replaces = involved && matches!(&others[..], [one] if !one.variadic && one.source != 0 && one.source != self.source);
            if let Some(param) = with_default.filter(|_| !others.is_empty() && !replaces) {
                let d = Diagnostic::new(format!("`{name}` has another definition, so its parameters cannot have defaults"), param.pos);
                return Err(d.hint(format!("take `= ...` away from `{}`, or give this function a name of its own", param.name)));
            }
            if let Some(other) = others.iter().find(|c| c.has_defaults() && !replaces) {
                let d = Diagnostic::new(format!("`{name}` is already defined with defaults, as `{}`, so it cannot have a second definition", other.heading), pos);
                return Err(d.hint("give this function a name of its own, or take the defaults away from the other definition"));
            }
            replaces
        };
        let defaults = self.default_values(&def.params)?;
        let case = self.prepare(generic, &ptys, rty, id, def, replaces);
        // Known while the body is compiled, so that the function can call itself by its typed entry.
        self.pending = Some(case);
        self.again = Some(generic.global);
        let made = self.closure(def, &ptys, rty, id);
        (self.pending, self.again) = (None, None);
        let f = made?;
        let [tag, bits] = self.words(f)?;
        let defaults = self.values(&defaults)?;
        self.rt(rt::rhom_define as *const () as usize, &[self.addr(case), tag, bits, self.to_int(defaults)?])?;
        Ok(any(f))
    }

    /// The type of a struct's field, and its C type if it has one. A field
    /// may have a type that only C has: `u8` is held as an int, `f32` as a
    /// float, and a `ptr`, a `cstr` or a function for C as any value.
    fn field_type(&self, ty: &Option<Type>, pos: Pos) -> R<(Ty, Option<CType>)> {
        let Some(ty) = ty else { return Ok((Ty::Any, None)) };
        let structs = |name: &str| self.struct_named(name, pos).ok().flatten();
        Ok(match CType::from_type(ty, &structs) {
            // C cannot hold a struct inside itself.
            // Nor can it lay out a struct whose fields are not known yet.
            Ok(CType::Struct(def)) if self.defining.is_some_and(|d| std::ptr::eq(d, def.0)) || !def.0.fields.is_set() || def.0.enumeration || def.0.owner.get().is_some() => (Ty::Struct(def.0), None),
            // A function for C is checked as a Rhom function type, where it is one.
            Ok(c @ CType::Callback(_)) => (self.annotation(ty, pos).unwrap_or(Ty::Any), Some(c)),
            Ok(c @ (CType::CStr | CType::Ptr(_))) => (Ty::Any, Some(c)),
            Ok(c @ (CType::F32 | CType::F64)) => (Ty::Float, Some(c)),
            Ok(CType::Bool) => (Ty::Bool, Some(CType::Bool)),
            Ok(c @ CType::Floats(_)) => (self.annotation(ty, pos)?, Some(c)),
            Ok(CType::Struct(def)) => (Ty::Struct(def.0), crate::cstruct::layout(def.0).is_ok().then_some(CType::Struct(def))),
            Ok(CType::Void) | Err(_) => (self.annotation(ty, pos)?, None),
            Ok(c) => (Ty::Int, Some(c)),
        })
    }

    /// A top-level `struct`.
    fn define_struct(&mut self, decl: &StructDecl) -> R<TV<'c>> {
        let old = self.globals.get(&self.home, &decl.name).filter(|g| g.declared).and_then(|g| g.strukt);
        // A field may be of the struct's own type. Read against the old
        // definition first: the same fields as before, and values made
        // earlier still belong to the struct.
        let def = match old.filter(|d| !d.enumeration && d.owner.get().is_none()) {
            Some(old) if self.struct_fields(decl, old)? == (old.fields.clone(), old.c.clone()) => old,
            _ => {
                if let Some(old) = old {
                    old.current.store(false, Ordering::Release);
                }
                // A struct declared earlier in the same text may have named this one already.
                let key = (self.home.clone(), decl.name.clone());
                let made = self.globals.ahead.get(&key).copied().filter(|d| !d.enumeration && !d.fields.is_set()).unwrap_or_else(|| StructDef::new(&decl.name, &self.home));
                let (fields, c) = self.struct_fields(decl, made)?;
                self.globals.ahead.remove(&key);
                made.fields.set(fields);
                made.c.set(c);
                // Values of the old definition are brought over to this one.
                if let Some(old) = old.filter(|d| !d.enumeration && d.owner.get().is_none()) {
                    let _ = old.newer.set(made);
                    let _ = made.older.set(old);
                }
                made
            }
        };
        self.publish_struct(decl, def)?;
        Ok(self.none())
    }

    /// Give a struct, or a kind of an enum, its name: the function that makes
    /// one, with the defaults of its fields and what its `///` lines say.
    fn publish_struct(&mut self, decl: &StructDecl, def: &'static StructDef) -> R<&'static Global> {
        // What a field holds when a value is made without it.
        let thunks = self.default_values(&decl.fields)?;
        let texts: Vec<Option<String>> = decl.fields.iter().map(|f| f.default.as_ref().map(Expr::shown)).collect();
        *def.defaults.lock().unwrap_or_else(|e| e.into_inner()) = texts;
        *def.docs.lock().unwrap_or_else(|e| e.into_inner()) = (decl.doc.clone(), decl.fields.iter().map(|f| f.doc.clone()).collect());
        let (home, public) = (self.home.clone(), self.public);
        let info = self.globals.info(&home, &decl.name);
        info.declared = true;
        info.mutable = false;
        info.public = public;
        info.generic = None;
        info.strukt = Some(def);
        let global = info.global;
        let thunks = self.values(&thunks)?;
        self.rt(rt::rhom_define_struct as *const () as usize, &[self.addr(def), self.addr(global), self.to_int(thunks)?])?;
        Ok(global)
    }

    /// A top-level `enum`. Each kind is a struct whose `owner` is the enum.
    /// Defined again with the same kinds and fields, it keeps its old
    /// definitions, so values made earlier still belong to it; otherwise
    /// they keep the old ones and the name has new ones.
    fn define_enum(&mut self, decl: &EnumDecl, pos: Pos) -> R<TV<'c>> {
        let home = self.home.clone();
        if let Some((_, at)) = decl.variants.iter().find(|(v, _)| v.name == decl.name) {
            return Err(Diagnostic::new(format!("`{}` is the name of the enum and of one of its kinds", decl.name), *at)
                .hint(format!("give the kind another name, or the enum one such as `{}Kind`", decl.name)));
        }
        let old = self.globals.get(&home, &decl.name).filter(|g| g.declared).and_then(|g| g.strukt).filter(|d| d.enumeration);
        let same = match old {
            Some(old) if old.variants.len() == decl.variants.len() && old.variants.iter().zip(&decl.variants).all(|(d, (v, _))| d.name == v.name) => {
                let mut same = true;
                for (kind, (v, _)) in old.variants.iter().zip(&decl.variants) {
                    same = same && self.struct_fields(v, kind)? == (kind.fields.clone(), kind.c.clone());
                }
                same
            }
            _ => false,
        };
        let def = match old {
            Some(old) if same => old,
            _ => {
                if let Some(old) = old {
                    old.current.store(false, Ordering::Release);
                    old.variants.iter().for_each(|v| v.current.store(false, Ordering::Release));
                }
                let key = |name: &str| (home.clone(), name.to_string());
                let def = self.globals.ahead.get(&key(&decl.name)).copied().filter(|d| d.enumeration && !d.variants.is_set()).unwrap_or_else(|| StructDef::new_enum(&decl.name, &home));
                let kinds: Vec<&'static StructDef> = decl
                    .variants
                    .iter()
                    .map(|(v, _)| self.globals.ahead.get(&key(&v.name)).copied().filter(|d| !d.enumeration && !d.fields.is_set() && d.owner.get().is_none()).unwrap_or_else(|| StructDef::new(&v.name, &home)))
                    .collect();
                // While the fields are read, the enum's name and its kinds' names mean the new definitions.
                let names: Vec<&str> = std::iter::once(decl.name.as_str()).chain(decl.variants.iter().map(|(v, _)| v.name.as_str())).collect();
                for (name, d) in names.iter().zip(std::iter::once(def).chain(kinds.iter().copied())) {
                    self.globals.ahead.insert(key(name), d);
                }
                let mut read = Ok(());
                let mut fields = Vec::new();
                for ((v, _), kind) in decl.variants.iter().zip(&kinds) {
                    match self.struct_fields(v, kind) {
                        Ok(f) => fields.push(f),
                        Err(d) => {
                            read = Err(d);
                            break;
                        }
                    }
                }
                for name in &names {
                    self.globals.ahead.remove(&key(name));
                }
                read?;
                for (kind, (f, c)) in kinds.iter().zip(fields) {
                    kind.fields.set(f);
                    kind.c.set(c);
                    let _ = kind.owner.set(def);
                    // Values of a kind the enum still has are brought over.
                    if let Some(was) = old.and_then(|o| o.variants.iter().find(|k| k.name == kind.name)) {
                        let _ = was.newer.set(kind);
                        let _ = kind.older.set(was);
                    }
                }
                if let Some(old) = old {
                    let _ = old.newer.set(def);
                    let _ = def.older.set(old);
                }
                def.variants.set(kinds);
                def
            }
        };
        // A kind that the enum had before and has no more is no longer a name.
        if let Some(old) = old.filter(|_| !same) {
            for kind in old.variants.iter() {
                if !decl.variants.iter().any(|(v, _)| v.name == kind.name) {
                    let info = self.globals.info(&home, &kind.name);
                    if info.strukt.is_some_and(|d| std::ptr::eq(d, *kind)) {
                        info.declared = false;
                        info.strukt = None;
                        info.global.clear();
                        self.globals.gone.insert((home.clone(), kind.name.clone()), def);
                    }
                }
            }
        }
        for ((v, _), kind) in decl.variants.iter().zip(def.variants.iter()) {
            let global = self.publish_struct(v, kind)?;
            // A kind without fields is one value, which its name holds.
            if kind.fields.is_empty() {
                self.rt(rt::rhom_define_unit as *const () as usize, &[self.addr(*kind), self.addr(global)])?;
            }
        }
        *def.docs.lock().unwrap_or_else(|e| e.into_inner()) = (decl.doc.clone(), Vec::new());
        let public = self.public;
        let info = self.globals.info(&home, &decl.name);
        info.declared = true;
        info.mutable = false;
        info.public = public;
        info.generic = None;
        info.strukt = Some(def);
        let global = info.global;
        self.mark(pos)?;
        self.rt(rt::rhom_define_enum as *const () as usize, &[self.addr(def), self.addr(global)])?;
        Ok(self.none())
    }

    /// The types of a struct's fields, where its own name means `def`.
    #[allow(clippy::type_complexity)]
    fn struct_fields(&mut self, decl: &StructDecl, def: &'static StructDef) -> R<(Vec<(String, Ty)>, Vec<Option<CType>>)> {
        self.defining = Some(def);
        let read = (|| {
            let mut fields: Vec<(String, Ty)> = Vec::new();
            let mut c = Vec::new();
            for field in &decl.fields {
                if fields.iter().any(|(name, _)| *name == field.name) {
                    return Err(Diagnostic::new(format!("the field `{}` is declared twice", field.name), field.pos).hint("give each field its own name"));
                }
                let (ty, c_type) = self.field_type(&field.ty, field.pos)?;
                fields.push((field.name.clone(), ty));
                c.push(c_type);
            }
            Ok((fields, c))
        })();
        self.defining = None;
        read
    }

    // Calls

    /// Call a function value. Of a function type, `fn(int) -> float`, the
    /// arguments are converted to its parameters and the result is checked.
    fn call_value(&self, f: TV<'c>, mut args: Vec<TV<'c>>, arg_pos: &[Pos], pos: Pos) -> R<TV<'c>> {
        let Ty::Fn(sig) = f.ty else {
            return Ok(any(self.generic_call(self.boxed(f)?, &args, pos)?));
        };
        if sig.params.len() != args.len() {
            let n = sig.params.len();
            return Err(Diagnostic::new(format!("this is {}, which takes {n} argument{}, but it is given {}", f.ty.name(), if n == 1 { "" } else { "s" }, args.len()), pos)
                .hint(format!("its type says how it is called: `{}`", f.ty.name())));
        }
        for (i, (arg, param)) in args.iter_mut().zip(&sig.params).enumerate() {
            let v = self.coerce(*arg, *param, &format!("argument {} of a `{}`", i + 1, f.ty.name()), arg_pos.get(i).copied().unwrap_or(pos))?;
            *arg = TV { ty: *param, v };
        }
        let result = any(self.generic_call(self.boxed(f)?, &args, pos)?);
        match sig.ret {
            Some(ret) => Ok(TV { ty: ret, v: self.coerce(result, ret, &format!("the result of a `{}`", f.ty.name()), pos)? }),
            None => Ok(result),
        }
    }

    /// Call a function value through its generic entry.
    fn generic_call(&self, f: Any<'c>, args: &[TV<'c>], pos: Pos) -> R<Any<'c>> {
        self.mark(pos)?;
        let [tag, bits] = self.words(f)?;
        let is_fn = self.b.build_int_compare(IntPredicate::EQ, tag, self.int(value::FN), "is_fn")?;
        let result =
            self.raise_or(is_fn, rt::rhom_not_callable as *const () as usize, &[tag, bits, self.loc(pos)], Ty::Any, |cg| Ok(cg.invoke(bits, args)?.into()))?;
        Ok(result.into_struct_value())
    }

    /// Call the generic entry of a closure, given its address.
    fn invoke(&self, closure: IntValue<'c>, args: &[TV<'c>]) -> R<Any<'c>> {
        let argv = self.values(args)?;
        let closure = self.to_ptr(closure)?;
        // `Closure::code` is the first word of the closure.
        let code = self.load_ptr(closure)?;
        let call_args = [closure.into(), self.int(args.len() as u64).into(), argv.into()];
        let result = self.b.build_indirect_call(self.code_ty, code, &call_args, "result")?;
        self.check(result.try_as_basic_value().unwrap_basic().into_struct_value())
    }

    /// The cases of a function as they will be once the definition being compiled has run,
    /// the stamp the function will then carry, and whether it will have just one case.
    fn cases_of(&self, generic: &'static Generic) -> (Vec<&'static Case>, u64, bool) {
        let state = generic.state();
        let (mut cases, mut stamp) = (state.cases.clone(), state.stamp);
        if let Some(pending) = self.pending.filter(|p| std::ptr::eq(p.owner, generic)) {
            match cases.iter().position(|c| !c.variadic && crate::types::same_params(&pending.params, &c.params)) {
                _ if pending.replaces => cases = vec![pending],
                Some(i) => cases[i] = pending,
                None => cases.push(pending),
            }
            stamp = pending.predicted.1;
        }
        let single = cases.len() == 1 && !generic.operator;
        (cases, stamp, single)
    }

    /// Call the global `name` of the module `home`.
    fn call_global(&mut self, home: &str, name: &str, args: &[TV<'c>], arg_pos: &[Pos], pos: Pos) -> R<TV<'c>> {
        let (strukt, generic) = self.globals.get(home, name).map_or((None, None), |g| (g.strukt, g.generic));
        if let Some(def) = strukt {
            return self.construct(def, args, arg_pos, pos);
        }
        // A built-in on values of known types: inline code, or at least a result of a known type.
        if home == PRELUDE {
            if let Some(inline) = self.intrinsic(name, args, pos)? {
                return Ok(inline);
            }
            let types: Vec<Ty> = args.iter().map(|a| a.ty).collect();
            if let Some(ty) = gfx::result_type(name, &types) {
                let f = self.read_global(home, name, pos)?;
                let result = any(self.generic_call(f, args, pos)?);
                return Ok(TV { ty, v: self.coerce(result, ty, &format!("the result of `{name}`"), pos)? });
            }
        }
        if let Some(generic) = generic {
            let (cases, stamp, single) = self.cases_of(generic);
            let right_count: Vec<&'static Case> = cases.iter().copied().filter(|c| c.variadic || c.params.len() == args.len()).collect();
            // With one candidate, the call is compiled for it, and a wrong argument is reported in its terms.
            let chosen = match right_count[..] {
                [only] => Some(only),
                _ => match choose(&cases, args.len(), |param, i| param.fit_ty(args[i].ty)) {
                    Choice::One(case) => Some(case),
                    _ => None,
                },
            };
            if let Some(case) = chosen.filter(|c| c.signature != 0 && stamp != 0 && !c.variadic) {
                return self.typed_call(home, name, case, stamp, single, args, arg_pos, pos);
            }
        }
        let f = self.read_global(home, name, pos)?;
        Ok(any(self.generic_call(f, args, pos)?))
    }

    /// Call one case of a global function by its typed entry, if the function
    /// still has the definitions it had when this code was compiled.
    #[allow(clippy::too_many_arguments)]
    fn typed_call(&mut self, home: &str, name: &str, case: &'static Case, stamp: u64, single: bool, args: &[TV<'c>], arg_pos: &[Pos], pos: Pos) -> R<TV<'c>> {
        let f = self.read_global(home, name, pos)?;
        self.mark(pos)?;
        let [tag, bits] = self.words(f)?;
        let is_fn = self.b.build_int_compare(IntPredicate::EQ, tag, self.int(value::FN), "is_fn")?;
        let ret = case.ret;
        // A copy of the function's code, called directly, which LLVM may inline.
        let copy = if single { self.inline_copy(case) } else { None };
        let sealed = self.sealed_with(case);
        let result = self.raise_or(is_fn, rt::rhom_not_callable as *const () as usize, &[tag, bits, self.loc(pos)], ret, |cg| {
            let named = cg.to_ptr(bits)?;
            let current = cg.b.build_load(cg.i64t, cg.word(named, 5)?, "stamp")?.into_int_value();
            let same = cg.b.build_int_compare(IntPredicate::EQ, current, cg.int(stamp), "same_stamp")?;
            let (fast, slow, end) = (cg.block("typed"), cg.block("generic"), cg.block("end"));
            let mut incoming = Vec::new();
            match copy {
                Some((copy, expected)) => {
                    // The copy is right while the name holds the function it was made from.
                    // In a sealed module that is so until the module is loaded again.
                    let inline = cg.block("inline");
                    if sealed {
                        cg.b.build_unconditional_branch(inline)?;
                    } else {
                        let same_fn = cg.b.build_int_compare(IntPredicate::EQ, bits, cg.int(expected), "same_fn")?;
                        let check = cg.block("check_stamp");
                        cg.b.build_conditional_branch(same_fn, inline, check)?;
                        cg.at(check);
                        cg.b.build_conditional_branch(same, fast, slow)?;
                    }
                    cg.at(inline);
                    let mut copy_args: Vec<BasicMetadataValueEnum> = vec![named.into()];
                    for (i, arg) in args.iter().enumerate() {
                        copy_args.push(cg.coerce(*arg, case.params[i], &format!("argument {} of `{name}`", i + 1), arg_pos[i])?.into());
                    }
                    let outcome = cg.b.build_call(copy, &copy_args, "outcome")?.try_as_basic_value().unwrap_basic().into_struct_value();
                    let failed = cg.b.build_extract_value(outcome, 0, "failed")?.into_int_value();
                    cg.unwind_if_not(cg.b.build_not(failed, "fine")?)?;
                    incoming.push((cg.b.build_extract_value(outcome, 1, "result")?, cg.here()));
                    cg.b.build_unconditional_branch(end)?;
                }
                None => {
                    cg.b.build_conditional_branch(same, fast, slow)?;
                }
            }

            cg.at(fast);
            // With one case the name's cell holds the function itself. With several it
            // holds the dispatcher, and the case's own cell holds the function.
            let closure = if single {
                named
            } else {
                let cell = cg.load_ptr(cg.to_ptr(cg.addr(case.cell))?)?;
                if let Some(load) = cell.as_instruction_value() {
                    let _ = load.set_atomic_ordering(AtomicOrdering::Acquire);
                }
                cg.to_ptr(cg.bits(cg.load_any(cell)?)?)?
            };
            let mut typed_args: Vec<BasicMetadataValueEnum> = vec![closure.into()];
            for (i, arg) in args.iter().enumerate() {
                typed_args.push(cg.coerce(*arg, case.params[i], &format!("argument {} of `{name}`", i + 1), arg_pos[i])?.into());
            }
            let entry = cg.load_ptr(cg.word(closure, 4)?)?;
            let outcome = cg.b.build_indirect_call(cg.typed_entry(&case.params, ret), entry, &typed_args, "outcome")?;
            let outcome = outcome.try_as_basic_value().unwrap_basic().into_struct_value();
            let failed = cg.b.build_extract_value(outcome, 0, "failed")?.into_int_value();
            cg.unwind_if_not(cg.b.build_not(failed, "fine")?)?;
            let fast_result = cg.b.build_extract_value(outcome, 1, "result")?;
            let fast_end = cg.here();
            cg.b.build_unconditional_branch(end)?;

            cg.at(slow);
            let result = cg.invoke(bits, args)?;
            let slow_result = cg.coerce(any(result), ret, &format!("the result of `{name}`"), pos)?;
            let slow_end = cg.here();
            cg.b.build_unconditional_branch(end)?;

            cg.at(end);
            let phi = cg.b.build_phi(cg.lty(ret), "result")?;
            phi.add_incoming(&[(&fast_result, fast_end), (&slow_result, slow_end)]);
            for (v, block) in &incoming {
                phi.add_incoming(&[(v, *block)]);
            }
            Ok(phi.as_basic_value())
        })?;
        Ok(TV { ty: ret, v: result })
    }

    /// Whether a call to `case` is between functions of one sealed module.
    fn sealed_with(&self, case: &Case) -> bool {
        case.written.as_ref().is_some_and(|w| w.1 == self.home) && self.globals.modules.get(&self.home).is_some_and(|m| m.sealed)
    }

    /// A copy of a function's typed entry in the code being compiled, and the
    /// function value its name holds now, if the function is small enough to be
    /// worth inlining and is not the one being defined.
    fn inline_copy(&mut self, case: &'static Case) -> Option<(FunctionValue<'c>, u64)> {
        let (def, home) = case.written.as_deref()?;
        let held = case.owner.global.get().filter(|v| v.tag == value::FN)?;
        let owner = case.owner as *const Generic as usize;
        if self.copying.len() >= 2 || self.copying.contains(&owner) || case.owner.operator || self.pending.is_some_and(|p| std::ptr::eq(p.owner, case.owner)) {
            return None;
        }
        if let Some(copy) = self.copies.get(&(case as *const Case as usize)) {
            return Some((*copy, held.bits));
        }
        let limit = if self.sealed_with(case) { 400 } else { 150 };
        if size(&def.body, limit) >= limit {
            return None;
        }
        let shown = format!("`{}`", case.owner.name);
        let symbol = format!("rhom_copy_{}_{}", self.form_id, self.next_fn);
        self.next_fn += 1;
        let (back, frames) = (self.here(), self.frames.len());
        // Positions in the copy are in the callee's source text.
        // A copy keeps its locals as its own module does: not at all if that is sealed.
        let locals = self.locals && !self.globals.modules.get(home).is_some_and(|m| m.sealed);
        let saved = (std::mem::replace(&mut self.home, home.clone()), self.again.replace(case.owner.global), std::mem::replace(&mut self.source, case.source), std::mem::replace(&mut self.locals, locals));
        self.copying.push(owner);
        let made = self.function(&symbol, &shown, &def.params, &case.params, case.ret, &def.body, &[], false);
        self.copying.pop();
        (self.home, self.again, self.source, self.locals) = saved;
        match made {
            Ok((generic, typed)) => {
                generic.set_linkage(inkwell::module::Linkage::Internal);
                typed.set_linkage(inkwell::module::Linkage::Internal);
                self.copies.insert(case as *const Case as usize, typed);
                self.inlined.borrow_mut().push((case.owner.global, held.bits));
                Some((typed, held.bits))
            }
            // A copy that does not compile here is not made; the call goes through the name.
            Err(_) => {
                self.frames.truncate(frames);
                for name in [format!("{symbol}_typed"), symbol] {
                    if let Some(f) = self.module.get_function(&name) {
                        unsafe { f.delete() };
                    }
                }
                self.at(back);
                None
            }
        }
    }

    /// What the program has defined for an operator and operands of these types, if the types decide it.
    fn user_operator(&mut self, op: &str, args: &[TV<'c>], pos: Pos) -> R<Option<TV<'c>>> {
        let Some(generic) = self.globals.get(PRELUDE, op).and_then(|g| g.generic) else { return Ok(None) };
        let (cases, stamp, _) = self.cases_of(generic);
        match choose(&cases, args.len(), |param, i| param.fit_ty(args[i].ty)) {
            Choice::One(case) if case.signature != 0 && stamp != 0 => {
                Ok(Some(self.typed_call(PRELUDE, op, case, stamp, false, args, &vec![pos; args.len()], pos)?))
            }
            _ => Ok(None),
        }
    }

    // Structs

    /// `Point(1, 2)` where `Point` is known to be a struct.
    fn construct(&mut self, def: &'static StructDef, args: &[TV<'c>], arg_pos: &[Pos], pos: Pos) -> R<TV<'c>> {
        self.uses(Ty::Struct(def));
        if args.len() != def.fields.len() {
            let mut d = Diagnostic::new(rt::wrong_field_count(def, args.len()), pos);
            d.note = Some(format!("`{}` is defined as `{}`", def.name, def.heading()));
            return Err(d);
        }
        let array = self.array(args.len(), "fields")?;
        for (i, (name, ty)) in def.fields.iter().enumerate() {
            let v = self.coerce(args[i], *ty, &format!("field `{name}` of `{}`", def.name), arg_pos[i])?;
            let slot = self.item(array, i)?;
            if ty.inline() {
                // The floats go in the field's own 16 bytes, as `Value::slot` puts them.
                self.b.build_store(slot, self.value_ty.const_zero())?;
                self.b.build_store(slot, v)?;
            } else {
                self.b.build_store(slot, self.boxed(TV { ty: *ty, v })?)?;
            }
        }
        let made = self.rt(rt::rhom_struct as *const () as usize, &[self.addr(def), self.to_int(array)?])?;
        Ok(TV { ty: Ty::Struct(def), v: self.bits(made)?.into() })
    }

    /// A call with named values, or one to a struct that leaves fields to
    /// their defaults: `Rect(1, 2, w: 3)`. `None` for any other call.
    fn make_struct(&mut self, callee: &Expr, args: &[Expr], pos: Pos) -> R<Option<TV<'c>>> {
        let named = args.iter().any(|a| matches!(a.kind, ExprKind::Named { .. }));
        // The struct, if the name is known to be one now.
        let def = match &callee.kind {
            ExprKind::Name(name) if self.lookup(name).is_none() => {
                let home = self.globals.home_of(&self.home, name);
                self.globals.get(&home, name).filter(|g| g.declared).and_then(|g| g.strukt)
            }
            ExprKind::Field { object, name } => match &object.kind {
                ExprKind::Name(q) => match self.qualifier(q) {
                    Some(module) => {
                        self.globals.check_export(if q.starts_with('%') { &module } else { &self.home }, &module, name, callee.pos)?;
                        let module = self.globals.qualified(&module, name);
                        self.globals.get(&module, name).filter(|g| g.declared).and_then(|g| g.strukt)
                    }
                    None => None,
                },
                _ => None,
            },
            _ => None,
        };
        if let Some(def) = def {
            self.uses(Ty::Struct(def));
        }
        // `x.f(n: 1)` is `f(x, n: 1)`, which comes here again as that.
        if def.is_none() && matches!(&callee.kind, ExprKind::Field { object, .. } if !matches!(&object.kind, ExprKind::Name(q) if self.qualifier(q).is_some())) {
            return Ok(None);
        }
        // A function with defaults that is given fewer values than it has parameters.
        let function = match &callee.kind {
            ExprKind::Name(name) if self.lookup(name).is_none() => {
                let home = self.globals.home_of(&self.home, name);
                self.globals.get(&home, name).and_then(|g| g.generic)
            }
            ExprKind::Field { object, name } => match &object.kind {
                ExprKind::Name(q) => self.qualifier(q).and_then(|module| {
                    let module = self.globals.qualified(&module, name);
                    self.globals.get(&module, name).and_then(|g| g.generic)
                }),
                _ => None,
            },
            _ => None,
        };
        let short = function.is_some_and(|generic| {
            let (cases, _, _) = self.cases_of(generic);
            matches!(&cases[..], [case] if case.has_defaults() && args.len() < case.params.len())
        });
        if !named && !short && !def.is_some_and(|d| args.len() < d.fields.len() || d.enumeration || d.unit()) {
            return Ok(None);
        }
        if let Some(def) = def.filter(|d| d.enumeration) {
            let (msg, hint) = rt::enum_made(def);
            return Err(Diagnostic::new(msg, pos).hint(hint));
        }
        let names: Vec<Option<String>> = args.iter().map(|a| match &a.kind { ExprKind::Named { name, .. } => Some(name.clone()), _ => None }).collect();
        let unnamed = names.iter().take_while(|n| n.is_none()).count();
        if let Some(late) = args[unnamed..].iter().find(|a| !matches!(a.kind, ExprKind::Named { .. })) {
            return Err(Diagnostic::new(rt::UNNAMED_AFTER_NAMED.0, late.pos).hint(rt::UNNAMED_AFTER_NAMED.1));
        }
        let value_of = |a: &Expr| match &a.kind { ExprKind::Named { value, .. } => (**value).clone(), _ => a.clone() };
        let Some(def) = def else {
            // What the name holds is found when the code runs.
            let f = self.expr(callee)?;
            let f = self.boxed(f)?;
            let mut values = Vec::new();
            for a in args {
                values.push(self.expr(&value_of(a))?);
            }
            let argv = self.values(&values)?;
            let [tag, bits] = self.words(f)?;
            let names: &'static Vec<Option<String>> = Box::leak(Box::new(names));
            self.mark(pos)?;
            let made = self.rt(rt::rhom_make_named as *const () as usize, &[tag, bits, self.addr(names), self.to_int(argv)?, self.loc(pos)])?;
            return Ok(Some(any(self.check(made)?)));
        };
        let with_note = |mut d: Diagnostic| {
            d.note = Some(format!("`{}` is defined as `{}`", def.name, def.heading()));
            d
        };
        if unnamed > def.fields.len() {
            return Err(with_note(Diagnostic::new(rt::wrong_field_count(def, unnamed), pos)));
        }
        // The values are worked out in the order they are written.
        let mut given: Vec<Option<(TV<'c>, Pos)>> = vec![None; def.fields.len()];
        for (i, (a, name)) in args.iter().zip(&names).enumerate() {
            let index = match name {
                None => i,
                Some(name) => def.field(name).ok_or_else(|| {
                    let (msg, hint) = rt::no_field(def, name);
                    Diagnostic::new(msg, a.pos).hint(hint)
                })?,
            };
            if given[index].is_some() {
                let (msg, hint) = rt::given_twice(def, index);
                return Err(Diagnostic::new(msg, a.pos).hint(hint));
            }
            let value = value_of(a);
            given[index] = Some((self.expr(&value)?, value.pos));
        }
        let defaults = def.defaults();
        let missing: Vec<usize> = (0..given.len()).filter(|i| given[*i].is_none() && defaults[*i].is_none()).collect();
        if !missing.is_empty() {
            let (msg, hint) = rt::needs_values(def, &missing);
            return Err(with_note(Diagnostic::new(msg, pos).hint(hint)));
        }
        let (mut values, mut places) = (Vec::new(), Vec::new());
        for (i, slot) in given.into_iter().enumerate() {
            let (v, at) = match slot {
                Some(found) => found,
                None => {
                    self.mark(pos)?;
                    let v = self.rt(rt::rhom_default as *const () as usize, &[self.addr(def), self.int(i as u64)])?;
                    (any(self.check(v)?), pos)
                }
            };
            values.push(v);
            places.push(at);
        }
        self.construct(def, &values, &places, pos).map(Some)
    }

    /// `object.name`
    fn field(&mut self, object: TV<'c>, name: &str, pos: Pos) -> R<TV<'c>> {
        // `.ptr` and `.bytes`, for C: the runtime knows where the elements are.
        // A vector or matrix in a local is first copied to the heap, where it has an address.
        let object = match object.ty {
            Ty::Array(_) | Ty::Image | Ty::Vec(_) | Ty::Quat | Ty::Mat(_) if matches!(name, "ptr" | "bytes") => any(self.boxed(object)?),
            _ => object,
        };
        let object = self.not_none(object, name, pos)?;
        // Which kind an enum is, and so what fields it has, is found when the code runs.
        let object = match object.ty {
            Ty::Struct(def) if def.enumeration => any(self.boxed(object)?),
            _ => object,
        };
        match object.ty {
            Ty::Struct(def) => {
                self.uses(object.ty);
                let Some(index) = def.field(name) else {
                    let (msg, hint) = rt::no_field(def, name);
                    return Err(Diagnostic::new(msg, pos).hint(hint));
                };
                let ty = def.fields[index].1;
                let fields = self.load_ptr(self.word(self.to_ptr(object.v.into_int_value())?, 1)?)?;
                if ty.inline() {
                    return Ok(TV { ty, v: self.load_floats(self.item(fields, index)?, ty)? });
                }
                let v = self.load_any(self.item(fields, index)?)?;
                Ok(TV { ty, v: self.unboxed(v, ty)? })
            }
            Ty::Any => {
                let [tag, bits] = self.words(object.v.into_struct_value())?;
                let v = self.rt(rt::rhom_field as *const () as usize, &[tag, bits, self.text(name), self.loc(pos)])?;
                Ok(any(self.check(v)?))
            }
            Ty::Vec(_) | Ty::Quat => self.swizzle(object, name, pos),
            Ty::Str if matches!(name, "len" | "chars") => {
                let helper = if name == "len" { crate::text::rhom_str_len as *const () as usize } else { crate::text::rhom_str_chars as *const () as usize };
                let n = self.rt(helper, &[object.v.into_int_value()])?;
                Ok(TV { ty: Ty::Int, v: self.bits(n)?.into() })
            }
            Ty::Map(_) => {
                let [tag, bits] = self.words(self.boxed(object)?)?;
                let v = self.check(self.rt(rt::rhom_field as *const () as usize, &[tag, bits, self.text(name), self.loc(pos)])?)?;
                Ok(match name {
                    "len" => TV { ty: Ty::Int, v: self.bits(v)?.into() },
                    _ => any(v),
                })
            }
            Ty::Array(_) | Ty::Image => {
                let word = match (object.ty, name) {
                    (Ty::Array(_), "len") | (Ty::Image, "height") => 1,
                    (Ty::Image, "width") => 0,
                    _ => {
                        let (msg, hint) = gfx::no_member(object.ty.kind(), name);
                        return Err(Diagnostic::new(msg, pos).hint(hint));
                    }
                };
                let at = self.word(self.to_ptr(object.v.into_int_value())?, word)?;
                Ok(TV { ty: Ty::Int, v: self.b.build_load(self.i64t, at, name)? })
            }
            other => {
                let (msg, hint) = rt::no_fields(other.kind(), name);
                Err(Diagnostic::new(msg, pos).hint(hint))
            }
        }
    }

    /// A `Node?` whose field is read, as a `Node`, or the error that it is none.
    fn not_none(&self, object: TV<'c>, name: &str, pos: Pos) -> R<TV<'c>> {
        let Ty::Maybe(def) = object.ty else { return Ok(object) };
        let bits = object.v.into_int_value();
        let fine = self.b.build_int_compare(IntPredicate::NE, bits, self.int(0), "not_none")?;
        let args = [self.text(name), self.addr(def), self.loc(pos)];
        let ty = Ty::Struct(def);
        let v = self.raise_or(fine, rt::rhom_none_field as *const () as usize, &args, ty, |_| Ok(bits.into()))?;
        Ok(TV { ty, v })
    }

    /// A copy of a struct with one field given a new value.
    fn with_field(&mut self, object: TV<'c>, name: &str, v: TV<'c>, value_pos: Pos, pos: Pos) -> R<TV<'c>> {
        let object = self.not_none(object, name, pos)?;
        if let Ty::Struct(def) = object.ty {
            if def.enumeration {
                let changed = self.with_field(any(self.boxed(object)?), name, v, value_pos, pos)?;
                let v = self.coerce(changed, object.ty, "the changed value", pos)?;
                return Ok(TV { ty: object.ty, v });
            }
        }
        match object.ty {
            Ty::Struct(def) => {
                self.uses(object.ty);
                let Some(index) = def.field(name) else {
                    let (msg, hint) = rt::no_field(def, name);
                    return Err(Diagnostic::new(msg, pos).hint(hint));
                };
                let ty = def.fields[index].1;
                let v = self.coerce(v, ty, &format!("field `{name}` of `{}`", def.name), value_pos)?;
                let [tag, bits] = self.words(self.boxed(TV { ty, v })?)?;
                let made = self.rt(rt::rhom_with as *const () as usize, &[object.v.into_int_value(), self.int(index as u64), tag, bits])?;
                Ok(TV { ty: object.ty, v: self.bits(made)?.into() })
            }
            Ty::Any => {
                let [o_tag, o_bits] = self.words(object.v.into_struct_value())?;
                let [tag, bits] = self.words(self.boxed(v)?)?;
                let made = self.rt(rt::rhom_with_named as *const () as usize, &[o_tag, o_bits, self.text(name), tag, bits, self.loc(pos)])?;
                Ok(any(self.check(made)?))
            }
            Ty::Vec(_) | Ty::Quat => self.with_swizzle(object, name, v, value_pos, pos),
            other => {
                let (msg, hint) = rt::no_fields(other.kind(), name);
                Err(Diagnostic::new(msg, pos).hint(hint))
            }
        }
    }

    // Assignment

    /// Check, before anything runs, that the variable an assignment changes can be changed.
    fn assignable(&self, target: &Expr, pos: Pos) -> R<()> {
        let mut root = target;
        loop {
            match &root.kind {
                ExprKind::Field { object, .. } => root = object,
                // What `a[i] = v` does is up to the definition of `[]=`.
                ExprKind::Index { .. } => return Ok(()),
                _ => break,
            }
        }
        let ExprKind::Name(name) = &root.kind else {
            return Err(Diagnostic::new("only a variable can be assigned to", root.pos).hint("the left of `=` must start with a name declared with `var`"));
        };
        let fixed = || {
            Diagnostic::new(format!("`{name}` was declared with `let`, so its value cannot be changed"), pos)
                .hint(format!("declare it with `var {name} = ...` if it needs to change"))
        };
        match self.lookup(name) {
            Some(local) if local.mutable => Ok(()),
            Some(_) => Err(fixed()),
            None if self.qualifier(name).is_some() => {
                let module = self.qualifier(name).unwrap();
                Err(Diagnostic::new(format!("`{name}.` names something in the module `{module}`, and only that module can assign to its variables"), pos)
                    .hint(format!("call a function of `{module}` that changes it")))
            }
            None => {
                let home = self.globals.home_of(&self.home, name);
                match self.globals.get(&home, name) {
                    Some(info) if info.mutable && home == self.home => Ok(()),
                    Some(info) if info.mutable => Err(Diagnostic::new(format!("`{name}` belongs to the module `{home}`, and only that module can assign to it"), pos)
                        .hint(format!("call a function of `{home}` that changes it"))),
                    Some(info) if info.global.get().is_some() => Err(fixed()),
                    _ => {
                        let visible = self.globals.visible(&self.home);
                        let frame = self.frames.last().unwrap();
                        let names = frame.scopes.iter().flat_map(|s| s.keys()).chain(&visible).map(String::as_str);
                        let hint = match nearest(name, names) {
                            Some(near) => format!("did you mean `{near}`?"),
                            None => format!("declare it first: `var {name} = ...`"),
                        };
                        Err(Diagnostic::new(format!("`{name}` is not defined, so it cannot be assigned"), pos).hint(hint))
                    }
                }
            }
        }
    }

    /// Store a value in the place an assignment names. A struct is a value:
    /// `p.x = v` gives the variable `p` a copy of the struct with `x` changed.
    fn assign(&mut self, target: &Expr, v: TV<'c>, value_pos: Pos, pos: Pos) -> R<()> {
        match &target.kind {
            ExprKind::Name(name) => match self.lookup(name) {
                Some(local) => {
                    // A `var` typed by its first value says so, and where, after a line break (see `rt::expected`).
                    let what = match local.first {
                        Some(first) => format!("`{name}`\n{}", first.line),
                        None => format!("`{name}`"),
                    };
                    let v = self.coerce(v, local.ty, &what, value_pos)?;
                    self.write_local(local, v)
                }
                None => {
                    let home = self.home.clone();
                    let info = self.globals.info(&home, name);
                    let global = info.global;
                    // A `var x: int` at the top level keeps its type, as a local does.
                    // A value that can never fit is an error now; the rest is checked when
                    // it runs, against the type the name has then.
                    if let Some(ty) = info.ty.filter(|_| !v.ty.tagged()) {
                        if matches!(ty.fit_ty(v.ty), crate::types::Fit::No) {
                            let (msg, hint) = rt::expected(&format!("`{name}`"), ty.kind(), v.ty.kind());
                            let d = Diagnostic::new(msg, value_pos);
                            return Err(match hint {
                                Some(hint) => d.hint(hint),
                                None => d,
                            });
                        }
                    }
                    let [tag, bits] = self.words(self.boxed(v)?)?;
                    self.mark(pos)?;
                    self.check(self.rt(rt::rhom_global_assign as *const () as usize, &[self.addr(global), tag, bits, self.loc(value_pos)])?)?;
                    Ok(())
                }
            },
            ExprKind::Field { object, name } => {
                let whole = self.expr(object)?;
                let changed = self.with_field(whole, name, v, value_pos, target.pos)?;
                self.assign(object, changed, value_pos, pos)
            }
            ExprKind::Index { args, .. } if is_slice(args) => {
                Err(Diagnostic::new("a slice cannot be assigned to", args[0].pos).hint("a slice is a new array or str; assign to one element, `a[i] = v`, or build the array you want"))
            }
            ExprKind::Index { object, args } => {
                let whole = self.expr(object)?;
                let indices = self.exprs(args)?;
                if self.index_assign(object, whole, args, &indices, v, value_pos, pos)? {
                    return Ok(());
                }
                let mut all = vec![whole];
                all.extend(indices);
                all.push(v);
                let mut places = vec![object.pos];
                places.extend(args.iter().map(|a| a.pos));
                places.push(value_pos);
                self.call_global(PRELUDE, "[]=", &all, &places, target.pos)?;
                Ok(())
            }
            _ => Err(Diagnostic::new("only a variable can be assigned to", target.pos)),
        }
    }

    // Patterns

    /// Test a value against a pattern and bind its names. On a mismatch control goes to `fail`.
    /// `declared` is the type annotation of a `let` or `var`, which applies to a single name.
    #[allow(clippy::too_many_arguments)]
    fn pattern(&mut self, pat: &Pattern, tv: TV<'c>, fail: BasicBlock<'c>, mutable: bool, global: bool, declared: Option<Ty>, pos: Pos) -> R<()> {
        match pat {
            Pattern::Wildcard => {}
            Pattern::Bind(name) if global => {
                let checked = match declared {
                    Some(ty) => TV { ty, v: self.coerce(tv, ty, &format!("`{name}`"), pos)? },
                    None => tv,
                };
                let (home, public) = (self.home.clone(), self.public);
                let info = self.globals.info(&home, name);
                info.declared = true;
                info.mutable = mutable;
                info.ty = declared.filter(|_| mutable);
                info.global.declare(info.ty);
                info.public = public;
                info.generic = None;
                info.strukt = None;
                let global = info.global;
                self.write_global(global, self.boxed(checked)?)?;
            }
            Pattern::Bind(name) if !global && self.lookup(name).is_none() && self.gone_kind(name).is_some() => {
                return Err(self.gone_error(name, pos));
            }
            // A kind of an enum with no fields, such as `Empty`, is a value to compare with.
            Pattern::Bind(name) if self.unit_named(name).is_some() => {
                let def = self.unit_named(name).unwrap();
                self.struct_pattern(def, &[], tv, fail, mutable, global, pos)?;
            }
            Pattern::Bind(name) => {
                // A `let` or a `var` takes the type of its value, unless one is declared.
                // A `var` keeps that type: what is assigned to it later must fit it.
                let ty = declared.unwrap_or(tv.ty);
                let v = self.coerce(tv, ty, &format!("`{name}`"), pos)?;
                self.declare(name, TV { ty, v }, mutable)?;
                if mutable && declared.is_none() && ty != Ty::Any {
                    if let Some(local) = self.frame().scopes.last_mut().unwrap().get_mut(name.as_str()) {
                        local.first = Some(pos);
                    }
                }
            }
            Pattern::Literal(lit) => {
                let want = self.expr(lit)?;
                let op = BINARY_OPS.iter().position(|o| *o == "==").unwrap() as u64;
                let [a_tag, a_bits] = self.words(self.boxed(tv)?)?;
                let [b_tag, b_bits] = self.words(self.boxed(want)?)?;
                let same = self.check(self.rt(rt::rhom_binary as *const () as usize, &[self.int(op << 56), a_tag, a_bits, b_tag, b_bits])?)?;
                let matched = self.b.build_int_compare(IntPredicate::NE, self.bits(same)?, self.int(0), "matched")?;
                let ok = self.block("matched");
                self.b.build_conditional_branch(matched, ok, fail)?;
                self.at(ok);
            }
            Pattern::Struct(name, parts) => {
                let Some(def) = self.struct_named(name, pos)? else {
                    if self.gone_kind(name).is_some() {
                        return Err(self.gone_error(name, pos));
                    }
                    let d = Diagnostic::new(format!("`{name}` is not a struct or a kind of an enum"), pos);
                    return Err(d.hint("a pattern with brackets names a struct or a kind of an enum, as in `Circle(r) => ...`"));
                };
                self.struct_pattern(def, parts, tv, fail, mutable, global, pos)?;
            }
            Pattern::Tuple(parts) => {
                let [tag, bits] = self.words(self.boxed(tv)?)?;
                let found = self.rt(rt::rhom_tuple_items as *const () as usize, &[tag, bits, self.int(parts.len() as u64)])?;
                let items = self.bits(found)?;
                let matched = self.b.build_int_compare(IntPredicate::NE, items, self.int(0), "is_tuple")?;
                let ok = self.block("matched");
                self.b.build_conditional_branch(matched, ok, fail)?;
                self.at(ok);
                let base = self.to_ptr(items)?;
                for (i, part) in parts.iter().enumerate() {
                    let item = any(self.load_any(self.item(base, i)?)?);
                    self.pattern(part, item, fail, mutable, global, None, pos)?;
                }
            }
        }
        Ok(())
    }

    /// The enum that had `name` as a kind before it was defined again without it.
    fn gone_kind(&self, name: &str) -> Option<&'static StructDef> {
        let home = self.globals.home_of(&self.home, name);
        self.globals.gone_kind(&home, name)
    }

    /// The error for a pattern that names a kind its enum no longer has.
    fn gone_error(&self, name: &str, pos: Pos) -> Diagnostic {
        let def = self.gone_kind(name).unwrap();
        let (_, kinds) = rt::enum_made(def);
        Diagnostic::new(format!("`{name}` is no longer a kind of `{}`: the enum was defined again without it", def.name), pos)
            .hint(format!("{}; a value made before keeps its old kind and fits none of them, so end with `_ => ...` to take it", kinds.replace("make one of them", "match the kinds it has now")))
    }

    /// The kind of an enum with no fields that a name in a pattern means, if it means one.
    fn unit_named(&self, name: &str) -> Option<&'static StructDef> {
        if self.lookup(name).is_some() {
            return None;
        }
        let home = self.globals.home_of(&self.home, name);
        let def = self.globals.get(&home, name).filter(|g| g.declared).and_then(|g| g.strukt).filter(|d| d.unit());
        if let Some(def) = def {
            self.uses(Ty::Struct(def));
        }
        def
    }

    /// `Circle(r)`: whether the value is a `Circle`, and then patterns for its first fields.
    #[allow(clippy::too_many_arguments)]
    fn struct_pattern(&mut self, def: &'static StructDef, parts: &[Pattern], tv: TV<'c>, fail: BasicBlock<'c>, mutable: bool, global: bool, pos: Pos) -> R<()> {
        self.uses(Ty::Struct(def));
        if def.enumeration {
            let (_, kinds) = rt::enum_made(def);
            return Err(Diagnostic::new(format!("`{}` is the enum itself, and a pattern names one of its kinds", def.name), pos).hint(kinds.replace("make one of them", "write one of them")));
        }
        if parts.len() > def.fields.len() {
            let fields = match def.fields.len() {
                0 => "no fields".to_string(),
                1 => "1 field".to_string(),
                n => format!("{n} fields"),
            };
            let mut d = Diagnostic::new(format!("`{}` has {fields}, but this pattern has {} parts", def.name, parts.len()), pos)
                .hint("give a pattern for each field, in order; leave the last ones out, or write `_` for one you do not need");
            d.note = Some(format!("`{}` is defined as `{}`", def.name, def.heading()));
            return Err(d);
        }
        let [tag, bits] = self.words(self.boxed(tv)?)?;
        let answer = self.rt(rt::rhom_instance as *const () as usize, &[tag, bits, self.addr(def)])?;
        let is = self.b.build_int_compare(IntPredicate::NE, self.bits(answer)?, self.int(0), "is")?;
        let ok = self.block("matched");
        self.b.build_conditional_branch(is, ok, fail)?;
        self.at(ok);
        let whole = TV { ty: Ty::Struct(def), v: bits.into() };
        for (i, part) in parts.iter().enumerate() {
            let field = self.field(whole, &def.fields[i].0, pos)?;
            self.pattern(part, field, fail, mutable, global, None, pos)?;
        }
        Ok(())
    }

    /// `try body catch name { handler }`. The thread counts the `try`s it is
    /// inside, so that an error in one does not stop at the break prompt.
    fn try_catch(&mut self, body: &Expr, name: Option<&str>, handler: Option<&Expr>) -> R<TV<'c>> {
        let before = self.alloca(self.i64t, "tries_before")?;
        let begun = self.rt(rt::rhom_try_begin as *const () as usize, &[])?;
        self.b.build_store(before, self.bits(begun)?)?;
        let catch = self.block("catch");
        let loops = self.frame().loops.len();
        self.frame().catches.push(Catch { block: catch, before, loops });
        let done = self.expr(body);
        self.frame().catches.pop();
        let value = done?;
        let count = self.b.build_load(self.i64t, before, "before")?.into_int_value();
        self.rt(rt::rhom_try_end as *const () as usize, &[count])?;
        let value_end = self.here();

        self.at(catch);
        let count = self.b.build_load(self.i64t, before, "before")?.into_int_value();
        // An interrupt is not caught: then this goes on to the `try` outside, or leaves the function.
        let caught = self.check(self.rt(rt::rhom_try_caught as *const () as usize, &[count])?)?;
        let error = TV { ty: Ty::Struct(rt::error_def()), v: self.bits(caught)?.into() };
        self.root(error)?;
        let instead = match handler {
            Some(handler) => {
                self.frame().scopes.push(HashMap::new());
                let declared = match name {
                    Some(name) => self.declare(name, error, false),
                    None => Ok(()),
                };
                let done = declared.and_then(|_| self.expr(handler));
                self.frame().scopes.pop();
                done?
            }
            None => error,
        };
        let instead_end = self.here();
        let end = self.block("end");
        self.merge(vec![(value, value_end), (instead, instead_end)], end)
    }

    /// Before `return`, `break` or `continue`: leave the `try`s begun inside
    /// the code that is left, which is the function, or the loops after the first `loops`.
    fn leave_tries(&self, loops: usize) -> R<()> {
        let catches = &self.frames.last().unwrap().catches;
        if let Some(outer) = catches.iter().find(|c| c.loops >= loops) {
            let count = self.b.build_load(self.i64t, outer.before, "before")?.into_int_value();
            self.rt(rt::rhom_try_end as *const () as usize, &[count])?;
        }
        Ok(())
    }

    /// A `match` on an enum must handle each of its kinds, or end with an arm that takes anything.
    fn exhaustive(&self, subject: Ty, arms: &[(Pattern, Expr)], pos: Pos) -> R<()> {
        let anything = |p: &Pattern| matches!(p, Pattern::Wildcard) || matches!(p, Pattern::Bind(n) if self.unit_named(n).is_none());
        if arms.iter().any(|(p, _)| anything(p)) {
            return Ok(());
        }
        // The kind an arm names, and whether it takes every value of that kind.
        let named = |p: &Pattern| -> Option<(&'static StructDef, bool)> {
            match p {
                Pattern::Struct(name, parts) => self.struct_named(name, pos).ok().flatten().map(|d| (d, parts.iter().all(anything))),
                Pattern::Bind(name) => self.unit_named(name).map(|d| (d, true)),
                _ => None,
            }
        };
        let owner = match subject {
            Ty::Struct(d) | Ty::Maybe(d) if d.enumeration => Some(d),
            // A value known to be one kind need not be matched against the others.
            Ty::Struct(_) | Ty::Maybe(_) => None,
            _ => arms.iter().find_map(|(p, _)| named(p)).and_then(|(d, _)| d.owner.get().copied()),
        };
        let Some(owner) = owner else { return Ok(()) };
        let missing: Vec<&'static StructDef> =
            owner.variants.iter().copied().filter(|k| !arms.iter().any(|(p, _)| named(p).is_some_and(|(d, all)| all && std::ptr::eq(d, *k)))).collect();
        let Some(first) = missing.first() else { return Ok(()) };
        let names: Vec<String> = missing.iter().map(|k| format!("`{}`", k.name)).collect();
        let (list, verb) = match names.split_last() {
            Some((last, [])) => (last.clone(), "is"),
            Some((last, rest)) => (format!("{} and {last}", rest.join(", ")), "are"),
            None => unreachable!(),
        };
        let example = if first.fields.is_empty() {
            first.name.clone()
        } else {
            format!("{}({})", first.name, first.fields.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", "))
        };
        Err(Diagnostic::new(format!("this `match` does not handle every kind of `{}`: {list} {verb} missing", owner.name), pos)
            .hint(format!("add an arm for each, as in `{example} => ...`, or end with `_ => ...` for the rest")))
    }

    /// A `let` or `var`: the pattern must fit, or it is a run-time error.
    fn bind(&mut self, pat: &Pattern, tv: TV<'c>, mutable: bool, global: bool, declared: Option<Ty>, pos: Pos) -> R<()> {
        if declared.is_some() && !matches!(pat, Pattern::Bind(_)) {
            return Err(Diagnostic::new("a type can only be given to a single name", pos)
                .hint("take the type off, or bind the tuple to one name first and take it apart on the next line"));
        }
        let mismatch = self.block("mismatch");
        self.pattern(pat, tv, mismatch, mutable, global, declared, pos)?;
        let resume = self.here();
        self.at(mismatch);
        let [tag, bits] = self.words(self.boxed(tv)?)?;
        self.rt(rt::rhom_no_fit as *const () as usize, &[tag, bits, self.loc(pos)])?;
        self.ret_error()?;
        self.at(resume);
        Ok(())
    }

    // Operators

    /// `x + y`, `x - y` or `x * y` on ints, raising an error if the result does
    /// not fit in 64 bits. `which` is the operation for the message: 0 for `+`,
    /// 1 for `-`, 2 for `*`, 3 for negating y.
    fn checked_int(&self, op: &str, x: IntValue<'c>, y: IntValue<'c>, pos: Pos, which: u64) -> R<IntValue<'c>> {
        let name = match op {
            "+" => "llvm.sadd.with.overflow",
            "-" => "llvm.ssub.with.overflow",
            _ => "llvm.smul.with.overflow",
        };
        let both = self.llvm(name, &[x.into(), y.into()])?.into_struct_value();
        let result = self.b.build_extract_value(both, 0, "result")?.into_int_value();
        let over = self.b.build_extract_value(both, 1, "overflow")?.into_int_value();
        let fine = self.b.build_not(over, "fits")?;
        let at = self.b.build_or(self.loc(pos), self.int(which << 56), "op_at")?;
        Ok(self.raise_or(fine, rt::rhom_int_overflow as *const () as usize, &[x, y, at], Ty::Int, |_| Ok(result.into()))?.into_int_value())
    }

    fn unary(&mut self, op: &'static str, tv: TV<'c>, pos: Pos) -> R<TV<'c>> {
        if let Ty::Struct(_) = tv.ty {
            if let Some(result) = self.user_operator(op, &[tv], pos)? {
                return Ok(result);
            }
        }
        Ok(match (op, tv.ty) {
            ("-", Ty::Int) => TV { ty: Ty::Int, v: self.checked_int("-", self.int(0), tv.v.into_int_value(), pos, 3)?.into() },
            ("-", Ty::Float) => TV { ty: Ty::Float, v: self.b.build_float_neg(tv.v.into_float_value(), "neg")?.into() },
            ("!", Ty::Bool) => TV { ty: Ty::Bool, v: self.b.build_not(tv.v.into_int_value(), "not")?.into() },
            ("-", ty) if ty.floats() > 0 => TV { ty, v: self.b.build_float_neg(tv.v.into_vector_value(), "neg")?.into() },
            // For a struct the definition, if there is one, is found when the code runs.
            (_, Ty::Any | Ty::Struct(_) | Ty::Or(_)) => {
                let code = UNARY_OPS.iter().position(|o| *o == op).unwrap() as u64;
                let [tag, bits] = self.words(self.boxed(tv)?)?;
                self.mark(pos)?;
                let v = self.rt(rt::rhom_unary as *const () as usize, &[self.loc_with(pos, code), tag, bits])?;
                if op == "!" {
                    TV { ty: Ty::Bool, v: self.recover(v, Ty::Bool, "the result of `!`")? }
                } else {
                    any(self.check(v)?)
                }
            }
            (_, known) => {
                let (msg, hint) = rt::no_unary(op, known.kind());
                let d = Diagnostic::new(msg, pos);
                return Err(hint.map_or(d.clone(), |h| d.hint(h)));
            }
        })
    }

    fn binary(&mut self, op: &'static str, a: TV<'c>, b: TV<'c>, pos: Pos) -> R<TV<'c>> {
        let arithmetic = matches!(op, "+" | "-" | "*" | "/" | "%");
        let equality = matches!(op, "==" | "!=");
        let number = |t: Ty| matches!(t, Ty::Int | Ty::Float);

        // An operator on a struct is a function that the program defines.
        let structs = matches!(a.ty, Ty::Struct(_)) || matches!(b.ty, Ty::Struct(_));
        if structs {
            if let Some(result) = self.user_operator(op, &[a, b], pos)? {
                return Ok(result);
            }
        }

        // Vectors, quaternions and matrices: SIMD arithmetic.
        if a.ty.floats() > 0 || b.ty.floats() > 0 {
            if let Some(result) = self.vector_binary(op, a, b, pos)? {
                return Ok(result);
            }
        }

        // Both ints: machine integer arithmetic. It wraps on overflow, as the runtime's does.
        if a.ty == Ty::Int && b.ty == Ty::Int && op != "++" {
            let (x, y) = (a.v.into_int_value(), b.v.into_int_value());
            match op {
                "&" => return Ok(TV { ty: Ty::Int, v: self.b.build_and(x, y, "and")?.into() }),
                "|" => return Ok(TV { ty: Ty::Int, v: self.b.build_or(x, y, "or")?.into() }),
                "^" => return Ok(TV { ty: Ty::Int, v: self.b.build_xor(x, y, "xor")?.into() }),
                "<<" | ">>" | ">>>" => {
                    // 0 to 63 places, as an unsigned comparison also catches a negative number.
                    let fine = self.b.build_int_compare(IntPredicate::ULT, y, self.int(64), "in_range")?;
                    let v = self.raise_or(fine, rt::rhom_bad_shift as *const () as usize, &[y, self.loc(pos)], Ty::Int, |cg| {
                        Ok(match op {
                            "<<" => cg.b.build_left_shift(x, y, "shl")?,
                            ">>" => cg.b.build_right_shift(x, y, true, "ashr")?,
                            _ => cg.b.build_right_shift(x, y, false, "lshr")?,
                        }
                        .into())
                    })?;
                    return Ok(TV { ty: Ty::Int, v });
                }
                _ => {}
            }
            if arithmetic {
                let v = match op {
                    "+" => self.checked_int(op, x, y, pos, 0)?,
                    "-" => self.checked_int(op, x, y, pos, 1)?,
                    "*" => self.checked_int(op, x, y, pos, 2)?,
                    _ => {
                        let nonzero = self.b.build_int_compare(IntPredicate::NE, y, self.int(0), "nonzero")?;
                        let v = self.raise_or(nonzero, rt::rhom_division_by_zero as *const () as usize, &[self.loc(pos)], Ty::Int, |cg| {
                            // Dividing the smallest int by -1 overflows, which the machine instruction must not see.
                            let by_minus_one = cg.b.build_int_compare(IntPredicate::EQ, y, cg.i64t.const_all_ones(), "by_minus_one")?;
                            let safe = cg.b.build_select(by_minus_one, cg.int(1), y, "safe")?.into_int_value();
                            Ok(if op == "/" {
                                let q = cg.b.build_int_signed_div(x, safe, "div")?;
                                cg.b.build_select(by_minus_one, cg.b.build_int_neg(x, "neg")?, q, "div")?
                            } else {
                                let r = cg.b.build_int_signed_rem(x, safe, "rem")?;
                                cg.b.build_select(by_minus_one, cg.int(0), r, "rem")?
                            })
                        })?;
                        v.into_int_value()
                    }
                };
                return Ok(TV { ty: Ty::Int, v: v.into() });
            }
            let predicate = match op {
                "==" => IntPredicate::EQ,
                "!=" => IntPredicate::NE,
                "<" => IntPredicate::SLT,
                "<=" => IntPredicate::SLE,
                ">" => IntPredicate::SGT,
                _ => IntPredicate::SGE,
            };
            return Ok(TV { ty: Ty::Bool, v: self.b.build_int_compare(predicate, x, y, "cmp")?.into() });
        }

        // Two numbers, at least one a float: machine float arithmetic.
        if number(a.ty) && number(b.ty) && op != "++" && !rt::BITWISE.contains(&op) {
            let x = self.coerce(a, Ty::Float, "", pos)?.into_float_value();
            let y = self.coerce(b, Ty::Float, "", pos)?.into_float_value();
            if arithmetic {
                let v = match op {
                    "+" => self.b.build_float_add(x, y, "add")?,
                    "-" => self.b.build_float_sub(x, y, "sub")?,
                    "*" => self.b.build_float_mul(x, y, "mul")?,
                    "/" => self.b.build_float_div(x, y, "div")?,
                    _ => self.b.build_float_rem(x, y, "rem")?,
                };
                return Ok(TV { ty: Ty::Float, v: v.into() });
            }
            let predicate = match op {
                "==" => FloatPredicate::OEQ,
                "!=" => FloatPredicate::UNE,
                "<" => FloatPredicate::OLT,
                "<=" => FloatPredicate::OLE,
                ">" => FloatPredicate::OGT,
                _ => FloatPredicate::OGE,
            };
            return Ok(TV { ty: Ty::Bool, v: self.b.build_float_compare(predicate, x, y, "cmp")?.into() });
        }

        // Two chars are compared as their numbers are.
        if a.ty == Ty::Char && b.ty == Ty::Char && !arithmetic && op != "++" && !rt::BITWISE.contains(&op) {
            let predicate = match op {
                "==" => IntPredicate::EQ,
                "!=" => IntPredicate::NE,
                "<" => IntPredicate::ULT,
                "<=" => IntPredicate::ULE,
                ">" => IntPredicate::UGT,
                _ => IntPredicate::UGE,
            };
            return Ok(TV { ty: Ty::Bool, v: self.b.build_int_compare(predicate, a.v.into_int_value(), b.v.into_int_value(), "cmp")?.into() });
        }

        if a.ty == Ty::Bool && b.ty == Ty::Bool && equality {
            let predicate = if op == "==" { IntPredicate::EQ } else { IntPredicate::NE };
            return Ok(TV { ty: Ty::Bool, v: self.b.build_int_compare(predicate, a.v.into_int_value(), b.v.into_int_value(), "cmp")?.into() });
        }

        // Two strs: joined by a helper of their own, which cannot fail.
        if a.ty == Ty::Str && b.ty == Ty::Str && op == "++" {
            let joined = self.rt(rt::rhom_str_concat as *const () as usize, &[a.v.into_int_value(), b.v.into_int_value()])?;
            return Ok(TV { ty: Ty::Str, v: self.bits(joined)?.into() });
        }

        // The rest is decided when the code runs, unless the types are known and no definition can fit.
        let dynamic = a.ty.tagged() || b.ty.tagged() || structs;
        let strings = a.ty == Ty::Str && b.ty == Ty::Str && !arithmetic;
        let arrays = matches!((a.ty, b.ty), (Ty::Array(_), Ty::Array(_))) && op == "++";
        // A char is joined to text, moved by an int, and taken from a char.
        let text = |t: Ty| matches!(t, Ty::Str | Ty::Char);
        let chars = (op == "++" && text(a.ty) && text(b.ty))
            || matches!((a.ty, b.ty, op), (Ty::Char, Ty::Int, "+" | "-") | (Ty::Int, Ty::Char, "+") | (Ty::Char, Ty::Char, "-"));
        let unequal = equality && matches!((a.ty, b.ty), (Ty::Char, Ty::Str) | (Ty::Str, Ty::Char));
        if !(dynamic || equality || strings || arrays || chars) || unequal {
            let (msg, hint) = rt::no_binary(op, a.ty.kind(), b.ty.kind());
            let d = Diagnostic::new(msg, pos);
            return Err(hint.map_or(d.clone(), |h| d.hint(h)));
        }
        let code = BINARY_OPS.iter().position(|o| *o == op).unwrap() as u64;
        let [a_tag, a_bits] = self.words(self.boxed(a)?)?;
        let [b_tag, b_bits] = self.words(self.boxed(b)?)?;
        // The operator may turn out to be a function of the program, so this is a call.
        self.mark(pos)?;
        let v = self.rt(rt::rhom_binary as *const () as usize, &[self.loc_with(pos, code), a_tag, a_bits, b_tag, b_bits])?;
        // What the operator gives is known even when its operands are not.
        Ok(match op {
            // Two strings give a string, and two arrays of one type an array of that type.
            "++" if text(a.ty) || text(b.ty) => TV { ty: Ty::Str, v: self.recover(v, Ty::Str, "the result of `++`")? },
            "++" if arrays && a.ty == b.ty => TV { ty: a.ty, v: self.recover(v, a.ty, "the result of `++`")? },
            "++" => any(self.check(v)?),
            "+" | "-" if chars => {
                let ty = if b.ty == Ty::Char && op == "-" { Ty::Int } else { Ty::Char };
                TV { ty, v: self.recover(v, ty, &format!("the result of `{op}`"))? }
            }
            // A struct may define `&` to give anything.
            _ if arithmetic || rt::BITWISE.contains(&op) => any(self.check(v)?),
            _ => TV { ty: Ty::Bool, v: self.recover(v, Ty::Bool, &format!("the result of `{op}`"))? },
        })
    }

    /// Join the branches of an `if` or a `match`. If they all have one type the result has it; otherwise it is an `any`.
    fn merge(&mut self, arms: Vec<(TV<'c>, BasicBlock<'c>)>, end: BasicBlock<'c>) -> R<TV<'c>> {
        let ty = if arms.iter().all(|(tv, _)| tv.ty == arms[0].0.ty) { arms[0].0.ty } else { Ty::Any };
        let mut incoming = Vec::new();
        for (tv, block) in arms {
            self.at(block);
            let v = if tv.ty == ty { tv.v } else { self.boxed(tv)?.into() };
            self.b.build_unconditional_branch(end)?;
            incoming.push((v, block));
        }
        self.at(end);
        let phi = self.b.build_phi(self.lty(ty), "joined")?;
        for (v, block) in &incoming {
            phi.add_incoming(&[(v, *block)]);
        }
        Ok(TV { ty, v: phi.as_basic_value() })
    }

    // Expressions

    fn expr(&mut self, e: &Expr) -> R<TV<'c>> {
        let mut tv = self.expression(e)?;
        // A `Node?` that a test has shown is not none is a `Node`, with no need to check again.
        if let Ty::Maybe(def) = tv.ty {
            if let Some(path) = self.path(e) {
                if self.frames.last().is_some_and(|f| f.narrowed.contains(&path)) {
                    tv.ty = Ty::Struct(def);
                }
            }
        }
        // A constant is never freed, and what a block or an `if` gives has its slot already.
        if !matches!(e.kind, ExprKind::Str(_) | ExprKind::Block(_) | ExprKind::If { .. }) {
            self.root(tv)?;
        }
        Ok(tv)
    }

    fn expression(&mut self, e: &Expr) -> R<TV<'c>> {
        let pos = e.pos;
        let top_only = |what: &str, hint: &str| Err(Diagnostic::new(format!("{what} can only be at the top level of a file, not inside a function or a block"), pos).hint(hint));
        Ok(match &e.kind {
            ExprKind::Int(n) => TV { ty: Ty::Int, v: self.int(*n as u64).into() },
            ExprKind::Float(x) => TV { ty: Ty::Float, v: self.f64t.const_float(*x).into() },
            ExprKind::Bool(b) => TV { ty: Ty::Bool, v: self.bool_t.const_int(*b as u64, false).into() },
            ExprKind::None => self.none(),
            ExprKind::Str(s) => TV { ty: Ty::Str, v: self.text(s).into() },
            ExprKind::Char(c) => TV { ty: Ty::Char, v: self.int(*c as u64).into() },
            // Only `[Node?](...)` makes a name with a `?`.
            ExprKind::Name(name) if name.ends_with('?') => {
                return Err(Diagnostic::new(format!("`[{name}]` is a type, not a value"), pos)
                    .hint(format!("make an empty array of it with `[{name}]()`, or one of n nones with `[{name}](n)`")))
            }
            ExprKind::Name(name) => match self.lookup(name) {
                Some(local) => self.read_local(local)?,
                None => {
                    let home = self.globals.home_of(&self.home, name);
                    any(self.read_global(&home, name, pos)?)
                }
            },
            ExprKind::Tuple(items) => {
                let items = self.exprs(items)?;
                let array = self.values(&items)?;
                any(self.rt(rt::rhom_tuple as *const () as usize, &[self.int(items.len() as u64), self.to_int(array)?])?)
            }
            ExprKind::Named { name, .. } => {
                return Err(Diagnostic::new(format!("`{name}:` names a field, and only the values that make a struct can be named"), pos).hint(format!("write it inside the brackets of a struct, as in `Rect({name}: ...)`")))
            }
            ExprKind::Unary { op, expr } => {
                let tv = self.expr(expr)?;
                self.unary(op, tv, pos)?
            }
            ExprKind::Binary { op: op @ ("&&" | "||"), left, right } => {
                // `a && b` skips `b` when `a` is false; `a || b` skips it when `a` is true.
                let is_and = *op == "&&";
                let first = self.condition(left)?;
                let from = self.here();
                let (more, end) = (self.block("rhs"), self.block("end"));
                if is_and {
                    self.b.build_conditional_branch(first, more, end)?;
                } else {
                    self.b.build_conditional_branch(first, end, more)?;
                }
                self.at(more);
                let paths = self.not_none_when(left, is_and);
                let second = self.narrowed(paths, |cg| cg.condition(right))?;
                let more_end = self.here();
                self.b.build_unconditional_branch(end)?;
                self.at(end);
                let phi = self.b.build_phi(self.bool_t, "logic")?;
                phi.add_incoming(&[(&self.bool_t.const_int(!is_and as u64, false), from), (&second, more_end)]);
                TV { ty: Ty::Bool, v: phi.as_basic_value() }
            }
            ExprKind::Binary { op: "|>", left, right } => {
                // `a |> f(b)` is `f(a, b)`; `a |> f` is `f(a)`.
                let (callee, rest) = match &right.kind {
                    ExprKind::Call { callee, args } => (callee.clone(), args.as_slice()),
                    _ => (right.clone(), &[][..]),
                };
                let mut args = vec![(**left).clone()];
                args.extend(rest.iter().cloned());
                self.expr(&Expr { kind: ExprKind::Call { callee, args }, pos: right.pos })?
            }
            ExprKind::Binary { op: ".." | "..=", .. } => {
                return Err(Diagnostic::new("a range can only be what a `for` loop goes through", pos).hint("write `for i in 0..n { ... }`; a range cannot be stored or passed yet"))
            }
            ExprKind::Binary { op: op @ ("==" | "!="), left, right } if matches!(left.kind, ExprKind::None) || matches!(right.kind, ExprKind::None) => {
                let a = self.expr(left)?;
                let b = self.expr(right)?;
                // `n == none` for a `Node?`: whether it holds 0.
                match (a.ty, b.ty) {
                    (Ty::Maybe(_), _) | (_, Ty::Maybe(_)) => {
                        let m = if matches!(a.ty, Ty::Maybe(_)) { a } else { b };
                        let predicate = if *op == "==" { IntPredicate::EQ } else { IntPredicate::NE };
                        TV { ty: Ty::Bool, v: self.b.build_int_compare(predicate, m.v.into_int_value(), self.int(0), "none")?.into() }
                    }
                    _ => self.binary(op, a, b, pos)?,
                }
            }
            ExprKind::Binary { op, left, right } => {
                let a = self.expr(left)?;
                let b = self.expr(right)?;
                self.binary(op, a, b, pos)?
            }
            ExprKind::Call { callee, args } => {
                let arg_pos: Vec<Pos> = args.iter().map(|a| a.pos).collect();
                // `[float](n, 0.0)` makes an array of a given type.
                if let ExprKind::Array(items) = &callee.kind {
                    if let [item] = &items[..] {
                        if let Some(elem) = type_in_brackets(item) {
                            let elem = self.annotation(&elem, item.pos)?;
                            let values = self.exprs(args)?;
                            return self.array_filled(elem, &values, pos);
                        }
                    }
                }
                // `[str: int]()` makes an empty map of a given type.
                if let ExprKind::Map(pairs) = &callee.kind {
                    if let [(k, v)] = &pairs[..] {
                        if let (Some(key), Some(value)) = (type_in_brackets(k), type_in_brackets(v)) {
                            if let Some(extra) = args.first() {
                                return Err(Diagnostic::new("an empty map is made with nothing between the brackets", extra.pos)
                                    .hint(format!("write `[{key}: {value}]()`, then put keys in with `m[key] = value`")));
                            }
                            let ty = self.annotation(&Type::Map(Box::new(key), Box::new(value)), callee.pos)?;
                            let Ty::Map(types) = ty else { unreachable!() };
                            return self.map_literal(&[], Some(*types));
                        }
                    }
                }
                if let Some(made) = self.make_struct(callee, args, pos)? {
                    return Ok(made);
                }
                if let ExprKind::Field { object, name } = &callee.kind {
                    // `m.f(x)` calls `f` of the imported module `m`.
                    if let ExprKind::Name(q) = &object.kind {
                        if let Some(module) = self.qualifier(q) {
                            self.globals.check_export(if q.starts_with('%') { &module } else { &self.home }, &module, name, callee.pos)?;
                            let module = self.globals.qualified(&module, name);
                            let values = self.exprs(args)?;
                            return self.call_global(&module, name, &values, &arg_pos, pos);
                        }
                    }
                    // `x.f(y)` is `f(x, y)`; with no function `f` known here, it may
                    // instead call the function in x's field `f`.
                    let home = self.globals.home_of(&self.home, name);
                    let known = self.lookup(name).is_some() || self.globals.get(&home, name).is_some_and(|g| g.declared);
                    if !known && !args.iter().any(|a| matches!(a.kind, ExprKind::Named { .. })) {
                        let x = self.expr(object)?;
                        let mut values = vec![x];
                        if let Ty::Struct(def) | Ty::Maybe(def) = x.ty {
                            if def.field(name).is_some() {
                                let f = self.field(x, name, callee.pos)?;
                                self.root(f)?;
                                let values = self.exprs(args)?;
                                return self.call_value(f, values, &arg_pos, pos);
                            }
                        }
                        values.extend(self.exprs(args)?);
                        let global = self.globals.info(&home, name).global;
                        let argv = self.values(&values)?;
                        self.mark(pos)?;
                        let r = self.rt(rt::rhom_method as *const () as usize, &[self.addr(global), self.int(values.len() as u64), self.to_int(argv)?, self.loc(pos)])?;
                        return Ok(any(self.check(r)?));
                    }
                    let mut all = vec![(**object).clone()];
                    all.extend(args.iter().cloned());
                    let callee = Box::new(Expr { kind: ExprKind::Name(name.clone()), pos: callee.pos });
                    return self.expr(&Expr { kind: ExprKind::Call { callee, args: all }, pos });
                }
                let values = self.exprs(args)?;
                if let ExprKind::Name(name) = &callee.kind {
                    if self.lookup(name).is_none() {
                        let home = self.globals.home_of(&self.home, name);
                        return self.call_global(&home, name, &values, &arg_pos, pos);
                    }
                }
                let f = self.expr(callee)?;
                self.call_value(f, values, &arg_pos, pos)?
            }
            ExprKind::Field { object, name } => {
                // `m.name` is a name of the imported module `m`.
                if let ExprKind::Name(q) = &object.kind {
                    if let Some(module) = self.qualifier(q) {
                        self.globals.check_export(if q.starts_with('%') { &module } else { &self.home }, &module, name, pos)?;
                        let module = self.globals.qualified(&module, name);
                        return Ok(any(self.read_global(&module, name, pos)?));
                    }
                }
                let whole = self.expr(object)?;
                self.field(whole, name, pos)?
            }
            // `x[a..b]`, `x[a..=b]`, `x[a..]`, `x[..b]`: the built-in `slice`.
            ExprKind::Index { object, args } if is_slice(args) => {
                let ExprKind::Binary { op, left, right } = &args[0].kind else { unreachable!() };
                let whole = self.expr(object)?;
                let end = |cg: &mut Self, e: &Expr, what: &str| -> R<TV<'c>> {
                    if matches!(e.kind, ExprKind::None) {
                        return Ok(cg.none());
                    }
                    let v = cg.expr(e)?;
                    Ok(TV { ty: Ty::Int, v: cg.coerce(v, Ty::Int, what, e.pos)? })
                };
                let from = end(self, left, "the start of a slice")?;
                let mut to = end(self, right, "the end of a slice")?;
                if *op == "..=" {
                    if matches!(right.kind, ExprKind::None) {
                        return Err(Diagnostic::new("`..=` needs an end", args[0].pos).hint("write `x[a..=b]`, or `x[a..]` to go to the end"));
                    }
                    to.v = self.checked_int("+", to.v.into_int_value(), self.int(1), right.pos, 0)?.into();
                }
                self.call_global(PRELUDE, "slice", &[whole, from, to], &[object.pos, left.pos, right.pos], args[0].pos)?
            }
            ExprKind::Index { object, args } => {
                let whole = self.expr(object)?;
                let indices = self.exprs(args)?;
                if let Some(found) = self.index(whole, args, &indices, pos)? {
                    return Ok(found);
                }
                // Otherwise `a[i, j]` calls the function `[]` with `a`, `i` and `j`.
                let mut all = vec![whole];
                all.extend(indices);
                let mut places = vec![object.pos];
                places.extend(args.iter().map(|a| a.pos));
                self.call_global(PRELUDE, "[]", &all, &places, pos)?
            }
            ExprKind::Block(body) => {
                self.frame().scopes.push(HashMap::new());
                let before = self.frame().narrowed.len();
                let mut last = self.none();
                let mut done = Ok(());
                for (i, statement) in body.iter().enumerate() {
                    // A comparison or a sum on a line of its own, with more
                    // lines after it, is worked out and thrown away.
                    if let (true, ExprKind::Binary { op, left, .. }) = (i + 1 < body.len(), &statement.kind) {
                        let hint = match *op {
                            "==" => Some(format!("`==` compares; to give `{0}` a new value write `{0} = ...`", crate::syntax::show(left))),
                            "!=" | "<" | "<=" | ">" | ">=" => Some("put it after `if`, or keep it with `let`".to_string()),
                            "+" | "-" | "*" | "/" | "%" | "++" => Some(format!("to change `{0}` write `{0} {op}= ...`, or keep the result with `let`", crate::syntax::show(left))),
                            _ => None,
                        };
                        if let Some(hint) = hint {
                            done = Err(Diagnostic::new(format!("the result of this `{op}` is not used"), statement.pos).hint(hint));
                            break;
                        }
                    }
                    match self.expr(statement) {
                        Ok(v) => last = v,
                        Err(d) => {
                            done = Err(d);
                            break;
                        }
                    }
                    // After `if node == none { return }`, node is not none for the rest of the block.
                    if let ExprKind::If { cond, then, els: None } = &statement.kind {
                        if leaves(then) {
                            let paths = self.not_none_when(cond, false);
                            self.frame().narrowed.extend(paths);
                        }
                    }
                }
                self.frame().narrowed.truncate(before);
                self.frame().scopes.pop();
                done?;
                last
            }
            ExprKind::If { cond, then, els } => {
                let c = self.condition(cond)?;
                let (yes, no, end) = (self.block("then"), self.block("else"), self.block("end"));
                self.b.build_conditional_branch(c, yes, no)?;
                self.at(yes);
                let paths = self.not_none_when(cond, true);
                let a = self.narrowed(paths, |cg| cg.expr(then))?;
                let yes_end = self.here();
                self.at(no);
                // Without an `else`, the value when the condition is false is `none`.
                let b = match els {
                    Some(e) => {
                        let paths = self.not_none_when(cond, false);
                        self.narrowed(paths, |cg| cg.expr(e))?
                    }
                    None => self.none(),
                };
                let no_end = self.here();
                self.merge(vec![(a, yes_end), (b, no_end)], end)?
            }
            ExprKind::Match { subject, arms } => {
                let v = self.expr(subject)?;
                self.exhaustive(v.ty, arms, pos)?;
                let mut results = Vec::new();
                for (pat, body) in arms {
                    let next = self.block("next_arm");
                    self.frame().scopes.push(HashMap::new());
                    self.pattern(pat, v, next, false, false, None, pos)?;
                    let r = self.expr(body)?;
                    self.frame().scopes.pop();
                    results.push((r, self.here()));
                    self.at(next);
                }
                let [tag, bits] = self.words(self.boxed(v)?)?;
                self.rt(rt::rhom_no_match as *const () as usize, &[tag, bits, self.loc(pos)])?;
                self.ret_error()?;
                if results.is_empty() {
                    self.after_jump()
                } else {
                    let end = self.block("end");
                    self.merge(results, end)?
                }
            }
            ExprKind::Fn(def) => {
                if let Some(name) = &def.name {
                    return top_only("a function with a name", &format!("for a function inside a function, write `let {name} = fn(...) {{ ... }}`"));
                }
                if let Some(param) = def.params.iter().find(|p| p.default.is_some()) {
                    let d = Diagnostic::new(format!("the parameter `{}` has a default, which only a function with a name can give", param.name), param.pos);
                    return Err(d.hint("define the function at the top level, as `fn name(...) { ... }`, or take the default away"));
                }
                let (ptys, rty, id) = self.signature_of(def, pos)?;
                any(self.closure(def, &ptys, rty, id)?)
            }
            ExprKind::Let { mutable, pattern, ty, value } => {
                let declared = ty.as_ref().map(|t| self.annotation(t, pos)).transpose()?;
                let mut tv = self.let_value(value, declared)?;
                // `var next = node.left` where node.left was tested may still become none later.
                if let (true, None, Ty::Struct(def)) = (*mutable, declared, tv.ty) {
                    if self.path(value).is_some_and(|p| self.frames.last().is_some_and(|f| f.narrowed.contains(&p))) {
                        tv.ty = Ty::Maybe(def);
                    }
                }
                self.bind(pattern, tv, *mutable, false, declared, pos)?;
                self.none()
            }
            ExprKind::Assign { target, value } => {
                self.assignable(target, pos)?;
                let v = self.expr(value)?;
                self.assign(target, v, value.pos, pos)?;
                self.none()
            }
            ExprKind::While { cond, body } => {
                let (head, end) = (self.block("while"), self.block("end"));
                self.b.build_unconditional_branch(head)?;
                self.at(head);
                self.safepoint(cond.pos)?;
                let c = self.condition(cond)?;
                let inside = self.block("body");
                self.b.build_conditional_branch(c, inside, end)?;
                self.at(inside);
                self.frame().loops.push(Loop { continue_to: head, break_to: end, result: None });
                self.expr(body)?;
                self.frame().loops.pop();
                self.b.build_unconditional_branch(head)?;
                self.at(end);
                self.none()
            }
            ExprKind::Loop(body) => {
                let result = self.alloca(self.value_ty, "loop_value")?;
                self.b.build_store(result, self.any_const(value::NONE, 0))?;
                let (head, end) = (self.block("loop"), self.block("end"));
                self.b.build_unconditional_branch(head)?;
                self.at(head);
                self.safepoint(body.pos)?;
                self.frame().loops.push(Loop { continue_to: head, break_to: end, result: Some(result) });
                self.expr(body)?;
                self.frame().loops.pop();
                self.b.build_unconditional_branch(head)?;
                self.at(end);
                any(self.load_any(result)?)
            }
            ExprKind::Break(val) => {
                let Some(target) = self.frame().loops.last().copied() else {
                    return Err(Diagnostic::new("`break` is not inside a loop", pos)
                        .hint("`break` leaves a `while` or a `loop`; to leave a function use `return`"));
                };
                match (val, target.result) {
                    (Some(e), Some(slot)) => {
                        let tv = self.expr(e)?;
                        self.b.build_store(slot, self.boxed(tv)?)?;
                    }
                    (Some(_), None) => {
                        return Err(Diagnostic::new("`break` can give a value only in a `loop`", pos)
                            .hint("a `while` has no value; store the result in a `var` before the `break`, or use `loop`"))
                    }
                    _ => {}
                }
                let loops = self.frame().loops.len();
                self.leave_tries(loops)?;
                self.b.build_unconditional_branch(target.break_to)?;
                self.after_jump()
            }
            ExprKind::Continue => {
                let Some(target) = self.frame().loops.last().copied() else {
                    return Err(Diagnostic::new("`continue` is not inside a loop", pos)
                        .hint("`continue` starts the next pass of a `while` or a `loop`"));
                };
                let loops = self.frame().loops.len();
                self.leave_tries(loops)?;
                self.b.build_unconditional_branch(target.continue_to)?;
                self.after_jump()
            }
            ExprKind::Return(val) => {
                let (top, ret, shown) = {
                    let frame = self.frames.last().unwrap();
                    (frame.top, frame.ret.unwrap_or(Ty::Any), frame.shown.clone())
                };
                if top {
                    return Err(Diagnostic::new("`return` is not inside a function", pos)
                        .hint("`return` leaves a function early; outside one, just write the value"));
                }
                let tv = match val {
                    Some(e) => self.expr(e)?,
                    None => self.none(),
                };
                let v = self.coerce(tv, ret, &format!("the result of {shown}"), pos)?;
                // Leaving the function leaves every `try` in it.
                self.leave_tries(0)?;
                self.ret_ok(v, ret)?;
                self.after_jump()
            }
            ExprKind::For { pattern, iter, step, body } => self.for_loop(pattern, iter, step.as_deref(), body, pos)?,
            ExprKind::Try { body, name, handler } => self.try_catch(body, name.as_deref(), handler.as_deref())?,
            ExprKind::Array(items) => self.array_literal(items, None)?,
            ExprKind::Map(pairs) => self.map_literal(pairs, None)?,
            ExprKind::Struct(_) => return top_only("a `struct`", "move the `struct` out, above the function that uses it"),
            ExprKind::Enum(_) => return top_only("an `enum`", "move the `enum` out, above the function that uses it"),
            ExprKind::Pub(_) => return top_only("`pub`", "only a definition at the top level of a file can be used by other modules"),
            ExprKind::Import { .. } => return top_only("an `import`", "put the imports at the top of the file"),
            ExprKind::In(_) | ExprKind::Reload(_) | ExprKind::Reset(_) | ExprKind::Seal(_) => return top_only("this", "type it at the prompt on a line of its own"),
            ExprKind::Lib { .. } => return top_only("a `lib`", "open the library at the top of the file"),
            ExprKind::Extern(_) => return top_only("an `extern fn`", "declare the C function at the top of the file"),
            ExprKind::CCall(c) => self.ccall(c, pos)?,
            // The image expands macros and quotes before code is made (`syntax::expand`).
            ExprKind::MacroCall { .. } | ExprKind::Quote(_) | ExprKind::Unquote(_) | ExprKind::Splice(_) | ExprKind::Hole(_) => {
                return Err(Diagnostic::new("internal compiler error: a macro call or quote was not expanded", pos));
            }
        })
    }
}

/// The type that an expression between square brackets names, as in `[float](n, 0.0)`.
fn type_in_brackets(e: &Expr) -> Option<Type> {
    let optional = |name: &str| match name.strip_suffix('?') {
        Some(name) => Type::Optional(Box::new(Type::Name(name.into(), Vec::new()))),
        None => Type::Name(name.into(), Vec::new()),
    };
    match &e.kind {
        ExprKind::Name(name) if name.ends_with('?') => Some(optional(name)),
        ExprKind::Field { object, name } if name.ends_with('?') => match &object.kind {
            ExprKind::Name(q) => Some(optional(&format!("{q}.{name}"))),
            _ => None,
        },
        ExprKind::Name(name) => Some(Type::Name(name.clone(), Vec::new())),
        ExprKind::Field { object, name } => match &object.kind {
            ExprKind::Name(q) => Some(Type::Name(format!("{q}.{name}"), Vec::new())),
            _ => None,
        },
        ExprKind::Array(items) if items.len() == 1 => Some(Type::Array(Box::new(type_in_brackets(&items[0])?))),
        _ => None,
    }
}

// Which names a function takes from its surroundings

/// The direct sub-expressions of an expression.
/// How many expressions are in `e`, counted up to `limit`.
fn size(e: &Expr, limit: usize) -> usize {
    let mut n = 1;
    for child in children(e) {
        if n >= limit {
            break;
        }
        n += size(child, limit - n);
    }
    n
}

/// The expressions directly inside `e`.
pub(crate) fn children(e: &Expr) -> Vec<&Expr> {
    fn opt(e: &Option<Box<Expr>>) -> Option<&Expr> {
        e.as_deref()
    }
    match &e.kind {
        ExprKind::Named { value, .. } => vec![value],
        ExprKind::MacroCall { callee, args } => std::iter::once(&**callee).chain(args).collect(),
        ExprKind::Quote(inner) | ExprKind::Unquote(inner) | ExprKind::Splice(inner) => vec![inner],
        ExprKind::Hole(_) => vec![],
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Char(_)
        | ExprKind::Bool(_)
        | ExprKind::None
        | ExprKind::Name(_)
        | ExprKind::Continue
        | ExprKind::Struct(_)
        | ExprKind::Enum(_)
        | ExprKind::Import { .. }
        | ExprKind::In(_)
        | ExprKind::Reload(_)
        | ExprKind::Lib { .. }
        | ExprKind::Extern(_)
        | ExprKind::CCall(_)
        | ExprKind::Reset(_)
        | ExprKind::Seal(_) => vec![],
        ExprKind::Pub(inner) => vec![inner],
        ExprKind::Tuple(items) | ExprKind::Array(items) | ExprKind::Block(items) => items.iter().collect(),
        ExprKind::Map(pairs) => pairs.iter().flat_map(|(k, v)| [k, v]).collect(),
        ExprKind::Unary { expr, .. } => vec![expr],
        ExprKind::Binary { left, right, .. } => vec![left, right],
        ExprKind::Call { callee, args } => std::iter::once(&**callee).chain(args).collect(),
        ExprKind::Field { object, .. } => vec![object],
        ExprKind::Index { object, args } => std::iter::once(&**object).chain(args).collect(),
        ExprKind::If { cond, then, els } => [Some(&**cond), Some(&**then), opt(els)].into_iter().flatten().collect(),
        ExprKind::Match { subject, arms } => std::iter::once(&**subject).chain(arms.iter().map(|(_, body)| body)).collect(),
        ExprKind::Fn(def) => vec![&def.body],
        ExprKind::Let { value, .. } => vec![value],
        ExprKind::Assign { target, value } => vec![target, value],
        ExprKind::While { cond, body } => vec![cond, body],
        ExprKind::Loop(body) => vec![body],
        ExprKind::For { iter, step, body, .. } => [Some(&**iter), opt(step), Some(&**body)].into_iter().flatten().collect(),
        ExprKind::Break(v) | ExprKind::Return(v) => opt(v).into_iter().collect(),
        ExprKind::Try { body, handler, .. } => [Some(&**body), opt(handler)].into_iter().flatten().collect(),
    }
}

/// Names a function uses but does not bind, in order of first use. Some are
/// locals of the enclosing function (its captures); the rest are globals.
fn free_names(def: &FnDef) -> Vec<String> {
    free_walk(def).0
}

/// The `Name` expressions in a function that no parameter, `let`, pattern or
/// loop of it binds where they stand: its uses of globals (and captures).
pub fn free_uses(def: &FnDef) -> Vec<&Expr> {
    free_walk(def).1
}

/// The free names of a function, and every expression that uses one.
fn free_walk(def: &FnDef) -> (Vec<String>, Vec<&Expr>) {
    struct Walk<'a> {
        scopes: Vec<HashSet<String>>,
        free: Vec<String>,
        uses: Vec<&'a Expr>,
    }
    impl<'a> Walk<'a> {
        fn name(&mut self, name: &str) -> bool {
            let free = !self.scopes.iter().any(|s| s.contains(name));
            if free && !self.free.iter().any(|f| f == name) {
                self.free.push(name.to_string());
            }
            free
        }
        fn bind(&mut self, pat: &Pattern) {
            match pat {
                Pattern::Bind(name) => {
                    self.scopes.last_mut().unwrap().insert(name.clone());
                }
                Pattern::Tuple(parts) | Pattern::Struct(_, parts) => parts.iter().for_each(|p| self.bind(p)),
                Pattern::Wildcard | Pattern::Literal(_) => {}
            }
        }
        fn scoped(&mut self, f: impl FnOnce(&mut Self)) {
            self.scopes.push(HashSet::new());
            f(self);
            self.scopes.pop();
        }
        fn expr(&mut self, e: &'a Expr) {
            match &e.kind {
                ExprKind::Name(name) => {
                    if self.name(name) {
                        self.uses.push(e);
                    }
                }
                ExprKind::Let { pattern, value, .. } => {
                    self.expr(value);
                    self.bind(pattern);
                }
                ExprKind::Block(body) => self.scoped(|w| body.iter().for_each(|s| w.expr(s))),
                ExprKind::Match { subject, arms } => {
                    self.expr(subject);
                    for (pat, body) in arms {
                        self.scoped(|w| {
                            w.bind(pat);
                            w.expr(body);
                        });
                    }
                }
                ExprKind::Fn(def) => self.scoped(|w| {
                    w.scopes.last_mut().unwrap().extend(def.params.iter().map(|p| p.name.clone()));
                    w.expr(&def.body);
                }),
                ExprKind::For { pattern, iter, step, body } => {
                    self.expr(iter);
                    if let Some(step) = step {
                        self.expr(step);
                    }
                    self.scoped(|w| {
                        w.bind(pattern);
                        w.expr(body);
                    });
                }
                ExprKind::Try { body, name, handler } => {
                    self.expr(body);
                    if let Some(handler) = handler {
                        self.scoped(|w| {
                            w.scopes.last_mut().unwrap().extend(name.clone());
                            w.expr(handler);
                        });
                    }
                }
                // `x.f(y)` calls the function named `f`.
                ExprKind::Call { callee, args } if matches!(callee.kind, ExprKind::Field { .. }) => {
                    let ExprKind::Field { object, name } = &callee.kind else { unreachable!() };
                    self.name(name);
                    self.expr(object);
                    args.iter().for_each(|a| self.expr(a));
                }
                _ => children(e).into_iter().for_each(|c| self.expr(c)),
            }
        }
    }
    let mut walk = Walk { scopes: vec![def.params.iter().map(|p| p.name.clone()).collect()], free: Vec::new(), uses: Vec::new() };
    walk.expr(&def.body);
    (walk.free, walk.uses)
}

/// Every name that a function nested in `body` takes from outside itself. This is by name
/// only, so it can include a name that is in fact a different, shadowing variable; the
/// cost of that is a `var` boxed without need.
fn captured_names(body: &Expr) -> HashSet<String> {
    fn go(e: &Expr, out: &mut HashSet<String>) {
        match &e.kind {
            ExprKind::Fn(def) => out.extend(free_names(def)),
            _ => children(e).into_iter().for_each(|c| go(c, out)),
        }
    }
    let mut out = HashSet::new();
    go(body, &mut out);
    out
}

/// Whether running `e` always leaves the block it is in: it ends with
/// `return`, `break` or `continue`.
fn leaves(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Return(_) | ExprKind::Break(_) | ExprKind::Continue => true,
        ExprKind::Block(body) => body.last().is_some_and(leaves),
        ExprKind::If { then, els: Some(els), .. } => leaves(then) && leaves(els),
        _ => false,
    }
}
