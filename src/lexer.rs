//! Source text to tokens.
//!
//! Statements end at the newline, so the lexer emits `Newline` tokens. It drops
//! them inside `( )` and `[ ]`, where a line break can never end a statement.

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Int(i64),
    Float(f64),
    Str(String),
    Ident(String),
    Kw(&'static str),
    Sym(&'static str),
    Newline,
    Eof,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    pub line: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub msg: String,
    pub line: u32,
    /// The input ended early; more lines could make it valid. The REPL uses
    /// this to decide whether to keep reading.
    pub incomplete: bool,
}

const KEYWORDS: &[&str] = &[
    "let", "var", "fn", "if", "else", "match", "while", "loop", "for", "in", "break", "continue",
    "return", "true", "false", "none",
];

/// Longest first, so that `..=` is not read as `..` then `=`.
const SYMBOLS: &[&str] = &[
    "..=", "->", "=>", "==", "!=", "<=", ">=", "&&", "||", "|>", "++", "..", "(", ")", "{", "}",
    "[", "]", ",", ":", ".", "=", "<", ">", "+", "-", "*", "/", "%", "!", "@", "$", "?",
];

pub fn lex(src: &str) -> Result<Vec<Token>, Error> {
    let b: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut line = 1u32;
    let mut out: Vec<Token> = Vec::new();
    let mut delims: Vec<char> = Vec::new();
    let fail = |msg: &str, line| Error { msg: msg.to_string(), line, incomplete: false };

    while i < b.len() {
        let c = b[i];
        if c == '\n' {
            let ends_statement = matches!(delims.last(), None | Some('{'));
            let repeated = matches!(out.last().map(|t| &t.tok), None | Some(Tok::Newline));
            if ends_statement && !repeated {
                out.push(Token { tok: Tok::Newline, line });
            }
            line += 1;
            i += 1;
        } else if c.is_whitespace() {
            i += 1;
        } else if c == '/' && b.get(i + 1) == Some(&'/') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if c == '"' {
            i += 1;
            let mut s = String::new();
            loop {
                match b.get(i) {
                    None | Some('\n') => return Err(fail("unterminated string", line)),
                    Some('"') => break,
                    Some('\\') => {
                        i += 1;
                        s.push(match b.get(i) {
                            Some('n') => '\n',
                            Some('t') => '\t',
                            Some('0') => '\0',
                            Some(&e @ ('\\' | '"' | '{' | '}')) => e,
                            _ => return Err(fail("unknown escape in string", line)),
                        });
                    }
                    Some(&ch) => s.push(ch),
                }
                i += 1;
            }
            i += 1;
            out.push(Token { tok: Tok::Str(s), line });
        } else if c.is_ascii_digit() {
            let start = i;
            let digit = |k: usize| b.get(k).is_some_and(|d| d.is_ascii_digit());
            while digit(i) {
                i += 1;
            }
            let mut float = false;
            // `1.5` is a float, but `0..n` and `v.x` leave the dot alone.
            if b.get(i) == Some(&'.') && digit(i + 1) {
                float = true;
                i += 1;
                while digit(i) {
                    i += 1;
                }
            }
            if matches!(b.get(i), Some('e' | 'E')) {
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
            let tok = if float {
                Tok::Float(text.parse().map_err(|_| fail("bad number", line))?)
            } else {
                Tok::Int(text.parse().map_err(|_| fail("integer too large", line))?)
            };
            out.push(Token { tok, line });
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
            out.push(Token { tok, line });
        } else {
            let sym = SYMBOLS
                .iter()
                .find(|s| s.chars().enumerate().all(|(k, ch)| b.get(i + k) == Some(&ch)));
            let Some(sym) = sym else {
                return Err(fail(&format!("unexpected character `{c}`"), line));
            };
            match *sym {
                "(" | "[" | "{" => delims.push(c),
                ")" | "]" | "}" => {
                    delims.pop();
                }
                _ => {}
            }
            i += sym.chars().count();
            out.push(Token { tok: Tok::Sym(sym), line });
        }
    }
    out.push(Token { tok: Tok::Eof, line });
    Ok(out)
}
