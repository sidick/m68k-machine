//! Instruction-level differential test against m68k-rs: the vector set
//! docs/cpu-core-proposal.md §5.1 calls for, generated live rather than
//! stored. No published 68020+ single-step suite exists to use instead.
//!
//! Every opcode word gets several random extension words, register files,
//! SRs and memory images. One instruction runs on each core and everything
//! architectural is compared: registers, all stack pointers, PC, SR, the
//! surfaced exit and all of memory. Flags the architecture leaves
//! undefined are masked per opcode by [`undefined_flags`].

use std::collections::BTreeMap;
use std::string::String;
use std::vec::Vec;
use std::{format, vec};

mod fp;
#[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
mod jit;
use fp::FpRegs;

use crate::bus::VpBus;
use crate::cpu::*;
use crate::decoder::decode_block;
use crate::ir::{IrInstr, F_ALL, F_C, F_N, F_V, F_Z, MAX_EXPANSION};
use crate::mmu::{Mmu, MmuBus};
use crate::{BlockCache, BlockSlot, VpCore, VpExit, VpMemory};
use m68k::core::memory::LinearMemoryBus;
use m68k::core::types::StepResult;
use m68k::{CpuCore, CpuType};

const MEM: usize = 0x2000;
const CODE: u32 = 0x800;

/// With translation: eight pages of data, then the tables.
const MAPPED_MEM: usize = 0x10000;
const TABLES: u32 = 0x8000;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u32 {
        // splitmix64
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ z >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ z >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ z >> 31) as u32
    }
    /// Values that hit carries, overflows and small counts often.
    fn operand(&mut self) -> u32 {
        const EDGE: [u32; 12] = [
            0,
            1,
            2,
            0x7F,
            0x80,
            0xFF,
            0x7FFF,
            0x8000,
            0xFFFF,
            0x7FFF_FFFF,
            0x8000_0000,
            u32::MAX,
        ];
        match self.next() % 4 {
            0 => EDGE[self.next() as usize % EDGE.len()],
            1 => self.next() & 0x3F,
            _ => self.next(),
        }
    }
}

struct Case {
    regs: [u32; 16],
    other_sp: u32,
    sr: u16,
    code: Vec<u16>,
    mem_seed: u64,
    pc: u32,
    mmu: Option<Mapping>,
    fpu: FpRegs,
}

/// A random but mostly usable address space.
#[derive(Clone)]
struct Mapping {
    tc: u32,
    ttr: [u32; 4],
    /// (address, descriptor)
    tables: Vec<(u32, u32)>,
    srp: u32,
    urp: u32,
    sfc: u32,
    dfc: u32,
}

impl Mapping {
    /// `keep` is the logical page that must stay mostly usable, so that
    /// most cases get as far as running their instruction.
    fn random(rng: &mut Rng) -> Mapping {
        let tc = 0x8000
            | if rng.next().is_multiple_of(4) {
                0x4000
            } else {
                0
            };
        let mut tables = Vec::new();
        // Two trees: root, pointer and page table each.
        for tree in 0..2u32 {
            let base = TABLES + tree * 0x1000;
            let table = |rng: &mut Rng, next: u32| {
                let w = if rng.next().is_multiple_of(40) { 4 } else { 0 };
                let kind = if rng.next().is_multiple_of(40) {
                    rng.next() & 1
                } else {
                    2 | rng.next() & 1
                };
                next | w | kind | rng.next() & 8
            };
            for i in 0..128 {
                let d = table(rng, base + 0x200);
                tables.push((base + i * 4, d));
                let d = table(rng, base + 0x400);
                tables.push((base + 0x200 + i * 4, d));
            }
            for i in 0..64 {
                let page = |rng: &mut Rng| {
                    let odds = |rng: &mut Rng, n: u32, bits: u32| {
                        if rng.next().is_multiple_of(n) {
                            bits
                        } else {
                            0
                        }
                    };
                    (rng.next() & 7) << 12
                        | rng.next() & 0x0778
                        | odds(rng, 10, 4)
                        | odds(rng, 10, 0x80)
                        | if rng.next().is_multiple_of(12) {
                            0
                        } else {
                            1 + (rng.next() & 1) * 2
                        }
                };
                let at = base + 0x400 + i * 4;
                if rng.next().is_multiple_of(8) {
                    tables.push((at, (base + 0x600 + i * 4) | 2));
                    let d = page(rng);
                    tables.push((base + 0x600 + i * 4, d));
                } else {
                    let d = page(rng);
                    tables.push((at, d));
                }
            }
        }
        let mut ttr = [0; 4];
        for t in &mut ttr {
            if rng.next().is_multiple_of(6) {
                // A random high byte, so usually only part of the space.
                *t = (rng.next() & 0xFFFF_6364) | 0x8000;
            }
        }
        Mapping {
            tc,
            ttr,
            tables,
            srp: TABLES,
            urp: if rng.next().is_multiple_of(2) {
                TABLES
            } else {
                TABLES + 0x1000
            },
            sfc: rng.next() & 7,
            dfc: rng.next() & 7,
        }
    }

    /// Where a program running in `sup` state finds each of `words`
    /// instruction words from `pc`, if anywhere. `mem` holds the tables; it
    /// is left as it was.
    fn code_addrs(&self, mem: &mut [u8], pc: u32, words: u32, sup: bool) -> Vec<Option<u32>> {
        let mut cpu = CpuState::new();
        (cpu.tc, cpu.ttr, cpu.srp, cpu.urp) = (self.tc, self.ttr, self.srp, self.urp);
        let mut mmu = Mmu::new();
        mmu.sync(&cpu);
        let found = (0..words)
            .map(|i| {
                mmu.fault = None;
                mmu.begin(sup);
                MmuBus {
                    bus: &mut VpMemory::new(mem),
                    mmu: &mut mmu,
                }
                .code_addr(pc + i * 2)
            })
            .collect();
        self.put_tables(mem);
        found
    }

    fn put_tables(&self, mem: &mut [u8]) {
        for (at, d) in &self.tables {
            mem[*at as usize..][..4].copy_from_slice(&d.to_be_bytes());
        }
    }
}

struct Oracle {
    cpu: CpuCore,
    bus: LinearMemoryBus,
}

pub(super) struct Storage {
    cpu: crate::VpCpu,
    slots: Vec<BlockSlot>,
    ops: Vec<IrInstr>,
}

impl Storage {
    pub(super) fn new() -> Self {
        Storage {
            cpu: crate::VpCpu::new(),
            slots: vec![BlockSlot::EMPTY; 256],
            ops: vec![IrInstr::EMPTY; 4096],
        }
    }
    pub(super) fn core(&mut self) -> VpCore<'_> {
        self.cpu = crate::VpCpu::new();
        VpCore::new(
            &mut self.cpu,
            BlockCache::new(&mut self.slots, &mut self.ops),
        )
    }
}

/// Physical address of each instruction word. The tables must be in `mem`.
fn code_places(case: &Case, mem: &mut [u8]) -> Vec<Option<u32>> {
    let words = case.code.len() as u32;
    match &case.mmu {
        None => (0..words).map(|i| Some(case.pc + i * 2)).collect(),
        Some(m) => m.code_addrs(mem, case.pc, words, case.sr & SR_S != 0),
    }
}

fn fill(mem: &mut [u8], case: &Case) {
    let mut rng = Rng(case.mem_seed);
    for w in mem.as_chunks_mut::<4>().0 {
        w.copy_from_slice(&rng.next().to_be_bytes());
    }
    // An odd vector 2 or 3 halts this core and not m68k-rs. Whichever page
    // VBR 0 is mapped to, make both even.
    for page in mem.as_chunks_mut::<0x1000>().0 {
        page[0x0B] &= !1;
        page[0x0F] &= !1;
    }
    if let Some(m) = &case.mmu {
        m.put_tables(mem);
    }
    let at = code_places(case, mem);
    for (w, at) in case.code.iter().zip(at) {
        if let Some(at) = at {
            let at = at as usize % mem.len();
            mem[at..at + 2].copy_from_slice(&w.to_be_bytes());
        }
    }
}

impl Case {
    fn random(rng: &mut Rng, code: Vec<u16>) -> Case {
        let mut regs = [0u32; 16];
        for (i, r) in regs.iter_mut().enumerate() {
            *r = if i < 8 { rng.operand() } else { rng.next() };
        }
        // Even, well inside memory: stack behaviour, not address errors.
        regs[15] = 0x1200 + (rng.next() & 0x03FC);
        Case {
            regs,
            other_sp: 0x1700 + (rng.next() & 0x03FC),
            sr: (rng.next() as u16 & 0x071F)
                | if rng.next().is_multiple_of(8) {
                    (rng.next() as u16 & 3) << 14
                } else {
                    0
                }
                | if rng.next().is_multiple_of(4) {
                    0
                } else {
                    SR_S
                },
            code,
            mem_seed: rng.next() as u64,
            pc: CODE,
            mmu: None,
            fpu: FpRegs::random(rng),
        }
    }

    /// The same with translation on, sometimes running across a page end.
    fn random_mapped(rng: &mut Rng, code: Vec<u16>) -> Case {
        let mut case = Case::random(rng, code);
        case.mmu = Some(Mapping::random(rng));
        case.pc = match rng.next() % 4 {
            0 => 0x3FF0 + (rng.next() & 0xE),
            _ => (rng.next() & 0x3F_F000) | 0x800,
        };
        case.regs[15] += rng.next() & 0x3_F000;
        case.other_sp += rng.next() & 0x3_F000;
        // Pointers near a page end, now and then.
        for r in &mut case.regs[8..15] {
            if rng.next().is_multiple_of(4) {
                *r = *r & !0xFFF | 0xFFC | *r & 3;
            }
        }
        case
    }

    fn mem_size(&self) -> usize {
        if self.mmu.is_some() {
            MAPPED_MEM
        } else {
            MEM
        }
    }

    fn oracle(&self) -> Oracle {
        let mut mem = vec![0u8; self.mem_size()];
        fill(&mut mem, self);
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68040);
        cpu.set_sr(self.sr);
        cpu.dar = self.regs;
        if self.sr & SR_S != 0 {
            cpu.sp[0] = self.other_sp;
        } else {
            cpu.sp[4] = self.other_sp;
        }
        cpu.sp[6] = 0x1E00;
        cpu.pc = self.pc;
        self.fpu.give(&mut cpu);
        cpu.cacr = CACR_IE; // as in `load`, for a MOVEC that reads it
        if let Some(m) = &self.mmu {
            cpu.mmu_tc = m.tc;
            [cpu.itt0, cpu.itt1, cpu.dtt0, cpu.dtt1] = m.ttr;
            (cpu.mmu_srp_aptr, cpu.mmu_crp_aptr) = (m.srp, m.urp);
            (cpu.sfc, cpu.dfc) = (m.sfc, m.dfc);
            cpu.pmmu_enabled = true;
        }
        Oracle {
            cpu,
            bus: LinearMemoryBus::from_vec(mem),
        }
    }

    fn load(&self, core: &mut VpCore, mem: &mut [u8]) {
        fill(mem, self);
        core.flush_cache();
        *core.cpu = VpCpu::new();
        // With the instruction cache off there are no blocks.
        core.cpu.cacr = CACR_IE;
        core.cpu.flush_pending = true;
        core.cpu.set_sr(self.sr);
        core.cpu.r[..16].copy_from_slice(&self.regs);
        if self.sr & SR_S != 0 {
            core.cpu.usp = self.other_sp;
        } else {
            core.cpu.isp = self.other_sp;
        }
        core.cpu.msp = 0x1E00;
        core.cpu.pc = self.pc;
        self.fpu.load(&mut core.cpu.fpu);
        if let Some(m) = &self.mmu {
            let cpu = &mut core.cpu;
            (cpu.tc, cpu.ttr, cpu.srp, cpu.urp) = (m.tc, m.ttr, m.srp, m.urp);
            (cpu.sfc, cpu.dfc) = (m.sfc, m.dfc);
        }
    }
}

/// CCR bits the 68040 leaves undefined after `op`, per the Programmer's
/// Reference Manual. `ovf` is whether a divide overflowed (V set).
fn undefined_flags(op: u16, ovf: bool) -> u8 {
    match op >> 12 {
        0x8 | 0xC if op & 0x01F0 == 0x0100 => F_N | F_V, // SBCD, ABCD
        0x4 if op & 0xFFC0 == 0x4800 && op & 0x38 != 8 => F_N | F_V, // NBCD
        0x4 if op & 0xF140 == 0x4100 => F_Z | F_V | F_C, // CHK
        0x8 if op & 0xC0 == 0xC0 && ovf => F_N | F_Z,
        0x4 if op & 0xFFC0 == 0x4C40 && ovf => F_N | F_Z,
        0x0 if op & 0xF9C0 == 0x00C0 => F_N | F_V, // CMP2, CHK2
        _ => 0,
    }
}

/// Compare the two cores after a run; `mask` hides undefined CCR bits.
fn diff(o: &Oracle, core: &VpCore, mem: &[u8], mask: u8, frame: Option<u32>) -> Option<String> {
    let c = &core.cpu;
    if c.halted != o.cpu.is_halted() {
        return Some(format!("halted vp={} rs={}", c.halted, o.cpu.is_halted()));
    }
    if c.halted {
        return None; // how far a double fault got is nobody's contract
    }
    if c.mmusr != o.cpu.mmu_sr {
        return Some(format!("MMUSR vp={:#x} rs={:#x}", c.mmusr, o.cpu.mmu_sr));
    }
    for i in 0..16 {
        if c.r[i] != o.cpu.dar[i] {
            let n = if i < 8 { 'D' } else { 'A' };
            return Some(format!(
                "{n}{} vp={:#x} rs={:#x}",
                i & 7,
                c.r[i],
                o.cpu.dar[i]
            ));
        }
    }
    if c.pc != o.cpu.pc {
        return Some(format!("PC vp={:#x} rs={:#x}", c.pc, o.cpu.pc));
    }
    let (a, b) = (c.sr() & !(mask as u16), o.cpu.get_sr() & !(mask as u16));
    if a != b {
        return Some(format!("SR vp={a:#06x} rs={b:#06x}"));
    }
    if c.get_usp() != o.cpu.get_usp() {
        return Some(format!(
            "USP vp={:#x} rs={:#x}",
            c.get_usp(),
            o.cpu.get_usp()
        ));
    }
    if mem == o.bus.as_slice() {
        return None;
    }
    for (i, (x, y)) in mem.iter().zip(o.bus.as_slice()).enumerate() {
        // A stacked SR carries the undefined bits into memory.
        let m = if frame == Some(i as u32) { mask } else { 0 };
        if x & !m != y & !m {
            return Some(format!("mem[{i:#x}] vp={x:#x} rs={y:#x}"));
        }
    }
    None
}

fn same_exit(vp: VpExit, rs: StepResult) -> bool {
    match (vp, rs) {
        (VpExit::BudgetExhausted, StepResult::Ok { .. }) => true,
        (VpExit::Stopped, StepResult::Ok { .. } | StepResult::Stopped) => true,
        (VpExit::Aline, StepResult::AlineTrap { .. }) => true,
        (VpExit::Fline, StepResult::FlineTrap { .. }) => true,
        (VpExit::Illegal, StepResult::IllegalInstruction { .. }) => true,
        (VpExit::Trap(n), StepResult::TrapInstruction { trap_num }) => n == trap_num,
        (VpExit::Breakpoint(n), StepResult::Breakpoint { bp_num }) => n == bp_num,
        _ => false,
    }
}

/// Run one instruction on both cores. `Ok(true)` when this core executed
/// it, `Ok(false)` when they may differ.
/// A privileged instruction with extension words, in user state: m68k-rs
/// checks privilege before fetching them.
fn early_privilege(case: &Case) -> bool {
    let op = case.code[0];
    case.sr & SR_S == 0
        && (op & 0xFF00 == 0x0E00
            || op & 0xFFC0 == 0x40C0
            || op & 0xFFC0 == 0x46C0
            || op & 0xFF80 == 0xF300
            || matches!(op, 0x007C | 0x027C | 0x0A7C | 0x4E72 | 0x4E7A | 0x4E7B))
}

fn at_page_end(case: &Case) -> bool {
    case.mmu.is_some() && case.pc & 0xFFF > 0xFE8
}

/// Whether `mem` holds a fresh access error frame at `sp`.
fn access_error_at(core: &mut VpCore, mem: &[u8], sp: u32) -> bool {
    let byte = |core: &mut VpCore, n| mem[stacked(core, mem, sp.wrapping_add(n)) as usize];
    core.cpu.mmu.on && byte(core, 6) == 0x70 && byte(core, 7) == 8
}

/// Whether both cores have just taken an access error on an instruction
/// fetch.
fn fetch_fault(core: &mut VpCore, o: &Oracle) -> bool {
    let (mem, sp) = (o.bus.as_slice(), o.cpu.dar[15]);
    core.cpu.r[15] == sp
        && access_error_at(core, mem, sp)
        && mem[stacked(core, mem, sp.wrapping_add(0x0D)) as usize] & 3 == 2
}

/// Physical address of the CCR byte in the frame at A7.
fn stacked_ccr(core: &mut VpCore, buf: &[u8]) -> u32 {
    stacked(core, buf, core.cpu.r[15].wrapping_add(1))
}

/// Physical address of the supervisor stack byte at `at`.
fn stacked(core: &mut VpCore, buf: &[u8], at: u32) -> u32 {
    let size = buf.len() as u32;
    let mut copy = buf.to_vec();
    let cpu = &mut core.cpu;
    let at = if cpu.mmu.on {
        cpu.mmu.begin(cpu.state.supervisor());
        let found = MmuBus {
            bus: &mut VpMemory::new(&mut copy),
            mmu: &mut cpu.mmu,
        }
        .ptest(at, 5, false);
        if found & 2 != 0 {
            at // transparent
        } else {
            let page = if cpu.tc & 0x4000 != 0 { 0x1FFF } else { 0xFFF };
            found & !page | at & page
        }
    } else {
        at
    };
    at & (size - 1)
}

fn single(case: &Case, core: &mut VpCore, buf: &mut [u8]) -> Result<bool, String> {
    let mut o = case.oracle();
    case.load(core, buf);
    core.cpu.mmu.withheld.1 = 0;
    let mut mem = VpMemory::new(buf);
    let r = core.run_hooked(&mut mem, 1, |_, _| true);
    // A 68030's MMU instructions, which m68k-rs accepts.
    if case.code[0] & 0xFE00 == 0xF000 && r.exit == VpExit::Fline {
        return if core.cpu.pc == case.pc.wrapping_add(2) && core.cpu.r[..16] == case.regs {
            Ok(false)
        } else {
            Err("Line-F disturbed state".into())
        };
    }
    let mut rs = o.cpu.step(&mut o.bus);
    if r.instructions == 2 {
        rs = o.cpu.step(&mut o.bus); // RESET, and what follows it
    }
    if r.exit == VpExit::Fline
        && case.sr & SR_S == 0
        && case.code[0] >= 0xF500
        && case.code[0] & 0x100 != 0
    {
        // Undefined encodings shaped like PFLUSH: m68k-rs checks privilege
        // before noticing they are not instructions.
        return Ok(false);
    }
    let float = case.code[0] & 0xFE00 == 0xF200;
    if float && r.exit == VpExit::Fline {
        // By the time m68k-rs finds out it may have used the operand, and so
        // have left traces in the page tables or taken an access error.
        if case.mmu.is_some() || o.cpu.dar != case.regs {
            return Ok(false);
        }
    }
    let illegal = r.exit == VpExit::Illegal
        || matches!(rs, StepResult::IllegalInstruction { .. })
        || (float && matches!(rs, StepResult::FlineTrap { .. }));
    if illegal && at_page_end(case) {
        // How many extension words an illegal instruction fetches before
        // it is recognized decides whether the next page is touched, and
        // is not architectural.
        return Ok(false);
    }
    if r.exit == VpExit::Illegal && matches!(rs, StepResult::Ok { .. }) {
        // m68k-rs takes some malformed encodings' exception internally
        // rather than surfacing it; the architectural result must agree.
        core.cpu.exception(&mut mem, VEC_ILLEGAL, case.pc, None);
    } else if !same_exit(r.exit, rs) {
        return Err(format!("exit vp={:?} rs={rs:?}", r.exit));
    } else {
        // Carry surfaced traps through exception entry on both sides: PC
        // past a partly consumed illegal instruction is nobody's contract,
        // the resulting frame is.
        let vec = match r.exit {
            VpExit::Illegal => VEC_ILLEGAL,
            VpExit::Aline => VEC_ALINE,
            VpExit::Fline => VEC_FLINE,
            _ => 0,
        };
        if vec != 0 {
            core.cpu.exception(&mut mem, vec, case.pc, None);
            match r.exit {
                VpExit::Illegal => o.cpu.take_illegal_exception(&mut o.bus),
                VpExit::Aline => o.cpu.take_aline_exception(&mut o.bus),
                _ => o.cpu.take_fline_exception(&mut o.bus),
            };
            if r.exit == VpExit::Fline {
                fp::no_instruction(&mut o.cpu, &core.cpu.fpu);
            }
        }
    }
    let withheld = core.cpu.mmu.withheld;
    if access_error_at(core, buf, core.cpu.r[15]) {
        // m68k-rs stores what it can of a split write before the refusal.
        let (parts, n) = withheld;
        for (at, v, size) in &parts[..n] {
            let at = *at as usize % buf.len();
            buf[at..][..*size as usize].copy_from_slice(&v.to_be_bytes()[4 - *size as usize..]);
        }
    }
    let bitfield = case.code[0] & 0xF8C0 == 0xE8C0;
    if fetch_fault(core, &o) || bitfield && access_error_at(core, buf, core.cpu.r[15]) {
        // The size of a refused instruction fetch: m68k-rs reports how its
        // decoder asked, a 68040 always fetches longs. And of a bit field
        // three bytes wide: m68k-rs says long, this core makes it a word
        // and a byte, each with its own address.
        for mem in [&mut *buf, o.bus.as_mut_slice()] {
            let sp = core.cpu.r[15];
            for status in [0x0D, 0x0F] {
                let at = stacked(core, mem, sp.wrapping_add(status)) as usize;
                mem[at] &= !0x60;
            }
            let at = stacked(core, mem, sp.wrapping_add(0x0C)) as usize;
            mem[at] &= !0x08;
            // Effective address, fault address and WB3A; and always WB3D.
            let addresses = if bitfield {
                [8..0x0C, 0x14..0x1C]
            } else {
                [0..0, 0..0]
            };
            for data in addresses.into_iter().flatten().chain(0x1C..0x20) {
                let at = stacked(core, mem, sp.wrapping_add(data)) as usize;
                mem[at] = 0;
            }
        }
    }
    let faulted = core.cpu.halted
        || early_privilege(case)
        || o.cpu.is_halted()
        || access_error_at(core, buf, core.cpu.r[15])
        || access_error_at(core, o.bus.as_slice(), o.cpu.dar[15]);
    let ovf = core.cpu.ccr & F_V != 0 && o.cpu.get_sr() & F_V as u16 != 0;
    let mask = undefined_flags(case.code[0], ovf);
    let frame = (core.cpu.pc != case.pc).then(|| stacked_ccr(core, buf));
    let float = if core.cpu.halted {
        None
    } else if access_error_at(core, buf, core.cpu.r[15]) {
        // Undone. m68k-rs keeps what it computed from the refused operand.
        fp::disturbed(&case.fpu, &core.cpu.fpu).then(|| "refused, but changed the FPU".into())
    } else {
        fp::diff_fpu(&o.cpu, &core.cpu.fpu)
    };
    match diff(&o, core, buf, mask, frame).or(float) {
        // At a page end m68k-rs reads operands before the last extension
        // words, this core after, so a different fault can win.
        Some(_) if at_page_end(case) && faulted => Ok(false),
        // m68k-rs's LINK.L fetches its displacement even after the push was
        // refused, from the handler it is about to enter.
        Some(_) if case.code[0] & 0xFFF8 == 0x4808 && faulted => Ok(false),
        // Which part of a missing frame RTE reads first.
        Some(_) if case.code[0] == 0x4E73 && faulted => Ok(false),
        Some(_) if fp::early_bsun(case, &o.cpu) => Ok(false),
        Some(_) if fp::rough_etoxm1(&case.code, &o.cpu) => Ok(false),
        Some(d) => Err(d),
        None => Ok(true),
    }
}

/// Group key for reporting: line and the bits that select the operation.
fn family(op: u16) -> u16 {
    op & 0xFFF8
}

#[test]
fn every_opcode_matches_m68k_rs() {
    opcodes(false);
}

/// The same under random page tables: translation, faults and their
/// frames, restart state, and the tables' own U and M bits.
#[test]
fn every_opcode_matches_m68k_rs_through_the_mmu() {
    opcodes(true);
}

fn opcodes(mapped: bool) {
    let (rounds, seed) = (env("VP_FUZZ_ROUNDS", 4), env("VP_FUZZ_SEED", 1));
    let mut store = Storage::new();
    let mut core = store.core();
    let mut buf = vec![0u8; if mapped { MAPPED_MEM } else { MEM }];
    let mut bad: BTreeMap<u16, (u32, String)> = BTreeMap::new();
    let (mut ran, mut skipped, mut failures) = (0u64, 0u64, 0u64);
    // An unoptimized build takes every seventh opcode, which still reaches
    // every family and register.
    let step = if cfg!(debug_assertions) { 7 } else { 1 };
    for op in (0..=0xFFFFu16).step_by(step) {
        let mut rng = Rng(seed << 32 | op as u64);
        for _ in 0..rounds {
            let mut code = vec![op];
            code.extend((0..11).map(|_| rng.operand() as u16));
            if op == 0x4E70 {
                code[1] = 0x4E71; // RESET runs with the next instruction
            }
            let case = if mapped {
                Case::random_mapped(&mut rng, code)
            } else {
                Case::random(&mut rng, code)
            };
            match single(&case, &mut core, &mut buf) {
                Ok(true) => ran += 1,
                Ok(false) => skipped += 1,
                Err(e) => {
                    failures += 1;
                    let what = format!(
                        "{op:04x} {:04x?} sr={:04x} pc={:x}: {e}",
                        &case.code[1..5],
                        case.sr,
                        case.pc
                    );
                    bad.entry(family(op)).or_insert((0, what)).0 += 1;
                }
            }
        }
    }
    std::println!("fuzz: {ran} matched, {skipped} skipped, {failures} failed");
    for (n, what) in bad.values().take(80) {
        std::println!("  x{n:<4} {what}");
    }
    assert_eq!(failures, 0, "{} opcode families differ", bad.len());
}

/// CAS and CAS2 with compare registers that mostly match, which random ones
/// never do.
#[test]
fn compare_and_swap_matches_m68k_rs() {
    let rounds = env("VP_FUZZ_ROUNDS", 4) as u32 * 5000;
    let mut rng = Rng(env("VP_FUZZ_SEED", 1) << 32 | 0xCA5);
    let mut store = Storage::new();
    let mut core = store.core();
    let mut swapped = 0;
    for n in 0..rounds {
        let mapped = n % 2 != 0;
        let mut buf = vec![0u8; if mapped { MAPPED_MEM } else { MEM }];
        let ext = [rng.next() as u16, rng.next() as u16];
        let long = rng.next() & 1 != 0;
        let two = rng.next() & 1 != 0;
        let mut code = match (two, long) {
            (true, false) => vec![0x0CFC, ext[0], ext[1]],
            (true, true) => vec![0x0EFC, ext[0], ext[1]],
            // CAS Dc,Du,(An)
            (false, false) => vec![0x0CD0 | ext[0] >> 12 & 7, ext[0]],
            (false, true) => vec![0x0ED0 | ext[0] >> 12 & 7, ext[0]],
        };
        code.extend([0x4E71; 9]);
        let mut case = if mapped {
            Case::random_mapped(&mut rng, code)
        } else {
            Case::random(&mut rng, code)
        };
        case.load(&mut core, &mut buf);
        let pairs = if two { 2 } else { 1 };
        for w in &ext[..pairs] {
            let rn = w >> 12 | if two { 0 } else { 8 };
            let dc = (w & 7) as usize;
            if rng.next().is_multiple_of(5) || rn as usize == dc {
                continue;
            }
            // Where a mapped address leads is not worth finding out: only
            // those mapped to themselves, or not mapped, get a match.
            let at = case.regs[rn as usize] as usize;
            let byte = |k: usize| buf[(at + k) % buf.len()];
            let v = u32::from_be_bytes([0, 1, 2, 3].map(byte));
            case.regs[dc] = if long {
                v
            } else {
                case.regs[dc] & 0xFFFF_0000 | v >> 16
            };
        }
        match single(&case, &mut core, &mut buf) {
            Ok(_) => swapped += (core.cpu.ccr & F_Z != 0 && core.cpu.pc != 0) as u32,
            Err(e) => panic!("{:04x?} sr={:04x}: {e}", &case.code[..3], case.sr),
        }
    }
    std::println!("swaps: {swapped} of {rounds}");
    assert!(swapped > rounds / 8, "{swapped}");
}

/// Assemble a straight-line run of random instructions ending in a random
/// conditional branch. Instructions with undefined flags are left out:
/// their garbage would be read by the ones after them.
fn random_block(rng: &mut Rng) -> Vec<u16> {
    let want = 2 + rng.next() % 10;
    let mut code = Vec::new();
    let mut have = 0;
    while have < want {
        let mut words = vec![rng.next() as u16];
        words.extend((0..11).map(|_| rng.operand() as u16));
        let op = words[0];
        let divide = op & 0xF0C0 == 0x80C0 || op & 0xFFC0 == 0x4C40;
        if undefined_flags(op, true) != 0 && !divide {
            continue;
        }
        let mut bytes = vec![0u8; 32];
        for (b, w) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(&words) {
            b.copy_from_slice(&w.to_be_bytes());
        }
        let mut out = [IrInstr::EMPTY; MAX_EXPANSION];
        decode_block(&mut VpMemory::new(&mut bytes), 0, &mut out, false);
        if out[0].op.ends_block() {
            continue;
        }
        code.extend(&words[..out[0].len as usize / 2]);
        have += 1;
    }
    code.push(0x6002 | (2 + rng.next() as u16 % 14) << 8);
    code
}

/// Whole blocks with the liveness pass on, compared at the block's end.
#[test]
fn random_blocks_match_m68k_rs() {
    blocks(false);
}

#[test]
fn random_blocks_match_m68k_rs_through_the_mmu() {
    blocks(true);
}

fn blocks(mapped: bool) {
    let rounds = env(
        "VP_FUZZ_BLOCKS",
        if cfg!(debug_assertions) {
            10_000
        } else {
            60_000
        },
    );
    let mut rng = Rng(env("VP_FUZZ_SEED", 1) << 32 | 0xB10C);
    let mut store = Storage::new();
    let mut core = store.core();
    let mut buf = vec![0u8; if mapped { MAPPED_MEM } else { MEM }];
    let (mut ran, mut skipped, mut faults, mut failures) = (0u32, 0u32, 0u32, Vec::new());
    // Runs of more than one instruction, which only a cached block gives.
    let mut whole = 0u32;
    'case: for _ in 0..rounds {
        let code = random_block(&mut rng);
        let case = if mapped {
            Case::random_mapped(&mut rng, code)
        } else {
            Case::random(&mut rng, code)
        };
        let mut o = case.oracle();
        let before = o.bus.as_slice().to_vec();
        // What must not change under a running block: its code, and what
        // the tables say apart from the history bits.
        let mut fixed: Vec<(usize, u8)> = Vec::new();
        for at in code_places(&case, &mut before.clone())
            .into_iter()
            .flatten()
        {
            let at = at as usize % before.len();
            fixed.extend([(at, 0xFF), (at + 1, 0xFF)]);
        }
        if let Some(m) = &case.mmu {
            for (at, _) in &m.tables {
                let at = *at as usize;
                fixed.extend([(at, 0xFF), (at + 1, 0xFF), (at + 2, 0xFF), (at + 3, 0xE7)]);
            }
        }
        case.load(&mut core, &mut buf);
        let mut mem = VpMemory::new(&mut buf);
        let r = core.run(&mut mem, 1, &[]);
        whole += u32::from(r.instructions > 1);
        if r.exit != VpExit::BudgetExhausted && !core.cpu.halted {
            failures.push(format!("{:04x?}: exit {:?}", case.code, r.exit));
            continue;
        }
        for _ in 0..r.instructions {
            let i = o.cpu.pc.wrapping_sub(case.pc) as usize / 2;
            let divide = {
                let op = case.code.get(i).copied().unwrap_or(0);
                op & 0xF0C0 == 0x80C0 || op & 0xFFC0 == 0x4C40
            };
            o.cpu.step(&mut o.bus);
            if case
                .code
                .get(i..)
                .is_some_and(|w| !w.is_empty() && fp::rough_etoxm1(w, &o.cpu))
            {
                skipped += 1;
                continue 'case;
            }
            if divide && o.cpu.flag_v() {
                skipped += 1; // overflow: N and Z undefined from here on
                continue 'case;
            }
            // Wrote on itself without a cache flush. Checked after every
            // step: a patched instruction can put the original bytes back.
            let now = o.bus.as_slice();
            if fixed.iter().any(|&(at, m)| (now[at] ^ before[at]) & m != 0) {
                skipped += 1;
                continue 'case;
            }
        }
        let sp = core.cpu.r[15];
        let mut frame = None;
        if mapped && access_error_at(&mut core, &buf, sp) {
            // Flags that were dead at the refused instruction are not kept
            // up to date, so neither is the stacked CCR (docs/cpu-core-c2.md).
            core.cpu.ccr = o.cpu.get_sr() as u8;
            frame = Some(stacked_ccr(&mut core, &buf));
        }
        if mapped && (core.cpu.halted || frame.is_some()) {
            // Compared in detail one instruction at a time, above.
            let same = core.cpu.halted == o.cpu.is_halted()
                && (core.cpu.halted
                    || core.cpu.r[..16] == o.cpu.dar && {
                        // The vector may be mapped onto the stacked SR.
                        let d = core.cpu.pc ^ o.cpu.pc;
                        (0..4).any(|byte| d & !(0x1F << (byte * 8)) == 0)
                    });
            if same {
                faults += 1;
                continue;
            }
        }
        if at_page_end(&case) && early_privilege(&case) {
            skipped += 1;
            continue;
        }
        let found = diff(
            &o,
            &core,
            &buf,
            if frame.is_some() { F_ALL } else { 0 },
            frame,
        );
        match found.or_else(|| fp::diff_fpu(&o.cpu, &core.cpu.fpu)) {
            None => ran += 1,
            Some(_) if fp::early_bsun(&case, &o.cpu) => skipped += 1,
            Some(d) => failures.push(format!(
                "{:04x?} sr={:04x} pc={:x}: {d}",
                case.code, case.sr, case.pc
            )),
        }
    }
    std::println!(
        "blocks: {ran} matched, {faults} ended in the same fault, {skipped} skipped, {} failed",
        failures.len()
    );
    for f in failures.iter().take(20) {
        std::println!("  {f}");
    }
    assert!(failures.is_empty());
    assert!(whole as u64 > rounds / 4, "only {whole} real blocks");
    assert!(
        (ran + faults) as u64 > rounds / 2,
        "most cases were skipped"
    );
}

/// A program whose pages map to themselves, except as `pages` says, with
/// one handler for access errors, address errors and traces.
struct Program<'a> {
    sr: u16,
    code: &'a [u16],
    handler: &'a [u16],
    /// (page number, descriptor)
    pages: &'a [(u32, u32)],
    /// (address, long)
    data: &'a [(usize, u32)],
    /// Present a level 7 interrupt (not to m68k-rs) on coming back to the
    /// start with this in D7.
    irq: Option<u32>,
}

const PROGRAM: Program = Program {
    sr: SR_S,
    code: &[],
    handler: &[],
    pages: &[(5, 0x5000)],
    data: &[],
    irq: None,
};

/// What a program left behind.
struct End {
    r: [u32; 16],
    pc: u32,
    halted: bool,
    /// Ended at a Line-F instruction, which is the caller's to take.
    line_f: bool,
    mem: Vec<u8>,
}

impl End {
    fn long(&self, at: usize) -> u32 {
        u32::from_be_bytes(self.mem[at..at + 4].try_into().unwrap())
    }
}

impl Program<'_> {
    /// Run on `vp`, one instruction and one block at a time, which must
    /// agree, and on m68k-rs, which the caller compares.
    fn run(&self) -> (End, End) {
        self.run_with_d0(0)
    }

    fn run_with_d0(&self, d0: u32) -> (End, End) {
        const STEPS: u32 = 200;
        const ROOT: u32 = TABLES;
        let mut tables = vec![(ROOT, 0x8202), (ROOT + 0x200, 0x8402)];
        for page in 0..16 {
            let desc = self.pages.iter().find(|p| p.0 == page);
            let desc = desc.map_or(page << 12 | 1, |p| p.1);
            tables.push((ROOT + 0x400 + page * 4, desc));
        }
        let mut regs = [0; 16];
        regs[0] = d0;
        regs[8] = 0x5000; // A0: by default the invalid page
        regs[9] = ROOT + 0x400; // A1: the page descriptors
        regs[10] = 0x6000; // A2, A3: two ordinary pages
        regs[11] = 0x7000;
        regs[15] = 0x4000;
        let case = Case {
            regs,
            other_sp: 0x3F00,
            sr: self.sr,
            code: self.code.to_vec(),
            mem_seed: 1,
            pc: 0x1000,
            mmu: Some(Mapping {
                tc: 0x8000,
                ttr: [0; 4],
                tables,
                srp: ROOT,
                urp: ROOT,
                sfc: 0,
                dfc: 0,
            }),
            fpu: FpRegs::RESET,
        };
        let patch = |mem: &mut [u8]| {
            for vector in [2, 3, 9] {
                mem[vector * 4..][..4].copy_from_slice(&0x2000u32.to_be_bytes());
            }
            for (at, words) in [
                (0x2000, self.handler),
                // Two versions of a subroutine: MOVEQ #1/#2,D1; RTS.
                (0x6100, &[0x7201, 0x4E75][..]),
                (0x7100, &[0x7202, 0x4E75][..]),
            ] {
                for (i, w) in words.iter().enumerate() {
                    mem[at + i * 2..][..2].copy_from_slice(&w.to_be_bytes());
                }
            }
            for &(at, v) in self.data {
                mem[at..at + 4].copy_from_slice(&v.to_be_bytes());
            }
        };
        let [vp, by_block] = [true, false].map(|hooked| {
            let mut store = Storage::new();
            let mut core = store.core();
            let mut buf = vec![0; MAPPED_MEM];
            case.load(&mut core, &mut buf);
            patch(&mut buf);
            let mut mem = VpMemory::new(&mut buf);
            let batch = if self.irq.is_some() { 1 } else { STEPS };
            let mut line_f = false;
            for _ in 0..STEPS / batch {
                if core.cpu.pc == 0x1000 && Some(core.cpu.r[7]) == self.irq {
                    core.cpu.irq_level = 7;
                }
                let r = if hooked {
                    core.run_hooked(&mut mem, batch, |_, _| true)
                } else {
                    core.run(&mut mem, batch, &[])
                };
                line_f = r.exit == VpExit::Fline;
                if line_f {
                    break;
                }
            }
            End {
                r: core.cpu.r[..16].try_into().unwrap(),
                pc: core.cpu.pc,
                halted: core.cpu.halted,
                line_f,
                mem: buf,
            }
        });
        assert_eq!((vp.r, vp.pc), (by_block.r, by_block.pc));
        let differs = (0..vp.mem.len()).find(|&i| vp.mem[i] != by_block.mem[i]);
        assert_eq!(differs.map(|i| (i, vp.mem[i], by_block.mem[i])), None);
        let mut o = case.oracle();
        patch(o.bus.as_mut_slice());
        let line_f =
            (0..STEPS).any(|_| matches!(o.cpu.step(&mut o.bus), StepResult::FlineTrap { .. }));
        let rs = End {
            r: o.cpu.dar,
            pc: o.cpu.pc,
            halted: o.cpu.is_halted(),
            line_f,
            mem: o.bus.as_slice().to_vec(),
        };
        (vp, rs)
    }

    /// Run where the two cores must agree on everything.
    fn agreed(&self) -> End {
        self.agreed_with_d0(0)
    }

    fn agreed_with_d0(&self, d0: u32) -> End {
        let (vp, rs) = self.run_with_d0(d0);
        assert_eq!((vp.halted, vp.line_f), (rs.halted, rs.line_f));
        if vp.halted {
            return vp; // as in `diff`
        }
        assert_eq!((vp.r, vp.pc), (rs.r, rs.pc));
        let differs = (0..vp.mem.len()).find(|&i| vp.mem[i] != rs.mem[i]);
        assert_eq!(differs.map(|i| (i, vp.mem[i], rs.mem[i])), None);
        vp
    }
}

/// The handler makes the page valid and RTE restarts the instruction.
#[test]
fn a_handler_can_supply_the_page() {
    let cpu = Program {
        code: &[
            0x20FC, 0x1234, 0x5678, // MOVE.L #$12345678,(A0)+
            0x2020, // MOVE.L -(A0),D0
            0x60FE, // BRA.S *
        ],
        handler: &[
            0x5287, // ADDQ.L #1,D7
            0x00A9, 0x0000, 0x0001, 0x0014, // ORI.L #1,(5*4,A1)
            0xF518, // PFLUSHA
            0x4E73, // RTE
        ],
        ..PROGRAM
    }
    .agreed();
    assert_eq!((cpu.r[0], cpu.r[7], cpu.r[8]), (0x1234_5678, 1, 0x5000));
}

/// The handler clears WB3S.V: the write counts as done, the rest of the
/// instruction still happens, and the next write faults afresh.
#[test]
fn a_handler_can_take_over_the_write() {
    let cpu = Program {
        code: &[
            0x20FC, 0x1234, 0x5678, // MOVE.L #$12345678,(A0)+
            0x30FC, 0x0001, // MOVE.W #1,(A0)+
            0x60FE, // BRA.S *
        ],
        handler: &[
            0x5287, // ADDQ.L #1,D7
            0x026F, 0xFF7F, 0x000E, // ANDI.W #$FF7F,($E,A7)
            0x4E73, // RTE
        ],
        ..PROGRAM
    }
    .agreed();
    assert_eq!((cpu.r[7], cpu.r[8]), (2, 0x5006));
}

/// After a remap and PFLUSHA, data and code both come from the new page,
/// with no instruction cache flush: a 68040's caches are physical.
#[test]
fn a_remapped_page_takes_effect() {
    let cpu = Program {
        code: &[
            0x246A, 0x0100, // MOVEA.L ($100,A2),A2
            0x4EB8, 0x6100, // JSR $6100.W
            0x2401, // MOVE.L D1,D2
            0x237C, 0x0000, 0x7001, 0x0018, // MOVE.L #$7001,(6*4,A1)
            0xF518, // PFLUSHA
            0x4EB8, 0x6100, // JSR $6100.W
            0x2638, 0x6100, // MOVE.L $6100.W,D3
            0x60FE, // BRA.S *
        ],
        handler: &[0x4E73],
        ..PROGRAM
    }
    .agreed();
    assert_eq!(
        (cpu.r[2], cpu.r[1], cpu.r[3], cpu.r[10]),
        (1, 2, 0x7202_4E75, 0x7201_4E75)
    );
}

/// A jump to an odd address: vector 3, format $2.
#[test]
fn an_odd_target_is_an_address_error() {
    let end = Program {
        code: &[0x4EF8, 0x1101], // JMP $1101.W
        handler: &[
            0x5287, // ADDQ.L #1,D7
            0x382F, 0x0006, // MOVE.W (6,A7),D4
            0x262F, 0x0008, // MOVE.L (8,A7),D3
            0x60FE, // BRA.S *
        ],
        ..PROGRAM
    }
    .run()
    .0;
    assert_eq!((end.r[7], end.r[4], end.r[3]), (1, 0x200C, 0x1100));
}

/// RTE through a throwaway frame to a master stack that is not there yet.
#[test]
fn a_refused_second_frame_leaves_the_master_stack_alone() {
    let end = Program {
        code: &[
            0x4E7B, 0x8803, // MOVEC A0,MSP
            0x3F3C, 0x1000, // MOVE.W #$1000,-(A7)
            0x4878, 0x1100, // PEA $1100.W
            0x3F3C, 0x3000, // MOVE.W #$3000,-(A7)
            0x4E73, // RTE
        ],
        handler: &[
            0x5287, // ADDQ.L #1,D7
            0x00A9, 0x0000, 0x0001, 0x0014, // ORI.L #1,(5*4,A1)
            0xF518, // PFLUSHA
            0x4E73, // RTE
        ],
        data: &[
            (0x5000, 0x2000_0000), // SR $2000, PC $00001100, format 0
            (0x5004, 0x1100_0000),
            (0x1100, 0x4E7A_3803), // MOVEC MSP,D3
            (0x1104, 0x60FE_0000), // BRA.S *
        ],
        ..PROGRAM
    }
    .agreed();
    assert_eq!((end.r[7], end.r[3]), (1, 0x5008));
}

/// The handler absorbs the first write, then gives up on the instruction
/// and starts the program again. That is a new MOVEP: refused once more, then
/// given the page, it writes everything.
#[test]
fn an_abandoned_restart_is_forgotten() {
    let (vp, _) = Program {
        code: &[
            0x01C8, 0x0000, // MOVEP.L D0,(0,A0)
            0x60FE, // BRA.S *
        ],
        handler: &[
            0x5287, // ADDQ.L #1,D7
            0x0C87, 0x0000, 0x0002, // CMPI.L #2,D7
            0x670A, // BEQ.S again
            0x6E10, // BGT.S map
            0x026F, 0xFF7F, 0x000E, // ANDI.W #$FF7F,($E,A7)
            0x4E73, // RTE
            0x4FF8, 0x4000, // again: LEA $4000.W,A7
            0x4EF8, 0x1000, // JMP $1000.W
            0x00A9, 0x0000, 0x0001, 0x0014, // map: ORI.L #1,(5*4,A1)
            0xF518, // PFLUSHA
            0x4E73, // RTE
        ],
        data: &[(0x5000, 0), (0x5004, 0)],
        ..PROGRAM
    }
    .run_with_d0(0x1122_3344);
    assert_eq!(vp.r[7], 3);
    assert_eq!(
        (vp.long(0x5000), vp.long(0x5004)),
        (0x1100_2200, 0x3300_4400)
    );
}

/// The handler has a write of its own absorbed, every time.
#[test]
fn a_nested_restart_keeps_the_outer_one() {
    let (vp, _) = Program {
        code: &[
            0x48D0, 0x0003, // MOVEM.L D0-D1,(A0)
            0x7401, // MOVEQ #1,D2
            0x60FE, // BRA.S *
        ],
        handler: &[
            0x5287, // ADDQ.L #1,D7
            0x4A86, // TST.L D6
            0x660E, // BNE.S nested
            0x7C01, // MOVEQ #1,D6
            0x6000, 0x0002, // BRA.W *+4: ends the block, so the frame's flags are exact
            0x23C0, 0x0000, 0x5800, // MOVE.L D0,$5800.L
            0x7C00, // MOVEQ #0,D6
            0x026F, 0xFF7F, 0x000E, // nested: ANDI.W #$FF7F,($E,A7)
            0x4E73, // RTE
        ],
        ..PROGRAM
    }
    .run();
    assert_eq!((vp.r[7], vp.r[2]), (4, 1));
}

/// An interrupt waits for the instruction the handler returned to.
#[test]
fn no_interrupt_comes_before_a_restart() {
    let (vp, _) = Program {
        code: &[
            0x4290, // CLR.L (A0)
            0x60FE, // BRA.S *
        ],
        handler: &[
            0x5287, // ADDQ.L #1,D7
            0x026F, 0xFF7F, 0x000E, // ANDI.W #$FF7F,($E,A7)
            0x4E73, // RTE
        ],
        data: &[
            (31 * 4, 0x3000),
            (0x3000, 0x2A2F_0002), // MOVE.L (2,A7),D5
            (0x3004, 0x60FE_0000), // BRA.S *
        ],
        irq: Some(1),
        ..PROGRAM
    }
    .run();
    assert_eq!((vp.r[7], vp.r[5]), (1, 0x1002));
}

/// The handler's RTE is traced, which comes before the restart. When the
/// trace handler returns too, the instruction goes on where it was.
#[test]
fn a_traced_return_keeps_the_restart() {
    let (vp, _) = Program {
        code: &[
            0x48D0, 0x0003, // MOVEM.L D0-D1,(A0)
            0x7401, // MOVEQ #1,D2
            0x60FE, // BRA.S *
        ],
        handler: &[
            0x5287, // ADDQ.L #1,D7
            0x026F, 0xFF7F, 0x000E, // ANDI.W #$FF7F,($E,A7)
            0x007C, 0x8000, // ORI.W #$8000,SR
            0x4E73, // RTE
        ],
        data: &[
            (9 * 4, 0x3000),
            (0x3000, 0x5286_4E73), // ADDQ.L #1,D6; RTE
        ],
        ..PROGRAM
    }
    .run();
    assert_eq!((vp.r[7], vp.r[6], vp.r[2]), (2, 2, 1));
}

/// An odd vector for the exception an odd address, or a refused access,
/// raises: a double bus fault.
#[test]
fn an_odd_fault_vector_halts() {
    for (code, vector, frame) in [
        (&[0x4EF8, 0x1101][..], 3, 12), // JMP $1101.W
        (&[0x4290][..], 2, 60),         // CLR.L (A0)
    ] {
        let (vp, _) = Program {
            code,
            data: &[(vector * 4, 0x2001)],
            ..PROGRAM
        }
        .run();
        assert_eq!((vp.halted, vp.r[15]), (true, 0x4000 - frame));
    }
}

/// A handler that supplies the page, for every kind of floating-point access:
/// the restarted instruction must find the registers it started with.
#[test]
fn a_float_access_can_be_restarted() {
    let supply = &[
        0x5287, // ADDQ.L #1,D7
        0x00A9, 0x0000, 0x0001, 0x0014, // ORI.L #1,(5*4,A1)
        0xF518, // PFLUSHA
        0x4E73, // RTE
    ];
    let (vp, _) = Program {
        code: &[
            0x7203, // MOVEQ #3,D1
            0xF201, 0x4000, // FMOVE.L D1,FP0
            0xF218, 0x4023, // FMUL.L (A0)+,FP0
            0x02A9, 0xFFFF, 0xFFFE, 0x0014, // ANDI.L #~1,(5*4,A1)
            0xF518, // PFLUSHA
            0xF218, 0xD080, // FMOVEM.X (A0)+,FP0 (after 18 is stored below)
            0x02A9, 0xFFFF, 0xFFFE, 0x0014, // ANDI.L #~1,(5*4,A1)
            0xF518, // PFLUSHA
            0xF210, 0x6800, // FMOVE.X FP0,(A0)
            0xF200, 0x6000, // FMOVE.L FP0,D0
            0x60FE, // BRA.S *
        ],
        handler: supply,
        data: &[
            (0x5000, 2),
            (0x5004, 0x4001_0000), // 7
            (0x5008, 0xE000_0000),
            (0x500C, 0),
        ],
        ..PROGRAM
    }
    .run();
    assert_eq!((vp.r[7], vp.r[0], vp.r[8]), (3, 7, 0x5010));
    assert_eq!(
        (vp.long(0x5010), vp.long(0x5014)),
        (0x4001_0000, 0xE000_0000)
    );
}

/// Division by zero is reported by the next floating-point instruction, not
/// by the integer one between them, and the destination is unchanged.
#[test]
fn a_float_exception_waits_for_the_next_float_instruction() {
    let end = Program {
        code: &[
            0x7205, // MOVEQ #5,D1
            0xF201, 0x4000, // FMOVE.L D1,FP0
            0xF23C, 0x9000, 0x0000, 0x0400, // FMOVE.L #$400,FPCR: DZ
            0xF202, 0x4020, // FDIV.L D2,FP0, with D2 = 0
            0x7601, // MOVEQ #1,D3
            0xF200, 0x6000, // FMOVE.L FP0,D0: interrupted
            0x7602, // MOVEQ #2,D3
        ],
        data: &[
            (50 * 4, 0x3000),
            (0x3000, 0x282F_0002), // MOVE.L (2,A7),D4
            (0x3004, 0xF327_F200), // FSAVE -(A7)
            (0x3008, 0x6000_60FE), // FMOVE.L FP0,D0; BRA.S *
        ],
        ..PROGRAM
    }
    .agreed();
    assert_eq!((end.r[3], end.r[4], end.r[0]), (1, 0x1014, 5));
}

/// Unlike FMOVEM.X, which has neither mode (M68000PRM 5-87, 5-92, 5-93).
#[test]
fn control_registers_load_downwards_and_store_upwards() {
    let end = Program {
        code: &[
            0xF223, 0x9400, // FMOVEM.L -(A3),FPCR/FPIAR
            0xF21A, 0xB400, // FMOVEM.L FPCR/FPIAR,(A2)+
            0x60FE, // BRA.S *
        ],
        data: &[(0x6FF8, 0x10), (0x6FFC, 0x1234_5678)],
        ..PROGRAM
    }
    .agreed();
    assert!(!end.line_f);
    assert_eq!((end.r[10], end.r[11]), (0x6008, 0x6FF8));
    assert_eq!((end.long(0x6000), end.long(0x6004)), (0x10, 0x1234_5678));
}

/// The most writes an instruction can have refused one at a time: a busy
/// FSAVE. The thirteenth is around a page end, and still one write.
#[test]
fn every_write_of_a_busy_fsave_can_be_taken_over() {
    let (vp, _) = Program {
        code: &[
            0xF352, // FRESTORE (A2)
            0x41F8, 0x4FCF, // LEA $4FCF.W,A0
            0xF310, // FSAVE (A0)
            0x7401, // MOVEQ #1,D2
            0x60FE, // BRA.S *
        ],
        handler: &[
            0x5287, // ADDQ.L #1,D7
            0x026F, 0xFF7F, 0x000E, // ANDI.W #$FF7F,($E,A7)
            0x4E73, // RTE
        ],
        pages: &[(4, 0x4005), (5, 0x5005)],
        // A busy frame with an exception that FPCR does not enable.
        data: &[(0x6000, 0x4160_0000), (0x6048, 0x0200_0000)],
        ..PROGRAM
    }
    .run();
    assert_eq!((vp.r[7], vp.r[2]), (25, 1));
}

#[test]
fn a_bad_float_frame_is_a_format_error() {
    let end = Program {
        code: &[
            0xF352, // FRESTORE (A2)
            0x60FE, // BRA.S *
        ],
        data: &[
            (0x6000, 0x4112_0000),
            (14 * 4, 0x3000),
            (0x3000, 0x7401_60FE), // MOVEQ #1,D2; BRA.S *
        ],
        ..PROGRAM
    }
    .agreed();
    assert_eq!(end.r[2], 1);
}

/// A comparison that complains about NaNs, and then has its write refused,
/// has not complained yet when the handler looks.
#[test]
fn a_refused_fscc_leaves_the_status_alone() {
    let (vp, _) = Program {
        code: &[
            0xF23C, 0x8800, 0x0100, 0x0000, // FMOVE.L #$01000000,FPSR: NaN
            0xF250, 0x0012, // FSGT (A0)
            0xF204, 0xA800, // FMOVE.L FPSR,D4
            0x60FE, // BRA.S *
        ],
        handler: &[
            0xF205, 0xA800, // FMOVE.L FPSR,D5
            0x00A9, 0x0000, 0x0001, 0x0014, // ORI.L #1,(5*4,A1)
            0xF518, // PFLUSHA
            0x4E73, // RTE
        ],
        ..PROGRAM
    }
    .run();
    assert_eq!((vp.r[5], vp.r[4]), (0x0100_0000, 0x0100_8080));
}

/// T0 traces the instructions that synchronize the pipeline (M68040UM 8.2.6).
#[test]
fn t0_traces_cache_operations_stop_and_control_registers() {
    for code in [
        &[0xF498, 0x7401, 0x60FE][..],     // CINVA IC
        &[0xF478, 0x7401, 0x60FE],         // CPUSHA DC
        &[0x4E72, 0x6000, 0x7401, 0x60FE], // STOP #$6000
        &[0xF200, 0xA800, 0x7401, 0x60FE], // FMOVE.L FPSR,D0
        &[0xF212, 0xB800, 0x7401, 0x60FE], // FMOVEM.L FPCR/FPSR,(A2)
    ] {
        let end = Program {
            sr: SR_S | SR_T0,
            code,
            handler: &[0x5287, 0x60FE], // ADDQ.L #1,D7; BRA.S *
            ..PROGRAM
        }
        .agreed();
        // Traced, and before the MOVEQ #1,D2.
        assert_eq!((end.r[7], end.r[2]), (1, 0), "{code:04x?}");
    }
}

/// Opmode $17 is not in the manual's tables.
#[test]
fn an_undefined_float_opmode_is_line_f() {
    let end = Program {
        code: &[0xF200, 0x0017, 0x60FE],
        ..PROGRAM
    }
    .agreed();
    assert!(end.line_f);
}

#[test]
fn a_signaling_nan_as_an_integer_is_snan() {
    for (mant, exc) in [(0x9234_5678, 0x4080), (0xD234_5678, 0x2080)] {
        let end = Program {
            code: &[
                0xF212, 0xD080, // FMOVEM.X (A2),FP0
                0xF200, 0x6000, // FMOVE.L FP0,D0
                0xF201, 0xA800, // FMOVE.L FPSR,D1
                0x60FE, // BRA.S *
            ],
            data: &[(0x6000, 0x7FFF_0000), (0x6004, mant), (0x6008, 0)],
            ..PROGRAM
        }
        .agreed();
        assert_eq!((end.r[0], end.r[1]), (0xD234_5678, exc));
    }
}

// m68k-rs had these wrong before `2de671b` (`docs/m68k-rs-issues.md`).

#[test]
fn t0_traces_a_taken_dbcc() {
    let vp = Program {
        sr: SR_S | SR_T0,
        code: &[
            0x51C8, 0x0002, // DBF D0,*+4, with D0 = 0 below
            0x60FE, // BRA.S *
        ],
        handler: &[0x5287, 0x60FE], // ADDQ.L #1,D7; BRA.S *
        ..PROGRAM
    }
    .agreed();
    // D0 is 0, so this DBF expires: no change of flow, then the BRA.
    assert_eq!(vp.r[7], 1);
    let program = Program {
        sr: SR_S | SR_T0,
        code: &[
            0x51C8, 0x0002, // DBF D0,*+4
            0x7401, // MOVEQ #1,D2
            0x4E71, // NOP, which T0 also traces
            0x60FE,
        ],
        handler: &[0x5287, 0x60FE],
        ..PROGRAM
    };
    let vp = program.agreed_with_d0(1);
    // Traced at the DBF, not at the NOP.
    assert_eq!((vp.r[7], vp.r[2]), (1, 0));
}

#[test]
fn t0_traces_rte() {
    let vp = Program {
        sr: SR_S,
        code: &[
            0x42A7, // CLR.L -(A7): format 0
            0x4878, 0x1100, // PEA $1100.W
            0x3F3C, 0x2000, // MOVE.W #$2000,-(A7)
            0x46FC, 0x6000, // MOVE.W #$6000,SR: T0 on
            0x4E73, // RTE
        ],
        handler: &[0x5287, 0x60FE],     // ADDQ.L #1,D7; BRA.S *
        data: &[(0x1100, 0x7401_60FE)], // MOVEQ #1,D2; BRA.S *
        ..PROGRAM
    }
    .agreed();
    assert_eq!((vp.r[7], vp.r[2]), (1, 0));
}

#[test]
fn a_refused_trace_frame_is_a_double_fault() {
    let vp = Program {
        sr: SR_S | SR_T1,
        code: &[0x4FF8, 0x5800], // LEA $5800.W,A7, into the invalid page
        handler: &[0x5287, 0x60FE],
        ..PROGRAM
    }
    .agreed();
    // No stack for either frame: a double bus fault.
    assert!(vp.halted);
}

#[test]
fn an_address_error_frame_goes_through_the_mmu() {
    let vp = Program {
        code: &[0x4EF8, 0x1101], // JMP $1101.W
        handler: &[
            0x382F, 0x0006, // MOVE.W (6,A7),D4
            0x262F, 0x0008, // MOVE.L (8,A7),D3
            0x60FE, // BRA.S *
        ],
        // The stack's page is somewhere else in memory.
        pages: &[(3, 0xB001)],
        data: &[(0x3FF4, 0), (0x3FF8, 0), (0x3FFC, 0)],
        ..PROGRAM
    }
    .agreed();
    assert_eq!((vp.r[4], vp.r[3], vp.long(0x3FFC)), (0x200C, 0x1100, 0));
}

/// Page 10 is page 11 for instructions, but itself for data.
#[test]
fn a_float_command_word_is_an_instruction_fetch() {
    let vp = Program {
        code: &[
            0x7201, // MOVEQ #1,D1
            0x243C, 0x0000, 0xC000, // MOVE.L #$C000,D2
            0x4E7B, 0x2006, // MOVEC D2,DTT0
            0x4EF9, 0x0000, 0xA000, // JMP $A000.L
        ],
        pages: &[(10, 0xB001)],
        data: &[
            (0xB000, 0xF201_4000), // FMOVE.L D1,FP0
            (0xB004, 0xF200_6000), // FMOVE.L FP0,D0
            (0xB008, 0x60FE_0000), // BRA.S *
            (0xA000, 0xF201_4400), // FMOVE.S D1,FP0
            (0xA004, 0xF200_6000),
        ],
        ..PROGRAM
    }
    .agreed();
    assert_eq!(vp.r[0], 1);
}

#[test]
fn a_refused_float_access_changes_nothing() {
    let supply = &[
        0x5287, // ADDQ.L #1,D7
        0x00A9, 0x0000, 0x0001, 0x0014, // ORI.L #1,(5*4,A1)
        0xF518, // PFLUSHA
        0x4E73, // RTE
    ];
    for (op, cmd, data, right) in [
        (0xF210, 0x4023, 2, 6),           // FMUL.L (A0),FP0
        (0xF350, 0x4E71, 0x4100_0000, 3), // FRESTORE (A0), an idle frame; NOP
    ] {
        let vp = Program {
            code: &[
                0x7203, // MOVEQ #3,D1
                0xF201, 0x4000, // FMOVE.L D1,FP0
                op, cmd, 0xF200, 0x6000, // FMOVE.L FP0,D0
                0x60FE, // BRA.S *
            ],
            handler: supply,
            data: &[(0x5000, data)],
            ..PROGRAM
        }
        .agreed();
        assert_eq!((vp.r[7], vp.r[0]), (1, right));
    }
}

#[test]
fn a_nan_as_an_integer_is_its_significand() {
    let vp = Program {
        code: &[
            0xF212, 0xD080, // FMOVEM.X (A2),FP0
            0xF200, 0x6000, // FMOVE.L FP0,D0
            0xF201, 0x7000, // FMOVE.W FP0,D1
            0xF202, 0x7800, // FMOVE.B FP0,D2
            0x60FE, // BRA.S *
        ],
        // A signaling NaN: its quiet bit, bit 62, gets set.
        data: &[(0x6000, 0x7FFF_0000), (0x6004, 0x9234_5678), (0x6008, 0)],
        ..PROGRAM
    }
    .agreed();
    assert_eq!((vp.r[0], vp.r[1], vp.r[2]), (0xD234_5678, 0xD234, 0xD2));
}

#[test]
fn a_single_result_has_single_range() {
    let vp = Program {
        code: &[
            0xF23C, 0x4400, 0x7149, 0xF2CA, // FMOVE.S #1E30,FP0
            0xF200, 0x0063, // FSMUL.X FP0,FP0
            0xF200, 0xA800, // FMOVE.L FPSR,D0
            0xF212, 0x6800, // FMOVE.X FP0,(A2)
            0x60FE, // BRA.S *
        ],
        ..PROGRAM
    }
    .agreed();
    // Infinity, with OVFL and INEX2.
    assert_eq!((vp.r[0], vp.long(0x6000)), (0x0200_1248, 0x7FFF_0000));
}

#[test]
fn equal_infinities_compare_equal() {
    let vp = Program {
        code: &[
            0xF21A, 0x4800, // FMOVE.X (A2)+,FP0
            0xF212, 0x4838, // FCMP.X (A2),FP0
            0xF240, 0x0001, // FSEQ D0
            0x60FE, // BRA.S *
        ],
        data: &[
            (0x6000, 0x7FFF_0000),
            (0x6004, 0x8000_0000),
            (0x6008, 0),
            (0x600C, 0x7FFF_0000),
            (0x6010, 0),
            (0x6014, 0),
        ],
        ..PROGRAM
    }
    .agreed();
    assert_eq!(vp.r[0], 0xFF);
}

#[test]
fn fpiar_moves_to_an_address_register() {
    let vp = Program {
        code: &[
            0xF20A, 0x8400, // FMOVE.L A2,FPIAR
            0xF200, 0xA400, // FMOVE.L FPIAR,D0
            0x60FE, // BRA.S *
        ],
        ..PROGRAM
    }
    .agreed();
    assert_eq!((vp.r[0], vp.line_f), (0x6000, false));
}

#[test]
fn fmovem_refuses_modes_it_does_not_have() {
    for (op, cmd) in [
        (0xF223, 0xD080), // FMOVEM.X -(A3),FP0
        (0xF21A, 0xF080), // FMOVEM.X FP0,(A2)+
        (0xF23A, 0xF080), // FMOVEM.X FP0,(d16,PC)
    ] {
        let vp = Program {
            code: &[op, cmd, 0x0100, 0x60FE],
            ..PROGRAM
        }
        .agreed();
        assert!(vp.line_f, "{op:04x} {cmd:04x}");
    }
}

/// The manual (1.3) has reset load the registers with NaNs.
#[test]
fn reset_makes_the_float_registers_nans() {
    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(m68k::CpuType::M68040);
    cpu.fpr[0].sign_exp = 0x3FFF;
    cpu.fpr[0].mantissa = 1 << 63;
    cpu.reset(&mut m68k::core::memory::LinearMemoryBus::from_vec(vec![
        0;
        64
    ]));
    assert!(cpu.fpr.iter().all(|v| v.is_nan()));
    assert!(crate::fpu::Fpu::new().fp.iter().all(|v| v.is_nan()));
}

// And these before `435a93d`.

/// Count, and say the refused write has been dealt with.
const TAKE_OVER: &[u16] = &[
    0x5287, // ADDQ.L #1,D7
    0x026F, 0xFF7F, 0x000E, // ANDI.W #$FF7F,($E,A7)
    0x4E73, // RTE
];

/// A real 68040 may repeat a MOVEM's earlier writes too (it has a
/// continuation bit for it); a MOVEP has no such excuse.
#[test]
fn several_absorbed_writes_in_one_instruction() {
    let vp = Program {
        code: &[
            0x01C8, 0x0000, // MOVEP.L D0,(0,A0)
            0x7401, // MOVEQ #1,D2
            0x60FE, // BRA.S *
        ],
        handler: TAKE_OVER,
        ..PROGRAM
    }
    .agreed();
    assert_eq!((vp.r[7], vp.r[2]), (4, 1));
}

#[test]
fn read_modify_write_after_the_handler_wrote() {
    let vp = Program {
        code: &[
            0x5390, // SUBQ.L #1,(A0)
            0x57C2, // SEQ D2
            0x60FE, // BRA.S *
        ],
        handler: &[
            0x23EF, 0x001C, 0x0000, 0xA000, // MOVE.L (WB3D,A7),$A000.L
            0x026F, 0xFF7F, 0x000E, // ANDI.W #$FF7F,($E,A7)
            0x4E73, // RTE
        ],
        // Page 5 is write-protected; page 10 is a writable alias.
        pages: &[(5, 0x5005), (10, 0x5001)],
        data: &[(0x5000, 2)],
        ..PROGRAM
    }
    .agreed();
    // 2 - 1 is not zero.
    assert_eq!((vp.long(0x5000), vp.r[2]), (1, 0));
}

#[test]
fn overlapping_move_after_the_handler_wrote() {
    let vp = Program {
        code: &[
            0x2150, 0x0002, // MOVE.L (A0),(2,A0)
            0x57C2, // SEQ D2
            0x60FE, // BRA.S *
        ],
        handler: &[
            0x23EF, 0x001C, 0x0000, 0xA002, // MOVE.L (WB3D,A7),$A002.L
            0x026F, 0xFF7F, 0x000E, // ANDI.W #$FF7F,($E,A7)
            0x4E73, // RTE
        ],
        pages: &[(5, 0x5005), (10, 0x5001)],
        data: &[(0x5000, 0x8000)],
        ..PROGRAM
    }
    .agreed();
    assert_eq!((vp.long(0x5002), vp.r[2]), (0x8000, 0));
}

#[test]
fn half_a_split_write_is_stored_before_the_refusal() {
    let vp = Program {
        code: &[
            0x52AB, 0xFFFE, // ADDQ.L #1,(-2,A3)
            0x60FE, // BRA.S *
        ],
        handler: &[
            0x5287, // ADDQ.L #1,D7
            0x02A9, 0xFFFF, 0xFFFB, 0x001C, // ANDI.L #~4,(7*4,A1)
            0xF518, // PFLUSHA
            0x4E73, // RTE
        ],
        pages: &[(7, 0x7005)],
        data: &[(0x6FFE, 0xFFFF)],
        ..PROGRAM
    }
    .agreed();
    assert_eq!((vp.r[7], vp.long(0x6FFE)), (1, 0x1_0000));
}

#[test]
fn etoxm1_of_a_large_number() {
    let vp = Program {
        code: &[
            0xF23C, 0x4008, 0x0000, 0x4E20, // FETOXM1.L #20000,FP0
            0xF200, 0x6400, // FMOVE.S FP0,D0
            0xF23C, 0x4008, 0xFFFF, 0xB1E0, // FETOXM1.L #-20000,FP0
            0xF202, 0xA800, // FMOVE.L FPSR,D2
            0xF201, 0x6400, // FMOVE.S FP0,D1
            0x60FE, // BRA.S *
        ],
        ..PROGRAM
    }
    .agreed();
    assert_eq!((vp.r[0], vp.r[1]), (0x7F80_0000, 0xBF80_0000));
    // INEX2: it is not exactly -1.
    assert_eq!(vp.r[2] & 0x200, 0x200);
}

/// FTAN of 2^-140 in single precision. Below single range, so UNFL.
#[test]
fn a_tiny_operand_can_underflow() {
    let vp = Program {
        code: &[
            0xF23C, 0x9000, 0x0000, 0x0040, // FMOVE.L #$40,FPCR: single
            0xF212, 0x480F, // FTAN.X (A2),FP0
            0xF200, 0xA800, // FMOVE.L FPSR,D0
            0x60FE, // BRA.S *
        ],
        data: &[(0x6000, 0x3F73_0000), (0x6004, 0x8000_0000), (0x6008, 0)],
        ..PROGRAM
    }
    .agreed();
    // UNFL and INEX2, with their accrued bits.
    assert_eq!(vp.r[0], 0x0A28);
}

#[test]
fn log10_of_a_thousand_is_three() {
    let vp = Program {
        code: &[
            0xF23C, 0x9000, 0x0000, 0x0010, // FMOVE.L #$10,FPCR: to zero
            0xF23C, 0x4015, 0x0000, 0x03E8, // FLOG10.L #1000,FP0
            0xF200, 0x6000, // FMOVE.L FP0,D0
            0x60FE, // BRA.S *
        ],
        ..PROGRAM
    }
    .agreed();
    assert_eq!(vp.r[0], 3);
}

#[test]
fn a_store_refuses_a_pc_relative_address() {
    // FMOVE.L, .S, .X, .P{#0}, .W, .D, .B, .P{D0} of FP0; FMOVE.L of FPIAR,
    // FPSR and FPCR; FMOVEM.L of all three
    for cmd in [
        0x6000, 0x6400, 0x6800, 0x6C00, 0x7000, 0x7400, 0x7800, 0x7C00, 0xA400, 0xA800, 0xB000,
        0xBC00,
    ] {
        let vp = Program {
            code: &[0xF23A, cmd, 0x0100, 0x60FE],
            ..PROGRAM
        }
        .agreed();
        assert!(vp.line_f, "{cmd:04x}");
    }
}

/// FATAN, FSINH and FLOG2 at the limits of the kernels' double-double.
#[test]
fn kernels_at_their_limits() {
    let vp = Program {
        code: &[
            0xF212, 0x480A, // FATAN.X (A2),FP0
            0xF200, 0x6400, // FMOVE.S FP0,D0
            0xF23C, 0x9000, 0x0000, 0x0020, // FMOVE.L #$20,FPCR: round down
            0xF23C, 0x4002, 0xFFFF, 0xD120, // FSINH.L #-12000,FP0
            0xF201, 0xA800, // FMOVE.L FPSR,D1
            0xF23C, 0x4016, 0x0000, 0x0008, // FLOG2.L #8,FP0
            0xF202, 0x6000, // FMOVE.L FP0,D2
            0x60FE, // BRA.S *
        ],
        data: &[(0x6000, 0x7FFE_0000), (0x6004, 0x8000_0000), (0x6008, 0)],
        ..PROGRAM
    }
    .agreed();
    assert_eq!((vp.r[0], vp.r[2]), (0x3FC9_0FDB, 3));
    // Down from the largest number is infinity.
    const INFINITE: u32 = 1 << 25;
    assert_eq!(vp.r[1] & INFINITE, INFINITE);
}

/// The frame gives the whole operand, whichever page was refused. MA says
/// that it was the second (M68040UM 8.4.6.2, 8.4.6.4). A handler that takes over
/// the write takes over all of it.
#[test]
fn a_split_access_reports_the_whole_operand() {
    const WRITE: u16 = 0x2740; // MOVE.L D0,(-2,A3)
    const READ: u16 = 0x242B; // MOVE.L (-2,A3),D2
    for (op, pages, status) in [
        (WRITE, &[(6, 0x6005)][..], 0x0405),
        (WRITE, &[(7, 0x7005)], 0x0C05),
        (WRITE, &[(6, 0x6005), (7, 0x7005)], 0x0405),
        (READ, &[(6, 0)], 0x0505),
        (READ, &[(7, 0)], 0x0D05),
    ] {
        let end = Program {
            code: &[op, 0xFFFE, 0x7C01, 0x60FE], // MOVEQ #1,D6; BRA.S *
            handler: &[
                0x5287, // ADDQ.L #1,D7
                0x222F, 0x000C, // MOVE.L ($C,A7),D1: SSW and WB3S
                0x262F, 0x0014, // MOVE.L ($14,A7),D3: FA
                0x282F, 0x0018, // MOVE.L ($18,A7),D4: WB3A
                0x2A2F, 0x001C, // MOVE.L ($1C,A7),D5: WB3D
                0x026F, 0xFF7F, 0x000E, // ANDI.W #$FF7F,($E,A7)
                0x0829, 0x0000, 0x001B, // BTST #0,(6*4+3,A1)
                0x6608, // BNE.S over
                0x00A9, 0x0000, 0x0001, 0x0018, // ORI.L #1,(6*4,A1)
                0x00A9, 0x0000, 0x0001, 0x001C, // over: ORI.L #1,(7*4,A1)
                0xF518, // PFLUSHA
                0x4E73, // RTE
            ],
            pages,
            ..PROGRAM
        }
        .agreed_with_d0(0x1234_5678);
        let what = std::format!("{op:04x} {pages:x?}");
        assert_eq!((end.r[7], end.r[6]), (1, 1), "{what}");
        assert_eq!((end.r[1] >> 16, end.r[3]), (status, 0x6FFE), "{what}");
        if op == WRITE {
            let writeback = (end.r[1] & 0xFFFF, end.r[4], end.r[5]);
            assert_eq!(writeback, (0x85, 0x6FFE, 0x1234_5678), "{what}");
            // This handler drops the write. What was allowed happens anyway.
            let first = end.long(0x6FFC) as u16;
            assert_eq!(first == 0x1234, status & 0x0800 != 0, "{what}");
        }
    }
}

/// The same for a read-modify-write, which reads what was there before.
#[test]
fn a_dropped_split_write_keeps_the_part_that_was_allowed() {
    // Two, one and three bytes on the first page.
    for (disp, before) in [(0xFFFE, 0xFFFF), (0xFFFF, 0xFF), (0xFFFD, 0xFF_FFFF)] {
        let end = Program {
            code: &[
                0x52AB, disp,   // ADDQ.L #1,(disp,A3)
                0x57C2, // SEQ D2
                0x60FE, // BRA.S *
            ],
            handler: TAKE_OVER,
            pages: &[(7, 0x7005)],
            data: &[(0x6FFC, before), (0x7000, 0xFFFF_FFFF)],
            ..PROGRAM
        }
        .agreed();
        assert_eq!((end.r[7], end.r[2]), (1, 0xFF), "{disp:x}");
        assert_eq!((end.long(0x6FFC), end.long(0x7000)), (0, !0), "{disp:x}");
    }
}

/// The restart cannot read its source any more. What it would then store is
/// not data, so the second handler must not find it.
#[test]
fn a_restart_that_faults_again_stores_nothing() {
    let (vp, rs) = Program {
        code: &[
            0x2750, 0xFFFE, // MOVE.L (A0),(-2,A3)
            0x60FE, // BRA.S *
        ],
        handler: &[
            0x5287, // ADDQ.L #1,D7
            0x0C87, 0x0000, 0x0001, // CMPI.L #1,D7
            0x6612, // BNE.S second
            0x026F, 0xFF7F, 0x000E, // ANDI.W #$FF7F,($E,A7)
            0x02A9, 0xFFFF, 0xFFFE, 0x0014, // ANDI.L #~1,(5*4,A1)
            0xF518, // PFLUSHA
            0x4E73, // RTE
            0x2638, 0x6FFC, // second: MOVE.L $6FFC.W,D3
            0x00A9, 0x0000, 0x0001, 0x0014, // ORI.L #1,(5*4,A1)
            0xF518, // PFLUSHA
            0x4E73, // RTE
        ],
        pages: &[(5, 0x5001), (7, 0x7005)],
        data: &[(0x5000, 0x1234_5678), (0x6FFC, 0xAAAA_BBBB)],
        ..PROGRAM
    }
    .run();
    assert_eq!((vp.r[7], vp.r[3]), (2, 0xAAAA_BBBB));
    assert_eq!(
        (vp.long(0x6FFC), rs.long(0x6FFC)),
        (0xAAAA_1234, 0xAAAA_1234)
    );
}

/// Squaring the largest number leaves one bit far below the guard and round
/// bits. A real A4000 saves it as the sticky bit (m68k-rs issue 326).
#[test]
fn an_overflow_frame_keeps_the_sticky_bit() {
    let vp = Program {
        code: &[
            0xF23C, 0x9000, 0x0000, 0x1000, // FMOVE.L #$1000,FPCR: OVFL
            0xF212, 0x4800, // FMOVE.X (A2),FP0
            0xF200, 0x0023, // FMUL.X FP0,FP0
            0xF313, // FSAVE (A3)
            0x60FE, // BRA.S *
        ],
        data: &[
            (0x6000, 0x7FFE_0000),
            (0x6004, 0xFFFF_FFFF),
            (0x6008, 0xFFFF_FFFF),
        ],
        ..PROGRAM
    }
    .agreed();
    assert_eq!(vp.long(0x7000) >> 16, 0x4160);
    assert_eq!(vp.long(0x7020), 0xFFFF_FFFE);
    assert_eq!(vp.mem[0x703D], 0x80);
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
