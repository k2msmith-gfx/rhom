# 12. Threads

Chapter 8 took the Mandelbrot set from 656 ms to 13 ms on one core. The
machine it ran on has twelve. This chapter uses them.

You start two threads by hand, then as many as you like, and find out why
twelve threads are not twelve times as fast. Then `parallel_for` does the
sharing for you, which pays for a picture seventy thousand times deeper
into the set. After that come the two things threads need to work
together, a lock and a channel, and a picture that only a lot of random
numbers on a lot of cores can make.

The programs are in `examples/book/12-threads`. The times are from an
Apple M4 Pro, which has eight fast cores and four slower ones.

## The fractal as a module

Every program in this chapter needs chapter 8's `escape` and colour table,
so they are in a module, `fractal.rhom`, and the programs begin with
`import fractal` (chapter 10). It holds step 4 of chapter 8, with one
change. `draw` drew every row in a loop; here the body of that loop is a
function of its own:

```
/// Draw row `y` of the picture. Chapter 8's `draw` was this in a loop.
pub fn draw_row(img: image, view: View, table: [vec3], y: int) {
    let limit = table.len - 1
    let scale = view.width / img.width
    let ci = view.im + (y + 0.5 - img.height / 2.0) * scale
    for x in 0..img.width {
        let cr = view.re + (x + 0.5 - img.width / 2.0) * scale
        img[x, y] = table[escape(cr, ci, limit)]
    }
}
```

That is the whole preparation. A row needs nothing from any other row: it
reads the view and the table, which nobody changes, and writes its own
pixels, which nobody else writes. Work in pieces like that is what threads
are good at.

## spawn and join

`spawn(f)` starts a thread that calls the function `f`, and comes back at
once with the thread. `join(t)` waits until thread `t` has finished
(`spawn.rhom`):

```
import fractal

/// Draw the rows from `first` up to but not including `last`.
fn draw_rows(img, view, table, first, last) {
    for y in first..last { fractal.draw_row(img, view, table, y) }
}

fn main() {
    let img = image(960, 640)
    let view = fractal.View(-0.75, 0, 3.6)
    let table = fractal.colours(1000)

    var start = clock()
    draw_rows(img, view, table, 0, 640)
    let alone = clock() - start
    print("one thread:  {alone * 1000:.0} ms")

    start = clock()
    let top = spawn(fn() { draw_rows(img, view, table, 0, 320) })
    let bottom = spawn(fn() { draw_rows(img, view, table, 320, 640) })
    join(top)
    join(bottom)
    let together = clock() - start
    print("two threads: {together * 1000:.0} ms, {alone / together:.2} times as fast")

    img.save("halves.png")

    // A thread's result is what its function gave: `join` hands it over.
    let a = spawn(fn() { fractal.escape(-0.75, 0.1, 1000000) })
    let b = spawn(fn() { fractal.escape(0.3, 0.5, 1000000) })
    print("{join(a)} and {join(b)} turns")
}
```

```
one thread:  487 ms
two threads: 248 ms, 1.96 times as fast
33 and 1000000 turns
```

The picture is four times the size of chapter 8's and the limit is ten
times higher, so one thread now takes half a second. Two threads take half
of that.

Three things to see:

- The function given to `spawn` takes no arguments. It is a closure, and
  it holds what it needs: `img`, `view`, `table` and its own rows.
- Both threads write into the same image. An image, like an array, is
  shared and not copied, and here that is safe, because no pixel is
  written by both.
- `join` gives back whatever the thread's function gave, so a thread can
  be used to work out a value while the main thread does something else.

> **Coming from Python:** these are real threads on real cores, and there
> is no global lock. Two threads doing arithmetic do run at the same time.

## More threads, and why they disappoint

Two threads were nearly twice as fast. Twelve should be nearly twelve
times. `bands.rhom` shares the picture among any number of threads, in
bands as above:

```
/// Thread `k` of `threads` takes one band of the picture.
fn in_bands(img, view, table, threads) {
    var workers = []
    for k in 0..threads {
        let first = img.height * k / threads
        let last = img.height * (k + 1) / threads
        workers.push(spawn(fn() {
            for y in first..last { fractal.draw_row(img, view, table, y) }
        }))
    }
    for w in workers { join(w) }
}
```

Each closure is made on its own turn of the loop, so each holds its own
`first` and `last`. The second version gives thread `k` every row whose
number leaves `k` when divided by the number of threads:

```
/// Thread `k` takes rows k, k + threads, k + 2 * threads, ...
fn in_turn(img, view, table, threads) {
    var workers = []
    for k in 0..threads {
        workers.push(spawn(fn() {
            for y in k..img.height step threads { fractal.draw_row(img, view, table, y) }
        }))
    }
    for w in workers { join(w) }
}
```

The rest of the file times both, the shortest of three runs each:

```
threads   bands ms  faster    in turn  faster
      1      448.5    0.99      486.7    0.92
      2      228.4    1.95      249.5    1.79
      4      209.4    2.13      131.0    3.40
      8      134.0    3.33       69.3    6.43
     12       97.7    4.56       54.1    8.24
```

In bands, four threads are hardly better than two, and twelve manage four
and a half times. The reason is in the picture, not in the threads:

![Bands of rows, and rows in turn](figures/12-rows.svg)

The rows through the middle of the set are slow: most of their points
never leave, so each costs the full thousand turns. The rows at the top
and bottom are nearly free. With four bands, the two outer threads finish
almost at once and then sit idle while the two inner ones do all the work,
which is what two threads did before.

Dealt out in turn, every thread gets its share of slow rows and fast ones,
and all of them stay busy to the end. Twelve threads then reach eight
times, not twelve, for two honest reasons: four of this machine's cores
are the slow kind, and starting twelve threads for 50 ms of work is itself
a cost.

The lesson is general. **Threads are as fast as the evenness of the work
you give them.** Pieces of equal size are not pieces of equal work.

## parallel_for

Dealing work out evenly is a problem that is solved once.
`parallel_for(from, to, f)` calls `f(i)` for each int from `from` up to
but not including `to`, on every core, and comes back when all the calls
have finished. The whole of chapter 8's `draw` becomes (`rows.rhom`):

```
fn draw(img, view, table) {
    parallel_for(0, img.height, fn(y) {
        fractal.draw_row(img, view, table, y)
    })
}
```

That is the loop `for y in 0..img.height { ... }` with one word changed
and the body made a function.

The calls run in no particular order, and `pmap`, the same idea for an
array, gives its results back in the order of the array whatever order
they were worked out in (`order.rhom`):

```
fn main() {
    var order = []
    let guard = mutex()
    parallel_for(0, 12, fn(i) {
        sleep(0.001 * random(1, 5))
        lock(guard, fn() { order.push(i) })
    })
    print("finished in the order {order}")

    let points = [0.26, 0.251, 0.2501, 0.25001, 0.3, 0.5]
    let turns = pmap(points, fn(cr) { fractal.escape(cr, 0.0, 1000000) })
    print(turns)
}
```

```
finished in the order [1, 10, 11, 0, 2, 6, 8, 3, 7, 4, 9, 5]
[30, 97, 312, 991, 12, 5]
```

The first line is different on every run. The second never is. (The
`mutex` and `lock` are explained in a moment.)

### What the speed is for

`rows.rhom` draws two pictures:

```
/// Colours that go round the palette once every `period` counts, for a
/// picture whose counts run into the thousands.
fn cycling(limit: int, period: int) -> [vec3] {
    var table = [vec3](limit + 1, vec3(0, 0, 0))
    for n in 0..limit {
        table[n] = fractal.palette(float(n) / period)
    }
    table
}

fn main() {
    let img = image(960, 640)

    var start = clock()
    draw(img, fractal.View(-0.75, 0, 3.6), fractal.colours(1000))
    print("the whole set: {(clock() - start) * 1000:.0} ms")
    img.save("whole.png")

    // 70,000 times closer in, in the valley between the two largest parts.
    start = clock()
    draw(img, fractal.View(-0.743643887037151, 0.131825904205330, 0.00005), cycling(5000, 400))
    print("the seahorse:  {(clock() - start) * 1000:.0} ms")
    img.save("seahorse.png")
}
```

```
the whole set: 53 ms
the seahorse:  59 ms
```

The whole set took 487 ms on one thread and takes 53 ms now: nine times,
a little better than the best that `bands.rhom` managed by hand.

The second picture is the reason to care. It is a piece of the plane
0.00005 wide, and its points need up to five thousand turns each. This is
where the 64-bit floats of chapter 8's step 4 earn their place: the pixels
are 0.00000005 apart, and a `vec2`, with its seven good digits, could not
tell two neighbours from each other.

![Seahorse valley, 70,000 times closer in](images/12-seahorse.png)

Sixty milliseconds is quick enough to draw again many times a second. In
chapter 11 you changed a program while it ran; a picture that takes 60 ms
is one you can steer.

## What is not safe

Everything so far was safe for one reason: no two threads wrote to the
same place. As soon as they do, the result depends on luck.

`counter.rhom` asks how much of the picture is in the set. `inside_row`
counts one row; the question is how to add the rows up.

```
/// How many pixels of row `y` are in the set.
fn inside_row(view: fractal.View, y: int) -> int {
    let scale = view.width / W
    let ci = view.im + (y + 0.5 - H / 2.0) * scale
    var count = 0
    for x in 0..W {
        let cr = view.re + (x + 0.5 - W / 2.0) * scale
        if fractal.escape(cr, ci, LIMIT) == LIMIT { count += 1 }
    }
    count
}
```

The first try has every thread add to one variable:

```
    // Wrong: every thread reads `shared`, adds, and writes it back, and
    // two that do so at the same moment lose one of the two additions.
    var shared = 0
    parallel_for(0, H, fn(y) {
        for x in 0..inside_row(view, y) { shared += 1 }
    })
    print("no lock:         {shared}")
```

`shared += 1` is three steps: read the number, add one, write it back. Two
threads can both read 41, both add one and both write 42. One addition has
vanished, and nothing reports it.

### A mutex

`mutex()` makes a lock. `lock(m, f)` waits until no other thread holds
`m`, calls `f` while holding it, and lets go. Whatever is inside `f` is
done by one thread at a time:

```
    // Right: only the thread that holds the mutex runs the function.
    var locked = 0
    let guard = mutex()
    parallel_for(0, H, fn(y) {
        let n = inside_row(view, y)
        lock(guard, fn() { locked += n })
    })
    print("with a mutex:    {locked}")
```

Look at what is outside the lock: the call of `inside_row`, which is all
of the work. A thread holds the lock only for one addition. Had the whole
body been inside `lock`, the threads would have taken turns and the
program would have been no faster than one thread.

### Or share nothing

The third way needs no lock, because nothing is shared. Each call gives
its own answer, and one thread adds the answers afterwards:

```
    // Right, and nothing is shared: each call gives its own answer, and
    // one thread adds them up afterwards.
    var rows = []
    for y in 0..H { rows.push(y) }
    let counts = pmap(rows, fn(y) { inside_row(view, y) })
    let total = counts |> fold(0, fn(a, b) { a + b })
    print("pmap, then fold: {total}")
```

All three, with the answer from one thread first:

```
one thread:      107430
no lock:         107222
with a mutex:    107430
pmap, then fold: 107430
17.5% of the picture is in the set
```

Two hundred and eight additions were lost, out of a hundred thousand. Run
it again and it is another number. That is what makes this kind of mistake
hard: the program runs, the answer looks plausible, and it is nearly
right.

The rules:

- Reading the same thing from many threads is safe.
- Writing to different pixels of an image, or different elements of an
  array, is safe.
- Two threads changing the same variable, or the same element, or one
  array's length with `push`, is not. Rhom does not stop you. Put a mutex
  round it, as `order.rhom` did round its `push`, or arrange for each
  thread to have its own.

Prefer the last. A program with nothing shared has nothing to get wrong.

## Channels

A channel is a queue between threads. `send(ch, value)` puts a value in
at one end; `recv(ch)` takes the oldest out at the other, and waits if
there is none yet. It is the way to hand work, or results, from one thread
to another without sharing a variable.

Here one thread looks for something and another reports it
(`channels.rhom`). The points are just to the right of the tip of the
set, at 0.25, each a hundred times nearer than the one before:

```
fn main() {
    let found = channel()

    // The producer tries points just to the right of the set's tip at
    // 0.25, each a hundred times nearer than the last, and reports how
    // long each takes to leave. `none` says it has finished.
    let producer = spawn(fn() {
        var gap = 0.01
        for step in 0..6 {
            send(found, (gap, fractal.escape(0.25 + gap, 0.0, 100000000)))
            gap = gap / 100
        }
        send(found, none)
    })

    // The consumer is this thread. `recv` waits until there is a value.
    loop {
        let message = recv(found)
        if message == none { break }
        let (gap, turns) = message
        printf("%8.0e from the tip: %8d turns; turns * sqrt(gap) = %.5f\n",
               gap, turns, turns * sqrt(gap))
    }
    join(producer)
}
```

```
   1e-02 from the tip:       30 turns; turns * sqrt(gap) = 3.00000
   1e-04 from the tip:      312 turns; turns * sqrt(gap) = 3.12000
   1e-06 from the tip:     3140 turns; turns * sqrt(gap) = 3.14000
   1e-08 from the tip:    31414 turns; turns * sqrt(gap) = 3.14140
   1e-10 from the tip:   314157 turns; turns * sqrt(gap) = 3.14157
   1e-12 from the tip:  3141625 turns; turns * sqrt(gap) = 3.14162
```

The lines appear one at a time, each as soon as the producer has it,
while the producer is already at work on the next. And yes, that is π.
The number of turns it takes to squeeze past the tip, times the square
root of the gap, comes to π. Nobody was looking for it there.

A channel does not say when it is finished, so the program has to. Here
the producer sends `none` after its last value, and the consumer stops
when it sees one.

### Workers and a writer

The pattern that channels are for has three parts: a queue of jobs,
several workers that take jobs from it, and a queue of results that one
thread collects.

![One thread hands out tiles and collects pixels; workers do the tiles](figures/12-channel.svg)

`tiles.rhom` cuts the picture into tiles of 160 by 160. A worker works a
tile out into an array of its own, which no other thread can see, and
sends the array back:

```
struct Tile { left: int, top: int, width: int, height: int }

/// A tile, the worker that did it, and its colours row after row.
struct Done { tile: Tile, worker: int, pixels: [vec3] }

/// Take tiles from `jobs` until a `none` comes, and send each one's
/// pixels to `results`.
fn worker(id, jobs, results, w, h, view, table) {
    loop {
        let tile = recv(jobs)
        if tile == none { break }
        send(results, Done(tile, id, render(tile, w, h, view, table)))
    }
}
```

`render` is `draw_row` for a tile, writing into a `[vec3]` and not into
the image. The main thread starts the workers, fills the queue, and then
becomes the writer:

```
    let jobs = channel()
    let results = channel()

    var threads = []
    for id in 0..workers {
        threads.push(spawn(fn() { worker(id, jobs, results, img.width, img.height, view, table) }))
    }

    // Every tile goes into the queue, then one `none` for each worker.
    var tiles = 0
    for top in 0..img.height step size {
        for left in 0..img.width step size {
            send(jobs, Tile(left, top, size, size))
            tiles += 1
        }
    }
    for id in 0..workers { send(jobs, none) }
```

Six workers all `recv` from the same channel. Each tile goes to exactly
one of them, whichever asks first, and a worker that draws an easy tile
comes straight back for another. That is the even sharing of `in_turn`
without anyone planning it. Each worker stops at its own `none`, which is
why there are six of them.

```
    // The writer: the only thread that touches the image.
    let who = image(img.width, img.height)
    let tints = [vec3(0.9, 0.2, 0.2), vec3(0.95, 0.75, 0.1), vec3(0.2, 0.75, 0.3),
                 vec3(0.1, 0.8, 0.85), vec3(0.6, 0.3, 0.9), vec3(1, 1, 1)]
    var share = [int](workers, 0)
    for n in 0..tiles {
        let done = recv(results)
        let t = done.tile
        for y in 0..t.height {
            for x in 0..t.width {
                let colour = done.pixels[y * t.width + x]
                img[t.left + x, t.top + y] = colour
                who[t.left + x, t.top + y] = mix(colour, tints[done.worker], 0.45)
            }
        }
        share[done.worker] += 1
    }
    for t in threads { join(t) }

    print("{tiles} tiles; each worker did {share}")
```

```
24 tiles; each worker did [7, 3, 2, 2, 3, 7]
```

The writer knows there are 24 tiles, so it takes 24 results and needs no
`none`. `share` and the image are changed by this thread alone, so
neither needs a lock.

The second image, `who`, tints every tile with the colour of the worker
that drew it. The two workers that drew seven, red and white, had the
easy tiles round the edges; the two that drew two were held up in the
middle:

![Which worker drew which tile](images/12-tiles_workers.png)

Tiles through a channel are slower than rows with `parallel_for`: the
pixels are written twice. They buy something else. The writer sees each
tile as it arrives, so it could show the picture filling in, write tiles
to a file, or stop early. When the workers' results must go through one
door, such as a window, a file or a network connection, this is the shape
to use.

## When a thread fails

An error on another thread does not stop yours. It waits in the thread
that failed, and `join` reports it. So a `try` round the `join` catches it (`errors.rhom`):

```
fn risky(i) {
    if i == 7 { error("row 7 cannot be drawn", "this is only an example") }
    i * i
}

fn main() {
    // The error waits in the thread until someone joins it.
    let t = spawn(fn() { risky(7) })
    let result = try join(t) catch e { "caught: {e.message}" }
    print(result)

    // `parallel_for` and `pmap` join their threads for you, so a `try`
    // around the call catches an error from any of them.
    let squares = try pmap([5, 6, 7, 8], risky) catch e { [] }
    print(squares)
    print(try pmap([1, 2, 3], risky) catch e { [] })
```

```
rhom: a thread stopped with an error: row 7 cannot be drawn (`join` it to see where)
caught: the thread stopped with an error: row 7 cannot be drawn
[]
[1, 4, 9]
```

The first line is the thread itself, saying on the way out that it has
stopped, in case nobody ever joins it. A thread you never `join` can fail
and leave only that line, so join what you spawn.

## Random numbers on many threads

Each thread has its own random number generator. Two threads calling
`random()` never wait for each other and never get each other's numbers.
`seed(n)` starts every thread's generator again, so a program on one
thread gives the same numbers on every run:

```
    seed(2026)
    print(random(1, 6), random(1, 6), random(1, 6))
    seed(2026)
    print(random(1, 6), random(1, 6), random(1, 6))
}
```

```
4 2 1
4 2 1
```

With several threads, which thread gets which piece of work is up to the
machine, so do not count on the same picture twice from a program that
draws random numbers on many cores.

## The Buddhabrot

One last picture, and it needs everything in this chapter.

The Mandelbrot picture asks of each point how long it takes to leave. The
Buddhabrot asks where it goes on the way. Throw a random `c` at the
plane. If it leaves, follow `z` again from the start and add one to the
cell under every place it visits. After millions of points the counts
make a cloud, and the cloud has a shape.

It is a job for threads because it needs millions of random points, and a
trap for threads because every one of them wants to add to the same grid
of counts. A mutex round each addition would have twelve cores queueing
for one lock. So nothing is shared. Each worker gets a grid of its own
(`buddhabrot.rhom`):

```
/// One worker: `samples` random points, counted into a grid that no other
/// thread can see.
fn cloud(samples: int) -> [int] {
    var grid = [int](W * H, 0)
    for s in 0..samples {
        let cr = random(-2.1, 0.9)
        let ci = random(-1.5, 1.5)
        if leaves(cr, ci) { trace(grid, cr, ci) }
    }
    grid
}
```

`leaves` is `escape` giving a bool, and `trace` walks the path again:

```
/// Walk the path of c again and add 1 to the cell under each step. The
/// picture is turned on its side, so re runs down it.
fn trace(var grid: [int], cr: float, ci: float) {
    var zr = 0.0
    var zi = 0.0
    for n in 0..LIMIT {
        let next = zr * zr - zi * zi + cr
        zi = 2.0 * zr * zi + ci
        zr = next
        if zr * zr + zi * zi > 4.0 { return }
        let x = int((zi + 1.5) / 3.0 * W)
        let y = int((zr + 2.1) / 3.0 * H)
        if x >= 0 && x < W && y >= 0 && y < H {
            grid[y * W + x] += 1
        }
    }
}
```

The `var` before `grid` says that this function changes the array it is
given. Twelve workers, four million points each, through `pmap`, and then
one thread adds the twelve grids together:

```
fn main() {
    let workers = 12
    let each = 4000000
    let start = clock()

    var jobs = [int](workers, each)
    let grids = pmap(jobs, cloud)

    // One thread adds the grids together and finds the busiest cell.
    var total = [int](W * H, 0)
    var most = 0
    for g in grids {
        for i in 0..W * H { total[i] += g[i] }
    }
    for n in total { most = max(most, n) }

    let img = image(W, H)
    for y in 0..H {
        for x in 0..W {
            let t = min(1.8 * float(total[y * W + x]) / most, 1.0)
            img[x, y] = vec3(t * t, t, sqrt(t))
        }
    }
    print("{workers * each} points in {clock() - start:.2} s; the busiest cell was crossed {most} times")
    img.save("buddhabrot.png")
}
```

```
48000000 points in 1.28 s; the busiest cell was crossed 6903 times
```

![The Buddhabrot](images/12-buddhabrot.png)

Forty-eight million points in a second and a quarter. Each worker's
random numbers are its own, each worker's grid is its own, `pmap` hands
back twelve arrays, and the only code that sees more than one of them
runs on one thread. There is no lock in the program.

The busiest cell is a different number each time you run it, for the
reason the last section gave. The picture is the same to the eye.

## What you have

- `spawn(f)` starts a thread and `join(t)` waits for it and gives its
  result.
- `parallel_for(from, to, f)` and `pmap(array, f)` use every core and
  deal the work out evenly. Reach for them first.
- Threads share images, arrays and captured variables. Reading is safe;
  writing to different places is safe; writing to the same place is not.
- `lock(mutex, f)` lets one thread at a time run `f`. Keep the work
  outside it.
- `channel()`, `send` and `recv` pass values between threads; a `none`
  is the usual way to say "no more".
- An error in a thread is reported by `join`, and `try` catches it there.
- Each thread has its own random numbers.

## Try it

1. `in_turn` gave each thread every twelfth row. Give `bands.rhom` a
   third version in which the threads take rows from a channel of row
   numbers, as the tile workers take tiles, and add its column to the
   table. Is it better than `in_turn`?
2. In `counter.rhom`, move the call of `inside_row` inside the function
   given to `lock`. Time the program before and after.
3. Make `tiles.rhom` print a line as each tile arrives, with the number
   of tiles still to come. Then change `size` to 40 and watch which
   worker does most.
4. Change `LIMIT` in `buddhabrot.rhom` to 50 and then to 5000. The cloud
   changes shape: short paths and long ones light different parts. Put
   three runs into the red, green and blue of one picture.
5. Remove the two cheap tests at the top of `leaves`. The picture should
   not change. What happens to the time, and why are those points the
   dear ones?

Next: Rhom is not alone on the machine. How to call the C libraries that
are already there, in [chapter 13, Calling C](13-c.md).
