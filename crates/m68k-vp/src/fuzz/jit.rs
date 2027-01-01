//! Native code against the interpreter: the same block on both, and everything architectural compared.
//!
//! The interpreter goes one instruction at a time, with every flag exact. Native code translates a block the first
//! time it sees it here, and stops where the block does.

use super::*;
use crate::jit::{Checker, Jit, JitStats, JitTables};
use std::boxed::Box;
use vp_jit::hosted::HostedCode;

/// Bytes of a case that its block must not write to, with a mask: its code, and what the tables say but for the history.
fn fixed(case: &Case, before: &mut [u8]) -> Vec<(usize, u8)> {
    let mut fixed = Vec::new();
    let size = before.len();
    for at in code_places(case, before).into_iter().flatten() {
        let at = at as usize % size;
        fixed.extend([(at, 0xFF), (at + 1, 0xFF)]);
    }
    if let Some(m) = &case.mmu {
        for (at, _) in &m.tables {
            let at = *at as usize;
            fixed.extend([(at, 0xFF), (at + 1, 0xFF), (at + 2, 0xFF), (at + 3, 0xE7)]);
        }
    }
    fixed
}

/// Memory with pages that are not lent, as if they were a device's: native code has the interpreter do each access there, and
/// goes on after it.
struct Partly<'a> {
    memory: VpMemory<'a>,
    /// By the low bits of a page's number.
    refused: u32,
}

impl VpBus for Partly<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        self.memory.read8(addr)
    }
    fn read16(&mut self, addr: u32) -> u16 {
        self.memory.read16(addr)
    }
    fn read32(&mut self, addr: u32) -> u32 {
        self.memory.read32(addr)
    }
    fn write8(&mut self, addr: u32, value: u8) {
        self.memory.write8(addr, value);
    }
    fn write16(&mut self, addr: u32, value: u16) {
        self.memory.write16(addr, value);
    }
    fn write32(&mut self, addr: u32, value: u32) {
        self.memory.write32(addr, value);
    }
    fn lend_page(&mut self, addr: u32) -> Option<crate::HostPage> {
        if self.refused >> (addr >> 12 & 31) & 1 != 0 {
            return None;
        }
        self.memory.lend_page(addr)
    }
    /// So NOP is a fence, which must leave the flags alone.
    fn beside_another(&self) -> bool {
        true
    }
    fn map_generation(&self) -> u64 {
        self.memory.map_generation()
    }
}

struct Pair<'a> {
    native: VpCore<'a>,
    plain: VpCore<'a>,
    buf: [Vec<u8>; 2],
}

enum Outcome {
    Same,
    Skipped,
}

impl Pair<'_> {
    /// Run `case`, whose block has `count` instructions.
    fn compare(&mut self, case: &Case, count: u32) -> Result<Outcome, String> {
        let (native, plain) = (&mut self.native, &mut self.plain);
        let [ours, theirs] = &mut self.buf;
        case.load(native, ours);
        case.load(plain, theirs);
        let before = theirs.clone();
        let fixed = fixed(case, &mut before.clone());
        let size = before.len();

        // None, or half of them, or all.
        let mut rng =
            Rng(u64::from(case.pc) << 32 | u64::from(case.sr) << 16 | u64::from(case.code[0]));
        let refused = match rng.next() % 4 {
            0 | 1 => 0,
            2 => rng.next(),
            _ => u32::MAX,
        };
        let mut mem = Partly {
            memory: VpMemory::new(ours),
            refused,
        };
        let mut n = 0;
        let mut exit = VpExit::BudgetExhausted;
        let end = case.pc.wrapping_add(2 * case.code.len() as u32);
        // What is not native is the interpreter's, up to the block's end or an exception.
        while n < count && exit == VpExit::BudgetExhausted {
            let r = native.run(&mut mem, 1, &[]);
            n += r.instructions;
            exit = r.exit;
            if !(case.pc..end).contains(&native.cpu.pc) || native.cpu.halted {
                break;
            }
        }
        let mut mem = VpMemory::new(theirs);
        let mut skip = false;
        // What is left to the host stops one instruction later, and is not counted.
        let trapped = exit != VpExit::BudgetExhausted && exit != VpExit::Stopped;
        let r = plain.run_hooked(&mut mem, n + u32::from(trapped), |_, mem| {
            let now = mem.as_slice();
            let same = |&(at, m): &(usize, u8)| (now[at % size] ^ before[at % size]) & m == 0;
            skip |= !fixed.iter().all(same);
            !skip
        });
        if skip || case.sr & (SR_T1 | SR_T0) != 0 {
            return Ok(Outcome::Skipped);
        }
        if native.cpu.halted || plain.cpu.halted {
            return if native.cpu.halted == plain.cpu.halted {
                Ok(Outcome::Same)
            } else {
                Err("only one halted".into())
            };
        }
        if (exit, n) != (r.exit, r.instructions) {
            return Err(format!(
                "exit {exit:?} after {n}, not {:?} after {}",
                r.exit, r.instructions
            ));
        }
        let sp = plain.cpu.r[15];
        // An access error's frame has flags that nothing reads, which are not kept up to date.
        let frame = access_error_at(plain, theirs, sp).then(|| stacked_ccr(plain, theirs) as usize);
        let (a, b) = (&native.cpu.state, &plain.cpu.state);
        for i in 0..16 {
            if a.r[i] != b.r[i] {
                return Err(format!("r{i} {:#x}, not {:#x}", a.r[i], b.r[i]));
            }
        }
        let rest = |c: &CpuState| {
            (
                (c.pc, c.sys, c.usp, c.isp, c.msp, c.mmusr),
                (c.stopped, c.sfc, c.dfc, c.tc, c.irq_level),
            )
        };
        if rest(a) != rest(b) {
            return Err(format!("{:x?}, not {:x?}", rest(a), rest(b)));
        }
        if frame.is_none() && a.ccr != b.ccr {
            return Err(format!("CCR {:#x}, not {:#x}", a.ccr, b.ccr));
        }
        if format!("{:?}", a.fpu) != format!("{:?}", b.fpu) {
            return Err("FPU".into());
        }
        for (i, (x, y)) in ours.iter().zip(theirs.iter()).enumerate() {
            if x != y && frame != Some(i) {
                return Err(format!("mem[{i:#x}] {x:#x}, not {y:#x}"));
            }
        }
        Ok(Outcome::Same)
    }
}

/// What `--show-native` prints: each instruction once, and all of the block's code.
fn listed(block: &crate::jit::Shown) {
    let (mut pc, mut words) = (block.pc, block.starts[0] as usize);
    for (ir, native) in block.instructions() {
        assert_eq!(ir[0].pc, pc);
        assert_eq!(ir.iter().filter(|i| i.retire).count(), 1);
        pc = ir[ir.len() - 1].next_pc();
        words += native.len();
    }
    assert_eq!(pc - block.pc, 2 * block.source.len() as u32);
    assert!(words <= block.native.len() && words == block.starts[block.starts.len() - 1] as usize);
}

fn with_pair(mapped: bool, f: impl FnOnce(&mut Pair)) -> JitStats {
    let (mut a, mut b) = (Storage::new(), Storage::new());
    let mut code = HostedCode::new(1 << 22).expect("memory to run code from");
    let mut tables = Box::new_uninit();
    let mut native = a.core();
    let mut jit = Jit::new(&mut code, JitTables::new(&mut tables)).unwrap();
    jit.hot = 0;
    jit.show = Some(listed);
    // What a board has instead of all this: it is not to cry wolf.
    let mut checker = Box::new_uninit();
    jit.checker = Some(Checker::new(&mut checker));
    native.jit = Some(jit);
    let size = if mapped { MAPPED_MEM } else { MEM };
    let mut pair = Pair {
        native,
        plain: b.core(),
        buf: [vec![0; size], vec![0; size]],
    };
    f(&mut pair);
    let stats = pair.native.jit.as_ref().unwrap().stats();
    std::println!("{stats:?}");
    assert!(stats.checks > stats.blocks);
    assert_eq!(stats.wrong, 0, "the first at {:#x}", stats.first_wrong);
    stats
}

fn sweep(mapped: bool) {
    let (rounds, seed) = (env("VP_FUZZ_ROUNDS", 6), env("VP_FUZZ_SEED", 1));
    let step = if cfg!(debug_assertions) { 7 } else { 1 };
    let mut bad: BTreeMap<u16, (u32, String)> = BTreeMap::new();
    let (mut ran, mut skipped) = (0u32, 0u32);
    with_pair(mapped, |pair| {
        for op in (0..=0xFFFFu16).step_by(step) {
            let mut rng = Rng(seed << 32 | 0x1D << 24 | op as u64);
            for _ in 0..rounds {
                let mut code = vec![op];
                code.extend((0..11).map(|_| rng.operand() as u16));
                // Nothing of its block follows it but a branch.
                let mut bytes: Vec<u8> = code.iter().flat_map(|w| w.to_be_bytes()).collect();
                bytes.resize(32, 0);
                let mut out = [IrInstr::EMPTY; MAX_EXPANSION];
                decode_block(&mut VpMemory::new(&mut bytes), 0, &mut out, false);
                code.truncate(out[0].len as usize / 2);
                code.push(0x6002);
                let case = if mapped {
                    Case::random_mapped(&mut rng, code)
                } else {
                    Case::random(&mut rng, code)
                };
                match pair.compare(&case, 1) {
                    Ok(Outcome::Same) => ran += 1,
                    Ok(Outcome::Skipped) => skipped += 1,
                    Err(e) => {
                        let what = format!(
                            "{:04x?} sr={:04x} pc={:x}: {e}",
                            case.code, case.sr, case.pc
                        );
                        bad.entry(family(op)).or_insert((0, what)).0 += 1;
                    }
                }
            }
        }
    });
    std::println!("jit opcodes: {ran} matched, {skipped} skipped");
    for (n, what) in bad.values().take(40) {
        std::println!("  x{n:<4} {what}");
    }
    assert!(bad.is_empty(), "{} opcode families differ", bad.len());
    assert!(ran > skipped, "most cases were skipped");
}

#[test]
fn every_opcode_is_the_interpreters() {
    sweep(false);
}

#[test]
fn every_opcode_is_the_interpreters_through_the_mmu() {
    sweep(true);
}

fn blocks(mapped: bool) {
    let default = if cfg!(debug_assertions) {
        10_000
    } else {
        100_000
    };
    let rounds = env("VP_FUZZ_BLOCKS", default);
    let mut rng = Rng(env("VP_FUZZ_SEED", 1) << 32 | 0x1D10C);
    let (mut ran, mut skipped, mut failures) = (0u64, 0u64, Vec::new());
    let stats = with_pair(mapped, |pair| {
        for _ in 0..rounds {
            let mut code = random_block(&mut rng);
            // A condition can look at each flag there.
            if rng.next().is_multiple_of(2) {
                let last = code.len() - 1;
                code[last] = 0x50C0 | (rng.next() as u16 & 0xF07 & 0xF00) | rng.next() as u16 & 7;
                code.push(0x6002 | (2 + rng.next() as u16 % 14) << 8);
            }
            let case = if mapped {
                Case::random_mapped(&mut rng, code)
            } else {
                Case::random(&mut rng, code)
            };
            match pair.compare(&case, 64) {
                Ok(Outcome::Same) => ran += 1,
                Ok(Outcome::Skipped) => skipped += 1,
                Err(e) => failures.push(format!(
                    "{:04x?} sr={:04x} pc={:x}: {e}",
                    case.code, case.sr, case.pc
                )),
            }
        }
    });
    std::println!(
        "jit blocks: {ran} matched, {skipped} skipped, {} failed",
        failures.len()
    );
    for f in failures.iter().take(20) {
        std::println!("  {f}");
    }
    assert!(failures.is_empty());
    assert!(ran > rounds / 2, "most cases were skipped");
    assert!(stats.instructions > rounds, "little of it was native");
}

#[test]
fn random_blocks_are_the_interpreters() {
    blocks(false);
}

#[test]
fn random_blocks_are_the_interpreters_through_the_mmu() {
    blocks(true);
}
