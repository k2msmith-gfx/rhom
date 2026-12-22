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
while a loop that calls it is running. A parameter, result or variable may be
given a type; typed code is unboxed machine code, and a typed function is
still callable from untyped code.

- `vec2`, `vec3`, `vec4`, `mat2`, `mat3`, `mat4` and `quat`, with swizzles
  (`v.xy`, `c.rgb`), the operators, and the GLSL functions (`dot`, `cross`,
  `normalize`, `mix`, `reflect`, `inverse`, `look_at`, `perspective`, ...). In
  typed code they are SIMD values and the maths is inline.
- Arrays: `[1.0, 2.0]`, `[vec3](n, value)`, `a[i]`, `a.len`, `push`, `pop`,
  `map`, `filter`, `fold`, `++`; `for x in a` and `for i in 0..n step 2`.
- `image(w, h)`, `img[x, y] = colour`, `img.save("out.png")`.
- `struct Point { x: float, y: float }`, built with `Point(1, 2)`. A struct is a
  value: `p.x = 3` changes the variable `p` and no other copy.
- A field may have a default, `struct Rect { x: i32 = 0, y: i32 = 0, w: i32, h: i32 }`,
  and values may be named: `Rect(w: 3, h: 4)`, `Rect(1, 2, w: 3, h: 4)`.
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
  `,return EXPR` to go on with a value, `,abort`.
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
  [examples/sdl.rhom](examples/sdl.rhom), then `import sdl` elsewhere. A module
  is looked for next to the program, then in the directories of `RHOM_PATH`.
  A constant, a struct or a C function that a file declares is compiled when
  code first mentions it, so a module of hundreds of them loads at once.
- WebGPU: [examples/wgpu.rhom](examples/wgpu.rhom) declares all of wgpu-native's
  C interface, with C's names. Every field of its structs has a default.
- Text of several lines goes between `"""` and `"""`, as a shader does in the
  triangle example. Nothing in it has a special meaning.

[examples/triangle.rhom](examples/triangle.rhom) draws a turning triangle with
the graphics card, through WebGPU, in an SDL3 window. It is written for a Mac:
the window is made for Metal.

[examples/window.rhom](examples/window.rhom) opens an SDL3 window and draws the
ray tracer in it at 60 frames a second, the rate of the screen; functions redefined from an
editor change the picture in the open window.

[examples/raytracer.rhom](examples/raytracer.rhom) draws spheres with shadows
and mirrors, 480 by 320 in about 4 ms on eight cores, and can be edited while
it draws.

Not yet: maps, slices, string operations, protection against two threads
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
cargo run --release -- examples/raytracer.rhom   # writes raytracer.png
cargo run --release -- examples/window.rhom      # opens a window; Esc closes it
cargo run --release -- examples/triangle.rhom    # the same, drawn by the graphics card
cargo run -- --break file.rhom   # break prompt on an error, also without a terminal
cargo run -- -O file.rhom        # no record of locals for the break prompt
cargo run -- run file.rhom --serve 127.0.0.1:4005   # and take requests while it runs
```

- Built-in `vec2/3/4`, `mat2/3/4` and `quat` with GLSL-style maths
- Dynamic typing, with optional type annotations for speed
- Structures and multiple-dispatch functions; no classes
- Operator overloading, first-class functions, closures, macros
- Growable arrays, strings and hash maps built in
- Modules, OS threads, and a C FFI
- A terminal REPL in the manner of `scm`

Design doc: [docs/design.md](docs/design.md)
