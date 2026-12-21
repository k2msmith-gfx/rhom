//! The terminal prompt: a client of `Session` (see "REPL" in docs/design.md).
//!
//! Not yet: the break REPL, line editing, history and completion.

use crate::runtime;
use crate::session::Session;
use std::io::{self, BufRead, IsTerminal, Write};

/// Ctrl-C stops the running code at its next safe point.
pub fn interrupt_on_ctrl_c() {
    extern "C" fn on_sigint(_: libc::c_int) {
        runtime::interrupt();
    }
    unsafe {
        libc::signal(libc::SIGINT, on_sigint as extern "C" fn(libc::c_int) as libc::sighandler_t);
    }
}

const HELP: &str = "  ,load FILE   evaluate a file
  ,time EXPR   evaluate, and print how long it took
  ,help        this list
  ,quit        leave (so does Ctrl-D)
Anything else is evaluated. Ctrl-C stops running code.";

fn show(session: &Session, code: &str) {
    let answer = session.eval(code, false);
    for value in &answer.values {
        println!("{value}");
    }
    if let Some(e) = &answer.error {
        eprintln!("error: {e}");
    }
}

/// Run a comma command. These belong to this client, not to the language. Returns false to leave.
fn command(session: &Session, line: &str) -> bool {
    let (name, arg) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    match (name, arg.trim()) {
        (",quit", _) => return false,
        (",help", _) => println!("{HELP}"),
        (",load", path) if !path.is_empty() => match std::fs::read_to_string(path) {
            Ok(src) => show(session, &src),
            Err(e) => eprintln!("error: {path}: {e}"),
        },
        (",time", code) if !code.is_empty() => {
            let start = std::time::Instant::now();
            show(session, code);
            println!("{:.3} ms", start.elapsed().as_secs_f64() * 1000.0);
        }
        (",load" | ",time", _) => eprintln!("error: `{name}` needs an argument"),
        _ => eprintln!("error: unknown command `{name}`; try ,help"),
    }
    true
}

pub fn run(session: &Session) {
    let stdin = io::stdin();
    let interactive = stdin.is_terminal();
    if interactive {
        println!("rhom {}  (,help for commands)", env!("CARGO_PKG_VERSION"));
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
            Ok(_) => {}
        }
        if pending.is_empty() && line.starts_with(',') {
            if !command(session, line.trim()) {
                return;
            }
            continue;
        }
        pending.push_str(&line);
        if !line.ends_with('\n') {
            pending.push('\n');
        }
        // An empty line gives up on an unfinished form, so a typo cannot trap the prompt.
        if Session::framing(&pending) == "incomplete" && !line.trim().is_empty() {
            continue;
        }
        show(session, &pending);
        pending.clear();
    }
    if interactive {
        println!();
    }
}
