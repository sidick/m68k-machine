//! The PC's PS/2 controller, an 8042 or what stands in for one, for a guest that has a
//! driver of its own for it (`docs/ps2.md`).
//!
//! Its two ports are the guest's, as they are. Its two interrupts are not on PCI but on
//! inputs 1 and 12 of the PC's interrupt controller, where this project takes none. So
//! the host looks at the controller's status, which says that a byte waits and whose it is, and
//! reading that changes nothing. A byte that waits is an interrupt if the guest has turned on that
//! device's in the controller's own configuration byte, as on a PC. The host learns that from
//! the guest's writes, which all pass through here: asking the controller would put a byte
//! of its own among the devices'.

use crate::pci::AccessWidth;
use crate::pci_ecam::HostPorts;

pub const DATA: u16 = 0x60;
/// Read: the status. Written: a command.
pub const STATUS: u16 = 0x64;

mod status {
    pub const BYTE_WAITS: u8 = 1 << 0;
    /// The controller has not taken the last byte written yet.
    pub const BUSY: u8 = 1 << 1;
    /// The byte is the second device's, the mouse's.
    pub const SECOND: u8 = 1 << 5;
}

/// The configuration byte.
mod config {
    pub const FIRST_INTERRUPT: u8 = 1 << 0;
    pub const SECOND_INTERRUPT: u8 = 1 << 1;
}

const WRITE_CONFIG: u8 = 0x60;
const TURN_OFF_SECOND: u8 = 0xA7;
const TURN_OFF_FIRST: u8 = 0xAD;

/// Looks at the status while the controller is busy, or bytes come. One takes about 1 µs on a PC, and the
/// controller is done in much less than this.
const PATIENCE: u32 = 20_000;
/// More bytes than a controller and its devices keep.
const LEFT_OVER: u32 = 64;
/// [`I8042::interrupt`] looks at the status once in so many calls while no byte waits. They come
/// once in a raster line, 64 µs, and a byte takes about 1 ms on the wire.
const LOOK_EVERY: u32 = 4;

pub struct I8042 {
    ports: HostPorts,
    /// The interrupt bits of the configuration byte.
    interrupts: u8,
    /// The next byte for [`DATA`] is the configuration byte.
    config_next: bool,
    waits: bool,
    calls_until_look: u32,
}

impl I8042 {
    /// `None` if nothing answers there. Firmware must have let go of it.
    pub fn new(ports: HostPorts) -> Option<Self> {
        let mut new = Self {
            ports,
            interrupts: 0,
            config_next: false,
            waits: false,
            calls_until_look: 0,
        };
        new.quiet().then_some(new)
    }

    fn status(&self) -> u8 {
        (self.ports.read)(STATUS, AccessWidth::W8) as u8
    }

    /// Whether the controller takes another byte. Bytes that wait are read and forgotten: some
    /// controllers take none before that.
    fn ready(&self) -> bool {
        // All ones is what a port reads that nothing answers at.
        (0..PATIENCE).any(|_| {
            let now = self.status();
            if now != 0xFF && now & status::BYTE_WAITS != 0 {
                (self.ports.read)(DATA, AccessWidth::W8);
            }
            now != 0xFF && now & status::BUSY == 0
        })
    }

    /// Turn both devices off, which a driver turns on again, and forget what they sent.
    /// The configuration byte is left alone but for what that changes in it.
    pub fn quiet(&mut self) -> bool {
        (self.interrupts, self.config_next, self.waits) = (0, false, false);
        for command in [TURN_OFF_FIRST, TURN_OFF_SECOND] {
            if !self.ready() {
                return false;
            }
            (self.ports.write)(STATUS, AccessWidth::W8, command.into());
        }
        if !self.ready() {
            return false;
        }
        for _ in 0..LEFT_OVER {
            if self.status() & status::BYTE_WAITS == 0 {
                break;
            }
            (self.ports.read)(DATA, AccessWidth::W8);
        }
        true
    }

    /// Whether `port` is the guest's, for an access of `width`.
    pub fn takes(port: u16, width: AccessWidth) -> bool {
        matches!((port, width), (DATA | STATUS, AccessWidth::W8))
    }

    pub fn read(&mut self, port: u16) -> u32 {
        (self.ports.read)(port, AccessWidth::W8)
    }

    pub fn write(&mut self, port: u16, value: u32) {
        let value = value as u8;
        if port == STATUS {
            self.config_next = value == WRITE_CONFIG;
        } else if core::mem::take(&mut self.config_next) {
            self.interrupts = value & (config::FIRST_INTERRUPT | config::SECOND_INTERRUPT);
            self.calls_until_look = 0;
        }
        (self.ports.write)(port, AccessWidth::W8, value.into());
    }

    /// Whether a byte waits whose interrupt is on.
    pub fn interrupt(&mut self) -> bool {
        if self.interrupts == 0 {
            return false;
        }
        if self.calls_until_look > 0 {
            self.calls_until_look -= 1;
            return self.waits;
        }
        let now = self.status();
        let whose = if now & status::SECOND != 0 {
            config::SECOND_INTERRUPT
        } else {
            config::FIRST_INTERRUPT
        };
        self.waits = now != 0xFF && now & status::BYTE_WAITS != 0 && self.interrupts & whose != 0;
        self.calls_until_look = if self.waits { 0 } else { LOOK_EVERY - 1 };
        self.waits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    extern crate std;
    use std::cell::RefCell;
    use std::vec::Vec;

    #[derive(Default)]
    struct Chip {
        status: u8,
        written: Vec<(u16, u8)>,
        status_reads: u32,
        data_reads: u32,
    }

    std::thread_local! {
        static CHIP: RefCell<Chip> = RefCell::default();
    }

    const PORTS: HostPorts = HostPorts {
        read: |port, _| {
            CHIP.with_borrow_mut(|c| {
                if port == STATUS {
                    c.status_reads += 1;
                    return c.status.into();
                }
                c.data_reads += 1;
                if c.status != 0xFF && c.data_reads == 3 {
                    c.status &= !(status::BYTE_WAITS | status::BUSY);
                }
                0x1C
            })
        },
        write: |port, _, value| {
            CHIP.with_borrow_mut(|c| c.written.push((port, value as u8)));
        },
    };

    fn chip(status: u8) {
        CHIP.set(Chip {
            status,
            ..Chip::default()
        });
    }

    fn set_status(status: u8) {
        CHIP.with_borrow_mut(|c| c.status = status);
    }

    #[test]
    fn a_new_one_is_quiet_and_empty() {
        chip(status::BYTE_WAITS);
        assert!(I8042::new(PORTS).is_some());
        CHIP.with_borrow(|c| {
            assert_eq!(c.written, [(STATUS, 0xAD), (STATUS, 0xA7)]);
            assert_eq!(c.data_reads, 3, "until nothing waits");
        });
    }

    #[test]
    fn one_that_is_busy_until_it_is_empty_is_emptied_first() {
        chip(status::BYTE_WAITS | status::BUSY);
        assert!(I8042::new(PORTS).is_some());
        CHIP.with_borrow(|c| {
            assert_eq!(c.written, [(STATUS, 0xAD), (STATUS, 0xA7)]);
            assert_eq!(c.data_reads, 3);
        });
    }

    #[test]
    fn nothing_there_or_stuck_is_none_and_ends() {
        for status in [0xFF, status::BUSY] {
            chip(status);
            assert!(I8042::new(PORTS).is_none(), "{status:#x}");
            assert!(CHIP.with_borrow(|c| c.written.is_empty()));
        }
    }

    #[test]
    fn a_byte_interrupts_only_if_its_device_may() {
        chip(0);
        let mut c = I8042::new(PORTS).unwrap();
        let looks = |c: &mut I8042| (0..LOOK_EVERY).any(|_| c.interrupt());
        set_status(status::BYTE_WAITS);
        assert!(!looks(&mut c), "none is on yet");
        // A byte for a device, equal to a configuration byte, turns on nothing.
        c.write(DATA, 3);
        assert!(!looks(&mut c));
        // The keyboard's.
        c.write(STATUS, 0x60);
        c.write(DATA, 0x41);
        assert!(looks(&mut c));
        set_status(status::BYTE_WAITS | status::SECOND);
        assert!(!looks(&mut c), "that is the mouse's");
        c.write(STATUS, 0x60);
        c.write(DATA, 0x42);
        assert!(looks(&mut c));
        // It falls as soon as the byte is read.
        set_status(0);
        assert!(!c.interrupt());
        // Another command in between: what follows is not the configuration.
        c.write(STATUS, 0x60);
        c.write(STATUS, 0xD4);
        c.write(DATA, 0);
        set_status(status::BYTE_WAITS | status::SECOND);
        assert!(looks(&mut c));
        // Gone, or reset.
        set_status(0xFF);
        assert!(!c.interrupt());
        set_status(status::BYTE_WAITS | status::SECOND);
        c.quiet();
        set_status(status::BYTE_WAITS | status::SECOND);
        assert!(!looks(&mut c));
    }

    #[test]
    fn the_status_is_not_read_on_every_call() {
        chip(0);
        let mut c = I8042::new(PORTS).unwrap();
        let before = CHIP.with_borrow(|c| c.status_reads);
        (0..100).for_each(|_| assert!(!c.interrupt()));
        assert_eq!(CHIP.with_borrow(|c| c.status_reads), before, "off: never");
        c.write(STATUS, 0x60);
        c.write(DATA, 3);
        (0..100).for_each(|_| assert!(!c.interrupt()));
        assert_eq!(CHIP.with_borrow(|c| c.status_reads), before + 25);
    }
}
