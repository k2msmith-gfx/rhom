# 4. Arrays, strings and maps

Rhom has three collections built in: the array, the str and the map. This
chapter counts the words of a famous speech with them, and ends by drawing
the count as a bar chart, with lettering from a font that is itself a map.

![A bar chart of the commonest words in the Gettysburg Address: that 13, here 8, nation 5](images/04-words.png)

## Arrays

An array is written in square brackets. It grows as you push to it.
`arrays.rhom` has all of this section in one file.

```
var a = [5, 3, 8]
a.push(1)
print(a, a.len, a[0], a[a.len - 1])
print(a[1..3], a[..2], a[2..])
let last = a.pop()
a.insert(1, 99)
a.remove(0)
print(last, a)
print(a ++ [7], sort(a), reverse(a))
```

```
[5, 3, 8, 1] 4 5 1
[3, 8] [5, 3] [8, 1]
1 [99, 3, 8]
[99, 3, 8, 7] [3, 8, 99] [8, 3, 99]
```

- **Indices start at 0**, and `a.len` is the count. There are no negative
  indices: the last element is `a[a.len - 1]`.
- **A slice** `a[1..3]` is a new array of the elements at 1 and 2. Either
  end may be left out.
- `push` and `pop` work at the end; `insert(i, v)` and `remove(i)` work
  at index `i`. These change the array.
- **`++` joins two arrays** into a new one, as it joins two strs. `sort`
  and `reverse` give new arrays too, and leave `a` as it was.

An index that is not there is an error, not a quiet `none`:

```
error: index 5 is out of range for an array of length 2
  at e6.rhom:3:11
  3 |     print(a[5])
    |           ^
  hint: the indices of this array go from 0 to 1
```

An array may hold values of any kinds, `[1, "two", vec2(1, 2)]`. One
whose elements are all of a kind is stored packed, which chapter 8
measures. `[float](100, 0.0)` makes an array of a hundred zeros.

### map, filter, fold

Three functions do most of the work on arrays. Each takes a function, and
each gives something new and leaves the array alone.

```
let doubled = a |> map(fn(x) { x * 2 })
let big = doubled |> filter(fn(x) { x > 10 })
let total = big |> fold(0, fn(sum, x) { sum + x })
print(doubled, big, total)
```

```
[198, 6, 16] [198, 16] 214
```

- `map` makes an array of what the function gives for each element.
- `filter` keeps the elements for which the function gives `true`.
- `fold` boils an array down to one value. It starts from its first
  argument, here 0, and for each element calls the function with the
  value so far and the element.

`for x in a` is always there when a loop reads better.

### sum, enumerate and zip

Three loops come up so often that they have names (`pairs.rhom`):

```
    let names = ["ash", "birch", "cedar"]
    let heights = [18.5, 21.0, 30.5]

    print(sum(heights), sum(heights) / heights.len, sum([1, 2, 3]))

    for (i, name) in enumerate(names) {
        print(i, name)
    }

    for (name, h) in zip(names, heights) {
        print("{name} is {h:.1} m")
    }

    print(enumerate(names))
    print(zip(names, [1, 2]))
```

```
70.0 23.333333333333332 6
0 ash
1 birch
2 cedar
ash is 18.5 m
birch is 21.0 m
cedar is 30.5 m
[(0, "ash"), (1, "birch"), (2, "cedar")]
[("ash", 1), ("birch", 2)]
```

- `sum` adds the elements up: ints to an int, floats to a float, vectors
  to a vector.
- `enumerate` gives each element with its index, as a pair. The
  `(i, name)` after `for` takes the pair apart.
- `zip` pairs the elements of two arrays, and stops at the end of the
  shorter one.

### An array is shared

Passing an array to a function, or giving it a second name, does not copy
it. Both names mean the same array.

```
var b = a
b.push(0)
var c = a.copy()
c.push(-1)
print(a, c)
```

```
[99, 3, 8, 0] [99, 3, 8, 0, -1]
```

![Two names for one array, against a copy that is a second array](figures/04-sharing.svg)

This is why `fill(img, colour)` in chapter 3 could change the caller's
picture, and why a function can fill in an array it is given. `let` fixes
which array a name means, not what is in it: `let a = [1, 2]` followed by
`a[0] = 5` is allowed. When you need an array nobody else can change,
take a `copy`.

> **Coming from C:** an array knows its length, checks every index, and is
> freed for you. **Coming from Python:** it is a list, without negative
> indices.

## Strs

A str is text in UTF-8. It never changes: every operation gives a new str.

```
let s = "Hello, World"
print(s.len, s.lower(), s.upper(), s.find("World"), s[7..])
print(s.split(", "), s.replace("l", "L"), s.contains("lo"), s.starts_with("He"))
print(["a", "b", "c"].join("-"), "  padded  ".trim())
```

```
12 hello, world HELLO, WORLD 7 World
["Hello", "World"] HeLLo, WorLd true true
a-b-c padded
```

- `split` cuts a str into an array at each separator, and `join` puts an
  array back together with one.
- `find` gives the place where some text starts, or -1.
- `s[i..j]` is a slice, as for arrays, and `s[i]` is one character: a
  char.

## Chars

A char is one character. It is written between single quotes, and it is
what `s[i]` gives and what `for` finds in a str.

```
let c = 'a'
print(c, s[0], s[0] == 'H', c < 'b', ord(c), chr(98))
print(c + 1, 'e' - c, '7' - '0', upper(c), c ++ "bc", str(c) == "a")
```

```
a H true true 97 b
b 4 7 A abc true
```

- Chars are compared with `==` and `<`, in the order of their numbers.
  `ord` gives a char's number and `chr` the char of a number.
- An int moves a char along: `c + 1` is the char after c. One char taken
  from another is the distance between them, so `'7' - '0'` is the int 7.
- `++` joins chars and strs into a str, and `str(c)` is the str of one
  char. The escapes are those of a str: `'\n'`, `'\t'`, `'\''`, `'\\'`.
- A char is never a str. `'a' == "a"` is an error, not `false`, and its
  hint shows the single quotes. The same holds for the keys of a map:
  looking a char up in a map whose keys are strs is an error that says to
  write `str(c)`.

`for` goes through a str a char at a time:

```
for ch in "añb" { print(ch) }
print("añb".len, "añb".chars)
```

```
a
ñ
b
4 3
```

`len` counts bytes and `chars` counts chars. They differ as soon as the
text leaves ASCII: `ñ` takes two bytes. Indices and `find` count bytes.

With a loop and two comparisons, a str of digits becomes a number:

```
/// The whole number that a str of digits says.
fn number(text: str) -> int {
    var n = 0
    for ch in text {
        if ch < '0' || ch > '9' { break }
        n = n * 10 + (ch - '0')
    }
    n
}
```

`number("2026")` is 2026. (`parse_int` does this for you, and gives
`none` for text that is not a number.)

> **Coming from C:** a char is a whole Unicode character, not a byte, and
> it is not an int: write `ord(c)` for its number. **Coming from Python:**
> `'a'` and `"a"` are different things here.

Text of several lines goes between triple quotes, and nothing in it has a
special meaning:

```
let rhyme = """
    the grand old duke of york
    he had ten thousand men
    he marched them up to the top of the hill
    and he marched them down again
    """
```

## Maps

A map goes from keys to values. It too is written in square brackets,
with a colon in each pair, because braces already mean a block.

```
var ages = ["ada": 36, "alan": 41]
ages["grace"] = 85
print(ages, ages.len, ages["ada"], ages["nobody"], ages.get("nobody", 0))
print(ages.has("alan"), ages.keys, ages.values)
ages.remove("alan")
for (name, age) in ages {
    print("{name} is {age}")
}
```

```
["ada": 36, "alan": 41, "grace": 85] 3 36 none 0
true ["ada", "alan", "grace"] [36, 41, 85]
ada is 36
grace is 85
```

- **A key that is not there gives `none`**, not an error. `get(key,
  default)` gives the default instead.
- `[:]` is an empty map.
- **A map keeps the order its keys went in**, so a program that walks a
  map prints the same thing on every run.
- `for (key, value) in m` goes through the pairs.
- Keys may be numbers, strs, bools, tuples or vectors. A map is shared
  like an array, and has `copy` too.

## Counting words

Now the three together. `words.rhom` counts the words of the rhyme above.

```
fn main() {
    var counts = [:]
    for line in lines(rhyme) {
        for word in line.trim().split(" ") {
            if word != "" {
                counts[word] = counts.get(word, 0) + 1
            }
        }
    }

    print("{counts.len} different words")
    for (word, n) in counts {
        if n > 1 { print("{word}: {n}") }
    }
}
```

```
$ rhom words.rhom
20 different words
the: 3
of: 2
he: 3
marched: 2
them: 2
```

`lines` cuts text into its lines. The line that counts is
`counts[word] = counts.get(word, 0) + 1`: what the map has for the word,
or 0 the first time, plus one.

### A real text, in small steps

`words2.rhom` reads a file, and breaks the work into three functions, each
of which turns one shape of data into the next.

![A str becomes an array of words, then a map of counts, then an array of pairs in order](figures/04-words.svg)

```
/// The words of a text, in lower case, with the punctuation gone.
fn words(text) {
    var clean = text.lower()
    for mark in [",", ".", "--", "\n"] {
        clean = clean.replace(mark, " ")
    }
    clean.split(" ") |> filter(fn(w) { w != "" })
}

/// A map from each word to how many times it is in the array.
fn tally(words) {
    var counts: [str: int] = [:]
    for w in words {
        counts[w] = counts.get(w, 0) + 1
    }
    counts
}

/// The (word, count) pairs of a map, the highest count first.
fn ranked(counts) {
    var pairs = []
    for (word, n) in counts {
        pairs.push((word, n))
    }
    sort(pairs, fn(a, b) { a.1 > b.1 })
}
```

- `words` replaces each punctuation mark by a space, splits at spaces, and
  filters out the empty strs that two spaces in a row leave behind.
- `tally` says what its map holds: `[str: int]` is a map from strs to
  ints. The type is optional. With it, putting anything else in the map is
  an error at the line that does it.
- `ranked` makes a tuple of each pair, and sorts them. `sort` with a
  second argument takes a function that says whether `a` goes before `b`.
  `a.1` is the count, so the biggest count comes first.

`main` strings them together:

```
fn main() {
    let file = if args().len > 0 { args()[0] } else { "speech.txt" }
    let all = words(read_file(file))
    let long = all |> filter(fn(w) { w.len > 3 })
    let top = long |> tally |> ranked

    print("{all.len} words, {tally(all).len} of them different")
    for (word, n) in top[..8] {
        printf("%-10s %2d\n", word, n)
    }
}
```

```
$ cd examples/book/04-collections
$ rhom words2.rhom
271 words, 138 of them different
that       13
here        8
nation      5
have        5
this        4
dedicated   4
great       3
dead        3
```

- `args()` is an array of what followed the file's name on the command
  line, so `rhom words2.rhom mytext.txt` counts a file of yours.
- `read_file` gives a whole file as one str. A path is taken from the
  directory you started `rhom` in, hence the `cd`.
- `long |> tally |> ranked`: a pipeline step with no arguments of its own
  needs no brackets.
- `printf` formats as C's does: `%-10s` is a str in ten columns, pushed
  left, and `%2d` an int in two.

Try the functions one at a time at the prompt, after `,load words2.rhom`:
`words("To be, or not to be.")`, then `tally` of that, then `ranked`.
Small functions with data in and data out are easy to try, and that is the
main reason to write them this way.

## A chart, and a font in a map

`words3.rhom` turns the table into the picture at the top of the chapter.
A picture has no lettering unless you bring your own, so the program
carries a font: a map from a char to its shape, 3 dots wide and 5
high.

```
/// A letter is 3 dots wide and 5 high: five rows, top to bottom.
let font = [
    'a': ".#. #.# ### #.# #.#",  'b': "##. #.# ##. #.# ##.",
    'c': ".## #.. #.. #.. .##",  'd': "##. #.# #.# #.# ##.",
    ...
    '8': "### #.# ### #.# ###",  '9': "### #.# ### ..# ##.",
    '-': "... ... ### ... ..."]
```

Read the shape of `a` in rows: `.#.`, `#.#`, `###`, `#.#`, `#.#`.

```
/// A filled rectangle, w by h, with its top left corner at (x, y).
fn rect(img, x, y, w, h, colour) {
    for py in y..y + h {
        for px in x..x + w {
            img[px, py] = colour
        }
    }
}

/// Write text with its top left corner at (x, y). Each dot of a letter is
/// a square `dot` pixels wide. A character the font lacks leaves a space.
fn write(img, text, x, y, colour = ink, dot = 2) {
    var left = x
    for c in text.lower() {
        let shape = font[c]
        if shape != none {
            let rows = shape.split(" ")
            for r in 0..5 {
                for k in 0..3 {
                    if rows[r][k] == '#' {
                        rect(img, left + k * dot, y + r * dot, dot, dot, colour)
                    }
                }
            }
        }
        left += 4 * dot
    }
}
```

`write` uses everything in this chapter: `for` through a str, a map
with chars for keys whose lookup may give `none`, `split` into an array of
rows, and an index into a str, compared with the char `'#'`. A character the font does not have, a space for one, draws
nothing and still moves `left` along.

```
/// A bar for each (word, count) pair, the longest as wide as the room.
fn chart(img, pairs) {
    let most = pairs[0].1
    let room = img.width - 150
    var y = 16
    for (word, n) in pairs {
        write(img, word, 12, y + 3)
        let w = room * n / most
        rect(img, 100, y, w, 16, blue)
        write(img, str(n), 100 + w + 6, y + 3)
        y += 26
    }
}
```

The pairs are in order, so the first has the highest count, and its bar
gets all the room. `room * n / most` is int arithmetic that multiplies
before it divides, so nothing is lost.

`rect` and `write` are worth keeping. The next chapter gathers them, with
a few more, into a canvas.

## Try it

1. In `words2.rhom`, print the eight longest words instead of the eight
   commonest. Only `ranked`'s function needs to change, and what it is
   given.
2. Count letters instead of words: which letter does the speech use most?
   `for ch in text` gives the chars; a map can have them as keys.
3. Add `!` and `?` to the font, and a title to the chart.
4. Make the bars alternate between two colours. (`enumerate` gives each
   bar its number.)
5. `words` leaves `battle-field` as one word. Make it two words without
   breaking the `--` case.

Next: [Structs and vectors](05-structs.md).
