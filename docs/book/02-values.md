# 2. Values and control flow

This chapter covers the plain values (numbers, text, bools, tuples and
`none`), names that change and names that do not, and the ways to choose
and to repeat. The programs are a number walk and three patterns: a
chessboard, rings, and the two woven together.

![Squares of a board, each filled with rings, in navy, red and cream](images/02-weave.png)

## Numbers

There are two kinds of number you will use every day: `int`, a whole
number of 64 bits, and `float`, a 64-bit floating-point number. (The sized
kinds, `i32`, `f32` and so on, wait until chapter 8.)

```
print(7 / 2, 7 % 2, 7 / 2.0, float(7) / 2)
print(int(3.9), round(3.5), floor(-0.5))
print(1 == 1.0, 3 < 4.5)
```

```
3 1 3.5 3.5
3 4.0 -1.0
true true
```

- **An int divided by an int is an int**: `7 / 2` is `3`, and `%` gives the
  remainder. If either side is a float, the result is a float.
- `float(n)` and `int(x)` convert. `int` drops the fraction; `round`,
  `floor` and `ceil` give floats.
- An int and a float compare as numbers: `1 == 1.0`.

An int can also be written in sixteens, after `0x`, or in twos, after `0b`
(`hex.rhom`). Colours are often given that way:

```
    print(0xff, 0x10, 0b1010, 0xff8800)
    let orange = 0xff8800
    print(orange >> 16, (orange >> 8) & 0xff, orange & 0xff)
    print(sign(-4), sign(0), sign(2.5))
    print(fract(2.75), fract(-0.25), 2.75 - fract(2.75))
```

```
255 16 10 16746496
255 136 0
-1 0 1.0
0.75 0.75 2.0
```

- `>>` moves the bits of an int to the right and `&` keeps the bits both
  sides have, so the second line takes the red, green and blue out of one
  number.
- `sign(x)` is -1, 0 or 1, an int for an int and a float for a float.
- `fract(x)` is what is left of x above the whole number below it, so
  `fract(-0.25)` is 0.75, not -0.25. It is what makes a pattern repeat.

> **Coming from Python:** there is no `//`. `/` on two ints already does
> what `//` does there. When a picture comes out one flat colour, look
> for an int division first.

Ints do not wrap around. A sum that does not fit is an error:

```
$ rhom -e '9223372036854775807 + 1'
error: 9223372036854775807 + 1 does not fit in an int
  at <-e>:1:21
  1 | 9223372036854775807 + 1
    |                     ^
  hint: an int holds whole numbers from -9223372036854775808 to 9223372036854775807; for bigger numbers use floats, as in `float(a) * b`
```

> **Coming from C:** overflow is neither silent nor undefined. Nor is
> `1 / 0`, which is an error with a line number. `1.0 / 0` is `inf`, as
> floating point has it everywhere.

The maths you expect is there without an import: `sqrt`, `pow`, `abs`,
`min`, `max`, `clamp`, `sin`, `cos`, `atan2`, `exp`, `log`, and the
constants `PI` and `TAU`. Angles are in radians.

## Text

A `str` is written between double quotes.

```
let name = "Rhom"
let n = 3
print("Hello, " ++ name ++ "!")
print("{name} has {name.len} letters, and {n} squared is {n * n}")
print("a third is {1 / 3.0:.3}")
print(str(42) ++ "!", parse_int("12") + 1, parse_int("twelve"))
```

```
Hello, Rhom!
Rhom has 4 letters, and 3 squared is 9
a third is 0.333
42! 13 none
```

- **`++` joins text.** `+` is for numbers only, and `"a" + 1` is an error
  whose hint tells you about `++` and `str`.
- **`{...}` in a str holds code.** Any expression fits. A format may follow
  a colon: `{x:.3}` is three digits after the point. A brace you mean as a
  brace is `\{`.
- `str(x)` turns any value into text. `parse_int` and `parse_float` go the
  other way, and give `none` when the text is not a number.

Chapter 4 has the rest: slicing, `split`, `find` and their friends.

## Bools, tuples and none

```
print(!true, true && false, true || false)

let pair = (3, "three")
let (number, word) = pair
print(pair, pair.0, word)

print(parse_float("1.5"), parse_float("one and a half"))
```

```
false false true
(3, "three") 3 three
1.5 none
```

- The logic operators are `!`, `&&` and `||`. Write `and`, `or` or `not`
  out of habit and the error tells you which to use.
- A **tuple** is a few values in brackets. Its parts are `.0`, `.1` and so
  on, and `let (a, b) = t` names them all at once. A function that has two
  things to give back gives back a tuple.
- **`none`** is the one value that means "nothing here". Functions that
  may have no answer give it, as `parse_float` does. It is not 0 and not
  false: an `if` wants a real bool.

`numbers.rhom` in this chapter's directory runs all of the above.

## Names: let and var

`let` names a value for good. `var` names one that will change.

```
fn main() {
    let total = 0
    total = total + 1
}
```

```
error: `total` was declared with `let`, so its value cannot be changed
  at e1.rhom:3:5
  3 |     total = total + 1
    |     ^
  hint: declare it with `var total = ...` if it needs to change
```

Use `let` unless you have a reason. When you read someone's function and
see `let`, you know that name means one thing all the way down. A `var` is
a flag that says "watch this one".

`total += 1` is short for `total = total + 1`, and there are `-=`, `*=`,
`/=`, `%=` and `++=` to match.

A `var` inside a function keeps the kind of its first value:

```
var x = 1
x = "one"
```

```
error: `x` must be an int, but this is a str
  at e3.rhom:3:9
  3 |     x = "one"
    |         ^
  hint: `x` is an int because its first value, on line 2, is one; declare `var x: any = ...` if it is to hold any value
```

That is nearly always a mistake caught, and it lets the compiler keep `x`
in a machine register.

## Choosing: if and match

`if` needs no brackets round its condition and always needs braces round
its branches. It is an expression: it has the value of the branch that
ran.

```
fn next(n) {
    if n % 2 == 0 { n / 2 } else { 3 * n + 1 }
}
```

This is the heart of `collatz.rhom`. The rule: halve an even number,
triple an odd one and add 1, and keep going until you reach 1.

`match` compares one value against patterns, top to bottom, and takes
the first that fits. `_` fits anything.

```
fn describe(steps) {
    match steps {
        0 => "is already there"
        1 => "takes one step"
        _ => "takes {steps} steps"
    }
}
```

Here the patterns are plain numbers; strs and tuples work too, and a name
in a pattern takes whatever is there: `(1, s) => s`. `match` does much
more once there are structs and enums to take apart, in chapter 6.

> **Coming from C:** there is no `switch` and no fall-through, and no
> `?:`. `if` is the conditional expression: `let c = if odd { red } else
> { navy }`.

## Repeating: while, loop and for

`while` runs as long as its condition holds.

```
/// How many steps the walk from n takes, and the highest number it meets.
fn walk(n) {
    var steps = 0
    var peak = n
    var at = n
    while at != 1 {
        at = next(at)
        steps += 1
        if at > peak { peak = at }
    }
    (steps, peak)
}
```

The last line is a tuple: `walk` gives back two values.

`loop` runs for ever, until a `break`. A `break` in a `loop` may carry a
value, and that value is the value of the whole loop:

```
/// The first start, from 1 up, whose walk takes more than `limit` steps.
fn first_longer_than(limit) {
    var n = 1
    loop {
        let (steps, _) = walk(n)
        if steps > limit { break n }
        n += 1
    }
}
```

`for` goes through a range. `a..b` stops before `b`; `a..=b` includes it;
`step` sets the stride, and a negative stride counts down.

```
for n in 1..=10 {
    let (steps, peak) = walk(n)
    print("{n} {describe(steps)}, and climbs to {peak}")
}
```

```
$ rhom examples/book/02-values/collatz.rhom
1 is already there, and climbs to 1
2 takes one step, and climbs to 2
3 takes 7 steps, and climbs to 16
4 takes 2 steps, and climbs to 4
5 takes 5 steps, and climbs to 16
6 takes 8 steps, and climbs to 16
7 takes 16 steps, and climbs to 52
8 takes 3 steps, and climbs to 8
9 takes 19 steps, and climbs to 52
10 takes 6 steps, and climbs to 16
the first walk of more than 100 steps starts at 27
```

`break` and `continue` work in all three loops. `for` also goes through
arrays, maps and strs, which is most of what chapter 4 does with it.

## Where a statement ends

A statement ends at the end of its line. It goes on to the next line in
three cases: inside `( )` or `[ ]`, when the line ends with an operator,
and when the next line starts with an operator that can only stand
between two values.

```
let sum = a
    + b          // fine: `+` cannot start a statement
let diff = a
    - b          // an error: `- b` could be a value of its own
```

```
error: this line starts with `-`, so it is a value of its own, and nothing uses it
  at e2.rhom:7:5
  7 |     - b
    |     ^
  hint: to subtract from the line above, end that line with `-` instead, or put both on one line
```

Rhom will not guess, and it will not quietly throw `- b` away either.

## Patterns

Now the pictures. All three use the two loops from chapter 1.

### A chessboard

```
let size = 40           // the side of a square, in pixels

let dark  = vec3(0.15, 0.20, 0.30)
let light = vec3(0.90, 0.88, 0.80)

fn main() {
    let img = image(480, 240)
    for y in 0..img.height {
        for x in 0..img.width {
            let column = x / size       // ints: which square, counting from 0
            let row = y / size
            img[x, y] = if (column + row) % 2 == 0 { dark } else { light }
        }
    }
    img.save("checker.png")
}
```

![A chessboard of navy and cream squares](images/02-checker.png)

Here the int division that spoiled the gradient is the tool for the job.

![x / size is which square a pixel is in, and x % size how far into the square](figures/02-div-mod.svg)

A square is dark when its column and row add up to an even number. The
`if` is the value assigned to the pixel.

### Rings

Keep the loops and change what picks the colour. `rings.rhom` measures how
far each pixel is from the centre and cuts that distance into bands:

```
let width = 24.0        // how wide a ring is, in pixels

fn colour(band) {
    match band % 4 {
        0 => vec3(0.15, 0.20, 0.30)
        1 => vec3(0.85, 0.35, 0.25)
        2 => vec3(0.95, 0.75, 0.35)
        _ => vec3(0.90, 0.88, 0.80)
    }
}

fn main() {
    let img = image(480, 240)
    let centre = vec2(img.width / 2, img.height / 2)
    for y in 0..img.height {
        for x in 0..img.width {
            let d = length(vec2(x, y) - centre)
            img[x, y] = colour(int(d / width))
        }
    }
    img.save("rings.png")
}
```

![Rings of four colours round the middle of the picture](images/02-rings.png)

`d / width` is a float, since `width` is `24.0`; `int` cuts it down to the
number of the band. `match` on `band % 4` goes round four colours. The
last arm is `_`, because a `match` must have an answer for every value.

### Both at once

`weave.rhom` puts a set of rings in every square of the board, and swaps
two colours in every other square.

```
let odd = (x / size + y / size) % 2 == 1
// where the pixel is inside its own square, from the middle
let local = vec2(x % size, y % size) - vec2(size / 2, size / 2)
let band = int(length(local) / width)

var c = cream
if band % 2 == 0 {
    c = if odd { red } else { navy }
}
if band > 3 {
    c = if odd { navy } else { red }    // the corners
}
img[x, y] = c
```

`x % size` is the trick worth keeping: it turns the position in the whole
picture into a position inside one square, so that every square draws the
same thing. `c` is a `var` because it is decided in stages.

The frame along the top and bottom is a `for` with a `step`:

```
for x in 0..img.width step 2 {
    img[x, 0] = cream
    img[x, img.height - 1] = cream
}
```

## Try it

1. In `collatz.rhom`, find the start below 1000 with the longest walk.
   Keep the best so far in a `var`.
2. Make the chessboard's squares 30 pixels, then make them twice as wide
   as they are high.
3. Give `rings.rhom` a fifth colour. What must change besides adding an arm?
4. In `rings.rhom`, measure the distance with `abs` instead of `length`:
   `max(abs(x - centre.x), abs(y - centre.y))`. What shape are the rings now?
5. In `weave.rhom`, make the rings in odd squares thinner than those in
   even ones.

Next: [Functions and closures](03-functions.md).
