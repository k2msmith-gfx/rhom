//! Error reports (see "Error messages" in docs/design.md).
//!
//! Every error is a `Diagnostic`: what is wrong, where, and when there is a
//! likely fix, a hint. Students use Rhom, so the wording is in the program's
//! terms and a hint only ever names something that exists.

/// A place in a source text. Lines and columns count from 1; line 0 means unknown.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Diagnostic {
    pub msg: String,
    pub pos: Pos,
    /// Which source text `pos` is in: an id given by the image, or 0 for the text being read.
    pub source: u32,
    pub hint: Option<String>,
    /// A further fact that helps, such as how the function that was called is defined.
    pub note: Option<String>,
    /// The functions that were running, innermost first, each with the packed position it had reached.
    pub trace: Vec<(String, u64)>,
    /// The break prompt has already shown this error.
    pub broke: bool,
    /// The host stopped the code; the code did not fail.
    pub interrupted: bool,
    /// For a parse error: the text ended early, and more of it could be valid.
    pub incomplete: bool,
}

impl Diagnostic {
    pub fn new(msg: impl Into<String>, pos: Pos) -> Diagnostic {
        Diagnostic { msg: msg.into(), pos, source: 0, hint: None, note: None, trace: Vec::new(), broke: false, interrupted: false, incomplete: false }
    }

    pub fn hint(mut self, hint: impl Into<String>) -> Diagnostic {
        self.hint = Some(hint.into());
        self
    }

    /// The report as shown to a person. `text` is the source the position is in, if known.
    pub fn render(&self, name: &str, text: Option<&str>) -> String {
        let mut out = format!("error: {}", self.msg);
        if self.pos.line > 0 {
            out.push_str(&format!("\n  at {name}:{}:{}", self.pos.line, self.pos.col));
            if let Some(line) = text.and_then(|t| t.lines().nth(self.pos.line as usize - 1)) {
                let number = self.pos.line.to_string();
                // A tab in the source would put the mark in the wrong column.
                let line = line.replace('\t', " ");
                let indent = " ".repeat(self.pos.col.saturating_sub(1) as usize);
                out.push_str(&format!("\n  {number} | {line}\n  {} | {indent}^", " ".repeat(number.len())));
            }
        }
        if let Some(note) = &self.note {
            out.push_str(&format!("\n  note: {note}"));
        }
        if let Some(hint) = &self.hint {
            out.push_str(&format!("\n  hint: {hint}"));
        }
        out
    }
}

/// The candidate closest to `name`, if one is close enough to be a likely misspelling.
pub fn nearest<'a>(name: &str, candidates: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let limit = match name.chars().count() {
        0..=2 => return None,
        3..=5 => 1,
        _ => 2,
    };
    candidates
        .into_iter()
        .filter(|c| *c != name)
        .map(|c| (distance(name, c), c))
        .filter(|(d, _)| *d <= limit)
        .min_by_key(|(d, c)| (*d, c.len()))
        .map(|(_, c)| c)
}

/// Edit distance, counting a swap of neighbours as one edit, ignoring case.
fn distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.to_lowercase().chars().collect();
    let b: Vec<char> = b.to_lowercase().chars().collect();
    let mut rows = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in rows.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=b.len() {
        rows[0][j] = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let change = (a[i - 1] != b[j - 1]) as usize;
            let mut best = (rows[i - 1][j] + 1).min(rows[i][j - 1] + 1).min(rows[i - 1][j - 1] + change);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(rows[i - 2][j - 2] + 1);
            }
            rows[i][j] = best;
        }
    }
    rows[a.len()][b.len()]
}

/// For a word that means something in another language but is only a name in Rhom: what to write.
pub fn from_another_language(word: &str) -> Option<&'static str> {
    Some(match word {
        "def" | "function" | "func" | "fun" | "defn" | "proc" | "sub" => "a function is defined with `fn`: `fn name(a, b) { ... }`",
        "elif" | "elsif" | "elseif" => "write `else if`",
        "and" => "write `&&` for \"and\"",
        "or" => "write `||` for \"or\"",
        "not" => "write `!` for \"not\": `!done`",
        "then" | "do" | "end" | "begin" | "endif" | "fi" | "done" => "a block is wrapped in braces: `{ ... }`",
        "null" | "nil" | "None" | "undefined" | "NULL" | "nullptr" | "Nothing" => "the empty value is written `none`",
        "True" | "TRUE" => "write `true`, in lower case",
        "False" | "FALSE" => "write `false`, in lower case",
        "const" | "auto" | "val" | "int" | "float" | "double" | "string" | "bool" | "char" | "long" | "void" => {
            "a variable is declared with `let` (or `var` if it will change), and a type goes after the name: `let x: int = 5`"
        }
        "elseif:" | "switch" | "case" => "to choose between cases use `match value { pattern => result }`",
        "foreach" => "write `for item in collection { ... }`",
        "lambda" => "an unnamed function is written `fn(x) { ... }`",
        "println" | "printf" | "puts" | "echo" | "console" | "cout" | "printLn" | "Print" => "to print, call `print(a, b)`",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_names() {
        let names = ["normalize", "brighten", "area", "print", "sqrt"];
        assert_eq!(nearest("normalise", names), Some("normalize"));
        assert_eq!(nearest("brigthen", names), Some("brighten"));
        assert_eq!(nearest("Area", names), Some("area"));
        assert_eq!(nearest("prnt", names), Some("print"));
        assert_eq!(nearest("render", names), None);
        assert_eq!(nearest("ab", names), None);
    }

    #[test]
    fn a_rendered_report() {
        let d = Diagnostic::new("`+` is not defined for an int and a str", Pos { line: 2, col: 9 }).hint("use `++`");
        assert_eq!(
            d.render("demo.rhom", Some("let a = 1\nlet b = a + \"x\"\n")),
            "error: `+` is not defined for an int and a str\n  at demo.rhom:2:9\n  2 | let b = a + \"x\"\n    |         ^\n  hint: use `++`"
        );
        assert_eq!(Diagnostic::new("interrupted", Pos::default()).render("x", None), "error: interrupted");
    }
}
