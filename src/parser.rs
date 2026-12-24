//! Tokens to syntax tree: recursive descent with one precedence table.

use crate::ast::*;
use crate::diag::{from_another_language, Diagnostic, Pos};
use crate::lexer::{lex, Piece, Tok, Token};

type R<T> = Result<T, Diagnostic>;

/// Binary operators, loosest binding first. All are left-associative.
pub const LEVELS: &[&[&str]] = &[
    &["||"],
    &["&&"],
    &["==", "!="],
    &["<", "<=", ">", ">="],
    // Tighter than comparisons, as in Elixir, so `xs |> sum > 3` compares the sum.
    &["|>"],
    &["..", "..="],
    &["++"],
    // Bit operators on ints, tighter than comparisons, as in Python and Rust.
    &["|"],
    &["^"],
    &["&"],
    // `>>` and `>>>` are `>`s written together, so that `ptr<ptr<u8>>` still closes two types.
    &["<<", ">>", ">>>"],
    &["+", "-"],
    &["*", "/", "%"],
];

/// The level of `..` and `..=` in LEVELS.
const RANGE: usize = 5;

/// Parse a whole source text into its top-level forms.
pub fn parse(src: &str) -> R<Vec<Expr>> {
    let lexed = lex(src)?;
    let mut p = Parser { toks: lexed.tokens, i: 0, unclosed: lexed.unclosed, docs: lexed.docs, quoting: false, condition: false };
    let mut forms = Vec::new();
    p.skip_newlines();
    while *p.peek() != Tok::Eof {
        forms.push(p.statement()?);
        if !matches!(p.peek(), Tok::Newline | Tok::Eof) {
            return p.unexpected("end of line");
        }
        p.skip_newlines();
    }
    unused_negation(&forms)?;
    Ok(forms)
}

/// A type from its text, as a tree's `.types` gives it: `float`, `[vec3]`.
pub fn parse_type(src: &str) -> Option<Type> {
    let lexed = lex(src).ok()?;
    let mut p = Parser { toks: lexed.tokens, i: 0, unclosed: lexed.unclosed, docs: lexed.docs, quoting: false, condition: false };
    let ty = p.ty().ok()?;
    matches!(p.peek(), Tok::Eof).then_some(ty)
}

/// Whether `e` can name a macro before a `!`: `time`, or `geo.time`.
fn is_macro_name(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Name(_) => true,
        ExprKind::Field { object, .. } => matches!(object.kind, ExprKind::Name(_)),
        _ => false,
    }
}

/// The macro's name as written: `time`, or `geo.time`.
pub fn macro_name(e: &Expr) -> String {
    match &e.kind {
        ExprKind::Name(n) => n.clone(),
        ExprKind::Field { object, name } => format!("{}.{name}", macro_name(object)),
        _ => String::new(),
    }
}

/// A line that starts with `-` is a value of its own. Before another line its
/// value is lost, which is almost always a subtraction meant to continue the
/// line above: `let b = a` then `- 2` on the next line.
fn unused_negation(statements: &[Expr]) -> R<()> {
    let Some((_, before_last)) = statements.split_last() else { return Ok(()) };
    match before_last.iter().find(|s| matches!(s.kind, ExprKind::Unary { op: "-", .. })) {
        Some(s) => Err(Diagnostic::new("this line starts with `-`, so it is a value of its own, and nothing uses it", s.pos)
            .hint("to subtract from the line above, end that line with `-` instead, or put both on one line")),
        None => Ok(()),
    }
}

/// A string with `{...}` in it, as the text and the values joined with `++`:
/// `"n = {n}"` is `"n = " ++ str(n)`, and `"{ms:.2}"` is `str(ms, ".2")`.
fn template(pieces: &[Piece], pos: Pos) -> R<Expr> {
    let at = |kind| Expr { kind, pos };
    let mut joined: Option<Expr> = None;
    for piece in pieces {
        let part = match piece {
            Piece::Text(t) if t.is_empty() => continue,
            Piece::Text(t) => at(ExprKind::Str(t.clone())),
            Piece::Code { src, pos: start, format } => {
                // The code is read on its own, then its positions are moved to where it is in the file.
                let mut lexed = lex(src).map_err(|d| moved(d, *start))?;
                for t in &mut lexed.tokens {
                    t.pos = shifted(t.pos, *start);
                }
                // The end of the code is the `}` after it.
                let brace = Pos { line: start.line, col: start.col + src.chars().count() as u32 };
                if let Some(end) = lexed.tokens.last_mut().filter(|t| t.tok == Tok::Eof) {
                    end.pos = brace;
                }
                let at_brace = |mut d: Diagnostic| {
                    if d.pos == brace {
                        d.msg = d.msg.replace("end of input", "`}`");
                    }
                    d
                };
                let mut p = Parser { toks: lexed.tokens, i: 0, unclosed: None, docs: Default::default(), quoting: false, condition: false };
                let value = p.expr().map_err(at_brace)?;
                if *p.peek() != Tok::Eof {
                    return p.unexpected::<Expr>("`}`").map_err(|d| {
                        d.hint("between `{` and `}` goes one value, as in `\"{a + b}\"`; a format follows a colon, as in `{x:.2}`")
                    });
                }
                let mut args = vec![value];
                if let Some(f) = format {
                    args.push(Expr { kind: ExprKind::Str(f.clone()), pos: *start });
                }
                at(ExprKind::Call { callee: Box::new(at(ExprKind::Name("str".into()))), args })
            }
        };
        joined = Some(match joined {
            None => part,
            Some(left) => at(ExprKind::Binary { op: "++", left: Box::new(left), right: Box::new(part) }),
        });
    }
    Ok(joined.unwrap_or_else(|| at(ExprKind::Str(String::new()))))
}

/// A position in code read on its own, as a position in the file, where the code starts at `start`.
fn shifted(p: Pos, start: Pos) -> Pos {
    if p.line == 1 { Pos { line: start.line, col: start.col + p.col - 1 } } else { Pos { line: start.line + p.line - 1, col: p.col } }
}

fn moved(mut d: Diagnostic, start: Pos) -> Diagnostic {
    d.pos = shifted(d.pos, start);
    d
}

struct Parser {
    toks: Vec<Token>,
    i: usize,
    /// The innermost bracket left open at the end of the text.
    unclosed: Option<(char, Pos)>,
    /// The `///` lines before a token, by the token's index.
    docs: std::collections::HashMap<usize, String>,
    /// Inside `quote { ... }`, where `$` fills in a tree.
    quoting: bool,
    /// In the condition of an `if` or `while`, the value of a `for` or the
    /// subject of a `match`, where a `{` starts the body: a macro call there
    /// takes no block after it.
    condition: bool,
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Int(n) => format!("`{n}`"),
        Tok::Float(x) => format!("`{x}`"),
        Tok::Str(_) | Tok::Template(_) => "a string".into(),
        Tok::Char(c) => format!("`{}`", crate::value::show_char(*c)),
        Tok::Ident(s) => format!("`{s}`"),
        Tok::Kw(s) | Tok::Sym(s) => format!("`{s}`"),
        Tok::Newline => "end of line".into(),
        Tok::Eof => "end of input".into(),
    }
}

impl Parser {
    fn peek(&self) -> &Tok {
        &self.toks[self.i].tok
    }

    fn pos(&self) -> Pos {
        self.toks[self.i].pos
    }

    fn next(&mut self) -> Tok {
        let t = self.toks[self.i].tok.clone();
        if self.i + 1 < self.toks.len() {
            self.i += 1;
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

    /// The error for a token that cannot come next, with a hint when the cause is recognisable.
    fn unexpected<T>(&self, wanted: &str) -> R<T> {
        let found = self.peek();
        let previous = self.i.checked_sub(1).map(|i| &self.toks[i].tok);
        let mut d = Diagnostic::new(format!("expected {wanted}, found {}", describe(found)), self.pos());
        d.incomplete = *found == Tok::Eof;
        let word = |t: &Tok| match t {
            Tok::Ident(s) => from_another_language(s),
            _ => None,
        };
        let hint = match (found, wanted) {
            (Tok::Eof, _) => self.unclosed.map(|(open, at)| {
                let close = match open {
                    '(' => ')',
                    '[' => ']',
                    _ => '}',
                };
                format!("the `{open}` on line {} is never closed; add the missing `{close}`", at.line)
            }),
            (Tok::Sym(":"), "`{`") => Some("the body of a block goes between braces: `if x > 0 { ... }`".into()),
            (Tok::Sym("="), "`{`") => Some("`=` assigns; to compare two values write `==`".into()),
            (Tok::Kw("else"), _) => Some("`else` follows the `}` of an `if`; at the prompt each line runs when it is whole, so there write `} else {` on one line".into()),
            (Tok::Sym("="), "end of line" | "end of line or `}`") => {
                Some("only a name can be assigned to; to compare two values write `==`".into())
            }
            (Tok::Sym("{"), "end of line" | "end of line or `}`") => {
                Some("a `{` starts a block only after `fn`, `if`, `else`, `match`, `while`, `loop` or `for`".into())
            }
            (Tok::Sym(op @ ("|>" | "." | "+" | "*" | "/" | "%" | "++" | "&&" | "||" | "==" | "!=" | "<=" | ">=" | "<" | ">")), "an expression") => Some(format!(
                "`{op}` goes between two values; in a file a line that starts with it carries on the line before, but at the prompt each line runs when it is whole, so end the line before with `{op}` instead"
            )),
            (Tok::Sym(")" | "]" | "}"), "an expression") => Some(format!("a value is missing before this {}", describe(found))),
            (Tok::Sym(")" | "]" | "}"), _) => Some(format!("there is no opening bracket for this {}; remove it, or add the opening one", describe(found))),
            _ => previous.and_then(word).or_else(|| word(found)).map(str::to_string),
        };
        d.hint = hint.or_else(|| self.likely_meant(found, wanted));
        Err(d)
    }

    /// A hint for a mistake that a student often makes, from the token found,
    /// what was wanted, and the tokens before.
    fn likely_meant(&self, found: &Tok, wanted: &str) -> Option<String> {
        let back = |n: usize| self.i.checked_sub(n).map(|i| &self.toks[i].tok);
        let ended = matches!(found, Tok::Eof | Tok::Newline);
        let value = matches!(found, Tok::Int(_) | Tok::Float(_) | Tok::Str(_) | Tok::Char(_) | Tok::Template(_) | Tok::Ident(_));
        Some(match (found, wanted, back(1)) {
            (_, "an expression", Some(Tok::Sym("++"))) if ended => "Rhom has no `++` that adds one: write `x += 1`; `++` joins strs and arrays".into(),
            (_, "an expression", Some(Tok::Sym("-"))) if ended && back(2) == Some(&Tok::Sym("-")) => "Rhom has no `--` that takes one away: write `x -= 1`".into(),
            (_, "an expression", Some(Tok::Sym(op))) if ended => format!("the line ends after `{op}`, which needs a value on its right"),
            (Tok::Sym("="), "an expression", Some(Tok::Sym(op @ ("==" | "!=")))) => format!("compare with `{op}`; Rhom has no `{op}=`, since `==` never converts one type to another"),
            (Tok::Sym("|"), "an expression", _) => "a function without a name is written `fn(x) { x * 2 }`".into(),
            (Tok::Sym("=>"), _, _) => "`=>` is for the cases of a `match`; a function without a name is written `fn(x) { x * 2 }`".into(),
            (Tok::Sym("?"), _, _) => "Rhom has no `? :`, because `if` gives a value: `if x { 1 } else { 2 }`".into(),
            (Tok::Sym("->" | ":"), "`=>`", _) => "each case of a `match` is written `pattern => value`".into(),
            (_, "a pattern", Some(Tok::Kw(word @ ("let" | "var")))) => format!("after `{word}` comes the new name, then `=` and its value: `{word} x = 3`"),
            (_, "a name", Some(Tok::Sym("->"))) => "after `->` comes the type of the result, as in `-> float`; with no type, leave the `->` out".into(),
            (_, "a name", Some(Tok::Sym(":"))) => "a type goes after the colon, as in `let x: int = 1`; or leave out both".into(),
            (_, "a name", Some(Tok::Kw("import"))) => "the module's name goes after `import`, as in `import math`".into(),
            (_, "a name", Some(Tok::Sym("."))) => "after `.` comes the name of a field or a function, as in `p.x` or `xs.len()`".into(),
            (_, "`{`", Some(Tok::Kw("else"))) => "`else` is followed by a block, as in `else { 2 }`, or by another `if`".into(),
            (_, "`{`", _) => "a block goes between braces here: `{ ... }`".into(),
            (_, "`,` or `)`", _) if value => "the values between brackets are separated by commas: `f(a, b)`".into(),
            (_, "`]`" | "`,` or `]`", _) if value => "the elements of an array are separated by commas: `[1, 2]`".into(),
            (Tok::Kw(_), "end of line" | "end of line or `}`", _) => "each statement goes on a line of its own".into(),
            (_, "end of line" | "end of line or `}`", Some(Tok::Ident(name))) if value => format!("to call `{name}`, put the values in brackets: `{name}(...)`"),
            _ => return None,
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

    /// A name that is bound: a parameter. In a quote `$x` stands for the name the tree x holds.
    fn binding(&mut self) -> R<String> {
        if self.quoting && self.eat("$") {
            return Ok(format!("${}", self.ident()?));
        }
        self.ident()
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

    /// One of the values in a call: `value`, or `name: value` for a field of a struct.
    fn argument(&mut self) -> R<Expr> {
        self.skip_newlines();
        let named = matches!(self.peek(), Tok::Ident(_)) && matches!(self.toks.get(self.i + 1).map(|t| &t.tok), Some(Tok::Sym(":")));
        let e = if named {
            let pos = self.pos();
            let name = self.ident()?;
            self.eat(":");
            self.skip_newlines();
            Expr { kind: ExprKind::Named { name, value: Box::new(self.expr()?) }, pos }
        } else {
            self.expr()?
        };
        self.skip_newlines();
        Ok(e)
    }

    // Statements

    /// `a.b.c`, the name of a module.
    fn module_path(&mut self) -> R<String> {
        let mut path = self.ident()?;
        while self.eat(".") {
            path = format!("{path}.{}", self.ident()?);
        }
        Ok(path)
    }

    /// A form that only the top level has, if one starts here.
    fn top_level(&mut self) -> R<Option<Expr>> {
        let pos = self.pos();
        let next = self.toks.get(self.i + 1).map(|t| t.tok.clone());
        let kind = if self.eat_kw("pub") {
            let c_function = matches!((self.peek(), &next), (Tok::Ident(word), _) if word == "extern") && matches!(self.toks.get(self.i + 1).map(|t| &t.tok), Some(Tok::Kw("fn")));
            if c_function {
                let inner = self.top_level()?.expect("an `extern fn` starts here");
                return Ok(Some(Expr { kind: ExprKind::Pub(Box::new(inner)), pos }));
            }
            if !(self.at_kw("fn") || self.at_kw("struct") || self.at_kw("enum") || self.at_kw("let") || self.at_kw("var") || self.at_kw("macro")) {
                return self.unexpected::<Option<Expr>>("`fn`, `macro`, `struct`, `enum`, `let`, `var` or `extern fn`").map_err(|d| d.hint("`pub` goes before a definition, to let other modules use it: `pub fn area(r) { ... }`"));
            }
            let inner = self.statement()?;
            if matches!(&inner.kind, ExprKind::Fn(def) if def.name.is_none()) {
                return Err(Diagnostic::new("`pub` needs a function with a name", inner.pos).hint("write `pub fn name(...) { ... }`"));
            }
            ExprKind::Pub(Box::new(inner))
        } else if self.eat_kw("macro") {
            // A macro is a function named with its `!`, run when code that calls it is compiled.
            let name = self.ident()?;
            let f = self.function_rest(pos, Some(format!("{name}!")))?;
            if let ExprKind::Fn(def) = &f.kind {
                if let Some(p) = def.params.iter().find(|p| p.ty.is_some() || p.default.is_some() || p.mutable) {
                    return Err(Diagnostic::new(format!("the parameter `{}` of a macro has a type, a default or `var`", p.name), p.pos)
                        .hint(format!("a macro is given the code written in its call, as trees: write its parameters as names alone, as in `macro {name}(cond, body) {{ ... }}`")));
                }
                if def.ret.is_some() {
                    return Err(Diagnostic::new("a macro has no result type", f.pos).hint("a macro gives back a tree, the code to compile in place of its call: leave out the `->`"));
                }
            }
            return Ok(Some(f));
        } else if self.eat_kw("struct") {
            let name = self.ident()?;
            if self.at("(") {
                return self.unexpected::<Option<Expr>>("`{`").map_err(|d| d.hint(format!("the fields of a struct go between braces: `struct {name} {{ x: float, y: float }}`")));
            }
            self.expect("{")?;
            let fields = self.fields("}")?;
            ExprKind::Struct(Box::new(StructDecl { name, doc: None, fields }))
        } else if self.eat_kw("enum") {
            let name = self.ident()?;
            self.expect("{")?;
            let mut variants: Vec<(StructDecl, Pos)> = Vec::new();
            loop {
                self.skip_newlines();
                if self.eat("}") {
                    break;
                }
                let pos = self.pos();
                let doc = self.docs.get(&self.i).cloned();
                let variant = self.ident()?;
                if self.at("{") {
                    return self.unexpected::<Option<Expr>>("`(`, `,` or a line end")
                        .map_err(|d| d.hint(format!("the fields of a kind of enum go between brackets: `{variant}(x: float, y: float)`")));
                }
                let fields = if self.eat("(") { self.fields(")")? } else { Vec::new() };
                if variants.iter().any(|(v, _)| v.name == variant) {
                    return Err(Diagnostic::new(format!("`{variant}` is named twice in `enum {name}`"), pos).hint("give each kind its own name"));
                }
                variants.push((StructDecl { name: variant, doc, fields }, pos));
                // Kinds are separated by commas, by line ends, or by both.
                if !self.eat(",") && !self.at("}") && *self.peek() != Tok::Newline {
                    return self.unexpected("`,` or `}`");
                }
            }
            if variants.is_empty() {
                return Err(Diagnostic::new(format!("`enum {name}` has no kinds"), pos).hint(format!("list the kinds it can be between the braces: `enum {name} {{ Red, Green, Blue }}`")));
            }
            ExprKind::Enum(Box::new(EnumDecl { name, doc: None, variants }))
        } else if self.eat_kw("import") {
            let module = self.module_path()?;
            let alias = if matches!(self.peek(), Tok::Ident(s) if s == "as") {
                self.next();
                Some(self.ident()?)
            } else {
                None
            };
            let names = if self.eat("{") {
                self.list("}", |p| {
                    p.skip_newlines();
                    let pos = p.pos();
                    let mut name = p.ident()?;
                    // `import geo { time! }`: a macro.
                    if p.eat("!") {
                        name.push('!');
                    }
                    p.skip_newlines();
                    Ok((name, pos))
                })?
            } else {
                Vec::new()
            };
            ExprKind::Import { module, alias, names }
        } else if self.at_kw("in") {
            self.next();
            ExprKind::In(self.module_path()?)
        } else if matches!((self.peek(), &next), (Tok::Ident(word), Some(Tok::Kw("fn"))) if word == "extern") {
            self.next();
            self.next();
            const SHAPE: &str = "a C function is declared with its types: `extern fn name(x: i32, text: cstr) -> f64 from library`";
            let name = self.ident().map_err(|d| d.hint(SHAPE))?;
            self.expect("(")?;
            let params = self.list(")", |p| {
                p.skip_newlines();
                let pos = p.pos();
                let name = p.ident()?;
                if !p.eat(":") {
                    return Err(Diagnostic::new(format!("parameter `{name}` of a C function needs a type"), pos).hint(format!("write `{name}: i32`; the types C takes are {}", crate::ffi::C_TYPES)));
                }
                let ty = Some(p.ty()?);
                p.skip_newlines();
                Ok(Param { name, pos, mutable: false, ty, default: None, doc: None })
            })?;
            let ret = if self.eat("->") { Some(self.ty()?) } else { None };
            let lib = if matches!(self.peek(), Tok::Ident(s) if s == "from") {
                self.next();
                let pos = self.pos();
                Some((self.ident()?, pos))
            } else {
                None
            };
            if self.at("{") {
                return self.unexpected::<Option<Expr>>("the end of the line").map_err(|d| d.hint("an `extern fn` has no body: the function is in the C library"));
            }
            ExprKind::Extern(Box::new(ExternDecl { name, doc: None, params, ret, lib }))
        } else if matches!((self.peek(), &next), (Tok::Ident(word), Some(Tok::Ident(_))) if word == "lib") {
            self.next();
            let name = self.ident()?;
            const SHAPE: &str = "a library is opened with `lib sdl = \"SDL3\"`: a name for it, then the library's name or path";
            self.expect("=").map_err(|d| d.hint(SHAPE))?;
            let path = match self.next() {
                Tok::Str(s) => s,
                _ => {
                    self.i -= 1;
                    return self.unexpected::<Option<Expr>>("the library's name in quotes").map_err(|d| d.hint(SHAPE));
                }
            };
            ExprKind::Lib { name, path }
        } else if matches!((self.peek(), &next), (Tok::Ident(word), None | Some(Tok::Newline | Tok::Eof)) if word == "seal") {
            // `seal` alone on a line seals the module it is in.
            self.next();
            ExprKind::Seal(None)
        } else if let (Tok::Ident(word), Some(Tok::Ident(_))) = (self.peek().clone(), next) {
            // `reload` and `reset` are words only here: before a module name.
            match word.as_str() {
                "reload" => {
                    self.next();
                    ExprKind::Reload(self.module_path()?)
                }
                "reset" => {
                    self.next();
                    ExprKind::Reset(self.module_path()?)
                }
                "seal" => {
                    self.next();
                    ExprKind::Seal(Some(self.module_path()?))
                }
                _ => return Ok(None),
            }
        } else {
            return Ok(None);
        };
        Ok(Some(Expr { kind, pos }))
    }

    /// The fields of a struct or of a kind of enum, up to `close`: each a
    /// name, perhaps a type and a default, separated by commas, by line
    /// ends, or by both.
    fn fields(&mut self, close: &str) -> R<Vec<Param>> {
        let mut fields = Vec::new();
        loop {
            self.skip_newlines();
            if self.eat(close) {
                return Ok(fields);
            }
            let pos = self.pos();
            let doc = self.docs.get(&self.i).cloned();
            let field = self.ident()?;
            let ty = if self.eat(":") { Some(self.ty()?) } else { None };
            let default = if self.eat("=") { Some(self.expr()?) } else { None };
            // A field that may be none is none unless it is given.
            let default = default.or_else(|| matches!(ty, Some(Type::Optional(_))).then(|| Expr { kind: ExprKind::None, pos }));
            fields.push(Param { name: field, pos, mutable: false, ty, default, doc });
            if !self.eat(",") && !self.at(close) && *self.peek() != Tok::Newline {
                return self.unexpected(&format!("`,` or `{close}`"));
            }
        }
    }

    fn statement(&mut self) -> R<Expr> {
        let doc = self.docs.get(&self.i).cloned();
        let mut form = self.plain_statement()?;
        // `///` lines before a definition document it.
        if let Some(doc) = doc {
            let inner = match &mut form.kind {
                ExprKind::Pub(inner) => &mut inner.kind,
                other => other,
            };
            match inner {
                ExprKind::Fn(def) if def.name.is_some() => def.doc = Some(doc),
                ExprKind::Struct(decl) => decl.doc = Some(doc),
                ExprKind::Enum(decl) => decl.doc = Some(doc),
                ExprKind::Extern(decl) => decl.doc = Some(doc),
                _ => {}
            }
        }
        Ok(form)
    }

    /// Whether a macro's line starts here, before a declaration: `memo!` or
    /// `geo.memo!` alone on its line, then a `fn` with a name, a `struct`, an
    /// `enum`, either with `pub`, or another such line. Gives how many
    /// tokens the macro's name takes.
    fn declaration_macro_ahead(&self) -> Option<usize> {
        let tok = |k: usize| self.toks.get(k).map(|t| &t.tok);
        let mut k = self.i;
        let mut first = None;
        loop {
            let start = k;
            if !matches!(tok(k), Some(Tok::Ident(_))) {
                break;
            }
            k += 1;
            if tok(k) == Some(&Tok::Sym(".")) && matches!(tok(k + 1), Some(Tok::Ident(_))) {
                k += 2;
            }
            if tok(k) != Some(&Tok::Sym("!")) || tok(k + 1) != Some(&Tok::Newline) {
                return None;
            }
            first.get_or_insert(k - start);
            k += 2;
        }
        first?;
        if tok(k) == Some(&Tok::Kw("pub")) {
            k += 1;
        }
        match tok(k) {
            Some(Tok::Kw("struct" | "enum")) => first,
            // `fn` alone starts a function without a name, a value.
            Some(Tok::Kw("fn")) if tok(k + 1) != Some(&Tok::Sym("(")) => first,
            _ => None,
        }
    }

    /// `memo!` on the line before a declaration: a call of the macro with
    /// the declaration as its tree. A `pub` stays outside the call, so the
    /// macro is given the declaration alone and what it makes is public.
    fn declaration_macro(&mut self, name_tokens: usize) -> R<Expr> {
        let pos = self.pos();
        let doc = self.docs.get(&self.i).cloned();
        let first = self.ident()?;
        let mut callee = Expr { kind: ExprKind::Name(first), pos };
        if name_tokens == 3 {
            self.next();
            callee = Expr { kind: ExprKind::Field { object: Box::new(callee), name: self.ident()? }, pos };
        }
        self.next(); // the `!`
        self.skip_newlines();
        let (public, mut declaration) = match self.statement()? {
            Expr { kind: ExprKind::Pub(inner), .. } => (true, *inner),
            other => (false, other),
        };
        if let Some(doc) = doc {
            fn document(e: &mut Expr, doc: String) {
                match &mut e.kind {
                    ExprKind::MacroCall { args, .. } => {
                        if let Some(last) = args.last_mut() {
                            document(last, doc);
                        }
                    }
                    ExprKind::Fn(def) if def.doc.is_none() => def.doc = Some(doc),
                    ExprKind::Struct(decl) if decl.doc.is_none() => decl.doc = Some(doc),
                    ExprKind::Enum(decl) if decl.doc.is_none() => decl.doc = Some(doc),
                    _ => {}
                }
            }
            document(&mut declaration, doc);
        }
        let call = Expr { kind: ExprKind::MacroCall { callee: Box::new(callee), args: vec![declaration] }, pos };
        Ok(if public { Expr { kind: ExprKind::Pub(Box::new(call)), pos } } else { call })
    }

    fn plain_statement(&mut self) -> R<Expr> {
        let pos = self.pos();
        if let Some(name_tokens) = self.declaration_macro_ahead() {
            return self.declaration_macro(name_tokens);
        }
        if let Some(form) = self.top_level()? {
            return Ok(form);
        }
        if self.at_kw("let") || self.at_kw("var") {
            let mutable = self.next() == Tok::Kw("var");
            let pattern = self.pattern()?;
            let ty = if self.eat(":") { Some(self.ty()?) } else { None };
            if !self.at("=") {
                let word = if mutable { "var" } else { "let" };
                return self.unexpected::<Expr>("`=`").map_err(|d| {
                    if d.hint.is_some() { d } else { d.hint(format!("a `{word}` needs a value: `{word} x = 0`")) }
                });
            }
            self.next();
            let value = Box::new(self.expr()?);
            return Ok(Expr { kind: ExprKind::Let { mutable, pattern, ty, value }, pos });
        }
        let e = self.expr()?;
        // `x += y` is `x = x + y`.
        let compound = match self.peek() {
            Tok::Sym("+=") => Some("+"),
            Tok::Sym("-=") => Some("-"),
            Tok::Sym("*=") => Some("*"),
            Tok::Sym("/=") => Some("/"),
            Tok::Sym("%=") => Some("%"),
            Tok::Sym("++=") => Some("++"),
            _ => None,
        };
        if let Some(op) = compound {
            if !matches!(e.kind, ExprKind::Name(_) | ExprKind::Field { .. } | ExprKind::Index { .. } | ExprKind::Unquote(_)) {
                return Err(Diagnostic::new(format!("only a variable can be changed with `{op}=`"), e.pos)
                    .hint(format!("the left of `{op}=` must be a name declared with `var`, as in `total {op}= x`")));
            }
            self.next();
            let right = Box::new(self.expr()?);
            let value = Box::new(Expr { kind: ExprKind::Binary { op, left: Box::new(e.clone()), right }, pos: e.pos });
            return Ok(Expr { kind: ExprKind::Assign { target: Box::new(e), value }, pos });
        }
        if self.at("=") {
            if !matches!(e.kind, ExprKind::Name(_) | ExprKind::Field { .. } | ExprKind::Index { .. } | ExprKind::Unquote(_)) {
                return Err(Diagnostic::new("only a variable can be assigned to", e.pos)
                    .hint("the left of `=` must be a name declared with `var`; to compare two values write `==`"));
            }
            self.next();
            let value = Box::new(self.expr()?);
            return Ok(Expr { kind: ExprKind::Assign { target: Box::new(e), value }, pos });
        }
        Ok(e)
    }

    fn block(&mut self) -> R<Expr> {
        // In a quote, `$body` may stand where a block goes: `if $c $body`.
        if self.quoting && self.at("$") {
            return self.primary();
        }
        let condition = std::mem::replace(&mut self.condition, false);
        let block = self.plain_block();
        self.condition = condition;
        block
    }

    /// An expression where a `{` starts what follows it, not a macro's block.
    fn condition(&mut self) -> R<Expr> {
        let condition = std::mem::replace(&mut self.condition, true);
        let e = self.expr();
        self.condition = condition;
        e
    }

    /// Inside brackets a `{` cannot start a body, so a macro call may take a block again.
    fn bracketed<T>(&mut self, f: impl FnOnce(&mut Self) -> R<T>) -> R<T> {
        let condition = std::mem::replace(&mut self.condition, false);
        let r = f(self);
        self.condition = condition;
        r
    }

    fn plain_block(&mut self) -> R<Expr> {
        let pos = self.pos();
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
        unused_negation(&body)?;
        Ok(Expr { kind: ExprKind::Block(body), pos })
    }

    // Expressions

    fn expr(&mut self) -> R<Expr> {
        self.binary(0)
    }

    /// An index, or a range for a slice, whose ends may be left out: `a[2..]`, `a[..3]`.
    fn index(&mut self) -> R<Expr> {
        let pos = self.pos();
        let missing = Expr { kind: ExprKind::None, pos };
        for op in ["..=", ".."] {
            if self.eat(op) {
                let right = if self.at("]") { Expr { kind: ExprKind::None, pos: self.pos() } } else { self.binary(RANGE + 1)? };
                return Ok(Expr { kind: ExprKind::Binary { op, left: Box::new(missing), right: Box::new(right) }, pos });
            }
        }
        self.expr()
    }

    fn binary(&mut self, level: usize) -> R<Expr> {
        if level == LEVELS.len() {
            return self.unary();
        }
        let mut left = self.binary(level + 1)?;
        loop {
            let (op, width) = match self.peek() {
                Tok::Sym(">") if LEVELS[level].contains(&">>") => match self.joined_greater() {
                    3 => (">>>", 3),
                    2 => (">>", 2),
                    _ => return Ok(left),
                },
                Tok::Sym(s) if LEVELS[level].contains(s) => (*s, 1),
                _ => return Ok(left),
            };
            let pos = self.pos();
            for _ in 0..width {
                self.next();
            }
            self.skip_newlines(); // an operator at the end of a line continues it
            // `a[2..]` leaves out the end of a range.
            let right = if level == RANGE && self.at("]") { Expr { kind: ExprKind::None, pos: self.pos() } } else { self.binary(level + 1)? };
            left = Expr {
                kind: ExprKind::Binary { op, left: Box::new(left), right: Box::new(right) },
                pos,
            };
        }
    }

    fn unary(&mut self) -> R<Expr> {
        let pos = self.pos();
        for op in ["-", "!"] {
            if self.eat(op) {
                let expr = Box::new(self.unary()?);
                return Ok(Expr { kind: ExprKind::Unary { op, expr }, pos });
            }
        }
        self.postfix()
    }

    fn postfix(&mut self) -> R<Expr> {
        let mut e = self.primary()?;
        loop {
            let pos = e.pos;
            let kind = if self.at("!") && is_macro_name(&e) {
                self.next();
                let paren = self.eat("(");
                let mut args = if paren { self.bracketed(|p| p.list(")", Self::argument))? } else { Vec::new() };
                // A block after the call is its last argument, except where a `{` starts a body.
                if self.at("{") && !self.condition {
                    args.push(self.block()?);
                } else if !paren {
                    let name = macro_name(&e);
                    // `memo!` and no more yet: its declaration is still to come.
                    let waiting = *self.peek() == Tok::Newline && matches!(self.toks.get(self.i + 1).map(|t| &t.tok), Some(Tok::Eof) | None);
                    return self.unexpected("`(` or `{`").map_err(|mut d| {
                        d.incomplete = d.incomplete || waiting;
                        d
                    }).map_err(|d| d.hint(format!("a macro call gives the macro its code in brackets or a block: `{name}!(x)`, or `{name}! {{ ... }}`; `{name}!` alone goes on the line before a `fn`, a `struct` or an `enum`, which it is then given")));
                }
                ExprKind::MacroCall { callee: Box::new(e), args }
            } else if self.eat("(") {
                ExprKind::Call { callee: Box::new(e), args: self.bracketed(|p| p.list(")", Self::argument))? }
            } else if self.eat("[") {
                ExprKind::Index { object: Box::new(e), args: self.bracketed(|p| p.list("]", Self::index))? }
            } else if self.at(".") {
                let pos = self.pos();
                self.next();
                // `t.0`: a part of a tuple.
                let name = match self.peek() {
                    Tok::Int(n) => {
                        let n = *n;
                        self.next();
                        n.to_string()
                    }
                    // In a quote, `v.$f` is the field named by the tree f holds.
                    _ => self.binding()?,
                };
                e = Expr { kind: ExprKind::Field { object: Box::new(e), name }, pos };
                continue;
            } else {
                return Ok(e);
            };
            e = Expr { kind, pos };
        }
    }

    fn primary(&mut self) -> R<Expr> {
        let pos = self.pos();
        if self.at("{") {
            return self.block();
        }
        let kind = match self.peek().clone() {
            Tok::Template(pieces) => {
                self.next();
                return template(&pieces, pos);
            }
            Tok::Int(n) => ExprKind::Int(n),
            Tok::Float(x) => ExprKind::Float(x),
            Tok::Str(s) => ExprKind::Str(s),
            Tok::Char(c) => ExprKind::Char(c),
            Tok::Ident(s) => ExprKind::Name(s),
            Tok::Kw("true") => ExprKind::Bool(true),
            Tok::Kw("false") => ExprKind::Bool(false),
            Tok::Kw("none") => ExprKind::None,
            Tok::Kw("continue") => ExprKind::Continue,
            Tok::Kw("quote") => {
                self.next();
                if self.quoting {
                    return Err(Diagnostic::new("a `quote` inside a `quote` is not built", pos).hint("build the inner tree first, in a `let`, and put it in with `$name`"));
                }
                if !self.at("{") {
                    return self.unexpected("`{`").map_err(|d| d.hint("`quote` takes the code to make a tree of in braces: `quote { $a + 1 }`"));
                }
                self.quoting = true;
                let body = self.block();
                self.quoting = false;
                return Ok(Expr { kind: ExprKind::Quote(Box::new(body?)), pos });
            }
            Tok::Sym("$") => {
                self.next();
                if !self.quoting {
                    return Err(Diagnostic::new("`$` puts a tree into a `quote`, and this is not inside one", pos).hint("inside `quote { ... }`, `$x` puts in the tree x holds; outside, write `x`"));
                }
                // `$...xs` is lexed as `$`, `..`, `.`.
                let splice = self.at("..") && matches!(self.toks.get(self.i + 1).map(|t| &t.tok), Some(Tok::Sym("."))) && {
                    self.next();
                    self.next();
                    true
                };
                // What follows is the macro's own code, not part of the tree.
                self.quoting = false;
                let inner = if self.at("(") {
                    self.next();
                    let e = self.bracketed(|p| p.expr());
                    self.quoting = true;
                    let e = e?;
                    self.expect(")")?;
                    e
                } else {
                    let at = self.pos();
                    let name = self.ident();
                    self.quoting = true;
                    Expr { kind: ExprKind::Name(name.map_err(|d| d.hint("write `$name` for the tree a name holds, or `$(expr)` for one an expression makes"))?), pos: at }
                };
                let kind = if splice { ExprKind::Splice(Box::new(inner)) } else { ExprKind::Unquote(Box::new(inner)) };
                return Ok(Expr { kind, pos });
            }
            Tok::Sym("(") => {
                self.next();
                let condition = std::mem::replace(&mut self.condition, false);
                let tuple = self.tuple_or_group(pos);
                self.condition = condition;
                return tuple;
            }
            Tok::Sym("[") => {
                self.next();
                return self.bracketed(|p| p.array_or_map(pos));
            }
            Tok::Kw("if") => {
                self.next();
                let cond = Box::new(self.condition()?);
                let then = Box::new(self.block()?);
                // `else` may start the next line: no statement can start with it.
                if *self.peek() == Tok::Newline && matches!(self.toks.get(self.i + 1).map(|t| &t.tok), Some(Tok::Kw("else"))) {
                    self.next();
                }
                let els = if self.eat_kw("else") {
                    Some(Box::new(if self.at_kw("if") { self.primary()? } else { self.block()? }))
                } else {
                    None
                };
                return Ok(Expr { kind: ExprKind::If { cond, then, els }, pos });
            }
            Tok::Kw("match") => {
                self.next();
                let subject = Box::new(self.condition()?);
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
                return Ok(Expr { kind: ExprKind::Match { subject, arms }, pos });
            }
            Tok::Kw("try") => {
                self.next();
                let body = Box::new(self.expr()?);
                // `catch` may start the next line, as `else` may: no statement can start with it.
                if *self.peek() == Tok::Newline && matches!(self.toks.get(self.i + 1).map(|t| &t.tok), Some(Tok::Kw("catch"))) {
                    self.next();
                }
                if !self.eat_kw("catch") {
                    return Ok(Expr { kind: ExprKind::Try { body, name: None, handler: None }, pos });
                }
                let name = match self.peek().clone() {
                    Tok::Ident(name) => {
                        self.next();
                        Some(name)
                    }
                    _ => None,
                };
                if !self.at("{") {
                    return self.unexpected("a name or `{`").map_err(|d| d.hint("write `try work() catch e { print(e.message) }`; the name `e` is the error, and may be left out"));
                }
                let handler = Some(Box::new(self.block()?));
                return Ok(Expr { kind: ExprKind::Try { body, name, handler }, pos });
            }
            Tok::Kw("catch") => {
                return self.unexpected("an expression").map_err(|d| d.hint("`catch` comes after `try`: `try work() catch e { ... }`; at the prompt each line runs when it is whole, so there write `} catch e {` on one line"));
            }
            Tok::Kw("while") => {
                self.next();
                let cond = Box::new(self.condition()?);
                let body = Box::new(self.block()?);
                return Ok(Expr { kind: ExprKind::While { cond, body }, pos });
            }
            Tok::Kw("loop") => {
                self.next();
                return Ok(Expr { kind: ExprKind::Loop(Box::new(self.block()?)), pos });
            }
            Tok::Kw("for") => {
                self.next();
                let pattern = self.pattern()?;
                if !self.eat_kw("in") {
                    return self.unexpected("`in`");
                }
                let iter = Box::new(self.condition()?);
                // `step` is only a keyword here.
                let step = if matches!(self.peek(), Tok::Ident(s) if s == "step") {
                    self.next();
                    Some(Box::new(self.condition()?))
                } else {
                    None
                };
                let body = Box::new(self.block()?);
                return Ok(Expr { kind: ExprKind::For { pattern, iter, step, body }, pos });
            }
            Tok::Kw(kw @ ("break" | "return")) => {
                self.next();
                let ends = matches!(self.peek(), Tok::Newline | Tok::Eof) || self.at("}");
                let value = if ends { None } else { Some(Box::new(self.expr()?)) };
                let kind = if kw == "break" { ExprKind::Break(value) } else { ExprKind::Return(value) };
                return Ok(Expr { kind, pos });
            }
            Tok::Kw("fn") => {
                self.next();
                return self.function(pos);
            }
            _ => return self.unexpected("an expression"),
        };
        self.next();
        Ok(Expr { kind, pos })
    }

    /// After `(`: `(x)`, or a tuple.
    fn tuple_or_group(&mut self, pos: Pos) -> R<Expr> {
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
            let inner = items.pop().unwrap();
            // `(s.f)(x)` calls what the field holds, so the brackets must not vanish.
            if matches!(inner.kind, ExprKind::Field { .. }) && self.at("(") {
                return Ok(Expr { kind: ExprKind::Block(vec![inner]), pos });
            }
            return Ok(inner);
        }
        Ok(Expr { kind: ExprKind::Tuple(items), pos })
    }

    /// After `[`: `[a, b]`, `[k: v, ...]` or the empty map `[:]`.
    fn array_or_map(&mut self, pos: Pos) -> R<Expr> {
        if self.eat(":") {
            self.expect("]")?;
            return Ok(Expr { kind: ExprKind::Map(Vec::new()), pos });
        }
        if self.eat("]") {
            return Ok(Expr { kind: ExprKind::Array(Vec::new()), pos });
        }
        let mut first = self.expr()?;
        // `[Node?](n)`: an array of a struct or none. The name keeps the `?`.
        if self.at("?") && matches!(self.toks.get(self.i + 1).map(|t| &t.tok), Some(Tok::Sym("]"))) {
            self.next();
            match &mut first.kind {
                ExprKind::Name(name) | ExprKind::Field { name, .. } => name.push('?'),
                _ => return self.unexpected("`]`"),
            }
        }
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
            return Ok(Expr { kind: ExprKind::Map(pairs), pos });
        }
        let mut items = vec![first];
        if self.eat(",") {
            items.extend(self.list("]", Self::expr)?);
        } else {
            self.expect("]")?;
        }
        Ok(Expr { kind: ExprKind::Array(items), pos })
    }

    /// After `fn`: an optional name (which may be an operator), parameters, body.
    fn function(&mut self, pos: Pos) -> R<Expr> {
        // In a quote, `fn $name(...)` is named by the tree that name holds.
        if self.quoting && self.at("$") {
            let name = self.binding()?;
            return self.function_rest(pos, Some(name));
        }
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
        self.function_rest(pos, name)
    }

    /// A function after its name: `(params) -> ret { body }`.
    fn function_rest(&mut self, pos: Pos, name: Option<String>) -> R<Expr> {
        self.expect("(")?;
        let params = self.list(")", |p| {
            let mutable = p.eat_kw("var");
            let pos = p.pos();
            let name = p.binding()?;
            let ty = if p.eat(":") { Some(p.ty()?) } else { None };
            let default = if p.eat("=") { Some(p.expr()?) } else { None };
            Ok(Param { name, pos, mutable, ty, default, doc: None })
        })?;
        for (i, p) in params.iter().enumerate() {
            if params[..i].iter().any(|q| q.name == p.name) {
                return Err(Diagnostic::new(format!("the parameter `{}` is named twice", p.name), p.pos).hint("give each parameter its own name"));
            }
        }
        let ret = if self.eat("->") { Some(self.ty()?) } else { None };
        let body = self.block()?;
        Ok(Expr { kind: ExprKind::Fn(Box::new(FnDef { name, doc: None, params, ret, body })), pos })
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
        } else if self.eat_kw("fn") {
            self.expect("(")?;
            // A parameter may have a name, which says what it is: `fn(key: i32)`.
            let params = self.list(")", |p| {
                if matches!((p.peek(), p.toks.get(p.i + 1).map(|t| &t.tok)), (Tok::Ident(_), Some(Tok::Sym(":")))) {
                    p.next();
                    p.next();
                }
                p.ty()
            })?;
            let ret = if self.eat("->") { Some(Box::new(self.ty()?)) } else { None };
            Type::Fn(params, ret)
        } else if self.quoting && self.eat("$") {
            // In a quote, `$T` is the type that T holds: the tree of a name, or a type's text.
            Type::Name(format!("${}", self.ident().map_err(|d| d.hint("where a type is written, `$T` puts in the type a name holds; work the type out first, as in `let T = d.types[0]`"))?), Vec::new())
        } else {
            // A type of another module is written with the module's name: `geo.Ray`.
            let name = self.module_path()?;
            let args = if self.eat("<") { self.list(">", Self::ty)? } else { Vec::new() };
            Type::Name(name, args)
        };
        while self.eat("?") {
            t = Type::Optional(Box::new(t));
        }
        Ok(t)
    }

    /// How many `>` are written together here, with nothing between them: 2 for `>>`.
    fn joined_greater(&self) -> usize {
        let mut n = 0;
        while let Some(t) = self.toks.get(self.i + n) {
            let next_to = n == 0 || self.toks.get(self.i + n - 1).is_some_and(|p| p.pos.line == t.pos.line && p.pos.col + 1 == t.pos.col);
            if t.tok != Tok::Sym(">") || !next_to || n == 3 {
                break;
            }
            n += 1;
        }
        n
    }

    fn pattern(&mut self) -> R<Pattern> {
        let pos = self.pos();
        // At the end of the input there is no token to step back over below, and the input is not finished.
        if *self.peek() == Tok::Eof {
            return self.unexpected("a pattern");
        }
        let literal = |kind| Ok(Pattern::Literal(Box::new(Expr { kind, pos })));
        if self.eat("(") {
            return Ok(Pattern::Tuple(self.list(")", Self::pattern)?));
        }
        let negative = self.eat("-");
        match self.next() {
            Tok::Int(n) => literal(ExprKind::Int(if negative { -n } else { n })),
            Tok::Float(x) => literal(ExprKind::Float(if negative { -x } else { x })),
            _ if negative => {
                self.i -= 1;
                self.unexpected("a number")
            }
            Tok::Str(s) => literal(ExprKind::Str(s)),
            Tok::Char(c) => literal(ExprKind::Char(c)),
            Tok::Kw("true") => literal(ExprKind::Bool(true)),
            Tok::Kw("false") => literal(ExprKind::Bool(false)),
            Tok::Kw("none") => literal(ExprKind::None),
            // `$x` in a quote: the name the tree x holds.
            Tok::Sym("$") if self.quoting => Ok(Pattern::Bind(format!("${}", self.ident()?))),
            Tok::Ident(s) if s == "_" => Ok(Pattern::Wildcard),
            Tok::Ident(s) if self.eat("(") => Ok(Pattern::Struct(s, self.list(")", Self::pattern)?)),
            Tok::Ident(s) => Ok(Pattern::Bind(s)),
            _ => {
                self.i -= 1;
                self.unexpected("a pattern")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(src: &str) -> Vec<Expr> {
        parse(src).unwrap_or_else(|e| panic!("{:?}: {}", e.pos, e.msg))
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
        for src in ["fn area(r) {", "let x = 1 +", "f(1,", "[1, 2", "match x { 1 => 2\n", "match s {\n    Circle(r) => r\n"] {
            assert!(parse(src).unwrap_err().incomplete, "{src}");
        }
        for src in ["let = 3", "f(1))", "1 = 2", "fn f() { a b }"] {
            assert!(!parse(src).unwrap_err().incomplete, "{src}");
        }
    }
}
