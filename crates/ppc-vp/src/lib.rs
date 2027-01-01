//! `ppc-vp`: a fast 32-bit, big-endian PowerPC (`docs/ppc-vp.md`): [`Ppc`] runs
//! programs in user mode, [`System`] a whole system with its exceptions.
//!
//! It began as `volamos-ppc`, the interpreter of the owner's
//! [volamos](https://github.com/sidick/volamos) (MIT OR Apache-2.0, as here), at
//! `3bd684c`. `decode.rs`, `exec.rs` and `fpu.rs` are that one's, and do
//! whatever has to be exact and is not common. New are `ir.rs` and `cache.rs`,
//! which keep code decoded, `run.rs`, which runs that, and `host.rs`, for the
//! host's floating point. To a caller it behaves as the original does, to the
//! last bit of every register: `tests/fuzz.rs` compares them.
//!
//! `#![no_std]`, no allocator: the block cache's storage is borrowed from the
//! caller ([`BlockCache::new`]), as in `m68k-vp`.
//!
//! # Changed code
//!
//! Code that was changed runs as it was until the program says so with
//! `icbi`, as on a real processor, or until its next check: a block's source is
//! compared the first time it runs in each epoch ([`cache::EPOCH`], or the longer one of native code, feature `jit`). A caller that
//! changes code calls [`Ppc::flush_cache`].
//!
//! # Alignment
//!
//! An address need not be aligned, but for `lwarx` and `stwcx.`, which stop
//! as [`Stop::Alignment`].

#![no_std]

pub mod cache;
mod decode;
mod exec;
mod fpu;
mod host;
mod ir;
#[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
pub mod jit;
mod run;
pub mod system;

use core::ptr::NonNull;

pub use cache::{BlockCache, BlockSlot};
pub use decode::{decode, Insn, Op};
pub use ir::IrInstr;
pub use run::Ppc;
pub use system::{Event, System};

/// `XER[SO]`, summary overflow: set with OV, cleared only by `mtspr` and
/// `mcrxr` (PEM 2.1.5).
pub const XER_SO: u32 = 0x8000_0000;
/// `XER[OV]`, overflow.
pub const XER_OV: u32 = 0x4000_0000;
/// `XER[CA]`, carry.
pub const XER_CA: u32 = 0x2000_0000;
/// How much `dcbz` clears: a cache block of the 603, 604 and 750.
pub const CACHE_BLOCK: u32 = 32;
/// The bits XER has: those three, and the byte count of `lswx` and `stswx`.
/// The others are reserved and read as 0.
pub const XER_MASK: u32 = XER_SO | XER_OV | XER_CA | 0x7F;

/// What is outside the processor: guest memory, big-endian, and the time.
///
/// Memory is read and written in the size the instruction has, at any
/// address, and `None` is for where there is none. (Not a `Result`: there is
/// nothing to say about it that the interpreter doesn't know.)
pub trait Bus {
    /// The instruction word at `addr`, a multiple of 4, or `None` if there is
    /// no memory there.
    fn fetch(&mut self, addr: u32) -> Option<u32>;

    /// Reads a byte.
    fn read8(&mut self, addr: u32) -> Option<u8>;
    /// Reads a halfword.
    fn read16(&mut self, addr: u32) -> Option<u16>;
    /// Reads a word.
    fn read32(&mut self, addr: u32) -> Option<u32>;

    /// Writes a byte.
    fn write8(&mut self, addr: u32, value: u8) -> Option<()>;
    /// Writes a halfword.
    fn write16(&mut self, addr: u32, value: u16) -> Option<()>;
    /// Writes a word.
    fn write32(&mut self, addr: u32, value: u32) -> Option<()>;

    /// `stwcx.` with the reservation still there: stores `new` in the word at `addr`, a multiple of 4. Whether it was stored, and `None` if there is
    /// no memory. `old` is what `lwarx` read.
    ///
    /// This is for a processor that is alone with the memory while it runs. Where another one runs at the same time, it has to be a
    /// compare-and-exchange with `old` (`docs/smp-plan.md` section 5.3).
    fn store_conditional(&mut self, addr: u32, old: u32, new: u32) -> Option<bool> {
        let _ = old;
        self.write32(addr, new).map(|()| true)
    }

    /// The time base, which `mftb` reads the halves of. How fast it counts is
    /// the system's affair (PEM 2.2).
    fn time_base(&mut self) -> u64;

    /// The page with `addr` in it, if it is plain memory: nothing but memory sees what is read or written there. Only native code
    /// asks (`jit`), and then uses it without this bus.
    fn lend_page(&mut self, addr: u32) -> Option<HostPage> {
        let _ = addr;
        None
    }

    /// Which memory map this is. A change takes back every page lent.
    fn map_generation(&self) -> u64 {
        0
    }

    /// Reads a doubleword. May read a part of it and then find that there is no
    /// memory for the rest.
    #[inline]
    fn read64(&mut self, addr: u32) -> Option<u64> {
        let high = self.read32(addr)?;
        Some(u64::from(high) << 32 | u64::from(self.read32(addr.wrapping_add(4))?))
    }
    /// Writes a doubleword, or a part of it if there is no memory for the rest.
    #[inline]
    fn write64(&mut self, addr: u32, value: u64) -> Option<()> {
        self.write32(addr, (value >> 32) as u32)?;
        self.write32(addr.wrapping_add(4), value as u32)
    }
}

/// What [`Bus::lend_page`] lends at a time.
pub const PAGE_SIZE: usize = 4096;

/// A page of guest memory that native code may use without asking the bus.
#[derive(Clone, Copy, Debug)]
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
pub struct HostPage {
    pub(crate) memory: NonNull<u8>,
    pub(crate) writable: bool,
}

impl HostPage {
    /// # Safety
    ///
    /// `memory` has [`PAGE_SIZE`] bytes that may be read, and written if `writable`. That holds, and what is there
    /// is what the bus would find at the page's address, until [`Bus::map_generation`] gives another
    /// number. No bus that a [`Ppc`] is ever run with may give the same number for another map. While it
    /// runs no reference to the memory is live. What else writes to it then does so with volatile or atomic accesses,
    /// or is not of this program.
    #[allow(unsafe_code)]
    pub unsafe fn new(memory: NonNull<u8>, writable: bool) -> Self {
        HostPage { memory, writable }
    }
}

/// The registers a user-mode program has.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
#[repr(C)]
pub struct PpcState {
    /// r0-r31.
    pub gpr: [u32; 32],
    /// f0-f31, as the bits of double-precision numbers.
    pub fpr: [u64; 32],
    /// The floating-point status and control register (PEM 2.1.4).
    pub fpscr: u32,
    /// The condition register: CR0 is the most significant four bits, each
    /// field LT, GT, EQ, SO.
    pub cr: u32,
    /// The integer exception register: see [`XER_MASK`].
    pub xer: u32,
    /// The link register.
    pub lr: u32,
    /// The count register.
    pub ctr: u32,
    /// The address of the next instruction. The processor has no such
    /// register a program can read; its last two bits are taken as 0.
    pub pc: u32,
    /// The address `lwarx` has reserved, for `stwcx.` to store at. To be made
    /// `None` when another task has run, as an operating system does: it may
    /// have written there.
    pub reservation: Option<u32>,
    /// The word `lwarx` found there.
    pub reserved: u32,
    /// The processor version register, which a program can only read. Strictly
    /// a supervisor's, but programs do ask.
    pub pvr: u32,
    /// Whether it is in supervisor mode, where a few more instructions work:
    /// `mfmsr`, and `mfspr` of HID0 and HID1, which are 0. The others are
    /// still [`Stop::Unsupported`].
    pub supervisor: bool,
    /// Whether `mfpvr` is only for a supervisor, as on a processor. [`System`]
    /// sets it.
    pub strict: bool,
}

/// Why [`Ppc::run`] returned. In each case [`PpcState::pc`] is the instruction
/// (or stub) it stopped at, which has not been executed: no register has
/// changed. Memory has only if the instruction stores more than one word and
/// part of it was in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// The instruction limit was reached. Running again goes on.
    Limit,
    /// The program called an address of [`Ppc::set_stubs`].
    Stub,
    /// There is no memory to fetch an instruction from.
    NoMemory,
    /// The instruction loads from or, if `write`, stores to `addr`, and there
    /// is no memory there.
    BadAccess {
        /// Of the word or part of one that failed, for an instruction with
        /// several.
        addr: u32,
        /// Whether it was a store.
        write: bool,
    },
    /// An `lwarx` or `stwcx.` of an address that isn't a multiple of 4.
    Alignment {
        /// The address.
        addr: u32,
    },
    /// A `tw` or `twi` whose condition holds: a program's own check, such as
    /// for a division by 0, or a breakpoint.
    Trap(Insn),
    /// `sc`, a system call.
    SystemCall,
    /// Not an instruction, or a form of one that means nothing: a processor's
    /// illegal instruction exception.
    Illegal(Insn),
    /// A supervisor's instruction in user mode: a processor's privileged
    /// instruction exception.
    Privileged(Op, Insn),
    /// An instruction on the FPRs, which [`Ppc::set_float`] does not allow.
    NoFloat,
    /// An instruction had a floating-point exception that FPSCR enables, and
    /// [`Ppc::float_traps`] is set. Unlike in the other cases it has been
    /// executed, as far as FPSCR lets it be.
    FloatException,
    /// An instruction this interpreter doesn't execute.
    Unsupported(Op, Insn),
}
