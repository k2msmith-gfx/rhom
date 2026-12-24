# Writing the book

Notes for whoever adds to or repairs a chapter.

## Layout

- `docs/book/NN-slug.md`: one chapter a file, numbered as in `README.md`.
- `docs/book/figures/NN-name.svg`: diagrams, drawn by hand as SVG.
- `docs/book/images/NN-name.png`: pictures that the examples made.
- `examples/book/NN-slug/`: every program the chapter shows, whole, so a
  reader can run it: `rhom examples/book/03-functions/plot.rhom`.
- `docs/book/check.sh` runs every example that needs no window.

## Rules

- The reader has programmed before, in Python, C, Java or the like. Do not
  explain what a loop is; do say what Rhom does differently.
- No ray tracing and no path tracing, in text or examples: the students
  write those themselves. No ray-sphere intersection, no BVH.
- Every listing is in a file under `examples/book` and has been run. Output
  shown in the text is pasted from a real run, never written from memory.
  `docs/design.md` describes some things that are not built (`zip`,
  `enumerate`, a range as a value): if it has not run, it is not in the book.
- Examples evolve: a chapter starts small and adds to the same program,
  as `plot.rhom`, `plot2.rhom`, ... or steps of one file. Later chapters
  pick up earlier programs by name.
- An example that saves a picture saves it in the directory it is run from,
  under a plain name (`img.save("gradient.png")`). A copy goes in
  `docs/book/images`, at most 480 pixels wide, to show in the chapter.
- An example that opens a window says so in its first comment with the
  word `window`, and the check leaves it out.
- The editor is called **rayed** in the book.

## Voice

- "You", present tense, short sentences, plain words. British spelling
  (colour, centre), as the README has.
- Code blocks have no language tag. A session at the prompt shows the
  prompt as it is: `main>`, `....>`, `break[0]>`.
- A chapter opens with what will be built, and ends with **Try it**
  (three to five exercises that change the chapter's programs) and a line
  that leads to the next chapter.
- A note on a thing that surprises people from another language starts
  `> **Coming from Python:**` (or C, or Rust).

## Figures

SVG, 720 wide, drawn on a solid ground so that they read in a dark theme.

| Use | Value |
| --- | --- |
| Ground | `#fbfaf7` |
| Ink (text, outlines) | `#22272e` |
| Soft ink (notes, grid) | `#8a8f98` |
| Blue (the thing in focus) | `#2f6fb5`, fill `#dbe8f6` |
| Orange (what changes) | `#d9772b`, fill `#fbe6d3` |
| Green (results, safe) | `#3a8f5c`, fill `#dcefe3` |

- Text is `Helvetica, Arial, sans-serif`, 14 px; code is
  `Menlo, Consolas, monospace`, 13 px.
- Boxes have `rx="6"` and a 1.5 px outline; arrows use the `arrow` marker.
- `figures/01-live-image.svg` is the pattern to copy.
- Check a figure by eye: `rsvg-convert f.svg -o f.png`.
