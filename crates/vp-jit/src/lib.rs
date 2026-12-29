//! What the JITs of `m68k-vp` and `ppc-vp` share (docs/jit-plan.md §5.2): an assembler for the host and memory to
//! run code from. What an op of either core becomes is beside that core's IR.
//!
//! `#![no_std]`, no allocator. The assembler is safe code that fills a slice.

#![cfg_attr(not(test), no_std)]

pub mod a64;
#[cfg(all(
    feature = "hosted",
    target_arch = "aarch64",
    any(target_os = "macos", target_os = "linux")
))]
pub mod hosted;

/// Memory to run code from. It is written between `open` and `close` and run outside of them.
///
/// # Safety
///
/// `base` is the same address for as long as the object lives, and `len` words from there can be run on the thread that
/// calls `close`, as the words last written.
pub unsafe trait CodeMemory {
    fn base(&self) -> *const u32;
    /// In words.
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// All of it, to be written.
    fn open(&mut self) -> &mut [u32];
    /// Words `from..to` were written, for one. `last`: no more follow, and it is to be run again.
    fn written(&mut self, from: usize, to: usize);
    fn close(&mut self);
}
