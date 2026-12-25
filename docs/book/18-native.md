# 18. A program for your own machine

Chapter 17 built a program for the browser, and lost two things on the
way: threads and C. This chapter builds for the machine you are sitting
at. `rhom build --native` writes an ordinary program, the kind you start
with `./name`, and it keeps both.

You build four programs you already have: the Julia set of chapter 17,
the rows of chapter 12, the plasma window of chapter 13 and the flock of
chapter 16. Then you put the flock in a folder that you can hand to
someone who has never heard of Rhom.

![The window: three hundred small darts in loose groups, each group one colour](images/16-window.png)

Building needs a C compiler to do the last step, the linking. It is `cc`,
which the `nix develop` shell has, and so does a Mac with Apple's command
line tools. The new files are in `examples/book/18-native`. The times are
from an Apple M4 Pro.

## Building one

Start where chapter 17 did, in `examples/book/17-wasm`:

```
$ rhom julia.rhom
the Julia set of -0.8 + 0.156i in 72 ms
5156 of 153600 pixels never leave
$ rhom build --native julia.rhom
built julia (3395 KB): run it with `./julia`
$ ./julia 0.285 0.01
the Julia set of 0.285 + 0.01i in 72 ms
14 of 153600 pixels never leave
```

The program is named after the file. `-o` gives it another name:

```
$ rhom build --native julia.rhom -o seahorse
built seahorse (3395 KB): run it with `./seahorse`
```

There is no `--dir=.` this time. `./julia` is a program like `ls`: it
reads and writes where you may, its `args()` are the words after its
name, and `julia.png` is in the directory. An error is reported as `rhom`
reports it, and the program ends with status 1:

```
$ ./julia 0.3
error: julia needs two numbers, the two parts of the seed, but it was given 1
  at julia.rhom:50:9
  50 |         error("julia needs two numbers, the two parts of the seed, but it was given {len(words)}")
     |         ^
  backtrace:
    [0] seed  at julia.rhom:50:9
    [1] main  at julia.rhom:56:20
$ echo $?
1
```

The report shows the line of the source, though `julia.rhom` need not be
there: the text of the program is kept inside the built file for this.

> **Coming from C:** this is `cc julia.c -o julia` in one step, with the
> runtime in place of libc. There is no object file to keep and no
> makefile to write.

## What is in the file

Ask the system what `julia` needs in order to start:

```
$ otool -L julia
julia:
	/usr/lib/libiconv.2.dylib (compatibility version 7.0.0, current version 7.0.0)
	/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1356.0.0)
```

Two libraries, and every Mac has both. (`otool` is the Mac's tool; on
Linux it is `ldd julia`.) There is no Rhom in the list: the runtime is
inside the file, as it was inside `julia.wasm`, and it is most of the
3.4 MB. So this file can be copied to another Mac with the same kind of
processor and it will run there.

What is not inside is the compiler. That is why the file is 3 MB and
`rhom` is over 100, and it is why a built program has no prompt.

## Threads

`rows.rhom` of chapter 12 draws two views of the Mandelbrot set with
`parallel_for`. As wasm it would draw them on one thread. Built for the
machine, in `examples/book/12-threads`:

```
$ rhom rows.rhom
the whole set: 53 ms
the seahorse:  58 ms
$ rhom build --native rows.rhom
built rows (3432 KB): run it with `./rows`
$ ./rows
the whole set: 34 ms
the seahorse:  30 ms
```

Every core works, as under `rhom`. `spawn`, channels and mutexes are all
there too. `rows.rhom` has `import fractal`, and the build took
`fractal.rhom` from beside it without being told: whatever the program
imports is compiled in.

Do not read much into the times. Under `rhom` the first call of each
function includes compiling it, which the built program did yesterday.
A long run shows no such gap, because the machine code is the same.

## Calling C

`sort.rhom` of chapter 13 gives a Rhom function to C's `qsort`. In
`examples/book/13-c`:

```
$ rhom build --native sort.rhom
built sort (3418 KB): run it with `./sort`
$ ./sort
C asked 13 times
[-8, -3, 0, 2, 5, 9]
C asked 11 times
[9, -8, 5, -3, 2, 0]
```

`qsort` is in the system's own library, which every program has open.
`plasma.rhom` wants more: it imports `sdl`, and that opens SDL3.

```
$ rhom build --native plasma.rhom
built plasma (3503 KB): run it with `./plasma`
  it opens the library "SDL3" when it starts: here that is /nix/store/lyzj36mf3dq51n9xy45nj43dz8sk021v-sdl3-3.4.10-lib/lib/libSDL3.dylib
$ ./plasma
```

A window opens with the moving picture, at the speed it had under `rhom`.
Space, the arrows, S and Esc do what they did.

Read the build's second line with care. SDL is *not* inside `plasma`. The
program opens it when it starts, as `rhom` does at the line `lib sdl =
"SDL3"`, and the build tells you where it found it so that you know what
the program depends on. The path will differ on your machine.

## Functions that C calls back

One thing about C is different in a built program, and `sorts.rhom`
finds it. It sorts a hundred times, and each time it gives `qsort` a
function written on the spot:

```
fn c_sort(values, rising) {
    let n = values.len
    let p = alloc(n * 4)
    for i in 0..n { write_i32(p, i, values[i]) }
    // A new function each time: it holds `rising`.
    qsort(p, n, 4, fn(a, b) {
        let d = read_i32(a, 0) - read_i32(b, 0)
        if rising { d } else { -d }
    })
    ...
```

```
$ rhom sorts.rhom
100 sorts; the last gave [99, 9, 5, 2, -3, -8]
$ rhom build --native sorts.rhom
built sorts (3418 KB): run it with `./sorts`
$ ./sorts
error: parameter `compare` of `qsort` was given a function, and a built program can give C at most 64 different functions of one kind
  at sorts.rhom:17:5
  17 |     qsort(p, n, 4, fn(a, b) {
     |     ^
  hint: define the function once, with `fn name`, and give that each time; a `fn(...) { ... }` written where it is given is a new function at each call
  backtrace:
    [0] c_sort  at sorts.rhom:17:5
    [1] main    at sorts.rhom:30:16
```

C cannot call a Rhom function as it is. It needs a small piece of
machine code to call, which hands the call on. Under `rhom` the compiler
writes a piece whenever one is wanted. A built program has no compiler,
so the build writes 64 of them for each kind of function that the
program gives to C, and the program uses them up. A `fn(...) { ... }`
that holds a variable is a new function every time the line runs, and
the 65th has no piece left.

The cure is the hint's. `sorts2.rhom` has two functions with names, and
gives C one or the other:

```
fn up(a, b) { read_i32(a, 0) - read_i32(b, 0) }
fn down(a, b) { read_i32(b, 0) - read_i32(a, 0) }
...
    qsort(p, n, 4, if rising { up } else { down })
```

```
$ rhom build --native sorts2.rhom
built sorts2 (3418 KB): run it with `./sorts2`
$ ./sorts2
100 sorts; the last gave [99, 9, 5, 2, -3, -8]
```

A named function is the same function however often it is given, so it
takes one piece of the 64. Programs with windows rarely come near the
limit: they give C a handful of functions once, at the start.

## A package: the flock

`rhom build --native` alone, in a package's directory, builds the
package. In `examples/book/16-project/flock`:

```
$ rhom build --native
built flock (4421 KB): run it with `./flock`
  it opens the library "SDL3" when it starts: here that is /nix/store/lyzj36mf3dq51n9xy45nj43dz8sk021v-sdl3-3.4.10-lib/lib/libSDL3.dylib
  it opens the library "wgpu_native" when it starts: here that is /nix/store/49adnc4a6hkwfza8dp0y2l5jhspfqia2-wgpu-native-27.0.4.0/lib/libwgpu_native.dylib
$ ./flock picture
240 boids, 600 steps at 0.35 ms each; order 0.19
$ ./flock
```

The six files of the flock, the `sketch` package it needs, and the `gpu`
and `math` packages are all in the one file. `./flock picture` writes
`flock.png`, and `./flock` opens the window: the mouse puts down food
and hawks, as before.

The program takes its name from the package. Build from one directory
up, with `rhom build --native flock`, and the name is already taken by
the directory. The build says so and tells you to pick another with
`-o`.

## Handing it to someone

`./flock` runs on your machine because SDL3 and wgpu are where the build
found them. On another machine they are not. A built program looks for a
library in this order:

1. the directories in `RHOM_LIBRARY_PATH`, if it is set;
2. beside the program, and in a directory `lib` beside it;
3. where the system keeps libraries;
4. where the library was when the program was built.

The second is the one to use. Make a folder with the program and a `lib`
with copies of the two files that the build named (the paths are the
ones your own build printed):

```
$ mkdir -p ../flock-app/lib
$ cp flock ../flock-app/
$ cp -L /nix/store/lyzj36mf3dq51n9xy45nj43dz8sk021v-sdl3-3.4.10-lib/lib/libSDL3.dylib ../flock-app/lib/
$ cp -L /nix/store/49adnc4a6hkwfza8dp0y2l5jhspfqia2-wgpu-native-27.0.4.0/lib/libwgpu_native.dylib ../flock-app/lib/
$ cd ..
$ ls flock-app flock-app/lib
flock-app:
flock
lib

flock-app/lib:
libSDL3.dylib
libwgpu_native.dylib
```

Now check that the program uses the copies and not the originals. The
Mac's loader will print every library that a program opens:

```
$ DYLD_PRINT_LIBRARIES=1 flock-app/flock 60 2>&1 | grep "SDL3\|wgpu"
dyld[77965]: <D304DE94-14DB-355D-94D1-2695E7E0A5EB> /.../flock-app/lib/libSDL3.dylib
dyld[77965]: <A7B8467A-3DB4-3200-ABA4-FF9A4F86FFA1> /.../flock-app/lib/libwgpu_native.dylib
```

Both come from the folder (the front of each path is cut short here). (`flock 60` draws sixty frames and ends.) The
folder is 14 MB, and `zip -r flock-app.zip flock-app` makes 5 MB of it.

One more check, because a library can need libraries of its own. Ask
each copy, as you asked `julia`:

```
$ otool -L flock-app/lib/libwgpu_native.dylib | grep -v System
flock-app/lib/libwgpu_native.dylib:
	/nix/store/49adnc4a6hkwfza8dp0y2l5jhspfqia2-wgpu-native-27.0.4.0/lib/libwgpu_native.dylib (compatibility version 0.0.0, current version 0.0.0)
	/usr/lib/libobjc.A.dylib (compatibility version 1.0.0, current version 228.0.0)
	/nix/store/fdm6vg232b6n760khxzw6mhwnbzmyxqf-libiconv-113/lib/libiconv.2.dylib (compatibility version 7.0.0, current version 7.0.0)
```

The first line is the library's own name and does no harm. The last is
trouble: this wgpu, which came from Nix, wants a `libiconv` from Nix, and
a Mac without Nix has none there. Anything in such a list that is not
under `/usr/lib` or `/System` is a file the other machine must also have.
For a program you really mean to give away, take the libraries from
their makers' own downloads (SDL and wgpu-native both publish them),
which ask for nothing but the system, and check them the same way.

When a library is missing, the program does not crash. It stops before
`main` with an error that names the library, lists every place it
looked, and tells the person to put the file beside the program.

> **Coming from Python:** this is the trade that `pip install` hides.
> A program that uses a C library needs that library's file at run time,
> on every machine, and somebody has to put it there.

## The same machine, and what stays behind

A native program is built for one kind of machine: this processor and
this system. `julia` from a Mac with Apple's processor does not run on
Linux or on an older Intel Mac; `julia.wasm` runs on all three. Build on
the kind of machine the program is for.

Two things of chapter 17 are true here as well:

- **The top level runs twice.** The build loads the program, so lines
  outside any function run during the build and again when the built
  program starts. Keep the work in `main`.
- **There is no image.** No prompt, no break prompt, nothing defined
  again while it runs; `doc`, `signature`, `apropos` and `expand` are
  errors. An error that nothing catches ends the program.

So the way to work does not change. Write the program in the image,
where you can stop it, look, and change it while it runs. Build it when
it is ready to leave.

| | `rhom file.rhom` | `rhom build` | `rhom build --native` |
| --- | --- | --- | --- |
| Makes | nothing: it runs | `file.wasm` | `file` |
| Run with | `rhom` | `wasmtime`, a browser | nothing |
| Runs on | where `rhom` is | anywhere | machines like yours |
| Threads | yes | one | yes |
| C | yes | no | yes, with its libraries beside it |
| Files | yes | those it is given | yes |
| Live image | yes | no | no |

## Try it

1. **Edit, build, run.** Change the colours of `plasma.rhom`, build, and
   run. Then do the same under `rhom` with the window open (chapter 13).
   Which loop would you rather tune colours in?
2. **A long run.** Give `rows.rhom` a picture of 3840 by 2560 and time
   it under `rhom` and built. How big is the gap now, and why?
3. **Use them up.** In `sorts.rhom`, what is the largest number of
   rounds that the built program survives? Change `c_sort` to take the
   comparing function as a parameter, and call it with `up` and `down`.
4. **Hide a library.** Build `plasma`, make a folder for it without a
   `lib`, and run it with `RHOM_LIBRARY_PATH` set to an empty directory.
   It still runs. Which of the four places found SDL? Use
   `DYLD_PRINT_LIBRARIES` to see.
5. **Both ways.** `flock picture` needs no window and no C. Can the flock
   be built for wasm? Read what the build says, then make a package with
   `boids.rhom`, `picture.rhom` and a small `main` that can, and show its
   picture on chapter 17's page.

## The end of the book

You have seen all of Rhom that there is today. The appendices are for
looking things up: [Rhom at a glance](a-glance.md) has the whole language
on a few pages, and [Coming from another language](b-coming-from.md) has
the habits that bite.

The best next step is a program of your own. Start it small, keep it
running, and change it while it runs. When it is good, build it and send
someone the link, or the folder.
