//! Marks what only the `rhom` program has: the parts of a shared module that
//! need the compiler or the JIT.

/// The items inside are left out of the runtime of a built program.
macro_rules! host {
    ($($item:item)*) => { $(#[cfg(feature = "compiler")] $item)* };
}
