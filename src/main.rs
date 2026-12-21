mod ast;
mod lexer;
mod parser;
mod repl;

use std::process::exit;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [] => repl::run(),
        [path] if !path.starts_with('-') => {
            let src = std::fs::read_to_string(path).unwrap_or_else(|e| {
                eprintln!("rhom: {path}: {e}");
                exit(1)
            });
            match parser::parse(&src) {
                // There is no compiler yet, so a file can only be checked.
                Ok(forms) => println!("{path}: {} forms parsed; running them is not implemented yet", forms.len()),
                Err(e) => {
                    eprintln!("{path}:{}: {}", e.line, e.msg);
                    exit(1)
                }
            }
        }
        _ => {
            eprintln!("usage: rhom [file.rhom]");
            exit(2)
        }
    }
}
