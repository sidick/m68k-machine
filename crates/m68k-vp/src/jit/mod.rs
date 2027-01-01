//! Hot blocks as native code (docs/jit-plan.md).
//!
//! The run loop asks [`VpCore::run_native`] for each block before it interprets it. A block that has been interpreted
//! often enough is decoded again and translated (`lower.rs`), and from then on native code goes from block to
//! block by itself, until there is none for the next one, its budget is used up, or there is something only
//! the interpreter does. It always leaves with the state that the interpreter would have at that instruction, less
//! the flags that nothing reads.
//!
//! What may be run without a look is what these keep true:
//!
//! - A block's code is what memory held when its byte in `valid` was set. A flush by the guest, a new memory map
//!   and the end of an epoch clear all of the bytes. The code stays, and the first use after that compares its source.
//! - Native code jumps to another page through `jumps` only, and an entry is good for as long as the page is mapped where
//!   it was. Whatever changes that empties the table (`Mmu::syncs`).
//! - It uses the pages in `Mmu::native` and no other memory of the guest's.

mod check;
mod lower;
#[cfg(test)]
mod tests;

use core::mem::MaybeUninit;
use core::ptr::addr_of_mut;

pub use check::Checker;
use vp_jit::{CodeMemory, Unit};

use crate::bus::VpBus;
use crate::cpu::{CpuState, SR_T0, SR_T1};
use crate::interp::{exec, settle_exit, Flow, Undo, VpCore, VpExit, VpRunResult};
use crate::ir::{IrInstr, Op, MAX_EXPANSION, MAX_OPS};
use crate::mmu::{access_error, Mmu, MmuBus, NativeEntry};

const MAX_BLOCKS: usize = 1 << 14;
const MAX_LINKS: usize = 1 << 15;
/// Instructions that native code has the interpreter do, in ops.
const CALLED_OPS: usize = 1 << 16;
const JUMP_BITS: u32 = 12;
const HASH: usize = 1 << 12;
const COUNTS: usize = 1 << 13;
/// Free code memory for a block to be begun, in the host's units: more than any needs.
const BLOCK_UNITS: usize = (1 << 16) / size_of::<Unit>();

/// Instructions between two looks at whether code has changed without a flush. Old native code can run on for as long.
pub const EPOCH: u32 = 1 << 18;
/// What the slow ways of running cost, against one native instruction: an instruction by the interpreter, called from native
/// code or not, looking for a page, and entering native code. Roughly, as measured on the development Mac: a run's
/// budget is time to whoever gives it, and should not last ten times as long for a guest that has turned to cold code.
pub const SLOW: u32 = 12;
/// How often a block is interpreted before it is translated.
pub const HOT: u8 = 16;

/// Where a block that starts at `pc` has its code. An empty entry is for address 0, and its code leaves.
#[derive(Clone, Copy)]
#[repr(C)]
struct Jump {
    pc: u32,
    block: u32,
    code: u64,
}

/// A block that was translated, or could not be: then `head` is 0.
#[derive(Clone, Copy)]
#[repr(C)]
struct Block {
    /// An odd one is no block's any more.
    pc: u32,
    phys: u32,
    hash: u32,
    head: u32,
    /// The next with the same hash of its address, plus 1.
    next: u32,
    bytes: u16,
    /// Instructions of its native code.
    count: u16,
}

/// Code at `site` that leaves for `pc`, to be a jump there as soon as it has code.
#[derive(Clone, Copy)]
#[repr(C)]
struct Link {
    pc: u32,
    phys: u32,
    site: u32,
    next: u32,
}

/// Functions between native code and Rust are called as Unix calls C, which is what `stubs` does. For a program of
/// UEFI's on x86-64 "C" is Microsoft's way.
#[cfg(target_arch = "x86_64")]
macro_rules! unix {
    ($($function:tt)*) => { extern "sysv64" $($function)* };
}
#[cfg(target_arch = "aarch64")]
macro_rules! unix {
    ($($function:tt)*) => { extern "C" $($function)* };
}

type Helper = unix!(fn(*mut Context, u32, u32) -> u32);

/// What native code has a pointer to.
#[repr(C)]
struct Context {
    /// Native code's own: registers that the host has no room for. The first field.
    #[cfg(target_arch = "x86_64")]
    slots: [u64; 32],
    cpu: *mut CpuState,
    tlb: *const NativeEntry,
    jumps: *const Jump,
    miss: Helper,
    call: Helper,
    /// Instructions that may still run. A block that has more is not begun.
    budget: i32,
    /// What each call of a helper takes of that.
    slow: u32,

    // The rest but `valid` is the helpers'.
    supervisor: bool,
    /// The instruction last called was not retired.
    uncounted: bool,
    exit: Option<VpExit>,
    mmu: *mut Mmu,
    /// Of the type that the helpers were made for.
    bus: *mut (),
    ops: *const IrInstr,
    calls: u64,
    misses: u64,

    /// By block: its code is what memory held when last looked at.
    valid: [u8; MAX_BLOCKS],
}

/// Everything but the code itself. Large: some 1.5 MB.
#[repr(C)]
pub struct JitTables {
    context: Context,
    jumps: [[Jump; 1 << JUMP_BITS]; 2],
    /// By hash of address: a block's number plus 1.
    heads: [u32; HASH],
    blocks: [Block; MAX_BLOCKS],
    link_heads: [u32; HASH],
    links: [Link; MAX_LINKS],
    counts: [u8; COUNTS],
    ops: [IrInstr; CALLED_OPS],
}

impl JitTables {
    /// In place, as they are too large to be moved about.
    pub fn new(place: &mut MaybeUninit<JitTables>) -> &mut JitTables {
        unix! { fn none(_: *mut Context, _: u32, _: u32) -> u32 { 0 } }
        let p = place.as_mut_ptr();
        // SAFETY: every field is written: the ones that are not integers, arrays of them or raw pointers one by one, and never by way of the
        // stack, where a PC's firmware leaves a debug build no room for so much.
        unsafe {
            p.write_bytes(0, 1);
            let c = addr_of_mut!((*p).context);
            addr_of_mut!((*c).miss).write(none);
            addr_of_mut!((*c).call).write(none);
            addr_of_mut!((*c).exit).write(None);
            let ops = addr_of_mut!((*p).ops).cast::<IrInstr>();
            for i in 0..CALLED_OPS {
                ops.add(i).write(IrInstr::EMPTY);
            }
            place.assume_init_mut()
        }
    }
}

/// Where the code is that all blocks share.
#[derive(Clone, Copy, Default)]
struct Stubs {
    enter: usize,
    /// Leave for the address in T1.
    leave: usize,
    /// After a call: the state is already what it should be. T0 instructions of the block did not run.
    done: usize,
    miss: usize,
    call: usize,
}

pub(crate) struct NativeRun {
    pub(crate) instructions: u32,
    pub(crate) exit: Option<VpExit>,
    /// What the helpers have taken of the budget.
    slow: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct JitStats {
    pub blocks: u64,
    pub rejected: u64,
    /// Times native code was entered.
    pub entries: u64,
    /// Blocks compared with their source, and those that had changed.
    pub compared: u64,
    pub changed: u64,
    /// Times everything was thrown away for want of room.
    pub resets: u64,
    /// Instructions in native blocks, and among them those that the interpreter was called for: it has them all, or they
    /// were for a device.
    pub instructions: u64,
    pub calls: u64,
    /// Pages looked up for native code.
    pub misses: u64,
    /// With a [`Checker`]: how often a block was run both ways, how many blocks did not do the same and were left to the
    /// interpreter, and where the first of those is.
    pub checks: u64,
    pub wrong: u64,
    pub first_wrong: u32,
}

/// A block that has just been translated, for whoever wants to look at it.
pub struct Shown<'a> {
    pub pc: u32,
    pub phys: u32,
    /// The 68k's code.
    pub source: &'a [u16],
    pub ir: &'a [IrInstr],
    /// All of its native code, which starts with the way out for when its budget is used up.
    pub native: &'a [Unit],
    /// Where in that the code of each instruction starts, and where that of the last one ends.
    pub starts: &'a [u32],
}

impl Shown<'_> {
    /// What each instruction became.
    pub fn instructions(&self) -> impl Iterator<Item = (&[IrInstr], &[Unit])> {
        let mut rest = self.ir;
        self.starts.windows(2).map(move |at| {
            let n = rest.iter().position(|i| i.retire).unwrap_or(0) + 1;
            let (these, after) = rest.split_at(n);
            rest = after;
            (these, &self.native[at[0] as usize..at[1] as usize])
        })
    }
}

pub struct Jit<'a> {
    memory: &'a mut dyn CodeMemory,
    t: &'a mut JitTables,
    stubs: Stubs,
    first: usize,
    used: usize,
    blocks: usize,
    links: usize,
    ops: usize,
    /// The memory map, the count of `Mmu::sync` and whether translation was on, as last seen.
    generation: u64,
    syncs: u64,
    mapped: bool,
    age: u32,
    /// Native instructions of the present run, and what its slow ways cost.
    native: u32,
    slow: u32,
    pub hot: u8,
    /// Gets every block that is translated.
    pub show: Option<fn(&Shown)>,
    /// Has every block that is translated tried out before it is used.
    pub checker: Option<&'a mut Checker>,
    stats: JitStats,
}

impl<'a> Jit<'a> {
    /// `None` if there is too little memory for code, or the processor lacks something.
    pub fn new(memory: &'a mut dyn CodeMemory, t: &'a mut JitTables) -> Option<Self> {
        if memory.len() < 2 * BLOCK_UNITS || !vp_jit::host::usable() {
            return None;
        }
        let (stubs, first) = lower::stubs(memory.open());
        memory.written(0, first);
        memory.close();
        let mut jit = Jit {
            memory,
            t,
            stubs,
            first,
            used: first,
            blocks: 0,
            links: 0,
            ops: 0,
            generation: 0,
            syncs: 0,
            mapped: false,
            age: 0,
            native: 0,
            slow: 0,
            hot: HOT,
            show: None,
            checker: None,
            stats: JitStats::default(),
        };
        jit.empty();
        Some(jit)
    }

    pub fn stats(&self) -> JitStats {
        JitStats {
            calls: self.t.context.calls,
            misses: self.t.context.misses,
            ..self.stats
        }
    }

    fn address(&self, unit: usize) -> u64 {
        self.memory.base() as u64 + (size_of::<Unit>() * unit) as u64
    }

    /// Forget every block.
    fn empty(&mut self) {
        self.used = self.first;
        (self.blocks, self.links, self.ops) = (0, 0, 0);
        self.t.heads.fill(0);
        self.t.link_heads.fill(0);
        self.t.counts.fill(0);
        self.t.context.valid.fill(0);
        self.forget_jumps();
    }

    fn forget_jumps(&mut self) {
        let none = Jump {
            pc: 0,
            block: 0,
            code: self.address(self.stubs.leave),
        };
        self.t.jumps.iter_mut().for_each(|t| t.fill(none));
    }

    /// Code may have changed: compare each block's source when it is next used.
    pub(crate) fn invalidate(&mut self) {
        self.age = 0;
        self.t.context.valid[..self.blocks].fill(0);
    }

    /// Catch up with what changed since native code last ran.
    #[inline(always)]
    fn sync(&mut self, mmu: &Mmu) {
        if (mmu.generation, mmu.syncs) != (self.generation, self.syncs) {
            self.catch_up(mmu);
        }
    }

    #[cold]
    #[inline(never)]
    fn catch_up(&mut self, mmu: &Mmu) {
        if mmu.on != self.mapped {
            // Blocks decoded without translation may be on two pages.
            self.mapped = mmu.on;
            self.empty();
            self.stats.resets += 1;
        }
        if mmu.generation != self.generation {
            self.invalidate();
        }
        self.forget_jumps();
        (self.generation, self.syncs) = (mmu.generation, mmu.syncs);
    }

    fn hash_slot(pc: u32) -> usize {
        (pc >> 1) as usize & (HASH - 1)
    }

    fn find(&self, pc: u32, phys: u32) -> Option<usize> {
        let mut at = self.t.heads[Self::hash_slot(pc)];
        while at != 0 {
            let b = &self.t.blocks[at as usize - 1];
            if (b.pc, b.phys) == (pc, phys) {
                return Some(at as usize - 1);
            }
            at = b.next;
        }
        None
    }

    /// The block at `pc` with code that is good now.
    #[cold]
    #[inline(never)]
    fn look_up<B: VpBus>(
        &mut self,
        t: &mut MmuBus<'_, B>,
        cpu: &CpuState,
        pc: u32,
        sup: bool,
    ) -> Option<usize> {
        let phys = t.find_code(pc, sup)?;
        let mut old = None;
        if let Some(i) = self.find(pc, phys) {
            let b = self.t.blocks[i];
            if self.t.context.valid[i] == 0 {
                self.stats.compared += 1;
                if hash(t.bus, phys, b.bytes.into()) != b.hash {
                    self.stats.changed += u64::from(b.head != 0);
                    self.t.blocks[i].pc |= 1;
                    old = Some(b.head as usize).filter(|&head| head != 0);
                } else {
                    self.t.context.valid[i] = 1;
                }
            }
            if self.t.blocks[i].pc == pc {
                return self.enter_at(i, pc, sup);
            }
        }
        let count = &mut self.t.counts[(pc >> 1) as usize & (COUNTS - 1)];
        // One that has changed was hot.
        if old.is_none() && *count < self.hot {
            *count += 1;
            return None;
        }
        *count = 0;
        let i = self.translate(t, cpu, pc, phys, sup, old)?;
        self.enter_at(i, pc, sup)
    }

    fn enter_at(&mut self, i: usize, pc: u32, sup: bool) -> Option<usize> {
        let head = self.t.blocks[i].head as usize;
        if head == 0 {
            return None;
        }
        self.t.jumps[sup as usize][(pc >> 1) as usize & ((1 << JUMP_BITS) - 1)] = Jump {
            pc,
            block: i as u32,
            code: self.address(head),
        };
        Some(i)
    }

    /// Make code for the block at `pc`. If it had some at `old`, whatever jumps there comes to the new.
    fn translate<B: VpBus>(
        &mut self,
        t: &mut MmuBus<'_, B>,
        cpu: &CpuState,
        pc: u32,
        phys: u32,
        sup: bool,
        mut old: Option<usize>,
    ) -> Option<usize> {
        if self.used + BLOCK_UNITS > self.memory.len()
            || self.blocks == MAX_BLOCKS
            || self.links + 2 > MAX_LINKS
            || self.ops + MAX_OPS > CALLED_OPS
        {
            self.empty();
            self.stats.resets += 1;
            old = None;
        }
        let mut ir = [IrInstr::EMPTY; MAX_OPS];
        t.mmu.begin(sup);
        let (len, second) = if t.mmu.on {
            let len = crate::decoder::decode_block(t, pc, &mut ir, true);
            // Not an access error yet: that is for when the interpreter gets there.
            t.mmu.fault = None;
            (len, t.second_page().is_some())
        } else {
            (
                crate::decoder::decode_block(t.bus, pc, &mut ir, true),
                false,
            )
        };
        let ir = &ir[..len];
        // What follows RESET is fetched before it runs, which only the interpreter does.
        let usable = !second && !ir.iter().any(|i| matches!(i.op, Op::Reset));
        let number = self.blocks;
        let mut made = lower::Made::default();
        if usable {
            made = lower::block(
                self.memory.open(),
                self.used,
                &self.stubs,
                number,
                t.mmu.on,
                t.bus.beside_another(),
                ir,
                &mut self.t.ops,
                self.ops,
            );
        }
        self.blocks += 1;
        let slot = Self::hash_slot(pc);
        self.t.blocks[number] = Block {
            pc,
            phys,
            hash: 0,
            head: made.head as u32,
            next: self.t.heads[slot],
            bytes: made.bytes as u16,
            count: made.count as u16,
        };
        self.t.heads[slot] = number as u32 + 1;
        self.t.context.valid[number] = 1;
        if made.head != 0 && self.checker.is_some() {
            self.memory.written(self.used, made.end);
            self.memory.close();
            if !self.same(cpu, &ir[..made.lowered], made.head, made.count) {
                self.t.blocks[number].head = 0;
                made.head = 0;
            }
        }
        if made.head == 0 {
            // Not looked at again until it changes, as far as that can be told from this page.
            let end = ir.last().map_or(pc, IrInstr::next_pc);
            let bytes = end.wrapping_sub(pc).clamp(2, 0x1000 - (pc & 0xFFF));
            self.t.blocks[number].bytes = bytes as u16;
            self.t.blocks[number].hash = hash(t.bus, phys, bytes);
            self.stats.rejected += 1;
            if usable {
                self.memory.close();
            }
            return None;
        }
        self.t.blocks[number].hash = hash(t.bus, phys, made.bytes);
        self.stats.blocks += 1;
        self.memory.written(self.used, made.end);
        if let Some(show) = self.show {
            // SAFETY: that much has just been written there, and nothing writes to it before this is over.
            let native = unsafe {
                core::slice::from_raw_parts(self.memory.base().add(self.used), made.end - self.used)
            };
            let mut source = [0; MAX_OPS * 11]; // the longest instruction has 11 words
            let source = &mut source[..made.bytes as usize / 2];
            for (i, word) in source.iter_mut().enumerate() {
                *word = t.bus.fetch16(phys.wrapping_add(2 * i as u32));
            }
            let ir = &ir[..made.lowered];
            let count = ir.iter().filter(|i| i.retire).count();
            made.starts
                .iter_mut()
                .for_each(|at| *at = at.saturating_sub(self.used as u32));
            show(&Shown {
                pc,
                phys,
                source,
                ir,
                native,
                starts: &made.starts[..=count],
            });
        }
        self.used = made.end;
        self.ops = made.ops;
        if let Some(old) = old {
            self.divert(old, made.head);
        }
        // Where it goes, if there is code for that already...
        for (site, to) in made.exits.into_iter().flatten() {
            let to_phys = if t.mmu.on {
                phys & !0xFFF | to & 0xFFF
            } else {
                to
            };
            match self.find(to, to_phys) {
                Some(i) if self.t.blocks[i].head != 0 => {
                    self.divert(site, self.t.blocks[i].head as usize);
                }
                _ => {
                    let slot = Self::hash_slot(to);
                    self.t.links[self.links] = Link {
                        pc: to,
                        phys: to_phys,
                        site: site as u32,
                        next: self.t.link_heads[slot],
                    };
                    self.links += 1;
                    self.t.link_heads[slot] = self.links as u32;
                }
            }
        }
        // ...and what was waiting for this one. A link stays in its list: it is found again only if this block's source
        // changes, and then it may as well go straight to the new code.
        let mut at = self.t.link_heads[slot];
        while at != 0 {
            let link = self.t.links[at as usize - 1];
            if (link.pc, link.phys) == (pc, phys) {
                self.divert(link.site as usize, made.head);
            }
            at = link.next;
        }
        self.memory.close();
        Some(number)
    }

    fn divert(&mut self, site: usize, to: usize) {
        vp_jit::host::Asm::new(self.memory.open(), 0).divert(site, to);
        self.memory.written(site, site + 1);
    }

    pub(crate) fn begin_run(&mut self) {
        (self.native, self.slow) = (0, 0);
    }

    /// A run is over, after `n` instructions but for those of [`Self::end_hooked_run`]. The native ones have been counted.
    pub(crate) fn end_run(&mut self, n: u32) {
        self.count(n - self.native);
    }

    /// `n` instructions have run by the interpreter alone, perhaps in the middle of a run.
    pub(crate) fn end_hooked_run(&mut self, n: u32) {
        self.count(n);
    }

    /// What the present run has cost, or the last one that was not hooked, with `n` instructions in all.
    #[inline(always)]
    pub(crate) fn cost(&self, n: u32) -> u32 {
        (n - self.native)
            .saturating_mul(SLOW)
            .saturating_add(self.native)
            .saturating_add(self.slow)
    }

    /// `n` instructions have run.
    fn count(&mut self, n: u32) {
        self.age = self.age.saturating_add(n);
        if self.age >= EPOCH {
            self.invalidate();
        }
    }
}

/// Of `bytes` of code at physical address `phys`.
fn hash<B: VpBus>(bus: &mut B, phys: u32, bytes: u32) -> u32 {
    fn all(words: impl Iterator<Item = u16>) -> u32 {
        words.fold(0, |h, word| {
            let h = (h ^ u32::from(word)).wrapping_mul(0x9E37_79B1);
            h ^ h >> 15
        })
    }
    let at = (phys & 0xFFF) as usize;
    if at + bytes as usize <= 0x1000 {
        if let Some(page) = bus.lend_page(phys & !0xFFF) {
            return all((at..at + bytes as usize).step_by(2).map(|at| page.word(at)));
        }
    }
    all((0..bytes)
        .step_by(2)
        .map(|at| bus.fetch16(phys.wrapping_add(at))))
}

impl VpCore<'_> {
    /// Run up to `budget` instructions, and only native code: until there is none for what comes next, or it does not fit.
    /// For whoever has to stop at an exact instruction. The rest is [`VpCore::run_hooked`]'s.
    pub fn run_native_exactly<B: VpBus>(&mut self, bus: &mut B, budget: u32) -> VpRunResult {
        let mut n = 0;
        let mut exit = VpExit::BudgetExhausted;
        if let Some(jit) = &mut self.jit {
            jit.begin_run();
        }
        while n < budget
            && self.boundary(bus).is_none()
            && self.cache.keep
            && self.cpu.sys & (SR_T1 | SR_T0) == 0
            && self.cpu.pc & 1 == 0
        {
            let Some(run) = self.run_native(bus, budget - n, true) else {
                break;
            };
            n += run.instructions;
            if let Some(e) = run.exit {
                exit = e;
                break;
            }
            if run.instructions == 0 {
                break;
            }
        }
        self.cache.ran(n);
        VpRunResult {
            instructions: n,
            exit,
        }
    }

    /// Run native code from the CPU's PC on, for up to `budget` instructions and what is left of the last one's block.
    /// `None`: this block is the interpreter's. Unless `exact`, the first block runs whole, as the interpreter's do, and what is slow counts
    /// for more. If it is, that is up to `budget` instructions and no more, which can be none.
    #[inline(always)]
    pub(crate) fn run_native<B: VpBus>(
        &mut self,
        bus: &mut B,
        budget: u32,
        exact: bool,
    ) -> Option<NativeRun> {
        let jit = self.jit.as_mut()?;
        if self.cpu.mmu.armed() {
            return None;
        }
        let crate::cpu::VpCpu { state: cpu, mmu } = &mut *self.cpu;
        mmu.see_map(bus.map_generation());
        jit.sync(mmu);
        let (pc, sup) = (cpu.pc, cpu.supervisor());
        let jump = &jit.t.jumps[sup as usize][(pc >> 1) as usize & ((1 << JUMP_BITS) - 1)];
        // An empty entry has address 0, where the guest may be as well.
        let known = jump.pc == pc
            && jump.code != jit.address(jit.stubs.leave)
            && jit.t.context.valid[jump.block as usize] != 0;
        let (code, block) = if known {
            (jump.code, jump.block as usize)
        } else {
            let block = jit.look_up(&mut MmuBus { bus, mmu }, cpu, pc, sup)?;
            // Finding the code can write to the tables, and so change the memory map.
            jit.sync(mmu);
            (jit.address(jit.t.blocks[block].head as usize), block)
        };
        let mut budget = budget.min(i32::MAX as u32) as i32;
        let slow = if exact { 0 } else { SLOW };
        if !exact {
            budget = budget.max(jit.t.blocks[block].count.into());
        }
        let run = jit.enter(bus, cpu, mmu, code, budget, slow);
        jit.stats.entries += 1;
        jit.native += run.instructions;
        jit.slow = jit.slow.saturating_add(run.slow + SLOW);
        jit.stats.instructions += u64::from(run.instructions);
        jit.count(run.instructions);
        Some(run)
    }
}

impl Jit<'_> {
    /// Run native code from `code` on, where the CPU's PC is, until it leaves. A call of a helper takes `slow` of the budget.
    #[inline(always)]
    fn enter<B: VpBus>(
        &mut self,
        bus: &mut B,
        cpu: &mut CpuState,
        mmu: &mut Mmu,
        code: u64,
        budget: i32,
        slow: u32,
    ) -> NativeRun {
        let jit = self;
        let sup = cpu.supervisor();
        let c = &mut jit.t.context;
        c.cpu = cpu;
        c.tlb = mmu.native[sup as usize].as_ptr();
        c.jumps = jit.t.jumps[sup as usize].as_ptr();
        c.miss = miss::<B>;
        c.call = call::<B>;
        c.budget = budget;
        c.slow = slow;
        c.supervisor = sup;
        c.uncounted = false;
        c.exit = None;
        c.mmu = mmu;
        c.bus = (bus as *mut B).cast();
        c.ops = jit.t.ops.as_ptr();
        let helped = c.calls + c.misses;
        // SAFETY: `stubs` made a function of this type there.
        let enter = unsafe {
            core::mem::transmute::<*const Unit, unix!(fn(*mut Context, u64))>(
                jit.memory.base().add(jit.stubs.enter),
            )
        };
        enter(c, code);
        let left = c.budget + i32::from(c.uncounted);
        let exit = c.exit.take();
        // The helpers' part of the budget is not instructions.
        let slow = (c.calls + c.misses - helped) as u32 * slow;
        NativeRun {
            instructions: (budget.wrapping_sub(left) as u32).wrapping_sub(slow),
            exit,
            slow,
        }
    }
}

/// In what is asked of [`miss`]: the address is a constant.
const FIXED: u32 = 1 << 16;

/// Native code did not find the page of an access: `what` is the distance to its last byte, bit 0 for a write, and
/// perhaps [`FIXED`].
/// Returns whether it should look again.
#[inline(always)]
fn find_page<B: VpBus>(c: *mut Context, addr: u32, what: u32) -> u32 {
    // SAFETY: `enter` has set the pointers, from references that it does not use until native code is back.
    let (mmu, bus, c) = unsafe { (&mut *(*c).mmu, &mut *(*c).bus.cast::<B>(), &mut *c) };
    c.misses += 1;
    let fixed = what & FIXED != 0;
    let what = what & !FIXED;
    if (addr & 0xFFF) + (what >> 1) > 0xFFF {
        return 0;
    }
    MmuBus { bus, mmu }.fill_native(addr, what & 1 != 0, c.supervisor, fixed) as u32
}

/// One instruction by the interpreter: `len` ops from `at` on. Returns whether native code should leave; the state is then
/// what the run loop goes on from.
#[inline(always)]
fn interpret<B: VpBus>(c: *mut Context, at: u32, len: u32) -> u32 {
    // SAFETY: as in `find_page`. The ops were put there with the code that asks for them.
    let (cpu, mmu, bus, ops, c) = unsafe {
        let ops = core::slice::from_raw_parts((*c).ops.add(at as usize), len as usize);
        (
            &mut *(*c).cpu,
            &mut *(*c).mmu,
            &mut *(*c).bus.cast::<B>(),
            ops,
            &mut *c,
        )
    };
    debug_assert!(!ops.is_empty() && ops.len() <= MAX_EXPANSION);
    c.calls += 1;
    let first = &ops[0];
    let generation = mmu.generation;
    let mut flow = Flow::Next;
    if mmu.on {
        mmu.begin_instruction(c.supervisor, first.pc, cpu.r[15]);
        let undo = Undo::new(cpu);
        let mut t = MmuBus { bus, mmu };
        for i in ops {
            flow = exec(cpu, &mut t, i);
            if t.mmu.fault.is_some() {
                undo.restore(cpu);
                cpu.ppc = first.pc;
                access_error(cpu, &mut t);
                return 1;
            }
            if !matches!(flow, Flow::Next) {
                break;
            }
        }
        t.mmu.retired();
    } else {
        for i in ops {
            flow = exec(cpu, bus, i);
            if !matches!(flow, Flow::Next) {
                break;
            }
        }
        mmu.see_map(bus.map_generation());
    }
    cpu.ppc = first.pc;
    match flow {
        Flow::Next => cpu.pc = first.next_pc(),
        Flow::Jump(pc) => {
            cpu.pc = pc;
            return 1;
        }
        Flow::Exit(e) => {
            c.uncounted = settle_exit(cpu, first, e) == 0;
            c.exit = Some(e);
            return 1;
        }
    }
    if bus.take_boundary_request() {
        c.exit = Some(VpExit::BoundaryRequested);
        return 1;
    }
    (mmu.generation != generation || cpu.flush_pending || cpu.mmu_pending) as u32
}

unix! {
    fn miss<B: VpBus>(c: *mut Context, addr: u32, what: u32) -> u32 {
        find_page::<B>(c, addr, what)
    }
}
unix! {
    fn call<B: VpBus>(c: *mut Context, at: u32, len: u32) -> u32 {
        interpret::<B>(c, at, len)
    }
}
