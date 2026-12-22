//! A session on an image, and the REPL protocol (see "REPL" in docs/design.md).
//!
//! `Session` is the one door: the terminal prompt calls `eval` and `framing`
//! directly, and `handle` offers the same operations to socket clients in
//! scm's wire format, one datum per message:
//!
//! ```text
//! (:op eval :id 7 :code "1 + 2")   ->   (:id 7 :status ok :value "3" :output "")
//! ```

use crate::image::Image;
use crate::parser::parse;
use crate::runtime;
use std::sync::{Arc, Mutex};

pub struct Session {
    pub image: Arc<Image>,
    /// The module in which this session's forms are compiled. `in a.b` changes it.
    module: Mutex<String>,
}

/// The result of evaluating a piece of source text.
pub struct Answer {
    /// What each form prints, in order. A form that prints nothing adds nothing.
    pub values: Vec<String>,
    /// What the code printed, when output was captured.
    pub output: String,
    /// The report of the error that stopped evaluation, if one did. Forms after it were not run.
    pub error: Option<String>,
    /// True when the host stopped the code, as opposed to the code failing.
    pub host_stopped: bool,
    /// The break prompt has already shown the error to the person.
    pub broke: bool,
}

impl Session {
    pub fn new(image: Arc<Image>, module: &str) -> Session {
        Session { image, module: Mutex::new(module.to_string()) }
    }

    pub fn module(&self) -> String {
        self.module.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether `code` is a whole entry: `complete`, `incomplete` (keep reading) or `invalid`.
    pub fn framing(code: &str) -> &'static str {
        match parse(code) {
            Ok(_) => "complete",
            Err(e) if e.incomplete => "incomplete",
            Err(_) => "invalid",
        }
    }

    /// Evaluate source text, form by form. `name` is what an error calls
    /// the text. With `capture`, what the code prints is collected into the
    /// answer and not written to standard output.
    pub fn eval(&self, code: &str, name: &str, capture: bool) -> Answer {
        let mut module = self.module();
        let answer = self.eval_in(code, name, &mut module, capture);
        *self.module.lock().unwrap_or_else(|e| e.into_inner()) = module;
        answer
    }

    /// The same, in a given module: an editor sends a form with the module of its file.
    pub fn eval_in(&self, code: &str, name: &str, module: &mut String, capture: bool) -> Answer {
        if capture {
            runtime::capture_output();
        }
        let (values, failure) = self.image.eval_each(code, name, module);
        Answer {
            broke: failure.as_ref().is_some_and(|d| d.broke),
            values,
            output: if capture { runtime::take_output() } else { String::new() },
            host_stopped: failure.as_ref().is_some_and(|d| d.interrupted),
            // A report starts with "error: "; a client that shows `:message` adds its own label.
            error: failure.map(|d| self.image.render(&d).trim_start_matches("error: ").to_string()),
        }
    }

    /// Answer one request of the wire protocol.
    pub fn handle(&self, request: &Datum) -> String {
        let id = match request.get("id") {
            Some(Datum::Int(n)) => *n,
            _ => 0,
        };
        let malformed = |msg: &str| format!("(:id {id} :status malformed :message {})", quote(msg));
        let Datum::List(_) = request else { return malformed("a request is a list of :key value pairs") };
        let Some(op) = request.text("op") else { return malformed("a request needs an :op") };
        let need = |key: &str| request.text(key).ok_or_else(|| malformed(&format!("`{op}` needs :{key}")));
        match op {
            "eval" => {
                let code = match need("code") {
                    Ok(code) => code,
                    Err(reply) => return reply,
                };
                let name = request.text("name").unwrap_or("<eval>");
                let answer = match request.text("module") {
                    Some(module) => self.eval_in(code, name, &mut module.to_string(), true),
                    None => self.eval(code, name, true),
                };
                let output = quote(&answer.output);
                match &answer.error {
                    None => {
                        let value = answer.values.last().map_or("", String::as_str);
                        format!("(:id {id} :status ok :value {} :output {output})", quote(value))
                    }
                    Some(msg) => {
                        let stopped = if answer.host_stopped { "#t" } else { "#f" };
                        format!("(:id {id} :status error :message {} :output {output} :host-stopped {stopped})", quote(msg))
                    }
                }
            }
            "parse" => match need("code") {
                Ok(code) => format!("(:id {id} :status ok :framing {})", Self::framing(code)),
                Err(reply) => reply,
            },
            "complete" => match need("prefix") {
                Ok(prefix) => {
                    let names: Vec<String> = self.image.names(&self.module(), prefix).iter().map(|n| quote(n)).collect();
                    format!("(:id {id} :status ok :candidates ({}))", names.join(" "))
                }
                Err(reply) => reply,
            },
            "apropos" => match need("text") {
                Ok(text) => {
                    let names: Vec<String> = self.image.apropos(&self.module(), text).iter().map(|n| quote(n)).collect();
                    format!("(:id {id} :status ok :names ({}))", names.join(" "))
                }
                Err(reply) => reply,
            },
            "describe" => match need("name") {
                Ok(name) => match self.image.describe(&self.module(), name) {
                    None => format!("(:id {id} :status ok :bound #f)"),
                    Some(d) => {
                        let mut reply = format!("(:id {id} :status ok :bound #t :kind {} :value {}", quote(d.kind), quote(&d.value));
                        for (key, text) in [("signature", d.signature), ("doc", d.doc)] {
                            if let Some(text) = text {
                                reply.push_str(&format!(" :{key} {}", quote(&text)));
                            }
                        }
                        reply + ")"
                    }
                },
                Err(reply) => reply,
            },
            "interrupt" => {
                runtime::interrupt();
                format!("(:id {id} :status ok :version {})", quote(env!("CARGO_PKG_VERSION")))
            }
            "ping" => format!("(:id {id} :status ok :version {})", quote(env!("CARGO_PKG_VERSION"))),
            other => malformed(&format!("unknown op `{other}`")),
        }
    }
}

// The wire format: just enough of an s-expression reader for requests.

#[derive(Debug, Clone, PartialEq)]
pub enum Datum {
    /// A symbol, a `:keyword` or `#t` / `#f`, as written.
    Symbol(String),
    Str(String),
    Int(i64),
    List(Vec<Datum>),
}

#[derive(Debug, PartialEq)]
pub enum ReadError {
    /// The text ends inside a datum; more may complete it.
    Incomplete,
    Invalid(String),
}

impl Datum {
    /// The value that follows `:key` in a request.
    fn get(&self, key: &str) -> Option<&Datum> {
        let Datum::List(items) = self else { return None };
        let at = items.iter().position(|d| matches!(d, Datum::Symbol(s) if s.strip_prefix(':') == Some(key)))?;
        items.get(at + 1)
    }

    /// A value given as a string or a symbol: clients write `:op eval` or `:op "eval"`.
    fn text(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            Datum::Str(s) | Datum::Symbol(s) => Some(s),
            _ => None,
        }
    }

    /// The `:op` of a request, for a reader that must act on some ops at once.
    pub fn op(&self) -> Option<&str> {
        self.text("op")
    }
}

/// Write a string as a datum.
pub fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Read the first datum of `src`. Returns it and the number of bytes it took.
pub fn read_datum(src: &str) -> Result<(Datum, usize), ReadError> {
    let mut chars = src.char_indices().peekable();
    read(src, &mut chars).map(|d| (d, chars.peek().map_or(src.len(), |(i, _)| *i)))
}

type Chars<'a> = std::iter::Peekable<std::str::CharIndices<'a>>;

fn read(src: &str, chars: &mut Chars) -> Result<Datum, ReadError> {
    while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
    let Some((start, c)) = chars.next() else { return Err(ReadError::Incomplete) };
    match c {
        '(' => {
            let mut items = Vec::new();
            loop {
                while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {}
                if chars.next_if(|(_, c)| *c == ')').is_some() {
                    return Ok(Datum::List(items));
                }
                items.push(read(src, chars)?);
            }
        }
        ')' => Err(ReadError::Invalid("unexpected `)`".into())),
        '"' => {
            let mut text = String::new();
            loop {
                match chars.next() {
                    None => return Err(ReadError::Incomplete),
                    Some((_, '"')) => return Ok(Datum::Str(text)),
                    Some((_, '\\')) => match chars.next() {
                        None => return Err(ReadError::Incomplete),
                        Some((_, 'n')) => text.push('\n'),
                        Some((_, 't')) => text.push('\t'),
                        Some((_, e)) => text.push(e),
                    },
                    Some((_, c)) => text.push(c),
                }
            }
        }
        _ => {
            let mut end = start + c.len_utf8();
            while let Some((i, c)) = chars.next_if(|(_, c)| !c.is_whitespace() && !matches!(c, '(' | ')' | '"')) {
                end = i + c.len_utf8();
            }
            let atom = &src[start..end];
            Ok(atom.parse().map(Datum::Int).unwrap_or_else(|_| Datum::Symbol(atom.to_string())))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::tests::image;

    #[test]
    fn reading_data() {
        let (d, used) = read_datum(" (:op eval :id 7 :code \"a \\\"b\\\"\\n\") rest").unwrap();
        assert_eq!(used, 35);
        assert_eq!((d.op(), d.get("id"), d.text("code")), (Some("eval"), Some(&Datum::Int(7)), Some("a \"b\"\n")));
        assert_eq!(read_datum("(:op \"ping\""), Err(ReadError::Incomplete));
        assert_eq!(read_datum("(:code \"abc"), Err(ReadError::Incomplete));
        assert_eq!(read_datum("  "), Err(ReadError::Incomplete));
        assert!(matches!(read_datum(") x"), Err(ReadError::Invalid(_))));
        // An atom at the very end may be cut short, but that is the caller's concern.
        assert_eq!(read_datum("ping").unwrap(), (Datum::Symbol("ping".into()), 4));
    }

    #[test]
    fn the_protocol() {
        let (_turn, image) = image();
        let session = Session::new(Arc::new(image), "main");
        let ask = |request: &str| session.handle(&read_datum(request).unwrap().0);

        assert_eq!(ask("(:op eval :id 1 :code \"print(\\\"hi\\\", 2)\\n1 + 2\")"), "(:id 1 :status ok :value \"3\" :output \"hi 2\\n\")");
        assert_eq!(ask("(:op \"eval\" :id 2 :code \"/// Circle area.\\nfn area(r) {\\n 3 * r * r\\n}\")"), "(:id 2 :status ok :value \"area\" :output \"\")");
        assert_eq!(ask("(:op eval :id 3 :code \"let k = 2\")"), "(:id 3 :status ok :value \"\" :output \"\")");
        // What was printed before the failure travels with the error. The report points into the
        // text that defined `area`, which was an earlier request.
        assert_eq!(
            ask("(:op eval :id 4 :name \"scene.rhom\" :code \"print(1)\\narea(\\\"x\\\")\\nprint(2)\")"),
            "(:id 4 :status error :message \"`*` is not defined for an int and a str\\n  at <eval>:3:4\\n  3 |  3 * r * r\\n    |    ^\\n  hint: a str is text, not a number; `int(...)` or `float(...)` reads a number from text\\n  backtrace:\\n    [0] area       at <eval>:3:4\\n    [1] top level  at scene.rhom:2:1\" :output \"1\\n\" :host-stopped #f)"
        );
        assert_eq!(ask("(:op parse :id 5 :code \"fn f() {\")"), "(:id 5 :status ok :framing incomplete)");
        assert_eq!(ask("(:op parse :id 5 :code \"f(1)\")"), "(:id 5 :status ok :framing complete)");
        assert_eq!(ask("(:op parse :id 5 :code \"f(1))\")"), "(:id 5 :status ok :framing invalid)");
        assert_eq!(ask("(:op complete :id 6 :prefix \"ar\")"), "(:id 6 :status ok :candidates (\"area\" \"args\"))");
        assert_eq!(
            ask("(:op describe :id 7 :name area)"),
            "(:id 7 :status ok :bound #t :kind \"fn\" :value \"<fn area>\" :signature \"fn area(r)\" :doc \"Circle area.\")"
        );
        assert_eq!(ask("(:op describe :id 8 :name \"nope\")"), "(:id 8 :status ok :bound #f)");
        assert_eq!(ask("(:op ping :id 9 :later-key 1)"), "(:id 9 :status ok :version \"0.1.0\")");
        assert_eq!(ask("(:op frobnicate :id 10)"), "(:id 10 :status malformed :message \"unknown op `frobnicate`\")");
        assert_eq!(ask("(:op eval :id 11)"), "(:id 11 :status malformed :message \"`eval` needs :code\")");
        assert_eq!(ask("42"), "(:id 0 :status malformed :message \"a request is a list of :key value pairs\")");
    }
}
