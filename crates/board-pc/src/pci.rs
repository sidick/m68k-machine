//! The PC's PCI bus for the guest: all of it but the card that has the screen.
//!
//! The other half of what `board-qemu-q35` does here is taking cards from firmware's drivers.
//! There are none: the boot loader has ended them.

use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};

use machine_core::acpi::{find_ecam, EcamRegion, PhysRead};
use machine_core::i8042::I8042;
use machine_core::pci::{AccessWidth, Bdf};
use machine_core::pci_ecam::{find_room, EcamBackend, HostLines, MemWindow, Mmio};

use crate::limine::{self, Region};
use crate::memory::LOW;
use crate::{irq, pc, say, warn};

pub type Host = EcamBackend<Direct>;

/// Physical memory below 4 GiB, which is mapped to itself (`memory::map_low_4g`). And from
/// [`BY_PORTS`] on, where nothing is, config space as PCs have had it before PCI Express, by
/// two ports, laid out as PCI Express has it in memory: so the backend need not know.
pub struct Direct;

const BY_PORTS: u64 = 1 << 40;

/// Point the ports at the register that `addr` stands for, and give the port that has it.
/// `None` for registers that only PCI Express has.
fn config_port(addr: u64) -> Option<u16> {
    let at = (addr - BY_PORTS) as u32;
    let register = at & 0xFFF;
    if register >= 0x100 {
        return None;
    }
    let function = (at >> 12) << 8;
    (pc::PORTS.write)(
        0xCF8,
        AccessWidth::W32,
        1 << 31 | function | register & 0xFC,
    );
    Some(0xCFC + (register & 3) as u16)
}

/// Config space by ports, if this PC has that: the address port then keeps what it is given.
fn by_ports() -> Option<EcamRegion> {
    config_port(BY_PORTS)?;
    ((pc::PORTS.read)(0xCF8, AccessWidth::W32) == 1 << 31).then_some(EcamRegion {
        base: BY_PORTS,
        segment: 0,
        start_bus: 0,
        end_bus: 0xFF,
    })
}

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
        if addr >= BY_PORTS {
            return config_port(addr).map_or(0, |port| (pc::PORTS.read)(port, width));
        }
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
        if addr >= BY_PORTS {
            if let Some(port) = config_port(addr) {
                (pc::PORTS.write)(port, width, value);
            }
            return;
        }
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

/// Move what firmware put above 4 GiB into `window`, where the guest can have it: the calls of
/// `pcie.library` have 32 bits for an address (`docs/pcie-library.md` section 7.2). Only on bus 0:
/// behind a bridge there is room only for what the bridge passes on. What is `kept` for the
/// host stays, as the picture is there.
fn lower_bars(host: &mut Host, window: MemWindow, kept: &[Bdf]) {
    let mut taken = Vec::new();
    let mut high = Vec::new();
    for b in functions(host) {
        let header = host.host_config_read(b, 0x0E, AccessWidth::W8) & 0x7F;
        if header == 1 {
            taken.extend(passed_on(host, b));
        }
        if host.host_config_read(b, 0x0B, AccessWidth::W8) == 6 && header == 0 {
            continue; // the PC's own, such as the way to memory: not to be touched
        }
        // A ROM that was left on answers too. Nobody needs it now.
        let rom = if header == 1 { 0x38 } else { 0x30 };
        let was = host.host_config_read(b, rom, AccessWidth::W32);
        if was & 1 != 0 {
            let at = config_address(host, b) + u64::from(rom);
            Direct.write(at, AccessWidth::W32, was & !1);
        }
        for (bar, base) in memory_bars(host, b) {
            let len = size_of(host, b, bar);
            if base < LOW {
                taken.push(MemWindow { base, len });
            } else if b.bus == 0 && !kept.contains(&b) {
                high.push((b, bar, base, len));
            }
        }
    }
    // Among the cards that firmware put there, where the PC certainly has PCI. Of a gap in
    // the memory map alone that is only likely.
    let end = window.base + window.len;
    let inside = taken.iter().map(|t| t.base);
    let base = inside
        .filter(|at| (window.base..end).contains(at))
        .min()
        .unwrap_or(window.base);
    let room = MemWindow {
        base,
        len: end - base,
    };
    for (b, bar, from, size) in high {
        let to = find_room(room, &taken, size);
        match to.filter(|to| host.move_bar(b, bar, *to as u32)) {
            Some(base) => {
                say!(
                    "PCI: {:02x}:{:02x}.{}: {size:#x} bytes moved from {from:#x} to {base:#x}",
                    b.bus,
                    b.device,
                    b.function
                );
                taken.push(MemWindow { base, len: size });
            }
            None => say!(
                "PCI: {:02x}:{:02x}.{}: {size:#x} bytes at {from:#x} could NOT be moved",
                b.bus,
                b.device,
                b.function
            ),
        }
    }
    for b in functions(host).into_iter().filter(|b| !kept.contains(b)) {
        for (_, at) in memory_bars(host, b) {
            if !(window.base..end).contains(&at) {
                say!(
                    "PCI: {:02x}:{:02x}.{}: its memory at {at:#x} is OUT OF THE GUEST'S REACH",
                    b.bus,
                    b.device,
                    b.function
                );
            }
        }
    }
}

/// What a bridge passes on, below 4 GiB: memory, and memory that may be read ahead. Also if it
/// is off, as `open_bridges` turns it on.
fn passed_on(host: &mut Host, bridge: Bdf) -> Vec<MemWindow> {
    let mut out = Vec::new();
    for offset in [0x20, 0x24] {
        let range = host.host_config_read(bridge, offset, AccessWidth::W32);
        let base = u64::from(range & 0xFFF0) << 16;
        let end = u64::from(range & 0xFFF0_0000) + (1 << 20);
        let high = offset == 0x24
            && range & 0xF == 1
            && host.host_config_read(bridge, 0x28, AccessWidth::W32) != 0;
        // One that starts past its end is none, and one at 0 was never set.
        if base != 0 && base < end && !high {
            out.push(MemWindow {
                base,
                len: end - base,
            });
        }
    }
    out
}

/// The guest can have one range of addresses for its cards: the gap that most of them are in,
/// or the largest if firmware put none below 4 GiB.
/// Not all gaps as one, as the config space may lie between two, and with it the way to
/// the card that the host keeps.
fn window(host: &mut Host, gaps: &[MemWindow], kept: &[Bdf]) -> Option<MemWindow> {
    let mut bars = Vec::new();
    for b in functions(host).into_iter().filter(|b| !kept.contains(b)) {
        bars.extend(memory_bars(host, b).into_iter().map(|(_, at)| at));
    }
    let count = |w: &MemWindow| {
        let within = |at: &&u64| (w.base..w.base + w.len).contains(at);
        bars.iter().filter(within).count()
    };
    let best = *gaps.iter().max_by_key(|w| (count(w), w.len))?;
    let last = best.base + best.len - 1;
    say!("PCI: cards have {:#x} to {last:#x}", best.base);
    Some(best)
}

/// The bus for the guest. The error says why there is none. `old_cards` takes every card for one
/// older than PCI 2.3. `keep_disks` hides the controllers of internal disks from it.
pub fn guest_bus(
    messages: irq::Messages,
    old_cards: bool,
    keep_disks: bool,
) -> Result<Host, &'static str> {
    let in_memory = limine::rsdp()
        .and_then(|rsdp| find_ecam(&Direct, rsdp))
        .filter(|r| r.base.checked_add(r.len()).is_some_and(|end| end <= LOW));
    let region = match in_memory {
        Some(region) => region,
        None => {
            say!("PCI: no config space in memory below 4 GiB: by ports, as before PCI Express");
            by_ports().ok_or("there is no PCI")?
        }
    };
    let config = MemWindow {
        base: region.base,
        len: region.len(),
    };
    let mut all = EcamBackend::new(Direct, region, &[]);
    all.confine_guest_below(0);
    let kept = display(&mut all);
    let window =
        window(&mut all, &gaps(config), &kept).ok_or("there is no room for cards below 4 GiB")?;
    lower_bars(&mut all, window, &kept);
    let mut host = EcamBackend::new(Direct, region, &[window]);
    if host.functions_truncated() {
        return Err("it does not fit the backend's tables");
    }
    host.confine_guest_below(0);
    for b in kept {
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
    if keep_disks {
        keep_disks_from(&mut host)?;
    }
    host.open_bridges(|b, behind, _| {
        say!(
            "PCI: {:02x}:{:02x}.{}: bus {behind:02x} is behind it",
            b.bus,
            b.device,
            b.function
        );
    });
    let lines = board_cpu::pic::lines();
    let old_cards = match &lines {
        Err(why) if old_cards => {
            warn!("PCI: interrupts = lines is NOT done, as {why}");
            false
        }
        _ => old_cards,
    };
    match messages {
        // Cards that old have none.
        Ok(_) if old_cards => say!("PCI: no MSI or MSI-X, as every card is to be an old one"),
        Ok((target, take)) => {
            host.set_messages(target, take);
            say!("PCI: cards may send MSI and MSI-X");
        }
        Err(why) => say!("PCI: no MSI or MSI-X, as {why}"),
    }
    watch_lines(&mut host, lines, old_cards);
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

/// `internal_disks = no`. The guest looks no further at a device without a function 0, so with that
/// one goes the whole device, and what is behind a bridge in it.
fn keep_disks_from(host: &mut Host) -> Result<(), &'static str> {
    let is_bridge =
        |host: &mut Host, b| host.host_config_read(b, 0x0E, AccessWidth::W8) & 0x7F != 0;
    let all = functions(host);
    let disks: Vec<Bdf> = (all.iter().copied())
        .filter(|&b| !is_bridge(host, b) && host.is_disk_controller(b))
        .collect();
    for &b in &all {
        let first = Bdf { function: 0, ..b };
        let disk = disks.contains(&b);
        if host.is_hidden(b) || !disk && !disks.contains(&first) {
            continue;
        }
        if is_bridge(host, b) {
            host.keep_buses_behind(b);
            continue;
        }
        quiet(host, b);
        if !host.hide(b) {
            return Err("a controller of internal disks could not be hidden");
        }
        say!(
            "PCI: {:02x}:{:02x}.{}: {}, so hidden (internal_disks = no)",
            b.bus,
            b.device,
            b.function,
            if disk {
                "has internal disks"
            } else {
                "is beside a controller of internal disks"
            }
        );
    }
    Ok(())
}

/// Stop a function that nobody drives from now on: what the BIOS left on may hold up an interrupt
/// line that a card of the guest's has too.
fn quiet(host: &Host, b: Bdf) {
    const COMMAND: u64 = 4;
    const BUS_MASTER: u32 = 1 << 2;
    const NO_INTX: u32 = 1 << 10;
    let at = config_address(host, b) + COMMAND;
    let was = Mmio::read(&mut Direct, at, AccessWidth::W16);
    Direct.write(at, AccessWidth::W16, was & !BUS_MASTER | NO_INTX);
}

/// Watch the PC's interrupt lines for cards older than PCI 2.3, which show in no other way.
fn watch_lines(host: &mut Host, lines: Result<HostLines, &'static str>, old_cards: bool) {
    let (lines, why) = match lines {
        Ok(lines) => (lines, "firmware names no usable line"),
        Err(why) => {
            let none = HostLines {
                levels: || 0,
                line_of: |_, _, _| None,
            };
            (none, why)
        }
    };
    host.set_lines(
        lines,
        |_| old_cards,
        |b, line| match line {
            Some(line) => say!(
                "PCI: {:02x}:{:02x}.{}: an older card, its interrupts come by line {line}",
                b.bus,
                b.device,
                b.function
            ),
            None => warn!(
                "PCI: {:02x}:{:02x}.{}: an older card, and its interrupts are LOST, as {why}",
                b.bus, b.device, b.function
            ),
        },
    );
}

/// List the functions, and find the one that the screen is on.
fn display(host: &mut Host) -> Vec<Bdf> {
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
    displays.retain(|d| d.1 == closest);
    displays.into_iter().map(|d| d.0).collect()
}
