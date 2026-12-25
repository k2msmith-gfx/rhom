//! `rhom build`: a program as one file that runs without rhom.
//!
//! The program is loaded in an image that keeps the code it compiles
//! (`aot`). That code, every piece of it, becomes one LLVM module here,
//! with what a built program needs beside it: the description of the
//! objects the code refers to (`frozen`), the table their addresses go in,
//! and the entries of the pieces in the order they ran. LLVM compiles the
//! module for the target, and a linker joins the result to the runtime,
//! which was built for the same target when rhom was (build.rs).
//!
//! For wasm the target is `wasm32-wasip1` and the linker `wasm-ld`: the
//! file is a WASI program, which `wasmtime program.wasm` runs, and so does
//! a browser with a WASI layer. For this machine the linker is the system's
//! C compiler, `cc`, and the file is an ordinary program. That one may call
//! C, and so it has the trampolines through which C calls it back.

use crate::aot::For;
use crate::ffi::{self, CSig};
use crate::frozen::Snapshot;
use crate::rtabi;
use inkwell::context::Context;
use inkwell::memory_buffer::MemoryBuffer;
use inkwell::module::Module;
use inkwell::passes::PassBuilderOptions;
use inkwell::module::Linkage;
use inkwell::targets::{CodeModel, FileType, InitializationConfig, RelocMode, Target, TargetMachine, TargetTriple};
use inkwell::values::BasicValueEnum;
use inkwell::{AddressSpace, OptimizationLevel};
use std::path::{Path, PathBuf};
use std::process::Command;

/// What an image has kept of a program, ready to build.
pub struct Built {
    pub snapshot: Snapshot,
    /// LLVM bitcode: every piece of code the image compiled.
    pub modules: Vec<Vec<u8>>,
    /// The symbol of each piece's entry, in the order they ran.
    pub entries: Vec<String>,
    /// The signatures of `Snapshot::callbacks`: trampolines are written for each.
    pub callbacks: Vec<CSig>,
    pub target: For,
}

/// The runtime, built for wasm with rhom itself; empty if that build was
/// not possible (build.rs says why when rhom is built).
const RUNTIME: &[u8] = include_bytes!(env!("RHOM_WASM_RUNTIME"));
/// The C library the runtime needs, which comes with the Rust toolchain that built it.
const LIBC: &[u8] = include_bytes!(env!("RHOM_WASM_LIBC"));
const NO_RUNTIME: &str = env!("RHOM_WASM_RUNTIME_MISSING");
/// The runtime built for this machine, and what the linker must be told for it.
const NATIVE_RUNTIME: &[u8] = include_bytes!(env!("RHOM_NATIVE_RUNTIME"));
const NATIVE_LIBS: &str = env!("RHOM_NATIVE_LIBS");
const NO_NATIVE_RUNTIME: &str = env!("RHOM_NATIVE_RUNTIME_MISSING");

const TRIPLE: &str = "wasm32-wasip1";
/// The space for the stack of a built program. Deep recursion needs it: each
/// call of a Rhom function keeps its frame record and its values there.
const STACK_BYTES: u64 = 8 << 20;

/// The trampolines of a program that may give functions to C: for each
/// signature, `ffi::POOL` functions that each run the callback in a slot
/// of their own (`ffi::Pools`), and the two tables the runtime finds them by.
fn trampolines<'c>(program: &Module<'c>, callbacks: &[CSig]) -> Result<(), String> {
    let ctx = program.get_context();
    let i64t = ctx.i64_type();
    let ptr_t = ctx.ptr_type(AddressSpace::default());
    let count = callbacks.len() * ffi::POOL;
    let room = i64t.array_type(count.max(1) as u32);
    let slots = program.add_global(room, None, "rhom_callback_slots");
    slots.set_initializer(&room.const_zero());
    let run = program.add_function("rhom_callback_run", i64t.fn_type(&[i64t.into(), ptr_t.into(), ptr_t.into()], false), None);
    let mut code = Vec::with_capacity(count);
    for (kind, sig) in callbacks.iter().enumerate() {
        for i in 0..ffi::POOL {
            let at = (kind * ffi::POOL + i) as u64;
            let f = ffi::trampoline_into(
                ctx,
                program,
                &format!("rhom_trampoline_{kind}_{i}"),
                sig,
                |b| {
                    let slot = unsafe { b.build_in_bounds_gep(i64t, slots.as_pointer_value(), &[i64t.const_int(at, false)], "slot") }.map_err(|e| e.to_string())?;
                    Ok(b.build_load(i64t, slot, "callback").map_err(|e| e.to_string())?.into_int_value())
                },
                |_| Ok(run.as_global_value().as_pointer_value()),
            )?;
            f.set_linkage(Linkage::Internal);
            code.push(f.as_global_value().as_pointer_value());
        }
    }
    if code.is_empty() {
        code.push(ptr_t.const_null());
    }
    let table = ptr_t.const_array(&code);
    let global = program.add_global(table.get_type(), None, "rhom_callback_code");
    global.set_initializer(&table);
    global.set_constant(true);
    Ok(())
}

/// Compile what an image kept to an object file's bytes.
fn object(built: &Built) -> Result<Vec<u8>, String> {
    match built.target {
        For::Wasm => Target::initialize_webassembly(&InitializationConfig::default()),
        For::Native => Target::initialize_native(&InitializationConfig::default())?,
    }
    let ctx = Context::create();
    let program = ctx.create_module("program");
    for (i, bitcode) in built.modules.iter().enumerate() {
        let buffer = MemoryBuffer::create_from_memory_range_copy(bitcode, &format!("piece{i}"));
        let piece = Module::parse_bitcode_from_buffer(&buffer, &ctx).map_err(|e| format!("reading compiled code back: {}", e.to_string()))?;
        program.link_in_module(piece).map_err(|e| format!("putting the compiled code together: {}", e.to_string()))?;
    }

    let i64t = ctx.i64_type();
    let ptr_t = ctx.ptr_type(AddressSpace::default());
    fn constant<'c>(program: &Module<'c>, name: &str, value: BasicValueEnum<'c>) {
        let global = program.add_global(value.get_type(), None, name);
        global.set_initializer(&value);
        global.set_constant(true);
    }
    let bytes = built.snapshot.to_bytes();
    let text = ctx.const_string(&bytes, false);
    constant(&program, "rhom_snapshot", text.into());
    constant(&program, "rhom_snapshot_len", i64t.const_int(bytes.len() as u64, false).into());
    let entries = built
        .entries
        .iter()
        .map(|symbol| program.get_function(symbol).map(|f| f.as_global_value().as_pointer_value()).ok_or_else(|| format!("the code of `{symbol}` was not kept")))
        .collect::<Result<Vec<_>, String>>()?;
    let array = ptr_t.const_array(&entries);
    constant(&program, "rhom_entries", array.into());
    constant(&program, "rhom_entries_len", i64t.const_int(entries.len() as u64, false).into());
    // The table: the code declares it with no length, and here it is.
    let room = i64t.array_type(built.snapshot.objects.len().max(1) as u32);
    let table = match program.get_global(rtabi::OBJECTS) {
        Some(declared) => {
            let table = program.add_global(room, None, "rhom_objects_made");
            declared.as_pointer_value().replace_all_uses_with(table.as_pointer_value());
            unsafe { declared.delete() };
            table.set_name(rtabi::OBJECTS);
            table
        }
        None => program.add_global(room, None, rtabi::OBJECTS),
    };
    table.set_initializer(&room.const_zero());

    // A program for this machine runs on any machine of its kind, not only
    // on this one's processor.
    let (triple, cpu, reloc) = match built.target {
        For::Wasm => (TargetTriple::create(TRIPLE), "generic", RelocMode::Default),
        For::Native => {
            trampolines(&program, &built.callbacks)?;
            (TargetMachine::get_default_triple(), if cfg!(target_arch = "x86_64") { "x86-64" } else { "generic" }, RelocMode::PIC)
        }
    };
    let machine = Target::from_triple(&triple)
        .map_err(|e| e.to_string())?
        .create_target_machine(&triple, cpu, "", OptimizationLevel::Default, reloc, CodeModel::Default)
        .ok_or("this LLVM cannot make code for the target")?;
    program.set_triple(&triple);
    program.set_data_layout(&machine.get_target_data().get_data_layout());
    program.verify().map_err(|e| format!("the code put together is invalid: {}", e.to_string()))?;
    program.run_passes("default<O2>", &machine, PassBuilderOptions::create()).map_err(|e| format!("optimising: {}", e.to_string()))?;
    let object = machine.write_to_memory_buffer(&program, FileType::Object).map_err(|e| format!("writing the program's code: {}", e.to_string()))?;
    Ok(object.as_slice().to_vec())
}

/// `wasm-ld`, which links wasm: the one `RHOM_WASM_LD` names, or the one in the path.
fn linker() -> PathBuf {
    std::env::var_os("RHOM_WASM_LD").map_or_else(|| PathBuf::from("wasm-ld"), PathBuf::from)
}

/// A directory for the files that the linker reads, removed when the build ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Scratch, String> {
        let dir = std::env::temp_dir().join(format!("rhom-build-{}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| format!("the directory {} cannot be made: {e}", dir.display()))?;
        Ok(Scratch(dir))
    }

    fn file(&self, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).map_err(|e| format!("{} cannot be written: {e}", path.display()))?;
        Ok(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The C compiler, which links a program for this machine: the one
/// `RHOM_CC` names, or `cc`.
fn cc() -> PathBuf {
    std::env::var_os("RHOM_CC").map_or_else(|| PathBuf::from("cc"), PathBuf::from)
}

/// Build a program for this machine.
fn build_native(built: &Built, out: &Path) -> Result<(), String> {
    let scratch = Scratch::new()?;
    let runtime = match std::env::var_os("RHOM_NATIVE_RUNTIME") {
        Some(path) => PathBuf::from(path),
        None if NATIVE_RUNTIME.is_empty() => {
            return Err(format!("this rhom was built without the runtime for this machine, so it cannot build a program for it ({NO_NATIVE_RUNTIME})\n  hint: build rhom again, and read what the build says about the runtime"));
        }
        None => scratch.file("librhom_runtime.a", NATIVE_RUNTIME)?,
    };
    let program = scratch.file("program.o", &object(built)?)?;
    let cc = cc();
    let mut command = Command::new(&cc);
    command.arg(&program).arg(&runtime).arg("-o").arg(out);
    // What nothing uses is left out: most of the runtime, for a small program.
    command.arg(if cfg!(target_os = "macos") { "-Wl,-dead_strip" } else { "-Wl,--gc-sections" });
    command.args(NATIVE_LIBS.split_whitespace());
    let output = match command.output() {
        Ok(output) => output,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "`{}`, the C compiler that links a program, was not found\n  hint: on a Mac, `xcode-select --install` installs one; rhom's `nix develop` shell has one. `RHOM_CC` can name one that is somewhere else",
                cc.display()
            ));
        }
        Err(e) => return Err(format!("`{}` could not be run: {e}", cc.display())),
    };
    if !output.status.success() {
        return Err(format!("linking the program failed:\n{}", String::from_utf8_lossy(&output.stderr).trim_end()));
    }
    Ok(())
}

/// Build the program an image kept into the file `out`.
pub fn build(built: &Built, out: &Path) -> Result<(), String> {
    if built.target == For::Native {
        return build_native(built, out);
    }
    let scratch = Scratch::new()?;
    // The runtime that was built with rhom, or another, for trying one out.
    let runtime = match std::env::var_os("RHOM_WASM_RUNTIME") {
        Some(path) => PathBuf::from(path),
        None if RUNTIME.is_empty() || LIBC.is_empty() => {
            return Err(format!("this rhom was built without the runtime for wasm, so it cannot build a program ({NO_RUNTIME})\n  hint: add the target with `rustup target add wasm32-wasip1`, then build rhom again"));
        }
        None => scratch.file("librhom_runtime.a", RUNTIME)?,
    };
    let libc = scratch.file("libc.a", LIBC)?;
    let program = scratch.file("program.o", &object(built)?)?;
    let linker = linker();
    let run = Command::new(&linker)
        .arg(&program)
        .arg(&runtime)
        .arg(&libc)
        .arg("-o")
        .arg(out)
        // What nothing uses is left out: most of the runtime, for a small program.
        .arg("--gc-sections")
        // The runtime's debugging tables go; the names of functions stay, for a trap's report.
        .arg("--strip-debug")
        // The stack below the program's data, so that running out of it stops the program rather than spoiling the data.
        .arg("--stack-first")
        .args(["-z", &format!("stack-size={STACK_BYTES}")])
        .output();
    let output = match run {
        Ok(output) => output,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(format!(
                "`{}`, which links a wasm program, was not found\n  hint: it is part of LLVM's lld; rhom's `nix develop` shell has it. `RHOM_WASM_LD` can name one that is somewhere else",
                linker.display()
            ));
        }
        Err(e) => return Err(format!("`{}` could not be run: {e}", linker.display())),
    };
    if !output.status.success() {
        return Err(format!("linking the program failed:\n{}", String::from_utf8_lossy(&output.stderr).trim_end()));
    }
    Ok(())
}
