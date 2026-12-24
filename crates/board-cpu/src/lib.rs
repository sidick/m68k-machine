//! The guest CPU as the bare-metal boards drive it.
//!
//! [`Cpu`] is `m68k-vp` or, with the `m68k-rs` feature, `m68k-rs`. The two types
//! have the same methods, and the boards use nothing else of either, so a
//! board's run loop does not know which it has. (`machine-hosted` has its own,
//! larger seam, chosen at run time: `docs/cpu-core-trait.md`.)
#![no_std]

use machine_core::{MachineBus, CIA_BASE, CUSTOM_END};

pub mod m68k_rs;
pub mod paced;
pub mod vp;

#[cfg(feature = "m68k-rs")]
pub use m68k_rs::{Cpu, Storage};
#[cfg(not(feature = "m68k-rs"))]
pub use vp::{Cpu, Storage};

/// [`MachineBus`] with each core's bus trait on it.
///
/// The boards' counted loops tick it themselves. [`paced::Pace`] gives it a
/// clock instead.
pub struct Bus<'a>(pub MachineBus<'a>, Option<paced::Time>);

impl<'a> Bus<'a> {
    pub fn new(machine: MachineBus<'a>) -> Self {
        Bus(machine, None)
    }

    /// The CIAs and the custom chips, whose places the Amiga fixes, and what is
    /// between them. All that tells the time is there.
    #[inline(always)]
    fn tells_time(address: u32) -> bool {
        (CIA_BASE..CUSTOM_END).contains(&address)
    }

    #[inline(always)]
    fn read<T>(&mut self, address: u32, read: impl FnOnce(&mut MachineBus<'a>) -> T) -> T {
        if Self::tells_time(address) {
            self.catch_up();
        }
        read(&mut self.0)
    }

    #[inline(always)]
    fn write(&mut self, address: u32, write: impl FnOnce(&mut MachineBus<'a>)) {
        if Self::tells_time(address) {
            self.write_timed(write);
        } else {
            write(&mut self.0);
        }
    }

    // Out of line: nearly every access is to memory, and pays for what is
    // inlined around it.
    #[cold]
    #[inline(never)]
    fn write_timed(&mut self, write: impl FnOnce(&mut MachineBus<'a>)) {
        self.catch_up();
        let before = self.0.next_event_deadline_clocks();
        write(&mut self.0);
        if let Some(time) = &mut self.1 {
            time.sooner |= self.0.next_event_deadline_clocks() < before;
        }
    }

    #[cold]
    #[inline(never)]
    fn catch_up(&mut self) {
        if let Some(time) = &mut self.1 {
            time.catch_up(&mut self.0);
        }
    }

    /// The CPU is to stop for a moment: the interrupt level has changed, or the
    /// next event is sooner than it was.
    #[inline(always)]
    fn boundary_request(&mut self) -> bool {
        let sooner = match &mut self.1 {
            Some(time) => core::mem::take(&mut time.sooner),
            None => false,
        };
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
