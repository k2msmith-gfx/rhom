//! Macros: syntax trees as values, and the quotes that build them.
//!
//! A tree is a heap object holding an `Expr`. `quote { ... }` is compiled as
//! a call of `%quote` with the number of its template and the values of its
//! holes (`$x`, `$(expr)`, `$...xs`); `%quote` copies the template, gives the
//! names it binds names of their own (hygiene), and fills in the holes.
//! The image expands a macro call by calling the macro, a function named
//! with its `!`, with the trees of the call's arguments (`Image::expand_macros`).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use crate::ast::{Expr, ExprKind, FnDef, Pattern, Type};
use crate::diag::Pos;
use crate::gc;
use crate::graphics::array_from;
use crate::runtime::fail;
use crate::types::{Kind, Ty};
use crate::value::{leak, Closure, Value, ARRAY, BOOL, FLOAT, INT, NONE, STR, SYNTAX, TUPLE, VARIADIC};

/// The place of a name `ident` made: like a template's, no place in a file,
/// but the name is the caller's, so it is not taken to mean the macro module's.
pub const IDENT: Pos = Pos { line: 0, col: 1 };

/// The name of the built-in a quote is compiled into. It cannot be written.
pub const QUOTE: &str = "%quote";

pub struct SyntaxObj {
    pub expr: Expr,
}

impl Value {
    pub fn syntax(expr: Expr) -> Value {
        gc::register(Value { tag: SYNTAX, bits: leak(SyntaxObj { expr }) as u64 }, 256)
    }

    pub fn as_syntax(&self) -> &'static Expr {
        debug_assert_eq!(self.tag, SYNTAX);
        unsafe { &(*(self.bits as *const SyntaxObj)).expr }
    }
}

pub unsafe fn free(addr: usize) {
    drop(Box::from_raw(addr as *mut SyntaxObj));
}

/// A tree as the REPL prints it: `quote { a + 1 }`.
pub fn repr(v: Value) -> String {
    let code = show(v.as_syntax());
    if code.contains('\n') {
        format!("quote {{\n{}\n}}", indent(&code))
    } else {
        format!("quote {{ {code} }}")
    }
}

// Templates

/// What a hole of a template is filled with.
#[derive(Clone, Copy, PartialEq)]
enum Hole {
    /// `$x`: a tree.
    Tree,
    /// `$...xs`: each tree of an array, in a list.
    Splice,
    /// `$x` where a name is bound, in a pattern or a parameter: a name.
    Binder,
    /// `$T` where a type is written: the tree of a name, or a type's text.
    Type,
}

struct Template {
    body: Expr,
    holes: Vec<Hole>,
    /// The quote as text, from which a built program makes the template
    /// again; none in a built program for a quote whose text did not give
    /// its template back.
    written: Option<String>,
}

static TEMPLATES: Mutex<Vec<Template>> = Mutex::new(Vec::new());

/// The body and the holes of a template for the body of a `quote`, and the code of the holes.
fn template_of(body: &Expr) -> (Expr, Vec<Hole>, Vec<Expr>) {
    let mut body = body.clone();
    let mut holes = Vec::new();
    let mut code = Vec::new();
    make_holes(&mut body, &mut holes, &mut code);
    (body, holes, code)
}

/// The template that the text of a quote gives, if the text reads as one.
fn template_from(written: &str) -> Option<(Expr, Vec<Hole>)> {
    match crate::parser::parse(written).ok()?.as_slice() {
        [Expr { kind: ExprKind::Quote(body), .. }] => {
            let (body, holes, _) = template_of(body);
            Some((body, holes))
        }
        _ => None,
    }
}

/// Every template as text, by number, for a program built ahead of time
/// (`frozen`): none for one whose text does not give the template back.
pub fn templates_written() -> Vec<Option<String>> {
    let templates = TEMPLATES.lock().unwrap_or_else(|e| e.into_inner());
    templates
        .iter()
        .map(|t| t.written.clone().filter(|w| template_from(w).is_some_and(|(body, holes)| body == t.body && holes == t.holes)))
        .collect()
}

/// In a built program: make the templates again from their texts.
#[cfg(not(feature = "compiler"))]
pub fn restore_templates(written: &[Option<String>]) {
    let lost = || Template { body: Expr { kind: ExprKind::None, pos: Pos::default() }, holes: Vec::new(), written: None };
    let restored = written
        .iter()
        .map(|w| match w.as_ref().and_then(|w| Some((template_from(w)?, w))) {
            Some(((body, holes), w)) => Template { body, holes, written: Some(w.clone()) },
            None => lost(),
        })
        .collect();
    *TEMPLATES.lock().unwrap_or_else(|e| e.into_inner()) = restored;
}

/// Make a template of the body of a `quote`: each `$` becomes a numbered
/// hole, and every place the template's own position. Gives the template's
/// number and the code of its holes, in order, which the quote evaluates.
pub fn template(body: &Expr) -> (u32, Vec<Expr>) {
    let written = show(&Expr { kind: ExprKind::Quote(Box::new(body.clone())), pos: body.pos });
    let (body, holes, code) = template_of(body);
    let mut templates = TEMPLATES.lock().unwrap_or_else(|e| e.into_inner());
    templates.push(Template { body, holes, written: Some(written) });
    (templates.len() as u32 - 1, code)
}

fn make_holes(e: &mut Expr, holes: &mut Vec<Hole>, code: &mut Vec<Expr>) {
    e.pos = Pos::default();
    let hole = |kind: Hole, inner: Expr, holes: &mut Vec<Hole>, code: &mut Vec<Expr>| {
        holes.push(kind);
        code.push(inner);
        holes.len() as u32 - 1
    };
    let binder = |name: &mut String, holes: &mut Vec<Hole>, code: &mut Vec<Expr>| {
        if let Some(var) = name.strip_prefix('$') {
            let at = Expr { kind: ExprKind::Name(var.to_string()), pos: Pos::default() };
            *name = format!("${}", hole(Hole::Binder, at, holes, code));
        }
    };
    match &mut e.kind {
        ExprKind::Unquote(inner) => {
            let n = hole(Hole::Tree, (**inner).clone(), holes, code);
            e.kind = ExprKind::Hole(n);
            return;
        }
        ExprKind::Splice(inner) => {
            let n = hole(Hole::Splice, (**inner).clone(), holes, code);
            e.kind = ExprKind::Hole(n);
            return;
        }
        ExprKind::Let { pattern, .. } | ExprKind::For { pattern, .. } => each_binder(pattern, &mut |name| binder(name, holes, code)),
        ExprKind::Match { arms, .. } => arms.iter_mut().for_each(|(p, _)| each_binder(p, &mut |name| binder(name, holes, code))),
        ExprKind::Fn(def) => {
            if let Some(name) = &mut def.name {
                binder(name, holes, code);
            }
            def.params.iter_mut().for_each(|p| binder(&mut p.name, holes, code));
        }
        ExprKind::Field { name, .. } => binder(name, holes, code),
        _ => {}
    }
    each_type(e, &mut |ty| {
        if let Type::Name(name, _) = ty {
            if let Some(var) = name.strip_prefix('$') {
                let at = Expr { kind: ExprKind::Name(var.to_string()), pos: Pos::default() };
                *name = format!("${}", hole(Hole::Type, at, holes, code));
            }
        }
    });
    for child in children_mut(e) {
        make_holes(child, holes, code);
    }
}

/// Each type name written in `e` itself: in a function's parameters and
/// result, a struct's fields, and a `let`.
fn each_type(e: &mut Expr, f: &mut dyn FnMut(&mut Type)) {
    fn inside(ty: &mut Type, f: &mut dyn FnMut(&mut Type)) {
        match ty {
            Type::Name(_, args) => {
                args.iter_mut().for_each(|a| inside(a, f));
                f(ty);
            }
            Type::Array(item) | Type::Optional(item) => inside(item, f),
            Type::Map(k, v) => {
                inside(k, f);
                inside(v, f);
            }
            Type::Tuple(items) => items.iter_mut().for_each(|t| inside(t, f)),
            Type::Fn(params, ret) => {
                params.iter_mut().for_each(|t| inside(t, f));
                if let Some(ret) = ret {
                    inside(ret, f);
                }
            }
        }
    }
    match &mut e.kind {
        ExprKind::Fn(def) => {
            def.params.iter_mut().filter_map(|p| p.ty.as_mut()).for_each(|t| inside(t, f));
            if let Some(ret) = &mut def.ret {
                inside(ret, f);
            }
        }
        ExprKind::Struct(decl) => decl.fields.iter_mut().filter_map(|p| p.ty.as_mut()).for_each(|t| inside(t, f)),
        ExprKind::Let { ty: Some(ty), .. } => inside(ty, f),
        _ => {}
    }
}

fn each_binder(p: &mut Pattern, f: &mut dyn FnMut(&mut String)) {
    match p {
        Pattern::Bind(name) => f(name),
        Pattern::Tuple(parts) | Pattern::Struct(_, parts) => parts.iter_mut().for_each(|p| each_binder(p, f)),
        Pattern::Wildcard | Pattern::Literal(_) => {}
    }
}

/// The expressions directly inside `e`, to change.
pub fn children_mut(e: &mut Expr) -> Vec<&mut Expr> {
    fn opt(e: &mut Option<Box<Expr>>) -> Option<&mut Expr> {
        e.as_deref_mut()
    }
    match &mut e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Char(_)
        | ExprKind::Bool(_)
        | ExprKind::None
        | ExprKind::Name(_)
        | ExprKind::Continue
        | ExprKind::Hole(_)
        | ExprKind::Struct(_)
        | ExprKind::Enum(_)
        | ExprKind::Import { .. }
        | ExprKind::In(_)
        | ExprKind::Reload(_)
        | ExprKind::Reset(_)
        | ExprKind::Seal(_)
        | ExprKind::Lib { .. }
        | ExprKind::Extern(_)
        | ExprKind::CCall(_) => vec![],
        ExprKind::Tuple(items) | ExprKind::Array(items) | ExprKind::Block(items) => items.iter_mut().collect(),
        ExprKind::Map(pairs) => pairs.iter_mut().flat_map(|(k, v)| [k, v]).collect(),
        ExprKind::Unary { expr, .. } => vec![expr],
        ExprKind::Binary { left, right, .. } => vec![left, right],
        ExprKind::Call { callee, args } | ExprKind::MacroCall { callee, args } => std::iter::once(&mut **callee).chain(args.iter_mut()).collect(),
        ExprKind::Named { value, .. } => vec![value],
        ExprKind::Field { object, .. } => vec![object],
        ExprKind::Index { object, args } => std::iter::once(&mut **object).chain(args.iter_mut()).collect(),
        ExprKind::If { cond, then, els } => [Some(&mut **cond), Some(&mut **then), opt(els)].into_iter().flatten().collect(),
        ExprKind::Match { subject, arms } => std::iter::once(&mut **subject).chain(arms.iter_mut().map(|(_, body)| body)).collect(),
        ExprKind::Fn(def) => def.params.iter_mut().filter_map(|p| p.default.as_mut()).chain(std::iter::once(&mut def.body)).collect(),
        ExprKind::Let { value, .. } => vec![value],
        ExprKind::Assign { target, value } => vec![target, value],
        ExprKind::While { cond, body } => vec![cond, body],
        ExprKind::Loop(body) => vec![body],
        ExprKind::For { iter, step, body, .. } => [Some(&mut **iter), opt(step), Some(&mut **body)].into_iter().flatten().collect(),
        ExprKind::Break(v) | ExprKind::Return(v) => opt(v).into_iter().collect(),
        ExprKind::Try { body, handler, .. } => [Some(&mut **body), opt(handler)].into_iter().flatten().collect(),
        ExprKind::Pub(inner) | ExprKind::Quote(inner) | ExprKind::Unquote(inner) | ExprKind::Splice(inner) => vec![inner],
    }
}

/// Whether `e` has a macro call or a quote in it, which must be expanded before it is compiled.
pub fn has_macros(e: &Expr) -> bool {
    matches!(e.kind, ExprKind::MacroCall { .. } | ExprKind::Quote(_)) || crate::ast::children(e).into_iter().any(has_macros)
        || matches!(&e.kind, ExprKind::Fn(def) if def.params.iter().any(|p| p.default.as_ref().is_some_and(has_macros)))
}

// Building a tree from a template

static FRESH: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// While a macro is making the code for a call: the mark that every
    /// quote it builds gives the names it binds, so that the quotes of one
    /// call mean the same thing by the same name.
    static EXPANDING: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Start making the code for a macro call. Gives what to hand to `expanded`.
pub fn expanding() -> Option<u64> {
    EXPANDING.with(|e| e.replace(Some(FRESH.fetch_add(1, Ordering::Relaxed))))
}

/// The macro has made its code: `tree`. A name that one of its quotes
/// bound and another of its quotes uses is the same name, so the use is
/// given the binder's mark. `before` is what `expanding` gave.
pub fn expanded(tree: Option<&mut Expr>, before: Option<u64>) {
    let Some(mark) = EXPANDING.with(|e| e.replace(before)) else { return };
    let Some(tree) = tree else { return };
    let suffix = format!("·{mark}");
    let mut bound: HashMap<String, String> = HashMap::new();
    fn binders(e: &Expr, suffix: &str, bound: &mut HashMap<String, String>) {
        let mut add = |name: &str| {
            if let Some(base) = name.strip_suffix(suffix) {
                bound.insert(base.to_string(), name.to_string());
            }
        };
        fn names(p: &Pattern, add: &mut dyn FnMut(&str)) {
            match p {
                Pattern::Bind(name) => add(name),
                Pattern::Tuple(parts) | Pattern::Struct(_, parts) => parts.iter().for_each(|p| names(p, add)),
                Pattern::Wildcard | Pattern::Literal(_) => {}
            }
        }
        match &e.kind {
            ExprKind::Let { pattern, .. } | ExprKind::For { pattern, .. } => names(pattern, &mut add),
            ExprKind::Match { arms, .. } => arms.iter().for_each(|(p, _)| names(p, &mut add)),
            ExprKind::Fn(def) => def.params.iter().for_each(|p| add(&p.name)),
            ExprKind::Try { name: Some(name), .. } => add(name),
            _ => {}
        }
        for child in crate::ast::children(e) {
            binders(child, suffix, bound);
        }
    }
    binders(tree, &suffix, &mut bound);
    if bound.is_empty() {
        return;
    }
    fn uses(e: &mut Expr, bound: &HashMap<String, String>) {
        if let ExprKind::Name(name) = &mut e.kind {
            // A name a template wrote has no place in a file; the caller's has one.
            if e.pos == Pos::default() {
                if let Some(full) = bound.get(name.as_str()) {
                    *name = full.clone();
                }
            }
        }
        for child in children_mut(e) {
            uses(child, bound);
        }
    }
    uses(tree, &bound);
}

/// The tree a quote makes: its template, with its own names made new and its holes filled.
fn build(id: u32, values: &[Value]) -> Result<Expr, Value> {
    let (mut body, holes) = {
        let templates = TEMPLATES.lock().unwrap_or_else(|e| e.into_inner());
        match templates.get(id as usize) {
            Some(t) if t.written.is_some() => (t.body.clone(), t.holes.clone()),
            // Only in a built program, which makes its templates from their texts.
            _ => return Err(fail("this `quote` could not be kept in the built program".into(), 0, Some("run the program with `rhom`, where every quote works"))),
        }
    };
    // Hygiene: a name the template binds is its own, whatever the caller's code calls its names.
    let mut own: HashMap<String, String> = HashMap::new();
    collect_binders(&body, &mut own);
    if !own.is_empty() {
        rename(&mut body, &own);
    }
    fill(&mut body, &holes, values)?;
    Ok(match body.kind {
        ExprKind::Block(mut items) if items.len() == 1 => items.pop().unwrap(),
        kind => Expr { kind, pos: body.pos },
    })
}

/// The names that the template's own code binds, each with a new name that cannot be written.
fn collect_binders(e: &Expr, own: &mut HashMap<String, String>) {
    let mut add = |name: &str| {
        if !name.starts_with('$') && name != "_" && !own.contains_key(name) {
            let mark = EXPANDING.with(|e| e.get()).unwrap_or_else(|| FRESH.fetch_add(1, Ordering::Relaxed));
            own.insert(name.to_string(), format!("{name}·{mark}"));
        }
    };
    fn names(p: &Pattern, add: &mut dyn FnMut(&str)) {
        match p {
            Pattern::Bind(name) => add(name),
            Pattern::Tuple(parts) | Pattern::Struct(_, parts) => parts.iter().for_each(|p| names(p, add)),
            Pattern::Wildcard | Pattern::Literal(_) => {}
        }
    }
    match &e.kind {
        ExprKind::Let { pattern, .. } | ExprKind::For { pattern, .. } => names(pattern, &mut add),
        ExprKind::Match { arms, .. } => arms.iter().for_each(|(p, _)| names(p, &mut add)),
        ExprKind::Fn(def) if def.name.is_none() => def.params.iter().for_each(|p| add(&p.name)),
        ExprKind::Try { name: Some(name), .. } => add(name),
        _ => {}
    }
    for child in crate::ast::children(e) {
        collect_binders(child, own);
    }
}

fn rename(e: &mut Expr, own: &HashMap<String, String>) {
    let new = |name: &mut String| {
        if let Some(n) = own.get(name.as_str()) {
            *name = n.clone();
        }
    };
    match &mut e.kind {
        ExprKind::Name(name) => new(name),
        ExprKind::Let { pattern, .. } | ExprKind::For { pattern, .. } => each_binder(pattern, &mut |n| new(n)),
        ExprKind::Match { arms, .. } => arms.iter_mut().for_each(|(p, _)| each_binder(p, &mut |n| new(n))),
        ExprKind::Fn(def) if def.name.is_none() => def.params.iter_mut().for_each(|p| new(&mut p.name)),
        ExprKind::Try { name: Some(name), .. } => new(name),
        _ => {}
    }
    for child in children_mut(e) {
        rename(child, own);
    }
}

fn fill(e: &mut Expr, holes: &[Hole], values: &[Value]) -> Result<(), Value> {
    let binder = |name: &mut String| -> Result<(), Value> {
        let Some(n) = name.strip_prefix('$').and_then(|n| n.parse::<usize>().ok()) else { return Ok(()) };
        let v = values[n];
        match (v.tag == SYNTAX).then(|| &v.as_syntax().kind) {
            Some(ExprKind::Name(given)) => {
                *name = given.clone();
                Ok(())
            }
            _ => Err(fail(
                format!("a `$` where a name is bound needs the tree of a name, but it was given {}", what(v)),
                0,
                Some("give it a name the macro was given, or make one with `ident(\"x\")`"),
            )),
        }
    };
    match &mut e.kind {
        ExprKind::Hole(n) => {
            let n = *n as usize;
            if holes[n] == Hole::Splice {
                return Err(fail("`$...` puts in each tree of an array, so it goes in a list: the arguments of a call, the items of an array or tuple, or the lines of a block".into(), 0, Some("write `$x` to put in one tree")));
            }
            *e = tree_of(values[n])?;
            return Ok(());
        }
        ExprKind::Let { pattern, .. } | ExprKind::For { pattern, .. } => {
            let mut r = Ok(());
            each_binder(pattern, &mut |name| r = r.and_then(|_| binder(name)));
            r?;
        }
        ExprKind::Match { arms, .. } => {
            let mut r = Ok(());
            arms.iter_mut().for_each(|(p, _)| each_binder(p, &mut |name| r = r.and_then(|_| binder(name))));
            r?;
        }
        ExprKind::Fn(def) => {
            if let Some(name) = &mut def.name {
                binder(name)?;
            }
            def.params.iter_mut().try_for_each(|p| binder(&mut p.name))?;
        }
        ExprKind::Field { name, .. } => binder(name)?,
        ExprKind::Tuple(items) | ExprKind::Array(items) | ExprKind::Block(items) | ExprKind::Call { args: items, .. } | ExprKind::MacroCall { args: items, .. } => splice(items, holes, values)?,
        _ => {}
    }
    let mut typed = Ok(());
    each_type(e, &mut |ty| {
        let Type::Name(name, _) = ty else { return };
        let Some(n) = name.strip_prefix('$').and_then(|n| n.parse::<usize>().ok()) else { return };
        let v = values[n];
        let given = match v.tag {
            SYNTAX => match &v.as_syntax().kind {
                ExprKind::Name(given) => Some(Type::Name(given.clone(), Vec::new())),
                ExprKind::Struct(decl) => Some(Type::Name(decl.name.clone(), Vec::new())),
                ExprKind::Enum(decl) => Some(Type::Name(decl.name.clone(), Vec::new())),
                _ => None,
            },
            STR => crate::parser::parse_type(v.as_str()),
            _ => None,
        };
        match given {
            Some(given) => *ty = given,
            None if typed.is_ok() => {
                typed = Err(fail(
                    format!("a `$` where a type is written needs the tree of a name or a type's text, but it was given {}", if v.tag == STR { v.repr() } else { what(v) }),
                    0,
                    Some("give it a struct's tree, `ident(t.name)`, or one of a tree's `.types`, such as \"float\""),
                ))
            }
            None => {}
        }
    });
    typed?;
    for child in children_mut(e) {
        fill(child, holes, values)?;
    }
    Ok(())
}

/// Put each tree of a `$...xs` in its place in a list.
fn splice(items: &mut Vec<Expr>, holes: &[Hole], values: &[Value]) -> Result<(), Value> {
    if !items.iter().any(|i| matches!(i.kind, ExprKind::Hole(n) if holes[n as usize] == Hole::Splice)) {
        return Ok(());
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items.drain(..) {
        match item.kind {
            ExprKind::Hole(n) if holes[n as usize] == Hole::Splice => {
                let v = values[n as usize];
                if v.tag != ARRAY {
                    return Err(fail(format!("`$...` needs an array of trees, but it was given {}", what(v)), 0, Some("give it an array, as `parts(e)` makes, or `[quote { a }, quote { b }]`")));
                }
                for x in v.as_array().values() {
                    out.push(tree_of(x)?);
                }
            }
            _ => out.push(item),
        }
    }
    *items = out;
    Ok(())
}

/// The tree a value stands for in code: a tree as it is, and a number, a
/// str, a bool or none as itself written down; an array or tuple of those.
pub fn tree_of(v: Value) -> Result<Expr, Value> {
    let at = Pos::default();
    let kind = match v.tag {
        SYNTAX => return Ok(v.as_syntax().clone()),
        INT => ExprKind::Int(v.bits as i64),
        FLOAT => ExprKind::Float(f64::from_bits(v.bits)),
        STR => ExprKind::Str(v.as_str().to_string()),
        crate::value::CHAR => ExprKind::Char(v.as_char()),
        BOOL => ExprKind::Bool(v.bits != 0),
        NONE => ExprKind::None,
        ARRAY => ExprKind::Array(v.as_array().values().into_iter().map(tree_of).collect::<Result<_, _>>()?),
        TUPLE => ExprKind::Tuple(v.as_tuple().iter().map(|x| tree_of(*x)).collect::<Result<_, _>>()?),
        _ => {
            return Err(fail(
                format!("{} cannot be put into code; a macro works with trees", what(v)),
                0,
                Some("make a tree with `quote { ... }`; a number, a str, a bool or none is put in as it is written"),
            ))
        }
    };
    Ok(Expr { kind, pos: at })
}

fn what(v: Value) -> String {
    Kind::of(v).a()
}

/// Give every place a macro's template made (they have no position) the position of the call.
pub fn place_at(e: &mut Expr, pos: Pos) {
    if e.pos.line == 0 {
        e.pos = pos;
    }
    if let ExprKind::Let { pattern, .. } | ExprKind::For { pattern, .. } = &mut e.kind {
        place_pattern(pattern, pos);
    }
    for child in children_mut(e) {
        place_at(child, pos);
    }
}

fn place_pattern(p: &mut Pattern, pos: Pos) {
    match p {
        Pattern::Literal(e) => place_at(e, pos),
        Pattern::Tuple(parts) | Pattern::Struct(_, parts) => parts.iter_mut().for_each(|p| place_pattern(p, pos)),
        _ => {}
    }
}

// Printing a tree as Rhom

/// The code a tree stands for, as Rhom.
pub fn show(e: &Expr) -> String {
    let p = |e: &Expr| show(e);
    let list = |items: &[Expr]| items.iter().map(show).collect::<Vec<_>>().join(", ");
    match &e.kind {
        ExprKind::Int(n) => n.to_string(),
        ExprKind::Float(x) => format!("{x:?}"),
        ExprKind::Str(s) => format!("{s:?}"),
        ExprKind::Char(c) => crate::value::show_char(*c),
        ExprKind::Bool(b) => b.to_string(),
        ExprKind::None => "none".into(),
        ExprKind::Name(n) => shown_name(n.strip_prefix('%').unwrap_or(n)),
        ExprKind::Tuple(items) if items.len() == 1 => format!("({},)", p(&items[0])),
        ExprKind::Tuple(items) => format!("({})", list(items)),
        ExprKind::Array(items) => format!("[{}]", list(items)),
        ExprKind::Map(pairs) if pairs.is_empty() => "[:]".into(),
        ExprKind::Map(pairs) => format!("[{}]", pairs.iter().map(|(k, v)| format!("{}: {}", p(k), p(v))).collect::<Vec<_>>().join(", ")),
        ExprKind::Unary { op, expr } => format!("{op}{}", operand(expr, usize::MAX, false)),
        ExprKind::Binary { op, left, right } => {
            let level = level_of(op);
            format!("{} {op} {}", operand(left, level, false), operand(right, level, true))
        }
        ExprKind::Call { callee, args } => format!("{}({})", operand(callee, usize::MAX, false), list(args)),
        ExprKind::MacroCall { callee, args } => format!("{}!({})", p(callee), list(args)),
        ExprKind::Named { name, value } => format!("{name}: {}", p(value)),
        ExprKind::Field { object, name } => format!("{}.{name}", operand(object, usize::MAX, false)),
        ExprKind::Index { object, args } => format!("{}[{}]", operand(object, usize::MAX, false), list(args)),
        ExprKind::Block(items) => block(items),
        ExprKind::If { cond, then, els } => match els {
            None => format!("if {} {}", p(cond), p(then)),
            Some(els) => format!("if {} {} else {}", p(cond), p(then), p(els)),
        },
        ExprKind::Match { subject, arms } => {
            let arms: Vec<String> = arms.iter().map(|(pat, body)| format!("{} => {}", show_pattern(pat), p(body))).collect();
            format!("match {} {{\n{}\n}}", p(subject), indent(&arms.join("\n")))
        }
        ExprKind::Fn(def) => function(def),
        ExprKind::Let { mutable, pattern, ty, value } => {
            let word = if *mutable { "var" } else { "let" };
            match ty {
                Some(ty) => format!("{word} {}: {ty} = {}", show_pattern(pattern), p(value)),
                None => format!("{word} {} = {}", show_pattern(pattern), p(value)),
            }
        }
        ExprKind::Assign { target, value } => format!("{} = {}", p(target), p(value)),
        ExprKind::While { cond, body } => format!("while {} {}", p(cond), p(body)),
        ExprKind::Loop(body) => format!("loop {}", p(body)),
        ExprKind::For { pattern, iter, step, body } => match step {
            None => format!("for {} in {} {}", show_pattern(pattern), p(iter), p(body)),
            Some(step) => format!("for {} in {} step {} {}", show_pattern(pattern), p(iter), p(step), p(body)),
        },
        ExprKind::Break(None) => "break".into(),
        ExprKind::Break(Some(v)) => format!("break {}", p(v)),
        ExprKind::Return(None) => "return".into(),
        ExprKind::Return(Some(v)) => format!("return {}", p(v)),
        ExprKind::Continue => "continue".into(),
        ExprKind::Try { body, name, handler } => match (name, handler) {
            (_, None) => format!("try {}", p(body)),
            (None, Some(h)) => format!("try {} catch {}", p(body), p(h)),
            (Some(n), Some(h)) => format!("try {} catch {} {}", p(body), shown_name(n), p(h)),
        },
        ExprKind::Quote(body) => format!("quote {}", p(body)),
        ExprKind::Unquote(inner) => format!("${}", dollar(inner)),
        ExprKind::Splice(inner) => format!("$...{}", dollar(inner)),
        ExprKind::Hole(n) => format!("$<{n}>"),
        ExprKind::Pub(inner) => format!("pub {}", p(inner)),
        ExprKind::Struct(decl) => format!("struct {} {{ {} }}", decl.name, decl.fields.iter().map(|f| f.ty.as_ref().map_or(f.name.clone(), |t| format!("{}: {t}", f.name))).collect::<Vec<_>>().join(", ")),
        ExprKind::Enum(decl) => format!("enum {} {{ ... }}", decl.name),
        ExprKind::Import { module, .. } => format!("import {module}"),
        ExprKind::In(m) => format!("in {m}"),
        ExprKind::Reload(m) => format!("reload {m}"),
        ExprKind::Reset(m) => format!("reset {m}"),
        ExprKind::Seal(None) => "seal".into(),
        ExprKind::Seal(Some(m)) => format!("seal {m}"),
        ExprKind::Lib { name, path } => format!("lib {name} = {path:?}"),
        ExprKind::Extern(decl) => format!("extern fn {}(...)", decl.name),
        ExprKind::CCall(c) => format!("<C function {}>", c.name),
    }
}

fn dollar(inner: &Expr) -> String {
    match &inner.kind {
        ExprKind::Name(n) => n.clone(),
        _ => format!("({})", show(inner)),
    }
}

/// A name a macro made its own is shown as it was written, with its mark: `start·3`.
fn shown_name(n: &str) -> String {
    n.to_string()
}

fn level_of(op: &str) -> usize {
    crate::parser::LEVELS.iter().position(|l| l.contains(&op)).unwrap_or(usize::MAX)
}

/// An operand of an operator at `level`, in brackets if it binds more loosely.
fn operand(e: &Expr, level: usize, right: bool) -> String {
    let inner = match &e.kind {
        ExprKind::Binary { op, .. } => Some(level_of(op)),
        ExprKind::Unary { .. } => Some(usize::MAX - 1),
        ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Fn(_) | ExprKind::Try { .. } => Some(0),
        _ => None,
    };
    match inner {
        Some(l) if l < level || (right && l == level) => format!("({})", show(e)),
        _ => show(e),
    }
}

fn block(items: &[Expr]) -> String {
    match items {
        [] => "{}".into(),
        [one] if !show(one).contains('\n') && show(one).len() < 60 => format!("{{ {} }}", show(one)),
        _ => format!("{{\n{}\n}}", indent(&items.iter().map(show).collect::<Vec<_>>().join("\n"))),
    }
}

fn function(def: &FnDef) -> String {
    let heading = def.to_string();
    let heading = match &def.name {
        Some(name) if name.ends_with('!') => heading.replacen(&format!("fn {name}"), &format!("macro {}", name.trim_end_matches('!')), 1),
        _ => heading,
    };
    format!("{heading} {}", show(&def.body))
}

pub fn show_pattern(p: &Pattern) -> String {
    match p {
        Pattern::Wildcard => "_".into(),
        Pattern::Bind(n) => shown_name(n),
        Pattern::Literal(e) => show(e),
        Pattern::Tuple(parts) => format!("({})", parts.iter().map(show_pattern).collect::<Vec<_>>().join(", ")),
        Pattern::Struct(name, parts) => format!("{name}({})", parts.iter().map(show_pattern).collect::<Vec<_>>().join(", ")),
    }
}

fn indent(text: &str) -> String {
    text.lines().map(|l| if l.is_empty() { String::new() } else { format!("    {l}") }).collect::<Vec<_>>().join("\n")
}

// The kind of a tree, its name and its parts, for a macro that looks inside one

/// What kind of code a tree is, as one word.
pub fn kind_of(e: &Expr) -> &'static str {
    match &e.kind {
        ExprKind::Int(_) => "int",
        ExprKind::Float(_) => "float",
        ExprKind::Str(_) => "str",
        ExprKind::Char(_) => "char",
        ExprKind::Bool(_) => "bool",
        ExprKind::None => "none",
        ExprKind::Name(_) => "name",
        ExprKind::Tuple(_) => "tuple",
        ExprKind::Array(_) => "array",
        ExprKind::Map(_) => "map",
        ExprKind::Unary { .. } => "unary",
        ExprKind::Binary { .. } => "binary",
        ExprKind::Call { .. } => "call",
        ExprKind::MacroCall { .. } => "macro call",
        ExprKind::Named { .. } => "named",
        ExprKind::Field { .. } => "field",
        ExprKind::Index { .. } => "index",
        ExprKind::Block(_) => "block",
        ExprKind::If { .. } => "if",
        ExprKind::Match { .. } => "match",
        ExprKind::Fn(_) => "fn",
        ExprKind::Let { mutable: false, .. } => "let",
        ExprKind::Let { mutable: true, .. } => "var",
        ExprKind::Assign { .. } => "assign",
        ExprKind::While { .. } => "while",
        ExprKind::Loop(_) => "loop",
        ExprKind::For { .. } => "for",
        ExprKind::Break(_) => "break",
        ExprKind::Continue => "continue",
        ExprKind::Return(_) => "return",
        ExprKind::Try { .. } => "try",
        ExprKind::Quote(_) => "quote",
        ExprKind::Unquote(_) | ExprKind::Splice(_) | ExprKind::Hole(_) => "hole",
        ExprKind::Struct(_) => "struct",
        ExprKind::Enum(_) => "enum",
        ExprKind::Pub(_) => "pub",
        _ => "declaration",
    }
}

/// The name in a tree, if it has one: a name, a field, an operator, the
/// function a call calls, a named argument, a function or a `let` of one name.
pub fn name_of(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Name(n) => Some(n.clone()),
        ExprKind::Field { name, .. } | ExprKind::Named { name, .. } => Some(name.clone()),
        ExprKind::Unary { op, .. } | ExprKind::Binary { op, .. } => Some(op.to_string()),
        ExprKind::Call { callee, .. } => name_of(callee),
        ExprKind::MacroCall { callee, .. } => Some(crate::parser::macro_name(callee)),
        ExprKind::Fn(def) => def.name.clone(),
        ExprKind::Let { pattern: Pattern::Bind(n), .. } => Some(n.clone()),
        ExprKind::Struct(decl) => Some(decl.name.clone()),
        ExprKind::Enum(decl) => Some(decl.name.clone()),
        ExprKind::Pub(inner) => name_of(inner),
        _ => None,
    }
}

/// The parts of a tree, as `parts(e)` gives them.
fn parts_of(e: &Expr) -> Vec<Expr> {
    match &e.kind {
        // A call's arguments, without the name it calls, which `name` gives.
        ExprKind::Call { args, .. } | ExprKind::MacroCall { args, .. } => args.clone(),
        ExprKind::Fn(def) => vec![def.body.clone()],
        _ => crate::ast::children(e).into_iter().cloned().collect(),
    }
}

// Declarations

/// The declaration a macro's line stands before, if `e` is such a call:
/// for `memo!` on the line before `fn f`, the `fn f`.
pub fn declared(e: &Expr) -> Option<&Expr> {
    let ExprKind::MacroCall { args, .. } = &e.kind else { return None };
    let last = args.last()?;
    match &last.kind {
        ExprKind::Fn(def) if def.name.is_some() => Some(last),
        ExprKind::Struct(_) | ExprKind::Enum(_) => Some(last),
        ExprKind::MacroCall { .. } => declared(last),
        _ => None,
    }
}

/// `t.name`, `t.params` and the like: what is after the dot of a tree.
pub fn member(v: Value, name: &str) -> Result<Value, (String, String)> {
    let mut e = v.as_syntax();
    if let ExprKind::Pub(inner) = &e.kind {
        e = inner;
    }
    let names = |params: &[crate::ast::Param]| -> Value {
        let trees: Vec<Value> = params.iter().map(|p| Value::syntax(Expr { kind: ExprKind::Name(p.name.clone()), pos: p.pos })).collect();
        array_from(Ty::Any, &trees).unwrap_or(Value::NONE)
    };
    let types = |params: &[crate::ast::Param]| -> Value {
        let texts: Vec<Value> = params.iter().map(|p| p.ty.as_ref().map_or(Value::NONE, |t| Value::str(t.to_string()))).collect();
        array_from(Ty::Any, &texts).unwrap_or(Value::NONE)
    };
    let text = |s: &Option<String>| s.clone().map_or(Value::NONE, Value::str);
    let wrong = |needs: &str| {
        Err((
            format!("`.{name}` is for the tree of {needs}, but this tree is {}", a_kind(e)),
            "`.kind` says what a tree is; `fn` and `struct` trees are what a macro written on the line before a declaration is given".to_string(),
        ))
    };
    Ok(match (name, &e.kind) {
        ("kind", _) => Value::str(kind_of(e).to_string()),
        ("name", _) => name_of(e).map_or(Value::NONE, Value::str),
        ("source", _) => Value::str(show(e)),
        ("parts", _) => {
            let parts: Vec<Value> = parts_of(e).into_iter().map(Value::syntax).collect();
            array_from(Ty::Any, &parts).unwrap_or(Value::NONE)
        }
        ("params", ExprKind::Fn(def)) => names(&def.params),
        ("params", _) => return wrong("a function"),
        ("fields", ExprKind::Struct(decl)) => names(&decl.fields),
        ("fields", _) => return wrong("a struct"),
        ("types", ExprKind::Fn(def)) => types(&def.params),
        ("types", ExprKind::Struct(decl)) => types(&decl.fields),
        ("types", _) => return wrong("a function or a struct"),
        ("result", ExprKind::Fn(def)) => def.ret.as_ref().map_or(Value::NONE, |t| Value::str(t.to_string())),
        ("result", _) => return wrong("a function"),
        ("body", ExprKind::Fn(def)) => Value::syntax(def.body.clone()),
        ("body", _) => return wrong("a function"),
        ("doc", ExprKind::Fn(def)) => text(&def.doc),
        ("doc", ExprKind::Struct(decl)) => text(&decl.doc),
        ("doc", ExprKind::Enum(decl)) => text(&decl.doc),
        ("doc", _) => Value::NONE,
        _ => {
            return Err((
                format!("a tree has no `{name}`"),
                "a tree has `.kind`, `.name`, `.parts` and `.source`; a function's has `.params`, `.types`, `.result`, `.body` and `.doc`, a struct's `.fields`, `.types` and `.doc`".to_string(),
            ))
        }
    })
}

/// A tree's kind with its article: "a call", "an if".
fn a_kind(e: &Expr) -> String {
    let kind = kind_of(e);
    format!("{} {kind}", if kind.starts_with(['a', 'e', 'i', 'o', 'u']) { "an" } else { "a" })
}

/// The name a macro gives for a declaration: the tree of a name, or a str.
fn new_name(function: &str, v: Value) -> Result<String, Value> {
    match v.tag {
        SYNTAX => match &v.as_syntax().kind {
            ExprKind::Name(n) => return Ok(n.clone()),
            _ => {}
        },
        STR if v.as_str().chars().next().is_some_and(|c| c.is_alphabetic() || c == '_') && v.as_str().chars().all(|c| c.is_alphanumeric() || c == '_') => return Ok(v.as_str().to_string()),
        _ => {}
    }
    Err(fail(
        format!("`{function}` needs the new name second, as a str or the tree of a name, but it was given {}", if v.tag == STR { v.repr() } else { what(v) }),
        0,
        Some("as in `renamed(f, f.name ++ \"_plain\")`"),
    ))
}

/// `renamed(decl, name)`: the same function, struct or enum under another name.
unsafe extern "C" fn builtin_renamed(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let mut e = tree("renamed", 1, *argv)?.clone();
        let name = new_name("renamed", *argv.add(1))?;
        match &mut e.kind {
            ExprKind::Fn(def) if def.name.is_some() => def.name = Some(name),
            ExprKind::Struct(decl) => decl.name = name,
            ExprKind::Enum(decl) => decl.name = name,
            _ => {
                return Err(fail(
                    format!("`renamed` gives a declaration another name, but this tree is {}", a_kind(&e)),
                    0,
                    Some("give it the `fn`, `struct` or `enum` that a macro on the line before a declaration is given"),
                ))
            }
        }
        Ok(Value::syntax(e))
    })()
    .unwrap_or_else(|e| e)
}

/// `with_body(f, body)`: the function f with its heading as written and another body.
unsafe extern "C" fn builtin_with_body(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let mut e = tree("with_body", 1, *argv)?.clone();
        let body = tree("with_body", 2, *argv.add(1))?.clone();
        let ExprKind::Fn(def) = &mut e.kind else {
            return Err(fail(
                format!("`with_body` gives a function another body, but this tree is {}", a_kind(&e)),
                0,
                Some("give it the `fn` that a macro on the line before a function is given"),
            ));
        };
        def.body = match body.kind {
            ExprKind::Block(_) => body,
            _ => Expr { pos: body.pos, kind: ExprKind::Block(vec![body]) },
        };
        Ok(Value::syntax(e))
    })()
    .unwrap_or_else(|e| e)
}

// Built-in functions

thread_local! {
    /// Where `fail` put the error it raised: the position of the tree it was given.
    static FAILED_AT: std::cell::Cell<Option<Pos>> = const { std::cell::Cell::new(None) };
}

/// Where the error a macro just raised with `fail` is, if it was `fail`.
pub fn take_failed_at() -> Option<Pos> {
    FAILED_AT.with(|f| f.take())
}

fn tree(name: &str, n: usize, v: Value) -> Result<&'static Expr, Value> {
    if v.tag == SYNTAX {
        return Ok(v.as_syntax());
    }
    Err(fail(
        format!("`{name}` needs a tree as its {} value, but it was given {}", ["first", "second"].get(n - 1).unwrap_or(&"next"), what(v)),
        0,
        Some("a macro is given the trees of the code in its call; `quote { ... }` makes one"),
    ))
}

unsafe extern "C" fn builtin_quote(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    let args = std::slice::from_raw_parts(argv, argc as usize);
    match build(args[0].bits as u32, &args[1..]) {
        Ok(e) => Value::syntax(e),
        Err(e) => e,
    }
}

unsafe extern "C" fn builtin_ident(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let v = *argv;
    let ok = v.tag == STR && {
        let s = v.as_str();
        s.chars().next().is_some_and(|c| c.is_alphabetic() || c == '_') && s.chars().all(|c| c.is_alphanumeric() || c == '_') && crate::lexer::lex(s).is_ok_and(|l| matches!(l.tokens.first().map(|t| &t.tok), Some(crate::lexer::Tok::Ident(_))))
    };
    if !ok {
        return fail(format!("`ident` needs a name as a str, such as \"total\", but it was given {}", v.repr()), 0, Some("a name is letters, digits and `_`, starts with a letter or `_`, and is not a word of Rhom's own such as `let`"));
    }
    Value::syntax(Expr { kind: ExprKind::Name(v.as_str().to_string()), pos: IDENT })
}

unsafe extern "C" fn builtin_source(_: *const Closure, _: u64, argv: *const Value) -> Value {
    tree("source", 1, *argv).map_or_else(|e| e, |t| Value::str(show(t)))
}

unsafe extern "C" fn builtin_fail(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let (t, msg) = (*argv, *argv.add(1));
    let t = match tree("fail", 1, t) {
        Ok(t) => t,
        Err(e) => return e,
    };
    FAILED_AT.with(|f| f.set(Some(t.pos)));
    fail(msg.display(), 0, None)
}

unsafe extern "C" fn builtin_kind(_: *const Closure, _: u64, argv: *const Value) -> Value {
    tree("kind", 1, *argv).map_or_else(|e| e, |t| Value::str(kind_of(t).to_string()))
}

unsafe extern "C" fn builtin_name(_: *const Closure, _: u64, argv: *const Value) -> Value {
    tree("name", 1, *argv).map_or_else(|e| e, |t| name_of(t).map_or(Value::NONE, Value::str))
}

unsafe extern "C" fn builtin_parts(_: *const Closure, _: u64, argv: *const Value) -> Value {
    match tree("parts", 1, *argv) {
        Ok(t) => {
            let parts: Vec<Value> = parts_of(t).into_iter().map(Value::syntax).collect();
            array_from(Ty::Any, &parts).unwrap_or_else(|e| e)
        }
        Err(e) => e,
    }
}

unsafe extern "C" fn builtin_expand(_: *const Closure, _: u64, argv: *const Value) -> Value {
    match tree("expand", 1, *argv) {
        Ok(t) => match crate::prelude::expand_here(t) {
            Ok(e) => Value::syntax(e),
            Err(e) => e,
        },
        Err(e) => e,
    }
}

pub fn builtins() -> Vec<crate::graphics::Entry> {
    vec![
        (QUOTE, "fn %quote(template, holes...)", "What `quote { ... }` is compiled into.", VARIADIC, builtin_quote),
        ("ident", "fn ident(name)", "The tree of a name, from a str, for a macro to put into the code it makes: `ident(\"total\")`. Unlike the names a `quote` binds, which are its own, this name is the one the caller's code sees.", 1, builtin_ident),
        ("source", "fn source(tree)", "The code a tree stands for, as Rhom text: `source(quote { a + 1 })` is \"a + 1\".", 1, builtin_source),
        ("fail", "fn fail(tree, message)", "In a macro: stop with an error that says `message`, at the place in the caller's file where the tree was written.", 2, builtin_fail),
        ("kind", "fn kind(tree)", "What kind of code a tree is, as a str: \"name\", \"int\", \"str\", \"call\", \"binary\", \"block\", \"if\", \"let\", \"fn\" and so on.", 1, builtin_kind),
        ("name", "fn name(tree)", "The name in a tree: of a name, a field, the function a call calls, an operator, a function or a `let`; none if it has none.", 1, builtin_name),
        ("parts", "fn parts(tree)", "The trees inside a tree, as an array: a call's arguments, a block's lines, an operator's two sides, and so on.", 1, builtin_parts),
        ("renamed", "fn renamed(declaration, name)", "In a macro: the tree of the same `fn`, `struct` or `enum` under another name, given as a str or the tree of a name: `renamed(f, f.name ++ \"_plain\")`.", 2, builtin_renamed),
        ("with_body", "fn with_body(function, body)", "In a macro: the tree of the same `fn`, its name, parameters and types as written, with another body: `with_body(f, quote { $(f.body) + 1 })`.", 2, builtin_with_body),
        ("expand", "fn expand(tree)", "The tree with its macro calls expanded, to see the code a macro makes: `expand(quote { twice!(x) })`.", 1, builtin_expand),
    ]
}
