//! An editor's send that opens a window works: `rhom --swank` lends its
//! main thread to the sends, and on macOS a window opens only there. This
//! runs the built `rhom`, as rayed does, since a test thread is not a main
//! thread. It opens the cube example's window for a few frames.
//!
//! Skipped where there is no display (Linux without one), or when
//! RHOM_NO_WINDOWS is set.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};
use std::time::Duration;

fn no_display() -> bool {
    std::env::var_os("RHOM_NO_WINDOWS").is_some()
        || (cfg!(target_os = "linux") && std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none())
}

/// A Swank string: only `"` and `\` are escaped.
fn lq(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

struct Client(TcpStream);

impl Client {
    fn send(&mut self, text: &str) {
        let mut framed = format!("{:06X}", text.len()).into_bytes();
        framed.extend_from_slice(text.as_bytes());
        self.0.write_all(&framed).unwrap();
    }
    fn message(&mut self) -> String {
        let mut head = [0u8; 6];
        self.0.read_exact(&mut head).expect("rhom answered nothing");
        let mut body = vec![0u8; usize::from_str_radix(std::str::from_utf8(&head).unwrap(), 16).unwrap()];
        self.0.read_exact(&mut body).unwrap();
        String::from_utf8(body).unwrap()
    }
    /// Evaluate CODE as from the file NAME, in MODULE ("" for the file's): its answer.
    fn eval(&mut self, code: &str, module: &str, name: &str, id: i64) -> String {
        self.send(&format!("(:emacs-rex (RHOM::EVAL {} {} {}) \"main\" :REPL-THREAD {id})", lq(code), lq(module), lq(name)));
        let mut said = Vec::new();
        loop {
            let m = self.message();
            if m.starts_with("(:return") && m.ends_with(&format!(" {id})")) {
                return format!("{m} after {said:?}");
            }
            if m.starts_with("(:debug ") {
                panic!("it stopped in a break: {m}");
            }
            said.push(m);
        }
    }
}

#[test]
fn a_gpu_example_sent_over_swank_opens_its_window() {
    if no_display() {
        eprintln!("no display: the window is not tested");
        return;
    }
    let root = env!("CARGO_MANIFEST_DIR");
    let mut rhom = Command::new(env!("CARGO_BIN_EXE_rhom"))
        .args(["--swank", "127.0.0.1:0"])
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(rhom.stderr.take().unwrap()).read_line(&mut line).unwrap();
    let addr = line.trim().strip_prefix("rhom: swank on ").unwrap_or_else(|| panic!("rhom said {line:?}")).to_string();
    let stream = TcpStream::connect(&addr).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(60))).unwrap();
    let mut c = Client(stream);

    let file = format!("{root}/examples/cube/cube.rhom");
    let loaded = c.eval(&std::fs::read_to_string(&file).unwrap(), "", &file, 1);
    assert!(loaded.starts_with("(:return (:ok (:values (\"main\") :module \"cube\")) 1)"), "{loaded}");
    // `run` gives the number of frames drawn: 0 when the window did not open.
    let drawn = c.eval("run(3)", "cube", "<test>", 2);
    assert!(drawn.starts_with("(:return (:ok (:values (\"3\") :module \"cube\")) 2)"), "{drawn}");

    // A run that goes on until its window is closed is stopped, as rayed's Run
    // does before it runs the file again: the loop ends, and closes the window.
    c.send("(:emacs-rex (RHOM::EVAL \"run()\" \"cube\" \"<test>\") \"main\" :REPL-THREAD 3)");
    std::thread::sleep(Duration::from_millis(1500));
    c.send("(:emacs-rex (RHOM::STOP-WINDOWS) \"main\" T 4)");
    let mut answers = Vec::new();
    while answers.len() < 2 {
        let m = c.message();
        if m.starts_with("(:return") {
            answers.push(m);
        }
    }
    answers.sort_by_key(|m| m.ends_with(" 4)"));
    assert!(answers[0].starts_with("(:return (:ok (:values (\"") && answers[0].ends_with(" 3)"), "the run ended: {answers:?}");
    assert_eq!(answers[1], "(:return (:ok \"stopped\") 4)");
    // Nothing runs there now.
    c.send("(:emacs-rex (RHOM::STOP-WINDOWS) \"main\" T 5)");
    assert_eq!(c.message(), "(:return (:ok \"none\") 5)");

    // A program with its own SDL loop is stopped too: it reads the quit
    // event pushed to SDL's queue, as it would its close button's.
    let file = format!("{root}/examples/window.rhom");
    let loaded = c.eval(&std::fs::read_to_string(&file).unwrap(), "", &file, 6);
    assert!(loaded.starts_with("(:return (:ok (:values (\"main\") :module \"window\")) 6)"), "{loaded}");
    c.send("(:emacs-rex (RHOM::EVAL \"run()\" \"window\" \"<test>\") \"main\" :REPL-THREAD 7)");
    std::thread::sleep(Duration::from_millis(1500));
    c.send("(:emacs-rex (RHOM::STOP-WINDOWS) \"main\" T 8)");
    let mut answers = Vec::new();
    while answers.len() < 2 {
        let m = c.message();
        if m.starts_with("(:return") {
            answers.push(m);
        }
    }
    answers.sort_by_key(|m| m.ends_with(" 8)"));
    assert!(answers[0].starts_with("(:return (:ok (:values (\"") && answers[0].ends_with(" 7)"), "the SDL loop ended: {answers:?}");
    assert_eq!(answers[1], "(:return (:ok \"stopped\") 8)");
    rhom.kill().ok();
    rhom.wait().ok();
}
