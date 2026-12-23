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

use crate::cpu::*;
use crate::decoder::decode_block;
use crate::ir::{IrInstr, F_C, F_N, F_V, F_Z, MAX_EXPANSION};
use crate::{BlockCache, BlockSlot, VpCore, VpExit, VpMemory};
use m68k::core::memory::{AddressBus, LinearMemoryBus};
use m68k::core::types::StepResult;
use m68k::{CpuCore, CpuType};

const MEM: usize = 0x2000;
const CODE: u32 = 0x800;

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
}

struct Oracle {
    cpu: CpuCore,
    bus: LinearMemoryBus,
}

pub(super) struct Storage {
    slots: Vec<BlockSlot>,
    ops: Vec<IrInstr>,
}

impl Storage {
    pub(super) fn new() -> Self {
        Storage {
            slots: vec![BlockSlot::EMPTY; 256],
            ops: vec![IrInstr::EMPTY; 4096],
        }
    }
    pub(super) fn core(&mut self) -> VpCore<'_> {
        VpCore::new(BlockCache::new(&mut self.slots, &mut self.ops))
    }
}

fn fill(mem: &mut [u8], case: &Case) {
    let mut rng = Rng(case.mem_seed);
    for w in mem.as_chunks_mut::<4>().0 {
        w.copy_from_slice(&rng.next().to_be_bytes());
    }
    for (i, w) in case.code.iter().enumerate() {
        let at = CODE as usize + i * 2;
        mem[at..at + 2].copy_from_slice(&w.to_be_bytes());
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
                | if rng.next().is_multiple_of(4) {
                    0
                } else {
                    SR_S
                },
            code,
            mem_seed: rng.next() as u64,
        }
    }

    fn oracle(&self) -> Oracle {
        let mut mem = vec![0u8; MEM];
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
        cpu.pc = CODE;
        Oracle {
            cpu,
            bus: LinearMemoryBus::from_vec(mem),
        }
    }

    fn load(&self, core: &mut VpCore, mem: &mut [u8]) {
        fill(mem, self);
        core.flush_cache();
        core.cpu = VpCpu::new();
        core.cpu.set_sr(self.sr);
        core.cpu.r[..16].copy_from_slice(&self.regs);
        if self.sr & SR_S != 0 {
            core.cpu.usp = self.other_sp;
        } else {
            core.cpu.isp = self.other_sp;
        }
        core.cpu.msp = 0x1E00;
        core.cpu.pc = CODE;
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
/// it, `Ok(false)` when it called out.
fn single(case: &Case, core: &mut VpCore, buf: &mut [u8]) -> Result<bool, String> {
    let mut o = case.oracle();
    case.load(core, buf);
    let mut mem = VpMemory::new(buf);
    let r = core.run_hooked(&mut mem, 1, |_, _| true);
    if r.exit == VpExit::Unimplemented {
        return if core.cpu.pc == CODE && core.cpu.r[..16] == case.regs {
            Ok(false)
        } else {
            Err("callout disturbed state".into())
        };
    }
    let rs = o.cpu.step(&mut o.bus);
    if r.exit == VpExit::Fline
        && case.sr & SR_S == 0
        && case.code[0] >= 0xF500
        && case.code[0] & 0x100 != 0
    {
        // Undefined encodings shaped like PFLUSH: m68k-rs checks privilege
        // before noticing they are not instructions.
        return Ok(false);
    }
    if r.exit == VpExit::Illegal && matches!(rs, StepResult::Ok { .. }) {
        // m68k-rs takes some malformed encodings' exception internally
        // rather than surfacing it; the architectural result must agree.
        core.cpu.exception(&mut mem, VEC_ILLEGAL, CODE, None);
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
            core.cpu.exception(&mut mem, vec, CODE, None);
            match r.exit {
                VpExit::Illegal => o.cpu.take_illegal_exception(&mut o.bus),
                VpExit::Aline => o.cpu.take_aline_exception(&mut o.bus),
                _ => o.cpu.take_fline_exception(&mut o.bus),
            };
        }
    }
    let ovf = core.cpu.ccr & F_V != 0 && o.cpu.get_sr() & F_V as u16 != 0;
    let mask = undefined_flags(case.code[0], ovf);
    let frame = (core.cpu.pc != CODE).then(|| core.cpu.r[15].wrapping_add(1) & (MEM as u32 - 1));
    match diff(&o, core, buf, mask, frame) {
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
    let (rounds, seed) = (env("VP_FUZZ_ROUNDS", 4), env("VP_FUZZ_SEED", 1));
    let mut store = Storage::new();
    let mut core = store.core();
    let mut buf = vec![0u8; MEM];
    let mut bad: BTreeMap<u16, (u32, String)> = BTreeMap::new();
    let (mut ran, mut called_out, mut failures) = (0u64, 0u64, 0u64);
    for op in 0..=0xFFFFu16 {
        let mut rng = Rng(seed << 32 | op as u64);
        for _ in 0..rounds {
            let mut code = vec![op];
            code.extend((0..11).map(|_| rng.operand() as u16));
            let case = Case::random(&mut rng, code);
            match single(&case, &mut core, &mut buf) {
                Ok(true) => ran += 1,
                Ok(false) => called_out += 1,
                Err(e) => {
                    failures += 1;
                    let what =
                        format!("{op:04x} {:04x?} sr={:04x}: {e}", &case.code[1..5], case.sr);
                    bad.entry(family(op)).or_insert((0, what)).0 += 1;
                }
            }
        }
    }
    std::println!("fuzz: {ran} matched, {called_out} called out, {failures} failed");
    for (n, what) in bad.values().take(80) {
        std::println!("  x{n:<4} {what}");
    }
    assert_eq!(failures, 0, "{} opcode families differ", bad.len());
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
    let rounds = env("VP_FUZZ_BLOCKS", 60_000);
    let mut rng = Rng(env("VP_FUZZ_SEED", 1) << 32 | 0xB10C);
    let mut store = Storage::new();
    let mut core = store.core();
    let mut buf = vec![0u8; MEM];
    let (mut ran, mut skipped, mut failures) = (0u32, 0u32, Vec::new());
    'case: for _ in 0..rounds {
        let code = random_block(&mut rng);
        let case = Case::random(&mut rng, code);
        let code_bytes: Vec<u8> = case.code.iter().flat_map(|w| w.to_be_bytes()).collect();
        let mut o = case.oracle();
        case.load(&mut core, &mut buf);
        let mut mem = VpMemory::new(&mut buf);
        let r = core.run(&mut mem, 1, &[]);
        if r.exit != VpExit::BudgetExhausted {
            failures.push(format!("{:04x?}: exit {:?}", case.code, r.exit));
            continue;
        }
        for _ in 0..r.instructions {
            let divide = {
                let op = o.bus.read_word(o.cpu.pc);
                op & 0xF0C0 == 0x80C0 || op & 0xFFC0 == 0x4C40
            };
            o.cpu.step(&mut o.bus);
            if divide && o.cpu.flag_v() {
                skipped += 1; // overflow: N and Z undefined from here on
                continue 'case;
            }
            // Wrote on itself without a cache flush. Checked after every
            // step: a patched instruction can put the original bytes back.
            if o.bus.as_slice()[CODE as usize..][..code_bytes.len()] != code_bytes[..] {
                skipped += 1;
                continue 'case;
            }
        }
        match diff(&o, &core, &buf, 0, None) {
            None => ran += 1,
            Some(d) => failures.push(format!("{:04x?} sr={:04x}: {d}", case.code, case.sr)),
        }
    }
    std::println!(
        "blocks: {ran} matched, {skipped} skipped, {} failed",
        failures.len()
    );
    for f in failures.iter().take(20) {
        std::println!("  {f}");
    }
    assert!(failures.is_empty());
    assert!(ran as u64 > rounds / 2, "most cases were skipped");
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}
