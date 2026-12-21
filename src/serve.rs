//! The REPL protocol over TCP: `rhom --serve 127.0.0.1:4005`.
//!
//! Each connection has two threads. The reader frames requests and answers
//! `interrupt` and `ping` itself, at once; everything else goes in order to
//! the connection's worker, which evaluates. So an interrupt is never queued
//! behind the evaluation it is meant to stop, and a long evaluation on one
//! connection does not hold up another connection.

use crate::image::Image;
use crate::session::{quote, read_datum, Datum, ReadError, Session};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;

/// Start serving in the background. Returns the address bound, which matters when the port asked for is 0.
pub fn serve(image: Arc<Image>, addr: &str) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind(addr)?;
    let bound = listener.local_addr()?;
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let image = image.clone();
            thread::spawn(move || connection(image, stream));
        }
    });
    Ok(bound)
}

fn connection(image: Arc<Image>, mut stream: TcpStream) {
    let Ok(out) = stream.try_clone() else { return };
    let out = Arc::new(Mutex::new(out));
    // One answer per line: a newline inside a string is written as `\n`.
    let reply = |out: &Mutex<TcpStream>, text: String| {
        let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
        let _ = out.write_all(text.as_bytes()).and_then(|_| out.write_all(b"\n"));
    };

    let (queue, requests) = mpsc::channel::<Datum>();
    let session = Arc::new(Session::new(image, "main"));
    let worker = {
        let (session, out) = (session.clone(), out.clone());
        thread::spawn(move || {
            for request in requests {
                reply(&out, session.handle(&request));
            }
        })
    };

    let mut pending: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    'connection: loop {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => pending.extend_from_slice(&chunk[..n]),
        }
        // A read may bring several requests, or one and part of the next.
        loop {
            let text = match std::str::from_utf8(&pending) {
                Ok(text) => text,
                // A character split across two reads: wait for the rest.
                Err(e) if e.error_len().is_none() => unsafe { std::str::from_utf8_unchecked(&pending[..e.valid_up_to()]) },
                Err(_) => {
                    reply(&out, "(:id 0 :status malformed :message \"the request is not UTF-8\")".into());
                    break 'connection;
                }
            };
            match read_datum(text) {
                Ok((request, used)) => {
                    pending.drain(..used);
                    match request.op() {
                        Some("interrupt" | "ping") => reply(&out, session.handle(&request)),
                        _ => {
                            let _ = queue.send(request);
                        }
                    }
                }
                Err(ReadError::Incomplete) => break,
                Err(ReadError::Invalid(msg)) => {
                    reply(&out, format!("(:id 0 :status malformed :message {})", quote(&msg)));
                    pending.clear();
                    break;
                }
            }
        }
    }
    // Let the worker finish what was asked before the connection closed.
    drop(queue);
    let _ = worker.join();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::tests::image;
    use std::io::{BufRead, BufReader};

    struct Client {
        to: TcpStream,
        from: BufReader<TcpStream>,
    }

    impl Client {
        fn connect(addr: SocketAddr) -> Client {
            let to = TcpStream::connect(addr).unwrap();
            Client { from: BufReader::new(to.try_clone().unwrap()), to }
        }
        fn send(&mut self, request: &str) {
            self.to.write_all(request.as_bytes()).unwrap();
        }
        fn answer(&mut self) -> String {
            let mut line = String::new();
            self.from.read_line(&mut line).unwrap();
            line.trim_end().to_string()
        }
        fn ask(&mut self, request: &str) -> String {
            self.send(request);
            self.answer()
        }
    }

    #[test]
    fn a_loop_is_changed_and_then_stopped_from_other_connections() {
        let (_turn, image) = image();
        let addr = serve(Arc::new(image), "127.0.0.1:0").unwrap();
        let (mut a, mut b) = (Client::connect(addr), Client::connect(addr));

        // Requests sent together, and one split across two writes, are each answered in order.
        a.send("(:op eval :id 1 :code \"var total = 0\\nfn amount() { 0 }\") (:op eval :id 2 :co");
        a.send("de \"fn run() { while true { total = total + amount() } }\")");
        assert_eq!(a.answer(), "(:id 1 :status ok :value \"amount\" :output \"\")");
        assert_eq!(a.answer(), "(:id 2 :status ok :value \"run\" :output \"\")");

        // Connection A runs a loop that never ends. B still gets answers.
        a.send("(:op eval :id 3 :code \"run()\")");
        assert_eq!(b.ask("(:op eval :id 10 :code \"total\")"), "(:id 10 :status ok :value \"0\" :output \"\")");

        // B redefines the function the loop is calling, and the loop picks it up.
        assert_eq!(b.ask("(:op eval :id 11 :code \"fn amount() { 1 }\")"), "(:id 11 :status ok :value \"amount\" :output \"\")");
        while b.ask("(:op eval :id 12 :code \"total > 0\")") != "(:id 12 :status ok :value \"true\" :output \"\")" {}

        // A's own interrupt is answered at once, although A's worker is busy; then the loop stops.
        assert_eq!(a.ask("(:op interrupt :id 4)"), "(:id 4 :status ok :version \"0.1.0\")");
        assert_eq!(a.answer(), "(:id 3 :status error :message \"interrupted\" :output \"\" :host-stopped #t)");
        assert_eq!(a.ask("(:op eval :id 5 :code \"6 * 7\")"), "(:id 5 :status ok :value \"42\" :output \"\")");
        assert_eq!(a.ask(")"), "(:id 0 :status malformed :message \"unexpected `)`\")");
    }
}
