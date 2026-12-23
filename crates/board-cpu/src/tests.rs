//! Both cores do the same through this interface.

extern crate std;
use std::{boxed::Box, vec, vec::Vec};

use machine_core::{MachineBus, CHIP_RAM_SIZE, ROM_BASE, ROM_WINDOW_SIZE};

use crate::{Bus, Exit, Trap};

/// Every exception goes to an RTE. The code meets each kind of trap, then stops.
#[rustfmt::skip]
const CODE: &[u16] = &[
    0x722A,         // MOVEQ #42,D1
    0xA123,         // A-line
    0xF010, 0x4800, // PMOVE (A0),TT0: a Line-F on m68k-vp
    0x4E43,         // TRAP #3
    0x484A,         // BKPT #2
    0x4AFC,         // ILLEGAL
    0x4E72, 0x2700, // STOP #$2700
];
/// Skip a two-byte instruction, except for TRAP, whose frame is past it.
#[rustfmt::skip]
const HANDLER: &[u16] = &[0x54AF, 0x0002, 0x4E73]; // ADDQ.L #2,2(SP); RTE
const TRAP_HANDLER: &[u16] = &[0x4E73];

fn rom() -> Vec<u8> {
    let mut rom = vec![0u8; ROM_WINDOW_SIZE];
    let mut put = |at: usize, words: &[u16]| {
        for (n, w) in words.iter().enumerate() {
            rom[at + n * 2..][..2].copy_from_slice(&w.to_be_bytes());
        }
    };
    let long = |v: u32| [(v >> 16) as u16, v as u16];
    put(0, &long(0x0010_0000));
    put(4, &long(ROM_BASE + 0x400));
    for vector in 2..64 {
        let handler = if vector == 35 { 0x700 } else { 0x600 };
        put(vector * 4, &long(ROM_BASE + handler));
    }
    put(0x400, CODE);
    put(0x600, HANDLER);
    put(0x700, TRAP_HANDLER);
    rom
}

macro_rules! same_through_the_interface {
    ($name:ident, $core:ident, $pmove:expr) => {
        #[test]
        fn $name() {
            let rom = rom();
            let mut chip: Box<[u8; CHIP_RAM_SIZE]> = vec![0u8; CHIP_RAM_SIZE]
                .into_boxed_slice()
                .try_into()
                .unwrap();
            let mut bus = Bus(MachineBus::new(&mut chip, &rom));
            static mut STORAGE: crate::$core::Storage = crate::$core::Storage::new();
            // SAFETY: this test is its only user.
            let mut cpu = crate::$core::Cpu::new(unsafe { &mut *&raw mut STORAGE });
            cpu.reset(&mut bus);
            assert_eq!((cpu.pc(), cpu.sp()), (ROM_BASE + 0x400, 0x10_0000));

            let mut traps = Vec::new();
            let mut clocks = 0;
            loop {
                match cpu.run(&mut bus, 1, |bus, done| {
                    bus.0.tick(done.clocks);
                    clocks += done.clocks;
                    assert_ne!(done.ppc, done.pc);
                    true
                }) {
                    Exit::Continue => {}
                    Exit::Trap(trap) => {
                        traps.push((trap, cpu.ppc() - ROM_BASE - 0x400));
                        cpu.take(&mut bus, trap);
                    }
                    Exit::Stopped => break,
                }
                assert!(clocks < 10_000);
            }
            assert_eq!(cpu.d(1), 42);
            assert!(cpu.all_masked() && clocks > 0);
            assert_eq!(cpu.sp(), 0x10_0000);
            let pmove: &[(Trap, u32)] = &$pmove;
            let mut expected = vec![(Trap::Aline, 2)];
            expected.extend(pmove);
            expected.extend([
                (Trap::Trap(3), 8),
                (Trap::Breakpoint, 10),
                (Trap::Illegal, 12),
            ]);
            assert_eq!(traps, expected);
        }
    };
}

// The handler steps over the first word of the PMOVE; the second is NBCD D0.
same_through_the_interface!(m68k_rs, m68k_rs, []);
same_through_the_interface!(vp, vp, [(Trap::Fline, 4)]);
