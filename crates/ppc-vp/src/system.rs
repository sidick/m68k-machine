//! Supervisor mode: the machine state register, exceptions, the decrementer, and
//! the registers of Emu68's PowerPC, for the kernel of its `powerpc.library`
//! (`docs/ppc-vp.md`, "Supervisor mode").
//!
//! None of it is in the way of a program. [`Ppc::run`] stops at whatever is not
//! user mode's, as it does without a system around it, and what the processor
//! does then is here.

use crate::decode::{decode, Insn, Op};
use crate::{BlockCache, Bus, Ppc, Stop};

/// Bits of the machine state register (PEM 2.3.1).
pub mod msr {
    /// External and decrementer interrupts are taken.
    pub const EE: u32 = 0x8000;
    /// User mode.
    pub const PR: u32 = 0x4000;
    /// The FPRs may be used.
    pub const FP: u32 = 0x2000;
    /// Machine checks are taken. There are none here.
    pub const ME: u32 = 0x1000;
    /// With [`FE1`]: floating-point exceptions are taken if either is set.
    pub const FE0: u32 = 0x0800;
    /// A trace exception after each instruction.
    pub const SE: u32 = 0x0400;
    /// A trace exception after each branch.
    pub const BE: u32 = 0x0200;
    /// See [`FE0`].
    pub const FE1: u32 = 0x0100;
    /// The exception vectors are at `$FFF00000`, not at 0.
    pub const IP: u32 = 0x0040;
    /// Instruction addresses are translated. Kept, but there is no MMU.
    pub const IR: u32 = 0x0020;
    /// Data addresses are translated. Kept, but there is no MMU.
    pub const DR: u32 = 0x0010;
    /// Exceptions are recoverable, says the kernel to itself.
    pub const RI: u32 = 0x0002;
    /// The bits there are. A little-endian mode is not among them, nor POW.
    pub const ALL: u32 = EE | PR | FP | ME | FE0 | SE | BE | FE1 | IP | IR | DR | RI;
}
use msr::{BE, EE, FE0, FE1, FP, IP, ME, PR, SE};

/// Vectors: addresses of exception handlers, less the prefix (PEM table 6-2).
mod vector {
    pub const RESET: u32 = 0x100;
    pub const DATA: u32 = 0x300;
    pub const FETCH: u32 = 0x400;
    pub const EXTERNAL: u32 = 0x500;
    pub const ALIGNMENT: u32 = 0x600;
    pub const PROGRAM: u32 = 0x700;
    pub const NO_FLOAT: u32 = 0x800;
    pub const DECREMENTER: u32 = 0x900;
    pub const SYSTEM_CALL: u32 = 0xC00;
    pub const TRACE: u32 = 0xD00;
}

/// Why a program exception: a bit of SRR1 (PEM 6.4.7).
mod program {
    pub const FLOAT: u32 = 0x0010_0000;
    pub const ILLEGAL: u32 = 0x0008_0000;
    pub const PRIVILEGED: u32 = 0x0004_0000;
    pub const TRAP: u32 = 0x0002_0000;
}

/// In DSISR, and in SRR1 for a fetch: no translation was found (PEM 6.4.3).
const NOT_FOUND: u32 = 0x4000_0000;
/// In DSISR: it was a store.
const STORE: u32 = 0x0200_0000;
/// In DSISR: `eciwx` or `ecowx`, and EAR does not enable them.
const NO_EXTERNAL_CONTROL: u32 = 0x0010_0000;

/// `wait` and `waitrsv`, of later processors.
const WAIT: u32 = 0x7C00_007C;
const WAITRSV: u32 = 0x7C20_007C;
/// `b .`: also a way to wait for an interrupt.
pub const BRANCH_TO_ITSELF: u32 = 0x4800_0000;

/// `HID0[ICFI]`: drops what the instruction cache has.
const HID0_ICFI: u32 = 0x800;
/// Emu68's default for `JITCTRL`.
const JITCTRL_DEFAULT: u32 = 0x001F_FF80;

/// Instructions between two looks at the time.
const SLICE: u64 = 4096;

/// Why [`System::run`] returned. It can always be run again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// The instruction limit was reached.
    Limit,
    /// The program asks for an interrupt of the 68k (`JITCTRL2`, bit 31).
    Doorbell,
    /// The program waits for an interrupt, or for its reservation to be lost.
    /// Running again before that returns at once.
    Wait {
        /// When the decrementer will end it, by [`Bus::time_base`], if it can.
        until: u64,
        /// The word whose change ends it too: the reserved one for `waitrsv`, and
        /// the instruction for `b .`.
        word: Option<u32>,
    },
    /// The program reached an address of [`Ppc::set_stubs`].
    Stub,
}

/// Registers that are only a word to keep.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Kept {
    srr: [u32; 2],
    sprg: [u32; 4],
    dar: u32,
    dsisr: u32,
    jitctrl: u32,
    jitctrl2: u32,
    base: u32,
}

/// A processor with its supervisor mode.
pub struct System<'a> {
    /// The part that runs programs. [`crate::PpcState::pvr`] and `pc` may be set by
    /// the caller; `supervisor`, `strict`, and whether the FPRs can be used
    /// follow the machine state register.
    pub ppc: Ppc<'a>,
    /// An external interrupt is requested. It is taken when `MSR[EE]` allows
    /// it, which clears this.
    pub external: bool,
    /// What [`Bus::time_base`] counts at, in Hz, for a program to read.
    pub frequency: u32,
    /// `MSR[IP]` stays set whatever a program writes, so all vectors are in the ROM at
    /// `$FFF00000`. For a machine that has nothing at the low ones, and for programs made for
    /// Emu68: its `mtmsr` sets the bit and its `sc` does not look at it.
    pub high_vectors: bool,
    msr: u32,
    kept: Kept,
    /// What the time base will be when the decrementer has gone below 0.
    expires: u64,
    /// It has, and the exception was not taken yet.
    expired: bool,
    waiting: Option<Waiting>,
    /// Instructions and exceptions.
    executed: u64,
    /// Ticks spent waiting.
    idle: u64,
}

#[derive(Debug, Clone, Copy)]
struct Waiting {
    /// Where. The caller may have made it go on elsewhere.
    pc: u32,
    since: u64,
    on: On,
}

/// What a program waits for, by how it does.
#[derive(Debug, Clone, Copy)]
enum On {
    /// `wait`.
    Interrupt,
    /// `waitrsv`.
    Reservation,
    /// `b .`: an interrupt it has allowed, or another instruction there.
    Itself,
}

impl<'a> System<'a> {
    /// A processor after a reset at `now`, the time base.
    pub fn new(cache: BlockCache<'a>, now: u64) -> Self {
        let mut system = System {
            ppc: Ppc::new(cache),
            external: false,
            frequency: 0,
            high_vectors: false,
            msr: 0,
            kept: Kept::default(),
            expires: 0,
            expired: false,
            waiting: None,
            executed: 0,
            idle: 0,
        };
        system.reset(now);
        system
    }

    /// Starts again at the reset vector, `$FFF00100`. The general registers and
    /// the FPRs stay as they are, and so do the stubs, the version and the frequency.
    pub fn reset(&mut self, now: u64) {
        self.external = false;
        self.kept = Kept {
            jitctrl: JITCTRL_DEFAULT,
            ..Kept::default()
        };
        self.expires = now + (1 << 32);
        self.expired = false;
        self.waiting = None;
        self.executed = 0;
        self.idle = 0;
        self.ppc.flush_cache();
        let state = &mut self.ppc.state;
        state.reservation = None;
        state.supervisor = false; // or `exec.rs` would answer for HID0 and MSR
        state.strict = true;
        self.set_msr(IP);
        self.ppc.state.pc = self.vector(vector::RESET);
    }

    /// The machine state register.
    pub fn msr(&self) -> u32 {
        self.msr
    }

    /// Sets the machine state register, or those of its bits that there are.
    pub fn set_msr(&mut self, value: u32) {
        self.msr = value & msr::ALL | if self.high_vectors { IP } else { 0 };
        self.ppc.set_float(self.msr & FP != 0);
        self.ppc.float_traps = self.msr & (FE0 | FE1) != 0;
    }

    fn vector(&self, vector: u32) -> u32 {
        let prefix = if self.msr & IP != 0 { 0xFFF0_0000 } else { 0 };
        prefix | vector
    }

    /// Goes to the handler at `vector`, which is to return to `back`. `cause`
    /// goes into SRR1 (PEM 6.4).
    fn exception(&mut self, vector: u32, back: u32, cause: u32) {
        self.kept.srr = [back, self.msr | cause];
        self.set_msr(self.msr & (ME | IP));
        self.ppc.state.pc = self.vector(vector);
        // It may be lost at any time. This way a handler that switches tasks
        // need not see to it.
        self.ppc.state.reservation = None;
        self.executed += 1;
    }

    fn set_decrementer(&mut self, value: u32, now: u64) {
        // Its sign bit going from 0 to 1 is what counts, by this or by itself,
        // which may not have been seen yet.
        if now >= self.expires || value >> 31 != 0 && self.decrementer(now) >> 31 == 0 {
            self.expired = true;
        }
        self.expires = now + u64::from(value) + 1;
    }

    fn decrementer(&self, now: u64) -> u32 {
        self.expires.wrapping_sub(now).wrapping_sub(1) as u32
    }

    /// Whether the word that `lwarx` read is another now, or cannot be read.
    /// One that was changed and changed back is not seen.
    fn reservation_lost<B: Bus>(&self, bus: &mut B) -> bool {
        let state = &self.ppc.state;
        match state.reservation {
            Some(addr) => bus.read32(addr) != Some(state.reserved),
            None => true,
        }
    }

    /// Runs up to `limit` instructions, an exception counting as one (but one for
    /// tracing not). Returns why it
    /// stopped and how many they were.
    ///
    /// Interrupts are looked for at least every few thousand instructions, and
    /// whenever a program allows them.
    pub fn run<B: Bus>(&mut self, bus: &mut B, limit: u64) -> (Event, u64) {
        let start = self.executed;
        // Others may have written there since.
        if self.ppc.state.reservation.is_some() && self.reservation_lost(bus) {
            self.ppc.state.reservation = None;
        }
        let event = loop {
            let left = limit - (self.executed - start);
            if left == 0 {
                break Event::Limit;
            }
            let now = bus.time_base();
            if now >= self.expires {
                self.expired = true;
                // It goes on counting.
                self.expires += ((now - self.expires) & !0xFFFF_FFFF) + (1 << 32);
            }
            if let Some(waiting) = self.waiting {
                let pc = self.ppc.state.pc;
                let interrupt = self.external || self.expired;
                let over = match waiting.on {
                    _ if pc != waiting.pc => true,
                    // An interrupt that is not allowed ends it too, or a program
                    // that looks for one itself would sleep on.
                    On::Interrupt => interrupt,
                    On::Reservation => interrupt || self.reservation_lost(bus),
                    // It does not get a program out of this one.
                    On::Itself => {
                        interrupt && self.msr & EE != 0 || bus.fetch(pc) != Some(BRANCH_TO_ITSELF)
                    }
                };
                if !over {
                    break Event::Wait {
                        until: self.expires,
                        word: match waiting.on {
                            On::Interrupt => None,
                            On::Reservation => self.ppc.state.reservation,
                            On::Itself => Some(pc),
                        },
                    };
                }
                self.idle = self.idle.wrapping_add(now.wrapping_sub(waiting.since));
                self.waiting = None;
            }
            if self.msr & EE != 0 {
                let back = self.ppc.state.pc;
                if self.external {
                    self.external = false;
                    self.exception(vector::EXTERNAL, back, 0);
                    continue;
                }
                if self.expired {
                    self.expired = false;
                    self.exception(vector::DECREMENTER, back, 0);
                    continue;
                }
            }
            let event = if self.msr & (SE | BE) != 0 {
                self.trace(bus)
            } else {
                let (stop, count) = self.ppc.run(bus, left.min(SLICE));
                self.executed += count;
                self.stopped(bus, stop)
            };
            if let Some(event) = event {
                break event;
            }
        };
        (event, self.executed - start)
    }

    /// One instruction, and the trace exception after it.
    fn trace<B: Bus>(&mut self, bus: &mut B) -> Option<Event> {
        let (msr, executed) = (self.msr, self.executed);
        let op = bus
            .fetch(self.ppc.state.pc & !3)
            .and_then(|word| decode(Insn(word)));
        let (stop, count) = self.ppc.run(bus, 1);
        self.executed += count;
        let event = if count == 0 {
            self.stopped(bus, stop)
        } else {
            None
        };
        // Not for `rfi` (PEM 6.4.11), and a wait goes first.
        let completed = self.executed != executed && self.waiting.is_none() && op != Some(Op::Rfi);
        let branch = matches!(op, Some(Op::B | Op::Bc | Op::Bclr | Op::Bcctr));
        // If it was so before and still is: `mtmsr` may have changed it, and an
        // exception has.
        let wanted = self.msr & msr & if branch { SE | BE } else { SE };
        if completed && wanted != 0 {
            self.exception(vector::TRACE, self.ppc.state.pc, 0);
            self.executed -= 1; // it is a part of that instruction
        }
        event
    }

    /// What the processor does where a program cannot go on by itself.
    fn stopped<B: Bus>(&mut self, bus: &mut B, stop: Stop) -> Option<Event> {
        let pc = self.ppc.state.pc;
        let next = pc.wrapping_add(4);
        match stop {
            Stop::Limit => {
                // An endless loop is only a way to wait.
                if bus.fetch(pc) == Some(BRANCH_TO_ITSELF) {
                    self.wait(bus, On::Itself);
                }
            }
            Stop::Stub => return Some(Event::Stub),
            Stop::NoMemory => self.exception(vector::FETCH, pc, NOT_FOUND),
            Stop::BadAccess { addr, write } => {
                self.kept.dar = addr;
                self.kept.dsisr = NOT_FOUND | if write { STORE } else { 0 };
                self.exception(vector::DATA, pc, 0);
            }
            Stop::Alignment { addr } => {
                self.kept.dar = addr;
                let word = bus.fetch(pc).unwrap_or(0);
                // Which instruction and registers (PEM table 6-9), for one with
                // an index.
                self.kept.dsisr = (word >> 1 & 3) << 15
                    | (word >> 6 & 1) << 14
                    | (word >> 7 & 0xF) << 10
                    | word >> 16 & 0x3FF;
                self.exception(vector::ALIGNMENT, pc, 0);
            }
            Stop::NoFloat => self.exception(vector::NO_FLOAT, pc, 0),
            Stop::FloatException => self.exception(vector::PROGRAM, pc, program::FLOAT),
            Stop::Trap(_) => self.exception(vector::PROGRAM, pc, program::TRAP),
            Stop::SystemCall => self.exception(vector::SYSTEM_CALL, next, 0),
            Stop::Illegal(Insn(word @ (WAIT | WAITRSV))) => {
                self.ppc.state.pc = next;
                self.executed += 1;
                let on = match word {
                    WAITRSV => On::Reservation,
                    _ => On::Interrupt,
                };
                self.wait(bus, on);
            }
            Stop::Illegal(insn) => {
                let user = self.msr & PR != 0;
                let cause = match user && is_mmu(insn) {
                    true => program::PRIVILEGED,
                    false => program::ILLEGAL,
                };
                self.exception(vector::PROGRAM, pc, cause);
            }
            Stop::Privileged(op, insn) | Stop::Unsupported(op, insn) => {
                return self.supervisor(bus, op, insn);
            }
        }
        None
    }

    fn wait<B: Bus>(&mut self, bus: &mut B, on: On) {
        self.waiting = Some(Waiting {
            pc: self.ppc.state.pc,
            since: bus.time_base(),
            on,
        });
    }

    /// An instruction that user mode does not have, or not in this form.
    fn supervisor<B: Bus>(&mut self, bus: &mut B, op: Op, insn: Insn) -> Option<Event> {
        let pc = self.ppc.state.pc;
        let user = self.msr & PR != 0;
        // A special register's number says whose it is.
        let privileged = match op {
            Op::Mfspr | Op::Mtspr => insn.spr() & 0x10 != 0,
            Op::Eciwx | Op::Ecowx => false,
            _ => true,
        };
        if user && privileged {
            self.exception(vector::PROGRAM, pc, program::PRIVILEGED);
            return None;
        }
        let d = insn.d();
        let mut event = None;
        let mut next = pc.wrapping_add(4);
        match op {
            Op::Mfmsr => self.ppc.state.gpr[d] = self.msr,
            Op::Mtmsr => self.set_msr(self.ppc.state.gpr[d]),
            Op::Rfi => {
                let [back, msr] = self.kept.srr;
                self.set_msr(msr);
                next = back & !3;
            }
            // There is no data cache whose contents it could drop.
            Op::Dcbi => {}
            Op::Mfspr => match self.read_spr(bus, insn.spr()) {
                Some(value) => self.ppc.state.gpr[d] = value,
                None => {
                    self.exception(vector::PROGRAM, pc, program::ILLEGAL);
                    return None;
                }
            },
            Op::Mtspr => match self.write_spr(bus, insn.spr(), self.ppc.state.gpr[d]) {
                Some(doorbell) => event = doorbell.then_some(Event::Doorbell),
                None => {
                    self.exception(vector::PROGRAM, pc, program::ILLEGAL);
                    return None;
                }
            },
            Op::Eciwx | Op::Ecowx => {
                let base = match insn.a() {
                    0 => 0,
                    a => self.ppc.state.gpr[a],
                };
                self.kept.dar = base.wrapping_add(self.ppc.state.gpr[insn.b()]);
                self.kept.dsisr = NO_EXTERNAL_CONTROL;
                self.exception(vector::DATA, pc, 0);
                return None;
            }
            _ => {
                self.exception(vector::PROGRAM, pc, program::ILLEGAL);
                return None;
            }
        }
        self.ppc.state.pc = next;
        self.executed += 1;
        event
    }

    /// A special register that `exec.rs` does not have, or `None` if there is no
    /// such one.
    fn read_spr<B: Bus>(&mut self, bus: &mut B, spr: u32) -> Option<u32> {
        let kept = &self.kept;
        Some(match spr {
            18 => kept.dsisr,
            19 => kept.dar,
            22 => self.decrementer(bus.time_base()),
            26 | 27 => kept.srr[spr as usize - 26],
            272..=275 => kept.sprg[spr as usize - 272],
            287 => self.ppc.state.pvr,
            // Emu68's. Its count of the host's cycles is one of instructions here.
            900 | 902 => self.executed as u32,
            901 | 903 => (self.executed >> 32) as u32,
            904 => self.frequency,
            905 => self.idle as u32,
            906 => (self.idle >> 32) as u32,
            918 => self.ppc.cache.decodes as u32,
            916 | 917 | 919 => 0,
            920 => kept.jitctrl,
            921 => kept.jitctrl2,
            944 => kept.base,
            936..=943 => 0,
            _ if is_unused(spr) => 0,
            _ => return None,
        })
    }

    /// Writes one, and says whether it was the doorbell, or `None` if there is no
    /// such one or a program can only read it.
    fn write_spr<B: Bus>(&mut self, bus: &mut B, spr: u32, value: u32) -> Option<bool> {
        let kept = &mut self.kept;
        match spr {
            18 => kept.dsisr = value,
            19 => kept.dar = value,
            22 => self.set_decrementer(value, bus.time_base()),
            26 | 27 => kept.srr[spr as usize - 26] = value,
            272..=275 => kept.sprg[spr as usize - 272] = value,
            // The time base is the 68k's too.
            284 | 285 => {}
            287 | 916..=919 => {}
            920 => kept.jitctrl = value,
            921 => {
                kept.jitctrl2 = value & 0x7FFF_FFFF;
                return Some(value >> 31 != 0);
            }
            944 => kept.base = value,
            1008 if value & HID0_ICFI != 0 => self.ppc.flush_cache(),
            _ if is_unused(spr) => {}
            _ => return None,
        }
        Some(false)
    }
}

/// Registers of a 750 that read as 0 and forget what is written, as on Emu68:
/// SDR1, EAR, the BATs, the performance monitor, HID0 and HID1, IABR, DABR, L2CR,
/// ICTC and THRM1-3.
fn is_unused(spr: u32) -> bool {
    matches!(
        spr,
        25 | 282 | 528..=543 | 952..=959 | 1008..=1010 | 1013 | 1017 | 1019..=1022
    )
}

/// The MMU's instructions, all a supervisor's: `mtsr`, `mtsrin`, `mfsr`, `mfsrin`,
/// `tlbie`, `tlbia` and `tlbsync`.
fn is_mmu(insn: Insn) -> bool {
    insn.0 >> 26 == 31 && matches!(insn.0 >> 1 & 0x3FF, 210 | 242 | 306 | 370 | 566 | 595 | 659)
}
