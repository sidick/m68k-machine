//! `m68k-vp`: the machine's own 68040-class core -- decoder, small IR,
//! flag-liveness pass, IR interpreter and MMU (docs/cpu-core-proposal.md
//! §4.1-§4.4, milestone C2). Status, coverage and what is still called out
//! to the host: docs/cpu-core-c2.md.
//!
//! `#![no_std]`, no allocator: the block cache's storage is borrowed from
//! the caller ([`BlockCache::new`]), as `machine-core`'s devices do.
//!
//! No decode path panics. An encoding the 68040 does not implement decodes
//! to the exception the real part takes; one this core does not implement
//! *yet* decodes to [`VpExit::Unimplemented`] with the CPU state exactly at
//! that instruction, so a host can execute it some other way and resume.

#![cfg_attr(not(test), no_std)]

pub mod bus;
pub mod cpu;
pub mod decoder;
pub mod fpu;
pub mod interp;
pub mod ir;
pub mod mem;
mod mmu;
pub mod passes;

pub use bus::VpBus;
pub use cpu::{CpuState, VpCpu};
pub use interp::{BlockCache, BlockSlot, VpCore, VpExit, VpRunResult};
pub use ir::IrInstr;
pub use mem::VpMemory;

#[cfg(test)]
mod fuzz;
#[cfg(test)]
mod tests;
