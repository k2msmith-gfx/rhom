//! Syntax tree to LLVM IR, for dynamically typed (`any`) code.
//!
//! One top-level form becomes one module. Inside it the form is the body of a
//! function of no arguments, and each `fn` is a further function. All of them
//! have the generic entry signature `(closure, argc, argv) -> Value`.
//!
//! - A value is the pair `{ tag, bits }`, kept as an LLVM struct.
//! - A global name is read through its cell on every use, so a redefinition
//!   is seen by the next call.
//! - Operators and other work that depends on run-time types are calls into
//!   `runtime`, by absolute address.
//! - An error is a returned `ERROR` value, tested after every call.

use crate::ast::*;
use crate::runtime::{self as rt, Global, BINARY_OPS, UNARY_OPS};
use crate::value::{self, leak};
use inkwell::basic_block::BasicBlock;
use inkwell::builder::{Builder, BuilderError};
use inkwell::context::ContextRef;
use inkwell::module::Module;
use inkwell::types::{BasicMetadataTypeEnum, BasicType, FunctionType, IntType, PointerType, StructType};
use inkwell::values::{BasicMetadataValueEnum, BasicValue, FunctionValue, IntValue, PointerValue, StructValue};
use inkwell::{AddressSpace, AtomicOrdering, IntPredicate};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicPtr;

pub struct CompileError {
    pub msg: String,
    pub line: u32,
}

impl From<BuilderError> for CompileError {
    fn from(e: BuilderError) -> Self {
        CompileError { msg: format!("internal: {e}"), line: 0 }
    }
}

type R<T> = Result<T, CompileError>;

fn error<T>(line: u32, msg: impl Into<String>) -> R<T> {
    Err(CompileError { msg: msg.into(), line })
}

pub struct GlobalInfo {
    pub global: &'static Global,
    /// Defined with `var`, so assignment is allowed.
    pub mutable: bool,
}

/// The image's global names. Entries are created on first mention, so code
/// may refer to a function that is defined later.
pub type Globals = HashMap<String, GlobalInfo>;

pub fn global_cell(globals: &mut Globals, name: &str) -> &'static Global {
    globals
        .entry(name.to_string())
        .or_insert_with(|| GlobalInfo {
            global: Box::leak(Box::new(Global { cell: AtomicPtr::new(std::ptr::null_mut()), name: name.to_string() })),
            mutable: false,
        })
        .global
}

#[derive(Clone, Copy)]
struct Local<'c> {
    /// A stack slot holding the value, or for `boxed`, holding a pointer to it on the heap.
    ptr: PointerValue<'c>,
    /// A `var` that some closure captures lives on the heap, shared with the closure.
    boxed: bool,
    mutable: bool,
}

#[derive(Clone, Copy)]
struct Loop<'c> {
    continue_to: BasicBlock<'c>,
    break_to: BasicBlock<'c>,
    /// Where `break value` stores the value of a `loop`.
    result: Option<PointerValue<'c>>,
}

/// The function being compiled.
struct Frame<'c> {
    function: FunctionValue<'c>,
    /// Positioned in the entry block, so that every alloca runs once per call
    /// however deep in a loop the code that needs it is.
    allocas: Builder<'c>,
    scopes: Vec<HashMap<String, Local<'c>>>,
    loops: Vec<Loop<'c>>,
    /// Names that nested functions capture. A `var` with one of these names is boxed.
    captured: HashSet<String>,
    /// The form itself, where `let` defines a global.
    top: bool,
}

pub struct Codegen<'c, 'g> {
    ctx: ContextRef<'c>,
    pub module: Module<'c>,
    b: Builder<'c>,
    globals: &'g mut Globals,
    value_ty: StructType<'c>,
    i64t: IntType<'c>,
    ptr_t: PointerType<'c>,
    code_ty: FunctionType<'c>,
    frames: Vec<Frame<'c>>,
    form_id: u32,
    next_fn: u32,
}

type V<'c> = StructValue<'c>;

impl<'c, 'g> Codegen<'c, 'g> {
    pub fn new(ctx: ContextRef<'c>, globals: &'g mut Globals, form_id: u32) -> Self {
        let i64t = ctx.i64_type();
        let ptr_t = ctx.ptr_type(AddressSpace::default());
        let value_ty = ctx.struct_type(&[i64t.into(), i64t.into()], false);
        Codegen {
            module: ctx.create_module(&format!("form{form_id}")),
            b: ctx.create_builder(),
            code_ty: value_ty.fn_type(&[ptr_t.into(), i64t.into(), ptr_t.into()], false),
            ctx,
            globals,
            value_ty,
            i64t,
            ptr_t,
            frames: Vec::new(),
            form_id,
            next_fn: 0,
        }
    }

    /// Compile a top-level form. Returns the symbol to look up and call.
    pub fn form(&mut self, form: &Expr) -> R<String> {
        let symbol = format!("rhom_form_{}", self.form_id);
        self.function(&symbol, &[], form, &[], true)?;
        Ok(symbol)
    }

    /// Give up the module; the builders are dropped first, as ORC requires.
    pub fn into_module(self) -> Module<'c> {
        self.module
    }

    // Small pieces

    fn frame(&mut self) -> &mut Frame<'c> {
        self.frames.last_mut().unwrap()
    }

    fn int(&self, n: u64) -> IntValue<'c> {
        self.i64t.const_int(n, false)
    }

    fn konst(&self, tag: u64, bits: u64) -> V<'c> {
        self.ctx.const_struct(&[self.int(tag).into(), self.int(bits).into()], false)
    }

    fn none(&self) -> V<'c> {
        self.konst(value::NONE, 0)
    }

    fn tag(&self, v: V<'c>) -> R<IntValue<'c>> {
        Ok(self.b.build_extract_value(v, 0, "tag")?.into_int_value())
    }

    fn bits(&self, v: V<'c>) -> R<IntValue<'c>> {
        Ok(self.b.build_extract_value(v, 1, "bits")?.into_int_value())
    }

    fn make(&self, tag: IntValue<'c>, bits: IntValue<'c>) -> R<V<'c>> {
        let v = self.b.build_insert_value(self.value_ty.get_undef(), tag, 0, "v")?.into_struct_value();
        Ok(self.b.build_insert_value(v, bits, 1, "v")?.into_struct_value())
    }

    fn to_ptr(&self, addr: IntValue<'c>) -> R<PointerValue<'c>> {
        Ok(self.b.build_int_to_ptr(addr, self.ptr_t, "p")?)
    }

    fn to_int(&self, ptr: PointerValue<'c>) -> R<IntValue<'c>> {
        Ok(self.b.build_ptr_to_int(ptr, self.i64t, "a")?)
    }

    fn load(&self, ptr: PointerValue<'c>) -> R<V<'c>> {
        Ok(self.b.build_load(self.value_ty, ptr, "v")?.into_struct_value())
    }

    fn load_ptr(&self, ptr: PointerValue<'c>) -> R<PointerValue<'c>> {
        Ok(self.b.build_load(self.ptr_t, ptr, "p")?.into_pointer_value())
    }

    /// The address of element `i` of an array of values.
    fn item(&self, base: PointerValue<'c>, i: usize) -> R<PointerValue<'c>> {
        Ok(unsafe { self.b.build_in_bounds_gep(self.value_ty, base, &[self.int(i as u64)], "item")? })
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

    /// After a `break`, `continue` or `return`: somewhere for the code that follows it to go.
    fn after_jump(&self) -> V<'c> {
        self.at(self.block("dead"));
        self.none()
    }

    /// Call a runtime helper. Every argument is one machine word, so a value is passed as two.
    fn rt(&self, addr: usize, args: &[IntValue<'c>]) -> R<V<'c>> {
        let params: Vec<BasicMetadataTypeEnum> = args.iter().map(|_| self.i64t.into()).collect();
        let args: Vec<BasicMetadataValueEnum> = args.iter().map(|a| (*a).into()).collect();
        let f = self.to_ptr(self.int(addr as u64))?;
        let call = self.b.build_indirect_call(self.value_ty.fn_type(&params, false), f, &args, "rt")?;
        Ok(call.try_as_basic_value().unwrap_basic().into_struct_value())
    }

    /// Return from the function at once with `v`. Used on the error paths.
    fn ret(&self, v: V<'c>) -> R<()> {
        self.b.build_return(Some(&v))?;
        Ok(())
    }

    /// If `v` is the error marker, return it to the caller; otherwise continue with it.
    fn check(&self, v: V<'c>) -> R<V<'c>> {
        let is_error = self.b.build_int_compare(IntPredicate::EQ, self.tag(v)?, self.int(value::ERROR), "is_error")?;
        let (unwind, ok) = (self.block("unwind"), self.block("ok"));
        self.b.build_conditional_branch(is_error, unwind, ok)?;
        self.at(unwind);
        self.ret(v)?;
        self.at(ok);
        Ok(v)
    }

    /// A safe point: test the flag, and call the runtime if it is set.
    fn safepoint(&self) -> R<()> {
        let flag = self.to_ptr(self.int(&rt::SAFEPOINT as *const _ as u64))?;
        let i32t = self.ctx.i32_type();
        let set = self.b.build_load(i32t, flag, "safepoint")?.into_int_value();
        let requested = self.b.build_int_compare(IntPredicate::NE, set, i32t.const_zero(), "requested")?;
        let (slow, cont) = (self.block("safepoint"), self.block("cont"));
        self.b.build_conditional_branch(requested, slow, cont)?;
        self.at(slow);
        self.check(self.rt(rt::rhom_safepoint as *const () as usize, &[])?)?;
        self.b.build_unconditional_branch(cont)?;
        self.at(cont);
        Ok(())
    }

    /// The condition of an `if`, `while`, `&&` or `||`, as an i1. Anything but a bool is an error.
    fn condition(&mut self, e: &Expr) -> R<IntValue<'c>> {
        let v = self.expr(e)?;
        let (tag, bits) = (self.tag(v)?, self.bits(v)?);
        let is_bool = self.b.build_int_compare(IntPredicate::EQ, tag, self.int(value::BOOL), "is_bool")?;
        let (bad, ok) = (self.block("not_bool"), self.block("ok"));
        self.b.build_conditional_branch(is_bool, ok, bad)?;
        self.at(bad);
        self.ret(self.rt(rt::rhom_not_bool as *const () as usize, &[tag, bits, self.int(e.line as u64)])?)?;
        self.at(ok);
        Ok(self.b.build_int_compare(IntPredicate::NE, bits, self.int(0), "cond")?)
    }

    // Variables

    fn lookup(&self, name: &str) -> Option<Local<'c>> {
        self.frames.last().unwrap().scopes.iter().rev().find_map(|s| s.get(name)).copied()
    }

    /// Where a local's value is: its slot, or for a boxed one, the heap cell its slot points to.
    fn place(&self, local: Local<'c>) -> R<PointerValue<'c>> {
        if local.boxed { self.load_ptr(local.ptr) } else { Ok(local.ptr) }
    }

    fn declare(&mut self, name: &str, v: V<'c>, mutable: bool) -> R<()> {
        let boxed = mutable && self.frame().captured.contains(name);
        let ptr = if boxed {
            let slot = self.alloca(self.ptr_t, name)?;
            let heap = self.rt(rt::rhom_box as *const () as usize, &[self.tag(v)?, self.bits(v)?])?;
            self.b.build_store(slot, self.to_ptr(self.bits(heap)?)?)?;
            slot
        } else {
            let slot = self.alloca(self.value_ty, name)?;
            self.b.build_store(slot, v)?;
            slot
        };
        self.frame().scopes.last_mut().unwrap().insert(name.to_string(), Local { ptr, boxed, mutable });
        Ok(())
    }

    fn global_addr(&mut self, name: &str) -> IntValue<'c> {
        let addr = global_cell(self.globals, name) as *const Global as u64;
        self.int(addr)
    }

    fn read_global(&mut self, name: &str, line: u32) -> R<V<'c>> {
        let addr = self.global_addr(name);
        // `cell` is the first field of `Global`, so the global's address is the cell's.
        let current = self.load_ptr(self.to_ptr(addr)?)?;
        if let Some(load) = current.as_instruction_value() {
            let _ = load.set_atomic_ordering(AtomicOrdering::Acquire);
        }
        let unbound = self.b.build_is_null(current, "unbound")?;
        let (bad, ok) = (self.block("unbound"), self.block("ok"));
        self.b.build_conditional_branch(unbound, bad, ok)?;
        self.at(bad);
        self.ret(self.rt(rt::rhom_unbound as *const () as usize, &[addr, self.int(line as u64)])?)?;
        self.at(ok);
        self.load(current)
    }

    fn write_global(&mut self, name: &str, v: V<'c>) -> R<()> {
        let addr = self.global_addr(name);
        self.rt(rt::rhom_global_set as *const () as usize, &[addr, self.tag(v)?, self.bits(v)?])?;
        Ok(())
    }

    /// Evaluate expressions into a stack array, as arguments or tuple items.
    fn values(&mut self, items: &[Expr]) -> R<PointerValue<'c>> {
        let array = self.array(items.len(), "values")?;
        for (i, item) in items.iter().enumerate() {
            let v = self.expr(item)?;
            self.b.build_store(self.item(array, i)?, v)?;
        }
        Ok(array)
    }

    // Functions

    /// Compile a function. `captures` are the enclosing function's locals that the body uses.
    fn function(&mut self, symbol: &str, params: &[Param], body: &Expr, captures: &[(String, Local<'c>)], top: bool) -> R<FunctionValue<'c>> {
        let resume_at = self.b.get_insert_block();
        let function = self.module.add_function(symbol, self.code_ty, None);
        let entry = self.ctx.append_basic_block(function, "entry");
        let start = self.ctx.append_basic_block(function, "start");
        let allocas = self.ctx.create_builder();
        allocas.position_at_end(entry);
        self.frames.push(Frame {
            function,
            allocas,
            scopes: vec![HashMap::new()],
            loops: Vec::new(),
            captured: captured_names(body),
            top,
        });
        self.at(start);

        let closure = function.get_nth_param(0).unwrap().into_pointer_value();
        let argc = function.get_nth_param(1).unwrap().into_int_value();
        let argv = function.get_nth_param(2).unwrap().into_pointer_value();

        let wrong = self.b.build_int_compare(IntPredicate::NE, argc, self.int(params.len() as u64), "wrong_argc")?;
        let (bad, ok) = (self.block("arity"), self.block("ok"));
        self.b.build_conditional_branch(wrong, bad, ok)?;
        self.at(bad);
        self.ret(self.rt(rt::rhom_arity as *const () as usize, &[self.to_int(closure)?, argc])?)?;
        self.at(ok);
        self.safepoint()?;

        if !captures.is_empty() {
            // `Closure::captures` is the third word of the closure.
            let field = unsafe { self.b.build_in_bounds_gep(self.i64t, closure, &[self.int(2)], "captures")? };
            let base = self.load_ptr(field)?;
            for (i, (name, outer)) in captures.iter().enumerate() {
                let v = self.load(self.item(base, i)?)?;
                let local = if outer.boxed {
                    // The capture is the pointer to the shared heap cell.
                    let slot = self.alloca(self.ptr_t, name)?;
                    self.b.build_store(slot, self.to_ptr(self.bits(v)?)?)?;
                    Local { ptr: slot, boxed: true, mutable: true }
                } else {
                    let slot = self.alloca(self.value_ty, name)?;
                    self.b.build_store(slot, v)?;
                    Local { ptr: slot, boxed: false, mutable: false }
                };
                self.frame().scopes[0].insert(name.clone(), local);
            }
        }
        for (i, p) in params.iter().enumerate() {
            let v = self.load(self.item(argv, i)?)?;
            self.declare(&p.name, v, p.mutable)?;
        }

        let result = match &body.kind {
            ExprKind::Let { mutable, pattern, value, .. } if top => {
                let v = self.expr(value)?;
                self.bind(pattern, v, *mutable, true, body.line)?;
                self.none()
            }
            _ => self.expr(body)?,
        };
        self.ret(result)?;

        let frame = self.frames.pop().unwrap();
        frame.allocas.build_unconditional_branch(start)?;
        if let Some(block) = resume_at {
            self.at(block);
        }
        Ok(function)
    }

    /// A `fn` expression: compile its code, then emit the creation of the closure.
    fn closure(&mut self, def: &FnDef) -> R<V<'c>> {
        let captures: Vec<(String, Local<'c>)> =
            free_names(def).into_iter().filter_map(|n| self.lookup(&n).map(|local| (n, local))).collect();
        let symbol = format!("rhom_fn_{}_{}", self.form_id, self.next_fn);
        self.next_fn += 1;
        let function = self.function(&symbol, &def.params, &def.body, &captures, false)?;

        let array = self.array(captures.len(), "captures")?;
        for (i, (_, local)) in captures.iter().enumerate() {
            let v = if local.boxed {
                self.make(self.int(value::BOX), self.to_int(self.load_ptr(local.ptr)?)?)?
            } else {
                self.load(local.ptr)?
            };
            self.b.build_store(self.item(array, i)?, v)?;
        }
        let name = def.name.as_ref().map_or(0, |n| leak(n.clone()) as u64);
        let code = self.to_int(function.as_global_value().as_pointer_value())?;
        let args = [code, self.int(def.params.len() as u64), self.int(name), self.int(captures.len() as u64), self.to_int(array)?];
        let v = self.rt(rt::rhom_closure as *const () as usize, &args)?;
        if let Some(name) = &def.name {
            self.write_global(name, v)?;
        }
        Ok(v)
    }

    // Patterns

    /// Test `v` against a pattern and bind its names. On a mismatch control goes to `fail`.
    fn pattern(&mut self, pat: &Pattern, v: V<'c>, fail: BasicBlock<'c>, mutable: bool, global: bool) -> R<()> {
        match pat {
            Pattern::Wildcard => {}
            Pattern::Bind(name) if global => {
                global_cell(self.globals, name);
                self.globals.get_mut(name).unwrap().mutable = mutable;
                self.write_global(name, v)?;
            }
            Pattern::Bind(name) => self.declare(name, v, mutable)?,
            Pattern::Literal(lit) => {
                let want = self.expr(lit)?;
                let op = self.int(BINARY_OPS.iter().position(|o| *o == "==").unwrap() as u64);
                let same = self.rt(rt::rhom_binary as *const () as usize, &[op, self.tag(v)?, self.bits(v)?, self.tag(want)?, self.bits(want)?])?;
                let matched = self.b.build_int_compare(IntPredicate::NE, self.bits(same)?, self.int(0), "matched")?;
                let ok = self.block("matched");
                self.b.build_conditional_branch(matched, ok, fail)?;
                self.at(ok);
            }
            Pattern::Tuple(parts) => {
                let found = self.rt(rt::rhom_tuple_items as *const () as usize, &[self.tag(v)?, self.bits(v)?, self.int(parts.len() as u64)])?;
                let items = self.bits(found)?;
                let matched = self.b.build_int_compare(IntPredicate::NE, items, self.int(0), "is_tuple")?;
                let ok = self.block("matched");
                self.b.build_conditional_branch(matched, ok, fail)?;
                self.at(ok);
                let base = self.to_ptr(items)?;
                for (i, part) in parts.iter().enumerate() {
                    let item = self.load(self.item(base, i)?)?;
                    self.pattern(part, item, fail, mutable, global)?;
                }
            }
        }
        Ok(())
    }

    /// A `let` or `var`: the pattern must match, or it is a run-time error.
    fn bind(&mut self, pat: &Pattern, v: V<'c>, mutable: bool, global: bool, line: u32) -> R<()> {
        let mismatch = self.block("mismatch");
        self.pattern(pat, v, mismatch, mutable, global)?;
        let resume = self.here();
        self.at(mismatch);
        self.fail("the value does not match the pattern", line)?;
        self.at(resume);
        Ok(())
    }

    /// Emit a run-time error with a fixed message.
    fn fail(&self, msg: &str, line: u32) -> R<()> {
        let msg = self.int(leak(msg.to_string()) as u64);
        self.ret(self.rt(rt::rhom_fail as *const () as usize, &[msg, self.int(line as u64)])?)
    }

    // Expressions

    fn expr(&mut self, e: &Expr) -> R<V<'c>> {
        let line = e.line;
        Ok(match &e.kind {
            ExprKind::Int(n) => self.konst(value::INT, *n as u64),
            ExprKind::Float(x) => self.konst(value::FLOAT, x.to_bits()),
            ExprKind::Bool(b) => self.konst(value::BOOL, *b as u64),
            ExprKind::None => self.none(),
            ExprKind::Str(s) => self.konst(value::STR, leak(s.clone()) as u64),
            ExprKind::Name(name) => match self.lookup(name) {
                Some(local) => self.load(self.place(local)?)?,
                None => self.read_global(name, line)?,
            },
            ExprKind::Tuple(items) => {
                let array = self.values(items)?;
                self.rt(rt::rhom_tuple as *const () as usize, &[self.int(items.len() as u64), self.to_int(array)?])?
            }
            ExprKind::Unary { op, expr } => {
                let v = self.expr(expr)?;
                let code = UNARY_OPS.iter().position(|o| o == op).unwrap() as u64 | (line as u64) << 8;
                self.check(self.rt(rt::rhom_unary as *const () as usize, &[self.int(code), self.tag(v)?, self.bits(v)?])?)?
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
                let second = self.condition(right)?;
                let more_end = self.here();
                self.b.build_unconditional_branch(end)?;
                self.at(end);
                let bool_t = self.ctx.bool_type();
                let phi = self.b.build_phi(bool_t, "logic")?;
                phi.add_incoming(&[(&bool_t.const_int(!is_and as u64, false), from), (&second, more_end)]);
                let bits = self.b.build_int_z_extend(phi.as_basic_value().into_int_value(), self.i64t, "bits")?;
                self.make(self.int(value::BOOL), bits)?
            }
            ExprKind::Binary { op: "|>", left, right } => {
                // `a |> f(b)` is `f(a, b)`; `a |> f` is `f(a)`.
                let (callee, rest) = match &right.kind {
                    ExprKind::Call { callee, args } => (callee.clone(), args.as_slice()),
                    _ => (right.clone(), &[][..]),
                };
                let mut args = vec![(**left).clone()];
                args.extend(rest.iter().cloned());
                self.expr(&Expr { kind: ExprKind::Call { callee, args }, line })?
            }
            ExprKind::Binary { op: ".." | "..=", .. } => return error(line, "ranges are not implemented yet"),
            ExprKind::Binary { op, left, right } => {
                let a = self.expr(left)?;
                let b = self.expr(right)?;
                let code = BINARY_OPS.iter().position(|o| o == op).unwrap() as u64 | (line as u64) << 8;
                let args = [self.int(code), self.tag(a)?, self.bits(a)?, self.tag(b)?, self.bits(b)?];
                self.check(self.rt(rt::rhom_binary as *const () as usize, &args)?)?
            }
            ExprKind::Call { callee, args } => {
                // `x.f(y)` is `f(x, y)`.
                if let ExprKind::Field { object, name } = &callee.kind {
                    let mut all = vec![(**object).clone()];
                    all.extend(args.iter().cloned());
                    let callee = Box::new(Expr { kind: ExprKind::Name(name.clone()), line: callee.line });
                    return self.expr(&Expr { kind: ExprKind::Call { callee, args: all }, line });
                }
                let f = self.expr(callee)?;
                let argv = self.values(args)?;
                let (tag, bits) = (self.tag(f)?, self.bits(f)?);
                let is_fn = self.b.build_int_compare(IntPredicate::EQ, tag, self.int(value::FN), "is_fn")?;
                let (bad, ok) = (self.block("not_fn"), self.block("call"));
                self.b.build_conditional_branch(is_fn, ok, bad)?;
                self.at(bad);
                self.ret(self.rt(rt::rhom_not_callable as *const () as usize, &[tag, bits, self.int(line as u64)])?)?;
                self.at(ok);
                // `Closure::code` is the first word of the closure.
                let closure = self.to_ptr(bits)?;
                let code = self.load_ptr(closure)?;
                let call_args = [closure.into(), self.int(args.len() as u64).into(), argv.into()];
                let result = self.b.build_indirect_call(self.code_ty, code, &call_args, "result")?;
                self.check(result.try_as_basic_value().unwrap_basic().into_struct_value())?
            }
            ExprKind::Block(body) => {
                self.frame().scopes.push(HashMap::new());
                let mut last = self.none();
                for statement in body {
                    last = self.expr(statement)?;
                }
                self.frame().scopes.pop();
                last
            }
            ExprKind::If { cond, then, els } => {
                let c = self.condition(cond)?;
                let (yes, no, end) = (self.block("then"), self.block("else"), self.block("end"));
                self.b.build_conditional_branch(c, yes, no)?;
                self.at(yes);
                let a = self.expr(then)?;
                let yes_end = self.here();
                self.b.build_unconditional_branch(end)?;
                self.at(no);
                // Without an `else`, the value when the condition is false is `none`.
                let b = match els {
                    Some(e) => self.expr(e)?,
                    None => self.none(),
                };
                let no_end = self.here();
                self.b.build_unconditional_branch(end)?;
                self.at(end);
                let phi = self.b.build_phi(self.value_ty, "if")?;
                phi.add_incoming(&[(&a, yes_end), (&b, no_end)]);
                phi.as_basic_value().into_struct_value()
            }
            ExprKind::Match { subject, arms } => {
                let v = self.expr(subject)?;
                let end = self.block("end");
                let mut results = Vec::new();
                for (pat, body) in arms {
                    let next = self.block("next_arm");
                    self.frame().scopes.push(HashMap::new());
                    self.pattern(pat, v, next, false, false)?;
                    let r = self.expr(body)?;
                    self.frame().scopes.pop();
                    results.push((r, self.here()));
                    self.b.build_unconditional_branch(end)?;
                    self.at(next);
                }
                self.fail("no arm of the match fits the value", line)?;
                self.at(end);
                if results.is_empty() {
                    self.none()
                } else {
                    let phi = self.b.build_phi(self.value_ty, "match")?;
                    for (r, from) in &results {
                        phi.add_incoming(&[(r, *from)]);
                    }
                    phi.as_basic_value().into_struct_value()
                }
            }
            ExprKind::Fn(def) => self.closure(def)?,
            ExprKind::Let { mutable, pattern, value, .. } => {
                let v = self.expr(value)?;
                self.bind(pattern, v, *mutable, false, line)?;
                self.none()
            }
            ExprKind::Assign { target, value } => {
                let ExprKind::Name(name) = &target.kind else {
                    return error(line, "assignment to a field or an index is not implemented yet");
                };
                match self.lookup(name) {
                    Some(local) if local.mutable => {
                        let v = self.expr(value)?;
                        self.b.build_store(self.place(local)?, v)?;
                    }
                    Some(_) => return error(line, format!("`{name}` cannot be assigned: it is not a `var`")),
                    None => match self.globals.get(name) {
                        Some(info) if info.mutable => {
                            let v = self.expr(value)?;
                            self.write_global(name, v)?;
                        }
                        Some(_) => return error(line, format!("`{name}` cannot be assigned: it is not a `var`")),
                        None => return error(line, format!("`{name}` is not defined")),
                    },
                }
                self.none()
            }
            ExprKind::While { cond, body } => {
                let (head, inside, end) = (self.block("while"), self.block("body"), self.block("end"));
                self.b.build_unconditional_branch(head)?;
                self.at(head);
                self.safepoint()?;
                let c = self.condition(cond)?;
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
                self.b.build_store(result, self.none())?;
                let (head, end) = (self.block("loop"), self.block("end"));
                self.b.build_unconditional_branch(head)?;
                self.at(head);
                self.safepoint()?;
                self.frame().loops.push(Loop { continue_to: head, break_to: end, result: Some(result) });
                self.expr(body)?;
                self.frame().loops.pop();
                self.b.build_unconditional_branch(head)?;
                self.at(end);
                self.load(result)?
            }
            ExprKind::Break(val) => {
                let Some(target) = self.frame().loops.last().copied() else {
                    return error(line, "`break` outside a loop");
                };
                match (val, target.result) {
                    (Some(e), Some(slot)) => {
                        let v = self.expr(e)?;
                        self.b.build_store(slot, v)?;
                    }
                    (Some(_), None) => return error(line, "`break` with a value needs a `loop`"),
                    _ => {}
                }
                self.b.build_unconditional_branch(target.break_to)?;
                self.after_jump()
            }
            ExprKind::Continue => {
                let Some(target) = self.frame().loops.last().copied() else {
                    return error(line, "`continue` outside a loop");
                };
                self.b.build_unconditional_branch(target.continue_to)?;
                self.after_jump()
            }
            ExprKind::Return(val) => {
                if self.frame().top {
                    return error(line, "`return` outside a function");
                }
                let v = match val {
                    Some(e) => self.expr(e)?,
                    None => self.none(),
                };
                self.ret(v)?;
                self.after_jump()
            }
            ExprKind::For { .. } => return error(line, "`for` is not implemented yet"),
            ExprKind::Array(_) | ExprKind::Map(_) | ExprKind::Index { .. } => {
                return error(line, "arrays, maps and indexing are not implemented yet")
            }
            ExprKind::Field { .. } => return error(line, "fields are not implemented yet"),
        })
    }
}

// Which names a function takes from its surroundings

/// The direct sub-expressions of an expression.
fn children(e: &Expr) -> Vec<&Expr> {
    fn opt(e: &Option<Box<Expr>>) -> Option<&Expr> {
        e.as_deref()
    }
    match &e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::None
        | ExprKind::Name(_)
        | ExprKind::Continue => vec![],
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
    }
}

/// Names a function uses but does not bind, in order of first use. Some are
/// locals of the enclosing function (its captures); the rest are globals.
fn free_names(def: &FnDef) -> Vec<String> {
    struct Walk {
        scopes: Vec<HashSet<String>>,
        free: Vec<String>,
    }
    impl Walk {
        fn name(&mut self, name: &str) {
            if !self.scopes.iter().any(|s| s.contains(name)) && !self.free.iter().any(|f| f == name) {
                self.free.push(name.to_string());
            }
        }
        fn bind(&mut self, pat: &Pattern) {
            match pat {
                Pattern::Bind(name) => {
                    self.scopes.last_mut().unwrap().insert(name.clone());
                }
                Pattern::Tuple(parts) => parts.iter().for_each(|p| self.bind(p)),
                Pattern::Wildcard | Pattern::Literal(_) => {}
            }
        }
        fn scoped(&mut self, f: impl FnOnce(&mut Self)) {
            self.scopes.push(HashSet::new());
            f(self);
            self.scopes.pop();
        }
        fn expr(&mut self, e: &Expr) {
            match &e.kind {
                ExprKind::Name(name) => self.name(name),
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
    let mut walk = Walk { scopes: vec![def.params.iter().map(|p| p.name.clone()).collect()], free: Vec::new() };
    walk.expr(&def.body);
    walk.free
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
