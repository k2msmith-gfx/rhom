//! Reading and writing: `input`, `read_file`, `write_file`, `append_file`,
//! `lines`, `args` and `env`; and `ord` and `chr`, between a character and
//! its number.

use crate::graphics::{array_from, Entry};
use crate::runtime::{fail, write_out};
use crate::types::{Kind, Ty};
use crate::value::*;
use std::sync::OnceLock;

/// What came after the program's file on the command line.
static ARGS: OnceLock<Vec<String>> = OnceLock::new();

pub fn set_args(args: Vec<String>) {
    let _ = ARGS.set(args);
}

unsafe fn args<'a>(argc: u64, argv: *const Value) -> &'a [Value] {
    if argc == 0 { &[] } else { std::slice::from_raw_parts(argv, argc as usize) }
}

/// The str a function needs, or an error that says what it was given.
fn text(name: &str, what: &str, v: Value, hint: &str) -> Result<&'static str, Value> {
    if v.tag == STR {
        return Ok(v.as_str());
    }
    Err(fail(format!("`{name}` needs {what}, a str, but it was given {}", Kind::of(v).a()), 0, Some(hint)))
}

fn strs(items: impl IntoIterator<Item = String>) -> Value {
    let values: Vec<Value> = items.into_iter().map(Value::str).collect();
    array_from(Ty::Str, &values).unwrap_or_else(|e| e)
}

/// The error of a program built for wasm that was given no directory to
/// use, if `e` is that: it can open no file at all.
pub fn no_directory(doing: &str, path: &str, e: &std::io::Error) -> Option<Value> {
    (cfg!(target_arch = "wasm32") && e.to_string().contains("pre-opened")).then(|| {
        fail(
            format!("\"{path}\" cannot be {doing}: the program was given no directory to use"),
            0,
            Some("a built program sees only the directories it is given: run it as `wasmtime --dir=. program.wasm` to give it the one it is run from"),
        )
    })
}

/// What went wrong with a file, in plain words.
fn file_error(doing: &str, path: &str, e: std::io::Error) -> Value {
    use std::io::ErrorKind::*;
    if let Some(error) = no_directory(doing, path, &e) {
        return error;
    }
    let here = std::env::current_dir().map(|d| d.display().to_string()).unwrap_or_default();
    let (msg, hint) = match e.kind() {
        NotFound if doing == "read" => (format!("there is no file \"{path}\""), format!("check the name; a path that does not start with / is found from {here}")),
        NotFound => (format!("\"{path}\" cannot be written: its directory does not exist"), "make the directory first, or check the path".to_string()),
        PermissionDenied => (format!("\"{path}\" cannot be {doing}: permission denied"), "choose a file that you may change, such as one in your own directory".to_string()),
        InvalidData => (format!("\"{path}\" is not text"), "`read_file` reads text files, such as .txt or .csv".to_string()),
        IsADirectory => (format!("\"{path}\" is a directory, not a file"), "give the path of a file inside it".to_string()),
        _ => (format!("\"{path}\" cannot be {doing}: {e}"), "check the path".to_string()),
    };
    fail(msg, 0, Some(&hint))
}

unsafe extern "C" fn builtin_input(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    let prompt = match args(argc, argv) {
        [] => String::new(),
        [prompt] => prompt.display(),
        more => return fail(format!("`input` takes a prompt or nothing, but it was given {} values", more.len()), 0, Some("as in `input(\"your name? \")`")),
    };
    // An editor connected over Swank asks its user.
    if let Some(line) = crate::runtime::read_from_source(&prompt) {
        return line.map_or(Value::NONE, Value::str);
    }
    write_out(&prompt);
    let mut line = String::new();
    match std::io::stdin().read_line(&mut line) {
        Ok(0) => Value::NONE,
        Ok(_) => {
            let end = line.trim_end_matches(['\n', '\r']).len();
            line.truncate(end);
            Value::str(line)
        }
        Err(e) => fail(format!("the keyboard cannot be read: {e}"), 0, None),
    }
}

unsafe extern "C" fn builtin_read_file(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let path = match text("read_file", "the name of a file", *argv, "as in `read_file(\"data.txt\")`") {
        Ok(p) => p,
        Err(e) => return e,
    };
    std::fs::read_to_string(path).map_or_else(|e| file_error("read", path, e), Value::str)
}

unsafe fn write(name: &str, argv: *const Value, append: bool) -> Value {
    let example = format!("as in `{name}(\"out.txt\", \"some text\\n\")`");
    let path = match text(name, "the name of a file as its first value", *argv, &example) {
        Ok(p) => p,
        Err(e) => return e,
    };
    let contents = match text(name, "the text to write as its second value", *argv.add(1), "`str(...)` makes text of any value") {
        Ok(t) => t,
        Err(e) => return e,
    };
    let done = if append {
        use std::io::Write;
        std::fs::OpenOptions::new().create(true).append(true).open(path).and_then(|mut f| f.write_all(contents.as_bytes()))
    } else {
        std::fs::write(path, contents)
    };
    done.map_or_else(|e| file_error("written", path, e), |()| Value::NONE)
}

unsafe extern "C" fn builtin_write_file(_: *const Closure, _: u64, argv: *const Value) -> Value {
    write("write_file", argv, false)
}

unsafe extern "C" fn builtin_append_file(_: *const Closure, _: u64, argv: *const Value) -> Value {
    write("append_file", argv, true)
}

unsafe extern "C" fn builtin_lines(_: *const Closure, _: u64, argv: *const Value) -> Value {
    match text("lines", "some text", *argv, "as in `lines(read_file(\"data.txt\"))`") {
        Ok(t) => strs(t.lines().map(str::to_string)),
        Err(e) => e,
    }
}

unsafe extern "C" fn builtin_args(_: *const Closure, _: u64, _: *const Value) -> Value {
    strs(ARGS.get().cloned().unwrap_or_default())
}

unsafe extern "C" fn builtin_env(_: *const Closure, _: u64, argv: *const Value) -> Value {
    match text("env", "the name of a variable", *argv, "as in `env(\"HOME\")`") {
        Ok(name) => std::env::var(name).map_or(Value::NONE, Value::str),
        Err(e) => e,
    }
}

unsafe extern "C" fn builtin_ord(_: *const Closure, _: u64, argv: *const Value) -> Value {
    if (*argv).tag == CHAR {
        return Value::int((*argv).bits as i64);
    }
    let c = match text("ord", "a char", *argv, "as in `ord('a')`, which is 97") {
        Ok(c) => c,
        Err(e) => return e,
    };
    let mut chars = c.chars();
    match (chars.next(), chars.next()) {
        (Some(one), None) => Value::int(one as i64),
        _ => fail(
            format!("`ord` needs one character, but \"{c}\" has {}", c.chars().count()),
            0,
            Some("give one char, as in `ord('a')`, or go through a str's chars with `for c in s`"),
        ),
    }
}

unsafe extern "C" fn builtin_chr(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let n = *argv;
    if n.tag != INT {
        return fail(format!("`chr` needs the number of a character, an int, but it was given {}", Kind::of(n).a()), 0, Some("as in `chr(97)`, which is 'a'"));
    }
    let code = n.bits as i64;
    match u32::try_from(code).ok().and_then(char::from_u32) {
        Some(c) => Value::char(c),
        None => fail(format!("{code} is not the number of a character"), 0, Some("characters are numbered from 0 to 1114111; `ord('a')` gives a char's number")),
    }
}

pub fn builtins() -> Vec<Entry> {
    vec![
        ("input", "fn input(prompt)", "Read a line typed at the keyboard, without its line break; `none` once there is no more. A prompt, if given, is written first: `input(\"name? \")`.", VARIADIC, builtin_input),
        ("read_file", "fn read_file(path)", "The text of a file, as one str. `lines(read_file(path))` gives its lines.", 1, builtin_read_file),
        ("write_file", "fn write_file(path, text)", "Write text to a file, replacing what it held. End each line with `\\n`.", 2, builtin_write_file),
        ("append_file", "fn append_file(path, text)", "Add text to the end of a file, making the file if it is not there.", 2, builtin_append_file),
        ("lines", "fn lines(text)", "The lines of some text, as an array of strs, without their line breaks.", 1, builtin_lines),
        ("args", "fn args()", "What was written after the program's file on the command line, as an array of strs: for `rhom run app.rhom a b`, `[\"a\", \"b\"]`.", 0, builtin_args),
        ("env", "fn env(name)", "The value of an environment variable, such as `env(\"HOME\")`, or `none` if it is not set.", 1, builtin_env),
        ("ord", "fn ord(c)", "The number of a char: `ord('a')` is 97.", 1, builtin_ord),
        ("chr", "fn chr(n)", "The char with a number: `chr(97)` is 'a'.", 1, builtin_chr),
    ]
}
