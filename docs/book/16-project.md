# 16. A project: a flock

This last chapter builds one program from nothing, and uses most of the
book to do it: structs and vectors, an enum, typed arrays, modules and a
package, threads, the graphics card, a macro, and the live image. The
program is a flock of birds.

![A flock of coloured birds with trails, parting round a red hawk](images/16-flock.png)

In 1986 Craig Reynolds showed that a flock needs no leader and no plan.
Each bird, which he called a **boid**, looks only at the birds near it
and follows three rules. The flock is what happens when they all do.

![The three rules: keep apart from near neighbours, head the way the neighbours head, stay with the neighbours](figures/16-rules.svg)

The whole program is in `examples/book/16-project/flock`.

```
$ rhom run examples/book/16-project/flock -- picture     # writes flock.png
$ rhom run examples/book/16-project/flock                # opens a window
```

## The plan

Before any code, decide what the parts are and which part knows what.

![flock.rhom imports picture, tools and window; picture and window import boids; picture uses sketch and window uses gpu and math](figures/16-modules.svg)

- **`boids`** is the flock: where each boid is, and the rules. It draws
  nothing and knows nothing of windows. Everything hard is here, and all
  of it can be tried at the prompt.
- **`picture`** draws a flock on the `sketch` canvas of chapter 10, for a
  still picture. It needs no window, so it runs anywhere.
- **`window`** draws a flock with the graphics card, sixty times a second.
- **`tools`** holds a macro.
- **`flock`** is `main`: it reads the command line and calls one of the
  two.

The split between the model and its two views is the one from chapter
10's advice: a module that makes data, and modules that draw it. It also
gives an order of work. Get `boids` right with a picture first, since a
picture can be looked at for as long as you like. Open a window last.

The package file names what is needed, one package of ours and two of
Rhom's:

```
package(
    name: "flock",
    version: "0.1.0",
    main: "flock.rhom",
    needs: ["gpu", "math", "../../10-modules/sketch"])
```

## The model

```
pub struct Boid {
    at: vec2
    going: vec2         // its velocity: units a second
}

/// Things in the world that boids care about.
pub enum Thing {
    Food(at: vec2)
    Hawk(at: vec2)
}
```

A boid is two vectors. The world is the canvas's: 2 units high, with
`(0, 0)` in the middle.

The strengths of the rules could be numbers scattered through the code.
They are a struct with defaults instead, kept in one module `var`:

```
/// How strongly each rule pulls. `rules` is a `var`, so a running flock
/// can be given new ones.
pub struct Rules {
    see: float = 0.28           // how far a boid looks
    crowd: float = 0.07         // nearer than this is too near
    apart: float = 9.0          // rule 1: keep apart
    align: float = 1.8          // rule 2: head the same way
    together: float = 1.2       // rule 3: stay together
    hunger: float = 1.5         // towards food
    fear: float = 6.0           // away from a hawk
    speed: float = 0.55         // the fastest a boid flies
}

pub var rules = Rules()
```

This is a decision about the live image as much as about tidiness. These
eight numbers are what you will want to play with while the flock flies,
and a `var` is the thing a running program lets you change.

## The three rules

One function works out the pull on one boid from the others. It is the
inner loop of the program, so it has types throughout.

```
/// The pull on boid i from the boids it can see.
fn from_others(flock: [Boid], i: int, r: Rules) -> vec2 {
    let me = flock[i]
    var seen = 0
    var middle = vec2(0, 0)
    var heading = vec2(0, 0)
    var away = vec2(0, 0)
    for j in 0..flock.len {
        if j == i { continue }
        let to = flock[j].at - me.at
        let d = length(to)
        if d < r.see {
            seen += 1
            middle += flock[j].at
            heading += flock[j].going
            if d < r.crowd && d > 0 {
                away -= to / d * (1 - d / r.crowd)
            }
        }
    }
    if seen == 0 { return vec2(0, 0) }
    away * r.apart + (heading / seen - me.going) * r.align + (middle / seen - me.at) * r.together
}
```

The loop gathers three things about the neighbours within `r.see`: where
they are (`middle`), how they are flying (`heading`), and a push away
from each one that is too near, stronger the nearer it is. The last line
is the three rules, each a vector times its strength:

- `away * r.apart` keeps apart;
- `heading / seen - me.going` is the difference between the neighbours'
  average velocity and mine;
- `middle / seen - me.at` points from me to the middle of the neighbours.

Vector arithmetic keeps this short. With `x` and `y` written out it would
be twice as long and half as clear.

Food and hawks are an enum, so they are handled by `match`, and when a
third kind of thing is added the compiler will point here:

```
/// The pull on a boid from one thing.
fn from_thing(me: Boid, thing: Thing, r: Rules) -> vec2 {
    match thing {
        Food(at) => normalize(at - me.at) * r.hunger
        Hawk(at) => {
            let d = distance(at, me.at)
            if d < 0.6 { normalize(me.at - at) * r.fear * (1 - d / 0.6) } else { vec2(0, 0) }
        }
    }
}
```

A third pull keeps the flock in the world: a boid past the margin at an
edge is pushed back, harder the further out it is.

```
/// A push back inside for a boid that nears an edge of the world.
fn from_edges(at: vec2) -> vec2 {
    let room = vec2(half_width, 1.0) - vec2(0.15, 0.15)
    let low = max(-room - at, vec2(0, 0))       // how far past the left or bottom
    let high = max(at - room, vec2(0, 0))       // how far past the right or top
    (low - high) * 30
}
```

`max` of two vectors works part by part, so one line handles both the
left edge and the bottom, with no `if`.

## A step

```
/// The boid i, a moment `dt` later.
fn moved(flock: [Boid], things: [Thing], i: int, r: Rules, dt: float) -> Boid {
    let me = flock[i]
    var pull = from_others(flock, i, r) + from_edges(me.at)
    for thing in things {
        pull += from_thing(me, thing, r)
    }
    var going = me.going + pull * dt
    // never faster than `speed`, and never slower than half of it
    let pace = clamp(length(going), r.speed * 0.5, r.speed)
    going = normalize(going) * pace
    Boid(me.at + going * dt, going)
}

/// The whole flock a moment later. Each boid is worked out from the flock
/// as it was, so the cores can share the boids out between them.
pub fn step(flock: [Boid], things: [Thing], dt: float) -> [Boid] {
    let r = rules
    var next = [Boid](flock.len, Boid(vec2(0, 0), vec2(0, 0)))
    parallel_for(0, flock.len, fn(i) {
        next[i] = moved(flock, things, i, r, dt)
    })
    next
}
```

`moved` does not change a boid. It gives back a new one, as `moved` did
for shapes in chapter 6. That choice pays in `step`. Every boid of the
new flock is computed from the old flock, which nobody is changing, and
each thread writes a different element of `next`. Chapter 12's rule for
threads, no two of them changing the same thing, holds without a mutex,
and `parallel_for` shares the work out over every core.

Had `step` moved the boids in place, boid 7 would see some neighbours
that had already moved and some that had not, the answer would depend on
the order, and threads would make it depend on luck.

`step` copies `rules` into a local, `r`, once. A struct is a value, so
all the boids of one step use the same rules even if you change `rules`
while the step runs.

## Try it before drawing it

Nothing has been drawn, and the model can already be tested. `order`
measures the flock with one number:

```
/// How much the flock agrees on a heading: 0 is every which way, 1 is as one.
pub fn order(flock: [Boid]) -> float {
    var sum = vec2(0, 0)
    for b in flock {
        sum += normalize(b.going)
    }
    length(sum) / flock.len
}
```

At the prompt, in a directory with a copy of `boids.rhom`:

```
main> import boids { Thing, scatter, step, order }
main> seed(4)
main> var flock = scatter(200)
main> let nothing: [Thing] = []
main> fn fly(n) { for i in 0..n { flock = step(flock, nothing, 1 / 60.0) } }
fly
main> fly(600)
main> order(flock)
0.18627077102661133
```

After ten seconds of flying, 200 boids agree a little. Now go into the
module and turn up the second rule:

```
main> in boids
boids> rules.align = 8.0
boids> rules.see = 0.5
boids> in main
main> fly(600)
main> order(flock)
0.9879251098632813
```

The flock flies almost as one. Only the module `boids` may assign to its
own variables, which is why the session goes `in boids` first. Another
module that tries gets an error with the way out:

```
error: `boids.` names something in the module `boids`, and only that module can assign to its variables
  at window.rhom:73:5
  73 |     boids.half_width = gpu.aspect()
     |     ^
  hint: call a function of `boids` that changes it
```

So `boids` has a small function, `set_world`, for the one variable that
the window needs to set.

## A still picture

`picture.rhom` is short, because `sketch` does the drawing.

```
import sketch { Canvas, Pen, disc, line }
import sketch.colour { hue }
import boids { Boid, Thing, Food, Hawk }

/// A boid's colour says which way it is going.
pub fn colour_of(b: Boid) -> vec3 {
    hue(atan2(b.going.y, b.going.x) / TAU)
}

/// A faint dot where a boid is: drawn step after step, these make a trail.
pub fn trace(c: Canvas, flock: [Boid]) {
    for b in flock {
        c.disc(b.at, 0.006, colour_of(b) * 0.45)
    }
}

/// A boid is a dot with a tail that points back the way it came.
pub fn draw(c: Canvas, b: Boid) {
    let colour = colour_of(b)
    c.line(b.at, b.at - normalize(b.going) * 0.07, Pen(colour * 0.8, 0.012))
    c.disc(b.at, 0.018, colour)
}

pub fn draw(c: Canvas, thing: Thing) {
    match thing {
        Food(at) => c.disc(at, 0.03, vec3(0.95, 0.95, 0.85))
        Hawk(at) => c.disc(at, 0.05, vec3(0.9, 0.2, 0.2))
    }
}
```

`draw` has two definitions, one for a `Boid` and one for a `Thing`, and a
call picks by the type of what it is given (chapter 7). Colouring each
boid by its heading turns out to be the most useful thing in the picture:
a group that flies together is one colour, and you can see groups form.

## A macro for timing

How long does a step take? Chapter 15's `timed!` prints a line each time,
which is no use sixty times a second. This one adds the time to a
variable of the caller's:

```
/// Run the block and add the milliseconds it took to the variable `total`.
/// The block's value is the value of the whole.
pub macro measure(total, body) {
    quote {
        let start = clock()
        let result = $body
        $total = $total + (clock() - start) * 1000
        result
    }
}
```

It has to be a macro. A function could not assign to the caller's
variable, and would be handed the value of the block after it had run,
with nothing left to time. `start` and `result` are the quote's own
names, so they cannot collide with anything in the code around the call.

`flock.rhom` uses it for the still picture:

```
import sketch { canvas, save }
import boids { Thing, Food, Hawk, scatter, step, order }
import picture { draw, trace }
import tools { measure! }
import window

/// A still picture: the flock after ten seconds, with the trails of the
/// last second, and a hawk it has had to fly round.
fn still() {
    seed(4)
    var flock = scatter(240)
    let things: [Thing] = [Hawk(vec2(0.4, 0.1))]
    let c = canvas(960, 480, ground: vec3(0.06, 0.08, 0.12))

    var spent = 0.0
    for n in 0..600 {
        flock = measure!(spent) { step(flock, things, 1 / 60.0) }
        if n >= 540 { c.trace(flock) }
    }
    for thing in things { c.draw(thing) }
    for b in flock { c.draw(b) }
    c.save("flock.png")
    print("{flock.len} boids, 600 steps at {spent / 600:.2} ms each; order {order(flock):.2}")
}
```

```
$ rhom run examples/book/16-project/flock -- picture
240 boids, 600 steps at 0.73 ms each; order 0.19
```

That is the picture at the top of the chapter, and a number to watch.
Each boid looks at every other, so the work grows with the square of the
flock: 240 boids are 57,600 pairs a step. At 0.73 ms a step, on the
twelve cores of the machine this was written on, there is room in a
sixtieth of a second for a far bigger flock.

## A window

`window.rhom` draws the same flock with the `gpu` package of chapter 14.
A boid is a dart of two triangles, drawn once for each boid with a matrix
that puts it in its place.

```
struct Scene { transform: mat4, tint: vec4 }

// A dart that points along +x, about 1 long.
let dart = [0.6, 0.0,   -0.4, 0.3,   -0.2, 0.0,
            0.6, 0.0,   -0.2, 0.0,   -0.4, -0.3]

/// Where and which way a boid is drawn: scale, then turn, then move.
fn place(b: Boid, view: mat4) -> mat4 {
    view * math.from_translation(vec3(b.at, 0))
         * math.from_rotation_z(atan2(b.going.y, b.going.x))
         * math.from_scale(vec3(size, size, 1))
}
```

Read `place` from the right, as chapter 14 taught: the dart is made
small, turned to its boid's heading, moved to its boid's place, and then
`view` squeezes the world's width into the window.

The mouse puts things in the world, and here the enum earns its keep
again:

```
/// What the mouse buttons put in the world.
fn things() -> [Thing] {
    var all: [Thing] = []
    if gpu.button(1) { all.push(Food(pointer())) }
    if gpu.button(3) { all.push(Hawk(pointer())) }
    all
}
```

The loop is chapter 14's, with `step` in the middle:

```
var flock = scatter(count)
var spent = 0.0
while gpu.running() && (frames == none || gpu.frame() < frames) {
    if pressed(gpu.KEY_SPACE) { paused = !paused }
    if pressed(gpu.KEY_R) { flock = scatter(min(count, 1000)) }
    if !paused {
        flock = measure!(spent) { step(flock, things(), min(gpu.step(), 0.05)) }
    }

    // the world is 2 high and as wide as the window makes it
    set_world(gpu.aspect())
    let view = math.from_scale(vec3(1 / gpu.aspect(), 1, 1))
    for i in 0..flock.len {
        gpu.write(scenes[i], Scene(place(flock[i], view), vec4(colour_of(flock[i]), 1)))
    }
    if gpu.begin(clear: vec4(0.004, 0.006, 0.012, 1)) {
        for i in 0..flock.len { gpu.draw(pipeline, mesh, bindings: groups[i]) }
        gpu.end()
    }
    if gpu.frame() % 60 == 0 {
        gpu.title("Rhom: {flock.len} boids, {spent / 60:.2} ms a step, order {order(flock):.2}")
        spent = 0.0
    }
}
```

- `gpu.step()` is the time since the last picture, so the flock flies at
  the same speed on a slow machine. The `min` stops one long pause from
  flinging every boid across the world.
- Once a second the title bar shows what `measure!` gathered, and the
  flock's order.
- `colour_of` comes from `picture`, so the window and the still picture
  agree on colours.

![The window: three hundred small darts in loose groups, each group one colour](images/16-window.png)

Hold the left button and the flock streams to the pointer. Hold the right
one and it opens round the hawk and closes behind it.

## Tuning it live

This is the part the whole design was for. Open `flock.rhom` in rayed and
start the program with Run (`SPC m r r`), as in chapter 11. The window
opens and the flock flies. Open `boids.rhom` beside it. Now, with the
window still open:

- **Change a rule.** In the `Rules` struct, make `align` `6.0`, put the
  cursor on the line `pub var rules = Rules()`, and send both forms with
  `C-M-x`. Sending a `var` form runs its initialiser again, so the flock
  gets the new rules at its next step. Within a second the scattered
  groups pull into streams.
- **Change a function.** Make `from_thing` treat food as something to
  circle instead of something to reach, and send it. `step` calls
  `from_thing` through its name, so the next step uses the new one. No
  boid loses its place.
- **Change the drawing.** In `window.rhom`, give `dart` another shape, or
  make `place` scale a boid by its speed, and send it.
- **Add a field.** Give `Boid` a field with a default, `age: float = 0.0`,
  and send the struct. The boids that are flying are brought over to the
  new struct, each with an `age` of 0, and the functions that use `Boid`
  are compiled again (chapter 11).
- **Break it.** Make `from_others` divide by `seen` before checking that
  it is not 0. The debugger opens on the frame, with `i`, `seen` and
  `flock` there to look at. Fix the function, send it, and restart the
  frame with `r`. The flock flies on.

At no point was the program stopped. A flock is the kind of program where
this matters most: its behaviour comes out of eight numbers in ways
nobody can predict, and the only way to find good numbers is to watch.

When the flock is as you want it, the image is not what you keep. The
source files are. Put the numbers you found into the defaults of `Rules`.

## Where to take it

The exercises are bigger this time. Each is a small project.

1. **A real hawk.** Add a kind `Hunter(at: vec2, going: vec2)` to `Thing`
   that chases the nearest boid. The compiler will list the `match`es to
   extend. `step` will need to move things as well as boids.
2. **Bigger flocks.** Each boid looks at every other. Sort the boids into
   a grid of squares `see` wide (a map from a cell to an array of
   indices, or one array for each cell), and look only in a boid's own
   square and the eight round it. Measure with `measure!` before and
   after, at 300 boids and at 3000.
3. **Obstacles.** Add `Wall(a: vec2, b: vec2)`. Chapter 5's
   `distance_to_line` is most of the steering.
4. **Trails in the window.** Keep the last twenty places of each boid and
   draw them as fading darts.
5. **Record it.** `gpu.capture()` gives a frame as an image. Save one
   every second frame, numbered, and you have the frames of a film.
6. **Three dimensions.** Make `at` and `going` `vec3`. Surprisingly little
   of `boids.rhom` changes; `window.rhom` needs a camera from chapter 14.

## The end of the book

You have seen all of Rhom that there is today. The appendices are for
looking things up: [Rhom at a glance](a-glance.md) has the whole language
on a few pages, and [Coming from another language](b-coming-from.md) has
the habits that bite.

The best next step is a program of your own. Start it small, keep it
running, and change it while it runs.
