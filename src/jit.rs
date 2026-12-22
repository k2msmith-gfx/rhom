//! One ORC LLJIT for the image. Each top-level form is added as its own module.

use inkwell::module::Module;
use inkwell::passes::PassBuilderOptions;
use inkwell::targets::{CodeModel, InitializationConfig, RelocMode, Target, TargetMachine};
use inkwell::OptimizationLevel;
use llvm_sys::error::{LLVMConsumeError, LLVMErrorRef, LLVMGetErrorMessage};
use llvm_sys::orc2::lljit::{
    LLVMOrcCreateLLJIT, LLVMOrcCreateLLJITBuilder, LLVMOrcLLJITAddLLVMIRModule, LLVMOrcLLJITGetMainJITDylib,
    LLVMOrcLLJITLookup, LLVMOrcLLJITRef,
};
use llvm_sys::orc2::{LLVMOrcCreateNewThreadSafeModule, LLVMOrcDisposeThreadSafeContext, LLVMOrcThreadSafeContextRef};
use std::ffi::{CStr, CString};

/// Lives as long as the image: compiled code is never unloaded yet.
pub struct Jit {
    jit: LLVMOrcLLJITRef,
    /// Describes the host to the optimiser.
    machine: TargetMachine,
}

// LLJIT may be used from several threads: adding a module and looking up a
// symbol take its own locks.
unsafe impl Send for Jit {}
unsafe impl Sync for Jit {}

fn message(err: LLVMErrorRef) -> String {
    unsafe {
        let msg = LLVMGetErrorMessage(err);
        let text = CStr::from_ptr(msg).to_string_lossy().into_owned();
        LLVMConsumeError(err);
        text
    }
}

impl Jit {
    pub fn new() -> Result<Jit, String> {
        Target::initialize_native(&InitializationConfig::default())?;
        let mut jit: LLVMOrcLLJITRef = std::ptr::null_mut();
        let err = unsafe { LLVMOrcCreateLLJIT(&mut jit, LLVMOrcCreateLLJITBuilder()) };
        if !err.is_null() {
            return Err(format!("creating the JIT: {}", message(err)));
        }
        let triple = TargetMachine::get_default_triple();
        let machine = Target::from_triple(&triple)
            .map_err(|e| e.to_string())?
            .create_target_machine(
                &triple,
                &TargetMachine::get_host_cpu_name().to_string(),
                &TargetMachine::get_host_cpu_features().to_string(),
                OptimizationLevel::Default,
                RelocMode::Default,
                CodeModel::Default,
            )
            .ok_or("no target machine for the host")?;
        Ok(Jit { jit, machine })
    }

    /// Optimise a module before it is added. Without this, every local stays in memory
    /// and typed code gains little. The caller must hold the image's lock.
    pub fn optimise(&self, module: &Module) -> Result<(), String> {
        module.run_passes("default<O2>", &self.machine, PassBuilderOptions::create()).map_err(|e| format!("optimising: {}", e.to_string()))
    }

    /// Hand a module to the JIT and return the address of `symbol` in it.
    ///
    /// # Safety
    /// `module` must have been built in the LLVM context that `tsctx` wraps,
    /// and nothing else may still refer to that module. This call consumes
    /// both the module and the caller's reference to `tsctx`.
    pub unsafe fn add(&self, module: Module, tsctx: LLVMOrcThreadSafeContextRef, symbol: &str) -> Result<usize, String> {
        let raw = module.as_mut_ptr();
        std::mem::forget(module);
        let tsm = LLVMOrcCreateNewThreadSafeModule(raw, tsctx);
        LLVMOrcDisposeThreadSafeContext(tsctx);
        let err = LLVMOrcLLJITAddLLVMIRModule(self.jit, LLVMOrcLLJITGetMainJITDylib(self.jit), tsm);
        if !err.is_null() {
            return Err(format!("adding a module to the JIT: {}", message(err)));
        }
        self.lookup(symbol)
    }

    /// The address of a symbol in a module that was added.
    pub fn lookup(&self, symbol: &str) -> Result<usize, String> {
        let name = CString::new(symbol).unwrap();
        let mut addr: u64 = 0;
        let err = unsafe { LLVMOrcLLJITLookup(self.jit, &mut addr, name.as_ptr()) };
        if !err.is_null() {
            return Err(format!("looking up `{symbol}`: {}", message(err)));
        }
        if addr == 0 {
            return Err(format!("`{symbol}` resolved to a null address"));
        }
        Ok(addr as usize)
    }
}
