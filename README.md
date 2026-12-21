# rhom

Rhom is a brace-syntax, expression-oriented functional language for graphics
work. It is compiled to native code with LLVM and runs as a live image, so code
can be redefined while the program runs.

Status: early. Stage 1 of the plan in the design doc is under way: the core
language is compiled with LLVM's ORC JIT, one top-level form at a time, and
the list below is the design, not what runs today.

What runs: ints, floats, bools, strings, tuples, `let`/`var`, functions,
closures, `if`, `match`, `while`, `loop`, and redefinition of a function while
its callers stay as they are. Not yet: arrays, maps, `for`, structs, types,
the graphics types, a garbage collector (memory is never freed), and the
REPL's protocol and break level.

```
nix develop              # LLVM 21 and rustup; or `direnv allow` once
cargo test
cargo run                # the REPL; Ctrl-D leaves
cargo run -- file.rhom   # load a file and call main()
cargo run -- -e '1 + 2'
```

- Built-in `vec2/3/4`, `mat2/3/4` and `quat` with GLSL-style maths
- Dynamic typing, with optional type annotations for speed
- Structures and multiple-dispatch functions; no classes
- Operator overloading, first-class functions, closures, macros
- Growable arrays, strings and hash maps built in
- Modules, OS threads, and a C FFI
- A terminal REPL in the manner of `scm`

Design doc: [docs/design.md](docs/design.md)
