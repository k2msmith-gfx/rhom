//! Tokens to syntax tree: recursive descent with one precedence table.

use crate::ast::*;
use crate::lexer::{lex, Error, Tok, Token};

type R<T> = Result<T, Error>;

/// Binary operators, loosest binding first. All are left-associative.
const LEVELS: &[&[&str]] = &[
    &["|>"],
    &["||"],
    &["&&"],
    &["==", "!="],
    &["<", "<=", ">", ">="],
    &["..", "..="],
    &["++"],
    &["+", "-"],
    &["*", "/", "%"],
];

/// Parse a whole source text into its top-level forms.
pub fn parse(src: &str) -> R<Vec<Expr>> {
    let mut p = Parser { toks: lex(src)?, pos: 0 };
    let mut forms = Vec::new();
    p.skip_newlines();
    while *p.peek() != Tok::Eof {
        forms.push(p.statement()?);
        if !matches!(p.peek(), Tok::Newline | Tok::Eof) {
            return p.unexpected("end of line");
        }
        p.skip_newlines();
    }
    Ok(forms)
}

struct Parser {
    toks: Vec<Token>,
    pos: usize,
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Int(n) => format!("`{n}`"),
        Tok::Float(x) => format!("`{x}`"),
        Tok::Str(_) => "a string".into(),
        Tok::Ident(s) => format!("`{s}`"),
        Tok::Kw(s) | Tok::Sym(s) => format!("`{s}`"),
        Tok::Newline => "end of line".into(),
        Tok::Eof => "end of input".into(),
    }
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.toks[self.pos].tok
    }

    fn line(&self) -> u32 {
        self.toks[self.pos].line
    }

    fn next(&mut self) -> Tok {
        let t = self.toks[self.pos].tok.clone();
        if self.pos + 1 < self.toks.len() {
            self.pos += 1;
        }
        t
    }

    fn at(&self, sym: &str) -> bool {
        matches!(self.peek(), Tok::Sym(s) if *s == sym)
    }

    fn at_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Tok::Kw(k) if *k == kw)
    }

    fn eat(&mut self, sym: &str) -> bool {
        let hit = self.at(sym);
        if hit {
            self.next();
        }
        hit
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        let hit = self.at_kw(kw);
        if hit {
            self.next();
        }
        hit
    }

    fn expect(&mut self, sym: &str) -> R<()> {
        if self.eat(sym) {
            Ok(())
        } else {
            self.unexpected(&format!("`{sym}`"))
        }
    }

    fn skip_newlines(&mut self) {
        while *self.peek() == Tok::Newline {
            self.next();
        }
    }

    fn unexpected<T>(&self, wanted: &str) -> R<T> {
        Err(Error {
            msg: format!("expected {wanted}, found {}", describe(self.peek())),
            line: self.line(),
            incomplete: *self.peek() == Tok::Eof,
        })
    }

    fn ident(&mut self) -> R<String> {
        match self.peek() {
            Tok::Ident(_) => match self.next() {
                Tok::Ident(s) => Ok(s),
                _ => unreachable!(),
            },
            _ => self.unexpected("a name"),
        }
    }

    /// Comma-separated items up to `close`, which is consumed. A trailing comma is allowed.
    fn list<T>(&mut self, close: &str, mut item: impl FnMut(&mut Self) -> R<T>) -> R<Vec<T>> {
        let mut items = Vec::new();
        while !self.eat(close) {
            items.push(item(self)?);
            if !self.eat(",") && !self.at(close) {
                return self.unexpected(&format!("`,` or `{close}`"));
            }
        }
        Ok(items)
    }

    // Statements

    fn statement(&mut self) -> R<Expr> {
        let line = self.line();
        if self.at_kw("let") || self.at_kw("var") {
            let mutable = self.next() == Tok::Kw("var");
            let pattern = self.pattern()?;
            let ty = if self.eat(":") { Some(self.ty()?) } else { None };
            self.expect("=")?;
            let value = Box::new(self.expr()?);
            return Ok(Expr { kind: ExprKind::Let { mutable, pattern, ty, value }, line });
        }
        let e = self.expr()?;
        if self.at("=") {
            if !matches!(e.kind, ExprKind::Name(_) | ExprKind::Field { .. } | ExprKind::Index { .. }) {
                return Err(Error {
                    msg: "cannot assign to this expression".into(),
                    line,
                    incomplete: false,
                });
            }
            self.next();
            let value = Box::new(self.expr()?);
            return Ok(Expr { kind: ExprKind::Assign { target: Box::new(e), value }, line });
        }
        Ok(e)
    }

    fn block(&mut self) -> R<Expr> {
        let line = self.line();
        self.expect("{")?;
        let mut body = Vec::new();
        loop {
            self.skip_newlines();
            if self.eat("}") {
                break;
            }
            body.push(self.statement()?);
            if !self.at("}") && *self.peek() != Tok::Newline {
                return self.unexpected("end of line or `}`");
            }
        }
        Ok(Expr { kind: ExprKind::Block(body), line })
    }

    // Expressions

    fn expr(&mut self) -> R<Expr> {
        self.binary(0)
    }

    fn binary(&mut self, level: usize) -> R<Expr> {
        if level == LEVELS.len() {
            return self.unary();
        }
        let mut left = self.binary(level + 1)?;
        loop {
            let op = match self.peek() {
                Tok::Sym(s) if LEVELS[level].contains(s) => *s,
                _ => return Ok(left),
            };
            let line = self.line();
            self.next();
            self.skip_newlines(); // an operator at the end of a line continues it
            let right = self.binary(level + 1)?;
            left = Expr {
                kind: ExprKind::Binary { op, left: Box::new(left), right: Box::new(right) },
                line,
            };
        }
    }

    fn unary(&mut self) -> R<Expr> {
        let line = self.line();
        for op in ["-", "!"] {
            if self.eat(op) {
                let expr = Box::new(self.unary()?);
                return Ok(Expr { kind: ExprKind::Unary { op, expr }, line });
            }
        }
        self.postfix()
    }

    fn postfix(&mut self) -> R<Expr> {
        let mut e = self.primary()?;
        loop {
            let line = self.line();
            let kind = if self.eat("(") {
                ExprKind::Call { callee: Box::new(e), args: self.list(")", Self::expr)? }
            } else if self.eat("[") {
                ExprKind::Index { object: Box::new(e), args: self.list("]", Self::expr)? }
            } else if self.eat(".") {
                ExprKind::Field { object: Box::new(e), name: self.ident()? }
            } else {
                return Ok(e);
            };
            e = Expr { kind, line };
        }
    }

    fn primary(&mut self) -> R<Expr> {
        let line = self.line();
        if self.at("{") {
            return self.block();
        }
        let kind = match self.peek().clone() {
            Tok::Int(n) => ExprKind::Int(n),
            Tok::Float(x) => ExprKind::Float(x),
            Tok::Str(s) => ExprKind::Str(s),
            Tok::Ident(s) => ExprKind::Name(s),
            Tok::Kw("true") => ExprKind::Bool(true),
            Tok::Kw("false") => ExprKind::Bool(false),
            Tok::Kw("none") => ExprKind::None,
            Tok::Kw("continue") => ExprKind::Continue,
            Tok::Sym("(") => {
                self.next();
                let mut trailing_comma = false;
                let mut items = Vec::new();
                while !self.eat(")") {
                    items.push(self.expr()?);
                    trailing_comma = self.eat(",");
                    if !trailing_comma && !self.at(")") {
                        return self.unexpected("`,` or `)`");
                    }
                }
                // `(x)` is grouping; `(x,)`, `()` and `(x, y)` are tuples.
                if items.len() == 1 && !trailing_comma {
                    return Ok(items.pop().unwrap());
                }
                return Ok(Expr { kind: ExprKind::Tuple(items), line });
            }
            Tok::Sym("[") => {
                self.next();
                return self.array_or_map(line);
            }
            Tok::Kw("if") => {
                self.next();
                let cond = Box::new(self.expr()?);
                let then = Box::new(self.block()?);
                let els = if self.eat_kw("else") {
                    Some(Box::new(if self.at_kw("if") { self.primary()? } else { self.block()? }))
                } else {
                    None
                };
                return Ok(Expr { kind: ExprKind::If { cond, then, els }, line });
            }
            Tok::Kw("match") => {
                self.next();
                let subject = Box::new(self.expr()?);
                self.expect("{")?;
                let mut arms = Vec::new();
                loop {
                    self.skip_newlines();
                    if self.eat("}") {
                        break;
                    }
                    let pattern = self.pattern()?;
                    self.expect("=>")?;
                    arms.push((pattern, self.expr()?));
                    if !self.at("}") && *self.peek() != Tok::Newline {
                        return self.unexpected("end of line or `}`");
                    }
                }
                return Ok(Expr { kind: ExprKind::Match { subject, arms }, line });
            }
            Tok::Kw("while") => {
                self.next();
                let cond = Box::new(self.expr()?);
                let body = Box::new(self.block()?);
                return Ok(Expr { kind: ExprKind::While { cond, body }, line });
            }
            Tok::Kw("loop") => {
                self.next();
                return Ok(Expr { kind: ExprKind::Loop(Box::new(self.block()?)), line });
            }
            Tok::Kw("for") => {
                self.next();
                let pattern = self.pattern()?;
                if !self.eat_kw("in") {
                    return self.unexpected("`in`");
                }
                let iter = Box::new(self.expr()?);
                // `step` is only a keyword here.
                let step = if matches!(self.peek(), Tok::Ident(s) if s == "step") {
                    self.next();
                    Some(Box::new(self.expr()?))
                } else {
                    None
                };
                let body = Box::new(self.block()?);
                return Ok(Expr { kind: ExprKind::For { pattern, iter, step, body }, line });
            }
            Tok::Kw(kw @ ("break" | "return")) => {
                self.next();
                let ends = matches!(self.peek(), Tok::Newline | Tok::Eof) || self.at("}");
                let value = if ends { None } else { Some(Box::new(self.expr()?)) };
                let kind = if kw == "break" { ExprKind::Break(value) } else { ExprKind::Return(value) };
                return Ok(Expr { kind, line });
            }
            Tok::Kw("fn") => {
                self.next();
                return self.function(line);
            }
            _ => return self.unexpected("an expression"),
        };
        self.next();
        Ok(Expr { kind, line })
    }

    /// After `[`: `[a, b]`, `[k: v, ...]` or the empty map `[:]`.
    fn array_or_map(&mut self, line: u32) -> R<Expr> {
        if self.eat(":") {
            self.expect("]")?;
            return Ok(Expr { kind: ExprKind::Map(Vec::new()), line });
        }
        if self.eat("]") {
            return Ok(Expr { kind: ExprKind::Array(Vec::new()), line });
        }
        let first = self.expr()?;
        if self.eat(":") {
            let mut pairs = vec![(first, self.expr()?)];
            if self.eat(",") {
                pairs.extend(self.list("]", |p| {
                    let k = p.expr()?;
                    p.expect(":")?;
                    Ok((k, p.expr()?))
                })?);
            } else {
                self.expect("]")?;
            }
            return Ok(Expr { kind: ExprKind::Map(pairs), line });
        }
        let mut items = vec![first];
        if self.eat(",") {
            items.extend(self.list("]", Self::expr)?);
        } else {
            self.expect("]")?;
        }
        Ok(Expr { kind: ExprKind::Array(items), line })
    }

    /// After `fn`: an optional name (which may be an operator), parameters, body.
    fn function(&mut self, line: u32) -> R<Expr> {
        let name = match self.peek().clone() {
            Tok::Ident(s) => {
                self.next();
                Some(s)
            }
            Tok::Sym("[") => {
                self.next();
                self.expect("]")?;
                Some(if self.eat("=") { "[]=" } else { "[]" }.to_string())
            }
            Tok::Sym(s) if s == "!" || LEVELS.iter().any(|l| l.contains(&s)) => {
                self.next();
                Some(s.to_string())
            }
            _ => None,
        };
        self.expect("(")?;
        let params = self.list(")", |p| {
            let mutable = p.eat_kw("var");
            let name = p.ident()?;
            let ty = if p.eat(":") { Some(p.ty()?) } else { None };
            Ok(Param { name, mutable, ty })
        })?;
        let ret = if self.eat("->") { Some(self.ty()?) } else { None };
        let body = self.block()?;
        Ok(Expr { kind: ExprKind::Fn(Box::new(FnDef { name, params, ret, body })), line })
    }

    // Types and patterns

    fn ty(&mut self) -> R<Type> {
        let mut t = if self.eat("[") {
            let elem = self.ty()?;
            let t = if self.eat(":") {
                Type::Map(Box::new(elem), Box::new(self.ty()?))
            } else {
                Type::Array(Box::new(elem))
            };
            self.expect("]")?;
            t
        } else if self.eat("(") {
            Type::Tuple(self.list(")", Self::ty)?)
        } else {
            let name = self.ident()?;
            let args = if self.eat("<") { self.list(">", Self::ty)? } else { Vec::new() };
            Type::Name(name, args)
        };
        while self.eat("?") {
            t = Type::Optional(Box::new(t));
        }
        Ok(t)
    }

    fn pattern(&mut self) -> R<Pattern> {
        let line = self.line();
        let literal = |kind| Ok(Pattern::Literal(Box::new(Expr { kind, line })));
        if self.eat("(") {
            return Ok(Pattern::Tuple(self.list(")", Self::pattern)?));
        }
        let negative = self.eat("-");
        match self.next() {
            Tok::Int(n) => literal(ExprKind::Int(if negative { -n } else { n })),
            Tok::Float(x) => literal(ExprKind::Float(if negative { -x } else { x })),
            _ if negative => {
                self.pos -= 1;
                self.unexpected("a number")
            }
            Tok::Str(s) => literal(ExprKind::Str(s)),
            Tok::Kw("true") => literal(ExprKind::Bool(true)),
            Tok::Kw("false") => literal(ExprKind::Bool(false)),
            Tok::Kw("none") => literal(ExprKind::None),
            Tok::Ident(s) if s == "_" => Ok(Pattern::Wildcard),
            Tok::Ident(s) => Ok(Pattern::Bind(s)),
            _ => {
                self.pos -= 1;
                self.unexpected("a pattern")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(src: &str) -> Vec<Expr> {
        parse(src).unwrap_or_else(|e| panic!("line {}: {}", e.line, e.msg))
    }

    #[test]
    fn design_doc_syntax_example() {
        let forms = ok(r#"
// Methods are plain functions; r.at(t) is sugar for at(r, t)
fn at(r: Ray, t: float) -> vec3 { r.origin + r.dir * t }

fn hit(s: Sphere, r: Ray) -> float? {
    let oc   = r.origin - s.center
    let b    = dot(oc, r.dir)
    let disc = b*b - dot(oc, oc) + s.radius * s.radius
    if disc < 0 { none } else { -b - sqrt(disc) }
}

fn shade(scene, r) {
    match nearest(scene, r) {
        none   => sky(r.dir)
        (s, t) => {
            let n = normalize(r.at(t) - s.center)
            s.albedo * max(dot(n, sun), 0.0)
        }
    }
}

let brighten = fn(k) { fn(c) { c * k } }
let out = pixels |> map(brighten(1.2)) |> filter(visible)
"#);
        assert_eq!(forms.len(), 5);
    }

    #[test]
    fn loops_indexing_and_collections() {
        let forms = ok(r#"
for x in 0..width { row[x] = shade(x) }
for i in 0..=10 step 2 { print(i) }
while t < t_max { t = t + dt }
let root = loop {
    let next = refine(guess)
    if abs(next - guess) < 1e-6 { break next }
    guess = next
}
img[x, y] = color
fn [](g: Grid, x: int, y: int) -> float { g.cells[y * g.width + x] }
fn []=(g: Grid, x: int, y: int, v: float) { g.cells[y * g.width + x] = v }
fn +(a: Color, b: Color) -> Color { Color(a.rgb + b.rgb) }
var counts: [int: int] = [:]
var materials = ["stone": grey, "glass": clear]
let mixed = [1, "two", vec3(3, 3, 3)]
fn fill(var a: [float], v: float) { a }
"#);
        assert_eq!(forms.len(), 12);
    }

    #[test]
    fn precedence_and_grouping() {
        let e = &ok("1 + 2 * 3")[0];
        let ExprKind::Binary { op: "+", right, .. } = &e.kind else { panic!("{e:?}") };
        assert!(matches!(right.kind, ExprKind::Binary { op: "*", .. }));
        assert!(matches!(ok("(1)")[0].kind, ExprKind::Int(1)));
        assert!(matches!(&ok("(1, 2)")[0].kind, ExprKind::Tuple(t) if t.len() == 2));
        // A call needs its `(` on the same line.
        assert_eq!(ok("f\n(1, 2)").len(), 2);
    }

    #[test]
    fn incomplete_input_is_distinguished_from_errors() {
        for src in ["fn area(r) {", "let x = 1 +", "f(1,", "[1, 2"] {
            assert!(parse(src).unwrap_err().incomplete, "{src}");
        }
        for src in ["let = 3", "f(1))", "1 = 2", "fn f() { a b }"] {
            assert!(!parse(src).unwrap_err().incomplete, "{src}");
        }
    }
}
