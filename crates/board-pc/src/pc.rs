//! The parts of a PC that the board itself uses: ports, the serial port, and the time.

use core::arch::{asm, x86_64::_rdtsc};
use core::fmt;

use board_cpu::paced::Host;
use board_cpu::second::Nap;
use machine_core::clock::{self, Date, TimeSource};
use machine_core::pci::AccessWidth;
use machine_core::pci_ecam::HostPorts;

use crate::irq::{self, Sleeper};
use crate::say;

pub fn inb(port: u16) -> u8 {
    (PORTS.read)(port, AccessWidth::W8) as u8
}

pub fn outb(port: u16, value: u8) {
    (PORTS.write)(port, AccessWidth::W8, value.into());
}

/// Turn on the processor's floating point, for native code: Rust's own is built without. The boot loader need not have done it.
pub fn start_sse() {
    const EM: u64 = 1 << 2;
    const TS: u64 = 1 << 3;
    const MP: u64 = 1 << 1;
    const OSFXSR: u64 = 1 << 9;
    const OSXMMEXCPT: u64 = 1 << 10;
    // To nearest, and no exceptions: as after a reset.
    let plain: u32 = 0x1F80;
    // SAFETY: ring 0, every x86-64 processor has SSE2, and nobody has used it yet.
    unsafe {
        let (mut cr0, mut cr4): (u64, u64);
        asm!("mov {}, cr0", "mov {}, cr4", out(reg) cr0, out(reg) cr4, options(nomem, nostack, preserves_flags));
        cr0 = cr0 & !(EM | TS) | MP;
        cr4 |= OSFXSR | OSXMMEXCPT;
        asm!("mov cr0, {}", "mov cr4, {}", "ldmxcsr [{}]", in(reg) cr0, in(reg) cr4, in(reg) &plain,
            options(nostack, preserves_flags));
    }
}

fn cmos_read(register: u8) -> u8 {
    outb(0x70, register);
    inb(0x71)
}

/// The PC's clock with a battery, for the guest's clock board (`docs/clock-protocol.md`).
pub struct BatteryClock;

impl TimeSource for BatteryClock {
    fn now(&mut self) -> Option<u32> {
        clock::pc::now(cmos_read)?.to_amiga()
    }

    fn set(&mut self, time: u32) {
        let Some(date) = Date::for_a_computer(time) else {
            say!("clock: NOT set, as the Amiga's date is not from 2000 to 2077");
            return;
        };
        clock::pc::set(date, cmos_read, |register, value| {
            outb(0x70, register);
            outb(0x71, value);
        });
        say!("clock: set by the Amiga");
    }
}

/// For the guest too, which gets those of its own cards (`machine_core::pci_ecam`, "Port I/O").
pub const PORTS: HostPorts = HostPorts {
    // SAFETY, of both: port instructions touch no memory of ours. Not `nomem`, as a write may
    // start a transfer from memory that was written just before.
    read: |port, width| unsafe {
        let value: u32;
        match width {
            AccessWidth::W8 => {
                let v: u8;
                asm!("in al, dx", out("al") v, in("dx") port, options(nostack, preserves_flags));
                value = v.into();
            }
            AccessWidth::W16 => {
                let v: u16;
                asm!("in ax, dx", out("ax") v, in("dx") port, options(nostack, preserves_flags));
                value = v.into();
            }
            AccessWidth::W32 => {
                asm!("in eax, dx", out("eax") value, in("dx") port, options(nostack, preserves_flags));
            }
        }
        value
    },
    write: |port, width, value| unsafe {
        match width {
            AccessWidth::W8 => {
                asm!("out dx, al", in("dx") port, in("al") value as u8, options(nostack, preserves_flags));
            }
            AccessWidth::W16 => {
                asm!("out dx, ax", in("dx") port, in("ax") value as u16, options(nostack, preserves_flags));
            }
            AccessWidth::W32 => {
                asm!("out dx, eax", in("dx") port, in("eax") value, options(nostack, preserves_flags));
            }
        }
    },
};

/// COM1.
const COM1: u16 = 0x3F8;

/// 115200 baud, 8 bits, no parity.
pub fn set_up_serial() {
    // No interrupts; the divisor, 1; 8 bits, no parity, one stop bit; the FIFO; DTR and RTS.
    for (register, value) in [(1, 0), (3, 0x80), (0, 1), (1, 0), (3, 3), (2, 7), (4, 3)] {
        outb(COM1 + register, value);
    }
}

pub fn serial(byte: u8) {
    // A PC without one reads all ones, which is "ready". One that never gets ready must not
    // stop the machine.
    for _ in 0..100_000 {
        if inb(COM1 + 5) & 0x20 != 0 {
            break;
        }
    }
    outb(COM1, byte);
}

/// The serial port alone, for what would soon be all there is in the log.
pub struct Serial;

impl fmt::Write for Serial {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            if byte == b'\n' {
                serial(b'\r');
            }
            serial(byte);
        }
        Ok(())
    }
}

/// One line for the log.
#[macro_export]
macro_rules! say {
    ($($what:tt)*) => {{
        use core::fmt::Write;
        let _ = writeln!($crate::console::Log, $($what)*);
    }};
}

/// One that the user gets the time to read.
#[macro_export]
macro_rules! warn {
    ($($what:tt)*) => {{
        $crate::console::warn();
        $crate::say!($($what)*);
    }};
}

/// The processor's counter, measured against a clock of the PC's.
pub struct Clock {
    hz: u64,
    sleeper: Option<Sleeper>,
    /// Who else may end a wait: the second processor.
    other: Option<&'static Nap>,
}

impl Clock {
    /// `None` if neither the timer chip nor the battery clock runs.
    pub fn new() -> Option<Clock> {
        // No 64-bit processor is slower: less is a clock that does not keep time.
        let sane = |hz: &u64| *hz > 100_000_000;
        let hz = Self::by_timer().filter(sane).or_else(|| {
            say!("the PC's timer chip does not run: measuring by its battery clock");
            Self::by_battery_clock().filter(sane)
        })?;
        Some(Clock {
            hz,
            sleeper: None,
            other: None,
        })
    }

    /// Halt the processor when there is nothing to do. After `irq::messages`.
    pub fn rest(&mut self) {
        match Sleeper::new(Self::now, self.hz) {
            Ok((sleeper, late)) => {
                say!("idle halts the processor (wakes {late} us late)");
                self.sleeper = Some(sleeper);
            }
            Err(why) => say!("idle spins, as {why}"),
        }
    }

    /// The second processor ends a wait too, from now on.
    pub fn listen(&mut self, other: &'static Nap) {
        self.other = Some(other);
    }

    /// Whether `done` came true. Each look is at a port, which takes about a microsecond on a
    /// real PC.
    fn wait(looks: u32, done: impl Fn() -> bool) -> bool {
        (0..looks).any(|_| done())
    }

    /// By 50 ms of the timer chip, which some newer PCs have switched off.
    fn by_timer() -> Option<u64> {
        const CHIP_HZ: u64 = 1_193_182;
        const TICKS: u16 = 59_659;
        const GATE: u16 = 0x61;
        // Counter 2 once down from TICKS, with the speaker off. Bit 5 tells when it is over.
        let gate = inb(GATE) & !3;
        let over = || inb(GATE) & 0x20 != 0;
        outb(GATE, gate);
        outb(0x43, 0xB0);
        let [low, high] = TICKS.to_le_bytes();
        outb(0x42, low);
        outb(0x42, high);
        if over() {
            return None;
        }
        let start = Self::now();
        outb(GATE, gate | 1);
        let came = Self::wait(1_000_000, over);
        let took = Self::now() - start;
        outb(GATE, gate);
        came.then_some(took * CHIP_HZ / u64::from(TICKS))
    }

    /// By one second of the battery clock: from one change of its seconds to the next.
    fn by_battery_clock() -> Option<u64> {
        const LOOKS: u32 = 50_000_000;
        let read = cmos_read;
        // While it updates itself, for 2 ms, the seconds may read as anything.
        let updating = || read(0x0A) & 0x80 != 0;
        let change = || {
            if !Self::wait(1_000_000, || !updating()) {
                return None;
            }
            let old = read(0);
            Self::wait(LOOKS, || !updating() && read(0) != old).then(Self::now)
        };
        let start = change()?;
        Some(change()? - start)
    }
}

impl Host for Clock {
    fn now() -> u64 {
        // SAFETY: no preconditions.
        unsafe { _rdtsc() }
    }

    fn hz(&self) -> u64 {
        self.hz
    }

    fn wait_until(&mut self, deadline: u64) {
        if let Some(sleeper) = &self.sleeper {
            return sleeper.sleep(deadline, self.other);
        }
        irq::spin(Self::now, deadline, self.other);
    }
}
