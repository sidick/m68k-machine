//! The guest CPU as the bare-metal boards drive it.
//!
//! [`Cpu`] is `m68k-vp` or, with the `m68k-rs` feature, `m68k-rs`. The two types
//! have the same methods, and the boards use nothing else of either, so a
//! board's run loop does not know which it has. (`machine-hosted` has its own,
//! larger seam, chosen at run time: `docs/cpu-core-trait.md`.)
//!
//! What else the boards have in common is here too: the run loop's pace ([`paced`]), a PC's
//! interrupt lines ([`pic`]), the picture on the display ([`picture`]), and how their settings are written ([`config`]).
#![no_std]

use machine_core::pace::{tells_time, Pace};
use machine_core::MachineBus;

pub mod config;
pub mod m68k_rs;
pub mod paced;
pub mod pic;
pub mod picture;
pub mod vp;

#[cfg(feature = "m68k-rs")]
pub use m68k_rs::{Cpu, Storage};
#[cfg(not(feature = "m68k-rs"))]
pub use vp::{Cpu, Storage};

/// [`MachineBus`] with each core's bus trait on it.
///
/// The boards' counted loops tick it themselves. [`paced::start`] gives it a
/// clock instead.
pub struct Bus<'a>(pub MachineBus<'a>, Option<Pace>);

impl<'a> Bus<'a> {
    pub fn new(machine: MachineBus<'a>) -> Self {
        Bus(machine, None)
    }

    #[inline(always)]
    fn read<T>(&mut self, address: u32, read: impl FnOnce(&mut MachineBus<'a>) -> T) -> T {
        if tells_time(address) {
            if let Some(pace) = &mut self.1 {
                pace.read(&mut self.0);
            }
        }
        read(&mut self.0)
    }

    #[inline(always)]
    fn write(&mut self, address: u32, write: impl FnOnce(&mut MachineBus<'a>)) {
        if tells_time(address) {
            if let Some(pace) = &mut self.1 {
                return pace.write(&mut self.0, write);
            }
        }
        write(&mut self.0);
    }

    /// The RESET instruction, as either method of [`MachineBus`] does it.
    fn reset(&mut self, reset: impl FnOnce(&mut MachineBus<'a>)) {
        match &mut self.1 {
            Some(pace) => pace.write(&mut self.0, reset),
            None => reset(&mut self.0),
        }
    }

    /// The CPU is to stop for a moment: the interrupt level has changed, or the
    /// next event is sooner than it was.
    #[inline(always)]
    fn boundary_request(&mut self) -> bool {
        let sooner = self.1.as_mut().is_some_and(Pace::take_boundary_request);
        self.0.take_boundary_request() | sooner
    }
}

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
