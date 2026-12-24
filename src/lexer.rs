//! Source text to tokens.
//!
//! Statements end at the newline, so the lexer emits `Newline` tokens. It drops
//! them inside `( )` and `[ ]`, where a line break can never end a statement.

use crate::diag::{Diagnostic, Pos};

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Int(i64),
    Float(f64),
    Str(String),
    /// One character between single quotes: `'a'`.
    Char(char),
    /// A string with `{...}` in it: its text, and the code between the braces.
    Template(Vec<Piece>),
    Ident(String),
    Kw(&'static str),
    Sym(&'static str),
    Newline,
    Eof,
}

/// A part of a string with `{...}` in it.
#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
    Text(String),
    /// The code between the braces, where it starts, and the format after a `:`, as in `{ms:.2}`.
    Code { src: String, pos: Pos, format: Option<String> },
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    pub pos: Pos,
}

/// The tokens of a text, and the innermost bracket still open at its end, if any.
pub struct Lexed {
    pub tokens: Vec<Token>,
    pub unclosed: Option<(char, Pos)>,
    /// The `///` lines before a token, by the token's index.
    pub docs: std::collections::HashMap<usize, String>,
}

const KEYWORDS: &[&str] = &[
    "let", "var", "fn", "if", "else", "match", "while", "loop", "for", "in", "break", "continue",
    "return", "true", "false", "none", "struct", "enum", "import", "pub", "try", "catch", "macro", "quote",
];

/// The operators that, at the start of a line, continue the line before.
const CONTINUES: &[&str] = &["|>", ".", "+", "*", "/", "%", "++", "&&", "||", "==", "!=", "<", "<=", ">", ">=", "..", "..=", "&", "|", "^", "<<"];

/// Longest first, so that `..=` is not read as `..` then `=`.
const SYMBOLS: &[&str] = &[
    "..=", "++=", "+=", "-=", "*=", "/=", "%=", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "|>", "++", "..", "<<", "(", ")", "{", "}",
    "[", "]", ",", ":", ".", "=", "<", ">", "+", "-", "*", "/", "%", "!", "@", "$", "?", "&", "|", "^",
];

/// The text between triple quotes as it is meant: without the line break
/// after the opening quotes, without the indentation that every line
/// shares, and without the indentation before the closing quotes.
fn unindent(text: &str) -> String {
    let text = text.strip_prefix("\r\n").or(text.strip_prefix('\n')).unwrap_or(text);
    let mut lines: Vec<&str> = text.split('\n').collect();
    // The last piece is what stands before the closing quotes on their line.
    if lines.len() > 1 && lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
        if let Some(last) = lines.last_mut() {
            *last = last.strip_suffix('\r').unwrap_or(last);
        }
    }
    let shared = lines.iter().filter(|l| !l.trim().is_empty()).map(|l| l.len() - l.trim_start_matches([' ', '\t']).len()).min().unwrap_or(0);
    lines.iter().map(|l| if l.trim().is_empty() { l.trim_start_matches([' ', '\t']) } else { &l[shared..] }).collect::<Vec<_>>().join("\n")
}

/// The code of a `{...}` in a string, from `start` just after the `{`: its
/// text, the format after a `:` outside any brackets, and where the `}` is.
/// Strings and brackets inside it are skipped whole, so `{f("}")}` works.
fn interpolated(b: &[char], start: usize, at: Pos) -> Result<(String, Option<String>, usize), Diagnostic> {
    let unclosed = || {
        Diagnostic::new("this `{` in a string has no `}`", at)
            .hint("close it before the string ends, as in `\"{n} items\"`; for a brace itself write `\\{`")
    };
    let mut depth = 0;
    let mut colon = None;
    let mut i = start;
    loop {
        match b.get(i).copied() {
            None | Some('\n') => return Err(unclosed()),
            Some('"') => {
                i += 1;
                while b.get(i).is_some_and(|c| *c != '"') {
                    if b[i] == '\n' {
                        return Err(unclosed());
                    }
                    i += if b[i] == '\\' { 2 } else { 1 };
                }
            }
            Some('(' | '[' | '{') => depth += 1,
            Some(')' | ']') => depth -= 1,
            Some('}') if depth == 0 => break,
            Some('}') => depth -= 1,
            Some(':') if depth == 0 && colon.is_none() => colon = Some(i),
            _ => {}
        }
        i += 1;
    }
    let text = |from: usize, to: usize| b[from..to].iter().collect::<String>();
    Ok(match colon {
        Some(c) => (text(start, c), Some(text(c + 1, i).trim().to_string()), i),
        None => (text(start, i), None, i),
    })
}

pub fn lex(src: &str) -> Result<Lexed, Diagnostic> {
    let b: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut line = 1u32;
    let mut line_start = 0;
    let mut out: Vec<Token> = Vec::new();
    let mut delims: Vec<(char, Pos)> = Vec::new();
    let mut doc_lines: Vec<(usize, String)> = Vec::new();

    while i < b.len() {
        let c = b[i];
        let pos = Pos { line, col: (i - line_start) as u32 + 1 };
        let fail = |msg: &str| Diagnostic::new(msg, pos);
        if c == '\n' {
            let ends_statement = matches!(delims.last(), None | Some(('{', _)));
            let repeated = matches!(out.last().map(|t| &t.tok), None | Some(Tok::Newline));
            if ends_statement && !repeated {
                out.push(Token { tok: Tok::Newline, pos });
            }
            line += 1;
            i += 1;
            line_start = i;
        } else if c.is_whitespace() {
            i += 1;
        } else if c == '/' && b.get(i + 1) == Some(&'/') {
            let start = i;
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
            // `/// text` documents what follows it; `////` is a plain comment.
            let text: String = b[start..i].iter().collect();
            if let Some(doc) = text.strip_prefix("///").filter(|d| !d.starts_with('/')) {
                let doc = doc.strip_prefix(' ').unwrap_or(doc).trim_end();
                doc_lines.push((out.len(), doc.to_string()));
            }
        } else if c == '"' && b.get(i + 1) == Some(&'"') && b.get(i + 2) == Some(&'"') {
            // Text of several lines, between `"""` and `"""`. Nothing in it
            // has a special meaning, so a shader or a pattern goes in as written.
            i += 3;
            let start = i;
            let end = loop {
                match b.get(i) {
                    None => {
                        return Err(fail("this text has no closing `\"\"\"`").hint("add `\"\"\"` on a line after the text"));
                    }
                    Some('"') if b.get(i + 1) == Some(&'"') && b.get(i + 2) == Some(&'"') => break i,
                    Some('\n') => {
                        line += 1;
                        line_start = i + 1;
                    }
                    _ => {}
                }
                i += 1;
            };
            i += 3;
            let text: String = b[start..end].iter().collect();
            out.push(Token { tok: Tok::Str(unindent(&text)), pos });
        } else if c == '"' {
            i += 1;
            let mut s = String::new();
            let mut pieces = Vec::new();
            loop {
                match b.get(i) {
                    None | Some('\n') => {
                        return Err(fail("this string has no closing quote")
                            .hint("add `\"` where the text ends; a string cannot continue onto the next line"))
                    }
                    Some('"') => break,
                    // `{expr}` puts the value of expr into the text.
                    Some('{') => {
                        let at = Pos { line, col: (i - line_start) as u32 + 1 };
                        let (src, format, end) = interpolated(&b, i + 1, at)?;
                        if src.trim().is_empty() {
                            return Err(Diagnostic::new("there is nothing between `{` and `}`", at)
                                .hint("put the value to show between the braces, as in `\"{n} items\"`; for a brace itself write `\\{`"));
                        }
                        pieces.push(Piece::Text(std::mem::take(&mut s)));
                        pieces.push(Piece::Code { src, pos: Pos { line, col: at.col + 1 }, format });
                        i = end + 1;
                        continue;
                    }
                    Some('}') => {
                        let at = Pos { line, col: (i - line_start) as u32 + 1 };
                        return Err(Diagnostic::new("this `}` closes no `{`", at).hint("for a brace itself write `\\}`"));
                    }
                    Some('\\') => {
                        i += 1;
                        s.push(match b.get(i) {
                            Some('n') => '\n',
                            Some('t') => '\t',
                            Some('r') => '\r',
                            Some('0') => '\0',
                            Some(&e @ ('\\' | '"' | '{' | '}')) => e,
                            other => {
                                let found = other.map_or("the end of the text".to_string(), |c| format!("`\\{c}`"));
                                let at = Pos { line, col: (i - line_start) as u32 };
                                return Err(Diagnostic::new(format!("{found} is not an escape that a string understands"), at)
                                    .hint("the escapes are `\\n` (new line), `\\t` (tab), `\\r` (carriage return), `\\\"` and `\\\\`; for a plain backslash write `\\\\`"));
                            }
                        });
                    }
                    Some(&ch) => s.push(ch),
                }
                i += 1;
            }
            i += 1;
            if pieces.is_empty() {
                out.push(Token { tok: Tok::Str(s), pos });
            } else {
                pieces.push(Piece::Text(s));
                out.push(Token { tok: Tok::Template(pieces), pos });
            }
        } else if c == '\'' {
            // One character between single quotes: `'a'`, `'\n'`.
            let one = "a char is one character between single quotes, as in `'a'`; text of any length goes in double quotes: \"like this\"";
            let (ch, len) = match (b.get(i + 1).copied(), b.get(i + 2).copied()) {
                (None | Some('\n'), _) => return Err(fail("this `'` starts a char that never ends").hint(one)),
                (Some('\''), _) => return Err(fail("there is no character between these single quotes").hint("put one character between them, as in `'a'`; a space is `' '`, and an empty str is `\"\"`")),
                (Some('\\'), Some(e)) => {
                    let ch = match e {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        '0' => '\0',
                        '\\' | '\'' | '"' => e,
                        _ => {
                            return Err(fail(&format!("`\\{e}` is not an escape that a char understands"))
                                .hint("the escapes are `'\\n'` (new line), `'\\t'` (tab), `'\\r'` (carriage return), `'\\0'`, `'\\''` and `'\\\\'`"))
                        }
                    };
                    (ch, 3)
                }
                (Some(ch), _) => (ch, 2),
            };
            if b.get(i + len) != Some(&'\'') {
                // `'hello'`: text in the quotes of another language.
                let closed = (i + len..b.len()).take_while(|k| b[*k] != '\n').any(|k| b[k] == '\'');
                let msg = if closed { "single quotes hold one character, but these hold more" } else { "this char has no closing `'`" };
                return Err(fail(msg).hint(one));
            }
            i += len + 1;
            out.push(Token { tok: Tok::Char(ch), pos });
        } else if c == '0' && matches!(b.get(i + 1), Some('x' | 'X' | 'b' | 'B')) {
            // `0xff8800` and `0b1010`: an int written in sixteens or in twos.
            let (radix, kind, digits) = if matches!(b[i + 1], 'x' | 'X') { (16, "hex", "0 to 9 and a to f") } else { (2, "binary", "0 and 1") };
            let start = i + 2;
            i = start;
            while b.get(i).is_some_and(|d| d.is_alphanumeric() || *d == '_') {
                i += 1;
            }
            let text: String = b[start..i].iter().collect();
            let prefix: String = b[start - 2..start].iter().collect();
            if text.is_empty() || !text.chars().all(|d| d.is_digit(radix)) {
                return Err(fail(&format!("`{prefix}{}` is not a {kind} number", b[start..i].iter().collect::<String>()))
                    .hint(format!("after `{prefix}` come the digits {digits}, as in `{}`", if radix == 16 { "0xff8800" } else { "0b1010" })));
            }
            let n = u64::from_str_radix(&text, radix).map_err(|_| fail(&format!("this {kind} number is too large for an int")).hint("an int has 64 bits"))?;
            out.push(Token { tok: Tok::Int(n as i64), pos });
        } else if c.is_ascii_digit() {
            let start = i;
            let digit = |k: usize| b.get(k).is_some_and(|d| d.is_ascii_digit());
            while digit(i) {
                i += 1;
            }
            let mut float = false;
            // After a dot, as in `t.0.1`, a number is a tuple's part and never a float.
            let part = matches!(out.last(), Some(Token { tok: Tok::Sym("."), .. }));
            // `1.5` is a float, but `0..n` and `v.x` leave the dot alone.
            if !part && b.get(i) == Some(&'.') && digit(i + 1) {
                float = true;
                i += 1;
                while digit(i) {
                    i += 1;
                }
            }
            if !part && matches!(b.get(i), Some('e' | 'E')) {
                let sign = matches!(b.get(i + 1), Some('+' | '-')) as usize;
                if digit(i + 1 + sign) {
                    float = true;
                    i += 1 + sign;
                    while digit(i) {
                        i += 1;
                    }
                }
            }
            let text: String = b[start..i].iter().collect();
            if b.get(i).is_some_and(|d| d.is_alphabetic() || *d == '_') {
                return Err(fail(&format!("`{text}{}...` is neither a number nor a name", b[i]))
                    .hint("a name must start with a letter; between a number and a name there must be a space or an operator"));
            }
            let tok = if float {
                Tok::Float(text.parse().map_err(|_| fail("this is not a number Rhom can read"))?)
            } else {
                Tok::Int(text.parse().map_err(|_| {
                    fail("this whole number is too large for an int")
                        .hint("the largest int is 9223372036854775807; with a decimal point, as in `1.0e19`, it is a float")
                })?)
            };
            out.push(Token { tok, pos });
        } else if c.is_alphabetic() || c == '_' {
            let start = i;
            while b.get(i).is_some_and(|d| d.is_alphanumeric() || *d == '_') {
                i += 1;
            }
            let text: String = b[start..i].iter().collect();
            let tok = match KEYWORDS.iter().find(|k| **k == text) {
                Some(k) => Tok::Kw(k),
                None => Tok::Ident(text),
            };
            out.push(Token { tok, pos });
        } else {
            let sym = SYMBOLS
                .iter()
                .find(|s| s.chars().enumerate().all(|(k, ch)| b.get(i + k) == Some(&ch)));
            let Some(sym) = sym else {
                let hint = match c {
                    ';' => "Rhom has no semicolons: a statement ends at the end of its line",
                    '#' => "a comment starts with `//`",
                    '&' => "\"and\" is written `&&`",
                    '|' => "\"or\" is written `||`",
                    '^' => "there is no `^` operator; to square a number multiply it by itself: `x * x`",
                    _ => "remove it, or put it inside a string if it is meant as text",
                };
                return Err(fail(&format!("the character `{c}` has no meaning here")).hint(hint));
            };
            match *sym {
                "(" | "[" | "{" => delims.push((c, pos)),
                ")" | "]" | "}" => {
                    delims.pop();
                }
                _ => {}
            }
            i += sym.chars().count();
            // A line that starts with an operator that only goes between two
            // values carries on the line before, so a pipeline can be written
            // one step to a line. `-` is not one: it can start a value.
            if CONTINUES.contains(sym) && matches!(out.last(), Some(Token { tok: Tok::Newline, .. })) {
                out.pop();
            }
            out.push(Token { tok: Tok::Sym(sym), pos });
        }
    }
    out.push(Token { tok: Tok::Eof, pos: Pos { line, col: (i - line_start) as u32 + 1 } });
    // Each run of `///` lines belongs to the first token after it.
    let mut docs: std::collections::HashMap<usize, String> = std::collections::HashMap::new();
    for (at, line) in doc_lines {
        let target = (at..out.len()).find(|k| out[*k].tok != Tok::Newline).unwrap_or(out.len());
        docs.entry(target).and_modify(|d| {
            d.push('\n');
            d.push_str(&line);
        }).or_insert(line);
    }
    Ok(Lexed { tokens: out, unclosed: delims.last().copied(), docs })
}
