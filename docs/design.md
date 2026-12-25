# Rhom language design

Dec 20, 2026 · @Kevin

Rhom is a brace-syntax, expression-oriented functional language for graphics work. It is compiled to native code with LLVM, yet runs as a live image in which code can be redefined while the program runs. Source files end in .rhom. A first web search found no language or graphics tool named Rhom; the nearest name is Rhombus, a macro-extensible language built on Racket.

## Goals

| Requirement | Design answer |
| --- | --- |
| Graphics out of the box | `vec2/3/4`, `mat2/3/4` and `quat` are built-in unboxed value types with GLSL-style maths and swizzles |
| Compiled, but live like Lisp | Each top-level form is JIT-compiled; every global function is called through a replaceable cell |
| A REPL like `scm` | `rhom` alone opens a prompt on the image: forms are compiled, run and printed, and an uncaught error opens a break REPL on the live frames |
| No Lisp paren syntax | Braces, infix operators, newline-terminated statements |
| Structures and methods, no classes | `struct` plus functions that dispatch on argument types; `x.f(y)` is sugar for `f(x, y)` |
| Dynamic typing, optional types for speed | Unannotated values are `any`; annotations are checked at the boundary and unboxed inside |
| C-like, not a Python copy | No significant whitespace; everything is an expression |
| Operator overloading | An operator is a function with typed parameters |
| Functional, first-class functions | Closures, immutable `let`, pipelines, `match` |
| C FFI | `extern fn` declarations compile to direct C calls; structs and vectors have C layout |

## Syntax

Blocks use braces and statements end at the newline, with no semicolons and no significant whitespace. Everything is an expression, and a block’s value is its last expression.

```
struct Ray    { origin: vec3, dir: vec3 }
struct Sphere { center: vec3, radius: float, albedo: vec3 }

// Methods are plain functions; r.at(t) is sugar for at(r, t)
fn at(r: Ray, t: float) -> vec3 { r.origin + r.dir * t }

fn hit(s: Sphere, r: Ray) -> float? {
    let oc   = r.origin - s.center
    let b    = dot(oc, r.dir)
    let disc = b*b - dot(oc, oc) + s.radius * s.radius
    if disc < 0 { none } else { -b - sqrt(disc) }
}

// No types: fully dynamic, still compiled
fn shade(scene, r) {
    match nearest(scene, r) {
        none   => sky(r.dir)
        (s, t) => {
            let n = normalize(r.at(t) - s.center)
            s.albedo * max(dot(n, sun), 0.0)
        }
    }
}

// First-class functions, closures, pipelines
let brighten = fn(k) { fn(c) { c * k } }
let out = pixels |> map(brighten(1.2)) |> filter(visible)
```

- **Line ends:** a statement ends at the end of its line, except inside `( )` and `[ ]`, after an operator, and before a line that starts with an operator that only goes between two values (`|>`, `.`, `+`, `*`, `&&`, `==` and the like), so a pipeline can have one step to a line. `-` is not one of these, since it can start a value; a line that starts with `-` and whose value nothing uses is an error, because it is nearly always a subtraction meant for the line above. `else` may start the line after the `}` of its `if`, since no statement can start with it. At the prompt each line runs when it is whole, so there the operator goes at the end of the line before, and `} else {` stays on one line.
- **Bindings:** `let` is immutable; `var` is the opt-in for mutation. `x += y` is `x = x + y`, and so are `-=`, `*=`, `/=`, `%=` and `++=`; the left side may be a name, a field or an element, as in `a[i] += 1`, and it is read and then written, so what is inside its brackets runs twice.
- **Functions:** `fn` with a name defines a global function; `fn` without a name is a closure value. Functions are ordinary values that can be stored, passed and returned.
- **Pipelines:** `a |> f(b)` means `f(a, b)`. `|>` binds more loosely than arithmetic and `++` and more tightly than comparisons, `&&` and `||`, as in Elixir, so `xs |> sum > 3` compares the sum and `a + b |> f` passes the total.
- **Pattern matching:** `match` destructures tuples, structs, optionals and enums (tagged unions).
- **Data shapes:** tuples `(a, b)`, whose parts are `t.0` and `t.1` and which `t.1 = x` gives a variable a new one of, optionals `T?` with `none`, arrays `[T]`, maps, and tagged unions declared with `enum`.

### Loops

`for` walks a range or a collection; `while` and `loop` cover the rest.

```
for x in 0..width { row[x] = shade(x) }        // 0 up to width - 1
for i in 0..=10 step 2 { print(i) }            // inclusive end, stride
for p in pixels { total = total + p }          // each element
for (i, p) in pixels.enumerate() { ... }       // index and element

while t < t_max { t = t + dt }

let root = loop {                              // loop is an expression
    let next = refine(guess)
    if abs(next - guess) < 1e-6 { break next }
    guess = next
}
```

- **Ranges:** `a..b` excludes `b`, `a..=b` includes it, and `step n` sets the stride. A range is a value and can be stored or passed.
- **Iteration:** `for` works on ranges, arrays, maps and any struct that defines `iter`.
- **Control:** `break` and `continue` work in all three loops. `break value` gives a `loop` its result; `for` and `while` have no value.
- **Loop variable:** it is a fresh immutable binding on each pass, so a closure created in the body captures that pass’s value.

### Indexing

Square brackets index arrays, maps, vectors, matrices and images. Indices start at 0 and are bounds-checked.

```
let first = verts[0]
let mid   = verts[2..5]            // slice: a new array of 2, 3 and 4
let name  = table["albedo"]        // map lookup
img[x, y] = color                  // several indices
let z     = v[2]                   // same as v.z
let m12   = m[1, 2]                // column 1, row 2

fn [](g: Grid, x: int, y: int) -> float { g.cells[y * g.width + x] }
fn []=(g: Grid, x: int, y: int, v: float) { g.cells[y * g.width + x] = v }
```

- **Several indices:** `a[i, j]` passes all indices to one call, which suits images, grids and matrices.
- **Slices:** `a[i..j]` is a new array of the elements from i up to but not including j, and `a[i..=j]` includes j. Either end may be left out: `a[2..]`, `a[..2]`. It is the built-in `slice(a, i, j)`, where `none` stands for a missing end. An end outside 0 to the length, or a start after the end, is an error. A slice is a copy, not a view: changing it leaves the array alone, which is easier to reason about than shared storage. A slice cannot be assigned to.
- **Assignment:** `a[i] = v` needs a mutable array, one bound with `var`.
- **User types:** indexing is a function like the other operators. Defining `[]` makes a type readable by index and `[]=` makes it writable.
- **Bounds checks:** an out-of-range index is an error that stops in the debugger. In typed loops over a range of the array’s own length the compiler removes the check.

## Types

Typing is gradual: code with no annotations is fully dynamic, and annotations buy speed where it matters.

- **Dynamic by default:** an unannotated value has type `any`, a tagged value that carries its type at run time.
- **Annotations are checked, not trusted:** a typed parameter is verified when a dynamic caller enters the function. A wrong type is an error, never undefined behaviour.
- **Unboxed inside:** once checked, typed values live in registers and on the stack with no tags and no allocation.
- **Local inference:** `let n = normalize(v)` takes its type from the right-hand side, so annotations are mostly needed only on parameters and struct fields. A `var` with no annotation takes the type of its first value too, so `var i = 0` is an unboxed int; `var x: any = 0` may later hold a value of another type.
- **Mistakes that are errors, not quiet values:** a top-level `let` with a type is checked when its file loads, used or not; an item of a typed array literal is checked where it is written; a map looked up with a key of another type than its keys is an error (a char in a `[str: int]`, with the hint `str(c)`), since such a key can never be found; a comparison or a sum alone on a line with lines after it is an error ("the result of this `==` is not used"). A name inside the `{...}` of a string counts as a mention of it, as any other use does.
- **Int literals:** `0xff8800` and `0b1010` are ints written in sixteens and twos. `sign(x)` and `fract(x)` (`x - floor(x)`) work on ints, floats and vectors as `abs` and `floor` do.
- **Numbers at a boundary:** an `int` given where a `float` is declared is converted, so `area(2)` works for `fn area(r: float)`. No other conversion is implicit.
- **Errors before running:** where the types on both sides of an operator are known and no definition fits, as in `1 + "a"`, the form is rejected when it is compiled.
- **Scalar types:** `i8` to `i64`, `u8` to `u64`, `f32`, `f64`, `bool`, plus `int` (i64) and `float` (f64) as the everyday names.
- **Overflow:** `+`, `-`, `*` and negation on ints raise an error when the result does not fit in 64 bits, rather than wrapping around, in typed and untyped code alike. It costs about 10% in a loop that does nothing but int arithmetic, and nothing measurable in the BVH example.
- **Bits:** `&`, `|`, `^`, `<<`, `>>` and `>>>` work on ints. They bind tighter than comparisons and looser than `+`, with `|` loosest and the shifts tightest, as in Python and Rust. An int is signed, so `>>` keeps the sign and `>>>` shifts in zeros, as in Java. A shift is by 0 to 63 places; another amount is an error. `>>` is two `>` written together, so `ptr<ptr<u8>>` still closes two types.
- **Random numbers:** `random()` is a float from 0 up to 1; `random(a, b)` of two ints is a whole number from a to b, both included, and of floats a float between them. Each thread has its own generator (xoshiro256++), so threads never wait for each other. `seed(n)` starts every thread's generator again from n, so a program on one thread gives the same numbers on every run.

## Arrays, strings and maps

Growable arrays, strings and hash maps are built-in types with their own literals, known to the compiler and the collector.

### Arrays

`[T]` is a growable array. With no element type it holds `any` values; with one it is packed.

```
var pts   = [vec3(0, 0, 0), vec3(1, 0, 0)]   // [vec3], packed, 12 bytes each
let mixed = [1, "two", vec3(3, 3, 3)]        // [any]
var grid  = [float](width * height, 0.0)     // length and fill value
var empty: [Sphere] = []

pts.push(vec3(0, 1, 0))
let last = pts.pop()
pts.insert(1, p)
pts.remove(0)

let all   = pts ++ more                      // concatenation, a new array
let near  = pts |> filter(fn(p) { length(p) < 1.0 })
let total = grid |> fold(0.0, fn(a, b) { a + b })
```

- **Size:** `a.len` is the element count; `len(a)`, and so `a.len()`, is the same. `push`, `pop`, `insert`, `remove`, `clear` and `reserve` change it; growth doubles the capacity. A part that is read, such as `s.chars` or `img.width`, written with brackets gets a hint to drop them.
- **Element types:** `[vec3]`, `[float]` and `[Vertex]` store elements inline with no tags. `[any]` stores tagged values and can mix types.
- **Functional operations:** `map`, `filter`, `fold`, `zip`, `sort` and `reverse` return new arrays and leave the original alone. `sort(a)` orders numbers or strs; `sort(a, before)` takes a function that says whether its first value comes before its second, and keeps equal ones in their order.
- **Concatenation:** `++` joins two arrays. `+` is kept for arithmetic, so it can mean element-wise addition on numeric arrays.
- **Sharing:** an array is a reference, so passing one to a function does not copy it. `a.copy()` makes an independent array.
- **Mutation:** changing an array needs a `var` binding. A function that changes an array parameter marks it: `fn fill(var a: [float], v: float)`.
- **Slices:** a slice is a new array (see Indexing); a view onto the array's storage was planned and decided against, since a copy cannot be changed by surprise.
- **C FFI:** `a.ptr` and `a.bytes` describe the storage. The pointer is valid until the array next grows.

### Strings

`str` is an immutable UTF-8 string. `char` is one Unicode code point, written between single quotes: `'a'`, `'\n'`.

```
let name  = "rhom"
let label = "frame {n}: {ms:.2} ms"          // interpolation with format
let path  = dir ++ "/" ++ file               // concatenation
let text  = """
    several lines,
    indentation removed
    """

for c in name { print(c) }                   // by char
let parts = "1.0, 2.0, 3.0".split(", ")
let nums  = parts |> map(parse_float)
let line  = parts.join(" ")
```

- **Literals:** double quotes, `{expr}` interpolation with an optional format after a colon, and triple quotes for several lines. `"n = {n}"` is `"n = " ++ str(n)`, and `{ms:.2}` is `str(ms, ".2")`, two digits after the point; a brace itself is `\{`. The code between the braces may hold strings and brackets of its own. Between triple quotes nothing has a special meaning, neither `\` nor `{`, so a shader or a pattern goes in as written.
- **Immutability:** a string never changes; operations return new strings. Build long text by collecting pieces in an array and calling `join`.
- **Length and indexing:** `s.len` is the length in bytes and `s.chars` the count of code points. `for c in s` goes through the characters, each a char. `s[i]` is the char that starts at byte i, and `s[i..j]` slices by byte offset; either must fall on a character boundary, or it is an error that names the character. `ord(c)` is a char's number and `chr(n)` the char.
- **Chars:** a char is held as its number, with no allocation, and `[char]` is an array of them. Two chars are compared with `==`, `<` and the like. `c + n` and `c - n` move a char by an int, and `c - d` is the int between two chars, so `c - '0'` is a digit's value; other arithmetic is an error, and `int(c)` is refused with a hint, since it could mean either `ord(c)` or the digit. `++` joins chars and strs into a str, `str(c)` is the str of one char, and a char does wherever a function wants a str to look for or cut at: `contains(s, 'x')`, `split(s, ',')`. `upper` and `lower` of a char give a char. A char is never equal to a str: `'a' == "a"` is an error with a hint, not `false`. The escapes are `\n`, `\t`, `\r`, `\0`, `\'`, `\"` and `\\`.
- **Comparison:** `==` and `<` compare contents. Strings hash by content and are the usual map key.
- **Operations:** `split`, `join`, `trim`, `find`, `replace`, `starts_with`, `ends_with`, `contains`, `upper`, `lower`, as functions that `.` also calls: `line.split(",")`. `find` gives a byte offset, or -1. `join(parts, sep)` shares its name with the `join` that waits for a thread; the number of values tells them apart.
- **Conversion:** `str(x)` works on any value, and `str(x, ".2")` formats a number or vector; `parse_int` and `parse_float` give `none` for text that is not a number.
- **C FFI:** strings are stored with a trailing zero byte, so passing a `str` where C expects `cstr` needs no copy.

### Reading and writing

- **Keyboard:** `input()` reads a line from standard input without its line break, and gives `none` at the end of the input; `input(prompt)` writes the prompt first, with no line break.
- **Files:** `read_file(path)` gives a file's text as one str, `write_file(path, text)` replaces a file's contents and `append_file(path, text)` adds to the end. `lines(text)` splits text at `\n` or `\r\n`. A path is relative to the directory Rhom was started in, which the error for a missing file says.
- **Command line:** `args()` is what follows the program's file, `rhom app.rhom a b`, or follows `--` with `rhom run`. `env(name)` is an environment variable, or `none`.

### Maps

`[K: V]` is a hash map. The literal uses square brackets, because braces already mean a block.

```
var materials = ["stone": grey, "glass": clear]   // [str: Material]
var counts: [int: int] = [:]                      // empty map
let loose = ["name": "falls", "depth": 3.5]       // [str: any]

materials["water"] = blue                         // insert or overwrite
let m = materials["stone"]                        // Material?, none if absent
let g = materials.get("gold", grey)               // with a default
materials.remove("glass")

if materials.has("water") { ... }
for (name, mat) in materials { print("{name}: {mat}") }

match materials["stone"] {
    none => use_default()
    mat  => apply(mat)
}
```

- **Lookup:** `m[k]` returns an optional, `none` when the key is absent. A missing key is not an error, unlike an array index out of range.
- **Size and contents:** `m.len`, `m.has(k)`, `m.keys`, `m.values`, `m.remove(k)`, `m.clear()`.
- **Order:** iteration follows insertion order, so a program that walks a map gives the same result on every run.
- **Keys:** integers, floats, strings, booleans, tuples, vectors and structs hash by content; an int and a float that are equal, such as `1` and `1.0`, are the same key, as `==` says. An array or a map cannot be a key, since it can change after it is put in. Another type becomes a key by defining `hash` and `==` for it (not built).
- **Typed maps:** `[str: float]` checks every key and value that is put in, and `[str: int]()` makes an empty one. With no types a map holds `any` keys and values. A literal takes its types from its keys and its values, each one type if every one has it and `any` if not, unless a `let`, a field or a parameter declares them; `[:]` is then empty and of the declared type.
- **Sharing and mutation:** as with arrays, a map is a reference, and changing it needs a `var` binding or a `var` parameter. `m.copy()` makes an independent map.
- **Functional operations:** `map`, `filter` and `fold` work on the key and value pairs and return new maps.
- **Threads:** a map is not safe to change from two threads at once; share one through a `Mutex`.

## Structures, methods and operators

There are no classes and no inheritance. One mechanism, functions with several typed definitions, provides methods and operator overloading.

```
struct Color { rgb: vec3 }

fn luminance(c: Color) -> float { dot(c.rgb, vec3(0.2126, 0.7152, 0.0722)) }

fn +(a: Color, b: Color) -> Color { Color(a.rgb + b.rgb) }
fn *(c: Color, k: float) -> Color { Color(c.rgb * k) }

let grey = (sky + ground).luminance()
```

- **Structures:** `struct` declares named fields, typed or untyped. `Color(v)` constructs one.
- **Structs of their own type:** a field may be of its struct's own type. `Node?` is a Node or `none`, held as the struct's address or 0, so `struct Node { value: int, left: Node?, right: Node? }` is a typed tree; a field that may be none is none unless it is given. A `Node` is a `Node?`; a `Node?` is a `Node` when it is not none, which is checked where one is given for the other and where a field is read. `n == none` compiles to a test of the address. After a test, the compiler knows: inside `if n != none { ... }`, in the `else` of `if n == none`, on the right of `n != none && ...`, and after `if n == none { return }` to the end of the block, `n` and paths such as `n.left` are a `Node` with no check. This holds for a local that never changes (a `let` or a parameter), and for the fields reached from it, since a struct's fields never change; a `var` is checked each time, because it may become none. Two structs may refer to each other: a field may name a struct declared further on in the same text, as in `struct Person { pet: Pet? }` then `struct Pet { owner: Person? }`. An array `[Node?](n)` starts with n nones.
- **Other optionals:** any other type may be optional too: `int?`, `str?`, `[float]?`, `fn(int)?`. Such a value is held tagged, as `any` is, and is checked where it is given: a parameter, a `let` or `var` with the type, a field, a result. An `int` is an `int?` as it is, and a `float?` takes an int as a float. Inside `if x != none` the compiler does not yet know that x is an int, so arithmetic on it is decided when it runs. `any?` and `int??` are errors that say why.
- **Function types:** `fn(int, float) -> str` is a function called with an int and a float that gives a str; `fn()` takes nothing and gives anything. The value is held tagged and checked to be a function where it is given. A call through it is checked against the type when it is compiled: the number of arguments, and each argument is converted to its parameter's type; the result is checked to be of the result type, so code after it is typed. Whether the function itself takes those arguments is found when it is called, since a closure such as `fn(x) { x + 1 }` has no types. A struct field of a function type is still a callback when the struct goes to C.
- **Named values and defaults:** a field may have a default, `struct Rect { x: i32 = 0, y: i32 = 0, w: i32, h: i32 }`. A struct is made from values without names for its first fields, then named ones in any order: `Rect(1, 2, w: 3, h: 4)`, `Rect(w: 3, h: 4)`. A field that is given no value takes its default, which is worked out each time it is needed, so `points: [int] = []` gives every value its own array. Leaving out a field that has no default is an error.
- **Named arguments:** a function with one definition takes the same: `fn sphere(radius: float, colour = white, shiny = false)` is called as `sphere(2.0)`, `sphere(2.0, shiny: true)` or `sphere(colour: red, radius: 1.0)`. A function whose parameters have defaults has one definition only: a second one in the same text is an error, and one sent later takes the first one's place whatever its parameters. A default cannot use the other parameters. A built-in function with a fixed number of parameters takes names as well, `image(width: 480, height: 320)`; the names are the ones `describe` shows. Functions with several definitions, functions that take any number of values (`print`, `vec3`) and functions without a name take their arguments in order.
- **Layout:** a struct whose fields are all typed is stored packed, with C layout. Today a struct keeps 16 bytes for each field, and a `vec2`, `vec3`, `vec4`, `quat` or `mat2` field keeps its floats in those 16 bytes rather than in an object of their own, so a struct of vectors is one object on the heap.
- **Enums:** `enum` declares a type whose values are each one of its kinds:

  ```
  enum Shape {
      Circle(radius: float)
      Rect(w: float, h: float)
      Empty
  }

  fn area(s: Shape) -> float {
      match s {
          Circle(r) => 3.14159 * r * r
          Rect(w, h) => w * h
          Empty => 0.0
      }
  }
  ```

  Each kind is a struct of its own, with fields as a struct has them (types, defaults, named values), so `Circle(2)` makes one and `c.radius` reads it. A kind without fields is one value, written without brackets: `Empty`. The enum's name is a type: a `Circle` can be given where a `Shape` is declared, and a `Shape` where a `Circle` is declared if it is one when the code runs. A field of a `Shape` is read when the code runs, from whichever kind it is. `Shape(...)` is an error that names the kinds. An enum may hold itself: `enum Tree { Leaf, Node(left: Tree, value: int, right: Tree) }`.
- **Patterns of structs:** `Circle(r)` in a `match` or a `let` fits a value of that kind or struct, and takes its first fields apart with patterns of their own; fewer patterns than fields leave the last fields out. `Empty` alone fits that value. A `match` on a value whose type is an enum, or whose arms name its kinds, must handle every kind or end with an arm that takes anything (`_` or a name); otherwise it is an error before the code runs that names the kinds left out.
- **Enums in the live image:** an enum defined again with the same kinds and fields keeps its definitions, so the values made before still belong to it. With other kinds or fields it gets new ones, and values of a kind it still has are brought over as a struct's are (see Struct changes), and a kind it no longer has is no longer a name: using it, in a pattern or to make a value, is an error that says the enum was defined again without it and names the kinds it has now. The kinds are names of the module, like structs: another module imports them by name, `import geo { Shape, Circle }`, or writes `geo.Circle(2)`; a pattern names a kind without the module.
- **Methods:** a function may have several definitions that differ by the number or the types of their parameters. A call picks the most specific definition for all its arguments. The return type does not distinguish two definitions.
- **Adding and replacing:** a definition with the same parameter types as an existing one replaces it; any other combination adds a case. A struct or enum that has been defined again with other fields counts as the same type as before, so `fn area(s: Shape)` sent after `Shape` changed replaces the old `area` rather than adding a case for the old `Shape`. A value made before is then refused, with a hint that its struct was defined again since, instead of being given quietly to the old code.
- **Call sugar:** `x.f(y)` means `f(x, y)`, so any function whose first parameter is a struct reads as a method of it. When no function `f` is defined and x has a field `f`, it calls the function the field holds instead, so `button.on_click(e)` works for `struct Button { on_click }`. `(x.f)(y)` always calls the field.
- **Operators:** `+ - * / == <` and indexing are functions. Defining one for your types is an ordinary `fn`, and like any function it may have many definitions: `g[x, y]`, `g[row]` and `g[uv]` are three cases of `[]`.
- **Cost:** when the compiler knows the argument types, the definition is chosen at compile time and inlined. Only calls on `any` values dispatch at run time.

## Modules and imports

One source file is one module, named by its path: `render/camera.rhom` is the module `render.camera`. Names are private to their module unless marked `pub`.

```
// render/camera.rhom
import std.image
import scene.geometry as geo
import scene.material { Material, blend }

pub struct Camera { eye: vec3, target: vec3, fov: float }

pub fn ray(c: Camera, x: int, y: int) -> geo.Ray { ... }

fn jitter(x: float) -> float { ... }            // private

let default_fov = 50.0                          // private module value
```

```
// main.rhom
import render.camera { Camera }

fn main() {
    let cam = Camera(vec3(0, 2, 8), vec3(0, 0, 0), 50.0)
    let r   = cam.ray(10, 20)
}
```

- **Import forms:** `import a.b` gives qualified access as `b.name`; `as` renames the qualifier; a brace list brings chosen names in unqualified. There is no import-everything form.
- **Visibility:** `pub` exports a function, struct, value or `extern fn`. A struct field is as visible as its struct.
- **Conflicts:** two imports that bring in the same unqualified name are an error at the import, resolved by qualifying one.
- **Prelude:** the built-in types and their functions (maths, arrays, strings, maps) are in scope everywhere. The rest of the standard library is imported by name: `std.image`, `std.window`, `std.thread`.
- **Module values:** top-level `let` and `var` are initialised when the module loads, after the modules it imports. A program starts at `main` in the module given to `rhom run`.
- **Cycles:** two modules may import each other, since calls resolve through cells at run time. A struct must be defined before another struct embeds it by value.

### Methods across modules

A module can add a typed definition to a function it imports, which is how a new type joins existing operators and functions.

```
import std.image { save }

pub struct Tile { x: int, y: int, pixels: [vec3] }

fn save(t: Tile, path: str) { ... }             // joins std.image's save
fn +(a: Tile, b: Tile) -> Tile { ... }          // joins the built-in +
```

- **Extending:** defining a function whose name was imported unqualified adds a definition to that function instead of shadowing it.
- **Ownership rule:** an added definition must have at least one parameter of a type the module itself defines. Two unrelated modules therefore cannot define the same case.
- **Call sugar:** `x.f(y)` looks `f` up among the names in scope, so a method is usable wherever its function is imported.
- **Built-in names:** a module may define a function with the name of a built-in such as `scale` or `clear`. That function is the module's own and hides the built-in inside the module (and in modules that import it by name). The exception is a definition with a parameter of one of the module's structs, which joins the built-in, so `length(v)` can be made to work for a new type everywhere.
- **Operators are program-wide:** each operator is one function in the prelude, so it is in scope in every module with no import. A case added in one module applies in all of them once that module is loaded: `g[3, 4]` works wherever a `Grid` can be had.
- **Operator visibility:** `pub` is not written on an operator definition. The case is as visible as the types of its parameters, because an operator cannot be called by a qualified name. There is no operator case private to one file.

### Packages

A package is a directory with a file `package.rhom`. The file is one `package(...)` in Rhom's own syntax, read by Rhom's parser, so a mistake in it gets the usual report:

```
package(
    name: "orbit",
    version: "0.1.0",
    main: "src/orbit.rhom",
    needs: ["sdl", "wgpu", "../shapes"])
```

- **Parts:** `name` is required; `main` is the file that `import name` loads and that `rhom run` starts with (without it, the package's name with `.rhom`); `version` is recorded and not yet compared.
- **Needs:** a need without a `/` is a package that comes with Rhom, as Odin's vendor collection does. A need with a `/` is the directory of another package, from the directory of the package file. Nothing is fetched from a network and there is no lock file.
- **Bundled packages** are in `lib/`: `gpu`, `math`, `sdl` and `wgpu` today. They are looked for in `$RHOM_HOME/lib`, then near the `rhom` program (`../lib/rhom`, `../share/rhom/lib`), then where Rhom was built.
- **Imports:** in `import a.b.c`, if `a` is a package that the importer's package needs, the module is `b/c.rhom` beside that package's main file, and `import a` is the main file. Otherwise it is a file of the importer's own package, and for the program also a file in a directory of `RHOM_PATH`.
- **Module names:** a module inside a package is known in the image as `package.module`, whoever imports it, so the program's own `mesh` and the `mesh` of `shapes` are two modules.
- **Only what is named:** a program with a package file can import only the packages its file names; the report for another says which line to add. A single file with no package file can import any bundled package, so a first program needs no project.
- **Commands:** `rhom run DIR` (or `rhom run` inside it) runs a package; a file inside a package belongs to it. `rhom new NAME` makes a package that runs. `rhom packages` lists the bundled ones.
- **Not built:** fetching from git, version requirements, and a way to install the bundled packages outside the source tree other than `RHOM_HOME`.

### The packages `math` and `gpu`

Both are written in Rhom and come with it.

- **`math`** adds the rest of glam's vocabulary to the built-in types, with glam's names: `from_translation`, `from_scale`, `from_rotation_x/y/z`, `from_axis_angle`, `from_quat`, `from_scale_rotation_translation` and its inverse, `look_at_rh`, `look_to_rh`, `perspective_rh` and its `_lh`, `_gl` and infinite forms, `orthographic_rh`, `transform_point3`, `transform_vector3`, `project_point3`, and for quaternions `quat_from_*`, `quat_to_axis_angle`, `slerp` and `lerp`. A method of glam's `Quat` has `quat_` before its name where a `Mat4` function has the same one.
- **Checked against glam:** `lib/math/glam.txt` is what glam 0.30 prints for a set of inputs (`tools/glam_reference.rs`), and the test `math_agrees_with_glam` gives Rhom the same inputs. The built-in transforms are in that test too.
- **`gpu`** is a layer over `wgpu` and `sdl` for one window: `open`, `running`, `close`; `pipeline(shader, attributes: [3, 3], uniforms: [u])`; `mesh(numbers, indices: ...)`; `uniform(bytes)` and `write(u, value)`; `begin`, `draw`, `end`; `key`, `button`, `mouse`, `wheel`, `time`, `step`, `aspect`; `capture` for the picture as an image. Its state is in the module's `var`s, since a struct is a value and there is one window.
- **A vertex** is a row of floats, and `attributes` gives the count of each part. A uniform struct is written with `pack`, so its fields should be `mat4`, `vec4` and `f32`: a `vec3` field takes 12 bytes in C and 16 in WGSL.
- **Mistakes:** wgpu-native reports a mistake through a callback and then hands back something unusable, and it ends the process if such a thing is submitted. `gpu` notes the callback, returns `none` from `pipeline` and `bindings`, and leaves out a picture whose commands were refused.
- **Not built:** textures and samplers, more than one vertex buffer, instance attributes, several windows, and giving back one pipeline or mesh before `close`. Resizing the window is written and has not been tried. The Linux surface lines have never been run.

### Modules in the live image

- **Current module:** a REPL session has a current module, set with `in render.camera`. A form sent from an editor is compiled in the module of its file and can see that module’s private names.
- **Reloading:** `reload render.camera` recompiles a whole file. Definitions removed from the file are removed from the image.
- **State survives a reload:** a top-level `var` that already has a value keeps it when its file is loaded again; its initialiser runs only the first time. A top-level `let` is evaluated again, since it is a constant of the source. So a program's live state belongs in `var`, and reloading a file under a running program changes its code without resetting it. This is Lisp's `defvar` and `defparameter`.
- **Typed top-level `var`s:** `var total: int = 0` keeps its type: an assignment, from any function or at the break prompt, must fit it, and an int given to a `float` is converted. A value that can never fit, such as a str, is an error when the code is compiled; the rest is checked when the assignment runs, against the type the name has then, so a function compiled before `var total: float = 0` follows the new type. A `var` without a type at the top level takes any value, unlike a local `var`, which keeps the type of its first value.
- **Resetting state:** sending the `var` form itself, from the prompt or an editor, runs its initialiser and replaces the value. `reset render.camera` does that for every `var` of a module.
- **Export changes:** adding or removing `pub` takes effect at once; importers that used a removed name are reported.
- **Sealing:** `seal` applies to a module, as described under Live image.

## Macros

A macro is a Rhom function that runs at compile time: it receives syntax trees and returns the syntax tree to compile in their place. A macro call is marked with `!` after its name, as in Rust.

```
macro timed(label, body) {
    quote {
        let start  = clock()
        let result = $body
        print($label ++ ": " ++ str(clock() - start) ++ " s")
        result
    }
}

macro check(cond) {
    let text = source(cond)                     // the expression, as Rhom
    quote { if !$cond { error("check failed: " ++ $text) } }
}

let img = timed!("render") { render(scene) }    // trailing block = last argument
check!(img.width > 0)
```

- **Calling:** `name!(args)` calls a macro, and `name! { ... }` one whose only argument is a block. A block written after the call is passed as its last argument, so a macro can read like a built-in statement. In the condition of an `if` or `while`, the value of a `for` and the subject of a `match`, a `{` starts the body, so a macro call there takes no block after it, as a struct literal cannot follow `if` in Rust. `!` after a name was free: `!` is otherwise only a prefix, and `!=` one token.
- **Defining:** `macro name(a, b) { ... }` defines a function named `name!`, which takes and gives back trees; its parameters have no types. So `describe`, `doc`, redefinition and modules treat it as a function. A file's functions are compiled in order, so a macro is defined before the lines below it are compiled.
- **Arguments are parsed Rhom:** each argument is an ordinary expression or block, already parsed. A macro rearranges and generates code but cannot define new syntax, so editors and tools can always read a source file.
- **Quoting:** `quote { ... }` builds a syntax tree: of the one line inside it, or a block of several. Inside it, `$x` inserts a tree, `$(expr)` inserts a computed one, and `$...xs` inserts each tree of an array in a list (the arguments of a call, the items of an array or tuple, the lines of a block). `$x` may stand where a block goes (`if !$c $body`) and, holding the tree of a name, where a name is bound: `let $n = ...`, a pattern, a parameter. A number, a str, a bool or `none` is put in as written; an array or a tuple of trees as an array or tuple literal.
- **Hygiene:** names a quote binds, like `start` above, are renamed (`start·3`, which cannot be typed), so they cannot collide with names at the call site. `ident("name")` makes a deliberately visible name when capture is wanted.
- **Full language at compile time:** a macro body is ordinary Rhom and can call any function already in the image, including file reads and maths. An error in it is reported in the macro, with a note naming the call it was expanding; it stops at the break prompt as any error does.

### Syntax trees as data

A syntax tree is a value of the built-in type `tree`, built with `quote` and looked into with a few functions:

```
macro swap(a, b) {
    if kind(a) != "name" || kind(b) != "name" {
        fail(a, "swap! needs two variable names")
    }
    quote {
        let t = $a
        $a = $b
        $b = t
    }
}
```

- **Looking inside:** `kind(t)` is what the tree is, as a word: `"name"`, `"int"`, `"str"`, `"call"`, `"binary"`, `"block"`, `"if"`, `"let"`, `"fn"` and so on. `name(t)` is its name, if it has one: of a name, a field, an operator, the function a call calls. `parts(t)` is an array of the trees inside it: a call's arguments, a block's lines, an operator's two sides.
- **Source positions:** every tree keeps the position it was written at. `fail(tree, message)` reports an error at that position in the caller’s file. Code a quote made has the position of the macro call.
- **Seeing the result:** `expand(quote { timed!("x") { f() } })` at the REPL gives the code a macro call turns into, and the REPL prints a tree as `quote { ... }`. `source(t)` is a tree as Rhom text.
- **Not built:** taking a tree apart with `match` (`Expr.Name(_)`), which waits for trees as an enum of every kind of node.

### Macros on declarations

A macro's name and `!` alone on the line before a `fn`, a `struct` or an `enum` is a call of the macro with that declaration as its one tree. What the macro gives back is compiled in the declaration's place.

```
macro memo(f) {
    let plain = ident(f.name ++ "_plain")
    let args  = f.params
    quote {
        $(renamed(f, plain))                    // the function as written
        let cache = [:]
        $(with_body(f, quote {                  // its heading, a new body
            let key = ($...args,)
            if !has(cache, key) { cache[key] = $plain($...args) }
            cache[key]
        }))
    }
}

memo!
fn noise(x: int, y: int) -> float { ... }       // results cached in a map

shown!
pub struct Vertex { pos: vec3, normal: vec3, uv: vec2 }
// also defines show(v: Vertex)
```

- **Syntax:** the line is `name!` or `m.name!` with nothing after it; the parser takes it with the declaration that follows, so it reads as a `MacroCall` whose argument is the declaration. `pub` stays outside the call: the macro is given the bare declaration, and each definition it makes is public. `///` lines before or after the macro's line document the declaration. At the prompt a macro's line alone is unfinished input.
- **Several lines:** of the macros before one declaration, the nearest works first. If it made several definitions, the next is given the one with the declaration's name, and the others stay beside it.
- **The result:** one definition, or a block of them, each compiled as a top-level form of the file. The image keeps the form as written under the declaration's name, so redefining the macro, or a struct the function uses, compiles it again.
- **Parts of a tree:** after a dot, a tree has `.kind`, `.name`, `.parts` and `.source`; a function's has `.params` (names, as trees), `.types` and `.result` (as strs, or none), `.body` and `.doc`; a struct's has `.fields`, `.types` and `.doc`. These are read like `s.len`, so they add no global names.
- **Making a declaration:** `with_body(f, body)` is f with its heading as written and another body; `renamed(decl, name)` is the declaration under another name. In a quote, `fn $name(...)` names a function by a tree, `v.$field` a field, and `$T` where a type is written puts in a type: the tree of a name or of a struct, or a type's text such as one of `.types`.
- **Hygiene across quotes:** every quote built while one macro call is expanded marks the names it binds with the same number, and a name one quote binds and another uses is the same name. So `cache` above is one variable, new for each use of `memo!`.
- **Not built:** values on the macro's line (`memo!(100)`); the kinds of an enum as trees.

Because a declaration macro receives a whole typed function as a tree, a library can translate a Rhom function into shader code. That is a use the design allows, not a planned feature.

### Macros in modules and the live image

- **Export and import:** `pub macro` exports a macro. It is called as `m.name!(...)`, or imported by name with its `!`: `import m { name! }`.
- **Name resolution:** a name inside `quote` refers to what it means in the macro’s own module, whatever the caller has imported, private names included: the expansion writes it through a qualifier that cannot be typed (`%m.helper`). A name from a tree the macro was given keeps its meaning at the call site.
- **Redefinition:** redefining a macro recompiles every function that used it, through the same dependency tracking that recompiles a function when one it has a copy of changes. A definition is kept as written, so it is expanded again.
- **Order:** a macro must be defined before a form that calls it is compiled.
- **Not built:** a quote inside a quote; who-calls for a macro in an editor.

## Graphics

Vector and matrix types are part of the language, not a library, so the compiler can keep them in SIMD registers and never allocate for them.

| Type | Contents | Memory layout |
| --- | --- | --- |
| `vec2`, `vec3`, `vec4` | 2, 3, 4 × `f32` | Packed: 8, 12, 16 bytes |
| `mat2`, `mat3`, `mat4` | 4, 9, 16 × `f32` | Packed, column-major |
| `quat` | 4 × `f32` | 16 bytes |
| `vec3d`, `mat4d` and so on | `f64` versions | Packed |

- **Swizzles:** `v.xyz`, `c.rgb`, `v.zyx`, `v.xy`, for reading and for assignment to a `var`.
- **Operators:** component-wise `+ - * /`, scalar scaling, and `mat * vec`, `mat * mat`, `quat * vec` with their linear-algebra meaning.
- **Built-in functions:** the GLSL vocabulary: `dot`, `cross`, `normalize`, `length`, `mix`, `clamp`, `smoothstep`, `reflect`, `refract`, `inverse`, `transpose`.
- **Scalar maths:** `sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2`, `sqrt`, `pow`, `exp`, `log`, `abs`, `min`, `max`, `floor`, `ceil`, `round`, and the constants `PI` and `TAU`. Angles are in radians; `radians(d)` and `degrees(r)` convert. These are in the prelude, so they need no import.
- **Intrinsic and ordinary at once:** a maths function is an ordinary function value that can be stored and passed. Where the compiler knows the argument is a number, it replaces the call with the machine instruction or LLVM intrinsic, so `sin(x)` in typed code costs no call.
- **Transforms:** `translate`, `rotate`, `scale`, `look_at`, `perspective`, `ortho` return `mat4`.
- **Conventions, which are glam's:** a vector is a column and a matrix stands on its left, so in `translate(t) * rotate(a, axis) * scale(s)` the scale reaches the object first. A matrix is stored column by column. The space is right-handed with the camera looking along -z, and depth goes from 0 at `near` to 1 at `far`, as WebGPU, Metal, Vulkan and Direct3D have it (not OpenGL's -1 to 1).
- **Buffers:** `[vec3]` and `[Vertex]` are contiguous packed arrays, ready to pass to a GPU or an image writer without copying.
- **Standard library:** `image` (read, write, pixel access) and `window` (a software framebuffer with input events). GPU access is an optional module, so the core has no graphics dependencies.

## Live image

LLVM is compatible with live redefinition, given one rule: every global function is called through a cell that holds its current code pointer.

1. **Compile per form.** Each top-level form becomes its own module in LLVM’s ORC JIT.
2. **Redefine by swapping.** A new definition is compiled to a new module and its pointer is stored in the cell. Frames already running finish the old code; the next call runs the new one.
3. **Two entry points.** Each function has a generic entry (tagged arguments, type checks) and a typed entry (unboxed arguments). Typed callers use the typed entry.
4. **Signature changes.** If a redefinition changes a signature, typed callers are recompiled. Until that finishes they use the generic entry.
5. **Dependency tracking.** While it compiles a definition of a function, struct or enum, the compiler records the structs and enums it relies on: by name, by type, or by the position of a field. The image keeps each definition with that list. When a struct or enum is defined again with other fields, every definition that relies on the old one is compiled again from its source, structs and enums first (which may change more), then functions, until nothing relies on an old definition. A struct compiled again gets new values brought over as item 6 says, and an array it held for the old struct changes type with it. A definition that no longer compiles, such as a function that reads a field that is gone, keeps its old code; a note names it and shows the error, once, and it is tried again when one of the structs it relies on changes again. Common Lisp does not do this for `defstruct` (SBCL makes old instances invalid and leaves recompiling to the programmer); Smalltalk recompiles a class's methods when its shape changes, which is the model here. A function's other dependencies (a call whose typed entry changed signature) need no recompiling: the call checks the signature and falls back to the generic entry.
6. **Struct changes.** A struct defined again with other fields gets a new definition, linked to the old one. Values are brought over to it, as new values, since a struct value never changes: a field of the same name keeps its value if it fits its type, and any other field takes its default. Code compiled for the old definition reads fields by position, so what it may hold by type stays as it is.
   - **At once**, when the new definition runs: the values of globals, and what arrays, maps, tuples and untyped fields hold. An array or map made for the old struct, such as `var pts = [Point(1, 2)]`, becomes one for the new struct if every value in it can be brought over and no code can be using it by its old type: nothing holds it in a typed field or a closure, and nothing is running, at a break prompt or on another thread. A note says how many values came over, and why any could not.
   - **On meeting new code:** any other old value is brought over where code wants the new definition: a typed parameter, a dispatch to a function, or a field that only the new definition has. If it cannot be (a new field without a default), that is an error that says so.
   - **Not yet:** bringing values over does not stop other threads, so typed arrays are only changed when no other thread runs.
7. **Tiers: decided against.** The plan was to compile a form unoptimised at once, then optimise it in the background and swap it in. Measured on the BVH tree example (65 forms, 2026-12-22), it would not pay:
   - **Compiling is already quick at the prompt:** at O2 the median form takes 9 ms (90th percentile 56 ms); a quick tier (O0, fast code generator) would make that 2 ms. Two thirds of compile time is LLVM making machine code, not optimising. The one place it would help is starting a program: 1.9 s of compiling for this one, against 0.3 s.
   - **Quick code is slow:** the quick tier ran the inner loop at half speed (2721 against 1350 ns a ray); the fast code generator alone accounts for most of that.
   - **The speed to be had is the locals:** without the break prompt's locals the loop ran 26% faster (999 ns). That is what `seal` gives a finished module, and `rhom run -O` a whole program, while the code being worked on keeps its locals, which is when they are wanted. So there is one tier, at O2, with locals except in sealed modules and under `-O`.
   - **Without locals:** `,locals` in such a frame says why and how to see them: take `seal` out of the file, `reload` the module at the break prompt, and `,restart` the frame.

The program is driven the way a Lisp image is: start it serving the REPL protocol, and an editor sends forms to the running process.

```
rhom run app.rhom --serve 127.0.0.1:4005
```

### REPL

The REPL follows scm's (`docs/repl.md` in the scm repository): a session plus a protocol, with the session's request handler as the only door. The terminal prompt, `rhom --serve` and every editor are clients of that door, so the terminal path is never the only one that works.

```
$ rhom
rhom 0.1
main> let k = 1.5
main> fn brighten(c) { c * k }
brighten
main> brighten(vec3(0.2, 0.4, 0.6))
vec3(0.3, 0.6, 0.9)
main> fn half(v, i) {
....>     v[i] / 2
....> }
half
main> half([10, 20], 5)
break: index 5 is out of range for an array of 2
  [0] v[i]               at <repl:4>:2:5
  [1] half([10, 20], 5)  at <repl:5>:1:1
break[0]> ,locals
  v = [10, 20]
  i = 5
break[0]> v[i - 4] + 100
120
break[0]> ,return 42
21
main> ,quit
```

- **Invocation:** as for `scm`.

  | Command | Effect |
  | --- | --- |
  | `rhom` | A prompt on an empty image |
  | `rhom -e 'dot(a, b)'` | Evaluate one expression and print it |
  | `rhom file.rhom` | Load a file, call `main` if defined, exit |
  | `rhom run app.rhom --serve 127.0.0.1:4005` | Run a program and serve the protocol over TCP |
  | `rhom --connect 127.0.0.1:4005` | The terminal prompt on a running image |

- **Requests:** `eval`, `complete`, `describe`, `parse`, `interrupt` and `ping`, each with an id that the answer echoes. `eval` also names the module to compile in. An unknown key is ignored, so a newer client works with an older image.
- **Wire format:** proposed to be scm's own, `(:op eval :id 7 :code "...")` with Rhom source in `:code`, so that the Emacs mode and the `edit` REPL pane work on a Rhom image with little change. A client parses no Rhom; what it knows comes from the image.
- **Reading:** `parse` answers complete, incomplete or invalid. The prompt's continuation and an editor's Return key ask the same question, so they cannot disagree. A form is complete at the newline unless a brace, bracket, parenthesis or operator leaves it open.
- **Answers:** an `eval` answer carries the printed value, whatever the form printed (also when it failed), and on failure a message and backtrace. It says whether the host stopped the evaluation or the code failed.
- **Printing:** a value is printed in a form that can be read back, pretty-printed to 80 columns. A definition prints its name; a `let` and a form whose value is `none` print nothing.
- **Break REPL:** an error nothing will catch stops with the frames live. Input is evaluated in the selected frame, with its locals in scope. `,frames`, `,frame N`, `,locals`, `,return EXPR` and `,abort` are the commands; `,return` continues as if the failed expression had produced the value. An error handled by `try` never breaks. A client that installs no break handler gets the error reported and the stack unwound.
- **Comma commands:** these belong to the terminal client, not the language: `,load FILE`, `,time EXPR`, `,expand FORM`, `,bt`, `,help`, `,quit`. `,time` reports how long the code ran, and apart from that what compiling and printing the line took: compiling a line takes milliseconds whatever it calls, and counted in, it made a short run at the prompt look several times slower than the same call from `main`. The prompt started in a package's directory, or given one of its files with `,load`, reads the package file, so `import` finds the packages it needs. `load`, `expand`, `in` and `reload` are ordinary forms, so every client has them.
- **Interrupt:** it is out of band. Ctrl-C at the prompt, or `interrupt` on a second connection, sets a flag that the evaluating thread tests at its next safe point. Where a break handler is installed (the terminal, an editor over Swank), the thread stops there, at the break prompt: not an error, so it can go on (`,continue`) or step. Without one the evaluation is given up, as before.
- **Stepping:** a step stops at the next safe point, so its steps are a function entered and a loop's next turn: `,step` at the next one, `,next` at the next one in this function or a caller, so calls are stepped over, and `,out` at the next one in a caller. A thread steps by setting a bit of the safe-point flag, which other threads see and ignore. A safe point notes its position in the frame record only on its slow path, when the flag is set, so code that is not stopping pays nothing for it. Stepping statement by statement would need a test before each statement: not built.
- **Swank:** `--swank ADDR` serves SLIME's protocol (src/swank.rs), for rayed. A request on thread t runs on a fresh thread; `:repl-thread` is the connection's worker, which evaluates with a break handler that serves the debugger from inside the stopped operation, a level deeper for an error at a break. `input()` asks the editor (`:read-from-minibuffer`). With no program, the main thread is lent to the sends, since on macOS a window opens only there: a send runs on it when it is free, and the next send waits for it up to two seconds, so sends keep their order; past that it is a program that keeps the thread, such as a window's loop, and later sends run beside it on the worker (thread 2 in the protocol is the main thread). A send from a file not loaded yet first sets it up as `rhom run` would: its package, and its folder as where modules are found. `(rhom:fast t)` switches the image to fast code, as `-O` compiles, and `(rhom:fast nil)` back: what is defined is compiled again the new way, sealed modules aside; a frame without locals tells the debugger why in their place. Cross-references (`swank:xref`) count only the names a function does not bind itself, so a parameter or local of the same name, or a struct's field, is not a use; a bare name is of the module it resolves to there.
- **Introspection:** `///` lines before a `fn`, a `struct`, a field of a struct or an `extern fn` document it; `////` is a plain comment. Being comments, they can be gathered into an API document from the source alone, without running it. `describe` reads them for an editor and `,doc NAME` at the prompt. From code, `doc(f)` is that text (`""` if there is none), `signature(f)` the definition, one line for each of a function's definitions, and `apropos("text")` the sorted names that contain the text, whatever its case: those the module sees, and the public names of the modules it imports, as `geo.area`. `f` is a function or struct, or its name as a str; a function value is found by the name that holds it. `,sig NAME` and `,apropos TEXT` are the same at the prompt, and an editor asks `(:op apropos :text ...)`. Completion is over the names visible in the current module.
- **Terminal client:** line editing, tab completion and history in `~/.rhom_history`. The prompt shows the current module. With standard input not a terminal, forms are read as plain lines without prompts.
- **Threads:** each connection evaluates on a thread of its own, and compiling a form does not wait for running code. So a form sent on one connection is compiled, and a function redefined, while a loop started from another connection or from `main` is still running. `interrupt` stops every evaluation running at that moment.

- **Inlining through a guard:** a typed call to a function with one definition of up to 150 expressions compiles a copy of the function into the caller's code, where LLVM may inline it. The call first checks that the name still holds the function value the copy was made from (one compare, where the call through the cell already loads the value); if not, it goes through the name as before. So a redefinition takes effect at once, even in a loop that is running and never returns. Each definition records the copies it holds; when a copied function is defined again, the image compiles its callers again, quietly, to make them fast again. A copy keeps its own frame record, so the break prompt shows the copied function's frame, with its own file and line. A function is not copied into itself, and copies go two deep at most. A call-heavy loop ran 22% faster.
- **Sealing:** `seal`, alone on a line of a module's file, or `seal m` at the prompt, seals a module. Calls between its functions use copies without the guard, of functions of up to 400 expressions, and its frames keep only their name and place, not their locals. A function of a sealed module is defined again only by reloading its file (`reload m`); typing one at the prompt is an error that says so, and a file reloaded without `seal` unseals the module. Sealing made the BVH tree example's tree of structs 29% faster (1331 to 942 ns a ray).
- **Saving:** the image is rebuilt from source files; the source is the record, not a memory dump.
- **Cost of the cell:** one load and compare per unsealed global call to a copied function, and one indirect call per call to any other, which branch predictors handle well. Maths on built-in types is inlined and never goes through a cell.

## C FFI

A C function is declared with `extern fn` and called like any other function. Because typed code is already unboxed, a typed caller compiles to a direct C call.

```
lib sdl = "SDL3"                       // dlopen at load time, in the live image

extern fn SDL_Init(flags: u32) -> bool from sdl
extern fn SDL_CreateWindow(title: cstr, w: i32, h: i32, flags: u64) -> ptr<Window> from sdl
extern fn glUniformMatrix4fv(loc: i32, n: i32, transpose: bool, m: ptr<f32>)

struct Vertex { pos: vec3, uv: vec2 }  // fully typed struct = C layout

glUniformMatrix4fv(loc, 1, false, view.ptr)
glBufferData(GL_ARRAY_BUFFER, verts.bytes, verts.ptr, GL_STATIC_DRAW)

// A Rhom function passed as a C callback
SDL_AddEventWatch(fn(data, event) { on_event(event) }, none)
```

- **Declarations:** `extern fn` requires full types. An untyped caller goes through the generic entry, which checks and unboxes the arguments first.
- **Types:** the sized scalars, `bool`, `ptr<T>`, `cstr` and C function pointers. A fully typed struct passes by pointer or by value.
- **Graphics types:** `vec3` is 12 packed bytes and `mat4` is 16 `f32` in column-major order, which is what OpenGL, Vulkan and image libraries expect.
- **Callbacks:** a function handed to C becomes a trampoline that calls through the function’s cell. Redefining the function changes what C calls.
- **Garbage collector:** buffers and anything passed as `ptr` are pinned for the duration of the call. Memory that C keeps must come from `alloc` and `free`, or be pinned explicitly.
- **Bindings from headers:** `rhom bind SDL3/SDL.h` generates the `extern` declarations using libclang.

Three costs come with the FFI.

- **Struct by value:** LLVM does not apply the C calling convention for aggregates. The compiler must implement the rules for each platform (x86-64 SysV, ARM64, Windows x64). This is the largest piece of FFI work.
- **Crashes:** a segfault inside C ends the image. It cannot be caught and restarted like a Rhom error.
- **Foreign threads:** a callback on a thread that C created must register with the collector before running Rhom code; the trampoline does this.

## Memory and errors

Memory is garbage collected, which closures and a long-lived image both need. Built-in vectors, matrices, scalars and typed structs held in locals are values, so numeric inner loops do not allocate.

An error does not unwind the stack. Execution stops in a debugger with the failing frame intact, and the programmer can inspect values, redefine the function, then resume or restart that frame. A program can also handle errors itself with `try` and `match` on the result.

### Raising and handling errors

```
fn ratio(a: float, b: float) -> float {
    if b == 0 { error("the second number is 0", "give a number that is not 0") }
    a / b
}

let r = try ratio(1, 0) catch e { print(e.message); 0.0 }
let n = try int(text) catch { -1 }

match try load_image(path) {
    Error(message) => print("could not read it: {message}")
    img => show(img)
}

assert(n >= 0, "a count cannot be negative")
```

- **Raising:** `error(message)` and `error(message, hint)` stop with an error of the program's own, reported like the language's: the place of the call, the source line, the hint and the backtrace. `assert(condition)` and `assert(condition, message)` stop when the condition is false. At the prompt either one stops at the break prompt, and `,return v` makes the call give `v` and the code go on.
- **Handling:** `try body catch e { handler }` is the value of `body`, or, if an error stops it, the value of `handler`, with `e` the error; the name may be left out. Without `catch`, `try body` is the body's value or the error itself, for `match`. The error is a struct of the prelude, `Error(message: str, hint: str, line: int)`; the hint is `""` if there is none. Any error is caught, the language's (`1 / 0`, a wrong type, an index out of range) and the program's; an interrupt (Ctrl-C) is not.
- **No break inside `try`:** while a `try` runs, an error goes to its `catch` without stopping at the break prompt, however deep in the calls it happens. The thread counts the `try`s it is inside; `return`, `break` and `continue` out of a `try` lower the count again. An error on another thread that `join`, `parallel_for` or `pmap` reports is caught by a `try` around that call.
- **How it is compiled:** inside a `try`, the code that would leave the function with the error marker jumps to the `catch` instead, so a `try` costs two calls to the runtime when nothing goes wrong. `catch` may begin the line after the `}` of the body, as `else` may; at the prompt each line runs when it is whole, so there `} catch e {` is written on one line.

### How the debugger sees a frame

Native code does not describe its own frames, so the compiler has to. This is decided now because it shapes generated code from stage 2 on.

- **Frame records:** a function compiled for debugging links a small record into a per-thread list on entry and unlinks it on return. The record points to a static description (function name, the names and types of its locals, its source) and to the stack slots that hold those locals. Before each call the function stores its current source position in the record.
- **What that gives:** a backtrace with names and positions, `,locals`, and evaluation of typed-in forms against a frame's slots, including assignment to them.
- **Errors are raised in place:** the failing operation calls the runtime before anything returns, so the break REPL runs with every frame still present. `,return EXPR` makes that call return the value; `,abort` makes it return the error marker, which unwinds.
- **Restarting a frame:** `,restart N` unwinds to frame N, whose function is called again, as its name defines it now, with the arguments the frame was given (not what its parameters were assigned since). Every error leaving a function defined with `fn name` goes through one block of its own, which asks the runtime whether this frame is the one chosen; if so, it calls the name with the arguments and returns that result, checked against the old result type. So the usual fix is: define the function again at the break prompt, then `,restart 0`. The top level and functions without names cannot be restarted. Restarting costs nothing until an error happens.
- **Cost:** a record costs a few stores per call, and keeping locals costs the inner loop of the BVH example 26%. Code is compiled with its locals by default. A sealed module, and a program run with `-O` or an image switched to fast code over Swank (`rhom:fast`, rayed's Fast code), keep only the name and position of each frame; `,locals` there says why, and how to see them. `reload`, `reset`, `import` and `seal` can be typed at the break prompt, so a module can be unsealed and reloaded and the frame restarted with `,restart`.

### Error messages

Rhom will be used by students, so a message must say what is wrong in the terms of the program, show where, and say what to try. This is a requirement on every error the compiler and runtime can produce, checked by tests on the message text.

```
error: `+` is not defined for an int and a str
  at shade.rhom:12:22
  12 |     let label = count + " rays"
     |                       ^
  hint: to join text use `++`, and turn the number into text with `str(count)`
```

- **Parts:** one line that states the problem, the source position, the source line with a mark under the place, and a hint when there is a likely fix.
- **Position:** every error has a line and a column, including errors at run time: the position is compiled into the call that reports the error.
- **Plain words:** a message names the values and types involved (`r` is a str) and avoids compiler vocabulary.
- **Suggestions for names:** an unknown name is compared with the names that exist, and a near match is offered: "did you mean `normalize`?".
- **Habits from other languages:** `;`, `def`, `function`, `elif`, `and`, `or`, `not`, `null`, `True`, `if x:` and `=` in a condition each get a hint that gives the Rhom form.
- **Signatures:** a call with the wrong number or types of arguments shows how the function is defined.
- **Only real suggestions:** a hint names only things that exist in the image, and is left out when there is nothing useful to say.
- **Found early:** what can be checked when a form is compiled is reported then: assignment to a `let`, `break` outside a loop, an operator with no definition for the known types, an unclosed brace with the line that opened it.
- **Backtrace:** a run-time error lists the calls that led to it, innermost first, from the frame records above.

## Threads

Thread awareness is built into the runtime and the compiler; the thread API is a library of ordinary functions. Threads are OS threads, with no `async`/`await` and no green threads.

```
let worker = spawn(fn() { bake(scene) })

parallel_for(0, height, fn(y) {
    for x in 0..width { img[x, y] = shade(scene, camera.ray(x, y)) }
})

let lit = pixels |> pmap(shade)
join(worker)
```

Built into the runtime, because a library cannot add these afterwards:

- **Safe points:** the compiler emits them in all code, so the collector can stop and scan every thread.
- **Redefinition:** swapping a function cell is atomic. Struct migration and recompiling dependents pause all threads at a safe point first.
- **Debugger:** an error stops only the thread it happened on, with its frame intact. Other threads keep running unless paused on request, so a render loop stays live while a worker is fixed.
- **Globals:** a global `var` is thread-local unless declared `shared`. A `shared` value must be an `atomic<T>`, a `Mutex` or a `Channel`. Immutable `let` data is shared freely.

Provided by the library:

- **Threads:** `spawn` takes a closure and returns a handle; `join` waits for its result.
- **Coordination:** `Channel`, `Mutex`, `atomic<T>`.
- **Data parallelism:** `parallel_for` and `pmap` on a work-stealing pool, for tiles, scanlines and particle batches.

OS threads are chosen because graphics work is CPU-bound and because green threads complicate callbacks from C.

## Implementation plan

The compiler is proposed in Rust on LLVM’s ORC JIT, built in stages that each end in something runnable. No stage has been estimated yet.

1. **Core language.** Parser, `any` values, functions, closures, `let`/`var`, `if`, `match`; each form JIT-compiled and called through cells. The terminal REPL comes first, with multi-line reading, value printing and return to the prompt on error; then `--serve`, through the same session, for editors. Safe points and atomic cell swaps are emitted from the start, so threads can be added without changing generated code. Ends with: redefine a function in a running loop.
2. **Types.** Annotations, boundary checks, unboxed typed code, the two entry points, local inference. Error messages to the standard in Error messages: columns, source excerpts and hints. The scalar maths of the prelude, as runtime functions.
3. **Structures and dispatch.** Frame records, backtraces and the first break REPL. `struct`, multiple typed definitions, call sugar, operators as functions, compile-time resolution, modules and imports.
4. **Graphics types.** Scalar maths compiled as intrinsics in typed code. Vectors, matrices, quaternions, swizzles, the built-in maths, packed arrays, `image`. Ends with: a small ray tracer edited live.
   What stage 3 left for later:
   - A named `fn` is only allowed at the top level; inside a function, write `let f = fn(...) { ... }`.
   - A struct is always a heap object with its fields behind a pointer; packed C layout comes with the C FFI in stage 6, which is what needs it. Field assignment copies the struct.
   - When a struct is defined again with other fields, functions compiled for the old one are not recompiled. They reject new instances with a message that says to send the function again. Dependency tracking is stage 7.
   - A function of another module or of the prelude accepts a new definition only if a parameter has the type of a struct of the defining module.
   - `error`, `assert` and `try` are built as in Raising and handling errors. `Error` has the line of the error but not the file.
   - The break prompt has `,frames`, `,frame`, `,locals`, `,return`, `,restart` and `,abort`. `,restart N` is built as in Restarting a frame; `,debug` is stage 7. Sessions over `--serve` report the error with its backtrace and do not break.
   - `std.*` modules do not exist yet; importing one says so.
   - A removed `pub` is reported when an importer is next compiled, not at once.
   How stage 4 was built, and what it left for later:
   - In typed code a vector, quaternion or matrix is an LLVM vector of `f32`, and the operators, swizzles, constructors and the common functions (`dot`, `cross`, `length`, `normalize`, `mix`, `clamp`, `reflect`, `refract`, `min`, `max`, `abs`, `sqrt`) are inline. The scalar maths functions are LLVM intrinsics. The rest (`inverse`, `look_at`, `perspective` and so on) are calls whose result type the compiler knows.
   - As an `any`, a vector is a pointer to its floats on the heap, so untyped vector code allocates on every operation. The collector frees it, but code that runs per pixel should be typed. A `var` with no annotation is `any`, so a vector that changes in a loop needs `var c: vec3 = ...`.
   - A top-level `let` or `var` is read as an `any` even when it has a type annotation. Pass the scene to typed functions as a parameter.
   - The `f64` types (`vec3d`, `mat4d`) and the sized scalars (`f32`, `i32`, `u8`) are not built.
   - The transforms return a matrix and take no matrix: `translate(v)`, `rotate(angle, axis)`, `scale(k)`; combine them with `*`. Quaternions come from `quat(x, y, z, w)` and `axis_angle(axis, angle)`.
   - Arrays: literals, `[T](n, value)`, indexing, `len`, `push`, `pop`, `insert`, `remove`, `clear`, `copy`, `reverse`, `map`, `filter`, `fold`, `sum`, `zip`, `enumerate`, `++`, `for`, slices and `sort`. `zip(a, b)` and `enumerate(a)` give arrays of pairs, for `for (i, x) in enumerate(a)`. Not built: `reserve`, `.ptr` and `.bytes`, and the rule that changing an array needs a `var` binding, which waits on the open decision about array mutability.
   - The element type of an array literal is that of its items (ints among floats are floats; other mixtures give `[any]`). Where the compiler does not know the types of the items, the array takes its type from their values when it is made.
   - A range exists only as what a `for` loop goes through. `for` goes through ranges, arrays and maps, not yet strings.
   - Maps are built as in Maps above, with these differences: keys and values are kept as tagged values whatever the map's type; `map`, `filter` and `fold` do not take a map; a struct is hashed by its fields, not by a `hash` of its own; and `m[k]` is an `any` in typed code, or a `Node?` where the values are `Node`s. Taking a key out moves the later ones down, so it costs time in proportion to the size of the map.
   - `image` is in the prelude, not in a `std.image` module: `image(w, h)`, `img[x, y]` (a `vec4`; assigning a `vec3` sets alpha to 1), `.width`, `.height`, and `save(img, path)` for `.png` (compressed) and `.ppm`. Reading an image file and `window` are not built.
   - `v[i] = x` on a vector needs the variable's type to be known, because an array is changed in place and a vector is a value. `v.x = x` works everywhere.
5. **Garbage collector.** A precise collector with pinning, replacing the simple one used in stages 1 to 4. Then the thread library: spawn, channels, locks and the parallel pool.
   How stage 5 was built, and what it left for later:
   - The collector is precise and does not move objects: mark and sweep, with every thread stopped at a safe point (a function entry or a loop back-edge). Allocating never collects; it counts, and asks for a collection at the next safe point once 4 MB has been allocated, or as much as was in use after the last collection if that is more.
   - Roots are the cells of the global names, the root slots of every running function, and pinned objects. A compiled function stores each value that may be on the heap in a slot of its frame record, and the slot keeps it until the function returns or the same expression runs again. So a large value made early in a long-running function stays until that function returns, even if nothing uses it.
   - Because objects do not move, an address stays good while its object is reachable. Pinning is therefore only keeping an object reachable from outside the program; the runtime has it, and the language gets it with `ptr` in stage 6.
   - `gc()` collects at once and gives the number of objects in use. `RHOM_GC_EVERY=3000` in the environment collects each time that many bytes have been allocated, which is how the collector is tested.
   - The cost: the ray tracer is 8% slower than without a collector, and a loop that only allocates is about twice as slow.
   - Threads as built: `spawn(f)` and `join(t)`; `channel()`, `send(ch, v)`, `recv(ch)`; `mutex()` and `lock(m, f)`, which runs `f` while holding the lock; `parallel_for(from, to, f)`; `pmap(array, f)`; `sleep(seconds)`. A thread that waits does not hold up the collector, and Ctrl-C stops it.
   - `parallel_for` and `pmap` start their threads at each call and share the work out in small pieces. A pool that lives between calls, with work stealing, is not built.
   - An error on another thread is not stopped at a break prompt there. It is reported, with the place and the functions of that thread, by the `join`, `parallel_for` or `pmap` that waited for it.
   - Nothing yet stops two threads changing the same thing. A global `var` is shared by all threads, not thread-local with `shared` as designed; `atomic<T>` is not built. Two threads that change the same array or the same captured `var` without a lock can crash the image, not merely give a wrong answer. Writing different pixels of an image, or different elements of an array that does not grow, is safe.
   - What a worker thread prints goes to the terminal, not to the editor session that started the work.
6. **C FFI.** `lib`, `extern fn`, pointers, callbacks through trampolines, then struct-by-value per platform, then `rhom bind`. Ends with: a window driven from the image.
   Stages 1 to 6 are built, except the parts of stage 6 listed here as not built. How it was built:
   - `lib sdl = "SDL3"` opens a library: a path, or a name looked for as `libSDL3.dylib` or `libSDL3.so` in the directories of `RHOM_LIBRARY_PATH`, then where the system looks, then among the macOS frameworks. `extern fn` with no `from` finds the function in the process and everything it has loaded, which includes the C library.
   - An `extern fn` becomes a Rhom function whose body is the C call, so it has typed and generic entries, takes part in `map` and `x.f()`, and reports a wrong argument like any function. The C types are `i8` to `i64`, `u8` to `u64`, `f32`, `f64`, `bool`, `cstr`, `ptr<T>` and `fn(...) -> ...`. An int wider than the C type is cut to it without an error.
   - A pointer is a value of its own kind, `ptr`, shown as `<ptr 0x...>`. The `T` of `ptr<T>` is not checked. Where C wants a pointer it may be given a ptr, `none` for null, or an array, image, vector or matrix, which give the address of their elements. The null pointer equals `none`. In a Rhom function a ptr parameter is written without a type.
   - `x.ptr` and `x.bytes` work on arrays, images, vectors and matrices. A vector or matrix in a typed local is copied to give it an address, so C cannot write into it.
   - Memory for C: `alloc(bytes)`, `free(p)`, `offset(p, bytes)`, and `read_i32(p, i)`, `write_i32(p, i, x)` and the same for `u8`, `i64`, `f32`, `f64` and `ptr`; `read_str(p)` and `read_text(p, bytes)`. An array is packed by its element type, but there are only `[int]` (64-bit) and `[float]` (64-bit) arrays of numbers, so a buffer of `i32` or `f32` is made with `alloc`.
   - A Rhom function given where C wants a function becomes a trampoline compiled for that C signature. The trampoline holds the function value and not a name's cell: to have a redefinition take effect, give a small function that calls the real one by name, as `examples/window.rhom` does. A trampoline and its function are kept for the life of the image.
   - A callback may arrive on a thread that C made; it is entered as an evaluation of its own. This path has not been run.
   - While a thread is inside a C call the collector waits for it, so a C call that blocks for long holds up collections in other threads.
   - A struct whose fields all have C types has a C layout: sizes, offsets and padding as a C compiler gives the same declaration. A field may be `i8` to `i64`, `u8` to `u64`, `f32`, `f64`, `int`, `float`, `bool`, a vector or matrix (its floats), `cstr`, `ptr<T>`, a function type, or another such struct. In Rhom a sized field is an int or a float, and a `ptr`, `cstr` or function field holds any value; the sized types are for fields and `extern fn` only. A value wider than its field is cut to it without an error.
   - A Rhom struct is not kept in that layout. It is packed into it when it goes to C and unpacked into a new value when it comes back, so what C writes into a struct it was given is not seen; for that, give memory from `alloc` and read it with `read_struct`. This is not the design's "fully typed struct = C layout" in memory, which would let `[Vertex]` be handed to C without a copy.
   - `extern fn f(r: Rect) -> Rect` passes and returns by value as the platform's C does: in int registers, in float registers, or through memory (`src/cstruct.rs`, `classify`). ARM64 is run by the tests against C functions built from `tests/structs.c`; the x86-64 rules are written and have never been run. Functions that C calls may take and return structs too.
   - Where C wants a pointer, a struct is packed for the length of the call, and so is an array of structs, one after another. What a field points at (text for a `cstr`, a struct, an array of structs) goes in the same block. The copy is made at every call; `pack(value)` makes it once, as memory that `free` gives back, for a buffer that C keeps or that is passed often.
   - `size_of(Rect)`, `pack(value)`, `read_struct(p, Rect, i)`, `write_struct(p, i, value)`.
   - `pub extern fn` lets other modules call a C function, so a binding is a module: `lib/sdl/sdl.rhom`. Bindings keep C's names.
   - Not built: a vector or matrix passed to C by value outside a struct; an array of fixed length inside a struct (`float m[16]` can be a `mat4`; others cannot be written); unions and bit fields; C functions with a variable number of arguments, such as `printf`; `rhom bind`. On Apple ARM64 an int narrower than 32 bits that is passed on the stack (after eight int arguments) is given four bytes where C expects one or two.
   - On macOS a window must be made and driven on the main thread, which is the one that runs a file's `main`. Evaluations from an editor run on other threads: they may redefine functions, and must not call the window library themselves.
   - The one window library used is SDL3, the same as deck and the ray modeller. `examples/window.rhom` gives SDL the image's own floats as a surface and copies it to the window's surface; no OpenGL. The first version used GLFW and OpenGL, and its key callback is how callbacks from a window library were run; the SDL version reads events with `SDL_PollEvent` and uses no callback. 
   - A window outlives its loop wherever the process does: at the prompt, under `--serve` and from an editor. Two things keep it from being a picture that answers nothing. `sdl.close_window(w)` destroys the window and reads events for a third of a second, because on macOS a destroyed window leaves the screen only when events are read (one read leaves it frozen in its closing animation). And `while_waiting(f)` names one function that the runtime calls about twenty times a second on any thread that waits for the programmer: the terminal prompt and break prompt (which read their lines on another thread once there is such a function), Swank's break loop and its wait between sends on the lent main thread, and the idle loop of `--serve`. `sdl` gives it a function that reads the events on the main thread and closes a window whose close button is pressed; `gpu` gives it one that closes through `gpu.close()`, in the middle of a frame too. An error in the function is dropped.
   - Drawing with the GPU goes through WebGPU: `lib/wgpu/wgpu.rhom` declares all of webgpu.h and wgpu.h of wgpu-native 27 (about 560 constants, 104 structs and 211 functions), and `examples/triangle` draws with it in an SDL3 window. The module is written by `tools/bind_wgpu.py` from the two headers, not by `rhom bind`, which is still not built; every struct's size was compared with C's. A handle is a `ptr<void>`, an enum a `u32`, and `nextInChain` takes any struct. `WGPUStringViewFromC`, `wgpu_view` and `wgpu_text` are the only names in it that the headers do not have: text that C hands to a callback comes with a length and no zero byte, so it is read with `read_text(p, bytes)`.
   - The triangle example has been run on a Mac only, where its surface is made from a Metal layer. It also has the lines that make the surface from a Wayland or an X11 window, taken from SDL's window properties, and the dev shell puts the Vulkan loader on `LD_LIBRARY_PATH` on Linux; none of that has been run. wgpu-native reports a mistake through the error callback, and for some mistakes (an invalid pipeline that reaches `wgpuQueueSubmit`, for one) then ends the process, which Rhom cannot stop.
   - A file's constants (`let` with a written-out value) and `extern fn`s are checked when the file loads and compiled when code first mentions the name, because LLVM takes one to four milliseconds for each: `import wgpu` went from three seconds to under a fifth of one. A name waits only if nothing has mentioned it: no code given to the image before, and no form of its file that runs when the file loads. One that is already defined is defined again at once when its file is reloaded.
   - Triple-quoted text is built, without interpolation, which no string has yet.
   - Named values and defaults for structs are built. A field of a type `T?` without a default has the default `none`, as Swift gives optionals; any other field without a default must be given, so a forgotten value is caught where the struct is made. A default that is written out (`0`, `"mesh"`, `none`) is kept as a value; any other is a function of no arguments that the struct calls. Defining a struct again with the same fields and other defaults keeps the struct, so values made before still belong to it. Every field of the structs in `examples/wgpu.rhom` has a default: nothing (0, `none`), or the WebGPU standard's own where that differs, which `tools/bind_wgpu.py` lists by hand because this version of the header does not give them.
   - Named arguments and defaults for functions are built. A call that names a value or leaves one out is completed when it runs, from the function's definition at that moment, so it costs a lookup that a call with every argument in place does not. A default written inside `fn(...)` without a name is an error.
   - A struct waits to be compiled like a constant or a C function, and a waiting declaration brings with it the ones it mentions. So the types of an `extern fn` are checked when it is first used; only that the C function exists is checked when the file loads.
   - Tested on macOS on ARM64 only.
7. **Live-image depth.** Dependency tracking, struct migration, the resumable debugger and `seal` are built; a background optimisation tier was measured and decided against (Live image, item 7). Macros are built as in Macros, declaration macros included, except `match` on trees.
8. **Bundles for students, Windows included.** Not started; to do when the language is ready to hand out. A student gets one download per system and needs no Nix, Rust or LLVM: `bin/rhom`, the C libraries beside it (SDL3, wgpu-native), and the bundled packages in `lib/rhom`.
   - For every system: `rhom` looks for C libraries in its own `lib` directory as well as in `RHOM_LIBRARY_PATH`, and a build step produces the bundle.
   - For Windows, a native `rhom.exe` and not WSL, since wgpu reaches DirectX 12 directly there:
     - struct passing by the Windows x64 rules (1, 2, 4 or 8 bytes in a register, anything else by pointer);
     - `LoadLibrary` and `GetProcAddress` in place of `dlopen` and `dlsym`, and `SDL3.dll` as the file name;
     - `;` between the directories of `RHOM_PATH` and `RHOM_LIBRARY_PATH`;
     - a console handler for Ctrl-C;
     - the surface from `SDL.window.win32.hwnd` and `WGPUSurfaceSourceWindowsHWND` in the triangle example;
     - a Windows form of the test that compiles a C library.
   - Set up a Windows build job (GitHub Actions) first, so that each piece is compiled and tested on a real Windows machine.
9. **Ahead-of-time compiling.** `rhom build FILE` is built, for `wasm32-wasip1`, and `rhom build --native FILE` for the machine it runs on. How, for wasm first:
   - The build loads the program in an image that *captures* (`Image::capturing`, `src/aot.rs`). Each form is compiled and run by the JIT as always, so macros and definitions work, but its code names what it uses instead of holding addresses: a runtime function by its symbol (`src/rtabi.rs` lists them), and an object the image keeps (a global's cell, a struct, a function's cases, a text) as a number into a table, `rhom_objects`. The bitcode of every form is kept, with the order the forms ran in.
   - `src/frozen.rs` writes down each object in the table (`freeze`). `src/link.rs` links the bitcode into one module with that snapshot as data, optimises it for wasm, and has `wasm-ld` link it with the runtime and wasi-libc.
   - The runtime is this same crate compiled as a static library for wasm (`src/built.rs`: everything but the compiler, the JIT and the image), built by `build.rs` and kept inside `rhom`. `src/start.rs` is its `_start`: make the prelude, make the snapshot's objects again (`thaw`), fill the table, run the forms in order, call `main`, and report an uncaught error as the image does.
   - On wasm32 a `Value` passed to C-ABI Rust is passed by pointer, so the runtime's entries there are shims that take the two words; pointer fields that compiled code reads at fixed offsets are padded to 8 bytes.
   - A `quote` is carried as its text and read again at start.
   - Left for later: C calls (as wasm imports), threads (`spawn` is an error; `parallel_for` and `pmap` run in turn), a browser host for `image` and windows, and a friendly report for a stack that runs out (the wasm trap is shown as it is). Top-level forms run at build time as well as at start. A program is about 2.5 MB, nearly all of it the runtime.
   - For this machine the same pieces are used with three changes. The runtime is the crate without its feature `compiler`, built a second time for the host; the module is compiled for the host's triple with a baseline processor, so the program runs on other machines of the kind; and `cc` links it. The runtime's functions keep their names there (`no_mangle`), and a `Value` is passed in two registers, as the JIT's code passes it.
   - A native program calls C. An `extern fn`'s address is not in the code: the code reads it from the table, and the start of the program opens the libraries (`Snapshot::libs`) and looks each function up, as the image did when the file was loaded. A library is looked for beside the program too, and last where it was at build time.
   - Functions that C calls back need machine code for each C signature, which the image has the JIT make when a function is first given. A built program has no JIT, so the build writes 64 trampolines for each signature the program can give a function for (those of `extern fn` parameters and of struct fields), each of which runs the callback in a slot of its own; giving a function takes the next free slot (`ffi::Pools`). The 65th different function of one signature is an error.
   - Not done for native: the libraries are not copied beside the program, which student bundles (item 8) will want; nothing has been run on Linux or on x86-64; the program is not stripped.

## Open decisions

- [ ] **Name.** Check `rhom` more thoroughly (package registries, trademarks). A first web search found nothing named Rhom, but Rhombus, a macro-extensible language built on Racket, is close in name.
- [ ] **Default float width.** Proposed: `float` is f64 and `vec3` is f32, with `vec3d` for code that wants doubles. The alternative is f32 everywhere.
- [x] **Macros.** A call is marked with `!` after the name (`timed!(...)`, chosen over `@timed(...)` and over no marker, which would make a trailing block ambiguous after `if`), and macros cannot define new syntax.
- [ ] **Dispatch rule.** Proposed: dispatch on all arguments. Dispatch on the first argument only is simpler and faster to resolve at run time.
- [ ] **Saving an image.** Proposed: rebuild from source files. The alternative is a saved memory image as in SBCL, which starts faster but is much harder with LLVM-generated code.
- [ ] **Threads.** The runtime and library split is settled (see Threads). Still to confirm: a global var is thread-local unless declared shared.
- [ ] **Compiler language.** Proposed: Rust with LLVM. Self-hosting is a later question.
- [ ] **Array mutability.** Proposed: arrays are references, and mutation needs a `var` binding or a `var` parameter. The alternative is value semantics with copy-on-write.
- [ ] **REPL wire format.** Proposed: scm's protocol unchanged, with Rhom source in `:code`, so the existing Emacs and `edit` clients can be reused. The alternative is a Rhom-syntax or JSON protocol.
- [ ] **Restarts.** Not designed beyond the break REPL's `,return`, `,restart` and `,abort`: whether code can offer named restarts, as in Common Lisp's condition system.
- [ ] **Image tools.** Not designed: go to definition, who-calls, `trace`, and an inspector for values.
- [ ] **Packages.** Not designed: how a project names external dependencies, where they are fetched from, and how versions are pinned.
