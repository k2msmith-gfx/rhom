# 7. Methods and operators

Rhom has no classes. What it has in their place is one idea: a function may
have several definitions, and a call takes the one that fits its arguments.
Methods, operators for your own types and indexing with `[ ]` are all that
one idea.

In this chapter you build a complex number type with its own `+` and `*`,
and use it to draw the Mandelbrot set and four Julia sets. The same pictures
come back in chapter 8, where they get fast, and in chapter 12, where they
use every core.

The programs are in `examples/book/07-methods`.

## One name, several definitions

Write `fn` with the same name more than once, with parameters that differ in
number or in type, and you have one function with several definitions
(`describe.rhom`):

```
fn describe(x) { "something" }
fn describe(x: int) { "an int" }
fn describe(x: float) { "a float" }
fn describe(x: str) { "text" }
fn describe(x, y) { "two things" }
fn describe(x: int, y: int) { "two ints" }

fn main() {
    print(describe(7))
    print(describe(7.5))
    print(describe("seven"))
    print(describe([7]))
    print(describe(7, 8))
    print(describe(7, "eight"))
    print(signature(describe))
}
```

```
an int
a float
text
something
two ints
two things
fn describe(x)
fn describe(x: int)
fn describe(x: float)
fn describe(x: str)
fn describe(x, y)
fn describe(x: int, y: int)
```

A call first leaves out every definition that cannot take its arguments:
the wrong number of them, or a type that does not fit. Of those that are
left, the most specific one runs. A parameter with a type is more specific
than one without, so `describe(7, 8)` takes the last definition although
`describe(x, y)` fits it too.

![How a call picks a definition](figures/07-dispatch.svg)

`signature(describe)`, or `,sig describe` at the prompt, lists what a
function has.

Three things can go wrong, and each has its own message. Nothing fits:

```
main> fn half(x: int) { x / 2 }
half
main> fn half(x: float) { x / 2 }
half
main> half(7)
3
main> half(7.0)
3.5
main> half("seven")
error: no definition of `half` takes (a str)
  at <repl>:1:1
  1 | half("seven")
    | ^
  note: `half` has these definitions: `fn half(x: int)`, `fn half(x: float)`
```

Two fit, and neither says more than the other:

```
main> fn pick(a: int, b) { "int first" }
pick
main> fn pick(a, b: int) { "int second" }
pick
main> pick(1, 1)
error: two definitions of `pick` fit (an int, an int) equally well: `fn pick(a: int, b)` and `fn pick(a, b: int)`
  at <repl>:1:1
  1 | pick(1, 1)
    | ^
  hint: add a definition whose parameters have exactly these types
```

The third is the one you meet while working: you meant to change a
definition and added one instead. The rule is that a definition with the
same parameter types as one that exists takes its place, and any other
combination adds a case:

```
main> fn half(x: int) { x >> 1 }
half
main> ,sig half
fn half(x: int)
fn half(x: float)
```

There are still two. Had you typed `fn half(x)`, there would be three.

> **Coming from Python:** this is `functools.singledispatch`, on every
> argument and built in. **Coming from C++ or Java:** it looks like
> overloading, but the choice is made from the values the call has when it
> runs, not from the types the compiler saw. `describe(x)` for an `x` with
> no type still finds `describe(x: int)` when `x` holds 7.

A function whose parameters have defaults (chapter 3) has one definition
only. Several definitions and named arguments do not mix.

## Dispatch on every argument

In a language with classes, `a.overlap(b)` chooses its code from `a` alone,
and what to do about `b` is your problem. Here every argument counts
(`shapes.rhom`):

```
enum Shape {
    Circle(r: float)
    Rect(w: float, h: float)
}

// One definition for each kind, in place of one function with a `match`.
fn area(c: Circle) -> float { PI * c.r * c.r }
fn area(r: Rect) -> float { r.w * r.h }

// Which test to use depends on both shapes.
fn overlap(a: Circle, b: Circle) { "compare the distance with the two radii" }
fn overlap(a: Circle, b: Rect) { "clamp the centre to the rect" }
fn overlap(a: Rect, b: Circle) { overlap(b, a) }
fn overlap(a: Rect, b: Rect) { "compare the edges" }

fn main() {
    let shapes = [Circle(1), Rect(2, 3)]
    for s in shapes {
        print("{s} has area {s.area():.2}")
    }
    for a in shapes {
        for b in shapes {
            print("{a} and {b}: {overlap(a, b)}")
        }
    }
}
```

```
Circle(1.0) has area 3.14
Rect(2.0, 3.0) has area 6.00
Circle(1.0) and Circle(1.0): compare the distance with the two radii
Circle(1.0) and Rect(2.0, 3.0): clamp the centre to the rect
Rect(2.0, 3.0) and Circle(1.0): clamp the centre to the rect
Rect(2.0, 3.0) and Rect(2.0, 3.0): compare the edges
```

Each kind of an enum is a type, so a definition can ask for a `Circle`.
The array holds both kinds, and each call finds its definition as it runs.

Chapter 6 wrote `draw` and `eval` each as one function with a `match`.
Which is better?
A `match` keeps every case in one place, and the compiler tells you when
you leave a kind out. Separate definitions can be added from anywhere,
another file included, without touching the ones that are there. Use
`match` when the list of kinds is closed and yours; use definitions when
others will add to it.

One limit to know: a definition for the enum itself and one for a kind of
it, `fn label(s: Shape)` beside `fn label(c: Circle)`, are not ranked. A
call with a `Circle` reports that both fit equally well. Give every kind
its own definition, or write one definition with a `match`.

## The dot is only a way to write a call

You have written `c.disc(...)` since chapter 5. It means `disc(c, ...)`,
and nothing more: `x.f(y)` is `f(x, y)`. So any function is a method of its first
argument, your own types or not:

```
main> fn shout(s: str) { s.upper() ++ "!" }
shout
main> "hello".shout()
"HELLO!"
main> shout("hello")
"HELLO!"
```

There is one exception that makes callbacks pleasant. If no function of
that name exists and the value has a field of that name, the dot calls the
function that the field holds:

```
main> struct Button { label: str, on_click }
Button
main> let b = Button("ok", fn(n) { "clicked {n} times" })
main> b.on_click(3)
"clicked 3 times"
```

## Operators are functions

`a + b` is a call of the function `+`. It has definitions for ints, floats
and vectors, and for a new type it has none yet:

```
main> struct Complex { re: float, im: float }
Complex
main> let a = Complex(1, 2)
main> a + a
error: `+` is not defined for two Complexs
  at <repl>:1:3
  1 | a + a
    |   ^
  hint: an operator is a function, so you can define it for your type: `fn +(a: Complex, b: Complex) { ... }`
main> fn +(a: Complex, b: Complex) -> Complex { Complex(a.re + b.re, a.im + b.im) }
+
main> a + a
Complex(2.0, 4.0)
```

A complex number is a pair of floats, `re` and `im`, written `re + im·i`,
where `i * i` is -1. Adding two adds their parts. Multiplying follows from
multiplying out the brackets. That is all the mathematics this chapter
needs; `complex.rhom` has the rest:

```
struct Complex { re: float, im: float }

fn +(a: Complex, b: Complex) -> Complex { Complex(a.re + b.re, a.im + b.im) }
fn -(a: Complex, b: Complex) -> Complex { Complex(a.re - b.re, a.im - b.im) }
fn -(a: Complex) -> Complex { Complex(-a.re, -a.im) }

fn *(a: Complex, b: Complex) -> Complex {
    Complex(a.re * b.re - a.im * b.im, a.re * b.im + a.im * b.re)
}

// A second `*`: a complex number times a plain one.
fn *(a: Complex, k: float) -> Complex { Complex(a.re * k, a.im * k) }

fn ==(a: Complex, b: Complex) -> bool { a.re == b.re && a.im == b.im }
```

Notice what is ordinary here. `-` has two definitions for `Complex`, one
with two parameters and one with one: subtraction and negation. `*` has two
that differ in the type of the second parameter. It is the same dispatch as
`describe`.

An operator definition belongs to the whole program. Once the file that
holds it is loaded, `a + b` works for two `Complex` values in every module,
with nothing to import.

### Joining a built-in function

`length` is built in, for vectors. A definition for your own type is a new
case of it, and the old ones go on working. `str` is built in too, and it
is the function that `"{z}"` calls to put a value into text:

```
fn length(a: Complex) -> float { sqrt(a.re * a.re + a.im * a.im) }

fn str(a: Complex) -> str {
    if a.im < 0 { "{a.re} - {-a.im}i" } else { "{a.re} + {a.im}i" }
}

fn main() {
    let a = Complex(1, 2)
    let b = Complex(3, -1)
    print("a      = {a}")
    print("b      = {b}")
    print("a + b  = {a + b}")
    print("a - b  = {a - b}")
    print("a * b  = {a * b}")
    print("a * 2  = {a * 2}")
    print("-a     = {-a}")
    print("|a|    = {length(a):.4}, or {a.length():.4}")
    print("a == a is {a == a}, a == b is {a == b}")

    // i * i is -1.
    let i = Complex(0, 1)
    print("i * i  = {i * i}")

    // The built-in length still works on what it worked on before.
    print(length(vec2(3, 4)))
    print(a)
}
```

```
a      = 1.0 + 2.0i
b      = 3.0 - 1.0i
a + b  = 4.0 + 1.0i
a - b  = -2.0 + 3.0i
a * b  = 5.0 + 5.0i
a * 2  = 2.0 + 4.0i
-a     = -1.0 - 2.0i
|a|    = 2.2361, or 2.2361
a == a is true, a == b is false
i * i  = -1.0 + 0.0i
5.0
Complex(1.0, 2.0)
```

Two details in that output:

- `a * 2` found `*(a: Complex, k: float)` although 2 is an int. An int
  given where a float is declared is converted. It is the only conversion
  Rhom makes for you.
- The last line is `print(a)`, and it does not use your `str`. `print` and
  the prompt show a value in the form you could type back in,
  `Complex(1.0, 2.0)`. Text made with `"{a}"` or `str(a)` uses your
  definition.

A definition joins a built-in only when one of its parameters is a type of
your own. `fn length(x) { ... }` with no such type would be a new function
of your module that hides the built-in there.

## Indexing is a function too

`g[x, y]` calls the function `[]`, and `g[x, y] = v` calls `[]=`. Define
them for a struct and it can be indexed. Here is a grid of ints, kept row
after row in one array (`grid.rhom`):

```
struct Grid { width: int, height: int, cells: [int] }

fn grid(width: int, height: int) -> Grid {
    Grid(width, height, [int](width * height, 0))
}

// `g[x, y]` calls the first of these, and `g[x, y] = v` the second.
fn [](g: Grid, x: int, y: int) -> int { g.cells[y * g.width + x] }
fn []=(g: Grid, x: int, y: int, v: int) { g.cells[y * g.width + x] = v }

// A second case of `[]`: one index gives a whole row.
fn [](g: Grid, y: int) -> [int] { g.cells[y * g.width..(y + 1) * g.width] }
```

`[]` with two ints and `[]` with one are two definitions, as before. The
second uses a slice, which is a new array.

## The Mandelbrot set

Take a complex number `c`. Start with `z` at 0 and repeat `z = z * z + c`.
For some `c` the value of `z` stays small for ever; for the rest it grows
without end, and once it is further than 2 from 0 it never comes back. The
Mandelbrot set is the `c` for which `z` stays. A program cannot wait for
ever, so it gives up after `limit` turns and counts how many it took:

```
/// How many turns of z = z * z + c it takes z to leave the circle of
/// radius 2, up to `limit`.
fn escape(c, limit) {
    var z = Complex(0, 0)
    var n = 0
    while n < limit && length(z) <= 2 {
        z = z * z + c
        n += 1
    }
    n
}
```

The line in the middle is the formula as a mathematician writes it. That is
what the operators were for.

A grid of 64 by 24 counts is enough to see the set in a terminal. The rest
of `grid.rhom`:

```
fn main() {
    var counts = grid(64, 24)
    for y in 0..counts.height {
        for x in 0..counts.width {
            let c = Complex(-2.2 + 3.2 * x / counts.width, -1.2 + 2.4 * y / counts.height)
            counts[x, y] = escape(c, 30)
        }
    }

    let shades = " .:-=+*#%@"
    for y in 0..counts.height {
        var line = ""
        for n in counts[y] {
            line ++= if n == 30 { " " } else { shades[n % 10] }
        }
        print(line)
    }
    print("the middle cell took {counts[32, 12]} turns")
}
```

```
............::::::::::-------------------------:::::::::::::::::
...........:::::::----------------=====+@%++===----:::::::::::::
..........:::::----------------======++*#.@. +====----::::::::::
.........:::----------------=======+++*%@ =.%*++====-----:::::::
........::----------------=======++**#%=    %%*++++==------:::::
.......::--------------======++*#%%%%@ =    - @%***%+==-----::::
......::-------------====++++**#:  **           :=+*++=------:::
......:-----------==+++++++***%=:                   #*+=------::
.....:-------===++#:#########%.                    #@@+==------:
.....---======+++*# * :- -.@@.=                     +%*==-------
.....-======++++*#%.%       +*                       #+===------
.....=====****#%:-=:                                %*+===------
....                                              :%#*+===------
.....=====****#%:-=:                                %*+===------
.....-======++++*#%.%       +*                       #+===------
.....---======+++*# * :- -.@@.=                     +%*==-------
.....:-------===++#:#########%.                    #@@+==------:
......:-----------==+++++++***%=:                   #*+=------::
......::-------------====++++**#:  **           :=+*++=------:::
.......::--------------======++*#%%%%@ =    - @%***%+==-----::::
........::----------------=======++**#%=    %%*++++==------:::::
.........:::----------------=======+++*%@ =.%*++====-----:::::::
..........:::::----------------======++*#.@. +====----::::::::::
...........:::::::----------------=====+@%++===----:::::::::::::
the middle cell took 30 turns
```

The blank middle is the set: the cells that were still inside after 30
turns. Around it, each character says how quickly a cell left.

### From characters to pixels

For a real picture, each pixel needs the complex number it stands for. A
`View` says which part of the plane the picture shows, by its centre and
its width, and `point` is the function from a pixel to its number
(`mandelbrot.rhom`):

```
/// The part of the complex plane that a picture shows.
struct View { centre: Complex, width: float }

/// The complex number at the middle of pixel (x, y) of an image.
fn point(v: View, img, x, y) {
    let scale = v.width / img.width
    Complex(v.centre.re + (x + 0.5 - img.width / 2.0) * scale,
            v.centre.im + (y + 0.5 - img.height / 2.0) * scale)
}
```

![Pixels on the left, the complex plane on the right](figures/07-plane.svg)

`scale` is the width of one pixel in the plane. The same scale is used
down as across, so the picture is not stretched whatever its shape. The
`0.5` takes the middle of the pixel and not its corner.

Colour comes from the count. A cosine for each of red, green and blue,
each a little out of step with the others, gives a smooth run of colours
from one number:

```
/// A colour for t from 0 to 1: dark blue, through white, to orange.
fn palette(t) {
    let phase = vec3(0.0, 0.10, 0.20)
    vec3(0.5, 0.5, 0.5) + vec3(0.5, 0.5, 0.5) * cos((phase + vec3(t, t, t) + vec3(0.5, 0.5, 0.5)) * TAU)
}

fn draw(img, view, limit) {
    for y in 0..img.height {
        for x in 0..img.width {
            let n = escape(view.point(img, x, y), limit)
            img[x, y] = if n == limit {
                vec3(0, 0, 0)
            } else {
                palette(sqrt(float(n) / limit))
            }
        }
    }
}

fn main() {
    let img = image(480, 320)
    let start = clock()
    draw(img, View(Complex(-0.75, 0), 3.6), 100)
    print("drawn in {clock() - start:.2} s")
    img.save("mandelbrot.png")
}
```

```
drawn in 0.66 s
```

![The Mandelbrot set](images/07-mandelbrot.png)

`cos` of a `vec3` is the cosine of each part, as in a shader. The `sqrt`
spreads out the low counts, where most of the picture is.

> **Coming from C:** `float(n) / limit` and not `n / limit`. Both are ints,
> and an int divided by an int is an int, so every count under the limit
> would give 0 and the picture would be one flat colour. This chapter's
> first version did exactly that.

Two thirds of a second is slow for 153,600 pixels: a zoom into the set
needs ten or a hundred times the turns. Nothing in `escape` or `draw` has a
type, so every `+` and `*` there is looked up as it runs. Chapter 8 is
about that, and takes this program to about a hundredth of a second. For
now it is correct, which comes first.

## Julia sets

The Mandelbrot set starts `z` at 0 and gives each pixel its own `c`. Turn
it round: fix one `c` for the whole picture and let each pixel be the
starting `z`. That is a Julia set, and every `c` has one.

So `escape` gets a second definition, with the starting point as a
parameter, and the old one becomes a call of it (`julia.rhom`):

```
/// Turns of z = z * z + c until z is further than 8 from 0, starting from
/// `z`. The result is a float: the last part says how far past 8 it went,
/// which is what takes the bands out of the colours. `limit` if it stays.
fn escape(z: Complex, c: Complex, limit: int) -> float {
    var z = z
    var n = 0
    while n < limit && length(z) <= 8 {
        z = z * z + c
        n += 1
    }
    if n == limit { return float(limit) }
    n + 1 - log(log(length(z))) / log(2)
}

/// With one number, the Mandelbrot set's count for it: z starts at 0.
fn escape(c: Complex, limit: int) -> float { escape(Complex(0, 0), c, limit) }
```

Two more changes are in there. A parameter cannot be assigned to, so
`var z = z` makes a variable of the same name to change. And the count is
now a float. A whole count gives bands, as in the picture above; the
correction in the last line, which measures how far past the circle `z`
had gone when it was caught, fills in between them. It needs a wider
circle to work well, so the test is against 8.

`draw` changes too. It no longer knows what it draws: it takes a function
from a point to a count, and a rectangle of the image to fill, so one image
can hold several pictures.

```
fn colour(count, limit) {
    if count >= limit { vec3(0, 0, 0) } else { palette(sqrt(count / limit)) }
}

/// Draw into the part of `img` that starts at (left, top) and is w by h.
/// `count` is a function from a Complex to its escape count.
fn draw(img, left, top, w, h, view, limit, count) {
    for y in 0..h {
        for x in 0..w {
            img[left + x, top + y] = colour(count(view.point(w, h, x, y)), limit)
        }
    }
}

fn main() {
    let img = image(480, 320)
    let limit = 200
    let view = View(Complex(0, 0), 3.2)
    let seeds = [Complex(-0.8, 0.156), Complex(0.285, 0.01),
                 Complex(-0.4, 0.6), Complex(-0.7269, 0.1889)]
    let start = clock()
    for i in 0..4 {
        let c = seeds[i]
        draw(img, i % 2 * 240, i / 2 * 160, 240, 160, view, limit,
             fn(z) { escape(z, c, limit) })
    }
    print("four Julia sets in {clock() - start:.2} s")
    img.save("julia.png")

    // The same `draw` makes the Mandelbrot set: only the function differs.
    let whole = image(480, 320)
    draw(whole, 0, 0, 480, 320, View(Complex(-0.75, 0), 3.6), limit,
         fn(c) { escape(c, limit) })
    whole.save("mandelbrot_smooth.png")
}
```

```
four Julia sets in 0.50 s
```

![Four Julia sets](images/07-julia.png)

Each closure holds the `c` of its own turn of the loop, as chapter 3
showed. The two calls of `escape` inside the closures have three arguments
and two, so they reach different definitions.

And the Mandelbrot set again, through the same `draw`, without its bands:

![The Mandelbrot set, coloured smoothly](images/07-mandelbrot-smooth.png)

The four numbers in `seeds` were not chosen at random. Each is a point near
the edge of the Mandelbrot set, and that is where the interesting Julia
sets are: a `c` well inside gives a blob, and one well outside gives dust.

## What you have

- A function may have several definitions, told apart by the number and
  types of their parameters. A call takes the most specific that fits, and
  it looks at every argument.
- A definition with the same parameter types as an old one replaces it;
  any other adds a case. `,sig name` shows what there is.
- `x.f(y)` is `f(x, y)`.
- `+ - * / == <` and the rest are functions, and so are `[]` and `[]=`.
  Defining one for your type is an ordinary `fn`.
- A definition with a parameter of your own type joins a built-in function
  such as `length` or `str`.

## Try it

1. Add `/` to `complex.rhom`. To divide by `b`, multiply by its conjugate
   `Complex(b.re, -b.im)` and divide both parts by `b.re * b.re + b.im * b.im`.
   Check it: `(a * b) / b` should print as `a`.
2. Give `Grid` a third case of `[]` that takes a `vec2` and reads the cell
   under it, so that `counts[vec2(3.7, 2.2)]` is `counts[3, 2]`. `int(x)`
   drops the part after the point.
3. In `mandelbrot.rhom`, change the `View` to
   `View(Complex(-0.7453, 0.1127), 0.01)` and the limit to 500. You are
   now 360 times closer in. What happens to the time, and why?
4. Change the formula in `julia.rhom` to `z * z * z + c`. How many arms do
   the pictures have now? You will want the seeds nearer to 0.
5. Add a definition `fn overlap(a, b)` to `shapes.rhom` that reports an
   `error` naming the two values, and call `overlap(Circle(1), 5)`.

Next: the same picture, fifty times faster, in
[chapter 8, Types for speed](08-types.md).
