//! The levels of the PC's own interrupt lines, for PCI cards older than PCI 2.3
//! ([`machine_core::pci_ecam::HostLines`]).
//!
//! Such a card pulls its line and nothing in its config space says so. A PC brings the
//! lines of its PCI slots to two places: the I/O APIC, where which card is on which input
//! is told only by a program in ACPI's tables, and the old pair of 8259 interrupt
//! controllers, where firmware has chosen the input and written it to each function's
//! `Interrupt Line` register. The 8259 also tells whether an input is up while that input is
//! masked. So this board leaves all inputs masked, takes no interrupt and needs no
//! table: it looks, as it does at the newer cards' config space.
//!
//! An input tells its level only if it is set to be level-triggered (the ELCR, a chipset
//! register beside each 8259). Firmware that does without the 8259 leaves them all
//! edge-triggered, and [`lines`] sets those that PCI functions are on. What an input
//! caught before that stays until the controller is set up afresh, which is done if nobody
//! uses it, that is if every input is masked.

/// The error says why older cards' interrupts cannot be seen.
#[cfg(not(target_arch = "x86_64"))]
pub fn lines() -> Result<machine_core::pci_ecam::HostLines, &'static str> {
    Err("this board cannot see interrupt lines on ARM yet")
}

#[cfg(target_arch = "x86_64")]
pub use x86::lines;

#[cfg(target_arch = "x86_64")]
mod x86 {
    use core::arch::asm;

    use machine_core::pci::Bdf;
    use machine_core::pci_ecam::HostLines;

    /// The two controllers' command ports; the port after each has the masks. Inputs 0 to 7
    /// are the first one's.
    const COMMAND: [u16; 2] = [0x20, 0xA0];
    const TRIGGER: [u16; 2] = [0x4D0, 0x4D1];
    /// Inputs that no PCI function can be on: the timer, the keyboard, the second controller,
    /// the clock and the FPU. The ELCR has no bits for them, and reads 0 there.
    const NEVER_PCI: u16 = 1 << 0 | 1 << 1 | 1 << 2 | 1 << 8 | 1 << 13;

    /// Read the inputs, rather than what is being served, at the command port.
    const READ_INPUTS: u8 = 0x0A;
    /// Set up afresh, in four steps, the first at the command port.
    const SET_UP: u8 = 0x11;
    /// Where interrupts would go, were any let through: where EDK2 puts them.
    const VECTORS: [u8; 2] = [0x68, 0x70];
    /// The second controller is on the first one's input 2.
    const CASCADE: [u8; 2] = [1 << 2, 2];
    const MODE_8086: u8 = 1;

    fn read(port: u16) -> u8 {
        let value;
        // SAFETY: only for the ports above, which are the same on every PC. Reading them
        // changes nothing.
        unsafe { asm!("in al, dx", in("dx") port, out("al") value, options(nostack)) };
        value
    }

    fn write(port: u16, value: u8) {
        // SAFETY: as above. What each write does is said where it is made.
        unsafe { asm!("out dx, al", in("dx") port, in("al") value, options(nostack)) };
    }

    fn both(read: impl Fn(usize) -> u8) -> u16 {
        u16::from_le_bytes([read(0), read(1)])
    }

    fn masked() -> u16 {
        both(|n| read(COMMAND[n] + 1))
    }

    fn level_triggered() -> u16 {
        both(|n| read(TRIGGER[n]))
    }

    fn levels() -> u32 {
        u32::from(both(|n| {
            write(COMMAND[n], READ_INPUTS);
            read(COMMAND[n])
        }))
    }

    /// Forget what the inputs caught so far. Setting up unmasks them all for a moment.
    /// `false` if nothing answers.
    fn set_up() -> bool {
        let flags: u64;
        // SAFETY: the processor's interrupts are off until the end of this function, which
        // is short, and then as they were.
        unsafe { asm!("pushfq", "pop {}", "cli", out(reg) flags) };
        for (n, command) in COMMAND.into_iter().enumerate() {
            write(command, SET_UP);
            for step in [VECTORS[n], CASCADE[n], MODE_8086] {
                write(command + 1, step);
            }
        }
        // Masks of two kinds, as ports with nothing behind them always read the same.
        let answers = [0xA5, 0xFF].into_iter().all(|mask| {
            COMMAND.iter().for_each(|command| write(command + 1, mask));
            masked() == u16::from_le_bytes([mask; 2])
        });
        // SAFETY: the flags from above.
        unsafe { asm!("push {}", "popfq", in(reg) flags) };
        answers
    }

    fn line_of(_: Bdf, _: u8, register: u8) -> Option<u8> {
        let bit = 1u16.checked_shl(register.into())?;
        if bit & NEVER_PCI != 0 {
            return None;
        }
        if level_triggered() & bit == 0 {
            if masked() & bit == 0 {
                return None; // somebody uses it, for something that is not PCI
            }
            let n = usize::from(register / 8);
            write(TRIGGER[n], read(TRIGGER[n]) | 1 << (register % 8));
        }
        (level_triggered() & bit != 0).then_some(register)
    }

    pub fn lines() -> Result<HostLines, &'static str> {
        // All ones is what a port reads that nothing answers at.
        if level_triggered() & NEVER_PCI != 0 {
            return Err("this PC has no 8259 interrupt controller");
        }
        if masked() == 0xFFFF && !set_up() {
            return Err("the 8259 interrupt controller does not answer");
        }
        Ok(HostLines { levels, line_of })
    }
}
