//! The IR interpreter: a block cache keyed by guest PC and a dispatch loop
//! over each block's ops (docs/cpu-core-proposal.md §4.4).
//!
//! Two run modes share one op executor. [`VpCore::run`] retires whole
//! blocks and looks at interrupts between them. [`VpCore::run_hooked`]
//! stops between every two instructions, for hosts that synchronize or
//! compare state there; it uses blocks decoded without the liveness pass,
//! so the CCR is exact at every hook.

use core::sync::atomic::{fence, Ordering::SeqCst};

use crate::bus::VpBus;
use crate::cpu::*;
use crate::fpu;
use crate::ir::*;
use crate::mmu::{access_error, MmuBus};

/// Where a decoded block lives in the op arena. Every block run loads one of
/// these, so its size shows in the speed.
#[derive(Clone, Copy, Debug)]
pub struct BlockSlot {
    /// The block's PC, and above it the epoch in which its source was last
    /// known to be unchanged. No epoch is 0, which marks an empty slot.
    key: u64,
    start: u32,
    len: u16,
    /// Length in bytes and hash of what the block was decoded from. No bytes
    /// means that is not known, and the block is not to outlive its epoch.
    bytes: u16,
    hash: u32,
    /// Physical address of `pc`, and of the second page if the block's one
    /// instruction runs onto it. Only used with translation on.
    phys: u32,
    second: u32,
}

/// No second page: not a page's address.
const NO_PAGE: u32 = 1;

impl BlockSlot {
    pub const EMPTY: BlockSlot = BlockSlot {
        key: 0,
        start: 0,
        len: 0,
        bytes: 0,
        hash: 0,
        phys: 0,
        second: NO_PAGE,
    };
}

/// Instructions in an epoch.
pub const EPOCH: u32 = 1 << 14;

/// Hash of `bytes` of code at `pc`. Each step is a bijection of the hash so
/// far, so a change to a single word always shows.
fn source_hash<B: VpBus>(bus: &mut B, pc: u32, bytes: u16) -> u32 {
    let mut h = 0u32;
    for at in (0..u32::from(bytes)).step_by(2) {
        h = (h ^ bus.fetch16(pc.wrapping_add(at)) as u32).wrapping_mul(0x9E37_79B1);
        h ^= h >> 15;
    }
    h
}

/// Direct-mapped lookup over a bump-allocated op arena, both borrowed from
/// the caller. Exhausting the arena drops everything (§4.7).
///
/// A guest that changes code must say so (CINV, CPUSH), but one that does not
/// often gets away with it on a real 68040, whose 4 KB of cache soon forget
/// the old code. So a block's source is compared the first time it is used in
/// each epoch.
pub struct BlockCache<'a> {
    slots: &'a mut [BlockSlot],
    ops: &'a mut [IrInstr],
    used: usize,
    liveness: bool,
    /// The guest's instruction cache is on. While it is off nothing decoded
    /// is kept: code may change without a flush, and be run at once.
    pub(crate) keep: bool,
    /// Counts from 1, in the upper half: a slot's key less its PC.
    epoch: u64,
    /// Instructions run in this epoch.
    age: u32,
    /// Instructions in an epoch, or 0 never to look for changed code.
    pub check_every: u32,
    pub decodes: u64,
    pub flushes: u64,
    /// Blocks found changed without a flush.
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
            liveness: true,
            keep: false,
            epoch: 1 << 32,
            age: 0,
            check_every: EPOCH,
            decodes: 0,
            flushes: 0,
            stale: 0,
        }
    }

    /// `n` instructions have run. Which epoch it is depends only on how many
    /// have in all, not on how they were split into runs: a recording and its
    /// replay split them differently. (What is cached still does: a run that
    /// stops inside a block has the next one decode the rest of it again.)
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
        let passed = u64::from(self.age / self.check_every);
        self.age %= self.check_every;
        self.epoch = match self.epoch.checked_add(passed << 32) {
            Some(epoch) => epoch,
            None => {
                self.flush(); // or slots would seem to be from this epoch
                1 << 32
            }
        };
    }

    pub fn flush(&mut self) {
        if self.used != 0 {
            self.slots.fill(BlockSlot::EMPTY);
            self.used = 0;
            self.flushes += 1;
        }
    }

    fn set_liveness(&mut self, on: bool) {
        if self.liveness != on {
            self.flush();
            self.liveness = on;
        }
    }

    /// Whether slot `i` holds the block at `pc`, from whatever epoch, and it
    /// is still what memory holds. If so it is good for this epoch.
    fn unchanged<B: VpBus>(&mut self, bus: &mut B, pc: u32, i: usize) -> bool {
        let s = self.slots[i];
        if s.key as u32 != pc || s.key >> 32 == 0 {
            return false;
        }
        if s.key >> 32 != self.epoch >> 32 {
            if s.bytes == 0 {
                return false;
            }
            bus.fetch_begin(pc, true);
            if source_hash(bus, pc, s.bytes) != s.hash {
                self.stale += 1;
                return false;
            }
            self.slots[i].key = self.epoch | u64::from(pc);
        }
        true
    }

    #[inline(always)]
    fn ops(&self, s: BlockSlot) -> &[IrInstr] {
        &self.ops[s.start as usize..s.start as usize + s.len as usize]
    }

    #[inline(always)]
    fn get<B: VpBus>(&mut self, bus: &mut B, pc: u32) -> &[IrInstr] {
        let i = (pc >> 1) as usize & (self.slots.len() - 1);
        let mut s = self.slots[i];
        if s.key != self.epoch | u64::from(pc) {
            s = self.find(bus, pc, i);
        }
        self.ops(s)
    }

    #[cold]
    #[inline(never)]
    fn find<B: VpBus>(&mut self, bus: &mut B, pc: u32, i: usize) -> BlockSlot {
        if self.unchanged(bus, pc, i) {
            self.slots[i]
        } else {
            self.decode(bus, pc, i)
        }
    }

    /// [`Self::get`] with translation on: the block must also still be
    /// where it was in physical memory. `None` means the first instruction
    /// cannot be fetched, with the fault recorded.
    #[inline(always)]
    fn get_mapped<B: VpBus>(&mut self, t: &mut MmuBus<'_, B>, pc: u32) -> Option<&[IrInstr]> {
        let phys = t.code_addr(pc)?;
        let i = (pc >> 1) as usize & (self.slots.len() - 1);
        let mut s = self.slots[i];
        if s.key != self.epoch | u64::from(pc) || s.phys != phys || s.second != NO_PAGE {
            s = self.find_mapped(t, pc, phys, i)?;
        }
        Some(self.ops(s))
    }

    #[cold]
    #[inline(never)]
    fn find_mapped<B: VpBus>(
        &mut self,
        t: &mut MmuBus<'_, B>,
        pc: u32,
        phys: u32,
        i: usize,
    ) -> Option<BlockSlot> {
        let s = self.slots[i];
        let mut found = s.key as u32 == pc && s.key >> 32 != 0 && s.phys == phys;
        if found && s.second != NO_PAGE {
            found = t.code_addr((pc | 0xFFF).wrapping_add(1))? == s.second;
        }
        if found && self.unchanged(t, pc, i) {
            return Some(self.slots[i]);
        }
        let mut s = self.decode(t, pc, i);
        if s.len == 0 {
            return None;
        }
        s.phys = phys;
        s.second = t.second_page().unwrap_or(NO_PAGE);
        if self.keep {
            self.slots[i] = s;
        }
        Some(s)
    }

    fn decode<B: VpBus>(&mut self, bus: &mut B, pc: u32, i: usize) -> BlockSlot {
        if self.used + MAX_OPS > self.ops.len() {
            self.flush();
        }
        // Not kept means one instruction at a time: it may change the next.
        let room = if self.keep { MAX_OPS } else { MAX_EXPANSION };
        let out = &mut self.ops[self.used..self.used + room];
        let mut len = crate::decoder::decode_block(bus, pc, out, self.liveness);
        // What follows RESET has to be fetched before it runs, as a real CPU's prefetch
        // does: the memory the code is in can be gone after it.
        if len != 0 && matches!(self.ops[self.used + len - 1].op, Op::Reset) {
            if len == 1 {
                let out = &mut self.ops[self.used..self.used + 1 + MAX_EXPANSION];
                len = crate::decoder::decode_block(bus, pc, out, self.liveness);
            } else {
                len -= 1; // it starts the next block
            }
        }
        // An instruction found illegal by a later word has only its first in
        // its length.
        let bytes = match self.ops[self.used..self.used + len].last() {
            Some(last) if self.keep && !matches!(last.op, Op::Illegal | Op::Fline) => {
                last.next_pc().wrapping_sub(pc) as u16
            }
            _ => 0,
        };
        let mut hash = 0;
        if bytes != 0 {
            // A block that stopped at a page end left the MMU refusing more.
            bus.fetch_begin(pc, true);
            hash = source_hash(bus, pc, bytes);
        }
        let slot = BlockSlot {
            key: if len != 0 {
                self.epoch | u64::from(pc)
            } else {
                0
            },
            start: self.used as u32,
            len: len as u16,
            bytes,
            hash,
            phys: 0,
            second: NO_PAGE,
        };
        if self.keep {
            self.used += len;
            self.slots[i] = slot;
        }
        self.decodes += 1;
        slot
    }
}

/// Why a run returned. The trap variants leave PC past the opcode and
/// `ppc` on it, with no exception taken: the host decides, and calls
/// [`VpCpu::exception`] (or one of its wrappers) for the hardware
/// behaviour. That is the contract m68k-rs offers, so both cores can sit
/// behind one host loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VpExit {
    BudgetExhausted,
    /// The bus or the hook asked for control.
    BoundaryRequested,
    WatchedPc(u32),
    Stopped,
    Aline,
    Fline,
    Trap(u8),
    Breakpoint(u8),
    Illegal,
}

#[derive(Clone, Copy, Debug)]
pub struct VpRunResult {
    /// Instructions retired; one that surfaced as an exit is not counted.
    pub instructions: u32,
    pub exit: VpExit,
}

pub struct VpCore<'a> {
    /// Borrowed, as some 15 KB is much for the stack that a PC's firmware gives.
    pub cpu: &'a mut VpCpu,
    pub cache: BlockCache<'a>,
    /// Runs hot blocks as native code, if there is one.
    #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
    pub jit: Option<crate::jit::Jit<'a>>,
}

pub(crate) enum Flow {
    Next,
    Jump(u32),
    Exit(VpExit),
}

impl<'a> VpCore<'a> {
    pub fn new(cpu: &'a mut VpCpu, cache: BlockCache<'a>) -> Self {
        VpCore {
            cpu,
            cache,
            #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
            jit: None,
        }
    }

    pub fn flush_cache(&mut self) {
        self.cache.flush();
        #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
        if let Some(jit) = &mut self.jit {
            jit.invalidate();
        }
    }

    /// Run whole blocks until at least `budget` instructions have retired, or as many as [`Self::cost`] makes of it.
    /// `watch` addresses are checked before the block starting there runs.
    pub fn run<B: VpBus>(&mut self, bus: &mut B, budget: u32, watch: &[u32]) -> VpRunResult {
        self.cpu.mmu.see_map(bus.map_generation());
        let mut counted = 0;
        #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
        if let Some(jit) = &mut self.jit {
            jit.begin_run();
        }
        let r = self.run_blocks(bus, budget, watch, &mut counted);
        self.cache.ran(r.instructions - counted);
        #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
        if let Some(jit) = &mut self.jit {
            jit.end_run(r.instructions - counted);
        }
        r
    }

    /// What a [`Self::run`] so far, or the last one, has taken of its budget: its `n` instructions, but with a JIT those of
    /// the interpreter count for several.
    #[inline(always)]
    pub fn cost(&self, n: u32) -> u32 {
        #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
        if let Some(jit) = &self.jit {
            return jit.cost(n);
        }
        n
    }

    #[inline(always)]
    fn run_blocks<B: VpBus>(
        &mut self,
        bus: &mut B,
        budget: u32,
        watch: &[u32],
        counted: &mut u32,
    ) -> VpRunResult {
        self.cache.set_liveness(true);
        let mut n = 0u32;
        loop {
            // Tracing needs instruction boundaries.
            if self.cpu.sys & (SR_T1 | SR_T0) != 0 && self.cost(n) < budget {
                let r = self.run_hooked(bus, 1, |_, _| true);
                *counted += r.instructions;
                self.cache.set_liveness(true);
                n += r.instructions;
                match r.exit {
                    VpExit::BudgetExhausted if self.cost(n) < budget => continue,
                    exit => {
                        return VpRunResult {
                            instructions: n,
                            exit,
                        }
                    }
                }
            }
            if let Some(exit) = self.boundary(bus) {
                return VpRunResult {
                    instructions: n,
                    exit,
                };
            }
            let pc = self.cpu.pc;
            if !watch.is_empty() && watch.contains(&pc) {
                return VpRunResult {
                    instructions: n,
                    exit: VpExit::WatchedPc(pc),
                };
            }
            if self.cost(n) >= budget {
                return VpRunResult {
                    instructions: n,
                    exit: VpExit::BudgetExhausted,
                };
            }
            if pc & 1 != 0 {
                self.address_error(bus);
                n += 1;
                continue;
            }
            #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
            if self.jit.is_some() && self.cache.keep && watch.is_empty() {
                if let Some(run) = self.run_native(bus, budget - self.cost(n), false) {
                    n += run.instructions;
                    if let Some(exit) = run.exit {
                        return VpRunResult {
                            instructions: n,
                            exit,
                        };
                    }
                    // From a called instruction that ended in an exception.
                    if bus.take_boundary_request() {
                        return VpRunResult {
                            instructions: n,
                            exit: VpExit::BoundaryRequested,
                        };
                    }
                    continue;
                }
            }
            if self.cpu.mmu.on {
                let exit = self.run_mapped_block(bus, &mut n);
                if exit == Some(VpExit::Stopped) && self.cpu.irq_serviceable() {
                    continue; // never really stopped
                }
                if let Some(exit) = exit {
                    return VpRunResult {
                        instructions: n,
                        exit,
                    };
                }
                if bus.take_boundary_request() {
                    return VpRunResult {
                        instructions: n,
                        exit: VpExit::BoundaryRequested,
                    };
                }
                continue;
            }
            let block = self.cache.get(bus, pc);
            let cpu = &mut self.cpu.state;
            let mut exit = None;
            let mut last = &block[0];
            let mut next = None;
            for instr in block {
                last = instr;
                match exec(cpu, bus, instr) {
                    Flow::Next => n += instr.retire as u32,
                    Flow::Jump(pc) => {
                        n += 1;
                        next = Some(pc);
                        break;
                    }
                    Flow::Exit(e) => {
                        exit = Some(e);
                        break;
                    }
                }
            }
            cpu.ppc = last.pc;
            match exit {
                None => cpu.pc = next.unwrap_or(last.next_pc()),
                Some(e) => {
                    n += settle_exit(cpu, last, e);
                    if e == VpExit::Stopped && cpu.irq_serviceable() {
                        continue; // never really stopped
                    }
                    return VpRunResult {
                        instructions: n,
                        exit: e,
                    };
                }
            }
            if bus.take_boundary_request() {
                return VpRunResult {
                    instructions: n,
                    exit: VpExit::BoundaryRequested,
                };
            }
        }
    }

    /// One block with translation on. A refused access undoes its
    /// instruction and enters the access error handler, which counts as
    /// one instruction, as every other exception does.
    fn run_mapped_block<B: VpBus>(&mut self, bus: &mut B, n: &mut u32) -> Option<VpExit> {
        let VpCpu { state: cpu, mmu } = &mut self.cpu;
        let sup = cpu.supervisor();
        mmu.begin_instruction(sup, cpu.pc, cpu.r[15]);
        let mut t = MmuBus { bus, mmu };
        let mut undo = Undo::new(cpu);
        let Some(block) = self.cache.get_mapped(&mut t, cpu.pc) else {
            cpu.ppc = cpu.pc;
            access_error(cpu, &mut t);
            *n += 1;
            return None;
        };
        let mut last = &block[0];
        for instr in block {
            last = instr;
            let flow = exec(cpu, &mut t, instr);
            if t.mmu.fault.is_some() {
                undo.restore(cpu);
                cpu.ppc = instr.pc;
                access_error(cpu, &mut t);
                *n += 1;
                return None;
            }
            match flow {
                Flow::Next => {
                    if instr.retire {
                        *n += 1;
                        t.mmu.retired();
                        undo = Undo::new(cpu);
                        // Only an instruction that ends the block changes S.
                        t.mmu.begin_instruction(sup, instr.next_pc(), cpu.r[15]);
                    }
                }
                Flow::Jump(pc) => {
                    *n += 1;
                    t.mmu.retired();
                    cpu.ppc = instr.pc;
                    cpu.pc = pc;
                    return None;
                }
                Flow::Exit(e) => {
                    t.mmu.retired();
                    cpu.ppc = instr.pc;
                    *n += settle_exit(cpu, instr, e);
                    return Some(e);
                }
            }
        }
        cpu.ppc = last.pc;
        cpu.pc = last.next_pc();
        None
    }

    /// Run up to `budget` instructions, calling `hook` after each one with
    /// PC, `ppc` and the SR exact. The hook returns false to stop. It is
    /// not called for STOP, for surfaced traps or for interrupt entry. A
    /// STOP whose new mask admits an interrupt already presented takes it
    /// and carries on rather than returning.
    pub fn run_hooked<B: VpBus, F>(&mut self, bus: &mut B, budget: u32, hook: F) -> VpRunResult
    where
        F: FnMut(&mut VpCpu, &mut B) -> bool,
    {
        let mut counted = 0;
        let r = self.run_instructions(bus, budget, hook, &mut counted);
        self.cache.ran(r.instructions - counted);
        #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
        if let Some(jit) = &mut self.jit {
            jit.end_hooked_run(r.instructions);
        }
        r
    }

    #[inline(always)]
    fn run_instructions<B: VpBus, F>(
        &mut self,
        bus: &mut B,
        budget: u32,
        mut hook: F,
        counted: &mut u32,
    ) -> VpRunResult
    where
        F: FnMut(&mut VpCpu, &mut B) -> bool,
    {
        self.cache.set_liveness(false);
        let mut n = 0u32;
        loop {
            self.cache.ran(n - *counted);
            *counted = n;
            if let Some(exit) = self.boundary(bus) {
                return VpRunResult {
                    instructions: n,
                    exit,
                };
            }
            if n >= budget {
                return VpRunResult {
                    instructions: n,
                    exit: VpExit::BudgetExhausted,
                };
            }
            if self.cpu.pc & 1 != 0 {
                self.address_error(bus);
                n += 1;
                if !hook(self.cpu, bus) || bus.take_boundary_request() {
                    return VpRunResult {
                        instructions: n,
                        exit: VpExit::BoundaryRequested,
                    };
                }
                continue;
            }
            let cpu = &mut self.cpu;
            let on = cpu.mmu.on;
            let mut undo = if on { Undo::new(cpu) } else { Undo::NONE };
            let block = if on {
                let (sup, pc, sp) = (cpu.supervisor(), cpu.pc, cpu.r[15]);
                // The hook has the bus as well.
                cpu.mmu.see_map(bus.map_generation());
                cpu.mmu.begin_instruction(sup, pc, sp);
                let mut t = MmuBus {
                    bus,
                    mmu: &mut cpu.mmu,
                };
                match self.cache.get_mapped(&mut t, cpu.state.pc) {
                    Some(block) => block,
                    None => {
                        cpu.state.ppc = cpu.state.pc;
                        access_error(&mut cpu.state, &mut t);
                        n += 1;
                        if !hook(cpu, bus) || bus.take_boundary_request() {
                            return VpRunResult {
                                instructions: n,
                                exit: VpExit::BoundaryRequested,
                            };
                        }
                        continue;
                    }
                }
            } else {
                self.cache.get(bus, cpu.pc)
            };
            // A stop asked for on RESET, which waits for the instruction after it.
            let mut owed = false;
            for instr in block {
                let trace = cpu.sys & (SR_T1 | SR_T0);
                cpu.took_exception = false;
                let flow = if on {
                    let mut t = MmuBus {
                        bus,
                        mmu: &mut cpu.mmu,
                    };
                    let flow = exec(&mut cpu.state, &mut t, instr);
                    if t.mmu.fault.is_some() {
                        undo.restore(&mut cpu.state);
                        cpu.state.ppc = instr.pc;
                        access_error(&mut cpu.state, &mut t);
                        Flow::Jump(cpu.state.pc)
                    } else {
                        if instr.retire || matches!(flow, Flow::Exit(_)) {
                            t.mmu.retired();
                        }
                        flow
                    }
                } else {
                    exec(&mut cpu.state, bus, instr)
                };
                let (next, jumped) = match flow {
                    Flow::Next if !instr.retire => continue,
                    Flow::Next => (instr.next_pc(), false),
                    Flow::Jump(pc) => (pc, true),
                    Flow::Exit(VpExit::Stopped) if trace != 0 => {
                        // The trace exception ends the stopped state.
                        cpu.stopped = false;
                        (instr.next_pc(), false)
                    }
                    Flow::Exit(e) => {
                        cpu.ppc = instr.pc;
                        n += settle_exit(cpu, instr, e);
                        if e == VpExit::Stopped && cpu.irq_serviceable() {
                            break; // never really stopped
                        }
                        return VpRunResult {
                            instructions: n,
                            exit: e,
                        };
                    }
                };
                cpu.ppc = instr.pc;
                cpu.pc = next;
                n += 1;
                if trace != 0
                    && !cpu.took_exception
                    && (trace & SR_T1 != 0 || syncs(&instr.op, jumped))
                {
                    cpu.exception(bus, VEC_TRACE, next, Some(instr.pc));
                }
                let go = hook(cpu, bus);
                if bus.take_boundary_request() || !go || owed {
                    if !matches!(instr.op, Op::Reset) {
                        return VpRunResult {
                            instructions: n,
                            exit: VpExit::BoundaryRequested,
                        };
                    }
                    owed = true;
                }
                if cpu.pc != instr.next_pc()
                    || cpu.irq_serviceable()
                    || cpu.flush_pending
                    || cpu.mmu_pending
                {
                    break;
                }
                if on {
                    undo = Undo::new(cpu);
                    cpu.mmu.see_map(bus.map_generation());
                    let (sup, pc, sp) = (cpu.supervisor(), cpu.pc, cpu.r[15]);
                    cpu.mmu.begin_instruction(sup, pc, sp);
                }
                // After RESET the CPU has the next instruction already, and memory may not.
                if n >= budget && !matches!(instr.op, Op::Reset) {
                    return VpRunResult {
                        instructions: n,
                        exit: VpExit::BudgetExhausted,
                    };
                }
            }
            if owed {
                return VpRunResult {
                    instructions: n,
                    exit: VpExit::BoundaryRequested,
                };
            }
        }
    }

    /// A change of flow went to an odd address. As in m68k-rs, the frame's
    /// PC is that address and its extra long the same with bit 0 clear.
    #[cold]
    #[inline(never)]
    fn address_error<B: VpBus>(&mut self, bus: &mut B) {
        let pc = self.cpu.pc;
        self.cpu.ppc = pc;
        self.cpu.exception(bus, VEC_ADDRESS, pc, Some(pc & !1));
        if self.cpu.pc & 1 != 0 {
            // The handler's address is odd too: a double bus fault.
            self.cpu.halt();
        }
    }

    /// Work due between blocks: a pending code flush, then interrupts.
    #[inline(always)]
    pub(crate) fn boundary<B: VpBus>(&mut self, bus: &mut B) -> Option<VpExit> {
        loop {
            if self.cpu.halted {
                if !bus.resets_when_halted() {
                    return Some(VpExit::Stopped);
                }
                self.cpu.reset(bus);
            }
            self.cpu.sync_mmu();
            if self.cpu.flush_pending {
                self.cpu.flush_pending = false;
                self.flush_cache();
                self.cache.keep = self.cpu.cacr & CACR_IE != 0;
            }
            if self.cpu.irq_level != 0 && self.cpu.irq_serviceable() && !self.cpu.restarting() {
                self.cpu.service_irq(bus);
                if self.cpu.halted {
                    continue;
                }
            }
            break;
        }
        if self.cpu.stopped {
            if self.cpu.supervisor() {
                return Some(VpExit::Stopped);
            }
            // STOP loaded a user-mode SR: a privilege violation on it.
            self.cpu.stopped = false;
            let pc = self.cpu.pc.wrapping_sub(4);
            self.cpu.exception(bus, VEC_PRIVILEGE, pc, None);
        }
        None
    }
}

/// What a refused access puts back: everything an instruction can change
/// before its last memory access.
pub(crate) struct Undo {
    r: [u32; 16],
    ccr: u8,
    sys: u16,
}

impl Undo {
    const NONE: Undo = Undo {
        r: [0; 16],
        ccr: 0,
        sys: 0,
    };

    #[inline(always)]
    pub(crate) fn new(cpu: &CpuState) -> Self {
        let mut r = [0; 16];
        r.copy_from_slice(&cpu.r[..16]);
        Undo {
            r,
            ccr: cpu.ccr,
            sys: cpu.sys,
        }
    }

    #[cold]
    pub(crate) fn restore(&self, cpu: &mut CpuState) {
        // The active stack pointer lives in `r`, so its bank needs nothing.
        cpu.r[..16].copy_from_slice(&self.r);
        cpu.ccr = self.ccr;
        cpu.sys = self.sys;
    }
}

/// Put PC where each exit's contract says. Returns how many instructions
/// the exit itself retired: STOP completes, surfaced traps do not.
pub(crate) fn settle_exit(cpu: &mut CpuState, instr: &IrInstr, exit: VpExit) -> u32 {
    match exit {
        VpExit::Stopped => {
            cpu.pc = instr.next_pc();
            1
        }
        _ => {
            cpu.pc = instr.pc.wrapping_add(2);
            0
        }
    }
}

/// Whether T0 traces this instruction: changes of flow, plus the 68040's
/// pipeline-synchronizing instructions (M68040UM 8.2.6).
/// FMOVEM includes the control registers, however many.
fn syncs(op: &Op, jumped: bool) -> bool {
    jumped && !matches!(op, Op::Trapcc { .. })
        || matches!(
            op,
            Op::Nop
                | Op::MoveToSr { .. }
                | Op::LogicSr { .. }
                | Op::Movec { .. }
                | Op::MoveUsp { to_usp: true, .. }
                | Op::Cas { .. }
                | Op::Cas2 { .. }
                | Op::Un { op: UnOp::Tas, .. }
                | Op::Pflush
                | Op::Ptest { .. }
                | Op::CacheOp { .. }
                | Op::Stop { .. }
                | Op::Moves { .. }
                | Op::Fp(
                    FpOp::Movem { .. }
                        | FpOp::Ctl { .. }
                        | FpOp::Dbcc { .. }
                        | FpOp::Save { .. }
                        | FpOp::Restore { .. }
                )
        )
}

macro_rules! r {
    ($cpu:expr, $i:expr) => {
        $cpu.r[$i as usize & (REGS - 1)]
    };
}

#[inline(always)]
fn read<B: VpBus>(bus: &mut B, addr: u32, size: Size) -> u32 {
    match size {
        Size::B => bus.read8(addr) as u32,
        Size::W => bus.read16(addr) as u32,
        Size::L => bus.read32(addr),
    }
}

#[inline(always)]
fn write<B: VpBus>(bus: &mut B, addr: u32, v: u32, size: Size) {
    match size {
        Size::B => bus.write8(addr, v as u8),
        Size::W => bus.write16(addr, v as u16),
        Size::L => bus.write32(addr, v),
    }
}

#[inline(always)]
fn sext(v: u32, size: Size) -> u32 {
    match size {
        Size::B => v as i8 as u32,
        Size::W => v as i16 as u32,
        Size::L => v,
    }
}

#[inline(always)]
fn index(cpu: &CpuState, idx: Reg, sc: u8) -> u32 {
    let v = r!(cpu, idx);
    let v = if sc & 4 != 0 { v } else { v as i16 as u32 };
    v << (sc & 3)
}

/// Address of a memory operand, applying `(An)+` / `-(An)`.
#[inline(always)]
pub(crate) fn addr(cpu: &mut CpuState, ea: Ea) -> u32 {
    match ea {
        Ea::Ind(n) => r!(cpu, n),
        Ea::Post(n, step) => {
            let a = r!(cpu, n);
            r!(cpu, n) = a.wrapping_add(step as u32);
            a
        }
        Ea::Pre(n, step) => {
            let a = r!(cpu, n).wrapping_sub(step as u32);
            r!(cpu, n) = a;
            a
        }
        Ea::Disp(n, d) => r!(cpu, n).wrapping_add(d as u32),
        Ea::Abs(a) => a,
        Ea::Idx {
            base,
            idx,
            sc,
            disp,
        } => r!(cpu, base)
            .wrapping_add(index(cpu, idx, sc))
            .wrapping_add(disp as u32),
        // The decoder routes registers and immediates elsewhere.
        Ea::Reg(_) | Ea::Imm(_) => {
            debug_assert!(false, "address of a non-memory operand");
            0
        }
    }
}

/// Operand value, in the low bits; bits above `size` are unspecified for
/// registers.
#[inline(always)]
pub(crate) fn value<B: VpBus>(cpu: &mut CpuState, bus: &mut B, ea: Ea, size: Size) -> u32 {
    match ea {
        Ea::Reg(n) => r!(cpu, n),
        Ea::Imm(v) => v,
        _ => {
            let a = addr(cpu, ea);
            read(bus, a, size)
        }
    }
}

#[inline(always)]
pub(crate) fn set_reg(cpu: &mut CpuState, n: Reg, v: u32, size: Size) {
    let m = size.mask();
    let slot = &mut r!(cpu, n);
    *slot = *slot & !m | v & m;
}

/// Write a result to a register or memory operand not read beforehand.
#[inline(always)]
pub(crate) fn store<B: VpBus>(cpu: &mut CpuState, bus: &mut B, ea: Ea, v: u32, size: Size) {
    if let Ea::Reg(n) = ea {
        set_reg(cpu, n, v, size);
    } else {
        let a = addr(cpu, ea);
        write(bus, a, v, size);
    }
}

/// Read-modify-write of an operand whose address is formed once.
#[inline(always)]
fn modify<B: VpBus>(
    cpu: &mut CpuState,
    bus: &mut B,
    ea: Ea,
    size: Size,
    f: impl FnOnce(&mut CpuState, u32) -> u32,
) {
    if let Ea::Reg(n) = ea {
        let v = f(cpu, r!(cpu, n));
        set_reg(cpu, n, v, size);
    } else {
        let a = addr(cpu, ea);
        let old = read(bus, a, size);
        bus.note_operand(a, size.bytes(), old as u64);
        let v = f(cpu, old);
        write(bus, a, v, size);
    }
}

#[inline(always)]
fn put_flags(cpu: &mut CpuState, f: u8, wanted: u8) {
    cpu.ccr = cpu.ccr & !wanted | f & wanted;
}

/// N and Z of a `size` value, V and C clear.
#[inline(always)]
fn nz(v: u32, size: Size) -> u8 {
    let t = v << size.shift();
    ((t >> 31) as u8) << 3 | ((t == 0) as u8) << 2
}

#[inline(always)]
fn flags(n: bool, z: bool, v: bool, c: bool) -> u8 {
    (n as u8) << 3 | (z as u8) << 2 | (v as u8) << 1 | c as u8
}

/// `b op a` in 68k operand order: `a` is the destination.
#[inline(always)]
fn alu(cpu: &mut CpuState, op: AluOp, a: u32, b: u32, size: Size, fl: u8) -> u32 {
    let logic = match op {
        AluOp::Add | AluOp::Sub | AluOp::Cmp => {
            if fl == 0 {
                return if op == AluOp::Add {
                    a.wrapping_add(b)
                } else {
                    a.wrapping_sub(b)
                };
            }
            // At the top of the word, host carry and sign are the guest's.
            let sh = size.shift();
            let (a, b) = (a << sh, b << sh);
            let (r, c, v) = if op == AluOp::Add {
                let (r, c) = a.overflowing_add(b);
                (r, c, (a ^ r) & (b ^ r))
            } else {
                let (r, c) = a.overflowing_sub(b);
                (r, c, (a ^ b) & (a ^ r))
            };
            let f = flags(r >> 31 != 0, r == 0, v >> 31 != 0, c) | (c as u8) << 4;
            put_flags(cpu, f, fl);
            return r >> sh;
        }
        AluOp::And => a & b,
        AluOp::Or => a | b,
        AluOp::Eor => a ^ b,
    };
    if fl != 0 {
        put_flags(cpu, nz(logic, size), fl);
    }
    logic
}

/// ADDX/SUBX/NEGX: X takes part, and Z is only ever cleared.
fn addx(cpu: &mut CpuState, sub: bool, a: u32, b: u32, size: Size, fl: u8) -> u32 {
    let m = size.mask() as u64;
    let x = (cpu.ccr >> 4 & 1) as u64;
    let (a, b) = (a as u64 & m, b as u64 & m);
    let wide = if sub {
        a.wrapping_sub(b).wrapping_sub(x)
    } else {
        a + b + x
    };
    let r = (wide & m) as u32;
    let c = wide & !m != 0;
    let (a, b) = (a as u32, b as u32);
    let v = if sub {
        (a ^ b) & (a ^ r)
    } else {
        (a ^ r) & (b ^ r)
    };
    let top = size.bits() - 1;
    let z = r == 0 && cpu.ccr & F_Z != 0;
    let f = flags(r >> top & 1 != 0, z, v >> top & 1 != 0, c) | (c as u8) << 4;
    put_flags(cpu, f, fl);
    r
}

/// ABCD/SBCD/NBCD. N and V are undefined; N follows the result and V is
/// left clear.
fn bcd(cpu: &mut CpuState, sub: bool, a: u32, b: u32, fl: u8) -> u32 {
    let x = (cpu.ccr >> 4 & 1) as i32;
    let (a, b) = (a as i32 & 0xFF, b as i32 & 0xFF);
    let (r, c) = if sub {
        let whole = a - b - x;
        let mut r = whole;
        if (a & 15) - (b & 15) - x < 0 {
            r -= 6;
        }
        let c = r < 0;
        if whole < 0 {
            r -= 0x60;
        }
        (r, c)
    } else {
        let mut r = a + b + x;
        if (a & 15) + (b & 15) + x > 9 {
            r += 6;
        }
        let c = r > 0x9F;
        if c {
            r += 0x60;
        }
        (r, c)
    };
    let r = r as u32 & 0xFF;
    let f = flags(r & 0x80 != 0, r == 0 && cpu.ccr & F_Z != 0, false, c) | (c as u8) << 4;
    put_flags(cpu, f, fl);
    r
}

fn shift(cpu: &mut CpuState, kind: ShKind, left: bool, v: u32, n: u32, size: Size, fl: u8) -> u32 {
    let bits = size.bits();
    let v = v & size.mask();
    let old_x = cpu.ccr & F_X;
    let wide = v as u64;
    let (r, c, overflow) = match kind {
        _ if n == 0 => (v, kind == ShKind::RotX && old_x != 0, false),
        ShKind::Arith | ShKind::Logic if left => {
            let w = if n > 32 { 0 } else { wide << n };
            let overflow = kind == ShKind::Arith && {
                // Any of the bits that pass through the sign position
                // differing from the original sign.
                let s = ((v << size.shift()) as i32) >> size.shift();
                if n >= bits {
                    v != 0
                } else {
                    !matches!(s >> (bits - 1 - n), 0 | -1)
                }
            };
            (w as u32, w >> bits & 1 != 0, overflow)
        }
        ShKind::Logic => {
            let w = if n > 32 { 0 } else { wide << 1 >> n };
            ((w >> 1) as u32, w & 1 != 0, false)
        }
        ShKind::Arith => {
            let s = sext(v, size) as i32 as i64;
            let w = (s << 1) >> n.min(40);
            ((w >> 1) as u32, w & 1 != 0, false)
        }
        ShKind::Rot => {
            let k = n % bits;
            let k = if left { k } else { (bits - k) % bits };
            let r = ((wide << k) | (wide << k >> bits)) as u32 & size.mask();
            (
                r,
                if left {
                    r & 1 != 0
                } else {
                    r >> (bits - 1) & 1 != 0
                },
                false,
            )
        }
        ShKind::RotX => {
            // Rotate a (bits + 1)-wide value with X on top.
            let w = bits + 1;
            let k = n % w;
            let k = if left { k } else { (w - k) % w };
            let whole = wide | ((old_x != 0) as u64) << bits;
            let r = (whole << k) as u128 | (whole as u128) << k >> w;
            (r as u32, r >> bits & 1 != 0, false)
        }
    };
    let r = r & size.mask();
    if fl != 0 {
        let mut f = nz(r, size) | (overflow as u8) << 1 | c as u8;
        let mut wanted = fl;
        if n == 0 {
            wanted &= !F_X;
        } else {
            f |= (c as u8) << 4;
        }
        put_flags(cpu, f, wanted);
    }
    r
}

#[inline(always)]
fn cond(ccr: u8, cc: u8) -> bool {
    // One 32-entry truth table per condition, indexed by XNZVC.
    const fn table(cc: u8) -> u32 {
        let mut t = 0u32;
        let mut f = 0u32;
        while f < 32 {
            let (n, z, v, c) = (f >> 3 & 1, f >> 2 & 1, f >> 1 & 1, f & 1);
            let base = match cc >> 1 {
                0 => 1,
                1 => (c | z) ^ 1,
                2 => c ^ 1,
                3 => z ^ 1,
                4 => v ^ 1,
                5 => n ^ 1,
                6 => n ^ v ^ 1,
                _ => (z | (n ^ v)) ^ 1,
            };
            t |= (base ^ (cc as u32 & 1)) << f;
            f += 1;
        }
        t
    }
    const TABLES: [u32; 16] = {
        let mut t = [0; 16];
        let mut i = 0;
        while i < 16 {
            t[i] = table(i as u8);
            i += 1;
        }
        t
    };
    TABLES[cc as usize & 15] >> (ccr & 31) & 1 != 0
}

fn div_w(cpu: &mut CpuState, signed: bool, dst: Reg, d: u32, fl: u8) -> bool {
    let n = r!(cpu, dst);
    if d as u16 == 0 {
        cpu.ccr &= !F_C; // the one flag a zero divide defines
        return false;
    }
    let (q, rem, fits) = if signed {
        let (n, d) = (n as i32 as i64, d as i16 as i64);
        let q = n / d;
        (q as u32, (n % d) as u32, q == q as i16 as i64)
    } else {
        let d = d & 0xFFFF;
        (n / d, n % d, n / d <= 0xFFFF)
    };
    finish_div(cpu, q, fits, Size::W, fl);
    if fits {
        r!(cpu, dst) = rem << 16 | q & 0xFFFF;
    }
    true
}

/// Quotient flags. On overflow only V (set) and C (clear) are defined and
/// the destination keeps its value.
fn finish_div(cpu: &mut CpuState, q: u32, fits: bool, size: Size, fl: u8) {
    if fits {
        put_flags(cpu, nz(q, size), fl);
    } else {
        put_flags(cpu, F_V, fl & (F_V | F_C));
    }
}

fn div_l(cpu: &mut CpuState, d: u32, ext: u16, fl: u8) -> bool {
    if d == 0 {
        cpu.ccr &= !F_C;
        return false;
    }
    let (dq, dr) = ((ext >> 12 & 7) as u8, (ext & 7) as u8);
    let (signed, wide) = (ext & 0x800 != 0, ext & 0x400 != 0);
    let lo = r!(cpu, dq);
    let (q, rem, fits) = if signed {
        let n = if wide {
            ((r!(cpu, dr) as u64) << 32 | lo as u64) as i64
        } else {
            lo as i32 as i64
        };
        let d = d as i32 as i64;
        // i64::MIN / -1 overflows the host's division too.
        let q = n.wrapping_div(d);
        let fits = q == q as i32 as i64 && !(n == i64::MIN && d == -1);
        (q as u32, n.wrapping_rem(d) as u32, fits)
    } else {
        let n = if wide {
            (r!(cpu, dr) as u64) << 32 | lo as u64
        } else {
            lo as u64
        };
        let q = n / d as u64;
        (q as u32, (n % d as u64) as u32, q <= u32::MAX as u64)
    };
    finish_div(cpu, q, fits, Size::L, fl);
    if fits {
        r!(cpu, dr) = rem;
        r!(cpu, dq) = q;
    }
    true
}

fn mul_l(cpu: &mut CpuState, s: u32, ext: u16, fl: u8) {
    let (dl, dh) = ((ext >> 12 & 7) as u8, (ext & 7) as u8);
    let d = r!(cpu, dl);
    let signed = ext & 0x800 != 0;
    let p = if signed {
        (s as i32 as i64 * d as i32 as i64) as u64
    } else {
        s as u64 * d as u64
    };
    let f = if ext & 0x400 != 0 {
        r!(cpu, dh) = (p >> 32) as u32;
        flags(p >> 63 != 0, p == 0, false, false)
    } else {
        let v = if signed {
            p as i64 != p as i32 as i64
        } else {
            p >> 32 != 0
        };
        nz(p as u32, Size::L) | (v as u8) << 1
    };
    r!(cpu, dl) = p as u32;
    put_flags(cpu, f, fl);
}

fn bitfield<B: VpBus>(cpu: &mut CpuState, bus: &mut B, op: BfOp, ea: Ea, ext: u16, fl: u8) {
    let reg = (ext >> 12 & 7) as u8;
    let offset = if ext & 0x800 != 0 {
        r!(cpu, ext >> 6 & 7)
    } else {
        (ext >> 6 & 31) as u32
    };
    let width = if ext & 0x20 != 0 {
        r!(cpu, ext & 7)
    } else {
        ext as u32
    };
    let width = (width.wrapping_sub(1) & 31) + 1;
    let ones = u32::MAX >> (32 - width);

    // Bring the field to the bottom, whatever holds it.
    let (base, nbytes, whole, down) = if let Ea::Reg(n) = ea {
        let v = r!(cpu, n).rotate_left(offset & 31);
        (n as u32, 0, v as u64, 32 - width)
    } else {
        let a = addr(cpu, ea).wrapping_add(((offset as i32) >> 3) as u32);
        let bit = offset & 7;
        let nbytes = (bit + width).div_ceil(8);
        let whole = match nbytes {
            1 => bus.read8(a) as u64,
            2 => bus.read16(a) as u64,
            3 => (bus.read16(a) as u64) << 8 | bus.read8(a.wrapping_add(2)) as u64,
            4 => bus.read32(a) as u64,
            _ => (bus.read32(a) as u64) << 8 | bus.read8(a.wrapping_add(4)) as u64,
        };
        bus.note_operand(a, nbytes, whole);
        (a, nbytes, whole, nbytes * 8 - bit - width)
    };
    let field = (whole >> down) as u32 & ones;
    let shown = if op == BfOp::Ins {
        r!(cpu, reg) & ones
    } else {
        field
    };
    let f = flags(shown >> (width - 1) & 1 != 0, shown == 0, false, false);
    put_flags(cpu, f, fl);
    let new = match op {
        BfOp::Tst => return,
        BfOp::ExtU => return r!(cpu, reg) = field,
        BfOp::ExtS => {
            let sh = 32 - width;
            r!(cpu, reg) = (((field << sh) as i32) >> sh) as u32;
            return;
        }
        BfOp::Ffo => {
            let lead = (field << (32 - width)).leading_zeros().min(width);
            r!(cpu, reg) = offset.wrapping_add(lead);
            return;
        }
        BfOp::Chg => !field & ones,
        BfOp::Clr => 0,
        BfOp::Set => ones,
        BfOp::Ins => shown,
    };
    let whole = whole & !((ones as u64) << down) | (new as u64) << down;
    match nbytes {
        0 => r!(cpu, base) = (whole as u32).rotate_right(offset & 31),
        1 => bus.write8(base, whole as u8),
        2 => bus.write16(base, whole as u16),
        4 => bus.write32(base, whole as u32),
        _ => bus.write_odd(base, nbytes, whole),
    }
}

fn movem_store<B: VpBus>(cpu: &mut CpuState, bus: &mut B, mask: u16, size: Size, ea: Ea) {
    let step = size.bytes();
    let mut m = mask;
    if let Ea::Pre(an, _) = ea {
        // Reversed mask, A7 downwards. An itself is stored as its initial
        // value less one operand (68020 and later).
        let mut a = r!(cpu, an);
        let own = a.wrapping_sub(step);
        while m != 0 {
            let n = 15 - m.trailing_zeros() as u8;
            m &= m - 1;
            a = a.wrapping_sub(step);
            let v = if n == an { own } else { r!(cpu, n) };
            write(bus, a, v, size);
        }
        r!(cpu, an) = a;
        return;
    }
    let mut a = addr(cpu, ea);
    while m != 0 {
        let n = m.trailing_zeros();
        m &= m - 1;
        write(bus, a, r!(cpu, n), size);
        a = a.wrapping_add(step);
    }
}

fn movem_load<B: VpBus>(cpu: &mut CpuState, bus: &mut B, mask: u16, size: Size, ea: Ea) {
    let step = size.bytes();
    let (post, mut a) = match ea {
        Ea::Post(an, _) => (Some(an), r!(cpu, an)),
        _ => (None, addr(cpu, ea)),
    };
    let mut m = mask;
    while m != 0 {
        let n = m.trailing_zeros();
        m &= m - 1;
        r!(cpu, n) = sext(read(bus, a, size), size);
        a = a.wrapping_add(step);
    }
    if let Some(an) = post {
        r!(cpu, an) = a;
    }
}

fn rte<B: VpBus>(cpu: &mut CpuState, bus: &mut B, instr: &IrInstr) -> Flow {
    loop {
        let sp = cpu.r[15];
        let format = bus.read16(sp.wrapping_add(6)) >> 12;
        let sr = bus.read16(sp);
        let pc = bus.read32(sp.wrapping_add(2));
        let mut absorbed = None;
        let size = match format {
            0 | 1 => 8,
            2 | 3 => 12,
            7 => {
                // An access error. The instruction was undone when it was
                // taken, so returning restarts it, but a refused write
                // whose WB3S.V the handler cleared must not happen again.
                let status = bus.read16(sp.wrapping_add(0x0C));
                if status & 0x0500 == 0x0400 && bus.read16(sp.wrapping_add(0x0E)) & 0x80 == 0 {
                    absorbed = Some(bus.read32(sp.wrapping_add(0x18)));
                }
                60
            }
            _ => return raise(cpu, bus, VEC_FORMAT, instr.pc, None),
        };
        if bus.faulted() {
            // Before the SR, which could switch and so change a stack
            // pointer that undoing the instruction does not restore.
            return Flow::Jump(pc);
        }
        cpu.r[15] = sp.wrapping_add(size);
        cpu.set_sr(sr);
        if format != 1 {
            bus.restart(cpu.supervisor(), pc, cpu.r[15], format == 7, absorbed);
            return Flow::Jump(pc);
        }
        bus.set_supervisor(cpu.supervisor());
        // A throwaway frame: carry on with the one on the stack it named.
    }
}

#[cold]
pub(crate) fn raise<B: VpBus>(
    cpu: &mut CpuState,
    bus: &mut B,
    vec: u8,
    pc: u32,
    instr: Option<u32>,
) -> Flow {
    cpu.exception(bus, vec, pc, instr);
    Flow::Jump(cpu.pc)
}

/// Raise a privilege violation unless in supervisor state.
macro_rules! privileged {
    ($cpu:expr, $bus:expr, $i:expr) => {
        if !$cpu.supervisor() {
            return raise($cpu, $bus, VEC_PRIVILEGE, $i.pc, None);
        }
    };
}

#[inline(always)]
pub(crate) fn exec<B: VpBus>(cpu: &mut CpuState, bus: &mut B, i: &IrInstr) -> Flow {
    match i.op {
        // It waits until all that came before is done (M68000PRM).
        Op::Nop => {
            if bus.beside_another() {
                fence(SeqCst);
            }
        }
        Op::EaMem {
            dst,
            base,
            idx,
            sc,
            post,
            bd,
            od,
        } => {
            let x = index(cpu, idx, sc);
            let (pre_x, post_x) = if post { (0, x) } else { (x, 0) };
            let at = r!(cpu, base).wrapping_add(bd as u32).wrapping_add(pre_x);
            r!(cpu, dst) = bus.read32(at).wrapping_add(post_x).wrapping_add(od as u32);
        }
        Op::LoadTmp { src, size } => r!(cpu, R_TMP_VAL) = value(cpu, bus, src, size),
        Op::MovImm { dst, imm, fl } => {
            r!(cpu, dst) = imm;
            put_flags(cpu, nz(imm, Size::L), fl);
        }
        Op::MovRR { dst, src, size, fl } => {
            let v = r!(cpu, src);
            set_reg(cpu, dst, v, size);
            put_flags(cpu, nz(v, size), fl);
        }
        Op::Load { dst, src, size, fl } => {
            let v = value(cpu, bus, src, size);
            set_reg(cpu, dst, v, size);
            put_flags(cpu, nz(v, size), fl);
        }
        Op::Store { src, dst, size, fl } => {
            let v = r!(cpu, src);
            let a = addr(cpu, dst);
            write(bus, a, v, size);
            put_flags(cpu, nz(v, size), fl);
        }
        Op::MovMM { src, dst, size, fl } => {
            let v = if let Ea::Imm(v) = src {
                v
            } else {
                let from = addr(cpu, src);
                let v = read(bus, from, size);
                // They may overlap.
                bus.note_operand(from, size.bytes(), v as u64);
                v
            };
            let a = addr(cpu, dst);
            write(bus, a, v, size);
            put_flags(cpu, nz(v, size), fl);
        }
        Op::MoveA { dst, src, size } => {
            let v = value(cpu, bus, src, size);
            r!(cpu, dst) = sext(v, size);
        }
        Op::Lea { dst, ea } => r!(cpu, dst) = addr(cpu, ea),
        Op::Pea { ea } => {
            let a = addr(cpu, ea);
            cpu.push32(bus, a);
        }
        Op::AluRR {
            op,
            dst,
            src,
            size,
            fl,
        } => {
            let v = alu(cpu, op, r!(cpu, dst), r!(cpu, src), size, fl);
            if op != AluOp::Cmp {
                set_reg(cpu, dst, v, size);
            }
        }
        Op::AluRI {
            op,
            dst,
            imm,
            size,
            fl,
        } => {
            let v = alu(cpu, op, r!(cpu, dst), imm, size, fl);
            if op != AluOp::Cmp {
                set_reg(cpu, dst, v, size);
            }
        }
        Op::AluRM {
            op,
            dst,
            src,
            size,
            fl,
        } => {
            let b = value(cpu, bus, src, size);
            let v = alu(cpu, op, r!(cpu, dst), b, size, fl);
            if op != AluOp::Cmp {
                set_reg(cpu, dst, v, size);
            }
        }
        Op::AluM {
            op,
            src,
            dst,
            size,
            fl,
        } => {
            let b = value(cpu, bus, src, size);
            let a = addr(cpu, dst);
            let old = read(bus, a, size);
            bus.note_operand(a, size.bytes(), old as u64);
            let v = alu(cpu, op, old, b, size, fl);
            if op != AluOp::Cmp {
                write(bus, a, v, size);
            }
        }
        Op::AluA {
            op,
            dst,
            src,
            size,
            fl,
        } => {
            let b = value(cpu, bus, src, size);
            let v = alu(cpu, op, r!(cpu, dst), sext(b, size), Size::L, fl);
            if op != AluOp::Cmp {
                r!(cpu, dst) = v;
            }
        }
        Op::CmpM { ay, ax, size, fl } => {
            let b = value(cpu, bus, ay, size);
            let a = value(cpu, bus, ax, size);
            alu(cpu, AluOp::Cmp, a, b, size, fl);
        }
        Op::X {
            op,
            src,
            dst,
            size,
            fl,
        } => {
            let b = value(cpu, bus, src, size);
            modify(cpu, bus, dst, size, |cpu, a| match op {
                XOp::AddX => addx(cpu, false, a, b, size, fl),
                XOp::SubX => addx(cpu, true, a, b, size, fl),
                XOp::Abcd => bcd(cpu, false, a, b, fl),
                XOp::Sbcd => bcd(cpu, true, a, b, fl),
            });
        }
        Op::Un {
            op: UnOp::Tst,
            dst,
            size,
            fl,
        } => {
            let v = value(cpu, bus, dst, size);
            put_flags(cpu, nz(v, size), fl);
        }
        Op::Un {
            op: UnOp::Clr,
            dst,
            size,
            fl,
        } => {
            store(cpu, bus, dst, 0, size);
            put_flags(cpu, F_Z, fl);
        }
        Op::Un {
            op: UnOp::Tas,
            dst,
            fl,
            ..
        } if !matches!(dst, Ea::Reg(_)) => {
            let a = addr(cpu, dst);
            bus.lock();
            let old = bus.tas(a).unwrap_or_else(|| {
                bus.stand_alone(true);
                let old = bus.read8(a);
                bus.note_operand(a, 1, old as u64);
                bus.write8(a, old | 0x80);
                bus.stand_alone(false);
                old
            });
            put_flags(cpu, nz(old as u32, Size::B), fl);
        }
        Op::Un { op, dst, size, fl } => modify(cpu, bus, dst, size, |cpu, a| match op {
            UnOp::Neg => alu(cpu, AluOp::Sub, 0, a, size, fl),
            UnOp::NegX => addx(cpu, true, 0, a, size, fl),
            UnOp::Nbcd => bcd(cpu, true, 0, a, fl),
            UnOp::Tas => {
                put_flags(cpu, nz(a, Size::B), fl);
                a | 0x80
            }
            _ => {
                put_flags(cpu, nz(!a, size), fl);
                !a
            }
        }),
        Op::Ext { dst, from, to, fl } => {
            let v = sext(r!(cpu, dst), from);
            set_reg(cpu, dst, v, to);
            put_flags(cpu, nz(v, to), fl);
        }
        Op::Swap { dst, fl } => {
            let v = r!(cpu, dst).rotate_left(16);
            r!(cpu, dst) = v;
            put_flags(cpu, nz(v, Size::L), fl);
        }
        Op::Exg { a, b } => {
            let t = r!(cpu, a);
            r!(cpu, a) = r!(cpu, b);
            r!(cpu, b) = t;
        }
        Op::MulW {
            signed,
            dst,
            src,
            fl,
        } => {
            let b = value(cpu, bus, src, Size::W);
            let a = r!(cpu, dst);
            let v = if signed {
                (a as i16 as i32 * b as i16 as i32) as u32
            } else {
                (a & 0xFFFF) * (b & 0xFFFF)
            };
            r!(cpu, dst) = v;
            put_flags(cpu, nz(v, Size::L), fl);
        }
        Op::DivW {
            signed,
            dst,
            src,
            fl,
        } => {
            let d = value(cpu, bus, src, Size::W);
            if !div_w(cpu, signed, dst, d, fl) {
                return raise(cpu, bus, VEC_ZERO_DIVIDE, i.next_pc(), Some(i.pc));
            }
        }
        Op::MulL { src, ext, fl } => {
            let s = value(cpu, bus, src, Size::L);
            mul_l(cpu, s, ext, fl);
        }
        Op::DivL { src, ext, fl } => {
            let d = value(cpu, bus, src, Size::L);
            if !div_l(cpu, d, ext, fl) {
                return raise(cpu, bus, VEC_ZERO_DIVIDE, i.next_pc(), Some(i.pc));
            }
        }
        Op::ShiftI {
            kind,
            left,
            dst,
            count,
            size,
            fl,
        } => {
            let v = shift(cpu, kind, left, r!(cpu, dst), count as u32, size, fl);
            set_reg(cpu, dst, v, size);
        }
        Op::ShiftR {
            kind,
            left,
            dst,
            count,
            size,
            fl,
        } => {
            let n = r!(cpu, count) & 63;
            let v = shift(cpu, kind, left, r!(cpu, dst), n, size, fl);
            set_reg(cpu, dst, v, size);
        }
        Op::ShiftM {
            kind,
            left,
            dst,
            fl,
        } => modify(cpu, bus, dst, Size::W, |cpu, a| {
            shift(cpu, kind, left, a, 1, Size::W, fl)
        }),
        Op::Bit { op, dst, num, fl } => {
            let n = value(cpu, bus, num, Size::B);
            let (n, size) = if matches!(dst, Ea::Reg(_)) {
                (n & 31, Size::L)
            } else {
                (n & 7, Size::B)
            };
            let test = |cpu: &mut CpuState, a: u32| put_flags(cpu, ((!a >> n & 1) as u8) << 2, fl);
            if op == BitOp::Tst {
                let a = value(cpu, bus, dst, size);
                test(cpu, a);
            } else {
                modify(cpu, bus, dst, size, |cpu, a| {
                    test(cpu, a);
                    match op {
                        BitOp::Chg => a ^ 1 << n,
                        BitOp::Clr => a & !(1 << n),
                        _ => a | 1 << n,
                    }
                });
            }
        }
        Op::Bf { op, ea, ext, fl } => bitfield(cpu, bus, op, ea, ext, fl),
        Op::Scc { cond: cc, dst } => {
            let v = if cond(cpu.ccr, cc) { 0xFF } else { 0 };
            store(cpu, bus, dst, v, Size::B);
        }
        Op::MovemStore { mask, size, ea } => movem_store(cpu, bus, mask, size, ea),
        Op::MovemLoad { mask, size, ea } => movem_load(cpu, bus, mask, size, ea),
        Op::Movep {
            reg,
            an,
            disp,
            size,
            to_mem,
        } => {
            let a = r!(cpu, an).wrapping_add(disp as u32);
            let n = size.bytes();
            let mut v = if to_mem {
                r!(cpu, reg) << size.shift()
            } else {
                0
            };
            for k in 0..n {
                let at = a.wrapping_add(k * 2);
                if to_mem {
                    bus.write8(at, (v >> 24) as u8);
                    v <<= 8;
                } else {
                    v = v << 8 | bus.read8(at) as u32;
                }
            }
            if !to_mem {
                set_reg(cpu, reg, v, size);
            }
        }
        Op::Move16 { src, dst } => {
            let s = addr(cpu, src) & !15;
            let same = matches!((src, dst), (Ea::Post(a, _), Ea::Post(b, _)) if a == b);
            let d = if same { s } else { addr(cpu, dst) & !15 };
            let mut line = [0u32; 4];
            for (k, w) in line.iter_mut().enumerate() {
                *w = bus.read32(s + 4 * k as u32);
            }
            for (k, w) in line.iter().enumerate() {
                bus.write32(d + 4 * k as u32, *w);
            }
        }
        Op::Cas {
            size,
            ea,
            dc,
            du,
            fl,
        } => {
            let a = addr(cpu, ea);
            bus.lock();
            let (want, new) = (r!(cpu, dc), r!(cpu, du));
            // One that is not aligned can lie in two pages, and the host may have no such operation.
            let done = if a & (size.bytes() - 1) == 0 {
                bus.cas(a, size.bytes(), want & size.mask(), new & size.mask())
            } else {
                None
            };
            let old = done.unwrap_or_else(|| {
                bus.stand_alone(true);
                read(bus, a, size)
            });
            let same = (old ^ want) & size.mask() == 0;
            alu(cpu, AluOp::Cmp, old, want, size, fl);
            if done.is_none() {
                // A locked cycle ends with a write even if they differ (M68000PRM, CAS).
                write(bus, a, if same { new } else { old }, size);
                bus.stand_alone(false);
            }
            if !same {
                set_reg(cpu, dc, old, size);
            }
        }
        Op::Cas2 {
            size,
            an,
            dc,
            du,
            fl,
        } => {
            let at = an.map(|n| r!(cpu, n));
            let want = dc.map(|n| r!(cpu, n));
            bus.lock();
            bus.stand_alone(true);
            let old = at.map(|a| read(bus, a, size));
            let differs = |n: usize| (old[n] ^ want[n]) & size.mask() != 0;
            // The flags come from the first pair that differs.
            let n = !differs(0) as usize;
            alu(cpu, AluOp::Cmp, old[n], want[n], size, fl);
            if differs(n) {
                write(bus, at[0], old[0], size);
                // In this order, which shows if they are the same register.
                set_reg(cpu, dc[0], old[0], size);
                set_reg(cpu, dc[1], old[1], size);
            } else {
                write(bus, at[0], r!(cpu, du[0]), size);
                write(bus, at[1], r!(cpu, du[1]), size);
            }
            bus.stand_alone(false);
        }
        Op::Cmp2 {
            size,
            ea,
            reg,
            trap,
            fl,
        } => {
            let a = addr(cpu, ea);
            let mut lo = read(bus, a, size);
            let mut hi = read(bus, a.wrapping_add(size.bytes()), size);
            let mut v = r!(cpu, reg);
            // An address register compares whole against sign-extended
            // bounds; a data register at the operand size.
            let sh = if reg >= 8 {
                (lo, hi) = (sext(lo, size), sext(hi, size));
                0
            } else {
                size.shift()
            };
            (lo, hi, v) = (lo << sh, hi << sh, v << sh);
            // Distance from the lower bound, modulo the operand width, is
            // the same test for signed and unsigned ranges.
            let out = v.wrapping_sub(lo) > hi.wrapping_sub(lo);
            put_flags(cpu, flags(false, v == lo || v == hi, false, out), fl);
            if trap && out {
                return raise(cpu, bus, VEC_CHK, i.next_pc(), Some(i.pc));
            }
        }
        Op::Chk { size, src, reg } => {
            let bound = sext(value(cpu, bus, src, size), size) as i32;
            let v = sext(r!(cpu, reg), size) as i32;
            // N is undefined unless the trap is taken; clear it then too.
            put_flags(cpu, if v < 0 { F_N } else { 0 }, F_N);
            if v < 0 || v > bound {
                return raise(cpu, bus, VEC_CHK, i.next_pc(), Some(i.pc));
            }
        }
        Op::Pack { src, dst, adj } => {
            let v = value(cpu, bus, src, Size::W).wrapping_add(adj as u32);
            store(cpu, bus, dst, v >> 4 & 0xF0 | v & 0x0F, Size::B);
        }
        Op::Unpk { src, dst, adj } => {
            let v = value(cpu, bus, src, Size::B);
            let v = ((v & 0xF0) << 4 | v & 0x0F).wrapping_add(adj as u32);
            store(cpu, bus, dst, v, Size::W);
        }
        Op::Link { reg, disp } => {
            // LINK A7 stores the already decremented pointer.
            let sp = cpu.r[15].wrapping_sub(4);
            cpu.r[15] = sp;
            bus.write32(sp, r!(cpu, reg));
            r!(cpu, reg) = sp;
            cpu.r[15] = sp.wrapping_add(disp as u32);
        }
        Op::Unlk { reg } => {
            let a = r!(cpu, reg);
            let v = bus.read32(a);
            cpu.r[15] = a.wrapping_add(4);
            r!(cpu, reg) = v;
        }
        Op::MoveFromCcr { dst } => store(cpu, bus, dst, cpu.ccr as u32, Size::W),
        Op::MoveToCcr { src } => cpu.ccr = value(cpu, bus, src, Size::W) as u8 & F_ALL,
        Op::LogicCcr { op, imm } => {
            cpu.ccr = match op {
                AluOp::And => cpu.ccr & imm,
                AluOp::Or => cpu.ccr | imm,
                _ => cpu.ccr ^ imm,
            } & F_ALL;
        }

        Op::Bcc { cond: cc, target } => {
            if cond(cpu.ccr, cc) {
                return Flow::Jump(target);
            }
        }
        Op::Bra { target } => return Flow::Jump(target),
        Op::Dbcc {
            cond: cc,
            reg,
            target,
        } => {
            if !cond(cpu.ccr, cc) {
                let n = (r!(cpu, reg) as u16).wrapping_sub(1);
                set_reg(cpu, reg, n as u32, Size::W);
                if n != 0xFFFF {
                    return Flow::Jump(target);
                }
            }
        }
        Op::Bsr { target } => {
            cpu.push32(bus, i.next_pc());
            return Flow::Jump(target);
        }
        Op::Jmp { ea } => return Flow::Jump(addr(cpu, ea)),
        Op::Jsr { ea } => {
            let a = addr(cpu, ea);
            cpu.push32(bus, i.next_pc());
            return Flow::Jump(a);
        }
        Op::Rts => return Flow::Jump(cpu.pull32(bus)),
        Op::Rtd { disp } => {
            let pc = cpu.pull32(bus);
            cpu.r[15] = cpu.r[15].wrapping_add(disp as u32);
            return Flow::Jump(pc);
        }
        Op::Rtr => {
            let sp = cpu.r[15];
            cpu.ccr = bus.read16(sp) as u8 & F_ALL;
            let pc = bus.read32(sp.wrapping_add(2));
            cpu.r[15] = sp.wrapping_add(6);
            return Flow::Jump(pc);
        }
        Op::Rte => {
            privileged!(cpu, bus, i);
            return rte(cpu, bus, i);
        }
        Op::Trapcc { cond: cc } => {
            if cond(cpu.ccr, cc) {
                return raise(cpu, bus, VEC_TRAPV, i.next_pc(), Some(i.pc));
            }
        }
        Op::Trap { n } => return Flow::Exit(VpExit::Trap(n)),
        Op::Bkpt { n } => return Flow::Exit(VpExit::Breakpoint(n)),
        Op::Illegal => return Flow::Exit(VpExit::Illegal),
        Op::Aline => return Flow::Exit(VpExit::Aline),
        Op::Fline => return Flow::Exit(VpExit::Fline),
        Op::Fp(op) => return fpu::exec::exec(cpu, bus, i, op),
        Op::Privileged => privileged!(cpu, bus, i),
        Op::MoveFromSr { dst } => {
            privileged!(cpu, bus, i);
            let v = cpu.sr() as u32;
            store(cpu, bus, dst, v, Size::W);
        }
        Op::MoveToSr { src } => {
            privileged!(cpu, bus, i);
            let v = value(cpu, bus, src, Size::W);
            cpu.set_sr(v as u16);
        }
        Op::LogicSr { op, imm } => {
            privileged!(cpu, bus, i);
            let sr = cpu.sr();
            cpu.set_sr(match op {
                AluOp::And => sr & imm,
                AluOp::Or => sr | imm,
                _ => sr ^ imm,
            });
        }
        Op::MoveUsp { an, to_usp } => {
            privileged!(cpu, bus, i);
            if to_usp {
                cpu.usp = r!(cpu, an);
            } else {
                r!(cpu, an) = cpu.usp;
            }
        }
        Op::Movec { ext, to_ctl } => {
            privileged!(cpu, bus, i);
            let (reg, ctl) = (ext >> 12, ext & 0xFFF);
            let own = cpu.read_control(ctl);
            let Some(v) = own.or_else(|| bus.read_control(ctl)) else {
                return Flow::Exit(VpExit::Illegal);
            };
            if to_ctl && own.is_none() {
                bus.write_control(ctl, r!(cpu, reg));
            } else if to_ctl {
                cpu.write_control(ctl, r!(cpu, reg));
                // Turning the caches off or on is a point where software
                // may have changed code underneath us.
                cpu.flush_pending |= ctl == 0x002;
            } else {
                r!(cpu, reg) = v;
            }
        }
        Op::Reset => {
            privileged!(cpu, bus, i);
            bus.reset_devices();
        }
        Op::Stop { sr } => {
            privileged!(cpu, bus, i);
            cpu.set_sr(sr);
            cpu.stopped = true;
            return Flow::Exit(VpExit::Stopped);
        }
        Op::CacheOp { code } => {
            privileged!(cpu, bus, i);
            cpu.flush_pending |= code;
        }
        Op::Pflush => {
            // Every form drops everything, which is always allowed.
            privileged!(cpu, bus, i);
            cpu.mmu_pending = true;
        }
        Op::Ptest { an, write } => {
            privileged!(cpu, bus, i);
            cpu.mmusr = bus.ptest(r!(cpu, an), cpu.dfc as u8, write);
        }
        Op::Moves {
            size,
            ea,
            reg,
            store,
        } => {
            privileged!(cpu, bus, i);
            let a = addr(cpu, ea);
            bus.set_space(Some(if store { cpu.dfc } else { cpu.sfc } as u8));
            if store {
                write(bus, a, r!(cpu, reg), size);
            } else {
                let v = read(bus, a, size);
                if reg >= 8 {
                    r!(cpu, reg) = sext(v, size);
                } else {
                    set_reg(cpu, reg, v, size);
                }
            }
            bus.set_space(None);
        }
    }
    Flow::Next
}
