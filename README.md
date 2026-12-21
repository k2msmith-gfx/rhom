# rhom

Rhom is a brace-syntax, expression-oriented functional language for graphics
work. It is compiled to native code with LLVM and runs as a live image, so code
can be redefined while the program runs.

Status: early. Stage 1 of the plan in the design doc is done: the core
language is compiled with LLVM's ORC JIT, one top-level form at a time, and
the list below is the design, not what runs today.

What runs: ints, floats, bools, strings, tuples, `let`/`var`, functions,
closures, `if`, `match`, `while`, `loop`, and redefinition of a function while
a loop that calls it is running. The REPL protocol is served over TCP in scm's
wire format. Not yet: arrays, maps, `for`, structs, types, the graphics types,
a garbage collector (memory is never freed), and the REPL's break level, line
editing and history.

```
nix develop              # LLVM 21 and rustup; or `direnv allow` once
cargo test
cargo run                # the REPL; ,help lists its commands
cargo run -- file.rhom   # load a file and call main()
cargo run -- -e '1 + 2'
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
