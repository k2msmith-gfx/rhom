//! The terminal REPL (see "REPL" in docs/design.md).
//!
//! Reading is complete: a form ends at the newline unless something is still
//! open. Evaluation waits for the compiler; until then each form's syntax tree
//! is printed in place of its value.

use crate::parser::parse;
use std::io::{self, BufRead, IsTerminal, Write};

pub fn run() {
    let stdin = io::stdin();
    let interactive = stdin.is_terminal();
    if interactive {
        println!("rhom {} (parser only: forms are read and their syntax printed)", env!("CARGO_PKG_VERSION"));
    }
    let module = "main";
    let mut pending = String::new();
    loop {
        if interactive {
            // The continuation prompt lines up under the module prompt.
            let prompt = if pending.is_empty() { format!("{module}> ") } else { format!("{}> ", ".".repeat(module.len())) };
            print!("{prompt}");
            io::stdout().flush().ok();
        }
        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => pending.push_str(&line),
        }
        if !line.ends_with('\n') {
            pending.push('\n');
        }
        match parse(&pending) {
            Ok(forms) => {
                for form in &forms {
                    println!("{:?}", form.kind);
                }
            }
            // An empty line gives up on an unfinished form, so a typo cannot trap the prompt.
            Err(e) if e.incomplete && !line.trim().is_empty() => continue,
            Err(e) => eprintln!("error: {} (line {})", e.msg, e.line),
        }
        pending.clear();
    }
    if interactive {
        println!();
    }
}
