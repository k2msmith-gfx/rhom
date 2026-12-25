# The Rhom book

Rhom from the first prompt to a program of several modules that draws
with the graphics card and changes while it runs. It is written for
someone who has programmed before, in Python, C, Java or the like, and has
not seen Rhom.

![A flock of coloured birds with trails, parting round a red hawk](images/16-flock.png)

Every program in the book is in [`examples/book`](../../examples/book),
whole, in a directory named after its chapter. Run them, and then change
them. The examples grow: a chapter starts with a few lines and adds to the
same program, and later chapters pick up earlier ones.

## Part 1: the language

| | Chapter | What it covers | What it builds |
| --- | --- | --- | --- |
| 1 | [First steps](01-first-steps.md) | the prompt, a program in a file, the live image in five minutes | a gradient, then a sunset |
| 2 | [Values and control flow](02-values.md) | numbers, text, tuples, `none`, `let` and `var`, `if`, `match`, loops | a number walk; a chessboard, rings, a weave |
| 3 | [Functions and closures](03-functions.md) | defaults, named arguments, functions as values, closures, pipelines | a function plotter |
| 4 | [Arrays, strings and maps](04-collections.md) | the three collections, `map`, `filter`, `fold`, files | a word count and its bar chart, with a font in a map |
| 5 | [Structs and vectors](05-structs.md) | values against references, `vec2` and `vec3`, swizzles | a canvas with discs and lines; a sunflower |
| 6 | [Enums and match](06-enums.md) | one of several kinds, patterns, optionals | drawings as data; a formula that differentiates itself; a search tree |
| 7 | [Methods and operators](07-methods.md) | functions with several definitions, operators for your types | complex numbers and the Mandelbrot set |
| 8 | [Types for speed](08-types.md) | optional types, what they cost and buy, measuring | the same picture, fifty times faster |
| 9 | [Errors and the break prompt](09-errors.md) | reading an error, `try`, the debugger that keeps the program alive | a file loader that gets sturdier |
| 10 | [Modules and packages](10-modules.md) | `import`, `pub`, packages | the canvas as a package; a poster |

## Part 2: live and fast

| | Chapter | What it covers | What it builds |
| --- | --- | --- | --- |
| 11 | [The live image](11-live-image.md) | redefining code and structs in a running program; **live editing with rayed** | the Game of Life, changed while it runs |
| 12 | [Threads](12-threads.md) | `spawn`, channels, mutexes, `parallel_for` | fractals on every core |

## Part 3: the world outside

| | Chapter | What it covers | What it builds |
| --- | --- | --- | --- |
| 13 | [Calling C](13-c.md) | `extern fn`, C structs, memory, callbacks, SDL | a window with a moving picture |
| 14 | [The graphics card](14-gpu.md) | the `gpu` and `math` packages, shaders, transforms | a triangle, a cube, a field of cubes |
| 15 | [Macros](15-macros.md) | code that writes code: `quote`, holes, hygiene | `timed!`, `swap!`, a small test framework |
| 16 | [A project: a flock](16-project.md) | planning a program and tuning it live | birds that flock, in a window |
| 17 | [A program for the browser](17-wasm.md) | `rhom build`, WebAssembly, what a built program asks of its host | a Julia set on a web page |
| 18 | [A program for your own machine](18-native.md) | `rhom build --native`, threads and C in a built program, handing a program on with its libraries | the flock as a program in a folder |

## Appendices

- [A. Rhom at a glance](a-glance.md): the whole language on a few pages.
- [B. Coming from another language](b-coming-from.md): Python, C, JavaScript
  and Rust beside Rhom, and the habits that bite.

## Reading it

Chapters 1 to 6 are the core and should be read in order. After them,
7 to 10 can be taken as needed, though 8 uses the program of 7. Chapters
11 to 15 each stand nearly alone. Chapter 16 uses everything, 17
needs only chapters 1 to 8, and 18 builds the programs of 12, 13, 16 and 17.

A reader in a hurry can read 1, skim 2 to 4 for what differs from the
language they know (appendix B lists it), and slow down at 5.

## Keeping it true

- [`check.sh`](check.sh) runs every example that needs no window, and
  builds the programs of chapters 17 and 18 where `wasm-ld` and `cc`
  are installed. Run it
  after changing the language: a broken example is a broken page.
- [`STYLE.md`](STYLE.md) has the rules the chapters follow.
- The language's reference is [`docs/design.md`](../design.md). It
  describes some things that are not built yet; the book shows only what
  runs.
