//! The 68040's paged MMU: table search, transparent translation, and a
//! software TLB in front of the bus.
//!
//! [`MmuBus`] is a [`VpBus`] that takes logical addresses and forwards
//! physical ones, so the op executor is the same code with translation on
//! or off. It never returns an error. A refused access records a [`Fault`],
//! and from then on reads give zero and writes are dropped, until the run
//! loop, which looks after every op, undoes the instruction and takes the
//! access error.
//!
//! The fast path is one tag compare. Everything unusual (a fault already
//! recorded, a locked cycle, MOVES, a restart with absorbed writes) is handled by
//! setting `mode` to a value no tag can hold, so the fast path misses and
//! costs nothing for the possibility.
//!
//! For a page that the bus lends (`VpBus::lend_page`) the entry has the host's address as well, and an access that
//! hits it does not call the bus. Whatever does call it may have changed the memory map (AUTOCONFIG, the overlay),
//! so all of that goes through `MmuBus`'s `out` or `translate`, which look at the map's generation.
//!
//! Semantics are the MC68040 User's Manual's chapter 3; m68k-rs (MIT) is
//! the differential oracle (`fuzz.rs`).

use core::ptr::NonNull;

use crate::bus::{HostPage, VpBus};
use crate::cpu::CpuState;

/// TLB granularity. An 8 KB guest page simply takes two entries.
const PAGE: u32 = 0xFFF;
const DATA_ENTRIES: usize = 256;
const CODE_ENTRIES: usize = 64;

// Low bits of a tag, below the page address.
const VALID: u32 = 1;
const SUPER: u32 = 2;
/// A `mode` that matches no tag, not even an empty one.
const NEVER: u32 = 0x800;

// Descriptor bits.
const W: u32 = 0x004;
const U: u32 = 0x008;
const M: u32 = 0x010;
const S: u32 = 0x080;

const TTR_E: u32 = 0x8000;
pub(crate) const TC_E: u32 = 0x8000;
const TC_8K: u32 = 0x4000;

#[derive(Clone, Copy, Debug)]
struct Entry {
    /// `page | VALID | SUPER?` where the access is allowed without a table
    /// search, zero where it is not. `write` stays zero until the page
    /// descriptor's M bit is set.
    read: u32,
    write: u32,
    phys: u32,
    /// Only a data entry's, and only as good as `Mmu::generation`.
    host: Option<HostPage>,
}

/// What native code looks in: all it needs of a page of plain memory that it may use, for one of user and supervisor.
/// 1, which no page's address is, stands for an access it may not make.
#[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
#[derive(Clone, Copy, Debug)]
#[repr(C)]
pub(crate) struct NativeEntry {
    pub(crate) read: u32,
    pub(crate) write: u32,
    /// The host's address less the guest's.
    pub(crate) offset: u64,
}
#[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
const NO_NATIVE: NativeEntry = NativeEntry {
    read: 1,
    write: 1,
    offset: 0,
};
#[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
pub(crate) const NATIVE_BITS: u32 = 10;
/// Before those, places for the pages of addresses that are constants in the code, found when that is translated. Page 0 has the
/// address of ExecBase, which every program reads, and would take turns with the first page of fast RAM.
#[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
pub(crate) const FIXED_PAGES: usize = 16;
#[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
pub(crate) fn fixed_slot(addr: u32) -> usize {
    ((addr >> 12) ^ (addr >> 20)) as usize % FIXED_PAGES
}

const EMPTY: Entry = Entry {
    read: 0,
    write: 0,
    phys: 0,
    host: None,
};

/// An access the MMU refused, with what the format 7 frame reports: the
/// operand as the instruction asked for it, whichever part of it was refused
/// (M68040UM 8.4.6.2, 8.4.6.4).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fault {
    addr: u32,
    data: u32,
    size: u32,
    write: bool,
    fc: u8,
    locked: bool,
    /// On the second page of an operand that crosses a page.
    tail: bool,
    /// Raised by exception entry itself: a double bus fault.
    pub(crate) fatal: bool,
    /// What a read-modify-write had read from there.
    old: (u32, u8),
}

/// A refused write. If its handler clears WB3S.V, the instruction is
/// restarted but this write is taken as done, and the instruction reads
/// there what it read the first time, not what the handler stored since.
#[derive(Clone, Copy, Debug)]
struct Absorbed {
    addr: u32,
    size: u32,
    /// What the instruction had read from there, and which of the bytes
    /// (bit 0 for the lowest address) that covers.
    old: u32,
    known: u8,
    /// Only the second page refused it, so its bytes on the first are stored
    /// whatever the handler did.
    tail: bool,
}

const NO_WRITE: Absorbed = Absorbed {
    addr: 0,
    size: 0,
    old: 0,
    known: 0,
    tail: false,
};

/// The most writes one instruction can have refused one at a time: FSAVE of
/// a busy frame, 25 longs.
const MAX_ABSORBED: usize = 25;

/// What an access error left unfinished. An address alone does not say
/// which instruction is meant: tasks share code, and handlers fault too.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Context {
    pc: u32,
    sp: u32,
    root: u32,
    supervisor: bool,
}

/// An instruction with a refused write, until it completes.
#[derive(Clone, Copy, Debug)]
struct Restart {
    context: Option<Context>,
    /// An RTE went back to it, but an exception came first. So the return
    /// from that one continues it, whatever its frame.
    displaced: bool,
    refused: Option<Absorbed>,
    writes: [Absorbed; MAX_ABSORBED],
    n: usize,
    /// When it was made: the lowest is the oldest.
    made: u64,
}

const NO_RESTART: Restart = Restart {
    context: None,
    displaced: false,
    refused: None,
    writes: [NO_WRITE; MAX_ABSORBED],
    n: 0,
    made: 0,
};

/// How many can be unfinished at once, over all tasks and nested handlers.
/// Past that the oldest is forgotten.
const MAX_RESTARTS: usize = 8;

#[derive(Clone, Debug)]
pub struct Mmu {
    /// Translation is on: TC.E, as of the last [`Mmu::sync`].
    pub(crate) on: bool,
    tc: u32,
    urp: u32,
    srp: u32,
    ttr: [u32; 4],
    data: [Entry; DATA_ENTRIES],
    code: [Entry; CODE_ENTRIES],
    /// The memory map that the pages in `data` were lent under.
    pub(crate) generation: u64,
    /// By S. Emptied whenever `data` is, and otherwise independent of it.
    #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
    pub(crate) native: [[NativeEntry; FIXED_PAGES + (1 << NATIVE_BITS)]; 2],
    /// Counts what empties `code`: whatever changes what an address means.
    #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
    pub(crate) syncs: u64,

    mode: u32,
    supervisor: bool,
    /// Function code MOVES imposes on its operand.
    space: Option<u8>,
    locked: bool,
    /// The operand being accessed in parts because it crosses a page: address,
    /// size and, of a write, value.
    whole: Option<(u32, u32, u32)>,
    tail: bool,
    in_exception: bool,
    pub(crate) fault: Option<Fault>,
    restarts: [Restart; MAX_RESTARTS],
    /// Restarts made so far.
    made: u64,
    /// The restart an RTE has just gone back to. Only the very next
    /// instruction may continue it. If an exception gets there first, it
    /// takes another RTE; without one, the handler gave up on it.
    armed: Option<usize>,
    /// The one the instruction now running continues.
    live: Option<usize>,
    /// What this instruction read from an operand it is going to write:
    /// address, size (0 for none) and value.
    operand: (u32, u32, u64),
    /// Parts of a split write that were allowed when a later one was not:
    /// physical address, value and size. m68k-rs stores them.
    #[cfg(test)]
    pub(crate) withheld: ([(u32, u32, u32); 4], usize),

    /// While decoding: the page the block started in, whether this is its
    /// first instruction (the only one allowed to leave that page), where
    /// it went, and whether a later one was turned away.
    home: u32,
    first: bool,
    second: Option<u32>,
    cut: bool,
}

impl Mmu {
    pub(crate) const fn new() -> Self {
        Mmu {
            on: false,
            tc: 0,
            urp: 0,
            srp: 0,
            ttr: [0; 4],
            data: [EMPTY; DATA_ENTRIES],
            code: [EMPTY; CODE_ENTRIES],
            generation: 0,
            #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
            native: [[NO_NATIVE; FIXED_PAGES + (1 << NATIVE_BITS)]; 2],
            #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
            syncs: 0,
            mode: NEVER,
            supervisor: true,
            space: None,
            locked: false,
            whole: None,
            tail: false,
            in_exception: false,
            fault: None,
            restarts: [NO_RESTART; MAX_RESTARTS],
            made: 0,
            armed: None,
            live: None,
            operand: (0, 0, 0),
            #[cfg(test)]
            withheld: ([(0, 0, 0); 4], 0),
            home: 0,
            first: false,
            second: None,
            cut: false,
        }
    }

    /// Take over the control registers and drop every cached translation.
    /// Returns whether translation was switched on or off.
    pub(crate) fn sync(&mut self, cpu: &CpuState) -> bool {
        let was = self.on;
        self.on = cpu.mmu_present && cpu.tc & TC_E != 0;
        (self.tc, self.urp, self.srp, self.ttr) = (cpu.tc, cpu.urp, cpu.srp, cpu.ttr);
        self.forget_data();
        self.code.fill(EMPTY);
        #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
        {
            self.syncs += 1;
        }
        was != self.on
    }

    /// The memory map is `generation`'s now, and pages lent under another go back.
    #[inline(always)]
    pub(crate) fn see_map(&mut self, generation: u64) {
        if generation != self.generation {
            self.forget_pages(generation);
        }
    }

    #[cold]
    #[inline(never)]
    fn forget_pages(&mut self, generation: u64) {
        self.generation = generation;
        // Not `host` alone: a hit would then go to the bus for good.
        self.forget_data();
    }

    fn forget_data(&mut self) {
        self.data.fill(EMPTY);
        #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
        self.native.iter_mut().for_each(|t| t.fill(NO_NATIVE));
    }

    /// The next instruction may continue one that an access error interrupted.
    #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
    pub(crate) fn armed(&self) -> bool {
        self.armed.is_some()
    }

    fn set_mode(&mut self) {
        let special =
            self.fault.is_some() || self.locked || self.space.is_some() || self.live.is_some();
        self.mode = match (special, self.supervisor) {
            (true, _) => NEVER,
            (_, true) => VALID | SUPER,
            _ => VALID,
        };
    }

    /// Start something other than an instruction that accesses memory.
    #[inline(always)]
    pub(crate) fn begin(&mut self, supervisor: bool) {
        self.supervisor = supervisor;
        self.in_exception = false;
        self.locked = false;
        self.live = None;
        self.mode = if supervisor { VALID | SUPER } else { VALID };
        self.operand.1 = 0;
    }

    /// Start the instruction at `pc`.
    #[inline(always)]
    pub(crate) fn begin_instruction(&mut self, supervisor: bool, pc: u32, sp: u32) {
        self.begin(supervisor);
        if self.armed.is_some() {
            self.resume(supervisor, pc, sp);
        }
    }

    #[cold]
    #[inline(never)]
    fn resume(&mut self, supervisor: bool, pc: u32, sp: u32) {
        if !self.armed_for(supervisor, pc, sp) {
            if let Some(i) = self.armed.take() {
                self.restarts[i].displaced = true;
            }
        }
        self.live = self.armed;
        self.set_mode();
    }

    /// Whether the instruction at `pc` continues the armed restart. No
    /// interrupt may be taken before it: that could switch tasks for good.
    pub(crate) fn armed_for(&self, supervisor: bool, pc: u32, sp: u32) -> bool {
        self.armed
            .is_some_and(|i| self.restarts[i].context == Some(self.context(supervisor, pc, sp)))
    }

    fn context(&self, supervisor: bool, pc: u32, sp: u32) -> Context {
        Context {
            pc,
            sp,
            root: if supervisor { self.srp } else { self.urp },
            supervisor,
        }
    }

    /// The instruction finished without a fault, or left for the host.
    #[inline(always)]
    pub(crate) fn retired(&mut self) {
        if let Some(i) = self.live.take() {
            // An RTE that was itself restarted has just armed another.
            self.armed = self.armed.filter(|&armed| armed != i);
            self.restarts[i].context = None;
        }
    }

    /// The instruction in `context` was refused an access: `write`, unless
    /// it was a read.
    fn suspend(&mut self, context: Context, write: Option<Absorbed>) {
        self.armed = None;
        let i = match self.live.take() {
            Some(i) => i,
            None => {
                // Anything left from an earlier run of it is stale.
                let stale = |r: &Restart| r.context == Some(context);
                if let Some(i) = self.restarts.iter().position(stale) {
                    self.restarts[i].context = None;
                }
                if write.is_none() {
                    return;
                }
                let age = |&i: &usize| {
                    let r = &self.restarts[i];
                    (r.context.is_some(), r.made)
                };
                let i = (0..MAX_RESTARTS).min_by_key(age).unwrap_or(0);
                self.made += 1;
                self.restarts[i].made = self.made;
                self.restarts[i].n = 0;
                i
            }
        };
        let r = &mut self.restarts[i];
        r.context = Some(context);
        r.refused = write;
        r.displaced = false;
    }

    /// RTE to `context`, from an access error if `fault`. `absorbed` is the
    /// address of a write that its handler disposed of.
    fn restart(&mut self, context: Context, fault: bool, absorbed: Option<u32>) {
        let known = |r: &Restart| r.context == Some(context);
        let i = match (self.restarts.iter().position(known), absorbed) {
            (Some(i), _) => i,
            (None, None) => return,
            (None, Some(addr)) => {
                // The handler moved the stack, or made the frame up.
                let write = Absorbed { addr, ..NO_WRITE };
                self.suspend(context, Some(write));
                match self.restarts.iter().position(known) {
                    Some(i) => i,
                    None => return,
                }
            }
        };
        let r = &mut self.restarts[i];
        if !fault && !r.displaced {
            return; // Given up on: only the place is the same.
        }
        r.displaced = false;
        if let Some(addr) = absorbed {
            let write = r.refused.filter(|w| w.addr == addr);
            if r.n < MAX_ABSORBED {
                r.writes[r.n] = write.unwrap_or(Absorbed { addr, ..NO_WRITE });
                r.n += 1;
            }
        }
        r.refused = None;
        if r.n == 0 {
            r.context = None;
        } else {
            self.armed = Some(i);
        }
    }

    /// The processor was reset: nothing will be returned to.
    pub(crate) fn reset(&mut self) {
        self.restarts = [NO_RESTART; MAX_RESTARTS];
        self.armed = None;
        self.live = None;
    }

    fn absorbed(&self) -> &[Absorbed] {
        self.live.map_or(&[], |i| {
            let r = &self.restarts[i];
            &r.writes[..r.n]
        })
    }

    fn absorbed_at(&self, addr: u32) -> Option<&Absorbed> {
        self.absorbed().iter().find(|a| a.addr == addr)
    }

    /// `v`, just read from memory, with any absorbed write's bytes as they
    /// were before its handler ran.
    fn before_absorbed(&self, addr: u32, size: u32, mut v: u32) -> u32 {
        for a in self.absorbed() {
            for i in 0..size {
                let k = addr.wrapping_add(i).wrapping_sub(a.addr);
                if k < a.size && a.known & 1 << k != 0 {
                    let byte = a.old >> ((a.size - 1 - k) * 8) & 0xFF;
                    let shift = (size - 1 - i) * 8;
                    v = v & !(0xFF << shift) | byte << shift;
                }
            }
        }
        v
    }

    /// What the noted operand says of the `size` bytes at `addr`, as
    /// [`Absorbed`] has it.
    fn operand_part(&self, addr: u32, size: u32) -> (u32, u8) {
        let (base, len, v) = self.operand;
        (0..size).fold((0, 0), |(old, known), i| {
            let k = addr.wrapping_add(i).wrapping_sub(base);
            if k < len {
                let byte = (v >> ((len - 1 - k) * 8)) as u8;
                (old << 8 | byte as u32, known | 1 << i)
            } else {
                (old << 8, known)
            }
        })
    }

    /// Of a data access.
    fn function_code(&self) -> u8 {
        self.space.unwrap_or(if self.supervisor { 5 } else { 1 })
    }

    fn page_mask(&self) -> u32 {
        if self.tc & TC_8K != 0 {
            0x1FFF
        } else {
            0xFFF
        }
    }

    fn transparent(&self, addr: u32, supervisor: bool, code: bool) -> Option<u32> {
        let pair = if code { &self.ttr[..2] } else { &self.ttr[2..] };
        pair.iter().copied().find(|&t| {
            let ignore = t >> 16 & 0xFF;
            t & TTR_E != 0
                && ((addr ^ t) >> 24) & !ignore == 0
                && match t >> 13 & 3 {
                    0 => !supervisor,
                    1 => supervisor,
                    _ => true,
                }
        })
    }
}

/// Result of a table search that ended on a resident page.
struct Walk {
    desc: u32,
    protected: bool,
}

/// Three-level table search, setting U and M on the way as the processor
/// does. `None` when a descriptor is invalid.
fn walk<B: VpBus>(bus: &mut B, mmu: &Mmu, addr: u32, sup: bool, write: bool) -> Option<Walk> {
    let mark = |bus: &mut B, at: u32, desc: u32, bits: u32| {
        if desc & bits != bits {
            bus.write32(at, desc | bits);
        }
        desc | bits
    };
    let root = if sup { mmu.srp } else { mmu.urp };
    let at = (root & !0x1FF) + (addr >> 25) * 4;
    let a = bus.read32(at);
    if a & 2 == 0 {
        return None;
    }
    mark(bus, at, a, U);
    let at = (a & !0x1FF) + (addr >> 18 & 0x7F) * 4;
    let b = bus.read32(at);
    if b & 2 == 0 {
        return None;
    }
    mark(bus, at, b, U);
    let mut at = if mmu.tc & TC_8K != 0 {
        (b & !0x7F) + (addr >> 13 & 0x1F) * 4
    } else {
        (b & !0xFF) + (addr >> 12 & 0x3F) * 4
    };
    let mut page = bus.read32(at);
    if page & 3 == 2 {
        at = page & !3;
        page = bus.read32(at);
        // What an indirect descriptor names must be a page descriptor;
        // another indirection is taken as one, as m68k-rs does.
    }
    if page & 3 == 0 {
        return None;
    }
    let protected = (a | b | page) & W != 0;
    let modifies = write && !protected && (sup || page & S == 0);
    let desc = mark(bus, at, page, if modifies { U | M } else { U });
    Some(Walk { desc, protected })
}

pub(crate) struct MmuBus<'a, B> {
    pub(crate) bus: &'a mut B,
    pub(crate) mmu: &'a mut Mmu,
}

impl<B: VpBus> MmuBus<'_, B> {
    /// Call the bus for an access that may be a device's.
    #[inline(always)]
    fn out<T>(&mut self, f: impl FnOnce(&mut B) -> T) -> T {
        let v = f(self.bus);
        self.mmu.see_map(self.bus.map_generation());
        v
    }

    /// Physical address for one access that lies within a page.
    fn translate(&mut self, addr: u32, write: bool, sup: bool, code: bool) -> Option<u32> {
        let tag = addr & !PAGE | if sup { VALID | SUPER } else { VALID };
        let i = (addr >> 12) as usize;
        let slot = if code {
            &self.mmu.code[i % CODE_ENTRIES]
        } else {
            &self.mmu.data[i % DATA_ENTRIES]
        };
        if (if write { slot.write } else { slot.read }) == tag {
            return Some(slot.phys | addr & PAGE);
        }
        let entry = if let Some(ttr) = self.mmu.transparent(addr, sup, code) {
            if write && ttr & W != 0 {
                return None;
            }
            Entry {
                read: tag,
                write: if ttr & W == 0 { tag } else { 0 },
                phys: addr & !PAGE,
                host: None,
            }
        } else {
            let w = walk(self.bus, self.mmu, addr, sup, write);
            // It writes, and a guest can have its tables anywhere.
            self.mmu.see_map(self.bus.map_generation());
            let w = w?;
            if write && w.protected || !sup && w.desc & S != 0 {
                return None;
            }
            let mask = self.mmu.page_mask();
            Entry {
                read: tag,
                write: if w.desc & M != 0 && !w.protected {
                    tag
                } else {
                    0
                },
                phys: (w.desc & !mask | addr & mask) & !PAGE,
                host: None,
            }
        };
        if code {
            self.mmu.code[i % CODE_ENTRIES] = entry;
        } else {
            // `see_map` has been called since the bus was: `lend_page` is of the map that the entries are.
            self.mmu.data[i % DATA_ENTRIES] = Entry {
                host: self.bus.lend_page(entry.phys),
                ..entry
            };
        }
        Some(entry.phys | addr & PAGE)
    }

    /// Let native code use the page that `addr` is in. False if it may not, or it is not plain memory: then the
    /// interpreter makes the access, with all that belongs to it.
    #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
    pub(crate) fn fill_native(&mut self, addr: u32, write: bool, sup: bool, fixed: bool) -> bool {
        let page = addr & !PAGE;
        let generation = self.mmu.generation;
        let (host, writable) = if self.mmu.on {
            if self.translate(addr, write, sup, false).is_none() {
                return false;
            }
            let e = &self.mmu.data[(addr >> 12) as usize % DATA_ENTRIES];
            (e.host, e.write & !PAGE == page && e.write & VALID != 0)
        } else {
            (self.bus.lend_page(page), true)
        };
        // The search for the page writes, and may have changed the memory map.
        let Some(host) = host.filter(|_| self.mmu.generation == generation) else {
            return false;
        };
        let writable = writable && host.write.is_some();
        let slot = if fixed {
            fixed_slot(addr)
        } else {
            FIXED_PAGES + (addr >> 12) as usize % (1 << NATIVE_BITS)
        };
        self.mmu.native[sup as usize][slot] = NativeEntry {
            read: page,
            write: if writable { page } else { 1 },
            offset: (host.read.as_ptr() as u64).wrapping_sub(u64::from(page)),
        };
        writable || !write
    }

    /// Where the instruction at `pc` is in physical memory, if it may be run. Nothing is recorded if not.
    #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
    pub(crate) fn find_code(&mut self, pc: u32, sup: bool) -> Option<u32> {
        if !self.mmu.on {
            return Some(pc);
        }
        self.translate(pc, false, sup, true)
    }

    /// Where a locked read-modify-write can be one operation of the host's. `None`: reading and then writing finds out
    /// what there is to find, faults among it.
    fn locked_address(&mut self, addr: u32) -> Option<u32> {
        let fc = self.mmu.function_code();
        if self.mmu.fault.is_some() || self.mmu.live.is_some() || fc & 3 == 2 {
            return None;
        }
        self.translate(addr, true, fc & 4 != 0, false)
    }

    /// Translate a data access, recording the fault if it is refused.
    fn operand(&mut self, addr: u32, size: u32, write: bool, data: u32) -> Option<u32> {
        let fc = self.mmu.function_code();
        // A locked cycle needs write permission from its first read.
        let needs_write = write || self.mmu.locked;
        let phys = self.translate(addr, needs_write, fc & 4 != 0, fc & 3 == 2);
        if phys.is_none() {
            self.refuse(addr, size, write, data, fc);
        }
        phys
    }

    fn refuse(&mut self, addr: u32, size: u32, write: bool, data: u32, fc: u8) {
        let (addr, size, data) = self.mmu.whole.unwrap_or((addr, size, data));
        self.mmu.fault = Some(Fault {
            addr,
            data,
            size,
            write,
            fc,
            locked: self.mmu.locked,
            tail: self.mmu.tail,
            fatal: self.mmu.in_exception,
            old: if write {
                self.mmu.operand_part(addr, size)
            } else {
                (0, 0)
            },
        });
        self.mmu.set_mode();
    }

    fn crosses(&self, addr: u32, size: u32) -> bool {
        let mask = self.mmu.page_mask();
        (addr & mask) + size - 1 > mask
    }

    /// Access an operand in parts, if it crosses a page.
    fn whole<T>(&mut self, addr: u32, size: u32, data: u32, f: impl FnOnce(&mut Self) -> T) -> T {
        self.mmu.whole = self.crosses(addr, size).then_some((addr, size, data));
        let v = f(self);
        self.mmu.whole = None;
        v
    }

    /// Run the second half of an operand that crosses a page.
    fn tail<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let outer = core::mem::replace(&mut self.mmu.tail, true);
        let v = f(self);
        self.mmu.tail = outer;
        v
    }

    #[cold]
    #[inline(never)]
    fn slow_read(&mut self, addr: u32, size: u32) -> u32 {
        self.whole(addr, size, 0, |b| b.read_parts(addr, size))
    }

    fn read_parts(&mut self, addr: u32, size: u32) -> u32 {
        if self.mmu.fault.is_some() {
            return 0;
        }
        if size > 1 && self.crosses(addr, size) {
            let half = size / 2;
            let hi = self.read_parts(addr, half);
            let lo = self.tail(|b| b.read_parts(addr.wrapping_add(half), half));
            return hi << (half * 8) | lo;
        }
        let v = match (self.operand(addr, size, false, 0), size) {
            (None, _) => return 0,
            (Some(p), 1) => self.out(|b| b.read8(p)) as u32,
            (Some(p), 2) => self.out(|b| b.read16(p)) as u32,
            (Some(p), _) => self.out(|b| b.read32(p)),
        };
        if self.mmu.live.is_some() {
            self.mmu.before_absorbed(addr, size, v)
        } else {
            v
        }
    }

    #[cold]
    #[inline(never)]
    fn slow_write(&mut self, addr: u32, v: u32, size: u32) {
        #[cfg(test)]
        if !self.mmu.in_exception && self.mmu.fault.is_none() {
            self.mmu.withheld.1 = 0;
        }
        // Check every part before storing any. A read-modify-write that is
        // restarted must not find its own first half already changed.
        if self.crosses(addr, size) {
            self.write_operand(addr, v, size, false);
        }
        self.write_operand(addr, v, size, true);
    }

    /// Store an operand, or only see whether it may be stored.
    fn write_operand(&mut self, addr: u32, v: u32, size: u32, store: bool) {
        match self.mmu.absorbed_at(addr) {
            None => self.whole(addr, size, v, |b| b.write_parts(addr, v, size, store)),
            Some(a) if a.tail && store => {
                let last = addr | self.mmu.page_mask();
                self.write_head(addr, v, size, last)
            }
            Some(_) => {}
        }
    }

    /// Store what an operand has up to `last`, the end of its first page. The
    /// handler took over the rest.
    fn write_head(&mut self, addr: u32, v: u32, size: u32, last: u32) {
        // After a fault, `v` may come from a read that was refused.
        if self.mmu.fault.is_some() || addr > last || addr & !PAGE != last & !PAGE {
            return;
        }
        if size - 1 > last - addr {
            let half = size / 2;
            self.write_head(addr, v >> (half * 8), half, last);
            self.write_head(addr.wrapping_add(half), v, half, last);
            return;
        }
        let fc = self.mmu.function_code();
        // Allowed before the fault. If the handler forbade it since, let it be:
        // this write has had its access error.
        if let Some(p) = self.translate(addr, true, fc & 4 != 0, fc & 3 == 2) {
            self.store(p, v, size);
        }
    }

    fn store(&mut self, p: u32, v: u32, size: u32) {
        match size {
            1 => self.out(|b| b.write8(p, v as u8)),
            2 => self.out(|b| b.write16(p, v as u16)),
            _ => self.out(|b| b.write32(p, v)),
        }
    }

    /// Store each part that lies within a page, or only see whether it may
    /// be stored.
    fn write_parts(&mut self, addr: u32, v: u32, size: u32, store: bool) {
        if self.mmu.fault.is_some() {
            return;
        }
        if size > 1 && self.crosses(addr, size) {
            let half = size / 2;
            self.write_parts(addr, v >> (half * 8), half, store);
            self.tail(|b| b.write_parts(addr.wrapping_add(half), v, half, store));
            return;
        }
        let v = if size < 4 {
            v & ((1 << (size * 8)) - 1)
        } else {
            v
        };
        let Some(p) = self.operand(addr, size, true, v) else {
            return;
        };
        if !store {
            #[cfg(test)]
            if !self.mmu.in_exception {
                let (parts, n) = &mut self.mmu.withheld;
                parts[*n] = (p, v, size);
                *n += 1;
            }
            return;
        }
        self.store(p, v, size);
    }

    /// Fast path: both ends of the access are in the page the entry holds. The physical address, and the host's if
    /// the page is lent.
    #[inline(always)]
    fn hit(&self, addr: u32, last: u32, write: bool) -> Option<(u32, Option<NonNull<u8>>)> {
        let e = &self.mmu.data[(addr >> 12) as usize % DATA_ENTRIES];
        let tag = if write { e.write } else { e.read };
        if tag != addr.wrapping_add(last) & !PAGE | self.mmu.mode {
            return None;
        }
        let page = match e.host {
            Some(page) if write => page.write,
            Some(page) => Some(page.read),
            None => None,
        };
        // SAFETY: `addr & PAGE` is within the page.
        let host = page.map(|p| unsafe { p.add((addr & PAGE) as usize) });
        Some((e.phys | addr & PAGE, host))
    }

    /// Physical address of an instruction word, or `None` with the fault
    /// recorded.
    #[inline(always)]
    pub(crate) fn code_addr(&mut self, addr: u32) -> Option<u32> {
        let sup = self.mmu.supervisor;
        let e = &self.mmu.code[(addr >> 12) as usize % CODE_ENTRIES];
        if e.read == addr & !PAGE | if sup { VALID | SUPER } else { VALID } {
            return Some(e.phys | addr & PAGE);
        }
        let phys = self.translate(addr, false, sup, true);
        if phys.is_none() {
            self.refuse(addr, 2, false, 0, if sup { 6 } else { 2 });
        }
        phys
    }

    /// Where the block just decoded continued on another page, if it did.
    pub(crate) fn second_page(&self) -> Option<u32> {
        self.mmu.second
    }
}

impl<B: VpBus> VpBus for MmuBus<'_, B> {
    #[inline(always)]
    fn read8(&mut self, addr: u32) -> u8 {
        match self.hit(addr, 0, false) {
            // SAFETY: `hit` says that all of it is in a page that is lent now.
            Some((_, Some(p))) => unsafe { p.read_volatile() },
            Some((p, None)) => self.out(|b| b.read8(p)),
            None => self.slow_read(addr, 1) as u8,
        }
    }
    #[inline(always)]
    fn read16(&mut self, addr: u32) -> u16 {
        match self.hit(addr, 1, false) {
            // SAFETY: `hit` says that all of it is in a page that is lent now.
            Some((_, Some(p))) => u16::from_be_bytes(unsafe { p.cast().read_volatile() }),
            Some((p, None)) => self.out(|b| b.read16(p)),
            None => self.slow_read(addr, 2) as u16,
        }
    }
    #[inline(always)]
    fn read32(&mut self, addr: u32) -> u32 {
        match self.hit(addr, 3, false) {
            // SAFETY: `hit` says that all of it is in a page that is lent now.
            Some((_, Some(p))) => u32::from_be_bytes(unsafe { p.cast().read_volatile() }),
            Some((p, None)) => self.out(|b| b.read32(p)),
            None => self.slow_read(addr, 4),
        }
    }
    #[inline(always)]
    fn write8(&mut self, addr: u32, value: u8) {
        match self.hit(addr, 0, true) {
            // SAFETY: as in `read8`.
            Some((_, Some(p))) => unsafe { p.write_volatile(value) },
            Some((p, None)) => self.out(|b| b.write8(p, value)),
            None => self.slow_write(addr, value as u32, 1),
        }
    }
    #[inline(always)]
    fn write16(&mut self, addr: u32, value: u16) {
        match self.hit(addr, 1, true) {
            // SAFETY: as in `read8`.
            Some((_, Some(p))) => unsafe { p.cast().write_volatile(value.to_be_bytes()) },
            Some((p, None)) => self.out(|b| b.write16(p, value)),
            None => self.slow_write(addr, value as u32, 2),
        }
    }
    #[inline(always)]
    fn write32(&mut self, addr: u32, value: u32) {
        match self.hit(addr, 3, true) {
            // SAFETY: as in `read8`.
            Some((_, Some(p))) => unsafe { p.cast().write_volatile(value.to_be_bytes()) },
            Some((p, None)) => self.out(|b| b.write32(p, value)),
            None => self.slow_write(addr, value, 4),
        }
    }

    fn fetch16(&mut self, addr: u32) -> u16 {
        if self.mmu.fault.is_some() || self.mmu.cut {
            return 0;
        }
        let away = addr & !PAGE != self.mmu.home;
        if away && !self.mmu.first {
            self.mmu.cut = true;
            return 0;
        }
        let Some(p) = self.code_addr(addr) else {
            return 0;
        };
        if away {
            self.mmu.second = Some(p & !PAGE);
        }
        self.bus.fetch16(p)
    }
    fn fetch_begin(&mut self, pc: u32, first: bool) -> bool {
        if first {
            self.mmu.home = pc & !PAGE;
            self.mmu.second = None;
        }
        self.mmu.first = first;
        self.mmu.cut = false;
        first || pc & !PAGE == self.mmu.home
    }
    fn fetch_ok(&mut self) -> bool {
        self.mmu.fault.is_none() && !self.mmu.cut
    }

    fn interrupt_acknowledge(&mut self, level: u8) -> Option<u8> {
        self.out(|b| b.interrupt_acknowledge(level))
    }
    fn read_control(&mut self, reg: u16) -> Option<u32> {
        self.out(|b| b.read_control(reg))
    }
    fn write_control(&mut self, reg: u16, value: u32) {
        self.out(|b| b.write_control(reg, value));
    }
    fn reset_devices(&mut self) {
        self.out(|b| b.reset_devices());
        // As `see_map` does when the host's map changes. Not every host's does here, and all have to go on alike, or
        // a recording could not be replayed. RESET leaves a 68040 as it is, so where code is stays known: a restart
        // may need that to reach the ROM, its tables being gone.
        self.mmu.forget_data();
    }
    fn resets_when_halted(&mut self) -> bool {
        self.bus.resets_when_halted()
    }
    fn take_boundary_request(&mut self) -> bool {
        self.bus.take_boundary_request()
    }
    fn beside_another(&self) -> bool {
        self.bus.beside_another()
    }

    fn set_supervisor(&mut self, on: bool) {
        self.mmu.supervisor = on;
        self.mmu.set_mode();
    }
    fn begin_exception(&mut self) {
        self.mmu.in_exception = true;
    }
    fn lock(&mut self) {
        self.mmu.locked = true;
        self.mmu.set_mode();
    }
    fn stand_alone(&mut self, begin: bool) {
        self.bus.stand_alone(begin);
    }
    fn set_space(&mut self, fc: Option<u8>) {
        self.mmu.space = fc;
        self.mmu.set_mode();
    }
    fn tas(&mut self, addr: u32) -> Option<u8> {
        let phys = self.locked_address(addr)?;
        self.out(|b| b.tas(phys))
    }
    fn cas(&mut self, addr: u32, size: u32, want: u32, new: u32) -> Option<u32> {
        let phys = self.locked_address(addr)?;
        self.out(|b| b.cas(phys, size, want, new))
    }
    #[inline(always)]
    fn note_operand(&mut self, addr: u32, size: u32, value: u64) {
        self.mmu.operand = (addr, size, value);
    }
    fn write_odd(&mut self, addr: u32, size: u32, value: u64) {
        let last = addr.wrapping_add(size - 1);
        #[cfg(test)]
        if !self.mmu.in_exception && self.mmu.fault.is_none() {
            self.mmu.withheld.1 = 0;
        }
        for store in [false, true] {
            self.write_operand(addr, (value >> 8) as u32, size - 1, store);
            self.write_operand(last, value as u32, 1, store);
        }
    }
    #[inline(always)]
    fn faulted(&self) -> bool {
        self.mmu.fault.is_some()
    }
    fn restart(&mut self, sup: bool, pc: u32, sp: u32, fault: bool, absorbed: Option<u32>) {
        let context = self.mmu.context(sup, pc, sp);
        self.mmu.restart(context, fault, absorbed);
    }

    fn ptest(&mut self, addr: u32, fc: u8, write: bool) -> u32 {
        const T: u32 = 2;
        const R: u32 = 1;
        /// G, U1, U0, S, CM and M come from the page descriptor.
        const FIELDS: u32 = 0x07F0;
        let sup = fc & 4 != 0;
        if self.mmu.transparent(addr, sup, fc & 3 == 2).is_some() {
            return T | R;
        }
        let w = walk(self.bus, self.mmu, addr, sup, write);
        self.mmu.see_map(self.bus.map_generation());
        match w {
            Some(w) => {
                let protect = if w.protected { W } else { 0 };
                w.desc & !PAGE | w.desc & FIELDS | protect | R
            }
            None => 0,
        }
    }
}

/// Take the access error for the recorded fault. The caller has already
/// put the registers back as they were before the instruction at
/// `cpu.ppc`, which is what RTE restarts.
#[cold]
#[inline(never)]
pub(crate) fn access_error<B: VpBus>(cpu: &mut CpuState, t: &mut MmuBus<'_, B>) {
    let Some(f) = t.mmu.fault.take() else {
        return;
    };
    t.mmu.space = None;
    t.mmu.locked = false;
    t.mmu.tail = false;
    if f.fatal {
        cpu.halt();
        return;
    }
    let write = f.write.then_some(Absorbed {
        addr: f.addr,
        size: f.size,
        old: f.old.0,
        known: f.old.1,
        tail: f.tail,
    });
    let context = t.mmu.context(cpu.supervisor(), cpu.ppc, cpu.r[15]);
    t.mmu.suspend(context, write);
    let sr = cpu.sr();
    cpu.enter_supervisor();
    t.set_supervisor(true);
    t.begin_exception();

    let size = match f.size {
        1 => 0x20,
        2 => 0x40,
        _ => 0,
    };
    let fc = f.fc as u16 & 7;
    let status = (f.tail as u16) << 11
        | 0x0400 // the MMU, not the bus, refused it
        | (f.locked as u16) << 9
        | ((!f.write) as u16) << 8
        | size
        | fc;
    // A refused write is pending in write-back slot 3.
    let (wb3s, wb3a, wb3d) = if f.write {
        (0x80 | size | fc, f.addr, f.data)
    } else {
        (0, 0, 0)
    };
    for v in [0, 0, 0, 0, 0, 0, 0, wb3d, wb3a, f.addr] {
        cpu.push32(t, v);
    }
    for v in [0, 0, wb3s, status] {
        cpu.push16(t, v);
    }
    cpu.push32(t, f.addr);
    cpu.push16(t, 0x7000 | 2 << 2);
    cpu.push32(t, cpu.ppc);
    cpu.push16(t, sr);
    cpu.pc = t.read32(cpu.vbr.wrapping_add(2 << 2));
    if t.mmu.fault.take().is_some() || cpu.pc & 1 != 0 {
        cpu.halt();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WRITE: Absorbed = Absorbed {
        addr: 0x5000,
        size: 4,
        old: 0,
        known: 0,
        tail: false,
    };

    fn at(pc: u32) -> Context {
        Context {
            pc,
            sp: 0x4000,
            root: 0,
            supervisor: false,
        }
    }

    fn skips(mmu: &mut Mmu, pc: u32) -> bool {
        mmu.begin_instruction(false, pc, 0x4000);
        mmu.absorbed_at(WRITE.addr).is_some()
    }

    #[test]
    fn the_oldest_restart_is_replaced() {
        let mut mmu = Mmu::new();
        for pc in 0..MAX_RESTARTS as u32 {
            mmu.suspend(at(pc), Some(WRITE));
        }
        // The first completes, and its slot goes to a newer one.
        mmu.restart(at(0), true, Some(WRITE.addr));
        assert!(skips(&mut mmu, 0));
        mmu.retired();
        mmu.suspend(at(100), Some(WRITE));
        // Full: this must replace 1, the oldest, and nothing else.
        mmu.suspend(at(101), Some(WRITE));
        let kept = mmu.restarts.map(|r| r.context.map_or(0, |c| c.pc));
        assert_eq!(kept, [100, 101, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn only_the_next_instruction_continues_a_restart() {
        let mut mmu = Mmu::new();
        mmu.suspend(at(8), Some(WRITE));
        mmu.restart(at(8), true, Some(WRITE.addr));
        // An exception comes first, and its handler returns.
        assert!(!skips(&mut mmu, 2));
        mmu.restart(at(8), false, None);
        assert!(skips(&mut mmu, 8));
        // Refused again: a page the handler supplies keeps what was done.
        mmu.suspend(at(8), Some(WRITE));
        assert!(!skips(&mut mmu, 8));
        mmu.restart(at(8), true, None);
        assert!(skips(&mut mmu, 8));
    }

    #[test]
    fn an_interrupt_does_not_revive_an_abandoned_restart() {
        let mut mmu = Mmu::new();
        mmu.suspend(at(8), Some(WRITE));
        mmu.restart(at(8), true, Some(WRITE.addr));
        assert!(skips(&mut mmu, 8));
        // Refused again, and its handler never comes back. Another run of
        // the same code is interrupted just there.
        mmu.suspend(at(8), Some(WRITE));
        assert!(!skips(&mut mmu, 2));
        mmu.restart(at(8), false, None);
        assert!(!skips(&mut mmu, 8));
    }

    #[test]
    fn a_restarted_rte_arms_the_outer_restart() {
        let mut mmu = Mmu::new();
        mmu.suspend(at(8), Some(WRITE));
        mmu.suspend(at(100), Some(WRITE));
        mmu.restart(at(100), true, Some(WRITE.addr));
        assert!(skips(&mut mmu, 100));
        mmu.restart(at(8), true, Some(WRITE.addr));
        mmu.retired();
        assert!(skips(&mut mmu, 8));
        mmu.retired();
        assert!(!skips(&mut mmu, 8));
    }

    #[test]
    fn reset_forgets_restarts() {
        let mut cpu = crate::cpu::VpCpu::new();
        cpu.sync_mmu();
        cpu.mmu.suspend(at(8), Some(WRITE));
        cpu.mmu.restart(at(8), true, Some(WRITE.addr));
        cpu.reset(&mut crate::VpMemory::new(&mut [0; 16]));
        cpu.sync_mmu();
        assert!(!skips(&mut cpu.mmu, 8));
    }

    /// On a bus whose map keeps its generation too, as a recording machine's does.
    #[test]
    fn a_reset_instruction_forgets_where_data_was_but_not_code() {
        let mut buf = std::vec![0u8; 0x8000];
        // Root, pointer and page tables, and page 1 at 0x5000, then at 0x6000.
        for (at, v) in [(0x1000, 0x1202u32), (0x1200, 0x1402), (0x1404, 0x5001)] {
            buf[at..at + 4].copy_from_slice(&v.to_be_bytes());
        }
        (buf[0x5000], buf[0x6000]) = (5, 6);
        let mut bus = crate::VpMemory::new(&mut buf);
        let mut cpu = crate::cpu::VpCpu::new();
        cpu.set_mmu_present(true);
        (cpu.tc, cpu.srp) = (TC_E, 0x1000);
        cpu.sync_mmu();
        let mut t = MmuBus {
            bus: &mut bus,
            mmu: &mut cpu.mmu,
        };
        t.set_supervisor(true);
        assert_eq!(t.read8(0x1000), 5);
        assert_eq!(t.code_addr(0x1000), Some(0x5000));
        t.bus.write32(0x1404, 0x6001);
        assert_eq!(t.read8(0x1000), 5, "nothing has flushed it");
        assert_eq!(t.code_addr(0x1000), Some(0x5000));
        t.reset_devices();
        assert_eq!(t.read8(0x1000), 6);
        assert_eq!(t.code_addr(0x1000), Some(0x5000));
        assert!(t.mmu.fault.is_none());
    }
}
