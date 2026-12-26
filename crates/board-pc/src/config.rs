//! `M68K.CFG`: the settings of `board-qemu-q35`, as far as they make sense here.
//!
//! This board has no drivers of its own for disks, USB and PS/2, so those are always the
//! guest's. What asks for anything else is answered, and not passed over.

use alloc::vec::Vec;

use board_cpu::config::{flag, settings};

use crate::{limine, say, warn};

pub struct Config {
    /// `drivers = no`: leave `DRIVERS.ROM` alone.
    pub drivers: bool,
    /// `module = NAME`, once for each: drivers besides, or in place of the set's own.
    pub modules: Vec<&'static str>,
    /// `interrupts = lines`: take every card for one older than PCI 2.3.
    pub old_cards: bool,
    /// `fast_ram = board`: a Zorro board where Kickstart puts it, not at its own address.
    pub ram_board: bool,
}

impl Config {
    pub fn load() -> Config {
        let mut c = Config {
            drivers: true,
            modules: Vec::new(),
            old_cards: false,
            ram_board: false,
        };
        let Some(file) = limine::file("M68K.CFG") else {
            say!("M68K.CFG: not there, so all is as it comes");
            return c;
        };
        let Ok(text) = core::str::from_utf8(file) else {
            warn!("M68K.CFG: NOT used, as it is no text");
            return c;
        };
        for (key, value) in settings(text) {
            say!("M68K.CFG: {key} = {value}");
            let is = |word: &str| value.eq_ignore_ascii_case(word);
            match key {
                "drivers" if flag(value).is_some() => c.drivers = flag(value) == Some(true),
                "module" => c.modules.push(value),
                "interrupts" if is("lines") => c.old_cards = true,
                "interrupts" if is("best") => c.old_cards = false,
                "fast_ram" if is("board") => {
                    // Their drivers do not translate addresses (docs/pcie-library.md section 15).
                    warn!("    the Amiga cannot use USB or NVMe with this");
                    c.ram_board = true;
                }
                "fast_ram" if is("same") || is("same-address") => c.ram_board = false,
                // As it always is.
                "interactive" if flag(value) == Some(true) => {}
                "disk" | "usb" | "ps2" if is("guest") => {}
                "pci" if is("pcie") => {}
                "disk" | "usb" | "ps2" => {
                    warn!("    NOT done: this board can only give it to the Amiga ({key} = guest)");
                }
                // It has no ROM, which is where all of the guest's drivers start from.
                "pci" if is("prometheus") => {
                    warn!("    NOT done: the Amiga would have no driver for its disk");
                }
                "disk_from" => {
                    warn!("    NOT done: the Amiga chooses, by the partitions' boot priority");
                }
                "drivers" | "interrupts" | "fast_ram" | "interactive" | "pci" => {
                    warn!("    NOT understood, so left as it was");
                }
                _ => warn!("    NOT done: there is no such setting"),
            }
        }
        c
    }
}
