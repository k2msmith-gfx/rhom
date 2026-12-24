# 14. The graphics card

The plasma of the last chapter worked out 153,600 pixels on the processor,
sixty times a second, and that was near the limit. A graphics card works
out millions, because it is built for one job: take triangles, decide
which pixels they cover, and run a small program for each of those pixels,
all at once.

In this chapter you will draw a triangle, then a square with a colour at
each corner, then a cube that turns in front of a camera, then a field of
eighty-one cubes that rise and fall in a wave while you move around them
with the mouse. At the end you will save what the card drew as a picture.

Two packages that come with Rhom do the work: `gpu`, which opens a window
and draws in it, and `math`, which makes the matrices. Both are written in
Rhom, on top of the C libraries SDL3 and WebGPU, in the way chapter 13
showed. The programs are in `examples/book/14-gpu`.

## How a card draws

![Mesh, vertex shader, rasteriser, fragment shader, picture](figures/14-pipeline.svg)

Four words carry the whole chapter.

- A **mesh** is a list of corners, called vertices, that lives on the
  card. Each vertex is a row of numbers: a position, and whatever else you
  want to say about that corner. Every three vertices make a triangle.
- A **shader** is the program the card runs. It has two functions. The
  **vertex** function runs once for each corner and answers "where on the
  screen is this?". The card then finds the pixels inside each triangle,
  and the **fragment** function runs once for each of those and answers
  "what colour is this pixel?".
- A **pipeline** is a shader made ready to draw, together with how a
  vertex's row of numbers divides up.
- A **uniform** is a value your Rhom program sets, which every corner and
  every pixel of a draw can read: a matrix, a colour, the time.

Shaders are not written in Rhom. They are written in WGSL, WebGPU's shader
language, and given to `gpu` as text. You need very little of it, and it
will look familiar: it has `vec3f` where Rhom has `vec3`, statements end
in `;`, and types are not optional.

## A triangle

Here is all of `triangle.rhom` that matters:

```
import gpu

let shader = """
    @vertex fn vertex(@location(0) at: vec3f) -> @builtin(position) vec4f {
        return vec4f(at, 1.0);
    }

    @fragment fn fragment() -> @location(0) vec4f {
        return vec4f(1.0, 0.3, 0.05, 1.0);
    }
    """

// Three corners, each an x, a y and a z. The window goes from -1 to 1
// both ways, with y up, whatever its size in pixels.
let corners = [
     0.0,  0.7, 0,
    -0.6, -0.5, 0,
     0.6, -0.5, 0]

let background = vec4(0.012, 0.014, 0.022, 1)

fn run(frames: int? = none) {
    if !gpu.open("Rhom: a triangle", 640, 480) { return 0 }
    let pipeline = gpu.pipeline(shader, attributes: [3])
    let triangle = gpu.mesh(corners)
    while gpu.running() && (frames == none || gpu.frame() < frames) {
        if gpu.begin(clear: background) {
            gpu.draw(pipeline, triangle)
            gpu.end()
        }
    }
    let drawn = gpu.frame()
    gpu.close()
    drawn
}
```

```
$ rhom examples/book/14-gpu/triangle.rhom
```

![An orange triangle](images/14-triangle.png)

The first run takes a few seconds before the window appears, while Rhom
compiles the parts of `gpu` and WebGPU that the program uses. Esc closes
the window.

Read the shader first. The text between `"""` and `"""` goes to the card
untouched (chapter 4: nothing has a special meaning between triple
quotes).

- `@location(0) at: vec3f` is the first group of numbers in a vertex. The
  vertex function returns the corner's place as a `vec4f`; for now the
  fourth number is 1.
- `@builtin(position)` marks that result as the position, which is the one
  thing a vertex function must give.
- The fragment function returns a colour as red, green, blue and alpha.
  This one gives every pixel the same orange.

Then the Rhom side:

- `gpu.open(title, width, height)` opens the window and gets the card
  ready. It is false if it could not, having printed why.
- `gpu.pipeline(shader, attributes: [3])` makes the shader ready.
  `attributes` says how a vertex's row divides: here, one group of three
  numbers, which becomes `@location(0)`.
- `gpu.mesh(corners)` puts the numbers on the card.
- `gpu.running()` is called once for every picture. It reads the keys and
  the mouse, and becomes false when the window is to close.
- `gpu.begin`, `gpu.draw`, `gpu.end` make one picture. `begin` clears to a
  colour, and is false at the odd moment when the window has nothing to
  draw into, such as while it is being resized; then you skip the picture.
  `end` shows it, and waits for the screen, so the loop runs at the
  screen's rate.
- `gpu.close()` gives everything back.

Positions here are not pixels. The window runs from -1 on the left to 1 on
the right and from -1 at the bottom to 1 at the top, whatever its size.
Stretch the window and the triangle stretches with it. The camera, later,
will put that right.

> **Colours are light.** The numbers a shader gives are amounts of light,
> and the card converts them to what the screen needs. The step from 0 to
> 0.1 is far more visible than the step from 0.9 to 1, so a background of
> `0.1, 0.1, 0.1` is not nearly black but a mid grey. That is why the
> background above looks so small in numbers.

### When the shader is wrong

A mistake in WGSL is found by WebGPU, not by Rhom, when the pipeline is
made. Leave out a `;` and you get this, and `gpu.pipeline` returns `none`:

```
WebGPU: Validation Error

Caused by:
  In wgpuDeviceCreateShaderModule

Shader '' parsing error: expected `;`, found "}"
  ┌─ wgsl:3:1
  │
3 │ }
  │ ^ expected `;`



WebGPU: Validation Error

Caused by:
  In wgpuDeviceCreateRenderPipeline
    Error matching ShaderStages(VERTEX) shader requirements against the pipeline
      ShaderModule with '' label is invalid

gpu: the pipeline could not be made; the message from WebGPU above says why
```

The first message is the one to read; the second only says that a
pipeline cannot be made from a shader that did not compile. The line
number counts from the start of the shader text. The program goes
on: drawing with a pipeline that is `none` draws nothing, so the window
stays open and empty while you fix the shader.

## A square: shared corners, and a colour at each

A square is two triangles. Written as six vertices, two of its corners
would be there twice. Instead `square.rhom` lists the four corners once
and then names them by number:

```
// Four corners: a position of two numbers, then a colour of three.
let corners = [
    -0.6, -0.6,   0.9, 0.2, 0.2,       // 0: bottom left, red
     0.6, -0.6,   0.2, 0.8, 0.3,       // 1: bottom right, green
     0.6,  0.6,   0.2, 0.4, 1.0,       // 2: top right, blue
    -0.6,  0.6,   1.0, 0.9, 0.2]       // 3: top left, yellow

// Two triangles, by the numbers of their corners.
let triangles = [0, 1, 2,  0, 2, 3]
```

```
let pipeline = gpu.pipeline(shader, attributes: [2, 3])
let square = gpu.mesh(corners, indices: triangles)
```

A vertex is now five numbers, and `attributes: [2, 3]` divides them: two
for `@location(0)`, three for `@location(1)`. The shader takes both, and
passes the colour on:

```
struct Corner {
    @builtin(position) at: vec4f,
    @location(0) colour: vec3f,
}

@vertex fn vertex(@location(0) at: vec2f, @location(1) colour: vec3f) -> Corner {
    return Corner(vec4f(at, 0.0, 1.0), colour);
}

@fragment fn fragment(corner: Corner) -> @location(0) vec4f {
    return vec4f(corner.colour, 1.0);
}
```

![A square whose four corners are red, green, blue and yellow](images/14-square.png)

The vertex function ran four times, once for each corner. The fragment
function ran about 80,000 times, and each time `corner.colour` was
different: the card blends whatever the vertex function returns across
the triangle, so a pixel halfway between a red corner and a blue one gets
half of each. This blending is how every value reaches a pixel. Colours
today; in your own later work, directions and texture coordinates.

Look closely and you can see the diagonal where the two triangles meet:
each blends only its own three corners.

## Three dimensions

A cube has corners in three dimensions, and a screen has two. Getting from
one to the other is done by matrices, in three steps.

![From the cube's own space to the world, to the camera, to the window](figures/14-spaces.svg)

- **Model**: the mesh is made once, around its own middle. The model
  matrix puts it in the world: this big, turned so, standing there.
- **View**: the world, moved so that the camera is at the middle looking
  along -z. Moving the camera left is the same as moving the world right.
- **Projection**: makes far things smaller and squeezes what the camera
  can see into the window's -1 to 1.

Multiplied together they are one `mat4`, and the vertex function's whole
job becomes one multiplication.

### The order of a chain

Rhom's matrices follow the usual convention of graphics: the vector stands
on the right, so the matrix nearest to it reaches it first. A chain reads
from right to left.

![Scale, then turn, then move; and what happens in another order](figures/14-transform-order.svg)

You can see it in numbers without opening a window. `order.rhom` follows
one corner, `(1, 0, 0)`, through a chain:

```
let scale = math.from_scale(vec3(0.5, 0.5, 0.5))
let turn = math.from_rotation_z(radians(90))
let move = math.from_translation(vec3(3, 0, 0))
let corner = vec3(1, 0, 0)

// The matrix on the right reaches the corner first.
show(math.transform_point3(scale, corner))
show(math.transform_point3(turn * scale, corner))
show(math.transform_point3(move * turn * scale, corner))

// Moved first, then turned: it swings around the middle instead.
show(math.transform_point3(turn * move * scale, corner))
```

```
$ rhom examples/book/14-gpu/order.rhom
vec3(0.50, 0.00, 0.00)
vec3(0.00, 0.50, 0.00)
vec3(3.00, 0.50, 0.00)
vec3(0.00, 3.50, 0.00)
```

Halved, then turned a quarter of the way round onto the y axis, then moved
3 along x. In the last line the move came before the turn, so the turn
swung the corner, 3 and a half from the middle, right round onto the y
axis. Almost always you want `move * turn * scale`.

The same file checks the camera. A camera 5 back from the middle should
see the middle 5 in front of it, along -z:

```
let view = math.look_at_rh(vec3(0, 0, 5), vec3(0, 0, 0), vec3(0, 1, 0))
show(math.transform_point3(view, vec3(0, 0, 0)))
```

```
vec3(0.00, 0.00, -5.00)
```

`math` uses the names of glam, a Rust library, and every function in it is
tested against glam's own answers. `_rh` means right-handed: x to the
right, y up, z towards you.

> **Coming from OpenGL:** the conventions are WebGPU's. Depth runs from 0
> at the near plane to 1 at the far one, not from -1 to 1. Matrices are
> stored column by column, as in GLSL.

### The cube

`cube.rhom` has one function for each of the three steps:

```
/// Model: where the cube is in the world. The last matrix reaches the cube
/// first, so it is scaled, then turned, then moved.
fn model(time) {
    math.from_translation(vec3(0, 0.3 * sin(time * 2), 0))
        * math.from_rotation_y(time)
        * math.from_scale(vec3(0.8, 0.8, 0.8))
}

/// View: the world as the camera sees it, from a point on a ball around
/// the middle.
fn view() {
    let eye = vec3(sin(around) * cos(above), sin(above), cos(around) * cos(above)) * 5
    math.look_at_rh(eye, vec3(0, 0, 0), vec3(0, 1, 0))
}

/// Projection: far things smaller, and the window's shape allowed for.
fn projection() {
    math.perspective_rh(radians(45), gpu.aspect(), 0.1, 100.0)
}
```

- `look_at_rh(eye, target, up)` is a camera at `eye` that looks at
  `target`, with `up` saying which way is up for it.
- `perspective_rh(angle, aspect, near, far)` takes the angle the camera
  sees from top to bottom, the window's width over its height, and the
  nearest and furthest distances that are drawn. `gpu.aspect()` is what
  stops a stretched window from stretching the cube.

### Uniforms

The matrix changes with every picture, so it cannot be part of the mesh.
It is a uniform. On the Rhom side it is a struct; in the shader, a struct
with the same fields in the same order:

```
struct Scene { transform: mat4, tint: vec4 }
```

```
struct Scene {
    transform: mat4x4f,
    tint: vec4f,
}
@group(0) @binding(0) var<uniform> scene: Scene;

@vertex fn vertex(@location(0) at: vec3f, @location(1) colour: vec3f) -> Corner {
    return Corner(scene.transform * vec4f(at, 1.0), colour);
}

@fragment fn fragment(corner: Corner) -> @location(0) vec4f {
    return vec4f(corner.colour, 1.0) * scene.tint;
}
```

Three calls connect them:

```
let scene = gpu.uniform(size_of(Scene))
let pipeline = gpu.pipeline(shader, attributes: [3, 3], uniforms: [scene], cull: true)
```

```
gpu.write(scene, Scene(projection() * view() * model(gpu.time()), vec4(1, 1, 1, 1)))
```

`gpu.uniform(bytes)` makes room on the card. `uniforms: [scene]` ties it
to `@binding(0)`; a second uniform in the list would be `@binding(1)`.
`gpu.write` copies a value into it, here once for every picture, before
`begin`.

`gpu.write` sends the struct's bytes as C lays them out (chapter 13), and
the shader reads them as WGSL lays them out. For `mat4`, `vec4` and `f32`
fields the two agree. For `vec3` they do not: C packs a `vec3` into 12
bytes, while WGSL starts every `vec3f` on a multiple of 16. `order.rhom`
shows the difference in size:

```
struct Loose { light: vec3, tint: vec3, transform: mat4 }
struct Tight { transform: mat4, light: vec4, tint: vec4 }
```

```
print(size_of(Loose), size_of(Tight))
```

```
88 96
```

The shader would expect 96 bytes for either, and would read `Loose`'s
tint from the wrong place. So keep to this rule: **a uniform struct has
only `mat4`, `vec4` and `f32` fields**, largest first. A direction or a
colour goes in a `vec4` with a spare last number.

### The mesh, and which side is the back

```
// The eight corners: a position, then a colour. Each corner's colour is
// its own position, with -1 as no light and 1 as full.
let corners = [
    -1, -1, -1,   0, 0, 0,
     1, -1, -1,   1, 0, 0,
     1,  1, -1,   1, 1, 0,
    -1,  1, -1,   0, 1, 0,
    -1, -1,  1,   0, 0, 1,
     1, -1,  1,   1, 0, 1,
     1,  1,  1,   1, 1, 1,
    -1,  1,  1,   0, 1, 1]

let faces = [
    0, 2, 1,  0, 3, 2,
    4, 5, 6,  4, 6, 7,
    0, 1, 5,  0, 5, 4,
    3, 6, 2,  3, 7, 6,
    0, 4, 7,  0, 7, 3,
    1, 2, 6,  1, 6, 5]
```

Eight corners and twelve triangles. Seen from outside the cube, every
triangle names its corners anticlockwise. With `cull: true` the card
skips any triangle that it sees clockwise, which is one seen from behind:
half the cube's triangles, at no cost. If a face of your own mesh goes
missing, two of its corners are in the wrong order.

`gpu` also keeps a depth buffer: for each pixel, how far away the thing
drawn there is. A nearer triangle replaces a further one whatever order
they are drawn in.

```
$ rhom examples/book/14-gpu/cube.rhom
```

![The cube, each corner the colour of its position](images/14-cube.png)

### Keys

```
var around = 0.6
var above = 0.4

fn steer() {
    let turn = 1.5 * gpu.step()
    if gpu.key(gpu.KEY_LEFT) { around -= turn }
    if gpu.key(gpu.KEY_RIGHT) { around += turn }
    if gpu.key(gpu.KEY_UP) { above = min(above + turn, 1.5) }
    if gpu.key(gpu.KEY_DOWN) { above = max(above - turn, -1.5) }
}
```

`gpu.key(code)` is whether a key is down now. `gpu.step()` is the seconds
since the last picture, so `1.5 * gpu.step()` is a speed of 1.5 radians a
second on any machine. `gpu.time()` is the seconds since the window
opened.

The camera's two angles are top-level `var`s, and `model`, `view` and
`projection` are small functions, for the reason chapter 11 gave: run the
cube from rayed and each can be sent again while the window is open. Change
`from_rotation_y(time)` to `from_rotation_y(time * 3)`, send `model`, and
the cube in the open window spins faster, with the camera where you left
it.

## A field of cubes

One mesh can be drawn many times in a picture, each time somewhere else.
What differs between the draws is the uniform, so each cube needs a
uniform of its own. `field.rhom` makes eighty-one:

```
let pipeline = gpu.pipeline(shader, attributes: [3], uniforms: [gpu.uniform(size_of(Scene))], cull: true)
let cube = gpu.mesh(corners, indices: faces)

// Every cube has a uniform of its own, and bindings that point the
// pipeline at it for one draw.
var scenes = []
var groups = []
for n in 0..side * side {
    let scene = gpu.uniform(size_of(Scene))
    scenes.push(scene)
    groups.push(gpu.bindings(pipeline, [scene]))
}
```

`gpu.bindings(pipeline, [scene])` is a set of uniforms to use in place of
the pipeline's own, for one draw. The loop then writes every cube's matrix
and colour, and draws the one mesh eighty-one times:

```
let seen = camera()
for j in 0..side {
    for i in 0..side {
        let n = j * side + i
        gpu.write(scenes[n], Scene(seen * place(i, j, clock), tint(height(i, j, clock))))
    }
}
if gpu.begin(clear: background) {
    for n in 0..side * side { gpu.draw(pipeline, cube, bindings: groups[n]) }
    gpu.end()
}
```

Where a cube stands is ordinary Rhom, with the chain in the order you now
expect, small first and then moved:

```
/// How high the cube in column i and row j stands at a time.
fn height(i, j, time) {
    let x = i - (side - 1) / 2.0
    let z = j - (side - 1) / 2.0
    wave * sin(sqrt(x * x + z * z) * 0.9 - time * 2)
}

/// Where one cube is: made small, then moved to its place in the field.
fn place(i, j, time) {
    let x = (i - (side - 1) / 2.0) * 1.2
    let z = (j - (side - 1) / 2.0) * 1.2
    math.from_translation(vec3(x, height(i, j, time), z)) * math.from_scale(vec3(0.5, 0.5, 0.5))
}
```

The shader is simpler than the cube's. The corners carry no colour: the
tint colours the whole cube by its height, and a corner is lighter the
higher it is on its own cube, which is enough to tell the faces apart.

```
@vertex fn vertex(@location(0) at: vec3f) -> Corner {
    return Corner(scene.transform * vec4f(at, 1.0), 0.55 + 0.45 * at.y);
}

@fragment fn fragment(corner: Corner) -> @location(0) vec4f {
    return vec4f(scene.tint.rgb * corner.light, 1.0);
}
```

```
$ rhom examples/book/14-gpu/field.rhom
```

![Eighty-one cubes in a wave, blue in the troughs and orange on the crests](images/14-field.png)

### The mouse

```
fn steer() {
    let mouse = gpu.mouse()
    if gpu.button(1) {
        let moved = mouse - last_mouse
        around -= moved.x * 0.01
        above = clamp(above + moved.y * 0.01, 0.1, 1.5)
    }
    last_mouse = mouse
    distance = clamp(distance - gpu.wheel(), 6.0, 60.0)
    if gpu.key(gpu.KEY_W) { wave = min(wave + gpu.step(), 3.0) }
    if gpu.key(gpu.KEY_S) { wave = max(wave - gpu.step(), 0.0) }
}
```

`gpu.mouse()` is where the mouse is, as a `vec2` in pixels from the top
left of the window. `gpu.button(1)` is whether the left button is down,
and `gpu.wheel()` how far the wheel turned since the last picture. A drag
is the difference between this picture's mouse and the last one's, while
the button is held.

`gpu.key` says whether a key is down, which is right for steering. For a
key that should act once, such as Space to stop the wave, the program
remembers whether it was down the picture before:

```
var was_down: any = [:]
fn pressed(code) {
    let down = gpu.key(code)
    let before = was_down.get(code, false)
    was_down[code] = down
    down && !before
}
```

### Saving the picture

`gpu.capture()` gives back what has been drawn so far as an image, the
kind you have had since chapter 1. Call it after the draws and before
`gpu.end`:

```
if last || pressed(gpu.KEY_P) { gpu.capture().save("field.png") }
gpu.end()
```

Every picture in this chapter was made that way. Each example takes a
number of pictures to draw, and saves the last:

```
$ rhom examples/book/14-gpu/field.rhom 70
drew 70 pictures
```

The image is in ordinary memory again, so anything from the earlier
chapters applies to it: read a pixel with `img[x, y]`, draw on it, or
compare two of them in a test.

## Further

- **Models.** The package `gltf` reads glTF files, the common format for
  3D models. `gpu.model(gltf.load(file))` puts one on the card with its
  textures, and `gpu.draw_model(model, camera, place: ..., light: ...)`
  draws it lit. `examples/helmet` is a whole program of about sixty lines
  that turns a textured helmet under a camera like this chapter's.
- **Textures.** `gpu.texture(img)` puts any image on the card for a shader
  to read. In `uniforms` it takes two bindings, the texture and its
  sampler.
- **More of the pipeline.** `gpu.pipeline` takes `blend: true` for
  see-through things, `lines: true` to draw lines, not triangles, and
  `depth: false` to turn the depth buffer off. `gpu.draw` takes
  `instances: n` for a shader that places copies itself.
- **All of WebGPU.** `gpu` is about a thousand lines of Rhom over the
  package `wgpu`, which declares every function of WebGPU with its C name.
  `gpu.device()` and `gpu.queue()` hand you what those functions need.
  `examples/triangle` draws one triangle with no help from `gpu`, to show
  what it is saving you.

## What you have

- A mesh is rows of numbers; `attributes` says how a row divides, and
  `indices` lets triangles share corners.
- The vertex function places each corner; the fragment function colours
  each pixel; what the first returns is blended across the triangle for
  the second.
- `projection * view * model` takes a corner from the mesh to the window.
  A chain of matrices reads right to left: `move * turn * scale`.
- A uniform carries values from Rhom to the shader for a draw. Its struct
  has `mat4`, `vec4` and `f32` fields only.
- `gpu.key`, `gpu.mouse`, `gpu.button`, `gpu.wheel`, `gpu.time` and
  `gpu.step` are the input and the clock. `gpu.capture` is the picture.

## Try it

1. In `triangle.rhom`, add a fourth number to each corner and
   `attributes: [3, 1]`, and use it in the shader as the corner's
   brightness.
2. In `square.rhom`, change the indices to `[0, 1, 3,  1, 2, 3]`. The
   square is the same shape. Why do its colours change?
3. In `cube.rhom`, swap the chain in `model` to turn after moving, with a
   move of `vec3(2, 0, 0)`. Predict what you will see before you run it.
4. Give `cube.rhom` a second cube: one more uniform, `gpu.bindings`, and
   a `model2` that keeps it circling the first.
5. In `field.rhom`, pass the time to the shader in `tint.w` and use it to
   make the cubes shimmer. Then make `side` 25 and watch the title for the
   frame rate: add `gpu.title` with the frames a second, as the plasma
   had.

You have now written the same line of housekeeping in several programs:
`if frames != none && ...`, timing code, checks. The next chapter is about
teaching the language new forms, so that you can write such things once:
[macros](15-macros.md).
