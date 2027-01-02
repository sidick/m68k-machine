//! The guest CPU as the bare-metal boards drive it.
//!
//! [`Cpu`] is `m68k-vp` or, with the `m68k-rs` feature, `m68k-rs`. The two types
//! have the same methods, and the boards use nothing else of either, so a
//! board's run loop does not know which it has. (`machine-hosted` has its own,
//! larger seam, chosen at run time: `docs/cpu-core-trait.md`.)
//!
//! What else the boards have in common is here too: a PowerPC beside the 68k ([`ppc`]), the run loop's pace ([`paced`]), a PC's
//! interrupt lines ([`pic`]) and its second processor (`second`, and `beside` for the PowerPC there), the picture on the display ([`picture`]), how their settings are written ([`config`]), and
//! the memory that they give the JIT ([`code`]).
#![no_std]

use core::mem::MaybeUninit;

use machine_core::pace::{tells_time, Pace};
use machine_core::MachineBus;

#[cfg(target_arch = "x86_64")]
pub mod apic;
#[cfg(target_arch = "x86_64")]
pub mod beside;
pub mod config;
pub mod m68k_rs;
pub mod paced;
pub mod pic;
pub mod picture;
pub mod ppc;
#[cfg(target_arch = "x86_64")]
pub mod second;
pub mod vp;
pub use vp_jit::bare as code;

#[cfg(feature = "m68k-rs")]
pub use m68k_rs::{Cpu, Storage};
#[cfg(not(feature = "m68k-rs"))]
pub use vp::{Cpu, Storage};

/// [`MachineBus`] with each core's bus trait on it.
///
/// The boards' counted loops tick it themselves. [`paced::start`] gives it a
/// clock instead. Last is what a PowerPC on a processor of its own has of the machine (`beside`).
pub struct Bus<'a>(
    pub MachineBus<'a>,
    Option<Pace>,
    #[cfg_attr(not(target_arch = "x86_64"), allow(dead_code))] Option<&'static ppc_beside::Shared>,
);

impl<'a> Bus<'a> {
    pub fn new(machine: MachineBus<'a>) -> Self {
        Bus(machine, None, None)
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
                pace.write(&mut self.0, write);
                return self.sync_map();
            }
        }
        write(&mut self.0);
        self.sync_map();
    }

    /// The guest may have moved a board or changed the overlay. A PowerPC on a processor of its own has to know.
    #[inline(always)]
    fn sync_map(&mut self) {
        #[cfg(target_arch = "x86_64")]
        if let Some(shared) = self.2 {
            beside::sync_map(shared, &mut self.0);
        }
    }

    /// A PowerPC on a processor of its own stands still from `true` until `false`.
    fn hold_ppc(&mut self, on: bool) {
        #[cfg(target_arch = "x86_64")]
        if self.2.is_some() {
            beside::hold(&mut self.0, on);
        }
        #[cfg(not(target_arch = "x86_64"))]
        let _ = on;
    }

    /// Whether that PowerPC wants the 68k's processor to come to a boundary. This is said once: what it wants is in the link.
    #[inline(always)]
    fn called(&mut self) -> bool {
        #[cfg(target_arch = "x86_64")]
        return self.2.is_some() && second::FIRST.take();
        #[cfg(not(target_arch = "x86_64"))]
        false
    }

    /// The RESET instruction, as either method of [`MachineBus`] does it.
    fn reset(&mut self, reset: impl FnOnce(&mut MachineBus<'a>)) {
        match &mut self.1 {
            Some(pace) => pace.write(&mut self.0, reset),
            None => reset(&mut self.0),
        }
        self.sync_map();
    }

    /// The CPU is to stop for a moment: the interrupt level has changed, or the
    /// next event is sooner than it was.
    #[inline(always)]
    fn boundary_request(&mut self) -> bool {
        let sooner = self.1.as_mut().is_some_and(Pace::take_boundary_request);
        self.0.take_boundary_request() | sooner | self.called()
    }
}

fn fill<T: Copy>(storage: &mut [MaybeUninit<T>], value: T) -> &mut [T] {
    for slot in storage.iter_mut() {
        slot.write(value);
    }
    // SAFETY: every element was just written, and `MaybeUninit<T>` has the
    // layout of `T`.
    unsafe { &mut *(storage as *mut [MaybeUninit<T>] as *mut [T]) }
}

/// What the hook of `Cpu::run` is told about the instruction just retired.
#[derive(Clone, Copy, Debug)]
pub struct Retired {
    /// Where it was. After native code it is where the interpreter's last instruction was.
    pub ppc: u32,
    /// Where the next one is.
    pub pc: u32,
    /// Guest clocks to advance the machine by.
    pub clocks: u32,
    /// How many it was: one, or with a JIT all since the last call.
    pub instructions: u32,
}

/// What the JIT has done since the start.
#[derive(Clone, Copy, Debug, Default)]
pub struct JitReport {
    /// Translated, and thrown away since or not.
    pub blocks: u64,
    /// Instructions in all, and those among them that were native code.
    pub instructions: u64,
    pub native: u64,
    /// With `jit = check`: how often a block was tried out, how many did not do what the interpreter does, and
    /// where the first of those is.
    pub checks: u64,
    pub wrong: u64,
    pub first_wrong: u32,
}

impl core::fmt::Display for JitReport {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let share = self.native * 1000 / self.instructions.max(1);
        write!(
            f,
            "jit: {} blocks, {}.{}% of the instructions were native code",
            self.blocks,
            share / 10,
            share % 10
        )?;
        match (self.checks, self.wrong) {
            (0, _) => Ok(()),
            (n, 0) => write!(f, ", {n} checks and NONE WRONG"),
            (n, wrong) => write!(
                f,
                ", {n} checks and {wrong} BLOCKS WRONG, the first at {:#010x}: left to the interpreter",
                self.first_wrong
            ),
        }
    }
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
