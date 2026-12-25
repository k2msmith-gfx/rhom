//! Where a program built ahead of time starts.
//!
//! The build links the program's code with this runtime and with four
//! things it writes itself (`link`):
//!
//! - `rhom_snapshot`, the description of what the code refers to (`frozen`);
//! - `rhom_objects`, the table the code reads their addresses from;
//! - `rhom_entries`, the entry of each piece of code, in the order the
//!   pieces ran in the image that built the program;
//! - their lengths.
//!
//! Starting is: make the prelude, make the objects, then run the pieces in
//! order, which defines the program's functions, structs and globals as they
//! were defined in the image. Then call `main`. An error that nothing
//! catches is reported as the image reports one, and the program ends with
//! status 1.

use crate::diag::{from_another_language, nearest, Diagnostic};
use crate::frozen::{thaw, Snapshot};
use crate::runtime::{self, take_error, Raised};
use crate::value::{Code, Value, ERROR, FN};

extern "C" {
    static rhom_snapshot: [u8; 0];
    static rhom_snapshot_len: u64;
    static rhom_entries: [Option<Code>; 0];
    static rhom_entries_len: u64;
    static mut rhom_objects: [u64; 0];
}

#[cfg(target_arch = "wasm32")]
extern "C" {
    /// Made by the linker: what the C library must do before anything else.
    fn __wasm_call_ctors();
}

// The trampolines the build wrote, through which C calls the program's functions (`ffi::Pools`).
#[cfg(not(target_arch = "wasm32"))]
extern "C" {
    static mut rhom_callback_slots: [u64; 0];
    static rhom_callback_code: [usize; 0];
}

/// Open the program's libraries and find its C functions, as the image did
/// when the program was built. The address of each goes in the table.
#[cfg(not(target_arch = "wasm32"))]
fn foreign(snapshot: &Snapshot, thawed: &crate::frozen::Thawed, table: &mut [u64]) -> Result<(), String> {
    use crate::ffi;
    let mut handles = Vec::new();
    for (name, found) in &snapshot.libs {
        // Where a library of that name is now, or else where it was when the program was built.
        let handle = ffi::open(name).or_else(|tried| ffi::open(found).map_err(|_| tried)).map_err(|tried| {
            format!("error: the library \"{name}\" was not found\n  hint: {tried}; put it beside the program, or add its directory to RHOM_LIBRARY_PATH")
        })?;
        handles.push(handle);
    }
    for (entry, name, lib) in &thawed.foreign {
        let Some(address) = ffi::symbol(lib.map(|l| handles[l as usize]), name) else {
            let place = match lib {
                Some(l) => format!("the library \"{}\"", snapshot.libs[*l as usize].0),
                None => "this program or the libraries it has opened".to_string(),
            };
            return Err(format!("error: there is no C function `{name}` in {place}\n  hint: the library is not the one the program was built with; build the program again here"));
        };
        table[*entry as usize] = address as u64;
    }
    ffi::set_pools(ffi::Pools {
        sigs: thawed.callbacks.clone(),
        slots: std::ptr::addr_of_mut!(rhom_callback_slots) as *mut u64,
        code: std::ptr::addr_of!(rhom_callback_code) as *const usize,
    });
    Ok(())
}

/// Every source text of the program, and the names it defines.
struct Program {
    sources: Vec<(String, String)>,
    names: Vec<String>,
}

impl Program {
    fn place(&self, at: u64) -> String {
        let (source, pos) = runtime::unpack(at);
        match source.checked_sub(1).and_then(|i| self.sources.get(i as usize)) {
            Some((name, _)) if pos.line > 0 => format!("{name}:{}:{}", pos.line, pos.col),
            _ => "?".to_string(),
        }
    }

    /// The report for an error that nothing caught, as `Image::render` writes it.
    fn report(&self, raised: Raised) -> String {
        let (source, pos) = runtime::unpack(raised.at);
        let mut d = Diagnostic::new(raised.msg, pos);
        d.hint = raised.hint;
        if let Some(name) = &raised.unbound {
            d.hint = Some(match (from_another_language(name), nearest(name, self.names.iter().map(String::as_str))) {
                (Some(other), _) => other.to_string(),
                (None, Some(near)) => format!("did you mean `{near}`?"),
                (None, None) => format!("define it before this line runs, with `let {name} = ...` or `fn {name}() {{ ... }}`"),
            });
        }
        let mut out = match source.checked_sub(1).and_then(|i| self.sources.get(i as usize)) {
            Some((name, text)) => d.render(name, Some(text)),
            None => d.render("?", None),
        };
        // The image shows the calls that led to an error inside a function; its
        // list ends with the form that called `main`, which a built program has not got.
        if raised.trace.len() > 1 || raised.trace.first().is_some_and(|(name, _)| name != "top level") {
            out.push_str("\n  backtrace:");
            let width = raised.trace.iter().map(|(name, _)| name.len()).max().unwrap_or(0);
            for (i, (name, at)) in raised.trace.iter().enumerate() {
                out.push_str(&format!("\n    [{i}] {name:width$}  at {}", self.place(*at)));
            }
        }
        out
    }
}

fn run() -> Result<(), String> {
    let bytes = unsafe { std::slice::from_raw_parts(std::ptr::addr_of!(rhom_snapshot) as *const u8, rhom_snapshot_len as usize) };
    let snapshot = Snapshot::from_bytes(bytes)?;
    let prelude = crate::prelude::build();
    let made = prelude.made();
    let mut names: Vec<String> = prelude.entries.iter().map(|e| e.name.clone()).collect();
    let operators: &'static runtime::Operators = Box::leak(Box::new(prelude.operators));
    let thawed = thaw(&snapshot, &made);
    names.extend(thawed.names.iter().cloned());
    let table = unsafe { std::slice::from_raw_parts_mut(std::ptr::addr_of_mut!(rhom_objects) as *mut u64, thawed.table.len()) };
    table.copy_from_slice(&thawed.table);
    #[cfg(not(target_arch = "wasm32"))]
    foreign(&snapshot, &thawed, table)?;
    let entries = unsafe { std::slice::from_raw_parts(std::ptr::addr_of!(rhom_entries) as *const Option<Code>, rhom_entries_len as usize) };
    let program = Program { sources: snapshot.sources, names };

    // What follows the program's name on its command line: `args()` gives it.
    crate::io::set_args(std::env::args().skip(1).collect());
    let evaluation = runtime::enter_eval(operators);
    let mut outcome = Ok(());
    for (entry, holds) in entries.iter().zip(&snapshot.runs) {
        // A copy of a function's code is used while its name holds the
        // function it held when the copy was compiled: this one.
        for (at, global) in holds {
            table[*at as usize] = thawed.globals[*global as usize].get().map_or(0, |v| v.bits);
        }
        let code = entry.expect("an entry that the build wrote");
        let v = unsafe { code(std::ptr::null(), 0, std::ptr::null()) };
        if v.tag == ERROR {
            outcome = Err(program.report(take_error()));
            break;
        }
    }
    if outcome.is_ok() {
        if let Some(f) = snapshot.main.and_then(|main| thawed.globals[main as usize].get()).filter(|f| f.tag == FN) {
            let v: Value = runtime::call(f, &[]);
            if v.tag == ERROR {
                outcome = Err(program.report(take_error()));
            }
        }
    }
    runtime::leave_eval(evaluation);
    outcome
}

/// Run the program; its status when it ends.
fn status() -> i32 {
    match run() {
        Ok(()) => 0,
        Err(report) => {
            eprintln!("{report}");
            1
        }
    }
}

/// What the system calls to run a wasm program.
#[cfg(target_arch = "wasm32")]
#[no_mangle]
pub extern "C" fn _start() {
    unsafe { __wasm_call_ctors() };
    std::process::exit(status())
}

/// What the system calls to run a program built for this machine. It runs
/// on the main thread, where a window must be made and driven.
#[cfg(not(target_arch = "wasm32"))]
#[no_mangle]
pub extern "C" fn main(_argc: i32, _argv: *const *const u8) -> i32 {
    std::process::exit(status())
}
