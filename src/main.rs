mod ast;
mod codegen;
mod image;
mod jit;
mod lexer;
mod parser;
mod repl;
mod runtime;
mod serve;
mod session;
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
       rhom [run FILE] --serve ADDR also serve the REPL protocol, e.g. on 127.0.0.1:4005";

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
    let mut args = std::env::args().skip(1).peekable();
    // `rhom run app.rhom` is the same as `rhom app.rhom`.
    args.next_if(|a| a == "run");
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-e" => code = Some(args.next().unwrap_or_else(|| usage())),
            "--serve" => addr = Some(args.next().unwrap_or_else(|| usage())),
            path if !path.starts_with('-') && file.is_none() => file = Some(arg),
            _ => usage(),
        }
    }

    let image = Arc::new(Image::new().unwrap_or_else(|e| die(e)));
    let session = Session { image: image.clone() };
    if let Some(addr) = &addr {
        match serve::serve(image.clone(), addr) {
            Ok(bound) => eprintln!("rhom: serving on {bound}"),
            Err(e) => die(format!("--serve {addr}: {e}")),
        }
    }

    if let Some(path) = &file {
        let src = std::fs::read_to_string(path).unwrap_or_else(|e| die(format!("{path}: {e}")));
        repl::interrupt_on_ctrl_c();
        // Load the file, then call `main` if it is defined.
        let mut result = image.eval(&src);
        if result.is_ok() && image.is_defined("main") {
            result = image.eval("main()");
        }
        if let Err(e) = result {
            // A served image outlives a failure of its program: it can be fixed from an editor.
            match addr {
                Some(_) => eprintln!("rhom: {path}: {e}"),
                None => die(format!("{path}: {e}")),
            }
        }
    }
    if let Some(code) = &code {
        match image.eval(code) {
            Ok(Some(text)) => println!("{text}"),
            Ok(None) => {}
            Err(e) => die(e),
        }
    }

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
