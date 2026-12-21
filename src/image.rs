//! The live image: the JIT, the global names, and evaluation of forms.
//!
//! An image is shared between threads. Compiling a form takes the image's
//! lock; running it does not, so a form can be compiled and a function
//! redefined while another thread is inside a long-running call.

use crate::ast::{Expr, ExprKind};
use crate::codegen::{global_cell, Codegen, Globals};
use crate::jit::Jit;
use crate::parser::parse;
use crate::runtime::{self, builtins, take_error};
use crate::value::{Code, Value, ERROR, NONE};
use inkwell::context::{Context, ContextRef};
use llvm_sys::orc2::{LLVMOrcCreateNewThreadSafeContextFromLLVMContext, LLVMOrcDisposeThreadSafeContext};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Mutex;

pub struct Image {
    jit: Jit,
    state: Mutex<State>,
}

struct State {
    globals: Globals,
    next_form: u32,
    /// Signature and docstring of each function defined by a top-level `fn`.
    functions: HashMap<String, (String, Option<String>)>,
}

/// What `describe` reports about a global name.
pub struct Description {
    pub kind: &'static str,
    pub value: String,
    pub signature: Option<String>,
    pub doc: Option<String>,
}

impl Image {
    pub fn new() -> Result<Image, String> {
        let mut globals = Globals::new();
        for (name, function) in builtins() {
            global_cell(&mut globals, name).set(function);
        }
        Ok(Image { jit: Jit::new()?, state: Mutex::new(State { globals, next_form: 0, functions: HashMap::new() }) })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        // The state stays consistent if a thread panics while holding it.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The current value of a global, if it has been defined (not merely mentioned).
    fn global(&self, name: &str) -> Option<Value> {
        let cell = self.state().globals.get(name)?.global.cell.load(Ordering::Acquire);
        if cell.is_null() { None } else { Some(unsafe { *cell }) }
    }

    pub fn is_defined(&self, name: &str) -> bool {
        self.global(name).is_some()
    }

    /// Defined global names that start with `prefix`, sorted.
    pub fn names(&self, prefix: &str) -> Vec<String> {
        let state = self.state();
        let defined = |g: &&crate::codegen::GlobalInfo| !g.global.cell.load(Ordering::Acquire).is_null();
        let mut names: Vec<String> =
            state.globals.values().filter(defined).map(|g| g.global.name.clone()).filter(|n| n.starts_with(prefix)).collect();
        names.sort();
        names
    }

    pub fn describe(&self, name: &str) -> Option<Description> {
        let v = self.global(name)?;
        let (signature, doc) = self.state().functions.get(name).cloned().unzip();
        Some(Description { kind: v.type_name(), value: v.repr(), signature, doc: doc.flatten() })
    }

    /// Compile one top-level form, run it, and return what a REPL prints for
    /// it: its value as source text, the name for a definition, or nothing
    /// for a `let`, an assignment or a `none` result.
    pub fn eval_form(&self, form: &Expr) -> Result<Option<String>, String> {
        let entry = unsafe {
            let mut state = self.state();
            let id = state.next_form;
            state.next_form += 1;
            // ORC adopts the context we create, so inkwell must not dispose it.
            let owned = Context::create();
            let raw = owned.raw();
            std::mem::forget(owned);
            let tsctx = LLVMOrcCreateNewThreadSafeContextFromLLVMContext(raw);
            let mut cg = Codegen::new(ContextRef::new(raw), &mut state.globals, id);

            let compiled = match cg.form(form) {
                Ok(symbol) => match cg.module.verify() {
                    Ok(()) => Ok(symbol),
                    Err(e) => Err(format!("internal: the generated code is invalid: {}", e.to_string())),
                },
                Err(e) if e.line == 0 => Err(e.msg),
                Err(e) => Err(format!("{} (line {})", e.msg, e.line)),
            };
            match compiled {
                Ok(symbol) => self.jit.add(cg.into_module(), tsctx, &symbol)?,
                Err(msg) => {
                    drop(cg);
                    LLVMOrcDisposeThreadSafeContext(tsctx);
                    return Err(msg);
                }
            }
        };

        let code: Code = unsafe { std::mem::transmute(entry) };
        runtime::enter_eval();
        let v = unsafe { code(std::ptr::null(), 0, std::ptr::null()) };
        runtime::leave_eval();
        if v.tag == ERROR {
            return Err(take_error());
        }
        Ok(match &form.kind {
            ExprKind::Fn(def) if def.name.is_some() => {
                let name = def.name.clone().unwrap();
                let params: Vec<&str> = def.params.iter().map(|p| p.name.as_str()).collect();
                // A string that opens the body, with something after it, is the docstring.
                let doc = match &def.body.kind {
                    ExprKind::Block(body) if body.len() > 1 => match &body[0].kind {
                        ExprKind::Str(text) => Some(text.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                self.state().functions.insert(name.clone(), (format!("fn {name}({})", params.join(", ")), doc));
                Some(name)
            }
            ExprKind::Let { .. } | ExprKind::Assign { .. } => None,
            _ if v.tag == NONE => None,
            _ => Some(v.repr()),
        })
    }

    /// Evaluate every form of a source text. Returns what the last one prints.
    pub fn eval(&self, src: &str) -> Result<Option<String>, String> {
        let forms = parse(src).map_err(|e| format!("{} (line {})", e.msg, e.line))?;
        let mut last = None;
        for form in &forms {
            last = self.eval_form(form)?;
        }
        Ok(last)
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

    /// The printed result of the last form of `src`, in a fresh image.
    fn run(src: &str) -> String {
        let (_turn, image) = image();
        match image.eval(src) {
            Ok(Some(text)) => text,
            Ok(None) => String::new(),
            Err(e) => format!("error: {e}"),
        }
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
    fn redefinition_is_seen_by_existing_callers() {
        let (_turn, image) = image();
        image.eval("fn speed() { 1 }\nfn step(x) { x + speed() }").unwrap();
        assert_eq!(image.eval("step(10)").unwrap().unwrap(), "11");
        image.eval("fn speed() { 5 }").unwrap();
        assert_eq!(image.eval("step(10)").unwrap().unwrap(), "15");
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
        assert_eq!(run("match 3 { 1 => 1 }"), "error: no arm of the match fits the value (line 1)");
    }

    #[test]
    fn errors_return_to_the_caller_and_the_image_survives() {
        let (_turn, image) = image();
        image.eval("fn area(r) {\n 3.14159 * r * r\n}").unwrap();
        assert_eq!(image.eval("area(\"two\")").unwrap_err(), "no definition of *(float, str) (line 2)");
        assert_eq!(image.eval("area(1, 2)").unwrap_err(), "`area` takes 1 argument but was called with 2");
        assert_eq!(image.eval("nowhere(1)").unwrap_err(), "`nowhere` is not defined (line 1)");
        assert_eq!(image.eval("3(1)").unwrap_err(), "cannot call a value of type int (line 1)");
        assert_eq!(image.eval("if 1 { 2 }").unwrap_err(), "a condition must be a bool, not int (line 1)");
        assert_eq!(image.eval("1 / 0").unwrap_err(), "division by zero (line 1)");
        assert_eq!(image.eval("let (a, b) = 5").unwrap_err(), "the value does not match the pattern (line 1)");
        assert_eq!(image.eval("sqrt(1, 2)").unwrap_err(), "`sqrt` takes 1 argument but was called with 2");
        // Compile-time errors.
        assert_eq!(image.eval("let k = 1\nk = 2").unwrap_err(), "`k` cannot be assigned: it is not a `var` (line 2)");
        assert_eq!(image.eval("fn f() {\n let x = 1\n x = 2\n}").unwrap_err(), "`x` cannot be assigned: it is not a `var` (line 3)");
        assert_eq!(image.eval("break").unwrap_err(), "`break` outside a loop (line 1)");
        assert_eq!(image.eval("[1, 2]").unwrap_err(), "arrays, maps and indexing are not implemented yet (line 1)");
        assert_eq!(image.eval("area(2)").unwrap().unwrap(), "12.56636");
    }

    #[test]
    fn an_interrupt_stops_a_loop_at_a_safe_point() {
        let (_turn, image) = image();
        image.eval("var spins = 0\nfn spin() { while true { spins = spins + 1 } }").unwrap();
        std::thread::scope(|s| {
            s.spawn(|| {
                // Keep asking until the loop has started and been stopped.
                while image.eval("spins").unwrap().unwrap() == "0" {
                    std::thread::yield_now();
                }
                runtime::interrupt();
            });
            assert_eq!(image.eval("spin()").unwrap_err(), "interrupted");
        });
        assert_eq!(image.eval("spins > 0").unwrap().unwrap(), "true");
        // The interrupt is spent: the next evaluation runs normally.
        assert_eq!(image.eval("1 + 1").unwrap().unwrap(), "2");
    }

    /// The end of stage 1 in the plan.
    #[test]
    fn a_function_is_redefined_while_a_loop_that_calls_it_runs() {
        let (_turn, image) = image();
        image.eval("var total = 0\nvar going = true\nfn amount() { 0 }\nfn run() { while going { total = total + amount() } }").unwrap();
        std::thread::scope(|s| {
            let looping = s.spawn(|| image.eval("run()"));
            assert_eq!(image.eval("total").unwrap().unwrap(), "0");
            image.eval("fn amount() { 1 }").unwrap();
            while image.eval("total").unwrap().unwrap() == "0" {
                std::thread::yield_now();
            }
            image.eval("going = false").unwrap();
            looping.join().unwrap().unwrap();
        });
    }

    #[test]
    fn names_and_descriptions() {
        let (_turn, image) = image();
        image.eval("fn area(r) {\n \"The area of a circle.\"\n 3 * r * r\n}\nlet arc = 2\nfn greeting() { \"hello\" }").unwrap();
        assert_eq!(image.names("ar"), ["arc", "area"]);
        let d = image.describe("area").unwrap();
        assert_eq!((d.kind, d.value.as_str()), ("fn", "<fn area>"));
        assert_eq!(d.signature.as_deref(), Some("fn area(r)"));
        assert_eq!(d.doc.as_deref(), Some("The area of a circle."));
        // A body that is only a string is a value, not a docstring.
        assert_eq!(image.describe("greeting").unwrap().doc, None);
        assert_eq!(image.describe("arc").unwrap().value, "2");
        assert!(image.describe("missing").is_none());
    }
}
