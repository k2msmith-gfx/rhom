//! Syntax tree for the core language (stage 1 of the implementation plan).

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Int(i64),
    Float(f64),
    Str(String),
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
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnDef {
    pub name: Option<String>,
    pub params: Vec<Param>,
    pub ret: Option<Type>,
    pub body: Expr,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    pub mutable: bool,
    pub ty: Option<Type>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Type {
    /// `float`, `vec3`, `ptr<void>`
    Name(String, Vec<Type>),
    Array(Box<Type>),
    Map(Box<Type>, Box<Type>),
    Tuple(Vec<Type>),
    Optional(Box<Type>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Pattern {
    Wildcard,
    Bind(String),
    /// A literal: number, string, bool or `none`.
    Literal(Box<Expr>),
    Tuple(Vec<Pattern>),
}
