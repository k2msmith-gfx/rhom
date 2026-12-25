# Appendix A. Rhom at a glance

The language on a few pages, a line for each thing. Every line here is in a
file under `examples/book/a-glance` and has been run; what a line gives is
after the `//`.

| File | Sections |
| --- | --- |
| `basics.rhom` | bindings, numbers, strs, control flow |
| `data.rhom` | functions, arrays, maps, tuples, structs, enums, patterns |
| `world.rhom` | vectors, images, random numbers, files, time, errors, threads |
| `modules.rhom`, `geometry.rhom` | modules and macros |
| `precedence.rhom` | which operator binds first |

## The shape of a program

```
// a comment to the end of the line
/// a doc line, kept with the definition that follows

import geometry                 // other files first

struct Point { x: float, y: float }

fn main() {                     // `rhom file.rhom` calls main()
    print("hello")
}
```

- A statement ends at the end of its line. There are no semicolons.
- A line carries on inside `( )` and `[ ]`, after an operator, and before a
  line that starts with `|>`, `.`, `+`, `*`, `&&`, `==` and the like, but not
  `-`.
- Everything is an expression. The value of a block is its last line.

## Bindings

| Write | Meaning |
| --- | --- |
| `let width = 640` | a name for a value; it cannot be assigned again |
| `var count = 0` | a variable; `count = 1`, `count += 1` |
| `let ratio: float = 2` | with a type; the int becomes `2.0` |
| `var anything: any = 0` | may later hold a value of another type |
| `let (q, r) = (7 / 2, 7 % 2)` | take a tuple apart |
| `+=  -=  *=  /=  %=  ++=` | `x += y` is `x = x + y` |

A local `var` with no type keeps the type of its first value. At the top
level of a file, a `var` keeps its value when the file is reloaded and a
`let` is worked out again.

## Numbers

| Write | Gives |
| --- | --- |
| `7 / 2`, `7.0 / 2`, `7 % 3`, `-7 / 2` | `3`, `3.5`, `1`, `-3`: two ints divide to an int |
| `float(7) / 2`, `int(3.9)` | `3.5`, `3` |
| `round(3.5)`, `floor(-3.5)`, `ceil(3.2)` | `4.0`, `-4.0`, `4.0`: floats |
| `abs(-4)`, `min(3, 9)`, `max(3, 9)` | `4`, `3`, `9` |
| `sign(-4)`, `sign(2.5)`, `fract(2.75)`, `fract(-0.25)` | `-1`, `1.0`, `0.75`, `0.75` |
| `clamp(12, 0, 10)`, `pow(2, 10)`, `sqrt(16)` | `10.0`, `1024.0`, `4.0` |
| `sin(PI / 2)`, `cos(0)`, `atan2(1, 1)` | `1.0`, `1.0`, `0.785...`; also `tan`, `asin`, `acos`, `atan` |
| `radians(180)`, `degrees(PI)`, `TAU` | `3.14159...`, `180.0`, `6.28318...` |
| `exp(1)`, `log(100)` | `2.71828...`, `4.60517...` |
| `mix(0.0, 10.0, 0.25)`, `smoothstep(0.0, 1.0, 0.5)` | `2.5`, `0.5` |
| `1e3` | `1000.0` |
| `6 & 3`, `6 \| 3`, `6 ^ 3` | `2`, `7`, `5` |
| `1 << 4`, `-16 >> 2`, `-16 >>> 60` | `16`, `-4`, `15` |
| `1 == 1.0`, `3 != 4`, `2 < 3 && 3 < 4`, `!true \|\| false` | `true`, `true`, `true`, `false` |

- `int` is 64 bits, and `float` is 64 bits. Arithmetic on ints that does not
  fit is an error, not a wrapped number.
- `0xff8800` and `0b1010` are ints written in sixteens and in twos.
- There is no `**` and no `_` inside a number.

![Operators from the one that binds first to the last](figures/a-precedence.svg)

## Strs

With `let name = "Rhom"`, `let n = 3` and `let ms = 4.25678`:

| Write | Gives |
| --- | --- |
| `"{name} has {name.len} bytes"` | `Rhom has 4 bytes` |
| `"frame {n}: {ms:.2} ms"` | `frame 3: 4.26 ms` |
| `"a brace: \{"` | `a brace: {` |
| `name ++ "!"` | `Rhom!` (`+` does not join text) |
| `name.len`, `name.chars` | `4`, `4`: bytes, characters (`"é".len` is 2, `"é".chars` is 1) |
| `name[0]`, `name[1..3]` | `R`, `ho`: a char and a str; places count bytes |
| `upper(name)`, `lower(name)` | `RHOM`, `rhom` |
| `name.contains("ho")`, `name.find("o")` | `true`, `2` (`-1` if not found) |
| `starts_with(name, "Rh")`, `ends_with(name, "m")` | `true`, `true` |
| `"a, b, c".split(", ")` | `["a", "b", "c"]` |
| `["x", "y"].join("-")`, `trim("  hi  ")` | `x-y`, `hi` |
| `replace("a-b-c", "-", "+")` | `a+b+c` |
| `str(42)`, `str(3.14159, ".2")` | `42`, `3.14` |
| `parse_int("12")`, `parse_float("1.5")`, `parse_int("x")` | `12`, `1.5`, `none` |
| `ord('a')`, `chr(97)`, `"abc" < "abd"` | `97`, `a`, `true` |
| `'a' + 1`, `'7' - '0'`, `'a' < 'b'`, `'a' ++ "b"` | `b`, `7`, `true`, `ab` |
| `for c in "hi" { print(c) }` | `h`, then `i` |
| `printf("%-6s\|%5.1f\|%03d\n", name, ms, n)` | `Rhom  \|  4.3\|003` |
| `format("%x", 255)` | `ff` |

Between `"""` and `"""` text may run over several lines, and nothing in it has
a special meaning, neither `{` nor `\`. Any function can be called with a
dot: `name.upper()` is `upper(name)`.

## Control flow

```
let size = if width > 500 { "wide" } else if width > 100 { "middling" } else { "narrow" }

for i in 0..3 { print(i) }             // 0 1 2
for i in 0..=6 step 3 { print(i) }     // 0 3 6
for x in xs { ... }                    // each element of an array
for c in "hi" { ... }                  // each char of a str
for (key, value) in ages { ... }       // each entry of a map

while k > 7 { k -= 1 }

let found = loop {                     // loop gives the value of its break
    k += 1
    if k % 5 == 0 { break k }
}

let word = match n {
    1 => "one"
    2 => "two"
    _ => "many"
}
```

`break` and `continue` work in all three loops, and `return value` leaves a
function early. A range is only what a `for` goes through or a slice takes:
it cannot be stored in a variable.

## Functions

| Write | Meaning |
| --- | --- |
| `fn area(w: float, h: float) -> float { w * h }` | types are optional; the last line is the result |
| `fn greet(name, greeting = "hello") { ... }` | a default |
| `greet("Ada", greeting: "good day")` | a named argument |
| `let double = fn(x) { x * 2 }` | a function without a name, a value |
| `let add = fn(k) { fn(x) { x + k } }` | a closure: `add(10)(1)` is `11` |
| `fn apply(f: fn(int) -> int, x: int) -> int { f(f(x)) }` | the type of a function |
| `5 \|> double \|> max(3)` | a pipeline: `max(double(5), 3)`, which is `10` |
| `fn find(xs: [int], v: int) -> int? { ... }` | `int?` is an int or `none` |
| `fn describe(x: int) {...}` and `fn describe(x: str) {...}` | several definitions; a call takes the one that fits best |
| `fn +(a: Point, b: Point) -> Point { ... }` | an operator is a function |
| `Point(3, 4).length()` | `x.f(y)` is `f(x, y)` |
| `doc(area)`, `signature(area)` | its `///` text, and `fn area(w: float, h: float) -> float` |

## Arrays

With `var xs = [3, 1, 2]`:

| Write | Gives |
| --- | --- |
| `xs.push(9)`, `xs.pop()` | add at the end; take the last off, `9` |
| `xs.insert(0, 7)`, `xs.remove(1)` | now `[7, 1, 2]` |
| `xs.len`, `xs[0]` | `3`, `7`; an index out of range is an error |
| `xs[1..]`, `xs[..2]`, `xs[1..=2]` | `[1, 2]`, `[7, 1]`, `[1, 2]`: slices are new arrays |
| `xs ++ [0]` | `[7, 1, 2, 0]` |
| `map(xs, double)` | `[14, 2, 4]` |
| `filter(xs, fn(x) { x > 1 })` | `[7, 2]` |
| `fold(xs, 0, fn(a, b) { a + b })` | `10` |
| `sort(xs)`, `sort(xs, fn(a, b) { a > b })` | `[1, 2, 7]`, `[7, 2, 1]` |
| `reverse(xs)`, `xs.copy()` | `[2, 1, 7]`, an array of its own |
| `sum(xs)` | `10` |
| `enumerate(xs)` | `[(0, 7), (1, 1), (2, 2)]`: use as `for (i, x) in enumerate(xs)` |
| `zip(xs, ["a", "b"])` | `[(7, "a"), (1, "b")]`: as long as the shorter |
| `[float](4, 0.0)` | four floats, packed: `[0.0, 0.0, 0.0, 0.0]` |
| `var empty: [str] = []` | an empty array of strs |

An array is a reference: `let ys = xs` is the same array under a second name.

## Maps and tuples

With `var ages = ["ada": 36, "alan": 41]`:

| Write | Gives |
| --- | --- |
| `ages["grace"] = 85` | add or replace |
| `ages["ada"]`, `ages["nobody"]` | `36`, `none`: a missing key is not an error |
| `ages.get("nobody", 0)`, `ages.has("alan")`, `ages.len` | `0`, `true`, `3` |
| `remove(ages, "alan")` | take a key out |
| `ages.keys`, `ages.values` | `["ada", "grace"]`, `[36, 85]`, in the order they went in |
| `var counts: [str: int] = [:]` | an empty map with types |
| `let pair = (1, "one")` | a tuple; `pair.0` is `1`, `pair.1` is `one` |

## Structs

```
struct Point { x: float, y: float }
struct Rect { x: int = 0, y: int = 0, w: int, h: int }
struct Node { value: int, left: Node?, right: Node? }
```

| Write | Gives |
| --- | --- |
| `var p = Point(1, 2)` | `Point(1.0, 2.0)` |
| `let q = p` then `p.x = 10` | `p` is `Point(10.0, 2.0)`, `q` still `Point(1.0, 2.0)`: a struct is a value |
| `Rect(w: 3, h: 4)`, `Rect(1, 2, w: 3, h: 4)` | `Rect(0, 0, 3, 4)`, `Rect(1, 2, 3, 4)` |
| `Node(1, Node(2), Node(3, Node(4)))` | a field of type `Node?` is `none` unless given |
| `tree.left.left == none` | `true` |
| `let Point(px, py) = p` | take a struct apart |

## Enums and patterns

```
enum Shape {
    Circle(radius: float)
    Box(w: float, h: float)
    Empty
}

fn size(s: Shape) -> float {
    match s {
        Circle(r) => PI * r * r
        Box(w, h) => w * h
        Empty => 0.0
    }
}
```

| Pattern | Fits |
| --- | --- |
| `1`, `"red"`, `true`, `none` | that value |
| `Circle(r)`, `Box(w, h)`, `Empty` | a value of that kind, and names its fields |
| `Point(px, py)` | a struct |
| `(true, _)` | a tuple; `_` fits anything |
| `age`, `_` | anything, with or without a name |

A `match` on an enum must handle every kind or end with `_`.

## Vectors and matrices

With `var v = vec3(1, 2, 3)` and `let c = vec4(0.2, 0.4, 0.6, 1.0)`:

| Write | Gives |
| --- | --- |
| `v.x`, `v.xy`, `v.zyx`, `c.rgb`, `v[2]` | `1.0`, `vec2(1.0, 2.0)`, `vec3(3.0, 2.0, 1.0)`, `vec3(0.2, 0.4, 0.6)`, `3.0` |
| `vec3(0.5)` | `vec3(0.5, 0.5, 0.5)` |
| `v.x = 9` | `v` is `vec3(9.0, 2.0, 3.0)` |
| `v + vec3(1, 1, 1)`, `v * 2`, `-v` | part by part |
| `dot(v, v)`, `length(vec2(3, 4))` | `94.0`, `5.0` |
| `cross(vec3(1, 0, 0), vec3(0, 1, 0))` | `vec3(0.0, 0.0, 1.0)` |
| `normalize(vec3(0, 3, 4))` | `vec3(0.0, 0.6, 0.8)` |
| `mix(vec3(0, 0, 0), vec3(2, 4, 8), 0.5)` | `vec3(1.0, 2.0, 4.0)` |
| `clamp(vec3(-1, 0.5, 2), 0.0, 1.0)` | `vec3(0.0, 0.5, 1.0)` |
| `reflect(vec3(1, -1, 0), vec3(0, 1, 0))` | `vec3(1.0, 1.0, 0.0)` |
| `let m = translate(vec3(1, 0, 0)) * scale(vec3(2, 2, 2))` | a `mat4`; the scale reaches a point first |
| `m * vec4(1, 1, 1, 1)` | `vec4(3.0, 2.0, 2.0, 1.0)` |
| `m[3, 0]` | `1.0`: column 3, row 0 |
| `inverse(m)`, `transpose(m)`, `rotate(angle, axis)` | also `look_at`, `perspective`, `ortho` |

The types are `vec2`, `vec3`, `vec4`, `mat2`, `mat3`, `mat4` and `quat`, of
32-bit floats. The package `math` has the rest of the 3D vocabulary (chapter
14).

## Images, random numbers, files, time

| Write | Gives |
| --- | --- |
| `let img = image(64, 32)` | a picture, all black |
| `img[x, y] = vec3(r, g, b)` | set a pixel; colours go from 0 to 1 |
| `img[32, 16]`, `img.width`, `img.height` | a `vec4`, `64`, `32` |
| `img.save("glance.png")` | write a PNG |
| `seed(42)` | the same numbers on every run |
| `random()`, `random(1, 6)`, `random(0.0, 10.0)` | a float from 0 up to 1; a whole number from 1 to 6; a float |
| `write_file(path, text)`, `append_file(path, text)` | write or add to a file |
| `read_file(path)`, `lines(text)` | a file's text; its lines as an array |
| `input("name? ")` | a line typed at the keyboard, `none` at the end |
| `args()`, `env("HOME")` | what follows the file on the command line; a variable or `none` |
| `clock()`, `ticks()`, `time()`, `date()` | seconds since the start; nanoseconds; seconds since 1970; the date as text |

`float(x) / img.width`, not `x / img.width`: two ints divide to an int, and
the picture comes out black.

## Errors

```
fn ratio(a: float, b: float) -> float {
    if b == 0 { error("the second number is 0", "give a number that is not 0") }
    a / b
}

let n = try parse_int("12") + 1 catch { -1 }       // 13
let r = try ratio(1, 0) catch e {                  // e.message, e.hint, e.line
    print(e.message)
    0.0
}
match try ratio(1, 0) {
    Error(message) => print("failed: {message}")
    value => print(value)
}
assert(n > 0, "n must be more than 0")
```

## Threads

| Write | Gives |
| --- | --- |
| `let worker = spawn(fn() { 6 * 7 })` | a thread |
| `join(worker)` | wait for it: `42` |
| `let ch = channel()`, `send(ch, v)`, `recv(ch)` | pass values between threads |
| `parallel_for(0, 8, fn(i) { squares[i] = i * i })` | run the turns on every core |
| `pmap([1, 2, 3], fn(x) { x * 10 })` | `map` on every core: `[10, 20, 30]` |
| `let guard = mutex()`, `lock(guard, fn() { total += i })` | one thread at a time |

## Modules

```
// geometry.rhom
pub struct Size { w: float, h: float }
pub fn area(s: Size) -> float { s.w * s.h }
pub let unit = 1.0
pub macro twice(e) { quote { $e + $e } }
fn helper() { "private to this file" }
```

| Write | Then |
| --- | --- |
| `import geometry` | `geometry.area(s)`, `geometry.unit`, `geometry.twice!(4)` |
| `import geometry as geo` | `geo.area(s)` |
| `import geometry { Size, area, twice! }` | `Size(2, 3)`, `area(s)`, `twice!(4)` |

A package is a directory with a `package.rhom`; `rhom new NAME` makes one,
and `rhom packages` lists those that come with Rhom: `gpu`, `math`, `gltf`,
`sdl` and `wgpu`.

## Macros

| Write | Meaning |
| --- | --- |
| `macro unless(condition, body) { quote { if !$condition $body } }` | a macro is given code and gives back code |
| `unless!(s.w > 5) { print("narrow") }` | a call; the block is the last argument |
| `$x`, `$(expr)`, `$...xs` | holes in a quote: a tree, a computed tree, each tree of an array |
| `kind(t)`, `name(t)`, `parts(t)`, `source(t)` | look inside a tree |
| `fail(tree, "message")` | an error at that tree's place in the caller's file |
| `ident("it")` | a name the caller's code can see |
| `expand(quote { twice!(a) })` | `quote { a + a }` |
| `logged!` alone on the line before a `fn`, `struct` or `enum` | the macro is given the declaration, and what it gives back is compiled instead |
| `f.params`, `f.types`, `f.result`, `f.body`, `s.fields`, `t.doc` | parts of a declaration's tree |
| `with_body(f, quote { ... })`, `renamed(f, "other")` | the same function with another body, or another name |
| `fn $name(...)`, `v.$field`, `x: $T` | holes for a function's name, a field and a type |

## At the prompt

`rhom` alone opens a prompt on an empty image. Anything typed is evaluated;
these are the commands.

| Type | For |
| --- | --- |
| `,load FILE` | evaluate a file |
| `,time EXPR` | evaluate, and print how long it ran |
| `,doc NAME`, `,sig NAME` | how a function or struct is defined, and its `///` lines |
| `,apropos TEXT` | the names that contain TEXT |
| `,help`, `,quit` | the list; leave (so does Ctrl-D) |
| `in a.b` | work in the module `a.b` |
| `reload a.b` | evaluate the module's file again; its `var`s keep their values |
| `reset a.b` | give the module's `var`s their starting values again |
| `seal a.b` | let the module's functions call each other directly |

An error stops at the break prompt, inside the function that failed:

| Type | For |
| --- | --- |
| `,frames` (or `,bt`) | the functions that are running, innermost first |
| `,frame N` | select a frame; what you type is evaluated there |
| `,locals` | the variables of the selected frame |
| `,return EXPR` | go on, with the value of EXPR in place of what failed |
| `,restart N` | call the function of frame N again, as it is defined now |
| `,abort` | give up and go back to the prompt |
| `,continue`, `,step`, `,next`, `,out` | after Ctrl-C: go on, or go on a step |

## The `rhom` command

| Command | Does |
| --- | --- |
| `rhom` | a prompt on an empty image |
| `rhom FILE [ARGS...]` | load a file and call `main()`; `args()` gives ARGS |
| `rhom run [DIR] [-- ARGS...]` | run the package in a directory |
| `rhom new NAME` | make a directory NAME with a package in it |
| `rhom build [FILE] [-o OUT]` | compile a file, or the package here, to a WebAssembly program; run it with `wasmtime --dir=. OUT` |
| `rhom build --native [FILE] [-o OUT]` | compile it to a program for this machine, with threads and C; run it as `./OUT` |
| `rhom packages` | list the packages that come with Rhom |
| `rhom -e CODE` | evaluate and print |
| `rhom [run FILE] --serve ADDR` | also serve the REPL protocol, e.g. on `127.0.0.1:4005` |
| `rhom [run FILE] --swank ADDR` | also serve Swank, for an editor such as rayed |
| `--break` | stop at the break prompt on an error, also when input is not a terminal |
| `-O` | faster code, whose locals the break prompt cannot show |
