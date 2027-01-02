//! Both cores do the same through this interface.

extern crate std;
use std::{boxed::Box, cell::Cell, vec, vec::Vec};

use machine_core::pace::Pace;
use machine_core::{MachineBus, CHIP_RAM_SIZE, ROM_BASE, ROM_WINDOW_SIZE};

use crate::paced::{self, Host};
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
const PORTS_HANDLER: &[u16] = &[
    0x5282,                                 // ADDQ.L #1,D2
    0x4A39, 0x00BF, 0xED01,                 // TST.B ICR
    0x33FC, 0x0008, 0x00DF, 0xF09C,         // MOVE.W #$0008,INTREQ
    0x4E73,                                 // RTE
];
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
    put(26 * 4, &long(ROM_BASE + 0x880));
    put(0x880, PORTS_HANDLER);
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
            let mut bus = Bus::new(MachineBus::new(&mut chip, &rom));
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

std::thread_local! {
    static NOW: Cell<u64> = const { Cell::new(0) };
    static COST: Cell<u64> = const { Cell::new(0) };
}

/// A clock that moves on by `COST` whenever it is read.
#[derive(Default)]
struct Simulated {
    waited: u64,
    /// Waits end this early.
    early: u64,
    /// Largest chunk, if not 64.
    chunk: Option<u32>,
    jit: bool,
}

impl Host for Simulated {
    fn now() -> u64 {
        NOW.set(NOW.get() + COST.get());
        NOW.get()
    }
    fn hz(&self) -> u64 {
        HZ
    }
    fn wait_until(&mut self, deadline: u64) {
        let until = deadline.saturating_sub(self.early).max(NOW.get());
        self.waited += until - NOW.get();
        NOW.set(until);
    }
}

struct Outcome {
    d: [u32; 3],
    frames: u64,
    waited: u64,
    jit: Option<crate::JitReport>,
}

/// Run `code` until the host's clock is at `ms`, or it ends in `STOP #$2700`,
/// with a clock that takes `cost` ticks to read. `hiccup` ms go missing half way.
fn paced(code: &[u16], mut host: Simulated, cost: u64, ms: u64, hiccup: u64) -> Outcome {
    NOW.set(0);
    COST.set(cost);
    let rom = rom(code);
    let mut chip: Box<[u8; CHIP_RAM_SIZE]> = vec![0u8; CHIP_RAM_SIZE]
        .into_boxed_slice()
        .try_into()
        .unwrap();
    let mut bus = Bus::new(MachineBus::new(&mut chip, &rom));
    // Too large for a test's stack. Leaked: it is a few megabytes per test.
    let storage = Box::leak(Box::<Storage>::new_uninit());
    // SAFETY: `Storage` is made of `MaybeUninit`, or empty.
    let mut cpu = Cpu::new(unsafe { storage.assume_init_mut() });
    if host.jit {
        cpu.start_jit(code_memory(), true).unwrap();
    }
    cpu.reset(&mut bus);
    paced::start(&mut bus, &host);
    bus.1
        .as_mut()
        .unwrap()
        .limit_budget(host.chunk.unwrap_or(64));
    let mut hiccup = Some(hiccup);
    while NOW.get() < ms * MS {
        if NOW.get() > ms * MS / 2 {
            NOW.set(NOW.get() + hiccup.take().unwrap_or(0) * MS);
        }
        match paced::step(&mut cpu, &mut bus, None).exit {
            Exit::Continue => {}
            Exit::Stopped if cpu.all_masked() => break,
            Exit::Stopped => {
                assert_eq!(bus.0.pending_irq_level(), 0, "slept on an interrupt");
                paced::wait(&mut bus, &mut host, None);
            }
            Exit::Trap(trap) => panic!("{trap:?}"),
        }
    }
    Outcome {
        d: [cpu.d(0), cpu.d(1), cpu.d(2)],
        frames: bus.0.frames(),
        waited: host.waited,
        jit: cpu.jit_report(),
    }
}

fn code_memory() -> &'static mut vp_jit::hosted::HostedCode {
    Box::leak(Box::new(vp_jit::hosted::HostedCode::new(1 << 20).unwrap()))
}

/// [`COUNTER`], with the instruction cache on: no code is kept without.
#[rustfmt::skip]
const CACHED_COUNTER: &[u16] = &[
    0x203C, 0x0000, 0x8000,                 // MOVE.L #$8000,D0
    0x4E7B, 0x0002,                         // MOVEC D0,CACR
    0x33FC, 0xC020, 0x00DF, 0xF09A,         // MOVE.W #$C020,INTENA
    0x46FC, 0x2000,                         // MOVE.W #$2000,SR
    0x5280,                                 // ADDQ.L #1,D0
    0x60FC,                                 // BRA.S *-2
];

/// Native code neither loses an interrupt nor time.
#[cfg(not(feature = "m68k-rs"))]
#[test]
fn native_code_keeps_time() {
    let host = Simulated {
        jit: true,
        ..Simulated::default()
    };
    let ran = paced(CACHED_COUNTER, host, 2 * US, 500, 0);
    assert_eq!((ran.frames, ran.d[1]), (25, 25));
    let jit = ran.jit.unwrap();
    assert!(jit.native > jit.instructions / 2, "{jit}");
    assert!(jit.checks > 0 && jit.wrong == 0, "{jit}");
}

/// The boards' counted loop: device time is by instructions, whichever way they ran.
#[cfg(not(feature = "m68k-rs"))]
#[test]
fn a_counted_run_is_as_long_with_native_code() {
    let rom = rom(CACHED_COUNTER);
    let [plain, native] = [false, true].map(|jit| {
        let mut chip: Box<[u8; CHIP_RAM_SIZE]> = vec![0u8; CHIP_RAM_SIZE]
            .into_boxed_slice()
            .try_into()
            .unwrap();
        let mut bus = Bus::new(MachineBus::new(&mut chip, &rom));
        let storage = Box::leak(Box::<Storage>::new_uninit());
        // SAFETY: `Storage` is made of `MaybeUninit`, or empty.
        let mut cpu = Cpu::new(unsafe { storage.assume_init_mut() });
        if jit {
            cpu.start_jit(code_memory(), false).unwrap();
        }
        cpu.reset(&mut bus);
        let (mut instructions, mut clocks) = (0, 0);
        while bus.0.frames() < 25 {
            let exit = cpu.run(&mut bus, 100_000, |bus, retired| {
                bus.0.tick(retired.clocks);
                instructions += u64::from(retired.instructions);
                clocks += u64::from(retired.clocks);
                bus.0.frames() < 25
            });
            assert_eq!(exit, Exit::Continue);
        }
        if let Some(report) = cpu.jit_report() {
            assert_eq!(report.instructions, instructions);
            assert!(report.native > instructions / 10 * 9, "{report}");
        }
        // The run ends as the last one asks to be let in.
        assert_eq!(cpu.d(1), 24);
        (instructions, clocks)
    });
    assert!(plain.0.abs_diff(native.0) < 500, "{plain:?} {native:?}");
    assert!(plain.1.abs_diff(native.1) < 2000, "{plain:?} {native:?}");
}

#[test]
fn the_words_for_the_jit() {
    use crate::config::Jit;
    for (word, jit) in [
        ("on", Some(Jit::On)),
        ("Yes", Some(Jit::On)),
        ("off", Some(Jit::Off)),
        ("auto", Some(Jit::default())),
        ("Check", Some(Jit::Check)),
        ("fast", None),
    ] {
        assert_eq!(Jit::from_word(word), jit, "{word}");
    }
}

const US: u64 = HZ / 1_000_000;

/// A PAL frame is 312 lines of 227 colour clocks: 19.97 ms.
#[test]
fn frames_follow_the_host_clock() {
    for (code, cost) in [(SLEEPER, 2), (COUNTER, 2), (COUNTER, 10)] {
        let ran = paced(code, Simulated::default(), cost * US, 500, 0);
        assert_eq!((ran.frames, ran.d[1]), (25, 25), "{cost}");
    }
}

#[test]
fn a_stopped_guest_leaves_the_host_waiting() {
    let ran = paced(SLEEPER, Simulated::default(), US, 200, 0);
    assert!(ran.waited > 180 * MS, "{}", ran.waited / MS);
}

/// Waking up early must neither lose time nor invent it, nor sleep through an
/// event that comes due meanwhile. That takes the clock to be read at the right
/// moment, hence several costs.
#[test]
fn a_wait_may_end_early() {
    for cost in [17, 24, 31, 53, 101] {
        let host = Simulated {
            early: 20 * US,
            ..Simulated::default()
        };
        assert_eq!(paced(SLEEPER, host, cost, 200, 0).frames, 10, "{cost}");
    }
}

/// The host was away for half a second: a tenth of a second is made up.
#[test]
fn a_long_delay_is_dropped() {
    let ran = paced(COUNTER, Simulated::default(), 5 * US, 1400, 500);
    assert!((45..=51).contains(&ran.frames), "{}", ran.frames);
    assert_eq!(u64::from(ran.d[1]), ran.frames);
}

/// The clock takes longer to read than a raster line lasts, so events are always
/// overdue. The guest runs between them all the same.
#[test]
fn a_slow_host_does_not_starve_the_guest() {
    let ran = paced(COUNTER, Simulated::default(), 100 * US, 2000, 0);
    let lines = ran.frames * 312;
    assert!(lines > 1000, "{lines}");
    assert!(u64::from(ran.d[0]) > 40 * lines, "{} {lines}", ran.d[0]);
}

/// A guest that watches the beam sees every line, also those that went by while the
/// host was away for 5 ms.
#[test]
fn no_line_is_skipped() {
    #[rustfmt::skip]
    let code = [
        0x1039, 0x00DF, 0xF006,             // MOVE.B VHPOSR,D0
        0xB200,                             // CMP.B D0,D1
        0x67F6,                             // BEQ.S *-8
        0x1200,                             // MOVE.B D0,D1
        0x5282,                             // ADDQ.L #1,D2
        0x60F0,                             // BRA.S *-14
    ];
    let ran = paced(&code, Simulated::default(), US, 200, 5);
    let lines = 200 * 14_187_580 / 1000 / 908;
    assert!(
        (lines - 2..=lines).contains(&ran.d[2]),
        "{} {lines}",
        ran.d[2]
    );
}

/// A guest that watches the beam sees it move along the line.
#[test]
fn the_beam_moves_between_events() {
    #[rustfmt::skip]
    let code = [
        0x1039, 0x00DF, 0xF007,             // MOVE.B VHPOSR+1,D0
        0x0C00, 0x0060,                     // CMPI.B #$60,D0
        0x65F4,                             // BCS.S *-10
        0x4E72, 0x2700,                     // STOP #$2700
    ];
    paced(&code, Simulated::default(), US, 100, 0);
    assert!(NOW.get() < MS, "{} us", NOW.get() / US);
}

/// A host that cannot keep up, or one that has just been away, shows the guest every
/// part of the line as well, also if the guest looks at something else each
/// time. Kickstart waits for the start of a line with interrupts off, and never
/// got past it.
#[test]
fn the_beam_is_everywhere_on_a_slow_host() {
    #[rustfmt::skip]
    let others: [&[u16]; 3] = [
        &[0x4E71, 0x4E71, 0x4E71, 0x4E71],  // NOPs
        &[0x3239, 0x00DF, 0xF01E, 0x4E71],  // MOVE.W INTREQR,D1
        &[0x33FC, 0x0000, 0x00DF, 0xF180],  // MOVE.W #0,COLOR00
    ];
    for cost in [1, 10, 30, 100] {
        for (from, to) in [(0x00, 0x30), (0x00, 0x08), (0x40, 0x80), (0xC0, 0xE3)] {
            for other in others {
                let mut code = vec![0x343C, 0x000F]; // MOVE.W #15,D2
                code.extend(other);
                #[rustfmt::skip]
                code.extend([
                    0x1039, 0x00DF, 0xF007,     // MOVE.B VHPOSR+1,D0
                    0x0400, from,               // SUBI.B #from,D0
                    0x0C00, to - from,          // CMPI.B #to-from,D0
                    0x64E8,                     // BCC.S *-22
                    0x51CA, 0xFFE6,             // DBF D2,*-24
                    0x4E72, 0x2700,             // STOP #$2700
                ]);
                paced(&code, Simulated::default(), cost * US, 4000, 5);
                let took = NOW.get() / MS;
                assert!(
                    took < 3900,
                    "{cost} us, {from:#x} to {to:#x}, {:#x}: {took} ms",
                    other[0]
                );
            }
        }
    }
}

/// A machine for [`Pace`] alone, with a clock that only moves when told to.
fn level(test: impl FnOnce(&mut MachineBus, &mut Pace)) {
    NOW.set(0);
    COST.set(0);
    let rom = rom(COUNTER);
    let mut chip: Box<[u8; CHIP_RAM_SIZE]> = vec![0u8; CHIP_RAM_SIZE]
        .into_boxed_slice()
        .try_into()
        .unwrap();
    test(
        &mut MachineBus::new(&mut chip, &rom),
        &mut Pace::new(Simulated::now, HZ),
    );
}

/// The CPU was let go for too long, once, and then the guest looks, perhaps to start
/// a timer. It finds the last clock before the event, not the time of the one
/// before: a timer would end early by as much.
#[test]
fn being_late_once_does_not_turn_the_clock_back() {
    for late in [74, 140, 300, 1000, 5000] {
        level(|bus, pace| {
            NOW.set(late * US);
            for _ in 0..3 {
                pace.read(bus);
                assert_eq!(bus.next_event_deadline_clocks(), 1, "{late} us");
                pace.ran(bus, 1000, 0);
                NOW.set(NOW.get() + 74 * US);
            }
        });
    }
}

/// The same when the host was behind for long before, with a short timer. The guest
/// stops that, which makes the machine level without an event.
#[test]
fn having_been_behind_does_not_turn_the_clock_back() {
    let mut checked = 0;
    for events in 101..130 {
        level(|bus, pace| {
            for (register, value) in [(0x4, 9), (0x5, 0), (0xE, 0x11)] {
                bus.write_byte(0x00BF_E001 + (register << 8), value);
            }
            NOW.set(1450 * US);
            for _ in 0..events {
                pace.ran(bus, 1000, 0);
            }
            pace.write(bus, |bus| bus.write_byte(0x00BF_EE01, 0));
            pace.read(bus);
            // Level if the line ends where it should: every 908 clocks from the start.
            let left = bus.next_event_deadline_clocks();
            let now = (NOW.get() * 14_187_580 / HZ) as u32;
            if (now + left + 1) % 908 > 2 {
                return;
            }
            NOW.set(NOW.get() + 74 * US);
            pace.read(bus);
            assert_eq!(bus.next_event_deadline_clocks(), 1, "{events} {left}");
            checked += 1;
        });
    }
    assert!(checked > 0);
}

/// Time CIA-A one-shots of 35 and 5 E-clocks, 49 and 7 µs, from every part of a
/// line.
#[test]
fn a_timer_runs_from_when_it_was_started() {
    for (spin, latch) in (1..60).flat_map(|spin| [(spin, 35), (spin, 5)]) {
        #[rustfmt::skip]
        let code = [
            0x303C, spin,                       // MOVE.W #spin,D0
            0x1239, 0x00BF, 0xE001,             // MOVE.B PRA,D1 (reads the clock)
            0x51C8, 0xFFF8,                     // DBF D0,*-6
            0x13FC, latch, 0x00BF, 0xE401,      // MOVE.B #latch,TALO
            0x13FC, 0x0000, 0x00BF, 0xE501,     // MOVE.B #0,TAHI
            0x13FC, 0x0019, 0x00BF, 0xEE01,     // MOVE.B #$19,CRA
            0x5282,                             // ADDQ.L #1,D2
            0x0839, 0x0000, 0x00BF, 0xED01,     // BTST #0,ICR
            0x67F4,                             // BEQ.S *-10
            0x4E72, 0x2700,                     // STOP #$2700
        ];
        let host = Simulated {
            chunk: Some(100_000),
            ..Simulated::default()
        };
        let ran = paced(&code, host, US, 100, 0);
        // One turn of the last loop reads the clock once, so takes 1 µs, or a few
        // when the CPU is let go in between. The end may be seen late, by less than
        // a chunk and a share, but never early.
        let expected = if latch == 35 { 40..=100 } else { 7..=70 };
        assert!(expected.contains(&ran.d[2]), "{spin} {latch}: {}", ran.d[2]);
    }
}

/// CIA-A timer A every 10 E-clocks, 14 µs, with `mask` written to ICR, under [`COUNTER`].
fn fast_timer(mask: u16) -> Vec<u16> {
    #[rustfmt::skip]
    let mut code = vec![
        0x13FC, mask, 0x00BF, 0xED01,           // MOVE.B #mask,ICR
        0x13FC, 0x0009, 0x00BF, 0xE401,         // MOVE.B #9,TALO
        0x13FC, 0x0000, 0x00BF, 0xE501,         // MOVE.B #0,TAHI
        0x13FC, 0x0011, 0x00BF, 0xEE01,         // MOVE.B #$11,CRA
        0x33FC, 0xC028, 0x00DF, 0xF09A,         // MOVE.W #$C028,INTENA
    ];
    code.extend(&COUNTER[4..]);
    code
}

/// On a fast host a chunk is thousands of instructions. Starting a timer that ends
/// before the line does has to cut it short.
#[test]
fn a_sooner_event_ends_the_chunk() {
    NOW.set(0);
    COST.set(0);
    let rom = rom(&fast_timer(0x7F));
    let mut chip: Box<[u8; CHIP_RAM_SIZE]> = vec![0u8; CHIP_RAM_SIZE]
        .into_boxed_slice()
        .try_into()
        .unwrap();
    let mut bus = Bus::new(MachineBus::new(&mut chip, &rom));
    let storage = Box::leak(Box::<Storage>::new_uninit());
    // SAFETY: as in `paced`.
    let mut cpu = Cpu::new(unsafe { storage.assume_init_mut() });
    cpu.reset(&mut bus);
    paced::start(&mut bus, &Simulated::default());
    let ran = cpu.run_free(&mut bus, 10_000);
    assert!(ran.instructions < 100, "{}", ran.instructions);
}

#[test]
fn a_fast_timer_does_not_slow_the_clock() {
    let ran = paced(&fast_timer(0x7F), Simulated::default(), US, 500, 0);
    assert_eq!((ran.frames, ran.d[1]), (25, 25));
}

/// Its handler makes the CPU stop for a moment each time, and the host is too slow
/// for it. The program below it runs all the same.
#[test]
fn a_fast_interrupt_leaves_time_for_the_program() {
    let ran = paced(&fast_timer(0x81), Simulated::default(), 3 * US, 200, 0);
    assert!(ran.d[2] > 500, "{} interrupts", ran.d[2]);
    assert!(ran.d[0] > 400 * ran.d[2], "{} {}", ran.d[0], ran.d[2]);
}

#[test]
fn settings_are_read_as_written() {
    use crate::config::{flag, settings};
    let text = "# a = b\r\n disk = Guest # c = d\r\nnonsense\n\nmodule = \\A=B.DEVICE\nusb=";
    let all: std::vec::Vec<_> = settings(text.as_bytes()).collect();
    assert_eq!(
        all,
        [("disk", "Guest"), ("module", "\\A=B.DEVICE"), ("usb", "")]
    );
    assert_eq!(
        ["YES", "on", "0", "Off", "maybe", ""].map(flag),
        [Some(true), Some(true), Some(false), Some(false), None, None]
    );
}

/// A CPU whose instructions take more than one unit of its budget each, as the interpreter's do beside a JIT. On a late
/// host it gets its share before the next raster line in one run, not in ever smaller ones.
#[test]
fn a_share_is_instructions_whatever_they_cost() {
    for price in [1, 12, 40] {
        level(|bus, pace| {
            pace.limit_budget(100_000);
            NOW.set(1_000 * US);
            // It finds out what they cost.
            pace.budget(bus);
            pace.ran(bus, 100, 100 * price);
            for _ in 0..50 {
                NOW.set(NOW.get() + 74 * US);
                let line = bus.read_byte(0x00DF_F006);
                let budget = pace.budget(bus);
                pace.ran(bus, budget.div_ceil(price), budget);
                assert_eq!(
                    bus.read_byte(0x00DF_F006),
                    line.wrapping_add(1),
                    "{price} {budget}"
                );
            }
        });
    }
}

/// Rings for the PowerPC, and sleeps.
#[cfg(not(feature = "m68k-rs"))]
#[rustfmt::skip]
const RINGER: &[u16] = &[
    0x203C, 0x0000, 0x8000,                 // MOVE.L #$8000,D0
    0x4E7B, 0x0002,                         // MOVEC D0,CACR
    0x263C, 0x8000, 0x0000,                 // MOVE.L #$80000000,D3
    0x283C, 0x4000, 0x0000,                 // MOVE.L #$40000000,D4
    0x33FC, 0xC008, 0x00DF, 0xF09A,         // MOVE.W #$C008,INTENA
    0x4E7B, 0x31E0,                         // MOVEC D3,$1E0
    0x4E72, 0x2000,                         // STOP #$2000
    0x60FA,                                 // BRA.S *-4
];
/// Answers the PowerPC, and rings again.
#[cfg(not(feature = "m68k-rs"))]
#[rustfmt::skip]
const RING_HANDLER: &[u16] = &[
    0x5282,                                 // ADDQ.L #1,D2
    0x4E7B, 0x41E0,                         // MOVEC D4,$1E0
    0x33FC, 0x0008, 0x00DF, 0xF09C,         // MOVE.W #$0008,INTREQ
    0x4E7B, 0x31E0,                         // MOVEC D3,$1E0
    0x4E73,                                 // RTE
];

#[cfg(not(feature = "m68k-rs"))]
#[test]
fn a_powerpc_is_refused_without_what_it_needs() {
    use crate::ppc::{refused, side};
    use machine_core::ppc::SHARED_BYTES;
    let sized = |bytes| side(&mut [0; SHARED_BYTES], &vec![0; bytes], &mut []).is_ok();
    assert!(sized(0x1_0000) && sized(0x2_0000));
    assert!(!sized(0) && !sized(0xFFFF) && !sized(0x11_0000));
    // AROS's own, and a file that says nothing of itself.
    let aros = include_bytes!("../../../assets/aros/aros-amiga-m68k-rom.bin");
    assert!(refused(None).is_some() && refused(Some(aros)).is_some());
    assert!(refused(Some(&[0; 64])).is_none());
}

/// Each wakes the other out of its sleep, again and again, and no time goes by for that.
#[cfg(not(feature = "m68k-rs"))]
#[test]
fn the_two_processors_wake_each_other() {
    use crate::ppc::{Ppc, Runs, Storage as PpcStorage};
    use machine_core::ppc::{PpcSide, SHARED_BYTES};
    const RINGS: u32 = 5000;
    let mut image = rom(RINGER);
    for (n, word) in RING_HANDLER.iter().enumerate() {
        image[0x880 + 2 * n..][..2].copy_from_slice(&word.to_be_bytes());
    }
    let mut ppc_rom = vec![0u8; 0x600];
    #[rustfmt::skip]
    let mut put = |at: usize, words: &[u32]| {
        for (n, w) in words.iter().enumerate() {
            ppc_rom[at + n * 4..][..4].copy_from_slice(&w.to_be_bytes());
        }
    };
    put(
        0x100,
        &[
            0x3860_0000, // li r3,0
            0x6063_8000, // ori r3,r3,$8000
            0x7C60_0124, // mtmsr r3
            0x7C00_007C, // wait
            0x4BFF_FFFC, // b -4
        ],
    );
    put(
        0x500,
        &[
            0x3C80_0009, // lis r4,9: past what the ROM covers
            0x80A4_0000, // lwz r5,0(r4)
            0x38A5_0001, // addi r5,r5,1
            0x90A4_0000, // stw r5,0(r4)
            0x3CC0_8000, // lis r6,$8000
            0x7CD9_E3A6, // mtspr JITCTRL2,r6
            0x4C00_0064, // rfi
        ],
    );
    for jit in [false, true] {
        NOW.set(0);
        COST.set(1);
        let mut chip: Box<[u8; CHIP_RAM_SIZE]> = vec![0u8; CHIP_RAM_SIZE]
            .into_boxed_slice()
            .try_into()
            .unwrap();
        let (mut shared, mut log) = (vec![0; SHARED_BYTES], vec![0; 64]);
        let side = PpcSide::new(&mut shared, &ppc_rom, &mut log).unwrap();
        let mut bus = Bus::new(MachineBus::new(&mut chip, &image).with_ppc(side));
        let storage = Box::leak(Box::<Storage>::new_uninit());
        // SAFETY: `Storage` is made of `MaybeUninit`, or empty.
        let mut cpu = Cpu::new(unsafe { storage.assume_init_mut() });
        // In `u64`s, for the alignment.
        let memory: &mut [u64] = vec![0; PpcStorage::BYTES.div_ceil(8) + 1].leak();
        // SAFETY: the same memory as bytes.
        let memory = unsafe {
            core::slice::from_raw_parts_mut(memory.as_mut_ptr().cast(), 8 * memory.len())
        };
        let short = PpcStorage::BYTES - 1;
        assert!(PpcStorage::place(&mut memory[..short]).is_none());
        let mut ppc = Ppc::new(PpcStorage::place(memory).unwrap());
        if jit {
            cpu.start_jit(code_memory(), false).unwrap();
            ppc.start_jit(code_memory()).unwrap();
        }
        let mut ppc = Runs::InTurns(ppc);
        cpu.reset(&mut bus);
        let mut host = Simulated::default();
        paced::start(&mut bus, &host);
        while cpu.d(2) < RINGS {
            assert!(NOW.get() < 10_000 * MS, "{}", ppc.report());
            match paced::step(&mut cpu, &mut bus, Some(&mut ppc)).exit {
                Exit::Continue => {}
                Exit::Stopped => paced::wait(&mut bus, &mut host, Some(&mut ppc)),
                Exit::Trap(trap) => panic!("{trap:?}"),
            }
        }
        let report = ppc.report();
        // The last one may be on its way.
        let counted = bus.0.read_long(0x9_0000);
        assert!(counted - RINGS < 2, "{counted}");
        assert!(
            report.rings.iter().all(|&n| n - u64::from(RINGS) < 2),
            "{report}"
        );
        // None of them slept until the next event, which a raster line has one of.
        assert!(host.waited < MS, "{} ticks, {report}", host.waited);
        assert_eq!(report.jit.map(|jit| jit.blocks != 0), jit.then_some(true));
    }
}

#[cfg(target_arch = "x86_64")]
#[test]
fn the_threads_of_a_core_are_told_apart() {
    use crate::second::thread_bits_by;
    const MANY: u32 = 1 << 28;
    let bits = |leaves: &[(u32, [u32; 4])]| {
        thread_bits_by(|leaf, _| {
            let found = leaves.iter().find(|(n, _)| *n == leaf);
            found.map_or([0; 4], |(_, r)| *r)
        })
    };
    // One processor.
    assert_eq!(bits(&[(0, [0xD, 0, 0, 0]), (0xB, [1, 2, 1 << 8, 0])]), 0);
    // Leaf 0xB: two threads, and an N150, which has one.
    let one = (1, [0, 4 << 16, 0, MANY]);
    assert_eq!(
        bits(&[(0, [0xD, 0, 0, 0]), one, (0xB, [1, 2, 1 << 8, 0])]),
        1
    );
    assert_eq!(
        bits(&[(0, [0xD, 0, 0, 0]), one, (0xB, [0, 1, 1 << 8, 0])]),
        0
    );
    // A Core 2 Duo: two in the package, two cores.
    let two = (1, [0, 2 << 16, 0, MANY]);
    assert_eq!(
        bits(&[(0, [0xA, 0, 0, 0]), two, (4, [1 << 26, 0, 0, 0])]),
        0
    );
    // A Pentium 4: two in the package, one core. An older one does not say.
    assert_eq!(bits(&[(0, [5, 0, 0, 0]), two, (4, [1, 0, 0, 0])]), 1);
    assert_eq!(bits(&[(0, [2, 0, 0, 0]), two]), 1);
    // An Athlon 64 X2, whose leaf 4 is empty.
    let more = (0x8000_0000, [0x8000_0018, 0, 0, 0]);
    assert_eq!(
        bits(&[
            (0, [1, 0, 0, 0]),
            two,
            more,
            (0x8000_0001, [0, 0, 1 << 1, 0])
        ]),
        0
    );
    // A Bulldozer: two cores to a compute unit.
    let more = (0x8000_0000, [0x8000_001E, 0, 0, 0]);
    let units = (0x8000_0001, [0, 0, 1 << 22 | 1 << 1, 0]);
    assert_eq!(
        bits(&[
            (0, [0xD, 0, 0, 0]),
            one,
            more,
            units,
            (0x8000_001E, [0, 1 << 8, 0, 0])
        ]),
        1
    );
}
