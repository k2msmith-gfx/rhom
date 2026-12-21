//! The live image: the JIT, the modules and their names, and evaluation of forms.
//!
//! An image is shared between threads. Compiling a form takes the image's
//! lock; running it does not, so a form can be compiled and a function
//! redefined while another thread is inside a long-running call.

use crate::ast::{Expr, ExprKind, Pattern};
use crate::codegen::{is_operator, Codegen, Globals, PRELUDE};
use crate::diag::{from_another_language, nearest, Diagnostic, Pos};
use crate::jit::Jit;
use crate::parser::parse;
use crate::runtime::{self, take_error, LiveFrame, LiveLocal, Operators, Raised};
use crate::types::{Case, Generic, GenericState, Ty};
use crate::value::{Code, Value, ERROR, NONE, VARIADIC};
use inkwell::context::{Context, ContextRef};
use llvm_sys::orc2::{LLVMOrcCreateNewThreadSafeContextFromLLVMContext, LLVMOrcDisposeThreadSafeContext};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub struct Image {
    jit: Jit,
    state: Mutex<State>,
    /// The operators, which are functions of the prelude. The runtime finds
    /// a program's definitions for its structs here.
    operators: &'static Operators,
    /// Compile functions so that the break prompt can show their locals.
    locals: bool,
}

struct State {
    globals: Globals,
    next_form: u32,
    /// Every source text evaluated, with its name, so that an error can show the line it is on.
    /// A text's id is its index plus one.
    sources: Vec<(String, String)>,
    /// The directory in which the file of a module is looked for.
    root: PathBuf,
}

/// What `describe` reports about a name.
pub struct Description {
    pub kind: &'static str,
    pub value: String,
    pub signature: Option<String>,
    pub doc: Option<String>,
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

/// The names a top-level form defines.
fn defined_names(form: &Expr) -> Vec<String> {
    fn bound(pattern: &Pattern, out: &mut Vec<String>) {
        match pattern {
            Pattern::Bind(name) => out.push(name.clone()),
            Pattern::Tuple(parts) => parts.iter().for_each(|p| bound(p, out)),
            Pattern::Wildcard | Pattern::Literal(_) => {}
        }
    }
    let mut names = Vec::new();
    match &bare(form).kind {
        ExprKind::Fn(def) => names.extend(def.name.clone()),
        ExprKind::Struct(decl) => names.push(decl.name.clone()),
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
        let mut globals = Globals::default();
        let function = |name: &str, global, operator| leak(Generic { name: name.to_string(), global, operator, state: Mutex::new(GenericState { cases: Vec::new(), stamp: 0 }) });
        for b in runtime::builtins() {
            let info = globals.info(PRELUDE, b.name);
            (info.declared, info.public) = (true, true);
            info.global.set(b.value);
            let generic = function(b.name, info.global, false);
            let variadic = b.arity == VARIADIC;
            let cell = runtime::Global::new(b.name);
            cell.set(b.value);
            generic.state().cases.push(leak(Case {
                owner: generic,
                params: vec![Ty::Any; if variadic { 0 } else { b.arity as usize }],
                variadic,
                ret: Ty::Any,
                heading: b.heading.to_string(),
                doc: Some(b.doc.to_string()),
                cell,
                signature: 0,
                predicted: (1, 0),
            }));
            info.generic = Some(generic);
        }
        // An operator has no cases until a program defines one for a struct.
        let mut operators = Operators::new();
        for op in runtime::BINARY_OPS.iter().chain(&["!", "[]", "[]="]) {
            let info = globals.info(PRELUDE, op);
            (info.declared, info.public) = (true, true);
            let generic = function(op, info.global, true);
            let stamp = runtime::fresh_stamp();
            generic.state().stamp = stamp;
            info.global.set(runtime::dispatcher(generic, Vec::new(), stamp));
            info.generic = Some(generic);
            operators.insert(op.to_string(), generic);
        }
        for (name, value, _) in runtime::CONSTANTS {
            let info = globals.info(PRELUDE, name);
            (info.declared, info.public) = (true, true);
            info.global.set(Value::float(*value));
        }
        let root = std::env::current_dir().unwrap_or_default();
        let state = State { globals, next_form: 0, sources: Vec::new(), root };
        Ok(Image { jit: Jit::new()?, state: Mutex::new(state), operators: leak(operators), locals })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        // The state stays consistent if a thread panics while holding it.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    // Looking at the image

    /// The current value of a name as written in a module, if it has been defined.
    fn global(&self, module: &str, name: &str) -> Option<Value> {
        let state = self.state();
        let home = state.globals.home_of(module, name);
        state.globals.get(&home, name)?.global.get()
    }

    pub fn is_defined(&self, module: &str, name: &str) -> bool {
        self.global(module, name).is_some()
    }

    /// The names that can be written in a module and start with `prefix`, sorted.
    pub fn names(&self, module: &str, prefix: &str) -> Vec<String> {
        self.state().globals.visible(module).into_iter().filter(|n| n.starts_with(prefix)).collect()
    }

    pub fn describe(&self, module: &str, name: &str) -> Option<Description> {
        let v = self.global(module, name)?;
        let state = self.state();
        let home = state.globals.home_of(module, name);
        let info = state.globals.get(&home, name)?;
        if let Some(def) = info.strukt {
            return Some(Description { kind: "struct", value: def.heading(), signature: Some(def.heading()), doc: None });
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
        if let Some(name) = &raised.unbound {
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
        let entry = unsafe {
            let mut state = self.state();
            let id = state.next_form;
            state.next_form += 1;
            // ORC adopts the context we create, so inkwell must not dispose it.
            let owned = Context::create();
            let raw = owned.raw();
            std::mem::forget(owned);
            let tsctx = LLVMOrcCreateNewThreadSafeContextFromLLVMContext(raw);
            let mut cg = Codegen::new(ContextRef::new(raw), &mut state.globals, id, source, module, self.locals, frame);

            let compiled = cg.form(form).and_then(|symbol| {
                cg.module.verify().map_err(|e| internal(format!("the generated code is invalid: {}", e.to_string())))?;
                self.jit.optimise(&cg.module).map_err(internal)?;
                Ok(symbol)
            });
            match compiled {
                Ok(symbol) => self.jit.add(cg.into_module(), tsctx, &symbol).map_err(internal)?,
                Err(d) => {
                    drop(cg);
                    LLVMOrcDisposeThreadSafeContext(tsctx);
                    return Err(d);
                }
            }
        };

        let code: Code = unsafe { std::mem::transmute(entry) };
        let evaluation = runtime::enter_eval(self.operators);
        let v = unsafe { code(std::ptr::null(), 0, std::ptr::null()) };
        runtime::leave_eval(evaluation);
        if v.tag == ERROR {
            return Err(self.diagnose(take_error(), module));
        }
        Ok(v)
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
        let v = self.run(form, source, module, Vec::new())?;
        Ok(match &bare(form).kind {
            ExprKind::Fn(def) if def.name.is_some() => def.name.clone(),
            ExprKind::Struct(decl) => Some(decl.name.clone()),
            ExprKind::Let { .. } | ExprKind::Assign { .. } => None,
            _ if v.tag == NONE => None,
            _ => Some(v.repr()),
        })
    }

    /// Evaluate every form of a source text in a module. `name` is what
    /// errors call the text: a file path, or something like `<repl>`. Returns
    /// what each form prints. An `in` form changes `module`.
    pub fn eval_each(&self, src: &str, name: &str, module: &mut String) -> (Vec<String>, Option<Diagnostic>) {
        let source = self.add_source(name, src);
        let forms = match parse(src) {
            Ok(forms) => forms,
            Err(mut d) => {
                d.source = source;
                return (Vec::new(), Some(d));
            }
        };
        let mut printed = Vec::new();
        for form in &forms {
            match self.eval_form(form, source, module, false) {
                Ok(Some(text)) => printed.push(text),
                Ok(None) => {}
                Err(d) => return (printed, Some(d)),
            }
        }
        (printed, None)
    }

    /// Evaluate a source text in a module and return what its last form prints.
    pub fn eval_in(&self, src: &str, name: &str, module: &str) -> Result<Option<String>, Diagnostic> {
        match self.eval_each(src, name, &mut module.to_string()) {
            (_, Some(d)) => Err(d),
            (mut printed, None) => Ok(printed.pop()),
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
        let mut last = Value::NONE;
        for form in &parse(src).map_err(with_source)? {
            last = self.run(form, source, &frame.info.module, frame.locals())?;
        }
        Ok(last)
    }

    // Modules

    /// Load a program: the file's directory becomes the place where modules
    /// are looked for, and the file is the module named after it. Returns that name.
    pub fn load_program(&self, path: &Path) -> Result<String, Diagnostic> {
        let module = path.file_stem().map_or("main".to_string(), |s| s.to_string_lossy().into_owned());
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            self.state().root = dir.to_path_buf();
        }
        self.load(&module, path)?;
        Ok(module)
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
            let m = state.globals.module(module);
            m.loading = true;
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
        for form in &forms {
            let names = defined_names(form);
            match self.eval_form(form, source, &mut current, true) {
                Ok(_) => new.extend(names),
                Err(d) => {
                    failure = Some(d);
                    break;
                }
            }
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
        let known = {
            let state = self.state();
            state.globals.modules.get(module).is_some_and(|m| m.loading || m.file.is_some() || m.names.values().any(|g| g.declared))
        };
        if !known {
            if module == "std" || module.starts_with("std.") {
                return Err(at(Diagnostic::new(format!("the standard library module `{module}` is not part of Rhom yet"), pos), pos));
            }
            let (file, modules) = {
                let state = self.state();
                (state.root.join(format!("{}.rhom", module.replace('.', "/"))), state.globals.modules.keys().filter(|m| !m.is_empty()).cloned().collect::<Vec<_>>())
            };
            if !file.is_file() {
                let d = Diagnostic::new(format!("there is no module `{module}`"), pos);
                let hint = match nearest(module, modules.iter().map(String::as_str)) {
                    Some(near) => format!("did you mean `{near}`?"),
                    None => format!("a module is a file: `{module}` would be the file {}.rhom, next to the program", module.replace('.', "/")),
                };
                return Err(at(d.hint(hint), pos));
            }
            // An error in the imported file is reported where it is, in that file.
            self.load(module, &file).map_err(|d| if d.source == 0 { at(d, pos) } else { d })?;
        }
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
            state.globals.module(importer).imported.insert(name.clone(), module.to_string());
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

    /// The interrupt flag is shared by the whole process, so tests that run code take turns.
    pub(crate) fn image() -> (std::sync::MutexGuard<'static, ()>, Image) {
        static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        (TURN.lock().unwrap_or_else(|e| e.into_inner()), Image::new().unwrap())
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

    /// The whole report for the error that `src` causes, in a fresh image.
    fn report(src: &str) -> String {
        let (_turn, image) = image();
        let d = image.eval(src, "test.rhom").expect_err("the source should fail");
        image.render(&d)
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
        // A `var` with no type holds anything; a `let` takes the type of its value.
        assert_eq!(run("fn f() {\n var x = 1\n x = \"now text\"\n let n = 2\n (x, n * 3)\n}\nf()"), "(\"now text\", 6)");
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
        assert_eq!(ok("fn make(f, a, b) { f(a, b) }\nmake(Point, 1, 2)"), "Point(1.0, 2.0)");
        // The same fields again change nothing; other fields make a new type.
        assert_eq!(ok("struct Point { x: float, y: float }\nlen2(p)"), "5.0");
        assert_eq!(ok("struct Point { x: float, y: float, z: float }\nlen2(p)"), "5.0");
        assert_eq!(ok("len2(Point(1, 2, 3))"), "error: argument 1 of `len2` must be a Point as it was defined earlier, but this is a Point");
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
            ("Point(1)", "error: `Point` has 2 fields (x, y), but this gives it 1 value\n  at test.rhom:2:1\n  2 | Point(1)\n    | ^\n  note: `Point` is defined as `struct Point { x: float, y: float }`"),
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
            ("fn sin(x) { x }", "error: `sin` is a built-in function, and this definition would change what it does\n  at test.rhom:2:1\n  2 | fn sin(x) { x }\n    | ^\n  hint: give your function another name. To make `sin` work for a struct of this module, give a parameter that struct's type"),
            ("fn Point(x) { x }", "error: `Point` is a struct, so a function cannot have its name\n  at test.rhom:2:1\n  2 | fn Point(x) { x }\n    | ^\n  hint: give the function another name"),
            ("fn outer() {\n    fn inner() { 1 }\n    inner()\n}", "error: a function with a name can only be at the top level of a file, not inside a function or a block\n  at test.rhom:3:5\n  3 |     fn inner() { 1 }\n    |     ^\n  hint: for a function inside a function, write `let inner = fn(...) { ... }`"),
            ("fn f(c: Colour) { c }", "error: `Colour` is not a type that Rhom has yet\n  at test.rhom:2:6\n  2 | fn f(c: Colour) { c }\n    |      ^\n  hint: the types so far are int, float, bool, str, any and the structs you define; a struct must be defined before it is used as a type"),
            ("struct Line { a: Point, a: Point }", "error: the field `a` is declared twice\n  at test.rhom:2:25\n  2 | struct Line { a: Point, a: Point }\n    |                         ^\n  hint: give each field its own name"),
            ("struct Size(w, h)", "error: expected `{`, found `(`\n  at test.rhom:2:12\n  2 | struct Size(w, h)\n    |            ^\n  hint: the fields of a struct go between braces: `struct Size { x: float, y: float }`"),
            ("let t = (1, 2)\nt[0]", "error: this is a tuple, which cannot be indexed\n  at test.rhom:3:1\n  3 | t[0]\n    | ^\n  hint: indexing works on a struct that defines `fn [](...)`; arrays are not part of Rhom yet"),
            ("let p = Point(1, 2)\n-p", "error: `-` is not defined for a Point\n  at test.rhom:3:1\n  3 | -p\n    | ^\n  hint: an operator is a function, so you can define it for your type: `fn -(a: Point) { ... }`"),
        ] {
            reports(&mut wrong, &format!("{point}{src}"), expected);
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n\n"));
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

    const GEOMETRY: &str = "pub struct Vec2 { x: float, y: float }\npub fn +(a: Vec2, b: Vec2) -> Vec2 { Vec2(a.x + b.x, a.y + b.y) }\npub fn length(v: Vec2) -> float { sqrt(v.x * v.x + v.y * v.y) }\nfn secret() { 42 }\npub let origin = Vec2(0, 0)\npub var count = 0\npub fn bump() { count = count + 1 }\n";

    #[test]
    fn modules_and_imports() {
        let (_turn, image) = image();
        let files = Files::new("modules", &[
            ("scene/geometry.rhom", GEOMETRY),
            ("app.rhom", "import scene.geometry as geo\nimport scene.geometry { Vec2, length }\nfn far(v: Vec2) -> bool { length(v) > 10 }\nfn main() {\n let v = Vec2(3, 4) + geo.origin\n geo.bump()\n (v, v.length(), geo.length(v), far(v), geo.count)\n}\n"),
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
        assert_eq!(ok("import scene.geometry\ngeometry.length(geometry.Vec2(6, 8))", "main"), "10.0");
        // A module can add a definition for its own type to a function it imports.
        assert_eq!(ok("import scene.geometry { length }\nstruct Rope { metres: float }\nfn length(r: Rope) -> float { r.metres }\nlength(Rope(12))", "main"), "12.0");
        assert_eq!(ok("(length(Rope(3)), geometry.length(Rope(4)))", "main"), "(3.0, 4.0)");
        assert_eq!(ok("length(Vec2(3, 4))", "app"), "5.0");
        assert_eq!(ok("fn length(x) { 0 }", "main"), "error: `length` is a function of the module `scene.geometry`, and this definition would change what it does");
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
        // The file changes: `bump` counts in tens, `origin` moves, `length` is gone.
        files.write("scene/geometry.rhom", "pub struct Vec2 { x: float, y: float }\npub let origin = Vec2(1, 1)\npub var count = 0\npub fn bump() { count = count + 10 }\n");
        assert_eq!(ok("reload scene.geometry\n(twice(), geo.origin)"), "(22, Vec2(1.0, 1.0))");
        assert_eq!(ok("geo.length(geo.origin)"), "error: the module `scene.geometry` has no name `length`");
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
            ("import scene.geometri", "error: there is no module `scene.geometri`\n  at test.rhom:1:1\n  1 | import scene.geometri\n    | ^\n  hint: a module is a file: `scene.geometri` would be the file scene/geometri.rhom, next to the program"),
            ("import scene.geometry { Vec3 }", "error: the module `scene.geometry` has no name `Vec3`\n  at test.rhom:1:25\n  1 | import scene.geometry { Vec3 }\n    |                         ^\n  hint: did you mean `Vec2`?"),
            ("import scene.geometry { secret }", "error: `secret` is private to the module `scene.geometry`\n  at test.rhom:1:25\n  1 | import scene.geometry { secret }\n    |                         ^\n  hint: to use it from other modules, write `pub` before its definition in `scene.geometry`"),
            ("import std.image", "error: the standard library module `std.image` is not part of Rhom yet\n  at test.rhom:1:1\n  1 | import std.image\n    | ^"),
            ("import scene.geometry as geo\ngeo.lenght(1)", "error: the module `scene.geometry` has no name `lenght`\n  at test.rhom:2:4\n  2 | geo.lenght(1)\n    |    ^\n  hint: did you mean `length`?"),
            ("fn f(v: geo.Vec3) { v }", "error: the module `scene.geometry` has no name `Vec3`\n  at test.rhom:1:6\n  1 | fn f(v: geo.Vec3) { v }\n    |      ^\n  hint: did you mean `Vec2`?"),
            ("fn f(v: shapes.Vec2) { v }", "error: `shapes` is not a module imported here\n  at test.rhom:1:6\n  1 | fn f(v: shapes.Vec2) { v }\n    |      ^\n  hint: import the module at the top of the file; then `shapes.Vec2` names its type"),
            ("let length = 1\nimport scene.geometry { length }", "error: this module already defines `length`\n  at test.rhom:2:25\n  2 | import scene.geometry { length }\n    |                         ^\n  hint: import `scene.geometry` without the braces and write `geometry.length`"),
            ("fn f() {\n    import scene.geometry\n}", "error: an `import` can only be at the top level of a file, not inside a function or a block\n  at test.rhom:2:5\n  2 |     import scene.geometry\n    |     ^\n  hint: put the imports at the top of the file"),
            ("pub 3", "error: expected `fn`, `struct`, `let` or `var`, found `3`\n  at test.rhom:1:5\n  1 | pub 3\n    |     ^\n  hint: `pub` goes before a definition, to let other modules use it: `pub fn area(r) { ... }`"),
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
    fn a_backtrace_names_the_calls_that_led_to_an_error() {
        let mut wrong = Vec::new();
        reports(&mut wrong, "fn area(r) {\n    3 * r * r\n}\nfn total(a, b) { area(a) + area(b) }\nfn report() {\n    print(total(1, \"two\"))\n}\nreport()", "error: `*` is not defined for an int and a str\n  at test.rhom:2:7\n  2 |     3 * r * r\n    |       ^\n  hint: a str is text, not a number; `int(...)` or `float(...)` reads a number from text\n  backtrace:\n    [0] area       at test.rhom:2:7\n    [1] total      at test.rhom:4:28\n    [2] report     at test.rhom:6:11\n    [3] top level  at test.rhom:8:1");
        reports(&mut wrong, "fn half(x: float) -> float { x / 2 }\nfn run(f, v) { f(v) }\nrun(half, \"ten\")", "error: parameter `x` of `half` must be a float, but this is a str\n  at test.rhom:2:16\n  2 | fn run(f, v) { f(v) }\n    |                ^\n  note: `half` is defined as `fn half(x: float) -> float`\n  hint: to read a number from text use `int(...)` or `float(...)`\n  backtrace:\n    [0] run        at test.rhom:2:16\n    [1] top level  at test.rhom:3:1");
        reports(&mut wrong, "fn root(x) { sqrt(x) }\nroot(none)", "error: `sqrt` needs a number, but it was given none\n  at test.rhom:1:14\n  1 | fn root(x) { sqrt(x) }\n    |              ^\n  backtrace:\n    [0] root       at test.rhom:1:14\n    [1] top level  at test.rhom:2:1");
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
        reports(&mut wrong, "if true { 1 }\nelse { 2 }",
            "error: expected an expression, found `else`\n  at test.rhom:2:1\n  2 | else { 2 }\n    | ^\n  hint: `else` must follow the `}` of its `if` on the same line: `} else {`");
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
            "error: `number` is not a type that Rhom has yet\n  at test.rhom:1:9\n  1 | fn area(r: number) { r }\n    |         ^\n  hint: did you mean `int`? The types so far are int, float, bool, str, any and the structs you define");
        reports(&mut wrong, "fn area(r: float) -> float { r * r }\narea(\"big\")",
            "error: argument 1 of `area` must be a float, but this is a str\n  at test.rhom:2:6\n  2 | area(\"big\")\n    |      ^\n  hint: to read a number from text use `int(...)` or `float(...)`");
        reports(&mut wrong, "fn f(n: int) -> int {\n    if n { 1 } else { 2 }\n}",
            "error: a condition must be true or false, but this is an int\n  at test.rhom:2:8\n  2 |     if n { 1 } else { 2 }\n    |        ^\n  hint: compare the number with something, for example `n != 0`");
        reports(&mut wrong, "fn f() -> int { \"text\" }",
            "error: the result of `f` must be an int, but this is a str\n  at test.rhom:1:15\n  1 | fn f() -> int { \"text\" }\n    |               ^\n  hint: to read a number from text use `int(...)` or `float(...)`");
        reports(&mut wrong, "break",
            "error: `break` is not inside a loop\n  at test.rhom:1:1\n  1 | break\n    | ^\n  hint: `break` leaves a `while` or a `loop`; to leave a function use `return`");
        reports(&mut wrong, "[1, 2]",
            "error: arrays and maps are not part of Rhom yet\n  at test.rhom:1:1\n  1 | [1, 2]\n    | ^");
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
            "error: parameter `r` of `area` must be a float, but this is none\n  at test.rhom:3:1\n  3 | f(none)\n    | ^\n  note: `area` is defined as `fn area(r: float) -> float`\n  hint: the value is `none`: perhaps a function ended without giving a value, or an `if` has no `else`");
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
            "error: `sqrt` needs a number, but it was given a str\n  at test.rhom:1:1\n  1 | sqrt(\"nine\")\n    | ^\n  hint: to read a number from text use `int(...)` or `float(...)`");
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

    #[test]
    fn names_and_descriptions() {
        let (_turn, image) = image();
        image.eval("fn area(r: float) -> float {\n \"The area of a circle.\"\n 3 * r * r\n}\nlet arc = 2\nfn greeting() { \"hello\" }", "t").unwrap();
        assert_eq!(image.names("main", "ar"), ["arc", "area"]);
        let d = image.describe("main", "area").unwrap();
        assert_eq!((d.kind, d.value.as_str()), ("fn", "<fn area>"));
        assert_eq!(d.signature.as_deref(), Some("fn area(r: float) -> float"));
        assert_eq!(d.doc.as_deref(), Some("The area of a circle."));
        // A body that is only a string is a value, not a docstring.
        assert_eq!(image.describe("main", "greeting").unwrap().doc, None);
        assert_eq!(image.describe("main", "arc").unwrap().value, "2");
        assert_eq!(image.describe("main", "sin").unwrap().signature.as_deref(), Some("fn sin(angle)"));
        assert!(image.describe("main", "PI").unwrap().doc.is_some());
        assert!(image.describe("main", "missing").is_none());
    }
}
