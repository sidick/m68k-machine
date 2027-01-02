//! Interrupts of our own: what the processor itself complains of, messages from PCI cards, and a
//! timer to end a halt.
//!
//! `board-qemu-q35` has to share the table with firmware (`irq.rs`, `sleep.rs` there). Here it is
//! ours, and the processor's local APIC with it. As there, the handler only notes what has
//! come: the main loop holds the machine. And as there, nothing is used that was not first seen to work.

use core::arch::x86_64::{__cpuid, CpuidResult};
use core::arch::{asm, naked_asm};
use core::cell::UnsafeCell;
use core::ptr::{addr_of, read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use board_cpu::second::{self, Nap};
use machine_core::msi::{MessageTarget, SLOTS};

use crate::{console, say, stop};

/// The first of the messages' vectors, then the timer's. The spurious one is the loader's.
const MESSAGES: u32 = 0x40;
const TIMER: u32 = 0x60;
/// The second processor's.
const RING: u32 = 0x61;
const SPURIOUS: u32 = 0xFF;

static COME: AtomicU32 = AtomicU32::new(0);
static TIMER_CAME: AtomicBool = AtomicBool::new(false);
/// Where the APIC's registers are, or 0 if they are MSRs (x2APIC).
static REGISTERS: AtomicU64 = AtomicU64::new(0);

// ---- the table ----------------------------------------------------------

#[repr(C, align(16))]
struct Table(UnsafeCell<[[u64; 2]; 256]>);
// SAFETY: written once, before the processor is told of it.
unsafe impl Sync for Table {}
static TABLE: Table = Table(UnsafeCell::new([[0; 2]; 256]));

/// What is on the stack when [`handler`] is called.
#[repr(C)]
struct Frame {
    saved: [u64; 9],
    vector: u64,
    error: u64,
    rip: u64,
    cs: u64,
    flags: u64,
    rsp: u64,
    ss: u64,
}

/// For a vector with which the processor pushes no error code.
#[unsafe(naked)]
extern "C" fn plain<const VECTOR: u32>() {
    naked_asm!("push 0", "push {v}", "jmp {all}", v = const VECTOR, all = sym all)
}

#[unsafe(naked)]
extern "C" fn with_error<const VECTOR: u32>() {
    naked_asm!("push {v}", "jmp {all}", v = const VECTOR, all = sym all)
}

/// The processor has aligned the stack and pushed 40 bytes, and 16 are from above. The 72
/// here make it 128, so it is aligned for the call. Rust's code uses no floating-point registers here, and the JIT's keeps them.
#[unsafe(naked)]
extern "C" fn all() {
    naked_asm!(
        "push rax", "push rcx", "push rdx", "push rsi", "push rdi",
        "push r8", "push r9", "push r10", "push r11",
        "cld",
        "mov rdi, rsp",
        "call {handler}",
        "pop r11", "pop r10", "pop r9", "pop r8",
        "pop rdi", "pop rsi", "pop rdx", "pop rcx", "pop rax",
        "add rsp, 16",
        "iretq",
        handler = sym handler
    )
}

extern "C" fn handler(frame: &Frame) {
    let vector = frame.vector as u32;
    match vector {
        0..32 => exception(frame),
        TIMER => TIMER_CAME.store(true, Ordering::Relaxed),
        RING => second::rung(),
        SPURIOUS => return, // is not to be acknowledged
        _ => {
            COME.fetch_or(1 << ((vector - MESSAGES) % 32), Ordering::Relaxed);
        }
    }
    write_apic(APIC_EOI, 0);
}

fn exception(frame: &Frame) -> ! {
    let address: u64;
    // SAFETY: reading it changes nothing.
    unsafe { asm!("mov {}, cr2", out(reg) address, options(nomem, nostack, preserves_flags)) };
    console::show();
    say!(
        "BOARD-PC: STOPPED by processor exception {}, error {:#x}, at {:#x} (the image is at {:#x}), \
         stack {:#x}, last bad address {address:#x}",
        frame.vector,
        frame.error,
        frame.rip,
        addr_of!(__ImageBase) as u64,
        frame.rsp,
    );
    stop()
}

extern "C" {
    #[link_name = "__ehdr_start"]
    static __ImageBase: u8;
}

/// From here on an exception is reported, and not the end of the PC's patience.
pub fn catch_exceptions() {
    // SAFETY: nothing uses the table yet.
    let table = unsafe { &mut *TABLE.0.get() };
    let cs: u16;
    // SAFETY: reading it changes nothing.
    unsafe { asm!("mov {:x}, cs", out(reg) cs, options(nomem, nostack, preserves_flags)) };
    let mut set = |vector: u32, to: extern "C" fn()| {
        const GATE: u64 = 0x8E00; // there, and with interrupts off
        let to = to as usize as u64;
        table[vector as usize] = [
            to & 0xFFFF | u64::from(cs) << 16 | GATE << 32 | (to >> 16 & 0xFFFF) << 48,
            to >> 32,
        ];
    };
    macro_rules! gates {
        ($kind:ident: $($v:literal)*) => { $(set($v, $kind::<$v>);)* };
    }
    gates!(plain: 0 1 2 3 4 5 6 7 9 15 16 18 19 20 22 23 24 25 26 27 28 31);
    gates!(with_error: 8 10 11 12 13 14 17 21 29 30);
    gates!(plain: 0x40 0x41 0x42 0x43 0x44 0x45 0x46 0x47 0x48 0x49 0x4A 0x4B 0x4C 0x4D 0x4E 0x4F);
    gates!(plain: 0x50 0x51 0x52 0x53 0x54 0x55 0x56 0x57 0x58 0x59 0x5A 0x5B 0x5C 0x5D 0x5E 0x5F);
    gates!(plain: 0x60 0x61 0xFF);
    #[repr(C, packed)]
    struct Pointer(u16, u64);
    let pointer = Pointer(4095, TABLE.0.get() as u64);
    // SAFETY: a table that lives for ever, of handlers that keep every register.
    unsafe { asm!("lidt [{}]", in(reg) &pointer, options(readonly, nostack, preserves_flags)) };
}

// ---- the local APIC -----------------------------------------------------

const MSR_APIC_BASE: u32 = 0x1B;
const APIC_BASE_X2: u64 = 1 << 10;
const APIC_BASE_ON: u64 = 1 << 11;
const APIC_BASE_ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;
/// Register `r` is MSR `MSR_X2APIC + r / 16`.
const MSR_X2APIC: u32 = 0x800;

const APIC_ID: u32 = 0x20;
const APIC_EOI: u32 = 0xB0;
const APIC_SPURIOUS: u32 = 0xF0;
const APIC_COMMAND: u32 = 0x300;
const APIC_TIMER: u32 = 0x320;
const APIC_TIMER_START: u32 = 0x380;
const APIC_TIMER_NOW: u32 = 0x390;
const APIC_TIMER_DIVIDE: u32 = 0x3E0;
/// Fixed delivery, asserted, to this processor itself.
const COMMAND_SELF: u32 = 1 << 18 | 1 << 14;
const MASKED: u32 = 1 << 16;
const DIVIDE_BY_1: u32 = 0b1011;

fn read_msr(msr: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: only for the MSRs above, which every x86-64 processor has (those of the x2APIC
    // once it is on).
    unsafe {
        asm!("rdmsr", in("ecx") msr, out("eax") low, out("edx") high,
            options(nomem, nostack, preserves_flags));
    }
    u64::from(high) << 32 | u64::from(low)
}

fn read_apic(register: u32) -> u32 {
    match REGISTERS.load(Ordering::Relaxed) {
        0 => read_msr(MSR_X2APIC + register / 16) as u32,
        // SAFETY: the APIC's own registers, below 4 GiB and so mapped, as `Apic::new` checks.
        base => unsafe { read_volatile((base + u64::from(register)) as *const u32) },
    }
}

fn write_apic(register: u32, value: u32) {
    match REGISTERS.load(Ordering::Relaxed) {
        // SAFETY: as in `read_msr`. Not `nomem`: what was stored before must stay before.
        0 => unsafe {
            asm!("wrmsr", in("ecx") MSR_X2APIC + register / 16, in("eax") value, in("edx") 0,
                options(nostack, preserves_flags));
        },
        // SAFETY: as in `read_apic`.
        base => unsafe { write_volatile((base + u64::from(register)) as *mut u32, value) },
    }
}

/// Where to send them and what has come, or why there are none.
pub type Messages = Result<(MessageTarget, fn() -> u32), &'static str>;

fn take() -> u32 {
    // Asked often, and hardly ever anything there.
    match COME.load(Ordering::Relaxed) {
        0 => 0,
        _ => COME.swap(0, Ordering::Relaxed),
    }
}

/// Send every message vector to this processor, up and back down, as one that was not
/// acknowledged would hold up those below it.
fn self_test() -> bool {
    let up = 0..SLOTS as u32;
    take();
    up.clone().chain(up.rev()).all(|n| {
        write_apic(APIC_COMMAND, COMMAND_SELF | (MESSAGES + n));
        let come = (0..1_000_000).find_map(|_| Some(take()).filter(|come| *come != 0));
        come == Some(1 << n)
    })
}

/// Turn interrupts on. What comes back is where cards send their messages, and what tells which
/// have come. The error says why there are none.
pub fn messages() -> Messages {
    let apic = read_msr(MSR_APIC_BASE);
    if apic & APIC_BASE_ON == 0 {
        return Err("the local APIC is off");
    }
    let x2 = apic & APIC_BASE_X2 != 0;
    let registers = apic & APIC_BASE_ADDRESS;
    if !x2 && (registers == 0 || registers >= crate::memory::LOW) {
        return Err("the local APIC is out of reach");
    }
    REGISTERS.store(if x2 { 0 } else { registers }, Ordering::Relaxed);
    // The loader promises this, with everything else in the APIC masked.
    write_apic(APIC_SPURIOUS, 1 << 8 | SPURIOUS);
    write_apic(APIC_TIMER, MASKED | TIMER);
    let id = read_apic(APIC_ID) >> if x2 { 0 } else { 24 };
    // SAFETY: every vector that can come has its handler.
    unsafe { asm!("sti", options(nostack)) };
    if !self_test() {
        // SAFETY: as before.
        unsafe { asm!("cli", options(nostack)) };
        return Err("an interrupt that the processor sent itself did not come");
    }
    READY.store(true, Ordering::Relaxed);
    // A message has room for eight bits, and 255 is every processor.
    if id >= 0xFF {
        return Err("this processor's number does not fit a message");
    }
    let target = MessageTarget {
        address: 0xFEE0_0000 | u64::from(id) << 12,
        data: MESSAGES,
        count: SLOTS as u32,
    };
    Ok((target, take))
}

/// [`messages`] has turned interrupts on.
static READY: AtomicBool = AtomicBool::new(false);

/// The vector by which the second processor may interrupt this one.
pub fn ring() -> Option<u8> {
    READY.load(Ordering::Relaxed).then_some(RING as u8)
}

// ---- sleep ---------------------------------------------------------------

/// Whether the APIC's timer and the processor's counter go on while it is halted. On older
/// ones either may stop, and that cannot be tried: a halt might not end, and the counter would not
/// tell what it missed. A virtual machine's do not stop, though it may not say so.
pub fn goes_on_in_a_halt() -> bool {
    let has = |leaf: u32, pick: fn(CpuidResult) -> u32, bit: u32| {
        // The highest there is, of the leaf's own range.
        __cpuid(leaf & 0x8000_0000).eax >= leaf && pick(__cpuid(leaf)) >> bit & 1 != 0
    };
    let virtual_machine = has(1, |r| r.ecx, 31);
    let timer = has(6, |r| r.eax, 2);
    let counter = has(0x8000_0007, |r| r.edx, 8);
    virtual_machine || timer && counter
}

/// Halts the processor until a time, or until a card's message or the second processor's.
pub struct Sleeper {
    now: fn() -> u64,
    /// The APIC timer's ticks for 2^16 of `now`'s.
    rate: u64,
    /// Not worth a halt.
    shortest: u64,
}

impl Sleeper {
    /// `now` is a counter running at `hz`. With it comes how late a sleep ends, in µs. The
    /// error says why the board has to spin.
    pub fn new(now: fn() -> u64, hz: u64) -> Result<(Self, u64), &'static str> {
        /// As in `board-qemu-q35`: this many sleeps of a raster line, of which the median may
        /// end this much late.
        const TRIES: usize = 15;
        const LATEST_US: u64 = 200;
        if !READY.load(Ordering::Relaxed) {
            return Err("there are no interrupts");
        }
        if !goes_on_in_a_halt() {
            return Err("this processor's timer or counter may stop in a halt");
        }
        write_apic(APIC_TIMER_DIVIDE, DIVIDE_BY_1);
        write_apic(APIC_TIMER_START, u32::MAX);
        let start = now();
        while now() - start < hz / 100 {
            core::hint::spin_loop();
        }
        let ticks = u64::from(u32::MAX - read_apic(APIC_TIMER_NOW));
        let rate = (ticks << 16) / (now() - start);
        write_apic(APIC_TIMER_START, 0);
        if rate == 0 {
            return Err("the APIC's timer does not run");
        }
        let sleeper = Sleeper {
            now,
            rate,
            shortest: hz / 100_000,
        };
        // Before a halt depends on it.
        TIMER_CAME.store(false, Ordering::Relaxed);
        sleeper.arm(hz / 1000);
        let start = now();
        while !TIMER_CAME.load(Ordering::Relaxed) {
            if now() - start > hz / 10 {
                write_apic(APIC_TIMER, MASKED | TIMER);
                return Err("the APIC's timer does not interrupt");
            }
        }
        let mut late = [0; TRIES];
        for late in &mut late {
            let deadline = now() + hz / 15_625;
            while now() < deadline {
                sleeper.sleep(deadline, None);
            }
            *late = (now() - deadline) * 1_000_000 / hz;
        }
        late.sort_unstable();
        match late[TRIES / 2] {
            late if late <= LATEST_US => Ok((sleeper, late)),
            _ => Err("the APIC's timer is not exact enough"),
        }
    }

    /// One interrupt after `time` of the counter's.
    fn arm(&self, time: u64) {
        let ticks = ((time.min(1 << 40) * self.rate) >> 16).clamp(1, u32::MAX.into());
        write_apic(APIC_TIMER, TIMER);
        write_apic(APIC_TIMER_START, ticks as u32);
    }

    /// May end early. `other` ends it too: the second processor, if it has something to say. That may have been before this.
    pub fn sleep(&self, deadline: u64, other: Option<&Nap>) {
        let left = deadline.saturating_sub((self.now)());
        if left <= self.shortest {
            spin(self.now, deadline, other);
            return;
        }
        // SAFETY: interrupts are on outside of this. One that comes after the look at `COME` waits
        // for the halt and ends it, as `sti` lets none in before the next instruction is over.
        unsafe {
            asm!("cli", options(nostack));
            if COME.load(Ordering::Relaxed) == 0 {
                self.arm(left);
                match other {
                    // Looks for that with interrupts still off.
                    Some(other) => other.halt(),
                    None => asm!("sti", "hlt", options(nostack)),
                }
            } else {
                asm!("sti", options(nostack));
            }
        }
        other.map(Nap::take);
    }
}

/// The same without a halt.
pub fn spin(now: fn() -> u64, deadline: u64, other: Option<&Nap>) {
    while now() < deadline && !other.is_some_and(Nap::take) {
        core::hint::spin_loop();
    }
}
