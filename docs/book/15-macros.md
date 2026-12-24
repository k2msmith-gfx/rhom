# 15. Macros

A function is given values. A macro is given **code**: the pieces of the
program written in its call, before any of them has run. It gives back the
code to compile in their place. That is the whole idea, and it lets you add
things to Rhom that no function could be: an `unless`, a timer around a
block, an assert that prints the very code that failed.

In this chapter you build a small set of macros, each on the one before:
`twice!`, `unless!`, `timed!`, `swap!`, `check!`, and then a test framework,
`test!` and `expect!`, in a module of its own. Then come macros that stand
on the line before a function or a struct and are given the whole of it:
`logged!`, `memo!` and `shown!`. The programs are in
`examples/book/15-macros`.

A macro cannot add new syntax. What goes in a macro call is ordinary Rhom,
read by the ordinary parser; the macro decides what it means.

## A function gets values, a macro gets code

Here is a function that counts its calls, and two ways to double it
(`twice.rhom`):

```
var calls = 0

fn next() -> int {
    calls += 1
    calls
}

// A function: `e` is a value, worked out once before the call.
fn twice_fn(e) { e + e }

// A macro: `e` is the code in the call, and goes in twice.
macro twice(e) {
    quote { $e + $e }
}

fn main() {
    print(twice_fn(next()))      // next() runs once: 1 + 1
    print(twice!(next()))        // next() runs twice: 2 + 3
    print(twice!(10 * 2))
    print(expand(quote { twice!(next()) }))
}
```

```
2
5
40
quote { next() + next() }
```

Three things are new.

- **`macro twice(e) { ... }`** defines a macro. Its parameters are names
  alone, with no types and no defaults, because what they hold is always
  the same kind of thing: a **tree**, which is code as a value.
- **`twice!(...)`** calls it. The `!` is part of every macro call, so you can
  see at a glance that the arguments are code and may run twice, or never.
- **`quote { ... }`** makes a tree from the code between its braces. Inside
  it, `$e` puts in the tree that `e` holds.

The last line of `main` shows the result: `expand` is given a tree and gives
back the tree with its macro calls carried out. `twice!(next())` has become
`next() + next()`, and that is what the compiler compiles.

![When a function runs and when a macro runs](figures/15-when-a-macro-runs.svg)

A macro runs while your program is being compiled, once for each place it is
called. By the time `main` runs, the macro call is gone and only the code it
made is left.

> **Coming from C:** a C macro pastes text, so `TWICE(1 + 2) * 3` can come
> out wrong. A Rhom macro works on trees: `twice!(1 + 2) * 3` is
> `(1 + 2 + 1 + 2) * 3`, with no brackets for you to remember.

> **Coming from Rust:** the `!` is Rust's, but there are no pattern rules. A
> macro is a plain function over trees, more like a small procedural macro
> that needs no crate of its own.

## Trees

A tree is what the parser makes of your text: a node for each operator,
call, name and number, with the smaller trees below it. `a + b * 2` is a `+`
whose right side is a `*`.

![The tree of a + b * 2, and a quote with holes](figures/15-trees-and-holes.svg)

You can make trees at the prompt and look inside them:

```
main> let t = quote { a + b * 2 }
main> t
quote { a + b * 2 }
main> kind(t)
"binary"
main> name(t)
"+"
main> parts(t)
[quote { a }, quote { b * 2 }]
main> source(parts(t)[1])
"b * 2"
```

| Function | Gives |
| --- | --- |
| `kind(t)` | what the tree is, as a word: `"name"`, `"int"`, `"float"`, `"str"`, `"call"`, `"binary"`, `"block"`, `"if"`, `"let"` and so on |
| `name(t)` | its name, if it has one: of a name, an operator, the function a call calls; otherwise `none` |
| `parts(t)` | an array of the trees inside it: an operator's two sides, a call's arguments, a block's lines |
| `source(t)` | the tree as Rhom text, a str |
| `expand(t)` | the tree with its macro calls carried out |

A quote has three kinds of hole:

| Hole | Puts in |
| --- | --- |
| `$x` | the tree that the variable `x` holds |
| `$(expr)` | the tree that an expression gives, as in `$(sides[0])` |
| `$...xs` | every tree of the array `xs`, one after another |

A number, a str, a bool or `none` in a hole goes in as itself, so
`$(source(e))` puts in a piece of text.

## A block as the last argument: `unless!`

Most useful macros take a block of code. A block written after the call is
the macro's last argument (`unless.rhom`):

```
// `$body` stands where a block goes.
macro unless(condition, body) {
    quote {
        if !$condition $body
    }
}

fn check_speed(speed) {
    // The block after the call is the macro's last argument.
    unless!(speed <= 30) {
        print("{speed} is too fast")
    }
}
```

```
45 is too fast
```

`unless!` has two parameters and the call has one argument in its brackets:
the block is the second. A macro whose only argument is a block needs no
brackets at all, as `trace! { ... }` will show below.

Look at `if !$condition $body`. An `if` needs a block after its condition,
and `$body` stands where that block goes. `expand` shows what comes out:

```
quote { if !(speed <= 30) { stop() } }
```

The brackets around `speed <= 30` were added for you: the tree knows that the
comparison is one thing, so `!` applies to all of it.

There is one place where a `{` after a macro call is not taken as its block:
the header of an `if`, `while`, `for` or `match`. There the brace starts the
body of the statement, as you would expect when you read it:

```
    let speed = 50
    if twice!(speed) > 90 {
        print("twice {speed} is over 90")
    }
```

```
twice 50 is over 90
```

To give a macro a block inside such a header, put the block inside the
brackets: `if unless!(busy, { 1 }) == none { ... }`.

## Names that do not collide: `timed!`

`timed!` runs a block, prints how long it took, and gives back the block's
value. It needs two variables of its own (`timed.rhom`):

```
macro timed(label, body) {
    quote {
        let start = clock()
        let result = $body
        print($label ++ ": " ++ str((clock() - start) * 1000, ".1") ++ " ms")
        result
    }
}
```

Now call it from code that has a `start` and a `result` already, and that
uses its `start` inside the block:

```
fn main() {
    // The caller has a `start` and a `result` of its own. The macro's
    // `start` and `result` are other variables, so nothing collides.
    let start = 2
    let result = "mine"
    let n = timed!("primes") { primes_below(start + 200000) }
    print("{n} primes; start is still {start}, result is still {result}")
```

```
primes: 9.3 ms
17984 primes; start is still 2, result is still mine
```

If macros pasted text, the block's `start + 200000` would have read the
macro's `start`, a clock reading, and the count would be nonsense. It reads
the caller's `2`, as it should. This is called **hygiene**: a name that a
quote binds, with `let`, `var`, a `for`, a pattern or a parameter, belongs to
that quote. `expand` shows how:

```
main> expand(quote { timed!("x") { f() } })
quote {
    {
        let start·3 = clock()
        let result·4 = { f() }
        print("x" ++ ": " ++ str((clock() - start·3) * 1000, ".1") ++ " ms")
        result·4
    }
}
```

![How a quote's names are kept apart from the caller's](figures/15-hygiene.svg)

Each time the macro is called, its names get fresh numbers. You cannot type
`start·3` yourself, so nothing in your program can meet it by accident. You
will see such a name in `expand` and at the break prompt's `,locals`.

### Breaking hygiene on purpose

Sometimes a macro should bind a name that the caller's code *does* see. Then
make the name with `ident`, and put it where the name is bound:

```
macro with_it(value, body) {
    let it = ident("it")
    quote {
        let $it = $value
        $body
    }
}
```

```
    with_it!(primes_below(100)) {
        print("there are {it} primes below 100")
    }
```

```
there are 25 primes below 100
```

`let $it = ...` has a hole where a name is bound. That works in `let`, `var`,
`for`, a `match` pattern and a function's parameters. A quote of several
lines is a block, so the name lives only inside it: the caller's code sees
`it` in the body it handed over, not on the lines after the call. A better habit, when
you can, is to let the caller choose the name, as `repeat!` does further on.

## Looking at the code you are given: `swap!`

A macro is ordinary code that happens to run at compile time, so it can
check its arguments before it builds anything. `swap!` exchanges two
variables, and only makes sense for names (`swap.rhom`):

```
macro swap(a, b) {
    if kind(a) != "name" {
        fail(a, "swap! needs two variable names, and this is not one")
    }
    if kind(b) != "name" {
        fail(b, "swap! needs two variable names, and this is not one")
    }
    quote {
        let t = $a
        $a = $b
        $b = t
    }
}
```

```
    var low = 9
    var high = 4
    var t = "untouched"
    if low > high { swap!(low, high) }
    print("{low} to {high}, t is {t}")
```

```
4 to 9, t is untouched
```

The caller's own `t` is safe, by hygiene again. `$a = $b` shows that a hole
may stand on the left of an assignment.

`fail(tree, message)` stops the compiling with an error **at the place of
that tree in the caller's file**. `swap_wrong.rhom` calls
`swap!(low, high + 1)`:

```
error: swap! needs two variable names, and this is not one
  at examples/book/15-macros/swap_wrong.rhom:22:21
  22 |     swap!(low, high + 1)
     |                     ^
```

The mark is under `high + 1`, not somewhere inside the macro. Whoever uses
your macro sees their own mistake in their own code. Write a `fail` for every
way a macro can be misused; without one, the reader gets an error about code
they never wrote.

The same file has a macro that only reports on its argument. Note when its
lines are printed:

```
macro describe(e) {
    let inside = parts(e) |> map(source)
    print("{source(e)}: a {kind(e)} named {name(e)}, parts {inside}")
    quote { none }
}
```

```
low: a name named low, parts []
low + high * 2: a binary named +, parts ["low", "high * 2"]
max(low, 10): a call named max, parts ["low", "10"]
"text": a str named none, parts []
4 to 9, t is untouched
```

All four `describe!` lines come out **before** `main` prints anything, though
the calls are written after the swap. The `print` is in the macro's own body,
so it runs when `main` is compiled. Only what is inside the `quote` runs when
the program does.

## An assert that shows its code: `check!`

`assert(mean(marks) > 90)` can only say that something was false. A macro has
the code, so it can say what was false, and with which values
(`check.rhom`):

```
macro check(e) {
    // `source(e)` is the code as text: a str, which goes into the quote
    // as itself.
    let text = source(e)
    if kind(e) == "binary" && is_comparison(name(e)) {
        // For `a == b` and the like, work out each side once, compare
        // them, and show both when the comparison fails.
        let sides = parts(e)
        let op = name(e)
        return quote {
            let l = $(sides[0])
            let r = $(sides[1])
            if !holds($op, l, r) {
                print("check failed: " ++ $text)
                print("    left:  " ++ str(l))
                print("    right: " ++ str(r))
            }
        }
    }
    quote {
        if !$e { print("check failed: " ++ $text) }
    }
}

// The macro calls this one while it runs, at compile time.
fn is_comparison(op) {
    ["==", "!=", "<", "<=", ">", ">="] |> filter(fn(o) { o == op }) |> len > 0
}

// The code the macro makes calls this one, when the program runs.
fn holds(op, l, r) {
    match op {
        "==" => l == r
        "!=" => l != r
        "<" => l < r
        "<=" => l <= r
        ">" => l > r
        _ => l >= r
    }
}
```

```
fn main() {
    let marks = [70, 85, 91]
    check!(marks.len == 3)
    check!(mean(marks) == 82)
    check!(mean(marks) > 90)
    check!(contains("rhom", "z"))
    print("done")
}
```

```
check failed: mean(marks) > 90
    left:  82
    right: 90
check failed: contains("rhom", "z")
done
```

Read the macro slowly, because it has code from two different times in it.

- `source(e)`, `kind(e)`, `parts(e)` and the call of `is_comparison` are
  outside any quote. They run at compile time, on trees.
- Everything inside `quote { ... }` runs later, when the program reaches the
  call: `let l = ...`, the call of `holds`, the prints.
- The holes carry things from the first time to the second: `$(sides[0])` a
  tree, `$op` and `$text` plain strs.

`check!` takes each side of the comparison apart with `parts`, so that
`mean(marks)` runs once and its value can be both compared and printed.

One limit shaped this macro. A hole filled with `quote { l }`, made in some
other quote, would not be this quote's `l`: each quote's names are its own.
So the comparison is done by a function, `holds`, that is told the operator
as text.

## Macros in a module: a test framework

`check!` is nearly a test framework. Give it a count of passes and failures
and a way to name a group of checks, put it in a module, and it is one
(`testing/tests.rhom`):

```
var passed = 0
var failed = 0
var current = ""

// Private: only this module can call them by name, yet the code that
// `test!` and `expect!` make may call them from anywhere.
fn begin(name) {
    current = name
}

fn note(ok, text, detail) {
    if ok {
        passed += 1
    } else {
        failed += 1
        print("FAIL {current}: {text}{detail}")
    }
}
```

```
/// A named group of expectations. An error inside it is a failure of the
/// test, not the end of the run.
pub macro test(name, body) {
    if kind(name) != "str" {
        fail(name, "test! needs its name as text, as in test!(\"area\")")
    }
    quote {
        begin($name)
        try $body catch e {
            note(false, "stopped by an error", ": " ++ e.message)
        }
    }
}

/// `expect!(a == b)` counts a pass or prints the code and both values.
pub macro expect(e) {
    let text = source(e)
    if kind(e) == "binary" && is_comparison(name(e)) {
        let sides = parts(e)
        return quote {
            let l = $(sides[0])
            let r = $(sides[1])
            note(holds($(name(e)), l, r), $text, " (left {l}, right {r})")
        }
    }
    quote { note($e, $text, "") }
}

/// Print the totals; true if nothing failed.
pub fn report() -> bool {
    print("{passed} passed, {failed} failed")
    failed == 0
}
```

`pub macro` exports a macro as `pub fn` exports a function. Another file
imports it by name, with its `!` (`testing/shapes_test.rhom`):

```
import tests { test!, expect! }

fn area(w, h) { w * h }

fn perimeter(w, h) { 2 * w + h }          // wrong on purpose

fn initials(name: str) -> str {
    split(name, " ") |> map(fn(word) { upper(word[0]) }) |> join("")
}

fn main() {
    test!("area") {
        expect!(area(3, 4) == 12)
        expect!(area(0, 9) == 0)
    }
    test!("perimeter") {
        expect!(perimeter(1, 1) == 4)
        expect!(perimeter(3, 4) == 14)
    }
    test!("initials") {
        expect!(initials("ada lovelace") == "AL")
        expect!(initials("") == "")
    }
    tests.report()
}
```

```
FAIL perimeter: perimeter(1, 1) == 4 (left 3, right 4)
FAIL perimeter: perimeter(3, 4) == 14 (left 10, right 14)
FAIL initials: stopped by an error: index 0 is out of range for a str of length 0
3 passed, 3 failed
```

The tests found the wrong `perimeter`, and found that `initials` cannot take
an empty name. Without the `!`, `import tests` alone also works, and the
calls are then `tests.test!(...)`.

### Whose names are they?

`shapes_test.rhom` never imported `note`, `begin` or `holds`, and they are
not even `pub`. The code that `expect!` made calls them all the same. The
rule is:

- **A name written in a quote means what it means in the macro's own
  module**, wherever the macro is called, private names included.
- **A name in a tree the macro was given keeps its meaning at the call**:
  `area` and `perimeter` are the test file's.

So a macro's helpers can stay private, and a caller who happens to have a
variable called `note` or `passed` disturbs nothing. `expand` shows the names
pinned to their module:

```
quote {
    {
        let l·4 = a
        let r·5 = 1
        tests.note(tests.holds("==", l·4, r·5), "a == 1", " (left " ++ str(l·4) ++ ", right " ++ str(r·5) ++ ")")
    }
}
```

That `tests.note` is not something you could write in the test file
yourself: `note` is private, and Rhom says so if you try. Only code that came
out of the module's own macro may reach it.

## Building code line by line

`parts` of a block is an array of its lines, and `$...` puts an array of
trees back. Between the two, a macro can rewrite a block (`blocks.rhom`):

```
// `parts` of a block is its lines. Each line becomes two: one that prints
// its source, then the line itself. `$...lines` puts every tree of an
// array in, one after another.
macro trace(body) {
    var lines = []
    for line in parts(body) {
        lines.push(quote { print("> " ++ $(source(line))) })
        lines.push(line)
    }
    quote { $...lines }
}

// `$...` works in a call's arguments too: the lines of the block become
// the elements of an array.
macro list(body) {
    let items = parts(body)
    quote { [$...items] }
}
```

```
    trace! {
        var total = 0
        total += 40
        total += 2
        print(total)
    }

    let colours = list! {
        "red"
        "green"
        "blue"
    }
    print(colours, colours.len)
```

```
> var total = 0
> total = total + 40
> total = total + 2
> print(total)
42
["red", "green", "blue"] 3
```

`trace!` is a loop that runs at compile time and leaves eight lines of code
behind. (`source` shows `total += 40` as `total = total + 40`, which is what
the parser makes of it.)

The same file has `repeat!`, where the caller chooses the loop's name and a
hole puts it where `for` binds it:

```
// `$n` stands where a name is bound, so the caller chooses the loop's name.
macro repeat(n, count, body) {
    quote {
        for $n in 0..$count $body
    }
}
```

```
    repeat!(i, 3) { print("turn {i}") }
```

```
turn 0
turn 1
turn 2
```

The `i` came from the caller, so it is the caller's name and the block can
use it. Nothing was renamed, and nobody had to remember a magic `it`.

## A macro on the line before a declaration

Every macro so far was called inside a function. A macro can also stand
alone on the line before a `fn`, a `struct` or an `enum`. It is then given
that declaration as a tree, and what it gives back is compiled in the
declaration's place.

![memo! on the line before fn routes: the function goes to the macro as a tree, and three definitions come back](figures/15-declaration.svg)

Start by looking at what such a macro is given (`logged.rhom`):

```
/// What a macro sees of the function under it.
macro seen(f) {
    print("name  ", f.name)
    print("params", map(f.params, source), f.types)
    print("result", f.result)
    print("body  ", source(f.body))
    f
}

seen!
fn double(n: int, times = 1) -> int { n * 2 * times }
```

```
name   double
params ["n", "times"] ["int", none]
result int
body   { n * 2 * times }
```

Those lines are printed while the file is compiled, before `main` runs.
`seen!` gives `f` back as it came, so `double` is defined as written.

A tree has parts after a dot:

| Of | Part | What it is |
| --- | --- | --- |
| any tree | `.kind`, `.name`, `.parts`, `.source` | as `kind`, `name`, `parts` and `source` give them |
| a `fn` | `.params` | its parameters' names, an array of trees |
| a `fn` | `.types`, `.result` | each parameter's type and the result's, as strs, or `none` |
| a `fn` | `.body` | its body, a tree |
| a `struct` | `.fields`, `.types` | its fields' names as trees, and their types as strs |
| a `fn`, `struct`, `enum` | `.doc` | what its `///` lines say |

### The same function, with more around it: `logged!`

Two functions make a declaration from the one you were given, so that you
need not write its heading again:

- `with_body(f, body)` is f with its name, parameters, types and `///`
  lines as written, and another body;
- `renamed(f, name)` is f under another name, given as a str or the tree
  of a name.

```
/// The function f, saying what it is called with and what it gives.
macro logged(f) {
    let label = f.name
    let args = f.params
    with_body(f, quote {
        print("-> " ++ $label, $...args)
        let out = $(f.body)
        print("<- " ++ $label, out)
        out
    })
}

logged!
/// The area of a w by h rectangle.
fn area(w: float, h: float) -> float { w * h }

logged!
fn hypot(a: float, b: float) -> float { sqrt(area(a, a) + area(b, b)) }
```

```
    print(hypot(3.0, 4.0))
    print(signature("area"), "--", doc("area"))
```

```
-> hypot 3.0 4.0
-> area 3.0 3.0
<- area 9.0
-> area 4.0 4.0
<- area 16.0
<- hypot 5.0
5.0
fn area(w: float, h: float) -> float -- The area of a w by h rectangle.
```

`area` still has its types and its doc. To take the logging off, delete
one line.

### One declaration in, three out: `memo!`

A function that works the same answer out again and again can keep its
answers. `memo!` (`memo.rhom`) does that for any function, by giving back
three definitions: the function as written under another name, a map, and
a function with the first one's name that looks in the map first.

```
/// Keep every result of f, so that a call with the same values is
/// answered from the map.
macro memo(f) {
    let plain = ident(f.name ++ "_plain")
    let args = f.params
    quote {
        $(renamed(f, plain))
        let cache = [:]
        $(with_body(f, quote {
            let key = ($...args,)
            if !has(cache, key) { cache[key] = $plain($...args) }
            cache[key]
        }))
    }
}

memo!
/// The same count, each grid worked out once.
fn routes(w: int, h: int) -> int {
    steps += 1
    if w == 0 || h == 0 { 1 } else { routes(w - 1, h) + routes(w, h - 1) }
}
```

`routes` counts the ways across a grid going only right or down.
`slow_routes` in the same file is the same function without the macro:

```
    print(slow_routes(13, 13), "in {steps} steps, {(clock() - t0) * 1000.0:.1} ms")
    ...
    print(routes(13, 13), "in {steps} steps, {(clock() - t1) * 1000.0:.3} ms")
    ...
    print(routes(30, 30), "in {steps} steps")
```

```
10400600 in 20801199 steps, 334.6 ms
10400600 in 195 steps, 0.109 ms
118264581564861424 in 765 steps
```

Twenty million steps became 195. Three things in `memo!` are worth a
second look:

- **The calls inside `routes` are memoised too.** The body of
  `routes_plain` still says `routes(w - 1, h)`, and `routes` is now the
  function that looks in the map.
- **`cache` is each function's own.** A name a quote binds is the macro's
  own, as with `timed!`, so two functions under `memo!` get two maps and
  neither collides with a `cache` of yours. The two quotes of one call do
  share it: the inner quote's `cache` is the outer quote's.
- **`($...args,)` is a tuple of the arguments**, the map's key. The comma
  makes it a tuple even for one argument.

### A struct in, a struct and a function out: `shown!`

A macro before a `struct` can write the functions that follow from its
fields (`shown.rhom`):

```
/// The struct s, and a `show` that lists the fields of one.
macro shown(s) {
    let title = s.name
    let lines = map(s.fields, fn(field) {
        let label = field.name
        quote { "  " ++ $label ++ " = " ++ str(v.$field) }
    })
    quote {
        $s
        fn show(v: $s) -> str { join([$title, $...lines], "\n") }
    }
}

/// The struct s, and a `blend` of two of them: each field mixed by t.
macro blended(s) {
    let mixed = map(s.fields, fn(field) { quote { mix(a.$field, b.$field, t) } })
    let name = ident(s.name)
    quote {
        $s
        fn blend(a: $s, b: $s, t: float) -> $s { $name($...mixed) }
    }
}

shown!
struct Point { x: float, y: float }

shown!
blended!
struct Lamp { at: vec3, colour: vec3, power: float }
```

```
    print(show(Point(1.0, 2.0)))
    let dawn = Lamp(vec3(0.0, 1.0, 0.0), vec3(1.0, 0.6, 0.3), 40.0)
    let noon = Lamp(vec3(0.0, 9.0, 0.0), vec3(1.0, 1.0, 0.9), 100.0)
    print(show(blend(dawn, noon, 0.5)))
```

```
Point
  x = 1.0
  y = 2.0
Lamp
  at = vec3(0.0, 5.0, 0.0)
  colour = vec3(1.0, 0.8, 0.6)
  power = 70.0
```

Three holes are new here:

- `v.$field` is the field named by the tree `field` holds;
- `v: $s`, where a type is written, is the struct's type. A name's tree
  does there too, and so does a type's text, such as one of `s.types`;
- `fn $name(...)`, not used above, names a function by a tree.

Each struct gets a `show` of its own because the parameter has the
struct's type: Rhom picks by the type of the value, as chapter 7 showed.
Add a field to `Lamp`, and `show` and `blend` have it at the next run.

Two lines stand before `Lamp`. The one nearest the declaration works
first, so `blended!` is given the struct; `shown!` is then given the
struct that came back, and `blend` stays beside what it makes.

### The rules

- The macro's line is its name and `!`, alone. It takes one tree, so it is
  defined as `macro name(decl) { ... }`.
- `pub` stays with the declaration, `memo!` then `pub fn ...`, and
  everything the macro makes is public.
- What comes back may be one definition or a block of them. Each is
  defined at the top level of the file, as if written there.
- At the prompt, type the macro's line and the prompt waits for the
  declaration.

## Macros in the live image

A function redefined at the prompt takes effect at the next call, as chapter
11 showed. A macro has already done its work by then: its callers hold the
code it made. So when you define a macro again, Rhom compiles every function
that calls it again, from the source it kept:

```
main> macro twice(e) { quote { $e + $e } }
twice!
main> fn six() { twice!(3) }
six
main> six()
6
main> macro twice(e) { quote { $e * 2 + 1 } }
twice!
main> six()
7
```

`six` was never typed again. This reaches callers in other modules too, the
ones that imported the macro. In rayed, sending a changed `macro` with
C-c C-c does the same to the running program.

A function under a macro's line is compiled again in the same way: change
`logged!` and every logged function has the new logging. To change such a
function itself, send its macro line with it.

One rule of order follows from how this works: a macro must be defined
before the code that calls it is compiled. In a file, put it above its first
use.

## When things go wrong

Every mistake around a macro has a message of its own. A few you will meet:

```
main> print!(1)
error: there is no macro `print!`
  at <repl>:1:1
  1 | print!(1)
    | ^
  hint: `print` is a function, not a macro: call it without the `!`, as `print(...)`
main> twice!(1, 2)
error: `twice!` takes 1 tree, but this call gives it 2 trees
  at <repl>:1:1
  1 | twice!(1, 2)
    | ^
  hint: it is defined as `macro twice(e)`; a block after the call is its last argument
main> macro typed(e: int) { e }
error: the parameter `e` of a macro has a type, a default or `var`
  at <repl>:1:13
  1 | macro typed(e: int) { e }
    |             ^
  hint: a macro is given the code written in its call, as trees: write its parameters as names alone, as in `macro typed(cond, body) { ... }`
```

An error inside a macro's own code, while it runs, is reported at that code,
with a note that names the call it was working on:

```
  note: while the macro `m!` was making the code for its call at line 2
```

And when the code a macro made is wrong, look at it: `expand(quote { ... })`
with the call inside is the first thing to try.

## When to write a macro

Rarely. A function is easier to read, to test, to pass around and to step
through, so try one first. Reach for a macro when a function cannot do the
job, which is in three cases:

- the code must **not run**, or run **more than once**, or run **around**
  something: `unless!`, `timed!`, `repeat!`;
- you need the **code itself**, as text or as a tree: `check!`, `expect!`,
  `trace!`;
- you need to **bind or assign names** for the caller: `swap!`, `with_it!`;
- the code follows from a **declaration**, and would otherwise be written
  by hand for each one: `memo!`, `shown!`.

Even then, keep the quote small and let it call ordinary functions, as
`expect!` calls `note` and `holds`. The functions can be changed and tested
at the prompt like any others.

## Not built yet

- **A macro's line with values of its own**, as `memo!(100)` before a
  function: today the line is the name alone.
- **A tree for each kind of an `enum`:** an enum's tree has its `.name` and
  `.doc`, and no more.
- **`match` on trees:** today you take a tree apart with `kind`, `name` and
  `parts`.
- **A quote inside a quote:** the error says to build the inner tree first,
  in a `let`, and put it in with `$name`.

## Try it

1. Write `thrice!(e)` with `twice!` inside its quote, and look at
   `expand(quote { thrice!(f()) })`. How many times does `f` run?
2. Give `timed!` a third form: change it so the message is printed only when
   the block took longer than a number of milliseconds given in the call,
   as `slow!(5, "primes") { ... }`.
3. `swap!(low, low)` is pointless. Make it a `fail` that says so. (Compare
   `name(a)` with `name(b)`.)
4. Add `expect_error! { ... }` to `tests.rhom`: it passes when its block
   stops with an error and fails when it does not. Use it on
   `initials("")`.
5. `trace!` prints each line before it runs. Change it to print the line
   *after* it has run, with how long it took, by putting `timed!` to work
   inside the loop.
6. Write `timed_fn!` for the line before a function: every call prints the
   function's name and how long it took. Use `with_body`, and `timed!`
   inside the quote.
7. Give `shown!` the types: `x: float = 1.0`. The types are in `s.types`,
   beside `s.fields`.

You now have every part of the language. The last chapter puts them to work
together: [16. A project](16-project.md).
