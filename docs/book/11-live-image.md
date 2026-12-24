# 11. The live image

In most compiled languages a program is a thing you build, run, watch,
stop, change and build again. In Rhom the program is a place you work
*in*. It is called the **image**: the functions, structs and variables that
are defined at this moment, compiled and in memory. You add to it and change
it one definition at a time, and it never has to stop for that.

You have been using the image since chapter 1, every time you typed at the
prompt. This chapter shows what it can do:

- the prompt's tools for finding your way around a running program;
- a function replaced while a loop that calls it is running;
- a file reloaded under a running program without losing its state;
- a struct given new fields, with the values made before brought over;
- all of it from the editor, **rayed**, where a keystroke sends the
  function under the cursor to the image.

The example is Conway's Game of Life. The programs are in
`examples/book/11-live-image`.

## Life

A board of cells, each alive or dead. In each generation a cell looks at
its eight neighbours: a dead cell with exactly three live neighbours comes
alive, and a live cell with two or three stays alive. Everything else dies
or stays dead.

[life.rhom](../../examples/book/11-live-image/life.rhom) keeps the board
as one packed array of bools, row after row:

```
let width = 64
let height = 48

/// How many of the eight cells around (x, y) are alive. The board wraps:
/// the cell left of column 0 is in the last column.
fn neighbours(cells: [bool], x: int, y: int) -> int {
    var n = 0
    for dy in -1..=1 {
        for dx in -1..=1 {
            if dx == 0 && dy == 0 { continue }
            let nx = (x + dx + width) % width
            let ny = (y + dy + height) % height
            if cells[ny * width + nx] { n += 1 }
        }
    }
    n
}

/// The rule: is a cell alive next, given what it was and how many
/// neighbours it has?
fn alive(was: bool, n: int) -> bool {
    n == 3 || (was && n == 2)
}

/// The next generation, as a new board.
fn step(cells: [bool]) -> [bool] {
    var next = [bool](width * height, false)
    for y in 0..height {
        for x in 0..width {
            let i = y * width + x
            next[i] = alive(cells[i], neighbours(cells, x, y))
        }
    }
    next
}
```

The whole rule of the game is the one line in `alive`. It is a function of
its own on purpose: it is the part you will want to change.

`soup` fills a board at random (with `seed(7)`, so every run is the same),
`count` counts the living, and `picture` draws the board into an `image`,
six pixels to a cell. `main` runs 120 generations and saves three of them:

```
$ rhom examples/book/11-live-image/life.rhom
generation 0: 1122 alive
generation 20: 550 alive
generation 120: 218 alive
```

| Generation 0 | Generation 20 | Generation 120 |
| --- | --- | --- |
| ![The board at the start: random cells](images/11-life-0.png) | ![After 20 generations: clumps and gaps](images/11-life-20.png) | ![After 120 generations: a few stable shapes](images/11-life-120.png) |

That is a program in the ordinary sense: it starts, works and ends. Now
make it one that stays.

## A program that stays

[life2.rhom](../../examples/book/11-live-image/life2.rhom) has the same
functions. What changes is where the state lives. The board and the
generation number move out of `main` into `var`s of the module, and a loop
runs until somebody says stop:

```
var cells = soup()
var generation = 0
var running = true

/// How long to wait between generations, in seconds.
let pause = 0.05

/// Go from generation to generation until `running` is false, or for
/// `turns` generations.
fn run(turns: int? = none) {
    running = true
    var done = 0
    while running && (turns == none || done < turns) {
        cells = step(cells)
        generation += 1
        done += 1
        if generation % 10 == 0 {
            print("generation {generation}: {count(cells)} alive")
        }
        sleep(pause)
    }
}
```

State in a module's `var`s is state you can reach: from the prompt, from
the editor, from another thread. A local variable of `main` is out of
reach until `main` returns, which a program of this kind never does.

## Finding your way at the prompt

Start Rhom in the example's directory and load the file as a module:

```
$ cd examples/book/11-live-image
$ rhom
rhom 0.1.0  (,help for commands)
main> import life2
main> life2.generation
error: `generation` is private to the module `life2`
  at <repl>:1:6
  1 | life2.generation
    |      ^
  hint: to use it from other modules, write `pub` before its definition in `life2`
```

The prompt shows the module you are in, and you are in `main`, an importer
like any other. `in` moves the prompt *inside* a module, where its private
names are yours:

```
main> in life2
life2> generation
0
life2> run(30)
generation 10: 739 alive
generation 20: 550 alive
generation 30: 509 alive
life2> generation
30
```

The image can describe itself. `,doc` shows a definition with its `///`
lines, `,sig` the definition alone, `,apropos` every name that contains
some text, and `,time` how long an expression takes:

```
life2> ,doc alive
fn alive(was: bool, n: int) -> bool

The rule: is a cell alive next, given what it was and how many
neighbours it has?
life2> ,sig step
fn step(cells: [bool]) -> [bool]
life2> ,apropos neigh
  neighbours  fn neighbours(cells: [bool], x: int, y: int) -> int
life2> ,time count(step(cells))
1111
0.668 ms (and 50.6 ms to compile and print)
```

(The first number is how long the expression ran. Compiling the line you
typed is counted apart, so a short run is not hidden by it.)

The comma commands belong to the terminal. `in`, `reload`, `reset`, `import`
and `seal` are forms of the language, so an editor can send them too.

| At the prompt | What it does |
| --- | --- |
| `in a.b` | work inside the module `a.b` |
| `reload a.b` | read the module's file again; its `var`s keep their values |
| `reset a.b` | give the module's `var`s their starting values again |
| `seal a.b` | let the module's functions call each other directly (see below) |
| `,load FILE` | evaluate a file's forms in the current module |
| `,doc NAME`, `,sig NAME` | a definition, with or without its `///` lines |
| `,apropos TEXT` | the names that contain TEXT |
| `,time EXPR` | evaluate, and say how long it ran |

## Changing a function while it runs

`run()` with no number never returns, and a prompt that is busy cannot take
your next line. So give the loop a thread of its own (threads are the next
chapter; `spawn` starts one, and that is all you need here):

```
life2> let t = spawn(fn() { run() })
life2> generation 10: 739 alive
generation 20: 550 alive
generation
24
```

The program is running, and the prompt is still yours. What the program
prints lands wherever the cursor happens to be, which makes the session
untidy and proves the point: asking for `generation` between two of its
lines gave 24.

Now change the rule. In this variant, sometimes called Life without Death,
a cell that is alive stays alive. Type the new `alive` while the loop runs:

```
life2> generation 30: 509 alive
generation 40: 446 alive
fn alive(was: bool, n: int) -> bool { was || n == 3 }
alive
life2> generation 50: 1173 alive
generation 60: 2032 alive
generation 70: 2320 alive
```

The count had been falling. From the next generation it climbs. Nothing was
stopped, restarted or reloaded: the loop in `run`, and the loop in `step`
that it was in the middle of, simply began getting the new answer.

A running program can be asked for a picture of itself:

```
picture(cells, 6).save("now.png")
```

![The board after forty generations of the changed rule: a maze of live cells](images/11-life-grown.png)

Put the old rule back, and the maze collapses at once. Then give the
program a new board, by assigning to its `var`, and at last stop it:

```
fn alive(was: bool, n: int) -> bool { n == 3 || (was && n == 2) }
generation 100: 6 alive
alive
life2> generation 110: 6 alive
generation 120: 6 alive
cells = soup()
life2> generation 130: 738 alive
generation 140: 549 alive
running = false
life2> join(t)
life2> generation
143
```

### How it works

![A call goes through a cell; a new definition swaps the cell's pointer](figures/11-redefine.svg)

Each form you send is compiled by itself to machine code. A global function
is never called directly: the call goes through the function's **cell**, a
slot that holds a pointer to its current code. A new definition is compiled
beside the old one, and then the pointer in the cell is swapped.

- A call that is under way finishes in the old code. Nothing is pulled out
  from under it.
- The next call runs the new code, even from a loop that never returns.
- The old code is simply no longer reached.

The price is one indirect call. Where the compiler copies a small function
into its caller for speed, it leaves a check that the function has not been
redefined, so the promise holds there too.

> **Coming from Python:** you can rebind a function in a running Python
> program as well. The difference is that this is compiled, typed machine
> code, and that the tools (the prompt, the debugger, the editor) are built
> around doing it all day.
>
> **Coming from C or Rust:** there is no "hot reload" framework here, no
> dynamic library to swap and no state to serialise. Redefinition is how
> the language runs every form, the first time as well.

## Reloading a file: `let` and `var`

Typing a function at the prompt changes the image but not the file. The
usual way round is the other one: edit the file, then tell the image.

`reload life2` reads the module's whole file again. Functions are compiled
again. For values, the two kinds of binding part ways:

![On reload a function is compiled again, a let is worked out again, and a var keeps its value](figures/11-reload.svg)

Edit `life2.rhom` so that `pause` is `0.01`, save, and:

```
life2> pause
0.05
life2> reload life2
life2> pause
0.01
life2> generation
30
```

- A top-level **`let`** is a constant of the source. The source changed, so
  it is worked out again.
- A top-level **`var`** is the program's state. It already has a value, so
  its starting value is *not* run again: `generation` is still 30 and the
  board is as the last generation left it.

So the rule for a program you mean to change while it runs: what the program
*is* goes in `fn` and `let`; what the program *has got to so far* goes in
`var`.

When you do want a fresh start, `reset` runs every `var`'s starting value
again:

```
life2> reset life2
life2> generation
0
```

A definition you delete from the file is removed from the image by the
reload, so the image does not fill up with leftovers.

## Changing a struct

Functions are the easy case. Data is harder: change a struct's fields, and
what of the values that already exist? In most live systems they are
orphans. Rhom brings them over.

Say each cell should remember its age. Start with a board of plain cells
and a function on them:

```
main> struct Cell { alive: bool }
Cell
main> var board = [Cell(true), Cell(false), Cell(true)]
main> fn show(c: Cell) -> str { if c.alive { "#" } else { "." } }
show
main> board |> map(show) |> join("")
"#.#"
```

Now define `Cell` again, with a field more:

```
main> struct Cell { alive: bool, age: int = 0 }
note: 3 values of `Cell` brought over to its new definition
note: compiled again for the new definitions: `show`
Cell
main> board
[Cell(true, 0), Cell(false, 0), Cell(true, 0)]
main> board[0].age
0
main> board |> map(show) |> join("")
"#.#"
```

Two things happened, and each is reported:

- **The values came over.** A field with the same name kept its value; the
  new field took its default. That is why a field added to a struct in a
  running program should have a default.
- **The code came over.** `show` relied on `Cell`, so it was compiled again
  for the new layout. You did not have to know that, or find it.

When a function cannot follow, you are told which, and why:

```
main> struct Cell { on: bool, age: int = 0 }
note: `show` still uses the old `Cell`, because it does not compile with the new one:
error: `Cell` has no field `alive`
  at <repl>:1:31
  1 | fn show(c: Cell) -> str { if c.alive { "#" } else { "." } }
    |                               ^
  hint: the fields of `Cell` are: on, age
Cell
```

(Before that note came another, that a value could not be brought over
because the new field `on` has no default.) Mend `show`, or the struct, and
the image is whole again.

## When a module is finished: `seal` and `-O`

Being changeable costs a little: a call through the cell, and a record of
each function's variables for the break prompt. Two switches trade that
away.

- **`seal`**, on a line of its own in a module's file (or `seal m` at the
  prompt), says the module is done. Its functions call each other directly,
  and its frames keep only a name and a place. In return a sealed function
  cannot be redefined from the prompt:

  ```
  life2> seal life2
  life2> fn alive(was: bool, n: int) -> bool { was || n == 3 }
  error: the module `life2` is sealed, so its functions are defined again only by reloading it
    at <repl>:1:1
    1 | fn alive(was: bool, n: int) -> bool { was || n == 3 }
      | ^
    hint: change the function in life2.rhom, then `reload life2`; or take `seal` out of the file and reload it
  ```

  Reloading its file still works, and a file reloaded without its `seal`
  line is unsealed.
- **`rhom -O file.rhom`** runs a whole program without the record of locals.
  The break prompt still shows the frames, but `,locals` has nothing to
  show.

How much they buy depends on the program. Code with many small calls
between structs gains most; Rhom's own measurements on such a program show
a quarter or so. Life's time goes into array reads in two tight loops, and
there neither switch made a difference we could measure. So leave both off
while you are working, and measure before you believe.

## Live editing with rayed

The prompt is one door into the image. **rayed**, the editor that comes
with Rhom's course, is another, and it is where the live image pays off:
the code you change is in a file from the start, and sending it is a
keystroke.

rayed starts a Rhom image of its own the first time you send something
from a `.rhom` file (it runs `rhom --swank`, and talks to it over a
socket). You do not manage it.

![rayed with life2.rhom above and the Rhom REPL below](figures/11-rayed.svg)

### A session

**1. Open and run.** Open `life2.rhom`. Press `SPC m r r`, or right-press
and choose Run. rayed saves the file, loads all of it into the image and
calls its `main()`, as `rhom run` would. The Rhom REPL pane opens under the
file and the generations begin to scroll:

```
generation 10: 739 alive
generation 20: 550 alive
```

**2. Change the rule under it.** Move into `alive` and change its body to
`was || n == 3`. Press `C-M-x` (Control, Meta and x together; `C-c C-c` is
the same). rayed sends that one function, with its `///` lines, and nothing
else. The program does not stop, and the next lines in the REPL pane show
the count climbing. Change it back and press `C-M-x` again.

The sends you will use most:

| Key | Sends |
| --- | --- |
| `C-M-x` or `C-c C-c` | the definition the point is in |
| `C-x C-e` | the expression before the point |
| `C-c C-r` | the selection |
| `C-c C-k` | the whole file |
| `SPC m r r` | the whole file, and then calls `main()` |

A form is sent as if from its own line of the file, so an error in it, and
any break later, names the file's real line.

**3. Talk to it.** After a send, the REPL pane's prompt is in the file's
module: `life2 ◆>`. Type there as at the terminal prompt:

```
life2 ◆> count(cells)
2287
life2 ◆> cells = soup()
```

What the program prints, and an error found before any code ran, show up
in the same pane.

**4. Ask the image.** With the point on a name:

- `M-.` goes to its definition, where the image says it is, in this file
  or another;
- `C-c C-d d` describes it: its signature and `///` lines;
- `C-c C-w c` lists who calls it, and `C-c C-w w` what it calls
  (who-references and who-sets are in the same menu). On `neighbours`,
  who-calls answers `step`;
- `TAB` completes a name from the names the image has;
- as you type a call, the function's signature shows in the echo area;
- `C-c S-i` opens the inspector on a value, such as `cells`.

These answers come from the running image, not from a guess at the text,
so they are right for code you defined a minute ago.

**5. Break something.** In `neighbours`, change the line that wraps the row
to `let ny = y + dy`, and send it with `C-M-x`. At the next generation the
program stops, and the debugger takes the REPL pane's place:

![The debugger pane: the error, the restarts and the frames](figures/11-rayed-debugger.svg)

This is chapter 9's break prompt with keys in place of comma commands. Move
to a frame and:

| Key | In the debugger |
| --- | --- |
| `t` | show the frame's locals |
| `RET` or `v` | go to the frame's line in the file |
| `e` | evaluate an expression in the frame |
| `r` | call the frame's function again, as it is defined now |
| `R` | go on, with a value in place of what failed |
| `a` | give up |

`t` on the top frame shows `dy = -1` and `ny = -1`: the row above row 0,
which does not exist. Without leaving the debugger, put the wrap back in
`neighbours` and send it with `C-M-x`. Then press `r` on the frame of
`neighbours`. The mended function is called with the same arguments, it
returns to the `step` that was waiting for it, and the generations carry
on from where they stopped. The board never noticed.

**6. Stop it and step.** `C-c C-b` interrupts a running program and stops
it in the same debugger. From there `c` continues, and `s`, `x` and `o`
step: into the next function entered or loop turn, over calls, or out to
the caller.

**7. Fast code.** `SPC m r f` (or Fast code, under More in the menu)
compiles the image as `rhom -O` does, and again switches it back. While it
is on, a break shows no locals. Turn it on to see how fast a thing really
runs, and off to work.

`SPC m r` has the rest: `s` starts an image, `c` connects to one that
another program serves (a program started with `rhom run app.rhom --swank
127.0.0.1:4005`), and `d` leaves it.

### A way of working

With this loop in hand, a session tends to go like this:

1. Run the program once, and leave it running.
2. Write or change one function. Send it. Look at the result, in the
   program's window or output or at the REPL.
3. When something breaks, look at the frame, mend the function, restart
   the frame.
4. Now and then, send the whole file (`C-c C-k`) or Run again, to be sure
   that the file alone still makes the program. The file is the record; the
   image is rebuilt from it.

The last point matters. An image you have typed at for an hour can hold
things the file does not: a helper defined at the prompt, a `var` poked by
hand. Keep what matters in the file, and run from clean before you call a
thing done.

## Try it

1. With `life2` running on its thread, change `alive` to HighLife: a dead
   cell also comes alive with six neighbours. Watch the count, save a
   picture, and change it back.
2. Change `colour` while it runs so that live cells are green, and save
   two pictures, before and after. Then make `picture` take the colours as
   parameters with defaults.
3. Add `var births = 0` to `life2.rhom` and make `step` count the cells
   that come alive. `reload life2` while the program runs. Which values
   survived the reload, and which were set afresh?
4. Give the board a struct: `struct Board { width: int, height: int,
   cells: [bool] }`, with a `var board`. Then, at the prompt, define `Board`
   again with a field `generation: int = 0`. What do the notes say? What
   happens if you leave the default out?
5. In rayed, put the bug from step 5 into `neighbours` yourself, and this
   time use `R` to go on with a value instead of mending the function. How
   often must you do it, and why is `r` the better cure?

Next: [Threads](12-threads.md), where the board is computed on every core
at once.
