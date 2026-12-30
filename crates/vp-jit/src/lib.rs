//! What the JITs of `m68k-vp` and `ppc-vp` share (docs/jit-plan.md §5.2): an assembler for the host and memory to
//! run code from. What an op of either core becomes is beside that core's IR.
//!
//! `#![no_std]`, no allocator. The assembler is safe code that fills a slice.

#![cfg_attr(not(test), no_std)]

pub mod a64;
pub mod bare;
#[cfg(all(
    feature = "hosted",
    any(target_arch = "aarch64", target_arch = "x86_64"),
    any(target_os = "macos", target_os = "linux")
))]
pub mod hosted;
pub mod x64;

/// The assembler for the processor that this is built for.
#[cfg(target_arch = "aarch64")]
pub use a64 as host;
#[cfg(target_arch = "x86_64")]
pub use x64 as host;

/// What the host's code is counted in: instructions, or bytes.
#[cfg(not(target_arch = "x86_64"))]
pub type Unit = u32;
#[cfg(target_arch = "x86_64")]
pub type Unit = u8;

/// Memory to run code from. It is written between `open` and `close` and run outside of them.
///
/// # Safety
///
/// `base` is the same address for as long as the object lives, and `len` units from there can be run on the thread that
/// calls `close`, as last written.
pub unsafe trait CodeMemory {
    fn base(&self) -> *const Unit;
    /// In units.
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// All of it, to be written.
    fn open(&mut self) -> &mut [Unit];
    /// Units `from..to` were written, for one. `last`: no more follow, and it is to be run again.
    fn written(&mut self, from: usize, to: usize);
    fn close(&mut self);
}
