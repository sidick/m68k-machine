//! The PC's PCI bus for the guest: all of it but the card that has the screen.
//!
//! The other half of what `board-qemu-q35` does here is taking cards from firmware's drivers.
//! There are none: the boot loader has ended them.

use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};

use machine_core::acpi::{find_ecam, PhysRead};
use machine_core::i8042::I8042;
use machine_core::pci::{AccessWidth, Bdf};
use machine_core::pci_ecam::{find_room, EcamBackend, MemWindow, Mmio};

use crate::limine::{self, Region};
use crate::memory::LOW;
use crate::{pc, say};

pub type Host = EcamBackend<Direct>;

/// Physical memory below 4 GiB, which is mapped to itself (`memory::map_low_4g`).
pub struct Direct;

impl PhysRead for Direct {
    fn read(&self, addr: u64, buf: &mut [u8]) -> bool {
        if addr == 0
            || addr
                .checked_add(buf.len() as u64)
                .is_none_or(|end| end > LOW)
        {
            return false;
        }
        for (at, byte) in (addr..).zip(buf) {
            // SAFETY: mapped, and what ACPI's tables give as such tables.
            *byte = unsafe { read_volatile(at as *const u8) };
        }
        true
    }
}

impl Mmio for Direct {
    fn read(&mut self, addr: u64, width: AccessWidth) -> u32 {
        // SAFETY, here and below: aligned, and in the config window or one of `windows`, by the
        // backend's contract. Both are below 4 GiB, and so mapped.
        unsafe {
            match width {
                AccessWidth::W8 => read_volatile(addr as *const u8).into(),
                AccessWidth::W16 => read_volatile(addr as *const u16).into(),
                AccessWidth::W32 => read_volatile(addr as *const u32),
            }
        }
    }

    fn write(&mut self, addr: u64, width: AccessWidth, value: u32) {
        unsafe {
            match width {
                AccessWidth::W8 => write_volatile(addr as *mut u8, value as u8),
                AccessWidth::W16 => write_volatile(addr as *mut u16, value as u16),
                AccessWidth::W32 => write_volatile(addr as *mut u32, value),
            }
        }
    }
}

/// Where cards may be: what the memory map says nothing of, or only that the screen is there,
/// between the end of the low RAM and the PC's own devices (the I/O APIC, the first of them).
/// ACPI has the exact ranges, but only as a program (`_CRS`).
/// `config` counts as taken even if firmware's map forgets it.
fn gaps(config: MemWindow) -> Vec<MemWindow> {
    const DEVICES: u64 = 0xFEC0_0000;
    let map = limine::memory();
    let ram = map
        .iter()
        .filter(|r| r.kind == Region::USABLE && r.end() <= DEVICES);
    let mut from = ram.map(|r| r.end()).max().unwrap_or(DEVICES);
    let mut out = Vec::new();
    let mut gap = |from: u64, to: u64| {
        if from < to {
            out.push(MemWindow {
                base: from,
                len: to - from,
            });
        }
    };
    // In the order of their addresses, by the protocol.
    let taken = map.iter().filter(|r| r.kind != Region::FRAMEBUFFER);
    for r in taken.filter(|r| r.base < DEVICES) {
        gap(from, r.base);
        from = from.max(r.end());
    }
    gap(from, DEVICES);
    let end = config.base + config.len;
    out.into_iter()
        .flat_map(|w| {
            let (from, to) = (w.base, w.base + w.len);
            [(from, to.min(config.base)), (from.max(end), to)]
        })
        .filter(|(from, to)| from < to)
        .map(|(from, to)| MemWindow {
            base: from,
            len: to - from,
        })
        .collect()
}

fn functions(host: &mut Host) -> Vec<Bdf> {
    let mut out = Vec::new();
    for bus in host.guest_buses().collect::<Vec<u8>>() {
        for device in 0..32 {
            for function in 0..8 {
                let b = Bdf {
                    bus,
                    device,
                    function,
                };
                let there = host.host_config_read(b, 0, AccessWidth::W16) != 0xFFFF;
                if there {
                    out.push(b);
                }
                let more = there && host.host_config_read(b, 0x0E, AccessWidth::W8) & 0x80 != 0;
                if function == 0 && !more {
                    break;
                }
            }
        }
    }
    out
}

/// A function's memory BARs: their offsets in its config space, and where they are.
fn memory_bars(host: &mut Host, b: Bdf) -> Vec<(u16, u64)> {
    let bridge = host.host_config_read(b, 0x0E, AccessWidth::W8) & 0x7F != 0;
    let end = if bridge { 0x18 } else { 0x28 };
    let mut out = Vec::new();
    let mut bar = 0x10;
    while bar < end {
        let low = host.host_config_read(b, bar, AccessWidth::W32);
        let wide = low & 7 == 4;
        let mut base = u64::from(low & !0xF);
        if wide && bar + 4 < end {
            base |= u64::from(host.host_config_read(b, bar + 4, AccessWidth::W32)) << 32;
        }
        if low & 1 == 0 && base != 0 {
            out.push((bar, base));
        }
        bar += if wide { 8 } else { 4 };
    }
    out
}

/// How much a memory BAR takes: the bits of it that cannot be set. The function is out of
/// reach meanwhile, which only a board that nobody shares the bus with can do.
fn size_of(host: &mut Host, b: Bdf, bar: u16) -> u64 {
    const COMMAND: u16 = 4;
    const DECODE: u32 = 0b11;
    let at = config_address(host, b);
    let read = |offset: u16, width| Mmio::read(&mut Direct, at + u64::from(offset), width);
    let write = |offset: u16, width, value| Direct.write(at + u64::from(offset), width, value);
    let (w16, w32) = (AccessWidth::W16, AccessWidth::W32);

    let command = read(COMMAND, w16);
    write(COMMAND, w16, command & !DECODE);
    let old = read(bar, w32);
    write(bar, w32, u32::MAX);
    let mut mask = u64::from(read(bar, w32) & !0xF) | 0xFFFF_FFFF << 32;
    write(bar, w32, old);
    if old & 7 == 4 {
        let old = read(bar + 4, w32);
        write(bar + 4, w32, u32::MAX);
        mask = mask & 0xFFFF_FFFF | u64::from(read(bar + 4, w32)) << 32;
        write(bar + 4, w32, old);
    }
    write(COMMAND, w16, command);
    (!mask).wrapping_add(1)
}

fn config_address(host: &Host, b: Bdf) -> u64 {
    let region = host.region();
    let function = u64::from(b.device) << 3 | u64::from(b.function);
    region.base + (u64::from(b.bus - region.start_bus) << 20 | function << 12)
}

/// Move what firmware put above 4 GiB to where the calls of `pcie.library` can name it
/// (`docs/pcie-library.md` section 7.2), as `board-qemu-q35` does. Only on bus 0: behind a
/// bridge there is room only for what the bridge passes on.
fn lower_bars(host: &mut Host, gaps: &[MemWindow]) {
    let all = functions(host);
    let mut taken = Vec::new();
    let mut high = Vec::new();
    for &b in &all {
        let header = host.host_config_read(b, 0x0E, AccessWidth::W8) & 0x7F;
        if header == 1 {
            // What it passes on: memory, and memory that may be read ahead. A range that
            // starts past its end is none.
            for offset in [0x20, 0x24] {
                let range = host.host_config_read(b, offset, AccessWidth::W32);
                let base = u64::from(range & 0xFFF0) << 16;
                let end = u64::from(range & 0xFFF0_0000) + (1 << 20);
                let wide = offset == 0x24
                    && range & 0xF == 1
                    && host.host_config_read(b, 0x28, AccessWidth::W32) != 0;
                if base < end && !wide {
                    taken.push(MemWindow {
                        base,
                        len: end - base,
                    });
                }
            }
        }
        if host.host_config_read(b, 0x0B, AccessWidth::W8) == 6 && header == 0 {
            continue; // the PC's own, such as the way to memory: not to be touched
        }
        for (bar, base) in memory_bars(host, b) {
            let len = size_of(host, b, bar);
            if base < LOW {
                taken.push(MemWindow { base, len });
            } else if b.bus == 0 {
                high.push((b, bar, base, len));
            }
        }
    }
    // Among the cards that firmware put below: there the PC certainly has PCI. Of a gap in
    // the memory map alone that is only likely.
    let lowest = taken.iter().map(|t| t.base).min().unwrap_or(0);
    for (b, bar, from, size) in high {
        let room = gaps.iter().find_map(|w| {
            let base = w.base.max(lowest);
            let len = (w.base + w.len).checked_sub(base)?;
            find_room(MemWindow { base, len }, &taken, size)
        });
        let moved = room.filter(|to| host.move_bar(b, bar, *to as u32));
        if let Some(base) = moved {
            say!(
                "PCI: {:02x}:{:02x}.{}: {size:#x} bytes moved from {from:#x} to {base:#x}",
                b.bus,
                b.device,
                b.function
            );
            taken.push(MemWindow { base, len: size });
        }
    }
}

/// The guest can have one range of addresses for its cards: the gap that most of them are in.
/// Not all gaps as one, as the config space may lie between two, and with it the way to
/// the card that the host keeps.
fn window(host: &mut Host, gaps: &[MemWindow]) -> Option<MemWindow> {
    let within = |w: &MemWindow, at: u64| (w.base..w.base + w.len).contains(&at);
    let mut bars = Vec::new();
    for b in functions(host) {
        bars.extend(memory_bars(host, b).into_iter().map(|(_, at)| (b, at)));
    }
    let count = |w: &MemWindow| bars.iter().filter(|(_, at)| within(w, *at)).count();
    let best = *gaps.iter().max_by_key(|w| count(w))?;
    say!(
        "PCI: cards have {:#x} to {:#x}",
        best.base,
        best.base + best.len - 1
    );
    for (b, at) in bars.iter().filter(|(_, at)| !within(&best, *at)) {
        say!(
            "PCI: {:02x}:{:02x}.{}: its memory at {at:#x} is OUT OF THE GUEST'S REACH",
            b.bus,
            b.device,
            b.function
        );
    }
    Some(best)
}

/// The bus for the guest. The error says why there is none.
pub fn guest_bus() -> Result<Host, &'static str> {
    let rsdp = limine::rsdp().ok_or("there are no ACPI tables")?;
    let region = find_ecam(&Direct, rsdp).ok_or("ACPI names no PCI Express config space")?;
    if region
        .base
        .checked_add(region.len())
        .is_none_or(|end| end > LOW)
    {
        return Err("its config space is above 4 GiB");
    }
    let config = MemWindow {
        base: region.base,
        len: region.len(),
    };
    let mut all = EcamBackend::new(Direct, region, &[]);
    all.confine_guest_below(0);
    let gaps = gaps(config);
    lower_bars(&mut all, &gaps);
    let window = window(&mut all, &gaps).ok_or("there is no room for cards below 4 GiB")?;
    let mut host = EcamBackend::new(Direct, region, &[window]);
    if host.functions_truncated() {
        return Err("it does not fit the backend's tables");
    }
    host.confine_guest_below(0);
    hide_display(&mut host)?;
    host.open_bridges(|b, behind, _| {
        say!(
            "PCI: {:02x}:{:02x}.{}: bus {behind:02x} is behind it",
            b.bus,
            b.device,
            b.function
        );
    });
    host.set_ports(pc::PORTS, |_, _, _| ());
    match I8042::new(pc::PORTS) {
        Some(controller) => {
            host.set_i8042(controller);
            say!("PS/2: ports 0x60 and 0x64 are the guest's");
        }
        None => say!("PS/2: no controller answers at ports 0x60 and 0x64"),
    }
    Ok(host)
}

/// List the guest's functions, and keep the one from it that the screen is on.
fn hide_display(host: &mut Host) -> Result<(), &'static str> {
    let screen = limine::framebuffer()
        .zip(limine::direct_map())
        .and_then(|(f, direct)| (f.address as u64).checked_sub(direct));
    let mut displays: Vec<(Bdf, Option<u64>)> = Vec::new();
    for b in functions(host) {
        let id = host.host_config_read(b, 0, AccessWidth::W32);
        let class = host.host_config_read(b, 8, AccessWidth::W32) >> 8;
        say!(
            "PCI: {:02x}:{:02x}.{} {:04x}:{:04x} class {class:06x}",
            b.bus,
            b.device,
            b.function,
            id & 0xFFFF,
            id >> 16
        );
        if class >> 16 == 3 {
            let bars = memory_bars(host, b).into_iter().map(|(_, at)| at);
            displays.push((b, bars.filter(|&at| Some(at) <= screen).max()));
        }
    }
    // The one with memory that starts closest below the picture. If none has any, one of them
    // has it in a way that is not understood here, and the guest gets none.
    let closest = displays.iter().filter_map(|d| d.1).max();
    for (b, at) in displays {
        if at == closest {
            say!(
                "PCI: {:02x}:{:02x}.{}: the host keeps it, for the screen",
                b.bus,
                b.device,
                b.function
            );
            if !host.hide(b) {
                return Err("the card with the screen could not be hidden");
            }
        }
    }
    Ok(())
}
