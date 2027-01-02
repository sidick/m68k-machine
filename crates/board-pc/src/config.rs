//! `M68K.CFG`: the settings of `board-qemu-q35`, as far as they make sense here.
//!
//! This board has no drivers of its own for disks, USB and PS/2, so those are always the
//! guest's. What asks for anything else is answered, and not passed over.

use alloc::vec::Vec;

use board_cpu::config::{flag, internal_disks, is_text, iso, settings, Jit, ISO};
use board_cpu::picture::Turn;

use crate::{limine, say, warn};

pub struct Config {
    /// `drivers = no`: leave `DRIVERS.ROM` alone.
    pub drivers: bool,
    /// `module = NAME`, once for each: drivers besides, or in place of the set's own.
    pub modules: Vec<&'static str>,
    /// `internal_disks = no`: the controllers of the disks inside the computer are not the guest's.
    pub keep_disks: bool,
    /// `interrupts = lines`: take every card for one older than PCI 2.3.
    pub old_cards: bool,
    /// `fast_ram = board`: a Zorro board where Kickstart puts it, not at its own address.
    pub ram_board: bool,
    /// `iso = NAME`, or `no`: the image of a CD.
    pub iso: Option<&'static str>,
    /// The last one named, also with `iso = no` after it: the Kickstart can still come from it.
    pub cd: &'static str,
    /// `rtgboard = no`: the guest does not get the graphics board.
    pub rtgboard: bool,
    /// `rotate = 90`, `180` or `270`: the picture is turned clockwise.
    pub rotate: Turn,
    /// `jit = on`, `off`, `auto` or `check`: native code for the guest's hot code.
    pub jit: Jit,
    /// `ppc = yes`: a PowerPC beside the 68k.
    pub ppc: bool,
    /// `ppc_thread = no`: it takes turns with the 68k, also if the PC has a second processor for it (docs/smp-plan.md).
    pub ppc_in_turns: bool,
}

impl Config {
    pub fn load() -> Config {
        let mut c = Config {
            drivers: true,
            modules: Vec::new(),
            keep_disks: false,
            old_cards: false,
            ram_board: false,
            iso: Some(ISO),
            cd: ISO,
            rtgboard: true,
            rotate: Turn::None,
            jit: Jit::default(),
            ppc: false,
            ppc_in_turns: false,
        };
        let Some(file) = limine::file("M68K.CFG") else {
            say!("M68K.CFG: not there, so all is as it comes");
            return c;
        };
        c.keep_disks = !internal_disks(file);
        if !is_text(file) {
            warn!("M68K.CFG: NOT used, as it is no plain text");
            if c.keep_disks {
                warn!("    the Amiga gets no internal disks");
            }
            return c;
        }
        // What the UEFI board does without such a line.
        let mut disk = "read-only";
        for (key, value) in settings(file) {
            say!("M68K.CFG: {key} = {value}");
            let is = |word: &str| value.eq_ignore_ascii_case(word);
            if key == "disk" {
                disk = value;
            }
            match key {
                "drivers" if flag(value).is_some() => c.drivers = flag(value) == Some(true),
                "module" => c.modules.push(value),
                "iso" => {
                    c.iso = iso(value);
                    c.cd = c.iso.unwrap_or(c.cd);
                }
                // Read above, by a rule of its own.
                "internal_disks" if flag(value).is_some() => {}
                "internal_disks" => warn!("    NOT understood, so taken for no"),
                "interrupts" if is("lines") => c.old_cards = true,
                "interrupts" if is("best") => c.old_cards = false,
                "fast_ram" if is("board") => c.ram_board = true,
                "fast_ram" if is("same") || is("same-address") => c.ram_board = false,
                "rtgboard" if flag(value).is_some() => c.rtgboard = flag(value) == Some(true),
                "rotate" if Turn::from_degrees(value).is_some() => {
                    c.rotate = Turn::from_degrees(value).unwrap_or_default();
                }
                "jit" if Jit::from_word(value).is_some() => {
                    c.jit = Jit::from_word(value).unwrap_or_default();
                }
                "ppc" if flag(value).is_some() => c.ppc = flag(value) == Some(true),
                "ppc_thread" if flag(value).is_some() => {
                    c.ppc_in_turns = flag(value) == Some(false);
                }
                // As it always is.
                "interactive" if flag(value) == Some(true) => {}
                "usb" | "ps2" if is("guest") => {}
                "pci" if is("pcie") => {}
                // One stick starts both boards, with one file. The UEFI board goes by the last line for
                // a disk, so that is the one to answer, below.
                "disk" => {}
                "disk_from" if is("own") || is("any") => {
                    say!("    only for a start from UEFI: the Amiga chooses, by the partitions' boot priority");
                }
                "usb" | "ps2" => {
                    warn!("    NOT done: this board can only give it to the Amiga ({key} = guest)");
                }
                // It has no ROM, which is where all of the guest's drivers start from.
                "pci" if is("prometheus") => {
                    warn!("    NOT done: the Amiga would have no driver for its disk");
                }
                "drivers" | "interrupts" | "fast_ram" | "interactive" | "pci" | "disk_from"
                | "rtgboard" | "rotate" | "jit" | "ppc" | "ppc_thread" => {
                    warn!("    NOT understood, so left as it was");
                }
                _ => warn!("    NOT done: there is no such setting"),
            }
        }
        if c.keep_disks {
            say!("M68K.CFG: the Amiga gets no internal disks");
        }
        if !disk.eq_ignore_ascii_case("guest") {
            let has = if c.keep_disks {
                "all disks on USB"
            } else {
                "ALL DISKS"
            };
            warn!("M68K.CFG: disk = {disk}: NOT done, the Amiga has {has} and can write to them");
        }
        c
    }
}
