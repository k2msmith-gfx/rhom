//! Builds the runtimes that `rhom build` links a program with.
//!
//! The runtime is this same package without its feature `compiler`, built
//! as a static library (see src/built.rs): once for `wasm32-wasip1` and
//! once for this machine. Both are kept inside the rhom program (`link`).
//! If one cannot be built -- the wasm target is not installed, say -- rhom
//! is built without it, and `rhom build` says so.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const WASM: &str = "wasm32-wasip1";

/// Build the runtime as a static library in `dir`, for `target` or for this machine.
fn runtime(dir: &Path, target: Option<&str>) -> std::io::Result<Output> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let mut command = Command::new(cargo);
    command.args(["rustc", "--lib", "--release", "--no-default-features", "--crate-type", "staticlib", "--target-dir"]).arg(dir);
    if let Some(target) = target {
        command.args(["--target", target]);
    }
    command
        // rustc then says which of the system's libraries the runtime needs.
        .args(["--", "--print", "native-static-libs"])
        .current_dir(std::env::var("CARGO_MANIFEST_DIR").unwrap())
        // What the outer build set for its own compiler does not suit this one.
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_MAKEFLAGS")
        .env_remove("CARGO_FEATURE_COMPILER")
        .output()
}

/// Why a build of the runtime failed, in a line.
fn why(output: &Output) -> String {
    let text = String::from_utf8_lossy(&output.stderr);
    text.lines().rev().find(|l| l.starts_with("error")).unwrap_or("it did not build").replace('\n', " ")
}

fn main() {
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=Cargo.toml");
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=RHOM_NO_WASM_RUNTIME");
    println!("cargo:rerun-if-env-changed=RHOM_NO_NATIVE_RUNTIME");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let none = out.join("no-runtime.a");
    std::fs::write(&none, b"").unwrap();
    let no_wasm = |why: &str| {
        println!("cargo:rustc-env=RHOM_WASM_RUNTIME={}", none.display());
        println!("cargo:rustc-env=RHOM_WASM_LIBC={}", none.display());
        println!("cargo:rustc-env=RHOM_WASM_RUNTIME_MISSING={why}");
    };
    let no_native = |why: &str| {
        println!("cargo:rustc-env=RHOM_NATIVE_RUNTIME={}", none.display());
        println!("cargo:rustc-env=RHOM_NATIVE_LIBS=");
        println!("cargo:rustc-env=RHOM_NATIVE_RUNTIME_MISSING={why}");
    };
    // The build of a runtime runs this script too: it must not start another.
    if std::env::var_os("CARGO_FEATURE_COMPILER").is_none() {
        no_wasm("this is a runtime itself");
        return no_native("this is a runtime itself");
    }

    // For wasm. A directory of its own: the one this build uses is locked while it runs.
    if std::env::var_os("RHOM_NO_WASM_RUNTIME").is_some() {
        no_wasm("RHOM_NO_WASM_RUNTIME was set when rhom was built");
    } else {
        let dir = out.join("wasm-runtime");
        let run = runtime(&dir, Some(WASM));
        let built = dir.join(WASM).join("release").join("librhom_runtime.a");
        // The C library for the target comes with the Rust toolchain, beside its own libraries.
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
        let libc = Command::new(rustc)
            .args(["--print", "target-libdir", "--target", WASM])
            .output()
            .ok()
            .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()).join("self-contained").join("libc.a"))
            .filter(|p| p.is_file());
        match (run, libc) {
            (Ok(output), Some(libc)) if output.status.success() && built.is_file() => {
                println!("cargo:rustc-env=RHOM_WASM_RUNTIME={}", built.display());
                println!("cargo:rustc-env=RHOM_WASM_LIBC={}", libc.display());
                println!("cargo:rustc-env=RHOM_WASM_RUNTIME_MISSING=");
            }
            (Ok(output), None) if output.status.success() => {
                println!("cargo:warning=rhom is built without `rhom build` for wasm: the C library for {WASM} was not found beside the Rust toolchain's libraries");
                no_wasm(&format!("the C library for {WASM} was not found"));
            }
            (Ok(output), _) => {
                let last = why(&output);
                println!("cargo:warning=rhom is built without `rhom build` for wasm: the runtime for {WASM} did not build: {last}");
                println!("cargo:warning=`rustup target add {WASM}` adds the target");
                no_wasm(&format!("the runtime for {WASM} did not build: {last}"));
            }
            (Err(e), _) => {
                println!("cargo:warning=rhom is built without `rhom build` for wasm: cargo could not be run: {e}");
                no_wasm("cargo could not be run for it");
            }
        }
    }

    // For this machine.
    if std::env::var_os("RHOM_NO_NATIVE_RUNTIME").is_some() {
        return no_native("RHOM_NO_NATIVE_RUNTIME was set when rhom was built");
    }
    let dir = out.join("native-runtime");
    let built = dir.join("release").join("librhom_runtime.a");
    match runtime(&dir, None) {
        Ok(output) if output.status.success() && built.is_file() => {
            let text = String::from_utf8_lossy(&output.stderr);
            // A build that had nothing to do does not say it again: the last answer is kept beside the library.
            let kept = dir.join("native-static-libs.txt");
            let libs = match text.lines().find_map(|l| l.split_once("native-static-libs: ").map(|(_, libs)| libs.trim().to_string())) {
                Some(libs) => {
                    let _ = std::fs::write(&kept, &libs);
                    libs
                }
                None => std::fs::read_to_string(&kept).unwrap_or_default(),
            };
            println!("cargo:rustc-env=RHOM_NATIVE_RUNTIME={}", built.display());
            println!("cargo:rustc-env=RHOM_NATIVE_LIBS={libs}");
            println!("cargo:rustc-env=RHOM_NATIVE_RUNTIME_MISSING=");
        }
        Ok(output) => {
            let last = why(&output);
            println!("cargo:warning=rhom is built without `rhom build --native`: the runtime for this machine did not build: {last}");
            no_native(&format!("the runtime did not build: {last}"));
        }
        Err(e) => {
            println!("cargo:warning=rhom is built without `rhom build --native`: cargo could not be run: {e}");
            no_native("cargo could not be run for it");
        }
    }
}
