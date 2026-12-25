//! Random numbers: `random()`, `random(a, b)` and `seed(n)`.
//!
//! Each thread has its own generator, xoshiro256++, so threads never wait
//! for each other and `parallel_for` needs no care. A generator starts from
//! the program's seed and the order in which threads first ask for a number.
//! `seed(n)` sets the program's seed and starts every thread's generator
//! again, the next time that thread asks: a program on one thread then gives
//! the same numbers on every run.

use crate::graphics::Entry;
use crate::runtime::fail;
use crate::value::*;
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

/// The seed that `seed(n)` set, or one taken from the clock.
static SEED: AtomicU64 = AtomicU64::new(0);
/// Changed by each `seed(n)`, so that every thread starts again.
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// How many threads have started a generator since the last seed.
static STREAMS: AtomicU64 = AtomicU64::new(0);

thread_local! {
    /// The state, and the generation it was started in (0: not yet started).
    static STATE: Cell<([u64; 4], u64)> = const { Cell::new(([0; 4], 0)) };
}

fn splitmix(x: &mut u64) -> u64 {
    *x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *x;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// The next 64 random bits of this thread's generator.
fn next() -> u64 {
    STATE.with(|cell| {
        let (mut s, started) = cell.get();
        let generation = GENERATION.load(Ordering::Acquire) + 1;
        if started != generation {
            if generation == 1 && SEED.load(Ordering::Relaxed) == 0 {
                // No `seed` yet: a different sequence on every run.
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
                let _ = SEED.compare_exchange(0, now | 1, Ordering::AcqRel, Ordering::Relaxed);
            }
            let stream = STREAMS.fetch_add(1, Ordering::AcqRel);
            let mut x = SEED.load(Ordering::Acquire) ^ stream.wrapping_mul(0xD1B5_4A32_D192_ED03);
            s = [splitmix(&mut x), splitmix(&mut x), splitmix(&mut x), splitmix(&mut x)];
        }
        // xoshiro256++, by Blackman and Vigna.
        let result = s[0].wrapping_add(s[3]).rotate_left(23).wrapping_add(s[0]);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        cell.set((s, generation));
        result
    })
}

/// A float from 0 up to 1, never 1 itself.
pub fn unit() -> f64 {
    (next() >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
}

/// A whole number from `low` to `high`, both included. `low <= high`.
fn between(low: i64, high: i64) -> i64 {
    let span = (high as i128 - low as i128 + 1) as u128;
    if span > u64::MAX as u128 {
        return next() as i64;
    }
    // Lemire's method: no number is more likely than another.
    let span = span as u64;
    loop {
        let m = next() as u128 * span as u128;
        if (m as u64) >= span.wrapping_neg() % span {
            return low.wrapping_add((m >> 64) as i64);
        }
    }
}

/// `random()` in typed code.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_random() -> Value {
    Value::float(unit())
}

/// `random(a, b)` of two ints in typed code; an error if `a > b`.
#[inline(never)]
#[cfg_attr(not(target_arch = "wasm32"), no_mangle)]
pub extern "C" fn rhom_random_int(low: u64, high: u64) -> Value {
    let (low, high) = (low as i64, high as i64);
    if low > high {
        return backwards(Value::int(low), Value::int(high));
    }
    Value::int(between(low, high))
}

fn backwards(low: Value, high: Value) -> Value {
    fail(
        format!("`random({}, {})` has its smallest number second", low.display(), high.display()),
        0,
        Some(&format!("write the smaller one first: `random({}, {})`", high.display(), low.display())),
    )
}

unsafe extern "C" fn builtin_random(_: *const Closure, argc: u64, argv: *const Value) -> Value {
    let args = if argc == 0 { &[][..] } else { std::slice::from_raw_parts(argv, argc as usize) };
    match args {
        [] => Value::float(unit()),
        [a, b] if a.tag == INT && b.tag == INT => rhom_random_int(a.bits, b.bits),
        [a, b] if matches!(a.tag, INT | FLOAT) && matches!(b.tag, INT | FLOAT) => {
            let number = |v: &Value| if v.tag == INT { v.bits as i64 as f64 } else { f64::from_bits(v.bits) };
            let (low, high) = (number(a), number(b));
            if low > high {
                return backwards(*a, *b);
            }
            Value::float(low + (high - low) * unit())
        }
        [a, b] => fail(
            format!("`random` takes two numbers, but it was given {} and {}", crate::types::Kind::of(*a).a(), crate::types::Kind::of(*b).a()),
            0,
            Some("`random(1, 6)` is a whole number from 1 to 6; `random(0.0, 2.5)` a float between them"),
        ),
        _ => fail(
            format!("`random` takes no values or two, but it was given {argc}"),
            0,
            Some("`random()` is a float from 0 up to 1; `random(1, 6)` a whole number from 1 to 6"),
        ),
    }
}

unsafe extern "C" fn builtin_seed(_: *const Closure, _: u64, argv: *const Value) -> Value {
    let n = *argv;
    if n.tag != INT {
        return fail(format!("`seed` takes an int, but it was given {}", crate::types::Kind::of(n).a()), 0, Some("any whole number will do, as in `seed(42)`"));
    }
    // 0 means "not seeded", so it is moved aside.
    SEED.store(splitmix(&mut (n.bits ^ 0x5EED)) | 1, Ordering::Release);
    STREAMS.store(0, Ordering::Release);
    GENERATION.fetch_add(1, Ordering::AcqRel);
    Value::NONE
}

pub fn builtins() -> Vec<Entry> {
    vec![
        (
            "random",
            "fn random(low, high)",
            "A random number. `random()` is a float from 0 up to 1, never 1; `random(1, 6)`, of two ints, a whole number from 1 to 6, both included; `random(0.0, 2.5)` a float between the two.",
            VARIADIC,
            builtin_random,
        ),
        (
            "seed",
            "fn seed(n)",
            "Start the random numbers from n, so that a program on one thread gives the same ones on every run.",
            1,
            builtin_seed,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_in_range_and_spread_out() {
        let mut counts = [0u32; 6];
        for _ in 0..60_000 {
            let n = between(1, 6);
            assert!((1..=6).contains(&n));
            counts[n as usize - 1] += 1;
        }
        assert!(counts.iter().all(|c| (9_000..11_000).contains(c)), "{counts:?}");
        for _ in 0..10_000 {
            let x = unit();
            assert!((0.0..1.0).contains(&x));
        }
        assert_eq!(between(i64::MIN, i64::MIN), i64::MIN);
        let _ = between(i64::MIN, i64::MAX);
    }
}
