//! Supervisor mode: a program that provokes every exception, against what
//! QEMU's 750 made of it (`tests/system/`), and what QEMU cannot say.

use ppc_vp::cache::MAX_OPS;
use ppc_vp::system::msr::{BE, DR, EE, FE0, FP, IP, IR, ME, PR, RI, SE};
use ppc_vp::{BlockCache, BlockSlot, Bus, Event, IrInstr, System};

mod native;
use native::Native;

/// Memory from 0, and the same one again at the exception vectors of a reset.
struct Memory {
    bytes: Vec<u8>,
    time: u64,
    /// How far the time goes each time someone looks.
    step: u64,
}

const SIZE: usize = 0x2_0000;

impl Memory {
    fn new() -> Self {
        Memory {
            bytes: vec![0; SIZE],
            time: 0,
            step: 0,
        }
    }
    fn at(addr: u32) -> Option<usize> {
        let addr = match addr {
            0xFFF0_0000.. => addr - 0xFFF0_0000,
            _ => addr,
        } as usize;
        (addr < SIZE - 8).then_some(addr)
    }
    fn read<const N: usize>(&self, addr: u32) -> Option<[u8; N]> {
        let at = Self::at(addr)?;
        self.bytes[at..at + N].try_into().ok()
    }
    fn write<const N: usize>(&mut self, addr: u32, bytes: [u8; N]) -> Option<()> {
        let at = Self::at(addr)?;
        self.bytes[at..at + N].copy_from_slice(&bytes);
        Some(())
    }
    fn code(&mut self, addr: u32, words: &[u32]) {
        for (addr, &word) in (addr..).step_by(4).zip(words) {
            self.write32(addr, word).unwrap();
        }
    }
}

impl Bus for Memory {
    fn fetch(&mut self, addr: u32) -> Option<u32> {
        self.read32(addr)
    }
    fn read8(&mut self, addr: u32) -> Option<u8> {
        self.read(addr).map(u8::from_be_bytes)
    }
    fn read16(&mut self, addr: u32) -> Option<u16> {
        self.read(addr).map(u16::from_be_bytes)
    }
    fn read32(&mut self, addr: u32) -> Option<u32> {
        self.read(addr).map(u32::from_be_bytes)
    }
    fn write8(&mut self, addr: u32, value: u8) -> Option<()> {
        self.write(addr, value.to_be_bytes())
    }
    fn write16(&mut self, addr: u32, value: u16) -> Option<()> {
        self.write(addr, value.to_be_bytes())
    }
    fn write32(&mut self, addr: u32, value: u32) -> Option<()> {
        self.write(addr, value.to_be_bytes())
    }
    /// All that is whole, at both of its addresses.
    fn lend_page(&mut self, addr: u32) -> Option<ppc_vp::HostPage> {
        let at = Self::at(addr).filter(|at| at + ppc_vp::PAGE_SIZE < SIZE)?;
        let page = std::ptr::NonNull::from(&mut self.bytes[at..]).cast();
        // SAFETY: it is there as long as the memory, and only the processor uses it while that runs.
        Some(unsafe { ppc_vp::HostPage::new(page, true) })
    }
    fn time_base(&mut self) -> u64 {
        self.time += self.step;
        self.time
    }
}

/// The test, without native code and with it for all blocks.
fn with_system(test: impl Fn(&mut System, &mut Memory)) {
    let mut native = Native::new();
    for with_native in [false, true] {
        let (mut slots, mut ops) = (
            vec![BlockSlot::EMPTY; 256],
            vec![IrInstr::EMPTY; 32 * MAX_OPS],
        );
        let mut system = System::new(BlockCache::new(&mut slots, &mut ops), 0);
        if with_native {
            native.give(&mut system.ppc, 0);
        }
        test(&mut system, &mut Memory::new());
    }
}

const LOG: u32 = 0x1_0000;
const DONE: u32 = 0xFFFC;

/// Runs `exceptions.bin`, at most `at_once` instructions at a time, and returns
/// its log as `exceptions.log` has it.
fn exceptions(at_once: u64) -> Vec<[u32; 8]> {
    let log = std::cell::OnceCell::new();
    with_system(|system, memory| {
        let image = include_bytes!("system/exceptions.bin");
        memory.bytes[..image.len()].copy_from_slice(image);
        memory.step = 1;
        system.set_msr(0);
        system.ppc.state.pc = 0;
        for _ in 0..100_000 {
            if memory.read32(DONE) != Some(0) {
                break;
            }
            if let (Event::Wait { until, .. }, _) = system.run(memory, at_once) {
                memory.time = memory.time.max(until);
            }
        }
        assert_ne!(memory.read32(DONE), Some(0), "at {:x}", system.ppc.state.pc);
        let end = system.ppc.state.gpr[29];
        let this = (LOG..end)
            .step_by(32)
            .map(|at| core::array::from_fn(|i| memory.read32(at + 4 * i as u32).unwrap()))
            .collect::<Vec<_>>();
        assert_eq!(&this, log.get_or_init(|| this.clone()));
    });
    log.into_inner().unwrap()
}

#[test]
fn exceptions_are_as_on_qemus_750() {
    let theirs: Vec<[u32; 8]> = include_str!("system/exceptions.log")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let mut words = line.split(' ');
            core::array::from_fn(|_| u32::from_str_radix(words.next().unwrap(), 16).unwrap())
        })
        .collect();
    let source = include_str!("system/exceptions.s").lines();
    let cases: Vec<&str> = source
        .map(str::trim)
        .filter(|line| line.starts_with("case "))
        .collect();
    assert_eq!(theirs.len(), cases.len());

    for at_once in [1, 3, 1000] {
        let ours = exceptions(at_once);
        assert_eq!(ours.len(), cases.len());
        let mut differing = Vec::new();
        for ((case, theirs), ours) in cases.iter().zip(&theirs).zip(&ours) {
            let mut ours = *ours;
            // QEMU has no FPSCR[FR], and names only the registers in DSISR for an
            // alignment exception.
            ours[6] &= !0x4_0000;
            if theirs[0] == 0x600 {
                ours[5] &= 0x3FF;
            }
            if *theirs != ours {
                differing.push(format!("{case}\n  {theirs:x?}\n  {ours:x?}\n"));
            }
        }
        // On purpose: `stwcx.` as the manual has it, and registers that no 750 has
        // as Emu68 has them. QEMU goes by a later architecture there.
        let expected = [
            "case    PR, \"addi 7, 5, 1\", \"stwcx. 3, 0, 7\"",
            "case    0, \"mfspr 3, 1023\"",
            "case    0, \"mtspr 1000, 3\"",
            "case    PR, \"mfspr 3, 1000\"",
        ];
        assert!(
            differing.len() == expected.len()
                && differing
                    .iter()
                    .zip(expected)
                    .all(|(d, e)| d.starts_with(e)),
            "{}",
            differing.concat()
        );
    }
}

const NOP: u32 = 0x6000_0000;
const HERE: u32 = 0x4800_0000; // b .
const RFI: u32 = 0x4C00_0064;
const MTMSR_R5: u32 = 0x7CA0_0124;
const MFMSR_R6: u32 = 0x7CC0_00A6;
const SC: u32 = 0x4400_0002;
const WAIT: u32 = 0x7C00_007C;
const WAITRSV: u32 = 0x7C20_007C;
const LWARX_R3_R4: u32 = 0x7C60_2028;
const STWCX_R5_R4: u32 = 0x7CA0_212D;
const ADDI_R3: u32 = 0x3863_0001;

fn spr(write: bool, register: u32, spr: u32) -> u32 {
    let opcode = if write { 467 } else { 339 };
    31 << 26 | register << 21 | (spr & 31) << 16 | spr >> 5 << 11 | opcode << 1
}
fn mfspr(register: u32, number: u32) -> u32 {
    spr(false, register, number)
}
fn mtspr(number: u32, register: u32) -> u32 {
    spr(true, register, number)
}

/// Code at 0x1000, to begin with the registers that `with_system` leaves.
fn start(system: &mut System, memory: &mut Memory, msr: u32, code: &[u32]) {
    memory.code(0x1000, code);
    system.ppc.flush_cache();
    system.set_msr(msr);
    system.ppc.state.pc = 0x1000;
}

#[test]
fn it_starts_at_the_reset_vector() {
    with_system(|system, memory| {
        assert_eq!((system.msr(), system.ppc.state.pc), (IP, 0xFFF0_0100));
        memory.code(0x100, &[mtspr(944, 3), mfspr(4, 944), HERE]);
        system.ppc.state.gpr[3] = 0x1234;
        assert_eq!(system.run(memory, 3), (Event::Limit, 3));
        assert_eq!(system.ppc.state.gpr[4], 0x1234);

        // What a program has put into it is gone after another one.
        system.reset(0);
        assert_eq!(system.ppc.state.pc, 0xFFF0_0100);
        memory.code(0x100, &[mfspr(4, 944)]);
        system.run(memory, 1);
        assert_eq!(system.ppc.state.gpr[4], 0);
    });
}

#[test]
fn an_external_interrupt_waits_until_it_is_allowed() {
    with_system(|system, memory| {
        memory.code(0x500, &[mfspr(6, 26), mfspr(7, 27), RFI]);
        let mtmsr_r8 = 0x7D00_0124;
        start(system, memory, RI, &[ADDI_R3, mtmsr_r8, ADDI_R3, HERE]);
        system.ppc.state.gpr[8] = EE | RI;
        system.external = true;
        // Up to and with `mtmsr`; then at once.
        assert_eq!(system.run(memory, 2), (Event::Limit, 2));
        assert!(system.external);
        assert_eq!(system.run(memory, 1), (Event::Limit, 1));
        assert!(!system.external);
        assert_eq!((system.msr(), system.ppc.state.pc), (0, 0x500));
        // The handler, and back.
        system.run(memory, 4);
        let state = &system.ppc.state;
        assert_eq!((state.gpr[6], state.gpr[7]), (0x1008, EE | RI));
        assert_eq!((state.pc, state.gpr[3], system.msr()), (0x100C, 2, EE | RI));
    });
}

#[test]
fn a_loop_does_not_keep_the_decrementer_waiting() {
    with_system(|system, memory| {
        memory.code(0x900, &[HERE]);
        // addi r3,r3,1; b .-4
        start(system, memory, EE, &[mtspr(22, 9), ADDI_R3, 0x4BFF_FFFC]);
        system.ppc.state.gpr[9] = 5;
        memory.step = 1;
        assert!(matches!(
            system.run(memory, 1_000_000).0,
            Event::Wait {
                word: Some(0x900),
                ..
            }
        ));
        assert_eq!(system.ppc.state.pc, 0x900);
        assert!(system.ppc.state.gpr[3] < 100_000);
    });
}

#[test]
fn the_decrementer_counts_on_and_is_not_forgotten() {
    with_system(|system, memory| {
        memory.code(0x900, &[mfspr(10, 22), RFI]);
        start(
            system,
            memory,
            0,
            &[
                mtspr(22, 9),
                mfspr(3, 22),
                mtspr(22, 11),
                mfspr(4, 22),
                HERE,
            ],
        );
        system.ppc.state.gpr[9] = 100;
        system.ppc.state.gpr[11] = 5000;
        system.run(memory, 1);
        memory.time = 103;
        system.run(memory, 1);
        assert_eq!(system.ppc.state.gpr[3], -3i32 as u32);
        // It had gone below 0, whatever is written now.
        system.run(memory, 2);
        assert_eq!(system.ppc.state.gpr[4], 5000);
        system.set_msr(EE);
        system.run(memory, 1);
        assert_eq!(system.ppc.state.pc, 0x900);
        system.run(memory, 2);

        // Not again until it does.
        assert_eq!(
            system.run(memory, 1_000_000).0,
            Event::Wait {
                until: 103 + 5001,
                word: Some(0x1010)
            }
        );
        memory.time = 5104;
        system.run(memory, 1);
        assert_eq!(system.ppc.state.pc, 0x900);
        system.run(memory, 2);
        // And 2^32 later.
        assert_eq!(
            system.run(memory, 1_000_000).0,
            Event::Wait {
                until: 5104 + (1 << 32),
                word: Some(0x1010)
            }
        );
    });
}

#[test]
fn wait_ends_with_an_interrupt() {
    with_system(|system, memory| {
        memory.code(0x500, &[mfspr(6, 26), RFI]);
        start(system, memory, EE, &[WAIT, mfspr(7, 905), HERE]);
        assert!(matches!(system.run(memory, 10), (Event::Wait { .. }, 1)));
        assert!(matches!(system.run(memory, 10), (Event::Wait { .. }, 0)));
        memory.time = 40;
        system.external = true;
        system.run(memory, 4);
        // It is over: the handler returns to what comes after it. And it is
        // counted as idle.
        assert_eq!(system.ppc.state.gpr[6], 0x1004);
        assert_eq!(system.ppc.state.gpr[7], 40);
    });
}

#[test]
fn waitrsv_ends_when_another_processor_stores() {
    with_system(|system, memory| {
        start(
            system,
            memory,
            0,
            &[LWARX_R3_R4, WAITRSV, LWARX_R3_R4, STWCX_R5_R4, HERE],
        );
        system.ppc.state.gpr[4] = 0x2000;
        system.ppc.state.gpr[5] = 9;
        let word = Some(0x2000);
        for _ in 0..2 {
            assert!(matches!(system.run(memory, 10).0, Event::Wait { word: w, .. } if w == word));
        }
        memory.write32(0x2000, 7);
        system.run(memory, 2);
        assert_eq!(system.ppc.state.gpr[3], 7);
        assert_eq!(memory.read32(0x2000), Some(9));

        // And without waiting `stwcx.` finds out.
        start(system, memory, 0, &[LWARX_R3_R4, STWCX_R5_R4, HERE]);
        system.run(memory, 1);
        memory.write32(0x2000, 8);
        system.run(memory, 1);
        assert_eq!(memory.read32(0x2000), Some(8));
        assert_eq!(system.ppc.state.cr >> 28, 0);
    });
}

#[test]
fn an_exception_loses_the_reservation() {
    with_system(|system, memory| {
        memory.code(0xC00, &[RFI]);
        start(system, memory, 0, &[LWARX_R3_R4, SC, STWCX_R5_R4]);
        system.ppc.state.gpr[4] = 0x2000;
        system.ppc.state.gpr[5] = 9;
        system.run(memory, 4);
        assert_eq!(system.ppc.state.pc, 0x100C);
        assert_eq!(memory.read32(0x2000), Some(0));
    });
}

#[test]
fn the_doorbell_rings_and_reads_as_0() {
    with_system(|system, memory| {
        start(system, memory, 0, &[mtspr(921, 9), mfspr(3, 921), HERE]);
        system.ppc.state.gpr[9] = 0x8000_0005;
        assert_eq!(system.run(memory, 10), (Event::Doorbell, 1));
        system.run(memory, 1);
        assert_eq!(system.ppc.state.gpr[3], 5);
        // Without that bit it is only written.
        start(system, memory, 0, &[mtspr(921, 9), HERE]);
        system.ppc.state.gpr[9] = 5;
        assert_eq!(system.run(memory, 1), (Event::Limit, 1));
    });
}

#[test]
fn registers_are_whose_they_are() {
    with_system(|system, memory| {
        memory.code(0x700, &[HERE]);
        system.frequency = 54_000_000;
        system.ppc.state.pvr = 0xEE68_1A00;
        // (register, a user reads it, a supervisor reads it, and writes it)
        for (number, user, reads, writes) in [
            (904, true, Some(54_000_000), false),
            (900, true, None, false),
            (287, false, Some(0xEE68_1A00), true),
            (944, false, Some(0), true),
            (920, false, Some(0x001F_FF80), true),
            (916, false, Some(0), true),
            (936, true, Some(0), false),
            (952, false, Some(0), true),
            (1008, false, Some(0), true),
            (536, false, Some(0), true),
            (25, false, Some(0), true),
        ] {
            for (msr, code, works) in [
                (PR, mfspr(3, number), user),
                (0, mfspr(3, number), true),
                (0, mtspr(number, 9), writes),
                (PR, mtspr(number, 9), false),
            ] {
                start(system, memory, msr, &[code, HERE]);
                system.ppc.state.gpr[9] = system.ppc.state.gpr[3];
                system.run(memory, 1);
                let pc = if works { 0x1004 } else { 0x700 };
                assert_eq!(system.ppc.state.pc, pc, "{number}, MSR {msr:x}, {code:x}");
                if let (Some(value), 0, true) = (reads, msr, works) {
                    assert_eq!(system.ppc.state.gpr[3], value, "{number}");
                }
            }
        }
    });
}

#[test]
fn floating_point_goes_on_and_off_for_the_same_code() {
    with_system(|system, memory| {
        memory.code(0x800, &[HERE]);
        let fadd = 0xFC21_082A; // fadd f1,f1,f1
        for round in 0..3 {
            for (msr, pc) in [(FP, 0x1008), (0, 0x800)] {
                start(system, memory, msr, &[ADDI_R3, fadd, HERE]);
                if round > 0 {
                    // Without dropping the blocks of the other.
                    system.run(memory, 2);
                    system.set_msr(msr ^ FP);
                    system.set_msr(msr);
                    system.ppc.state.pc = 0x1000;
                }
                system.run(memory, 2);
                assert_eq!(system.ppc.state.pc, pc);
            }
        }
    });
}

#[test]
fn an_exception_of_long_ago_is_not_this_instructions() {
    with_system(|system, memory| {
        memory.code(0x700, &[HERE]);
        system.ppc.state.fpr[1] = 1.0f64.to_bits();
        // fadd f3,f1,f1; fdiv f3,f1,f2
        start(system, memory, FP | FE0, &[0xFC61_082A, 0xFC61_1024, HERE]);
        // A division by 0 there was, enabled as it is (ZX, FX and FEX, ZE).
        system.ppc.state.fpscr = 0xC400_0010;
        system.run(memory, 1);
        assert_eq!(system.ppc.state.pc, 0x1004);
        system.run(memory, 1);
        assert_eq!(system.ppc.state.pc, 0x700);
    });
}

#[test]
fn without_handlers_it_still_comes_to_its_limit() {
    with_system(|system, memory| {
        for msr in [0, IP, SE, PR | IR | DR | ME | BE] {
            // No code there, nor, or only zeros, at the vectors.
            system.set_msr(msr);
            system.ppc.state.pc = 0x4000_0000;
            assert_eq!(system.run(memory, 10_000), (Event::Limit, 10_000));
        }
        start(system, memory, EE | SE, &[NOP; 4]);
        assert_eq!(system.run(memory, 4), (Event::Limit, 4));
    });
}

#[test]
fn a_decrementer_that_runs_out_as_it_is_written_is_not_forgotten() {
    with_system(|system, memory| {
        start(system, memory, 0, &[mtspr(22, 9), HERE]);
        system.ppc.state.gpr[9] = 5000;
        // It is not below 0 when the run begins, and is when `mtdec` looks.
        memory.time = (1 << 32) - 8;
        memory.step = 6;
        system.run(memory, 1);
        system.set_msr(EE);
        system.run(memory, 1);
        assert_eq!(system.ppc.state.pc, 0x900);
    });
}

#[test]
fn the_machine_state_has_the_bits_it_has() {
    with_system(|system, memory| {
        system.set_msr(u32::MAX);
        assert_eq!(system.msr(), 0xFF72);
        // An exception keeps ME and where the vectors are.
        start(system, memory, 0xFF72 & !SE & !BE, &[SC]);
        system.run(memory, 1);
        assert_eq!((system.msr(), system.ppc.state.pc), (ME | IP, 0xFFF0_0C00));
        assert_eq!(memory.read32(0xFFF0_1000), Some(SC));
    });
}

#[test]
fn the_vectors_stay_high_if_the_machine_says_so() {
    with_system(|system, memory| {
        system.high_vectors = true;
        // By `mtmsr`, and by `rfi` to a program that then makes a system call.
        memory.code(0x2000, &[SC]);
        let code = [MTMSR_R5, MFMSR_R6, mtspr(26, 9), mtspr(27, 8), RFI];
        start(system, memory, 0, &code);
        system.ppc.state.gpr[5] = 0;
        system.ppc.state.gpr[8] = PR;
        system.ppc.state.gpr[9] = 0x2000;
        system.run(memory, 6);
        assert_eq!(system.ppc.state.gpr[6], IP);
        assert_eq!((system.msr(), system.ppc.state.pc), (IP, 0xFFF0_0C00));
    });
}

#[test]
fn rfi_goes_to_whole_words() {
    with_system(|system, memory| {
        memory.code(0x500, &[mfspr(6, 26), HERE]);
        start(system, memory, 0, &[mtspr(26, 9), mtspr(27, 8), RFI]);
        system.ppc.state.gpr[8] = EE;
        system.ppc.state.gpr[9] = 0x2003;
        system.external = true;
        // The interrupt comes before anything at 0x2000 has run.
        system.run(memory, 5);
        assert_eq!(system.ppc.state.gpr[6], 0x2000);
    });
}

#[test]
fn tracing_goes_with_its_instruction_and_not_with_rfi() {
    with_system(|system, memory| {
        memory.code(0xD00, &[HERE]);
        start(system, memory, SE, &[NOP]);
        assert_eq!(system.run(memory, 1), (Event::Limit, 1));
        assert_eq!(system.ppc.state.pc, 0xD00);

        start(system, memory, 0, &[mtspr(26, 9), mtspr(27, 8), RFI]);
        system.ppc.state.gpr[8] = SE;
        system.ppc.state.gpr[9] = 0x2000;
        memory.code(0x2000, &[NOP]);
        system.run(memory, 2);
        system.set_msr(SE);
        system.run(memory, 1);
        assert_eq!(system.ppc.state.pc, 0x2000);
        system.run(memory, 1);
        assert_eq!(system.ppc.state.pc, 0xD00);
    });
}

#[test]
fn an_inexact_result_is_an_exception_each_time() {
    with_system(|system, memory| {
        memory.code(0x700, &[HERE]);
        system.ppc.state.fpr[1] = 1.0f64.to_bits();
        system.ppc.state.fpr[2] = 1.5f64.to_bits();
        // fdiv f3,f1,f2; fctiwz f3,f2
        for inexact in [0xFC61_1024, 0xFC60_101E] {
            start(system, memory, FP | FE0, &[inexact, HERE]);
            // As after an earlier one (FX, FEX and XX, XE).
            system.ppc.state.fpscr = 0xC200_0008;
            system.run(memory, 2); // so that it is a block
            assert_eq!(system.ppc.state.pc, 0x700, "{inexact:x}");
        }
    });
}

#[test]
fn a_branch_to_itself_sleeps_until_something_can_get_it_out() {
    with_system(|system, memory| {
        // Not an interrupt that is not allowed.
        start(system, memory, 0, &[HERE]);
        system.external = true;
        for _ in 0..3 {
            memory.time += 1 << 32;
            let (event, _) = system.run(memory, 1_000_000);
            assert!(
                matches!(event, Event::Wait { word: Some(0x1000), until } if until > memory.time)
            );
        }
        // Another instruction there.
        memory.code(0x1000, &[ADDI_R3, HERE]);
        system.ppc.flush_cache();
        system.run(memory, 1);
        assert_eq!(system.ppc.state.gpr[3], 1);
    });
}
