//! The terminal REPL (see "REPL" in docs/design.md).
//!
//! So far: multi-line reading, evaluation, value printing, return to the
//! prompt on error, and Ctrl-C to interrupt. Not yet: the session protocol,
//! the break REPL, comma commands, line editing and history.

use crate::image::Image;
use crate::parser::parse;
use crate::runtime::SAFEPOINT;
use std::io::{self, BufRead, IsTerminal, Write};
use std::sync::atomic::Ordering;

/// Ctrl-C asks the running code to stop at its next safe point.
pub fn interrupt_on_ctrl_c() {
    extern "C" fn on_sigint(_: libc::c_int) {
        SAFEPOINT.store(1, Ordering::Release);
    }
    unsafe {
        libc::signal(libc::SIGINT, on_sigint as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
}

pub fn run(image: &mut Image) {
    let stdin = io::stdin();
    let interactive = stdin.is_terminal();
    if interactive {
        println!("rhom {}  (Ctrl-D to leave)", env!("CARGO_PKG_VERSION"));
        interrupt_on_ctrl_c();
    }
    let module = "main";
    let mut pending = String::new();
    loop {
        if interactive {
            // The continuation prompt lines up under the module prompt.
            let lead = if pending.is_empty() { module.to_string() } else { ".".repeat(module.len()) };
            print!("{lead}> ");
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
            // Forms run one at a time; an error abandons the rest of the entry.
            Ok(forms) => {
                for form in &forms {
                    match image.eval_form(form) {
                        Ok(Some(text)) => println!("{text}"),
                        Ok(None) => {}
                        Err(e) => {
                            eprintln!("error: {e}");
                            break;
                        }
                    }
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
