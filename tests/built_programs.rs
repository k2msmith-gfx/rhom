//! `rhom build` makes a program that does what `rhom` does with the same
//! file: each program here is run both ways, and what the two print is
//! compared. There are two kinds of built program: WebAssembly, and a
//! program for this machine (`--native`).
//!
//! This runs the built `rhom`. For wasm it links with `wasm-ld` and the
//! result is run with `wasmtime`; both come with the `nix develop` shell.
//! For this machine it links with `cc`. Where a tool is missing the tests
//! that need it say so and pass.

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn rhom() -> Command {
    Command::new(env!("CARGO_BIN_EXE_rhom"))
}

/// Whether the linker and something to run a wasm program are here.
fn tools() -> bool {
    let has = |tool: &str| Command::new(tool).arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    let all = has("wasm-ld") && has("wasmtime");
    if !all {
        eprintln!("skipped: `wasm-ld` and `wasmtime` are needed, and one is not in the path");
    }
    all
}

/// Whether there is a C compiler, which links a program for this machine.
fn cc() -> bool {
    let has = Command::new("cc").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
    if !has {
        eprintln!("skipped: `cc` is needed, and it is not in the path");
    }
    has
}

/// Build a file for this machine, in `dir`. Gives the build's output.
fn build_native(dir: &Path, what: &str, out: &str) -> Output {
    rhom().current_dir(dir).args(["build", "--native", what, "-o", out]).stdin(Stdio::null()).output().unwrap()
}

fn run_native(dir: &Path, program: &str, args: &[&str]) -> Output {
    Command::new(dir.join(program)).current_dir(dir).args(args).stdin(Stdio::null()).output().unwrap()
}

/// Run a program with `rhom`, then build it for this machine and run that:
/// both must print the same and end the same way.
fn same_native(dir: &Path, file: &str, program_args: &[&str]) {
    let direct = rhom().current_dir(dir).arg(file).args(program_args).stdin(Stdio::null()).output().unwrap();
    let built = build_native(dir, file, "built-program");
    assert!(built.status.success(), "building {file} failed:\n{}", text(&built.stderr));
    let ran = run_native(dir, "built-program", program_args);
    assert_eq!(text(&ran.stdout), text(&direct.stdout), "what {file} prints, built and not; the built one also said:\n{}", text(&ran.stderr));
    assert_eq!(ran.status.code(), direct.status.code(), "how {file} ends, built and not:\n{}", text(&ran.stderr));
}

/// A directory for one test, removed at the end.
struct Work(PathBuf);

impl Work {
    fn new(name: &str) -> Work {
        let dir = std::env::temp_dir().join(format!("rhom-wasm-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Work(dir)
    }

    fn write(&self, file: &str, text: &str) {
        std::fs::write(self.0.join(file), text).unwrap();
    }

    /// Bring in a directory of the book's examples.
    fn copy(&self, from: &str) {
        let from = Path::new(env!("CARGO_MANIFEST_DIR")).join(from);
        fn copy(from: &Path, to: &Path) {
            std::fs::create_dir_all(to).unwrap();
            for entry in std::fs::read_dir(from).unwrap() {
                let entry = entry.unwrap();
                let target = to.join(entry.file_name());
                if entry.file_type().unwrap().is_dir() {
                    copy(&entry.path(), &target);
                } else {
                    std::fs::copy(entry.path(), target).unwrap();
                }
            }
        }
        copy(&from, &self.0);
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Build a file, or the package of a directory, in `dir`. Gives the build's output.
fn build(dir: &Path, what: &str, out: &str) -> Output {
    rhom().current_dir(dir).args(["build", what, "-o", out]).stdin(Stdio::null()).output().unwrap()
}

fn run_wasm(dir: &Path, wasm: &str, args: &[&str]) -> Output {
    Command::new("wasmtime").current_dir(dir).arg("--dir=.").arg(wasm).args(args).stdin(Stdio::null()).output().unwrap()
}

/// Run a program with `rhom`, then build it and run that: both must print
/// the same and end the same way.
fn same_both_ways(dir: &Path, rhom_args: &[&str], what: &str, program_args: &[&str]) {
    let direct = rhom().current_dir(dir).args(rhom_args).args(program_args).stdin(Stdio::null()).output().unwrap();
    let built = build(dir, what, "built.wasm");
    assert!(built.status.success(), "building {what} failed:\n{}", text(&built.stderr));
    let wasm = run_wasm(dir, "built.wasm", program_args);
    assert_eq!(text(&wasm.stdout), text(&direct.stdout), "what {what} prints, built and not; the built one also said:\n{}", text(&wasm.stderr));
    assert_eq!(wasm.status.code(), direct.status.code(), "how {what} ends, built and not:\n{}", text(&wasm.stderr));
}

/// One program that uses a good part of the language.
const PARTS: &str = r#"
/// A list of ints.
struct Node { value: int, next: any }
struct Point { x: float, y: float = 0.0 }
enum Shape { Circle(r: float), Rect(w: float, h: float), Empty }

fn build(n) {
    var list = none
    for i in 0..n { list = Node(i, list) }
    list
}
fn total(list) {
    var sum = 0
    var at = list
    while at != none {
        sum = sum + at.value
        at = at.next
    }
    sum
}
fn area(s: Shape) -> float {
    match s {
        Circle(r) => PI * r * r
        Rect(w, h) => w * h
        Empty => 0.0
    }
}
fn depth(n: int) -> int { if n == 0 { 0 } else { 1 + depth(n - 1) } }
fn fib(n) { if n < 2 { n } else { fib(n - 1) + fib(n - 2) } }
fn sq(x: float) -> float { x * x }
fn norm(p: Point) -> float { sqrt(sq(p.x) + sq(p.y)) }
fn +(a: Point, b: Point) -> Point { Point(a.x + b.x, a.y + b.y) }
fn describe(x: int) { "an int" }
fn describe(x: str) { "a str" }
fn describe(x) { "something else" }
fn greet(name, greeting = "hello") { greeting ++ ", " ++ name }
fn counter() {
    var n = 0
    fn() {
        n = n + 1
        n
    }
}
macro twice(e) {
    quote { $e + $e }
}
let table = ["one": 1, "two": 2]
var runs = 10

fn main() {
    // the collector: many lists, most of them garbage
    var kept = 0
    for round in 0..100 { kept = kept + total(build(3000)) }
    print("lists", kept)
    var words: [str] = []
    for i in 0..5000 { words.push("w" ++ str(i)) }
    var lengths = ["a": 1]
    for w in words { lengths[w] = len(w) }
    print("map", len(lengths), lengths["w4999"], table["two"])
    print("shapes", area(Circle(1.0)), area(Rect(2.0, 3.0)), area(Empty))
    print("depth", depth(1000), "fib", fib(20))
    let p = Point(3.0, 4.0) + Point(x: 0.0)
    print(p, norm(p), describe(1), describe("s"), describe(p))
    print(greet("wasm"), greet("wasm", greeting: "hi"))
    let next = counter()
    next()
    print("closure", next(), twice!(21), [3, 1, 2].map(fn(x) { x * x }))
    print(vec3(1, 2, 3) * 2.0, dot(vec3(1, 2, 3), vec3(4, 5, 6)), (1, "two", 3.0).1)
    let caught = try { [1, 2][7] } catch e { e.message }
    print(caught)
    let squares = pmap([1, 2, 3, 4], fn(x) { x * x })
    // Each piece of work writes a place of its own: no two threads change the same thing.
    let done = [0, 0, 0, 0]
    parallel_for(0, 4, fn(i) { done[i] = i + runs })
    print(squares, done, args())
    write_file("out.txt", "written by the program\n")
    print(read_file("out.txt").trim())
    let img = image(4, 4)
    img[1, 2] = vec4(1, 0.5, 0.25, 1)
    img.save("out.png")
    let back = load_image("out.png")
    print(back.width, back.height, back[1, 2])
}
"#;

#[test]
fn a_built_program_does_what_the_image_does() {
    if !tools() {
        return;
    }
    let work = Work::new("parts");
    work.write("parts.rhom", PARTS);
    same_both_ways(&work.0, &["parts.rhom"], "parts.rhom", &["first", "second"]);
}

#[test]
fn the_programs_of_the_book_build() {
    if !tools() {
        return;
    }
    for (dir, files) in [
        ("examples/book/02-values", &["numbers.rhom", "collatz.rhom", "hex.rhom"][..]),
        ("examples/book/03-functions", &["functions.rhom"]),
        ("examples/book/04-collections", &["arrays.rhom", "pairs.rhom", "words.rhom"]),
        ("examples/book/05-structs", &["points.rhom"]),
        ("examples/book/06-enums", &["expr.rhom", "optional.rhom", "tree.rhom"]),
        ("examples/book/09-errors", &["inventory2.rhom", "root2.rhom"]),
    ] {
        let work = Work::new(&dir.replace('/', "-"));
        work.copy(dir);
        for file in files {
            same_both_ways(&work.0, &[file], file, &[]);
        }
    }
}

#[test]
fn a_package_builds() {
    if !tools() {
        return;
    }
    let work = Work::new("package");
    work.copy("examples/book/10-modules");
    // `rhom build` with no file builds the package of the directory, as `rhom run` runs it.
    let dir = work.0.join("poster");
    let direct = rhom().current_dir(&dir).arg("run").stdin(Stdio::null()).output().unwrap();
    let built = rhom().current_dir(&dir).arg("build").stdin(Stdio::null()).output().unwrap();
    assert!(built.status.success(), "{}", text(&built.stderr));
    assert!(text(&built.stdout).starts_with("built poster.wasm ("), "{}", text(&built.stdout));
    let wasm = run_wasm(&dir, "poster.wasm", &[]);
    assert_eq!(text(&wasm.stdout), text(&direct.stdout), "{}", text(&wasm.stderr));
    assert!(wasm.status.success());
}

#[test]
fn an_error_ends_a_built_program_with_a_report() {
    if !tools() {
        return;
    }
    let work = Work::new("error");
    work.write("shop.rhom", "let stock = [\"nails\": 3]\nfn price(item) { stock[item] * 2 }\nfn main() {\n    print(price(\"nails\"))\n    print(price(\"screws\") + lenght(\"abc\"))\n}\n");
    assert!(build(&work.0, "shop.rhom", "shop.wasm").status.success());
    let ran = run_wasm(&work.0, "shop.wasm", &[]);
    assert_eq!(ran.status.code(), Some(1));
    assert_eq!(text(&ran.stdout), "6\n");
    let report = text(&ran.stderr);
    assert!(report.starts_with("error: "), "{report}");
    assert!(report.starts_with("error: `*` is not defined for none and an int\n  at shop.rhom:2:30\n  2 | fn price(item) { stock[item] * 2 }\n"), "{report}");
    assert!(report.contains("\n  hint: one side is `none`: perhaps a map has no such key"), "{report}");
    assert!(report.contains("\n  backtrace:\n    [0] price  at shop.rhom:2:30\n    [1] main   at shop.rhom:5:11"), "{report}");

    // A name that is not defined is found when the line runs, as in the image, with the same hint.
    work.write("typo.rhom", "fn main() {\n    print(lenght(\"abc\"))\n}\n");
    assert!(build(&work.0, "typo.rhom", "typo.wasm").status.success());
    let report = text(&run_wasm(&work.0, "typo.wasm", &[]).stderr);
    assert!(report.starts_with("error: `lenght` is not defined\n  at typo.rhom:2:11\n"), "{report}");
    assert!(report.contains("\n  hint: did you mean `length`?"), "{report}");

    // Run with no directory, it can open no file, and says what to do.
    work.write("save.rhom", "fn main() {\n    write_file(\"notes.txt\", \"hello\")\n}\n");
    assert!(build(&work.0, "save.rhom", "save.wasm").status.success());
    let ran = Command::new("wasmtime").current_dir(&work.0).arg("save.wasm").stdin(Stdio::null()).output().unwrap();
    let report = text(&ran.stderr);
    assert!(report.starts_with("error: \"notes.txt\" cannot be written: the program was given no directory to use\n  at save.rhom:2:5\n"), "{report}");
    assert!(report.contains("hint: a built program sees only the directories it is given: run it as `wasmtime --dir=. program.wasm`"), "{report}");

    // A mistake the compiler finds stops the build, with the report `rhom` gives.
    work.write("wrong.rhom", "fn main() {\n    let x: int = \"three\"\n}\n");
    let built = build(&work.0, "wrong.rhom", "wrong.wasm");
    assert_eq!(built.status.code(), Some(1));
    assert!(text(&built.stderr).starts_with("error: ") && text(&built.stderr).contains("at wrong.rhom:2:"), "{}", text(&built.stderr));
    assert!(!work.0.join("wrong.wasm").exists());
}

#[test]
fn what_a_built_program_cannot_do_is_said() {
    if !tools() {
        return;
    }
    let work = Work::new("limits");
    // There is one thread.
    work.write("threads.rhom", "fn main() {\n    let t = spawn(fn() { 6 * 7 })\n    print(join(t))\n}\n");
    assert!(build(&work.0, "threads.rhom", "threads.wasm").status.success());
    let ran = run_wasm(&work.0, "threads.wasm", &[]);
    let report = text(&ran.stderr);
    assert_eq!(ran.status.code(), Some(1));
    assert!(report.starts_with("error: `spawn` needs another thread, and a program built for wasm has only one\n  at threads.rhom:2:13\n"), "{report}");
    assert!(report.contains("hint: `parallel_for` and `pmap` work there"), "{report}");

    // There is no image to ask.
    work.write("ask.rhom", "/// Twice x.\nfn double(x) { x * 2 }\nfn main() {\n    print(doc(double))\n}\n");
    assert!(build(&work.0, "ask.rhom", "ask.wasm").status.success());
    let report = text(&run_wasm(&work.0, "ask.wasm", &[]).stderr);
    assert!(report.starts_with("error: `doc` asks the image, and a built program has none\n  at ask.rhom:4:11\n"), "{report}");

    // C is not called yet: the build says so, at the declaration's use.
    work.write("c.rhom", "extern fn abs(n: i32) -> i32\nfn main() {\n    print(abs(-3))\n}\n");
    let built = build(&work.0, "c.rhom", "c.wasm");
    assert_eq!(built.status.code(), Some(1));
    assert!(text(&built.stderr).starts_with("error: `abs` is a C function, and a program built for wasm cannot call C yet\n"), "{}", text(&built.stderr));
}

// For this machine

#[test]
fn a_native_program_does_what_the_image_does() {
    if !cc() {
        return;
    }
    let work = Work::new("native-parts");
    work.write("parts.rhom", PARTS);
    same_native(&work.0, "parts.rhom", &["first", "second"]);
    for (dir, files) in [("examples/book/06-enums", &["expr.rhom", "tree.rhom"][..]), ("examples/book/09-errors", &["inventory2.rhom"])] {
        let work = Work::new(&format!("native-{}", dir.replace('/', "-")));
        work.copy(dir);
        for file in files {
            same_native(&work.0, file, &[]);
        }
    }
    // The program's name is the file's, and the build says how to run it.
    let built = rhom().current_dir(&work.0).args(["build", "--native", "parts.rhom"]).output().unwrap();
    assert!(text(&built.stdout).starts_with("built parts (") && text(&built.stdout).ends_with("run it with `./parts`\n"), "{}", text(&built.stdout));
    assert!(work.0.join("parts").is_file());
}

#[test]
fn a_native_program_has_threads() {
    if !cc() {
        return;
    }
    let work = Work::new("native-threads");
    work.write(
        "threads.rhom",
        "fn main() {\n    let workers = [1, 2, 3].map(fn(n) { spawn(fn() { n * n }) })\n    print(workers.map(fn(t) { join(t) }))\n    let ch = channel()\n    let t = spawn(fn() { send(ch, \"sent\") })\n    print(recv(ch))\n    join(t)\n    print(pmap([1, 2, 3, 4], fn(x) { x * 10 }))\n}\n",
    );
    same_native(&work.0, "threads.rhom", &[]);
    let ran = run_native(&work.0, "built-program", &[]);
    assert_eq!(text(&ran.stdout), "[1, 4, 9]\nsent\n[10, 20, 30, 40]\n");
}

#[test]
fn a_native_program_calls_c() {
    if !cc() {
        return;
    }
    // The book's chapter on C: functions of the C library, a function that C calls back, structs by value.
    let work = Work::new("native-c");
    work.copy("examples/book/13-c");
    // (`libc.rhom` also asks the image for a signature, which a built program cannot.)
    for file in ["sort.rhom", "structs.rhom"] {
        same_native(&work.0, file, &[]);
    }
    work.write("text.rhom", "extern fn strlen(s: cstr) -> u64\nextern fn abs(n: i32) -> i32\nextern fn toupper(c: i32) -> i32\nextern fn getenv(name: cstr) -> cstr\nfn main() {\n    print(strlen(\"hello\"), abs(-7), chr(toupper(97)), getenv(\"RHOM_NOT_SET_ANYWHERE\"))\n}\n");
    same_native(&work.0, "text.rhom", &[]);

    // A library of the program's own, opened with `lib`: a struct in and out, and a callback kept by C.
    work.write(
        "tiny.c",
        "typedef struct { double x, y; } Pair;\ntypedef int (*Step)(int);\nstatic Step kept;\nPair tiny_swap(Pair p) { Pair q = { p.y, p.x }; return q; }\nvoid tiny_keep(Step s) { kept = s; }\nint tiny_run(int n) { return kept(kept(n)); }\n",
    );
    let library = if cfg!(target_os = "macos") { "libtiny.dylib" } else { "libtiny.so" };
    let made = Command::new("cc").current_dir(&work.0).args(["-shared", "-fPIC", "-o", library, "tiny.c"]).output().unwrap();
    assert!(made.status.success(), "{}", text(&made.stderr));
    work.write(
        "tiny.rhom",
        &format!(
            "lib tiny = \"./{library}\"\nstruct Pair {{ x: f64, y: f64 }}\nextern fn tiny_swap(p: Pair) -> Pair from tiny\nextern fn tiny_keep(step: fn(i32) -> i32) from tiny\nextern fn tiny_run(n: i32) -> i32 from tiny\nfn add_three(n) {{ n + 3 }}\nfn main() {{\n    let p = tiny_swap(Pair(1.5, 2.5))\n    print(p.x, p.y)\n    tiny_keep(add_three)\n    print(tiny_run(10))\n}}\n"
        ),
    );
    same_native(&work.0, "tiny.rhom", &[]);
    assert_eq!(text(&run_native(&work.0, "built-program", &[]).stdout), "2.5 1.5\n16\n");

    // Without its library the program says which one it wants, before it runs anything.
    std::fs::remove_file(work.0.join(library)).unwrap();
    let ran = run_native(&work.0, "built-program", &[]);
    assert_eq!(ran.status.code(), Some(1));
    assert_eq!(text(&ran.stdout), "");
    let report = text(&ran.stderr);
    assert!(report.starts_with(&format!("error: the library \"./{library}\" was not found\n  hint: looked for ./{library}; put it beside the program, or add its directory to RHOM_LIBRARY_PATH")), "{report}");
}

#[test]
fn a_native_program_gives_c_only_so_many_functions() {
    if !cc() {
        return;
    }
    let work = Work::new("native-pool");
    // A function written where it is given is a new one each time round: the 65th has no trampoline left.
    work.write(
        "many.rhom",
        "extern fn qsort(base: ptr<void>, n: u64, size: u64, compare: fn(ptr<void>, ptr<void>) -> i32)\nfn order(a, b) { read_i64(a, 0) - read_i64(b, 0) }\nfn main() {\n    let xs = [3, 1, 2]\n    for i in 0..100 { qsort(xs, 3, 8, order) }\n    print(xs)\n    for i in 0..100 {\n        qsort(xs, 3, 8, fn(a, b) { read_i64(b, 0) - read_i64(a, 0) + i * 0 })\n    }\n}\n",
    );
    assert!(build_native(&work.0, "many.rhom", "many").status.success());
    let ran = run_native(&work.0, "many", &[]);
    assert_eq!(text(&ran.stdout), "[1, 2, 3]\n");
    let report = text(&ran.stderr);
    assert!(report.starts_with("error: parameter `compare` of `qsort` was given a function, and a built program can give C at most 64 different functions of one kind\n  at many.rhom:8:9\n"), "{report}");
    assert!(report.contains("hint: define the function once, with `fn name`, and give that each time"), "{report}");
}
