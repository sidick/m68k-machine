//! Hot blocks as native code (docs/jit-plan.md). The frame is that of `m68k-vp`'s JIT, for a processor that is simpler: addresses
//! are physical, an instruction limit is exact, and there is one kind of memory access.
//!
//! The run loop asks [`Ppc::run_native`] before it interprets a block. One that has been interpreted often enough is translated
//! from its IR (`lower.rs`), and from then on native code goes from block to block by itself, until there is none for the next one, the
//! limit is reached, or there is something only the interpreter does. It always leaves with the state that the
//! interpreter would have at that instruction.
//!
//! What may be run without a look is what these keep true:
//!
//! - A block's code is what memory held when its byte in `valid` was set. `icbi`, [`Ppc::flush_cache`] and the end of an epoch clear
//!   all of the bytes. The code stays, and the first use after that compares its source.
//! - It uses the pages in `tlb` and no other memory of the guest's. Another memory map empties that.
//! - A block with arithmetic on the FPRs is only begun in the mode it was made for: [`GOOD`].
#![allow(unsafe_code)]

mod lower;

use core::mem::MaybeUninit;
use core::ptr::addr_of_mut;

use vp_jit::{CodeMemory, Unit};

use crate::cache::{source_hash, MAX_INSNS};
use crate::decode::{Insn, Op};
use crate::fpu::{Arithmetic, FEX, FPRF, FPRF_SHIFT, RN, XX};
use crate::ir::Kind;
use crate::run::{slow_trapping, Owed};
use crate::{Bus, Ppc, PpcState, Stop, PAGE_SIZE};

const MAX_BLOCKS: usize = 1 << 14;
const MAX_LINKS: usize = 1 << 16;
/// Instructions that native code has the interpreter do.
const MAX_CALLED: usize = 1 << 17;
const JUMP_BITS: u32 = 12;
const HASH: usize = 1 << 12;
const COUNTS: usize = 1 << 13;
const TLB_BITS: u32 = 10;
/// Free code memory for a block to be begun, in the host's units: more than any needs.
const BLOCK_UNITS: usize = (1 << 16) / size_of::<Unit>();

/// Instructions between two looks at whether code has changed without `icbi`: old native code can run on for as long, where
/// the interpreter would for [`crate::cache::EPOCH`].
pub const EPOCH: u32 = 1 << 18;
/// How often a block is interpreted before it is translated.
pub const HOT: u8 = 16;

/// The bits of FPSCR that say whether native code may do arithmetic, and what they have to be: rounding to nearest, no
/// exception enabled, and an inexact result on record already, as there is one after hardly any time. Then a result that is
/// a normal number changes no more of FPSCR than how it was rounded and its class.
const MODE: u32 = RN | FEX | 0xF8 | XX;
const GOOD: u32 = XX;

/// Where a block that starts at `pc` has its code. An empty entry has an address that is none, and its code leaves.
#[derive(Clone, Copy)]
#[repr(C)]
struct Jump {
    pc: u32,
    block: u32,
    code: u64,
}

/// In a block's address, where that has 0: it was made for a program that may not use the FPRs, or is no block's any more.
const NO_FLOAT: u32 = 1;
const GONE: u32 = 2;

/// A block that was translated, or could not be: then `head` is 0.
#[derive(Clone, Copy)]
#[repr(C)]
struct Block {
    pc: u32,
    hash: u32,
    head: u32,
    /// The next with the same hash of its address, plus 1.
    next: u32,
    insns: u16,
}

/// Code at `site` that leaves for `pc`, to be a jump there as soon as it has code.
#[derive(Clone, Copy)]
#[repr(C)]
struct Link {
    pc: u32,
    site: u32,
    next: u32,
}

/// An instruction for the interpreter.
#[derive(Clone, Copy)]
struct Called {
    insn: Insn,
    op: Op,
    /// On the FPRs, so FPSCR has to be complete.
    float: bool,
    pc: u32,
}

/// Whether the guest's page at `read` or `write` is `offset` from there in the host's memory. No page is at 1.
#[derive(Clone, Copy)]
#[repr(C)]
struct Entry {
    read: u32,
    write: u32,
    /// The host's address less the guest's.
    offset: u64,
}
const NO_PAGE: Entry = Entry {
    read: 1,
    write: 1,
    offset: 0,
};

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

/// The last arithmetic: all that FPSCR says of it, to be worked out when something looks.
#[derive(Clone, Copy)]
#[repr(C)]
struct Record {
    /// frA, frB and frC. Of the ones that the operation does not have, any value.
    operands: [u64; 3],
    /// The class of this is FPRF, unless it is [`NO_RESULT`].
    result: u64,
    /// Which of [`RECORDED`] plus 1, or [`WORD`], or 0 for none.
    kind: u32,
    /// A comparison after it: its relation, with [`COMPARED`].
    compared: u32,
}
/// A NaN, which is no result of native code's.
const NO_RESULT: u64 = u64::MAX;
const COMPARED: u32 = 16;
const NO_RECORD: Record = Record {
    operands: [0; 3],
    result: NO_RESULT,
    kind: 0,
    compared: 0,
};

/// What native code has a pointer to.
#[repr(C)]
struct Context {
    /// Native code's own, where the host has no registers for them.
    slots: [u64; 5],
    state: *mut PpcState,
    jumps: *const Jump,
    miss: Helper,
    call: Helper,
    /// Instructions that may still run. A block that has more is not begun.
    budget: i32,
    /// The instruction last called did not run.
    uncounted: bool,
    /// It was an `icbi`.
    flush: bool,
    record: Record,

    // The rest but `tlb` and `valid` is the helpers'.
    float_traps: bool,
    stop: Option<Stop>,
    owed: *mut Owed,
    /// Of the type that the helpers were made for.
    bus: *mut (),
    /// The memory map that `tlb` is of.
    generation: u64,
    called: *const Called,
    calls: u64,
    misses: u64,

    tlb: [Entry; 1 << TLB_BITS],
    /// By block: its code is what memory held when last looked at.
    valid: [u8; MAX_BLOCKS],
}

/// Everything but the code itself. Large: some 3 MB.
#[repr(C)]
pub struct JitTables {
    context: Context,
    /// With the FPRs and without.
    jumps: [[Jump; 1 << JUMP_BITS]; 2],
    /// By hash of address: a block's number plus 1.
    heads: [u32; HASH],
    blocks: [Block; MAX_BLOCKS],
    link_heads: [u32; HASH],
    links: [Link; MAX_LINKS],
    counts: [u8; COUNTS],
    called: [Called; MAX_CALLED],
}

impl JitTables {
    /// In place, as they are too large to be moved about.
    pub fn new(place: &mut MaybeUninit<JitTables>) -> &mut JitTables {
        unix! { fn none(_: *mut Context, _: u32, _: u32) -> u32 { 0 } }
        let p = place.as_mut_ptr();
        // SAFETY: every field is written: the ones that are not integers, arrays of them or raw pointers one by one, and never by
        // way of the stack.
        unsafe {
            p.write_bytes(0, 1);
            let c = addr_of_mut!((*p).context);
            addr_of_mut!((*c).miss).write(none);
            addr_of_mut!((*c).call).write(none);
            addr_of_mut!((*c).stop).write(None);
            let called = addr_of_mut!((*p).called).cast::<Called>();
            for i in 0..MAX_CALLED {
                called.add(i).write(Called {
                    insn: Insn(0),
                    op: Op::Sync,
                    float: false,
                    pc: 0,
                });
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
    /// Instructions in native blocks, and among them those that the interpreter was called for.
    pub instructions: u64,
    pub calls: u64,
    /// Pages looked up.
    pub misses: u64,
}

pub struct Jit<'a> {
    memory: &'a mut dyn CodeMemory,
    t: &'a mut JitTables,
    stubs: Stubs,
    first: usize,
    used: usize,
    blocks: usize,
    links: usize,
    called: usize,
    /// Whether any block may be valid.
    any: bool,
    age: u32,
    pub hot: u8,
    stats: JitStats,
}

impl<'a> Jit<'a> {
    /// `None` if there is too little memory for code, or the processor lacks something.
    ///
    /// Native code uses the processor's floating point also where Rust's may not. Without an operating system that is the caller's to
    /// turn on: on x86-64 `CR0` and `CR4`, for SSE2.
    pub fn new(memory: &'a mut dyn CodeMemory, t: &'a mut JitTables) -> Option<Self> {
        if memory.len() < 2 * BLOCK_UNITS || !vp_jit::host::usable() {
            return None;
        }
        let (stubs, first) = lower::stubs(memory.open());
        memory.written(0, first);
        memory.close();
        t.context.tlb.fill(NO_PAGE);
        t.context.generation = 0;
        t.context.record = NO_RECORD;
        (t.context.calls, t.context.misses) = (0, 0);
        let mut jit = Jit {
            memory,
            t,
            stubs,
            first,
            used: first,
            blocks: 0,
            links: 0,
            called: 0,
            any: false,
            age: 0,
            hot: HOT,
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
    pub(crate) fn empty(&mut self) {
        self.used = self.first;
        (self.blocks, self.links, self.called) = (0, 0, 0);
        self.t.heads.fill(0);
        self.t.link_heads.fill(0);
        self.t.counts.fill(0);
        self.t.context.valid.fill(0);
        let none = Jump {
            pc: 1,
            block: 0,
            code: self.address(self.stubs.leave),
        };
        self.t.jumps.iter_mut().for_each(|t| t.fill(none));
    }

    /// Code may have changed: compare each block's source when it is next used.
    pub(crate) fn invalidate(&mut self) {
        self.age = 0;
        // A program calls `icbi` for one line after another.
        if core::mem::take(&mut self.any) {
            self.t.context.valid[..self.blocks].fill(0);
        }
    }

    fn slot(pc: u32) -> usize {
        (pc >> 2) as usize & (HASH - 1)
    }

    /// The block with that address and [`NO_FLOAT`] or not.
    fn find(&self, key: u32) -> Option<usize> {
        let mut at = self.t.heads[Self::slot(key)];
        while at != 0 {
            let b = &self.t.blocks[at as usize - 1];
            if b.pc == key {
                return Some(at as usize - 1);
            }
            at = b.next;
        }
        None
    }

    fn divert(&mut self, site: usize, to: usize) {
        vp_jit::host::Asm::new(self.memory.open(), 0).divert(site, to);
        self.memory.written(site, site + 1);
    }

    /// Native code from `code` on, where PC is, until it leaves. Returns how many instructions ran.
    #[inline(always)]
    fn enter<B: Bus>(
        &mut self,
        bus: &mut B,
        state: &mut PpcState,
        owed: &mut Owed,
        code: u64,
        budget: i32,
        float: bool,
    ) -> u32 {
        let c = &mut self.t.context;
        c.state = state;
        c.jumps = self.t.jumps[usize::from(!float)].as_ptr();
        c.miss = miss::<B>;
        c.call = call::<B>;
        c.budget = budget;
        c.uncounted = false;
        c.flush = false;
        c.stop = None;
        c.owed = owed;
        c.bus = (bus as *mut B).cast();
        c.called = self.t.called.as_ptr();
        // SAFETY: `stubs` made a function of this type there.
        let enter = unsafe {
            core::mem::transmute::<*const Unit, unix!(fn(*mut Context, u64))>(
                self.memory.base().add(self.stubs.enter),
            )
        };
        enter(c, code);
        c.record.settle(state, owed);
        self.stats.entries += 1;
        (budget - c.budget - i32::from(c.uncounted)) as u32
    }
}

impl Record {
    /// FPRF into FPSCR, and what is owed to `owed`: for the interpreter.
    fn settle(&mut self, state: &mut PpcState, owed: &mut Owed) {
        if self.result != NO_RESULT {
            // A normal number or a zero.
            let class = match (self.result << 1 == 0, self.result >> 63 != 0) {
                (false, false) => 0b00100,
                (false, true) => 0b01000,
                (true, false) => 0b00010,
                (true, true) => 0b10010,
            };
            state.fpscr = state.fpscr & !FPRF | class << FPRF_SHIFT;
            self.result = NO_RESULT;
        }
        if self.compared != 0 {
            state.fpscr = state.fpscr & !(0xF << FPRF_SHIFT) | (self.compared & 0xF) << FPRF_SHIFT;
            self.compared = 0;
        }
        if self.kind != 0 {
            *owed = match RECORDED.get(self.kind as usize - 1) {
                Some(&(_, operation, single)) => Owed::Arithmetic {
                    operation,
                    single,
                    operands: self.operands,
                },
                None => Owed::Word(self.operands[0]),
            };
            self.kind = 0;
        }
    }
}

impl<'a> Ppc<'a> {
    /// Run native code from PC on, up to `left` instructions. Returns how many ran and what stopped the program. `None`, or 0 and
    /// nothing: this block is the interpreter's.
    #[inline(always)]
    pub(crate) fn run_native<B: Bus>(
        &mut self,
        bus: &mut B,
        left: u64,
        owed: &mut Owed,
    ) -> Option<(u32, Option<Stop>)> {
        let jit = self.jit.as_mut()?;
        // For a few instructions it is not worth while to go there.
        if left < u64::from(MAX_INSNS) {
            return None;
        }
        let pc = self.state.pc;
        let float = self.cache.float();
        let generation = bus.map_generation();
        if generation != jit.t.context.generation {
            jit.t.context.generation = generation;
            jit.t.context.tlb.fill(NO_PAGE);
        }
        let jump = &jit.t.jumps[usize::from(!float)][(pc >> 2) as usize & ((1 << JUMP_BITS) - 1)];
        let code = if jump.pc == pc && jit.t.context.valid[jump.block as usize] != 0 {
            jump.code
        } else {
            self.look_up(bus, pc, float)?
        };
        let jit = self.jit.as_mut()?;
        // To the end of the epoch, and a block fits at least.
        let budget = left.min(EPOCH.saturating_sub(jit.age).max(MAX_INSNS).into()) as i32;
        jit.t.context.float_traps = self.float_traps;
        let count = jit.enter(bus, &mut self.state, owed, code, budget, float);
        jit.stats.instructions += u64::from(count);
        jit.age = jit.age.saturating_add(count);
        let c = &mut jit.t.context;
        let (stop, flush) = (c.stop.take(), c.flush);
        if jit.age >= EPOCH {
            jit.invalidate();
        }
        // The interpreter's blocks grow old too.
        self.cache.ran(count);
        if flush {
            self.flush_cache();
        }
        Some((count, stop))
    }

    /// Where the block at `pc` has code that is good now.
    #[cold]
    #[inline(never)]
    fn look_up<B: Bus>(&mut self, bus: &mut B, pc: u32, float: bool) -> Option<u64> {
        let jit = self.jit.as_mut()?;
        let key = pc | if float { 0 } else { NO_FLOAT };
        let mut old = None;
        let mut found = None;
        if let Some(i) = jit.find(key) {
            let b = jit.t.blocks[i];
            if jit.t.context.valid[i] != 0 {
                found = Some(i);
            } else {
                jit.stats.compared += 1;
                if source_hash(bus, pc, b.insns) == Some(b.hash) {
                    jit.t.context.valid[i] = 1;
                    jit.any = true;
                    found = Some(i);
                } else {
                    jit.stats.changed += 1;
                    jit.t.blocks[i].pc |= GONE;
                    old = Some(b.head as usize).filter(|&head| head != 0);
                    // It may have the old one too.
                    self.cache.forget(pc);
                }
            }
        }
        let i = match found {
            Some(i) => i,
            None => {
                let count = &mut jit.t.counts[(pc >> 2) as usize & (COUNTS - 1)];
                // One that has changed was hot.
                if old.is_none() && *count < jit.hot {
                    *count += 1;
                    return None;
                }
                *count = 0;
                self.translate(bus, pc, key, old)?
            }
        };
        let jit = self.jit.as_mut()?;
        let head = jit.t.blocks[i].head as usize;
        if head == 0 {
            return None;
        }
        let code = jit.address(head);
        jit.t.jumps[usize::from(!float)][(pc >> 2) as usize & ((1 << JUMP_BITS) - 1)] = Jump {
            pc,
            block: i as u32,
            code,
        };
        Some(code)
    }

    /// Make code for the block at `pc`. If it had some at `old`, whatever jumps there comes to the new.
    fn translate<B: Bus>(
        &mut self,
        bus: &mut B,
        pc: u32,
        key: u32,
        mut old: Option<usize>,
    ) -> Option<usize> {
        // What stops the program there the interpreter will find too.
        let slot = self.cache.get(bus, pc, &self.stubs).ok()?;
        let ops = self.cache.ops(slot);
        let jit = self.jit.as_mut()?;
        if jit.used + BLOCK_UNITS > jit.memory.len()
            || jit.blocks == MAX_BLOCKS
            || jit.links + lower::MAX_EXITS > MAX_LINKS
            || jit.called + MAX_INSNS as usize > MAX_CALLED
        {
            jit.empty();
            jit.stats.resets += 1;
            old = None;
        }
        let number = jit.blocks;
        jit.blocks += 1;
        let made = lower::block(
            jit.memory.open(),
            jit.used,
            &jit.stubs,
            lower::Source {
                pc,
                number,
                insns: slot.insns.into(),
                ops,
                fused: self.fused,
            },
            &mut jit.t.called,
            jit.called,
        );
        let head = made.as_ref().map_or(0, |made| made.head);
        let at = Jit::slot(pc);
        jit.t.blocks[number] = Block {
            pc: key,
            hash: slot.hash,
            head: head as u32,
            next: jit.t.heads[at],
            insns: slot.insns,
        };
        jit.t.heads[at] = number as u32 + 1;
        jit.t.context.valid[number] = 1;
        jit.any = true;
        let Some(made) = made else {
            // Not tried again until it changes.
            jit.stats.rejected += 1;
            jit.memory.close();
            return None;
        };
        jit.stats.blocks += 1;
        jit.memory.written(jit.used, made.end);
        jit.used = made.end;
        jit.called = made.called;
        if let Some(old) = old {
            jit.divert(old, head);
        }
        // Where it goes, if there is code for that already...
        let mode = key & NO_FLOAT;
        for &(site, to) in &made.exits[..made.n_exits] {
            match jit.find(to | mode) {
                Some(i) if jit.t.blocks[i].head != 0 => {
                    let head = jit.t.blocks[i].head as usize;
                    jit.divert(site as usize, head);
                }
                _ => {
                    let at = Jit::slot(to);
                    jit.t.links[jit.links] = Link {
                        pc: to | mode,
                        site,
                        next: jit.t.link_heads[at],
                    };
                    jit.links += 1;
                    jit.t.link_heads[at] = jit.links as u32;
                }
            }
        }
        // ...and what was waiting for this one. A link stays in its list: it is found again only if this block's source
        // changes, and then it may as well go straight to the new code.
        let mut next = jit.t.link_heads[at];
        while next != 0 {
            let link = jit.t.links[next as usize - 1];
            if link.pc == key {
                jit.divert(link.site as usize, head);
            }
            next = link.next;
        }
        jit.memory.close();
        Some(number)
    }
}

/// Native code did not find the page of an access: `what` is the distance to its last byte, and bit 0 for a write.
/// Returns whether it should look again.
#[inline(always)]
fn find_page<B: Bus>(c: *mut Context, addr: u32, what: u32) -> u32 {
    // SAFETY: `enter` has set the pointers, from references that it does not use until native code is back.
    let (bus, c) = unsafe { (&mut *(*c).bus.cast::<B>(), &mut *c) };
    c.misses += 1;
    let write = what & 1 != 0;
    let (page, at) = (addr & !(PAGE_SIZE as u32 - 1), addr % PAGE_SIZE as u32);
    if at + (what >> 1) >= PAGE_SIZE as u32 {
        return 0;
    }
    let Some(host) = bus.lend_page(page) else {
        return 0;
    };
    if bus.map_generation() != c.generation {
        return 0;
    }
    c.tlb[(addr >> 12) as usize & ((1 << TLB_BITS) - 1)] = Entry {
        read: page,
        write: if host.writable { page } else { 1 },
        offset: (host.memory.as_ptr() as u64).wrapping_sub(u64::from(page)),
    };
    u32::from(host.writable || !write)
}

/// Instruction `at` of `called` by the interpreter. Returns whether native code should leave; the state is then
/// what the run loop goes on from.
#[inline(always)]
fn interpret<B: Bus>(c: *mut Context, at: u32) -> u32 {
    // SAFETY: as in `find_page`. The instruction was put there with the code that asks for it.
    let (state, bus, owed, called, c) = unsafe {
        (
            &mut *(*c).state,
            &mut *(*c).bus.cast::<B>(),
            &mut *(*c).owed,
            *(*c).called.add(at as usize),
            &mut *c,
        )
    };
    c.calls += 1;
    state.pc = called.pc;
    let done = if called.float {
        c.record.settle(state, owed);
        state.settle(owed);
        if c.float_traps {
            slow_trapping(state, bus, called.op, called.insn)
        } else {
            state.execute(bus, called.op, called.insn)
        }
    } else {
        state.execute(bus, called.op, called.insn)
    };
    if let Err(stop) = done {
        c.stop = Some(stop);
        c.uncounted = true;
        return 1;
    }
    c.flush = called.op == Op::Icbi;
    let on = state.pc == called.pc.wrapping_add(4)
        && !c.flush
        && !(called.float && state.fpscr & MODE != GOOD)
        && bus.map_generation() == c.generation;
    u32::from(!on)
}

unix! {
    fn miss<B: Bus>(c: *mut Context, addr: u32, what: u32) -> u32 {
        find_page::<B>(c, addr, what)
    }
}
unix! {
    fn call<B: Bus>(c: *mut Context, at: u32, _: u32) -> u32 {
        interpret::<B>(c, at)
    }
}

/// The kinds that can be on record, by their number there less 1, and what is owed then.
const RECORDED: [(Kind, Arithmetic, bool); 17] = {
    use Arithmetic as A;
    const fn fused(subtract: bool, negate: bool) -> Arithmetic {
        A::MultiplyAdd { subtract, negate }
    }
    [
        (Kind::Fadd, A::Add, false),
        (Kind::Fsub, A::Subtract, false),
        (Kind::Fmul, A::Multiply, false),
        (Kind::Fdiv, A::Divide, false),
        (Kind::Fmadd, fused(false, false), false),
        (Kind::Fmsub, fused(true, false), false),
        (Kind::Fnmadd, fused(false, true), false),
        (Kind::Fnmsub, fused(true, true), false),
        (Kind::Fadds, A::Add, true),
        (Kind::Fsubs, A::Subtract, true),
        (Kind::Fmuls, A::Multiply, true),
        (Kind::Fdivs, A::Divide, true),
        (Kind::Fmadds, fused(false, false), true),
        (Kind::Fmsubs, fused(true, false), true),
        (Kind::Fnmadds, fused(false, true), true),
        (Kind::Fnmsubs, fused(true, true), true),
        (Kind::Frsp, A::Round, true),
    ]
};
/// [`Record::kind`] of `fctiwz`, whose operand is the first.
const WORD: u32 = u32::MAX;
