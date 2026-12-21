# rhom

Rhom is a brace-syntax, expression-oriented functional language for graphics
work. It is compiled to native code with LLVM and runs as a live image, so code
can be redefined while the program runs.

Status: early. Stages 1 to 3 of the plan in the design doc are done: the core
language is compiled with LLVM's ORC JIT, one top-level form at a time, with
optional types, structs, functions with several definitions, and modules. The
list at the end is the design, not what runs today.

What runs: ints, floats, bools, strings, tuples, `let`/`var`, functions,
closures, `if`, `match`, `while`, `loop`, a maths prelude (`sin`, `sqrt`, `PI`
and so on), and redefinition of a function while a loop that calls it is
running. A parameter, result or variable may be given a type; typed code is
unboxed machine code, and a typed function is still callable from untyped code.

- `struct Point { x: float, y: float }`, built with `Point(1, 2)`. A struct is a
  value: `p.x = 3` changes the variable `p` and no other copy.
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

Not yet: arrays, maps, `for`, the graphics types, a garbage collector (memory
is never freed), the standard library modules, `,restart`, a break prompt for
editor sessions, and line editing and history at the prompt.

```
nix develop              # LLVM 21 and rustup; or `direnv allow` once
cargo test
cargo run                # the REPL; ,help lists its commands
cargo run -- file.rhom   # load a file and call main()
cargo run -- -e '1 + 2'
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
