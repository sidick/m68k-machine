//! The guest CPU as the bare-metal boards drive it.
//!
//! [`Cpu`] is `m68k-vp` or, with the `m68k-rs` feature, `m68k-rs`. The two types
//! have the same methods, and the boards use nothing else of either, so a
//! board's run loop does not know which it has. (`machine-hosted` has its own,
//! larger seam, chosen at run time: `docs/cpu-core-trait.md`.)
#![no_std]

use machine_core::MachineBus;

pub mod m68k_rs;
pub mod paced;
pub mod vp;

#[cfg(feature = "m68k-rs")]
pub use m68k_rs::{Cpu, Storage};
#[cfg(not(feature = "m68k-rs"))]
pub use vp::{Cpu, Storage};

/// [`MachineBus`] with each core's bus trait on it.
pub struct Bus<'a>(pub MachineBus<'a>);

/// What the hook of `Cpu::run` is told about the instruction just retired.
#[derive(Clone, Copy, Debug)]
pub struct Retired {
    /// Where it was.
    pub ppc: u32,
    /// Where the next one is.
    pub pc: u32,
    /// Guest clocks to advance the machine by.
    pub clocks: u32,
}

/// What `Cpu::run_free` did.
#[derive(Clone, Copy, Debug)]
pub struct Ran {
    pub instructions: u32,
    /// How much of the budget it used.
    pub units: u32,
    pub exit: Exit,
}

/// Why `Cpu::run` or `Cpu::run_free` returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// The budget is used up, or the hook asked for control.
    Continue,
    /// The CPU is in STOP, with no interrupt it may take. The hook does not
    /// run while it is, so the caller has to advance the machine.
    Stopped,
    /// An exception the core leaves to the host: pass it to `Cpu::take`.
    Trap(Trap),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trap {
    Aline,
    Fline,
    Trap(u8),
    Breakpoint,
    Illegal,
}

impl Trap {
    pub fn name(self) -> &'static str {
        match self {
            Trap::Aline => "A-line",
            Trap::Fline => "F-line",
            Trap::Trap(_) => "TRAP",
            Trap::Breakpoint => "BKPT",
            Trap::Illegal => "illegal",
        }
    }
}

#[cfg(test)]
mod tests;
