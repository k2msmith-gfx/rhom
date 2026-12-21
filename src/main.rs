mod ast;
mod codegen;
mod image;
mod jit;
mod lexer;
mod parser;
mod repl;
mod runtime;
mod value;

use image::Image;
use std::process::exit;

fn die(msg: impl std::fmt::Display) -> ! {
    eprintln!("rhom: {msg}");
    exit(1)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut image = Image::new().unwrap_or_else(|e| die(e));
    match args.as_slice() {
        [] => repl::run(&mut image),
        ["-e", code] => match image.eval(code) {
            Ok(Some(text)) => println!("{text}"),
            Ok(None) => {}
            Err(e) => die(e),
        },
        [path] if !path.starts_with('-') => {
            let src = std::fs::read_to_string(path).unwrap_or_else(|e| die(format!("{path}: {e}")));
            repl::interrupt_on_ctrl_c();
            // Load the file, then call `main` if the file (or anything) defined it.
            let mut result = image.eval(&src);
            if result.is_ok() && image.is_defined("main") {
                result = image.eval("main()");
            }
            if let Err(e) = result {
                die(format!("{path}: {e}"));
            }
        }
        _ => {
            eprintln!("usage: rhom [file.rhom | -e 'expression']");
            exit(2)
        }
    }
}
