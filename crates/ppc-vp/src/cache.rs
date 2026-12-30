//! Decoded blocks. As in `m68k-vp` (`interp.rs`): direct-mapped slots over a
//! bump-allocated arena, both borrowed from the caller, and a check for code
//! that was changed without a word.

use core::ops::Range;

use crate::decode::{decode, Insn};
use crate::ir::{ends_block, fuse, lower, IrInstr};
use crate::{Bus, Stop};

/// The most instructions a block has. One can take two places in the arena.
pub(crate) const MAX_INSNS: u32 = 32;
/// The most places a block takes in the arena.
pub const MAX_OPS: usize = 2 * MAX_INSNS as usize;

/// Instructions in an epoch: as many as code that was changed without `icbi`
/// may go on running as it was.
pub const EPOCH: u32 = 1 << 14;

/// In a slot's key, where an address has 0: the block ends before the first
/// instruction that needs the FPRs.
const NO_FLOAT: u64 = 1;

/// Where a decoded block lives in the arena.
#[derive(Clone, Copy, Debug)]
pub struct BlockSlot {
    /// The block's address, with [`NO_FLOAT`] if it is for that, and above it
    /// the epoch in which its source was last known to be unchanged. No epoch is 0, which marks an empty slot.
    key: u64,
    start: u32,
    /// Of what it was decoded from.
    pub(crate) hash: u32,
    /// Places in the arena, and instructions.
    len: u16,
    pub(crate) insns: u16,
}

impl BlockSlot {
    /// No block.
    pub const EMPTY: BlockSlot = BlockSlot {
        key: 0,
        start: 0,
        hash: 0,
        len: 0,
        insns: 0,
    };
}

/// Hash of `insns` instructions at `pc`, or `None` if they are not all there.
/// Each step is a bijection of the hash so far, so a change to a single word
/// always shows.
pub(crate) fn source_hash<B: Bus>(bus: &mut B, pc: u32, insns: u16) -> Option<u32> {
    let mut hash = 0u32;
    for n in 0..u32::from(insns) {
        hash = (hash ^ bus.fetch(pc.wrapping_add(4 * n))?).wrapping_mul(0x9E37_79B1);
        hash ^= hash >> 15;
    }
    Some(hash)
}

/// The decoded blocks, and what became of them.
pub struct BlockCache<'a> {
    slots: &'a mut [BlockSlot],
    ops: &'a mut [IrInstr],
    used: usize,
    /// Counts from 1, in the upper half, and [`NO_FLOAT`]: a slot's key less its
    /// address.
    epoch: u64,
    /// Instructions run in this epoch.
    age: u32,
    /// Instructions in an epoch, or 0 never to look for changed code.
    pub check_every: u32,
    /// Blocks decoded.
    pub decodes: u64,
    /// Times that all were dropped.
    pub flushes: u64,
    /// Blocks found changed without `icbi`.
    pub stale: u64,
}

impl<'a> BlockCache<'a> {
    /// `slots` must be a power of two long, `ops` at least [`MAX_OPS`].
    pub fn new(slots: &'a mut [BlockSlot], ops: &'a mut [IrInstr]) -> Self {
        assert!(
            slots.len().is_power_of_two(),
            "slot count must be a power of two"
        );
        assert!(ops.len() >= MAX_OPS, "op arena smaller than one block");
        slots.fill(BlockSlot::EMPTY);
        BlockCache {
            slots,
            ops,
            used: 0,
            epoch: 1 << 32,
            age: 0,
            check_every: EPOCH,
            decodes: 0,
            flushes: 0,
            stale: 0,
        }
    }

    /// Whether blocks from now on may have instructions on the FPRs. Those that
    /// were decoded for the other case are kept.
    pub(crate) fn set_float(&mut self, float: bool) {
        self.epoch = self.epoch & !NO_FLOAT | if float { 0 } else { NO_FLOAT };
    }

    pub(crate) fn float(&self) -> bool {
        self.epoch & NO_FLOAT == 0
    }

    /// Drops everything.
    pub fn flush(&mut self) {
        if self.used != 0 {
            self.slots.fill(BlockSlot::EMPTY);
            self.used = 0;
            self.flushes += 1;
        }
    }

    /// Drops the block at `pc`, if it is here.
    #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
    pub(crate) fn forget(&mut self, pc: u32) {
        let slot = &mut self.slots[(pc >> 2) as usize & (self.slots.len() - 1)];
        if slot.key as u32 & !3 == pc {
            *slot = BlockSlot::EMPTY;
        }
    }

    /// `n` instructions have run.
    #[inline(always)]
    pub(crate) fn ran(&mut self, n: u32) {
        self.age = self.age.saturating_add(n);
        if self.age >= self.check_every && self.check_every != 0 {
            self.next_epoch();
        }
    }

    #[cold]
    #[inline(never)]
    fn next_epoch(&mut self) {
        self.age = 0;
        self.epoch = match self.epoch.checked_add(1 << 32) {
            Some(epoch) => epoch,
            None => {
                self.flush(); // or slots would seem to be from this epoch
                1 << 32 | self.epoch & NO_FLOAT
            }
        };
    }

    #[inline(always)]
    pub(crate) fn ops(&self, slot: BlockSlot) -> &[IrInstr] {
        &self.ops[slot.start as usize..slot.start as usize + usize::from(slot.len)]
    }

    /// The block at `pc`, or why there is none. None goes on into `stubs`.
    #[inline(always)]
    pub(crate) fn get<B: Bus>(
        &mut self,
        bus: &mut B,
        pc: u32,
        stubs: &Range<u32>,
    ) -> Result<BlockSlot, Stop> {
        let i = (pc >> 2) as usize & (self.slots.len() - 1);
        let slot = self.slots[i];
        if slot.key == self.epoch | u64::from(pc) {
            return Ok(slot);
        }
        self.find(bus, pc, i, stubs)
    }

    #[cold]
    #[inline(never)]
    fn find<B: Bus>(
        &mut self,
        bus: &mut B,
        pc: u32,
        i: usize,
        stubs: &Range<u32>,
    ) -> Result<BlockSlot, Stop> {
        let key = self.epoch | u64::from(pc);
        let slot = &mut self.slots[i];
        if slot.key as u32 == key as u32 && slot.key >> 32 != 0 {
            if source_hash(bus, pc, slot.insns) == Some(slot.hash) {
                slot.key = key;
                return Ok(*slot);
            }
            self.stale += 1;
        }
        self.decode(bus, pc, i, stubs)
    }

    fn decode<B: Bus>(
        &mut self,
        bus: &mut B,
        pc: u32,
        i: usize,
        stubs: &Range<u32>,
    ) -> Result<BlockSlot, Stop> {
        if self.used + MAX_OPS > self.ops.len() {
            self.flush();
        }
        let start = self.used;
        let mut end = start;
        let mut insns = 0;
        // What stops the program at the first instruction only ends the block
        // at a later one.
        let stop = loop {
            if insns == MAX_INSNS {
                break Stop::Limit;
            }
            let at = pc.wrapping_add(4 * insns);
            if stubs.contains(&at) {
                break Stop::Stub;
            }
            let Some(word) = bus.fetch(at) else {
                break Stop::NoMemory;
            };
            let insn = Insn(word);
            let Some(op) = decode(insn) else {
                break Stop::Illegal(insn);
            };
            if !self.float() && insn.needs_float() {
                break Stop::NoFloat;
            }
            let (first, second) = lower(op, insn, at, insns as u8);
            if end == start || !fuse(&mut self.ops[end - 1], &first) {
                self.ops[end] = first;
                end += 1;
            }
            if let Some(second) = second {
                self.ops[end] = second;
                end += 1;
            }
            insns += 1;
            if ends_block(op, insn) {
                break Stop::Limit;
            }
        };
        if insns == 0 {
            return Err(stop);
        }
        // `None` if the code was there a moment ago and is not now.
        let hash = source_hash(bus, pc, insns as u16).ok_or(Stop::NoMemory)?;
        let slot = BlockSlot {
            key: self.epoch | u64::from(pc),
            start: start as u32,
            hash,
            len: (end - start) as u16,
            insns: insns as u16,
        };
        self.used = end;
        self.slots[i] = slot;
        self.decodes += 1;
        Ok(slot)
    }
}
