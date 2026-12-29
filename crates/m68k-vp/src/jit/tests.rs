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
        core::mem::take(&mut self.asked)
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
    let (mut storage, mut code) = (Storage::new(), HostedCode::new(1 << 20).unwrap());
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
        // DIVU.W $9000.L,D0, which reads a zero, and a handler that does nothing for ever.
        bus.put(CODE, &[0x80F9, 0x0000, DEVICE as u16]);
        bus.put(5 * 4, &[0, ROUTINE as u16]);
        bus.put(ROUTINE, &[0x60FE]);
        let r = core.run(bus, 100_000, &[]);
        assert_eq!(r.exit, VpExit::BoundaryRequested);
        assert_eq!(core.cpu.pc, ROUTINE);
        assert_eq!(core.jit.as_ref().unwrap().stats().calls, 1);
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
    // ADDX.L D3,D4 as well, which native code calls the interpreter for.
    let helped = run(&[0xD983, 0x5382, 0x66FA]);
    let expected = BUDGET * 3 / (3 + SLOW);
    assert!(helped.abs_diff(expected) < 100, "{helped}");
    // One in three is the interpreter's here, and so is every entry.
    let mixed = run(&SLOW_LOOP[..3]);
    assert!((BUDGET / SLOW / 2..BUDGET / 4).contains(&mixed), "{mixed}");
}
