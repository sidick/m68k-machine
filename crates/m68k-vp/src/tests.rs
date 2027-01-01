//! Correctness gates (docs/cpu-core-poc-results.md's brief, both
//! mandatory):
//!
//! 1. Retired-instruction parity: calibrate exactly like
//!    `crates/cpu-bench`'s `calibrate` does against
//!    `m68k/cpubench/kernels.s`'s own metadata tables.
//! 2. Differential state check: run the same call on `m68k-vp` and on
//!    m68k-rs's `CpuCore`/`LinearMemoryBus` and assert D0-D7/A0-A7/PC and
//!    the full guest RAM match byte-for-byte.
//!
//! Shares the exact addresses and calling convention `crates/cpu-bench`
//! uses (same blob, same buffers, same stack, same sentinel) so both
//! gates exercise the identical instruction stream that crate measures.

use crate::fuzz::Storage;
use crate::ir::MAX_OPS;
use crate::{VpCore, VpExit, VpMemory};
use m68k::core::memory::{AddressBus, LinearMemoryBus};
use m68k::{CpuCore, CpuType};

static KERNELS_BIN: &[u8] = include_bytes!("../../../m68k/cpubench/kernels.bin");

const BUS_SIZE: usize = 0x0004_0000; // 256 KiB, power of two.
const KERNEL_BASE: u32 = 0x0000_0000;
const BUF_A: u32 = 0x0000_1000;
const BUF_B: u32 = 0x0000_2000;
const STACK_TOP: u32 = 0x0003_FF00;
const RETURN_SENTINEL: u32 = 0;
const CALIBRATION_ITERS: u32 = 97; // matches crates/cpu-bench, not a round number.

struct KernelMeta {
    name: &'static str,
    entry: u32,
    instrs_per_iter: u32,
    fixed_overhead: u32,
    buffers: u8,
}

const KERNEL_NAMES: [(&str, u8); 11] = [
    ("reg_addq_bra", 0),
    ("reg_tst_bne", 0),
    ("reg_mix", 0),
    ("mem_copy", 2),
    ("mem_fill", 1),
    ("struct_walk", 1),
    ("movem_saverestore", 1),
    ("jsr_rts_chain", 0),
    ("muldiv_mix", 0),
    ("bitfield_ops", 1),
    ("cmp_branchy", 0),
];

fn read_u32_be(bytes: &[u8], offset: usize) -> u32 {
    let slice = &bytes[offset..offset + 4];
    u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]])
}

fn parse_kernel_table() -> std::vec::Vec<KernelMeta> {
    let count = read_u32_be(KERNELS_BIN, 0) as usize;
    assert_eq!(
        count,
        KERNEL_NAMES.len(),
        "kernels.bin's _KernelCount does not match this test's KERNEL_NAMES"
    );
    let table_off = 4;
    let instrs_off = table_off + count * 4;
    let fixed_off = instrs_off + count * 4;
    let mut kernels = std::vec::Vec::with_capacity(count);
    for (index, (name, buffers)) in KERNEL_NAMES.iter().enumerate() {
        let entry_offset = read_u32_be(KERNELS_BIN, table_off + index * 4);
        let instrs_per_iter = read_u32_be(KERNELS_BIN, instrs_off + index * 4);
        let fixed_overhead = read_u32_be(KERNELS_BIN, fixed_off + index * 4);
        kernels.push(KernelMeta {
            name,
            entry: KERNEL_BASE + entry_offset,
            instrs_per_iter,
            fixed_overhead,
            buffers: *buffers,
        });
    }
    kernels
}

fn new_vp_mem(buf: &mut [u8]) -> VpMemory<'_> {
    let mut mem = VpMemory::new(buf);
    mem.load(KERNEL_BASE, KERNELS_BIN);
    mem
}

fn prepare_vp(core: &mut VpCore, kernel: &KernelMeta, iterations: u32) {
    *core.cpu = crate::VpCpu::new();
    core.cpu.cacr = crate::cpu::CACR_IE;
    core.cpu.flush_pending = true;
    core.cpu.pc = kernel.entry;
    core.cpu.r[0] = iterations;
    core.cpu.r[15] = STACK_TOP;
    if kernel.buffers >= 1 {
        core.cpu.r[8] = BUF_A;
    }
    if kernel.buffers >= 2 {
        core.cpu.r[9] = BUF_B;
    }
}

fn fresh_m68k() -> CpuCore {
    let mut cpu = CpuCore::new();
    cpu.set_cpu_type(CpuType::M68040);
    cpu.set_sr(0x2700);
    cpu.set_a(7, STACK_TOP);
    cpu
}

fn prepare_m68k(cpu: &mut CpuCore, kernel: &KernelMeta, iterations: u32) {
    cpu.pc = kernel.entry;
    cpu.set_d(0, iterations);
    if kernel.buffers >= 1 {
        cpu.set_a(0, BUF_A);
    }
    if kernel.buffers >= 2 {
        cpu.set_a(1, BUF_B);
    }
}

/// Gate 1: retired-instruction parity, run for every kernel.
#[test]
fn every_kernel_calibrates_on_vp() {
    let kernels = parse_kernel_table();
    let mut buf = std::vec![0u8; BUS_SIZE];
    let mut mem = new_vp_mem(&mut buf);
    let mut store = Storage::new();
    let mut core = store.core();

    for kernel in &kernels {
        prepare_vp(&mut core, kernel, CALIBRATION_ITERS);
        mem.write_u32(STACK_TOP, RETURN_SENTINEL);

        let expected = kernel.fixed_overhead + CALIBRATION_ITERS * kernel.instrs_per_iter;
        let budget = expected + 64;
        let result = core.run(&mut mem, budget, &[RETURN_SENTINEL]);

        assert_eq!(
            result.exit,
            VpExit::WatchedPc(RETURN_SENTINEL),
            "kernel {}: m68k-vp did not stop at its own RTS (exit={:?})",
            kernel.name,
            result.exit
        );
        assert_eq!(
            result.instructions, expected,
            "kernel {}: m68k-vp retired {} instructions over {CALIBRATION_ITERS} outer \
             iterations, but kernels.s's own tables document {expected} \
             (fixed_overhead={} + iterations * instrs_per_iter={})",
            kernel.name, result.instructions, kernel.fixed_overhead, kernel.instrs_per_iter,
        );
    }
}

/// Gate 2: differential state check against m68k-rs, byte-for-byte,
/// after an identical calibration-length run.
#[test]
fn every_kernel_matches_m68k_rs() {
    let kernels = parse_kernel_table();

    for kernel in &kernels {
        // m68k-rs side.
        let mut m68k_bus = LinearMemoryBus::new(BUS_SIZE);
        m68k_bus.load(KERNEL_BASE, KERNELS_BIN);
        let mut m68k_cpu = fresh_m68k();
        prepare_m68k(&mut m68k_cpu, kernel, CALIBRATION_ITERS);
        m68k_bus.write_long(STACK_TOP, RETURN_SENTINEL);
        let expected = kernel.fixed_overhead + CALIBRATION_ITERS * kernel.instrs_per_iter;
        let budget = expected + 64;
        let m68k_result = m68k_cpu.run_batch(&mut m68k_bus, budget, &[RETURN_SENTINEL]);
        assert!(
            matches!(
                m68k_result.exit,
                m68k::core::types::BatchExit::WatchedPc {
                    pc: RETURN_SENTINEL
                }
            ),
            "kernel {}: m68k-rs oracle did not stop at its own RTS (exit={:?})",
            kernel.name,
            m68k_result.exit
        );

        // m68k-vp side.
        let mut vp_buf = std::vec![0u8; BUS_SIZE];
        let mut vp_mem = new_vp_mem(&mut vp_buf);
        let mut store = Storage::new();
        let mut vp_core = store.core();
        prepare_vp(&mut vp_core, kernel, CALIBRATION_ITERS);
        vp_mem.write_u32(STACK_TOP, RETURN_SENTINEL);
        let vp_result = vp_core.run(&mut vp_mem, budget, &[RETURN_SENTINEL]);
        assert_eq!(
            vp_result.exit,
            VpExit::WatchedPc(RETURN_SENTINEL),
            "kernel {}: m68k-vp did not stop at its own RTS (exit={:?})",
            kernel.name,
            vp_result.exit
        );

        assert_eq!(
            vp_result.instructions, m68k_result.instructions,
            "kernel {}: retired-instruction count differs between cores",
            kernel.name
        );

        for d in 0..8u8 {
            assert_eq!(
                vp_core.cpu.r[d as usize],
                m68k_cpu.d(d as usize),
                "kernel {}: D{d} differs (vp={:#x} m68k-rs={:#x})",
                kernel.name,
                vp_core.cpu.r[d as usize],
                m68k_cpu.d(d as usize),
            );
        }
        for a in 0..8u8 {
            assert_eq!(
                vp_core.cpu.r[8 + a as usize],
                m68k_cpu.a(a as usize),
                "kernel {}: A{a} differs (vp={:#x} m68k-rs={:#x})",
                kernel.name,
                vp_core.cpu.r[8 + a as usize],
                m68k_cpu.a(a as usize),
            );
        }
        assert_eq!(
            vp_core.cpu.pc, m68k_cpu.pc,
            "kernel {}: PC differs (vp={:#x} m68k-rs={:#x})",
            kernel.name, vp_core.cpu.pc, m68k_cpu.pc
        );
        assert_eq!(
            vp_mem.as_slice(),
            m68k_bus.as_slice(),
            "kernel {}: guest RAM differs byte-for-byte",
            kernel.name
        );
    }
}

/// STOP whose new mask admits an interrupt that is already pending never
/// stops: the interrupt is taken and no `Stopped` exit is seen, on both
/// run paths. (Found by replaying a Kickstart boot.)
#[test]
fn stop_with_a_pending_interrupt_does_not_stop() {
    for hooked in [false, true] {
        let mut buf = std::vec![0u8; BUS_SIZE];
        let mut mem = VpMemory::new(&mut buf);
        mem.write_u32(0x64 + 8, 0x2000); // level 3 autovector
        mem.load(0x1000, &[0x4E, 0x72, 0x20, 0x00]); // STOP #$2000
        mem.load(0x2000, &[0x70, 0x07, 0x60, 0xFE]); // MOVEQ #7,D0 ; BRA .
        let mut store = Storage::new();
        let mut core = store.core();
        core.cpu.set_sr(0x2700);
        core.cpu.pc = 0x1000;
        core.cpu.r[15] = STACK_TOP;
        core.cpu.irq_level = 3;
        let result = if hooked {
            core.run_hooked(&mut mem, 4, |_, _| true)
        } else {
            core.run(&mut mem, 4, &[])
        };
        assert_eq!(result.exit, VpExit::BudgetExhausted, "hooked={hooked}");
        assert_eq!(core.cpu.r[0], 7);
        assert_eq!(core.cpu.sr() & 0x0700, 0x0300);
        // Format 0 frame: SR, PC past the STOP, vector offset.
        assert_eq!(mem.read_u32(STACK_TOP - 8), 0x2000_0000);
        assert_eq!(mem.read_u32(STACK_TOP - 4), 0x1004_006C);
    }
}

/// Only a cache operation that names the instruction cache discards
/// translated code.
#[test]
fn data_cache_push_keeps_translations() {
    for (op, flushes) in [(0xF478u16, 0), (0xF4B8, 1), (0xF4F8, 1)] {
        let mut buf = std::vec![0u8; BUS_SIZE];
        let mut mem = VpMemory::new(&mut buf);
        let [hi, lo] = op.to_be_bytes();
        mem.load(0x1000, &[hi, lo, 0x4E, 0x71, 0x60, 0xFE]); // CPUSHA ; NOP ; BRA .
        let mut store = Storage::new();
        let mut core = store.core();
        core.cpu.set_sr(0x2700);
        core.cpu.pc = 0x1000;
        core.cpu.cacr = crate::cpu::CACR_IE;
        core.cpu.flush_pending = true; // of nothing, which is not counted
        let before = core.cache.flushes;
        core.run(&mut mem, 4, &[]);
        assert_eq!(core.cache.flushes - before, flushes, "opcode {op:04x}");
    }
}

/// With the instruction cache off, code may be changed and run at once, even
/// the next instruction. With it on, the old code runs until a flush.
#[test]
fn changed_code_runs_at_once_with_the_cache_off() {
    #[rustfmt::skip]
    let code: [u16; 9] = [
        0x4EB8, 0x2000,         // JSR $2000
        0x31C0, 0x2000,         // MOVE.W D0,$2000
        0x4EB8, 0x2000,         // JSR $2000
        0x31C1, 0x1010,         // MOVE.W D1,$1010 (the next instruction)
        0x4E71,                 // NOP
    ];
    for (cacr, d2, d3) in [(0, 2, 5), (0x8000, 1, 0)] {
        for hooked in [false, true] {
            let mut buf = std::vec![0u8; BUS_SIZE];
            let mut mem = VpMemory::new(&mut buf);
            let bytes: std::vec::Vec<u8> = code.iter().flat_map(|w| w.to_be_bytes()).collect();
            mem.load(0x1000, &bytes);
            mem.load(0x2000, &[0x74, 1, 0x4E, 0x75]); // MOVEQ #1,D2 ; RTS
            let mut store = Storage::new();
            let mut core = store.core();
            core.cpu.cacr = cacr;
            core.cpu.flush_pending = true;
            core.cpu.pc = 0x1000;
            core.cpu.r[15] = 0x3000;
            core.cpu.r[0] = 0x7402; // MOVEQ #2,D2
            core.cpu.r[1] = 0x7605; // MOVEQ #5,D3
            if hooked {
                core.run_hooked(&mut mem, 9, |_, _| true);
            } else {
                core.run(&mut mem, 9, &[]);
            }
            assert_eq!(
                (core.cpu.r[2], core.cpu.r[3]),
                (d2, d3),
                "{cacr:x} {hooked}"
            );
        }
    }
}

/// Code changed without a flush runs in the next epoch at the latest, with
/// translation off and on, wherever the change and the page ends are. With
/// the check off it never does.
#[test]
fn changed_code_is_noticed_in_the_next_epoch() {
    // Where the block is, its words, and the word that changes to what.
    let blocks: [(u32, &[u16], usize, u16); 5] = [
        (0x2000, &[0x7401, 0x4E75], 0, 0x7402), // MOVEQ #1,D2 ; RTS
        // MOVE.L #1,D2 ; RTS, whole, and with the constant on the next page.
        (0x2000, &[0x243C, 0, 1, 0x4E75], 2, 2),
        (0x2FFE, &[0x243C, 0, 1, 0x4E75], 2, 2),
        // MOVEQ #1,D2 ; MOVE.W #0,D3 across the page end ; RTS
        (0x2FFC, &[0x7401, 0x363C, 0, 0x4E75], 0, 0x7402),
        // Line-F for its second word, until that makes it FMOVE.L FPIAR,D2.
        (0x2000, &[0xF202, 0x0017, 0x4E75], 1, 0xA400),
    ];
    for (i, &(at, words, change, to)) in blocks.iter().enumerate() {
        for mapped in [false, true] {
            for (check_every, hooked) in [(1, false), (1, true), (0, false), (0, true)] {
                let mut buf = std::vec![0u8; BUS_SIZE];
                let mut mem = VpMemory::new(&mut buf);
                let bytes: std::vec::Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
                mem.load(at, &bytes);
                mem.load(0x5100, &[0x4E, 0x71, 0x4A, 0xFC]); // NOP ; ILLEGAL
                let mut store = Storage::new();
                let mut core = store.core();
                core.cache.check_every = check_every;
                core.cpu.set_sr(0x2700);
                core.cpu.cacr = crate::cpu::CACR_IE;
                core.cpu.flush_pending = true;
                if mapped {
                    // Everything transparent, so no tables are needed.
                    core.cpu.ttr = [0x00FF_C000, 0, 0x00FF_C000, 0];
                    core.cpu.tc = 0x8000;
                    core.cpu.mmu_pending = true;
                }
                let step = |core: &mut VpCore, mem: &mut VpMemory| {
                    if hooked {
                        core.run_hooked(mem, 1, |_, _| true).exit
                    } else {
                        core.run(mem, 1, &[]).exit
                    }
                };
                let mut call = |mem: &mut VpMemory| {
                    core.cpu.pc = at;
                    core.cpu.r[2] = 0;
                    core.cpu.fpu.fpiar = 2;
                    core.cpu.r[15] = 0x4000; // returns to 0
                    for _ in 0..4 {
                        if core.cpu.pc == 0 {
                            break;
                        }
                        let exit = step(&mut core, mem);
                        if exit == VpExit::Fline {
                            break;
                        }
                    }
                    assert_eq!(core.cpu.mmu.on, mapped);
                    let end = (core.cpu.r[2], core.cache.stale, core.cache.decodes);
                    // A trap is not counted; the handler after it would be.
                    core.cpu.pc = 0x5100;
                    step(&mut core, mem);
                    end
                };
                let old = if i == 4 { 0 } else { 1 };
                let what = std::format!("block {i} {mapped} {check_every} {hooked}");
                assert_eq!(call(&mut mem).0, old, "{what}");
                let before = call(&mut mem);
                let again = call(&mut mem);
                assert_eq!((again.0, again.1), (old, 0), "{what}");
                // Only blocks that end in a trap, as the one at $5100 does.
                let traps = if i == 4 { 2 } else { 1 };
                let decodes = if check_every == 0 { 0 } else { traps };
                assert_eq!(again.2 - before.2, decodes, "{what}: decoded again");
                mem.load(at + 2 * change as u32, &to.to_be_bytes());
                let (d2, stale, _) = call(&mut mem);
                assert_eq!(d2, if check_every == 0 { old } else { 2 }, "{what}");
                assert_eq!(stale != 0, check_every != 0 && i != 4, "{what}");
            }
        }
    }
}

/// When changed code is noticed does not depend on how the instructions are
/// split into runs, which differs between a recording and its replay, as
/// long as the change is at the start of a block.
#[test]
fn changed_code_is_noticed_at_the_same_instruction() {
    #[rustfmt::skip]
    let code: [u16; 16] = [
        0x4EB8, 0x2000,         // JSR $2000
        0xD682,                 // ADD.L D2,D3
        0x5380,                 // SUBQ.L #1,D0
        0x66F6,                 // BNE.S to the JSR
        0x31C1, 0x2000,         // MOVE.W D1,$2000
        0x203C, 0, 1000,        // MOVE.L #1000,D0
        0x4EB8, 0x2000,         // the same loop again
        0xD682, 0x5380, 0x66F6,
        0x60FE,                 // BRA.S *
    ];
    let sum = |chunk: u32| {
        let mut buf = std::vec![0u8; BUS_SIZE];
        let mut mem = VpMemory::new(&mut buf);
        let bytes: std::vec::Vec<u8> = code.iter().flat_map(|w| w.to_be_bytes()).collect();
        mem.load(0x1000, &bytes);
        mem.load(0x2000, &[0x74, 1, 0x4E, 0x75]); // MOVEQ #1,D2 ; RTS
        let mut store = Storage::new();
        let mut core = store.core();
        core.cache.check_every = 1024;
        core.cpu.cacr = crate::cpu::CACR_IE;
        core.cpu.flush_pending = true;
        core.cpu.pc = 0x1000;
        core.cpu.r[0] = 100;
        core.cpu.r[1] = 0x7402; // MOVEQ #2,D2
        core.cpu.r[15] = 0x4000;
        let mut left = 7000;
        while left != 0 {
            left -= core
                .run_hooked(&mut mem, chunk.min(left), |_, _| true)
                .instructions;
        }
        assert_eq!(core.cache.stale, 1);
        core.cpu.r[3]
    };
    let whole = sum(7000);
    // Some of the 1000 calls ran the old code, and most the new.
    assert!((1600..2100).contains(&whole), "{whole}");
    for chunk in [1, 7, 424, 1023, 1025] {
        assert_eq!(sum(chunk), whole, "runs of {chunk}");
    }
}

/// Memory that keeps a list of the writes: address, value, bytes.
struct Recorded<'a>(VpMemory<'a>, std::vec::Vec<(u32, u32, u32)>);

impl crate::VpBus for Recorded<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        self.0.read_u8(addr)
    }
    fn read16(&mut self, addr: u32) -> u16 {
        self.0.read_u16(addr)
    }
    fn read32(&mut self, addr: u32) -> u32 {
        self.0.read_u32(addr)
    }
    fn write8(&mut self, addr: u32, v: u8) {
        self.1.push((addr, v.into(), 1));
        self.0.write_u8(addr, v);
    }
    fn write16(&mut self, addr: u32, v: u16) {
        self.1.push((addr, v.into(), 2));
        self.0.write_u16(addr, v);
    }
    fn write32(&mut self, addr: u32, v: u32) {
        self.1.push((addr, v, 4));
        self.0.write_u32(addr, v);
    }
}

/// Memory looks the same without it, a device does not.
#[test]
fn a_failed_compare_and_swap_still_writes() {
    for (code, writes) in [
        // CAS.W D0,D1,(A0) and CAS2.W D0:D0,D1:D1,(A0):(A1)
        (&[0x0CD0u16, 0x0040][..], &[(0x100, 0x1234, 2)][..]),
        (&[0x0CFC, 0x8040, 0x9040], &[(0x100, 0x1234, 2)]),
    ] {
        let mut buf = std::vec![0u8; 0x1000];
        for (i, w) in code.iter().enumerate() {
            buf[i * 2..][..2].copy_from_slice(&w.to_be_bytes());
        }
        buf[0x100..0x104].copy_from_slice(&[0x12, 0x34, 0x56, 0x78]);
        let mut store = Storage::new();
        let mut core = store.core();
        core.cpu.r[8] = 0x100;
        core.cpu.r[9] = 0x102;
        let mut mem = Recorded(VpMemory::new(&mut buf), std::vec::Vec::new());
        core.run_hooked(&mut mem, 1, |_, _| true);
        assert_eq!(mem.1, writes);
        // The second operand of CAS2 lands on the first in D0.
        let last = if code.len() == 3 { 0x5678 } else { 0x1234 };
        assert_eq!(core.cpu.r[0], last);
    }
}

/// Memory that another processor writes to between any read and the write after it. `TAS` and `CAS` must not do one and then the other.
struct Shared<'a>(VpMemory<'a>);

impl crate::VpBus for Shared<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        let v = self.0.read_u8(addr);
        self.0.write_u8(addr, 0x55);
        v
    }
    fn read16(&mut self, addr: u32) -> u16 {
        let v = self.0.read_u16(addr);
        self.0.write_u16(addr, 0x5555);
        v
    }
    fn read32(&mut self, addr: u32) -> u32 {
        let v = self.0.read_u32(addr);
        self.0.write_u32(addr, 0x5555_5555);
        v
    }
    fn fetch16(&mut self, addr: u32) -> u16 {
        self.0.read_u16(addr)
    }
    fn write8(&mut self, _: u32, _: u8) {
        panic!("a write of its own");
    }
    fn write16(&mut self, _: u32, _: u16) {
        panic!("a write of its own");
    }
    fn write32(&mut self, _: u32, _: u32) {
        panic!("a write of its own");
    }
    fn lend_page(&mut self, addr: u32) -> Option<crate::HostPage> {
        self.0.lend_page(addr)
    }
    fn map_generation(&self) -> u64 {
        self.0.map_generation()
    }
}

#[test]
fn a_locked_access_to_memory_is_one_operation() {
    // The code; D0, D1; what is there; what is there then; D0 then; Z then.
    type Case = (&'static [u16], [u32; 2], u32, u32, u32, bool);
    let cases: [Case; 8] = [
        (&[0x4AD0], [0, 0], 0x0012_3456, 0x8012_3456, 0, true), // TAS (A0)
        (&[0x4AD0], [0, 0], 0x8112_3456, 0x8112_3456, 0, false),
        // CAS D0,D1,(A0), of a byte, a word and a longword, with and without success
        (
            &[0x0AD0, 0x0040],
            [0xFF12, 0xEE99],
            0x1234_5678,
            0x9934_5678,
            0xFF12,
            true,
        ),
        (
            &[0x0CD0, 0x0040],
            [0xFFFF_1234, 0xEEEE_ABCD],
            0x1234_5678,
            0xABCD_5678,
            0xFFFF_1234,
            true,
        ),
        (
            &[0x0ED0, 0x0040],
            [0x1234_5678, 0xCAFE_BABE],
            0x1234_5678,
            0xCAFE_BABE,
            0x1234_5678,
            true,
        ),
        (
            &[0x0AD0, 0x0040],
            [0xFF13, 0xEE99],
            0x1234_5678,
            0x1234_5678,
            0xFF12,
            false,
        ),
        (
            &[0x0CD0, 0x0040],
            [0xFFFF_1235, 0],
            0x1234_5678,
            0x1234_5678,
            0xFFFF_1234,
            false,
        ),
        (
            &[0x0ED0, 0x0040],
            [0x1234_5679, 0],
            0x1234_5678,
            0x1234_5678,
            0x1234_5678,
            false,
        ),
    ];
    for mmu in [false, true] {
        for (code, d, before, after, d0, z) in cases {
            let mut buf = std::vec![0u32; 0x800];
            // SAFETY: the same memory as bytes. As longwords, so that the host can lock any of them.
            let buf =
                unsafe { core::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), 0x2000) };
            for (i, w) in code.iter().enumerate() {
                buf[i * 2..][..2].copy_from_slice(&w.to_be_bytes());
            }
            buf[0x1100..0x1104].copy_from_slice(&before.to_be_bytes());
            let mut store = Storage::new();
            let mut core = store.core();
            (core.cpu.r[0], core.cpu.r[1], core.cpu.r[8]) = (d[0], d[1], 0x1100);
            if mmu {
                // Everything by transparent translation, which goes through the MMU's own paths.
                core.cpu.set_mmu_present(true);
                core.cpu.ttr = [0x00FF_C000, 0, 0x00FF_C000, 0];
                core.cpu.tc = 0x8000;
                core.cpu.mmu_changed();
            }
            let mut mem = Shared(VpMemory::new(buf));
            core.run_hooked(&mut mem, 1, |_, _| true);
            let what = std::format!("{code:04X?} with {d:X?}, MMU {mmu}");
            assert_eq!(mem.0.read_u32(0x1100), after, "{what}");
            assert_eq!(core.cpu.r[0], d0, "{what}");
            assert_eq!(core.cpu.ccr & 4 != 0, z, "{what}");
        }
    }
}

/// Memory whose low part goes away with RESET, as fast RAM does.
struct Vanishing<'a>(VpMemory<'a>, bool);

impl crate::VpBus for Vanishing<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        if self.1 && addr < 0x800 {
            return 0xFF;
        }
        self.0.read_u8(addr)
    }
    fn read16(&mut self, addr: u32) -> u16 {
        u16::from_be_bytes([self.read8(addr), self.read8(addr + 1)])
    }
    fn read32(&mut self, addr: u32) -> u32 {
        u32::from(self.read16(addr)) << 16 | u32::from(self.read16(addr + 2))
    }
    fn write8(&mut self, addr: u32, v: u8) {
        self.0.write_u8(addr, v);
    }
    fn write16(&mut self, addr: u32, v: u16) {
        self.0.write_u16(addr, v);
    }
    fn write32(&mut self, addr: u32, v: u32) {
        self.0.write_u32(addr, v);
    }
    fn reset_devices(&mut self) {
        self.1 = true;
    }
}

/// How every Amiga reboots: RESET and JMP (A0) side by side, in memory that may be gone
/// in between. With the instruction cache on or off, and wherever a block or a run ends.
#[test]
fn the_instruction_after_reset_is_fetched_before_it() {
    for cache_on in [false, true] {
        for nops in (0..8).chain(MAX_OPS - 8..MAX_OPS + 8) {
            // Blocks; a hook that goes on; a hook that stops after every instruction.
            for (hooked, go) in [(false, true), (true, true), (true, false)] {
                let mut buf = std::vec![0u8; 0x1000];
                let mut code = std::vec![0x4E71u16; nops];
                code.extend([0x4E70, 0x4ED0]);
                for (i, w) in code.iter().enumerate() {
                    buf[i * 2..][..2].copy_from_slice(&w.to_be_bytes());
                }
                // MOVEQ #42,D0; STOP #$2700
                buf[0x900..0x906].copy_from_slice(&[0x70, 42, 0x4E, 0x72, 0x27, 0]);
                let mut store = Storage::new();
                let mut core = store.core();
                core.cpu.cacr = if cache_on { 0x8000 } else { 0 };
                core.cpu.flush_pending = true;
                core.cpu.r[8] = 0x900;
                let mut mem = Vanishing(VpMemory::new(&mut buf), false);
                for _ in 0..nops + 8 {
                    let exit = if hooked {
                        core.run_hooked(&mut mem, 1, |_, _| go).exit
                    } else {
                        core.run(&mut mem, 1, &[]).exit
                    };
                    if exit == VpExit::Stopped {
                        break;
                    }
                    let expected = if go {
                        VpExit::BudgetExhausted
                    } else {
                        VpExit::BoundaryRequested
                    };
                    assert_eq!(exit, expected, "{cache_on} {nops} {hooked}");
                }
                assert_eq!(core.cpu.r[0], 42, "{cache_on} {nops} {hooked} {go}");
                assert!(mem.1);
            }
        }
    }
}

/// A processor that halts stays so, or starts at its vectors if the machine says so.
#[test]
fn a_machine_can_reset_a_halted_processor() {
    struct Restarting<'a>(VpMemory<'a>, u32);
    impl crate::VpBus for Restarting<'_> {
        fn read8(&mut self, addr: u32) -> u8 {
            self.0.read_u8(addr)
        }
        fn read16(&mut self, addr: u32) -> u16 {
            self.0.read_u16(addr)
        }
        fn read32(&mut self, addr: u32) -> u32 {
            self.0.read_u32(addr)
        }
        fn write8(&mut self, addr: u32, v: u8) {
            self.0.write_u8(addr, v);
        }
        fn write16(&mut self, addr: u32, v: u16) {
            self.0.write_u16(addr, v);
        }
        fn write32(&mut self, addr: u32, v: u32) {
            self.0.write_u32(addr, v);
        }
        fn resets_when_halted(&mut self) -> bool {
            self.1 = self.1.wrapping_sub(1);
            self.1 != u32::MAX
        }
    }
    for resets in [0, 1] {
        let mut buf = std::vec![0u8; 0x1000];
        buf[..8].copy_from_slice(&[0, 0, 0x0F, 0, 0, 0, 0x09, 0]);
        // MOVEQ #42,D0; STOP #$2700
        buf[0x900..0x906].copy_from_slice(&[0x70, 42, 0x4E, 0x72, 0x27, 0]);
        let mut store = Storage::new();
        let mut core = store.core();
        core.cpu.tc = 0x8000;
        core.cpu.halt();
        let mut mem = Restarting(VpMemory::new(&mut buf), resets);
        assert_eq!(core.run(&mut mem, 100, &[]).exit, VpExit::Stopped);
        assert_eq!(core.cpu.halted, resets == 0);
        assert_eq!(core.cpu.r[0], if resets == 0 { 0 } else { 42 });
        assert_eq!(core.cpu.tc, if resets == 0 { 0x8000 } else { 0 });
    }
    // And one that halts on its way into an interrupt: no page has a translation.
    let mut buf = std::vec![0u8; 0x1000];
    buf[..8].copy_from_slice(&[0, 0, 0x0F, 0, 0, 0, 0x09, 0]);
    buf[0x900..0x906].copy_from_slice(&[0x70, 42, 0x4E, 0x72, 0x27, 0]);
    let mut store = Storage::new();
    let mut core = store.core();
    core.cpu.set_mmu_present(true);
    core.cpu.tc = 0x8000;
    core.cpu.srp = 0x0A00;
    core.cpu.mmu_pending = true;
    core.cpu.set_sr(0x2000);
    core.cpu.irq_level = 3;
    let mut mem = Restarting(VpMemory::new(&mut buf), 1);
    let r = core.run(&mut mem, 100, &[]);
    assert_eq!((r.instructions, r.exit), (2, VpExit::Stopped));
    assert_eq!((core.cpu.halted, core.cpu.r[0]), (false, 42));
}

/// The trace exception comes between RESET and what follows it.
#[test]
fn a_traced_reset_is_traced_before_the_next_instruction() {
    let mut buf = std::vec![0u8; 0x1000];
    buf[..4].copy_from_slice(&[0x4E, 0x70, 0x70, 42]); // RESET; MOVEQ #42,D0
    buf[0x924..0x928].copy_from_slice(&0xA00u32.to_be_bytes());
    buf[0xA00..0xA04].copy_from_slice(&[0x4E, 0x72, 0x27, 0]); // STOP #$2700
    let mut store = Storage::new();
    let mut core = store.core();
    core.cpu.vbr = 0x900;
    core.cpu.set_sr(0xA700);
    core.cpu.r[15] = 0xF00;
    let mut mem = Vanishing(VpMemory::new(&mut buf), false);
    let r = core.run(&mut mem, 100, &[]);
    assert_eq!(r.exit, VpExit::Stopped);
    assert!(mem.1);
    assert_eq!(core.cpu.r[0], 0, "MOVEQ has not run");
    assert_eq!(core.cpu.pc, 0xA04);
}

/// Two memories at one address, and a write to `SWITCH` changes over, as AUTOCONFIG and the overlay do. The
/// bus counts the accesses that the core did not do itself.
struct Switched<'a> {
    memories: [VpMemory<'a>; 2],
    now: usize,
    /// Going to ROM's page: it may be read, and writes come here to be dropped.
    rom: u32,
    data: std::vec::Vec<u32>,
}

const SWITCH: u32 = 0x9000;

impl Switched<'_> {
    fn write(&mut self, addr: u32, bytes: &[u8]) {
        self.data.push(addr);
        if addr == SWITCH {
            self.now ^= 1;
        } else if addr & !0xFFF != self.rom {
            self.memories[self.now].load(addr, bytes);
        }
    }
}

impl crate::VpBus for Switched<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        self.data.push(addr);
        self.memories[self.now].read_u8(addr)
    }
    fn read16(&mut self, addr: u32) -> u16 {
        self.data.push(addr);
        self.memories[self.now].read_u16(addr)
    }
    fn read32(&mut self, addr: u32) -> u32 {
        self.data.push(addr);
        self.memories[self.now].read_u32(addr)
    }
    fn fetch16(&mut self, addr: u32) -> u16 {
        self.memories[0].read_u16(addr)
    }
    fn write8(&mut self, addr: u32, v: u8) {
        self.write(addr, &[v]);
    }
    fn write16(&mut self, addr: u32, v: u16) {
        self.write(addr, &v.to_be_bytes());
    }
    fn write32(&mut self, addr: u32, v: u32) {
        self.write(addr, &v.to_be_bytes());
    }
    fn lend_page(&mut self, addr: u32) -> Option<crate::HostPage> {
        if addr & !0xFFF == SWITCH {
            return None;
        }
        let mut page = self.memories[self.now].lend_page(addr)?;
        if addr & !0xFFF == self.rom {
            page.write = None;
        }
        Some(page)
    }
    fn map_generation(&self) -> u64 {
        self.memories[self.now].map_generation()
    }
}

fn mapped(core: &mut VpCore) {
    core.cpu.set_mmu_present(true);
    core.cpu.tc = 0x8000;
    // All addresses are what they are, for data and for code.
    core.cpu.ttr = [0x00FF_C000; 4];
    core.cpu.mmu_pending = true;
}

#[test]
fn a_page_goes_back_when_the_memory_map_changes() {
    // MOVE.L (A0),D0; MOVE.L D7,(A0); MOVE.W D7,(A1); MOVE.L (A0),D1; MOVE.L D7,4(A0); STOP #$2700
    let code = [
        0x2010u16, 0x2087, 0x3287, 0x2210, 0x2147, 0x0004, 0x4E72, 0x2700,
    ];
    for hooked in [false, true] {
        let mut buf = [std::vec![0u8; 0x10000], std::vec![0u8; 0x10000]];
        for (i, w) in code.iter().enumerate() {
            buf[0][i * 2..][..2].copy_from_slice(&w.to_be_bytes());
        }
        buf[0][0x2000..0x2004].copy_from_slice(&[1; 4]);
        buf[1][0x2000..0x2004].copy_from_slice(&[2; 4]);
        let [a, b] = &mut buf;
        let mut bus = Switched {
            memories: [VpMemory::new(a), VpMemory::new(b)],
            now: 0,
            rom: 1,
            data: std::vec::Vec::new(),
        };
        let mut store = Storage::new();
        let mut core = store.core();
        mapped(&mut core);
        core.cpu.r[7] = 0x7777_7777;
        core.cpu.r[8] = 0x2000;
        core.cpu.r[9] = SWITCH;
        if hooked {
            core.run_hooked(&mut bus, 100, |_, _| true);
        } else {
            core.run(&mut bus, 100, &[]);
        }
        assert_eq!(core.cpu.r[..2], [0x0101_0101, 0x0202_0202], "{hooked}");
        // The first of each page is a search and goes to the bus, whose first page is then lent.
        assert_eq!(bus.data, [0x2000, SWITCH, 0x2000], "{hooked}");
        assert_eq!(
            buf[0][0x2000..0x2008],
            [7, 7, 7, 7, 0, 0, 0, 0].map(|v| v * 0x11)
        );
        assert_eq!(buf[1][0x2000..0x2008], [2, 2, 2, 2, 0x77, 0x77, 0x77, 0x77]);
    }
}

#[test]
fn a_page_lent_to_read_is_not_written() {
    // MOVE.L (A0),D0; MOVE.L D7,(A0); MOVE.L (A0),D1; STOP #$2700
    let code = [0x2010u16, 0x2087, 0x2210, 0x4E72, 0x2700];
    let mut buf = std::vec![0u8; 0x10000];
    for (i, w) in code.iter().enumerate() {
        buf[i * 2..][..2].copy_from_slice(&w.to_be_bytes());
    }
    let mut other = std::vec![0u8; 0x10000];
    let mut bus = Switched {
        memories: [VpMemory::new(&mut buf), VpMemory::new(&mut other)],
        now: 0,
        rom: 0x2000,
        data: std::vec::Vec::new(),
    };
    let mut store = Storage::new();
    let mut core = store.core();
    mapped(&mut core);
    core.cpu.r[7] = 0x7777_7777;
    core.cpu.r[8] = 0x2000;
    core.run(&mut bus, 100, &[]);
    assert_eq!(core.cpu.r[1], 0);
    assert_eq!(bus.data, [0x2000, 0x2000], "a read, then the write");
}

/// Pages of the first memory must not serve the second, though the core and the addresses are the same.
#[test]
fn a_core_that_is_given_another_bus_forgets_the_first_ones_pages() {
    let mut store = Storage::new();
    let mut core = store.core();
    mapped(&mut core);
    for value in [1u8, 2] {
        // MOVE.L (A0),D0 twice; STOP #$2700
        let mut buf = std::vec![0u8; 0x4000];
        buf[..8].copy_from_slice(&[0x20, 0x10, 0x20, 0x10, 0x4E, 0x72, 0x27, 0]);
        buf[0x2000..0x2004].fill(value);
        core.cpu.stopped = false;
        core.cpu.pc = 0;
        core.cpu.r[8] = 0x2000;
        core.run(&mut VpMemory::new(&mut buf), 3, &[]);
        assert_eq!(core.cpu.r[0], u32::from(value) * 0x0101_0101);
    }
}
