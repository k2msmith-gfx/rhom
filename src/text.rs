//! Functions on strs: `str` with a format, `split`, `join`, `trim`, `upper`,
//! `lower`, `starts_with`, `ends_with`, `contains`, `find`, `replace`,
//! `parse_int` and `parse_float`; and `s.len` and `s.chars`.
//!
//! A str never changes: each of these gives a new one. Places in a str count
//! bytes, as `s.len` does; `s.chars` counts the characters, which differ only
//! for text beyond plain ASCII.

use crate::graphics::{array_from, Entry};
use crate::runtime::fail;
use crate::types::{Kind, Ty};
use crate::value::*;

unsafe fn args<'a>(argc: u64, argv: *const Value) -> &'a [Value] {
    if argc == 0 { &[] } else { std::slice::from_raw_parts(argv, argc as usize) }
}

/// The str that a function needs as argument `which` (counted from 1).
fn text(name: &str, which: usize, v: Value) -> Result<&'static str, Value> {
    if v.tag == STR {
        return Ok(v.as_str());
    }
    let place = ["first", "second", "third"].get(which - 1).copied().unwrap_or("next");
    Err(fail(
        format!("`{name}` needs a str as its {place} value, but it was given {}", Kind::of(v).a()),
        0,
        Some("`str(...)` makes text of any value"),
    ))
}

/// `s.len` and `s.chars`, for the runtime and for typed code.
pub fn member(s: &str, name: &str) -> Option<Value> {
    match name {
        "len" => Some(Value::int(s.len() as i64)),
        "chars" => Some(Value::int(s.chars().count() as i64)),
        _ => None,
    }
}

pub extern "C" fn rhom_str_len(s: u64) -> Value {
    Value::int(Value { tag: STR, bits: s }.as_str().len() as i64)
}

pub extern "C" fn rhom_str_chars(s: u64) -> Value {
    Value::int(Value { tag: STR, bits: s }.as_str().chars().count() as i64)
}

/// A value as text in a format: `.2` is two digits after the point.
fn formatted(v: Value, format: &str) -> Result<String, Value> {
    let bad = || {
        fail(
            format!("`{format}` is not a format that `str` knows"),
            0,
            Some("`.2` gives a number with two digits after the point, as in `str(x, \".2\")` or `\"{x:.2}\"`"),
        )
    };
    let digits: usize = format.strip_prefix('.').and_then(|d| d.parse().ok()).filter(|d| *d <= 17).ok_or_else(bad)?;
    let number = |x: f64| format!("{x:.digits$}");
    Ok(match v.tag {
        INT => number(v.bits as i64 as f64),
        FLOAT => number(f64::from_bits(v.bits)),
        VEC2..=MAT4 => {
            let parts: Vec<String> = v.as_floats().iter().map(|x| number(*x as f64)).collect();
            format!("{}({})", Kind::of(v).name(), parts.join(", "))
        }
        _ => {
            return Err(fail(
                format!("a format such as `{format}` is for numbers and vectors, but this is {}", Kind::of(v).a()),
                0,
                Some("leave the format out: `str(value)`, or `{value}` in a string"),
            ))
        }
    })
}

unsafe extern "C" fn builtin_str(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    match args(argc, argv) {
        [v] => Value::str(v.display()),
        [v, f] => match text("str", 2, *f).and_then(|f| formatted(*v, f)) {
            Ok(s) => Value::str(s),
            Err(e) => e,
        },
        _ => fail(
            format!("`str` takes a value, and perhaps a format, but it was given {argc} values"),
            0,
            Some("`str(x)` is x as text; `str(x, \".2\")` shows two digits after the point"),
        ),
    }
}

unsafe extern "C" fn builtin_split(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let s = text("split", 1, *argv)?;
        let sep = text("split", 2, *argv.add(1))?;
        if sep.is_empty() {
            return Err(fail(
                "`split` cannot cut at an empty str".into(),
                0,
                Some("give the text that separates the parts, as in `split(line, \",\")`; `split(line, \" \")` cuts at spaces"),
            ));
        }
        let parts: Vec<Value> = s.split(sep).map(|p| Value::str(p.to_string())).collect();
        array_from(Ty::Str, &parts)
    })()
    .unwrap_or_else(|e| e)
}

/// `join(parts, sep)`: the strs of an array with `sep` between them. `join`
/// of one value waits for a thread, so the thread's `join` comes here first.
pub unsafe fn join_text(argv: *const Value) -> Value {
    (|| {
        let parts = *argv;
        if parts.tag != ARRAY {
            return Err(fail(
                format!("`join` of two values needs an array of strs first, but it was given {}", Kind::of(parts).a()),
                0,
                Some("`join([\"a\", \"b\"], \", \")` gives \"a, b\"; `join(thread)` waits for a thread"),
            ));
        }
        let sep = text("join", 2, *argv.add(1))?;
        let mut out = String::new();
        for (i, v) in parts.as_array().values().into_iter().enumerate() {
            if i > 0 {
                out.push_str(sep);
            }
            match v.tag {
                STR => out.push_str(v.as_str()),
                _ => {
                    return Err(fail(
                        format!("`join` puts strs together, but element {i} is {}", Kind::of(v).a()),
                        0,
                        Some("make text of each first: `join(map(values, str), \", \")`"),
                    ))
                }
            }
        }
        Ok(Value::str(out))
    })()
    .unwrap_or_else(|e| e)
}

macro_rules! of_one {
    ($($code:ident, $name:literal, $f:expr;)*) => {
        $(unsafe extern "C" fn $code(_: *const Closure, _: u64, argv: *const Value) -> Value {
            match text($name, 1, *argv) {
                Ok(s) => $f(s),
                Err(e) => e,
            }
        })*
    };
}

of_one! {
    builtin_trim, "trim", |s: &str| Value::str(s.trim().to_string());
    builtin_upper, "upper", |s: &str| Value::str(s.to_uppercase());
    builtin_lower, "lower", |s: &str| Value::str(s.to_lowercase());
    builtin_parse_int, "parse_int", |s: &str| s.trim().parse::<i64>().map_or(Value::NONE, Value::int);
    builtin_parse_float, "parse_float", |s: &str| s.trim().parse::<f64>().map_or(Value::NONE, Value::float);
}

macro_rules! of_two {
    ($($code:ident, $name:literal, $f:expr;)*) => {
        $(unsafe extern "C" fn $code(_: *const Closure, _: u64, argv: *const Value) -> Value {
            match (text($name, 1, *argv), text($name, 2, *argv.add(1))) {
                (Ok(a), Ok(b)) => $f(a, b),
                (Err(e), _) | (_, Err(e)) => e,
            }
        })*
    };
}

of_two! {
    builtin_starts_with, "starts_with", |s: &str, p: &str| Value::bool(s.starts_with(p));
    builtin_ends_with, "ends_with", |s: &str, p: &str| Value::bool(s.ends_with(p));
    builtin_contains, "contains", |s: &str, p: &str| Value::bool(s.contains(p));
    builtin_find, "find", |s: &str, p: &str| Value::int(s.find(p).map_or(-1, |i| i as i64));
}

unsafe extern "C" fn builtin_replace(_: *const Closure, _: u64, argv: *const Value) -> Value {
    (|| {
        let s = text("replace", 1, *argv)?;
        let old = text("replace", 2, *argv.add(1))?;
        let new = text("replace", 3, *argv.add(2))?;
        if old.is_empty() {
            return Err(fail("`replace` cannot look for an empty str".into(), 0, Some("give the text to take out second, as in `replace(s, \"cat\", \"dog\")`")));
        }
        Ok(Value::str(s.replace(old, new)))
    })()
    .unwrap_or_else(|e| e)
}

pub fn builtins() -> Vec<Entry> {
    vec![
        ("str", "fn str(value, format)", "The value as text. A format for numbers and vectors may follow: `str(x, \".2\")` shows two digits after the point, as `\"{x:.2}\"` does.", VARIADIC, builtin_str),
        ("split", "fn split(s, sep)", "The parts of s between each sep, as an array of strs: `split(\"a,b\", \",\")` is `[\"a\", \"b\"]`.", 2, builtin_split),
        ("trim", "fn trim(s)", "s without spaces, tabs and line breaks at its ends.", 1, builtin_trim),
        ("upper", "fn upper(s)", "s in capital letters.", 1, builtin_upper),
        ("lower", "fn lower(s)", "s in small letters.", 1, builtin_lower),
        ("starts_with", "fn starts_with(s, part)", "Whether s begins with part.", 2, builtin_starts_with),
        ("ends_with", "fn ends_with(s, part)", "Whether s ends with part.", 2, builtin_ends_with),
        ("contains", "fn contains(s, part)", "Whether part is somewhere in s.", 2, builtin_contains),
        ("find", "fn find(s, part)", "Where part first is in s, counted in bytes from 0, or -1 if it is not there.", 2, builtin_find),
        ("replace", "fn replace(s, old, new)", "s with every old in it changed to new.", 3, builtin_replace),
        ("parse_int", "fn parse_int(s)", "The whole number that s says, or none if it says none: `parse_int(\"42\")` is 42.", 1, builtin_parse_int),
        ("parse_float", "fn parse_float(s)", "The number that s says, or none if it says none: `parse_float(\"2.5\")` is 2.5.", 1, builtin_parse_float),
    ]
}
