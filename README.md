# rhom

Rhom is a brace-syntax, expression-oriented functional language for graphics
work. It is compiled to native code with LLVM and runs as a live image, so code
can be redefined while the program runs.

Status: early. Stages 1 to 6 of the plan in the design doc are done, except
parts of the C FFI: the core language is compiled with LLVM's ORC JIT, one
top-level form at a time, with optional types, structs, functions with several
definitions, modules, the graphics types, a garbage collector, threads, and
calls to and from C. The list at the end is the design, not what runs today.

What runs: ints, floats, bools, strings, tuples, `let`/`var`, functions,
closures, `if`, `match`, `while`, `loop`, `for`, and redefinition of a function
while a loop that calls it is running. A struct defined again with new fields
brings the values made before over to it: kept fields keep their values, and
new ones take their defaults. The functions and structs that rely on it are
compiled again; one that no longer compiles is named, with its error.
Small functions are inlined into their typed callers behind a check that they
have not been redefined, so redefinition still takes effect at once; `seal` in a
module's file drops the check and inlines more, for a module that is done. A parameter, result or variable may be
given a type; typed code is unboxed machine code, and a typed function is
still callable from untyped code.

- `vec2`, `vec3`, `vec4`, `mat2`, `mat3`, `mat4` and `quat`, with swizzles
  (`v.xy`, `c.rgb`), the operators, and the GLSL functions (`dot`, `cross`,
  `normalize`, `mix`, `reflect`, `inverse`, `look_at`, `perspective`, ...). In
  typed code they are SIMD values and the maths is inline.
- Arrays: `[1.0, 2.0]`, `[vec3](n, value)`, `a[i]`, `a.len`, `push`, `pop`,
  `map`, `filter`, `fold`, `sum`, `zip`, `enumerate`, `++`; `for x in a`,
  `for (i, x) in enumerate(a)` and `for i in 0..n step 2`.
  A slice is a new array: `a[1..3]` (the elements at 1 and 2), `a[1..=3]`,
  `a[2..]`, `a[..2]`.
- Maps: `["red": 1, "blue": 2]`, `[str: int]()` or `[:]` for an empty one,
  `m[key]` (`none` if the map has no such key, and an error for a key of
  another type than the map's keys), `m[key] = value`, `m.len`,
  `m.has(k)`, `m.get(k, default)`, `m.keys`, `m.values`, `remove(m, k)`, and
  `for (key, value) in m`, in the order the keys went in.
- `image(w, h)`, `img[x, y] = colour`, `img.save("out.png")`.
- `random()` is a float from 0 up to 1, `random(1, 6)` a whole number from 1
  to 6, and `seed(42)` makes them come out the same on every run. Ints have
  the bit operators `&`, `|`, `^`, `<<`, `>>` and `>>>`, and can be written
  as `0xff8800` or `0b1010`. `sign(x)` and `fract(x)` join `abs` and `floor`.
- `"frame {n}: {ms:.2} ms"` puts values into text. `split`, `join`, `trim`,
  `find`, `replace`, `contains`, `upper`, `lower`, `parse_int` and the like
  work on strs, and `s.len` is a str's length in bytes, `s.chars` in
  characters. A char is one character, written `'a'`: `for c in s` goes
  through a str's chars, `s[i]` is the char at place i and `s[1..4]` a
  slice, where places count bytes as `find` does. Chars compare with `==`
  and `<`, `c + 1` is the next char, `'7' - '0'` is 7, `ord('a')` is 97 and
  `chr(97)` is 'a'. `++` joins chars and strs.
  `sort(a)` gives a new array in
  order, and `sort(a, fn(x, y) { x.age < y.age })` an order of your own.
- `struct Point { x: float, y: float }`, built with `Point(1, 2)`. A struct is a
  value: `p.x = 3` changes the variable `p` and no other copy.
- A field may have a default, `struct Rect { x: i32 = 0, y: i32 = 0, w: i32, h: i32 }`,
  and values may be named: `Rect(w: 3, h: 4)`, `Rect(1, 2, w: 3, h: 4)`.
- A field may be of its own struct's type. `Node?` is a Node or `none`, so a
  tree is `struct Node { value: int, left: Node?, right: Node? }`: a field
  that may be none is none unless it is given, so `Node(1)` is a leaf. Any
  other field without a default must be given; an empty array is `= []`.
  Reading a field of a `Node?` that is none, or giving it where a `Node` is
  wanted, is an error that says so; `if n != none` checks first, and inside it
  `n` is a Node. Two structs may name each other: `struct Person { pet: Pet? }`
  and then `struct Pet { owner: Person? }`.
- Any type may be optional: `fn find(xs: [int], v: int) -> int?` gives an
  index or `none`, and `count: int?` is a field that may be none. Giving a
  value of another type is an error, as for `int`.
- A function's type is written `fn(int) -> int`, so a parameter can say what
  it takes: `fn twice(f: fn(int) -> int, x: int) -> int { f(f(x)) }`. Calling
  it converts the arguments and checks the result; `fn()` takes nothing.
- A tuple's parts are `t.0`, `t.1`, ..., and `let (a, b) = t` takes it apart.
- `enum Shape { Circle(radius: float), Rect(w: float, h: float), Empty }` is a
  type whose values are each one of its kinds: `Circle(2)`, `Empty`. `match`
  takes them apart, `Circle(r) => 3.14 * r * r`, and must handle every kind or
  end with `_ => ...`. A pattern such as `Point(x, y)` takes a struct apart too.
- `///` lines before a `fn`, a `struct`, an `enum` or a field document it, and `,doc NAME`
  at the prompt shows the definition with what they say. From code, `doc(area)`
  is that text, `signature(area)` the definition (`fn area(r: float) -> float`),
  and `apropos("are")` the names that contain some text; `,sig NAME` and
  `,apropos TEXT` do the same at the prompt.
- A function with one definition takes named arguments and defaults too:
  `fn sphere(radius, colour = white)`, called as `sphere(2.0)` or
  `sphere(colour: red, radius: 1.0)`. Built-in functions take names as well:
  `image(width: 480, height: 320)`.
- A function may have several definitions that differ in the number or types of
  their parameters; a call takes the most specific. `x.f(y)` means `f(x, y)`.
- Operators and indexing are functions: `fn +(a: Point, b: Point) -> Point`.
- A module is a file: `import scene.geometry as geo`, `pub`, and at the prompt
  `in`, `reload` (a `var` keeps its value) and `reset`.
- Errors carry a line and column, the source line, a hint and a backtrace. At
  the prompt an error stops at a break prompt inside the failing function:
  `,frames`, `,frame N`, `,locals`, any expression or assignment in that frame,
  `,return EXPR` to go on with a value, `,restart N` to call frame N's
  function again after you have fixed it, `,abort`.
- Ctrl-C stops running code at the same break prompt, from where it can go
  on (`,continue`) or go on a step: `,step` stops at the next function
  entered or loop turn, `,next` steps over calls, `,out` stops in the caller.
- `rhom --swank ADDR` serves SLIME's protocol, so an editor drives the image
  as it drives a Lisp: rayed sends a `.rhom` file's code, and an error or an
  interrupt stops in its debugger with the frames and their locals. There
  it steps, and evaluates in a frame; `input()` asks in its minibuffer, and
  who-calls, the inspector and M-. answer from the image. A program that
  opens a window works from there too: a send runs on the main thread.
- `printf("%-8s %6.2f\n", name, price)` prints as C's printf does (`%d`,
  `%f`, `%e`, `%g`, `%x`, `%s`, `%c`, with flags, width and precision), and
  `format(...)` gives the same text as a str. `clock()` is seconds since the
  program started, `ticks()` nanoseconds as an int, `time()` seconds since
  1970, and `date()` the local date and time as text.
- `input("name? ")` reads a line typed at the keyboard (`none` at the end of
  the input). `read_file(path)` gives a file's text, `lines(text)` its lines,
  `write_file(path, text)` and `append_file(path, text)` write one. `args()`
  is what follows the file on the command line (`rhom app.rhom a b`, or
  `rhom run -- a b`), and `env("HOME")` an environment variable.
- An int is 64 bits, and arithmetic that would not fit is an error, not a
  number that has wrapped around.
- `error("message", "hint")` raises an error of your own, and `assert(n > 0)`
  checks one. `try work() catch e { print(e.message) }` handles any error, the
  language's or the program's, and an error inside `try` never stops at the
  break prompt. `try work()` alone gives the value, or the `Error` for `match`.
- Macros: `macro twice(e) { quote { $e + $e } }`, called as `twice!(x)`. A
  macro is given the trees of the code in its call and gives back the code to
  compile in its place; a block after the call is its last argument, as in
  `timed!("render") { draw(scene) }`. In a `quote`, `$x` puts in a tree,
  `$(expr)` a computed one and `$...xs` each tree of an array; the names a
  quote binds are its own, and `ident("it")` makes one the caller sees.
  `source`, `kind`, `name`, `parts`, `fail` and `expand` look inside trees.
  `pub macro` and `import m { twice! }` share one; defined again, what calls
  it is compiled again. A macro's name alone on the line before a `fn`, a
  `struct` or an `enum`, as `memo!`, is given that declaration and gives
  back what to define instead: `f.params`, `f.body`, `s.fields` and the like
  look inside it, and `with_body` and `renamed` make a new one from it.
- The REPL protocol is served over TCP in scm's wire format.

- Memory is garbage collected.
- Threads: `spawn` and `join`, `channel`/`send`/`recv`, `mutex`/`lock`, and
  `parallel_for(0, n, fn(i) { ... })` and `pmap(array, f)`, which use every core.

- C libraries: `lib sdl = "SDL3"`, then
  `extern fn SDL_Init(flags: u32) -> bool from sdl`. A Rhom function can be given to C
  as a callback. `alloc`, `read_i32`, `write_f32` and so on reach C's memory.
- C structs: `struct Rect { x: i32, y: i32, w: i32, h: i32 }` is laid out as C
  lays it out. It is passed to and returned from C by value, or given where C
  wants a pointer, alone or as an array of them. `size_of`, `pack`,
  `read_struct` and `write_struct` work on C's memory.
- Bindings as modules: `pub extern fn` in a file such as
  [lib/sdl/sdl.rhom](lib/sdl/sdl.rhom), then `import sdl` elsewhere.
  A constant, a struct or a C function that a file declares is compiled when
  code first mentions it, so a module of hundreds of them loads at once.
- WebGPU: [lib/wgpu/wgpu.rhom](lib/wgpu/wgpu.rhom) declares all of wgpu-native's
  C interface, with C's names. Every field of its structs has a default.
- Text of several lines goes between `"""` and `"""`, as a shader does in the
  triangle example. Nothing in it has a special meaning.

## Building for WebAssembly

`rhom build FILE` compiles a program ahead of time into `FILE.wasm`, a
WebAssembly program for WASI; `rhom build` alone, in a package's directory,
builds the package, and `-o OUT` names the result.

```
rhom build orbit.rhom
wasmtime --dir=. orbit.wasm one two    # --dir=. lets it read and write files here
```

- The built program does what `rhom orbit.rhom` does: the same output, the
  same error reports with place, line and hint, and status 1 after an error.
- The build loads the file in an image, as `rhom` does, and keeps the compiled
  code. So code at the top level of a file runs once when building (macros
  need it) and again when the program starts.
- Not there: the live image (`doc`, `signature`, `apropos`, `expand`, the
  break prompt), `spawn` (there is one thread; `parallel_for` and `pmap` do
  their work in turn), and C functions, so no windows and no GPU. Each says
  so in an error.
- Building needs `wasm-ld`; `wasmtime` is one way to run the result. Both are
  in the `nix develop` shell. Building `rhom` itself needs Rust's
  `wasm32-wasip1` target (`rustup target add wasm32-wasip1`), since the
  runtime is compiled for wasm and kept inside `rhom`.

## Building a program for this machine

`rhom build --native FILE` makes an ordinary program instead: `orbit.rhom`
becomes `./orbit`, which runs without `rhom`.

```
rhom build --native orbit.rhom
./orbit one two
cd examples/cube && rhom build --native -o cube-app && ./cube-app
```

- It has threads (`spawn`, channels, locks, `parallel_for` on every core) and
  it calls C: `lib`, `extern fn`, structs by value, and functions that C
  calls back. So SDL's windows and the `gpu` package work, as in the cube.
- A library opened with `lib` is looked for when the program starts: in
  `RHOM_LIBRARY_PATH`, beside the program and in a `lib` directory beside
  it, where the system looks, and last where it was when the program was
  built. A program that is handed to someone needs its libraries with it.
- It can give C at most 64 different functions of one signature. A function
  defined with `fn name` counts once however often it is given.
- Still not there: the live image (`doc`, `signature`, `apropos`, `expand`,
  the break prompt). Code at the top level runs when building and again at
  the start, as for wasm.
- Building needs a C compiler, `cc`, to link: Xcode's command line tools on
  a Mac, or the `nix develop` shell. The program is about 3.5 MB.

## Packages

A package is a directory with a file `package.rhom`, which names the package
and says which other packages it needs:

```
package(
    name: "orbit",
    version: "0.1.0",
    main: "orbit.rhom",
    needs: ["sdl", "wgpu", "../shapes"])
```

- `rhom new orbit` makes such a directory, and `rhom run orbit` runs it
  (`rhom run` alone, inside it).
- A need without a `/` is a package that comes with Rhom; `rhom packages` lists
  them, and they are in [lib/](lib):
  - `gpu`: drawing with the graphics card in a few calls (below)
  - `math`: matrices and quaternions for 3D, with glam's names and rules
  - `sdl`: SDL3, with C's names
  - `wgpu`: all of WebGPU, with C's names

  A need
  with a `/` is the directory of a package of your own, from the directory of
  the package file.
- `import shapes` loads a package's main file, and `import shapes.mesh` the file
  `mesh.rhom` beside it. Any other import is a file of your own program.
- A program with a package file can import only the packages the file names.
  A single file without one can import any package that comes with Rhom.
- Nothing is fetched from a network, and versions are not compared yet.

### Drawing: `gpu` and `math`

```
import gpu
import math

struct Scene { transform: mat4, tint: vec4 }

fn main() {
    if !gpu.open("Cube", 640, 480) { return }
    let scene = gpu.uniform(size_of(Scene))
    let pipeline = gpu.pipeline(shader, attributes: [3, 3], uniforms: [scene])
    let cube = gpu.mesh(corners, indices: faces)
    while gpu.running() {
        let camera = math.perspective_rh(radians(45), gpu.aspect(), 0.1, 100.0)
                   * math.look_at_rh(vec3(3, 2, 4), vec3(0, 0, 0), vec3(0, 1, 0))
        gpu.write(scene, Scene(camera * math.from_rotation_y(gpu.time()), vec4(1, 1, 1, 1)))
        if gpu.begin() {
            gpu.draw(pipeline, cube)
            gpu.end()
        }
    }
    gpu.close()
}
```

- `gpu` has one window. `pipeline` makes a WGSL shader ready, `mesh` puts
  vertices on the card, `uniform` and `write` set what the shader reads, and
  `begin`, `draw`, `end` make a picture, with a depth buffer. `key`, `mouse`,
  `time` and `step` are for input and motion; `capture` gives the picture
  back as an image. A mistake that WebGPU finds, such as one in a shader, is
  printed, and the program goes on.
- A window stays alive while its program is stopped. `while_waiting(f)` names
  a function Rhom calls while it waits for you, at the prompt, at the break
  prompt after an error, or between sends from an editor; `sdl` and `gpu` use
  it to read the window's events and to close it when its close button is
  pressed. `sdl.close_window(w)` takes a window off the screen at once.
- `math` follows glam: a vector is a column and the matrix stands on its
  left, so in `move * turn * scale` the scale reaches the object first. A
  mat4 is kept column by column, the space is right-handed, and depth goes
  from 0 to 1 as WebGPU has it. Every function is tested against glam's own
  results. Rhom's built-in `translate`, `rotate`, `scale`, `look_at`,
  `perspective` and `ortho` follow the same rules.

- `gltf` reads glTF 2.0 models, .gltf and .glb: `gltf.load(file)` gives
  their parts, with the scene's transforms applied, positions, normals,
  texture coordinates, indices, material and textures. `gpu.model(parts)`
  puts them on the card and `gpu.draw_model(model, camera)` draws them, lit
  and textured. `gpu.texture(image)` puts any image on the card; in
  `uniforms` it takes two bindings, the texture and its sampler.

[examples/cube](examples/cube/cube.rhom) is a turning cube on these two
packages. [examples/helmet](examples/helmet/helmet.rhom) draws the Damaged
Helmet, a glTF sample model with textures. [examples/triangle](examples/triangle/triangle.rhom) draws a turning triangle with
the graphics card, through WebGPU, in an SDL3 window. It has been run on a Mac;
the lines for Linux (Wayland and X11) are written but have never been run.

[examples/window.rhom](examples/window.rhom) opens an SDL3 window and draws the
ray tracer in it at 60 frames a second, the rate of the screen; functions redefined from an
editor change the picture in the open window.

[examples/raytracer.rhom](examples/raytracer.rhom) draws spheres with shadows
and mirrors, 480 by 320 in about 4 ms on eight cores, and can be edited while
it draws.

Not yet: slices, protection against two threads
changing the same array (use a `mutex`), C
functions such as `printf` that take any number of arguments, a `rhom bind`
command that writes bindings from header files, reading image files, the standard library modules, `,restart`, a break prompt for editor
sessions, and line editing and history at the prompt.

```
nix develop              # LLVM 21 and rustup; or `direnv allow` once
cargo test
cargo run                # the REPL; ,help lists its commands
cargo run -- file.rhom   # load a file and call main()
cargo run -- -e '1 + 2'
cargo run --release -- examples/raytracer.rhom   # writes target/renders/raytracer.png
cargo run --release -- examples/window.rhom      # opens a window; Esc closes it
cargo run --release -- run examples/cube         # a package: a cube, with `gpu` and `math`
cargo run --release -- run examples/triangle     # a triangle, with WebGPU's own functions
cargo run -- --break file.rhom   # break prompt on an error, also without a terminal
cargo run -- -O file.rhom        # no record of locals for the break prompt
cargo run -- run file.rhom --serve 127.0.0.1:4005   # and take requests while it runs
cargo run -- build file.rhom     # file.wasm, to run with `wasmtime --dir=. file.wasm`
cargo run -- build --native file.rhom   # ./file, a program for this machine
```

- Built-in `vec2/3/4`, `mat2/3/4` and `quat` with GLSL-style maths
- Dynamic typing, with optional type annotations for speed
- Structures and multiple-dispatch functions; no classes
- Operator overloading, first-class functions, closures, macros
- Growable arrays, strings and hash maps built in
- Modules, OS threads, and a C FFI
- A terminal REPL in the manner of `scm`

The book, from the first prompt to a program that flocks: [docs/book](docs/book/README.md)

Design doc: [docs/design.md](docs/design.md)
