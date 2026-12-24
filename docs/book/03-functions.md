# 3. Functions and closures

Functions are where Rhom's programs live, and they are values like any
other: you can pass one, give one back, and keep one in an array. This
chapter builds a function plotter in three steps, and by the end it plots
functions made by other functions.

![A bump, its slope in red, and the slope of its slope in green](images/03-plot3.png)

## Defining and calling

`functions.rhom` has the small points in one place.

```
/// Parameters after the first have defaults, so a call may leave them out.
fn greet(name, greeting = "Hello", mark = "!") {
    greeting ++ ", " ++ name ++ mark
}

/// `return` leaves early; the last line is the value otherwise.
fn sign(x) {
    if x < 0 { return -1 }
    if x > 0 { return 1 }
    0
}
```

```
print(greet("Ada"))
print(greet("Ada", mark: "?"))
print(greet(greeting: "Hi", name: "Bo"))
print(sign(-3), sign(0), sign(12))
```

```
Hello, Ada!
Hello, Ada?
Hi, Bo!
-1 0 1
```

- **The value of a function is its last expression.** `return` is for
  leaving early.
- **A parameter may have a default**, and then a call may leave it out.
- **An argument may be named**, `mark: "?"`. Named arguments go in any
  order, after the ones without names. Use them when a call has several
  numbers in a row and you want it to read well: `plot(img, f, span: 4)`.
- **`///` lines** before a function are its documentation, which `,doc`
  shows at the prompt and an editor shows as you type a call.

A call with the wrong number of arguments is an error that shows you the
definition:

```
error: `greet` takes 3 arguments, but this call gives it 4
  at n.rhom:25:11
  25 |     print(greet("x", 1, 2, 3))
     |           ^
  note: `greet` is defined as `fn greet(name, greeting = "Hello", mark = "!")`
```

None of these functions says what types it takes. They are checked as
they run, as in Python. Types can be added, `fn sign(x: float) -> int`,
and chapter 8 shows what that buys.

## A plotter

The first plotter puts one dot in each column of a picture.

```
let paper = vec3(0.98, 0.97, 0.94)
let ink   = vec3(0.18, 0.44, 0.71)

/// Give every pixel of the picture one colour.
fn fill(img, colour) {
    for y in 0..img.height {
        for x in 0..img.width {
            img[x, y] = colour
        }
    }
}

/// Draw f for x from -4 to 4, on a picture whose height shows -2 to 2.
fn plot(img, f) {
    for px in 0..img.width {
        let x = (px / float(img.width) - 0.5) * 8
        let y = f(x)
        let py = int((0.5 - y / 4) * img.height)
        if py >= 0 && py < img.height {
            img[px, py] = ink
        }
    }
}

fn main() {
    let img = image(480, 240)
    fill(img, paper)
    plot(img, sin)
    plot(img, fn(x) { x * x - 1 })
    img.save("plot.png")
}
```

![A sine wave and a parabola, drawn as dots; the steep parts of the parabola are broken](images/03-plot.png)

The parameter `f` is a function, and `plot` calls it: `f(x)`. `main` gives
it two.

- `sin` is the built-in function, passed by its name. No brackets: `sin`
  is the function, `sin(x)` is a call.
- **`fn(x) { x * x - 1 }` is a function with no name**, written where it
  is needed. It is a value, like `3` or `"three"`.

The two lines of arithmetic turn a column into an `x` and a `y` into a
row. `px / float(img.width)` runs from 0 to 1; taking away 0.5 and
multiplying by 8 makes it -4 to 4. For the row, `y` grows upwards and rows
grow downwards, hence `0.5 - y / 4`.

The picture has a flaw. Where the parabola is steep, one dot a column
leaves gaps.

## Defaults and named arguments

`plot2.rhom` fixes the gaps and lets the caller choose a colour and a
range.

```
/// Colour the pixels of column px from row a to row b, whichever is higher.
fn column(img, px, a, b, colour) {
    let top = max(min(a, b), 0)
    let bottom = min(max(a, b), img.height - 1)
    for py in top..=bottom {
        img[px, py] = colour
    }
}

/// Draw f. `span` is how much of x the picture's width shows, and `high`
/// how much of y its height shows; the origin is in the middle.
fn plot(img, f, colour = blue, span = 8.0, high = 4.0) {
    // the row of the picture where a value y belongs
    let row = fn(y) { int((0.5 - y / high) * img.height) }

    var last = row(f(-span / 2))
    for px in 0..img.width {
        let x = (px / float(img.width) - 0.5) * span
        let py = row(f(x))
        // join this column's point to the last one, so steep parts have no gaps
        if abs(py - last) < img.height {
            column(img, px, last, py, colour)
        }
        last = py
    }
}
```

`column` draws the run of pixels between this column's row and the last
one's. A range whose end is before its start is empty, so when both rows
are off the picture, nothing is drawn.

Look at `row`. It is a function defined inside `plot`, and it uses `high`
and `img`, which are `plot`'s own. A function that uses names from the
place it was written in is a **closure**. Here it only saves writing the
same formula twice. The next section makes it earn more.

```
fn axes(img) {
    plot(img, fn(x) { 0.0 }, colour: grey)
    for py in 0..img.height {
        img[img.width / 2, py] = grey
    }
}

fn main() {
    let img = image(480, 240)
    fill(img, paper)
    axes(img)
    plot(img, wave(1))
    plot(img, wave(3), colour: red)
    plot(img, fn(x) { x * x - 1 }, colour: green)
    img.save("plot2.png")
}
```

The x axis is the plot of a function that is always 0. The calls read
well because the colour is named.

![Axes, a sine wave, a faster sine wave in red, and an unbroken parabola in green](images/03-plot2.png)

## Functions that make functions

`wave` is new:

```
/// A sine wave with k whole waves where sin has one.
fn wave(k) {
    fn(x) { sin(k * x) }
}
```

`wave(3)` does not compute a sine. It gives back a function, one that
remembers that `k` is 3. `wave(1)` gives back another, which remembers 1.

![Each call of wave makes a closure that holds its own k, and both share one piece of machine code](figures/03-closure.svg)

A closure can change what it remembers, if that is a `var`:

```
/// A function that makes counters. Each one has an `n` of its own.
fn counter() {
    var n = 0
    fn() {
        n += 1
        n
    }
}
```

```
let a = counter()
let b = counter()
a()
a()
print(a(), b())
```

```
3 1
```

`a` has been called three times, `b` once, and they do not share `n`.
This is the nearest thing Rhom has to an object with private state, and
it is often all you need.

`plot3.rhom` has two more functions of this kind.

```
/// The function whose value at x is the slope of f at x.
fn slope(f) {
    let h = 0.001
    fn(x) { (f(x + h) - f(x - h)) / (2 * h) }
}

/// The function that does f, then g to what f gave.
fn then(f, g) {
    fn(x) { g(f(x)) }
}

/// A bump: 1 at 0, falling away on both sides.
fn bump(x) {
    exp(-x * x)
}
```

`slope` takes a function and gives a function: the slope of `f`, measured
between two points very close together. Since what it gives is a function,
it can be given to `slope` again:

```
plot(img, bump)
plot(img, slope(bump), colour: red)
plot(img, slope(slope(bump)), colour: green)
```

That is the picture at the top of the chapter. `plot` never learned
anything about slopes; it draws whatever function it is handed.

## Pipelines

`a |> f(b)` means `f(a, b)`: the value on the left becomes the first
argument of the call on the right. It lets a chain of steps read in the
order they happen.

```
// sin, then square, then double: read left to right
let power = sin |> then(fn(y) { y * y }) |> then(fn(y) { 2 * y })
print("power(1) is {power(1.0):.4}")

let xs = [0.0, 0.5, 1.0, 1.5, 2.0]
let rows = xs
    |> filter(fn(x) { x > 0 })
    |> map(fn(x) { "{x:.1}  {bump(x):.4}  {slope(bump)(x):.4}" })
print("  x   bump    slope")
for row in rows { print(row) }
```

```
power(1) is 1.4161
  x   bump    slope
0.5  0.7788  -0.7788
1.0  0.3679  -0.7358
1.5  0.1054  -0.3162
2.0  0.0183  -0.0733
```

![An array goes through filter and then map, each joined by the pipeline operator](figures/03-pipeline.svg)

`[...]` is an array, `filter` keeps the elements for which a function says
`true`, and `map` gives a new array of what a function makes of each. All
of chapter 4 is about these. A line that starts with `|>` carries on the
statement above, so a pipeline can have one step to a line.

There is a second way to write the same thing: `x.f(y)` also means
`f(x, y)`.

```
print(3 |> pow(2), 3.pow(2), pow(3, 2))
```

```
9.0 9.0 9.0
```

The dot reads best when the function belongs with the value, as in
`img.save("plot.png")`: `save` is an ordinary function whose first
parameter is an image. The pipeline reads best for a chain of steps.
Chapter 7 comes back to this, because it is how Rhom has methods without
classes.

## Recursion

A function may call itself.

```
/// 1, 2, 6, 24, ...: a function that calls itself.
fn factorial(n) {
    if n <= 1 { 1 } else { n * factorial(n - 1) }
}
```

```
print([1, 2, 3, 4, 5] |> map(factorial))
```

```
[1, 2, 6, 24, 120]
```

Because `if` is an expression, the whole function is one expression.
`factorial(21)` does not fit in an int, and Rhom says so rather than give
a wrong number.

## Try it

1. Plot `cos` and `slope(sin)` in two colours. What do you see, and why?
2. Add a `grid` function that draws a faint vertical line at every whole
   number of x. It needs `span`, so give it the same default as `plot`.
3. Write `shift(f, dx)`, which gives the function `f` moved `dx` to the
   right, and `taller(f, k)`, which gives `f` made `k` times as high. Plot
   `bump |> shift(1.5) |> taller(1.5)`.
4. Write `sum_of(fs)`, which takes an array of functions and gives the
   function that adds up all their values. Plot
   `sum_of([wave(1), taller(wave(3), 0.33), taller(wave(5), 0.2)])`: it is
   the start of a square wave.
5. Write `fib(n)` with recursion and time it at the prompt: `,time fib(30)`.

Next: [Arrays, strings and maps](04-collections.md).
