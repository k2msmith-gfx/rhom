//! The live image: the JIT, the modules and their names, and evaluation of forms.
//!
//! An image is shared between threads. Compiling a form takes the image's
//! lock; running it does not, so a form can be compiled and a function
//! redefined while another thread is inside a long-running call.

use crate::aot::Capture;
use crate::ast::{CCall, Expr, ExprKind, FnDef, Param, Pattern, Type};
use crate::ffi::{self, CType};
use crate::codegen::{is_operator, Codegen, GlobalInfo, Globals, PRELUDE};
use crate::gc;
use crate::types::StructDef;
use crate::diag::{from_another_language, nearest, Diagnostic, Pos};
use crate::jit::Jit;
use crate::lexer::{lex, Tok};
use crate::package::{self, Package};
use crate::parser::parse;
use crate::runtime::{self, take_error, LiveFrame, LiveLocal, Operators, Raised};
use crate::types::Ty;
use crate::value::{Code, Value, ERROR, NONE};
use inkwell::context::{Context, ContextRef};
use llvm_sys::orc2::{LLVMOrcCreateNewThreadSafeContextFromLLVMContext, LLVMOrcDisposeThreadSafeContext};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct Image {
    jit: Jit,
    state: Mutex<State>,
    /// Held while waiting declarations are compiled.
    settling: Mutex<()>,
    /// The operators, which are functions of the prelude. The runtime finds
    /// a program's definitions for its structs here.
    operators: &'static Operators,
    /// Compile functions so that the break prompt can show their locals.
    /// Off under `-O`, or after `set_fast(true)`.
    locals: std::sync::atomic::AtomicBool,
    /// Set while definitions are compiled again for structs that changed.
    recompiling: std::sync::atomic::AtomicBool,
    /// Set in an image that builds a program ahead of time: what its code
    /// refers to, the code itself, and the order it ran in.
    capture: Option<&'static Capture>,
    /// The names of the prelude as they were made, in order: a built program
    /// makes the same ones, and finds each by its place.
    prelude: Vec<crate::prelude::Made>,
}

/// A definition of a function, struct or enum, kept so that it can be
/// compiled again when a struct it relies on is defined again.
#[derive(Clone)]
struct Definition {
    /// The module and the name, with the parameter types of a function: a
    /// definition sent again with the same ones takes this one's place.
    key: (String, String),
    name: String,
    form: Expr,
    source: u32,
    uses: Vec<&'static StructDef>,
    /// The functions it has copies of, with the value each name held then.
    inlines: Vec<(&'static runtime::Global, u64)>,
    /// A struct or an enum: these are compiled again first, since functions use them.
    declares_type: bool,
    /// If compiling it again failed: the newest definitions it was tried
    /// with. It is tried again only once one of those changes.
    failed: Option<Vec<&'static StructDef>>,
}

impl Definition {
    fn stale(&self) -> impl Iterator<Item = &'static StructDef> + '_ {
        self.uses.iter().copied().filter(|d| !d.current.load(std::sync::atomic::Ordering::Acquire))
    }

    /// The newest definitions of the structs it uses that changed.
    fn newest(&self) -> Vec<&'static StructDef> {
        self.stale().map(crate::migrate::latest).collect()
    }

    /// Whether a function it has a copy of has been defined again: its code
    /// still works, through the name, but is compiled again to be fast.
    fn copies_stale(&self) -> bool {
        self.inlines.iter().any(|(global, bits)| global.get().is_none_or(|v| v.bits != *bits))
    }

    /// Whether it should be compiled again.
    fn due(&self) -> bool {
        (self.copies_stale() && self.failed.is_none()) || self.stale().next().is_some() && self.failed.as_ref().is_none_or(|tried| !tried.iter().zip(self.newest()).all(|(a, b)| std::ptr::eq(*a, b)) || tried.len() != self.newest().len())
    }
}

struct State {
    globals: Globals,
    next_form: u32,
    /// Every source text evaluated, with its name, so that an error can show the line it is on.
    /// A text's id is its index plus one.
    sources: Vec<(String, String)>,
    /// The directory in which the file of a module is looked for.
    root: PathBuf,
    /// The libraries opened with `lib`, by module and name.
    libs: HashMap<(String, String), usize>,
    /// Constants and C functions that a file declares and no code has
    /// mentioned yet, by name. One is compiled when it is first mentioned:
    /// a module of bindings declares hundreds, and a program uses a few.
    /// The packages that have been opened, by name.
    packages: HashMap<String, Package>,
    /// The package of the program, if the program has a package file.
    project: Option<String>,
    /// The package each module belongs to; a module of the program itself is not here.
    owners: HashMap<String, String>,
    waiting: HashMap<String, Vec<Waiting>>,
    /// Every name that code given to the image has mentioned. A declaration
    /// of one of these cannot wait: code that reads it may exist already.
    mentioned: HashSet<String>,
    /// The definitions given to the image, in the order they were last given.
    definitions: Vec<Definition>,
}

struct Waiting {
    module: String,
    form: Expr,
    source: u32,
    /// The names the declaration mentions, which are compiled before it.
    needs: Vec<String>,
}

/// What `describe` reports about a name.
pub struct Description {
    pub kind: &'static str,
    pub value: String,
    pub signature: Option<String>,
    pub doc: Option<String>,
}

static WAITING_IMAGE: std::sync::atomic::AtomicPtr<Image> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// How often a waiting thread calls what `while_waiting` was given.
const WAITING_TICK: std::time::Duration = std::time::Duration::from_millis(50);

/// Wait for a value from a channel as `recv` does, calling the program's
/// `while_waiting` function while nothing comes. While it only waits, the
/// collector need not wait for this thread.
pub fn wait_for<T>(queue: &std::sync::mpsc::Receiver<T>) -> Result<T, std::sync::mpsc::RecvError> {
    loop {
        let got = {
            let _waiting = crate::gc::waiting();
            if runtime::has_waiting_hook() { queue.recv_timeout(WAITING_TICK) } else { queue.recv().map_err(|_| std::sync::mpsc::RecvTimeoutError::Disconnected) }
        };
        match got {
            Ok(v) => return Ok(v),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return Err(std::sync::mpsc::RecvError),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let image = WAITING_IMAGE.load(std::sync::atomic::Ordering::Acquire);
                if !image.is_null() {
                    unsafe { &*image }.waiting_tick();
                }
            }
        }
    }
}

thread_local! {
    /// Whether an evaluated form is running on this thread, and the seconds
    /// such forms have run in all.
    static RUN_TIME: (std::cell::Cell<bool>, std::cell::Cell<f64>) = const { (std::cell::Cell::new(false), std::cell::Cell::new(0.0)) };
}

thread_local! {
    /// The image and module of the code this thread is running, innermost
    /// last, for `doc`, `signature` and `apropos`.
    static RUNNING_IN: std::cell::RefCell<Vec<(*const Image, String)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `doc`, `signature` and `apropos`: built-ins that ask the image.
pub fn introspection() -> Vec<crate::graphics::Entry> {
    vec![
        ("doc", "fn doc(f)", "What the `///` lines before a function or struct say about it, or \"\" if there are none. Give the function or struct, `doc(area)`, or its name, `doc(\"geo.area\")`.", 1, builtin_doc),
        ("signature", "fn signature(f)", "How a function or struct is defined, as `fn area(r: float) -> float`; a function with several definitions gives one line for each. Give the function or struct, or its name.", 1, builtin_signature),
        ("apropos", "fn apropos(text)", "The names that contain `text`, whatever its case, sorted: the names this module sees, and the public names of the modules it imports, as `geo.area`.", 1, builtin_apropos),
    ]
}

/// `expand(tree)`: the tree with its macro calls expanded, in the module of the code that asks.
pub fn expand_here(tree: &Expr) -> Result<Expr, Value> {
    let Some((image, module)) = running_in() else {
        return Err(runtime::fail("`expand` asks the image, which this thread cannot reach".into(), 0, Some("call it from code the image runs, not from a thread of its own")));
    };
    let mut e = tree.clone();
    image.expand_macros(&mut e, &module, &mut Vec::new(), 0).map_err(|d| {
        let msg = if d.pos.line > 0 { format!("{} (at line {}, column {})", d.msg, d.pos.line, d.pos.col) } else { d.msg };
        runtime::fail(msg, 0, d.hint.as_deref())
    })?;
    Ok(e)
}

/// The image the code is running in, and its module.
fn running_in() -> Option<(&'static Image, String)> {
    RUNNING_IN.with(|r| r.borrow().last().map(|(image, module)| (unsafe { &**image }, module.clone())))
}

/// What `doc(x)` or `signature(x)` is about: x's description, or the error.
fn described(name: &str, x: Value) -> Result<Description, Value> {
    let Some((image, module)) = running_in() else {
        return Err(runtime::fail(format!("`{name}` asks the image, which this thread cannot reach"), 0, Some("call it from code the image runs, not from a thread of its own")));
    };
    let wanted = match x.tag {
        crate::value::STR => Some(x.as_str().to_string()),
        crate::value::FN => image.name_of(&module, x),
        _ => {
            return Err(runtime::fail(
                format!("`{name}` needs a function or a struct, or its name as a str, but it was given {}", crate::types::Kind::of(x).a()),
                0,
                Some(&format!("as in `{name}(area)`, `{name}(Point)` or `{name}(\"geo.area\")`")),
            ))
        }
    };
    let Some(wanted) = wanted else {
        return Err(runtime::fail(format!("this function has no name, so `{name}` knows nothing about it"), 0, Some("`doc` and `signature` are for a function defined with `fn name`, or a struct")));
    };
    image.describe(&module, &wanted).ok_or_else(|| runtime::fail(format!("`{wanted}` is not defined"), 0, Some("`apropos(\"part of the name\")` lists the names that contain some text")))
}

unsafe extern "C" fn builtin_doc(_: *const crate::value::Closure, _: u64, argv: *const Value) -> Value {
    described("doc", *argv).map_or_else(|e| e, |d| Value::str(d.doc.unwrap_or_default()))
}

unsafe extern "C" fn builtin_signature(_: *const crate::value::Closure, _: u64, argv: *const Value) -> Value {
    described("signature", *argv).map_or_else(|e| e, |d| Value::str(d.signature.unwrap_or(d.value)))
}

unsafe extern "C" fn builtin_apropos(_: *const crate::value::Closure, _: u64, argv: *const Value) -> Value {
    let text = *argv;
    if text.tag != crate::value::STR {
        return runtime::fail(format!("`apropos` needs some text, a str, but it was given {}", crate::types::Kind::of(text).a()), 0, Some("as in `apropos(\"vec\")`"));
    }
    let Some((image, module)) = running_in() else {
        return runtime::fail("`apropos` asks the image, which this thread cannot reach".into(), 0, Some("call it from code the image runs, not from a thread of its own"));
    };
    let names: Vec<Value> = image.apropos(&module, text.as_str()).into_iter().map(Value::str).collect();
    crate::graphics::array_from(Ty::Str, &names).unwrap_or_else(|e| e)
}

fn internal(msg: String) -> Diagnostic {
    Diagnostic::new(format!("internal error: {msg}"), Pos::default())
}

fn leak<T>(x: T) -> &'static T {
    Box::leak(Box::new(x))
}

/// A form without its `pub`.
fn bare(form: &Expr) -> &Expr {
    match &form.kind {
        ExprKind::Pub(inner) => inner,
        _ => form,
    }
}

/// The declaration a form makes, as written: without its `pub`, and for a
/// macro's line before a declaration, the declaration under it.
fn declaration(form: &Expr) -> &Expr {
    let form = bare(form);
    crate::syntax::declared(form).unwrap_or(form)
}

/// A declaration that needs nothing from the forms beside it in order to
/// compile: an `extern fn`, or a constant whose value is written out.
fn plain(form: &Expr) -> bool {
    fn written(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Float(_) | ExprKind::Str(_) | ExprKind::Bool(_) => true,
            ExprKind::Unary { expr, .. } => written(expr),
            _ => false,
        }
    }
    match &bare(form).kind {
        ExprKind::Extern(_) => true,
        // One with a type written is checked against it now, so that a
        // wrong value is an error when the file loads, used or not.
        ExprKind::Let { mutable: false, pattern: Pattern::Bind(_), ty: None, value } => written(value),
        _ => false,
    }
}

/// The names written in a text, each with the place of its token. A name
/// inside the `{...}` of a string counts, at the place of the string.
fn names_written(src: &str) -> Vec<(Pos, String)> {
    let mut out = Vec::new();
    for t in lex(src).map(|l| l.tokens).unwrap_or_default() {
        match t.tok {
            Tok::Ident(name) => out.push((t.pos, name)),
            Tok::Template(pieces) => {
                for piece in pieces {
                    if let crate::lexer::Piece::Code { src, .. } = piece {
                        out.extend(names_written(&src).into_iter().map(|(_, name)| (t.pos, name)));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The names written in a text.
fn words(src: &str) -> HashSet<String> {
    names_written(src).into_iter().map(|(_, name)| name).collect()
}

/// The name that the last form of a text defines, as the prompt shows it
/// once the definition has run: a function, a struct or an enum.
pub fn defined_name(src: &str) -> Option<String> {
    let forms = parse(src).ok()?;
    match &declaration(forms.last()?).kind {
        ExprKind::Fn(def) => def.name.clone(),
        ExprKind::Struct(decl) => Some(decl.name.clone()),
        ExprKind::Enum(decl) => Some(decl.name.clone()),
        _ => None,
    }
}

/// A declaration that can be compiled when it is first mentioned.
fn can_wait(form: &Expr) -> bool {
    plain(form) || matches!(bare(form).kind, ExprKind::Struct(_))
}

fn defined_names(form: &Expr) -> Vec<String> {
    fn bound(pattern: &Pattern, out: &mut Vec<String>) {
        match pattern {
            Pattern::Bind(name) => out.push(name.clone()),
            Pattern::Tuple(parts) | Pattern::Struct(_, parts) => parts.iter().for_each(|p| bound(p, out)),
            Pattern::Wildcard | Pattern::Literal(_) => {}
        }
    }
    let mut names = Vec::new();
    match &declaration(form).kind {
        ExprKind::Fn(def) => names.extend(def.name.clone()),
        ExprKind::Struct(decl) => names.push(decl.name.clone()),
        ExprKind::Enum(decl) => {
            names.push(decl.name.clone());
            names.extend(decl.variants.iter().map(|(v, _)| v.name.clone()));
        }
        ExprKind::Extern(decl) => names.push(decl.name.clone()),
        ExprKind::Let { pattern, .. } => bound(pattern, &mut names),
        _ => {}
    }
    names
}

impl Image {
    #[cfg(test)]
    pub fn new() -> Result<Image, String> {
        Image::with(true)
    }

    /// `locals` false gives faster code whose locals the break prompt cannot show.
    pub fn with(locals: bool) -> Result<Image, String> {
        Image::make(locals, None)
    }

    /// An image whose code can be built into a program that runs without
    /// it (`build`). It compiles and runs forms as any image does.
    pub fn capturing(target: crate::aot::For) -> Result<Image, String> {
        Image::make(false, Some(target))
    }

    fn make(locals: bool, capturing: Option<crate::aot::For>) -> Result<Image, String> {
        let mut globals = Globals::default();
        let prelude = crate::prelude::build();
        let made = prelude.made();
        for entry in prelude.entries {
            let info = GlobalInfo { global: entry.global, mutable: false, ty: None, declared: true, public: true, generic: entry.generic, strukt: entry.strukt };
            globals.module(PRELUDE).names.insert(entry.name, info);
        }
        let operators = prelude.operators;
        let root = std::env::current_dir().unwrap_or_default();
        let state = State { globals, next_form: 0, sources: Vec::new(), root, libs: HashMap::new(), packages: HashMap::new(), project: None, owners: HashMap::new(), waiting: HashMap::new(), mentioned: HashSet::new(), definitions: Vec::new() };
        let jit = Jit::new()?;
        let capture = capturing.map(Capture::new);
        if let Some(capture) = capture {
            // The code names the runtime's functions, its flag and the table of objects.
            let mut names = crate::rtabi::table();
            names.push((crate::rtabi::SAFEPOINT_FLAG, &runtime::SAFEPOINT as *const _ as usize));
            names.push((crate::rtabi::OBJECTS, capture.table_address()));
            // A trampoline that the build writes calls this one by name.
            names.push(("rhom_callback_run", ffi::rhom_callback_run as *const () as usize));
            jit.define(&names)?;
        }
        Ok(Image {
            jit,
            settling: Mutex::new(()),
            state: Mutex::new(state),
            operators: leak(operators),
            locals: std::sync::atomic::AtomicBool::new(locals),
            recompiling: std::sync::atomic::AtomicBool::new(false),
            capture,
            prelude: made,
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        // The state stays consistent if a thread panics while holding it.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    // Looking at the image

    /// The current value of a name as written in a module, if it has been defined.
    fn global(&self, module: &str, name: &str) -> Option<Value> {
        self.settle(&[name.rsplit('.').next().unwrap_or(name).to_string()].into()).ok()?;
        let state = self.state();
        let home = state.globals.home_of(module, name);
        state.globals.get(&home, name)?.global.get()
    }

    /// What this image has kept of the program it loaded, for `link::build`.
    /// `module` is the program's own: its `main` is what the built program calls.
    pub fn built(&self, module: &str) -> Result<crate::link::Built, String> {
        let capture = self.capture.ok_or("this image does not keep its code, so it cannot build a program")?;
        // A `main` that nothing has mentioned yet may still be waiting to be compiled.
        let _ = self.global(module, "main");
        let state = self.state();
        let home = state.globals.home_of(module, "main");
        let main = state.globals.get(&home, "main").filter(|g| g.declared && g.generic.is_some()).map(|g| g.global);
        let (objects, modules, runs, libs) = capture.take();
        let entries = runs.iter().map(|r| r.symbol.clone()).collect();
        let holds = runs.into_iter().map(|r| r.holds).collect();
        let (snapshot, callbacks) = crate::frozen::freeze(&objects, &self.prelude, holds, state.sources.clone(), main, libs);
        Ok(crate::link::Built { snapshot, modules, entries, callbacks, target: capture.target })
    }

    /// The names of the declarations that are still waiting, sorted.
    #[cfg(test)]
    fn waiting(&self) -> Vec<String> {
        let mut names: Vec<String> = self.state().waiting.iter().filter(|(_, w)| !w.is_empty()).map(|(name, _)| name.clone()).collect();
        names.sort();
        names
    }

    pub fn is_defined(&self, module: &str, name: &str) -> bool {
        self.global(module, name).is_some()
    }

    /// The names that can be written in a module and start with `prefix`, sorted.
    pub fn names(&self, module: &str, prefix: &str) -> Vec<String> {
        let state = self.state();
        let waiting = state.waiting.iter().filter(|(_, w)| w.iter().any(|w| w.module == module)).map(|(name, _)| name.clone());
        let mut names: Vec<String> = state.globals.visible(module).into_iter().chain(waiting).filter(|n| n.starts_with(prefix)).collect();
        names.sort();
        names.dedup();
        names
    }

    /// Whether code is compiled fast, as under `-O`: without the locals the
    /// break prompt shows.
    pub fn fast(&self) -> bool {
        !self.locals.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Compile fast code from now on, as `-O` does, or code that keeps its
    /// locals again; what is defined already is compiled again the new way,
    /// as `seal` compiles a module again. A sealed module stays as it is.
    /// What is running now goes on with the code it has.
    pub fn set_fast(&self, fast: bool) -> Result<(), Diagnostic> {
        if self.locals.swap(!fast, std::sync::atomic::Ordering::AcqRel) != fast {
            return Ok(());
        }
        let defined: Vec<Definition> = {
            let state = self.state();
            state.definitions.iter().filter(|d| !d.declares_type && !state.globals.modules.get(&d.key.0).is_some_and(|m| m.sealed)).cloned().collect()
        };
        let _evaluating = gc::active();
        for d in defined {
            self.run(&d.form, d.source, &d.key.0, Vec::new())?;
        }
        Ok(())
    }

    /// Whether a module is sealed, and the file it is loaded from.
    pub fn sealed(&self, module: &str) -> Option<Option<std::path::PathBuf>> {
        self.state().globals.modules.get(module).filter(|m| m.sealed).map(|m| m.file.clone())
    }

    /// The name a function or struct value is held by: in `module` if it is
    /// seen there, or else in any module, as `m.name`. None for a function
    /// without a name.
    pub fn name_of(&self, module: &str, v: Value) -> Option<String> {
        let state = self.state();
        let holds = |m: &str, name: &str| state.globals.get(m, name).is_some_and(|g| g.declared && g.global.get().is_some_and(|held| held.tag == v.tag && held.bits == v.bits));
        if let Some(name) = state.globals.visible(module).into_iter().find(|n| { let home = state.globals.home_of(module, n); holds(&home, n) }) {
            return Some(name);
        }
        let mut modules: Vec<&String> = state.globals.modules.keys().collect();
        modules.sort();
        modules.into_iter().find_map(|m| state.globals.modules[m].names.keys().find(|n| holds(m, n)).map(|n| format!("{m}.{n}")))
    }

    /// The names that contain `text`, whatever its case: those seen in
    /// `module`, and the public names of the modules it imports, as `q.name`.
    pub fn apropos(&self, module: &str, text: &str) -> Vec<String> {
        let text = text.to_lowercase();
        let mut found: Vec<String> = self.names(module, "");
        let state = self.state();
        if let Some(m) = state.globals.modules.get(module) {
            for (q, target) in &m.qualifiers {
                if let Some(t) = state.globals.modules.get(target) {
                    found.extend(t.names.iter().filter(|(n, g)| g.declared && g.public && !is_operator(n)).map(|(n, _)| format!("{q}.{n}")));
                }
            }
        }
        found.retain(|n| n.to_lowercase().contains(&text));
        found.sort();
        found.dedup();
        found
    }

    pub fn describe(&self, module: &str, name: &str) -> Option<Description> {
        // `m.name`, where m is an import of the module.
        if let Some((q, rest)) = name.rsplit_once('.') {
            let target = {
                let state = self.state();
                let found = state.globals.modules.get(module)?.qualifiers.get(q).cloned()?;
                state.globals.qualified(&found, rest)
            };
            return self.describe(&target, rest);
        }
        let _evaluating = gc::active();
        let v = self.global(module, name)?;
        let state = self.state();
        let home = state.globals.home_of(module, name);
        let info = state.globals.get(&home, name)?;
        if let Some(def) = info.strukt {
            return Some(Description { kind: "struct", value: def.heading(), signature: Some(def.heading()), doc: def.doc() });
        }
        let cases = info.generic.map(|g| g.state().cases.clone()).unwrap_or_default();
        let signature = if cases.is_empty() { None } else { Some(cases.iter().map(|c| c.heading.as_str()).collect::<Vec<_>>().join("\n")) };
        let doc = cases.iter().find_map(|c| c.doc.clone()).or_else(|| runtime::CONSTANTS.iter().find(|c| c.0 == name).map(|c| c.2.to_string()));
        Some(Description { kind: v.type_name(), value: v.repr(), signature, doc })
    }

    /// A packed position as text: `scene.rhom:3:8`.
    pub fn place(&self, at: u64) -> String {
        let (source, pos) = runtime::unpack(at);
        let state = self.state();
        match source.checked_sub(1).and_then(|i| state.sources.get(i as usize)) {
            Some((name, _)) if pos.line > 0 => format!("{name}:{}:{}", pos.line, pos.col),
            _ => "?".to_string(),
        }
    }

    /// A packed position as (the name its text was given under, line,
    /// column): what an editor needs to open the file there.
    pub fn source_place(&self, at: u64) -> Option<(String, u32, u32)> {
        let (source, pos) = runtime::unpack(at);
        let state = self.state();
        let (name, _) = state.sources.get(source.checked_sub(1)? as usize)?;
        (pos.line > 0).then(|| (name.clone(), pos.line, pos.col))
    }

    /// Where the functions, structs and enums called `name` were defined:
    /// (the module, how it begins as `fn area`, the source's name, line,
    /// column), those of `module` first. `geo.area` is looked for as `area`
    /// in the module `geo`.
    pub fn definition_sites(&self, module: &str, name: &str) -> Vec<(String, String, String, u32, u32)> {
        let (want_module, name) = match name.rsplit_once('.') {
            Some((m, n)) => (Some(m), n),
            None => (None, name),
        };
        let state = self.state();
        let mut out: Vec<(String, String, String, u32, u32)> = state
            .definitions
            .iter()
            .filter(|d| d.name == name && want_module.is_none_or(|m| d.key.0 == m || d.key.0.ends_with(&format!(".{m}"))))
            .filter_map(|d| {
                let (file, _) = state.sources.get(d.source.checked_sub(1)? as usize)?;
                let what = match &declaration(&d.form).kind {
                    ExprKind::Fn(_) => "fn",
                    ExprKind::Struct(_) => "struct",
                    _ => "enum",
                };
                Some((d.key.0.clone(), format!("{what} {name}"), file.clone(), d.form.pos.line, d.form.pos.col))
            })
            .collect();
        out.sort_by_key(|d| d.0 != module);
        out
    }

    /// Where the definitions in the image use `name`, for an editor's
    /// cross-references: each as (module, what it is, file, line, column).
    /// `kind` is what is looked for: "calls" (the functions that call it),
    /// "references" (that use it in any way), "sets" (that assign it), or
    /// "calls-who" (the calls made inside the function `name` itself).
    /// `geo.area` is `area` of the module geo, as a call writes it.
    pub fn uses_of(&self, kind: &str, name: &str) -> Vec<(String, String, String, u32, u32)> {
        let (want_module, name) = match name.rsplit_once('.') {
            Some((m, n)) => (Some(m), n),
            None => (None, name),
        };
        let is_it = |m: Option<&str>, n: &str| n == name && (want_module.is_none() || m.is_none() || m == want_module || m.is_some_and(|m| want_module.is_some_and(|w| m.ends_with(&format!(".{w}")))));
        let state = self.state();
        let mut out = Vec::new();
        for d in &state.definitions {
            let ExprKind::Fn(def) = &declaration(&d.form).kind else { continue };
            if kind == "calls-who" && (d.name != name || want_module.is_some_and(|m| d.key.0 != m && !d.key.0.ends_with(&format!(".{m}")))) {
                continue;
            }
            let Some((file, _)) = d.source.checked_sub(1).and_then(|i| state.sources.get(i as usize)) else { continue };
            // A parameter or local of the same name is not it: only the
            // names the function does not bind itself count.
            let free: std::collections::HashSet<*const Expr> = crate::codegen::free_uses(def).into_iter().map(|e| e as *const Expr).collect();
            let qualifiers = state.globals.modules.get(&d.key.0).map(|m| &m.qualifiers);
            // `geo` in `geo.area`, as the module it names here, if it does.
            let module_of = |e: &Expr| -> Option<String> {
                match &e.kind {
                    ExprKind::Name(q) if free.contains(&(e as *const Expr)) => qualifiers.and_then(|qs| qs.get(q)).cloned(),
                    _ => None,
                }
            };
            // `area`, or `geo.area`: (its module, if written, and the name),
            // when that is a name of the image and not a local.
            let names = |e: &Expr| -> Option<(Option<String>, String)> {
                match &e.kind {
                    // A bare name is of the module it was imported from, or this one's, or the prelude's.
                    ExprKind::Name(n) if free.contains(&(e as *const Expr)) => {
                        let home = state.globals.modules.get(&d.key.0).and_then(|m| m.imported.get(n)).cloned().unwrap_or_else(|| state.globals.qualified(&d.key.0, n));
                        Some((Some(home), n.clone()))
                    }
                    ExprKind::Field { object, name } => module_of(object).map(|m| (Some(m), name.clone())),
                    _ => None,
                }
            };
            let mut found: Vec<(String, Pos)> = Vec::new();
            let mut todo = vec![&def.body];
            while let Some(e) = todo.pop() {
                match &e.kind {
                    ExprKind::Call { callee, .. } => {
                        // `x.f(y)`, where x is a value and not a module, calls `f`.
                        let called = names(callee).or_else(|| match &callee.kind {
                            ExprKind::Field { name, .. } => Some((None, name.clone())),
                            _ => None,
                        });
                        match called {
                            Some((_, n)) if kind == "calls-who" => {
                                // As the call writes it: `geo.area`, or `area`.
                                let written = match &callee.kind {
                                    ExprKind::Field { object, .. } if module_of(object).is_some() => match &object.kind {
                                        ExprKind::Name(q) => format!("{q}.{n}"),
                                        _ => n.clone(),
                                    },
                                    _ => n.clone(),
                                };
                                found.push((format!("calls {written}"), callee.pos))
                            }
                            Some((m, n)) if kind == "calls" && is_it(m.as_deref(), &n) => found.push((format!("fn {}", d.name), callee.pos)),
                            // `x.f(y)` uses `f` too, where x is a value and not a module.
                            Some((None, n)) if kind == "references" && is_it(None, &n) => found.push((format!("fn {}", d.name), callee.pos)),
                            _ => {}
                        }
                    }
                    ExprKind::Assign { target, .. } if kind == "sets" => {
                        if names(target).is_some_and(|(m, n)| is_it(m.as_deref(), &n)) {
                            found.push((format!("fn {}", d.name), target.pos));
                        }
                    }
                    ExprKind::Name(_) | ExprKind::Field { .. } if kind == "references" => {
                        if let Some((m, n)) = names(e) {
                            if is_it(m.as_deref(), &n) {
                                found.push((format!("fn {}", d.name), e.pos));
                            }
                            if m.is_some() {
                                continue;
                            }
                        }
                    }
                    _ => {}
                }
                let mut inside = crate::codegen::children(e);
                inside.reverse();
                todo.extend(inside);
            }
            found.sort_by_key(|(_, p)| (p.line, p.col));
            out.extend(found.into_iter().map(|(what, p)| (d.key.0.clone(), what, file.clone(), p.line, p.col)));
        }
        out
    }

    /// The module a file's text is compiled in when an editor sends it: the
    /// loaded module whose file it is, else its path below the program's
    /// directory, dotted (`scene/geometry.rhom` is `scene.geometry`), else
    /// the file's name.
    pub fn module_for(&self, path: &Path) -> String {
        let abs = |p: &Path| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
        let file = abs(path);
        let state = self.state();
        if let Some((name, _)) = state.globals.modules.iter().find(|(_, m)| m.file.as_deref().map(abs).as_ref() == Some(&file)) {
            return name.clone();
        }
        if let Ok(rel) = file.strip_prefix(abs(&state.root)) {
            let parts: Vec<String> = rel.with_extension("").components().filter_map(|c| c.as_os_str().to_str().map(String::from)).collect();
            if !parts.is_empty() {
                return parts.join(".");
            }
        }
        path.file_stem().map_or("main".to_string(), |s| s.to_string_lossy().into_owned())
    }

    /// Evaluate a source text in a module and return the value of its last
    /// form, pinned so the collector keeps it: the caller unpins it.
    pub fn eval_value(&self, src: &str, name: &str, module: &str) -> Result<Value, Diagnostic> {
        let source = self.add_source(name, src);
        let with_source = |mut d: Diagnostic| {
            d.source = source;
            d
        };
        let forms = parse(src).map_err(with_source)?;
        self.settle(&words(src))?;
        let _evaluating = gc::active();
        let mut module = module.to_string();
        let mut last = Value::NONE;
        for (i, form) in forms.iter().enumerate() {
            let definition = matches!(declaration(form).kind, ExprKind::Fn(_) | ExprKind::Struct(_) | ExprKind::Enum(_) | ExprKind::Let { .. } | ExprKind::Reload(_) | ExprKind::Reset(_) | ExprKind::Import { .. } | ExprKind::Seal(_) | ExprKind::Lib { .. } | ExprKind::In(_));
            if i + 1 == forms.len() && !definition {
                last = self.run(form, source, &module, Vec::new())?;
            } else {
                self.eval_form(form, source, &mut module, false)?;
            }
        }
        gc::pin(last);
        Ok(last)
    }

    /// The running functions as lines, innermost first: `[0] area  at scene.rhom:3:8`.
    pub fn backtrace(&self, trace: &[(String, u64)]) -> Vec<String> {
        let width = trace.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
        trace.iter().enumerate().map(|(i, (name, at))| format!("[{i}] {name:width$}  at {}", self.place(*at))).collect()
    }

    /// The report for an error: the source line it points at, and for an
    /// error inside a function, the calls that led there.
    pub fn render(&self, d: &Diagnostic) -> String {
        let mut out = {
            let state = self.state();
            match d.source.checked_sub(1).and_then(|i| state.sources.get(i as usize)) {
                Some((name, text)) => d.render(name, Some(text)),
                None => d.render("?", None),
            }
        };
        if d.trace.len() > 1 {
            out.push_str("\n  backtrace:");
            for line in self.backtrace(&d.trace) {
                out.push_str(&format!("\n    {line}"));
            }
        }
        out
    }

    /// How a function or struct is defined, as a note for an error about a call to it.
    fn definition_note(&self, module: &str, name: &str) -> Option<String> {
        let state = self.state();
        let home = state.globals.home_of(module, name);
        let homes = std::iter::once(&home).chain(state.globals.modules.keys());
        let info = homes.filter_map(|m| state.globals.get(m, name)).find(|g| g.declared && (g.generic.is_some() || g.strukt.is_some()))?;
        if let Some(def) = info.strukt {
            return Some(format!("`{name}` is defined as `{}`", def.heading()));
        }
        let headings = info.generic?.headings();
        match &headings[..] {
            [] => None,
            [one] => Some(format!("`{name}` is defined as `{one}`")),
            many => Some(format!("`{name}` has these definitions: {}", many.iter().map(|h| format!("`{h}`")).collect::<Vec<_>>().join(", "))),
        }
    }

    /// An error raised while code ran, as a report. This is where the image
    /// adds what only it knows: names that are close to a misspelt one, and
    /// how a function that was called wrongly is defined.
    fn diagnose(&self, raised: Raised, module: &str) -> Diagnostic {
        let (source, pos) = runtime::unpack(raised.at);
        let mut d = Diagnostic::new(raised.msg, pos);
        d.source = source;
        d.hint = raised.hint;
        d.interrupted = raised.interrupted;
        d.trace = raised.trace;
        d.broke = raised.broke;
        let gone = raised.unbound.as_ref().and_then(|name| {
            let globals = &self.state().globals;
            globals.gone_kind(&globals.home_of(module, name), name)
        });
        if let (Some(name), Some(def)) = (&raised.unbound, gone) {
            d.msg = format!("`{name}` is no longer a kind of `{}`: the enum was defined again without it", def.name);
            d.hint = Some(runtime::enum_made(def).1);
        } else if let Some(name) = &raised.unbound {
            let names = self.names(module, "");
            d.hint = Some(match (from_another_language(name), nearest(name, names.iter().map(String::as_str))) {
                (Some(other), _) => other.to_string(),
                (None, Some(near)) => format!("did you mean `{near}`?"),
                (None, None) => format!("define it before this line runs, with `let {name} = ...` or `fn {name}() {{ ... }}`"),
            });
        }
        if let Some(callee) = &raised.callee {
            d.note = self.definition_note(module, callee);
        }
        d
    }

    // Evaluating

    fn add_source(&self, name: &str, text: &str) -> u32 {
        let mut state = self.state();
        state.sources.push((name.to_string(), text.to_string()));
        state.sources.len() as u32
    }

    /// Compile one form in a module and run it. `frame` holds the locals of
    /// a stopped function, for a form typed at the break prompt.
    fn run(&self, form: &Expr, source: u32, module: &str, frame: Vec<LiveLocal>) -> Result<Value, Diagnostic> {
        self.run_together(&[form], source, module, frame)
    }

    /// Compile several forms as one piece of code, then run them in order.
    /// The value is the last form's. Many small forms cost far less this
    /// way than one at a time; if one does not compile, none has run.
    /// The seconds this thread has spent running the code of evaluated forms,
    /// compiling them left out: what `,time` reports. Code that evaluates
    /// more code is counted once.
    pub fn run_seconds() -> f64 {
        RUN_TIME.with(|t| t.1.get())
    }

    fn run_together(&self, forms: &[&Expr], source: u32, module: &str, frame: Vec<LiveLocal>) -> Result<Value, Diagnostic> {
        // Macro calls and quotes first, which run code: the lock is not held for that.
        let mut macros: Vec<Vec<(&'static runtime::Global, u64)>> = Vec::new();
        let mut expanded: Vec<Option<Expr>> = Vec::new();
        for form in forms {
            let mut uses = Vec::new();
            expanded.push(if crate::syntax::has_macros(form) {
                let mut e = (*form).clone();
                self.expand_macros(&mut e, module, &mut uses, 0).map_err(|mut d| {
                    if d.source == 0 {
                        d.source = source;
                    }
                    d
                })?;
                Some(e)
            } else {
                None
            });
            macros.push(uses);
        }
        let originals = forms;
        // What a macro made of a declaration may be several definitions: each
        // is a form of its own, public if the declaration was. `pieces` has
        // each form to compile with the form as written that it came from.
        let mut pieces: Vec<(usize, std::borrow::Cow<Expr>)> = Vec::new();
        for (k, (form, made)) in forms.iter().zip(expanded).enumerate() {
            match made {
                Some(made) if crate::syntax::declared(bare(form)).is_some() => {
                    let (public, pos, inner) = match made.kind {
                        ExprKind::Pub(inner) => (true, made.pos, *inner),
                        kind => (false, made.pos, Expr { kind, pos: made.pos }),
                    };
                    let items = match inner.kind {
                        ExprKind::Block(items) if !items.is_empty() => items,
                        kind => vec![Expr { kind, pos: inner.pos }],
                    };
                    for item in items {
                        let defines = matches!(&item.kind, ExprKind::Fn(def) if def.name.is_some()) || matches!(item.kind, ExprKind::Struct(_) | ExprKind::Enum(_) | ExprKind::Let { .. });
                        let item = if public && defines { Expr { kind: ExprKind::Pub(Box::new(item)), pos } } else { item };
                        pieces.push((k, std::borrow::Cow::Owned(item)));
                    }
                }
                Some(made) => pieces.push((k, std::borrow::Cow::Owned(made))),
                None => pieces.push((k, std::borrow::Cow::Borrowed(*form))),
            }
        }
        let forms: Vec<&Expr> = pieces.iter().map(|(_, piece)| piece.as_ref()).collect();
        let forms = &forms[..];
        let mut used = Vec::new();
        let entries = unsafe {
            // What the compiler makes (constants, definitions) is kept for good.
            let _constants = gc::permanent();
            let mut state = self.state();
            let id = state.next_form;
            state.next_form += forms.len() as u32;
            // ORC adopts the context we create, so inkwell must not dispose it.
            let owned = Context::create();
            let raw = owned.raw();
            std::mem::forget(owned);
            let tsctx = LLVMOrcCreateNewThreadSafeContextFromLLVMContext(raw);
            // A sealed module keeps only the name and place of each frame, not its locals.
            let locals = self.locals.load(std::sync::atomic::Ordering::Acquire) && !state.globals.modules.get(module).is_some_and(|m| m.sealed);
            if let Some(capture) = self.capture {
                capture.begin();
            }
            let mut cg = Codegen::new(ContextRef::new(raw), &mut state.globals, id, source, module, locals, frame, self.capture);

            let compiled = forms.iter().enumerate().map(|(k, form)| {
                cg.used.borrow_mut().clear();
                cg.inlined.borrow_mut().clear();
                let symbol = cg.another(form, id + k as u32);
                // A function is compiled again when a macro it calls is defined again, as when one it has a copy of is.
                let mut inlined = std::mem::take(&mut *cg.inlined.borrow_mut());
                inlined.extend(macros[pieces[k].0].iter().copied());
                used.push((std::mem::take(&mut *cg.used.borrow_mut()), inlined));
                symbol
            }).collect::<Result<Vec<String>, Diagnostic>>().and_then(|symbols| {
                cg.module.verify().map_err(|e| internal(format!("the generated code is invalid: {}", e.to_string())))?;
                // Kept as it is before the optimiser makes it code for this machine.
                if let Some(capture) = self.capture {
                    capture.compiled(cg.module.write_bitcode_to_memory().as_slice().to_vec());
                }
                self.jit.optimise(&cg.module).map_err(internal)?;
                Ok(symbols)
            });
            match compiled {
                Ok(symbols) => {
                    let first = self.jit.add(cg.into_module(), tsctx, &symbols[0]).map_err(internal)?;
                    let mut entries = vec![(first, symbols[0].clone())];
                    for symbol in &symbols[1..] {
                        entries.push((self.jit.lookup(symbol).map_err(internal)?, symbol.clone()));
                    }
                    entries
                }
                Err(d) => {
                    drop(cg);
                    LLVMOrcDisposeThreadSafeContext(tsctx);
                    return Err(d);
                }
            }
        };

        let mut v = Value::NONE;
        for (k, (entry, symbol)) in entries.into_iter().enumerate() {
            if let Some(capture) = self.capture {
                capture.running(&symbol, k == 0);
            }
            let code: Code = unsafe { std::mem::transmute(entry) };
            let evaluation = runtime::enter_eval(self.operators);
            let jit = ffi::enter(&self.jit);
            RUNNING_IN.with(|r| r.borrow_mut().push((self as *const Image, module.to_string())));
            let outermost = RUN_TIME.with(|t| !t.0.replace(true));
            let started = std::time::Instant::now();
            v = unsafe { code(std::ptr::null(), 0, std::ptr::null()) };
            if outermost {
                RUN_TIME.with(|t| {
                    t.0.set(false);
                    t.1.set(t.1.get() + started.elapsed().as_secs_f64());
                });
            }
            RUNNING_IN.with(|r| r.borrow_mut().pop());
            ffi::enter(jit);
            runtime::leave_eval(evaluation);
            if v.tag == ERROR {
                return Err(self.diagnose(take_error(), module));
            }
        }
        // What is kept is the form as written, so compiling it again expands its macros again.
        let mut kept: Vec<(Vec<&'static StructDef>, Vec<(&'static runtime::Global, u64)>)> = originals.iter().map(|_| (Vec::new(), Vec::new())).collect();
        for ((k, _), (uses, inlines)) in pieces.iter().zip(used) {
            kept[*k].0.extend(uses);
            kept[*k].1.extend(inlines);
        }
        self.remember(originals, kept, source, module);
        if !self.recompiling.load(std::sync::atomic::Ordering::Acquire) {
            self.recompile();
        }
        Ok(v)
    }

    /// Keep the definitions among `forms`, with the structs each relies on.
    #[allow(clippy::type_complexity)]
    fn remember(&self, forms: &[&Expr], used: Vec<(Vec<&'static StructDef>, Vec<(&'static runtime::Global, u64)>)>, source: u32, module: &str) {
        let mut state = self.state();
        for (form, (uses, inlines)) in forms.iter().zip(used) {
            let (name, detail, declares_type) = match &declaration(form).kind {
                ExprKind::Fn(def) if def.name.is_some() => (def.name.clone().unwrap(), format!("{:?}", def.params.iter().map(|p| &p.ty).collect::<Vec<_>>()), false),
                ExprKind::Struct(decl) => (decl.name.clone(), String::new(), true),
                ExprKind::Enum(decl) => (decl.name.clone(), String::new(), true),
                _ => continue,
            };
            let key = (module.to_string(), format!("{name} {detail}"));
            state.definitions.retain(|d| d.key != key);
            state.definitions.push(Definition { key, name, form: (*form).clone(), source, uses, inlines, declares_type, failed: None });
        }
    }

    /// Compile again the definitions that rely on a struct or an enum that
    /// has been defined again with other fields: structs and enums first,
    /// which may change more, then functions. One that no longer compiles
    /// keeps the old definition, and a note shows why.
    fn recompile(&self) {
        let stale = |state: &State| state.definitions.iter().any(Definition::due);
        if !stale(&self.state()) {
            return;
        }
        self.recompiling.store(true, std::sync::atomic::Ordering::Release);
        let mut tries: HashMap<(String, String), u32> = HashMap::new();
        let (mut again, mut failed) = (Vec::<String>::new(), Vec::<(String, Vec<String>, Diagnostic)>::new());
        loop {
            let pending: Vec<Definition> = {
                let state = self.state();
                let waiting: Vec<&Definition> = state.definitions.iter().filter(|d| d.due() && tries.get(&d.key).copied().unwrap_or(0) < 3).collect();
                let types: Vec<&Definition> = waiting.iter().copied().filter(|d| d.declares_type).collect();
                if types.is_empty() { waiting } else { types }.into_iter().cloned().collect()
            };
            if pending.is_empty() {
                break;
            }
            for d in pending {
                *tries.entry(d.key.clone()).or_insert(0) += 1;
                // A kind of an enum is named by its enum.
                let mut old: Vec<String> = Vec::new();
                for s in d.stale() {
                    let name = format!("`{}`", s.owner.get().map_or(&s.name, |o| &o.name));
                    if !old.contains(&name) {
                        old.push(name);
                    }
                }
                // Compiled again only for its copies, it changes nothing that shows.
                let quiet = d.stale().next().is_none();
                match self.run(&d.form, d.source, &d.key.0, Vec::new()) {
                    Ok(_) if quiet => {}
                    Ok(_) => {
                        if !again.contains(&d.name) {
                            again.push(d.name.clone());
                        }
                    }
                    Err(e) => {
                        // It is not tried again until a struct it uses changes again.
                        tries.insert(d.key.clone(), 3);
                        if let Some(kept) = self.state().definitions.iter_mut().find(|k| k.key == d.key) {
                            kept.failed = Some(d.newest());
                        }
                        failed.push((d.name.clone(), old, e));
                    }
                }
            }
        }
        self.recompiling.store(false, std::sync::atomic::Ordering::Release);
        if !again.is_empty() {
            let names: Vec<String> = again.iter().map(|n| format!("`{n}`")).collect();
            runtime::say(&format!("note: compiled again for the new definitions: {}", names.join(", ")));
        }
        for (name, old, e) in failed {
            let (list, ones) = match old.split_last() {
                Some((last, rest)) if !rest.is_empty() => (format!("{} and {last}", rest.join(", ")), "ones"),
                _ => (old.join(""), "one"),
            };
            runtime::say(&format!("note: `{name}` still uses the old {list}, because it does not compile with the new {ones}:"));
            runtime::say(self.render(&e).trim_end());
        }
    }

    /// Expand the macro calls in `e`, and compile its quotes into calls of
    /// `%quote`. Each macro called is added to `uses`, with the function it
    /// was then, so that what calls it is compiled again when it changes.
    fn expand_macros(&self, e: &mut Expr, module: &str, uses: &mut Vec<(&'static runtime::Global, u64)>, depth: u32) -> Result<(), Diagnostic> {
        match &mut e.kind {
            ExprKind::Quote(body) => {
                let (id, mut holes) = crate::syntax::template(body);
                for hole in &mut holes {
                    self.expand_macros(hole, module, uses, depth)?;
                }
                let pos = e.pos;
                let args = std::iter::once(Expr { kind: ExprKind::Int(id as i64), pos }).chain(holes).collect();
                *e = Expr { kind: ExprKind::Call { callee: Box::new(Expr { kind: ExprKind::Name(crate::syntax::QUOTE.into()), pos }), args }, pos };
                Ok(())
            }
            ExprKind::MacroCall { callee, args } => {
                let pos = e.pos;
                let written = crate::parser::macro_name(callee);
                // Of the macros on the lines before a declaration, the one nearest it works first.
                let before_declaration = matches!(args.last(), Some(last) if matches!(&last.kind, ExprKind::Fn(def) if def.name.is_some()) || matches!(last.kind, ExprKind::Struct(_) | ExprKind::Enum(_)) || crate::syntax::declared(last).is_some());
                let alone = args.len() == 1;
                if let Some(last) = args.last_mut().filter(|last| crate::syntax::declared(last).is_some()) {
                    let under = crate::syntax::declared(last).and_then(crate::syntax::name_of);
                    self.expand_macros(last, module, uses, depth)?;
                    // The nearer macro made several definitions: this one is given the
                    // one with the declaration's name, and the others stay beside it.
                    if let (ExprKind::Block(items), true) = (&mut last.kind, alone) {
                        let named = |item: &Expr| matches!(item.kind, ExprKind::Fn(_) | ExprKind::Struct(_) | ExprKind::Enum(_)) && crate::syntax::name_of(item) == under;
                        if let Some(at) = items.iter().position(named) {
                            let mut items = std::mem::take(items);
                            let mut call = Expr { kind: ExprKind::MacroCall { callee: callee.clone(), args: vec![items[at].clone()] }, pos };
                            self.expand_macros(&mut call, module, uses, depth + 1)?;
                            match call.kind {
                                ExprKind::Block(made) => drop(items.splice(at..=at, made)),
                                kind => items[at] = Expr { kind, pos: call.pos },
                            }
                            *e = Expr { kind: ExprKind::Block(items), pos };
                            return Ok(());
                        }
                    }
                }
                if depth >= 100 {
                    return Err(Diagnostic::new(format!("the macro `{written}!` expands into a call of itself, over and over"), pos)
                        .hint("a macro's result may call macros, but must come to an end: check the code it gives back"));
                }
                let (global, f, home) = self.find_macro(callee, module, pos)?;
                let arity = f.as_closure().arity;
                if arity != crate::value::VARIADIC && arity != args.len() as u64 {
                    let heading = self.describe(module, &format!("{written}!")).and_then(|d| d.signature).map(|s| s.replacen(&format!("fn {written}!"), &format!("macro {written}"), 1)).unwrap_or_default();
                    let trees = |n: u64| if n == 1 { "1 tree".to_string() } else { format!("{n} trees") };
                    if before_declaration && args.len() == 1 {
                        return Err(Diagnostic::new(format!("`{written}!` on the line before a declaration is given 1 tree, the declaration, but it takes {}", trees(arity)), pos)
                            .hint(format!("it is defined as `{}`; a macro for declarations takes one: `macro {written}(decl) {{ ... }}`", heading.trim_end_matches(" {"))));
                    }
                    return Err(Diagnostic::new(format!("`{written}!` takes {}, but this call gives it {}", trees(arity), trees(args.len() as u64)), pos)
                        .hint(format!("it is defined as `{}`; a block after the call is its last argument", heading.trim_end_matches(" {"))));
                }
                let trees: Vec<Value> = args.iter().map(|a| Value::syntax(a.clone())).collect();
                trees.iter().for_each(|t| gc::pin(*t));
                let marking = crate::syntax::expanding();
                let result = self.call_in_image(f, &trees, module);
                trees.iter().for_each(|t| gc::unpin(*t));
                if result.tag == ERROR {
                    crate::syntax::expanded(None, marking);
                }
                let failed_at = crate::syntax::take_failed_at();
                if result.tag == ERROR {
                    let raised = take_error();
                    if let Some(at) = failed_at {
                        // `fail(tree, message)`: at the tree, in the caller's code.
                        let mut d = Diagnostic::new(raised.msg, if at == Pos::default() { pos } else { at });
                        d.hint = raised.hint;
                        d.broke = raised.broke;
                        return Err(d);
                    }
                    let mut d = self.diagnose(raised, module);
                    d.note = Some(format!("while the macro `{written}!` was making the code for its call at line {}", pos.line));
                    return Err(d);
                }
                gc::pin(result);
                let tree = crate::syntax::tree_of(result);
                gc::unpin(result);
                let tree = tree.map_err(|_| {
                    let raised = take_error();
                    Diagnostic::new(format!("the macro `{written}!` gave back what is not code: {}", raised.msg), pos).hint("a macro gives back a tree, made with `quote { ... }`")
                });
                let mut tree = match tree {
                    Ok(mut tree) => {
                        crate::syntax::expanded(Some(&mut tree), marking);
                        tree
                    }
                    Err(d) => {
                        crate::syntax::expanded(None, marking);
                        return Err(d);
                    }
                };
                if home != module {
                    self.pin_names(&mut tree, &home, module);
                }
                crate::syntax::place_at(&mut tree, pos);
                uses.push((global, f.bits));
                *e = tree;
                self.expand_macros(e, module, uses, depth + 1)
            }
            _ => {
                for child in crate::syntax::children_mut(e) {
                    self.expand_macros(child, module, uses, depth)?;
                }
                Ok(())
            }
        }
    }

    /// A name in the code a macro of `home` made means what it means in
    /// `home`, whatever `caller` imports: `helper` becomes `%home.helper`,
    /// through a qualifier that cannot be written. The names of the trees the
    /// macro was given have their places in the caller's file, and are left.
    fn pin_names(&self, e: &mut Expr, home: &str, caller: &str) {
        let mut state = self.state();
        let target = |state: &State, n: &str| -> Option<String> {
            if state.globals.get(home, n).is_some_and(|g| g.declared) {
                return Some(home.to_string());
            }
            state.globals.modules.get(home).and_then(|m| m.imported.get(n)).cloned()
        };
        let hidden = |state: &mut State, m: String| -> String {
            let q = format!("%{m}");
            state.globals.module(caller).qualifiers.insert(q.clone(), m);
            q
        };
        fn walk(e: &mut Expr, f: &mut dyn FnMut(&mut Expr) -> bool) {
            if f(e) {
                for child in crate::syntax::children_mut(e) {
                    walk(child, f);
                }
            }
        }
        walk(e, &mut |e: &mut Expr| {
            let made = e.pos == Pos::default();
            match &mut e.kind {
                ExprKind::Name(n) if made && !n.contains('·') => {
                    if let Some(m) = target(&state, n) {
                        let (pos, name) = (e.pos, std::mem::take(n));
                        let q = hidden(&mut state, m);
                        e.kind = ExprKind::Field { object: Box::new(Expr { kind: ExprKind::Name(q), pos }), name };
                    }
                    false
                }
                // `geo.area`, where the macro's module imported geo.
                ExprKind::Field { object, .. } if object.pos == Pos::default() && matches!(&object.kind, ExprKind::Name(q) if state.globals.modules.get(home).is_some_and(|m| m.qualifiers.contains_key(q))) => {
                    let ExprKind::Name(q) = &mut object.kind else { unreachable!() };
                    let m = state.globals.modules[home].qualifiers[q.as_str()].clone();
                    *q = hidden(&mut state, m);
                    false
                }
                ExprKind::MacroCall { callee, .. } if callee.pos == Pos::default() => {
                    if let ExprKind::Name(n) = &callee.kind {
                        if let Some(m) = target(&state, &format!("{n}!")) {
                            let q = hidden(&mut state, m);
                            let name = n.clone();
                            callee.kind = ExprKind::Field { object: Box::new(Expr { kind: ExprKind::Name(q), pos: callee.pos }), name };
                        }
                    }
                    true
                }
                _ => true,
            }
        });
    }

    /// The macro a call names: `time`, the module's own or one it imported,
    /// or `geo.time`. Gives its name's global and the function it holds.
    fn find_macro(&self, callee: &Expr, module: &str, pos: Pos) -> Result<(&'static runtime::Global, Value, String), Diagnostic> {
        let written = crate::parser::macro_name(callee);
        let state = self.state();
        let mut hidden = false;
        let (home, name) = match &callee.kind {
            ExprKind::Field { object, name } => {
                let ExprKind::Name(q) = &object.kind else { unreachable!("the parser allows `q.name!` only") };
                // `%m`: a name a macro of m made, which may use what m keeps private.
                hidden = q.starts_with('%');
                let Some(m) = state.globals.modules.get(module).and_then(|m| m.qualifiers.get(q)).cloned() else {
                    return Err(Diagnostic::new(format!("there is no module `{q}` here, for the macro `{written}!`"), pos).hint(format!("import it first: `import {q}`")));
                };
                (m, name.clone())
            }
            ExprKind::Name(n) => (state.globals.home_of(module, &format!("{n}!")), n.clone()),
            _ => unreachable!("the parser allows `name!` and `q.name!` only"),
        };
        let info = state.globals.get(&home, &format!("{name}!")).filter(|g| g.declared && (home == module || hidden || g.public || state.globals.modules.get(module).is_some_and(|m| m.imported.get(&format!("{name}!")) == Some(&home))));
        match info.and_then(|g| g.global.get().map(|v| (g.global, v))) {
            Some((global, f)) if f.tag == crate::value::FN => Ok((global, f, home)),
            _ => {
                let function = state.globals.get(&home, &name).is_some_and(|g| g.declared && g.generic.is_some()) || state.globals.get(crate::codegen::PRELUDE, &name).is_some_and(|g| g.declared);
                let hint = if function {
                    format!("`{name}` is a function, not a macro: call it without the `!`, as `{written}(...)`")
                } else if home != module {
                    format!("the module `{home}` has no public macro `{name}`; it is defined there as `pub macro {name}(...) {{ ... }}`")
                } else {
                    format!("define it above the line that calls it: `macro {name}(x) {{ quote {{ ... }} }}`; or import the module that has it, as `import m {{ {name}! }}`")
                };
                Err(Diagnostic::new(format!("there is no macro `{written}!`"), pos).hint(hint))
            }
        }
    }

    /// Call a function of the image from the compiler, as running code would.
    fn call_in_image(&self, f: Value, args: &[Value], module: &str) -> Value {
        let evaluation = runtime::enter_eval(self.operators);
        let jit = ffi::enter(&self.jit);
        RUNNING_IN.with(|r| r.borrow_mut().push((self as *const Image, module.to_string())));
        let v = runtime::call(f, args);
        RUNNING_IN.with(|r| r.borrow_mut().pop());
        ffi::enter(jit);
        runtime::leave_eval(evaluation);
        v
    }

    /// For an `extern fn`, the function that stands for it.
    fn expand(&self, form: &Expr, module: &str) -> Result<Option<Expr>, Diagnostic> {
        let ExprKind::Extern(decl) = &bare(form).kind else { return Ok(None) };
        let foreign = self.foreign(decl, module, form.pos)?;
        // `pub extern fn` lets other modules call the C function.
        Ok(Some(match form.kind {
            ExprKind::Pub(_) => Expr { kind: ExprKind::Pub(Box::new(foreign)), pos: form.pos },
            _ => foreign,
        }))
    }

    /// Run a row of declarations from a file as one piece of code. If they
    /// do not compile together, run them one at a time, so that the report
    /// is the one a single form gives and what stands before it is defined.
    fn eval_row(&self, row: &[&Expr], source: u32, module: &mut String) -> Result<(), Diagnostic> {
        let together = || -> Result<(), Diagnostic> {
            let expanded = row.iter().map(|form| self.expand(form, module)).collect::<Result<Vec<_>, _>>()?;
            let forms: Vec<&Expr> = row.iter().zip(&expanded).map(|(form, foreign)| foreign.as_ref().unwrap_or(form)).collect();
            let _evaluating = gc::active();
            self.run_together(&forms, source, module, Vec::new()).map(|_| ())
        };
        if row.len() > 1 && together().is_ok() {
            return Ok(());
        }
        for form in row {
            self.eval_form(form, source, module, true)?;
        }
        Ok(())
    }

    /// Compile the waiting declarations that have one of these names. Code
    /// that mentions a name is compiled after this, so it finds the name defined.
    fn settle(&self, names: &HashSet<String>) -> Result<(), Diagnostic> {
        // One thread at a time: a second one that mentions the same name
        // waits here until the name is defined.
        let _settling = self.settling.lock().unwrap_or_else(|e| e.into_inner());
        let mut due: Vec<Waiting> = Vec::new();
        {
            let mut state = self.state();
            state.mentioned.extend(names.iter().cloned());
            if state.waiting.is_empty() {
                return Ok(());
            }
            // With each declaration come the ones that it mentions.
            let mut wanted: Vec<String> = names.iter().cloned().collect();
            while let Some(name) = wanted.pop() {
                for waiting in state.waiting.remove(&name).unwrap_or_default() {
                    state.mentioned.extend(waiting.needs.iter().cloned());
                    wanted.extend(waiting.needs.iter().cloned());
                    due.push(waiting);
                }
            }
        }
        // In the order of the file, so that a struct is defined before what uses it.
        due.sort_by(|a, b| (&a.module, a.source, a.form.pos.line, a.form.pos.col).cmp(&(&b.module, b.source, b.form.pos.line, b.form.pos.col)));
        let is_struct = |w: &Waiting| matches!(bare(&w.form).kind, ExprKind::Struct(_));
        let _evaluating = gc::active();
        for group in due.chunk_by(|a, b| a.module == b.module && a.source == b.source && is_struct(a) == is_struct(b)) {
            let (module, source) = (&group[0].module, group[0].source);
            let at = |mut d: Diagnostic| {
                if d.source == 0 {
                    d.source = source;
                }
                d
            };
            // A C function's types name structs, which by now are defined.
            let expanded = group.iter().map(|w| self.expand(&w.form, module)).collect::<Result<Vec<_>, _>>().map_err(at)?;
            let forms: Vec<&Expr> = group.iter().zip(&expanded).map(|(w, foreign)| foreign.as_ref().unwrap_or(&w.form)).collect();
            if self.run_together(&forms, source, module, Vec::new()).is_err() {
                // One at a time, for the report a single declaration gives.
                for form in forms {
                    self.run(form, source, module, Vec::new())?;
                }
            }
        }
        Ok(())
    }

    /// The address of the C function that an `extern fn` names.
    fn c_function(&self, decl: &crate::ast::ExternDecl, module: &str, pos: Pos) -> Result<usize, Diagnostic> {
        let library = match &decl.lib {
            Some((lib, lib_pos)) => Some(*self.state().libs.get(&(module.to_string(), lib.clone())).ok_or_else(|| {
                Diagnostic::new(format!("no library is called `{lib}` here"), *lib_pos).hint(format!("open it first, on a line above: `lib {lib} = \"{lib}\"`"))
            })?),
            None => None,
        };
        let Some(address) = ffi::symbol(library, &decl.name) else {
            let (place, hint) = match &decl.lib {
                Some((lib, _)) => (format!("the library `{lib}`"), "check the spelling against the library's header file; C names are exact, capitals included".to_string()),
                None => ("this program or the libraries it has opened".to_string(), "name the library that has it: `extern fn name(...) from library`, after `lib library = \"...\"`".to_string()),
            };
            return Err(Diagnostic::new(format!("there is no C function `{}` in {place}", decl.name), pos).hint(hint));
        };
        if let Some(capture) = self.capture {
            capture.declared(address, &decl.name, library);
        }
        Ok(address)
    }

    /// The function that an `extern fn` declares: its body is the call to the C function.
    fn foreign(&self, decl: &crate::ast::ExternDecl, module: &str, pos: Pos) -> Result<Expr, Diagnostic> {
        let address = self.c_function(decl, module, pos)?;
        let structs = |name: &str| {
            let state = self.state();
            // `geo.Rect` is the struct `Rect` of the module that `geo` stands for here.
            let (home, name) = match name.rsplit_once('.') {
                Some((alias, name)) => (state.globals.modules.get(module).and_then(|m| m.qualifiers.get(alias).cloned()).unwrap_or_else(|| alias.to_string()), name),
                None => (state.globals.home_of(module, name), name),
            };
            state.globals.get(&home, name).filter(|g| g.declared).and_then(|g| g.strukt)
        };
        let c_type = |ty: &Type, pos: Pos| {
            let found = CType::from_type(ty, &structs).map_err(|msg| Diagnostic::new(msg, pos).hint(format!("the types C takes are {}", ffi::C_TYPES)))?;
            match &found {
                CType::Struct(def) => crate::cstruct::layout(def.0).map(|_| ()).map_err(|msg| Diagnostic::new(format!("{msg}, so C cannot take it"), pos).hint(crate::cstruct::LAYOUT_HINT))?,
                CType::Floats(_) => return Err(Diagnostic::new(format!("`{ty}` cannot be passed to C by itself yet"), pos).hint("declare the parameter `ptr<f32>` and give the vector or matrix: C then gets the address of its floats; or put it in a struct")),
                _ => {}
            }
            Ok(found)
        };
        let mut params = Vec::new();
        let mut c_params = Vec::new();
        for p in &decl.params {
            let ty = c_type(p.ty.as_ref().expect("the parser requires a type"), p.pos)?;
            if ty == CType::Void {
                return Err(Diagnostic::new(format!("parameter `{}` cannot be void", p.name), p.pos).hint("for a pointer to anything write `ptr<void>`; a function with no parameters is `f()`"));
            }
            // A struct keeps its type, so a wrong argument is reported like any other.
            let rhom = if matches!(ty, CType::Struct(_)) { p.ty.clone() } else { ty.rhom().map(|name| Type::Name(name.to_string(), Vec::new())) };
            params.push(Param { name: p.name.clone(), pos: p.pos, mutable: false, ty: rhom, default: None, doc: None });
            c_params.push((p.name.clone(), ty));
        }
        let ret = decl.ret.as_ref().map_or(Ok(CType::Void), |ty| c_type(ty, pos))?;
        if matches!(ret, CType::Callback(_)) {
            return Err(Diagnostic::new("a C function that returns a function cannot be called yet", pos).hint("declare the result as `ptr<void>` to pass it on to other C functions"));
        }
        let body = Expr { kind: ExprKind::CCall(Box::new(CCall { name: decl.name.clone(), address: address as u64, params: c_params, ret: ret.clone() })), pos };
        let rhom = if matches!(ret, CType::Struct(_)) { decl.ret.clone() } else { ret.rhom().map(|name| Type::Name(name.to_string(), Vec::new())) };
        let def = FnDef { name: Some(decl.name.clone()), doc: decl.doc.clone(), params, ret: rhom, body };
        Ok(Expr { kind: ExprKind::Fn(Box::new(def)), pos })
    }

    /// Evaluate one top-level form and return what a REPL prints for it: its
    /// value as source text, the name for a definition, or nothing for a
    /// `let`, an assignment or a `none` result. `in` changes `module` for the
    /// forms that follow. `loading` says that the form comes from a module's
    /// file, where a `var` that already has a value keeps it.
    fn eval_form(&self, form: &Expr, source: u32, module: &mut String, loading: bool) -> Result<Option<String>, Diagnostic> {
        let at = |mut d: Diagnostic| {
            d.source = source;
            d
        };
        // A sealed module changes as a whole: a definition of it comes from its file.
        if !loading && matches!(&declaration(form).kind, ExprKind::Fn(def) if def.name.is_some()) {
            let state = self.state();
            if let Some(m) = state.globals.modules.get(module.as_str()).filter(|m| m.sealed && !m.loading) {
                let file = m.file.as_ref().map_or(String::new(), |f| format!(" in {}", f.display()));
                return Err(at(Diagnostic::new(format!("the module `{module}` is sealed, so its functions are defined again only by reloading it"), form.pos)
                    .hint(format!("change the function{file}, then `reload {module}`; or take `seal` out of the file and reload it"))));
            }
        }
        match &bare(form).kind {
            ExprKind::Import { module: wanted, alias, names } => {
                self.import(module, wanted, alias.as_deref(), names, source, form.pos)?;
                return Ok(None);
            }
            ExprKind::In(wanted) => {
                self.state().globals.module(wanted);
                *module = wanted.clone();
                return Ok(None);
            }
            ExprKind::Reload(wanted) => {
                let Some(file) = self.state().globals.modules.get(wanted).and_then(|m| m.file.clone()) else {
                    return Err(at(Diagnostic::new(format!("the module `{wanted}` was not loaded from a file, so it cannot be reloaded"), form.pos)));
                };
                self.load(wanted, &file).map_err(|d| if d.source == 0 { at(d) } else { d })?;
                return Ok(None);
            }
            ExprKind::Lib { name, path } => {
                let (handle, found) = ffi::open_found(path).map_err(|tried| {
                    at(Diagnostic::new(format!("the library \"{path}\" was not found"), form.pos)
                        .hint(format!("{tried}; give a full path, or add the library's directory to RHOM_LIBRARY_PATH")))
                })?;
                if let Some(capture) = self.capture {
                    capture.opened(handle, path, &found);
                }
                self.state().libs.insert((module.clone(), name.clone()), handle);
                return Ok(None);
            }
            ExprKind::Seal(wanted) => {
                let target = wanted.clone().unwrap_or_else(|| module.clone());
                if !self.state().globals.modules.contains_key(&target) {
                    return Err(at(Diagnostic::new(format!("there is no module `{target}` to seal"), form.pos).hint("import the module first, or write `seal` alone in the module's own file")));
                }
                self.state().globals.module(&target).sealed = true;
                // What the module has defined already is compiled again, sealed.
                let defined: Vec<Definition> = self.state().definitions.iter().filter(|d| d.key.0 == target && !d.declares_type).cloned().collect();
                for d in defined {
                    self.run(&d.form, d.source, &target, Vec::new())?;
                }
                return Ok(None);
            }
            ExprKind::Reset(wanted) => {
                let vars = self.state().globals.modules.get(wanted).map(|m| m.vars.clone()).unwrap_or_default();
                for (var, var_source) in &vars {
                    self.eval_form(var, *var_source, &mut wanted.clone(), false)?;
                }
                return Ok(None);
            }
            ExprKind::Let { mutable: true, pattern: Pattern::Bind(name), .. } if loading => {
                // The state of a running program lives in its `var`s, so
                // loading its file again changes the code and keeps the state.
                let mut state = self.state();
                let m = state.globals.module(module);
                m.vars.push((form.clone(), source));
                if m.names.get(name).is_some_and(|g| g.declared && g.mutable && g.global.get().is_some()) {
                    return Ok(None);
                }
            }
            _ => {}
        }
        // A C function becomes a function whose body is the call.
        let foreign = self.expand(form, module).map_err(at)?;
        let form = foreign.as_ref().unwrap_or(form);
        // The value must stay until it has been shown.
        let _evaluating = gc::active();
        let v = self.run(form, source, module, Vec::new())?;
        Ok(match &declaration(form).kind {
            ExprKind::Fn(def) if def.name.is_some() => def.name.clone(),
            ExprKind::Struct(decl) => Some(decl.name.clone()),
            ExprKind::Enum(decl) => Some(decl.name.clone()),
            ExprKind::Let { .. } | ExprKind::Assign { .. } => None,
            _ if v.tag == NONE => None,
            _ => Some(v.repr()),
        })
    }

    /// Evaluate every form of a source text in a module. `name` is what
    /// errors call the text: a file path, or something like `<repl>`. Returns
    /// what each form prints. An `in` form changes `module`.
    pub fn eval_each(&self, src: &str, name: &str, module: &mut String) -> (Vec<String>, Option<Diagnostic>) {
        let (each, failed) = self.eval_forms(src, name, module);
        (each.into_iter().flatten().collect(), failed)
    }

    /// The same, with what each form prints, `None` for one that prints nothing.
    fn eval_forms(&self, src: &str, name: &str, module: &mut String) -> (Vec<Option<String>>, Option<Diagnostic>) {
        let source = self.add_source(name, src);
        let forms = match parse(src) {
            Ok(forms) => forms,
            Err(mut d) => {
                d.source = source;
                return (Vec::new(), Some(d));
            }
        };
        self.state().globals.expect_structs(module, &forms);
        if let Err(d) = self.settle(&words(src)) {
            return (Vec::new(), Some(d));
        }
        let mut printed = Vec::new();
        for form in &forms {
            match self.eval_form(form, source, module, false) {
                Ok(text) => printed.push(text),
                Err(d) => return (printed, Some(d)),
            }
        }
        (printed, None)
    }

    /// Evaluate a source text in a module and return what its last form
    /// prints: nothing if that form's value is none, whatever came before.
    pub fn eval_in(&self, src: &str, name: &str, module: &str) -> Result<Option<String>, Diagnostic> {
        match self.eval_forms(src, name, &mut module.to_string()) {
            (_, Some(d)) => Err(d),
            (mut printed, None) => Ok(printed.pop().flatten()),
        }
    }

    /// The same, in the module `main`.
    #[cfg(test)]
    pub fn eval(&self, src: &str, name: &str) -> Result<Option<String>, Diagnostic> {
        self.eval_in(src, name, "main")
    }

    /// Evaluate a source text typed at the break prompt, with the locals of a
    /// stopped function in scope. Returns the value of the last form.
    pub fn eval_in_frame(&self, src: &str, frame: &LiveFrame) -> Result<Value, Diagnostic> {
        let source = self.add_source("<break>", src);
        let with_source = |mut d: Diagnostic| {
            d.source = source;
            d
        };
        self.settle(&words(src))?;
        let mut last = Value::NONE;
        for form in &parse(src).map_err(with_source)? {
            // A command for the image, such as `reload geo`, does what it does at the prompt.
            if matches!(bare(form).kind, ExprKind::Reload(_) | ExprKind::Reset(_) | ExprKind::Import { .. } | ExprKind::Seal(_) | ExprKind::Lib { .. }) {
                self.eval_form(form, source, &mut frame.info.module.clone(), false)?;
                last = Value::NONE;
                continue;
            }
            last = self.run(form, source, &frame.info.module, frame.locals())?;
        }
        Ok(last)
    }

    // Modules

    /// Load a program: the file's directory becomes the place where modules
    /// are looked for, and the file is the module named after it. Returns that name.
    ///
    /// `path` may also be a directory that has a package file, or the package
    /// file itself: the program is then the package's main file. A file
    /// whose directory, or one above it, has a package file belongs to that package.
    pub fn load_program(&self, path: &Path) -> Result<String, Diagnostic> {
        let (module, path) = self.prepare_program(path)?;
        self.load(&module, &path)?;
        Ok(module)
    }

    /// The module an editor's send from the file `path` goes to. A file not
    /// loaded yet is set up as `load_program` sets one up, without loading
    /// it -- its package, and its directory as the place modules are looked
    /// for -- so the imports at its top find what `rhom run` would.
    pub fn adopt_file(&self, path: &Path) -> String {
        let loaded = self.module_for(path);
        if !path.is_file() || self.state().globals.modules.get(&loaded).is_some_and(|m| m.file.is_some()) {
            return loaded;
        }
        self.prepare_program(path).map_or(loaded, |(module, _)| module)
    }

    /// Call what the program gave `while_waiting`, if anything: for a
    /// thread that is waiting for the programmer.
    pub fn waiting_tick(&self) {
        if !runtime::has_waiting_hook() {
            return;
        }
        let evaluation = runtime::enter_eval(self.operators);
        let jit = ffi::enter(&self.jit);
        runtime::call_waiting_hook();
        ffi::enter(jit);
        runtime::leave_eval(evaluation);
    }

    /// Make this the image whose `while_waiting` function `wait_for` calls.
    pub fn serve_waiting(self: &std::sync::Arc<Self>) {
        WAITING_IMAGE.store(std::sync::Arc::as_ptr(self) as *mut Image, std::sync::atomic::Ordering::Release);
        // The image lives as long as the process.
        std::mem::forget(self.clone());
    }

    /// For the prompt: if the image has no package yet and `dir`, or a
    /// directory above it, has a package file, the image works in that
    /// package, so that `import` finds the packages it needs. With `here`,
    /// `dir` also becomes the place modules are looked for. Returns the
    /// package's name if one was taken up now.
    pub fn adopt_package(&self, dir: &Path, here: bool) -> Result<Option<String>, Diagnostic> {
        if self.state().project.is_some() {
            return Ok(None);
        }
        let start = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
        let Some(found) = start.ancestors().find(|d| d.join(package::FILE).is_file()).map(Path::to_path_buf) else { return Ok(None) };
        let name = self.open_package(&found)?;
        let mut state = self.state();
        state.project = Some(name.clone());
        if here {
            state.root = dir.to_path_buf();
        }
        Ok(Some(name))
    }

    /// What `load_program` does before it loads: the package, the place
    /// modules are looked for, and the module's name and file.
    fn prepare_program(&self, path: &Path) -> Result<(String, PathBuf), Diagnostic> {
        let dir = if path.is_dir() {
            Some(path.to_path_buf())
        } else if path.file_name().is_some_and(|f| f == package::FILE) {
            Some(path.parent().unwrap_or(Path::new("")).to_path_buf())
        } else {
            None
        };
        let (project, path) = match dir {
            Some(dir) => {
                let dir = if dir.as_os_str().is_empty() { PathBuf::from(".") } else { dir };
                if !dir.join(package::FILE).is_file() {
                    let d = Diagnostic::new(format!("the directory {} has no file {}", dir.display(), package::FILE), Pos::default());
                    return Err(d.hint("give the file of a program, as in `rhom run scene.rhom`, or make a package here with `rhom new`"));
                }
                let name = self.open_package(&dir)?;
                let main = self.state().packages[&name].main.clone();
                (Some(name), main)
            }
            None => {
                let start = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
                let found = start.ancestors().skip(1).find(|dir| dir.join(package::FILE).is_file()).map(Path::to_path_buf);
                (found.map(|dir| self.open_package(&dir)).transpose()?, path.to_path_buf())
            }
        };
        let module = path.file_stem().map_or("main".to_string(), |s| s.to_string_lossy().into_owned());
        {
            let mut state = self.state();
            state.project = project;
            if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
                state.root = dir.to_path_buf();
            }
        }
        Ok((module, path))
    }

    /// Read the package file of a directory, and those of the packages it
    /// needs. Returns the package's name.
    fn open_package(&self, dir: &Path) -> Result<String, Diagnostic> {
        let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
        if let Some(known) = self.state().packages.values().find(|p| p.dir == dir) {
            return Ok(known.name.clone());
        }
        let file = dir.join(package::FILE);
        let text = std::fs::read_to_string(&file).map_err(|e| Diagnostic::new(format!("the file {} cannot be read: {e}", file.display()), Pos::default()))?;
        let source = self.add_source(&file.display().to_string(), &text);
        let at = |mut d: Diagnostic| {
            d.source = source;
            d
        };
        let manifest = package::read(&text).map_err(at)?;
        let (main, main_pos) = match &manifest.main {
            Some((main, pos)) => (dir.join(main), *pos),
            None => (dir.join(format!("{}.rhom", manifest.name)), Pos { line: 1, col: 1 }),
        };
        if !main.is_file() {
            let d = Diagnostic::new(format!("the package `{}` has no file {}", manifest.name, main.display()), main_pos);
            return Err(at(d.hint("`main` names the file that `import` loads, from the directory of the package file; without it the file is the package's name with `.rhom`")));
        }
        {
            let mut state = self.state();
            if let Some(other) = state.packages.get(&manifest.name) {
                let d = Diagnostic::new(format!("two packages are called `{}`: {} and {}", manifest.name, other.dir.display(), dir.display()), Pos { line: 1, col: 1 });
                return Err(at(d.hint("a package is imported by its name, so each needs its own")));
            }
            // Known before its needs are opened, so that two packages may need each other.
            state.packages.insert(manifest.name.clone(), Package { name: manifest.name.clone(), dir: dir.clone(), main, needs: Vec::new() });
        }
        let mut needs = Vec::new();
        for (need, pos) in &manifest.needs {
            let found = if package::is_path(need) {
                let there = dir.join(need);
                if !there.join(package::FILE).is_file() {
                    let d = Diagnostic::new(format!("there is no package in {}", there.display()), *pos);
                    return Err(at(d.hint(format!("a package is a directory with a file {}; the path is taken from the directory of this file", package::FILE))));
                }
                there
            } else {
                package::bundled(need).ok_or_else(|| {
                    let names = package::bundled_names();
                    let hint = match nearest(need, names.iter().map(String::as_str)) {
                        Some(near) => format!("did you mean \"{near}\"?"),
                        None => format!("the packages that come with Rhom are: {}; for one of your own give its directory, as in \"../{need}\"", names.join(", ")),
                    };
                    at(Diagnostic::new(format!("no package called `{need}` comes with Rhom"), *pos).hint(hint))
                })?
            };
            // An error in a needed package is reported where it is, in its own file.
            needs.push(self.open_package(&found)?);
        }
        self.state().packages.get_mut(&manifest.name).unwrap().needs = needs;
        Ok(manifest.name)
    }

    /// The module that `import wanted` means in the module `importer`: its
    /// name in the image, its file, and the package it belongs to. A package
    /// that the importer's package needs comes first, then a file beside the
    /// importer, then the directories of RHOM_PATH.
    fn find_module(&self, importer: &str, wanted: &str) -> Result<Option<(String, PathBuf, Option<String>)>, Diagnostic> {
        let (first, rest) = wanted.split_once('.').map_or((wanted, None), |(first, rest)| (first, Some(rest)));
        let file_of = |rest: &str| format!("{}.rhom", rest.replace('.', "/"));
        let (owner, project, root) = {
            let state = self.state();
            (state.owners.get(importer).cloned(), state.project.clone(), state.root.clone())
        };
        // The package the importer is in: its own, or the program's.
        let home = owner.clone().or(project.clone());
        let needed = {
            let state = self.state();
            match home.as_ref().and_then(|name| state.packages.get(name)) {
                Some(package) => (package.needs.iter().any(|n| n == first) || (owner.is_some() && package.name == first)).then(|| first.to_string()),
                // A program without a package file may use any package that comes with Rhom.
                None => None,
            }
        };
        let needed = match needed {
            Some(name) => Some(name),
            None if home.is_none() => package::bundled(first).map(|dir| self.open_package(&dir)).transpose()?,
            None => None,
        };
        if let Some(name) = needed {
            let package = self.state().packages[&name].clone();
            let file = match rest {
                None => package.main.clone(),
                Some(rest) => package.src().join(file_of(rest)),
            };
            return Ok(file.is_file().then(|| (wanted.to_string(), file, Some(name))));
        }
        // A file of the importer's own package.
        if let Some(package) = owner.as_ref().map(|name| self.state().packages[name].clone()) {
            let file = package.src().join(file_of(wanted));
            if file.is_file() {
                return Ok(Some((format!("{}.{wanted}", package.name), file, owner)));
            }
        }
        let path = file_of(wanted);
        let shared = std::env::var("RHOM_PATH").unwrap_or_default();
        let found = shared.split(':').filter(|d| !d.is_empty()).map(|d| Path::new(d).join(&path)).find(|f| f.is_file());
        Ok(Some(root.join(&path)).filter(|f| owner.is_none() && f.is_file()).or(found).map(|file| (wanted.to_string(), file, None)))
    }

    /// Evaluate a module's file. If the module was loaded before, this is a
    /// reload: what the file no longer defines is removed from the image.
    fn load(&self, module: &str, path: &Path) -> Result<(), Diagnostic> {
        let text = std::fs::read_to_string(path).map_err(|e| Diagnostic::new(format!("the file {} cannot be read: {e}", path.display()), Pos::default()))?;
        let source = self.add_source(&path.display().to_string(), &text);
        let forms = parse(&text).map_err(|mut d| {
            d.source = source;
            d
        })?;
        let old = {
            let mut state = self.state();
            state.globals.expect_structs(module, &forms);
            let m = state.globals.module(module);
            m.loading = true;
            // Sealed again only if the file still says `seal`.
            m.sealed = false;
            m.file = Some(path.to_path_buf());
            m.vars.clear();
            let old = std::mem::take(&mut m.file_names);
            // Each function is built up again from the definitions in the file,
            // so that a definition taken out of the file goes. Until its
            // definitions have run again, the name's cell keeps the old function.
            for name in &old {
                if let Some(generic) = m.names.get(name).and_then(|g| g.generic) {
                    generic.state().cases.clear();
                }
            }
            old
        };
        let mut new = HashSet::new();
        let mut failure = None;
        let mut current = module.to_string();
        // A constant, a C function or a struct that the image does not have
        // yet is compiled when code first mentions it. The rest runs now, a
        // row of plain declarations as one piece.
        self.state().waiting.values_mut().for_each(|w| w.retain(|w| w.module != module));
        let mentioned: Vec<(Pos, String)> = names_written(&text);
        let place = |i: usize| forms.get(i).map_or((u32::MAX, 0), |f: &Expr| (f.pos.line, f.pos.col));
        let between = |from: (u32, u32), to: (u32, u32)| mentioned.iter().filter(move |(pos, _)| (pos.line, pos.col) >= from && (pos.line, pos.col) < to).map(|(_, name)| name);
        // Where a form that is not a declaration begins is not recorded, so
        // the names of the form before it count as its own, except the name
        // that the form before declares, where it declares it.
        let around = |i: usize| -> HashSet<String> {
            let mut declared = if i == 0 { Vec::new() } else { defined_names(&forms[i - 1]) };
            let own = |name: &&String| match declared.iter().position(|d| d == *name) {
                Some(found) => {
                    declared.remove(found);
                    false
                }
                None => true,
            };
            between(if i == 0 { (0, 0) } else { place(i - 1) }, place(i + 1)).filter(own).cloned().collect()
        };
        // It can wait if nothing has mentioned its name: no code given to the
        // image before, and no form of this file that runs now.
        let moves = forms.iter().any(|f| matches!(bare(f).kind, ExprKind::In(_)));
        let mut waits: Vec<bool> = {
            let state = self.state();
            forms.iter().map(|form| !moves && can_wait(form) && !defined_names(form).iter().any(|name| state.globals.get(module, name).is_some_and(|g| g.declared) || state.mentioned.contains(name))).collect()
        };
        let now: HashSet<String> = (0..forms.len()).filter(|i| !waits[*i]).flat_map(&around).collect();
        for (i, form) in forms.iter().enumerate() {
            waits[i] = waits[i] && !defined_names(form).iter().any(|name| now.contains(name));
        }
        let mut at = 0;
        while at < forms.len() && failure.is_none() {
            let mut end = at + 1;
            let outcome = if waits[at] {
                let name = defined_names(&forms[at]).remove(0);
                let needs = between(place(at), place(at + 1)).filter(|n| **n != name).cloned().collect();
                // That the C function exists is checked now.
                let found = match &bare(&forms[at]).kind {
                    ExprKind::Extern(decl) => self.c_function(decl, &current, forms[at].pos).map(|_| ()),
                    _ => Ok(()),
                };
                found.map(|()| {
                    let waiting = Waiting { module: current.clone(), form: forms[at].clone(), source, needs };
                    self.state().waiting.entry(name).or_default().push(waiting);
                }).map_err(|mut d| {
                    d.source = source;
                    d
                })
            } else {
                if plain(&forms[at]) {
                    while end < forms.len() && plain(&forms[end]) && !waits[end] {
                        end += 1;
                    }
                }
                let names: HashSet<String> = (at..end).flat_map(&around).collect();
                let row: Vec<&Expr> = forms[at..end].iter().collect();
                self.settle(&names).and_then(|()| self.eval_row(&row, source, &mut current))
            };
            match outcome {
                Ok(()) => new.extend(forms[at..end].iter().flat_map(defined_names)),
                // What ran before the failure in a row stays defined.
                Err(d) => failure = Some(d),
            }
            at = end;
        }
        let mut state = self.state();
        let m = state.globals.module(module);
        m.loading = false;
        match failure {
            None => {
                for gone in old.difference(&new) {
                    if let Some(info) = m.names.get_mut(gone) {
                        info.global.clear();
                        (info.declared, info.mutable, info.public) = (false, false, false);
                        (info.generic, info.strukt) = (None, None);
                    }
                }
                m.file_names = new;
                Ok(())
            }
            Some(d) => {
                m.file_names = old.union(&new).cloned().collect();
                Err(d)
            }
        }
    }

    /// An `import` form in the module `importer`.
    fn import(&self, importer: &str, module: &str, alias: Option<&str>, names: &[(String, Pos)], source: u32, pos: Pos) -> Result<(), Diagnostic> {
        let at = |d: Diagnostic, pos: Pos| Diagnostic { source, pos, ..d };
        let wanted = module;
        if wanted == "std" || wanted.starts_with("std.") {
            return Err(at(Diagnostic::new(format!("the standard library module `{wanted}` is not part of Rhom yet"), pos), pos));
        }
        let found = self.find_module(importer, wanted).map_err(|d| if d.source == 0 { at(d, pos) } else { d })?;
        let module = found.as_ref().map_or(wanted, |(name, _, _)| name.as_str());
        let known = {
            let state = self.state();
            state.globals.modules.get(module).is_some_and(|m| m.loading || m.file.is_some() || m.names.values().any(|g| g.declared))
        };
        if !known {
            let Some((_, file, owner)) = &found else {
                let state = self.state();
                let modules: Vec<String> = state.globals.modules.keys().filter(|m| !m.is_empty()).cloned().collect();
                let first = wanted.split('.').next().unwrap();
                let d = Diagnostic::new(format!("there is no module `{wanted}`"), pos);
                let hint = match nearest(wanted, modules.iter().map(String::as_str)) {
                    Some(near) => format!("did you mean `{near}`?"),
                    // With a package file, what a program uses is what the file says it needs.
                    None if state.project.is_some() && package::bundled(first).is_some() => format!("`{first}` is a package that comes with Rhom: add \"{first}\" to `needs` in {}", package::FILE),
                    None => format!("a module is a file: `{wanted}` would be the file {}.rhom, next to the program or in a package that it needs", wanted.replace('.', "/")),
                };
                return Err(at(d.hint(hint), pos));
            };
            if let Some(owner) = owner {
                self.state().owners.insert(module.to_string(), owner.clone());
            }
            // An error in the imported file is reported where it is, in that file.
            self.load(module, file).map_err(|d| if d.source == 0 { at(d, pos) } else { d })?;
        }
        self.settle(&names.iter().map(|(name, _)| name.clone()).collect())?;
        let mut state = self.state();
        for (name, name_pos) in names {
            state.globals.check_export(importer, module, name, *name_pos).map_err(|d| at(d, *name_pos))?;
            if state.globals.get(importer, name).is_some_and(|g| g.declared) {
                let d = Diagnostic::new(format!("this module already defines `{name}`"), *name_pos);
                return Err(at(d.hint(format!("import `{module}` without the braces and write `{}.{name}`", alias.unwrap_or(module.rsplit('.').next().unwrap()))), *name_pos));
            }
            if let Some(other) = state.globals.module(importer).imported.get(name).filter(|other| *other != module) {
                let d = Diagnostic::new(format!("`{name}` is already imported from `{other}`"), *name_pos);
                return Err(at(d.hint("import one of the two modules without the braces, and write its name before the dot".to_string()), *name_pos));
            }
            // A built-in that the module only gave a definition for its own type is in scope already.
            if state.globals.qualified(module, name) == module {
                state.globals.module(importer).imported.insert(name.clone(), module.to_string());
            }
        }
        let qualifier = alias.unwrap_or(module.rsplit('.').next().unwrap()).to_string();
        debug_assert!(!is_operator(&qualifier));
        state.globals.module(importer).qualifiers.insert(qualifier, module.to_string());
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Arc;

    /// The interrupt flag is shared by the whole process, so tests that run code take turns.
    pub(crate) fn image() -> (std::sync::MutexGuard<'static, ()>, Image) {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        (TURN.lock().unwrap_or_else(|e| e.into_inner()), Image::new().unwrap())
    }

    /// The same, in a module.
    fn result_in(image: &Image, src: &str, module: &str) -> String {
        match image.eval_in(src, "test", module) {
            Ok(text) => text.unwrap_or_default(),
            Err(d) => format!("error: {}", d.msg),
        }
    }

    /// What the last form of `src` prints, or the error's message.
    fn result(image: &Image, src: &str) -> String {
        match image.eval(src, "test") {
            Ok(Some(text)) => text,
            Ok(None) => String::new(),
            Err(d) => format!("error: {}", d.msg),
        }
    }

    /// The same, in a fresh image.
    fn run(src: &str) -> String {
        let (_turn, image) = image();
        result(&image, src)
    }

    /// Check the report for `src`; a wrong one is noted, so that one run shows them all.
    fn reports(wrong: &mut Vec<String>, src: &str, expected: &str) {
        let actual = report(src);
        if actual != expected {
            wrong.push(format!("--- for {src:?}\n{actual}\n--- as a literal\n{actual:?}"));
        }
    }

    /// The whole report for the error that `src` causes, in this image.
    fn report_in(image: &Image, src: &str) -> String {
        let d = image.eval(src, "test.rhom").expect_err("the source should fail");
        image.render(&d)
    }

    /// The whole report for the error that `src` causes, in a fresh image.
    fn report(src: &str) -> String {
        let (_turn, image) = image();
        let d = image.eval(src, "test.rhom").expect_err("the source should fail");
        image.render(&d)
    }

    #[test]
    fn an_image_that_builds_runs_its_code() {
        let (_turn, _) = image();
        let image = Image::capturing(crate::aot::For::Wasm).unwrap();
        let src = "struct P { x: float, y: float }\nfn sq(x: float) -> float { x * x }\nfn norm(p: P) -> float { sqrt(sq(p.x) + sq(p.y)) }\nfn loose(a, b) { a + b }\nlet names = [\"a\", \"b\"]\nvar total = 0\nfor i in 0..1000 { total = total + i }";
        assert_eq!(result(&image, src), "");
        assert_eq!(result(&image, "norm(P(3.0, 4.0))"), "5.0");
        assert_eq!(result(&image, "loose(1, 2.5)"), "3.5");
        assert_eq!(result(&image, "names[0] ++ \"c\" ++ str(total) ++ str(loose(1, 2))"), "\"ac4995003\"");
        assert_eq!(result(&image, "try { names[5] } catch e { e.message }").contains("5"), true);
        let (objects, modules, runs, _) = image.capture.unwrap().take();
        assert!(objects.len() > 10 && modules.len() >= 5 && runs.len() >= 11, "{} {} {}", objects.len(), modules.len(), runs.len());
    }

    #[test]
    fn arithmetic_and_values() {
        assert_eq!(run("1 + 2 * 3"), "7");
        assert_eq!(run("7 / 2"), "3");
        assert_eq!(run("7 / 2.0"), "3.5");
        assert_eq!(run("-(3 - 5) % 2"), "0");
        assert_eq!(run("1.5 * 2"), "3.0");
        assert_eq!(run("\"a\" ++ \"b\""), "\"ab\"");
        assert_eq!(run("(1, \"two\", (3.0, none), true)"), "(1, \"two\", (3.0, none), true)");
        assert_eq!(run("1 == 1.0 && \"a\" < \"b\" && (1, 2) == (1, 2) && !(1 != 1)"), "true");
        assert_eq!(run("none"), "");
        assert_eq!(run("str(12) ++ str(1.5) ++ str(\"x\")"), "\"121.5x\"");
        // Typed `str` and `++` have helpers of their own: they give what the untyped ones give.
        assert_eq!(
            run("fn i(n: int) -> str { str(n) }\nfn f(x: float) -> str { str(x) }\nfn j(a: str, b: str) -> str { a ++ str(b) }\nlet m = -9223372036854775807 - 1\n(i(0), i(-7), i(m) == str(m), f(-0.0), f(1e300) == str(1e300), f(0.1), j(\"é\", \"\"), j(\"\", \"ü\"))"),
            "(\"0\", \"-7\", true, \"-0.0\", true, \"0.1\", \"é\", \"ü\")"
        );
        assert_eq!(run("1 == \"one\""), "false");
        // The smallest int divided by -1 does not fit; it wraps, typed or not.
        assert_eq!(run("let m = -9223372036854775807 - 1\n(m / -1 == m, m % -1)"), "(true, 0)");
        assert_eq!(run("fn f(a, b) { (a / b, a % b) }\nf(-9223372036854775807 - 1, -1)"), "(-9223372036854775808, 0)");
    }

    #[test]
    fn the_maths_prelude() {
        assert_eq!(run("(sin(0), cos(0), sqrt(16), pow(2, 10), abs(-3), abs(-2.5))"), "(0.0, 1.0, 4.0, 1024.0, 3, 2.5)");
        assert_eq!(run("(degrees(PI), radians(180) == PI, TAU == 2 * PI)"), "(180.0, true, true)");
        assert_eq!(run("(min(3, 5), max(3, 5.5), floor(2.7), ceil(2.1), round(2.5))"), "(3, 5.5, 2.0, 3.0, 3.0)");
        assert_eq!(run("(int(3.9), int(\"42\"), float(\"1.5\"), float(2), atan2(1, 1) == PI / 4)"), "(3, 42, 1.5, 2.0, true)");
    }

    #[test]
    fn globals_and_functions() {
        assert_eq!(run("let k = 1.5\nfn brighten(c) { c * k }\nbrighten(2)"), "3.0");
        assert_eq!(run("fn area(r) { 3 * r * r }"), "area");
        assert_eq!(run("fn fib(n) { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }\nfib(20)"), "6765");
        // A function may be called before the one it uses is defined.
        assert_eq!(run("fn f(x) { g(x) + 1 }\nfn g(x) { x * 2 }\nf(5)"), "11");
        assert_eq!(run("let (a, (b, _)) = (1, (2, 3))\na + b"), "3");
        assert_eq!(run("var n = 1\nfn bump() { n = n + 1 }\nbump()\nbump()\nn"), "3");
        assert_eq!(run("fn sq(x) { x * x }\n3 |> sq"), "9");
        assert_eq!(run("fn add(a, b) { a + b }\n(3 |> add(4)) + 2.add(1)"), "10");
    }

    #[test]
    fn typed_functions() {
        assert_eq!(run("fn fib(n: int) -> int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }\nfib(25)"), "75025");
        // An int is converted where a float is declared; the result is a float.
        assert_eq!(run("fn area(r: float) -> float { 3.0 * r * r }\n(area(2), area(0.5))"), "(12.0, 0.75)");
        assert_eq!(run("fn pick(flag: bool, a: str, b: str) -> str { if flag { a } else { b } }\npick(1 < 2, \"yes\", \"no\") ++ \"!\""), "\"yes!\"");
        // Typed and untyped code call each other in both directions.
        assert_eq!(run("fn half(x: float) -> float { x / 2 }\nfn loose(x) { half(x) + 1 }\nfn strict(n: int) -> any { loose(n) }\nstrict(5)"), "3.5");
        // A typed loop: `var` with a type is an unboxed machine value.
        assert_eq!(run("fn sum(n: int) -> int {\n var i: int = 0\n var t: int = 0\n while i < n {\n i = i + 1\n t = t + i\n }\n t\n}\nsum(100000)"), "5000050000");
        // A `var` declared `any` holds anything; a `let` takes the type of its value.
        assert_eq!(run("fn f() {\n var x: any = 1\n x = \"now text\"\n let n = 2\n (x, n * 3)\n}\nf()"), "(\"now text\", 6)");
        // A `var` with no type takes its first value's type and keeps it; an error says where it came from.
        let wrong = report("fn f() {\n var x = 1\n x = \"now text\"\n x\n}");
        assert!(wrong.contains("`x` must be an int, but this is a str") && wrong.contains("hint: `x` is an int because its first value, on line 2, is one; declare `var x: any = ...`"), "{wrong}");
        // A typed function as a value, called without knowing its signature.
        assert_eq!(run("fn twice(f, x) { f(f(x)) }\nfn inc(n: int) -> int { n + 1 }\ntwice(inc, 5)"), "7");
        assert_eq!(run("let scale = fn(x: float, k: float) -> float { x * k }\nscale(3, 2)"), "6.0");
        // Typed locals captured by a closure, one of them changed by it.
        assert_eq!(run("fn make(step: int) {\n var total: int = 100\n fn() {\n total = total + step\n total\n }\n}\nlet next = make(5)\nnext()\nnext()"), "110");
        assert_eq!(run("fn early(n: int) -> str {\n if n > 0 { return \"pos\" }\n \"other\"\n}\n(early(1), early(-1))"), "(\"pos\", \"other\")");
        assert_eq!(run("let big: float = 3\nbig"), "3.0");
    }

    #[test]
    fn a_typed_caller_survives_redefinition() {
        let (_turn, image) = image();
        image.eval("fn size(x: int) -> int { x * 2 }\nfn user(n: int) -> int { size(n) + 1 }", "t").unwrap();
        assert_eq!(result(&image, "user(10)"), "21");
        // Same signature: the compiled caller uses the new typed entry.
        image.eval("fn size(x: int) -> int { x * 3 }", "t").unwrap();
        assert_eq!(result(&image, "user(10)"), "31");
        // Other parameter types add a definition. The caller passes an int, so it still gets the first.
        image.eval("fn size(x: str) -> int { 0 }\nfn size(x) { x * 4 }", "t").unwrap();
        assert_eq!(result(&image, "(user(10), size(\"a\"), size(2.5))"), "(31, 0, 10.0)");
        // The same parameter types replace the definition. The caller still
        // promises an int, so a result of another type is reported.
        image.eval("fn size(x: int) -> float { x * 0.5 }", "t").unwrap();
        assert_eq!(result(&image, "size(10)"), "5.0");
        assert_eq!(result(&image, "user(10)"), "error: the result of `size` must be an int, but this is a float");
        // A name given a value that is not a function is no longer callable.
        image.eval("let size = 3", "t").unwrap();
        assert_eq!(result(&image, "user(10)"), "error: this is an int, and only a function can be called");
    }

    #[test]
    fn structs_that_refer_to_each_other() {
        let src = "struct Person { name: str, pet: Pet? }\nstruct Pet { name: str, owner: Person? }\nlet d = Pet(\"rex\", Person(\"ann\", none))\nlet q = Person(\"bo\", Pet(\"tib\", none))\n(d.owner.name, q.pet.name, q)";
        assert_eq!(run(src), "(\"ann\", \"tib\", Person(\"bo\", Pet(\"tib\", none)))");
        assert_eq!(run("struct A { b: B }\nstruct B { a: A?, n: int }\nfn f(x: A) -> int { x.b.n }\nf(A(B(none, 4)))"), "4");
        // A struct still must be declared somewhere in the text.
        assert!(report("struct A { b: Nope? }").contains("error: `Nope` is not a type that Rhom has"));
    }

    #[test]
    fn a_none_test_narrows() {
        let src = "struct Node { v: int, left: Node? = none, right: Node? = none }
fn sum(n: Node?) -> int {
    if n == none { return 0 }
    n.v + sum(n.left) + sum(n.right)
}
fn deepest(n: Node) -> int {
    if n.left != none && n.left.left != none { n.left.left.v } else if n.left == none { -1 } else { n.left.v }
}
fn walk(n: Node) -> int {
    var k = 0
    if n.left != none {
        var d = n.left
        d = none
        k = n.left.v
    }
    k
}
let t = Node(1, Node(2, Node(3)), Node(4))
(sum(t), deepest(t), deepest(Node(9)), deepest(Node(1, Node(5))), walk(t))";
        assert_eq!(run(src), "(10, 3, -1, 5, 2)");
        // A name that is defined again inside is not the one that was tested.
        let shadowed = "struct Node { v: int, left: Node? = none }\nfn f(n: Node) -> int { if n.left != none { let n = Node(7)\n n.left.v } else { 0 } }\nf(Node(1, Node(2)))";
        assert!(report(shadowed).contains("error: this is none, not a Node, so it has no field `v`"));
    }

    #[test]
    fn small_float_fields_in_their_struct() {
        // vec2 to vec4, quat and mat2 fields keep their floats in the struct; typed and untyped code read the same.
        let p = "struct P { a: vec3, b: vec2, q: quat, m: mat2, name: str, big: mat3 }\n\
                 fn typed(p: P) -> float { p.a.z + p.b.y + p.q.w + p.m[1].y + p.big[2].z }\n\
                 fn loose(p) { p.a.z + p.b.y + p.q.w + p.m[1].y + p.big[2].z }\n\
                 fn moved(p: P) -> P {\n var q = p\n q.a = vec3(10, 20, 30)\n q\n}\n\
                 let p = P(vec3(1, 2, 3), vec2(4, 5), quat(0, 0, 0, 1), mat2(1, 2, 3, 4), \"p\", mat3(1))\n";
        assert_eq!(run(&format!("{p}(typed(p), loose(p))")), "(14.0, 14.0)");
        assert_eq!(run(&format!("{p}(moved(p).a, p.a, moved(p) == p, p == P(vec3(1, 2, 3), vec2(4, 5), quat(0, 0, 0, 1), mat2(1, 2, 3, 4), \"p\", mat3(1)))")), "(vec3(10.0, 20.0, 30.0), vec3(1.0, 2.0, 3.0), false, true)");
        assert_eq!(run(&format!("{p}var u = p\nu.b = vec2(7, 8)\n(u.b, u.name, p.b)")), "(vec2(7.0, 8.0), \"p\", vec2(4.0, 5.0))");
        assert_eq!(run("struct T { a: vec3, n: int }\nT(vec3(1, 2, 3), 4)"), "T(vec3(1.0, 2.0, 3.0), 4)");
    }

    #[test]
    fn a_line_that_starts_with_an_operator() {
        assert_eq!(run("let xs = [3, 1, 2]\nlet ys = xs\n    |> sort\n    |> reverse\nlet zs = xs\n    .sort()\nlet n = 1\n    + 2\n    * 3\n(ys, zs, n)"), "([3, 2, 1], [1, 2, 3], 7)");
        // `-` starts a value, so it does not carry on; a value lost that way is a mistake.
        assert_eq!(run("fn f(t) {\n let u = t\n -u\n}\nf(2)"), "-2");
        // `|>` binds more tightly than a comparison.
        assert_eq!(run("let f = fn(x) { x * 2 }\n([1, 2] |> map(f) |> fold(0, fn(a, b) { a + b }) == 6, 1 + 2 |> str, true && [1] |> reverse == [1])"), "(true, \"3\", true)");
        assert!(report("let a = 10\nlet b = a\n  - 2\nb").contains("error: this line starts with `-`, so it is a value of its own, and nothing uses it\n  at test.rhom:3:3"));
    }

    #[test]
    fn changing_a_variable_with_an_operator() {
        let src = "var x = 1\nx += 2\nx *= 10\nx -= 1\nx /= 2\nx %= 5\nvar s = \"a\"\ns ++= \"b\"\nvar a = [1, 2]\na[0] += 5\nstruct P { x: int }\nvar p = P(1)\np.x += 4\nvar v = vec3(1)\nv *= 2.0\n(x, s, a, p, v)";
        assert_eq!(run(src), "(4, \"ab\", [6, 2], P(5), vec3(2.0, 2.0, 2.0))");
        assert!(report("let y = 1\ny += 1").contains("error: `y` was declared with `let`, so its value cannot be changed"));
        assert!(report("3 += 1").contains("error: only a variable can be changed with `+=`"));
    }

    #[test]
    fn calling_the_function_in_a_field() {
        let src = "struct Button { label: str, on_click }\nstruct Typed { op: any = none }\nfn run(b) { b.on_click(2) }\nlet b = Button(\"ok\", fn(x) { x * 10 })\nlet t = Typed(fn(a, b) { a + b })\nfn label(b: Button) -> str { \"called\" }\n(b.on_click(1), (b.on_click)(3), run(b), t.op(1, 2), b.label(), (b.label))";
        assert_eq!(run(src), "(10, 30, 20, 3, \"called\", \"ok\")");
        assert!(report("struct S { f = 3 }\nS().f(1)").contains("error: this is an int, and only a function can be called"));
        assert!(report("struct S { g }\nS(1).nothing(2)").contains("error: `nothing` is not defined"));
    }

    #[test]
    fn enums() {
        let shape = "enum Shape {\n    Circle(radius: float)\n    Rect(w: float, h: float)\n    Empty\n}\n";
        let area = "fn area(s: Shape) -> float {\n    match s {\n        Circle(r) => 3.0 * r * r\n        Rect(w, h) => w * h\n        Empty => 0.0\n    }\n}\n";
        assert_eq!(run(&format!("{shape}{area}(area(Circle(1)), area(Rect(2, 3)), area(Empty), Empty, Circle(2), Rect(1, 2) == Rect(1, 2))")), "(3.0, 6.0, 0.0, Empty, Circle(2.0), true)");
        // An enum that holds itself, kinds in an array, and a field read when the kind is found at run time.
        let tree = "enum Tree { Leaf, Node(left: Tree, value: int, right: Tree) }\nfn sum(t: Tree) -> int {\n    match t {\n        Leaf => 0\n        Node(l, v, r) => sum(l) + v + sum(r)\n    }\n}\n";
        assert_eq!(run(&format!("{tree}sum(Node(Node(Leaf, 1, Leaf), 2, Node(Leaf, 3, Leaf)))")), "6");
        assert_eq!(run(&format!("{shape}var all: [Shape] = [Empty]\npush(all, Circle(3))\nlet s: Shape = Rect(1, 2)\n(all, s.w, Empty())")), "([Empty, Circle(3.0)], 1.0, Empty)");
        // A struct is taken apart by a pattern too.
        assert_eq!(run("struct P { x: int, y: int }\nlet P(a, b) = P(1, 2)\nmatch P(3, 4) { P(x) => x }"), "3");
        assert!(report(&format!("{shape}fn area(s: Shape) -> float {{\n    match s {{\n        Circle(r) => r\n    }}\n}}"))
            .contains("error: this `match` does not handle every kind of `Shape`: `Rect` and `Empty` are missing\n  at test.rhom:7:5\n  7 |     match s {\n    |     ^\n  hint: add an arm for each, as in `Rect(w, h) => ...`, or end with `_ => ...` for the rest"));
        assert!(report(&format!("{shape}Shape(1)")).contains("error: `Shape` is an enum, so a value of it is one of its kinds\n  at test.rhom:6:1\n  6 | Shape(1)\n    | ^\n  hint: make one of them: `Circle(...)`, `Rect(...)` or `Empty`"));
        assert!(report(&format!("{shape}fn f(s: Shape) {{ s }}\nf(3)")).contains("error: argument 1 of `f` must be a Shape, but this is an int"));
        assert!(report(&format!("{shape}match Circle(1.0) {{ Circle(r, q) => r }}")).contains("error: `Circle` has 1 field, but this pattern has 2 parts"));
        assert!(report("enum Colour { }").contains("error: `enum Colour` has no kinds"));
        assert!(report("enum Colour { Red, Red }").contains("error: `Red` is named twice in `enum Colour`"));
        assert!(report("enum Colour { Red { x: int } }").contains("hint: the fields of a kind of enum go between brackets: `Red(x: float, y: float)`"));
    }

    #[test]
    fn enums_defined_again() {
        let (_turn, image) = image();
        let shape = "enum Shape { Circle(r: float), Empty }";
        result(&image, &format!("{shape}\nlet a = Circle(2.0)\nfn area(s: Shape) -> float {{\n    match s {{\n        Circle(r) => r * r\n        Empty => 0.0\n    }}\n}}"));
        // The same kinds: values made before are still of the enum.
        result(&image, shape);
        assert_eq!(result(&image, "area(a)"), "4.0");
        // Other kinds: values made before keep the old definition, and a kind that went is no longer a name.
        result(&image, "enum Shape { Square(side: float), Empty }");
        assert_eq!(result(&image, "match a { Circle(r) => r\n _ => -1 }"), "error: `Circle` is no longer a kind of `Shape`: the enum was defined again without it");
        assert_eq!(result(&image, "Circle(1)"), "error: `Circle` is no longer a kind of `Shape`: the enum was defined again without it");
        assert!(report_in(&image, "match a { Square(x) => x\n Circle => 0 }").contains("hint: match the kinds it has now: `Square(...)` or `Empty`; a value made before keeps its old kind and fits none of them, so end with `_ => ...` to take it"));
        assert_eq!(result(&image, "fn side(s: Shape) -> float {\n    match s {\n        Square(x) => x\n        Empty => 0.0\n    }\n}\nside(Square(3))"), "3.0");
        // `area` sent again for the new `Shape` takes the place of the old one, so an old value is not quietly given to the old code.
        assert_eq!(result(&image, "fn area(s: Shape) -> float {\n    match s {\n        Square(x) => x * x\n        Empty => 0.0\n    }\n}\narea(Square(3))"), "9.0");
        let d = image.eval("area(a)", "test.rhom").unwrap_err();
        assert_eq!((d.msg.as_str(), d.hint.as_deref()), ("argument 1 of `area` must be a Shape, but this is a Circle as it was defined earlier", Some("`Circle` was defined again after this value was made; make the value again")));
    }

    #[test]
    fn errors_raised_and_caught() {
        let check = "fn check(n) {\n    if n < 0 { error(\"n is negative\", \"give 0 or more\") }\n    n * 2\n}\n";
        assert_eq!(run(&format!("{check}(try check(3) catch {{ -1 }}, try check(-3) catch e {{ (e.message, e.hint, e.line) }}, try check(-1))")),
            "(6, (\"n is negative\", \"give 0 or more\", 2), Error(\"n is negative\", \"give 0 or more\", 2))");
        // An error of the language is caught the same way, and `match` can tell an Error from a value.
        assert_eq!(run("let r = try 1 / 0\nmatch try int(\"q\") {\n    Error(m) => (r.message, m)\n    n => n\n}"), "(\"an int cannot be divided by zero\", \"`int` cannot read \\\"q\\\" as a whole number\")");
        // `try` in typed code, nested, and left by `continue` and `return`.
        assert_eq!(run("fn parse(s: str) -> int { try int(s) catch { -1 } }\n(parse(\"7\"), parse(\"x\"))"), "(7, -1)");
        assert_eq!(run("try {\n    try error(\"inner\") catch e { error(\"outer after \" ++ e.message) }\n} catch e { e.message }"), "\"outer after inner\"");
        assert_eq!(run("fn f(xs) {\n    for x in xs {\n        let v = try 12 / x catch { continue }\n        if x > 2 { return v }\n    }\n    -1\n}\nf([0, 1, 0, 4])"), "3");
        assert_eq!(run("assert(1 + 1 == 2)\nassert(true, \"fine\")"), "");
        assert!(report("assert(1 + 1 == 3, \"sums\")").starts_with("error: assert failed: sums\n  at test.rhom:1:1\n"));
        assert!(report("assert(3)").contains("error: `assert` checks a condition, which is true or false, but this is an int"));
        assert!(report("error(\"the file is empty\", \"give it a file with a line in it\")")
            .starts_with("error: the file is empty\n  at test.rhom:1:1\n  1 | error(\"the file is empty\", \"give it a file with a line in it\")\n    | ^\n  hint: give it a file with a line in it"));
        assert!(report("catch { 1 }").contains("hint: `catch` comes after `try`"));
    }

    #[test]
    fn struct_values_brought_over() {
        let (_turn, image) = image();
        image.eval("struct Point { x: float, y: float }\nlet p = Point(1, 2)\nvar pts = [Point(3, 4), Point(5, 6)]\nlet named = [\"a\": Point(7, 8)]\nlet mixed: [any] = [1, (Point(0, 1), \"t\")]\nstruct Scene { pts: [Point] }\nlet scene = Scene([Point(9, 9)])\nlet kept = scene.pts\nfn old_x(q: Point) -> float { q.x }", "test").unwrap();
        runtime::capture_output();
        image.eval("struct Point { x: float, y: float, z: float = 0.5 }", "test").unwrap();
        // `Scene` and `old_x` rely on `Point`, so they are compiled again, and the scene is brought over.
        assert_eq!(runtime::take_output(), "note: 5 values of `Point` brought over to its new definition\nnote: 1 value of `Scene` brought over to its new definition\nnote: compiled again for the new definitions: `Scene`, `old_x`\n");
        // Globals, typed arrays and maps, and what untyped arrays and tuples hold.
        assert_eq!(result(&image, "(p, pts, named, mixed)"), "(Point(1.0, 2.0, 0.5), [Point(3.0, 4.0, 0.5), Point(5.0, 6.0, 0.5)], [\"a\": Point(7.0, 8.0, 0.5)], [1, (Point(0.0, 1.0, 0.5), \"t\")])");
        assert_eq!(result(&image, "pts.push(Point(0, 0, 1))\nfn total(ps: [Point]) -> float {\n    var t = 0.0\n    for q in ps { t += q.z }\n    t\n}\ntotal(pts)"), "2.0");
        // `Scene` was compiled again, so the array it holds was brought over with it.
        assert_eq!(result(&image, "(kept, scene.pts[0].z)"), "([Point(9.0, 9.0, 0.5)], 0.5)");
        // What a closure holds is left to the code compiled for the old `Point`. Such an old value
        // is brought over where new code wants it, or a field only the new definition has is read.
        assert_eq!(result(&image, "let held = (fn() { let q = Point(9, 9, 0.0)\n fn() { q } })()"), "");
        image.eval("struct Point { x: float, y: float, z: float = 0.5, t: int = 2 }\nlet old = held()\nfn depth(q: Point) -> float { q.z }", "test").unwrap();
        assert_eq!(result(&image, "(depth(old), old.t, old)"), "(0.0, 2, Point(9.0, 9.0, 0.0))");
        // `old_x` was compiled again, so it takes the new value.
        assert_eq!(result(&image, "old_x(p)"), "1.0");
        // A value that cannot be brought over keeps its old definition, and the note says why.
        runtime::capture_output();
        image.eval("struct Point { x: float, y: float, w: str }", "test").unwrap();
        assert!(runtime::take_output().starts_with("note: 5 values of `Point` kept the old definition, because the field `w` is new and has no default; give the field a default"));
        assert_eq!(result(&image, "fn label(q: Point) -> str { q.w }\nlabel(p)"), "error: argument 1 of `label` must be a Point, but this is a `Point` made before `Point` was defined again, and it cannot be brought over: the field `w` is new and has no default");
        assert_eq!(result(&image, "struct Point { x: float, y: float, w: str = \"-\" }\n(p, label(p), old.w)"), "(Point(1.0, 2.0, \"-\"), \"-\", \"-\")");
        // A field whose type changed takes its default.
        assert_eq!(result(&image, "struct Point { x: int = 0, y: float }\np"), "Point(0, 2.0)");
        // Kinds of an enum are brought over as structs are.
        assert_eq!(result(&image, "enum Shape { Circle(r: float), Empty }\nlet shapes = [Circle(1), Empty]\nenum Shape { Circle(r: float, filled: bool = false), Empty, Square(s: float) }\nshapes"), "[Circle(1.0, false), Empty]");
    }

    #[test]
    fn a_long_chain_of_values_is_swept_without_deep_calls() {
        let (_turn, image) = image();
        // A linked list far deeper than a stack of calls could follow, with an old `Point` at its end.
        image.eval("struct Node { value, next }\nstruct Point { x: float, y: float }\nvar list = Node(Point(1, 2), none)\nfor i in 0..300000 { list = Node(i, list) }\nlet items = [list, (list, 1)]", "test").unwrap();
        runtime::capture_output();
        image.eval("struct Point { x: float, y: float, z: float = 0.5 }", "test").unwrap();
        assert_eq!(runtime::take_output(), "note: 1 value of `Point` brought over to its new definition\n");
        assert_eq!(result(&image, "var n = list\nvar count = 0\nwhile n.next != none {\n    n = n.next\n    count += 1\n}\n(count, n.value, items[0].value)"), "(300000, Point(1.0, 2.0, 0.5), 299999)");
        // Other tests share the heap: leave nothing so big in it.
        assert_eq!(result(&image, "list = none\nn = none\nitems.clear()"), "");
    }

    #[test]
    fn a_long_chain_of_values_is_printed_compared_and_hashed() {
        let (_turn, image) = image();
        // Deeper than a stack of calls could follow.
        image.eval("struct Node { value, next }\nfn build(n) {\n    var l = none\n    for i in 0..n { l = Node(i, l) }\n    l\n}\nvar a = build(300000)\nvar b = build(300000)\nvar c = Node(0, build(299999))", "test").unwrap();
        assert_eq!(result(&image, "let text = str(a)\n(text.len, text.starts_with(\"Node(299999, Node(299998, \"), text.contains(\"Node(1, Node(0, none))))\"))"), "(4088894, true, true)");
        assert_eq!(result(&image, "(a == b, a == c, a != b)"), "(true, false, false)");
        assert_eq!(result(&image, "var m = [a: \"found\"]\nm[b]"), "\"found\"");
        // An array or a map that holds itself is shown once, and equals itself.
        assert_eq!(result(&image, "var ring: [any] = [1]\nring.push(ring)\nvar names: [str: any] = [\"k\": 1]\nnames[\"self\"] = names\n(ring, names, ring == ring)"), "([1, [...]], [\"k\": 1, \"self\": [...]], true)");
        // A value held twice is shown twice.
        assert_eq!(result(&image, "let pair = [1, 2]\n([pair, pair], [pair, pair] == [[1, 2], [1, 2]], [pair, (pair,)] == [pair, (3,)])"), "([[1, 2], [1, 2]], true, false)");
        // Other tests share the heap: leave nothing so big in it.
        assert_eq!(result(&image, "a = none\nb = none\nc = none\nm.clear()\nring.clear()\nnames.clear()"), "");
    }

    #[test]
    fn dependents_compiled_again() {
        let (_turn, image) = image();
        image.eval("struct Point { x: float, y: float }\nstruct Scene { pts: [Point] }\nlet scene = Scene([Point(1, 2)])\nfn origin() { Point(0, 0) }\nfn norm(q: Point) -> float { sqrt(q.x * q.x + q.y * q.y) }\nfn first(s: Scene) -> float { s.pts[0].x }", "test").unwrap();
        runtime::capture_output();
        image.eval("struct Point { x: float, z: float = 5.0 }", "test").unwrap();
        let out = runtime::take_output();
        assert!(out.contains("note: compiled again for the new definitions: `Scene`, `origin`, `first`\n"), "{out}");
        assert!(out.contains("note: `norm` still uses the old `Point`, because it does not compile with the new one:\nerror: `Point` has no field `y`\n  at test:5:48\n"), "{out}");
        // A function that makes a `Point` makes a new one, and a struct that holds them holds new ones.
        assert_eq!(result(&image, "(origin(), scene, first(scene))"), "(Point(0.0, 0.0), Scene([Point(1.0, 5.0)]), 1.0)");
        // What no longer compiles is reported once, not after every form.
        runtime::capture_output();
        assert_eq!(result(&image, "1 + 1"), "2");
        assert_eq!(runtime::take_output(), "");
        // Once `Point` has `y` again, `norm` compiles again by itself.
        runtime::capture_output();
        assert_eq!(result(&image, "struct Point { x: float, y: float = 4.0, z: float = 5.0 }\nnorm(Point(3))"), "5.0");
        assert!(runtime::take_output().contains("`norm`"));
        // A `match` on the kinds of an enum is compiled again with them.
        image.eval("enum Shape { Circle(r: float), Empty }\nfn area(s: Shape) -> float {\n    match s {\n        Circle(r) => 3.0 * r * r\n        Empty => 0.0\n    }\n}", "test").unwrap();
        runtime::capture_output();
        image.eval("enum Shape { Circle(r: float), Empty, Square(s: float) }", "test").unwrap();
        let out = runtime::take_output();
        assert!(out.contains("note: `area` still uses the old `Shape`, because it does not compile with the new one:\nerror: this `match` does not handle every kind of `Shape`"), "{out}");
    }

    #[test]
    fn printf_format_and_time() {
        let (_turn, image) = image();
        runtime::capture_output();
        image.eval("printf(\"%-6s|%6.2f|%05d|%+d|%x|%e|%g|%c|%%|%s\\n\", \"pear\", 3.14159, 42, 7, 255, 1500.0, 0.0001234, 65, [1, 2])\nprintf(\"%.1f \", vec2(1, 2))\nprintf(\"done\\n\")", "test").unwrap();
        assert_eq!(runtime::take_output(), "pear  |  3.14|00042|+7|ff|1.500000e+03|0.0001234|A|%|[1, 2]\nvec2(1.0, 2.0) done\n");
        assert_eq!(result(&image, "(format(\"%3d%%\", 7), format(\"%g %g\", 1234567.0, 0.5), format(\"%.2s\", \"abc\"))"), "(\"  7%\", \"1.23457e+06 0.5\", \"ab\")");
        assert_eq!(result(&image, "printf(\"%d\", 2.5)"), "error: `%d` in the format given to `printf` needs an int (a float with a fraction needs `%f`), but value 1 is a float");
        assert_eq!(result(&image, "printf(\"%d %d\", 1)"), "error: the format given to `printf` has 2 `%` places, but it was given 1 value");
        assert_eq!(result(&image, "format(\"%d\", 1, 2)"), "error: `format` was given 2 values, but its format has only 1 `%` place");
        assert_eq!(result(&image, "let t = ticks()\nlet c = clock()\n(ticks() >= t, clock() >= c, time() > 1.7e9, date().len, date(0.0).len)"), "(true, true, true, 19, 19)");
    }

    #[test]
    fn macros() {
        let (_turn, image) = image();
        let ok = |src: &str| result(&image, src);
        // A quote puts trees in; the names a quote binds are its own (hygiene).
        assert_eq!(ok("macro twice(e) { quote { $e + $e } }\ntwice!(3 * 2)"), "12");
        assert_eq!(ok("macro timed(label, body) {\n    quote {\n        let start = 100\n        let result = $body\n        result\n    }\n}\nlet start = 1\ntimed!(\"x\") { start + 1 }"), "2");
        // A block after the call is the last argument, except where a `{` starts a body.
        assert_eq!(ok("macro unless(c, body) { quote { if !$c $body } }\nvar n = 0\nunless!(n > 5) { n = 7 }\nn"), "7");
        assert_eq!(ok("macro same(e) { quote { $e } }\nif same!(true) { 1 } else { 2 }"), "1");
        // `$...xs` puts in each tree of an array; `parts`, `kind`, `name` look inside a tree.
        assert_eq!(ok("macro list(t) { let items = parts(t)\n quote { [$...items] } }\nlist!((1, 2, 3))"), "[1, 2, 3]");
        assert_eq!(ok("(kind(quote { f(x) }), name(quote { f(x) }), kind(quote { 1 + 2 }), name(quote { 7 }))"), "(\"call\", \"f\", \"binary\", none)");
        // `$name` where a name is bound, with `ident`: a name the caller's code sees.
        assert_eq!(ok("macro define(n, v) { quote { let $n = $v } }\ndefine!(answer, 42)\nanswer"), "42");
        assert_eq!(ok("macro each(xs, body) { let it = ident(\"it\")\n quote { for $it in $xs $body } }\nvar t = 0\neach!([1, 2, 3]) { t += it }\nt"), "6");
        // `source`, `expand`, and a tree as the prompt shows it.
        assert_eq!(ok("macro check(c) { let text = source(c)\n quote { if !$c { error(\"check failed: \" ++ $text) } } }\ncheck!(1 + 1 == 3)"), "error: check failed: 1 + 1 == 3");
        assert_eq!(ok("expand(quote { twice!(a) })"), "quote { a + a }");
        assert_eq!(ok("quote { let y = 1 + 2 * 3 }").starts_with("quote { let y·"), true);
        // Errors: at the tree `fail` was given, or in the macro with a note.
        assert_eq!(ok("macro swap(a, b) { if kind(a) != \"name\" { fail(a, \"swap! needs names\") }\n quote { 1 } }\nswap!(f(1), x)"), "error: swap! needs names");
        let d = image.eval("swap!(f(1), x)", "t.rhom").unwrap_err();
        assert_eq!((d.pos.line, d.pos.col), (1, 7));
        assert_eq!(ok("nope!(1)"), "error: there is no macro `nope!`");
        assert_eq!(ok("print!(1)"), "error: there is no macro `print!`");
        assert_eq!(ok("twice!(1, 2)"), "error: `twice!` takes 1 tree, but this call gives it 2 trees");
        assert_eq!(ok("macro loopy(a) { quote { loopy!($a) } }\nloopy!(1)"), "error: the macro `loopy!` expands into a call of itself, over and over");
        assert_eq!(ok("macro bad(a) { [print] }\nbad!(1)"), "error: the macro `bad!` gave back what is not code: a function cannot be put into code; a macro works with trees");
        assert_eq!(ok("let x = $y"), "error: `$` puts a tree into a `quote`, and this is not inside one");
        // Defining a macro again compiles again what calls it.
        assert_eq!(ok("fn f() { twice!(21) }\nf()"), "42");
        assert_eq!(ok("macro twice(e) { quote { $e * 3 } }\nf()"), "63");
    }

    #[test]
    fn macros_on_declarations() {
        let (_turn, image) = image();
        let ok = |src: &str| result(&image, src);
        // A macro's line before a function is given the function; `with_body` keeps its heading.
        assert_eq!(ok("macro plus(f) { with_body(f, quote { $(f.body) + 1 }) }\nmacro tens(f) { with_body(f, quote { $(f.body) * 10 }) }\nplus!\n/// Twice.\nfn two(x: int) -> int { x * 2 }\n(two(3), doc(\"two\"), signature(\"two\"))"), "(7, \"Twice.\", \"fn two(x: int) -> int\")");
        // Of two lines, the one nearest the declaration works first.
        assert_eq!(ok("plus!\ntens!\nfn a(x) { x }\ntens!\nplus!\nfn b(x) { x }\n(a(2), b(2))"), "(21, 30)");
        // What it makes may be several definitions; its quotes share the names they bind.
        assert_eq!(ok("var runs = 0\nmacro memo(f) {\n    let plain = ident(f.name ++ \"_plain\")\n    let args = f.params\n    quote {\n        $(renamed(f, plain))\n        let cache = [:]\n        $(with_body(f, quote {\n            let key = ($...args,)\n            if !has(cache, key) { cache[key] = $plain($...args) }\n            cache[key]\n        }))\n    }\n}\nmemo!\nfn fib(n: int) -> int {\n    runs += 1\n    if n < 2 { n } else { fib(n - 1) + fib(n - 2) }\n}\n(fib(50), runs)"), "(12586269025, 51)");
        // A struct's tree has its fields and types; `$s` stands where a type is written, `v.$f` for a field.
        assert_eq!(ok("macro summed(s) {\n    let terms = map(s.fields, fn(f) { quote { v.$f } })\n    let T = s.types[0]\n    quote {\n        $s\n        fn total(v: $s) -> $T { sum_of([$...terms]) }\n    }\n}\nfn sum_of(xs) {\n    var t = 0.0\n    for x in xs { t += x }\n    t\n}\nsummed!\nstruct V { x: float, y: float }\ntotal(V(1.5, 2.0))"), "3.5");
        assert_eq!(ok("let t = quote { fn f(a: int, b) -> float { a } }\n(t.kind, t.name, t.types, t.result, source(t.params[1]), quote { struct P { x: int } }.fields.len)"), "(\"fn\", \"f\", [\"int\", none], \"float\", \"b\", 1)");
        // Defining the macro again compiles what stands under it again.
        assert_eq!(ok("macro plus(f) { with_body(f, quote { $(f.body) + 100 }) }\ntwo(3)"), "106");
        // Mistakes are said in plain words.
        assert_eq!(ok("macro pair(a, b) { a }\npair!\nfn c() { 1 }"), "error: `pair!` on the line before a declaration is given 1 tree, the declaration, but it takes 2 trees");
        assert_eq!(ok("macro bad(d) { d.params }\nbad!\nstruct Q { x: int }"), "error: `.params` is for the tree of a function, but this tree is a struct");
        assert_eq!(ok("macro bad(d) { d.size }\nbad!\nfn c() { 1 }"), "error: a tree has no `size`");
        assert!(crate::parser::parse("plus!").unwrap_err().incomplete && crate::parser::parse("plus!\n").unwrap_err().incomplete);
    }

    #[test]
    fn mistakes_that_were_silent_are_errors() {
        let (_turn, image) = image();
        let ok = |src: &str| result(&image, src);
        // A constant with a type is checked when its file loads, used or not.
        let files = Files::new("typed-constant", &[("app.rhom", "let good: int = 3\nlet wrong: bool = \"a\"\nfn main() { 1 }\n")]);
        let d = image.load_program(&files.0.join("app.rhom")).unwrap_err();
        assert_eq!((d.msg.as_str(), d.pos.line), ("`wrong` must be a bool, but this is a str", 2));
        // A name inside the braces of a string is a mention of it.
        let files = Files::new("named-in-text", &[("app.rhom", "let top = 3\nfn twice(x) { x * 2 }\nfn shown() { \"{top} {twice(top)}\" }\n")]);
        image.load_program(&files.0.join("app.rhom")).unwrap();
        assert_eq!(result_in(&image, "shown()", "app"), "\"3 6\"");
        // An item of a typed array literal is checked where it is written.
        let d = image.eval("fn f() {\n    let a: [int] = [1,\n        \"b\"]\n    a\n}", "test").unwrap_err();
        assert_eq!((d.msg.as_str(), d.pos.line, d.pos.col), ("an element of an [int] array must be an int, but this is a str", 3, 9));
        assert_eq!(ok("let fs: [float] = [1, 2.5]\nfs"), "[1.0, 2.5]");
        // A key of another type than the map's keys can never be found.
        assert_eq!(ok("let ages = [\"a\": 1]\nages['a']"), "error: a key of a [str: int] map must be a str, but this is a char");
        assert_eq!(ok("has(['a': 1], \"a\")"), "error: a key of a [char: int] map must be a char, but this is a str");
        assert_eq!(ok("get(ages, 3, 0)"), "error: a key of a [str: int] map must be a str, but this is an int");
        assert_eq!(ok("(ages[str('a')], [1.5: 2, 2.0: 3][2], has([any: any](), 'a'))"), "(1, 3, false)");
        let d = image.eval("ages['a']", "test").unwrap_err();
        assert!(d.hint.as_deref().is_some_and(|h| h.contains("str(c)")), "{:?}", d.hint);
        // A comparison or a sum on a line of its own, with lines after it.
        let d = image.eval("fn g() {\n    var x = 1\n    x == 2\n    x\n}", "test").unwrap_err();
        assert_eq!((d.msg.as_str(), d.hint.as_deref()), ("the result of this `==` is not used", Some("`==` compares; to give `x` a new value write `x = ...`")));
        assert_eq!(ok("fn g() {\n    var x = 1\n    x + 1\n    x\n}"), "error: the result of this `+` is not used");
        assert_eq!(ok("fn g(x) {\n    let y = x\n    y == 2\n}\ng(2)"), "true");
    }

    #[test]
    fn sums_pairs_signs_and_hex() {
        let (_turn, image) = image();
        let ok = |src: &str| result(&image, src);
        assert_eq!(ok("(sum([1, 2, 3]), sum([1, 2.5]), sum([vec2(1.0, 2.0), vec2(0.5, 0.5)]), sum([int]()), sum([float]()))"), "(6, 3.5, vec2(1.5, 2.5), 0, 0.0)");
        assert_eq!(ok("let t: int = sum([1, 2])\nt"), "3");
        assert_eq!(ok("sum([\"a\"])"), "error: `sum` adds numbers or vectors, but element 0 is a str");
        assert_eq!(ok("sum([9223372036854775807, 1])"), "error: the sum is too large for an int");
        assert_eq!(ok("(zip([1, 2, 3], [\"a\", \"b\"]), enumerate(['x', 'y']), zip([int](), [1]))"), "([(1, \"a\"), (2, \"b\")], [(0, 'x'), (1, 'y')], [])");
        assert_eq!(ok("var out = 0\nfor (i, x) in enumerate([5, 6]) { out += i * x }\nfor (a, b) in zip([1, 2], [10, 20]) { out += a * b }\nout"), "56");
        assert_eq!(ok("zip([1], 2)"), "error: `zip` needs an array as its second argument, but it was given an int");
        assert_eq!(ok("(sign(-3), sign(0), sign(2.5), sign(vec2(-1.0, 4.0)), fract(2.75), fract(-0.25), fract(vec2(1.5, 2.25)))"), "(-1, 0, 1.0, vec2(-1.0, 1.0), 0.75, 0.75, vec2(0.5, 0.25))");
        assert_eq!(ok("(0xff, 0xFF8800, 0b1010, 0x10 + 1)"), "(255, 16746496, 10, 17)");
        assert_eq!(crate::parser::parse("0xfg").unwrap_err().msg, "`0xfg` is not a hex number");
        assert_eq!(crate::parser::parse("0b12").unwrap_err().msg, "`0b12` is not a binary number");
        // A saved PNG is compressed, and reads back as it was.
        let dir = std::env::temp_dir().join(format!("rhom-png-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("flat.png");
        assert_eq!(ok(&format!("let img = image(200, 100)\nfor y in 0..100 {{ for x in 0..200 {{ img[x, y] = vec3(0.25, 0.5, 1.0) }} }}\nsave(img, {0:?})\nlet back = load_image({0:?})\n(back.width, back.height, back[7, 9])", file.to_str().unwrap())), "(200, 100, vec4(0.2509804, 0.5019608, 1.0, 1.0))");
        assert!(std::fs::metadata(&file).unwrap().len() < 2000);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_prompt_takes_up_the_package_of_its_directory() {
        let (_turn, image) = image();
        let lib = Files::new("needed-lib", &[("package.rhom", "package(name: \"lib\", version: \"0.1.0\", main: \"lib.rhom\", needs: [])\n"), ("lib.rhom", "pub fn nine() { 9 }\n")]);
        let needs = format!("package(name: \"app\", version: \"0.1.0\", main: \"app.rhom\", needs: [{:?}])\n", lib.0.to_str().unwrap());
        let app = Files::new("needing-app", &[("package.rhom", &needs), ("app.rhom", "import lib\nfn main() { lib.nine() }\n")]);
        assert_eq!(result(&image, "import lib"), "error: there is no module `lib`");
        assert_eq!(image.adopt_package(&app.0, true).unwrap(), Some("app".to_string()));
        assert_eq!(result(&image, "import lib\nlib.nine()"), "9");
        // Once it has a package it keeps it.
        assert_eq!(image.adopt_package(&lib.0, true).unwrap(), None);
    }

    #[test]
    fn a_function_is_called_while_the_program_waits() {
        let (_turn, image) = image();
        let ok = |src: &str| result(&image, src);
        assert_eq!(ok("var ticks = 0\nwhile_waiting(fn() { ticks += 1 })"), "");
        // A thread waiting on a queue calls it until something comes.
        let (tx, rx) = std::sync::mpsc::channel();
        WAITING_IMAGE.store(&image as *const Image as *mut Image, std::sync::atomic::Ordering::Release);
        let sender = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(400));
            tx.send(7).unwrap();
        });
        assert_eq!(wait_for(&rx), Ok(7));
        sender.join().unwrap();
        WAITING_IMAGE.store(std::ptr::null_mut(), std::sync::atomic::Ordering::Release);
        assert_eq!(ok("ticks > 2"), "true");
        // An error in it is dropped, and the next call still happens.
        assert_eq!(ok("while_waiting(fn() {\n    ticks += 1\n    [1][5]\n})\nticks = 0"), "");
        image.waiting_tick();
        image.waiting_tick();
        assert_eq!(ok("ticks"), "2");
        assert_eq!(ok("while_waiting(none)\nticks = 0"), "");
        image.waiting_tick();
        assert_eq!(ok("ticks"), "0");
        assert_eq!(ok("while_waiting(3)"), "error: `while_waiting` needs a function of no arguments, or none, but it was given an int");
    }

    #[test]
    fn macros_across_modules() {
        let (_turn, image) = image();
        let files = Files::new("macros", &[
            ("tools.rhom", "fn helper(x) { x * 100 }\npub macro scaled(e) { quote { helper($e) } }\npub macro twice(e) { quote { $e + $e } }\nmacro hidden(e) { quote { $e } }\n"),
            ("app.rhom", "import tools { twice! }\nimport tools\nfn f() { twice!(21) }\nfn g() { tools.scaled!(2) }\n"),
        ]);
        image.load_program(&files.0.join("app.rhom")).unwrap();
        let ok = |src: &str, module: &str| match image.eval_in(src, "t", module) {
            Ok(text) => text.unwrap_or_default(),
            Err(d) => format!("error: {}", d.msg),
        };
        // A name in a macro's quote means what it means in the macro's module, private or not.
        assert_eq!(ok("(f(), g())", "app"), "(42, 200)");
        assert_eq!(ok("let helper = 7\ntools.scaled!(3)", "app"), "300");
        assert_eq!(ok("tools.hidden!(1)", "app"), "error: there is no macro `tools.hidden!`");
        // Defined again in its module, an imported macro's callers are compiled again.
        ok("macro twice(e) { quote { $e * 3 } }", "tools");
        assert_eq!(ok("f()", "app"), "63");
    }

    #[test]
    fn cross_references_skip_locals_of_the_same_name() {
        let (_turn, image) = image();
        let files = Files::new("xref", &[
            ("geo.rhom", "pub fn area(r: float) -> float { r * r }\n"),
            ("app.rhom", "import geo\nstruct Disc { area: float }\nvar total = 0.0\nfn area(x: float) -> float { x }\nfn uses() -> float { geo.area(2.0) + area(1.0) }\nfn shadow(area: float) -> float { area + 1.0 }\nfn local() -> float {\n    let area = 3.0\n    var total = area\n    total = 2.0\n    total\n}\nfn field(d: Disc) -> float { d.area }\nfn sugar() -> float { 2.0.area() }\nfn closure() -> float {\n    let f = fn(area: float) { area }\n    f(1.0)\n}\nfn bump() { total = total + 1.0 }\n"),
        ]);
        image.load_program(&files.0.join("app.rhom")).unwrap();
        let who = |kind: &str, name: &str| -> Vec<String> { image.uses_of(kind, name).into_iter().map(|(m, what, _, line, _)| format!("{what} ({m}) {line}")).collect() };
        // A parameter, a let, a closure's parameter and a field named `area` are not uses of it.
        assert_eq!(who("references", "area"), ["fn uses (app) 5", "fn uses (app) 5", "fn sugar (app) 14"]);
        assert_eq!(who("calls", "area"), ["fn uses (app) 5", "fn uses (app) 5", "fn sugar (app) 14"]);
        // `geo.area` is not app's own `area`.
        assert_eq!(who("calls", "geo.area"), ["fn uses (app) 5", "fn sugar (app) 14"]);
        assert_eq!(who("references", "app.area"), ["fn uses (app) 5", "fn sugar (app) 14"]);
        // `var total` inside `local` is its own; only bump sets the global.
        assert_eq!(who("sets", "total"), ["fn bump (app) 19"]);
        assert_eq!(who("references", "total"), ["fn bump (app) 19", "fn bump (app) 19"]);
        assert_eq!(who("calls-who", "uses"), ["calls geo.area (app) 5", "calls area (app) 5"]);
    }

    #[test]
    fn sealed_modules() {
        let (_turn, image) = image();
        let files = Files::new("sealed", &[("geo.rhom", "seal\npub fn len2(a: float, b: float) -> float { sq(a) + sq(b) }\npub fn sq(x: float) -> float { x * x }\n"), ("app.rhom", "import geo\n")]);
        image.load_program(&files.0.join("app.rhom")).unwrap();
        let ok = |src: &str, module: &str| match image.eval_in(src, "t", module) {
            Ok(text) => text.unwrap_or_default(),
            Err(d) => format!("error: {}", d.msg),
        };
        assert_eq!(ok("geo.len2(3, 4)", "app"), "25.0");
        // A function of it is not defined again at the prompt, only by reloading the file.
        assert_eq!(ok("fn sq(x: float) -> float { 0.0 }", "geo"), "error: the module `geo` is sealed, so its functions are defined again only by reloading it");
        files.write("geo.rhom", "seal\npub fn len2(a: float, b: float) -> float { sq(a) + sq(b) }\npub fn sq(x: float) -> float { 7.0 }\n");
        assert_eq!(ok("reload geo\ngeo.len2(3, 4)", "app"), "14.0");
        // `seal m` at the prompt seals a module that is loaded, and compiles it again.
        files.write("geo.rhom", "pub fn len2(a: float, b: float) -> float { sq(a) + sq(b) }\npub fn sq(x: float) -> float { x }\n");
        assert_eq!(ok("reload geo\nfn sq(x: float) -> float { x + 1 }", "geo"), "sq");
        assert_eq!(ok("seal geo\ngeo.len2(3, 4)", "app"), "9.0");
        assert_eq!(ok("seal nowhere", "app"), "error: there is no module `nowhere` to seal");
    }

    #[test]
    fn optional_values_and_function_types() {
        let (_turn, image) = image();
        image.eval("fn next(x: int?) -> int { if x == none { 0 } else { x + 1 } }\nfn find(xs: [int], v: int) -> int? {\n    for i in 0..xs.len {\n        if xs[i] == v { return i }\n    }\n    none\n}\nstruct Item { name: str, count: int? }\nfn twice(f: fn(int) -> int, x: int) -> int { f(f(x)) }\nfn inc(x: int) -> int { x + 1 }\nstruct Button { label: str, on_click: fn() -> str }", "test").unwrap();
        assert_eq!(result(&image, "(next(none), next(4), find([5, 6, 7], 6), find([5], 9))"), "(0, 5, 1, none)");
        assert_eq!(result(&image, "(Item(\"a\").count, Item(\"b\", 3).count, [1, none, 3])"), "(none, 3, [1, none, 3])");
        assert_eq!(result(&image, "let y: float? = 2\ny"), "2.0");
        assert_eq!(result(&image, "(twice(inc, 1), twice(fn(x) { x * 3 }, 1), Button(\"ok\", fn() { \"clicked\" }).on_click())"), "(3, 9, \"clicked\")");
        assert_eq!(result(&image, "signature(twice)"), "\"fn twice(f: fn(int) -> int, x: int) -> int\"");
        assert_eq!(result(&image, "next(\"a\")"), "error: argument 1 of `next` must be an int or none, but this is a str");
        assert_eq!(result(&image, "fn f() {\n    var x: int? = none\n    x = 2.5\n}"), "error: `x` must be an int or none, but this is a float");
        assert_eq!(result(&image, "Item(\"c\", \"many\")"), "error: field `count` of `Item` must be an int or none, but this is a str");
        assert_eq!(result(&image, "twice(3, 1)"), "error: argument 1 of `twice` must be a function, but this is an int");
        assert_eq!(result(&image, "twice(fn(x) { \"s\" }, 1)"), "error: the result of a `fn(int) -> int` must be an int, but this is a str");
        assert_eq!(result(&image, "fn g(f: fn(int) -> int) { f(1, 2) }"), "error: this is fn(int) -> int, which takes 1 argument, but it is given 2");
        assert_eq!(result(&image, "fn h(x: int??) { x }"), "error: `int??` says twice that it may be none");
    }

    #[test]
    fn tuple_parts() {
        let (_turn, image) = image();
        assert_eq!(result(&image, "let t = (1, (2.5, \"x\"))\n(t.0, t.1.0, t.1.1, 1.5 + 0.5)"), "(1, 2.5, \"x\", 2.0)");
        assert_eq!(result(&image, "var u = (1, 2)\nu.1 = 7\nu"), "(1, 7)");
        assert_eq!(result(&image, "fn swap(p) { (p.1, p.0) }\nswap((1, \"a\"))"), "(\"a\", 1)");
        assert_eq!(result(&image, "(1, 2).2"), "error: this tuple has 2 parts, so it has no part 2");
        assert_eq!(result(&image, "(1, 2).first"), "error: a tuple has no field `first`");
    }

    #[test]
    fn typed_globals_and_the_last_value() {
        let (_turn, image) = image();
        image.eval("var n: int = 1\nvar c: int? = none\nvar f: float = 1\nvar free = 1\nfn set_c(v) { c = v }", "test").unwrap();
        assert_eq!(result(&image, "n = 3\nf = 2\nfree = \"a str\"\nset_c(5)\n(n, f, free, c)"), "(3, 2.0, \"a str\", 5)");
        assert_eq!(result(&image, "n = 2.5"), "error: `n` must be an int, but this is a float");
        assert_eq!(result(&image, "set_c(\"x\")"), "error: `c` must be an int or none, but this is a str");
        assert_eq!(result(&image, "fn bad() { n = \"x\" }"), "error: `n` must be an int, but this is a str");
        // Declared again, its new type is what a function compiled before checks.
        assert_eq!(result(&image, "var c: str = \"\"\nset_c(\"text\")\nc"), "\"text\"");
        assert_eq!(result(&image, "set_c(4)"), "error: `c` must be a str, but this is an int");
        // Declared again without a type, it takes any value.
        assert_eq!(result(&image, "var n = 1\nn = \"free\"\nn"), "\"free\"");
        // What the last form gives is printed, not what an earlier one printed.
        assert_eq!(result(&image, "struct Button { label: str }\nlet b = Button(\"ok\")"), "");
        assert_eq!(result(&image, "struct Button2 { label: str }\nButton2(\"ok\")"), "Button2(\"ok\")");
    }

    #[test]
    fn slices_and_characters() {
        let (_turn, image) = image();
        image.eval("let a = [10, 20, 30, 40, 50]\nlet s = \"héllo world\"\nfn count(s: str, of: char) -> int {\n    var k = 0\n    for c in s {\n        if c == of { k += 1 }\n    }\n    k\n}", "test").unwrap();
        assert_eq!(result(&image, "(a[1..3], a[..2], a[3..], a[1..=2], a[2..2], slice(a, 4, none))"), "([20, 30], [10, 20], [40, 50], [20, 30], [], [50])");
        assert_eq!(result(&image, "(s[0..6], s[7..], s[0], s[1], s.len, s.chars)"), "(\"héllo\", \"world\", 'h', 'é', 12, 11)");
        // Typed and untyped strs are gone through by character.
        assert_eq!(result(&image, "(count(s, 'l'), count(\"é\", 'é'))"), "(3, 1)");
        assert_eq!(result(&image, "let x: any = \"ab\"\nvar r = []\nfor c in x { push(r, c) }\nr"), "['a', 'b']");
        assert_eq!(result(&image, "(ord(\"a\"), ord('a'), chr(97), chr(ord('é')), lines(\"one\\r\\ntwo\\n\"))"), "(97, 97, 'a', 'é', [\"one\", \"two\"])");
        assert_eq!(result(&image, "s[2]"), "error: place 2 of this str is inside the character \"é\", which takes 2 bytes from place 1");
        assert_eq!(result(&image, "a[3..1]"), "error: the start of a slice, 3, is after its end, 1");
        assert_eq!(result(&image, "a[0..9]"), "error: the end of a slice, 9, is outside 0 to 5, the length");
        assert_eq!(result(&image, "ord(\"ab\")"), "error: `ord` needs one character, but \"ab\" has 2");
        assert_eq!(result(&image, "a[0..1] = [1]"), "error: a slice cannot be assigned to");
    }

    #[test]
    fn chars() {
        let (_turn, image) = image();
        image.eval("fn digit(c: char) -> int { c - '0' }\nfn next(c) { c + 1 }\nstruct Key { c: char }", "test").unwrap();
        assert_eq!(result(&image, "('a', '\\n', '\\'', ' ')"), "('a', '\\n', '\\'', ' ')");
        assert_eq!(result(&image, "(digit('7'), next('a'), 'c' - 2, 'd' - 'a', 1 + 'a')"), "(7, 'b', 'a', 3, 'b')");
        assert_eq!(result(&image, "('a' < 'b', 'a' == 'a', 'a' != 'a', 'b' >= 'c')"), "(true, true, false, false)");
        assert_eq!(result(&image, "('a' ++ \"bc\", \"ab\" ++ 'c', 'a' ++ 'b', str('a'), \"{'x'}!\")"), "(\"abc\", \"abc\", \"ab\", \"a\", \"x!\")");
        assert_eq!(result(&image, "let cs: [char] = ['c', 'a', 'b']\n(sort(cs), [char](2, '-'), Key('k'), ['a': 1]['a'])"), "(['a', 'b', 'c'], ['-', '-'], Key('k'), 1)");
        assert_eq!(result(&image, "(upper('a'), lower('Q'), contains(\"abc\", 'b'), split(\"a b\", ' '), join(['a', 'b'], \"-\"))"), "('A', 'q', true, [\"a\", \"b\"], \"a-b\")");
        assert_eq!(result(&image, "match 'b' {\n    'a' => 1\n    'b' => 2\n    _ => 3\n}"), "2");
        assert_eq!(result(&image, "'a' == \"a\""), "error: `==` is not defined for a char and a str");
        assert_eq!(result(&image, "'a' + 'b'"), "error: `+` is not defined for two chars");
        assert_eq!(result(&image, "int('7')"), "error: `int` of the char '7' could mean two things");
        assert_eq!(result(&image, "digit(\"7\")"), "error: argument 1 of `digit` must be a char, but this is a str");
        assert!(image.eval("'ab'", "test").is_err() && image.eval("''", "test").is_err() && image.eval("'a", "test").is_err());
    }

    #[test]
    fn files() {
        let (_turn, image) = image();
        let dir = std::env::temp_dir().join(format!("rhom-test-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("out.txt").display().to_string();
        let code = format!("write_file(\"{path}\", \"one\\n\")\nappend_file(\"{path}\", \"two\\n\")\nlines(read_file(\"{path}\"))");
        assert_eq!(result(&image, &code), "[\"one\", \"two\"]");
        let missing = dir.join("missing.txt").display().to_string();
        assert_eq!(result(&image, &format!("read_file(\"{missing}\")")), format!("error: there is no file \"{missing}\""));
        assert_eq!(result(&image, "(env(\"RHOM_NO_SUCH_VARIABLE\"), args())"), "(none, [])");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn int_overflow() {
        let (_turn, image) = image();
        image.eval("fn times(a: int, b: int) -> int { a * b }\nfn total(n: int) -> int {\n    var t = 1\n    for i in 0..n { t = t * 10 }\n    t\n}", "test").unwrap();
        assert_eq!(result(&image, "(total(18), 9223372036854775806 + 1)"), "(1000000000000000000, 9223372036854775807)");
        assert_eq!(result(&image, "total(19)"), "error: 1000000000000000000 * 10 does not fit in an int");
        assert_eq!(result(&image, "times(4611686018427387904, 2)"), "error: 4611686018427387904 * 2 does not fit in an int");
        assert_eq!(result(&image, "let big: any = 9223372036854775807\nbig + 1"), "error: 9223372036854775807 + 1 does not fit in an int");
        assert_eq!(result(&image, "let small = -9223372036854775807 - 1\n(small, (try small - 1).message)"), "(-9223372036854775808, \"-9223372036854775808 - 1 does not fit in an int\")");
    }

    #[test]
    fn doc_signature_and_apropos() {
        let (_turn, image) = image();
        image.eval("/// The area of a circle.\nfn area(r: float) -> float { 3.0 * r * r }\nfn area(s: str) -> float { 0.0 }\n/// A point on the plane.\nstruct Point { x: float, y: float }\nfn plain() { 1 }", "test").unwrap();
        assert_eq!(result(&image, "(doc(area), doc(Point), doc(\"area\"), doc(plain), doc(print))"), "(\"The area of a circle.\", \"A point on the plane.\", \"The area of a circle.\", \"\", \"Print the values on one line, separated by spaces.\")");
        assert_eq!(result(&image, "(signature(area), signature(Point), signature(sqrt))"), "(\"fn area(r: float) -> float\\nfn area(s: str) -> float\", \"struct Point { x: float, y: float }\", \"fn sqrt(x)\")");
        assert_eq!(result(&image, "apropos(\"AREA\")"), "[\"area\"]");
        assert_eq!(result(&image, "doc(fn(x) { x })"), "error: this function has no name, so `doc` knows nothing about it");
        assert_eq!(result(&image, "signature(3)"), "error: `signature` needs a function or a struct, or its name as a str, but it was given an int");
        assert_eq!(result(&image, "doc(\"nothing\")"), "error: `nothing` is not defined");
        // A function of another module, by its value or by its name.
        let files = Files::new("apropos", &[("geo.rhom", "/// How far apart.\npub fn gap(a: float, b: float) -> float { b - a }\nfn hidden_gap() { 0 }\n"), ("app.rhom", "import geo\n")]);
        image.load_program(&files.0.join("app.rhom")).unwrap();
        assert_eq!(result_in(&image, "(apropos(\"gap\"), doc(geo.gap), signature(\"geo.gap\"))", "app"), "([\"geo.gap\"], \"How far apart.\", \"fn gap(a: float, b: float) -> float\")");
    }

    #[test]
    fn maps() {
        let src = "var m = [\"a\": 1, \"b\": 2]\nm[\"c\"] = 3\nm[\"a\"] += 10\nremove(m, \"b\")\n(m, m.len, m[\"b\"], m.has(\"c\"), m.get(\"z\", 0), m.keys, m.values)";
        assert_eq!(run(src), "([\"a\": 11, \"c\": 3], 2, none, true, 0, [\"a\", \"c\"], [11, 3])");
        // Counting words, and going through a map in the order its keys went in.
        let src = "var counts: [str: int] = [:]\nfor w in split(\"b a b c b\", \" \") { counts[w] = counts.get(w, 0) + 1 }\nvar out = \"\"\nfor (w, n) in counts { out = out ++ w ++ str(n) }\nout";
        assert_eq!(run(src), "\"b3a1c1\"");
        // Keys by content: tuples, and an int and a float that are equal.
        assert_eq!(run("let m = [(1, 2): \"p\", 3: \"q\"]\n(m[(1, 2)], m[3.0], [1: 1] == [1: 1], [int: str]())"), "(\"p\", \"q\", true, [:])");
        // A typed map in a typed function, and an empty one as a default.
        assert_eq!(run("struct Bag { items: [str: int] = [:] }\nfn total(m: [str: int]) -> int {\n    var t = 0\n    for (k, n) in m { t += n }\n    t\n}\nlet b = Bag()\nb.items[\"x\"] = 4\ntotal(b.items) + total([\"y\": 5])"), "9");
        assert!(report("var m: [str: int] = [:]\nm[\"x\"] = \"no\"").contains("error: a value of a [str: int] map must be an int, but this is a str"));
        assert!(report("var m = [:]\nm[[1]] = 2").contains("error: an [int] array cannot be the key of a map\n"));
        assert!(report("let m = [\"a\": 1]\nm.size").contains("hint: a map has `.len`, `.keys` and `.values`"));
        assert!(report("fn f(m: [str: int]) { m }\nf([1: 2])").contains("must be a [str: int] map, but this is a [int: int] map"));
    }

    #[test]
    fn pictures_read_back() {
        let file = std::env::temp_dir().join(format!("rhom-picture-{}.png", std::process::id()));
        let path = file.display().to_string();
        let src = format!("let img = image(3, 2)\nimg[2, 1] = vec4(1, 0.5, 0, 1)\nimg.save(\"{path}\")\nlet back = load_image(\"{path}\")\n(back.width, back.height, back[2, 1].x, back[0, 0].x)");
        assert_eq!(run(&src), "(3, 2, 1.0, 0.0)");
        let _ = std::fs::remove_file(&file);
        assert!(report("load_image(\"tests/nothere.hdr\")").contains("error: there is no file tests/nothere.hdr"));
        assert!(report("load_image(\"Cargo.toml\")").contains("hint: it reads .png, .jpg and .hdr files"));
    }

    #[test]
    fn hints_for_mistakes_students_make() {
        for (src, hint) in [
            ("x++", "Rhom has no `++` that adds one: write `x += 1`"),
            ("let x = 1\nx--", "Rhom has no `--` that takes one away: write `x -= 1`"),
            ("let = 3", "after `let` comes the new name"),
            ("fn f(x) -> { x }", "after `->` comes the type of the result"),
            ("if true { 1 } else 2", "`else` is followed by a block"),
            ("let x = 1\nx ? 1 : 2", "Rhom has no `? :`"),
            ("1 === 1", "compare with `==`; Rhom has no `===`"),
            ("print \"hi\"", "to call `print`, put the values in brackets"),
            ("print(\"a\" \"b\")", "the values between brackets are separated by commas"),
            ("let a = [1 2]", "the elements of an array are separated by commas"),
            ("match 1 { 1 -> 2 }", "each case of a `match` is written `pattern => value`"),
            ("fn f(x, x) { x }", "give each parameter its own name"),
            ("import", "the module's name goes after `import`"),
            ("let x: = 1", "a type goes after the colon"),
            ("1 +", "the line ends after `+`, which needs a value on its right"),
            ("let f = (x) => x * 2", "a function without a name is written `fn(x) { x * 2 }`"),
            ("let f = |x| x * 2", "a function without a name is written `fn(x) { x * 2 }`"),
            ("let x = 1 let y = 2", "each statement goes on a line of its own"),
            ("fn g() {\n var x = 1\n x++\n x\n}\ng()", "to add one to a number write `x += 1`"),
        ] {
            let r = report(src);
            assert!(r.lines().any(|l| l.starts_with("  hint: ") && l.contains(hint)), "{src}:\n{r}");
        }
    }

    #[test]
    fn else_on_the_next_line() {
        assert_eq!(run("fn f(x) {\n    if x < 0 {\n        \"neg\"\n    }\n    else if x == 0 {\n        \"zero\"\n    }\n    // a comment between\n    else {\n        \"pos\"\n    }\n}\n(f(-1), f(0), f(3))"), "(\"neg\", \"zero\", \"pos\")");
        assert!(report("else { 1 }").contains("hint: `else` follows the `}` of an `if`"));
    }

    #[test]
    fn length_as_a_function() {
        assert_eq!(run("let a = [1, 2, 3]\nfn f(s: str) -> int { s.len() + len(s) }\n(a.len(), len(a), \"héllo\".len(), f(\"ab\"), [4] |> len)"), "(3, 3, 6, 4, 1)");
        assert!(report("\"abc\".chars()").contains("error: `chars` is a part of a str that is read, not a function\n  at test.rhom:1:6"));
        assert!(report("image(2, 3).width()").contains("hint: write `.width` without the brackets"));
        assert!(report("len(3)").contains("error: `len` is the length of an array, a map or a str, but this is an int"));
    }

    #[test]
    fn text_and_sorting() {
        // `{expr}` in a string, with a format after a colon; `\{` is a brace itself.
        assert_eq!(run("let n = 3\nlet ms = 2.34567\n(\"frame {n}: {ms:.2} ms\", \"{\"a\" ++ \"!\"} {[1, 2][1]}\", \"a \\{b\\}\", \"{n * 2}{n}\", str(1.0 / 3, \".3\"))"), "(\"frame 3: 2.35 ms\", \"a! 2\", \"a {b}\", \"63\", \"0.333\")");
        assert_eq!(
            run("(split(\"a,b,,c\", \",\"), join([\"x\", \"y\"], \", \"), trim(\" hi \\n\"), upper(\"ab\"), lower(\"AB\"), starts_with(\"rhom\", \"rh\"), ends_with(\"rhom\", \"x\"), contains(\"rhom\", \"ho\"), find(\"rhom\", \"o\"), find(\"rhom\", \"z\"), replace(\"a-b\", \"-\", \"+\"), parse_int(\" 42 \"), parse_int(\"x\"), parse_float(\"2.5\"), \"héllo\".len, \"héllo\".chars)"),
            "([\"a\", \"b\", \"\", \"c\"], \"x, y\", \"hi\", \"AB\", \"ab\", true, false, true, 2, -1, \"a+b\", 42, none, 2.5, 6, 5)"
        );
        // Typed code knows what they give.
        assert_eq!(run("fn f(s: str) -> int { s.len + s.chars }\nfn g(s: str) -> [str] { split(s, \" \") }\n(f(\"ab\"), g(\"x y\"))"), "(4, [\"x\", \"y\"])");
        // `sort` gives a new array; with a function, equal ones keep their order.
        assert_eq!(
            run("struct P { name: str, age: int }\nlet people = [P(\"a\", 30), P(\"b\", 20), P(\"c\", 30), P(\"d\", 10)]\nlet a = [3, 1, 2]\n(sort(a), a, sort([2.5, 1, 3]), sort([\"pear\", \"apple\"]), map(sort(people, fn(x, y) { x.age < y.age }), fn(p) { p.name }))"),
            "([1, 2, 3], [3, 1, 2], [1.0, 2.5, 3.0], [\"apple\", \"pear\"], [\"d\", \"b\", \"a\", \"c\"])"
        );
        // Mistakes.
        assert!(report("\"a {} b\"").contains("error: there is nothing between `{` and `}`"));
        assert!(report("\"a {n b\"").contains("error: this `{` in a string has no `}`"));
        assert!(report("let n = 1\n\"x {n +} y\"").contains("error: expected an expression, found `}`\n  at test.rhom:2:8"));
        assert!(report("str(1.5, \"x\")").contains("error: `x` is not a format that `str` knows"));
        assert!(report("join([1, 2], \",\")").contains("hint: make text of each first"));
        assert!(report("sort([vec3(1), vec3(2)])").contains("hint: give `sort` a function that says which of two comes first"));
        assert!(report("\"abc\".size").contains("hint: a str has `.len`, its length in bytes, and `.chars`"));
    }

    #[test]
    fn bits_and_random_numbers() {
        // `&`, `|`, `^` and shifts on ints, typed and not; tighter than comparisons, looser than `+`.
        assert_eq!(run("(6 & 3, 6 | 3, 6 ^ 3, 1 << 10, -16 >> 2, -16 >>> 60, 1 + 2 << 3, 5 & 3 == 1, 2 | 4 ^ 6 & 3)"), "(2, 7, 5, 1024, -4, 15, 24, true, 6)");
        assert_eq!(run("fn g(x, y) { (x & y, x | y, x ^ y, x << y, x >> y, x >>> y) }\nfn t(x: int, y: int) -> int { x ^ (x >>> y) }\n(g(-8, 1), t(-1, 60))"), "((0, -7, -7, -16, -4, 9223372036854775804), -16)");
        // `>>` is two `>` together, so a type can still close two others at once.
        assert_eq!(run("fn f(a: [[int]]) -> int { a[0][0] >> 1 }\nf([[8]])"), "4");
        assert!(report("fn f(a: int, b: int) -> int { a << b }\nf(1, 64)").contains("error: an int has 64 bits, so it can be shifted by 0 to 63 places, but this is 64"));
        assert!(report("1.5 & 2").contains("hint: bit operators work on ints"));
        assert!(report("true | false").contains("hint: for bools use `&&` and `||`"));
        // The same seed gives the same numbers; they stay in their range.
        assert_eq!(run("seed(7)\nlet a = (random(), random(1, 6), random(0.5, 1.5))\nseed(7)\na == (random(), random(1, 6), random(0.5, 1.5))"), "true");
        assert_eq!(run("fn ok(n: int) -> bool {\n for i in 0..n {\n  let d = random(1, 6)\n  let x = random()\n  if d < 1 || d > 6 || x < 0 || x >= 1 { return false }\n }\n true\n}\nok(10000)"), "true");
        assert!(report("random(6, 1)").contains("hint: write the smaller one first: `random(1, 6)`"));
        assert!(report("random(3)").contains("error: `random` takes no values or two, but it was given 1"));
    }

    #[test]
    fn structs_of_their_own_type() {
        // A field may be of the struct's own type; `Node?` may also be none.
        let tree = "struct Node { value: int, left: Node? = none, right: Node? = none }\n\
                    fn total(n: Node?) -> int {\n if n == none { return 0 }\n n.value + total(n.left) + total(n.right)\n}\n\
                    let t = Node(1, left: Node(2), right: Node(3, right: Node(4)))\n";
        assert_eq!(run(&format!("{tree}(total(t), t.right.right.value, t.left.left, t.left != none, none == t.left.right)")), "(10, 4, none, true, true)");
        // A `var` of type `Node?` walks a list; an array of `Node?` starts with nones.
        assert_eq!(run("struct Link { value: int, next: Link? = none }\nfn sum(l: Link) -> int {\n var n = 0\n var at: Link? = l\n while at != none {\n  n = n + at.value\n  at = at.next\n }\n n\n}\nsum(Link(1, next: Link(2, next: Link(3))))"), "6");
        assert_eq!(run(&format!("{tree}var a = [Node?](2)\na[1] = t.left\n(a, a[1].value)")), "([none, Node(2, none, none)], 2)");
        // The same definition again keeps the values made before it.
        assert_eq!(run(&format!("{tree}struct Node {{ value: int, left: Node? = none, right: Node? = none }}\nfn first(n: Node) -> int {{ n.value }}\nfirst(t)")), "1");
        // Mistakes: a field of none, none where a Node is wanted, a wrong value, a type that cannot be none.
        let none_field = report("struct Node { value: int, left: Node? = none }\nfn f(n: Node) -> int { n.left.value }\nf(Node(1))");
        assert!(none_field.contains("error: this is none, not a Node, so it has no field `value`") && none_field.contains("hint: it is a `Node?`, which may be none; check it first"), "{none_field}");
        let wanted = report("struct Node { value: int, left: Node? = none }\nfn g(n: Node) -> int { n.value }\nfn f(n: Node) -> int { g(n.left) }\nf(Node(1))");
        assert!(wanted.contains("error: argument 1 of `g` must be a Node, but this is none") && wanted.contains("hint: a `Node?` may be none; check it first"), "{wanted}");
        assert!(report("struct Node { value: int, left: Node? = none }\nNode(1, left: 5)").contains("error: field `left` of `Node` must be a Node or none, but this is an int"));
        assert!(report("fn f(x: any?) { x }").starts_with("error: `any?` says that an `any` may be none, which it always may"));
        assert!(report("struct Node { value: int }\nlet a = [Node?]").contains("error: `[Node?]` is a type, not a value"));
    }

    #[test]
    fn structs() {
        let (_turn, image) = image();
        let ok = |src: &str| result(&image, src);
        assert_eq!(ok("struct Point { x: float, y: float }"), "Point");
        assert_eq!(ok("let p = Point(1, 2)\np"), "Point(1.0, 2.0)");
        assert_eq!(ok("(p.x + p.y, p == Point(1, 2), p != Point(1, 2), p == 3)"), "(3.0, true, false, false)");
        // Typed code reads a field straight from the struct; untyped code finds it by name.
        assert_eq!(ok("fn len2(p: Point) -> float { p.x * p.x + p.y * p.y }\nfn first(p) { p.x }\n(len2(Point(3, 4)), p.len2(), first(p))"), "(25.0, 5.0, 1.0)");
        // A struct is a value: assigning to a field changes the variable, not other copies.
        assert_eq!(ok("fn moved(p: Point) -> Point {\n var q = p\n q.x = 10\n q\n}\n(moved(p), p)"), "(Point(10.0, 2.0), Point(1.0, 2.0))");
        assert_eq!(ok("fn loose(p) {\n var q = p\n q.y = 7\n q\n}\n(loose(p), p)"), "(Point(1.0, 7.0), Point(1.0, 2.0))");
        assert_eq!(ok("var g = Point(0, 0)\ng.x = 4\ng"), "Point(4.0, 0.0)");
        // Structs in structs, fields without types, fields on separate lines.
        assert_eq!(ok("struct Line {\n a: Point\n b: Point\n}\nvar l = Line(p, p)\nl.b.x = 9\n(l, l.b.x)"), "(Line(Point(1.0, 2.0), Point(9.0, 2.0)), 9.0)");
        assert_eq!(ok("struct Pair { first, second }\nPair(1, \"two\").second"), "\"two\"");
        // A field that may be none is none unless it is given; any other must be given.
        assert_eq!(ok("struct Link { value: int, next: Link?, items: [int] = [] }\n(Link(1), Link(2, Link(3)).next, Link(4, items: [5]))"), "(Link(1, none, []), Link(3, none, []), Link(4, none, [5]))");
        assert_eq!(ok("Link()"), "error: `Link` needs a value for `value`");
        assert_eq!(ok("fn make(f, a, b) { f(a, b) }\nmake(Point, 1, 2)"), "Point(1.0, 2.0)");
        // The same fields again change nothing; other fields make a new type.
        assert_eq!(ok("struct Point { x: float, y: float }\nlen2(p)"), "5.0");
        // `len2` is compiled again for the new `Point`; `p` cannot be brought over to it, since `z` has no default.
        assert_eq!(ok("struct Point { x: float, y: float, z: float }\nlen2(p)"), "error: argument 1 of `len2` must be a Point, but this is a `Point` made before `Point` was defined again, and it cannot be brought over: the field `z` is new and has no default");
        assert_eq!(ok("len2(Point(1, 2, 3))"), "5.0");
        assert_eq!(ok("fn len2(p: Point) -> float { p.x + p.y + p.z }\n(len2(Point(1, 2, 3)), p.x)"), "(6.0, 1.0)");
    }

    #[test]
    fn operators_are_functions() {
        let (_turn, image) = image();
        let ok = |src: &str| result(&image, src);
        image.eval("struct V { x: float, y: float }\nfn +(a: V, b: V) -> V { V(a.x + b.x, a.y + b.y) }\nfn *(a: V, k: float) -> V { V(a.x * k, a.y * k) }\nfn -(a: V) -> V { V(-a.x, -a.y) }", "t").unwrap();
        // Where the types are known the definition is chosen when the code is compiled; otherwise when it runs.
        assert_eq!(ok("fn typed(a: V, b: V) -> V { a + b * 2 }\nfn loose(a, b) { a + b * 2 }\n(typed(V(1, 2), V(3, 4)), loose(V(1, 2), V(3, 4)), -V(1, 2))"), "(V(7.0, 10.0), V(7.0, 10.0), V(-1.0, -2.0))");
        // An operator defined after its user was compiled is found all the same.
        assert_eq!(ok("fn diff(a, b) { a - b }\nfn -(a: V, b: V) -> V { V(a.x - b.x, a.y - b.y) }\ndiff(V(5, 5), V(1, 2))"), "V(4.0, 3.0)");
        // Indexing is the function `[]`, with as many definitions as there are ways to index.
        assert_eq!(ok("fn [](v: V, i: int) -> float { if i == 0 { v.x } else { v.y } }\nfn [](v: V, name: str) { if name == \"x\" { v.x } else { v.y } }\nlet v = V(8, 9)\n(v[0], v[1], v[\"x\"])"), "(8.0, 9.0, 8.0)");
        // `==` defined by the program also decides `!=`.
        assert_eq!(ok("fn ==(a: V, b: V) -> bool { a.x == b.x }\n(V(1, 2) == V(1, 3), V(1, 2) != V(1, 3))"), "(true, false)");
        // A built-in function can be given a definition for a struct.
        assert_eq!(ok("fn abs(v: V) -> V { V(abs(v.x), abs(v.y)) }\n(abs(V(-1, 2)), abs(-3))"), "(V(1.0, 2.0), 3)");
    }

    #[test]
    fn functions_with_several_definitions() {
        let (_turn, image) = image();
        let ok = |src: &str| result(&image, src);
        image.eval("fn show(x: int) -> str { \"int\" }\nfn describe(v) { show(v) }\nfn describe_int(n: int) -> str { show(n) }", "t").unwrap();
        // Code compiled when `show` had one definition sees the ones added later.
        image.eval("fn show(x: str) -> str { \"str\" }\nfn show(x) { \"other\" }\nfn show(a, b) { \"two\" }", "t").unwrap();
        assert_eq!(ok("(show(1), show(\"a\"), show(2.5), show(1, 2), describe(1), describe(\"s\"), describe(none), describe_int(4))"), "(\"int\", \"str\", \"other\", \"two\", \"int\", \"str\", \"other\", \"int\")");
        // The same parameter types replace a definition; the others stay.
        image.eval("fn show(x: str) -> str { \"text\" }", "t").unwrap();
        assert_eq!(ok("(show(\"a\"), describe(\"a\"), show(1))"), "(\"text\", \"text\", \"int\")");
        // The most specific definition wins: an exact type before a converted int, before `any`.
        assert_eq!(ok("fn pick(x: float) { \"float\" }\nfn pick(x: int) { \"int\" }\nfn pick(x) { \"any\" }\n(pick(1), pick(1.5), pick(\"s\"))"), "(\"int\", \"float\", \"any\")");
        assert_eq!(ok("fn fact(n: int) -> int { if n < 2 { 1 } else { n * fact(n - 1) } }\nfn fact(x: float) -> float { -1.0 }\n(fact(5), fact(5.0))"), "(120, -1.0)");
        let d = image.describe("main", "show").unwrap();
        assert_eq!(d.signature.as_deref(), Some("fn show(x: int) -> str\nfn show(x: str) -> str\nfn show(x)\nfn show(a, b)"));
    }

    #[test]
    fn reports_for_structs_and_definitions() {
        let mut wrong = Vec::new();
        let point = "struct Point { x: float, y: float }\n";
        for (src, expected) in [
            ("let p = Point(1, 2)\np.z", "error: `Point` has no field `z`\n  at test.rhom:3:2\n  3 | p.z\n    |  ^\n  hint: the fields of `Point` are: x, y"),
            ("fn f(p: Point) -> float { p.xx }", "error: `Point` has no field `xx`\n  at test.rhom:2:28\n  2 | fn f(p: Point) -> float { p.xx }\n    |                            ^\n  hint: the fields of `Point` are: x, y"),
            ("fn f(p) { p.z }\nf(Point(1, 2))", "error: `Point` has no field `z`\n  at test.rhom:2:12\n  2 | fn f(p) { p.z }\n    |            ^\n  hint: the fields of `Point` are: x, y\n  backtrace:\n    [0] f          at test.rhom:2:12\n    [1] top level  at test.rhom:3:1"),
            ("Point(1)", "error: `Point` needs a value for `y`\n  at test.rhom:2:1\n  2 | Point(1)\n    | ^\n  note: `Point` is defined as `struct Point { x: float, y: float }`\n  hint: give it by name, as in `Point(y: ...)`, or give the field a default where the struct is defined: `y = ...`"),
            ("let make = Point\nmake(1, 2, 3)", "error: `Point` has 2 fields (x, y), but this gives it 3 values\n  at test.rhom:3:1\n  3 | make(1, 2, 3)\n    | ^\n  note: `Point` is defined as `struct Point { x: float, y: float }`"),
            ("Point(1, \"two\")", "error: field `y` of `Point` must be a float, but this is a str\n  at test.rhom:2:10\n  2 | Point(1, \"two\")\n    |          ^\n  hint: to read a number from text use `int(...)` or `float(...)`"),
            ("fn f(p: Point) { p }\nf(3)", "error: argument 1 of `f` must be a Point, but this is an int\n  at test.rhom:3:3\n  3 | f(3)\n    |   ^\n  hint: make one with `Point(...)`"),
            ("Point(1, 2) + Point(3, 4)", "error: `+` is not defined for two Points\n  at test.rhom:2:13\n  2 | Point(1, 2) + Point(3, 4)\n    |             ^\n  hint: an operator is a function, so you can define it for your type: `fn +(a: Point, b: Point) { ... }`"),
            ("fn f(a, b) { a * b }\nf(Point(1, 2), 2)", "error: `*` is not defined for a Point and an int\n  at test.rhom:2:16\n  2 | fn f(a, b) { a * b }\n    |                ^\n  hint: an operator is a function, so you can define it for your type: `fn *(a: Point, b: int) { ... }`\n  backtrace:\n    [0] f          at test.rhom:2:16\n    [1] top level  at test.rhom:3:1"),
            ("let n = 5\nn.x", "error: this is an int, which has no fields\n  at test.rhom:3:2\n  3 | n.x\n    |  ^\n  hint: only a struct has fields; to call a function `x` on the value, add the brackets: `.x()`"),
            ("fn f(n: int) { n.x }", "error: this is an int, which has no fields\n  at test.rhom:2:17\n  2 | fn f(n: int) { n.x }\n    |                 ^\n  hint: only a struct has fields; to call a function `x` on the value, add the brackets: `.x()`"),
            ("let p = Point(1, 2)\np.x = 3", "error: `p` was declared with `let`, so its value cannot be changed\n  at test.rhom:3:1\n  3 | p.x = 3\n    | ^\n  hint: declare it with `var p = ...` if it needs to change"),
            ("var p = Point(1, 2)\np.x = \"left\"", "error: field `x` of `Point` must be a float, but this is a str\n  at test.rhom:3:2\n  3 | p.x = \"left\"\n    |  ^\n  note: `Point` is defined as `struct Point { x: float, y: float }`\n  hint: to read a number from text use `int(...)` or `float(...)`"),
            ("fn area(r: float) -> float { r * r }\nfn area(w: float, h: float) -> float { w * h }\narea(\"big\")", "error: argument 1 of `area` must be a float, but this is a str\n  at test.rhom:4:6\n  4 | area(\"big\")\n    |      ^\n  hint: to read a number from text use `int(...)` or `float(...)`"),
            ("fn area(r: float) -> float { r * r }\nfn area(w: float, h: float) -> float { w * h }\narea(1, 2, 3)", "error: no definition of `area` takes 3 arguments\n  at test.rhom:4:1\n  4 | area(1, 2, 3)\n    | ^\n  note: `area` has these definitions: `fn area(r: float) -> float`, `fn area(w: float, h: float) -> float`"),
            ("fn f(a: int, b) { 1 }\nfn f(a, b: int) { 2 }\nf(1, 2)", "error: two definitions of `f` fit (an int, an int) equally well: `fn f(a: int, b)` and `fn f(a, b: int)`\n  at test.rhom:4:1\n  4 | f(1, 2)\n    | ^\n  hint: add a definition whose parameters have exactly these types"),
            ("fn +(a: int, b: int) -> int { a - b }", "error: a definition of `+` needs a parameter whose type is a struct\n  at test.rhom:2:1\n  2 | fn +(a: int, b: int) -> int { a - b }\n    | ^\n  hint: what `+` does for the built-in types cannot be changed; define it for a type of your own, as in `fn +(a: Color, b: Color)`"),
            ("fn +(a: Point) -> Point { a }", "error: a definition of `+` takes two parameters, the left side and the right side\n  at test.rhom:2:1\n  2 | fn +(a: Point) -> Point { a }\n    | ^"),
            ("fn length(p: Point) -> float { p.x }\nlength(\"abc\")", "error: `length` needs a vector, but it was given a str\n  at test.rhom:3:1\n  3 | length(\"abc\")\n    | ^"),
            ("fn Point(x) { x }", "error: `Point` is a struct, so a function cannot have its name\n  at test.rhom:2:1\n  2 | fn Point(x) { x }\n    | ^\n  hint: give the function another name"),
            ("fn outer() {\n    fn inner() { 1 }\n    inner()\n}", "error: a function with a name can only be at the top level of a file, not inside a function or a block\n  at test.rhom:3:5\n  3 |     fn inner() { 1 }\n    |     ^\n  hint: for a function inside a function, write `let inner = fn(...) { ... }`"),
            ("fn f(c: Colour) { c }", "error: `Colour` is not a type that Rhom has\n  at test.rhom:2:6\n  2 | fn f(c: Colour) { c }\n    |      ^\n  hint: the types are int, float, bool, str, any, vec2, vec3, vec4, mat2, mat3, mat4, quat, image, arrays such as [float], maps such as [str: int], and the structs you define; a struct must be defined before it is used as a type"),
            ("struct Line { a: Point, a: Point }", "error: the field `a` is declared twice\n  at test.rhom:2:25\n  2 | struct Line { a: Point, a: Point }\n    |                         ^\n  hint: give each field its own name"),
            ("struct Size(w, h)", "error: expected `{`, found `(`\n  at test.rhom:2:12\n  2 | struct Size(w, h)\n    |            ^\n  hint: the fields of a struct go between braces: `struct Size { x: float, y: float }`"),
            ("let t = (1, 2)\nt[0]", "error: this is a tuple, which cannot be indexed\n  at test.rhom:3:1\n  3 | t[0]\n    | ^\n  hint: a tuple's parts are read with `t.0`, `t.1`, ..."),
            ("let p = Point(1, 2)\n-p", "error: `-` is not defined for a Point\n  at test.rhom:3:1\n  3 | -p\n    | ^\n  hint: an operator is a function, so you can define it for your type: `fn -(a: Point) { ... }`"),
        ] {
            reports(&mut wrong, &format!("{point}{src}"), expected);
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    }

    #[test]
    fn declarations_wait_until_code_mentions_them() {
        let (_turn, image) = image();
        let binds = "pub let A = 1\npub let B = 2\npub extern fn labs(x: i64) -> i64\npub fn twice() { B2 * 2 }\npub let B2 = 21\npub let late = 7\n";
        let files = Files::new("waiting", &[("binds.rhom", binds), ("app.rhom", "import binds\n")]);
        image.load_program(&files.0.join("app.rhom")).unwrap();
        let ok = |src: &str, module: &str| match image.eval_in(src, "t", module) {
            Ok(text) => text.unwrap_or_default(),
            Err(d) => format!("error: {}", d.msg),
        };
        // `B2` is mentioned by another line of its file, so it did not wait.
        assert_eq!(image.waiting(), ["A", "B", "labs", "late"]);
        assert_eq!(ok("binds.A + binds.labs(-4)", "app"), "5");
        assert_eq!(image.waiting(), ["B", "late"]);
        assert_eq!(ok("binds.twice()", "app"), "42");
        // A waiting name is listed, described and imported like any other.
        assert_eq!(image.names("binds", "la"), ["labs", "late"]);
        assert_eq!(image.describe("binds", "B").map(|d| d.value), Some("2".to_string()));
        assert_eq!(image.waiting(), ["late"]);
        assert_eq!(ok("import binds { late }\nlate", "main"), "7");
        assert!(image.waiting().is_empty());
        // The file changes: a name that is defined is defined again at once.
        files.write("binds.rhom", &binds.replace("B = 2", "B = 3").replace("late = 7", "later = 8"));
        assert_eq!(ok("reload binds\n(binds.B, binds.later)", "app"), "(3, 8)");
        assert_eq!(ok("binds.late", "app"), "error: the module `binds` has no name `late`");
        // A C function that is not there is reported when the file loads, not when it is first called.
        files.write("wrong.rhom", "pub let fine = 1\npub extern fn no_such_function_xyz(x: i32) -> i32\n");
        assert_eq!(ok("import wrong", "app"), "error: there is no C function `no_such_function_xyz` in this program or the libraries it has opened");
    }

    #[test]
    fn a_name_mentioned_before_its_file_loads_does_not_wait() {
        let (_turn, image) = image();
        let files = Files::new("mentioned", &[("main.rhom", "let K = 5\nlet J = 6\n")]);
        image.eval("fn early() { K }", "t").unwrap();
        image.load_program(&files.0.join("main.rhom")).unwrap();
        assert_eq!(image.waiting(), ["J"]);
        assert_eq!(result(&image, "early() + J"), "11");
    }

    #[test]
    fn text_of_several_lines() {
        assert_eq!(run("let t = \"\"\"\n    one {x}\n      two \\n\n    \"\"\"\nt == \"one \\{x\\}\\n  two \\\\n\""), "true");
        assert_eq!(run("\"\"\"a\"b\"\"\" ++ \"\"\"\n  c\n d\"\"\""), "\"a\\\"b c\\nd\"");
        assert_eq!(report("let t = \"\"\"\n  never closed\n"), "error: this text has no closing `\"\"\"`\n  at test.rhom:1:9\n  1 | let t = \"\"\"\n    |         ^\n  hint: add `\"\"\"` on a line after the text");
        assert_eq!(run("let p = alloc(8)\nwrite_u8(p, 0, 104)\nwrite_u8(p, 1, 105)\nwrite_u8(p, 2, 33)\nlet t = read_text(p, 2)\nfree(p)\nt"), "\"hi\"");
        assert_eq!(report("read_text(alloc(8), -1)"), "error: `read_text` needs the number of bytes to read, but it was given a negative number\n  at test.rhom:1:1\n  1 | read_text(alloc(8), -1)\n    | ^\n  hint: C gives the length beside the ptr; for text that ends at a zero byte use `read_str(p)`");
    }

    #[test]
    fn named_fields_and_defaults() {
        let (_turn, image) = image();
        let is = |src: &str, expected: &str| assert_eq!(result(&image, src), expected, "for {src}");
        // A function compiled before the struct exists finds it when it runs.
        is("fn early() { Rect(w: 5, h: 6) }\nvar made = 0\nfn fresh() { made = made + 1\n [made] }", "fresh");
        is("struct Rect { x: i32 = 0, y: i32 = 0, w: i32, h: i32 }\nstruct Mesh { name = \"mesh\", points: [int] = fresh(), scale: float = 1, box = Rect(1, 2, w: 3, h: 4) }", "Mesh");
        is("(early(), Rect(1, 2, 3, 4), Rect(9, w: 1, h: 2), Rect(h: 2, w: 1, y: 7))", "(Rect(0, 0, 5, 6), Rect(1, 2, 3, 4), Rect(9, 0, 1, 2), Rect(0, 7, 1, 2))");
        // A default is worked out each time it is needed: every Mesh has its own array.
        is("(Mesh(), Mesh(name: \"b\", scale: 2), Mesh(\"c\"))", "(Mesh(\"mesh\", [1], 1.0, Rect(1, 2, 3, 4)), Mesh(\"b\", [2], 2.0, Rect(1, 2, 3, 4)), Mesh(\"c\", [3], 1.0, Rect(1, 2, 3, 4)))");
        // The struct's name as a value makes one the same way.
        is("let make = Rect\n(make(w: 1, h: 1), make(1, 2, 3, 4), map([1, 2], fn(n) { Rect(w: n, h: n) }))", "(Rect(0, 0, 1, 1), Rect(1, 2, 3, 4), [Rect(0, 0, 1, 1), Rect(0, 0, 2, 2)])");
        assert_eq!(image.describe("main", "Mesh").unwrap().value, "struct Mesh { name = \"mesh\", points: [int] = fresh(), scale: float = 1, box = Rect(1, 2, w: 3, h: 4) }");
        // New defaults for the same fields: values made before still belong to the struct.
        is("let old = Rect(w: 1, h: 1)\nstruct Rect { x: i32 = 5, y: i32 = 0, w: i32, h: i32 = 9 }\nfn wide(r: Rect) { r.w }\n(Rect(w: 2), wide(old))", "(Rect(5, 0, 2, 9), 1)");
    }

    #[test]
    fn reports_for_named_fields() {
        let rect = "struct Rect { x: i32 = 0, y: i32 = 0, w: i32, h: i32 }\n";
        let cases: &[(&str, &str)] = &[
            ("Rect(w: 1)", "error: `Rect` needs a value for `h`\n  at test.rhom:2:1\n  2 | Rect(w: 1)\n    | ^\n  note: `Rect` is defined as `struct Rect { x: i32 = 0, y: i32 = 0, w: i32, h: i32 }`\n  hint: give it by name, as in `Rect(h: ...)`, or give the field a default where the struct is defined: `h = ...`"),
            ("Rect(w: 1, h: 2, z: 3)", "error: `Rect` has no field `z`\n  at test.rhom:2:18\n  2 | Rect(w: 1, h: 2, z: 3)\n    |                  ^\n  hint: the fields of `Rect` are: x, y, w, h"),
            ("Rect(1, x: 2, w: 1, h: 1)", "error: the field `x` of `Rect` is given twice\n  at test.rhom:2:9\n  2 | Rect(1, x: 2, w: 1, h: 1)\n    |         ^\n  hint: give each field one value; a value without a name goes to the fields in order, from the first"),
            ("Rect(w: 1, 2)", "error: a value without a name comes after a named one\n  at test.rhom:2:12\n  2 | Rect(w: 1, 2)\n    |            ^\n  hint: write the values without names first, in order, then the named ones"),
            ("Rect(1, 2, 3, 4, 5)", "error: `Rect` has 4 fields (x, y, w, h), but this gives it 5 values\n  at test.rhom:2:1\n  2 | Rect(1, 2, 3, 4, 5)\n    | ^\n  note: `Rect` is defined as `struct Rect { x: i32 = 0, y: i32 = 0, w: i32, h: i32 }`"),
            ("let m = Rect\nm(w: 1)", "error: `Rect` needs a value for `h`\n  at test.rhom:3:1\n  3 | m(w: 1)\n    | ^\n  note: `Rect` is defined as `struct Rect { x: i32 = 0, y: i32 = 0, w: i32, h: i32 }`\n  hint: give it by name, as in `Rect(h: ...)`, or give the field a default where the struct is defined: `h = ...`"),
            ("let m = Rect\nm(1, w: 2, h: 3, x: 4)", "error: the field `x` of `Rect` is given twice\n  at test.rhom:3:1\n  3 | m(1, w: 2, h: 3, x: 4)\n    | ^\n  note: `Rect` is defined as `struct Rect { x: i32 = 0, y: i32 = 0, w: i32, h: i32 }`\n  hint: give each field one value; a value without a name goes to the fields in order, from the first"),
            ("print(w: 1)", "error: `print` does not take named values\n  at test.rhom:2:1\n  2 | print(w: 1)\n    | ^\n  hint: names are for a struct, and for a function that has one definition and a fixed number of parameters; give the values in order, without names"),
            ("Rect(w: \"wide\", h: 1)", "error: field `w` of `Rect` must be an int, but this is a str\n  at test.rhom:2:9\n  2 | Rect(w: \"wide\", h: 1)\n    |         ^\n  hint: to read a number from text use `int(...)` or `float(...)`"),
            ("struct P { a = 1 / 0, b }\nP(b: 2)", "error: an int cannot be divided by zero\n  at test.rhom:2:18\n  2 | struct P { a = 1 / 0, b }\n    |                  ^\n  hint: check that the number on the right is not 0 before dividing\n  backtrace:\n    [0] this function  at test.rhom:2:18\n    [1] top level      at test.rhom:3:1"),
            ("let q = (x: 1)", "error: expected `,` or `)`, found `:`\n  at test.rhom:2:11\n  2 | let q = (x: 1)\n    |           ^"),
            ("let f = fn(n) { n }\nf(n: 1)", "error: this function does not take named values\n  at test.rhom:3:1\n  3 | f(n: 1)\n    | ^\n  hint: names are for a struct, and for a function that has one definition and a fixed number of parameters; give the values in order, without names"),
        ];
        let mut wrong = Vec::new();
        for (src, expected) in cases {
            reports(&mut wrong, &format!("{rect}{src}"), expected);
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    }

    #[test]
    fn a_struct_waits_with_what_it_mentions() {
        let (_turn, image) = image();
        let shapes = "pub let BIG = 9\npub struct Dot { x: i32 = 0, y: i32 = 0 }\npub struct Line { from: Dot = Dot(), to: Dot = Dot(x: BIG) }\npub struct Unused { n: i32 }\npub extern fn labs(x: i64) -> i64\n";
        let files = Files::new("waiting-structs", &[("shapes.rhom", shapes), ("app.rhom", "import shapes\n")]);
        image.load_program(&files.0.join("app.rhom")).unwrap();
        assert_eq!(image.waiting(), ["BIG", "Dot", "Line", "Unused", "labs"]);
        assert_eq!(result_in(&image, "shapes.Line(from: shapes.Dot(1, 2))", "app"), "Line(Dot(1, 2), Dot(9, 0))");
        assert_eq!(image.waiting(), ["Unused", "labs"]);
        assert_eq!(result_in(&image, "size_of(shapes.Unused)", "app"), "4");
    }

    #[test]
    fn named_arguments_and_defaults() {
        let (_turn, image) = image();
        let is = |src: &str, expected: &str| assert_eq!(result(&image, src), expected, "for {src}");
        // A function compiled before the one it calls finds the defaults when it runs.
        is("fn early() { sphere(2.0, shiny: true) }\nvar count = 0\nfn next() { count = count + 1\n count }", "next");
        is("fn sphere(radius: float, colour = \"white\", shiny = false, id = next()) { (radius, colour, shiny, id) }", "sphere");
        is("(early(), sphere(1), sphere(1, \"red\"), sphere(colour: \"blue\", radius: 3), sphere(1, \"x\", true, 99))", "((2.0, \"white\", true, 1), (1.0, \"white\", false, 2), (1.0, \"red\", false, 3), (3.0, \"blue\", false, 4), (1.0, \"x\", true, 99))");
        // The function as a value is called the same way.
        is("let s = sphere\n(s(4), s(radius: 5, id: 0), map([1], fn(r) { sphere(r, shiny: true) }))", "((4.0, \"white\", false, 5), (5.0, \"white\", false, 0), [(1.0, \"white\", true, 6)])");
        // Names without defaults, and `x.f(...)`.
        is("fn area(w, h) { w * h }\nstruct P { x }\nfn grow(p: P, by = 1) { P(p.x + by) }\n(area(h: 2, w: 5), 3.area(h: 4), P(1).grow(), P(1).grow(by: 5), P(1).grow(2))", "(10, 12, P(2), P(6), P(3))");
        assert_eq!(image.describe("main", "sphere").unwrap().signature.unwrap(), "fn sphere(radius: float, colour = \"white\", shiny = false, id = next())");
        // A new definition is what a call compiled before it uses.
        is("fn sphere(radius: float, shiny = true, colour = \"red\") { (radius, colour, shiny) }\nearly()", "(2.0, \"red\", true)");
        // The same parameter types again replace the definition, defaults and all.
        is("fn area(w, h = 3) { w * h }\narea(2)", "6");
    }

    #[test]
    fn reports_for_named_arguments() {
        let start = "struct P { x }\nfn sphere(radius: float, colour = \"white\", shiny = false) { radius }\n";
        let cases: &[(&str, &str)] = &[
            ("sphere()", "error: `sphere` needs a value for `radius`\n  at test.rhom:3:1\n  3 | sphere()\n    | ^\n  note: `sphere` is defined as `fn sphere(radius: float, colour = \"white\", shiny = false)`\n  hint: give it, in its place or by name as in `sphere(radius: ...)`, or give the parameter a default where the function is defined: `radius = ...`"),
            ("sphere(1, size: 2)", "error: `sphere` has no parameter `size`\n  at test.rhom:3:1\n  3 | sphere(1, size: 2)\n    | ^\n  note: `sphere` is defined as `fn sphere(radius: float, colour = \"white\", shiny = false)`\n  hint: the parameters of `sphere` are: radius, colour, shiny"),
            ("sphere(1, radius: 2)", "error: the parameter `radius` of `sphere` is given twice\n  at test.rhom:3:1\n  3 | sphere(1, radius: 2)\n    | ^\n  note: `sphere` is defined as `fn sphere(radius: float, colour = \"white\", shiny = false)`\n  hint: give each parameter one value; a value without a name goes to the parameters in order, from the first"),
            ("sphere(1, 2, 3, 4, 5)", "error: `sphere` takes 3 arguments, but this call gives it 5\n  at test.rhom:3:1\n  3 | sphere(1, 2, 3, 4, 5)\n    | ^\n  note: `sphere` is defined as `fn sphere(radius: float, colour = \"white\", shiny = false)`"),
            ("sphere(colour: 1, 2)", "error: a value without a name comes after a named one\n  at test.rhom:3:19\n  3 | sphere(colour: 1, 2)\n    |                   ^\n  hint: write the values without names first, in order, then the named ones"),
            ("sphere(\"big\")", "error: parameter `radius` of `sphere` must be a float, but this is a str\n  at test.rhom:3:1\n  3 | sphere(\"big\")\n    | ^\n  note: `sphere` is defined as `fn sphere(radius: float, colour = \"white\", shiny = false)`\n  hint: to read a number from text use `int(...)` or `float(...)`"),
            ("sphere(\"big\", shiny: true)", "error: parameter `radius` of `sphere` must be a float, but this is a str\n  at test.rhom:3:1\n  3 | sphere(\"big\", shiny: true)\n    | ^\n  note: `sphere` is defined as `fn sphere(radius: float, colour = \"white\", shiny = false)`\n  hint: to read a number from text use `int(...)` or `float(...)`"),
            ("fn sphere(a, b) { a }", "error: `sphere` is already defined with defaults, as `fn sphere(radius: float, colour = \"white\", shiny = false)`, so it cannot have a second definition\n  at test.rhom:3:1\n  3 | fn sphere(a, b) { a }\n    | ^\n  hint: give this function a name of its own, or take the defaults away from the other definition"),
            ("fn area(w, h) { w }\nfn area(w) { w }\narea(w: 1)", "error: `area` does not take named values\n  at test.rhom:5:1\n  5 | area(w: 1)\n    | ^\n  hint: names are for a struct, and for a function that has one definition and a fixed number of parameters; give the values in order, without names"),
            ("fn area(w, h) { w }\nfn area(w = 2) { w }", "error: `area` has another definition, so its parameters cannot have defaults\n  at test.rhom:4:9\n  4 | fn area(w = 2) { w }\n    |         ^\n  hint: take `= ...` away from `w`, or give this function a name of its own"),
            ("let f = fn(a, b = 2) { a }", "error: the parameter `b` has a default, which only a function with a name can give\n  at test.rhom:3:15\n  3 | let f = fn(a, b = 2) { a }\n    |               ^\n  hint: define the function at the top level, as `fn name(...) { ... }`, or take the default away"),
            ("let n = 5\nn(w: 1)", "error: named values are for a struct or a function, but this is an int\n  at test.rhom:4:1\n  4 | n(w: 1)\n    | ^\n  hint: check the name before the brackets"),
            ("fn bad(a, b = 1 / 0) { a }\nbad(1)", "error: an int cannot be divided by zero\n  at test.rhom:3:17\n  3 | fn bad(a, b = 1 / 0) { a }\n    |                 ^\n  hint: check that the number on the right is not 0 before dividing\n  backtrace:\n    [0] this function  at test.rhom:3:17\n    [1] top level      at test.rhom:4:1"),
            ("fn +(a: P, b: P = P(1)) { a }", "error: `+` is an operator, and the parameters of an operator cannot have defaults\n  at test.rhom:3:12\n  3 | fn +(a: P, b: P = P(1)) { a }\n    |            ^\n  hint: take `= ...` away from `b`"),
        ];
        let mut wrong = Vec::new();
        for (src, expected) in cases {
            reports(&mut wrong, &format!("{start}{src}"), expected);
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    }

    #[test]
    fn built_in_functions_take_named_arguments() {
        let (_turn, image) = image();
        let is = |src: &str, expected: &str| assert_eq!(result(&image, src), expected, "for {src}");
        is("let img = image(height: 4, width: 8)\n(img.width, img.height, max(b: 2, a: 9), clamp(5, high: 3, low: 0), sqrt(x: 16.0), 9.max(b: 20))", "(8, 4, 9, 3.0, 4.0, 20)");
        is("let p = alloc(bytes: 8)\nwrite_i32(p, value: 7, i: 0)\nlet got = read_i32(p, i: 0)\nfree(p)\ngot", "7");
        // One that takes any number of values has no names, and neither has one that a program added a definition to.
        is("vec3(x: 1, y: 2, z: 3)", "error: `vec3` does not take named values");
        is("struct P { x }\nfn max(a: P, b: P) { a }\nmax(a: 1, b: 2)", "error: `max` does not take named values");
        let whole = |src: &str| image.render(&image.eval(src, "test.rhom").expect_err("the source should fail"));
        assert_eq!(whole("image(width: 4)"), "error: `image` needs a value for `height`\n  at test.rhom:1:1\n  1 | image(width: 4)\n    | ^\n  note: `image` is defined as `fn image(width, height)`\n  hint: give it, in its place or by name as in `image(height: ...)`");
        assert_eq!(whole("image(wide: 4, height: 2)"), "error: `image` has no parameter `wide`\n  at test.rhom:1:1\n  1 | image(wide: 4, height: 2)\n    | ^\n  note: `image` is defined as `fn image(width, height)`\n  hint: the parameters of `image` are: width, height");
    }

    #[test]
    fn packages_and_what_they_need() {
        let shapes: &[(&str, &str)] = &[
            ("shapes/package.rhom", "package(name: \"shapes\", version: \"0.2.0\", main: \"src/shapes.rhom\")\n"),
            ("shapes/src/shapes.rhom", "import mesh\nimport solids.cube\npub fn describe() { (mesh.corners(), cube.side()) }\n"),
            ("shapes/src/mesh.rhom", "pub fn corners() { 8 }\n"),
            ("shapes/src/solids/cube.rhom", "import mesh\npub fn side() { mesh.corners() / 4 }\n"),
            ("orbit/package.rhom", "package(\n    name: \"orbit\",\n    version: \"0.1.0\",\n    main: \"orbit.rhom\",\n    needs: [\"../shapes\"])\n"),
            ("orbit/orbit.rhom", "import shapes\nimport shapes.mesh\nimport shapes.solids.cube as c\nimport helper\nfn main() { (shapes.describe(), mesh.corners(), c.side(), helper.help()) }\n"),
            ("orbit/helper.rhom", "pub fn help() { \"helped\" }\n"),
            // Not a module of `orbit`: a package's own files are not seen from outside it.
            ("orbit/mesh.rhom", "pub fn corners() { 3 }\n"),
        ];
        let files = Files::new("packages", shapes);
        // The directory of a package runs its main file; so does a file inside it.
        for start in ["orbit", "orbit/orbit.rhom", "orbit/package.rhom"] {
            let (_turn, image) = image();
            let module = image.load_program(&files.0.join(start)).unwrap_or_else(|d| panic!("{}", image.render(&d)));
            assert_eq!(module, "orbit");
            assert_eq!(result_in(&image, "main()", "orbit"), "((8, 2), 8, 2, \"helped\")");
            // A module of a package is known by the package's name, whoever imports it.
            assert_eq!(result_in(&image, "import shapes.mesh\nmesh.corners()", "main"), "8");
            // The program's own file of the same name is another module.
            assert_eq!(result_in(&image, "import mesh\nmesh.corners()", "orbit"), "3");
        }
        // What a package file can get wrong: the message and the hint.
        let wrong = |manifest: &str| {
            let (_turn, image) = image();
            files.write("orbit/package.rhom", manifest);
            let d = image.load_program(&files.0.join("orbit")).expect_err("the package file should fail");
            let text = format!("{} / {}", d.msg, d.hint.unwrap_or_default());
            text.replace(&files.0.canonicalize().unwrap().display().to_string(), "DIR")
        };
        assert_eq!(wrong("package(name: \"orbit\", needs: [\"sdl3\"])"), "no package called `sdl3` comes with Rhom / did you mean \"sdl\"?");
        assert_eq!(wrong("package(name: \"orbit\", needs: [\"../nowhere\"])"), "there is no package in DIR/orbit/../nowhere / a package is a directory with a file package.rhom; the path is taken from the directory of this file");
        assert_eq!(wrong("package(name: \"orbit\", needz: [])"), "a package has no part called `needz` / did you mean `needs`?");
        assert_eq!(wrong("package(version: \"1\")"), "the package has no name / add `name: \"...\"`; other packages import it by that name");
        assert_eq!(wrong("package(name: \"my orbit\")"), "\"my orbit\" cannot be the name of a package / a package is imported by its name, so the name is letters, digits and `_`, and does not start with a digit");
        assert_eq!(wrong("let x = 1"), "a package file holds one `package(...)` and nothing else / a package file looks like this: `package(name: \"orbit\", version: \"0.1.0\", main: \"orbit.rhom\", needs: [\"sdl\"])`");
        assert_eq!(wrong("package(name: \"orbit\", main: \"other.rhom\")"), "the package `orbit` has no file DIR/orbit/other.rhom / `main` names the file that `import` loads, from the directory of the package file; without it the file is the package's name with `.rhom`");
        assert_eq!(wrong("package(name: \"orbit\", needs: \"sdl\")"), "`needs` of a package must be a list in square brackets / as in `needs: [\"sdl\", \"../shapes\"]`");
        assert_eq!(wrong("package(name: \"shapes\", main: \"orbit.rhom\", needs: [\"../shapes\"])"), "two packages are called `shapes`: DIR/orbit and DIR/shapes / a package is imported by its name, so each needs its own");
        // A program with a package file uses what the file says it needs.
        let (_turn, image) = image();
        files.write("orbit/package.rhom", "package(name: \"orbit\")");
        files.write("orbit/orbit.rhom", "import sdl\n");
        let d = image.load_program(&files.0.join("orbit")).expect_err("sdl is not among the needs");
        assert_eq!((d.msg.as_str(), d.hint.as_deref()), ("there is no module `sdl`", Some("`sdl` is a package that comes with Rhom: add \"sdl\" to `needs` in package.rhom")));
        assert_eq!(package::bundled_names(), ["gltf", "gpu", "math", "sdl", "wgpu"]);
    }

    /// The numbers in a printed value, without the digits of `vec3` and the like.
    fn numbers(text: &str) -> Vec<f64> {
        let mut plain = text.to_string();
        for name in ["vec2", "vec3", "vec4", "mat4", "quat"] {
            plain = plain.replace(name, " ");
        }
        plain.split(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | 'e'))).filter_map(|part| part.parse().ok()).collect()
    }

    /// The package `math` against glam itself: lib/math/glam.txt is what glam
    /// printed for these inputs (tools/glam_reference.rs).
    #[test]
    fn math_agrees_with_glam() {
        let (_turn, image) = image();
        let ok = |src: &str| result_in(&image, src, "main");
        ok("import math\nlet t = vec3(1, 2, 3)\nlet s = vec3(2, 3, 4)\nlet axis = normalize(vec3(1, 2, 2))\nlet q = math.quat_from_axis_angle(axis, 0.7)\nlet r = math.quat_from_rotation_y(1.1)\nlet a = math.from_scale_rotation_translation(s, q, t)\nlet eye = vec3(3, 4, 5)\nlet up = vec3(0, 1, 0)\nlet p = vec3(1, -2, 0.5)");
        let glam: HashMap<&str, Vec<f64>> = include_str!("../lib/math/glam.txt").lines().filter_map(|line| line.split_once(' ')).map(|(name, rest)| (name, numbers(rest))).collect();
        let cases = [
            ("from_translation", "math.from_translation(t)"),
            ("from_scale", "math.from_scale(s)"),
            ("from_rotation_x", "math.from_rotation_x(0.5)"),
            ("from_rotation_y", "math.from_rotation_y(0.5)"),
            ("from_rotation_z", "math.from_rotation_z(0.5)"),
            ("from_axis_angle", "math.from_axis_angle(axis, 0.7)"),
            ("from_quat", "math.from_quat(q)"),
            ("from_scale_rotation_translation", "a"),
            ("from_rotation_translation", "math.from_rotation_translation(q, t)"),
            // The last matrix of a chain reaches the object first: scale, then turn, then move.
            ("trs_product", "math.from_translation(t) * math.from_quat(q) * math.from_scale(s)"),
            ("look_at_rh", "math.look_at_rh(eye, vec3(0, 1, 0), up)"),
            ("look_to_rh", "math.look_to_rh(eye, vec3(-1, -1, -2), up)"),
            ("look_at_lh", "math.look_at_lh(eye, vec3(0, 1, 0), up)"),
            ("perspective_rh", "math.perspective_rh(1.0, 1.5, 0.1, 100.0)"),
            ("perspective_rh_gl", "math.perspective_rh_gl(1.0, 1.5, 0.1, 100.0)"),
            ("perspective_lh", "math.perspective_lh(1.0, 1.5, 0.1, 100.0)"),
            ("perspective_infinite_rh", "math.perspective_infinite_rh(1.0, 1.5, 0.1)"),
            ("perspective_infinite_reverse_rh", "math.perspective_infinite_reverse_rh(1.0, 1.5, 0.1)"),
            ("orthographic_rh", "math.orthographic_rh(-2.0, 3.0, -1.0, 4.0, 0.1, 50.0)"),
            ("orthographic_rh_gl", "math.orthographic_rh_gl(-2.0, 3.0, -1.0, 4.0, 0.1, 50.0)"),
            ("inverse", "inverse(a)"),
            ("transpose", "transpose(a)"),
            ("determinant", "determinant(a)"),
            ("transform_point3", "math.transform_point3(a, p)"),
            ("transform_vector3", "math.transform_vector3(a, p)"),
            ("project_point3", "math.project_point3(math.perspective_rh(1.0, 1.5, 0.1, 100.0), vec3(1, -2, -5))"),
            ("mul_vec4", "a * vec4(1, -2, 0.5, 1)"),
            ("col1", "math.col(a, 1)"),
            ("row1", "math.row(a, 1)"),
            ("quat_axis_angle", "q"),
            ("quat_rotation_x", "math.quat_from_rotation_x(0.5)"),
            ("quat_rotation_y", "math.quat_from_rotation_y(0.5)"),
            ("quat_rotation_z", "math.quat_from_rotation_z(0.5)"),
            ("quat_mul", "q * r"),
            ("quat_mul_vec3", "q * p"),
            ("quat_inverse", "math.quat_inverse(q)"),
            ("quat_conjugate", "conjugate(q)"),
            ("quat_slerp", "math.slerp(q, r, 0.3)"),
            ("quat_lerp", "math.lerp(q, r, 0.3)"),
            ("quat_from_mat4", "math.quat_from_mat4(math.from_quat(q))"),
            ("quat_from_euler_yxz", "math.quat_from_euler_yxz(0.3, 0.4, 0.5)"),
            ("quat_to_axis_angle", "math.quat_to_axis_angle(q)"),
            ("quat_from_rotation_arc", "math.quat_from_rotation_arc(vec3(1, 0, 0), axis)"),
            ("decompose", "math.to_scale_rotation_translation(a)"),
            // Rhom's own functions, which need no import, follow the same rules.
            ("from_translation", "translate(t)"),
            ("from_scale", "scale(s)"),
            ("from_axis_angle", "rotate(0.7, axis)"),
            ("from_quat", "mat4(q)"),
            ("look_at_rh", "look_at(eye, vec3(0, 1, 0), up)"),
            ("perspective_rh", "perspective(1.0, 1.5, 0.1, 100.0)"),
            ("orthographic_rh", "ortho(-2.0, 3.0, -1.0, 4.0, 0.1, 50.0)"),
            ("from_translation", "math.to_cols_array(math.from_translation(t))"),
        ];
        let mut tried = HashSet::new();
        for (name, src) in cases {
            let want = glam.get(name).unwrap_or_else(|| panic!("glam.txt has no line `{name}`"));
            let got = numbers(&ok(src));
            assert!(want.len() == got.len() && want.iter().zip(&got).all(|(a, b)| (a - b).abs() < 2e-4), "`{src}` is not glam's `{name}`\n  glam: {want:?}\n  rhom: {got:?}");
            tried.insert(name);
        }
        assert_eq!(tried.len(), glam.len(), "every line of glam.txt has a case here");
    }

    /// tests/models holds one scene as .gltf and as .glb (tools/make_test_models.py):
    /// a cube with a texture, used by a node under a moved parent and by a mirrored one.
    #[test]
    fn gltf_models() {
        for file in ["tests/models/box.gltf", "tests/models/box.glb"] {
            let src = format!("let parts = load_gltf(\"{file}\")\nlet (name, ps, ns, uvs, ix, color, metal, rough, emit, tex, glow, surface, bumps, bumpiness) = parts[0]\nlet (n2, ps2, ns2, uvs2, ix2, c2, m2, r2, e2, tex2, g2, s2, b2, k2) = parts[1]\n(parts.len, name, ps.len, ix.len, ps[0], ns[0], uvs[0], color, metal, rough, emit, tex.width, tex[1, 0], glow, ps2[0], ns2[0], (ix2[0], ix2[1], ix2[2]), tex == tex2)");
            assert_eq!(
                run(&src),
                "(2, \"box\", 24, 36, vec3(3.0, -1.0, 1.0), vec3(1.0, 0.0, 0.0), vec2(0.0, 1.0), vec4(1.0, 0.5, 0.25, 1.0), 0.25, 0.75, vec3(0.0, 0.0, 0.5), 4, vec4(1.0, 0.0, 0.0, 1.0), none, vec3(-0.5, -0.5, 0.5), vec3(-1.0, 0.0, 0.0), (0, 2, 1), true)",
                "{file}"
            );
        }
        let wrong = report("load_gltf(\"tests/models/nothere.glb\")");
        assert!(wrong.contains("there is no file tests/models/nothere.glb") && wrong.contains("hint: a name that does not start with `/`"), "{wrong}");
        let wrong = report("load_gltf(\"Cargo.toml\")");
        assert!(wrong.contains("Cargo.toml is not a glTF 2.0 model that can be read"), "{wrong}");
    }

    /// A directory of module files for one test, removed when the test ends.
    struct Files(std::path::PathBuf);

    impl Files {
        fn new(name: &str, files: &[(&str, &str)]) -> Files {
            let dir = std::env::temp_dir().join(format!("rhom-test-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let made = Files(dir);
            for (path, text) in files {
                made.write(path, text);
            }
            made
        }

        fn write(&self, path: &str, text: &str) {
            let file = self.0.join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, text).unwrap();
        }
    }

    impl Drop for Files {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const GEOMETRY: &str = "pub struct Vec2 { x: float, y: float }\npub fn +(a: Vec2, b: Vec2) -> Vec2 { Vec2(a.x + b.x, a.y + b.y) }\npub fn size(v: Vec2) -> float { sqrt(v.x * v.x + v.y * v.y) }\nfn secret() { 42 }\npub let origin = Vec2(0, 0)\npub var count = 0\npub fn bump() { count = count + 1 }\n";

    #[test]
    fn modules_and_imports() {
        let (_turn, image) = image();
        let files = Files::new("modules", &[
            ("scene/geometry.rhom", GEOMETRY),
            ("app.rhom", "import scene.geometry as geo\nimport scene.geometry { Vec2, size }\nfn far(v: Vec2) -> bool { size(v) > 10 }\nfn main() {\n let v = Vec2(3, 4) + geo.origin\n geo.bump()\n (v, v.size(), geo.size(v), far(v), geo.count)\n}\n"),
        ]);
        let module = image.load_program(&files.0.join("app.rhom")).unwrap();
        assert_eq!(module, "app");
        let ok = |src: &str, module: &str| match image.eval_in(src, "t", module) {
            Ok(text) => text.unwrap_or_default(),
            Err(d) => format!("error: {}", d.msg),
        };
        assert_eq!(ok("main()", "app"), "(Vec2(3.0, 4.0), 5.0, 5.0, false, 1)");
        // A module sees its own private names; others see only what is `pub`.
        assert_eq!(ok("secret()", "scene.geometry"), "42");
        assert_eq!(ok("geo.secret()", "app"), "error: `secret` is private to the module `scene.geometry`");
        assert_eq!(ok("secret()", "app"), "error: `secret` is not defined");
        assert_eq!(ok("geo.count = 5", "app"), "error: `geo.` names something in the module `scene.geometry`, and only that module can assign to its variables");
        // Another module does not see what `app` imported or defined.
        assert_eq!(ok("far", "main"), "error: `far` is not defined");
        assert_eq!(ok("import scene.geometry\ngeometry.size(geometry.Vec2(6, 8))", "main"), "10.0");
        // A module can add a definition for its own type to a function it imports.
        assert_eq!(ok("import scene.geometry { size }\nstruct Rope { metres: float }\nfn size(r: Rope) -> float { r.metres }\nsize(Rope(12))", "main"), "12.0");
        assert_eq!(ok("(size(Rope(3)), geometry.size(Rope(4)))", "main"), "(3.0, 4.0)");
        assert_eq!(ok("size(Vec2(3, 4))", "app"), "5.0");
        assert_eq!(ok("fn size(x) { 0 }", "main"), "error: `size` is a function of the module `scene.geometry`, and this definition would change what it does");
        // A built-in function given a definition for a module's type is still the built-in, wherever it is written.
        assert_eq!(ok("pub fn length(v: Vec2) -> float { size(v) }\nlength(Vec2(3, 4)) + length(vec2(6, 8))", "scene.geometry"), "15.0");
        assert_eq!(ok("import scene.geometry { length }\n(length(Vec2(3, 4)), geo.length(vec3(0, 0, 2)))", "app"), "(5.0, 2.0)");
        // Any other definition with a built-in's name is the module's own function, which hides the built-in there.
        assert_eq!(ok("fn max(a, b, c) { if a > b && a > c { a } else if b > c { b } else { c } }\nfn clear() { \"cleared\" }\n(clear(), max(1, 5, 3))", "main"), "(\"cleared\", 5)");
        assert_eq!(ok("max(1, 5)", "main"), "error: `max` takes 3 arguments, but this call gives it 2");
        assert_eq!(ok("max(1, 5)", "app"), "5");
        // `in` moves a session to a module.
        let mut current = "main".to_string();
        let (printed, failure) = image.eval_each("in scene.geometry\nsecret()", "t", &mut current);
        assert_eq!((printed, failure.is_none(), current.as_str()), (vec!["42".to_string()], true, "scene.geometry"));
    }

    #[test]
    fn reloading_a_module_keeps_its_state() {
        let (_turn, image) = image();
        let files = Files::new("reload", &[("scene/geometry.rhom", GEOMETRY), ("app.rhom", "import scene.geometry as geo\n")]);
        image.load_program(&files.0.join("app.rhom")).unwrap();
        let ok = |src: &str| match image.eval_in(src, "t", "app") {
            Ok(text) => text.unwrap_or_default(),
            Err(d) => format!("error: {}", d.msg),
        };
        assert_eq!(ok("fn twice() { geo.bump()\n geo.bump()\n geo.count }\ntwice()"), "2");
        // The file changes: `bump` counts in tens, `origin` moves, `size` is gone.
        files.write("scene/geometry.rhom", "pub struct Vec2 { x: float, y: float }\npub let origin = Vec2(1, 1)\npub var count = 0\npub fn bump() { count = count + 10 }\n");
        assert_eq!(ok("reload scene.geometry\n(twice(), geo.origin)"), "(22, Vec2(1.0, 1.0))");
        assert_eq!(ok("geo.size(geo.origin)"), "error: the module `scene.geometry` has no name `size`");
        // `reset` runs the initialisers of the module's `var`s.
        assert_eq!(ok("reset scene.geometry\ngeo.count"), "0");
        // A file with a mistake is reported where the mistake is, and the image is as it was.
        files.write("scene/geometry.rhom", "pub var count = 0\npub fn bump() { count = count +  }\n");
        let d = image.eval_in("reload scene.geometry", "t", "app").unwrap_err();
        assert!(image.render(&d).contains("geometry.rhom:2:34"), "{}", image.render(&d));
        assert_eq!(ok("twice()"), "20");
    }

    #[test]
    fn reports_for_modules() {
        let (_turn, image) = image();
        let files = Files::new("reports", &[("scene/geometry.rhom", GEOMETRY), ("broken.rhom", "pub fn f() { 1 +* 2 }\n"), ("app.rhom", "")]);
        image.load_program(&files.0.join("app.rhom")).unwrap();
        let mut wrong = Vec::new();
        for (src, expected) in [
            ("import scene.geometri", "error: there is no module `scene.geometri`\n  at test.rhom:1:1\n  1 | import scene.geometri\n    | ^\n  hint: a module is a file: `scene.geometri` would be the file scene/geometri.rhom, next to the program or in a package that it needs"),
            ("import scene.geometry { Vec3 }", "error: the module `scene.geometry` has no name `Vec3`\n  at test.rhom:1:25\n  1 | import scene.geometry { Vec3 }\n    |                         ^\n  hint: did you mean `Vec2`?"),
            ("import scene.geometry { secret }", "error: `secret` is private to the module `scene.geometry`\n  at test.rhom:1:25\n  1 | import scene.geometry { secret }\n    |                         ^\n  hint: to use it from other modules, write `pub` before its definition in `scene.geometry`"),
            ("import std.image", "error: the standard library module `std.image` is not part of Rhom yet\n  at test.rhom:1:1\n  1 | import std.image\n    | ^"),
            ("import scene.geometry as geo\ngeo.sise(1)", "error: the module `scene.geometry` has no name `sise`\n  at test.rhom:2:4\n  2 | geo.sise(1)\n    |    ^\n  hint: did you mean `size`?"),
            ("fn f(v: geo.Vec3) { v }", "error: the module `scene.geometry` has no name `Vec3`\n  at test.rhom:1:6\n  1 | fn f(v: geo.Vec3) { v }\n    |      ^\n  hint: did you mean `Vec2`?"),
            ("fn f(v: shapes.Vec2) { v }", "error: `shapes` is not a module imported here\n  at test.rhom:1:6\n  1 | fn f(v: shapes.Vec2) { v }\n    |      ^\n  hint: import the module at the top of the file; then `shapes.Vec2` names its type"),
            ("let size = 1\nimport scene.geometry { size }", "error: this module already defines `size`\n  at test.rhom:2:25\n  2 | import scene.geometry { size }\n    |                         ^\n  hint: import `scene.geometry` without the braces and write `geometry.size`"),
            ("fn f() {\n    import scene.geometry\n}", "error: an `import` can only be at the top level of a file, not inside a function or a block\n  at test.rhom:2:5\n  2 |     import scene.geometry\n    |     ^\n  hint: put the imports at the top of the file"),
            ("pub 3", "error: expected `fn`, `macro`, `struct`, `enum`, `let`, `var` or `extern fn`, found `3`\n  at test.rhom:1:5\n  1 | pub 3\n    |     ^\n  hint: `pub` goes before a definition, to let other modules use it: `pub fn area(r) { ... }`"),
            ("reload nowhere", "error: the module `nowhere` was not loaded from a file, so it cannot be reloaded\n  at test.rhom:1:1\n  1 | reload nowhere\n    | ^"),
        ] {
            let actual = match image.eval_in(src, "test.rhom", "app") {
                Ok(_) => "no error".to_string(),
                Err(d) => image.render(&d),
            };
            if actual != expected {
                wrong.push(format!("--- for {src:?}\n{actual}\n--- as a literal\n{actual:?}"));
            }
        }
        // An error in an imported file is reported in that file.
        let d = image.eval_in("import broken", "test.rhom", "app").unwrap_err();
        assert!(image.render(&d).contains("broken.rhom:1:17"), "{}", image.render(&d));
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    }

    #[test]
    fn maths_in_typed_code_agrees_with_the_built_ins() {
        let (_turn, image) = image();
        let body = "sin(x) + cos(x) + tan(x) + asin(x) + acos(x) + atan(x) + atan2(x, 2) + sqrt(x) + pow(x, 3) + exp(x) + log(x) + floor(x * 5) + ceil(x * 5) + round(x * 5) + radians(x) + degrees(x) + min(x, 3) + max(x, n) + abs(-x) + abs(-n) + min(n, 2) + clamp(x, 0.6, 2) + mix(x, 4, 0.25) + smoothstep(0, 2, x) + float(n) + int(n)";
        image.eval(&format!("fn typed(x: float, n: int) -> float {{ {body} }}\nfn loose(x, n) {{ {body} }}"), "t").unwrap();
        assert_eq!(result(&image, "typed(0.5, -3) == loose(0.5, -3)"), "true");
        assert_eq!(result(&image, "typed(0.5, -3)"), "40.2582804633888");
        // Ints stay ints where the built-in keeps them.
        assert_eq!(result(&image, "fn f(a: int, b: int) -> int { max(a, b) - min(a, b) + abs(a) }\nf(-2, 5)"), "9");
    }

    #[test]
    fn vectors_matrices_and_quaternions() {
        let (_turn, image) = image();
        let ok = |src: &str| result(&image, src);
        assert_eq!(ok("(vec3(1, 2, 3), vec2(0.5), vec4(vec2(1, 2), 3, 4), vec3(vec4(1, 2, 3, 4)), quat())"), "(vec3(1.0, 2.0, 3.0), vec2(0.5, 0.5), vec4(1.0, 2.0, 3.0, 4.0), vec3(1.0, 2.0, 3.0), quat(0.0, 0.0, 0.0, 1.0))");
        assert_eq!(ok("let v = vec3(1, 2, 3)\n(v.x, v.zyx, v.rg, v[1], v + v, v * 2, 1 - v, v / vec3(2), -v, v == vec3(1, 2, 3), v != v)"), "(1.0, vec3(3.0, 2.0, 1.0), vec2(1.0, 2.0), 2.0, vec3(2.0, 4.0, 6.0), vec3(2.0, 4.0, 6.0), vec3(0.0, -1.0, -2.0), vec3(0.5, 1.0, 1.5), vec3(-1.0, -2.0, -3.0), true, false)");
        // The same code with and without types: inline SIMD against the run-time functions.
        let vector = "let c = a + b * 2 - a / 2.0\n var d: vec3 = cross(a, b) + normalize(c) * dot(a, b)\n d.x = length(a) + distance(a, b)\n d.yz = c.xy\n d[2] = d[2] + 1\n reflect(d, vec3(0, 1, 0)) + mix(a, b, 0.5) + clamp(d, 0, 1) + min(a, b) + max(a, 0.5) + abs(b) + sqrt(abs(a)) + floor(c) + vec3(a.zy, 1) + vec3(4) + refract(normalize(a), vec3(0, 1, 0), 0.9)";
        image.eval(&format!("fn vt(a: vec3, b: vec3) -> vec3 {{\n {vector}\n}}\nfn vl(a, b) {{\n {vector}\n}}"), "t").unwrap();
        assert_eq!(ok("vt(vec3(1, 2, 3), vec3(-1, 0.5, 2)) == vl(vec3(1, 2, 3), vec3(-1, 0.5, 2))"), "true");
        assert_eq!(ok("vt(vec3(1, 2, 3), vec3(-1, 0.5, 2))"), "vec3(14.674775, 14.515038, 25.953657)");
        let matrix = "let r = m * m * v + (transpose(m) * v) * 2 + (m + m - m * 0.5) * v\n let t = q * q * r.xyz\n vec4(t, m[1, 2] + m[3].x + determinant(m) + length(q))";
        image.eval(&format!("fn mt(m: mat4, v: vec4, q: quat) -> vec4 {{\n {matrix}\n}}\nfn ml(m, v, q) {{\n {matrix}\n}}"), "t").unwrap();
        image.eval("let m = translate(vec3(1, 2, 3)) * rotate(0.5, vec3(0, 1, 0)) * scale(2)\nlet q = axis_angle(vec3(0, 0, 1), PI / 2)", "t").unwrap();
        assert_eq!(ok("mt(m, vec4(1, 2, 3, 1), q) == ml(m, vec4(1, 2, 3, 1), q)"), "true");
        assert_eq!(ok("mt(m, vec4(1, 2, 3, 1), q)"), "vec4(-24.095371, -30.999992, 33.833046, 10.0)");
        assert_eq!(ok("(m * inverse(m) == mat4(), mat2(1, 2, 3, 4) * vec2(1, 1), mat3(mat4(2))[1], transpose(mat2(1, 2, 3, 4)), determinant(mat3(2)))"), "(true, vec2(4.0, 6.0), vec3(0.0, 2.0, 0.0), mat2(1.0, 3.0, 2.0, 4.0), 8.0)");
        // A quarter turn about z takes x to y.
        assert_eq!(ok("let turned = q * vec3(1, 0, 0)\n(round(turned.y), round(turned.x), mat3(q) * vec3(1, 0, 0) == turned, conjugate(q) * turned == vec3(1, 0, 0))"), "(1.0, 0.0, true, false)");
        assert_eq!(ok("abs((perspective(1.0, 1.5, 0.1, 100) * vec4(0, 0, -0.1, 1)).z) < 0.0001 && abs((perspective(1.0, 1.5, 0.1, 100) * vec4(0, 0, -100, 1)).z - 100) < 0.001 && abs((ortho(-1, 1, -1, 1, 0.1, 50) * vec4(0, 0, -50, 1)).z - 1) < 0.0001 && look_at(vec3(0, 0, 5), vec3(0), vec3(0, 1, 0)) * vec4(0, 0, 0, 1) == vec4(0, 0, -5, 1)"), "true");
        // Vectors in structs, as values of `var`s, and through a closure.
        assert_eq!(ok("struct Ray { origin: vec3, dir: vec3 }\nfn at(r: Ray, t: float) -> vec3 { r.origin + r.dir * t }\nvar r = Ray(vec3(0), vec3(0, 0, -1))\nr.origin.y = 2\nlet move = fn(v: vec3) -> vec3 { v + r.dir }\n(at(r, 3), r.at(1).zy, move(vec3(1)))"), "(vec3(0.0, 2.0, -3.0), vec2(-1.0, 2.0), vec3(1.0, 1.0, 0.0))");
        let d = image.describe("main", "normalize").unwrap();
        assert_eq!((d.kind, d.signature.as_deref()), ("fn", Some("fn normalize(v)")));
    }

    #[test]
    fn arrays_and_for_loops() {
        let (_turn, image) = image();
        let ok = |src: &str| result(&image, src);
        // The type of an array comes from its elements; ints among floats are floats.
        assert_eq!(ok("var a = [1.0, 2, 3]\na.push(4)\na[0] = 10\n(a, a.len, a[3], a ++ [5.0], a == [10.0, 2.0, 3.0, 4.0])"), "([10.0, 2.0, 3.0, 4.0], 4, 4.0, [10.0, 2.0, 3.0, 4.0, 5.0], true)");
        assert_eq!(ok("fn sum(a: [float]) -> float {\n var t: float = 0\n for x in a { t = t + x }\n for i in 0..a.len { t = t + a[i] }\n for i in 10..=0 step -5 { t = t + i }\n t\n}\n(sum(a), sum([1, 2.5]))"), "(53.0, 22.0)");
        assert_eq!(ok("fn total(a) {\n var t: any = 0\n for x in a { t = t + x }\n t\n}\n(total(a), total([1, 2, 3]))"), "(19.0, 6)");
        // Without `any`, `t` is an int from its first value, and a float in the array is an error that says so.
        let wrong = image.render(&image.eval("fn total_int(a) {\n var t = 0\n for x in a { t = t + x }\n t\n}\ntotal_int([1, 2.5])", "test.rhom").expect_err("a float does not fit `t`"));
        assert!(wrong.contains("`t` must be an int, but this is a float") && wrong.contains("start it as a float, as in `var t = 0.0`"), "{wrong}");
        assert_eq!(ok("(a.pop(), a.remove(0), a)"), "(4.0, 10.0, [2.0, 3.0])");
        assert_eq!(ok("a.insert(1, 9)\na.insert(3, 8)\n(a, reverse(a), copy(a) == a)"), "([2.0, 9.0, 3.0, 8.0], [8.0, 3.0, 9.0, 2.0], true)");
        assert_eq!(ok("(a |> map(fn(x) { x * 2 }) |> filter(fn(x) { x > 5 }), fold(a, 0, fn(s, x) { s + x }), map(a, str), map([1, 2], fn(n) { n + 0.5 }))"), "([18.0, 6.0, 16.0], 22.0, [\"2.0\", \"9.0\", \"3.0\", \"8.0\"], [1.5, 2.5])");
        // Arrays of a given type, made empty or filled.
        assert_eq!(ok("var grid = [float](3, 0.5)\nvar flags = [bool](2)\nvar names: [str] = []\nnames.push(\"a\")\nvar pts = [vec3]()\npts.push(vec3(1))\npts.push(vec3(2))\n(grid, flags, names, pts, pts[1].xy, [[int]](2, [7]))"), "([0.5, 0.5, 0.5], [false, false], [\"a\"], [vec3(1.0, 1.0, 1.0), vec3(2.0, 2.0, 2.0)], vec2(2.0, 2.0), [[7], [7]])");
        assert_eq!(ok("fn centre(ps: [vec3]) -> vec3 {\n var c: vec3 = vec3(0)\n for p in ps { c = c + p }\n ps[0] = c / ps.len\n ps[0]\n}\n(centre(pts), pts)"), "(vec3(1.5, 1.5, 1.5), [vec3(1.5, 1.5, 1.5), vec3(2.0, 2.0, 2.0)])");
        // An array is a reference: the function changed the caller's array. A mixed array holds anything.
        assert_eq!(ok("let mixed = [1, \"two\", vec2(3), none, [4]]\nmixed.push(true)\n(mixed, mixed.len)"), "([1, \"two\", vec2(3.0, 3.0), none, [4], true], 6)");
        assert_eq!(ok("struct P { x: float }\nfn xs(ps: [P]) -> [float] {\n var out = [float]()\n for p in ps { out.push(p.x) }\n out\n}\nxs([P(1), P(2)])"), "[1.0, 2.0]");
        // Loops: tuples taken apart, `break` and `continue`, a step, a closure per pass.
        assert_eq!(ok("var out = []\nfor (i, n) in [(1, \"x\"), (2, \"y\")] { out.push(n ++ str(i)) }\nfor i in 0..10 step 3 {\n if i == 3 { continue }\n if i > 6 { break }\n out.push(i)\n}\nfor i in 3..1 { out.push(i) }\nout"), "[\"x1\", \"y2\", 0, 6]");
        assert_eq!(ok("var fs = []\nfor i in 0..3 { fs.push(fn() { i * i }) }\nmap(fs, fn(f) { f() })"), "[0, 1, 4]");
        assert_eq!(ok("fn count(n: int) -> int {\n var t: int = 0\n for i in 0..n { for j in 0..=i { t = t + 1 } }\n t\n}\ncount(100)"), "5050");
    }

    #[test]
    fn images() {
        let (_turn, image) = image();
        let ok = |src: &str| result(&image, src);
        assert_eq!(ok("let img = image(4, 2)\nimg[1, 1] = vec3(1, 0.5, 0.25)\nimg[3, 0] = vec4(0.1, 0.2, 0.3, 0.4)\n(img, img[1, 1], img[3, 0], img[0, 0], img.width, img.height)"), "(<image 4x2>, vec4(1.0, 0.5, 0.25, 1.0), vec4(0.1, 0.2, 0.3, 0.4), vec4(0.0, 0.0, 0.0, 1.0), 4, 2)");
        assert_eq!(ok("fn paint(img: image) {\n for y in 0..img.height {\n  for x in 0..img.width { img[x, y] = vec3(x, y, 0) * 0.25 + img[x, y].rgb }\n }\n}\npaint(img)\n(img[1, 1], img[2, 1].rg)"), "(vec4(1.25, 0.75, 0.25, 1.0), vec2(0.5, 0.25))");
        let dir = Files::new("images", &[]);
        std::fs::create_dir_all(&dir.0).unwrap();
        let png = dir.0.join("out.png");
        assert_eq!(ok(&format!("img.save({:?})\nimg.save({:?})", png.display().to_string(), dir.0.join("out.ppm").display().to_string())), "");
        let bytes = std::fs::read(&png).unwrap();
        // The signature, then the header: 4 by 2, 8 bits, RGB.
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&bytes[12..29], b"IHDR\0\0\0\x04\0\0\0\x02\x08\x02\0\0\0");
        // The pixels are compressed, so they are read back: (0,0) is black, (1,0) a quarter red.
        let back = image::open(&png).unwrap().to_rgb8();
        assert_eq!((back.get_pixel(0, 0).0, back.get_pixel(1, 0).0), ([0, 0, 0], [64, 0, 0]));
        let ppm = std::fs::read(dir.0.join("out.ppm")).unwrap();
        assert!(ppm.starts_with(b"P6\n4 2\n255\n") && ppm.len() == 11 + 24);
    }

    #[test]
    fn reports_for_vectors_arrays_and_images() {
        let mut wrong = Vec::new();
        for (src, expected) in [
            ("vec3(1, 2)", "error: `vec3` needs 3 numbers, or one number for every part, but it was given 2\n  at test.rhom:1:1\n  1 | vec3(1, 2)\n    | ^\n  hint: for example `vec3(1, 2, 3)` or `vec3(0)`; a vector counts for as many numbers as it has parts"),
            ("vec3(1, \"two\", 3)", "error: `vec3` is made from numbers and vectors, but it was given a str\n  at test.rhom:1:1\n  1 | vec3(1, \"two\", 3)\n    | ^\n  hint: to read a number from text use `float(...)`"),
            ("fn f(v: vec3) -> vec3 { v + vec2(1, 2) }", "error: `+` is not defined for a vec3 and a vec2\n  at test.rhom:1:27\n  1 | fn f(v: vec3) -> vec3 { v + vec2(1, 2) }\n    |                           ^\n  hint: the two vectors must have the same number of parts"),
            ("fn f(a, b) { a + b }\nf(vec3(1), vec2(1))", "error: `+` is not defined for a vec3 and a vec2\n  at test.rhom:1:16\n  1 | fn f(a, b) { a + b }\n    |                ^\n  hint: the two vectors must have the same number of parts\n  backtrace:\n    [0] f          at test.rhom:1:16\n    [1] top level  at test.rhom:2:1"),
            ("fn f(v: vec3, m: mat4) -> vec3 { v * m }", "error: `*` is not defined for a vec3 and a mat4\n  at test.rhom:1:36\n  1 | fn f(v: vec3, m: mat4) -> vec3 { v * m }\n    |                                    ^\n  hint: write the matrix on the left: `m * v`"),
            ("vec3(1) < vec3(2)", "error: `<` is not defined for two vec3s\n  at test.rhom:1:9\n  1 | vec3(1) < vec3(2)\n    |         ^\n  hint: vectors have no order; compare their lengths, or one part: `a.x < b.x`"),
            ("let v = vec3(1)\nv.w", "error: a vec3 has no part `w`\n  at test.rhom:2:2\n  2 | v.w\n    |  ^\n  hint: its parts are x, y, z (or rgb), and they can be combined, as in `.xy`"),
            ("fn f(v: vec2) -> float { v.z }", "error: a vec2 has no part `z`\n  at test.rhom:1:27\n  1 | fn f(v: vec2) -> float { v.z }\n    |                           ^\n  hint: its parts are x, y (or rg), and they can be combined, as in `.xy`"),
            ("var v: vec3 = vec3(1)\nv.xx = vec2(1)", "error: `xx` names a part twice, so it cannot be assigned\n  at test.rhom:2:2\n  2 | v.xx = vec2(1)\n    |  ^\n  hint: name each part once, as in `.xy`"),
            ("var v: vec3 = vec3(1)\nv.xy = 3", "error: `.xy` must be given a vec2, but this is an int\n  at test.rhom:2:2\n  2 | v.xy = 3\n    |  ^\n  hint: the value on the right must have as many parts as are named"),
            ("let v = vec3(1)\nv.x = 2", "error: `v` was declared with `let`, so its value cannot be changed\n  at test.rhom:2:1\n  2 | v.x = 2\n    | ^\n  hint: declare it with `var v = ...` if it needs to change"),
            ("var v = vec3(1)\nv[0] = 2", "error: a part of a vec3 cannot be assigned by index here\n  at test.rhom:2:1\n  2 | v[0] = 2\n    | ^\n  hint: assign by name, as in `v.x = 1.0`, or give the variable its type (`var v: vec3 = ...`) so that the compiler knows it is not an array"),
            ("fn f(v: vec3, i: int) -> float { v[i] }\nf(vec3(1), 3)", "error: index 3 is out of range for a vector of length 3\n  at test.rhom:1:34\n  1 | fn f(v: vec3, i: int) -> float { v[i] }\n    |                                  ^\n  hint: the indices of this vector go from 0 to 2\n  backtrace:\n    [0] f          at test.rhom:1:34\n    [1] top level  at test.rhom:2:1"),
            ("fn f(v: vec3) -> float { length(v) }\nf(3)", "error: argument 1 of `f` must be a vec3, but this is an int\n  at test.rhom:2:3\n  2 | f(3)\n    |   ^\n  hint: make one with `vec3(...)`; `vec3(k)` gives every part the value k"),
            ("fn f(v: vec3) -> float { v }", "error: the result of `f` must be a float, but this is a vec3\n  at test.rhom:1:24\n  1 | fn f(v: vec3) -> float { v }\n    |                        ^\n  hint: take one part of the vector, as in `v.x`, or its `length(v)`"),
            ("dot(vec3(1), vec2(1))", "error: `dot` needs two vectors of one size, but it was given a vec3 and a vec2\n  at test.rhom:1:1\n  1 | dot(vec3(1), vec2(1))\n    | ^"),
            ("normalize(5)", "error: `normalize` needs a vector, but it was given an int\n  at test.rhom:1:1\n  1 | normalize(5)\n    | ^\n  hint: make a vector with `vec3(x, y, z)`"),
            ("cross(vec2(1), vec2(2))", "error: `cross` needs a vec3 as argument 1, but it was given a vec2\n  at test.rhom:1:1\n  1 | cross(vec2(1), vec2(2))\n    | ^"),
            ("inverse(mat2(1, 2, 2, 4))", "error: this matrix has no inverse\n  at test.rhom:1:1\n  1 | inverse(mat2(1, 2, 2, 4))\n    | ^\n  hint: its determinant is 0: it flattens space, so what it does cannot be undone"),
            ("mat3(1, 2, 3)", "error: `mat3` needs 9 numbers, column after column, but it was given 3\n  at test.rhom:1:1\n  1 | mat3(1, 2, 3)\n    | ^\n  hint: `mat3()` is the identity; `mat3(a, b, ...)` takes 3 vec3 columns or 9 numbers"),
            ("let a = [1, 2, 3]\na[3]", "error: index 3 is out of range for an array of length 3\n  at test.rhom:2:1\n  2 | a[3]\n    | ^\n  hint: the indices of this array go from 0 to 2"),
            ("fn f(a: [float], i: int) -> float { a[i] }\nf([1.0, 2.0], -1)", "error: index -1 is out of range for an array of length 2\n  at test.rhom:1:37\n  1 | fn f(a: [float], i: int) -> float { a[i] }\n    |                                     ^\n  hint: the indices of this array go from 0 to 1\n  backtrace:\n    [0] f          at test.rhom:1:37\n    [1] top level  at test.rhom:2:1"),
            ("fn f(a: [float]) { a[5] = 1 }\nf([float]())", "error: index 5 is out of range for an array of length 0\n  at test.rhom:1:20\n  1 | fn f(a: [float]) { a[5] = 1 }\n    |                    ^\n  hint: the array is empty\n  backtrace:\n    [0] f          at test.rhom:1:20\n    [1] top level  at test.rhom:2:1"),
            ("let a = [1, 2, 3]\na[1.5]", "error: an index must be an int, but this is a float\n  at test.rhom:2:1\n  2 | a[1.5]\n    | ^\n  hint: `int(...)` drops the part after the point"),
            ("let a = [1, 2, 3]\na.push(\"four\")", "error: an element of an [int] array must be an int, but this is a str\n  at test.rhom:2:2\n  2 | a.push(\"four\")\n    |  ^\n  hint: this array holds only int values; an array made with `[any]()` can hold values of any type"),
            ("fn f(a: [float]) { a }\nf([1, \"two\"])", "error: argument 1 of `f` must be a [float] array, but this is an [any] array\n  at test.rhom:2:3\n  2 | f([1, \"two\"])\n    |   ^\n  hint: this array can hold values of any type; make it with `[float]()` and `push`, or `[float](n, value)`, so that it holds only float values"),
            ("fn f(a: [float]) { a }\nfn g(x) { f([x, 1]) }\ng(none)", "error: argument 1 of `f` must be a [float] array, but this is an [any] array\n  at test.rhom:2:13\n  2 | fn g(x) { f([x, 1]) }\n    |             ^\n  note: `f` is defined as `fn f(a: [float])`\n  hint: this array can hold values of any type; make it with `[float]()` and `push`, or `[float](n, value)`, so that it holds only float values\n  backtrace:\n    [0] g          at test.rhom:2:13\n    [1] top level  at test.rhom:3:1"),
            ("fn f(a: [float]) { a.push(\"x\") }\nf([1.0])", "error: an element of a [float] array must be a float, but this is a str\n  at test.rhom:1:21\n  1 | fn f(a: [float]) { a.push(\"x\") }\n    |                     ^\n  hint: this array holds only float values; an array made with `[any]()` can hold values of any type\n  backtrace:\n    [0] f          at test.rhom:1:21\n    [1] top level  at test.rhom:2:1"),
            ("fn f(a: [int]) -> int { a[0] }\nf([1.5])", "error: argument 1 of `f` must be an [int] array, but this is a [float] array\n  at test.rhom:2:3\n  2 | f([1.5])\n    |   ^\n  hint: the two arrays hold different types of element"),
            ("let a = [1, 2]\na.length", "error: an array has no `length`\n  at test.rhom:2:2\n  2 | a.length\n    |  ^\n  hint: an array has `.len`; to call a function `length` on it, add the brackets: `.length()`"),
            ("length([1, 2])", "error: `length` is the length of a vector; an array has `.len`\n  at test.rhom:1:1\n  1 | length([1, 2])\n    | ^\n  hint: write `a.len` for the number of elements"),
            ("[1, 2] + [3]", "error: `+` is not defined for two arrays\n  at test.rhom:1:8\n  1 | [1, 2] + [3]\n    |        ^\n  hint: arithmetic does not work on a whole array; go through it with `for`, or use `map`"),
            ("[1, 2] ++ 3", "error: `++` is not defined for an [int] array and an int\n  at test.rhom:1:8\n  1 | [1, 2] ++ 3\n    |        ^\n  hint: `++` joins two arrays; to add one value to an array use `push(array, value)`"),
            ("[].pop()", "error: `pop` takes the last element of an array, but this array is empty\n  at test.rhom:1:3\n  1 | [].pop()\n    |   ^\n  hint: check `a.len > 0` first"),
            ("[float](-1, 0.0)", "error: the length of an array must be an int that is not negative, but this is -1\n  at test.rhom:1:1\n  1 | [float](-1, 0.0)\n    | ^"),
            ("struct P { x: float }\n[P](3)", "error: a P has no value to start from\n  at test.rhom:2:1\n  2 | [P](3)\n    | ^\n  hint: give the value that every element starts with: `[P](n, value)`"),
            ("[float](1, 2, 3)", "error: an array is made with a length and a value for every element, but this gives 3 values\n  at test.rhom:1:1\n  1 | [float](1, 2, 3)\n    | ^\n  hint: write `[float](n, value)`, or `[float]()` for an empty array"),
            ("[number](3)", "error: `number` is not a type that Rhom has\n  at test.rhom:1:2\n  1 | [number](3)\n    |  ^\n  hint: did you mean `int`? The types are int, float, bool, str, any, vec2, vec3, vec4, mat2, mat3, mat4, quat, image, arrays such as [float], maps such as [str: int], and the structs you define"),
            ("for x in 5 { print(x) }", "error: `for` goes through an array, a str or a range, but this is an int\n  at test.rhom:1:10\n  1 | for x in 5 { print(x) }\n    |          ^\n  hint: to count, use a range: `for i in 0..n { ... }`"),
            ("fn f(n: float) { for i in n { print(i) } }", "error: `for` goes through an array, a str or a range, but this is a float\n  at test.rhom:1:27\n  1 | fn f(n: float) { for i in n { print(i) } }\n    |                           ^\n  hint: use an array, or a range such as `0..n`"),
            ("for i in 0..2.5 { print(i) }", "error: the end of a range must be an int, but this is a float\n  at test.rhom:1:13\n  1 | for i in 0..2.5 { print(i) }\n    |             ^\n  hint: a float is not turned into an int automatically; `int(...)` drops the part after the point"),
            ("for i in 0..10 step 0 { print(i) }", "error: the step of a range cannot be 0\n  at test.rhom:1:21\n  1 | for i in 0..10 step 0 { print(i) }\n    |                     ^\n  hint: the loop would never end; use a step such as 1 or -1"),
            ("for x in [1, 2] step 2 { print(x) }", "error: `step` goes with a range\n  at test.rhom:1:22\n  1 | for x in [1, 2] step 2 { print(x) }\n    |                      ^\n  hint: write `for i in 0..n step 2 { ... }`"),
            ("let r = 0..5", "error: a range can only be what a `for` loop goes through\n  at test.rhom:1:10\n  1 | let r = 0..5\n    |          ^\n  hint: write `for i in 0..n { ... }`; a range cannot be stored or passed yet"),
            ("map([1, 2], 3)", "error: `map` needs a function to apply, but it was given an int\n  at test.rhom:1:1\n  1 | map([1, 2], 3)\n    | ^"),
            ("filter([1, 2], fn(x) { x })", "error: the function given to `filter` must answer true or false, but it gave an int\n  at test.rhom:1:1\n  1 | filter([1, 2], fn(x) { x })\n    | ^"),
            ("map([1, 2], fn(x) { x + \"a\" })", "error: `+` is not defined for an int and a str\n  at test.rhom:1:23\n  1 | map([1, 2], fn(x) { x + \"a\" })\n    |                       ^\n  hint: to join text use `++`, and turn the other value into text with `str(...)`\n  backtrace:\n    [0] this function  at test.rhom:1:23\n    [1] top level      at test.rhom:1:1"),
            ("let img = image(4, 4)\nimg[4, 0]", "error: the pixel (4, 0) is outside this image of 4 by 4\n  at test.rhom:2:1\n  2 | img[4, 0]\n    | ^\n  hint: x goes from 0 to 3 and y from 0 to 3; (0, 0) is the top left"),
            ("fn f(img: image) { img[0, 9] = vec3(1) }\nf(image(2, 2))", "error: the pixel (0, 9) is outside this image of 2 by 2\n  at test.rhom:1:20\n  1 | fn f(img: image) { img[0, 9] = vec3(1) }\n    |                    ^\n  hint: x goes from 0 to 1 and y from 0 to 1; (0, 0) is the top left\n  backtrace:\n    [0] f          at test.rhom:1:20\n    [1] top level  at test.rhom:2:1"),
            ("let img = image(4, 4)\nimg[0, 0] = 1", "error: a pixel must be a vec3 or a vec4, but this is an int\n  at test.rhom:2:1\n  2 | img[0, 0] = 1\n    | ^\n  hint: a colour is `vec3(red, green, blue)` with parts from 0 to 1"),
            ("let img = image(4, 4)\nimg[0]", "error: an image is indexed with two indices, x and y, but this gives 1\n  at test.rhom:2:1\n  2 | img[0]\n    | ^"),
            ("image(0, 10)", "error: the width and height of an image must be ints from 1 to 32768, but this is 0\n  at test.rhom:1:1\n  1 | image(0, 10)\n    | ^"),
            ("image(2, 2).save(\"picture.jpg\")", "error: `save` writes .png and .ppm files, but the name is \"picture.jpg\"\n  at test.rhom:1:12\n  1 | image(2, 2).save(\"picture.jpg\")\n    |            ^\n  hint: end the name with `.png`"),
            ("image(2, 2).size", "error: an image has no `size`\n  at test.rhom:1:12\n  1 | image(2, 2).size\n    |            ^\n  hint: an image has `.width` and `.height`; to call a function `size` on it, add the brackets: `.size()`"),
            ("fn f(p: vec) { p }", "error: `vec` is not a type that Rhom has\n  at test.rhom:1:6\n  1 | fn f(p: vec) { p }\n    |      ^\n  hint: did you mean `vec3`? The types are int, float, bool, str, any, vec2, vec3, vec4, mat2, mat3, mat4, quat, image, arrays such as [float], maps such as [str: int], and the structs you define"),
            ("3[0]", "error: this is an int, which cannot be indexed\n  at test.rhom:1:1\n  1 | 3[0]\n    | ^\n  hint: arrays, strs, maps, vectors, matrices and images can be indexed"),
        ] {
            reports(&mut wrong, src, expected);
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    }

    #[test]
    fn the_ray_tracer_is_edited_while_it_draws() {
        let (_turn, image) = image();
        let image = Arc::new(image);
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/raytracer.rhom");
        let module = image.load_program(&example).unwrap();
        let ok = |src: &str| match image.eval_in(src, "t", &module) {
            Ok(text) => text.unwrap_or_default(),
            Err(d) => format!("error: {}", d.msg),
        };
        // One frame: sky at the top, the red sphere in the middle, its shadow darker than the ground beside it.
        assert_eq!(ok("let img = image(120, 80)\nrender(scene(), img, 0.8)\nlet sky_pixel = img[60, 2]\nlet ball = img[60, 38]\n(sky_pixel.b > sky_pixel.r, ball.r > ball.g + 0.1, img[44, 52].g < img[20, 75].g - 0.2)"), "(true, true, true)");
        // A loop that draws frame after frame, and shows the top-left pixel of each.
        image.eval_in("var corner = vec4(0)\nvar frames = 0\nfn draw() {\n let img = image(60, 40)\n let spheres = scene()\n loop {\n  render(spheres, img, frames * 0.1)\n  corner = img[0, 0]\n  frames = frames + 1\n }\n}", "t", &module).unwrap();
        let drawing = {
            let (image, module) = (image.clone(), module.clone());
            std::thread::spawn(move || image.eval_in("draw()", "t", &module).unwrap_err())
        };
        let wait_for = |what: &str| {
            for _ in 0..2000 {
                if ok(what) == "true" {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
            panic!("never true: {what}");
        };
        wait_for("frames > 2 && corner.b > corner.r");
        // The sky is given a new definition while the loop draws: the frames that follow are red.
        image.eval_in("fn sky(dir: vec3) -> vec3 { vec3(1, 0, 0) }", "t", &module).unwrap();
        wait_for("corner == vec4(1, 0, 0, 1)");
        runtime::interrupt();
        assert!(drawing.join().unwrap().interrupted);
    }

    #[test]
    fn a_backtrace_names_the_calls_that_led_to_an_error() {
        let mut wrong = Vec::new();
        reports(&mut wrong, "fn area(r) {\n    3 * r * r\n}\nfn total(a, b) { area(a) + area(b) }\nfn report() {\n    print(total(1, \"two\"))\n}\nreport()", "error: `*` is not defined for an int and a str\n  at test.rhom:2:7\n  2 |     3 * r * r\n    |       ^\n  hint: a str is text, not a number; `int(...)` or `float(...)` reads a number from text\n  backtrace:\n    [0] area       at test.rhom:2:7\n    [1] total      at test.rhom:4:28\n    [2] report     at test.rhom:6:11\n    [3] top level  at test.rhom:8:1");
        reports(&mut wrong, "fn half(x: float) -> float { x / 2 }\nfn run(f, v) { f(v) }\nrun(half, \"ten\")", "error: parameter `x` of `half` must be a float, but this is a str\n  at test.rhom:2:16\n  2 | fn run(f, v) { f(v) }\n    |                ^\n  note: `half` is defined as `fn half(x: float) -> float`\n  hint: to read a number from text use `int(...)` or `float(...)`\n  backtrace:\n    [0] run        at test.rhom:2:16\n    [1] top level  at test.rhom:3:1");
        reports(&mut wrong, "fn root(x) { sqrt(x) }\nroot(none)", "error: `sqrt` needs a number or a vector, but it was given none\n  at test.rhom:1:14\n  1 | fn root(x) { sqrt(x) }\n    |              ^\n  backtrace:\n    [0] root       at test.rhom:1:14\n    [1] top level  at test.rhom:2:1");
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    }

    #[test]
    fn redefinition_is_seen_by_existing_callers() {
        let (_turn, image) = image();
        image.eval("fn speed() { 1 }\nfn step(x) { x + speed() }", "t").unwrap();
        assert_eq!(result(&image, "step(10)"), "11");
        image.eval("fn speed() { 5 }", "t").unwrap();
        assert_eq!(result(&image, "step(10)"), "15");
    }

    #[test]
    fn closures() {
        assert_eq!(run("let brighten = fn(k) { fn(c) { c * k } }\nbrighten(1.2)(10)"), "12.0");
        // A captured `var` is shared between the closure and its maker.
        let counter = "fn counter() {\n var n = 0\n let inc = fn() {\n n = n + 1\n n\n }\n inc()\n inc()\n (inc, n)\n}\n";
        assert_eq!(run(&format!("{counter}let (inc, n) = counter()\n(n, inc(), inc())")), "(2, 3, 4)");
        // Two closures over one variable, and a closure inside a closure.
        assert_eq!(
            run("fn pair() {\n var n = 10\n (fn() { n = n + 1 }, fn() { fn() { n } })\n}\nlet (up, get) = pair()\nup()\nup()\nget()()"),
            "12"
        );
        assert_eq!(run("fn twice(f, x) { f(f(x)) }\ntwice(fn(x) { x * 3 }, 2)"), "18");
    }

    #[test]
    fn control_flow() {
        assert_eq!(run("if 1 < 2 { \"yes\" } else { \"no\" }"), "\"yes\"");
        assert_eq!(run("if false { 1 }"), "");
        assert_eq!(run("fn sign(x) { if x < 0 { -1 } else if x == 0 { 0 } else { 1 } }\n(sign(-5), sign(0), sign(9))"), "(-1, 0, 1)");
        // The branches of an `if` may have different types.
        assert_eq!(run("fn f(c) { if c { 1 } else { \"one\" } }\n(f(true), f(false))"), "(1, \"one\")");
        assert_eq!(run("fn sum(n) {\n var i = 0\n var t = 0\n while i < n {\n i = i + 1\n if i % 2 == 0 { continue }\n t = t + i\n }\n t\n}\nsum(10)"), "25");
        assert_eq!(run("fn first_square_over(n) {\n var i = 0\n loop {\n i = i + 1\n if i * i > n { break i }\n }\n}\nfirst_square_over(50)"), "8");
        assert_eq!(run("fn f(x) {\n if x > 0 { return \"pos\" }\n \"other\"\n}\n(f(1), f(-1))"), "(\"pos\", \"other\")");
        assert_eq!(run("false && undefined_name"), "false");
        assert_eq!(run("true || undefined_name"), "true");
    }

    #[test]
    fn matching() {
        let describe = "fn describe(x) {\n match x {\n none => \"nothing\"\n 0 => \"zero\"\n (a, (b, _)) => a + b\n (a, b) => a * b\n \"hi\" => \"greeting\"\n other => other\n }\n}\n";
        let call = |arg: &str| run(&format!("{describe}describe({arg})"));
        assert_eq!(call("none"), "\"nothing\"");
        assert_eq!(call("0"), "\"zero\"");
        assert_eq!(call("(1, (2, 3))"), "3");
        assert_eq!(call("(4, 5)"), "20");
        assert_eq!(call("\"hi\""), "\"greeting\"");
        assert_eq!(call("7.5"), "7.5");
        assert_eq!(run("fn kind(n: int) -> str { match n { 0 => \"zero\"\n 1 => \"one\"\n _ => \"many\" } }\nkind(1) ++ kind(7)"), "\"onemany\"");
    }

    // Error reports. Students read these, so the whole text is checked.

    #[test]
    fn reports_for_mistakes_in_the_text() {
        let mut wrong = Vec::new();
        reports(&mut wrong, "let total = 3;\n",
            "error: the character `;` has no meaning here\n  at test.rhom:1:14\n  1 | let total = 3;\n    |              ^\n  hint: Rhom has no semicolons: a statement ends at the end of its line");
        reports(&mut wrong, "fn area(r) {\n    r * r\n",
            "error: expected an expression, found end of input\n  at test.rhom:3:1\n  hint: the `{` on line 1 is never closed; add the missing `}`");
        reports(&mut wrong, "def area(r) { r }",
            "error: expected end of line, found `area`\n  at test.rhom:1:5\n  1 | def area(r) { r }\n    |     ^\n  hint: a function is defined with `fn`: `fn name(a, b) { ... }`");
        reports(&mut wrong, "let x = 3\nif x = 3 { 1 }",
            "error: expected `{`, found `=`\n  at test.rhom:2:6\n  2 | if x = 3 { 1 }\n    |      ^\n  hint: `=` assigns; to compare two values write `==`");
        reports(&mut wrong, "let x = 1\nelse { 2 }",
            "error: expected an expression, found `else`\n  at test.rhom:2:1\n  2 | else { 2 }\n    | ^\n  hint: `else` follows the `}` of an `if`; at the prompt each line runs when it is whole, so there write `} else {` on one line");
        reports(&mut wrong, "let name = \"Ada",
            "error: this string has no closing quote\n  at test.rhom:1:12\n  1 | let name = \"Ada\n    |            ^\n  hint: add `\"` where the text ends; a string cannot continue onto the next line");
        reports(&mut wrong, "let ok = true and false",
            "error: expected end of line, found `and`\n  at test.rhom:1:15\n  1 | let ok = true and false\n    |               ^\n  hint: write `&&` for \"and\"");
        reports(&mut wrong, "let x",
            "error: expected `=`, found end of input\n  at test.rhom:1:6\n  1 | let x\n    |      ^\n  hint: a `let` needs a value: `let x = 0`");
        reports(&mut wrong, "if x > 0:\n  1",
            "error: expected `{`, found `:`\n  at test.rhom:1:9\n  1 | if x > 0:\n    |         ^\n  hint: the body of a block goes between braces: `if x > 0 { ... }`");
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    }

    #[test]
    fn reports_found_when_a_form_is_compiled() {
        let mut wrong = Vec::new();
        reports(&mut wrong, "let count = 3\nfn label() {\n    let n = 3\n    n + \" rays\"\n}",
            "error: `+` is not defined for an int and a str\n  at test.rhom:4:7\n  4 |     n + \" rays\"\n    |       ^\n  hint: to join text use `++`, and turn the other value into text with `str(...)`");
        reports(&mut wrong, "fn f() {\n    let limit = 10\n    limit = 20\n}",
            "error: `limit` was declared with `let`, so its value cannot be changed\n  at test.rhom:3:5\n  3 |     limit = 20\n    |     ^\n  hint: declare it with `var limit = ...` if it needs to change");
        reports(&mut wrong, "var total = 0\ntotl = 5",
            "error: `totl` is not defined, so it cannot be assigned\n  at test.rhom:2:1\n  2 | totl = 5\n    | ^\n  hint: did you mean `total`?");
        reports(&mut wrong, "fn area(r: number) { r }",
            "error: `number` is not a type that Rhom has\n  at test.rhom:1:9\n  1 | fn area(r: number) { r }\n    |         ^\n  hint: did you mean `int`? The types are int, float, bool, str, any, vec2, vec3, vec4, mat2, mat3, mat4, quat, image, arrays such as [float], maps such as [str: int], and the structs you define");
        reports(&mut wrong, "fn area(r: float) -> float { r * r }\narea(\"big\")",
            "error: argument 1 of `area` must be a float, but this is a str\n  at test.rhom:2:6\n  2 | area(\"big\")\n    |      ^\n  hint: to read a number from text use `int(...)` or `float(...)`");
        reports(&mut wrong, "fn f(n: int) -> int {\n    if n { 1 } else { 2 }\n}",
            "error: a condition must be true or false, but this is an int\n  at test.rhom:2:8\n  2 |     if n { 1 } else { 2 }\n    |        ^\n  hint: compare the number with something, for example `n != 0`");
        reports(&mut wrong, "fn f() -> int { \"text\" }",
            "error: the result of `f` must be an int, but this is a str\n  at test.rhom:1:15\n  1 | fn f() -> int { \"text\" }\n    |               ^\n  hint: to read a number from text use `int(...)` or `float(...)`");
        reports(&mut wrong, "break",
            "error: `break` is not inside a loop\n  at test.rhom:1:1\n  1 | break\n    | ^\n  hint: `break` leaves a `while` or a `loop`; to leave a function use `return`");
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    }

    #[test]
    fn reports_for_errors_while_running() {
        let mut wrong = Vec::new();
        reports(&mut wrong, "fn area(r) {\n    3.14159 * r * r\n}\narea(\"two\")",
            "error: `*` is not defined for a float and a str\n  at test.rhom:2:13\n  2 |     3.14159 * r * r\n    |             ^\n  hint: a str is text, not a number; `int(...)` or `float(...)` reads a number from text\n  backtrace:\n    [0] area       at test.rhom:2:13\n    [1] top level  at test.rhom:4:1");
        reports(&mut wrong, "fn normalize(v) { v }\nnormalise(3)",
            "error: `normalise` is not defined\n  at test.rhom:2:1\n  2 | normalise(3)\n    | ^\n  hint: did you mean `normalize`?");
        reports(&mut wrong, "let x = null",
            "error: `null` is not defined\n  at test.rhom:1:9\n  1 | let x = null\n    |         ^\n  hint: the empty value is written `none`");
        reports(&mut wrong, "fn area(r: float) -> float { r * r }\nlet size = \"big\"\nprint(area(size))",
            "error: argument 1 of `area` must be a float, but this is a str\n  at test.rhom:3:12\n  3 | print(area(size))\n    |            ^\n  note: `area` is defined as `fn area(r: float) -> float`\n  hint: to read a number from text use `int(...)` or `float(...)`");
        reports(&mut wrong, "fn area(r: float) -> float { r * r }\nlet f = area\nf(none)",
            "error: parameter `r` of `area` must be a float, but this is none\n  at test.rhom:3:1\n  3 | f(none)\n    | ^\n  note: `area` is defined as `fn area(r: float) -> float`\n  hint: the value is `none`: perhaps a map has no such key, a function ended without giving a value, or an `if` has no `else`");
        reports(&mut wrong, "fn area(w, h) { w * h }\nlet a = area(3)",
            "error: `area` takes 2 arguments, but this call gives it 1\n  at test.rhom:2:9\n  2 | let a = area(3)\n    |         ^\n  note: `area` is defined as `fn area(w, h)`");
        reports(&mut wrong, "let n = 5\nn(2)",
            "error: this is an int, and only a function can be called\n  at test.rhom:2:1\n  2 | n(2)\n    | ^\n  hint: only a function can be followed by `(...)`; check the name before the bracket");
        reports(&mut wrong, "let count = 0\nlet mean = 10 / count",
            "error: an int cannot be divided by zero\n  at test.rhom:2:15\n  2 | let mean = 10 / count\n    |               ^\n  hint: check that the number on the right is not 0 before dividing");
        reports(&mut wrong, "fn check(x) { if x { 1 } else { 2 } }\ncheck(0)",
            "error: a condition must be true or false, but this is an int\n  at test.rhom:1:18\n  1 | fn check(x) { if x { 1 } else { 2 } }\n    |                  ^\n  hint: compare the number with something, for example `n != 0`\n  backtrace:\n    [0] check      at test.rhom:1:18\n    [1] top level  at test.rhom:2:1");
        reports(&mut wrong, "fn name(n) {\n    match n {\n        1 => \"one\"\n    }\n}\nname(3)",
            "error: none of the patterns of this `match` fits the value 3\n  at test.rhom:2:5\n  2 |     match n {\n    |     ^\n  hint: add a last arm `_ => ...` to say what happens for every other value\n  backtrace:\n    [0] name       at test.rhom:2:5\n    [1] top level  at test.rhom:6:1");
        reports(&mut wrong, "let (a, b) = (1, 2, 3)",
            "error: the value (1, 2, 3) does not fit the pattern on the left of `=`\n  at test.rhom:1:1\n  1 | let (a, b) = (1, 2, 3)\n    | ^\n  hint: the pattern and the tuple must have the same number of parts, and any literal in the pattern must be equal");
        reports(&mut wrong, "sqrt(\"nine\")",
            "error: `sqrt` needs a number or a vector, but it was given a str\n  at test.rhom:1:1\n  1 | sqrt(\"nine\")\n    | ^\n  hint: to read a number from text use `int(...)` or `float(...)`");
        reports(&mut wrong, "let label = \"rays: \" ++ 12",
            "error: `++` is not defined for a str and an int\n  at test.rhom:1:22\n  1 | let label = \"rays: \" ++ 12\n    |                      ^\n  hint: `++` joins two strings; turn the other value into text with `str(...)`");
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    }

    #[test]
    fn the_image_survives_errors() {
        let (_turn, image) = image();
        image.eval("fn area(r) {\n 3.14159 * r * r\n}", "t").unwrap();
        assert!(image.eval("area(\"two\")", "t").is_err());
        assert!(image.eval("area(1, 2)", "t").is_err());
        assert!(image.eval("fn broken( {", "t").is_err());
        assert_eq!(result(&image, "area(2)"), "12.56636");
    }

    #[test]
    fn an_interrupt_stops_a_loop_at_a_safe_point() {
        let (_turn, image) = image();
        image.eval("var spins = 0\nfn spin() { while true { spins = spins + 1 } }", "t").unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                // Keep asking until the loop has started and been stopped.
                while result(&image, "spins") == "0" {
                    std::thread::yield_now();
                }
                runtime::interrupt();
            });
            let d = image.eval("spin()", "t").unwrap_err();
            assert!(d.interrupted);
            assert_eq!(image.render(&d), "error: interrupted");
        });
        assert_eq!(result(&image, "spins > 0"), "true");
        // The interrupt is spent: the next evaluation runs normally.
        assert_eq!(result(&image, "1 + 1"), "2");
    }

    #[test]
    fn a_typed_loop_with_no_calls_can_still_be_interrupted() {
        let (_turn, image) = image();
        image.eval("var started = false\nfn spin() {\n started = true\n var i: int = 0\n while true { i = i + 1 }\n}", "t").unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                while result(&image, "started") == "false" {
                    std::thread::yield_now();
                }
                runtime::interrupt();
            });
            assert!(image.eval("spin()", "t").unwrap_err().interrupted);
        });
    }

    /// The end of stage 1 in the plan.
    #[test]
    fn a_function_is_redefined_while_a_loop_that_calls_it_runs() {
        let (_turn, image) = image();
        image.eval("var total = 0\nvar going = true\nfn amount() { 0 }\nfn run() { while going { total = total + amount() } }", "t").unwrap();
        std::thread::scope(|s| {
            let looping = s.spawn(|| image.eval("run()", "t").map(|_| ()));
            assert_eq!(result(&image, "total"), "0");
            image.eval("fn amount() { 1 }", "t").unwrap();
            while result(&image, "total") == "0" {
                std::thread::yield_now();
            }
            image.eval("going = false", "t").unwrap();
            looping.join().unwrap().unwrap();
        });
    }

    const LISTS: &str = "struct Node { value: int, next: any }\nfn build(n) {\n var list = none\n for i in 0..n { list = Node(i, list) }\n list\n}\nfn total(list) {\n var sum = 0\n var at = list\n while at != none {\n  sum = sum + at.value\n  at = at.next\n }\n sum\n}";

    #[test]
    fn the_collector_frees_what_the_program_cannot_reach() {
        let (_turn, image) = image();
        image.eval(LISTS, "t").unwrap();
        // What a name holds is kept, through every kind of object.
        image.eval("let kept = build(1000)\nvar words = []\nfor i in 0..100 { push(words, \"w\" ++ str(i)) }\nlet adders = map([1, 2, 3], fn(k) { fn(x) { x + k } })\nlet shapes = [(vec3(1, 2, 3), \"a\"), (vec3(4, 5, 6), \"b\")]", "t").unwrap();
        // A list that nothing holds is freed: far fewer objects are left than it had.
        assert_eq!(result(&image, "fn waste() {\n total(build(200000))\n}\nwaste()"), "19999900000");
        assert_eq!(result(&image, "gc() < 100000"), "true");
        assert_eq!(result(&image, "(total(kept), words[99], words.len, adders[2](10), shapes[1])"), "(499500, \"w99\", 100, 13, (vec3(4.0, 5.0, 6.0), \"b\"))");
        // Untyped vector maths makes a new vector at every step; the last is still right.
        assert_eq!(result(&image, "fn churn(n) {\n var v = vec3(0, 0, 0)\n for i in 0..n { v = v + vec3(1, 2, 3) * 0.5 }\n v\n}\nchurn(200000)"), "vec3(100000.0, 200000.0, 300000.0)");
        // A value is kept while the function that made it runs, whatever else is collected.
        assert_eq!(
            result(&image, "fn busy() {\n let mine = build(50)\n let label = \"sum \" ++ str(7)\n var i = 0\n while i < 20 {\n  build(1000)\n  gc()\n  i = i + 1\n }\n (total(mine), label)\n}\nbusy()"),
            "(1225, \"sum 7\")"
        );
        // A captured variable, and an item that its array lets go of while the loop still has it.
        assert_eq!(result(&image, "fn counter() {\n var n = 0\n fn() {\n  n = n + 1\n  gc()\n  \"count \" ++ str(n)\n }\n}\nlet next = counter()\nnext()\nnext()"), "\"count 2\"");
        assert_eq!(result(&image, "fn swap(xs) {\n var seen = \"\"\n for x in xs {\n  xs[0] = \"gone\"\n  gc()\n  seen = seen ++ x\n }\n seen ++ xs[0]\n}\nswap([\"a\" ++ \"b\"])"), "\"abgone\"");
        // Redefining a name lets go of what it held.
        image.eval("var big = build(150000)", "t").unwrap();
        assert_eq!(result(&image, "gc() > 150000"), "true");
        image.eval("big = none", "t").unwrap();
        assert_eq!(result(&image, "gc() < 100000"), "true");
        assert_eq!(result(&image, "total(kept)"), "499500");
    }

    #[test]
    fn threads_channels_and_locks() {
        let (_turn, image) = image();
        image.eval("fn fib(n: int) -> int { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }", "t").unwrap();
        assert_eq!(result(&image, "let worker = spawn(fn() { fib(20) })\n(join(worker), join(worker), str(worker))"), "(6765, 6765, \"<thread>\")");
        // A channel carries values, in order, from one thread to another.
        let relay = "let ch = channel()\nlet producer = spawn(fn() {\n for i in 0..5 { send(ch, \"job \" ++ str(i)) }\n send(ch, none)\n})\nvar got = []\nloop {\n let item = recv(ch)\n if item == none { break }\n push(got, item)\n}\njoin(producer)\ngot";
        assert_eq!(result(&image, relay), "[\"job 0\", \"job 1\", \"job 2\", \"job 3\", \"job 4\"]");
        // A lock makes a change that several threads want to make happen one at a time.
        assert_eq!(result(&image, "fn count(n) {\n let m = mutex()\n var hits = 0\n parallel_for(0, n, fn(i) { lock(m, fn() { hits = hits + 1 }) })\n hits\n}\ncount(2000)"), "2000");
        assert_eq!(result(&image, "let m2 = mutex()\nlock(m2, fn() { \"held\" })"), "\"held\"");
        // The parallel loops: every index once, and results in the order of the array.
        assert_eq!(result(&image, "let img = image(32, 16)\nparallel_for(0, 16, fn(y) { for x in 0..32 { img[x, y] = vec3(x, y, 0) } })\n(img[31, 15], img[0, 7])"), "(vec4(31.0, 15.0, 0.0, 1.0), vec4(0.0, 7.0, 0.0, 1.0))");
        assert_eq!(result(&image, "parallel_for(5, 5, fn(i) { missing(i) })"), "");
        assert_eq!(result(&image, "pmap([10, 11, 12, 13, 14, 15, 16, 17, 18, 19], fib) == map([10, 11, 12, 13, 14, 15, 16, 17, 18, 19], fib)"), "true");
        assert_eq!(result(&image, "(pmap([1, 2, 3], fn(x) { vec2(x, x) * 2 }), pmap([], fib), pmap([\"a\", \"b\"], fn(s) { s ++ \"!\" }))"), "([vec2(2.0, 2.0), vec2(4.0, 4.0), vec2(6.0, 6.0)], [], [\"a!\", \"b!\"])");
        // Threads that make garbage while another collects.
        image.eval(LISTS, "t").unwrap();
        assert_eq!(result(&image, "let sums = pmap([1, 2, 3, 4, 5, 6, 7, 8], fn(k) {\n var sum = 0\n for round in 0..20 {\n  sum = sum + total(build(500 * k))\n  if round % 5 == 0 { gc() }\n }\n sum\n})\nsums[0] * 64 > 0 && sums[7] == 20 * (4000 * 3999 / 2)"), "true");
        assert_eq!(result(&image, "let t0 = clock()\nsleep(0.02)\nclock() - t0 >= 0.02"), "true");
    }

    #[test]
    fn reports_for_threads() {
        let mut wrong = Vec::new();
        for (src, expected) in [
            ("spawn(5)", "error: `spawn` needs a function to run, but it was given an int\n  at test.rhom:1:1\n  1 | spawn(5)\n    | ^\n  hint: give the work as a function: `spawn(fn() { render(scene) })`"),
            ("join(\"x\")", "error: `join` needs a thread, which `spawn` gives, but it was given a str\n  at test.rhom:1:1\n  1 | join(\"x\")\n    | ^\n  hint: keep what `spawn` gives: `let worker = spawn(f)`, then `join(worker)`"),
            ("send(1, 2)", "error: `send` needs a channel, but it was given an int\n  at test.rhom:1:1\n  1 | send(1, 2)\n    | ^\n  hint: make one with `let ch = channel()`; then `send(ch, value)` in one thread and `recv(ch)` in another"),
            ("let m = mutex()\nlock(m, 5)", "error: `lock` needs a function to run while it holds the mutex, but it was given an int\n  at test.rhom:2:1\n  2 | lock(m, 5)\n    | ^\n  hint: make a lock with `let m = mutex()`, then `lock(m, fn() { ... })` runs the function while no other thread holds `m`"),
            ("let m = mutex()\nlock(m, fn() { lock(m, fn() { 1 }) })", "error: this thread already holds the mutex, so it would wait for itself for ever\n  at test.rhom:2:16\n  2 | lock(m, fn() { lock(m, fn() { 1 }) })\n    |                ^\n  hint: a function run by `lock` must not lock the same mutex again\n  backtrace:\n    [0] this function  at test.rhom:2:16\n    [1] top level      at test.rhom:2:1"),
            ("parallel_for(0, 2.5, fn(i) { i })", "error: `parallel_for` needs two ints, where to start and where to stop, but it was given a float\n  at test.rhom:1:1\n  1 | parallel_for(0, 2.5, fn(i) { i })\n    | ^\n  hint: `parallel_for(0, n, fn(i) { ... })` calls the function with each int from 0 up to but not including n"),
            ("fn work(i) {\n    if i == 7 { [1, 2][i] } else { i }\n}\nfn main() { parallel_for(0, 100, work) }\nmain()", "error: index 7 is out of range for an array of length 2\n  at test.rhom:2:17\n  2 |     if i == 7 { [1, 2][i] } else { i }\n    |                 ^\n  hint: the indices of this array go from 0 to 1\n  backtrace:\n    [0] work       at test.rhom:2:17\n    [1] main       at test.rhom:4:13\n    [2] top level  at test.rhom:5:1"),
            ("fn half(x) { 10 / x }\nlet t = spawn(fn() { half(0) })\nprint(join(t))", "error: the thread stopped with an error: an int cannot be divided by zero\n  at test.rhom:1:17\n  1 | fn half(x) { 10 / x }\n    |                 ^\n  hint: check that the number on the right is not 0 before dividing\n  backtrace:\n    [0] half           at test.rhom:1:17\n    [1] this function  at test.rhom:2:22\n    [2] top level      at test.rhom:3:7"),
            ("pmap(3, fn(x) { x })", "error: `pmap` needs an array, but it was given an int\n  at test.rhom:1:1\n  1 | pmap(3, fn(x) { x })\n    | ^"),
        ] {
            reports(&mut wrong, src, expected);
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    const C: &str = "extern fn strlen(s: cstr) -> u64\nextern fn abs(n: i32) -> i32\nextern fn sqrt(x: f64) -> f64\nextern fn powf(x: f32, y: f32) -> f32\nextern fn toupper(c: i32) -> i32\nextern fn isalpha(c: i32) -> bool\nextern fn getenv(name: cstr) -> cstr\nextern fn memset(p: ptr<void>, byte: i32, n: u64) -> ptr<void>\nextern fn qsort(base: ptr<void>, count: u64, size: u64,\n                compare: fn(a: ptr<i32>, b: ptr<i32>) -> i32)";

    #[test]
    fn c_functions_pointers_and_callbacks() {
        let (_turn, image) = image();
        assert_eq!(result(&image, C), "qsort");
        // Each C type is converted on the way in and on the way out.
        assert_eq!(result(&image, "(strlen(\"hello\"), abs(-7), sqrt(16.0), powf(2, 10), toupper(97), isalpha(65), isalpha(49))"), "(5, 7, 4.0, 1024.0, 65, true, false)");
        // An int wider than the C type is cut to it, as C would.
        assert_eq!(result(&image, "abs(4294967295)"), "1");
        assert_eq!(result(&image, "(getenv(\"PATH\") != none, getenv(\"RHOM_NO_SUCH_VARIABLE\"))"), "(true, none)");
        // A C function is a function like any other.
        assert_eq!(result(&image, "(map([-1, -2], abs), str(abs), 3.abs())"), "([1, 2], \"<fn abs>\", 3)");
        assert_eq!(image.describe("main", "abs").unwrap().signature.as_deref(), Some("fn abs(n: int) -> int"));
        // Memory that C and Rhom share.
        assert_eq!(result(&image, "let p = alloc(16)\nwrite_i32(p, 0, 7)\nwrite_i32(p, 1, -2)\nwrite_f32(offset(p, 8), 0, 1.5)\nwrite_u8(p, 15, 255)\n(read_i32(p, 0), read_i32(p, 1), read_f32(p, 2), read_u8(p, 15), read_i64(p, 0), p == none, p != none)"), "(7, -2, 1.5, 255, -8589934585, false, true)");
        assert_eq!(result(&image, "memset(p, 65, 3)\nwrite_u8(p, 3, 0)\nlet text = read_str(p)\nfree(p)\ntext"), "\"AAA\"");
        // C calls a Rhom function: here to compare the ints that it sorts.
        let sort = "fn sorted(values) {\n let n = values.len\n let p = alloc(n * 4)\n for i in 0..n { write_i32(p, i, values[i]) }\n var calls = 0\n qsort(p, n, 4, fn(a, b) {\n  calls = calls + 1\n  gc()\n  read_i32(a, 0) - read_i32(b, 0)\n })\n var out = []\n for i in 0..n { push(out, read_i32(p, i)) }\n free(p)\n (out, calls > 0)\n}\nsorted([5, -3, 9, 0, 2, -8])";
        assert_eq!(result(&image, sort), "([-8, -3, 0, 2, 5, 9], true)");
        // The elements of an array, an image, a vector or a matrix have an address.
        assert_eq!(result(&image, "let fs = [1.5, 2.5]\n(fs.ptr != none, fs.bytes, read_f64(fs, 1), read_f64(fs.ptr, 0))"), "(true, 16, 2.5, 1.5)");
        assert_eq!(result(&image, "fn third(v: vec3) -> float { read_f32(v.ptr, 2) }\n(third(vec3(1, 2, 3)), vec3(1, 2, 3).bytes, mat4().bytes, read_f32(mat4(), 5))"), "(3.0, 12, 64, 1.0)");
        assert_eq!(result(&image, "let img = image(2, 2)\nmemset(img, 0, img.bytes)\n(img[1, 1], img.bytes)"), "(vec4(0.0, 0.0, 0.0, 0.0), 64)");
        assert_eq!(result(&image, "(str(alloc(0)) != \"<ptr null>\", read_ptr(alloc(8), 0), read_ptr(alloc(8), 0) == none)"), "(true, <ptr null>, true)");
    }

    /// The C functions of tests/structs.c, built with the machine's C compiler.
    fn struct_library() -> Option<String> {
        static BUILT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        BUILT
            .get_or_init(|| {
                let out = std::env::temp_dir().join(format!("rhom_structs_{}.dylib", std::process::id()));
                let source = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/structs.c");
                let built = std::process::Command::new("cc").args(["-shared", "-fPIC", "-o"]).arg(&out).arg(source).status();
                matches!(built, Ok(status) if status.success()).then(|| out.to_string_lossy().into_owned())
            })
            .clone()
    }

    #[test]
    fn structs_go_to_c_and_come_back() {
        let Some(library) = struct_library() else {
            eprintln!("skipped: no C compiler `cc` to build tests/structs.c");
            return;
        };
        let (_turn, image) = image();
        image.eval(&format!("lib t = {library:?}\n{}", include_str!("../tests/structs.rhom")), "structs.rhom").unwrap();
        let is = |src: &str, expected: &str| assert_eq!(result(&image, src), expected, "{src}");
        // The layout is C's: sizes, alignment and padding.
        is("(size_of(Small), size_of(Mid), size_of(Big), size_of(V3), size_of(D4), size_of(Mix), size_of(Pad), size_of(Nest), size_of(List), size_of(Color))", "(8, 16, 32, 12, 32, 12, 16, 24, 24, 4)");
        // In registers for ints, in float registers, and through memory, in and out.
        is("(small_sum(Small(3, 4)), small_make(5, -6))", "(7, Small(5, -6))");
        is("(mid_sum(Mid(3, 0.5)), mid_make(7, 1.25))", "(3.5, Mid(7, 1.25))");
        is("(big_sum(Big(1, 2, 3, 0.5)), big_make(10))", "(6.5, Big(10, 20, 30, 5.0))");
        is("(v3_sum(V3(1, 2, 3.5)), v3_scale(V3(1, 2, 3), 2))", "(6.5, V3(2.0, 4.0, 6.0))");
        is("(d4_sum(D4(1, 2, 3, 4.5)), d4_make(1))", "(10.5, D4(1.0, 2.0, 3.0, 4.0))");
        is("(mix_sum(Mix(1.5, 2.5, 3)), mix_make(1.5, 9))", "(7.0, Mix(1.5, 3.0, 9))");
        is("(pad_sum(Pad(200, -300, 7, 1.5)), pad_make())", "(-91.5, Pad(200, -300, 7, 1.5))");
        is("(color_pack(Color(1, 2, 3, 4)), color_make(250))", "(67305985, Color(250, 251, 252, 255))");
        // A struct and a vector inside a struct.
        is("(nest_sum(Nest(Small(1, 2), vec3(3, 4, 5), true)), nest_make())", "(115.0, Nest(Small(1, 2), vec3(3.0, 4.0, 5.0), true))");
        // After the registers are used up, structs go on the stack.
        is("many(1, 2, 3, 4, 5, 6, 7, Mid(8, 0.5), Small(9, 10), V3(1, 2, 3), Big(100, 0, 0, 0.25))", "161.75");
        is("floats9(1, 2, 3, 4, 5, 6, V3(1, 2, 3), D4(1, 2, 3, 4), V3(10, 20, 30))", "97.0");
        // A field that points: text, and an array of structs. By value and by pointer.
        is("let items = [Small(2, 3), Small(4, 5)]\n(list_sum(List(\"abc\", items, 2)), list_sum_p(List(\"abcd\", items, 2)), list_sum(List(\"x\", none, 0)))", "(29, 30, 1)");
        // Where C wants a pointer to structs: an array of them, one of them, or memory.
        is("(smalls(items, 2), smalls(Small(9, 1), 1), smalls(none, 0))", "(-2, 8, 0)");
        is("let p = alloc(size_of(Small) * 2)\nsmall_out(p)\nwrite_struct(p, 1, Small(7, 8))\nlet got = (read_struct(p, Small, 0), read_struct(p, Small, 1), smalls(p, 2))\nfree(p)\ngot", "(Small(41, 42), Small(7, 8), -2)");
        is("let q = pack(items)\nlet got = (smalls(q, 2), read_struct(q, Small, 1))\nfree(q)\ngot", "(-2, Small(4, 5))");
        is("let l = pack(List(\"hello\", items, 2))\nlet got = (list_sum_p(l), read_struct(l, List, 0).name, read_struct(l, List, 0).count)\nfree(l)\ngot", "(31, \"hello\", 2)");
        // C calls a Rhom function with structs, and gets one back.
        is("cb_small(fn(s, k) { s.a * k + s.b }, 4)", "45");
        is("cb_small_ret(fn(k) { gc()\n Small(k, k * k) })", "Small(7, 49)");
        is("cb_v3(fn(v, b) { V3(v.x + b.a, v.y + b.b, v.z + b.d) })", "36.5");
        is("cb_big(fn(m) { Big(m.a, 1, 2, m.b) })", "10.5");
        is("cb_mix(fn(m, p) { Mix(m.x + p.a, m.y + p.d, m.n + p.b) })", "14.5");
        // The packed bytes of a call are freed like any other value.
        is("for i in 0..30000 { small_sum(Small(i, 1))\n smalls(items, 2) }\ngc() < 40000", "true");
        // A field with a C type is an int or a float in Rhom, and is shown as it was written.
        assert_eq!(image.describe("main", "Pad").unwrap().signature.as_deref(), Some("struct Pad { a: u8, b: i16, c: u8, d: float }"));
        assert_eq!(image.describe("main", "List").unwrap().signature.as_deref(), Some("struct List { name: cstr, items: ptr<Small>, count: u64 }"));
        assert_eq!(image.describe("main", "small_sum").unwrap().signature.as_deref(), Some("fn small_sum(s: Small) -> int"));
    }

    #[test]
    fn reports_for_c_structs() {
        let mut wrong = Vec::new();
        let small = "struct Small { a: i32, b: i32 }\nstruct Other { a: i32 }\nstruct List { name: cstr, items: ptr<Small>, count: u64 }\nextern fn ffs(s: Small) -> i32\nextern fn labs(s: ptr<Small>) -> i64\nextern fn llabs(l: List) -> i64\n";
        for (src, expected) in [
            ("ffs(3)", "error: argument 1 of `ffs` must be a Small, but this is an int\n  at test.rhom:7:5\n  7 | ffs(3)\n    |     ^\n  hint: make one with `Small(...)`"),
            ("ffs(Other(1))", "error: argument 1 of `ffs` must be a Small, but this is an Other\n  at test.rhom:7:5\n  7 | ffs(Other(1))\n    |     ^\n  hint: make one with `Small(...)`"),
            ("labs(Other(1))", "error: parameter `s` of `labs` points at `Small`, but this is an Other\n  at test.rhom:7:1\n  7 | labs(Other(1))\n    | ^\n  hint: give a ptr, `none`, that struct, or an array of them"),
            ("labs([Small(1, 2), Other(3)])", "error: parameter `s` of `labs` cannot go to C: element 1 of the array is an Other, but the others are `Small`\n  at test.rhom:7:1\n  7 | labs([Small(1, 2), Other(3)])\n    | ^\n  hint: C reads an array of structs as one struct after another, all of the same kind"),
            ("llabs(List(3, none, 0))", "error: parameter `l` of `llabs` cannot go to C: field `name` of `List` is declared `cstr`, so it must be a str, or `none` for no text, but it is an int\n  at test.rhom:7:1\n  7 | llabs(List(3, none, 0))\n    | ^"),
            ("llabs(List(\"a\", \"b\", 0))", "error: parameter `l` of `llabs` cannot go to C: field `items` of `List` is declared `ptr<Small>`, so it must be a ptr, `none`, a struct, an array, an image, a vector or a matrix, but it is a str\n  at test.rhom:7:1\n  7 | llabs(List(\"a\", \"b\", 0))\n    | ^"),
            ("Small(1.5, 2)", "error: field `a` of `Small` must be an int, but this is a float\n  at test.rhom:7:7\n  7 | Small(1.5, 2)\n    |       ^\n  hint: a float is not turned into an int automatically; `int(...)` drops the part after the point"),
            ("struct Named { name: str, n: i32 }\nextern fn atoi(s: Named) -> i32", "error: `Named` has no C layout, because its field `name` is a str, so C cannot take it\n  at test.rhom:8:16\n  8 | extern fn atoi(s: Named) -> i32\n    |                ^\n  hint: give every field a C type: i8 to i64, u8 to u64, f32, f64, int, float, bool, a vector or matrix, cstr, ptr<T>, or a struct made the same way"),
            ("struct Loose { x, n: i32 }\nsize_of(Loose)", "error: `Loose` has no C layout, because its field `x` has no type\n  at test.rhom:8:1\n  8 | size_of(Loose)\n    | ^\n  hint: give every field a C type: i8 to i64, u8 to u64, f32, f64, int, float, bool, a vector or matrix, cstr, ptr<T>, or a struct made the same way"),
            ("struct Empty {}\nsize_of(Empty)", "error: `Empty` has no fields, and C has no struct without fields\n  at test.rhom:8:1\n  8 | size_of(Empty)\n    | ^\n  hint: give the struct at least one field"),
            ("size_of(3)", "error: `size_of` needs the name of a struct, but it was given an int\n  at test.rhom:7:1\n  7 | size_of(3)\n    | ^\n  hint: give the struct's name, as in `size_of(Rect)`"),
            ("pack(3)", "error: `pack` needs a struct or an array of structs, but it was given an int\n  at test.rhom:7:1\n  7 | pack(3)\n    | ^\n  hint: for an array of numbers use `.ptr`; for other memory use `alloc`"),
            ("read_struct(none, Small, 0)", "error: `read_struct` needs a ptr, but it was given none\n  at test.rhom:7:1\n  7 | read_struct(none, Small, 0)\n    | ^\n  hint: a ptr comes from a C function or from `alloc`"),
            ("write_struct(alloc(64), 0, List(\"a\", none, 0))", "error: `write_struct` cannot store this `List`: one of its fields holds a str, a struct or an array of structs, which would need memory of its own\n  at test.rhom:7:1\n  7 | write_struct(alloc(64), 0, List(\"a\", none, 0))\n    | ^\n  hint: `pack` the value the field points at, store that ptr in the field, and `free` it when C is done with it"),
            ("fn f(x: i32) { x }", "error: `i32` is a type for an `extern fn` or a field of a struct only\n  at test.rhom:7:6\n  7 | fn f(x: i32) { x }\n    |      ^\n  hint: here write `int`: Rhom has one kind of int, and `i32` says how C stores it"),
            ("fn f(x: f32) { x }", "error: `f32` is a type for an `extern fn` or a field of a struct only\n  at test.rhom:7:6\n  7 | fn f(x: f32) { x }\n    |      ^\n  hint: here write `float`: Rhom has one kind of float, and `f32` says how C stores it"),
            ("extern fn sqrtf(v: vec3) -> f32", "error: `vec3` cannot be passed to C by itself yet\n  at test.rhom:7:17\n  7 | extern fn sqrtf(v: vec3) -> f32\n    |                 ^\n  hint: declare the parameter `ptr<f32>` and give the vector or matrix: C then gets the address of its floats; or put it in a struct"),
            ("pub extern ffs(n: i32) -> i32", "error: expected `fn`, `macro`, `struct`, `enum`, `let`, `var` or `extern fn`, found `extern`\n  at test.rhom:7:5\n  7 | pub extern ffs(n: i32) -> i32\n    |     ^\n  hint: `pub` goes before a definition, to let other modules use it: `pub fn area(r) { ... }`"),
        ] {
            reports(&mut wrong, &format!("{small}{src}"), expected);
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
    }

    #[test]
    fn reports_for_c() {
        let mut wrong = Vec::new();
        // Where a library was looked for depends on the machine, so only the start is checked.
        let missing = report("lib nothing = \"no_such_library\"");
        assert!(missing.starts_with("error: the library \"no_such_library\" was not found\n  at test.rhom:1:1\n") && missing.contains("hint: looked for ") && missing.contains("RHOM_LIBRARY_PATH"), "{missing}");
        for (src, expected) in [
            ("lib m \"libm\"", "error: expected `=`, found a string\n  at test.rhom:1:7\n  1 | lib m \"libm\"\n    |       ^\n  hint: a library is opened with `lib sdl = \"SDL3\"`: a name for it, then the library's name or path"),
            ("extern fn no_such_function_xyz(a: i32) -> i32", "error: there is no C function `no_such_function_xyz` in this program or the libraries it has opened\n  at test.rhom:1:1\n  1 | extern fn no_such_function_xyz(a: i32) -> i32\n    | ^\n  hint: name the library that has it: `extern fn name(...) from library`, after `lib library = \"...\"`"),
            ("extern fn abs(n) -> i32", "error: parameter `n` of a C function needs a type\n  at test.rhom:1:15\n  1 | extern fn abs(n) -> i32\n    |               ^\n  hint: write `n: i32`; the types C takes are i8, i16, i32, i64, u8, u16, u32, u64, f32, f64, int (i64), float (f64), bool, cstr, ptr<T>, a struct whose fields have C types, and `fn(...) -> ...` for a function that C calls"),
            ("extern fn abs(n: vec3) -> i32", "error: `vec3` cannot be passed to C by itself yet\n  at test.rhom:1:15\n  1 | extern fn abs(n: vec3) -> i32\n    |               ^\n  hint: declare the parameter `ptr<f32>` and give the vector or matrix: C then gets the address of its floats; or put it in a struct"),
            ("extern fn abs(n: i32) -> i32 from m", "error: no library is called `m` here\n  at test.rhom:1:35\n  1 | extern fn abs(n: i32) -> i32 from m\n    |                                   ^\n  hint: open it first, on a line above: `lib m = \"m\"`"),
            ("extern fn abs(n: i32) -> i32 { n }", "error: expected the end of the line, found `{`\n  at test.rhom:1:30\n  1 | extern fn abs(n: i32) -> i32 { n }\n    |                              ^\n  hint: an `extern fn` has no body: the function is in the C library"),
            ("extern fn abs(n: i32) -> i32\nfn main() { abs(\"seven\") }\nmain()", "error: argument 1 of `abs` must be an int, but this is a str\n  at test.rhom:2:17\n  2 | fn main() { abs(\"seven\") }\n    |                 ^\n  hint: to read a number from text use `int(...)` or `float(...)`"),
            ("extern fn strlen(s: cstr) -> u64\nfn main() { strlen(5) }\nmain()", "error: parameter `s` of `strlen` must be a str, but this is an int\n  at test.rhom:2:13\n  2 | fn main() { strlen(5) }\n    |             ^\n  hint: C reads the text up to its end; `none` gives it a null pointer\n  backtrace:\n    [0] main       at test.rhom:2:13\n    [1] top level  at test.rhom:3:1"),
            ("extern fn memset(p: ptr<void>, byte: i32, n: u64) -> ptr<void>\nmemset(\"text\", 0, 1)", "error: parameter `p` of `memset` must be a ptr, but this is a str\n  at test.rhom:2:1\n  2 | memset(\"text\", 0, 1)\n    | ^\n  hint: a ptr comes from a C function, from `alloc`, or from an array, image, vector or matrix, which give the address of their elements; a struct with C types is copied for the call; `none` is the null pointer"),
            ("extern fn qsort(base: ptr<void>, count: u64, size: u64, compare: fn(ptr<i32>, ptr<i32>) -> i32)\nqsort(alloc(8), 2, 4, fn(a) { 0 })", "error: C calls parameter `compare` of `qsort` with 2 arguments, but this function takes 1\n  at test.rhom:2:1\n  2 | qsort(alloc(8), 2, 4, fn(a) { 0 })\n    | ^\n  hint: give a function with one parameter for each argument that C passes"),
            ("extern fn qsort(base: ptr<void>, count: u64, size: u64, compare: fn(ptr<i32>, ptr<i32>) -> i32)\nqsort(alloc(8), 2, 4, 7)", "error: parameter `compare` of `qsort` must be a function for C to call, but this is an int\n  at test.rhom:2:1\n  2 | qsort(alloc(8), 2, 4, 7)\n    | ^\n  hint: give a function, as in `fn(window, key) { ... }`, or `none` for no function"),
            ("read_i32(none, 0)", "error: `read_i32` needs a ptr, but it was given none\n  at test.rhom:1:1\n  1 | read_i32(none, 0)\n    | ^\n  hint: a ptr comes from a C function or from `alloc`"),
            ("read_i32(read_ptr(alloc(8), 0), 0)", "error: `read_i32` was given the null pointer, which points at nothing\n  at test.rhom:1:1\n  1 | read_i32(read_ptr(alloc(8), 0), 0)\n    | ^\n  hint: a C function gives the null pointer when it fails; check for it with `p == none`"),
            ("write_i32(alloc(4), 0, 1.5)", "error: `write_i32` cannot store a float as i32\n  at test.rhom:1:1\n  1 | write_i32(alloc(4), 0, 1.5)\n    | ^"),
            ("free(3)", "error: `free` needs a ptr that `alloc` gave, but it was given an int\n  at test.rhom:1:1\n  1 | free(3)\n    | ^\n  hint: only memory from `alloc` is freed by hand; Rhom frees its own values by itself"),
            ("fn f() { extern fn abs(n: i32) -> i32 }", "error: an `extern fn` can only be at the top level of a file, not inside a function or a block\n  at test.rhom:1:10\n  1 | fn f() { extern fn abs(n: i32) -> i32 }\n    |          ^\n  hint: declare the C function at the top of the file"),
            ("fn f(p: ptr<void>) { p }", "error: `ptr<void>` is a type for an `extern fn` or a field of a struct only\n  at test.rhom:1:6\n  1 | fn f(p: ptr<void>) { p }\n    |      ^\n  hint: in a Rhom function leave the parameter without a type: a ptr or a function is passed as it is"),
        ] {
            reports(&mut wrong, src, expected);
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn names_and_descriptions() {
        let (_turn, image) = image();
        image.eval("/// The area of a circle.\nfn area(r: float) -> float {\n 3 * r * r\n}\nlet arc = 2\nfn greeting() {\n \"hello\"\n 1\n}", "t").unwrap();
        assert_eq!(image.names("main", "ar"), ["arc", "area", "args"]);
        let d = image.describe("main", "area").unwrap();
        assert_eq!((d.kind, d.value.as_str()), ("fn", "<fn area>"));
        assert_eq!(d.signature.as_deref(), Some("fn area(r: float) -> float"));
        assert_eq!(d.doc.as_deref(), Some("The area of a circle."));
        // A string at the start of a body is only a value.
        assert_eq!(image.describe("main", "greeting").unwrap().doc, None);
        assert_eq!(image.describe("main", "arc").unwrap().value, "2");
        assert_eq!(image.describe("main", "sin").unwrap().signature.as_deref(), Some("fn sin(angle)"));
        assert!(image.describe("main", "PI").unwrap().doc.is_some());
        assert!(image.describe("main", "missing").is_none());
        // `///` lines document the definition after them, and each field of a struct.
        image.eval("/// A point.\n/// In pixels.\nstruct P {\n /// across\n x: int,\n y: int // not a doc\n //// nor this\n /// down\n z: int = 0\n}\n/// Twice n.\npub fn twice(n: int) -> int { 2 * n }\n/// Over a line.\nfn both(n) {\n n\n}", "t").unwrap();
        assert_eq!(image.describe("main", "P").unwrap().doc.as_deref(), Some("A point.\nIn pixels.\n\nx: across\nz: down"));
        assert_eq!(image.describe("main", "twice").unwrap().doc.as_deref(), Some("Twice n."));
        assert_eq!(image.describe("main", "both").unwrap().doc.as_deref(), Some("Over a line."));
    }
}
