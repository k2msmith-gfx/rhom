# 5. Structs and vectors

A struct gathers values under names. A vector is a few floats that the
compiler treats as one number. Together they make a **canvas**: a picture
that you draw on in units of your own, with discs, lines and shapes. The
chapter ends with a sunflower.

![A sunflower head: five hundred gold and brown seeds in crossing spirals](images/05-canvas3.png)

## Structs

```
struct Point { x: float, y: float }
```

That declares a type `Point` with two fields. `Point(1, 2)` makes one,
and `.x` reads a field. `points.rhom` runs this section.

```
var p = Point(1, 2)
var q = p           // a copy
q.x = 10
print(p, q)
```

```
Point(1.0, 2.0) Point(10.0, 2.0)
```

**A struct is a value.** `var q = p` copies it, and changing `q` leaves
`p` alone. This is the opposite of an array, which is shared. The rule of
thumb: small fixed things (numbers, vectors, structs, tuples) are values;
things that grow (arrays, maps) and images are shared.

![A struct is copied; an array or an image is shared, also when a struct holds one](figures/05-value.svg)

The fields here have types, and the ints given to `Point(1, 2)` were
turned into floats to fit. A field's type is optional, as a parameter's
is: `struct Pair { a, b }` holds anything.

Two structs are equal when their fields are, and a struct prints the way
you would write it:

```
print(p == Point(1, 2), moved(p, 5), p.moved(5).x)
```

```
true Point(6.0, 2.0) 6.0
```

### Functions on structs

There are no methods and no classes. A function that works on a `Point`
is a function with a `Point` parameter:

```
/// The point p, moved dx to the right. p itself does not change.
fn moved(p: Point, dx: float) -> Point {
    Point(p.x + dx, p.y)
}
```

This is the first function in the book with types: `p: Point`, `dx:
float`, and `-> Point` for what it gives back. They are checked when the
function is called.

`p.moved(5)` means `moved(p, 5)`, as chapter 3 said, so the call reads
like a method call anyway. Since `p` is a value, `moved` cannot change the
caller's point. It gives back a new one.

> **Coming from Python or Java:** there is no `self` and no `this`, and
> nothing is inherited. Chapter 7 shows what Rhom has instead.

### Defaults and named fields

Fields may be written one to a line, and a field may have a default.

```
/// A dot to draw. Only `at` must be given; the rest have defaults.
struct Dot {
    at: vec2
    radius: float = 3.0
    colour: vec3 = vec3(0, 0, 0)
}
```

```
let d = Dot(vec2(3, 4))
let e = Dot(at: vec2(1, 1), colour: vec3(1, 0, 0))
print(d)
print(e.radius, e.colour.r)
```

```
Dot(vec2(3.0, 4.0), 3.0, vec3(0.0, 0.0, 0.0))
3.0 1.0
```

Values are given in order, by name, or some of each, as for a function
call. Leave out a field that has no default and the error shows the
struct's definition and says which field is missing.

## Vectors

`vec2`, `vec3` and `vec4` are two, three and four floats. You have used
`vec3` as a colour since chapter 1. They are also points and directions.

```
let a = vec2(3, 4)
print(a + vec2(1, 1), a * 2, a * vec2(2, 0.5), -a)
print(length(a), normalize(a), dot(a, vec2(1, 0)), distance(a, vec2(0, 0)))
```

```
vec2(4.0, 5.0) vec2(6.0, 8.0) vec2(6.0, 2.0) vec2(-3.0, -4.0)
5.0 vec2(0.6, 0.8) 3.0 5.0
```

- `+ - * /` work part by part, and a vector times a number scales it.
- `length` is how long a vector is, and `normalize` gives the vector of
  length 1 that points the same way.
- `dot(a, b)` multiplies part by part and adds up. With `b` of length 1,
  it is how far `a` reaches in the direction of `b`.
- `min`, `max`, `abs`, `floor`, `mix`, `clamp` and `smoothstep` all work
  on vectors, part by part.

The parts have names, and the names can be combined. This is called a
**swizzle**.

```
var v = vec3(1, 2, 3)
v.x = 9
print(v, v.xy, v.zyx, v.r, v[2])
print(vec3(a, 0), vec3(0.5), mix(vec3(0, 0, 0), vec3(1, 1, 1), 0.25))
```

```
vec3(9.0, 2.0, 3.0) vec2(9.0, 2.0) vec3(3.0, 2.0, 9.0) 9.0 3.0
vec3(3.0, 4.0, 0.0) vec3(0.5, 0.5, 0.5) vec3(0.25, 0.25, 0.25)
```

- `.x .y .z .w` and `.r .g .b .a` name the same parts; use whichever fits
  what the vector means.
- `v.xy` is a `vec2` of the first two parts, and `v.zyx` is `v` backwards.
- A vector can be built from smaller ones, `vec3(a, 0)`, and `vec3(0.5)`
  repeats one number.

A vector is a value, like a struct. It holds 32-bit floats, as graphics
cards want, which is why `normalize(a)` prints as `0.6` and not as
`0.6000000238`: Rhom prints the shortest number that reads back the same.

There are matrices too, `mat2`, `mat3` and `mat4`, and `quat` for
rotations. They wait for chapter 14, where there is something to turn.

## A canvas

Until now every drawing function has taken an image and worked in pixels.
That gets awkward: make the picture twice as big, and every number in the
drawing is wrong. A canvas fixes the units.

```
struct Canvas {
    img
    /// pixels to a unit
    scale: float
}

/// A canvas of w by h pixels, filled with one colour.
fn canvas(w: int, h: int, ground = vec3(0.98, 0.97, 0.94)) -> Canvas {
    let img = image(w, h)
    for y in 0..h {
        for x in 0..w {
            img[x, y] = ground
        }
    }
    Canvas(img, h / 2.0)
}

/// Where the point p of the drawing is in the picture, in pixels.
fn to_pixel(c: Canvas, p: vec2) -> vec2 {
    vec2(c.img.width / 2.0 + p.x * c.scale, c.img.height / 2.0 - p.y * c.scale)
}
```

![Pixels start at the top left with y downwards; units start in the middle with y upwards, and the picture is 2 units high](figures/05-canvas-units.svg)

A drawing is written in units: the middle of the picture is `(0, 0)`, `y`
grows upwards as in mathematics, and the picture is 2 units high whatever
its size. `to_pixel` is the only place that knows about pixels.

By convention the function that makes a struct has the struct's name in
lower case: `canvas(480, 240)` makes a `Canvas`. The `img` field has no
type, because an image is not one of the types you can write yet; it is
checked when it is used.

The `Canvas` is a value, but the image inside it is shared, as the figure
earlier shows. So a function given a canvas draws on the caller's picture.

### Painting with soft edges

```
/// Lay a colour over the pixel (x, y): `cover` is how much of the pixel
/// it hides, from 0 (none) to 1 (all of it). Off the picture, nothing.
fn paint(c: Canvas, x: int, y: int, colour: vec3, cover: float) {
    if x < 0 || y < 0 || x >= c.img.width || y >= c.img.height { return }
    if cover <= 0 { return }
    c.img[x, y] = mix(c.img[x, y].rgb, colour, min(cover, 1.0))
}

/// A filled circle.
fn disc(c: Canvas, centre: vec2, radius: float, colour: vec3) {
    let m = to_pixel(c, centre)
    let r = radius * c.scale
    for y in int(m.y - r - 1)..=int(m.y + r + 1) {
        for x in int(m.x - r - 1)..=int(m.x + r + 1) {
            // how far the middle of this pixel is inside the edge
            let inside = r - length(vec2(x + 0.5, y + 0.5) - m)
            paint(c, x, y, colour, inside + 0.5)
        }
    }
}
```

`paint` is the one function that touches pixels. It does two jobs for
every shape: it ignores pixels that are off the picture, so a shape may
hang over the edge, and it blends. Reading a pixel, `c.img[x, y]`, gives a
`vec4` with an alpha part, so `.rgb` takes the colour.

`disc` visits the square of pixels round the circle. For each it works
out how far inside the edge the pixel is, in pixels. Half a pixel outside
gives cover 0, half a pixel inside gives 1, and the pixels on the edge
get a blend. That is all it takes to draw a smooth circle instead of a
jagged one.

```
fn main() {
    let c = canvas(480, 240)
    let red  = vec3(0.85, 0.35, 0.25)
    let blue = vec3(0.18, 0.44, 0.71)
    let gold = vec3(0.95, 0.75, 0.35)

    c.disc(vec2(-0.6, 0.0), 0.7, blue)
    c.disc(vec2(0.6, 0.0), 0.7, red)
    c.disc(vec2(0.0, 0.0), 0.35, gold)
    for i in 0..9 {
        c.disc(vec2(-1.6 + i * 0.4, -0.85), 0.03 + i * 0.012, blue)
    }
    c.save("canvas.png")
}
```

![Three overlapping discs, and a row of nine small ones that grow](images/05-canvas.png)

`c.disc(...)` is `disc(c, ...)`. With a struct as the first parameter of
every function, the dot makes the drawing code read as a list of things
done to `c`.

## Lines and shapes

`canvas2.rhom` adds lines. A line has a colour and a width, and passing
both to every call would be tiresome, so they go in a struct with
defaults:

```
struct Pen {
    colour: vec3 = vec3(0.13, 0.15, 0.18)
    width: float = 0.01
}
```

`Pen()` is a thin dark pen; `Pen(width: 0.02)` a thicker one.

A line is drawn the way a disc is: for each pixel nearby, how far is it
from the line? The vector arithmetic for that is short.

```
/// How far the point p is from the nearest point of the line from a to b.
fn distance_to_line(p: vec2, a: vec2, b: vec2) -> float {
    let along = b - a
    // how far along the line the nearest point is: 0 at a, 1 at b
    let t = clamp(dot(p - a, along) / dot(along, along), 0.0, 1.0)
    length(p - (a + along * t))
}

/// A straight line from a to b, with round ends.
fn line(c: Canvas, a: vec2, b: vec2, pen: Pen = Pen()) {
    let pa = to_pixel(c, a)
    let pb = to_pixel(c, b)
    let half = pen.width * c.scale / 2
    let lo = min(pa, pb) - vec2(half + 1, half + 1)
    let hi = max(pa, pb) + vec2(half + 1, half + 1)
    for y in int(lo.y)..=int(hi.y) {
        for x in int(lo.x)..=int(hi.x) {
            let d = distance_to_line(vec2(x + 0.5, y + 0.5), pa, pb)
            paint(c, x, y, pen.colour, half - d + 0.5)
        }
    }
}
```

`dot` does the work in `distance_to_line`: it measures how far along the
line the point `p` lies, and `clamp` keeps that between the two ends.
`min` and `max` of two vectors give the corners of the box that holds the
line, which is the only part of the picture worth visiting.

With lines, shapes are arrays of points:

```
/// The point at an angle round a circle; angle 0 is straight up, and
/// angles are in turns: 0.25 is a quarter of the way round, clockwise.
fn around(centre: vec2, radius: float, turns: float) -> vec2 {
    centre + vec2(sin(turns * TAU), cos(turns * TAU)) * radius
}

/// The corners of a regular shape with n sides.
fn polygon(centre: vec2, radius: float, n: int) -> [vec2] {
    var corners: [vec2] = []
    for i in 0..n {
        corners.push(around(centre, radius, i / float(n)))
    }
    corners
}

/// Lines through all the points in turn, and back to the first.
fn outline(c: Canvas, points: [vec2], pen: Pen = Pen()) {
    for i in 0..points.len {
        c.line(points[i], points[(i + 1) % points.len], pen)
    }
}

/// A star: n points, each joined to the one `skip` places further round.
fn star(c: Canvas, centre: vec2, radius: float, n: int, skip: int, pen: Pen = Pen()) {
    let corners = polygon(centre, radius, n)
    for i in 0..n {
        c.line(corners[i], corners[(i + skip) % n], pen)
    }
}
```

`[vec2]` is the type of an array of `vec2`. `TAU` is a whole turn in
radians, so `turns * TAU` lets the rest of the program think in turns.
`polygon` makes data and draws nothing, which means the same corners can
be outlined, joined into a star, or marked with discs:

```
c.outline(polygon(vec2(-1.3, 0), 0.7, 3), blue)
c.outline(polygon(vec2(-1.3, 0), 0.7, 6))
c.star(vec2(0, 0), 0.8, 5, 2, blue)
c.star(vec2(1.25, 0), 0.7, 12, 5, red)
c.outline(polygon(vec2(1.25, 0), 0.7, 12), fine)
for corner in polygon(vec2(0, 0), 0.8, 5) {
    c.disc(corner, 0.05, red.colour)
}
```

![A triangle in a hexagon, a five-pointed star with dots at its points, and a twelve-pointed star](images/05-canvas2.png)

## A sunflower

A sunflower packs its seeds by one rule: each new seed is a fixed angle
round from the last, the golden angle, and a little further out.
`canvas3.rhom` keeps each seed in a struct.

```
struct Seed {
    at: vec2
    size: float
    colour: vec3
}

let golden = 0.381966       // the golden angle, in turns

/// The seeds of a head with n of them, from the middle outwards.
fn head(n: int, radius: float) -> [Seed] {
    let brown = vec3(0.35, 0.20, 0.10)
    let gold  = vec3(0.98, 0.78, 0.20)
    var seeds: [Seed] = []
    for i in 0..n {
        let out = sqrt(i / float(n))        // 0 in the middle, 1 at the rim
        let at = around(vec2(0, 0), out * radius, i * golden)
        seeds.push(Seed(at, 0.012 + 0.02 * out, mix(brown, gold, out * out)))
    }
    seeds
}

fn main() {
    let c = canvas(480, 240, ground: vec3(0.10, 0.14, 0.12))
    let seeds = head(500, 0.95)
    for s in seeds {
        c.disc(s.at, s.size, s.colour)
    }
    c.save("canvas3.png")

    // structs in an array are data like any other
    let big = seeds |> filter(fn(s) { s.size > 0.03 })
    print("{seeds.len} seeds, {big.len} of them big; the last is at {seeds[seeds.len - 1].at}")
}
```

```
500 seeds, 95 of them big; the last is at vec2(-0.56281376, -0.7641568)
```

The square root spreads the seeds evenly: without it they would crowd
the middle. Change `golden` by a hair, to `0.38` or `0.3825`, and the
packing falls apart into spokes. Try it.

As in chapter 4, making the data (`head`) is kept apart from drawing it
(the loop in `main`). The array of seeds can be filtered, counted and
printed like any other.

## Try it

1. Write `ring(c, centre, radius, pen)`: a circle's outline. A polygon of
   60 sides will do, or measure `abs(distance - radius)` as `disc` does.
2. Give `Pen` a field `dashed: bool = false`, and make `line` leave gaps
   when it is set. (`t` in `distance_to_line` tells you where along the
   line a pixel is.)
3. Draw the sunflower at 960 by 480. What had to change?
4. Add petals: lines, or long thin triangles, from the rim outwards.
5. Write `fn centroid(points: [vec2]) -> vec2`, the average of an array
   of points, with `fold`. Mark the centroid of a polygon with a disc.

Next: [Enums and match](06-enums.md).
