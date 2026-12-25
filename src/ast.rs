//! Syntax tree for the core language.

use crate::diag::Pos;
use crate::ffi::CType;

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Int(i64),
    Float(f64),
    Str(String),
    Char(char),
    Bool(bool),
    None,
    Name(String),
    Tuple(Vec<Expr>),
    Array(Vec<Expr>),
    Map(Vec<(Expr, Expr)>),
    Unary { op: &'static str, expr: Box<Expr> },
    /// Includes `|>`, `..` and `..=`; later passes rewrite those.
    Binary { op: &'static str, left: Box<Expr>, right: Box<Expr> },
    Call { callee: Box<Expr>, args: Vec<Expr> },
    /// `name: value` among the values that make a struct.
    Named { name: String, value: Box<Expr> },
    Field { object: Box<Expr>, name: String },
    Index { object: Box<Expr>, args: Vec<Expr> },
    Block(Vec<Expr>),
    If { cond: Box<Expr>, then: Box<Expr>, els: Option<Box<Expr>> },
    Match { subject: Box<Expr>, arms: Vec<(Pattern, Expr)> },
    /// With a name: a global definition. Without: a closure value.
    Fn(Box<FnDef>),
    Let { mutable: bool, pattern: Pattern, ty: Option<Type>, value: Box<Expr> },
    Assign { target: Box<Expr>, value: Box<Expr> },
    While { cond: Box<Expr>, body: Box<Expr> },
    Loop(Box<Expr>),
    For { pattern: Pattern, iter: Box<Expr>, step: Option<Box<Expr>>, body: Box<Expr> },
    Break(Option<Box<Expr>>),
    Continue,
    Return(Option<Box<Expr>>),
    /// `try body catch e { handler }`; without `catch`, the value of `try body`
    /// is the body's, or the `Error` that stopped it.
    Try { body: Box<Expr>, name: Option<String>, handler: Option<Box<Expr>> },
    /// `time!("render") { ... }`: a call of the macro `time!`, whose
    /// arguments are trees. A block after the call is its last argument.
    /// `callee` is a name, or `module.name`. Expanded before code is made.
    MacroCall { callee: Box<Expr>, args: Vec<Expr> },
    /// `quote { ... }`: the tree of the code inside, as a value.
    Quote(Box<Expr>),
    /// `$x` or `$(expr)` inside a quote: the tree that the value is.
    Unquote(Box<Expr>),
    /// `$...xs` inside a quote: each tree of the array, in a list of them.
    Splice(Box<Expr>),
    /// In a quote's template, where the hole with this number is filled.
    Hole(u32),
    // The rest are only forms at the top level of a file or at the prompt.
    Struct(Box<StructDecl>),
    /// `enum Shape { Circle(r: float), Empty }`
    Enum(Box<EnumDecl>),
    /// `pub` before a definition: other modules may use the name.
    Pub(Box<Expr>),
    /// `import a.b`, `import a.b as c`, `import a.b { x, y }`
    Import { module: String, alias: Option<String>, names: Vec<(String, Pos)> },
    /// `in a.b`: the forms that follow are compiled in that module.
    In(String),
    /// `reload a.b`: evaluate the module's file again.
    Reload(String),
    /// `reset a.b`: give every `var` of the module its starting value again.
    Reset(String),
    /// `seal` or `seal m`: the module's functions call each other directly.
    Seal(Option<String>),
    /// `lib sdl = "SDL3"`: open a shared library.
    Lib { name: String, path: String },
    /// `extern fn f(x: i32) -> i32 from sdl`: a C function.
    Extern(Box<ExternDecl>),
    /// The body of the function that an `extern fn` becomes: call the C
    /// function at `address` with the function's parameters.
    CCall(Box<CCall>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExternDecl {
    pub name: String,
    /// What the `///` lines before it say.
    pub doc: Option<String>,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub lib: Option<(String, Pos)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CCall {
    pub name: String,
    pub address: u64,
    pub params: Vec<(String, CType)>,
    pub ret: CType,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StructDecl {
    pub name: String,
    /// What the `///` lines before it say.
    pub doc: Option<String>,
    pub fields: Vec<Param>,
}

/// An enum: a type whose values are each one of its kinds, the variants.
/// Each variant is a struct of its own.
#[derive(Debug, Clone, PartialEq)]
pub struct EnumDecl {
    pub name: String,
    /// What the `///` lines before it say.
    pub doc: Option<String>,
    /// Each with where it is written. One with no fields is a single value, such as `Empty`.
    pub variants: Vec<(StructDecl, Pos)>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnDef {
    pub name: Option<String>,
    /// What the `///` lines before it say.
    pub doc: Option<String>,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub body: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    pub pos: Pos,
    pub mutable: bool,
    pub ty: Option<Type>,
    /// `= value` after a field of a struct or a parameter of a function: what it holds when none is given.
    pub default: Option<Expr>,
    /// For a field, what the `///` lines before it say.
    pub doc: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    /// `float`, `vec3`, `ptr<void>`
    Name(String, Vec<Type>),
    Array(Box<Type>),
    Map(Box<Type>, Box<Type>),
    Tuple(Vec<Type>),
    Optional(Box<Type>),
    /// `fn(i32, i32) -> bool`: a function that C calls.
    Fn(Vec<Type>, Option<Box<Type>>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Pattern {
    Wildcard,
    Bind(String),
    /// A literal: number, string, bool or `none`.
    Literal(Box<Expr>),
    Tuple(Vec<Pattern>),
    /// `Circle(r)`: a struct, or a variant of an enum, with patterns for its first fields.
    Struct(String, Vec<Pattern>),
}

impl std::fmt::Display for Type {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let list = |items: &[Type]| items.iter().map(Type::to_string).collect::<Vec<_>>().join(", ");
        match self {
            Type::Name(name, args) if args.is_empty() => write!(f, "{name}"),
            Type::Name(name, args) => write!(f, "{name}<{}>", list(args)),
            Type::Array(item) => write!(f, "[{item}]"),
            Type::Map(key, value) => write!(f, "[{key}: {value}]"),
            Type::Tuple(items) => write!(f, "({})", list(items)),
            Type::Optional(inner) => write!(f, "{inner}?"),
            Type::Fn(params, None) => write!(f, "fn({})", list(params)),
            Type::Fn(params, Some(ret)) => write!(f, "fn({}) -> {ret}", list(params)),
        }
    }
}

impl std::fmt::Display for FnDef {
    /// The function's heading: `fn area(r: float) -> float`.
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let params: Vec<String> = self
            .params
            .iter()
            .map(|p| {
                let var = if p.mutable { "var " } else { "" };
                let param = match &p.ty {
                    Some(ty) => format!("{var}{}: {ty}", p.name),
                    None => format!("{var}{}", p.name),
                };
                match &p.default {
                    Some(default) => format!("{param} = {}", default.shown()),
                    None => param,
                }
            })
            .collect();
        write!(f, "fn {}({})", self.name.as_deref().unwrap_or(""), params.join(", "))?;
        match &self.ret {
            Some(ty) => write!(f, " -> {ty}"),
            None => Ok(()),
        }
    }
}

impl Expr {
    /// A default as `describe` shows it: as written if it is simple, `...` if not.
    pub fn shown(&self) -> String {
        match &self.kind {
            ExprKind::Int(n) => n.to_string(),
            ExprKind::Float(x) => format!("{x:?}"),
            ExprKind::Str(s) => format!("{s:?}"),
            ExprKind::Char(c) => crate::value::show_char(*c),
            ExprKind::Bool(b) => b.to_string(),
            ExprKind::None => "none".into(),
            ExprKind::Name(name) => name.clone(),
            ExprKind::Unary { op, expr } => format!("{op}{}", expr.shown()),
            ExprKind::Field { object, name } => format!("{}.{name}", object.shown()),
            ExprKind::Call { callee, args } => format!("{}({})", callee.shown(), args.iter().map(Expr::shown).collect::<Vec<_>>().join(", ")),
            ExprKind::Named { name, value } => format!("{name}: {}", value.shown()),
            _ => "...".into(),
        }
    }
}

/// The module of the built-in names, which every module sees.
pub const PRELUDE: &str = "";

/// The expressions directly inside `e`.
pub fn children(e: &Expr) -> Vec<&Expr> {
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

