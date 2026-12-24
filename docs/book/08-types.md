# 8. Types for speed

Until now you have written types on struct fields and on the parameters
that pick a definition, and almost nowhere else. Rhom has let you. This
chapter is about what a type costs and what it buys.

You take the Mandelbrot program from chapter 7 and make it fifty times
faster in four steps, measuring after each one. The numbers are from one
machine, an Apple M4 Pro; yours will differ, but the shape will not.

The programs are in `examples/book/08-types`.

## Two kinds of code in one language

A value with no declared type is an `any`. It carries a tag that says what
it is, an int or a str or a `Complex`, and every operation on it reads the
tag first. That is how `fn add(a, b) { a + b }` can add ints, floats and
vectors (`types.rhom`):

```
// No types: this works on anything that has a `+`.
fn add(a, b) { a + b }

// Types: ints only, and the `+` is one machine instruction.
fn add_ints(a: int, b: int) -> int { a + b }
```

```
main> add(1, 2)
3
main> add(1.5, 2)
3.5
main> add(vec2(1, 2), vec2(3, 4))
vec2(4.0, 6.0)
main> add_ints(1, 2)
3
```

Both are compiled to machine code. The difference is what the machine code
has to do:

![A tagged value and an untagged one](figures/08-boxed.svg)

Three rules cover nearly everything.

**A type is checked, not trusted.** When code that has no types calls a
function that has them, each argument's tag is checked on the way in. A
wrong type is an error with a position and a hint. It is never a crash or a
wrong answer:

```
main> add_ints(1, "2")
error: argument 2 of `add_ints` must be an int, but this is a str
  at <repl>:1:13
  1 | add_ints(1, "2")
    |             ^
  hint: to read a number from text use `int(...)` or `float(...)`
```

**Inside, nothing is checked.** Past that door, `a` and `b` are plain
machine ints. No tags, no lookups, no memory taken.

**Typed code can be called from anywhere.** You do not have to type a whole
program, or a whole file. Put types on the function where the time goes and
leave the rest alone.

> **Coming from Python:** these are not hints for a separate tool. They
> change the code that is compiled, and a call that breaks one is stopped.
> **Coming from C or Rust:** a type is never needed to make a program
> compile. Leave them all out and the program still runs, only slower.

## What the compiler works out for itself

You rarely need a type on a local variable. A `let` takes the type of its
value, so in a typed function `let scale = v.width / img.width` is a float
with nothing written.

A local `var` does the same, and then keeps that type:

```
main> fn count() {
....>     var i = 0
....>     i = "zero"
....> }
error: `i` must be an int, but this is a str
  at <repl>:3:9
  3 |     i = "zero"
    |         ^
  hint: `i` is an int because its first value, on line 2, is one; declare `var i: any = ...` if it is to hold any value
```

This is why loops with counters are quick even in code you never typed:
`var n = 0` is a machine int from its first line. The one that catches
people is a total that starts as a whole number:

```
main> fn mean() {
....>     var sum = 0
....>     sum = 2.5
....>     sum
....> }
error: `sum` must be an int, but this is a float
  at <repl>:3:11
  3 |     sum = 2.5
    |           ^
  hint: `sum` is an int because its first value, on line 2, is one; start it as a float, as in `var sum = 0.0`, or declare `var sum: any = ...` if it is to hold any value
```

Notice when that error came: when the function was defined, before any of
it ran. Where the compiler knows both types and no definition fits, it says
so at once:

```
main> fn label(count: int) { count + " rays" }
error: `+` is not defined for an int and a str
  at <repl>:1:30
  1 | fn label(count: int) { count + " rays" }
    |                              ^
  hint: to join text use `++`, and turn the other value into text with `str(...)`
```

Without the `: int`, the same mistake would wait until a call reached that
line. So types find mistakes earlier, too. That is the second thing they
buy.

## Numbers

There are two everyday number types. An `int` is 64 bits and a `float` is
a 64-bit float.

**One conversion is made for you.** An int given where a float is declared
becomes a float, so `area(2)` works for `fn area(r: float)`. Nothing else
converts, and a float never turns into an int by itself:

```
main> add_ints(1, 2.5)
error: argument 2 of `add_ints` must be an int, but this is a float
  at <repl>:1:13
  1 | add_ints(1, 2.5)
    |             ^
  hint: a float is not turned into an int automatically; `int(...)` drops the part after the point
```

**An int that does not fit is an error.** In C the sum below would wrap
round to a large negative number and the program would carry on with it:

```
main> 9223372036854775807 + 1
error: 9223372036854775807 + 1 does not fit in an int
  at <repl>:1:21
  1 | 9223372036854775807 + 1
    |                     ^
  hint: an int holds whole numbers from -9223372036854775808 to 9223372036854775807; for bigger numbers use floats, as in `float(a) * b`
```

The check is there in typed code as well. It costs about a tenth in a loop
that does nothing but add ints.

**The sized types are for C.** `i8` to `i64`, `u8` to `u64`, `f32` and
`f64` say how a number is stored, and they are written on the fields of a
struct or in an `extern fn`, where the layout has to match what a C library
expects (chapter 13). A local or a parameter is an `int` or a `float`:

```
main> let n: i32 = 5
error: `i32` is a type for an `extern fn` or a field of a struct only
  at <repl>:1:1
  1 | let n: i32 = 5
    | ^
  hint: here write `int`: Rhom has one kind of int, and `i32` says how C stores it
```

The vector types are the exception worth knowing: the parts of a `vec2`,
`vec3` or `vec4` are 32-bit floats, as a graphics card wants them.

```
main> let v = vec3(0.1, 0.2, 0.3)
main> v.x
0.10000000149011612
```

That is seven good digits, not sixteen. It matters at the end of this
chapter.

## Arrays, optionals and functions

An array has a type for its elements. `[1.0, 2.0]` is a `[float]`: floats
side by side, eight bytes each and nothing else. `[1, "two"]` is an
`[any]`: tagged values, which can be mixed. A literal takes its type from
what is in it, and `[float](n, 0.0)` makes one of a given length.

```
main> var xs = [1.0, 2.0]
main> xs.push(3)
main> xs
[1.0, 2.0, 3.0]
main> xs.push("four")
error: an element of a [float] array must be a float, but this is a str
  at <repl>:1:3
  1 | xs.push("four")
    |   ^
  hint: this array holds only float values; an array made with `[any]()` can hold values of any type
```

A typed loop over a typed array is as fast as the same loop in C. The
check at the door is on the array's type, not on each element:

```
fn total(xs: [float]) -> float {
    var sum = 0.0
    for x in xs { sum += x }
    sum
}
```

```
main> total([1.5, 2.5])
4.0
main> total([1, 2, 3])
error: argument 1 of `total` must be a [float] array, but this is an [int] array
  at <repl>:1:7
  1 | total([1, 2, 3])
    |       ^
  hint: the two arrays hold different types of element
```

The conversion from int to float is for one number. An array of ints is
not an array of floats: write `[1.0, 2.0, 3.0]`.

`[vec3]` is the type to remember for graphics: twelve bytes for each
vector, in a row, ready to hand to a graphics card or to index a million
times a second. You use one below.

Any type can have a `?` after it. An `int?` is an int or `none`, which is
the honest result type for a search:

```
fn find(xs: [int], wanted: int) -> int? {
    for i in 0..xs.len {
        if xs[i] == wanted { return i }
    }
    none
}
```

And a function has a type, which says what it takes and gives. The call
`f(f(x))` is checked against it:

```
fn twice(f: fn(int) -> int, x: int) -> int { f(f(x)) }
```

```
main> twice(fn(x) { x * 3 }, 2)
18
main> twice(fn(x) { "no" }, 2)
error: the result of a `fn(int) -> int` must be an int, but this is a str
  at <repl>:1:48
  1 | fn twice(f: fn(int) -> int, x: int) -> int { f(f(x)) }
    |                                                ^
  hint: to read a number from text use `int(...)` or `float(...)`
```

The rest of `types.rhom` uses all of these:

```
fn main() {
    print(add(1, 2), add(1.5, 2), add(vec2(1, 2), vec2(3, 4)))
    print(add_ints(1, 2))
    print(area(2))

    var heights = [float](4, 0.0)
    heights[1] = 7
    heights.push(2.5)
    print(heights, total(heights))

    let primes = [2, 3, 5, 7, 11]
    print(find(primes, 7), find(primes, 8))
    match find(primes, 11) {
        none => print("11 is not there")
        i => print("11 is at {i}")
    }

    print(twice(fn(x) { x * 3 }, 2))
}
```

```
3 3.5 vec2(4.0, 6.0)
3
12.566370614359172
[0.0, 7.0, 0.0, 0.0, 2.5] 9.5
3 none
11 is at 4
18
```

## Measuring

Two tools. In a program, `clock()` is the seconds since it started, so a
time is one `clock()` taken from another. At the prompt, `,time` runs an
expression and says how long it ran:

```
main> ,load examples/book/08-types/mandel4.rhom
View
escape
palette
colours
draw
main
main> ,time escape(0.25 + 0.0000000001, 0.0, 100000000)
314157
1.443 ms (and 8.0 ms to compile and print)
```

The first number is the run alone. The line you typed has to be compiled
before it runs, which takes a few milliseconds whatever it calls, so that
is kept apart: `escape` itself is the same machine code whether the prompt
calls it or `main` does.

Three habits make the numbers worth having:

- **Run it more than once and take the shortest.** Other programs on the
  machine can only make a run slower, so the shortest is the nearest to
  the truth. Every time in this chapter is the shortest of seven.
- **Time the work and nothing else.** Compiling, printing and writing a
  file all take time that is not the loop's. `,time` leaves out the
  compiling and printing of the line; in a program, put the two `clock()`
  calls close around the work.
- **Check the answer has not changed.** A fast program that draws the
  wrong picture is no use. Each step below writes a picture, and they are
  compared.

## Step 1: where chapter 7 left it

`mandel1.rhom` is chapter 7's `mandelbrot.rhom`. Its operators are typed,
because that is how `+` knows it is for a `Complex`, and nothing else is:

```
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

```
drawn in 0.656 s
```

In that loop `c` is an `any`. So `z * z + c` asks, on every turn, what `z`
and `c` are and which `*` and `+` are for them.

## Step 2: types on every function

`mandel2.rhom` changes only the first lines of four functions:

```
fn point(v: View, img: image, x: int, y: int) -> Complex {
```
```
fn escape(c: Complex, limit: int) -> int {
```
```
fn palette(t: float) -> vec3 {
```
```
fn draw(img: image, view: View, limit: int) {
```

```
drawn in 0.363 s
```

Nearly twice as fast, for a minute's typing, and the picture is the same
to the last byte. The lookups are gone: the compiler now knows which `*`
is meant and calls it directly.

But it is only twice, and the reason is the struct. A `Complex` value
lives on the heap, in memory the garbage collector looks after. `z * z`
makes a new one, and `+ c` another: two objects for each turn of a loop
that turns three and a half million times for this picture. The types
took away the questions, and the loop is still making seven million small
objects.

## Step 3: two floats

A complex number is two floats, so keep two floats. `mandel3.rhom` writes
the multiplication out by hand:

```
/// Turns of z = z * z + c until z leaves the circle of radius 2, for
/// c = cr + ci·i. `zr * zr + zi * zi <= 4` is `length(z) <= 2` without
/// the square root.
fn escape(cr: float, ci: float, limit: int) -> int {
    var zr = 0.0
    var zi = 0.0
    var n = 0
    while n < limit && zr * zr + zi * zi <= 4.0 {
        let next = zr * zr - zi * zi + cr
        zi = 2.0 * zr * zi + ci
        zr = next
        n += 1
    }
    n
}
```

`View` becomes three floats, and `draw` works out `cr` and `ci` itself.
The imaginary part is the same along a row, so it moves out of the inner
loop:

```
struct View { re: float, im: float, width: float }

fn draw(img: image, view: View, limit: int) {
    let scale = view.width / img.width
    for y in 0..img.height {
        let ci = view.im + (y + 0.5 - img.height / 2.0) * scale
        for x in 0..img.width {
            let cr = view.re + (x + 0.5 - img.width / 2.0) * scale
            let n = escape(cr, ci, limit)
            img[x, y] = if n == limit {
                vec3(0, 0, 0)
            } else {
                palette(sqrt(float(n) / limit))
            }
        }
    }
}
```

```
drawn in 0.050 s
```

Seven times faster again, and thirteen times faster than step 1. The whole
of `escape` now runs in the processor's registers: five floats, two ints,
and no memory touched at all.

Something was lost. `z = z * z + c` read like the mathematics, and the
three lines that replace it do not. That is a real price, and it is why
this step comes third and not first. You pay it in the one loop that needs
it. Everywhere else, the `Complex` of chapter 7 is still the better code.

## Step 4: measure the parts

Fifty milliseconds. Is `escape` now the whole cost? Do not guess.
`parts.rhom` times the two halves of the inner loop apart, each over as
many calls as the picture has pixels:

```
fn counting(w: int, h: int) -> int {
    var total = 0
    for y in 0..h {
        for x in 0..w {
            total += escape(-2.55 + (x + 0.5) * 0.0075, -1.2 + (y + 0.5) * 0.0075, 100)
        }
    }
    total
}

fn colouring(w: int, h: int) -> float {
    var total = 0.0
    for y in 0..h {
        for x in 0..w {
            total += palette(float(x) / w).x
        }
    }
    total
}

/// The shortest of five runs of `work`, in seconds. The shortest is the
/// one that the rest of the machine disturbed least.
fn best(work: fn()) -> float {
    var least = 1000.0
    for turn in 0..5 {
        let start = clock()
        work()
        least = min(least, clock() - start)
    }
    least
}

fn main() {
    let counts = best(fn() { counting(480, 320) })
    let colours = best(fn() { colouring(480, 320) })
    print("counting:  {counts * 1000:.1} ms")
    print("colouring: {colours * 1000:.1} ms")
}
```

```
counting:  13.2 ms
colouring: 45.1 ms
```

The colours cost three times what the set does. Three and a half million
turns of the loop take 13 ms, and 153,600 calls of `palette`, with a
cosine of a vector in each, take 45. Nobody would have guessed that from
reading the program, which is the point of measuring.

The cure is not to make `palette` faster. It is to call it less. A count
is a whole number from 0 to `limit`, so there are only `limit + 1` colours
in the whole picture. Work them out once (`mandel4.rhom`):

```
/// The colour of every count from 0 to `limit`: a [vec3] is packed, twelve
/// bytes for each colour and nothing else. The last one, for a point that
/// never left, stays black.
fn colours(limit: int) -> [vec3] {
    var table = [vec3](limit + 1, vec3(0, 0, 0))
    for n in 0..limit {
        table[n] = palette(sqrt(float(n) / limit))
    }
    table
}

fn draw(img: image, view: View, limit: int) {
    let table = colours(limit)
    let scale = view.width / img.width
    for y in 0..img.height {
        let ci = view.im + (y + 0.5 - img.height / 2.0) * scale
        for x in 0..img.width {
            let cr = view.re + (x + 0.5 - img.width / 2.0) * scale
            img[x, y] = table[escape(cr, ci, limit)]
        }
    }
}
```

```
drawn in 0.013 s
```

The `if` has gone as well: black is just the last colour in the table.
`palette` is called 100 times, not 153,600, and the picture is still the
same file, byte for byte.

![The picture after step 4, the same as after step 1](images/08-mandel4.png)

## Step 5: a vec2, and a step back

A complex number is two floats, and Rhom has a type that is two floats
with `+` built in: `vec2`. `mandel5.rhom` gets back most of what step 3
gave up in looks:

```
struct View { centre: vec2, width: float }

/// z * z for a complex number kept as a vec2: x is re and y is im.
fn square(z: vec2) -> vec2 { vec2(z.x * z.x - z.y * z.y, 2.0 * z.x * z.y) }

fn escape(c: vec2, limit: int) -> int {
    var z = vec2(0, 0)
    var n = 0
    while n < limit && dot(z, z) <= 4.0 {
        z = square(z) + c
        n += 1
    }
    n
}
```

A `vec2` is a value like a float. It lives in a register and no object is
made for it, so this is nothing like step 2.

```
drawn in 0.018 s
```

It is a little slower than step 4, not faster, and the picture is no
longer the same file. A `vec2` holds 32-bit floats, so a few points close
to the edge of the set leave one turn earlier or later than they did. At
this size you cannot see it. Zoom in by a factor of a hundred thousand and
neighbouring pixels have the same seven digits, and the picture turns to
blocks, where the 64-bit floats of step 4 go on to a factor of a million
million.

So step 4 is the one to keep, and chapter 12 keeps it. Step 5 stays in
the book for what it shows: the shorter program was neither the faster one
nor the more exact one, and only running both said so.

## What the steps bought

![The time of each step](figures/08-timings.svg)

| Step | What changed | Time | Against step 1 |
| --- | --- | --- | --- |
| 1 | nothing typed but the operators | 656 ms | 1 |
| 2 | a type on every parameter and result | 363 ms | 1.8 times faster |
| 3 | two floats in place of a struct | 50 ms | 13 times |
| 4 | the colours from a `[vec3]` table | 13 ms | 50 times |
| 5 | a `vec2` in place of two floats | 18 ms | 36 times |

One line more. Rhom keeps a record of each function's local variables so
that the break prompt can show them when something goes wrong (chapter 9).
`rhom -O` compiles without it:

```
$ rhom -O examples/book/08-types/mandel4.rhom
drawn in 0.006 s
```

Twice as fast again in this tight loop, and no locals to look at if it
breaks. It did nothing for step 1, which stayed at 656 ms: its time is
not spent where `-O` helps. Work without `-O` and switch it on when a
program is right.

What to take from the table:

- **Types on the hot function first.** It is the cheapest step, and it
  changes nothing about how the code reads.
- **Then look at what the loop makes.** A struct made on every turn of an
  inner loop costs more than the arithmetic. Floats, ints and the vector
  types are values and cost nothing.
- **Then measure, because the rest is never where you think.**
- **Stop when it is fast enough.** Most of a program runs once. Types
  everywhere would have made this chapter's programs longer and no faster.

## Try it

1. In `mandel2.rhom`, take the types off `palette` only and time it again.
   Then put them back and take them off `escape` only. Which function was
   worth typing?
2. `mandel4.rhom` draws with a limit of 100. Time it at 1000 and at 10000.
   The time does not grow tenfold each time. Why not? (Which pixels use
   the whole limit?)
3. Write `fn mean(xs: [float]) -> float?` that gives `none` for an empty
   array, and call it with `[]`, with `[1.5, 2.5]` and with `[1, 2]`. Read
   the error for the last one and fix the call.
4. In `mandel5.rhom` and in `mandel4.rhom`, set the view to a width of
   `0.0001` around `-0.7453 + 0.1127i` with a limit of 1000. Look at the
   two pictures side by side.
5. Change `var sum = 0.0` in `total` to `var sum = 0`, read what the
   compiler says, and then make it work with `var sum: any = 0`. Time both
   versions on an array of a million floats.

Next: what happens when a program goes wrong, and how to look inside it
while it is stopped, in [chapter 9, Errors and the break prompt](09-errors.md).
