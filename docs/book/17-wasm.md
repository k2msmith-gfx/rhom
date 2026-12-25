# 17. A program for the browser

Every program so far has needed `rhom` to run it. This chapter makes one
that does not: `rhom build` compiles a program ahead of time into a
WebAssembly file, which runs wherever there is something that runs
WebAssembly. That includes every web browser.

You build a program that draws a Julia set (chapter 7), run the built file
in the terminal, and then put it on a web page with a box for the seed and
a button. The page shows what the program prints and the picture it saves.

![A web page with a seed, a Run button, two lines of output and a Julia set](images/17-page.png)

The files are in `examples/book/17-wasm`. Building needs `wasm-ld`, and the
terminal runs use `wasmtime`; both are in the `nix develop` shell. The
times are from an Apple M4 Pro.

## The program

`julia.rhom` is chapter 7's Julia set with chapter 8's types, and it takes
its seed from the command line:

```
/// The seed from the command line: two numbers, or the first set of chapter 7.
fn seed(words) {
    if len(words) == 0 { return (-0.8, 0.156) }
    if len(words) != 2 {
        error("julia needs two numbers, the two parts of the seed, but it was given {len(words)}")
    }
    (float(words[0]), float(words[1]))
}

fn main() {
    let (cr, ci) = seed(args())
    let img = image(480, 320)
    let start = clock()
    let inside = draw(img, cr, ci, 300)
    print("the Julia set of {cr} + {ci}i in {(clock() - start) * 1000:.0} ms")
    print("{inside} of {img.width * img.height} pixels never leave")
    img.save("julia.png")
}
```

It reads its arguments, prints two lines and saves a picture. Run it the
usual way first, so that you know what it should do:

```
$ rhom julia.rhom
the Julia set of -0.8 + 0.156i in 67 ms
5156 of 153600 pixels never leave
```

## Building it

```
$ rhom build julia.rhom
built julia.wasm (2543 KB): run it with `wasmtime --dir=. julia.wasm`
```

`julia.wasm` is the whole program: your functions, compiled, and Rhom's
runtime (the collector, strings, arrays, images, the PNG writer). Nearly
all of the 2.5 MB is the runtime, so a bigger program is hardly a bigger
file. `rhom build -o NAME` gives the file another name, and `rhom build`
alone, in a package's directory, builds the package (chapter 10).

`wasmtime` runs it:

```
$ wasmtime --dir=. julia.wasm 0.285 0.01
the Julia set of 0.285 + 0.01i in 78 ms
14 of 153600 pixels never leave
```

It is the same program. The words after the file's name are its `args()`,
and `julia.png` is in the directory. It is also about as fast: the
compiler is the same one, aimed at another machine.

`--dir=.` matters. A WebAssembly program can touch nothing that it is not
given, and that includes your files. Without it:

```
$ wasmtime julia.wasm
the Julia set of -0.8 + 0.156i in 88 ms
5156 of 153600 pixels never leave
error: "julia.png" cannot be written: the program was given no directory to use
  at julia.rhom:62:8
  62 |     img.save("julia.png")
     |        ^
  hint: a built program sees only the directories it is given: run it as `wasmtime --dir=. program.wasm` to give it the one it is run from
  backtrace:
    [0] main  at julia.rhom:62:8
```

An error in a built program is reported as `rhom` reports it, with the
place, the line and the hint, and the program ends with status 1.

> **Coming from C:** there is no `julia.o` and no link step of your own.
> `rhom build` compiles, links the runtime and writes the finished file.

## What a built program asks for

The file has no code for printing, for the clock or for opening a file.
It has a list of twenty functions that it expects to be handed when it
starts, with names such as `fd_write`, `clock_time_get` and `path_open`.
The list is a standard, WASI, and `wasmtime` is a program that provides
it.

![julia.rhom is built into julia.wasm, which asks for functions that either wasmtime or a web page provides](figures/17-hosts.svg)

A browser runs WebAssembly and provides nothing. So a page that runs
`julia.wasm` must hand it the twenty functions itself, written in
JavaScript. That is `wasi.js`, about 200 lines, and it is the same for
every Rhom program. Two of its functions show what the rest are like.
What the program prints arrives as pieces of its memory:

```
fd_write(fd, vectors, count, result) {
    let written = 0
    for (const piece of pieces(vectors, count)) {
        if (streams[fd]) {
            const [say, decoder] = streams[fd]
            const said = decoder.decode(piece.slice(), { stream: true })
            if (said) say(said)
        } else {
            ...
```

Descriptor 1 is what `print` writes to and 2 is where an error's report
goes; `say` is a function that the page supplies. Any other descriptor is
a file, and a page has no directory to give. So `wasi.js` keeps the files
in memory, in a `Map` from a name to bytes: `img.save("julia.png")` puts
an entry in the map, and the page takes it out afterwards.

All of it is behind one function:

```
import { run } from "./wasi.js"

const result = await run("julia.wasm", {
    args: ["0.285", "0.01"],
    out: text => ...,       // what the program prints
    err: text => ...,       // an error's report
})
result.status               // 0, or 1 after an error
result.files                // a Map: "julia.png" -> its bytes
```

You do not have to read the rest of `wasi.js` to use it. Do read it once:
it is the whole of what stands between your program and the page.

## The page

`index.html` has a box for the seed, a button, a place for output, a place
for errors and a place for pictures. Its script is short:

```
async function draw() {
    output.textContent = errors.textContent = ""
    pictures.replaceChildren()
    const args = seed.value.split(" ").filter(word => word !== "")
    try {
        const result = await run("julia.wasm", {
            args,
            out: text => output.textContent += text,
            err: text => errors.textContent += text,
        })
        // Every .png the program saved becomes a picture on the page.
        for (const [name, data] of result.files) {
            if (!name.endsWith(".png")) continue
            const picture = document.createElement("img")
            picture.src = URL.createObjectURL(new Blob([data], { type: "image/png" }))
            picture.alt = picture.title = name
            pictures.append(picture)
        }
        if (result.status !== 0) errors.textContent += `(the program ended with status ${result.status})\n`
    } catch (broken) {
        errors.textContent += `The program could not run: ${broken}\n`
    }
}
```

The words in the box are the program's command line. Each press of the
button starts the program from the beginning, as each `wasmtime` did, with
fresh memory and no files.

## Trying it in the browser

A browser will not load a WebAssembly file from a page that was opened
straight from the disk. The page has to come from a web server, and any
one will do. Python has one built in:

```
$ cd examples/book/17-wasm
$ rhom build julia.rhom
built julia.wasm (2543 KB): run it with `wasmtime --dir=. julia.wasm`
$ python3 -m http.server 8000
```

Open `http://localhost:8000`. The page runs the program once as it loads:
two lines of output, and the picture at the top of this chapter. In Chrome
the set takes 90 ms, against 67 ms in `rhom` and 88 ms in `wasmtime`.

Then test it as you would test any program, through its inputs:

- Type `0.285 0.01` in the box and press Run: another set.
- Type `0.3` alone. The program's own `error` appears in red, exactly as
  the terminal showed it:

  ```
  error: julia needs two numbers, the two parts of the seed, but it was given 1
    at julia.rhom:50:9
    50 |         error("julia needs two numbers, the two parts of the seed, but it was given {len(words)}")
       |         ^
    backtrace:
      [0] seed  at julia.rhom:50:9
      [1] main  at julia.rhom:56:20
  (the program ended with status 1)
  ```

- Open `http://localhost:8000/?seed=-0.4+0.6`. The page takes its first
  seed from the address, so a set has a link that you can send.

When something goes wrong that is not the program's doing, the page says
so in its own words. This is Chrome when `julia.wasm` was never built,
so that the server has no such file to send:

```
The program could not run: TypeError: Failed to execute 'compile' on 'WebAssembly': HTTP status code is not ok
```

For anything stranger, look at the browser's console (in Chrome: View,
Developer, JavaScript Console).

The loop for changing the program is: edit `julia.rhom`, `rhom build
julia.rhom`, reload the page. If the reload shows the old program, the
browser has kept the old file: reload with Shift held down.

> **Coming from JavaScript:** the program runs on the page's own thread
> and does not come back until `main` returns, so the page shows nothing
> and answers nothing meanwhile. For 90 ms nobody notices. For a program
> that takes seconds, run it in a Web Worker; the last exercise does.

## What runs when you build

`rhom build` does not only read your file. It loads it, as `rhom` does,
because macros (chapter 15) are code that must run to compile the rest.
So the lines outside any function run during the build. `loading.rhom`
shows it:

```
print("loading: making the table")
let table = [0, 1, 2, 3, 4].map(fn(n) { n * n })

fn main() {
    print("main: the table is {table}")
}
```

```
$ rhom build loading.rhom
loading: making the table
built loading.wasm (2509 KB): run it with `wasmtime --dir=. loading.wasm`
$ wasmtime loading.wasm
loading: making the table
main: the table is [0, 1, 4, 9, 16]
```

The line is printed twice: once while building, and once when the built
program starts and makes its own table. What is in the file is the code,
not the values the build worked out. Keep a program's work in `main` and
the functions it calls, and leave the top level for definitions.

## What a built program has not got

A built program has left the image behind, and a web page is not your
machine. Three things are missing, and each says so:

- **The live image.** There is no prompt and no break prompt, and nothing
  can be defined again while it runs. `doc`, `signature`, `apropos` and
  `expand`, which ask the image, are errors.
- **Threads.** There is one. `parallel_for` and `pmap` work, one piece
  after another; `spawn` is an error. `threads.rhom` meets it:

  ```
  $ rhom build threads.rhom
  built threads.wasm (2508 KB): run it with `wasmtime --dir=. threads.wasm`
  $ wasmtime threads.wasm
  [1, 4, 9, 16]
  error: `spawn` needs another thread, and a program built for wasm has only one
    at threads.rhom:9:18
    9 |     let worker = spawn(fn() { 6 * 7 })
      |                  ^
    hint: `parallel_for` and `pmap` work there, one piece of work after another; a program built with `rhom build --native` has threads
    backtrace:
      [0] main  at threads.rhom:9:18
  ```

- **C.** A program with an `extern fn` does not build, which rules out
  SDL's windows and the `gpu` package. The build stops and names the
  function.

In a page there is also nobody at a keyboard: `input` gives `none`.

These are missing because of where a wasm program runs, not because
the program was built. The next chapter builds the same programs for your
own machine, where the threads and the C come back.

## Try it

1. **Your own colours.** Change `palette` in `julia.rhom`, build, and
   reload. Then break `julia.rhom` on purpose with a name that is not
   defined inside `draw`. When do you find out, and where is it shown?
2. **A second number.** Let a third word on the command line be the limit
   of turns, 300 if it is left out. Add a box for it to the page.
3. **Two pictures.** Have the program also save `mandelbrot.png`. The page
   needs no change. Why not?
4. **A file going in.** `run` takes `files`, a map from a name to text or
   bytes. Copy chapter 4's `words.rhom` and `speech.txt` here, and make a
   page that fetches the text, hands it over as `speech.txt` and shows the
   count. Then add a box to type the text in.
5. **A page that stays awake.** Raise the picture to 1920 by 1280 and the
   limit to 2000, and try to scroll the page while it draws. Move the call
   of `run` into a Web Worker, which posts the output and the files back
   to the page as messages.

## Next

`julia.wasm` runs anywhere, at the price of threads and C. The last
chapter pays the other price: a program that runs only on machines like
yours, with everything: [A program for your own machine](18-native.md).
