# rhom

Rhom is a brace-syntax, expression-oriented functional language for graphics
work. It is compiled to native code with LLVM and runs as a live image, so code
can be redefined while the program runs.

Status: design only. There is no compiler yet.

- Built-in `vec2/3/4`, `mat2/3/4` and `quat` with GLSL-style maths
- Dynamic typing, with optional type annotations for speed
- Structures and multiple-dispatch functions; no classes
- Operator overloading, first-class functions, closures, macros
- Growable arrays, strings and hash maps built in
- Modules, OS threads, and a C FFI

Design doc: https://claude.ai/artifact/18ZDRRdgbPvYi1bQ1djQCf
