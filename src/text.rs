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
    // A char does where a str of one character would.
    if v.tag == CHAR {
        return Ok(char_text(v.as_char()));
    }
    let place = ["first", "second", "third"].get(which - 1).copied().unwrap_or("next");
    Err(fail(
        format!("`{name}` needs a str as its {place} value, but it was given {}", Kind::of(v).a()),
        0,
        Some("`str(...)` makes text of any value"),
    ))
}

/// A char as a str of one character, kept for good: there is one for each
/// char that a program has ever used this way.
pub fn char_text(c: char) -> &'static str {
    static KNOWN: std::sync::Mutex<Option<std::collections::HashMap<char, &'static str>>> = std::sync::Mutex::new(None);
    let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
    known.get_or_insert_with(Default::default).entry(c).or_insert_with(|| Box::leak(c.to_string().into_boxed_str()))
}

/// `s.len` and `s.chars`, for the runtime and for typed code.
pub fn member(s: &str, name: &str) -> Option<Value> {
    match name {
        "len" => Some(Value::int(s.len() as i64)),
        "chars" => Some(Value::int(s.chars().count() as i64)),
        _ => None,
    }
}

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_str_len(s: u64) -> Value {
    Value::int(Value { tag: STR, bits: s }.as_str().len() as i64)
}

#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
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
                CHAR => out.push(v.as_char()),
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
    upper_str, "upper", |s: &str| Value::str(s.to_uppercase());
    lower_str, "lower", |s: &str| Value::str(s.to_lowercase());
    builtin_parse_int, "parse_int", |s: &str| s.trim().parse::<i64>().map_or(Value::NONE, Value::int);
    builtin_parse_float, "parse_float", |s: &str| s.trim().parse::<f64>().map_or(Value::NONE, Value::float);
}

/// A char in the other case, when that is one char too; a str gives a str.
unsafe extern "C" fn builtin_upper(f: *const Closure, argc: u64, argv: *const Value) -> Value {
    let v = *argv;
    let mut up = if v.tag == CHAR { v.as_char().to_uppercase() } else { return upper_str(f, argc, argv) };
    match (up.next(), up.next()) {
        (Some(c), None) => Value::char(c),
        _ => v,
    }
}

unsafe extern "C" fn builtin_lower(f: *const Closure, argc: u64, argv: *const Value) -> Value {
    let v = *argv;
    let mut low = if v.tag == CHAR { v.as_char().to_lowercase() } else { return lower_str(f, argc, argv) };
    match (low.next(), low.next()) {
        (Some(c), None) => Value::char(c),
        _ => v,
    }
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
        ("printf", "fn printf(format, values...)", "Print the values in the `%` places of the format, as C's printf does, without a line break at the end: `printf(\"%-8s %6.2f\\n\", name, price)`. `%d` an int, `%f` `%e` `%g` a number, `%x` `%o` `%b` an int in base 16, 8 or 2, `%s` any value, `%c` a character, `%%` a `%`; flags `-` `0` `+`, a width and a precision may come between.", VARIADIC, builtin_printf),
        ("format", "fn format(format, values...)", "The text that `printf` would print, as a str.", VARIADIC, builtin_format),
        ("str", "fn str(value, format)", "The value as text. A format for numbers and vectors may follow: `str(x, \".2\")` shows two digits after the point, as `\"{x:.2}\"` does.", VARIADIC, builtin_str),
        ("split", "fn split(s, sep)", "The parts of s between each sep, as an array of strs: `split(\"a,b\", \",\")` is `[\"a\", \"b\"]`.", 2, builtin_split),
        ("trim", "fn trim(s)", "s without spaces, tabs and line breaks at its ends.", 1, builtin_trim),
        ("upper", "fn upper(s)", "s in capital letters; a char gives a char.", 1, builtin_upper),
        ("lower", "fn lower(s)", "s in small letters; a char gives a char.", 1, builtin_lower),
        ("starts_with", "fn starts_with(s, part)", "Whether s begins with part.", 2, builtin_starts_with),
        ("ends_with", "fn ends_with(s, part)", "Whether s ends with part.", 2, builtin_ends_with),
        ("contains", "fn contains(s, part)", "Whether part is somewhere in s.", 2, builtin_contains),
        ("find", "fn find(s, part)", "Where part first is in s, counted in bytes from 0, or -1 if it is not there.", 2, builtin_find),
        ("replace", "fn replace(s, old, new)", "s with every old in it changed to new.", 3, builtin_replace),
        ("parse_int", "fn parse_int(s)", "The whole number that s says, or none if it says none: `parse_int(\"42\")` is 42.", 1, builtin_parse_int),
        ("parse_float", "fn parse_float(s)", "The number that s says, or none if it says none: `parse_float(\"2.5\")` is 2.5.", 1, builtin_parse_float),
    ]
}

// printf and format

/// `format(fmt, values...)`: the values put into the `%` places of fmt, as C's
/// `printf` does: `%d` an int, `%f` `%e` `%g` a number, `%x` `%o` `%b` an
/// int in base 16, 8 or 2, `%s` or `%v` any value, `%c` a character, `%%`
/// a `%`. Between `%` and the letter come flags (`-` to the left, `0` to fill
/// with zeros, `+` always a sign, a space for one), a width, and `.` with a
/// precision: `%8.3f`, `%-10s`, `%05d`.
pub fn printf(name: &str, fmt: &str, values: &[Value]) -> Result<String, Value> {
    let hint = "write `%d` for an int, `%.2f` for a float with two digits after the point, `%s` for any value, and `%%` for a `%`";
    let mut out = String::new();
    let mut chars = fmt.chars().peekable();
    let mut next = 0;
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let (mut left, mut zero, mut plus, mut space) = (false, false, false, false);
        while let Some(&f) = chars.peek() {
            match f {
                '-' => left = true,
                '0' => zero = true,
                '+' => plus = true,
                ' ' => space = true,
                _ => break,
            }
            chars.next();
        }
        let mut width = 0usize;
        while let Some(d) = chars.peek().and_then(|c| c.to_digit(10)) {
            width = width * 10 + d as usize;
            chars.next();
        }
        let mut precision = None;
        if chars.peek() == Some(&'.') {
            chars.next();
            let mut p = 0usize;
            while let Some(d) = chars.peek().and_then(|c| c.to_digit(10)) {
                p = p * 10 + d as usize;
                chars.next();
            }
            precision = Some(p.min(40));
        }
        let Some(conv) = chars.next() else {
            return Err(fail(format!("the format given to `{name}` ends with a `%` and no letter after it"), 0, Some(hint)));
        };
        if conv == '%' {
            out.push('%');
            continue;
        }
        let Some(&v) = values.get(next) else {
            let places = fmt.matches('%').count() - 2 * fmt.matches("%%").count();
            return Err(fail(
                format!("the format given to `{name}` has {}, but it was given {}", count(places, "`%` place"), count(values.len(), "value")),
                0,
                Some("give one value for each `%` place, in order"),
            ));
        };
        next += 1;
        let wrong = |wants: &str| {
            fail(
                format!("`%{conv}` in the format given to `{name}` needs {wants}, but value {next} is {}", Kind::of(v).a()),
                0,
                Some(hint),
            )
        };
        let number = |x: f64| -> String {
            match conv {
                'f' | 'F' => format!("{x:.*}", precision.unwrap_or(6)),
                'e' | 'E' => exponent(x, precision.unwrap_or(6), conv == 'E'),
                _ => general(x, precision.unwrap_or(6), conv == 'G'),
            }
        };
        let (body, numeric) = match conv {
            'd' | 'i' => match v.tag {
                INT => ((v.bits as i64).to_string(), true),
                FLOAT if f64::from_bits(v.bits).fract() == 0.0 => ((f64::from_bits(v.bits) as i64).to_string(), true),
                _ => return Err(wrong("an int (a float with a fraction needs `%f`)")),
            },
            'x' | 'X' | 'o' | 'b' if v.tag == INT => {
                let n = v.bits as i64;
                let digits = match conv {
                    'x' => format!("{:x}", n.unsigned_abs()),
                    'X' => format!("{:X}", n.unsigned_abs()),
                    'o' => format!("{:o}", n.unsigned_abs()),
                    _ => format!("{:b}", n.unsigned_abs()),
                };
                (if n < 0 { format!("-{digits}") } else { digits }, true)
            }
            'x' | 'X' | 'o' | 'b' => return Err(wrong("an int")),
            'f' | 'F' | 'e' | 'E' | 'g' | 'G' => match v.tag {
                INT => (number(v.bits as i64 as f64), true),
                FLOAT => (number(f64::from_bits(v.bits)), true),
                VEC2..=MAT4 => {
                    let parts: Vec<String> = v.as_floats().iter().map(|x| number(*x as f64)).collect();
                    (format!("{}({})", Kind::of(v).name(), parts.join(", ")), false)
                }
                _ => return Err(wrong("a number or a vector")),
            },
            's' | 'v' => {
                let s = v.display();
                (precision.map_or(s.clone(), |p| s.chars().take(p).collect()), false)
            }
            'c' => match v.tag {
                CHAR => (v.as_char().to_string(), false),
                INT => match char::from_u32(v.bits as u32) {
                    Some(c) => (c.to_string(), false),
                    None => return Err(wrong("the number of a character")),
                },
                STR if v.as_str().chars().count() == 1 => (v.as_str().to_string(), false),
                _ => return Err(wrong("a char, or the number of one")),
            },
            other => {
                return Err(fail(format!("`%{other}` is not a place that `{name}` knows"), 0, Some(hint)));
            }
        };
        // The sign, then zeros or spaces to fill the width.
        let (sign, digits) = match body.strip_prefix('-') {
            Some(rest) if numeric => ("-", rest.to_string()),
            _ if numeric && plus => ("+", body),
            _ if numeric && space => (" ", body),
            _ => ("", body),
        };
        let len = sign.chars().count() + digits.chars().count();
        let fill = width.saturating_sub(len);
        if left {
            out.push_str(sign);
            out.push_str(&digits);
            out.extend(std::iter::repeat_n(' ', fill));
        } else if zero && numeric {
            out.push_str(sign);
            out.extend(std::iter::repeat_n('0', fill));
            out.push_str(&digits);
        } else {
            out.extend(std::iter::repeat_n(' ', fill));
            out.push_str(sign);
            out.push_str(&digits);
        }
    }
    if next < values.len() {
        return Err(fail(
            format!("`{name}` was given {}, but its format has only {}", count(values.len(), "value"), count(next, "`%` place")),
            0,
            Some("put a `%` place, such as `%d` or `%s`, in the format for each value"),
        ));
    }
    Ok(out)
}

/// "1 value", "2 values".
fn count(n: usize, thing: &str) -> String {
    if n == 1 { format!("1 {thing}") } else { format!("{n} {thing}s") }
}

/// `%e`: 1.500000e+03.
fn exponent(x: f64, precision: usize, upper: bool) -> String {
    let s = format!("{x:.precision$e}");
    let (mantissa, exp) = s.split_once('e').unwrap_or((&s, "0"));
    let exp: i32 = exp.parse().unwrap_or(0);
    let e = if upper { 'E' } else { 'e' };
    format!("{mantissa}{e}{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs())
}

/// `%g`: the shorter of `%f` and `%e`, without zeros at the end.
fn general(x: f64, precision: usize, upper: bool) -> String {
    if x == 0.0 || !x.is_finite() {
        return if x.is_finite() { "0".into() } else { x.to_string() };
    }
    let p = precision.max(1);
    let exp = x.abs().log10().floor() as i32;
    let trim = |s: String| if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
    if exp < -4 || exp >= p as i32 {
        let s = exponent(x, p - 1, upper);
        let (mantissa, rest) = s.split_at(s.find(['e', 'E']).unwrap_or(s.len()));
        format!("{}{rest}", trim(mantissa.to_string()))
    } else {
        trim(format!("{x:.*}", (p as i32 - 1 - exp).max(0) as usize))
    }
}

unsafe extern "C" fn builtin_format(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    formatting("format", args(argc, argv)).map_or_else(|e| e, Value::str)
}

unsafe extern "C" fn builtin_printf(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    match formatting("printf", args(argc, argv)) {
        Ok(text) => {
            crate::runtime::write_out(&text);
            Value::NONE
        }
        Err(e) => e,
    }
}

fn formatting(name: &str, values: &[Value]) -> Result<String, Value> {
    match values.split_first() {
        Some((fmt, rest)) if fmt.tag == STR => printf(name, fmt.as_str(), rest),
        Some((fmt, _)) => Err(fail(
            format!("`{name}` needs a format first, a str, but it was given {}", Kind::of(*fmt).a()),
            0,
            Some("as in `printf(\"%d items, %.2f each\\n\", n, price)`"),
        )),
        None => Err(fail(format!("`{name}` needs a format"), 0, Some("as in `printf(\"%d items, %.2f each\\n\", n, price)`"))),
    }
}
