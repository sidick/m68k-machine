//! What goes on between blocks, which the fuzz does not see as it runs one at a time.

use super::*;
use crate::fuzz::Storage;
use crate::{VpExit, VpMemory, VpRunResult};
use std::{boxed::Box, vec::Vec};
use vp_jit::hosted::HostedCode;

const CODE: u32 = 0x800;
const ROUTINE: u32 = 0x1000;
const END: u32 = 0x1800;
/// Not lent: a read asks for a stop.
const DEVICE: u32 = 0x9000;

struct Bus<'a> {
    memory: VpMemory<'a>,
    asked: bool,
    /// It asks for nothing.
    quiet: bool,
    beside_another: bool,
}

impl VpBus for Bus<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        self.asked |= addr & !0xFFF == DEVICE;
        self.memory.read8(addr)
    }
    fn read16(&mut self, addr: u32) -> u16 {
        self.asked |= addr & !0xFFF == DEVICE;
        self.memory.read16(addr)
    }
    fn read32(&mut self, addr: u32) -> u32 {
        self.asked |= addr & !0xFFF == DEVICE;
        self.memory.read32(addr)
    }
    fn write8(&mut self, addr: u32, v: u8) {
        self.memory.write8(addr, v);
    }
    fn write16(&mut self, addr: u32, v: u16) {
        self.memory.write16(addr, v);
    }
    fn write32(&mut self, addr: u32, v: u32) {
        self.memory.write32(addr, v);
    }
    fn lend_page(&mut self, addr: u32) -> Option<crate::HostPage> {
        if addr & !0xFFF == DEVICE {
            return None;
        }
        self.memory.lend_page(addr)
    }
    fn map_generation(&self) -> u64 {
        self.memory.map_generation()
    }
    fn take_boundary_request(&mut self) -> bool {
        core::mem::take(&mut self.asked) && !self.quiet
    }
    fn beside_another(&self) -> bool {
        self.beside_another
    }
}

impl Bus<'_> {
    fn put(&mut self, addr: u32, words: &[u16]) {
        let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
        self.memory.load(addr, &bytes);
    }
}

/// `f` gets a core that translates a block the first time it sees it, and memory with a STOP at [`END`].
fn with_core(f: impl FnOnce(&mut VpCore, &mut Bus)) {
    let (mut storage, mut code) = (Storage::new(), HostedCode::new(1 << 22).unwrap());
    let mut tables = Box::new_uninit();
    let mut buf = std::vec![0u8; 0x10000];
    let mut core = storage.core();
    let mut jit = Jit::new(&mut code, JitTables::new(&mut tables)).unwrap();
    jit.hot = 0;
    core.jit = Some(jit);
    core.cpu.sys = 0x2700;
    core.cpu.cacr = crate::cpu::CACR_IE;
    core.cpu.flush_pending = true;
    core.cpu.r[15] = 0x8000;
    core.cpu.pc = CODE;
    let mut bus = Bus {
        memory: VpMemory::new(&mut buf),
        asked: false,
        quiet: false,
        beside_another: false,
    };
    bus.put(END, &[0x4E72, 0x2700]);
    f(&mut core, &mut bus);
}

fn until_stop(core: &mut VpCore, bus: &mut Bus, hooked: bool) {
    core.cpu.stopped = false;
    for _ in 0..100 {
        let VpRunResult { exit, .. } = if hooked {
            core.run_hooked(bus, 100_000, |_, _| true)
        } else {
            core.run(bus, 100_000, &[])
        };
        match exit {
            VpExit::Stopped => return,
            VpExit::BudgetExhausted => {}
            exit => panic!("{exit:?} at {:#x}", core.cpu.pc),
        }
    }
    panic!("still running at {:#x}", core.cpu.pc);
}

#[test]
fn nop_is_a_fence_beside_another_processor() {
    std::thread_local!(static NOP: core::cell::RefCell<Vec<Unit>> = const { core::cell::RefCell::new(Vec::new()) });
    for beside_another in [false, true] {
        with_core(|core, bus| {
            bus.beside_another = beside_another;
            bus.put(CODE, &[0x7001, 0x4E71, 0x4EF8, END as u16]); // MOVEQ #1,D0; NOP; JMP END
            core.jit.as_mut().unwrap().show = Some(|shown| {
                if shown.pc == CODE {
                    let (_, native) = shown.instructions().nth(1).unwrap();
                    NOP.with_borrow_mut(|n| *n = native.to_vec());
                }
            });
            until_stop(core, bus, false);
            assert_eq!(core.cpu.r[0], 1);
        });
        let fence = match (beside_another, cfg!(target_arch = "aarch64")) {
            (false, _) => std::vec![],
            (true, true) => std::vec![0xD503_3BBFu32 as Unit],
            (true, false) => [0x0Fu32, 0xAE, 0xF0].map(|b| b as Unit).to_vec(),
        };
        NOP.with_borrow(|n| assert_eq!(*n, fence, "{beside_another}"));
    }
}

#[test]
fn the_guest_may_run_code_at_address_0() {
    with_core(|core, bus| {
        // JMP (A0), and at 0: ADDQ.L #1,D1; JMP (A1)
        bus.put(CODE, &[0x4ED0]);
        bus.put(0, &[0x5281, 0x4ED1]);
        core.cpu.r[9] = END;
        let r = core.run(bus, 100_000, &[]);
        assert_eq!(r.exit, VpExit::Stopped);
        assert_eq!((core.cpu.r[1], core.cpu.pc), (1, END + 4));
        // Memory repeats, so from a wrong address the guest may well get here too.
        assert_eq!(r.instructions, 4);
        assert!(core.jit.as_ref().unwrap().stats().blocks >= 2);
    });
}

#[test]
fn a_device_is_heard_when_its_instruction_ends_in_an_exception() {
    with_core(|core, bus| {
        // CHK.W $9000.L,D0, with 1 in D0 and a limit of 0, and a handler that does nothing for ever.
        core.cpu.r[0] = 1;
        bus.put(CODE, &[0x41B9, 0x0000, DEVICE as u16]);
        bus.put(6 * 4, &[0, ROUTINE as u16]);
        bus.put(ROUTINE, &[0x60FE]);
        let r = core.run(bus, 100_000, &[]);
        assert_eq!(r.exit, VpExit::BoundaryRequested);
        assert_eq!(core.cpu.pc, ROUTINE);
        assert_eq!(core.jit.as_ref().unwrap().stats().calls, 1);
    });
}

/// A constant address finds its page in a place of its own, but this is not the page of the byte that is read.
#[test]
fn a_bit_field_may_be_on_the_next_page() {
    with_core(|core, bus| {
        // BFEXTU $8FFF.L{8:8},D0; STOP
        bus.put(
            CODE,
            &[0xE9F9, 0x0208, 0, DEVICE as u16 - 1, 0x4E72, 0x2700],
        );
        bus.write8(DEVICE, 0x5A);
        let r = core.run(bus, 100_000, &[]);
        assert_eq!(r.exit, VpExit::BoundaryRequested);
        assert_eq!(core.cpu.r[0], 0x5A);
        assert_eq!(core.jit.as_ref().unwrap().stats().calls, 1);
    });
}

/// Native code goes on after a device has been asked, with the flags of what it said.
#[test]
fn native_code_goes_on_after_a_device() {
    with_core(|core, bus| {
        // MOVE.W (A0),D0; BNE.S on; MOVEQ #1,D1; on: CMP.W (A0),D3; BCS.S on; MOVEQ #2,D2; on: JMP (A1)
        bus.put(
            CODE,
            &[0x3010, 0x6602, 0x7201, 0xB650, 0x6502, 0x7402, 0x4ED1],
        );
        core.cpu.r[8] = DEVICE;
        core.cpu.r[9] = END;
        core.cpu.r[3] = 5;
        for (said, d1, d2) in [(0u16, 1, 2), (6, 0, 0), (5, 0, 2)] {
            (core.cpu.r[1], core.cpu.r[2]) = (0, 0);
            core.cpu.pc = CODE;
            // Without what a stop would change: the device asks for none.
            bus.memory.write16(DEVICE, said);
            let entries = core.jit.as_ref().unwrap().stats().entries;
            core.cpu.stopped = false;
            bus.quiet = true;
            assert_eq!(core.run(bus, 100_000, &[]).exit, VpExit::Stopped);
            assert_eq!((core.cpu.r[1], core.cpu.r[2]), (d1, d2), "{said}");
            if said == 5 {
                // All of it by then, but for the STOP.
                assert_eq!(core.jit.as_ref().unwrap().stats().entries, entries + 1);
            }
        }
    });
}

/// RESET, which is never native; SUBQ.L #1,D2; BNE.S back; JMP (A0)
const SLOW_LOOP: [u16; 4] = [0x4E70, 0x5382, 0x66FA, 0x4ED0];

#[test]
fn interpreted_instructions_age_native_code() {
    for hooked in [false, true] {
        // Changed code may go unseen for a while, and this shows that the native code is used at all.
        for (times, adds) in [(10, 1), (100_000, 2)] {
            with_core(|core, bus| {
                // ADDQ.L #1,D1, then #2; JMP (A1)
                bus.put(ROUTINE, &[0x5281, 0x4ED1]);
                bus.put(CODE, &SLOW_LOOP);
                core.cpu.r[8] = ROUTINE;
                core.cpu.r[9] = END;
                core.cpu.pc = ROUTINE;
                until_stop(core, bus, false);
                assert_eq!(core.cpu.r[1], 1);

                bus.put(ROUTINE, &[0x5481]);
                core.cpu.r[1] = 0;
                core.cpu.r[2] = times;
                core.cpu.pc = CODE;
                if hooked {
                    core.cpu.r[8] = END;
                    until_stop(core, bus, true);
                    core.cpu.pc = ROUTINE;
                }
                until_stop(core, bus, false);
                assert_eq!(core.cpu.r[1], adds, "hooked {hooked}, {times} times");
            });
        }
    }
}

/// Whoever asks for an exact number gets no more, although blocks have five instructions.
#[test]
fn a_run_may_have_to_stop_at_an_exact_instruction() {
    with_core(|core, bus| {
        // ADDQ.L #1,D1 four times; BRA.S back
        bus.put(CODE, &[0x5281, 0x5281, 0x5281, 0x5281, 0x60F6]);
        for (budget, native) in [(3, 0), (5, 5), (14, 10), (15, 15), (1_000_004, 1_000_000)] {
            core.cpu.pc = CODE;
            core.cpu.r[1] = 0;
            let r = core.run_native_exactly(bus, budget);
            assert_eq!((r.instructions, r.exit), (native, VpExit::BudgetExhausted));
            assert_eq!((core.cpu.r[1], core.cpu.pc), (native / 5 * 4, CODE));
        }
    });
}

#[test]
fn a_budget_is_time_and_not_instructions() {
    const BUDGET: u32 = 50_000;
    let run = |code: &[u16]| {
        let mut ran = 0;
        with_core(|core, bus| {
            bus.put(CODE, code);
            core.cpu.r[2] = u32::MAX;
            let r = core.run(bus, BUDGET, &[]);
            assert_eq!(r.exit, VpExit::BudgetExhausted);
            assert!((BUDGET..BUDGET + 100).contains(&core.cost(r.instructions)));
            // Two or more a round, by whichever way they ran.
            let rounds = u32::MAX - core.cpu.r[2];
            let each = code.len() as u32;
            assert!(r.instructions.abs_diff(rounds * each) <= each);
            ran = r.instructions;
        });
        ran
    };
    // SUBQ.L #1,D2; BNE.S back
    let native = run(&[0x5382, 0x66FC]);
    assert!((BUDGET - 100..BUDGET + 100).contains(&native), "{native}");
    // ADDX.B D3,D4 as well, which native code calls the interpreter for.
    let helped = run(&[0xD903, 0x5382, 0x66FA]);
    let expected = BUDGET * 3 / (3 + SLOW);
    assert!(helped.abs_diff(expected) < 100, "{helped}");
    // One in three is the interpreter's here, and so is every entry.
    let mixed = run(&SLOW_LOOP[..3]);
    assert!((BUDGET / SLOW / 2..BUDGET / 4).contains(&mixed), "{mixed}");
}

/// The guest puts another page of memory where code is, again and again, and flushes nothing but the MMU's tables.
#[test]
fn a_page_of_code_may_be_mapped_elsewhere() {
    const ROOT: u32 = 0xA000;
    const POINTERS: u32 = 0xA200;
    const PAGES: u32 = 0xA400;
    const OTHER: u32 = 0x2000;
    with_core(|core, bus| {
        bus.write32(ROOT, POINTERS | 2);
        bus.write32(POINTERS, PAGES | 2);
        for page in 0..16 {
            bus.write32(PAGES + 4 * page, page << 12 | 1);
        }
        core.cpu.set_mmu_present(true);
        (core.cpu.srp, core.cpu.urp) = (ROOT, ROOT);
        core.cpu.tc = 0x8000;
        core.cpu.mmu_pending = true;
        // JSR (A0); MOVE.L D3,(A2); PFLUSHA; EXG D3,D4; SUBQ.L #1,D2; BNE.S back; JMP (A1)
        bus.put(
            CODE,
            &[0x4E90, 0x2483, 0xF518, 0xC744, 0x5382, 0x66F4, 0x4ED1],
        );
        // ADDQ.L #1,D1, or #2; RTS
        bus.put(ROUTINE, &[0x5281, 0x4E75]);
        bus.put(OTHER, &[0x5481, 0x4E75]);
        // Not in a page that moves.
        bus.put(CODE + 0x100, &[0x4E72, 0x2700]);
        core.cpu.r[2] = 20;
        core.cpu.r[3] = OTHER | 1;
        core.cpu.r[4] = ROUTINE | 1;
        core.cpu.r[8] = ROUTINE;
        core.cpu.r[9] = CODE + 0x100;
        core.cpu.r[10] = PAGES + 4;
        until_stop(core, bus, false);
        assert_eq!(core.cpu.r[1], 10 + 20);
        assert!(core.jit.as_ref().unwrap().stats().instructions > 100);
    });
}

/// The same for data at an address that is a constant in the code.
#[test]
fn a_page_of_data_may_be_mapped_elsewhere() {
    const ROOT: u32 = 0xA000;
    const POINTERS: u32 = 0xA200;
    const PAGES: u32 = 0xA400;
    with_core(|core, bus| {
        bus.write32(ROOT, POINTERS | 2);
        bus.write32(POINTERS, PAGES | 2);
        for page in 0..16 {
            bus.write32(PAGES + 4 * page, page << 12 | 1);
        }
        core.cpu.set_mmu_present(true);
        (core.cpu.srp, core.cpu.urp) = (ROOT, ROOT);
        core.cpu.tc = 0x8000;
        core.cpu.mmu_pending = true;
        // ADD.L $2000.L,D1; MOVE.L D3,(A2); PFLUSHA; EXG D3,D4; SUBQ.L #1,D2; BNE.S back; JMP (A1)
        bus.put(
            CODE,
            &[
                0xD2B9, 0, 0x2000, 0x2483, 0xF518, 0xC744, 0x5382, 0x66F0, 0x4ED1,
            ],
        );
        bus.write32(0x2000, 1);
        bus.write32(0x3000, 2);
        core.cpu.r[2] = 20;
        core.cpu.r[3] = 0x3000 | 1;
        core.cpu.r[4] = 0x2000 | 1;
        core.cpu.r[9] = END;
        core.cpu.r[10] = PAGES + 8;
        until_stop(core, bus, false);
        assert_eq!(core.cpu.r[1], 10 + 20);
        assert!(core.jit.as_ref().unwrap().stats().instructions > 100);
    });
}

/// An interrupt that waits is taken before the next instruction, whichever way the guest allows it, and
/// although there is native code to go on with.
#[test]
fn an_interrupt_waits_no_longer_than_it_has_to() {
    // RTE; or ANDI #$F8FF,SR; or MOVE D5,SR, and then JMP (A0)
    for allow in [
        &[0x4E73u16][..],
        &[0x027C, 0xF8FF, 0x4ED0],
        &[0x46C5, 0x4ED0],
    ] {
        with_core(|core, bus| {
            bus.put(CODE, allow);
            // ADDQ.L #1,D1; JMP (A1)
            bus.put(ROUTINE, &[0x5281, 0x4ED1]);
            bus.put(27 * 4, &[0, END as u16]);
            core.cpu.r[5] = 0x2000;
            core.cpu.r[8] = ROUTINE;
            core.cpu.r[9] = END;
            for (level, ran) in [(0, 1), (0, 2), (3, 2)] {
                bus.put(0x7000, &[0x2000, 0, ROUTINE as u16, 0]);
                core.cpu.sys = 0x2700;
                core.cpu.r[15] = 0x7000;
                core.cpu.pc = CODE;
                core.cpu.irq_level = level;
                until_stop(core, bus, false);
                assert_eq!(core.cpu.r[1], ran, "{allow:x?}, level {level}");
            }
            let sp = core.cpu.r[15];
            let back = if allow.len() == 1 {
                ROUTINE
            } else {
                CODE + 2 * allow.len() as u32 - 2
            };
            assert_eq!(bus.read32(sp + 2), back, "{allow:x?}");
        });
    }
}

/// The guest changes its code and says so. It is not to wait for the end of an epoch.
#[test]
fn a_flush_by_the_guest_is_enough() {
    with_core(|core, bus| {
        // JSR (A0); MOVE.W D3,(A0); CPUSHA BC; EXG D3,D4; SUBQ.L #1,D2; BNE.S back; JMP (A1)
        bus.put(
            CODE,
            &[0x4E90, 0x3083, 0xF4F8, 0xC744, 0x5382, 0x66F4, 0x4ED1],
        );
        // ADDQ.L #1,D1, or #2; RTS
        bus.put(ROUTINE, &[0x5281, 0x4E75]);
        core.cpu.r[2] = 20;
        core.cpu.r[3] = 0x5481;
        core.cpu.r[4] = 0x5281;
        core.cpu.r[8] = ROUTINE;
        core.cpu.r[9] = END;
        until_stop(core, bus, false);
        assert_eq!(core.cpu.r[1], 10 + 20);
        assert!(core.jit.as_ref().unwrap().stats().changed >= 19);
    });
}

/// Native code for one instruction, compared with the interpreter's for another.
#[test]
fn a_check_finds_a_block_that_is_wrong() {
    // ADD.L D0,D1, and what differs from it by less and less; MOVE.L D1,(A0), and to another place.
    for (made, other, same) in [
        (0xD280, 0xD280, true),
        (0xD280, 0x9280, false), // SUB
        (0xD280, 0xD240, false), // the lower half
        (0xD280, 0xD380, false), // ADDX: X and Z
        (0x2081, 0x2081, true),
        (0x2081, 0x2141, false),
        (0x2081, 0x20C1, false),
    ] {
        with_core(|core, bus| {
            bus.put(CODE, &[made, 0x4E71, 0x4ED1]);
            core.cpu.r[8] = 0x3000;
            core.cpu.r[9] = END;
            until_stop(core, bus, false);
            let jit = core.jit.as_mut().unwrap();
            let block = jit.find(CODE, CODE).unwrap();
            let head = jit.t.blocks[block].head as usize;
            jit.checker = Some(Checker::new(Box::leak(Box::new_uninit())));
            let mut bytes = [0; 4096];
            let mut other_bus = VpMemory::new(&mut bytes);
            for (at, word) in [other, 0x4E71, 0x4ED1].into_iter().enumerate() {
                other_bus.write16(CODE + 2 * at as u32, word);
            }
            let mut ir = [IrInstr::EMPTY; MAX_OPS];
            let len = crate::decoder::decode_block(&mut other_bus, CODE, &mut ir, true);
            let state = core.cpu.state.clone();
            // As it was before it could go on to another.
            jit.t.context.valid[block] = 1;
            let count = u32::from(jit.t.blocks[block].count);
            assert_eq!(
                jit.same(&state, &ir[..len], head, count),
                same,
                "{other:#x}"
            );
            assert_eq!(jit.stats().wrong, u64::from(!same));
        });
    }
}
