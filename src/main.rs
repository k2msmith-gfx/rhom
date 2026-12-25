#[macro_use]
mod host;
mod aot;
mod ast;
mod codegen;
mod diag;
mod cstruct;
mod ffi;
mod frozen;
mod gc;
mod graphics;
mod image;
mod io;
mod jit;
mod lexer;
mod link;
mod map;
mod migrate;
mod model;
mod random;
mod text;
mod package;
mod parser;
mod prelude;
mod repl;
mod rtabi;
mod runtime;
mod serve;
mod session;
mod syntax;
mod swank;
mod threads;
mod types;
mod value;

use image::Image;
use session::Session;
use std::io::IsTerminal;
use std::process::exit;
use std::sync::Arc;

const USAGE: &str = "\
usage: rhom                         a prompt on an empty image
       rhom FILE [ARGS...]          load a file and call main(); `args()` gives ARGS
       rhom run [DIR] [-- ARGS...]  run the package in a directory (this one if none is given)
       rhom build [FILE] [-o OUT]   build a file, or the package here, into a WebAssembly program
       rhom build --native [FILE]   build it into a program for this machine instead
       rhom new NAME                make a directory NAME with a package in it
       rhom packages                list the packages that come with Rhom
       rhom -e CODE                 evaluate and print
       rhom [run FILE] --serve ADDR also serve the REPL protocol, e.g. on 127.0.0.1:4005
       rhom [run FILE] --swank ADDR also serve Swank, SLIME's protocol, for an editor such as rayed
options:
       --break   stop at the break prompt on an error, also when input is not a terminal
       -O        faster code, whose locals the break prompt cannot show";

fn die(msg: impl std::fmt::Display) -> ! {
    eprintln!("rhom: {msg}");
    exit(1)
}

fn usage() -> ! {
    eprintln!("{USAGE}");
    exit(2)
}

/// `rhom new NAME`: a directory with a package file and a program that runs.
fn new_package(name: &str) -> Result<(), String> {
    let plain = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !name.starts_with(|c: char| c.is_ascii_digit());
    if !plain {
        return Err(format!("\"{name}\" cannot be the name of a package: use letters, digits and `_`, and do not start with a digit"));
    }
    let dir = std::path::Path::new(name);
    if dir.exists() {
        return Err(format!("{name} is already here; choose another name, or remove it first"));
    }
    let write = |file: &str, text: String| std::fs::write(dir.join(file), text).map_err(|e| format!("{name}/{file} cannot be written: {e}"));
    std::fs::create_dir(dir).map_err(|e| format!("the directory {name} cannot be made: {e}"))?;
    write(
        package::FILE,
        format!("// What this package is called, the file it starts with, and the packages it\n// needs. `rhom packages` lists the ones that come with Rhom; one of your\n// own is named by its directory, as in \"../shapes\".\npackage(\n    name: \"{name}\",\n    version: \"0.1.0\",\n    main: \"{name}.rhom\",\n    needs: [])\n"),
    )?;
    write(&format!("{name}.rhom"), format!("fn main() {{\n    print(\"hello from {name}\")\n}}\n"))
}

/// `rhom build [--native] [FILE] [-o OUT]`: load the program in an image
/// that keeps its code, then link that code with the runtime into one
/// file: a wasm program, or with `--native` a program for this machine.
fn build(args: Vec<String>) {
    let (mut path, mut out) = (None, None);
    let mut target = aot::For::Wasm;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-o" => out = Some(args.next().unwrap_or_else(|| usage())),
            "--wasm" => target = aot::For::Wasm,
            "--native" => target = aot::For::Native,
            p if !p.starts_with('-') && path.is_none() => path = Some(arg),
            _ => usage(),
        }
    }
    let path = path.unwrap_or_else(|| {
        if !std::path::Path::new(package::FILE).is_file() {
            die(format!("there is no {} in this directory; give a file to build, as in `rhom build scene.rhom`", package::FILE));
        }
        ".".to_string()
    });
    let image = Image::capturing(target).unwrap_or_else(|e| die(e));
    // The program's forms run here, as they will when the built program starts; its `main` does not.
    let module = match image.load_program(std::path::Path::new(&path)) {
        Ok(module) => module,
        Err(d) => {
            eprintln!("{}", image.render(&d));
            exit(1)
        }
    };
    let name = module.rsplit('.').next().unwrap_or("program");
    let out = out.unwrap_or_else(|| match target {
        aot::For::Wasm => format!("{name}.wasm"),
        aot::For::Native => name.to_string(),
    });
    // A program named as its package's directory would be written over the directory.
    if target == aot::For::Native && std::path::Path::new(&out).is_dir() {
        die(format!("the program would be called `{out}`, which is a directory here; name it with `-o`, as in `rhom build --native -o {out}-app`"));
    }
    let built = image.built(&module).unwrap_or_else(|e| die(e));
    if built.snapshot.main.is_none() {
        eprintln!("rhom: note: the program has no `main`, so the built program only runs what is outside its functions");
    }
    if let Err(e) = link::build(&built, std::path::Path::new(&out)) {
        die(e);
    }
    let size = std::fs::metadata(&out).map_or(0, |m| m.len());
    match target {
        aot::For::Wasm => println!("built {out} ({} KB): run it with `wasmtime --dir=. {out}`", size.div_ceil(1024)),
        aot::For::Native => {
            println!("built {out} ({} KB): run it with `{}{out}`", size.div_ceil(1024), if out.contains('/') { "" } else { "./" });
            // What must travel with the program, if it is handed to someone.
            for (name, found) in &built.snapshot.libs {
                println!("  it opens the library \"{name}\" when it starts: here that is {found}");
            }
        }
    }
}

fn main() {
    let (mut file, mut code, mut addr) = (None, None, None);
    let mut swank_addr: Option<String> = None;
    let (mut break_always, mut locals) = (false, true);
    let mut args = std::env::args().skip(1).peekable();
    match args.peek().map(String::as_str) {
        Some("new") => {
            let name = args.nth(1).unwrap_or_else(|| usage());
            match new_package(&name) {
                Ok(()) => return println!("made the package `{name}`: run it with `rhom run {name}`"),
                Err(e) => die(e),
            }
        }
        Some("packages") => return package::bundled_names().iter().for_each(|name| println!("{name}")),
        Some("build") => return build(args.skip(1).collect()),
        _ => {}
    }
    // `rhom run app.rhom` is the same as `rhom app.rhom`; `rhom run` alone runs the package here.
    let run = args.next_if(|a| a == "run").is_some();
    let mut program_args = Vec::new();
    while let Some(arg) = args.next() {
        // What follows the file, or `--`, is the program's own: `args()` gives it.
        if arg == "--" || file.is_some() {
            program_args.extend((arg != "--").then_some(arg));
            program_args.extend(args.by_ref());
            break;
        }
        match arg.as_str() {
            "-e" => code = Some(args.next().unwrap_or_else(|| usage())),
            "--serve" => addr = Some(args.next().unwrap_or_else(|| usage())),
            "--swank" => swank_addr = Some(args.next().unwrap_or_else(|| usage())),
            "--break" => break_always = true,
            "-O" => locals = false,
            path if !path.starts_with('-') && file.is_none() => file = Some(arg),
            _ => usage(),
        }
    }

    io::set_args(program_args);
    if run && file.is_none() {
        if !std::path::Path::new(package::FILE).is_file() {
            die(format!("there is no {} in this directory; give a file to run, as in `rhom run scene.rhom`, or make a package with `rhom new NAME`", package::FILE));
        }
        file = Some(".".to_string());
    }

    let image = Arc::new(Image::with(locals).unwrap_or_else(|e| die(e)));
    if let Some(addr) = &addr {
        match serve::serve(image.clone(), addr) {
            Ok(bound) => eprintln!("rhom: serving on {bound}"),
            Err(e) => die(format!("--serve {addr}: {e}")),
        }
    }
    if let Some(addr) = &swank_addr {
        match swank::serve(image.clone(), addr) {
            // An editor that starts Rhom reads this line to learn the port.
            Ok(bound) => eprintln!("rhom: swank on {bound}"),
            Err(e) => die(format!("--swank {addr}: {e}")),
        }
    }
    if break_always {
        repl::break_on_errors(image.clone());
    }

    let mut module = "main".to_string();
    if let Some(path) = &file {
        repl::interrupt_on_ctrl_c();
        // Load the file as a module, then call its `main` if it has one.
        let loaded = image.load_program(std::path::Path::new(path));
        let result = match loaded {
            Ok(name) => {
                module = name;
                if image.is_defined(&module, "main") { image.eval_in("main()", "<start>", &module).map(|_| ()) } else { Ok(()) }
            }
            Err(d) => Err(d),
        };
        if let Err(d) = result {
            if !d.broke {
                eprintln!("{}", image.render(&d));
            }
            // A served image outlives a failure of its program: it can be fixed from an editor.
            if addr.is_none() && swank_addr.is_none() {
                exit(1);
            }
        }
    }
    if let Some(code) = &code {
        match image.eval_in(code, "<-e>", &module) {
            Ok(Some(text)) => println!("{text}"),
            Ok(None) => {}
            Err(d) => {
                if !d.broke {
                    eprintln!("{}", image.render(&d));
                }
                exit(1);
            }
        }
    }

    image.serve_waiting();
    // A prompt started in a package's directory works in that package.
    if file.is_none() {
        if let Err(d) = image.adopt_package(std::path::Path::new("."), false) {
            eprintln!("{}", image.render(&d));
        }
    }
    let session = Session::new(image.clone(), &module);
    let served = addr.is_some() || swank_addr.is_some();
    let prompt = file.is_none() && code.is_none() && (!served || std::io::stdin().is_terminal());
    if prompt {
        repl::run(&session);
    } else if swank_addr.is_some() {
        // Swank's sends run on this thread when it is free: a window opens only here.
        swank::lend_main_thread();
    } else if served {
        // Nothing more to do on this thread; the image lives until it is
        // killed. A window the program left open stays alive meanwhile.
        let (_never, nothing) = std::sync::mpsc::channel::<()>();
        loop {
            if runtime::has_waiting_hook() {
                image.waiting_tick();
                std::thread::sleep(std::time::Duration::from_millis(50));
            } else {
                let _ = nothing.recv_timeout(std::time::Duration::from_secs(1));
            }
        }
    }
}
