//! A PC processor's own interrupt controller, its local APIC, as far as the boards use it.
//!
//! Each processor has one and reaches it at the same address, or by the same MSRs (x2APIC), so an [`Apic`] is always that of the
//! processor that uses it.

use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};

const MSR_BASE: u32 = 0x1B;
const BASE_X2: u64 = 1 << 10;
const BASE_ON: u64 = 1 << 11;
const BASE_ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;
/// Register `r` is MSR `MSR_X2 + r / 16`.
const MSR_X2: u32 = 0x800;

const ID: u32 = 0x20;
const EOI: u32 = 0xB0;
const SPURIOUS: u32 = 0xF0;
const SPURIOUS_ON: u32 = 1 << 8;
const COMMAND: u32 = 0x300;
/// Only without x2APIC, where it is the upper half of the same MSR.
const COMMAND_TO: u32 = 0x310;
const COMMAND_BUSY: u32 = 1 << 12;
const ASSERT: u32 = 1 << 14;
const TO_ITSELF: u32 = 1 << 18;
const TIMER: u32 = 0x320;
const MASKED: u32 = 1 << 16;
const TIMER_START: u32 = 0x380;
const TIMER_LEFT: u32 = 0x390;
const TIMER_DIVIDE: u32 = 0x3E0;
const BY_1: u32 = 0b1011;

fn read_msr(msr: u32) -> u64 {
    let (low, high): (u32, u32);
    // SAFETY: only for the MSRs above, which every x86-64 processor has (those of the
    // x2APIC once it is on).
    unsafe {
        asm!("rdmsr", in("ecx") msr, out("eax") low, out("edx") high,
            options(nomem, nostack, preserves_flags));
    }
    u64::from(high) << 32 | u64::from(low)
}

fn write_msr(msr: u32, value: u64) {
    // SAFETY: as in `read_msr`. Not `nomem`: what was stored before must stay before, for which these MSRs need the barriers.
    unsafe {
        asm!("mfence", "lfence", "wrmsr", in("ecx") msr, in("eax") value as u32, in("edx") (value >> 32) as u32,
            options(nostack, preserves_flags));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Apic {
    /// Where its registers are, or 0 if they are MSRs.
    registers: u64,
}

impl Apic {
    /// That of the processor that this runs on. `None` if it is off.
    ///
    /// # Safety
    ///
    /// This is the processor's most privileged mode, and physical addresses are mapped to themselves.
    pub unsafe fn find() -> Option<Self> {
        let base = read_msr(MSR_BASE);
        let registers = if base & BASE_X2 != 0 {
            0
        } else {
            base & BASE_ADDRESS
        };
        (base & BASE_ON != 0).then_some(Apic { registers })
    }

    /// For a static: [`Self::from_raw`] makes the same of it.
    pub fn raw(self) -> u64 {
        self.registers
    }

    /// # Safety
    ///
    /// `raw` is from an [`Apic`] of a processor in the same mode.
    pub unsafe fn from_raw(raw: u64) -> Self {
        Apic { registers: raw }
    }

    pub fn is_x2(self) -> bool {
        self.registers == 0
    }

    fn read(self, register: u32) -> u32 {
        match self.registers {
            0 => read_msr(MSR_X2 + register / 16) as u32,
            // SAFETY: the APIC's own registers, at the address it gives, which is mapped.
            base => unsafe { read_volatile((base + u64::from(register)) as *const u32) },
        }
    }

    fn write(self, register: u32, value: u32) {
        match self.registers {
            0 => write_msr(MSR_X2 + register / 16, value.into()),
            // SAFETY: as in `read`.
            base => unsafe { write_volatile((base + u64::from(register)) as *mut u32, value) },
        }
    }

    /// The processor's number, by which others send it interrupts.
    pub fn id(self) -> u32 {
        let id = self.read(ID);
        if self.is_x2() {
            id
        } else {
            id >> 24
        }
    }

    /// The vector of interrupts that are gone when they are looked at, or `None` if the APIC takes none at all.
    pub fn spurious(self) -> Option<u32> {
        let spurious = self.read(SPURIOUS);
        (spurious & SPURIOUS_ON != 0).then_some(spurious & 0xFF)
    }

    /// Takes interrupts from now on.
    pub fn turn_on(self, spurious: u8) {
        self.write(SPURIOUS, SPURIOUS_ON | u32::from(spurious));
    }

    /// The interrupt is done with.
    #[inline]
    pub fn done(self) {
        self.write(EOI, 0);
    }

    /// Whether an interrupt is still on its way to another processor.
    pub fn is_sending(self) -> bool {
        !self.is_x2() && self.read(COMMAND) & COMMAND_BUSY != 0
    }

    /// Interrupts the processor that it is of.
    pub fn send_to_itself(self, vector: u8) {
        self.write(COMMAND, TO_ITSELF | ASSERT | u32::from(vector));
    }

    /// Interrupts the processor with that number.
    pub fn send(self, id: u32, vector: u8) {
        let command = ASSERT | u32::from(vector);
        if self.is_x2() {
            write_msr(
                MSR_X2 + COMMAND / 16,
                u64::from(id) << 32 | u64::from(command),
            );
            return;
        }
        let flags: u64;
        // SAFETY: an interrupt handler may send something too, and this takes two writes. Interrupts are as they were after it.
        unsafe { asm!("pushfq", "pop {}", "cli", out(reg) flags) };
        while self.is_sending() {
            core::hint::spin_loop();
        }
        self.write(COMMAND_TO, id << 24);
        self.write(COMMAND, command);
        // SAFETY: as above.
        unsafe { asm!("push {}", "popfq", in(reg) flags) };
    }

    /// The timer's interrupt, once each time that it is started, or `None` for none.
    pub fn set_timer(self, vector: Option<u8>) {
        self.write(TIMER_DIVIDE, BY_1);
        self.write(TIMER, vector.map_or(MASKED, u32::from));
    }

    /// The timer's interrupt comes after so many of its ticks, and with 0 it does not.
    pub fn start_timer(self, ticks: u32) {
        self.write(TIMER_START, ticks);
    }

    /// How many ticks are left.
    pub fn timer_left(self) -> u32 {
        self.read(TIMER_LEFT)
    }
}
