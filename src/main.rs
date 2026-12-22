mod ast;
mod codegen;
mod diag;
mod cstruct;
mod ffi;
mod gc;
mod graphics;
mod image;
mod jit;
mod lexer;
mod parser;
mod repl;
mod runtime;
mod serve;
mod session;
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
       rhom FILE                    load a file and call main()
       rhom -e CODE                 evaluate and print
       rhom [run FILE] --serve ADDR also serve the REPL protocol, e.g. on 127.0.0.1:4005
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

fn main() {
    let (mut file, mut code, mut addr) = (None, None, None);
    let (mut break_always, mut locals) = (false, true);
    let mut args = std::env::args().skip(1).peekable();
    // `rhom run app.rhom` is the same as `rhom app.rhom`.
    args.next_if(|a| a == "run");
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-e" => code = Some(args.next().unwrap_or_else(|| usage())),
            "--serve" => addr = Some(args.next().unwrap_or_else(|| usage())),
            "--break" => break_always = true,
            "-O" => locals = false,
            path if !path.starts_with('-') && file.is_none() => file = Some(arg),
            _ => usage(),
        }
    }

    let image = Arc::new(Image::with(locals).unwrap_or_else(|e| die(e)));
    if let Some(addr) = &addr {
        match serve::serve(image.clone(), addr) {
            Ok(bound) => eprintln!("rhom: serving on {bound}"),
            Err(e) => die(format!("--serve {addr}: {e}")),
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
            if addr.is_none() {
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

    let session = Session::new(image.clone(), &module);
    let prompt = file.is_none() && code.is_none() && (addr.is_none() || std::io::stdin().is_terminal());
    if prompt {
        repl::run(&session);
    } else if addr.is_some() {
        // Nothing more to do on this thread; the image lives until it is killed.
        loop {
            std::thread::park();
        }
    }
}
