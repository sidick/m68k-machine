//! Both cores do the same through this interface.

extern crate std;
use std::{boxed::Box, vec, vec::Vec};

use machine_core::{MachineBus, CHIP_RAM_SIZE, ROM_BASE, ROM_WINDOW_SIZE};

use crate::paced::{Host, Pace};
use crate::{Bus, Cpu, Exit, Storage, Trap};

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
#[rustfmt::skip]
const VERTB_HANDLER: &[u16] = &[
    0x5281,                                 // ADDQ.L #1,D1
    0x33FC, 0x0020, 0x00DF, 0xF09C,         // MOVE.W #$0020,INTREQ
    0x4E73,                                 // RTE
];

fn rom(code: &[u16]) -> Vec<u8> {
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
    put(0x400, code);
    put(0x600, HANDLER);
    put(0x700, TRAP_HANDLER);
    put(27 * 4, &long(ROM_BASE + 0x800));
    put(0x800, VERTB_HANDLER);
    rom
}

macro_rules! same_through_the_interface {
    ($name:ident, $core:ident, $pmove:expr) => {
        #[test]
        fn $name() {
            let rom = rom(CODE);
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

/// Enables the VERTB interrupt, then either sleeps or counts in D0.
#[rustfmt::skip]
const SLEEPER: &[u16] = &[
    0x33FC, 0xC020, 0x00DF, 0xF09A,         // MOVE.W #$C020,INTENA
    0x4E72, 0x2000,                         // STOP #$2000
    0x60FA,                                 // BRA.S *-4
];
#[rustfmt::skip]
const COUNTER: &[u16] = &[
    0x33FC, 0xC020, 0x00DF, 0xF09A,         // MOVE.W #$C020,INTENA
    0x46FC, 0x2000,                         // MOVE.W #$2000,SR
    0x5280,                                 // ADDQ.L #1,D0
    0x60FC,                                 // BRA.S *-2
];

const HZ: u64 = 24_000_000;
const MS: u64 = HZ / 1000;

/// A clock that moves on by `cost` whenever it is read.
struct Simulated {
    now: u64,
    cost: u64,
    waited: u64,
    /// Waits end this early.
    early: u64,
}

impl Host for Simulated {
    fn now(&mut self) -> u64 {
        self.now += self.cost;
        self.now
    }
    fn hz(&self) -> u64 {
        HZ
    }
    fn wait_until(&mut self, deadline: u64) {
        let until = deadline.saturating_sub(self.early).max(self.now);
        self.waited += until - self.now;
        self.now = until;
    }
}

/// Run `code` until the host's clock is at `ms`, with the clock put forward by
/// `hiccup` ms once, half way. Returns D0, D1 and the frames gone by.
fn paced(code: &[u16], host: &mut Simulated, ms: u64, hiccup: u64) -> (u32, u32, u64) {
    let rom = rom(code);
    let mut chip: Box<[u8; CHIP_RAM_SIZE]> = vec![0u8; CHIP_RAM_SIZE]
        .into_boxed_slice()
        .try_into()
        .unwrap();
    let mut bus = Bus(MachineBus::new(&mut chip, &rom));
    // Too large for a test's stack. Leaked: it is a few megabytes per test.
    let storage = Box::leak(Box::<Storage>::new_uninit());
    // SAFETY: `Storage` is made of `MaybeUninit`, or empty.
    let mut cpu = Cpu::new(unsafe { storage.assume_init_mut() });
    cpu.reset(&mut bus);
    let mut pace = Pace::new(host);
    pace.largest_budget = 64;
    let mut hiccup = Some(hiccup);
    while host.now < ms * MS {
        if host.now > ms * MS / 2 {
            host.now += hiccup.take().unwrap_or(0) * MS;
        }
        match pace.step(&mut cpu, &mut bus, host).exit {
            Exit::Continue => {}
            Exit::Stopped => {
                assert_eq!(bus.0.pending_irq_level(), 0, "slept on an interrupt");
                pace.wait(&mut bus, host);
            }
            Exit::Trap(trap) => panic!("{trap:?}"),
        }
    }
    (cpu.d(0), cpu.d(1), bus.0.frames())
}

fn host(cost_us: u64) -> Simulated {
    Simulated {
        now: 0,
        cost: cost_us * HZ / 1_000_000,
        waited: 0,
        early: 0,
    }
}

/// A PAL frame is 312 lines of 227 colour clocks: 19.97 ms.
#[test]
fn frames_follow_the_host_clock() {
    for (code, cost) in [(SLEEPER, 2), (COUNTER, 2), (COUNTER, 10)] {
        let (_, interrupts, frames) = paced(code, &mut host(cost), 500, 0);
        assert_eq!(frames, 25, "{cost}");
        assert_eq!(u64::from(interrupts), frames, "{cost}");
    }
}

#[test]
fn a_stopped_guest_leaves_the_host_waiting() {
    let mut host = host(1);
    paced(SLEEPER, &mut host, 200, 0);
    assert!(host.waited > 180 * MS, "{}", host.waited / MS);
}

/// Waking up early must neither lose time nor invent it, nor sleep through an
/// event that comes due meanwhile. That takes the clock to be read at the right
/// moment, hence several costs.
#[test]
fn a_wait_may_end_early() {
    for cost in [17, 24, 31, 53, 101] {
        let mut host = host(1);
        host.cost = cost;
        host.early = 20 * HZ / 1_000_000;
        assert_eq!(paced(SLEEPER, &mut host, 200, 0).2, 10, "{cost}");
    }
}

/// The host was away for half a second: a tenth of a second is made up.
#[test]
fn a_long_delay_is_dropped() {
    let (_, interrupts, frames) = paced(COUNTER, &mut host(5), 1400, 500);
    assert!((45..=51).contains(&frames), "{frames}");
    assert_eq!(u64::from(interrupts), frames);
}

/// With a clock so slow to read that a raster line cannot be kept up with, the
/// guest still runs.
#[test]
fn a_slow_host_does_not_starve_the_guest() {
    let (count, interrupts, frames) = paced(COUNTER, &mut host(100), 2000, 0);
    assert!(count > 100_000, "{count}");
    assert!(frames < 60 && u64::from(interrupts) == frames, "{frames}");
}
