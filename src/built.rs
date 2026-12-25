//! The runtime alone, for a program built ahead of time.
//!
//! `rhom build` compiles a program's forms to one object file and links it
//! with this library, built for `wasm32-wasip1` or for this machine. The
//! library holds what compiled code calls (`runtime` and the modules beside
//! it) and `start`, which makes the program's definitions and calls its
//! `main`. The compiler, the JIT, the prompt and the servers are not in it:
//! a built program is not a live image.
//!
//! With the feature `compiler` this library is empty; the modules are part
//! of the `rhom` program then (see main.rs).
#![cfg(not(feature = "compiler"))]
#![allow(dead_code)]

#[macro_use]
mod host;
mod ast;
mod cstruct;
mod diag;
mod ffi;
mod frozen;
mod gc;
mod graphics;
mod io;
mod lexer;
mod map;
mod migrate;
mod model;
mod parser;
mod prelude;
mod random;
mod rtabi;
mod runtime;
mod start;
mod syntax;
mod text;
mod threads;
mod types;
mod value;
