# Appendix B. Coming from another language

You already know how to program. This appendix puts what you would write in
Python, C or C++, JavaScript or Rust beside what you write in Rhom, and then
lists the habits that bite. The Rhom lines are in
`examples/book/b-coming-from/habits.rhom`, which runs.

Rhom knows many of these habits. When you type one, the error's hint gives
the Rhom form; the hints shown below are pasted from real runs.

## The same thing, five ways

### Names and values

| | Python | C / C++ | JavaScript | Rust | Rhom |
| --- | --- | --- | --- | --- | --- |
| A fixed name | `limit = 10` | `const int limit = 10;` | `const limit = 10;` | `let limit = 10;` | `let limit = 10` |
| A variable | `total = 0` | `int total = 0;` | `let total = 0;` | `let mut total = 0;` | `var total = 0` |
| With a type | `ratio: float = 2` | `double ratio = 2;` | | `let ratio: f64 = 2.0;` | `let ratio: float = 2` |
| No value | `None` | `NULL`, `nullptr` | `null`, `undefined` | `None` | `none` |
| True, false | `True`, `False` | `true`, `false` | `true`, `false` | `true`, `false` | `true`, `false` |
| And, or, not | `and or not` | `&& \|\| !` | `&& \|\| !` | `&& \|\| !` | `&& \|\| !` |
| Equal | `==` | `==` | `===` | `==` | `==` |
| End of a statement | the line | `;` | `;` | `;` | the line |
| A comment | `# ...` | `// ...` | `// ...` | `// ...` | `// ...` |

### Text

| | Python | C / C++ | JavaScript | Rust | Rhom |
| --- | --- | --- | --- | --- | --- |
| Join | `a + b` | `strcat`, `a + b` | `a + b` | `format!("{a}{b}")` | `a ++ b` |
| Put a value in | `f"n = {n}"` | `printf("n = %d", n)` | `` `n = ${n}` `` | `format!("n = {n}")` | `"n = {n}"` |
| Two decimals | `f"{x:.2f}"` | `"%.2f"` | `x.toFixed(2)` | `{x:.2}` | `"{x:.2}"` |
| To text | `str(n)` | `sprintf` | `String(n)` | `n.to_string()` | `str(n)` |
| To a number | `int(s)` | `atoi(s)` | `parseInt(s)` | `s.parse()` | `parse_int(s)`, `none` if it is not one |
| Length | `len(s)` | `strlen(s)` | `s.length` | `s.len()` | `s.len` (bytes), `s.chars` |
| Quotes | `'a'` or `"a"` | `"a"`, `'a'` a char | `'a'`, `"a"` | `"a"`, `'a'` a char | `"a"`, `'a'` a char |

### Control flow

| | Python | C / C++ | JavaScript | Rust | Rhom |
| --- | --- | --- | --- | --- | --- |
| If | `if x > 0:` | `if (x > 0) {` | `if (x > 0) {` | `if x > 0 {` | `if x > 0 {` |
| Else if | `elif` | `else if` | `else if` | `else if` | `else if` |
| One or the other | `a if c else b` | `c ? a : b` | `c ? a : b` | `if c { a } else { b }` | `if c { a } else { b }` |
| Count | `for i in range(3):` | `for (int i = 0; i < 3; i++)` | `for (let i = 0; i < 3; i++)` | `for i in 0..3` | `for i in 0..3` |
| Each element | `for x in xs:` | `for (auto x : xs)` | `for (const x of xs)` | `for x in &xs` | `for x in xs` |
| Each entry of a map | `for k, v in m.items():` | `for (auto& [k, v] : m)` | `for (const [k, v] of m)` | `for (k, v) in &m` | `for (k, v) in m` |
| For ever | `while True:` | `for (;;)` | `while (true)` | `loop` | `loop` |
| Choose by value | `match` | `switch` | `switch` | `match` | `match` |

### Functions and data

| | Python | C / C++ | JavaScript | Rust | Rhom |
| --- | --- | --- | --- | --- | --- |
| A function | `def area(w, h):` | `double area(double w, double h)` | `function area(w, h)` | `fn area(w: f64, h: f64) -> f64` | `fn area(w, h)`, or with types `fn area(w: float, h: float) -> float` |
| Its result | `return w * h` | `return w * h;` | `return w * h;` | `w * h` | `w * h` (the last line) |
| A lambda | `lambda x: x * 2` | `[](int x) { return x * 2; }` | `x => x * 2` | `\|x\| x * 2` | `fn(x) { x * 2 }` |
| A list | `[1, 2]` | `std::vector<int>{1, 2}` | `[1, 2]` | `vec![1, 2]` | `[1, 2]` |
| Add to it | `xs.append(3)` | `xs.push_back(3)` | `xs.push(3)` | `xs.push(3)` | `xs.push(3)` |
| Its length | `len(xs)` | `xs.size()` | `xs.length` | `xs.len()` | `xs.len` |
| A map | `{"ada": 36}` | `std::map` | `{ada: 36}`, `new Map()` | `HashMap` | `["ada": 36]` |
| A missing key | `KeyError` | a new entry | `undefined` | `None` | `none` |
| A record | `@dataclass class Point` | `struct Point { double x, y; };` | `{x: 1, y: 2}` | `struct Point { x: f64, y: f64 }` | `struct Point { x: float, y: float }` |
| Make one | `Point(1, 2)` | `Point{1, 2}` | `{x: 1, y: 2}` | `Point { x: 1.0, y: 2.0 }` | `Point(1, 2)` |
| A method | `def length(self):` | a member function | a method | `impl Point { fn length(&self) }` | `fn length(p: Point)`, called `p.length()` |
| One of several kinds | a class for each | `union`, `std::variant` | an object with a `kind` | `enum` | `enum` |
| Catch an error | `try: ... except E as e:` | `try { } catch (E& e) { }` | `try { } catch (e) { }` | `match result { Err(e) => ... }` | `try work() catch e { ... }` |
| Another file | `import geometry` | `#include "geometry.h"` | `import * as geometry from` | `mod geometry; use geometry::area;` | `import geometry` |

## Habits that bite

### Semicolons

A statement ends at the end of its line.

```
error: the character `;` has no meaning here
  at h.rhom:1:10
  1 | let x = 1;
    |          ^
  hint: Rhom has no semicolons: a statement ends at the end of its line
```

So a C-style `for (i = 0; i < 3; i++)` is `for i in 0..3`. There is no `++`
to add one either: write `i += 1`.

### `def`, `function`, `elif`, `null`

```
error: expected end of line, found `f`
  at h.rhom:1:5
  1 | def f(x) { x }
    |     ^
  hint: a function is defined with `fn`: `fn name(a, b) { ... }`
```

```
error: expected end of line or `}`, found `elif`
  at h.rhom:1:26
  1 | fn f(x) { if x > 1 { 1 } elif x > 0 { 2 } else { 3 } }
    |                          ^
  hint: write `else if`
```

```
error: `null` is not defined
  at h.rhom:1:9
  1 | let x = null
    |         ^
  hint: the empty value is written `none`
```

`nil` and `None` get the same hint, `True` gets "write `true`, in lower
case", and `const` and `function` are answered too.

### `and`, `or`, `not`, and `if x:`

```
error: expected end of line, found `and`
  at h.rhom:1:14
  1 | let x = true and false
    |              ^
  hint: write `&&` for "and"
```

```
error: expected `{`, found `:`
  at h.rhom:1:15
  1 | fn f(x) { if x:
    |               ^
  hint: the body of a block goes between braces: `if x > 0 { ... }`
```

Indentation means nothing to Rhom; the braces do the work. The brackets
around a condition, `if (x > 0) {`, are allowed and not needed.

### `+` does not join text

```
error: `+` is not defined for a str and an int
  at h.rhom:1:16
  1 | let s = "n = " + 1
    |                ^
  hint: to join text use `++`, and turn the other value into text with `str(...)`
```

`++` joins strs and arrays. Most of the time `"n = {n}"` is shorter. Text is
in double quotes only. Single quotes hold one char, as in C and Rust, so
`'hello'` is an error whose hint says so, and `'a' == "a"` is an error too.

### `let` does not change

```
error: `x` was declared with `let`, so its value cannot be changed
  at h.rhom:2:1
  2 | x = 2 }
    | ^
  hint: declare it with `var x = ...` if it needs to change
```

> **Coming from JavaScript:** Rhom's `let` is your `const`, and Rhom's `var`
> is your `let`.

> **Coming from Rust:** `var` is `let mut`. There is no borrowing and there
> are no lifetimes: memory is garbage collected.

`let` fixes what the name stands for. If that is an array, the array can
still be given new elements through it, as with `const` in JavaScript.

### A struct is a value, an array is a reference

```
    var a = Point(1, 2)
    var b = a
    b.x = 99
    print(a, b, move_right(a), a)
```

```
Point(1.0, 2.0) Point(99.0, 2.0) Point(2.0, 2.0) Point(1.0, 2.0)
```

Assigning a struct, or passing it to a function, copies it: `a` never
changed. A vector (`vec3`), a tuple and a str behave the same way.

```
    var xs = [1, 2]
    var ys = xs
    ys.push(3)
    add_one(xs)
    print(xs, ys, xs.copy() == xs)
```

```
[1, 2, 3, 1] [1, 2, 3, 1] true
```

An array, a map or an image is shared: `xs` and `ys` are one array, and a
function that changes its parameter changes the caller's. `xs.copy()` gives
an array of its own.

> **Coming from Python:** a list behaves as you expect, but a struct does
> not behave like an object: `b = a` then `b.x = 99` leaves `a` alone.

> **Coming from C:** a struct is copied as in C. There is no `&p` and no
> `p->x`; to change a caller's struct, return the new one.

### Two ints divide to an int

```
    print(7 / 2, 7.0 / 2, float(7) / 2, 7 % 2)
```

```
3 3.5 3.5 1
```

As in C and Rust, and unlike Python 3 and JavaScript. It matters most in
pictures: `x / img.width` with two ints is 0 for every pixel, and
`float(x) / img.width` is what you meant. An int given where a `float` is
declared is converted, so `fn area(r: float)` takes `area(2)`.

### An int that overflows is an error

```
error: 9223372036854775807 + 1 does not fit in an int
  at h.rhom:2:11
  2 | print(big + 1) }
    |           ^
  hint: an int holds whole numbers from -9223372036854775808 to 9223372036854775807; for bigger numbers use floats, as in `float(a) * b`
```

It does not wrap around as in C, and it does not grow as in Python. Dividing
an int by zero is an error too, and so is an index out of range:

```
error: index 2 is out of range for an array of length 2
  at h.rhom:2:7
  2 | print(a[2]) }
    |       ^
  hint: the indices of this array go from 0 to 1
```

### A line that starts with `-`

A long expression may be broken after an operator, or before one that can
only stand between two values. `-` can start a value, so a line that starts
with it is a new statement, and Rhom refuses it rather than guess:

```
error: this line starts with `-`, so it is a value of its own, and nothing uses it
  at h.rhom:3:3
  3 |   - 1
    |   ^
  hint: to subtract from the line above, end that line with `-` instead, or put both on one line
```

```
    let diff = 10 -
        4
```

### No classes

There is no `class`, no `self` or `this`, and no inheritance. Data goes in a
`struct` or an `enum`; behaviour goes in functions; and a function may have
several definitions, one for each type it takes (chapter 7). The dot is only
a way to write a call:

```
struct Counter { count: int }

// No classes: a "method" is a function whose first parameter is the struct.
fn bumped(c: Counter) -> Counter { Counter(c.count + 1) }
```

```
    let c = Counter(0)
    print(c.bumped().bumped().count)
```

```
2
```

### `if` gives a value

There is no `? :`, because `if` is an expression, and so are `match`, `loop`
and a block:

```
error: expected `,` or `)`, found `?`
  at h.rhom:3:17
  3 | print(i, i == 2 ? 1 : 0) }
    |                 ^
  hint: Rhom has no `? :`, because `if` gives a value: `if x { 1 } else { 2 }`
```

For the same reason a function needs no `return` on its last line.

### `none` where you expect an error, and an error where you expect `none`

- A map lookup of a missing key gives `none`: check with `if found == none`,
  or use `m.get(key, default)`.
- A key of the wrong type is an error, since it could never be found: a
  char looked up in a map whose keys are strs, for one.
- `parse_int("x")` gives `none`.
- An array index out of range, or reading a field of `none`, is an error.

### `==` compares contents

```
    print([1, 2] == [1, 2], "ab" == "a" ++ "b", Point(1, 2) == Point(1, 2), 1 == 1.0)
```

```
true true true true
```

There is no `===` and no `is`: `==` never converts one type to another, apart
from an int and a float.

A `==` on a line of its own, where `=` was meant, is an error and not a
comparison quietly thrown away:

```
error: the result of this `==` is not used
  at h.rhom:3:7
  3 |     x == 2
    |       ^
  hint: `==` compares; to give `x` a new value write `x = ...`
```

The same goes for a sum such as `x + 1` alone on a line. As the last line
of a block it is the block's value, and no error.

### Sized numbers are for C

```
error: `i32` is a type for an `extern fn` or a field of a struct only
  at h.rhom:1:6
  1 | fn f(x: i32) -> i32 { x }
    |      ^
  hint: here write `int`: Rhom has one kind of int, and `i32` says how C stores it
```

In your own code there is `int` and `float`, both 64 bits. `i32`, `u8`,
`f32` and the rest say how a value is laid out for a C library (chapter 13).

### Types are optional, and checked

> **Coming from Python:** leave the types out and Rhom is as loose as
> Python. Add them where speed matters (chapter 8); unlike Python's hints,
> they are checked.

> **Coming from C, C++ or Rust:** a wrong type is found when the code is
> compiled if both sides are known, and otherwise when it runs, as an error
> with a position, never as a crash. There is no undefined behaviour to
> fall into, and nothing to free.

> **Coming from JavaScript:** nothing is converted behind your back.
> `"5" * 2` is an error, `0`, `""` and `none` are not `false`, and an `if`
> wants a bool.
