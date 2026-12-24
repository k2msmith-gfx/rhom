# 9. Errors and the break prompt

Programs go wrong. This chapter is about what Rhom does when one does, and
it has two halves:

- how a program deals with trouble it can foresee: `none`, `error`,
  `assert` and `try`;
- what you do about trouble nobody foresaw: the **break prompt**, where a
  failed program stands still while you look inside it, mend it and send it
  on its way.

The example is the stock list of a small art shop. It starts as a program
that trusts every line it is given, and ends as one that reports each bad
line and keeps going. The programs are in `examples/book/09-errors`.

## A program that trusts its input

Each line of the stock is a name, a count and a price. The shop wants to
know what it all is worth ([inventory.rhom](../../examples/book/09-errors/inventory.rhom)):

```
let stock = """
brush, 12, 3.50
canvas, 4, 18.00
easel, two, 45.00
ink, 30
paper, 200, 0.05
"""

/// What one line of stock is worth: its count times its price.
fn value(line) {
    let parts = line.split(", ")
    let count = parse_int(parts[1])
    let price = parse_float(parts[2])
    count * price
}

fn total(text) {
    var sum = 0.0
    for line in lines(text) {
        sum += value(line)
    }
    sum
}

fn main() {
    let worth = total(stock)
    print("the stock is worth {worth:.2}")
}
```

Two lines are wrong: somebody typed `two` for a count, and the ink has no
price. Run it:

```
$ rhom examples/book/09-errors/inventory.rhom
error: `*` is not defined for none and a float
  at examples/book/09-errors/inventory.rhom:19:11
  19 |     count * price
     |           ^
  hint: one side is `none`: perhaps a map has no such key, a function ended without giving a value, or an `if` has no `else`
  backtrace:
    [0] value      at examples/book/09-errors/inventory.rhom:19:11
    [1] total      at examples/book/09-errors/inventory.rhom:25:16
    [2] main       at examples/book/09-errors/inventory.rhom:31:17
    [3] top level  at <start>:1:1
```

## Reading an error

Every error Rhom reports has the same parts, in the same order.

![The four parts of an error message](figures/09-error-message.svg)

- **What is wrong**, in terms of the program: the operator and the values
  it was given, not the compiler's inner life. `parse_int("two")` gave
  `none`, and `none * 45.0` means nothing.
- **Where**: the file, the line and the column, then the line itself with
  a `^` under the place. Errors found while the program runs have a
  position too, not only those found while it is compiled.
- **A hint**, when there is a likely cause or fix.
- **The backtrace**: the calls that were under way, innermost first. Read
  it downwards as "`value`, which `total` called, which `main` called".

The hints know the habits of other languages:

```
$ rhom -e 'let x = 2
if x = 2 { 1 } else { 0 }'
error: expected `{`, found `=`
  at <-e>:2:6
  2 | if x = 2 { 1 } else { 0 }
    |      ^
  hint: `=` assigns; to compare two values write `==`
```

A name that is nearly right gets a suggestion:

```
error: `lenght` is not defined
  at w.rhom:7:11
  7 |     print(lenght("abc"))
    |           ^
  hint: did you mean `length`?
```

And where the types on both sides are known, a mistake is found before
anything runs:

```
$ rhom -e '1 + "a"'
error: `+` is not defined for an int and a str
  at <-e>:1:3
  1 | 1 + "a"
    |   ^
  hint: to join text use `++`, and turn the other value into text with `str(...)`
```

> **Coming from C:** there is no undefined behaviour to fall into. An index
> out of range, an int that overflows 64 bits, a field read from `none`:
> each is an error with a position, never a wrong answer or a crash later.

## The gentle way: `none`

Not every failure deserves an error. "This text is not a number" is an
ordinary answer to "what number is this text?", so `parse_int` and
`parse_float` answer `none` and leave the decision to the caller. A map does
the same for a key it does not have.

The second version ([inventory2.rhom](../../examples/book/09-errors/inventory2.rhom))
follows their lead. Its `item` gives an `Item`, or `none` for a line it
cannot read, and the type says so: `Item?`.

```
struct Item { name: str, count: int, price: float }

/// The item a line describes, or `none` if the line is not
/// `name, count, price`.
fn item(line: str) -> Item? {
    let parts = line.split(", ")
    if parts.len != 3 { return none }
    let count = parse_int(parts[1])
    let price = parse_float(parts[2])
    if count == none || price == none { return none }
    Item(parts[0], count, price)
}
```

The caller takes the two cases apart with `match`:

```
    for line in lines(stock) {
        match item(line) {
            none => {
                print("skipped: {line}")
                skipped += 1
            }
            Item(_, count, price) => { sum += count * price }
        }
    }
```

```
$ rhom examples/book/09-errors/inventory2.rhom
skipped: easel, two, 45.00
skipped: ink, 30
the stock is worth 124.00, with 2 lines skipped
```

Use `none` when "nothing" is a fair answer and the caller is right there to
ask. Its weakness shows here already: the shopkeeper learns that a line was
skipped, but not *why*. `none` carries no explanation.

> **Coming from Python:** `none` is not a value that slips through
> everywhere. A parameter declared `Item` refuses it; only `Item?` takes
> it. The `?` in a signature tells the reader to check.

## Errors of your own

`error(message)` stops with an error of the program's own. A second value
is the hint. It is reported exactly as the language's errors are, so a
message you write should do what theirs do: name the values, and say what to
try.

`assert(condition, message)` is the short form for a thing that must be
true.

The third version ([inventory3.rhom](../../examples/book/09-errors/inventory3.rhom))
makes `item` give an `Item` or raise an error that says which line, and
what is wrong with it:

```
fn item(line: str, number: int) -> Item {
    let parts = line.split(", ")
    if parts.len != 3 {
        error("line {number} has {parts.len} parts, not 3",
              "write it as `name, count, price`")
    }
    let count = parse_int(parts[1])
    if count == none {
        error("line {number}: the count \"{parts[1]}\" is not a whole number",
              "write the count in digits, as in `easel, 2, 45.00`")
    }
    let price = parse_float(parts[2])
    if price == none {
        error("line {number}: the price \"{parts[2]}\" is not a number")
    }
    assert(count >= 0, "line {number}: a count cannot be negative")
    Item(parts[0], count, price)
}
```

The result type is `Item` again, without the `?`: whoever gets a value back
gets a good one.

## Catching: `try`

An error that nothing catches stops the program. `try` catches it:

```
let r = try half(3) catch e {
    print(e.message)
    0
}
```

`try body catch e { handler }` is an expression. Its value is the body's
value, or, if an error stopped the body, the handler's. `e` is the error, a
struct with three fields: `e.message`, `e.hint` (`""` if there was none) and
`e.line`. The name can be left out when you do not need it:

```
let n = try int(text) catch { -1 }
```

`try` catches every error raised inside the body, however deep in the calls,
and whether it is the program's (`error`, `assert`) or the language's (an
index out of range, a wrong type, `1 / 0`). It does not catch Ctrl-C.

`load` uses it once for each line, so one bad line costs one line:

```
/// Every item that can be read from the text, in a map by name. What
/// cannot be read is pushed onto `problems`.
fn load(text: str, var problems: [str]) {
    var items: [str: Item] = [:]
    var number = 0
    for line in lines(text) {
        number += 1
        if line.trim() == "" { continue }
        try {
            let it = item(line, number)
            items[it.name] = it
        } catch e {
            problems.push(e.message)
        }
    }
    items
}
```

Where the `try` stands decides how much is lost. Around the whole loop, the
first bad line would end the loading. Around one line, the rest still load.

### `try` without `catch`

Without a `catch`, `try body` gives the body's value or the error itself,
as a value. `match` tells them apart, and `Error(message)` is a pattern like
any struct's. `stock_text` reads the file named on the command line and
falls back on a built-in list:

```
fn stock_text(path) -> str {
    if path == none { return built_in }
    match try read_file(path) {
        Error(message) => {
            print("note: {message}; using the built-in stock")
            built_in
        }
        text => text
    }
}
```

Now the same data that broke the first program:

```
$ rhom examples/book/09-errors/inventory3.rhom examples/book/09-errors/stock.txt
brush      12 at   3.50
canvas      4 at  18.00
paper     200 at   0.05
the stock is worth 124.00
problem: line 3: the count "two" is not a whole number
problem: line 4 has 2 parts, not 3
```

and a file that is not there:

```
$ rhom examples/book/09-errors/inventory3.rhom nope.txt
note: there is no file "nope.txt"; using the built-in stock
brush      12 at   3.50
canvas      4 at  18.00
paper     200 at   0.05
the stock is worth 124.00
```

### Which one?

| The situation | Use |
| --- | --- |
| "Nothing" is a normal answer, and the caller is next to the call | `none` and an optional type |
| The caller cannot go on, and somebody should be told why | `error(message, hint)` |
| A thing that must be true if the program is right | `assert` |
| You can do something sensible about a failure | `try ... catch` |
| You cannot | nothing: let it stop, and read on |

Do not wrap code in `try` just to keep it quiet. An error that is caught and
dropped is a bug with its evidence thrown away.

## The break prompt

So far an uncaught error ended the program, as it would in most languages:
the stack is gone, and all that is left is the message.

At Rhom's prompt, and in a program started with `--break`, it goes
otherwise. The error does **not** unwind the stack. The failing operation
stops where it is and hands you a prompt *inside* the function that failed,
with every caller still waiting above it.

Go back to the first, trusting program:

```
$ rhom --break examples/book/09-errors/inventory.rhom
break: `*` is not defined for none and a float
  [0] value      at examples/book/09-errors/inventory.rhom:19:11
  [1] total      at examples/book/09-errors/inventory.rhom:25:16
  [2] main       at examples/book/09-errors/inventory.rhom:31:17
  [3] top level  at <start>:1:1
  hint: one side is `none`: perhaps a map has no such key, a function ended without giving a value, or an `if` has no `else`
break[0]>
```

`break[0]>` means: stopped, and looking at frame 0. A **frame** is one call
that is under way; `,frames` lists them again. `,locals` shows the selected
frame's variables:

```
break[0]> ,locals
  line = "easel, two, 45.00"
  parts = ["easel", "two", "45.00"]
  count = none
  price = 45.0
```

There is the culprit. Anything that is not a comma command is Rhom code,
evaluated in that frame, with its variables in scope:

```
break[0]> parts[1]
"two"
```

`,frame N` moves to another frame. In `total` you can see how far the loop
had come:

```
break[0]> ,frame 1
  [1] total      at examples/book/09-errors/inventory.rhom:25:16
break[1]> ,locals
  text = "brush, 12, 3.50\ncanvas, 4, 18.00\neasel, two, 45.00\nink, 30\npaper, 200, 0.05"
  sum = 114.0
  line = "easel, two, 45.00"
break[1]> ,frame 0
  [0] value      at examples/book/09-errors/inventory.rhom:19:11
```

This is a debugger with no separate program to learn, no breakpoints to set
beforehand and no second run "with the debugger on". The error itself was
the breakpoint.

### Three ways out

![The stopped frames and what ,return, ,restart and ,abort do](figures/09-break-frames.svg)

**`,return EXPR`** goes on as if the expression that failed had given that
value. Here the failed expression is `count * price`, so this says "call the
easel worth nothing, and carry on":

```
break[0]> ,return 0.0
break: index 2 is out of range for an array of length 2
  [0] value      at examples/book/09-errors/inventory.rhom:18:29
  [1] total      at examples/book/09-errors/inventory.rhom:25:16
  [2] main       at examples/book/09-errors/inventory.rhom:31:17
  [3] top level  at <start>:1:1
  hint: the indices of this array go from 0 to 1
break[0]>
```

The program went on, through the rest of that line and into the next, and
met the ink, which has no third part. This time the expression that failed
is `parts[2]`, so the value to give is the text of a price:

```
break[0]> ,return "0"
the stock is worth 124.00
```

The program finished, with the right answer for the lines that were good.
`,return` is for getting a long run past one bad value: a render that is an
hour in, a simulation at step ninety thousand.

**`,abort`** gives up: every frame is dropped and you are back at the
prompt (or, for a program run from the command line, it ends). Ctrl-D does
the same.

**`,restart N`** is the one to remember. It calls the function of frame N
again, *as it is defined now*, with the arguments it was first given. So
the usual cure for a bug is:

1. stop at the error and find the cause;
2. mend the function, without leaving the break;
3. restart its frame.

Start again, and this time leave the program stopped while you edit the
file. Give `value` the two checks it lacks:

```
fn value(line) {
    let parts = line.split(", ")
    if parts.len != 3 { return 0.0 }
    let count = parse_int(parts[1])
    let price = parse_float(parts[2])
    if count == none || price == none { return 0.0 }
    count * price
}
```

Save, and tell the stopped image to read the file again. `reload` is a
form of the language, so the break prompt takes it:

```
break[0]> ,locals
  line = "easel, two, 45.00"
  parts = ["easel", "two", "45.00"]
  count = none
  price = 45.0
break[0]> reload inventory
break[0]> ,restart 0
the stock is worth 124.00
```

`value` was called again for the easel, the new `value` this time. It
returned to the *same* `total` that had been waiting all along, with its
`sum` of 114.0 and its place in the loop. Nothing was run twice, and nothing
was lost.

A function of one line can be typed again at the break prompt itself. The
break prompt reads one line at a time, so for anything longer, edit the file
and `reload`, or send the function from the editor, as chapter 11 shows.

> **Coming from Python:** this is not `pdb`'s post-mortem, where the
> program is already dead and you may only look. The program is alive, and
> will go on if you let it.

### Breaks at the ordinary prompt

At the prompt you get a break without asking for it:

```
main> fn half(n) { if n % 2 != 0 { error("{n} is odd", "give an even number") }
....>     n / 2
....> }
half
main> half(7) + 1
break: 7 is odd
  [0] half       at <repl>:1:30
  [1] top level  at <repl>:1:1
  hint: give an even number
break[0]> ,return 100
4
```

The call to `error` "gave" 100, `half` went on to its last line and gave 3,
and the top level added 1.

An error inside a `try` never breaks: the program said it would handle
that one itself.

## Stopping a program that will not stop

Some bugs raise no error. [root.rhom](../../examples/book/09-errors/root.rhom)
finds a square root by halving a range, and never finishes:

```
fn square(x) { x * x }

/// The square root of x, found by halving the range it must be in.
fn root(x) {
    var lo = 0.0
    var hi = x
    while hi - lo > 0 {
        let mid = (lo + hi) / 2
        if square(mid) > x { hi = mid } else { lo = mid }
    }
    lo
}
```

Ctrl-C stops it, at the same break prompt. It is not an error, so the
program can go on afterwards:

```
$ rhom --break examples/book/09-errors/root.rhom
^Cbreak: interrupted
  [0] square     at examples/book/09-errors/root.rhom:7:14
  [1] root       at examples/book/09-errors/root.rhom:15:12
  [2] main       at examples/book/09-errors/root.rhom:21:37
  [3] top level  at <start>:1:1
  ,continue goes on; ,step ,next ,out go on a step; ,abort gives up
break[0]>
```

Where it stops is a matter of luck; here it was inside `square`. Four
commands move on from an interrupt:

| Command | Goes on, and stops again |
| --- | --- |
| `,continue` | never: the program just runs |
| `,step` | at the next function entered or the next turn of a loop |
| `,next` | the same, but not inside the functions this one calls |
| `,out` | when this function has returned to its caller |

A step is a function entered or a loop's next turn, not a single
statement. `,next` gets out of `square` and to the next turn of the loop in
`root`:

```
break[0]> ,next
break: stopped at a step
  [0] root       at examples/book/09-errors/root.rhom:13:19
  [1] main       at examples/book/09-errors/root.rhom:21:37
  [2] top level  at <start>:1:1
  ,continue goes on; ,step ,next ,out go on a step; ,abort gives up
break[0]> ,locals
  x = 2.0
  lo = 1.414213562373095
  hi = 1.4142135623730951
  mid = 1.414213562373095
break[0]> hi - lo
2.220446049250313e-16
```

The answer was found long ago. `lo` and `hi` are neighbours: there is no
float between them, so `mid` comes out as one of them and nothing changes.
The loop waits for a difference of exactly 0 that will never come.

`,step` goes into `square`, and `,out` comes back from it:

```
break[0]> ,step
break: stopped at a step
  [0] square     at examples/book/09-errors/root.rhom:7:14
  [1] root       at examples/book/09-errors/root.rhom:15:12
  [2] main       at examples/book/09-errors/root.rhom:21:37
  [3] top level  at <start>:1:1
  ,continue goes on; ,step ,next ,out go on a step; ,abort gives up
break[0]> ,out
break: stopped at a step
  [0] root       at examples/book/09-errors/root.rhom:13:19
  [1] main       at examples/book/09-errors/root.rhom:21:37
  [2] top level  at <start>:1:1
  ,continue goes on; ,step ,next ,out go on a step; ,abort gives up
```

A frame's variables can be assigned as well as read. Make the loop's
condition false by hand, and let the program finish:

```
break[0]> hi = lo
break[0]> ,continue
the square root of 2 is 1.414213562373095
```

The lasting cure is a loop that stops when the range is narrow enough,
`while hi - lo > 1e-12`, which is [root2.rhom](../../examples/book/09-errors/root2.rhom).

## The commands, in one place

| At a break | What it does |
| --- | --- |
| `,frames` (or `,bt`) | the calls under way, innermost first |
| `,frame N` | select a frame; what you type is evaluated there |
| `,locals` | the selected frame's variables |
| any expression or assignment | evaluated in the selected frame |
| `,return EXPR` | go on, with the value in place of what failed |
| `,restart N` | call frame N's function again, as defined now, with its first arguments |
| `,abort` (or Ctrl-D) | give up, back to the prompt |
| `,continue`, `,step`, `,next`, `,out` | after Ctrl-C or a step: go on, or go on a step |
| `reload m`, `import`, `in m` | work as at the ordinary prompt |

Two things to know:

- A program run with `rhom -O` keeps no record of its locals, to run faster.
  `,locals` in such a frame says so. Debug without `-O`.
- Without `--break`, a program run from the command line reports the error
  and ends with a failing exit status, which is what a script wants.

## Try it

1. Break `inventory.rhom` again and use `,return` to count the easel as 2
   in stock. Which expression failed, and so what value must you give? What
   is the stock worth now?
2. In `inventory3.rhom`, move the `try` from around one line to around the
   whole `for` loop. Run it on `stock.txt`. What is lost?
3. Add a fourth part to a line of `stock.txt` and read the report. Then
   make `item` accept a fourth part, a supplier's name, when it is there.
4. `inventory3.rhom` keeps the message of each problem. Keep the hint too,
   and print it under the problem when it is not `""`.
5. Run `root.rhom` with `--break`, interrupt it, and instead of assigning
   `hi = lo`, mend the loop in the file, `reload root`, and `,restart` the
   frame of `root`. (`,frames` tells you its number.)

Next: [Modules and packages](10-modules.md), where a program grows past one
file.
