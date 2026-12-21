//! One ORC LLJIT for the image. Each top-level form is added as its own module.

use inkwell::module::Module;
use inkwell::targets::{InitializationConfig, Target};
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
        Ok(Jit { jit })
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
        let name = CString::new(symbol).unwrap();
        let mut addr: u64 = 0;
        let err = LLVMOrcLLJITLookup(self.jit, &mut addr, name.as_ptr());
        if !err.is_null() {
            return Err(format!("looking up `{symbol}`: {}", message(err)));
        }
        if addr == 0 {
            return Err(format!("`{symbol}` resolved to a null address"));
        }
        Ok(addr as usize)
    }
}
