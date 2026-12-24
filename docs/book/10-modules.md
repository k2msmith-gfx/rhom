# 10. Modules and packages

A program of any size is more than one file. In Rhom a file is a
**module**, and a directory of modules with a name is a **package**. In
this chapter the canvas that has grown since chapter 5 becomes a package
called `sketch`, and a second package, a program, uses it to draw a
poster.

![Seven flowers on stems, each a ring of petals in its own colour](images/10-poster.png)

## A file is a module

You have already used one. In chapter 6 every program began like this:

```
import canvas { Canvas, Pen, canvas, disc, line, save }
```

`import canvas` loads the file `canvas.rhom` from the directory of the
file that asks. The module's name is the file's name without `.rhom`. A
file in a directory below has a dot in its name: `import scene.camera`
loads `scene/camera.rhom`.

A module is loaded once, however many files import it. Loading runs its
top-level forms in order, so its `let`s and `var`s have their values
before anything that imported it goes on.

## pub

Names are private to their module unless marked `pub`.

```
pub struct Canvas {
    img
    /// pixels to a unit
    scale: float
}

pub fn disc(c: Canvas, centre: vec2, radius: float, colour: vec3) {
    ...
}

fn paint(c: Canvas, x: int, y: int, colour: vec3, cover: float) {
    ...
}
```

`pub` goes before `fn`, `struct`, `enum`, `let`, `var` and `macro`. A
struct's fields are as public as the struct.

![The module sketch offers its pub names; paint and distance_to_line stay inside](figures/10-pub.svg)

Another module that reaches for a private name gets this:

```
error: `paint` is private to the module `sketch`
  at poster.rhom:15:11
  15 |     sketch.paint(1)
     |           ^
  hint: to use it from other modules, write `pub` before its definition in `sketch`
```

Private is the default for a reason. `paint` could change its parameters
tomorrow and no other file would need to know. What is `pub` is a promise
to the files that import it, so make it short.

## Three ways to import

| You write | You then say | Use it when |
| --- | --- | --- |
| `import canvas` | `canvas.disc(c, p, r, col)` | you use a few names, seldom |
| `import sketch.colour as colour` | `colour.navy` | the module's name is long, or you want a better one |
| `import canvas { Canvas, disc }` | `disc(c, p, r, col)`, `c.disc(p, r, col)` | you use the names all the time |

There is no way to import everything a module has. A reader of your file
can always find where a name came from: it is defined in the file, or it
is in a brace list at the top, or it has the module's name before a dot.

The dot call, `c.disc(...)`, looks `disc` up among the names in scope, so
it needs the third form. With only `import canvas`, write
`canvas.disc(c, ...)`.

Two imports that bring in the same name are an error at the import, not a
silent win for the last one:

```
error: `shade` is already imported from `sketch.colour`
  at poster.rhom:10:16
  10 | import other { shade }
     |                ^
  hint: import one of the two modules without the braces, and write its name before the dot
```

> **Coming from Python:** there is no `from m import *`, and importing a
> module does not run it as a script: `main` is called only in the file
> you gave to `rhom`. **From C:** there are no headers. `pub` on the
> definition is the declaration.

## Modules at the prompt

The prompt works inside one module at a time, and shows its name. `in`
changes it.

```
$ cd examples/book/06-enums
$ rhom
main> import canvas as cv
main> cv.polygon(vec2(0, 0), 1.0, 3)
[vec2(0.0, 1.0), vec2(0.8660254, -0.5), vec2(-0.8660254, -0.5)]
main> cv.distance_to_line(vec2(0, 1), vec2(-1, 0), vec2(1, 0))
error: `distance_to_line` is private to the module `canvas`
  at <repl>:1:3
  1 | cv.distance_to_line(vec2(0, 1), vec2(-1, 0), vec2(1, 0))
    |   ^
  hint: to use it from other modules, write `pub` before its definition in `canvas`
main> in canvas
canvas> distance_to_line(vec2(0, 1), vec2(-1, 0), vec2(1, 0))
1.0
canvas> in main
main> reload canvas
```

Inside `canvas` you see its private names, which is how you try a helper
function that the rest of the program cannot reach. `reload canvas` reads
the file again after you have edited it. Chapter 11 does much more with
this.

## A package

`canvas.rhom` sat beside the programs that used it. That stops working
when programs in other directories want it. A package gives a set of
modules a name that any program can ask for.

A package is a directory with a file `package.rhom` in it:

```
examples/book/10-modules/
    sketch/
        package.rhom
        sketch.rhom       the canvas: module sketch
        shapes.rhom       Shape, draw, moved, scaled: module sketch.shapes
        colour.rhom       named colours, hue, shade: module sketch.colour
    poster/
        package.rhom
        poster.rhom       the program
        petals.rhom       a module of the program's own
```

```
// The package `sketch`: a canvas, shapes and colours for 2D drawings.
// It needs no other package.
package(
    name: "sketch",
    version: "0.1.0",
    main: "sketch.rhom",
    needs: [])
```

- `name` is what other packages call it.
- `main` is the file that `import sketch` loads.
- `needs` lists the packages this one uses.

The file is Rhom syntax, so a mistake in it is reported as any other.

The three modules of `sketch` are the code you know. `sketch.rhom` is
chapter 6's `canvas.rhom`. `shapes.rhom` is the `Shape` enum with `draw`,
`count`, `moved` and `scaled`, each now `pub`, and it starts by importing
its own package's main module:

```
import sketch { Canvas, Pen, disc, line, outline, polygon }
```

`colour.rhom` is new, and shows that values can be public too:

```
pub let navy  = vec3(0.15, 0.20, 0.30)
pub let blue  = vec3(0.18, 0.44, 0.71)
pub let gold  = vec3(0.98, 0.78, 0.20)

/// One part of a hue's colour: a wave that is 1 for a third of the circle.
fn part(turns: float) -> float {
    let t = turns - floor(turns)       // the fraction: where in the circle
    clamp(abs(t * 6 - 3) - 1, 0.0, 1.0)
}

/// The colour at a place round the colour circle. `turns` 0 is red, a
/// third green, two thirds blue. `rich` 0 is grey; `light` 0 is black.
pub fn hue(turns: float, rich: float = 0.7, light: float = 0.9) -> vec3 {
    let pure = vec3(part(turns), part(turns + 2.0 / 3), part(turns + 1.0 / 3))
    mix(vec3(1, 1, 1), pure, rich) * light
}
```

## A program that needs it

The poster is a package too, and its `package.rhom` names what it needs:

```
package(
    name: "poster",
    version: "0.1.0",
    main: "poster.rhom",
    needs: ["../sketch"])
```

A need with a `/` in it is the directory of a package of yours, from the
directory of this file. A need without one is a package that comes with
Rhom. `rhom packages` lists those: `gltf`, `gpu`, `math`, `sdl` and
`wgpu`, which chapters 13 and 14 use.

![The package poster needs the package sketch; its two modules import sketch's three](figures/10-packages.svg)

The prompt knows about packages too. Started in a package's directory, or
given one of its files with `,load`, it reads `package.rhom` and can
import what the package needs:

```
$ cd examples/book/10-modules/poster
$ rhom
main> import sketch.colour as colour
main> colour.hue(0.25)
vec3(0.585, 0.9, 0.27)
```

A program can import only the packages its file names. Ask for another
and the error says which line to add:

```
error: there is no module `gpu`
  at poster.rhom:9:1
  9 | import gpu
    | ^
  hint: `gpu` is a package that comes with Rhom: add "gpu" to `needs` in package.rhom
```

Here is the program.

```
import sketch { Pen, canvas, save }
import sketch.shapes { Shape, Line, draw }
import sketch.colour as colour
import petals { Flower }

/// How many flowers have been drawn; `var`, since it changes.
var drawn = 0

fn main() {
    seed(11)
    let c = canvas(480, 240, ground: colour.navy)

    // a row of stems, and a flower on each
    for i in 0..7 {
        let x = -1.65 + i * 0.55
        let top = vec2(x, random(-0.1, 0.5))
        let stem: Shape = Line(vec2(x, -1), top, Pen(colour.shade(colour.green, 0.8), 0.02))
        c.draw(stem)
        c.draw(Flower(top, petals: random(5, 12), size: random(0.18, 0.3), turns: i / 7.0))
        drawn += 1
    }
    c.save("poster.png")
    print("{drawn} flowers")
}
```

Its four imports show every form:

- `import sketch { ... }` is the package's main file.
- `import sketch.shapes { ... }` is the file `shapes.rhom` in that
  package. The kinds of an enum are imported by name, like anything else.
- `import sketch.colour as colour` gives a short qualifier.
- `import petals { Flower }` is not a package: no package of that name is
  needed, so it is the file `petals.rhom` beside this one.

`drawn` is a top-level `var`: state that belongs to the module and lasts
as long as the program.

```
$ rhom run examples/book/10-modules/poster
7 flowers
```

`rhom run DIR` runs the package in a directory: it reads `package.rhom`,
loads the main file and calls `main`. Inside the directory, `rhom run`
alone does the same. `rhom new NAME` makes a directory with a package
file and a main file that runs, which is the quick way to start.

## Adding to a function from another module

Look again at the loop. `c.draw(stem)` draws a `Shape`, and the next line
gives `draw` a `Flower`, which `sketch` has never heard of. This is
`petals.rhom`:

```
import sketch { Canvas, around }
import sketch.shapes { Shape, Disc, Group, draw }
import sketch.colour { hue, shade, gold }

pub struct Flower {
    at: vec2
    petals: int = 8
    size: float = 0.25
    /// where its colour is on the colour circle
    turns: float = 0.0
}

/// The flower as a Shape: a ring of discs, and one in the middle.
pub fn shape(f: Flower) -> Shape {
    var parts: [Shape] = []
    for i in 0..f.petals {
        let at = around(f.at, f.size * 0.6, i / float(f.petals))
        parts.push(Disc(at, petal_size(f), hue(f.turns)))
    }
    parts.push(Disc(f.at, f.size * 0.35, shade(gold, 0.95)))
    Group(parts)
}

/// A flower has a draw of its own. It joins the `draw` that came from
/// sketch.shapes, so `c.draw(x)` works for shapes and flowers alike.
fn draw(c: Canvas, f: Flower) {
    c.draw(f.shape())
}
```

`petals` imported `draw` by name and then defined a `draw` with other
parameter types. That does not hide the imported function. It adds a case
to it. From then on there is one `draw`, which does one thing for a
`Shape` and another for a `Flower`, in every module that has the name.

One rule keeps this from becoming a mess: **the new case must have a
parameter of a type that the module itself defines.** `petals` defines
`Flower`, so it may say how a `Flower` is drawn. The first version of the
poster had this `draw` in `poster.rhom`, which does not define `Flower`,
and Rhom refused:

```
error: `draw` is a function of the module `sketch.shapes`, and this definition would change what it does
  at poster.rhom:15:1
  15 | fn draw(c: Canvas, f: Flower) {
     | ^
  hint: give your function another name. To make `draw` work for a struct of this module, give a parameter that struct's type
```

So two modules that know nothing of each other can never both define the
same case. A function with several definitions chosen by the types of its
arguments is the subject of chapter 7, where it gave `Complex` its `+`.
Operators work across modules in the same way.

## How to split a program

Some advice, since the language will let you do anything.

- **Start with one file.** Split when a part has a name you can say: "the
  canvas", "the colours".
- **A module that makes data and a module that draws it** is a split that
  lasts. `petals` knows what a flower is; `sketch` knows how to put discs
  on pixels; neither knows the other's business.
- **Keep `pub` short.** Every public name is something you cannot change
  freely.
- **Put state in few places.** A top-level `var` is visible to its whole
  module and changes under everyone. One or two for a program is plenty.
- Two modules may import each other. It is allowed; it is seldom a sign
  of a good split.

## Try it

1. Add a module `sketch/text.rhom` with chapter 4's font and `write`,
   drawing on a `Canvas`, and sign the poster.
2. Make a package of your own with `rhom new garden`, give it
   `needs: ["../sketch"]`, and draw the wood of chapter 6 from it.
3. In `petals.rhom`, add a `struct Bud` and its `draw`. Does `poster.rhom`
   need a new import to draw one?
4. Take `pub` off `hue` and run the poster. Read the error, and put it
   back.
5. At the prompt in `06-enums`, go `in canvas` and call `paint` on a
   canvas of your own. Then change `paint` in the file, `reload canvas`,
   and call it again.

Next: [The live image](11-live-image.md).
