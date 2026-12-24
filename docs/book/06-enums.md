# 6. Enums and match

A struct says "all of these together". An enum says "one of these". With
`match` to tell the kinds apart, a drawing becomes data that a program
can build, change and count; a formula becomes a tree that a program can
differentiate. The chapter ends with values that may be missing.

![A wood: two dozen trees of four sizes, the far ones small](images/06-shapes2.png)

## Sharing the canvas

Every program in this chapter draws, and copying the canvas into each
file would be silly. So chapter 5's canvas is now in a file of its own,
`canvas.rhom`, and each program begins:

```
import canvas { Canvas, Pen, canvas, disc, line, outline, polygon, save }
```

That loads `canvas.rhom` from the same directory and brings in the names
in the braces. In `canvas.rhom` those names are marked `pub`, for public:

```
pub struct Canvas {
    img
    /// pixels to a unit
    scale: float
}

pub fn disc(c: Canvas, centre: vec2, radius: float, colour: vec3) {
```

`paint` has no `pub`, so it stays private to the canvas. That is all you
need for now. Chapter 10 is about modules.

## One of several kinds

```
enum Shape {
    Disc(centre: vec2, radius: float, colour: vec3)
    Line(a: vec2, b: vec2, pen: Pen = Pen())
    Polygon(centre: vec2, radius: float, sides: int, pen: Pen = Pen())
    Group(parts: [Shape])
}
```

A `Shape` is a `Disc`, or a `Line`, or a `Polygon`, or a `Group`. Each
kind has fields of its own, declared as a struct's are, with types,
defaults and names. A kind is made like a struct:

```
let sun = Disc(vec2(1.4, 0.6), 0.22, vec3(0.98, 0.78, 0.20))
print(sun)
```

```
Disc(vec2(1.4, 0.6), 0.22, vec3(0.98, 0.78, 0.2))
```

`Group` holds an array of shapes, and a group is a shape, so groups can
hold groups. The enum refers to itself, which is how trees are made.

> **Coming from C:** this is a tagged union that the compiler checks.
> **From Rust:** the same enum you know, and the kinds are in scope
> without `Shape::`. **From Python or Java:** where you would write a base
> class and four subclasses, write one enum.

## match takes a value apart

```
fn draw(c: Canvas, s: Shape) {
    match s {
        Disc(centre, radius, colour) => c.disc(centre, radius, colour)
        Line(a, b, pen) => c.line(a, b, pen)
        Polygon(centre, radius, sides, pen) => c.outline(polygon(centre, radius, sides), pen)
        Group(parts) => {
            for part in parts { c.draw(part) }
        }
    }
}
```

Each arm is a pattern, `=>`, and what to do. The pattern `Disc(centre,
radius, colour)` fits a `Disc`, and gives its three fields those names,
in the order they were declared. An arm that needs more than one
expression takes a block. A group is drawn by drawing its parts, so
`draw` calls itself.

### Every kind must be handled

Leave a kind out and the program does not compile:

```
enum Shape { Disc(r: float), Square(side: float), Nothing }
fn area(s: Shape) -> float {
    match s {
        Disc(r) => PI * r * r
        Square(side) => side * side
    }
}
```

```
error: this `match` does not handle every kind of `Shape`: `Nothing` is missing
  at e9.rhom:3:5
  3 |     match s {
    |     ^
  hint: add an arm for each, as in `Nothing => ...`, or end with `_ => ...` for the rest
```

This is the best thing about enums. When you add a kind of shape next
month, the compiler lists every `match` that has not heard of it. (A
kind with no fields, such as `Nothing`, is written without brackets.)

`_` handles whatever is left, when most kinds want the same answer:

```
/// How many shapes there are in s, counting the ones inside groups.
fn count(s: Shape) -> int {
    match s {
        Group(parts) => parts |> fold(0, fn(n, part) { n + count(part) })
        _ => 1
    }
}
```

## A scene as data

A function can now give back a drawing without drawing it.

```
let green = vec3(0.23, 0.56, 0.36)
let brown = Pen(vec3(0.45, 0.30, 0.20), 0.04)

/// A tree: a trunk and three rounds of leaves.
fn tree(at: vec2) -> Shape {
    let parts: [Shape] = [
        Line(at, at + vec2(0, 0.35), brown),
        Disc(at + vec2(-0.12, 0.42), 0.16, green),
        Disc(at + vec2(0.12, 0.42), 0.16, green),
        Disc(at + vec2(0, 0.58), 0.17, green * 1.2)]
    Group(parts)
}
```

The array is declared as `[Shape]`. Without that, an array of a `Line`
and three `Disc`s would be an array of anything, and `Group` wants an
array of shapes; the error for it says so, and how to fix it.

```
fn main() {
    let sun = Disc(vec2(1.4, 0.6), 0.22, vec3(0.98, 0.78, 0.20))
    let ground = Line(vec2(-2, -0.5), vec2(2, -0.5), Pen(green * 0.7, 0.03))
    let scene: [Shape] = [
        sun,
        Polygon(vec2(1.4, 0.6), 0.32, 12, Pen(vec3(0.98, 0.78, 0.20))),
        ground,
        tree(vec2(-1.3, -0.5)),
        tree(vec2(-0.5, -0.5)),
        tree(vec2(0.4, -0.5))]
    let picture = Group(scene)

    let c = canvas(480, 240)
    c.draw(picture)
    c.save("shapes.png")
    print("{count(picture)} shapes")
    print(sun)
}
```

```
$ cd examples/book/06-enums
$ rhom shapes.rhom
15 shapes
Disc(vec2(1.4, 0.6), 0.22, vec3(0.98, 0.78, 0.2))
```

![Three trees on a line of ground, and a sun with a ring round it](images/06-shapes.png)

## Shapes from shapes

Because a shape is data, a function can take one and give back another.
`shapes2.rhom` adds two:

```
/// The shape s, moved by a vector.
fn moved(s: Shape, by: vec2) -> Shape {
    match s {
        Disc(centre, radius, colour) => Disc(centre + by, radius, colour)
        Line(a, b, pen) => Line(a + by, b + by, pen)
        Polygon(centre, radius, sides, pen) => Polygon(centre + by, radius, sides, pen)
        Group(parts) => {
            var out: [Shape] = []
            for part in parts { out.push(moved(part, by)) }
            Group(out)
        }
    }
}
```

`scaled(s, k)` is the same with multiplication. Neither changes the shape
it is given. Each takes it apart and builds a new one, and a group is
moved by moving each of its parts.

Now one tree, made at `(0, 0)`, becomes a wood:

```
fn main() {
    seed(7)
    let one = tree(vec2(0, 0))
    var wood: [Shape] = []
    // far trees first, so that near ones are drawn over them
    for row in 0..4 {
        let size = 0.5 + row * 0.25
        let y = 0.25 - row * 0.3
        for i in 0..(9 - row * 2) {
            let x = random(-1.9, 1.9)
            wood.push(one |> scaled(size) |> moved(vec2(x, y)))
        }
    }

    let c = canvas(480, 240, ground: vec3(0.80, 0.90, 0.95))
    c.draw(Group(wood))
    c.save("shapes2.png")
    print("{count(Group(wood))} shapes in {wood.len} trees")
}
```

```
96 shapes in 24 trees
```

`random(a, b)` of two floats is a float between them. `seed(7)` makes the
random numbers the same on every run, so the wood does not move about
while you work on it. Take the line out and every run plants a new wood.

## Formulas as trees

Here is an enum that has nothing to do with drawing, in `expr.rhom`:

```
enum Expr {
    Num(value: float)
    X
    Add(left: Expr, right: Expr)
    Mul(left: Expr, right: Expr)
    Sin(of: Expr)
    Cos(of: Expr)
}
```

An `Expr` is a formula in `x`. The formula `sin(2 * x) + 0.25 * x` is
this value:

```
let f = Add(Sin(Mul(Num(2), X)), Mul(Num(0.25), X))
```

![The formula as a tree: Add at the top, Sin and Mul below it, numbers and X at the leaves](figures/06-expr-tree.svg)

Two functions on it are short, and have the same shape as `draw`:

```
/// The value of e where x is the given number.
fn eval(e: Expr, x: float) -> float {
    match e {
        Num(v) => v
        X => x
        Add(l, r) => eval(l, x) + eval(r, x)
        Mul(l, r) => eval(l, x) * eval(r, x)
        Sin(a) => sin(eval(a, x))
        Cos(a) => cos(eval(a, x))
    }
}

/// e as you would write it.
fn show(e: Expr) -> str {
    match e {
        Num(v) => str(v)
        X => "x"
        Add(l, r) => "({show(l)} + {show(r)})"
        Mul(l, r) => "{show(l)} * {show(r)}"
        Sin(a) => "sin({show(a)})"
        Cos(a) => "cos({show(a)})"
    }
}
```

In chapter 3, `slope(f)` measured a function's slope between two nearby
points, because a function can only be called. A formula can be read. So
this `slope` applies the rules of calculus and gives back the exact
formula for the slope:

```
/// The formula for the slope of e: its derivative.
fn slope(e: Expr) -> Expr {
    match e {
        Num(_) => Num(0)
        X => Num(1)
        Add(l, r) => Add(slope(l), slope(r))
        Mul(l, r) => Add(Mul(slope(l), r), Mul(l, slope(r)))
        Sin(a) => Mul(Cos(a), slope(a))
        Cos(a) => Mul(Mul(Num(-1), Sin(a)), slope(a))
    }
}
```

One arm for each rule: the sum rule, the product rule, the chain rule.
`_` in a pattern stands for a field you do not need.

The result is right, and untidy, full of `0.0 * x` and `2.0 * 1.0`. A
fourth function cleans it up, and shows what patterns can do:

```
/// e with the pointless parts taken out: 0 + a, 1 * a, 0 * a, 2 * 3.
fn tidy(e: Expr) -> Expr {
    match e {
        Add(l, r) => match (tidy(l), tidy(r)) {
            (Num(a), Num(b)) => Num(a + b)
            (Num(0.0), b) => b
            (a, Num(0.0)) => a
            (a, b) => Add(a, b)
        }
        Mul(l, r) => match (tidy(l), tidy(r)) {
            (Num(a), Num(b)) => Num(a * b)
            (Num(0.0), _) => Num(0)
            (_, Num(0.0)) => Num(0)
            (Num(1.0), b) => b
            (a, Num(1.0)) => a
            (a, b) => Mul(a, b)
        }
        Sin(a) => Sin(tidy(a))
        Cos(a) => Cos(tidy(a))
        _ => e
    }
}
```

- **Patterns nest.** `(Num(a), Num(b))` fits a tuple of two numbers and
  names both values.
- **A pattern may hold a value.** `Num(0.0)` fits only the number zero.
- **Arms are tried in order**, so the special cases come before the
  general `(a, b)`.
- Matching on a tuple is the way to look at two values at once.

```
$ rhom expr.rhom
f(x)  = (sin(2.0 * x) + 0.25 * x)
slope = (cos(2.0 * x) * (0.0 * x + 2.0 * 1.0) + (0.0 * x + 0.25 * 1.0))
tidy  = (cos(2.0 * x) * 2.0 + 0.25)
f(1) = 1.1593, slope there = -0.5823
```

The program plots both with the canvas's `line`, the formula in blue and
its slope in red. Where the red curve crosses zero, the blue one is at a
peak or in a dip.

![The formula in blue, a rising wave, and its slope in red](images/06-expr.png)

## Values that may be missing

`none` has been about since chapter 2: `parse_int` gives it, and so does a
map for a key it lacks. A type with `?` after it says so in a signature.
`Node?` is a `Node` or `none`:

```
struct Node {
    value: int
    left: Node?
    right: Node?
}
```

This is a binary search tree: every value to the left of a node is
smaller than it, and every value to the right is not. A field that may be
`none` is `none` unless it is given, so `Node(5)` is a leaf.

```
/// The tree n with v added. The tree given is not changed: the nodes on
/// the way down to the new one are made again, and the rest are shared.
fn insert(n: Node?, v: int) -> Node {
    if n == none { return Node(v) }
    if v < n.value {
        Node(n.value, insert(n.left, v), n.right)
    } else {
        Node(n.value, n.left, insert(n.right, v))
    }
}
```

`n` may be `none`, so `n.value` is not safe until that has been ruled
out. After `if n == none { return ... }`, the compiler knows that `n` is
a `Node` for the rest of the function. Skip the check, and the error
tells you what to write:

```
error: this is none, not a Node, so it has no field `value`
  at e10.rhom:4:12
  4 |     print(n.value)
    |            ^
  hint: it is a `Node?`, which may be none; check it first, as in `if x != none { ... }`
```

> **Coming from C or Java:** this is the null pointer, made honest. A
> plain `Node` is never none, a `Node?` says that it may be, and reading
> through a none is an error with a line number, not a crash.

![Inserting 30 makes new nodes for 50 and 20, and shares the node 70 with the old tree](figures/06-optional.svg)

`insert` builds a new tree and leaves the old one as it was, as `moved`
did for shapes. Only the nodes on the path are made again.

The other functions follow the tree's shape, each with the same first
line:

```
/// The values of the tree, smallest first.
fn in_order(n: Node?) -> [int] {
    if n == none { return [int]() }
    in_order(n.left) ++ [n.value] ++ in_order(n.right)
}

/// How many levels the tree has.
fn depth(n: Node?) -> int {
    if n == none { 0 } else { 1 + max(depth(n.left), depth(n.right)) }
}
```

`[int]()` is an empty array of ints. Any type can be optional: `int?`,
`str?`, `[float]?`. And `match` has a pattern for it, as in
`optional.rhom`:

```
/// One more than the number in the text, if it is a number.
fn next(text: str) -> int? {
    match parse_int(text) {
        none => none
        n => n + 1
    }
}
```

The arm `n` is a name, so it fits whatever is left, which here is an int.

`tree.rhom` puts fourteen random numbers in a tree, prints them in order,
and draws the tree with a `draw` that recurses as the others do:

```
$ rhom tree.rhom
[3, 17, 19, 21, 40, 47, 50, 53, 56, 62, 71, 90, 92, 97]
depth 5; has 50: true
```

![A binary tree of fourteen nodes, coloured from blue for small numbers to red for large](images/06-tree.png)

## Try it

1. Add a kind `Ring(centre, radius, pen)` to `Shape` in `shapes.rhom`.
   Read the compiler's error, then fix `draw`. Why did `count` not
   complain?
2. Write `recoloured(s, f)`, which gives the shape with every colour
   passed through the function `f`. Use it for an autumn wood.
3. Add `Sub` and `Pow(base: Expr, power: float)` to `Expr`, with their
   rules in `eval`, `show` and `slope`.
4. Write `size(e: Expr) -> int`, the number of nodes in a formula, and
   compare `slope(f)` before and after `tidy`.
5. Write `smallest(n: Node?) -> int?` for the search tree. What should it
   give for an empty tree?

Next: [Methods and operators](07-methods.md).
