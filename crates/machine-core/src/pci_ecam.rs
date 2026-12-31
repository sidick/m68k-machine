//! A [`PciBackend`] over a real ECAM window: the host's own PCIe bus,
//! reached by memory-mapped config cycles, instead of
//! [`crate::pci::VirtualPciBus`]'s simulated one.
//!
//! This is the "real-ECAM mapping" `pci.rs`'s module docs and
//! `docs/pcibridge-protocol.md` §2 have always described and deferred. It
//! is what lets whatever the host provides — QEMU's AHCI controller, a
//! VFIO-passed-through card, a real board's root complex — appear on the
//! guest's PCI bus through the unchanged `pcibridge`, with no guest-side
//! change (`docs/combined-roadmap.md` Phase 4).
//!
//! # Where the unsafe lives
//!
//! This module has none. Every access goes through the [`Mmio`] seam the
//! board layer implements (volatile loads and stores at physical
//! addresses, which is the one `unsafe` thing a board has to do); the
//! backend itself, and so everything unit-tested here, is safe, allocator-
//! free code over a fixed-capacity table.
//!
//! # Config cycles
//!
//! `pcibridge` hands the backend a `(bus, device, function, offset, width)`
//! and a *value*; ECAM on every little-endian host this project targets
//! returns exactly that, so there is no swapping. The ECAM address is
//! `base + ((bus - start_bus) << 20 | device << 15 | function << 12 |
//! offset)`. A bus outside the region's range, a device/function beyond
//! 31/7, a misaligned or out-of-range offset all fail closed (all-ones
//! read, discarded write) without touching the hardware: a guest that
//! names nonsense must never reach an arbitrary physical address, and an
//! absent function on a real bus answers all-ones by itself (master abort).
//!
//! # Memory-space access: a deliberately narrow door
//!
//! The `pcibridge` aperture lets the guest name any PCI memory address
//! (its `APERTURE_BASE` is a plain 32-bit register). Against a simulated
//! bus that is harmless; against a real one a loose backend would hand the
//! guest a window onto host RAM, the local APIC, flash — every physical
//! address. So [`EcamBackend::mem_read`]/[`EcamBackend::mem_write`] reach
//! hardware **only inside an allow-list of windows the board supplies**
//! (the host bridge's firmware-assigned MMIO ranges). Anything else reads
//! all-ones and discards writes, exactly like an access nothing claims. The
//! access must also be naturally aligned and lie wholly inside one window.
//!
//! # Port I/O: a narrower door still
//!
//! On a PC the I/O space is not PCI's alone: the interrupt controllers, the chipset's
//! power management, the port that resets the machine and another way into config space
//! are all there. So the root bridge's ranges are no measure for it. After
//! [`EcamBackend::set_ports`] the guest reaches the ports of its own functions' I/O BARs,
//! where firmware put them, and no others. They are looked up once: a guest that moves such
//! a BAR loses it, and gains nothing. None is below [`LOWEST_PORT`]. How a port is
//! reached is the board's to say ([`HostPorts`]): a PC has instructions for it, other hosts
//! a stretch of memory.
//!
//! The one exception is the PS/2 controller, which a board may give to the guest
//! ([`EcamBackend::set_i8042`]): two single ports, and only those.
//!
//! # What a guest may write
//!
//! Config *writes* to a bridge (base class `0x06`, or a type-1/2 header), or
//! to a function that does not answer, are refused and counted
//! ([`EcamBackend::refused_bridge_writes`] and
//! [`EcamBackend::refused_absent_writes`]): a guest that can rewrite the
//! host bridge or the LPC/ISA bridge can move the ECAM window, change memory
//! decode or poke the chipset, all of which walk round the aperture
//! allow-list above. Presence (vendor ID), base class and header type are
//! read live on every write and the rule fails closed. This also covers PCI-PCI bridges and root ports: programming
//! those is firmware's job here (the guest library is flat-bus and never
//! walks bridges), and a topology that needs the guest to do it would need
//! a narrower rule, which is why a refusal is counted and the board check
//! fails on any rather than letting it stay silent. Every other function is
//! writable,
//! including its BARs and COMMAND, because that is how a driver (and the
//! BAR assigner) works. **What this does not stop:** a bus-master-enabled
//! device DMAs wherever its guest-programmed descriptors say, and a real
//! IOMMU (VFIO) is what confines that on real hardware; there is none
//! under UEFI on q35. The guest here is the machine's own operating system,
//! not an untrusted tenant, so this milestone records the limit instead of
//! hiding it.
//!
//! # Bridges
//!
//! In a PC a card is behind a bridge more often than not. Firmware has numbered the buses
//! and told each bridge what to pass on, so the guest has only to look further
//! ([`EcamBackend::confine_guest_below`]), and nobody assigns anything. The one thing that may be
//! left to do is to turn the bridges on ([`EcamBackend::open_bridges`]).
//!
//! # Functions the host keeps
//!
//! When the board runs as a desktop (interactive mode) the host itself is
//! using some functions: firmware's disk controller under `hostblk`, the
//! display it presents on, the virtio input devices it reads. A guest
//! library enumerating, sizing BARs and toggling decode on those would pull
//! them out from under the host. [`EcamBackend::hide`] takes such a
//! function off the guest's bus: its config space reads all-ones (absent)
//! through [`PciBackend::config_read`], its config writes are dropped and
//! counted ([`EcamBackend::refused_hidden_writes`]), and it is not polled
//! for INTx. The host's own [`EcamBackend`] users are unaffected (they do
//! not go through the guest's trait). [`EcamBackend::confine_guest_to_bus`]
//! does the same for every function off one bus, without the list.
//! **What this does not stop:** the
//! function's BARs stay inside the aperture allow-list, so a guest that
//! already knows their addresses can still reach them through the
//! aperture; nothing on the guest's side learns them from config space.
//!
//! # INTx without an interrupt controller
//!
//! PCI 2.3 functions report "my INTx line is asserted" in config STATUS
//! bit 3 and let software mask it with COMMAND bit 10. [`EcamBackend`]
//! polls those for every function that has an interrupt pin and ORs them
//! onto INTA-D, which is all `pcibridge`'s level-triggered INTx-to-INT2
//! contract needs — no IOAPIC, no GIC, no interrupt handler on the host
//! side. Config reads on a real bus are slow (a trapping MMIO access under
//! a hypervisor), and `intx_levels` is read very often, so the result is
//! cached and refreshed every [`INTX_REFRESH_CALLS`] calls: a deasserted
//! line can look asserted for a short while, which only ever costs a
//! spurious interrupt that the shared-line discipline already tolerates,
//! never a lost one. Any *write* the backend lets through (a driver
//! acknowledging its interrupt) invalidates the cache, so the next read
//! re-polls: without that, an ISR that has just cleared its source would be
//! re-entered on a stale "asserted" until the counter ran out. Functions or
//! windows beyond the table capacities are counted, not silently dropped
//! ([`EcamBackend::functions_truncated`], [`EcamBackend::windows_truncated`]).
//!
//! **Older cards** have neither bit, so nothing in config space tells that they
//! interrupt. [`EcamBackend::set_lines`] finds them (software can set COMMAND bit 10 of
//! the newer ones only) and watches the host's own interrupt line instead, whose level
//! the board has to provide ([`HostLines`]): on a PC the old interrupt controller tells it.
//! It also keeps COMMAND bit 10 for them, set until a driver clears it, so that the guest
//! can silence them like the others.
//! Several functions may share such a line, one of the host's among them, so it can be up
//! when no guest function wants anything. A shared line always could.

use crate::acpi::EcamRegion;
use crate::i8042::I8042;
use crate::msi::MessageTarget;
use crate::pci::{AccessWidth, Bdf, HostLayout, PciBackend};

/// Volatile access to physical memory, implemented by the board layer.
/// Reads return the value zero-extended; both must tolerate any address
/// (the caller has already confined it) and never panic.
pub trait Mmio {
    fn read(&mut self, addr: u64, width: AccessWidth) -> u32;
    fn write(&mut self, addr: u64, width: AccessWidth, value: u32);
}

/// One physical-address range the guest may reach through the aperture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct MemWindow {
    pub base: u64,
    pub len: u64,
}

impl MemWindow {
    /// The bigger of the two parts that are left without `hole`, or `None` if nothing is.
    pub fn without(self, hole: MemWindow) -> Option<MemWindow> {
        let end = self.base.saturating_add(self.len);
        let hole_end = hole.base.saturating_add(hole.len);
        if self.len == 0 || hole.len == 0 || hole.base >= end || hole_end <= self.base {
            return (self.len != 0).then_some(self);
        }
        let below = hole.base.saturating_sub(self.base);
        let above = end.saturating_sub(hole_end);
        let (base, len) = if below >= above {
            (self.base, below)
        } else {
            (hole_end, above)
        };
        (len != 0).then_some(MemWindow { base, len })
    }
}

/// Where `size` bytes, a power of two, fit in `window` below 4 GiB, aligned to
/// their size and beside everything in `taken`.
pub fn find_room(window: MemWindow, taken: &[MemWindow], size: u64) -> Option<u64> {
    if !size.is_power_of_two() {
        return None;
    }
    let end = window.base.checked_add(window.len)?.min(1 << 32);
    let mut at = window.base.checked_next_multiple_of(size)?;
    loop {
        let past = at.checked_add(size).filter(|past| *past <= end)?;
        let in_the_way = taken
            .iter()
            .map(|t| (t.base, t.base.saturating_add(t.len)))
            .find(|(from, to)| *from < past && at < *to);
        match in_the_way {
            None => return Some(at),
            // Always further on, as it ends past `at`.
            Some((_, to)) => at = to.checked_next_multiple_of(size)?,
        }
    }
}

/// Capacity of the allow-list (the root bridge's 32- and 64-bit MMIO
/// ranges are the realistic content).
pub const MAX_WINDOWS: usize = 8;
/// Capacity of the INTx-polling table.
pub const MAX_FUNCTIONS: usize = 128;
/// Capacity of the hidden-function list ([`EcamBackend::hide`]).
pub const MAX_HIDDEN: usize = 64;
/// `intx_levels` calls between hardware refreshes (see the module docs).
pub const INTX_REFRESH_CALLS: u32 = 32;

/// `intx_levels` calls between looks at the host's interrupt lines: more often than config
/// space is read, as one look tells the level of them all.
pub const LINE_REFRESH_CALLS: u32 = 4;

const OFF_VENDOR: u16 = 0x00;
const OFF_COMMAND: u16 = 0x04;
const OFF_STATUS: u16 = 0x06;
const OFF_SUBCLASS: u16 = 0x0A;
const OFF_BASE_CLASS: u16 = 0x0B;
const OFF_HEADER_TYPE: u16 = 0x0E;
const OFF_BAR0: u16 = 0x10;
const OFF_CAPABILITIES: u16 = 0x34;
const OFF_INT_LINE: u16 = 0x3C;
const OFF_INT_PIN: u16 = 0x3D;
const STATUS_INTX: u32 = 1 << 3;
const COMMAND_INTX_DISABLE: u32 = 1 << 10;
const COMMAND_BUS_MASTER: u32 = 1 << 2;
const COMMAND_PORTS: u32 = 1 << 0;
const COMMAND_MEMORY: u32 = 1 << 1;

// A bridge's: the bus behind it, and what it passes on to there, each a start and an end.
const OFF_SECONDARY_BUS: u16 = 0x19;
const OFF_LAST_BUS: u16 = 0x1A;
const OFF_BRIDGE_PORTS: u16 = 0x1C;
const OFF_BRIDGE_PORTS_HIGH: u16 = 0x30;
const OFF_BRIDGE_MEMORY: u16 = 0x20;
const OFF_BRIDGE_PREFETCH: u16 = 0x24;

/// The host's own interrupt lines, for functions that cannot tell whether they interrupt
/// (module docs, "Older cards"). How they are numbered is the board's business.
#[derive(Clone, Copy)]
pub struct HostLines {
    /// Which lines are up now, one bit each.
    pub levels: fn() -> u32,
    /// Which line, below 32, a function's interrupt comes in on, from where it sits, its
    /// pin (1 is INTA) and its `Interrupt Line` register. Called once for each function.
    pub line_of: fn(Bdf, u8, u8) -> Option<u8>,
}

/// The first port that a card may have. Those below are the PC's own devices.
pub const LOWEST_PORT: u16 = 0x1000;
/// Capacity of the table of the guest's I/O BARs.
pub const MAX_PORT_RANGES: usize = 64;

/// How the board reaches PCI I/O space (module docs, "Port I/O"). It is only asked for
/// aligned accesses to ports of the guest's functions.
#[derive(Clone, Copy)]
pub struct HostPorts {
    pub read: fn(u16, AccessWidth) -> u32,
    pub write: fn(u16, AccessWidth, u32),
}

/// The ports of one I/O BAR, the last included.
#[derive(Clone, Copy)]
struct PortRange {
    bdf: Bdf,
    /// Where the BAR is in config space, and what it read there.
    offset: u16,
    value: u32,
    /// The function decoded I/O space.
    decoded: bool,
    /// The guest may use its ports.
    open: bool,
    first: u16,
    last: u16,
}

/// What became of a bridge in [`EcamBackend::open_bridges`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BridgeState {
    WasOn,
    TurnedOn,
    /// It has a BAR that firmware gave no address. What is behind it may not be reached.
    PartlyOff,
}

/// What became of an I/O BAR in [`EcamBackend::set_ports`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PortBar {
    /// The guest can use its ports: the first, and the last.
    Open(u16, u16),
    /// It cannot: firmware gave it no address, or one that no card may have.
    Misplaced(u32),
    /// It cannot: the table is full.
    NoRoom,
}

#[derive(Clone, Copy)]
struct IntxFunction {
    bdf: Bdf,
    /// INTA = 0 .. INTD = 3 (config `Interrupt Pin` minus one).
    line: u8,
    /// The host's line to watch, for a function that cannot tell by itself.
    host_line: Option<u8>,
    /// `INTx Disable` for a function on a line of the host's, which has no such bit. The
    /// board keeps it, so that the guest can silence and hear it like any other.
    disabled: bool,
}

const NO_FUNCTION: IntxFunction = IntxFunction {
    bdf: Bdf {
        bus: 0,
        device: 0,
        function: 0,
    },
    line: 0,
    host_line: None,
    disabled: false,
};

/// A real-ECAM [`PciBackend`].
pub struct EcamBackend<M: Mmio> {
    mmio: M,
    region: EcamRegion,
    windows: [MemWindow; MAX_WINDOWS],
    window_count: usize,
    functions: [IntxFunction; MAX_FUNCTIONS],
    function_count: usize,
    cached_levels: u32,
    calls_until_refresh: u32,
    lines: Option<HostLines>,
    cached_lines: u32,
    calls_until_lines: u32,
    line_interrupts: u32,
    windows_truncated: bool,
    functions_truncated: bool,
    refused_bridge_writes: u32,
    refused_absent_writes: u32,
    refused_hidden_writes: u32,
    /// With whether it is its device's only function, which may answer as all eight.
    hidden: [(Bdf, bool); MAX_HIDDEN],
    hidden_count: usize,
    /// One bit for each bus that the guest has. `None`: all.
    guest_buses: Option<[u32; 8]>,
    /// Those of them that are a link to one device ([`Self::confine_guest_below`]).
    links: [u32; 8],
    /// See [`PciBackend::shield`].
    shield: Option<Shield>,
    /// See [`Self::show_only_bus`].
    shown_bus: Option<u8>,
    layout: Option<HostLayout>,
    messages: Option<(MessageTarget, fn() -> u32)>,
    i8042: Option<I8042>,
    ports: Option<HostPorts>,
    port_ranges: [PortRange; MAX_PORT_RANGES],
    port_range_count: usize,
    /// An I/O BAR found no room in the table.
    port_bars_lost: bool,
}

/// A function that works for the host while the guest looks at it. To learn a BAR's size the
/// guest turns decoding off and writes ones, over many instructions in between which the host
/// uses the function. So it is done here at once, and the guest reads the outcome.
struct Shield {
    bdf: Bdf,
    /// What each BAR's register is to read after the guest has written ones there.
    sizes: [Option<u32>; Shield::BARS],
}

impl Shield {
    const BARS: usize = 6;

    /// Which BAR an access at `offset` touches.
    fn bar(offset: u16) -> Option<usize> {
        let n = usize::from(offset.checked_sub(OFF_BAR0)? / 4);
        (n < Self::BARS).then_some(n)
    }
}

fn all_ones(width: AccessWidth) -> u32 {
    match width {
        AccessWidth::W8 => 0xFF,
        AccessWidth::W16 => 0xFFFF,
        AccessWidth::W32 => 0xFFFF_FFFF,
    }
}

impl<M: Mmio> EcamBackend<M> {
    /// Build a backend over `region`, allowing aperture access only inside
    /// `windows` (extra entries beyond [`MAX_WINDOWS`] and empty ones are
    /// ignored), and enumerate the bus once to learn which functions have
    /// an interrupt pin to poll.
    pub fn new(mmio: M, region: EcamRegion, windows: &[MemWindow]) -> Self {
        let mut backend = Self {
            mmio,
            region,
            windows: [MemWindow::default(); MAX_WINDOWS],
            window_count: 0,
            functions: [NO_FUNCTION; MAX_FUNCTIONS],
            function_count: 0,
            cached_levels: 0,
            calls_until_refresh: 0,
            lines: None,
            cached_lines: 0,
            calls_until_lines: 0,
            line_interrupts: 0,
            windows_truncated: false,
            functions_truncated: false,
            refused_bridge_writes: 0,
            refused_absent_writes: 0,
            refused_hidden_writes: 0,
            hidden: [(NO_FUNCTION.bdf, false); MAX_HIDDEN],
            hidden_count: 0,
            guest_buses: None,
            links: [0; 8],
            shown_bus: None,
            layout: None,
            messages: None,
            shield: None,
            i8042: None,
            ports: None,
            port_ranges: [PortRange {
                bdf: NO_FUNCTION.bdf,
                offset: 0,
                value: 0,
                decoded: false,
                open: false,
                first: 0,
                last: 0,
            }; MAX_PORT_RANGES],
            port_range_count: 0,
            port_bars_lost: false,
        };
        for w in windows {
            if w.len == 0 || w.base.checked_add(w.len).is_none() {
                continue; // degenerate: ignored, not a truncation
            }
            if backend.window_count < MAX_WINDOWS {
                backend.windows[backend.window_count] = *w;
                backend.window_count += 1;
            } else {
                backend.windows_truncated = true;
            }
        }
        // The firmware has already assigned every BAR inside the root
        // bridge's windows; the guest's BAR window is the lowest one a
        // 32-bit BAR can name, and it must keep what firmware chose.
        backend.layout = backend
            .windows()
            .iter()
            .filter(|w| w.base <= u32::MAX as u64)
            .min_by_key(|w| w.base)
            .map(|w| HostLayout {
                window_base: w.base,
                window_len: w.len,
                bars_preassigned: true,
            });
        backend.enumerate();
        backend
    }

    /// The board can take message interrupts, sent to `target`: `take` tells which
    /// slots' have come since it was last called ([`PciBackend::take_messages`]).
    pub fn set_messages(&mut self, target: MessageTarget, take: fn() -> u32) {
        self.messages = Some((target, take));
    }

    /// Watch `lines` for the guest's functions that are older than PCI 2.3, and for those
    /// that `as_old` picks. `told` hears of each, and which line it is on: with none, its
    /// interrupts cannot be seen.
    ///
    /// To find them this writes to the guest's functions, so firmware must have let go of
    /// them, and what the host keeps must be hidden ([`Self::hide`]).
    pub fn set_lines(
        &mut self,
        lines: HostLines,
        as_old: impl Fn(Bdf) -> bool,
        mut told: impl FnMut(Bdf, Option<u8>),
    ) {
        for i in 0..self.function_count {
            let IntxFunction { bdf, line, .. } = self.functions[i];
            // Bridges are not the guest's, nor for anyone here to write to.
            if self.is_bridge(bdf) || !(as_old(bdf) || self.is_old(bdf)) {
                continue;
            }
            let register = self.cfg_read(bdf, OFF_INT_LINE, AccessWidth::W8) as u8;
            let host_line = (lines.line_of)(bdf, line + 1, register).filter(|l| *l < 32);
            self.functions[i].host_line = host_line;
            // Until its driver has a server for it.
            self.functions[i].disabled = host_line.is_some();
            told(bdf, host_line);
        }
        self.lines = Some(lines);
        self.calls_until_lines = 0;
    }

    /// The function that is the `n`th place on the guest's buses, 256 to each bus, if it is one that the
    /// guest was given: there, not hidden, and no bridge. `None` for all of them without
    /// [`Self::confine_guest_to_bus`].
    fn guest_function(&mut self, n: u16) -> Option<Bdf> {
        let [bus, place] = n.to_be_bytes();
        if self.guest_buses?[usize::from(bus / 32)] >> (bus % 32) & 1 == 0 {
            return None;
        }
        let bdf = Bdf {
            bus,
            device: place >> 3,
            function: place & 7,
        };
        let first = Bdf { function: 0, ..bdf };
        if self.is_hidden(bdf) || self.cfg_read(first, OFF_VENDOR, AccessWidth::W16) == 0xFFFF {
            return None;
        }
        // A device with one function may answer as all eight. The others are then that
        // one, which may be hidden.
        if bdf.function != 0 && self.cfg_read(first, OFF_HEADER_TYPE, AccessWidth::W8) & 0x80 == 0 {
            return None;
        }
        let given =
            self.cfg_read(bdf, OFF_VENDOR, AccessWidth::W16) != 0xFFFF && !self.is_bridge(bdf);
        given.then_some(bdf)
    }

    /// Give the guest the PC's PS/2 controller, which nobody else may use from now on.
    pub fn set_i8042(&mut self, controller: I8042) {
        self.i8042 = Some(controller);
    }

    /// Let the guest use the ports of its functions' I/O BARs, by way of `ports` (module
    /// docs, "Port I/O"). `told` hears of each such BAR, by function and number.
    ///
    /// This sizes them, so firmware must have let go of the functions, and what the host
    /// keeps must be hidden ([`Self::hide`]). Without [`Self::confine_guest_to_bus`]
    /// it does nothing.
    pub fn set_ports(&mut self, ports: HostPorts, mut told: impl FnMut(Bdf, u8, PortBar)) {
        let (w16, w32) = (AccessWidth::W16, AccessWidth::W32);
        self.ports = Some(ports);
        self.port_range_count = 0;
        self.port_bars_lost = false;
        for n in 0..=u16::MAX {
            let Some(bdf) = self.guest_function(n) else {
                continue;
            };
            let command = self.command(bdf);
            let mut bar = 0;
            while bar < 6 {
                let offset = 0x10 + 4 * u16::from(bar);
                let value = self.cfg_read(bdf, offset, w32);
                if value & 1 == 0 {
                    // The next register is the upper half of a 64-bit one.
                    bar += if value & 0b111 == 0b100 { 2 } else { 1 };
                    continue;
                }
                self.cfg_write(bdf, OFF_COMMAND, w16, command & !COMMAND_PORTS);
                self.cfg_write(bdf, offset, w32, u32::MAX);
                let probed = self.cfg_read(bdf, offset, w32);
                self.cfg_write(bdf, offset, w32, value);
                self.cfg_write(bdf, OFF_COMMAND, w16, command);
                let bar_was = PortRange {
                    bdf,
                    offset,
                    value,
                    decoded: command & COMMAND_PORTS != 0,
                    open: false,
                    first: 0,
                    last: 0,
                };
                told(bdf, bar, self.open_ports(bar_was, probed));
                bar += 1;
            }
        }
    }

    /// Take up the I/O BAR `bar`, which reads `probed` when all its bits are written. Its
    /// ports are filled in here.
    fn open_ports(&mut self, bar: PortRange, probed: u32) -> PortBar {
        let base = bar.value & !3;
        // The upper half of the register may be missing. No PC has those ports.
        let size = !(probed & !3 | 0xFFFF_0000) + 1;
        let open = base >= u32::from(LOWEST_PORT)
            && base <= u32::from(u16::MAX)
            && size <= 0x8000
            && base & (size - 1) == 0;
        let range = PortRange {
            open,
            first: base as u16,
            last: base.wrapping_add(size).wrapping_sub(1) as u16,
            ..bar
        };
        // One that is not open is kept as well, for the reset to put back.
        let room = self.port_ranges.get_mut(self.port_range_count);
        let lost = room.is_none();
        if let Some(slot) = room {
            *slot = range;
            self.port_range_count += 1;
        }
        self.port_bars_lost |= lost;
        if !open {
            PortBar::Misplaced(base)
        } else if lost {
            PortBar::NoRoom
        } else {
            PortBar::Open(range.first, range.last)
        }
    }

    /// Whether a function has an I/O BAR that is not in the table.
    fn has_lost_port_bar(&mut self, bdf: Bdf) -> bool {
        if !self.port_bars_lost {
            return false;
        }
        let mut offset = 0x10;
        while offset < 0x28 {
            let kind = self.cfg_read(bdf, offset, AccessWidth::W32) & 0b111;
            let known = self.port_ranges[..self.port_range_count]
                .iter()
                .any(|r| r.bdf == bdf && r.offset == offset);
            if kind & 1 != 0 && !known {
                return true;
            }
            offset += if kind == 0b100 { 8 } else { 4 };
        }
        false
    }

    /// COMMAND as the guest sees it. To be written back it has to be this, or an older
    /// function would no longer be silenced ([`Self::set_lines`]).
    fn command(&mut self, bdf: Bdf) -> u32 {
        let command = self.cfg_read(bdf, OFF_COMMAND, AccessWidth::W16);
        if self.is_disabled(bdf) {
            command | COMMAND_INTX_DISABLE
        } else {
            command
        }
    }

    /// Put the I/O BARs and their decoding back as [`Self::set_ports`] found them, since
    /// the ports that the guest reaches are still those (module docs, "Port I/O"). A
    /// function with a BAR that is not in the table is left without decoding.
    fn restore_port_bars(&mut self) {
        if self.port_bars_lost {
            for n in 0..=u16::MAX {
                if let Some(bdf) = self.guest_function(n) {
                    if self.has_lost_port_bar(bdf) {
                        self.decode_ports(bdf, false);
                    }
                }
            }
        }
        // Nothing is to answer at an address in between.
        for i in 0..self.port_range_count {
            self.decode_ports(self.port_ranges[i].bdf, false);
        }
        for i in 0..self.port_range_count {
            let PortRange {
                bdf, offset, value, ..
            } = self.port_ranges[i];
            self.cfg_write(bdf, offset, AccessWidth::W32, value);
        }
        for i in 0..self.port_range_count {
            let PortRange { bdf, decoded, .. } = self.port_ranges[i];
            if decoded && !self.has_lost_port_bar(bdf) {
                self.decode_ports(bdf, true);
            }
        }
    }

    fn decode_ports(&mut self, bdf: Bdf, on: bool) {
        let command = self.command(bdf) & !COMMAND_PORTS;
        let bit = if on { COMMAND_PORTS } else { 0 };
        self.cfg_write(bdf, OFF_COMMAND, AccessWidth::W16, command | bit);
    }

    /// The board's way to the ports, if the guest may reach all that `port` and `width`
    /// name.
    fn ports_for(&self, port: u16, width: AccessWidth) -> Option<HostPorts> {
        let last = port.checked_add(width.bytes() as u16 - 1)?;
        let allowed = port & (width.bytes() as u16 - 1) == 0
            && self.port_ranges[..self.port_range_count]
                .iter()
                .any(|r| r.open && r.first <= port && last <= r.last);
        self.ports.filter(|_| allowed)
    }

    fn is_disabled(&self, bdf: Bdf) -> bool {
        let functions = &self.functions[..self.function_count];
        functions.iter().any(|f| f.bdf == bdf && f.disabled)
    }

    /// A guest's write to the function that the host uses ([`Shield`]). Of the command register the
    /// bits the host does not need arrive, and nothing else does: a function can also be put to sleep
    /// or reset from its config space.
    fn shielded_write(&mut self, bdf: Bdf, offset: u16, width: AccessWidth, value: u32) {
        const WORKS: u32 = COMMAND_PORTS | COMMAND_MEMORY | COMMAND_BUS_MASTER;
        if let Some(bar) = Shield::bar(offset) {
            let size = (width == AccessWidth::W32 && value == u32::MAX).then(|| {
                let command = self.cfg_read(bdf, OFF_COMMAND, AccessWidth::W16);
                let address = self.cfg_read(bdf, offset, width);
                let off = command & !(COMMAND_PORTS | COMMAND_MEMORY);
                self.cfg_write(bdf, OFF_COMMAND, AccessWidth::W16, off);
                self.cfg_write(bdf, offset, width, value);
                let size = self.cfg_read(bdf, offset, width);
                self.cfg_write(bdf, offset, width, address);
                self.cfg_write(bdf, OFF_COMMAND, AccessWidth::W16, command);
                size
            });
            if let Some(shield) = &mut self.shield {
                shield.sizes[bar] = size;
            }
            return;
        }
        if offset == OFF_COMMAND {
            let works = self.cfg_read(bdf, OFF_COMMAND, AccessWidth::W8) & WORKS;
            self.cfg_write(bdf, offset, width, value & !WORKS | works);
        } else if offset == OFF_COMMAND + 1 && width == AccessWidth::W8 {
            // Its upper half, with INTx Disable.
            self.cfg_write(bdf, offset, width, value);
        }
    }

    /// Whether a function is older than PCI 2.3: software cannot set its `INTx Disable`.
    fn is_old(&mut self, bdf: Bdf) -> bool {
        let command = self.cfg_read(bdf, OFF_COMMAND, AccessWidth::W16);
        if command == 0xFFFF {
            return false; // gone
        }
        let other = command ^ COMMAND_INTX_DISABLE;
        self.cfg_write(bdf, OFF_COMMAND, AccessWidth::W16, other);
        let took = self.cfg_read(bdf, OFF_COMMAND, AccessWidth::W16) == other;
        self.cfg_write(bdf, OFF_COMMAND, AccessWidth::W16, command);
        !took
    }

    /// Functions found with an interrupt pin (what INTx polling covers).
    pub fn polled_functions(&self) -> usize {
        self.function_count
    }

    /// Whether some window handed to [`Self::new`] did not fit
    /// [`MAX_WINDOWS`] and was dropped: the guest would then read all-ones
    /// from a real BAR, silently. The board should treat it as an error.
    pub fn windows_truncated(&self) -> bool {
        self.windows_truncated
    }

    /// Whether some function with an interrupt pin did not fit
    /// [`MAX_FUNCTIONS`] and is therefore never polled: its interrupts
    /// would be lost. The board should treat it as an error.
    pub fn functions_truncated(&self) -> bool {
        self.functions_truncated
    }

    /// Config writes refused because they targeted a bridge (base class
    /// `0x06`, or a type-1/2 header). Non-zero means a guest tried to
    /// program a bridge, which is firmware's job here; the board check
    /// fails on it rather than let the refusal stay silent.
    pub fn refused_bridge_writes(&self) -> u32 {
        self.refused_bridge_writes
    }

    /// Config writes dropped because the function did not answer (vendor
    /// `0xFFFF`): an empty slot, a function that vanished, or a failed
    /// read. Kept apart from [`Self::refused_bridge_writes`] so a harmless
    /// probe of an empty slot is not mistaken for a bridge programming
    /// attempt.
    pub fn refused_absent_writes(&self) -> u32 {
        self.refused_absent_writes
    }

    /// Take `bdf` off the guest's bus (module docs, "Functions the host
    /// keeps"). Returns `false`, hiding nothing, if the list is full -- the
    /// board must then not hand the guest the bus, since a function it is
    /// using would stay visible. The only function of a device is hidden under all eight
    /// numbers, as it may answer to them.
    pub fn hide(&mut self, bdf: Bdf) -> bool {
        if self.is_hidden(bdf) {
            return true;
        }
        if self.hidden_count == MAX_HIDDEN {
            return false;
        }
        let alone =
            bdf.function == 0 && self.cfg_read(bdf, OFF_HEADER_TYPE, AccessWidth::W8) & 0x80 == 0;
        self.hidden[self.hidden_count] = (bdf, alone);
        self.hidden_count += 1;
        // Stop polling it: its line is the host's business now.
        let mut kept = 0;
        for i in 0..self.function_count {
            if self.functions[i].bdf != bdf {
                self.functions[kept] = self.functions[i];
                kept += 1;
            }
        }
        self.function_count = kept;
        true
    }

    /// Whether a function is a controller for disks inside the computer, by its class: SATA, NVMe,
    /// RAID, IDE and SCSI, and a reader of SD cards, which is what has the eMMC of a small PC. For
    /// a board that keeps those from the guest. A disk on USB is not among them.
    pub fn is_disk_controller(&mut self, bdf: Bdf) -> bool {
        let class = self.cfg_read(bdf, OFF_SUBCLASS, AccessWidth::W16);
        class >> 8 == 0x01 || class == 0x0805
    }

    /// Confine the guest to one bus: every function on any other bus is
    /// hidden as [`Self::hide`] hides one (module docs, "Functions the host
    /// keeps"), without using the list.
    pub fn confine_guest_to_bus(&mut self, bus: u8) {
        let mut buses = [0; 8];
        buses[usize::from(bus / 32)] |= 1 << (bus % 32);
        self.confine_guest(buses);
    }

    /// Hide every function on any other bus, and no more: for a guest beside which
    /// firmware still drives its devices. None of them counts as the guest's, so
    /// [`PciBackend::reset`] and [`Self::set_ports`] leave them all alone.
    pub fn show_only_bus(&mut self, bus: u8) {
        self.shown_bus = Some(bus);
    }

    /// As [`Self::confine_guest_to_bus`], with every bus behind it: those that firmware
    /// gave to its bridges, and to theirs (module docs, "Bridges").
    ///
    /// Behind a PCIe port there is a link to one device, 0. It may answer under
    /// the other numbers as well, and would be there again, not hidden with the first. So
    /// those are hidden.
    pub fn confine_guest_below(&mut self, bus: u8) {
        let mut buses = [0; 8];
        buses[usize::from(bus / 32)] |= 1 << (bus % 32);
        // A bus behind another has a higher number, so once through finds them all.
        for from in bus..=self.region.end_bus {
            if buses[usize::from(from / 32)] >> (from % 32) & 1 == 0 {
                continue;
            }
            for place in 0..=u8::MAX {
                if let Some((bridge, behind)) = self.bridge_at(from, place) {
                    buses[usize::from(behind / 32)] |= 1 << (behind % 32);
                    if self.is_port(bridge) {
                        self.links[usize::from(behind / 32)] |= 1 << (behind % 32);
                    }
                }
            }
        }
        self.confine_guest(buses);
    }

    /// Take back the buses behind a bridge, before anything on them is handed over: for one
    /// that the guest cannot find.
    pub fn keep_buses_behind(&mut self, bridge: Bdf) {
        let place = bridge.device << 3 | bridge.function;
        let (Some(mut buses), Some((_, first))) =
            (self.guest_buses, self.bridge_at(bridge.bus, place))
        else {
            return;
        };
        let last = self.cfg_read(bridge, OFF_LAST_BUS, AccessWidth::W8) as u8;
        for bus in first..=last.max(first) {
            buses[usize::from(bus / 32)] &= !(1 << (bus % 32));
        }
        self.confine_guest(buses);
    }

    fn confine_guest(&mut self, buses: [u32; 8]) {
        self.guest_buses = Some(buses);
        let mut kept = 0;
        for i in 0..self.function_count {
            let bdf = self.functions[i].bdf;
            // A bridge's own interrupts would find no driver: the guest cannot serve them.
            if !self.is_hidden(bdf) && !self.is_bridge(bdf) {
                self.functions[kept] = self.functions[i];
                kept += 1;
            }
        }
        self.function_count = kept;
    }

    /// The buses the guest has, in order.
    pub fn guest_buses(&self) -> impl Iterator<Item = u8> {
        let buses = self.guest_buses.unwrap_or([u32::MAX; 8]);
        (0..=u8::MAX).filter(move |b| buses[usize::from(b / 32)] >> (b % 32) & 1 != 0)
    }

    /// Whether a bridge is a PCIe port with a link behind it: a root port, or a
    /// switch's downstream port.
    fn is_port(&mut self, bdf: Bdf) -> bool {
        const HAS_CAPABILITIES: u32 = 1 << 4;
        const PCI_EXPRESS: u32 = 0x10;
        let (w8, w16) = (AccessWidth::W8, AccessWidth::W16);
        if self.cfg_read(bdf, OFF_STATUS, w16) & HAS_CAPABILITIES == 0 {
            return false;
        }
        let mut at = self.cfg_read(bdf, OFF_CAPABILITIES, w8) as u16 & !3;
        // As many as there is room for, should the list go round.
        for _ in 0..48 {
            if at < 0x40 {
                break;
            }
            if self.cfg_read(bdf, at, w8) == PCI_EXPRESS {
                let kind = self.cfg_read(bdf, at + 2, w16) >> 4 & 0xF;
                return kind == 4 || kind == 6;
            }
            at = self.cfg_read(bdf, at + 1, w8) as u16 & !3;
        }
        false
    }

    /// The bridge to another PCI bus at a place on `bus`, and the number of that bus.
    /// `None` if firmware gave it none.
    fn bridge_at(&mut self, bus: u8, place: u8) -> Option<(Bdf, u8)> {
        let bdf = Bdf {
            bus,
            device: place >> 3,
            function: place & 7,
        };
        let first = Bdf { function: 0, ..bdf };
        let header = |b: &mut Self, f| b.cfg_read(f, OFF_HEADER_TYPE, AccessWidth::W8);
        if self.is_beside_link(bdf)
            || self.cfg_read(first, OFF_VENDOR, AccessWidth::W16) == 0xFFFF
            || (bdf.function != 0 && header(self, first) & 0x80 == 0)
            || self.cfg_read(bdf, OFF_VENDOR, AccessWidth::W16) == 0xFFFF
            || header(self, bdf) & 0x7F != 1
        {
            return None;
        }
        let behind = self.cfg_read(bdf, OFF_SECONDARY_BUS, AccessWidth::W8) as u8;
        (behind > bus && behind <= self.region.end_bus).then_some((bdf, behind))
    }

    /// Turn on the bridges between the guest's buses, for memory, ports and bus mastering:
    /// firmware may have done so only for what it uses itself, and the guest cannot
    /// (module docs, "Bridges"). `told` hears of each: its place, the bus behind it, and
    /// what became of it.
    ///
    /// Memory or ports stay off if a BAR of the bridge's own for them is at 0: it would
    /// answer there.
    pub fn open_bridges(&mut self, mut told: impl FnMut(Bdf, u8, BridgeState)) {
        const ALL: u32 = COMMAND_PORTS | COMMAND_MEMORY | COMMAND_BUS_MASTER;
        let (w8, w16, w32) = (AccessWidth::W8, AccessWidth::W16, AccessWidth::W32);
        for bus in 0..=u8::MAX {
            if self.guest_buses.is_none() || !self.guest_buses().any(|b| b == bus) {
                continue;
            }
            for place in 0..=u8::MAX {
                let Some((bdf, behind)) = self.bridge_at(bus, place) else {
                    continue;
                };
                if !self.guest_buses().any(|b| b == behind) {
                    continue; // kept
                }
                let command = self.cfg_read(bdf, OFF_COMMAND, w16);
                // A window that nobody set is at 0, where the host's own ports and memory
                // are. It is shut before the bridge listens: its start put after its end.
                if command & COMMAND_PORTS == 0
                    && self.cfg_read(bdf, OFF_BRIDGE_PORTS, w8) & 0xF0 == 0
                    && self.cfg_read(bdf, OFF_BRIDGE_PORTS_HIGH, w16) == 0
                {
                    self.bridge_write(bdf, OFF_BRIDGE_PORTS, w8, 0xF0);
                    self.bridge_write(bdf, OFF_BRIDGE_PORTS + 1, w8, 0);
                    // The upper halves of both, where the end's may be anything.
                    self.bridge_write(bdf, OFF_BRIDGE_PORTS_HIGH, w32, 0);
                }
                if command & COMMAND_MEMORY == 0 {
                    for (offset, high) in [
                        (OFF_BRIDGE_MEMORY, None),
                        (OFF_BRIDGE_PREFETCH, Some(OFF_BRIDGE_PREFETCH + 4)),
                    ] {
                        let start = self.cfg_read(bdf, offset, w16) & 0xFFF0;
                        let above = high.map_or(0, |high| self.cfg_read(bdf, high, w32));
                        if start == 0 && above == 0 {
                            self.bridge_write(bdf, offset, w32, 0xFFF0);
                            if let Some(high) = high {
                                self.bridge_write(bdf, high + 4, w32, 0);
                            }
                        }
                    }
                }
                let mut on = ALL;
                for (kind, bar) in self.bridge_bars_at_0(bdf, command) {
                    if bar {
                        on &= !kind;
                    }
                }
                self.bridge_write(bdf, OFF_COMMAND, w16, command | on);
                let state = if command & ALL == ALL {
                    BridgeState::WasOn
                } else if (command | on) & ALL == ALL {
                    BridgeState::TurnedOn
                } else {
                    BridgeState::PartlyOff
                };
                told(bdf, behind, state);
            }
        }
    }

    /// Whether a bridge has a BAR of its own, for memory and for ports, that is at 0. Only
    /// for what `command` has off: a BAR is looked at by writing to it.
    fn bridge_bars_at_0(&mut self, bdf: Bdf, command: u32) -> [(u32, bool); 2] {
        let w32 = AccessWidth::W32;
        let mut found = [(COMMAND_MEMORY, false), (COMMAND_PORTS, false)];
        let mut offset = 0x10;
        while offset < 0x18 {
            let value = self.cfg_read(bdf, offset, w32);
            let ports = value & 1 != 0;
            let wide = value & 0b111 == 0b100 && offset == 0x10;
            let above = if wide {
                self.cfg_read(bdf, offset + 4, w32)
            } else {
                0
            };
            let flags = if ports { 0x3 } else { 0xF };
            let (kind, at_0) = &mut found[usize::from(ports)];
            if command & *kind == 0 && value & !flags == 0 && above == 0 {
                self.bridge_write(bdf, offset, w32, u32::MAX);
                // One that is not there takes no address.
                *at_0 |= self.cfg_read(bdf, offset, w32) & !flags != 0;
                self.bridge_write(bdf, offset, w32, value);
            }
            offset += if wide { 8 } else { 4 };
        }
        found
    }

    /// The board's own write to a bridge, which [`Self::cfg_write`] refuses.
    fn bridge_write(&mut self, bdf: Bdf, offset: u16, width: AccessWidth, value: u32) {
        if let Some(addr) = self.config_addr(bdf, offset, width) {
            self.mmio.write(addr, width, value);
        }
    }

    fn is_beside_link(&self, bdf: Bdf) -> bool {
        bdf.device != 0 && self.links[usize::from(bdf.bus / 32)] >> (bdf.bus % 32) & 1 != 0
    }

    /// Whether `bdf` is off the guest's bus: hidden by [`Self::hide`] or by
    /// [`Self::confine_guest_to_bus`].
    pub fn is_hidden(&self, bdf: Bdf) -> bool {
        if self.shown_bus.is_some_and(|b| b != bdf.bus) || self.is_beside_link(bdf) {
            return true;
        }
        self.guest_buses
            .is_some_and(|buses| buses[usize::from(bdf.bus / 32)] >> (bdf.bus % 32) & 1 == 0)
            || self.hidden[..self.hidden_count]
                .iter()
                .any(|&(h, alone)| h == bdf || alone && (h.bus, h.device) == (bdf.bus, bdf.device))
    }

    /// Guest config writes dropped because the function is hidden.
    pub fn refused_hidden_writes(&self) -> u32 {
        self.refused_hidden_writes
    }

    /// A config read as the host sees it, hidden or not: for the board's
    /// own use (deciding what to hide), never reachable by the guest.
    pub fn host_config_read(&mut self, bdf: Bdf, offset: u16, width: AccessWidth) -> u32 {
        self.cfg_read(bdf, offset, width)
    }

    /// Give the 64-bit memory BAR at `offset` another address, below 4 GiB. For the
    /// board, while nobody uses the function: it does not decode memory
    /// meanwhile. `false` if there is no such BAR, or it did not take the
    /// address; it then has its old one.
    pub fn move_bar(&mut self, bdf: Bdf, offset: u16, to: u32) -> bool {
        const MEMORY_64: u32 = 0b100;
        const KIND: u32 = 0b111;
        const FLAGS: u32 = 0xF;
        const DECODE_MEMORY: u32 = 1 << 1;
        let (w16, w32) = (AccessWidth::W16, AccessWidth::W32);
        if !matches!(offset, 0x10 | 0x14 | 0x18 | 0x1C | 0x20) {
            return false;
        }
        let low = self.cfg_read(bdf, offset, w32);
        let high = self.cfg_read(bdf, offset + 4, w32);
        if low & KIND != MEMORY_64 || to & FLAGS != 0 {
            return false;
        }
        let command = self.cfg_read(bdf, OFF_COMMAND, w16);
        self.cfg_write(bdf, OFF_COMMAND, w16, command & !DECODE_MEMORY);
        self.cfg_write(bdf, offset, w32, to | low & FLAGS);
        self.cfg_write(bdf, offset + 4, w32, 0);
        let moved = self.cfg_read(bdf, offset, w32) & !FLAGS == to
            && self.cfg_read(bdf, offset + 4, w32) == 0;
        if !moved {
            self.cfg_write(bdf, offset, w32, low);
            self.cfg_write(bdf, offset + 4, w32, high);
        }
        self.cfg_write(bdf, OFF_COMMAND, w16, command);
        moved
    }

    /// The ECAM region in use.
    pub fn region(&self) -> EcamRegion {
        self.region
    }

    /// The allow-list in effect.
    pub fn windows(&self) -> &[MemWindow] {
        &self.windows[..self.window_count]
    }

    /// The ECAM address of `(bdf, offset)`, or `None` if it names anything
    /// the window does not cover (see the module docs).
    fn config_addr(&self, bdf: Bdf, offset: u16, width: AccessWidth) -> Option<u64> {
        if bdf.bus < self.region.start_bus
            || bdf.bus > self.region.end_bus
            || bdf.device >= 32
            || bdf.function >= 8
            || offset >= 4096
            || (offset as u32) & (width.bytes() - 1) != 0
            || offset as u32 + width.bytes() > 4096
        {
            return None;
        }
        let rel = ((bdf.bus - self.region.start_bus) as u64) << 20
            | (bdf.device as u64) << 15
            | (bdf.function as u64) << 12
            | offset as u64;
        self.region.base.checked_add(rel)
    }

    fn cfg_read(&mut self, bdf: Bdf, offset: u16, width: AccessWidth) -> u32 {
        match self.config_addr(bdf, offset, width) {
            Some(addr) => self.mmio.read(addr, width),
            None => all_ones(width),
        }
    }

    fn is_bridge(&mut self, bdf: Bdf) -> bool {
        let class = self.cfg_read(bdf, OFF_BASE_CLASS, AccessWidth::W8);
        let layout = self.cfg_read(bdf, OFF_HEADER_TYPE, AccessWidth::W8) & 0x7F;
        class == 0x06 || layout == 1 || layout == 2
    }

    /// Whether a config *write* to `bdf` must be refused.
    ///
    /// Refused: a function that does not answer (vendor `0xFFFF`: absent,
    /// gone, or a failed read), and a **bridge** -- recognised by either
    /// its base class (`0x06`: host, PCI-PCI, ISA/LPC bridge) or its header
    /// layout (type 1 = PCI-PCI bridge, type 2 = CardBus bridge), so a
    /// bridge that mis-reports its class is still caught. A real device
    /// whose base class is `0xFF` ("does not fit any defined class") is an
    /// ordinary function and stays writable: the class byte alone cannot
    /// tell it from an absent one, which is why presence is judged by the
    /// vendor ID.
    ///
    /// A guest that can rewrite a bridge can move the ECAM window, the
    /// memory decode ranges or the chipset controls, which would walk
    /// straight round the aperture allow-list. The check is made live on
    /// every write rather than from a scan-time table, so a scan-time miss
    /// cannot leave a bridge writable, and an unreadable function is
    /// refused rather than allowed. It is a read followed by the write, not
    /// one atomic step: a function that disappears between the two simply
    /// takes a write nobody receives. Config writes are rare (enumeration,
    /// BAR assignment, enabling a function), so the extra reads are cheap.
    fn must_refuse_write(&mut self, bdf: Bdf) -> bool {
        if self.cfg_read(bdf, OFF_VENDOR, AccessWidth::W16) == 0xFFFF {
            self.refused_absent_writes = self.refused_absent_writes.saturating_add(1);
            return true;
        }
        if self.is_bridge(bdf) {
            self.refused_bridge_writes = self.refused_bridge_writes.saturating_add(1);
            return true;
        }
        false
    }

    /// A write can acknowledge or mask a device's interrupt. If the cache
    /// currently says "asserted", it must not outlive the write, or the ISR
    /// that just cleared its source would be re-entered on a stale level
    /// (a storm). The "few calls" bound below is in `intx_levels` calls, not
    /// time. It is only as fast as the board polls: `MachineBus` polls once
    /// per raster line crossed (~64 us of emulated time), which makes it a
    /// fraction of a millisecond of guest time; a board that polls less
    /// often stretches it accordingly (nothing here can pin that). If it says "idle", a write can only make it *late* (the
    /// next refresh sees a new assertion), never wrong in a way that
    /// re-enters an ISR, so the refresh is merely brought forward to within
    /// a few calls: doorbell-heavy drivers would otherwise force a full poll
    /// per write.
    fn note_write(&mut self) {
        if self.cached_levels != 0 {
            self.calls_until_refresh = 0;
        } else {
            // A write may have *raised* an interrupt. Bound how long that
            // can go unseen to a few polls, while still costing at most one
            // full poll per few calls however fast the writes come.
            self.calls_until_refresh = self.calls_until_refresh.min(4);
        }
    }

    /// Where `INTx Disable` is in an access to config space, if it is part of it.
    fn intx_disable_in(offset: u16, width: AccessWidth) -> Option<u32> {
        match (offset, width) {
            (OFF_COMMAND, AccessWidth::W16 | AccessWidth::W32) => Some(COMMAND_INTX_DISABLE),
            (o, AccessWidth::W8) if o == OFF_COMMAND + 1 => Some(COMMAND_INTX_DISABLE >> 8),
            _ => None,
        }
    }

    fn cfg_write(&mut self, bdf: Bdf, offset: u16, width: AccessWidth, value: u32) {
        let Some(addr) = self.config_addr(bdf, offset, width) else {
            return;
        };
        // Config *reads* of a bridge are fine (enumeration needs them);
        // *writes* are refused. See the module docs.
        if self.must_refuse_write(bdf) {
            return;
        }
        self.mmio.write(addr, width, value);
        if let Some(bit) = Self::intx_disable_in(offset, width) {
            for f in &mut self.functions[..self.function_count] {
                if f.bdf == bdf && f.host_line.is_some() {
                    f.disabled = value & bit != 0;
                    self.calls_until_lines = 0;
                }
            }
        }
        self.note_write();
    }

    /// Whether `[addr, addr + bytes)` lies wholly inside one allowed window
    /// and is naturally aligned.
    fn mem_allowed(&self, addr: u64, width: AccessWidth) -> bool {
        let bytes = width.bytes() as u64;
        if addr & (bytes - 1) != 0 {
            return false;
        }
        let Some(end) = addr.checked_add(bytes) else {
            return false;
        };
        self.windows().iter().any(|w| {
            // `new` guaranteed base + len does not wrap.
            addr >= w.base && end <= w.base + w.len
        })
    }

    /// Learn which functions have an interrupt pin. Bus range is whatever
    /// the region covers; the table is capped, so a hostile or huge bus
    /// cannot overflow it (functions past the cap are simply not polled).
    fn enumerate(&mut self) {
        let (start, end) = (self.region.start_bus, self.region.end_bus);
        for bus in start..=end {
            for device in 0u8..32 {
                let f0 = Bdf {
                    bus,
                    device,
                    function: 0,
                };
                if self.cfg_read(f0, OFF_VENDOR, AccessWidth::W16) == 0xFFFF {
                    continue;
                }
                let multi = self.cfg_read(f0, OFF_HEADER_TYPE, AccessWidth::W8) & 0x80 != 0;
                for function in 0u8..(if multi { 8 } else { 1 }) {
                    let bdf = Bdf {
                        bus,
                        device,
                        function,
                    };
                    if self.cfg_read(bdf, OFF_VENDOR, AccessWidth::W16) == 0xFFFF {
                        continue;
                    }
                    let pin = self.cfg_read(bdf, OFF_INT_PIN, AccessWidth::W8);
                    if (1..=4).contains(&pin) {
                        if self.function_count < MAX_FUNCTIONS {
                            self.functions[self.function_count] = IntxFunction {
                                bdf,
                                line: (pin - 1) as u8,
                                ..NO_FUNCTION
                            };
                            self.function_count += 1;
                        } else {
                            self.functions_truncated = true;
                        }
                    }
                }
            }
            if bus == 255 {
                break; // `start..=end` with end = 255 must terminate
            }
        }
    }

    fn poll_intx(&mut self) -> u32 {
        let mut levels = 0u32;
        for i in 0..self.function_count {
            let IntxFunction {
                bdf,
                line,
                host_line,
                ..
            } = self.functions[i];
            if host_line.is_some() {
                continue;
            }
            let status = self.cfg_read(bdf, OFF_STATUS, AccessWidth::W16);
            let command = self.cfg_read(bdf, OFF_COMMAND, AccessWidth::W16);
            // An absent function reads all-ones: do not mistake that for
            // an asserted line.
            if status != 0xFFFF && status & STATUS_INTX != 0 && command & COMMAND_INTX_DISABLE == 0
            {
                levels |= 1 << line;
            }
        }
        levels
    }

    /// As [`Self::poll_intx`], for the functions on the host's lines.
    fn poll_lines(&mut self) -> u32 {
        let Some(lines) = self.lines else {
            return 0;
        };
        let mut up = None;
        let mut levels = 0;
        for i in 0..self.function_count {
            let IntxFunction {
                bdf,
                line,
                host_line: Some(host_line),
                disabled: false,
                ..
            } = self.functions[i]
            else {
                continue;
            };
            // A driver's write may still be on its way to the card. Reading from the card
            // waits for it, so that the line is not found up after its acknowledgement.
            if self.cached_lines >> line & 1 != 0 {
                self.cfg_read(bdf, OFF_VENDOR, AccessWidth::W16);
                up = None;
            }
            if *up.get_or_insert_with(lines.levels) >> host_line & 1 != 0 {
                levels |= 1 << line;
            }
        }
        levels
    }

    /// Look at the host's lines if it is time to.
    fn refresh_lines(&mut self) {
        if self.calls_until_lines != 0 {
            self.calls_until_lines -= 1;
            return;
        }
        let levels = self.poll_lines();
        let rose = levels & !self.cached_lines;
        self.line_interrupts = self.line_interrupts.saturating_add(rose.count_ones());
        self.cached_lines = levels;
        // While one is up, look every time: the line may take a moment to fall. And it may
        // be a newer function that pulls it, which only its STATUS tells.
        if rose != 0 {
            self.calls_until_refresh = 0;
        } else if levels != 0 {
            self.calls_until_refresh = self.calls_until_refresh.min(4);
        }
        self.calls_until_lines = if levels == 0 { LINE_REFRESH_CALLS } else { 0 };
    }
}

impl<M: Mmio> PciBackend for EcamBackend<M> {
    /// Takes bus mastering and INTx from every function the guest was given, so that none
    /// writes to memory or interrupts until its driver starts it again. I/O BARs go back
    /// where [`Self::set_ports`] found them. The rest is left
    /// to that driver: a function's own reset would lose the BARs firmware assigned.
    ///
    /// Does nothing without [`Self::confine_guest_to_bus`]: firmware may still drive some
    /// of the functions then, such as the one the guest's own disk is on, and nothing
    /// says which.
    fn reset(&mut self) {
        let shielded = self.shield.as_ref().map(|s| s.bdf);
        // A guest stopped in the middle of sizing is not to find the size as the address.
        self.shield(shielded);
        self.restore_port_bars();
        if let Some(controller) = &mut self.i8042 {
            controller.quiet();
        }
        for n in 0..=u16::MAX {
            let Some(bdf) = self.guest_function(n).filter(|b| Some(*b) != shielded) else {
                continue;
            };
            let command = self.cfg_read(bdf, OFF_COMMAND, AccessWidth::W16);
            let quiet = command & !COMMAND_BUS_MASTER | COMMAND_INTX_DISABLE;
            self.cfg_write(bdf, OFF_COMMAND, AccessWidth::W16, quiet);
        }
        self.calls_until_refresh = 0;
    }

    fn shield(&mut self, function: Option<Bdf>) {
        self.shield = function.map(|bdf| Shield {
            bdf,
            sizes: Default::default(),
        });
    }

    fn config_read(&mut self, bdf: Bdf, offset: u16, width: AccessWidth) -> u32 {
        if self.is_hidden(bdf) {
            return all_ones(width);
        }
        let size = self
            .shield
            .as_ref()
            .filter(|s| s.bdf == bdf && width == AccessWidth::W32)
            .and_then(|s| s.sizes[Shield::bar(offset)?]);
        if let Some(size) = size {
            return size;
        }
        let value = self.cfg_read(bdf, offset, width);
        match Self::intx_disable_in(offset, width) {
            Some(bit) if self.is_disabled(bdf) => value | bit,
            _ => value,
        }
    }

    fn config_write(&mut self, bdf: Bdf, offset: u16, width: AccessWidth, value: u32) {
        if self.is_hidden(bdf) {
            self.refused_hidden_writes = self.refused_hidden_writes.saturating_add(1);
            return;
        }
        if self.shield.as_ref().is_some_and(|s| s.bdf == bdf) {
            return self.shielded_write(bdf, offset, width, value);
        }
        self.cfg_write(bdf, offset, width, value);
    }

    fn mem_read(&mut self, addr: u64, width: AccessWidth) -> u32 {
        if self.mem_allowed(addr, width) {
            self.mmio.read(addr, width)
        } else {
            all_ones(width)
        }
    }

    fn mem_write(&mut self, addr: u64, width: AccessWidth, value: u32) {
        if self.mem_allowed(addr, width) {
            self.mmio.write(addr, width, value);
            self.note_write();
        }
    }

    fn has_ports(&self) -> bool {
        self.port_ranges[..self.port_range_count]
            .iter()
            .any(|r| r.open)
    }

    fn has_i8042(&self) -> bool {
        self.i8042.is_some()
    }

    fn i8042_interrupt(&mut self) -> bool {
        self.i8042.as_mut().is_some_and(I8042::interrupt)
    }

    fn port_read(&mut self, port: u16, width: AccessWidth) -> u32 {
        if let (Some(controller), true) = (&mut self.i8042, I8042::takes(port, width)) {
            return controller.read(port);
        }
        match self.ports_for(port, width) {
            Some(ports) => (ports.read)(port, width),
            None => all_ones(width),
        }
    }

    fn port_write(&mut self, port: u16, width: AccessWidth, value: u32) {
        if let (Some(controller), true) = (&mut self.i8042, I8042::takes(port, width)) {
            return controller.write(port, value);
        }
        if let Some(ports) = self.ports_for(port, width) {
            (ports.write)(port, width, value);
            self.note_write();
        }
    }

    fn host_layout(&mut self) -> Option<HostLayout> {
        self.layout
    }

    /// A real bus: a device DMAs the host's own physical addresses, which
    /// are not the 68k's guest addresses (the guest's RAM is a host buffer
    /// somewhere), so the guest must translate. Assumes physical memory is
    /// identity-mapped and no IOMMU intervenes -- true under UEFI on q35 and
    /// on bare metal; a VFIO/IOMMU host would return the IOVA instead.
    fn dma_mapped(&self) -> bool {
        true
    }

    fn dma_bus_base(&mut self, guest_base: u32, len: u32, host_addr: u64) -> Option<u64> {
        let _ = (guest_base, len);
        Some(host_addr)
    }

    fn message_target(&self) -> Option<MessageTarget> {
        self.messages.map(|(target, _)| target)
    }

    fn take_messages(&mut self) -> u32 {
        self.messages.map_or(0, |(_, take)| take())
    }

    fn intx_levels(&mut self) -> u32 {
        self.refresh_lines();
        if self.calls_until_refresh == 0 {
            self.cached_levels = self.poll_intx();
            self.calls_until_refresh = INTX_REFRESH_CALLS;
        } else {
            self.calls_until_refresh -= 1;
        }
        self.cached_levels | self.cached_lines
    }

    fn line_interrupts(&self) -> u32 {
        self.line_interrupts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::vec::Vec;

    const BASE: u64 = 0xB000_0000;

    /// A fake host: config spaces for a few functions behind an ECAM
    /// window, a flat PCI memory area, and a log of every access so tests
    /// can prove what did *not* reach "hardware".
    #[derive(Default)]
    struct Host {
        config: BTreeMap<(u8, u8, u8), [u8; 4096]>,
        mem: BTreeMap<u64, u8>,
        log: Vec<(bool, u64, u32)>, // (is_write, addr, bytes)
        /// Functions older than PCI 2.3: COMMAND bit 10 stays clear.
        old: Vec<(u8, u8, u8)>,
        /// Which bits of a register are always 0, for BARs.
        fixed: BTreeMap<((u8, u8, u8), usize), u32>,
        /// Registers that take no write.
        absent_bars: Vec<((u8, u8, u8), usize)>,
    }

    impl Host {
        fn function(&mut self, bus: u8, dev: u8, func: u8, vendor: u16, pin: u8, multi: bool) {
            let mut c = [0u8; 4096];
            c[0..2].copy_from_slice(&vendor.to_le_bytes());
            c[2..4].copy_from_slice(&0x1234u16.to_le_bytes());
            c[0x0E] = if multi { 0x80 } else { 0 };
            c[0x3D] = pin;
            self.config.insert((bus, dev, func), c);
        }

        fn decode(&self, addr: u64) -> Option<((u8, u8, u8), usize)> {
            let rel = addr.checked_sub(BASE)?;
            if rel >= 256 << 20 {
                return None;
            }
            Some((
                (
                    (rel >> 20) as u8,
                    ((rel >> 15) & 31) as u8,
                    ((rel >> 12) & 7) as u8,
                ),
                (rel & 0xFFF) as usize,
            ))
        }
    }

    struct Fake(std::rc::Rc<std::cell::RefCell<Host>>);

    impl Mmio for Fake {
        fn read(&mut self, addr: u64, width: AccessWidth) -> u32 {
            let mut h = self.0.borrow_mut();
            h.log.push((false, addr, width.bytes()));
            let n = width.bytes() as usize;
            let mut v = 0u32;
            if let Some((key, off)) = h.decode(addr) {
                let Some(c) = h.config.get(&key) else {
                    return all_ones(width); // absent function: master abort
                };
                for i in 0..n {
                    v |= (c[off + i] as u32) << (8 * i);
                }
            } else {
                for i in 0..n {
                    v |= (*h.mem.get(&(addr + i as u64)).unwrap_or(&0xAA) as u32) << (8 * i);
                }
            }
            v
        }

        fn write(&mut self, addr: u64, width: AccessWidth, value: u32) {
            let mut h = self.0.borrow_mut();
            h.log.push((true, addr, width.bytes()));
            if h.decode(addr).is_some_and(|at| h.absent_bars.contains(&at)) {
                return;
            }
            let fixed = h.decode(addr).and_then(|at| h.fixed.get(&at).copied());
            // An I/O BAR's bit 0 is always 1.
            let value = fixed.map_or(value, |f| value & !f | 1);
            for i in 0..width.bytes() as usize {
                let mut b = (value >> (8 * i)) as u8;
                if let Some((key, off)) = h.decode(addr) {
                    if off + i == 5 && h.old.contains(&key) {
                        b &= !0x04;
                    }
                    if let Some(c) = h.config.get_mut(&key) {
                        c[off + i] = b;
                    }
                } else {
                    h.mem.insert(addr + i as u64, b);
                }
            }
        }
    }

    fn region() -> EcamRegion {
        EcamRegion {
            base: BASE,
            segment: 0,
            start_bus: 0,
            end_bus: 255,
        }
    }

    const WIN: MemWindow = MemWindow {
        base: 0x8000_0000,
        len: 0x1000_0000,
    };

    fn backend(host: Host) -> (EcamBackend<Fake>, std::rc::Rc<std::cell::RefCell<Host>>) {
        let h = std::rc::Rc::new(std::cell::RefCell::new(host));
        (EcamBackend::new(Fake(h.clone()), region(), &[WIN]), h)
    }

    fn bdf(bus: u8, device: u8, function: u8) -> Bdf {
        Bdf {
            bus,
            device,
            function,
        }
    }

    #[test]
    fn a_window_without_a_hole_is_its_bigger_part() {
        let w = |base, len| MemWindow { base, len };
        let all = w(0x1000, 0x1000);
        assert_eq!(all.without(w(0x3000, 0x100)), Some(all)); // elsewhere
        assert_eq!(all.without(w(0x2000, 0x100)), Some(all)); // just after
        assert_eq!(all.without(w(0x0F00, 0x100)), Some(all)); // just before
        assert_eq!(all.without(w(0x1000, 0x400)), Some(w(0x1400, 0xC00)));
        assert_eq!(all.without(w(0x1C00, 0x1000)), Some(w(0x1000, 0xC00)));
        assert_eq!(all.without(w(0x1200, 0x100)), Some(w(0x1300, 0xD00)));
        assert_eq!(all.without(w(0x0800, 0x2000)), None);
        assert_eq!(all.without(w(0x1800, u64::MAX)), Some(w(0x1000, 0x800)));
        assert_eq!(w(0x1000, 0).without(w(0, 1)), None);
    }

    #[test]
    fn config_reads_and_writes_use_the_ecam_address_and_native_values() {
        let mut host = Host::default();
        host.function(0, 3, 0, 0x8086, 1, false);
        let (mut b, h) = backend(host);
        assert_eq!(
            b.config_read(bdf(0, 3, 0), 0, AccessWidth::W32),
            0x1234_8086
        );
        assert_eq!(b.config_read(bdf(0, 3, 0), 0, AccessWidth::W16), 0x8086);
        assert_eq!(b.config_read(bdf(0, 3, 0), 3, AccessWidth::W8), 0x12);
        b.config_write(bdf(0, 3, 0), 0x10, AccessWidth::W32, 0xFEED_0000);
        assert_eq!(
            b.config_read(bdf(0, 3, 0), 0x10, AccessWidth::W32),
            0xFEED_0000
        );
        // the address really was base + dev<<15
        assert!(h
            .borrow()
            .log
            .iter()
            .any(|&(w, a, _)| w && a == BASE + (3 << 15) + 0x10));
    }

    #[test]
    fn absent_functions_read_all_ones_from_the_hardware_itself() {
        let (mut b, _) = backend(Host::default());
        assert_eq!(
            b.config_read(bdf(0, 9, 0), 0, AccessWidth::W32),
            0xFFFF_FFFF
        );
        assert_eq!(b.config_read(bdf(0, 9, 0), 0, AccessWidth::W16), 0xFFFF);
    }

    #[test]
    fn nonsense_config_addresses_fail_closed_without_touching_hardware() {
        let mut host = Host::default();
        host.function(0, 3, 0, 0x8086, 1, false);
        let h = std::rc::Rc::new(std::cell::RefCell::new(host));
        let mut b = EcamBackend::new(
            Fake(h.clone()),
            EcamRegion {
                base: BASE,
                segment: 0,
                start_bus: 4,
                end_bus: 8,
            },
            &[],
        );
        h.borrow_mut().log.clear();
        // bus outside the region, device/function out of range, offset past
        // 4 KB, misaligned, straddling the end
        for (b_, off, w) in [
            (bdf(3, 0, 0), 0u16, AccessWidth::W32),
            (bdf(9, 0, 0), 0, AccessWidth::W32),
            (bdf(5, 32, 0), 0, AccessWidth::W32),
            (bdf(5, 0, 8), 0, AccessWidth::W32),
            (bdf(5, 0, 0), 4096, AccessWidth::W32),
            (bdf(5, 0, 0), 2, AccessWidth::W32),
            (bdf(5, 0, 0), 1, AccessWidth::W16),
            (bdf(5, 0, 0), 4094, AccessWidth::W32),
        ] {
            assert_eq!(b.config_read(b_, off, w), all_ones(w), "{b_:?} {off} {w:?}");
            b.config_write(b_, off, w, 0x1234_5678);
        }
        assert!(h.borrow().log.is_empty(), "nothing may reach the hardware");
        // and the in-range bus is addressed relative to start_bus
        // (the fake keys config spaces by bus relative to the window start)
        h.borrow_mut().function(2, 1, 0, 0x1AF4, 1, false);
        assert_eq!(b.config_read(bdf(6, 1, 0), 0, AccessWidth::W16), 0x1AF4);
        assert!(h
            .borrow()
            .log
            .iter()
            .any(|&(w, a, _)| !w && a == BASE + (2 << 20) + (1 << 15)));
    }

    #[test]
    fn memory_access_is_confined_to_the_allow_list() {
        let (mut b, h) = backend(Host::default());
        h.borrow_mut().log.clear();
        // outside every window: RAM-ish, below, above, ECAM itself
        for addr in [0x1000u64, 0x7FFF_FFFC, 0x9000_0000, BASE, u64::MAX - 3, 0] {
            assert_eq!(b.mem_read(addr, AccessWidth::W32), 0xFFFF_FFFF, "{addr:#x}");
            b.mem_write(addr, AccessWidth::W32, 0xDEAD_BEEF);
        }
        assert!(h.borrow().log.is_empty(), "nothing may reach the hardware");
        // inside a window it goes through, at the natural width
        b.mem_write(0x8000_0010, AccessWidth::W32, 0x1122_3344);
        assert_eq!(b.mem_read(0x8000_0010, AccessWidth::W32), 0x1122_3344);
        assert_eq!(b.mem_read(0x8000_0011, AccessWidth::W8), 0x33);
        // a window's last byte is reachable, one past is not, and an access
        // that would straddle the end is refused whole
        assert_ne!(b.mem_read(0x8FFF_FFFF, AccessWidth::W8), 0xFFFF_FFFF);
        assert_eq!(b.mem_read(0x9000_0000, AccessWidth::W8), 0xFF);
        assert_eq!(b.mem_read(0x8FFF_FFFE, AccessWidth::W32), 0xFFFF_FFFF);
        // misaligned accesses fail closed
        assert_eq!(b.mem_read(0x8000_0002, AccessWidth::W32), 0xFFFF_FFFF);
        assert_eq!(b.mem_read(0x8000_0001, AccessWidth::W16), 0xFFFF);
    }

    #[test]
    fn degenerate_windows_are_ignored_and_the_list_is_capped() {
        let host = std::rc::Rc::new(std::cell::RefCell::new(Host::default()));
        let wins = [
            MemWindow { base: 0, len: 0 },
            MemWindow {
                base: u64::MAX - 5,
                len: 100, // wraps
            },
            MemWindow {
                base: 0x8000_0000,
                len: 0x100,
            },
        ];
        let b = EcamBackend::new(Fake(host.clone()), region(), &wins);
        assert_eq!(b.windows().len(), 1);
        let many = [MemWindow {
            base: 0x1000,
            len: 16,
        }; MAX_WINDOWS + 4];
        let b = EcamBackend::new(Fake(host), region(), &many);
        assert_eq!(b.windows().len(), MAX_WINDOWS);
    }

    #[test]
    fn a_hidden_function_is_absent_to_the_guest_but_not_to_the_host() {
        let mut host = Host::default();
        host.function(0, 1, 0, 0x1AF4, 1, false); // INTA, host-owned
        host.function(0, 2, 0, 0x1AF4, 2, false); // INTB, the guest's
        let (mut b, h) = backend(host);
        assert_eq!(b.polled_functions(), 2);
        assert!(b.hide(bdf(0, 1, 0)));
        assert!(b.hide(bdf(0, 1, 0)), "hiding twice is fine");
        assert!(b.is_hidden(bdf(0, 1, 0)) && !b.is_hidden(bdf(0, 2, 0)));
        assert_eq!(b.polled_functions(), 1, "no longer polled for INTx");

        assert_eq!(b.config_read(bdf(0, 1, 0), 0, AccessWidth::W32), u32::MAX);
        assert_eq!(b.config_read(bdf(0, 1, 0), 0, AccessWidth::W16), 0xFFFF);
        assert_eq!(b.config_read(bdf(0, 2, 0), 0, AccessWidth::W16), 0x1AF4);
        assert_eq!(
            b.host_config_read(bdf(0, 1, 0), 0, AccessWidth::W16),
            0x1AF4
        );

        b.config_write(bdf(0, 1, 0), 0x60, AccessWidth::W32, 7);
        assert_eq!(
            h.borrow().config[&(0, 1, 0)][0x60],
            0,
            "never reached the device"
        );
        assert_eq!(b.refused_hidden_writes(), 1);
        assert_eq!(b.refused_bridge_writes() + b.refused_absent_writes(), 0);

        // Its INTx line is the host's: asserted, it does not reach the guest.
        h.borrow_mut().config.get_mut(&(0, 1, 0)).unwrap()[0x06] = 0x08;
        assert_eq!(b.intx_levels(), 0);
    }

    #[test]
    fn controllers_of_internal_disks_are_told_by_their_class() {
        let mut host = Host::default();
        // SATA, NVMe, RAID (which hides NVMe disks on some laptops), SCSI, SD and eMMC.
        let disks = [0x0106, 0x0108, 0x0104, 0x0100, 0x0805];
        // USB, a network card, a base peripheral that is no SD, a display, and one from before classes.
        let others = [0x0C03, 0x0200, 0x0880, 0x0300, 0x0000];
        for (at, class) in (0..).zip(disks.into_iter().chain(others)) {
            host.function(0, at, 0, 0x8086, 1, false);
            let config = host.config.get_mut(&(0, at, 0)).unwrap();
            (config[0x0A], config[0x0B]) = (class as u8, (class >> 8) as u8);
        }
        let (mut b, _) = backend(host);
        for at in 0..10 {
            assert_eq!(b.is_disk_controller(bdf(0, at, 0)), at < 5, "{at}");
        }
        assert!(!b.is_disk_controller(bdf(0, 20, 0)), "nothing there");
    }

    #[test]
    fn a_guest_confined_to_one_bus_sees_and_hears_nothing_else() {
        let mut host = Host::default();
        host.function(0, 1, 0, 0x1AF4, 1, false); // the guest's
        host.function(1, 0, 0, 0x1AF4, 2, false); // behind a root port
        let (mut b, h) = backend(host);
        assert_eq!(b.polled_functions(), 2);
        b.confine_guest_to_bus(0);
        assert_eq!(b.polled_functions(), 1);
        assert!(b.is_hidden(bdf(1, 0, 0)) && !b.is_hidden(bdf(0, 1, 0)));
        assert_eq!(b.config_read(bdf(1, 0, 0), 0, AccessWidth::W16), 0xFFFF);
        assert_eq!(b.config_read(bdf(0, 1, 0), 0, AccessWidth::W16), 0x1AF4);
        assert_eq!(
            b.host_config_read(bdf(1, 0, 0), 0, AccessWidth::W16),
            0x1AF4
        );
        b.config_write(bdf(1, 0, 0), 0x60, AccessWidth::W32, 7);
        assert_eq!(h.borrow().config[&(1, 0, 0)][0x60], 0);
        assert_eq!(b.refused_hidden_writes(), 1);
        h.borrow_mut().config.get_mut(&(1, 0, 0)).unwrap()[0x06] = 0x08;
        assert_eq!(b.intx_levels(), 0, "its INTx is the host's");
        // The hide list is untouched and still usable.
        assert!(b.hide(bdf(0, 1, 0)));
    }

    #[test]
    fn a_shielded_function_works_on_while_the_guest_sizes_its_bars() {
        const GPU: (u8, u8, u8) = (0, 1, 0);
        let mut host = Host::default();
        host.function(0, 1, 0, 0x1AF4, 0, false);
        let c = host.config.get_mut(&GPU).unwrap();
        c[0x04] = 0x06;
        c[0x10..0x14].copy_from_slice(&0x8000_0000u32.to_le_bytes());
        // 64 KB. The fake sets bit 0 as well, as in an I/O BAR.
        host.fixed.insert((GPU, 0x10), 0xFFFF);
        let (mut b, h) = backend(host);
        let at = bdf(0, 1, 0);
        let hardware = |h: &std::cell::RefCell<Host>| {
            let c = &h.borrow().config[&GPU];
            (
                c[0x04],
                u32::from_le_bytes(c[0x10..0x14].try_into().unwrap()) & !1,
            )
        };
        b.shield(Some(at));
        b.config_write(at, OFF_COMMAND, AccessWidth::W16, 0);
        assert_eq!(hardware(&h), (6, 0x8000_0000));
        b.config_write(at, OFF_BAR0, AccessWidth::W32, u32::MAX);
        assert_eq!(hardware(&h), (6, 0x8000_0000));
        assert_eq!(b.config_read(at, OFF_BAR0, AccessWidth::W32), 0xFFFF_0001);
        b.config_write(at, OFF_BAR0, AccessWidth::W32, 0x9000_0000);
        assert_eq!(hardware(&h), (6, 0x8000_0000));
        assert_eq!(
            b.config_read(at, OFF_BAR0, AccessWidth::W32) & !1,
            0x8000_0000
        );
        b.config_write(at, OFF_BAR0, AccessWidth::W32, u32::MAX);
        b.reset();
        let after = b.config_read(at, OFF_BAR0, AccessWidth::W32);
        assert_eq!(after & !1, 0x8000_0000, "a reset in between");
        b.config_write(at, 0x60, AccessWidth::W16, 3);
        assert_eq!(h.borrow().config[&GPU][0x60], 0, "it may put it to sleep");
        // INTx is not what the host uses.
        b.config_write(at, OFF_COMMAND, AccessWidth::W16, COMMAND_INTX_DISABLE);
        assert_eq!(h.borrow().config[&GPU][0x04..0x06], [6, 4]);
        b.config_write(at, OFF_COMMAND + 1, AccessWidth::W8, 0);
        assert_eq!(h.borrow().config[&GPU][0x04..0x06], [6, 0]);

        b.shield(None);
        b.config_write(at, OFF_COMMAND, AccessWidth::W16, 0);
        assert_eq!(hardware(&h), (0, 0x8000_0000));
    }

    #[test]
    fn reset_stops_the_guests_functions_and_no_others() {
        let mut host = Host::default();
        host.function(0, 1, 0, 0x1AF4, 1, false); // the guest's
        host.function(0, 2, 0, 0x1AF4, 1, false); // hidden: the host uses it
        host.function(0, 3, 0, 0x8086, 0, false); // a bridge
        host.function(1, 0, 0, 0x1AF4, 2, false); // behind a root port
        host.config.get_mut(&(0, 3, 0)).unwrap()[0x0B] = 0x06;
        for c in host.config.values_mut() {
            c[0x04] = 0x06;
            c[0x10..0x14].copy_from_slice(&0x8000_0000u32.to_le_bytes());
        }
        let (mut b, h) = backend(host);
        let commands = |h: &std::cell::RefCell<Host>| {
            h.borrow()
                .config
                .values()
                .map(|c| (c[0x04], c[0x05]))
                .collect::<Vec<_>>()
        };
        b.reset();
        assert_eq!(commands(&h), [(6, 0); 4], "firmware may still have them");
        b.confine_guest_to_bus(0);
        assert!(b.hide(bdf(0, 2, 0)));
        b.reset();
        // Functions in the order 0:1, 0:2, 0:3, 1:0.
        assert_eq!(commands(&h), [(2, 4), (6, 0), (6, 0), (6, 0)]);
        assert_eq!(h.borrow().config[&(0, 1, 0)][0x13], 0x80, "the BAR stays");
        h.borrow_mut().config.get_mut(&(0, 1, 0)).unwrap()[0x04..0x06].copy_from_slice(&[6, 0]);
        b.shield(Some(bdf(0, 1, 0)));
        b.reset();
        assert_eq!(commands(&h), [(6, 0); 4], "the host uses that one itself");

        // What answers without a function 0 is not there.
        let mut host = Host::default();
        host.function(0, 1, 3, 0x1AF4, 0, false);
        host.function(0, 2, 0, 0x1AF4, 0, false);
        for c in host.config.values_mut() {
            c[0x04] = 0x06;
        }
        let (mut b, h) = backend(host);
        b.confine_guest_to_bus(0);
        b.reset();
        assert_eq!(commands(&h), [(6, 0), (2, 4)]);
    }

    #[test]
    fn room_is_found_beside_what_is_taken_and_aligned() {
        let w = |base, len| MemWindow { base, len };
        let window = w(0x8000_0000, 0x10_0000);
        assert_eq!(find_room(window, &[], 0x4000), Some(0x8000_0000));
        // In any order; the gap at 0x80003000 is too small, that at 0x80005000 not aligned.
        let taken = [w(0x8000_4000, 0x1000), w(0x8000_0000, 0x3000)];
        assert_eq!(find_room(window, &taken, 0x4000), Some(0x8000_8000));
        assert_eq!(find_room(window, &taken, 0x1000), Some(0x8000_3000));
        assert_eq!(find_room(window, &taken, 0x10_0000), None);
        assert_eq!(find_room(window, &[w(0, u64::MAX)], 0x1000), None);
        assert_eq!(find_room(window, &[], 0x3000), None, "not a BAR's size");
        assert_eq!(find_room(window, &[], 0), None);
        let across = w(0xFFFF_F000, 0x1_0000);
        assert_eq!(find_room(across, &[], 0x1000), Some(0xFFFF_F000));
        assert_eq!(find_room(across, &[], 0x2000), None, "past 4 GiB");
        assert_eq!(find_room(w(u64::MAX, 1), &[], 0x1000), None);
    }

    #[test]
    fn a_64_bit_bar_moves_and_nothing_else_does() {
        let mut host = Host::default();
        host.function(0, 3, 0, 0x1AF4, 1, false);
        let c = host.config.get_mut(&(0, 3, 0)).unwrap();
        c[0x04] = 6;
        c[0x14..0x18].copy_from_slice(&0x8115_5000u32.to_le_bytes());
        c[0x20..0x28].copy_from_slice(&0xC0_0000_400Cu64.to_le_bytes());
        let (mut b, _) = backend(host);
        let f = bdf(0, 3, 0);
        assert!(!b.move_bar(f, 0x14, 0x8000_0000), "a 32-bit BAR");
        assert!(!b.move_bar(f, 0x24, 0x8000_0000), "its upper half");
        assert!(!b.move_bar(f, 0x20, 0x8000_0004));
        assert!(!b.move_bar(bdf(0, 4, 0), 0x20, 0x8000_0000), "nobody there");
        assert!(b.move_bar(f, 0x20, 0x8000_4000));
        assert_eq!(b.config_read(f, 0x20, AccessWidth::W32), 0x8000_400C);
        assert_eq!(b.config_read(f, 0x24, AccessWidth::W32), 0);
        assert_eq!(b.config_read(f, 0x14, AccessWidth::W32), 0x8115_5000);
        assert_eq!(b.config_read(f, 0x04, AccessWidth::W16), 6);
    }

    /// The board says where messages go and which have come; this only passes it on.
    #[test]
    fn messages_are_the_boards_to_take() {
        let (mut b, _) = backend(Host::default());
        assert_eq!(b.message_target(), None);
        assert_eq!(b.take_messages(), 0);
        let target = MessageTarget {
            address: 0xFEE0_0000,
            data: 0xA0,
            count: 32,
        };
        b.set_messages(target, || 0b101);
        assert_eq!(b.message_target(), Some(target));
        assert_eq!(b.take_messages(), 0b101);
    }

    #[test]
    fn the_hidden_list_is_capped_and_says_so() {
        let (mut b, _) = backend(Host::default());
        for dev in 0..MAX_HIDDEN as u8 {
            assert!(b.hide(bdf(0, dev, 0)));
        }
        assert!(!b.hide(bdf(1, 0, 0)), "full: refused, not silently dropped");
        assert!(!b.is_hidden(bdf(1, 0, 0)));
    }

    #[test]
    fn enumeration_finds_pins_including_multifunction_and_is_capped() {
        let mut host = Host::default();
        host.function(0, 1, 0, 0x1AF4, 1, false); // INTA
        host.function(0, 2, 0, 0x8086, 3, true); // INTC, multifunction
        host.function(0, 2, 1, 0x8086, 0, false); // no pin
        host.function(0, 2, 5, 0x8086, 4, false); // INTD
        host.function(0, 4, 0, 0x1234, 7, false); // bogus pin: ignored
        let (b, _) = backend(host);
        assert_eq!(b.polled_functions(), 3);

        let mut many = Host::default();
        for dev in 0..32u8 {
            for bus in 0..4u8 {
                many.function(bus, dev, 0, 0x1AF4, 1, false);
            }
        }
        let (b, _) = backend(many);
        assert_eq!(b.polled_functions(), MAX_FUNCTIONS);
    }

    #[test]
    fn intx_follows_status_bit_3_masked_by_command_bit_10_and_is_cached() {
        let mut host = Host::default();
        host.function(0, 1, 0, 0x1AF4, 1, false);
        host.function(0, 2, 0, 0x8086, 3, false);
        let (mut b, h) = backend(host);
        assert_eq!(b.intx_levels(), 0);

        let set_status = |dev: u8, v: u16| {
            let mut h = h.borrow_mut();
            let c = h.config.get_mut(&(0, dev, 0)).unwrap();
            c[6..8].copy_from_slice(&v.to_le_bytes());
        };
        set_status(1, 0x0008);
        set_status(2, 0x0008);
        // Not yet refreshed: the cache holds the old (idle) answer...
        for _ in 0..INTX_REFRESH_CALLS {
            assert_eq!(b.intx_levels(), 0);
        }
        // ...then the next poll sees both lines: INTA and INTC.
        assert_eq!(b.intx_levels(), 0b0101);
        // COMMAND.INTx-disable on function 1 masks INTA.
        {
            let mut h = h.borrow_mut();
            let c = h.config.get_mut(&(0, 1, 0)).unwrap();
            c[4..6].copy_from_slice(&0x0400u16.to_le_bytes());
        }
        for _ in 0..INTX_REFRESH_CALLS {
            b.intx_levels();
        }
        assert_eq!(b.intx_levels(), 0b0100);
        // Deasserting is seen after the next refresh too.
        set_status(2, 0);
        for _ in 0..INTX_REFRESH_CALLS {
            b.intx_levels();
        }
        assert_eq!(b.intx_levels(), 0);
    }

    #[test]
    fn config_writes_to_bridges_are_refused_but_reads_are_not() {
        let mut host = Host::default();
        host.function(0, 0, 0, 0x8086, 0, false); // host bridge
        host.function(0, 3, 0, 0x8086, 1, false); // ordinary device
        {
            // class 06:00 (bridge) at offset 0x0B
            host.config.get_mut(&(0, 0, 0)).unwrap()[0x0B] = 0x06;
            host.config.get_mut(&(0, 3, 0)).unwrap()[0x0B] = 0x01;
        }
        let (mut b, h) = backend(host);
        assert_eq!(b.config_read(bdf(0, 0, 0), 0, AccessWidth::W16), 0x8086);
        assert_eq!(b.refused_bridge_writes(), 0);
        h.borrow_mut().log.clear();
        b.config_write(bdf(0, 0, 0), 0x60, AccessWidth::W32, 0xDEAD_0000);
        assert_eq!(
            b.refused_bridge_writes(),
            1,
            "refusal is counted, not silent"
        );
        assert!(
            h.borrow().log.iter().all(|&(w, _, _)| !w),
            "no write may reach a bridge"
        );
        assert_eq!(h.borrow().config[&(0, 0, 0)][0x60], 0);
        // an ordinary function is writable
        b.config_write(bdf(0, 3, 0), 0x60, AccessWidth::W32, 0x1234_5678);
        assert_eq!(h.borrow().config[&(0, 3, 0)][0x60], 0x78);
    }

    #[test]
    fn a_register_write_invalidates_the_intx_cache_so_an_ack_is_seen_at_once() {
        let mut host = Host::default();
        host.function(0, 1, 0, 0x1AF4, 1, false);
        let (mut b, h) = backend(host);
        h.borrow_mut().config.get_mut(&(0, 1, 0)).unwrap()[6] = 0x08; // asserted
        for _ in 0..=INTX_REFRESH_CALLS {
            b.intx_levels();
        }
        assert_eq!(b.intx_levels(), 1, "cached asserted");
        // The ISR clears the source (here: the fake's status) and writes a
        // register to acknowledge; the very next read must see the line low.
        h.borrow_mut().config.get_mut(&(0, 1, 0)).unwrap()[6] = 0;
        b.mem_write(0x8000_0000, AccessWidth::W32, 1);
        assert_eq!(b.intx_levels(), 0, "mem_write invalidates");
        h.borrow_mut().config.get_mut(&(0, 1, 0)).unwrap()[6] = 0x08;
        for _ in 0..=INTX_REFRESH_CALLS {
            b.intx_levels();
        }
        h.borrow_mut().config.get_mut(&(0, 1, 0)).unwrap()[6] = 0;
        b.config_write(bdf(0, 1, 0), 0x3C, AccessWidth::W8, 0);
        assert_eq!(b.intx_levels(), 0, "config_write invalidates");
    }

    #[test]
    fn a_real_class_ff_device_is_writable_but_a_mis_reporting_bridge_is_not() {
        let mut host = Host::default();
        host.function(0, 3, 0, 0x1234, 1, false); // class 0xFF, header type 0
        host.config.get_mut(&(0, 3, 0)).unwrap()[0x0B] = 0xFF;
        host.function(0, 4, 0, 0x8086, 0, false); // type-1 header, class 00
        host.config.get_mut(&(0, 4, 0)).unwrap()[0x0E] = 0x01;
        host.function(0, 5, 0, 0x8086, 0, false); // CardBus layout, class 01
        host.config.get_mut(&(0, 5, 0)).unwrap()[0x0E] = 0x02;
        host.config.get_mut(&(0, 5, 0)).unwrap()[0x0B] = 0x01;
        host.function(0, 6, 0, 0x8086, 0, true); // multifunction bit alone is fine
        host.config.get_mut(&(0, 6, 0)).unwrap()[0x0B] = 0x01;
        let (mut b, h) = backend(host);
        b.config_write(bdf(0, 3, 0), 0x60, AccessWidth::W32, 7);
        assert_eq!(
            h.borrow().config[&(0, 3, 0)][0x60],
            7,
            "class 0xFF is a device"
        );
        b.config_write(bdf(0, 6, 0), 0x60, AccessWidth::W32, 7);
        assert_eq!(
            h.borrow().config[&(0, 6, 0)][0x60],
            7,
            "bit 7 of the header type is not a bridge"
        );
        assert_eq!(b.refused_bridge_writes(), 0);
        b.config_write(bdf(0, 4, 0), 0x60, AccessWidth::W32, 9);
        b.config_write(bdf(0, 5, 0), 0x60, AccessWidth::W32, 9);
        assert_eq!(
            h.borrow().config[&(0, 4, 0)][0x60],
            0,
            "type-1 header refused"
        );
        assert_eq!(
            h.borrow().config[&(0, 5, 0)][0x60],
            0,
            "type-2 header refused"
        );
        assert_eq!(b.refused_bridge_writes(), 2);
    }

    #[test]
    fn a_function_that_does_not_answer_is_not_writable() {
        let mut host = Host::default();
        host.function(0, 3, 0, 0x8086, 1, false);
        host.config.get_mut(&(0, 3, 0)).unwrap()[0x0B] = 0x01;
        let (mut b, h) = backend(host);
        b.config_write(bdf(0, 3, 0), 0x60, AccessWidth::W32, 7);
        assert_eq!(
            h.borrow().config[&(0, 3, 0)][0x60],
            7,
            "readable class: writable"
        );
        // the function vanishes (or the class read transiently fails): the
        // write is refused and counted, not waved through
        h.borrow_mut().config.clear();
        h.borrow_mut().log.clear();
        b.config_write(bdf(0, 3, 0), 0x60, AccessWidth::W32, 9);
        assert!(h.borrow().log.iter().all(|&(w, _, _)| !w));
        assert_eq!(b.refused_absent_writes(), 1);
        assert_eq!(
            b.refused_bridge_writes(),
            0,
            "an empty slot is not a bridge"
        );
        // and a bridge that was never seen at enumeration is still refused
        h.borrow_mut().function(0, 9, 0, 0x8086, 0, false);
        h.borrow_mut().config.get_mut(&(0, 9, 0)).unwrap()[0x0B] = 0x06;
        b.config_write(bdf(0, 9, 0), 0x60, AccessWidth::W32, 9);
        assert_eq!(b.refused_bridge_writes(), 1);
        assert_eq!(b.refused_absent_writes(), 1);
    }

    #[test]
    fn a_write_that_raises_an_interrupt_is_seen_within_a_few_polls() {
        let mut host = Host::default();
        host.function(0, 1, 0, 0x1AF4, 1, false);
        let (mut b, h) = backend(host);
        assert_eq!(b.intx_levels(), 0); // cache idle, next refresh far off
        h.borrow_mut().config.get_mut(&(0, 1, 0)).unwrap()[6] = 0x08; // a doorbell raises it
        b.mem_write(0x8000_0000, AccessWidth::W32, 1);
        let mut seen_after = None;
        for i in 0..=INTX_REFRESH_CALLS {
            if b.intx_levels() == 1 {
                seen_after = Some(i);
                break;
            }
        }
        assert!(matches!(seen_after, Some(n) if n <= 5), "{seen_after:?}");
    }

    #[test]
    fn doorbell_traffic_does_not_force_a_poll_per_write() {
        let mut host = Host::default();
        host.function(0, 1, 0, 0x1AF4, 1, false);
        let (mut b, h) = backend(host);
        assert_eq!(b.intx_levels(), 0);
        h.borrow_mut().log.clear();
        for _ in 0..100 {
            b.mem_write(0x8000_0000, AccessWidth::W32, 1);
            b.intx_levels();
        }
        // 100 write+read pairs. A poll costs 2 hardware config reads (one
        // function); bounded to one poll per few calls, so far fewer than
        // the 200 a poll-per-write design would issue.
        let config_reads = h
            .borrow()
            .log
            .iter()
            .filter(|&&(w, a, _)| !w && (BASE..BASE + (256 << 20)).contains(&a))
            .count();
        assert!(config_reads <= 2 * 100 / 4, "{config_reads} config reads");
        assert!(config_reads > 0, "the refresh must still happen");
    }

    impl Host {
        fn bridge(&mut self, place: (u8, u8, u8), behind: u8) {
            self.function(place.0, place.1, place.2, 0x1B36, 1, false);
            let config = self.config.get_mut(&place).unwrap();
            config[0x0B] = 6;
            config[0x0E] |= 1;
            config[0x19] = behind;
            self.absent_bars.extend([(place, 0x10), (place, 0x14)]);
        }
    }

    /// A card on bus 5 behind two bridges, one beside the first, and one nobody is to have.
    fn host_with_bridges() -> Host {
        let mut host = Host::default();
        host.bridge((0, 1, 0), 2);
        host.bridge((2, 0, 0), 5);
        host.bridge((0, 3, 0), 0); // firmware gave it no bus
        host.bridge((2, 4, 0), 1); // nonsense: a bus before its own
        for card in [(0, 2, 0), (2, 1, 0), (5, 7, 0), (1, 1, 0), (9, 0, 0)] {
            host.function(card.0, card.1, card.2, 0x10EC, 2, false);
            host.config.get_mut(&card).unwrap()[4] = 7;
        }
        host
    }

    #[test]
    fn the_guest_has_the_buses_behind_bridges() {
        let w16 = AccessWidth::W16;
        let mut host = host_with_bridges();
        host.port_bar((5, 7, 0), 0, 0x6000, 0xFF);
        let (mut b, h) = backend(host);
        b.confine_guest_below(0);
        assert_eq!(b.guest_buses().collect::<Vec<_>>(), [0, 2, 5]);
        assert_eq!(b.polled_functions(), 3, "the cards there, and no bridge");
        assert_eq!(b.config_read(bdf(5, 7, 0), 0, w16), 0x10EC);
        for other in [bdf(1, 1, 0), bdf(9, 0, 0)] {
            assert_eq!(b.config_read(other, 0, w16), 0xFFFF);
        }
        b.config_write(bdf(0, 1, 0), 0x18, w16, 0);
        assert_eq!(b.refused_bridge_writes(), 1);

        // Everything that bus 0 had, they have.
        h.borrow_mut().config.get_mut(&(5, 7, 0)).unwrap()[6] = 8;
        assert_eq!(b.intx_levels(), 1 << 1);
        let mut open = Vec::new();
        b.set_ports(PORTS, |f, _, _| open.push((f.bus, f.device)));
        assert_eq!(open, [(5, 7)]);
        b.reset();
        let command = |bus, device| h.borrow().config[&(bus, device, 0)][4] & 7;
        assert_eq!([command(5, 7), command(2, 1), command(0, 2)], [3; 3]);
        assert_eq!([command(1, 1), command(9, 0)], [7; 2], "the host's");

        assert!(b.hide(bdf(5, 7, 0)));
        assert_eq!(b.config_read(bdf(5, 7, 0), 0, w16), 0xFFFF);
        assert_eq!(b.intx_levels(), 0);
    }

    #[test]
    fn behind_a_pcie_port_there_is_one_device_whatever_number_it_answers_to() {
        // The port's kind, and whether it has a link to one device.
        for (kind, link) in [(4u8, true), (6, true), (7, false), (8, false)] {
            let mut host = Host::default();
            host.bridge((0, 1, 0), 2);
            let port = host.config.get_mut(&(0, 1, 0)).unwrap();
            port[6] = 1 << 4;
            port[0x34] = 0x40;
            port[0x40..0x42].copy_from_slice(&[0x05, 0x50]); // something else first
            port[0x50..0x53].copy_from_slice(&[0x10, 0, kind << 4 | 2]);
            for device in 0..32 {
                host.function(2, device, 0, 0x10EC, 1, false);
            }
            let (mut b, h) = backend(host);
            b.confine_guest_below(0);
            assert_eq!(b.polled_functions(), if link { 1 } else { 32 });
            assert_eq!(b.is_hidden(bdf(2, 1, 0)), link);
            assert!(b.hide(bdf(2, 0, 0)));
            h.borrow_mut().log.clear();
            b.config_write(bdf(2, 1, 0), OFF_COMMAND, AccessWidth::W16, 0);
            b.reset();
            let wrote = h.borrow().log.iter().any(|(write, ..)| *write);
            assert_eq!(wrote, !link, "the host's device under another number");
        }
    }

    #[test]
    fn buses_behind_a_bridge_the_guest_cannot_find_are_kept() {
        let mut host = host_with_bridges();
        host.config.get_mut(&(0, 1, 0)).unwrap()[0x1A] = 5;
        let (mut b, h) = backend(host);
        b.confine_guest_below(0);
        b.keep_buses_behind(bdf(0, 3, 0)); // leads nowhere
        assert_eq!(b.guest_buses().collect::<Vec<_>>(), [0, 2, 5]);
        b.keep_buses_behind(bdf(0, 1, 0));
        assert_eq!(
            b.guest_buses().collect::<Vec<_>>(),
            [0],
            "and those behind them"
        );
        assert!(b.is_hidden(bdf(2, 1, 0)) && b.is_hidden(bdf(5, 7, 0)));
        assert_eq!(b.polled_functions(), 1);
        let before = h.borrow().config.clone();
        b.open_bridges(|_, _, _| panic!("none is left"));
        assert_eq!(h.borrow().config, before);
    }

    #[test]
    fn a_guest_beside_firmware_sees_one_bus_and_its_reset_touches_nothing() {
        let (mut b, h) = backend(host_with_bridges());
        b.show_only_bus(0);
        assert_eq!(b.config_read(bdf(0, 2, 0), 0, AccessWidth::W16), 0x10EC);
        assert_eq!(b.config_read(bdf(2, 1, 0), 0, AccessWidth::W16), 0xFFFF);
        let before = h.borrow().config.clone();
        b.config_write(bdf(2, 1, 0), OFF_COMMAND, AccessWidth::W16, 0);
        b.reset();
        assert_eq!(h.borrow().config, before);
    }

    #[test]
    fn bridges_are_turned_on_with_no_window_open_that_nobody_set() {
        let mut host = host_with_bridges();
        {
            // The first has its windows, for ports from 0x6000, memory and prefetchable
            // memory above 4 GiB, and is off.
            let c = host.config.get_mut(&(0, 1, 0)).unwrap();
            c[0x1C..0x1E].copy_from_slice(&[0x61, 0x61]);
            c[0x20..0x24].copy_from_slice(&[0x00, 0xC0, 0x10, 0xC0]);
            c[0x24..0x28].copy_from_slice(&[0x01, 0x00, 0x01, 0x00]);
            c[0x28] = 8;
            c[0x2C] = 8;
            // The second has none, but something in the upper half of where one ends.
            host.config.get_mut(&(2, 0, 0)).unwrap()[0x32] = 1;
        }
        let set = host.config[&(0, 1, 0)];
        let (mut b, h) = backend(host);
        b.open_bridges(|_, _, _| panic!("no bus is the guest's yet"));
        b.confine_guest_below(0);
        let mut told = Vec::new();
        b.open_bridges(|f, behind, state| told.push((f.bus, f.device, behind, state)));
        let turned_on = BridgeState::TurnedOn;
        assert_eq!(told, [(0, 1, 2, turned_on), (2, 0, 5, turned_on)]);
        let first = h.borrow().config[&(0, 1, 0)];
        assert_eq!(first[4], 7);
        assert_eq!(
            first[0x1C..0x30],
            set[0x1C..0x30],
            "left as firmware set them"
        );
        // The other had none: each starts after its end now.
        let second = h.borrow().config[&(2, 0, 0)];
        assert_eq!(second[4], 7);
        assert_eq!(second[0x1C..0x1E], [0xF0, 0]);
        assert_eq!(second[0x30..0x34], [0; 4]);
        for window in [0x20, 0x24] {
            assert_eq!(second[window..window + 4], [0xF0, 0xFF, 0, 0]);
        }
        // Those that lead nowhere stay as they are, and one that is on is believed.
        assert_eq!(h.borrow().config[&(0, 3, 0)][4], 0);
        let before = h.borrow().config.clone();
        b.open_bridges(|_, _, state| assert_eq!(state, BridgeState::WasOn));
        assert_eq!(h.borrow().config, before);
    }

    #[test]
    fn a_bridge_with_a_bar_at_0_does_not_answer_there() {
        // What its BAR0 is, what firmware had on, and what is on after.
        for (bar, was, now) in [
            (0u32, 0u8, 5u8),    // memory at 0
            (1, 0, 6),           // ports at 0
            (0b100, 0, 5),       // 64-bit memory at 0
            (0xC000_0000, 0, 7), // memory with an address
            (0, 2, 7),           // on: firmware's to know
        ] {
            let mut host = Host::default();
            host.bridge((0, 1, 0), 2);
            host.absent_bars.retain(|(_, at)| *at != 0x10);
            let c = host.config.get_mut(&(0, 1, 0)).unwrap();
            c[0x10..0x14].copy_from_slice(&bar.to_le_bytes());
            c[4] = was;
            let (mut b, h) = backend(host);
            b.confine_guest_below(0);
            let mut state = None;
            b.open_bridges(|_, _, s| state = Some(s));
            let c = h.borrow().config[&(0, 1, 0)];
            assert_eq!(c[4], now, "{bar:#x}");
            assert_eq!(c[0x10..0x14], bar.to_le_bytes(), "put back");
            let whole = now == 7;
            assert_eq!(state == Some(BridgeState::PartlyOff), !whole);
        }
    }

    #[test]
    fn truncation_is_reported_not_silent() {
        let (b, _) = backend(Host::default());
        assert!(!b.windows_truncated() && !b.functions_truncated());
        let host = std::rc::Rc::new(std::cell::RefCell::new(Host::default()));
        let many = [MemWindow {
            base: 0x1000,
            len: 16,
        }; MAX_WINDOWS + 1];
        assert!(EcamBackend::new(Fake(host), region(), &many).windows_truncated());
        let mut hosts = Host::default();
        for dev in 0..32u8 {
            for bus in 0..5u8 {
                hosts.function(bus, dev, 0, 0x1AF4, 1, false);
            }
        }
        let (b, _) = backend(hosts);
        assert!(b.functions_truncated());
    }

    #[test]
    fn the_host_layout_is_the_lowest_32_bit_window_and_dma_is_host_physical() {
        let host = std::rc::Rc::new(std::cell::RefCell::new(Host::default()));
        let wins = [
            MemWindow {
                base: 0x1_0000_0000, // above 4 GiB: not nameable by a 32-bit BAR
                len: 0x1000_0000,
            },
            MemWindow {
                base: 0xC000_0000,
                len: 0x0100_0000,
            },
            MemWindow {
                base: 0x8000_0000,
                len: 0x0110_0000,
            },
        ];
        let mut b = EcamBackend::new(Fake(host), region(), &wins);
        let l = b.host_layout().unwrap();
        assert_eq!((l.window_base, l.window_len), (0x8000_0000, 0x0110_0000));
        assert!(l.bars_preassigned);
        assert!(b.dma_mapped());
        // the device sees the host's own address, whatever the guest's is
        assert_eq!(
            b.dma_bus_base(0x5000_0000, 0x100000, 0x1234_0000),
            Some(0x1234_0000)
        );
        // no usable window => no layout, never a guess
        let host = std::rc::Rc::new(std::cell::RefCell::new(Host::default()));
        let mut none = EcamBackend::new(Fake(host), region(), &[]);
        assert_eq!(none.host_layout(), None);
    }

    std::thread_local! {
        static LINES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    const LINES_BY_REGISTER: HostLines = HostLines {
        levels: || LINES.get(),
        line_of: |_, _, register| (register != 0xFF).then_some(register),
    };

    /// A newer function on INTA, then older ones: INTB on line 11, INTC on line 10, and
    /// INTD on no line that firmware knows of.
    fn old_and_new() -> Host {
        let mut host = Host::default();
        for (dev, pin, line) in [(1, 1, 10), (2, 2, 11), (3, 3, 10), (4, 4, 0xFF)] {
            host.function(0, dev, 0, 0x8086, pin, false);
            host.config.get_mut(&(0, dev, 0)).unwrap()[0x3C] = line;
            if dev != 1 {
                host.old.push((0, dev, 0));
            }
        }
        host
    }

    #[test]
    fn older_functions_interrupt_by_the_hosts_lines() {
        LINES.set(0);
        let (mut b, h) = backend(old_and_new());
        h.borrow_mut().config.get_mut(&(0, 1, 0)).unwrap()[4] = 0x06;
        let mut told = Vec::new();
        b.set_lines(
            LINES_BY_REGISTER,
            |_| false,
            |f, l| told.push((f.device, l)),
        );
        assert_eq!(told, [(2, Some(11)), (3, Some(10)), (4, None)]);
        assert_eq!(
            h.borrow().config[&(0, 1, 0)][4..6],
            [0x06, 0],
            "COMMAND is as it was"
        );
        start(&mut b);
        assert_eq!(b.intx_levels(), 0);

        // Line 11 is the second function's alone.
        LINES.set(1 << 11);
        let seen = (0..=LINE_REFRESH_CALLS).find(|_| b.intx_levels() == 0b0010);
        assert!(seen.is_some(), "seen within a few calls");
        assert_eq!(b.line_interrupts(), 1);

        // The driver acknowledges, by a write: seen at once.
        LINES.set(0);
        b.mem_write(0x8000_0000, AccessWidth::W32, 1);
        assert_eq!(b.intx_levels(), 0);

        // Line 10 goes to the older function on it. The newer one tells for itself.
        LINES.set(1 << 10);
        for _ in 0..=INTX_REFRESH_CALLS {
            b.intx_levels();
        }
        assert_eq!(b.intx_levels(), 0b0100);
        assert_eq!(b.line_interrupts(), 2);
    }

    #[test]
    fn a_newer_function_on_an_older_ones_line_is_heard_at_the_same_time() {
        LINES.set(0);
        let (mut b, h) = backend(old_and_new());
        b.set_lines(LINES_BY_REGISTER, |_| false, |_, _| ());
        start(&mut b);
        assert_eq!(b.intx_levels(), 0);
        h.borrow_mut().config.get_mut(&(0, 1, 0)).unwrap()[6] = 0x08;
        LINES.set(1 << 10);
        let first =
            (0..=LINE_REFRESH_CALLS).find_map(|_| Some(b.intx_levels()).filter(|l| *l != 0));
        assert_eq!(first, Some(0b0101));
    }

    #[test]
    fn a_line_that_falls_late_is_seen_to_fall_at_once() {
        LINES.set(0);
        let (mut b, h) = backend(old_and_new());
        b.set_lines(LINES_BY_REGISTER, |_| false, |_, _| ());
        start(&mut b);
        b.intx_levels();
        LINES.set(1 << 11);
        assert_eq!(heard(&mut b), 0b0010);
        h.borrow_mut().log.clear();
        b.mem_write(0x8000_0000, AccessWidth::W32, 1);
        assert_eq!(b.intx_levels(), 0b0010, "not there yet");
        let card = BASE + (2 << 15);
        assert!(
            h.borrow().log.iter().any(|(w, a, _)| !w && *a == card),
            "a read from the card hurries the write along"
        );
        LINES.set(0);
        assert_eq!(b.intx_levels(), 0);
    }

    /// The drivers of `old_and_new`'s functions are there to answer.
    fn start(b: &mut EcamBackend<Fake>) {
        for dev in 1..=4 {
            b.config_write(bdf(0, dev, 0), OFF_COMMAND, AccessWidth::W16, 0);
        }
    }

    std::thread_local! {
        static PORT_LOG: std::cell::RefCell<Vec<(u16, u32, Option<u32>)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    const PORTS: HostPorts = HostPorts {
        read: |port, width| {
            PORT_LOG.with_borrow_mut(|l| l.push((port, width.bytes(), None)));
            0
        },
        write: |port, width, value| {
            PORT_LOG.with_borrow_mut(|l| l.push((port, width.bytes(), Some(value))));
        },
    };

    impl Host {
        fn port_bar(&mut self, function: (u8, u8, u8), bar: usize, value: u32, fixed: u32) {
            let at = 0x10 + 4 * bar;
            let config = self.config.get_mut(&function).unwrap();
            config[at..at + 4].copy_from_slice(&(value | 1).to_le_bytes());
            self.fixed.insert((function, at), fixed);
        }
    }

    /// Port BARs of every kind: 0:2.0 has good ones, the others none that count.
    fn host_with_ports() -> Host {
        let mut host = Host::default();
        for device in [2, 3, 4, 5] {
            host.function(0, device, 0, 0x10EC, 1, false);
            host.config.get_mut(&(0, device, 0)).unwrap()[4] = 7;
        }
        let card = (0, 2, 0);
        // A 64-bit BAR first, whose upper half looks like an I/O BAR.
        host.config.get_mut(&card).unwrap()[0x10] = 0b100;
        host.config.get_mut(&card).unwrap()[0x14] = 1;
        host.port_bar(card, 2, 0x6000, 0xFF);
        // No upper half, as older cards have it.
        host.port_bar(card, 5, 0xFFE0, 0xFFFF_001F);
        host.port_bar((0, 3, 0), 0, 0x7000, 0xFF); // hidden
        host.config.get_mut(&(0, 4, 0)).unwrap()[0x0B] = 6; // a bridge
        host.port_bar((0, 4, 0), 0, 0x8000, 0xFF);
        let bad = (0, 5, 0);
        host.port_bar(bad, 0, 0, 0xFF);
        host.port_bar(bad, 1, 0x0CF8, 0x7);
        host.port_bar(bad, 2, 0x1_6000, 0xFF);
        host.port_bar(bad, 3, 0, u32::MAX); // no address bits at all
        host
    }

    #[test]
    fn the_ps2_controller_is_two_ports_and_no_more() {
        let (w8, w16) = (AccessWidth::W8, AccessWidth::W16);
        let (mut b, _) = backend(host_with_ports());
        b.confine_guest_to_bus(0);
        assert!(!b.has_i8042());
        b.set_i8042(I8042::new(PORTS).unwrap());
        assert!(b.has_i8042());
        assert!(!b.has_ports(), "of functions there are none yet");
        PORT_LOG.with_borrow_mut(Vec::clear);
        for port in [0x5F, 0x61, 0x62, 0x63, 0x65, 0x66, 0x92, 0xCF9] {
            assert_eq!(b.port_read(port, w8), 0xFF, "{port:#x}");
            b.port_write(port, w8, 0xFE);
        }
        assert_eq!(b.port_read(0x60, w16), 0xFFFF);
        b.port_write(0x64, w16, 0xFEFE);
        assert!(PORT_LOG.with_borrow(Vec::is_empty));
        assert_eq!(b.port_read(0x64, w8), 0);
        b.port_write(0x60, w8, 0xED);
        PORT_LOG.with_borrow(|l| assert_eq!(l[..], [(0x64, 1, None), (0x60, 1, Some(0xED))]));
        // The reset turns its devices off.
        PORT_LOG.with_borrow_mut(Vec::clear);
        b.reset();
        PORT_LOG.with_borrow(|l| {
            assert!(l.contains(&(0x64, 1, Some(0xAD))) && l.contains(&(0x64, 1, Some(0xA7))));
        });
    }

    #[test]
    fn the_guest_reaches_the_ports_of_its_own_functions_and_no_others() {
        let (w8, w16, w32) = (AccessWidth::W8, AccessWidth::W16, AccessWidth::W32);
        let (mut b, h) = backend(host_with_ports());
        b.confine_guest_to_bus(0);
        assert!(b.hide(bdf(0, 3, 0)));
        let before = h.borrow().config.clone();
        assert!(!b.has_ports());
        assert_eq!(b.port_read(0x6000, w8), 0xFF, "none before set_ports");
        let mut told = Vec::new();
        b.set_ports(PORTS, |f, bar, what| told.push((f.device, bar, what)));
        assert_eq!(
            told,
            [
                (2, 2, PortBar::Open(0x6000, 0x60FF)),
                (2, 5, PortBar::Open(0xFFE0, 0xFFFF)),
                (5, 0, PortBar::Misplaced(0)),
                (5, 1, PortBar::Misplaced(0x0CF8)),
                (5, 2, PortBar::Misplaced(0x1_6000)),
                (5, 3, PortBar::Misplaced(0)),
            ]
        );
        assert!(b.has_ports());
        assert_eq!(h.borrow().config, before, "sizing left no trace");

        PORT_LOG.with_borrow_mut(Vec::clear);
        // The machine's own, beside a BAR, a hidden function's, a bridge's, a misplaced
        // one's, unaligned, and across the end of the space.
        for port in [
            0, 0x20, 0x64, 0xCF8, 0xCF9, 0xCFC, 0x5FFF, 0x6100, 0x7000, 0x8000, 0x1000,
        ] {
            assert_eq!(b.port_read(port, w8), 0xFF, "{port:#x}");
            b.port_write(port, w8, 0);
        }
        assert_eq!(b.port_read(0x6001, w16), 0xFFFF);
        assert_eq!(b.port_read(0x6002, w32), 0xFFFF_FFFF);
        assert_eq!(b.port_read(0xFFFF, w16), 0xFFFF);
        assert!(PORT_LOG.with_borrow(Vec::is_empty));

        assert_eq!(b.port_read(0x60FF, w8), 0);
        b.port_write(0xFFFC, w32, 0x1234_5678);
        // A guest that moves its BAR does not take the door with it.
        b.config_write(bdf(0, 2, 0), 0x18, w32, 0x0CF9);
        b.port_write(0x0CF9, w8, 6);
        PORT_LOG.with_borrow(|l| {
            assert_eq!(l[..], [(0x60FF, 1, None), (0xFFFC, 4, Some(0x1234_5678))]);
        });

        // Until the reset, which leaves the others alone.
        b.reset();
        assert_eq!(b.config_read(bdf(0, 2, 0), 0x18, w32), 0x6001);
        assert_eq!(b.config_read(bdf(0, 2, 0), 0x24, w32), 0xFFE1);
        assert_eq!(b.config_read(bdf(0, 2, 0), OFF_COMMAND, w16) & 7, 3);
        // One that has put a misplaced BAR where the good one is, and turned it on.
        b.config_write(bdf(0, 5, 0), 0x10, w32, 0x6000);
        b.config_write(bdf(0, 5, 0), OFF_COMMAND, w16, 7);
        b.reset();
        assert_eq!(b.config_read(bdf(0, 5, 0), 0x10, w32), 1);
        // A guest that is reset while it sizes the one at the end of the space, or has
        // only changed the upper half, and has turned decoding off.
        for value in [u32::MAX, 0x1_FFE1] {
            h.borrow_mut().fixed.insert(((0, 2, 0), 0x24), 0x1F);
            b.config_write(bdf(0, 2, 0), OFF_COMMAND, w16, 2);
            b.config_write(bdf(0, 2, 0), 0x24, w32, value);
            assert_ne!(b.config_read(bdf(0, 2, 0), 0x24, w32), 0xFFE1);
            b.reset();
            assert_eq!(b.config_read(bdf(0, 2, 0), 0x24, w32), 0xFFE1);
            assert_eq!(b.config_read(bdf(0, 2, 0), OFF_COMMAND, w16) & 7, 3);
        }
        assert_eq!(b.port_read(0x6000, w8), 0);
    }

    #[test]
    fn a_device_that_answers_as_every_function_has_its_ports_once_or_not_at_all() {
        for hidden in [false, true] {
            let mut host = Host::default();
            for function in 0..8 {
                host.function(0, 2, function, 0x10EC, 1, false);
                host.port_bar((0, 2, function), 0, 0x6000, 0xFF);
            }
            let (mut b, h) = backend(host);
            b.confine_guest_to_bus(0);
            if hidden {
                assert!(b.hide(bdf(0, 2, 0)));
            }
            if hidden {
                let alias = bdf(0, 2, 1);
                assert_eq!(b.config_read(alias, 0, AccessWidth::W32), u32::MAX);
                h.borrow_mut().log.clear();
                b.config_write(alias, OFF_COMMAND, AccessWidth::W16, 0);
                assert_eq!(b.refused_hidden_writes(), 1);
            }
            h.borrow_mut().log.clear();
            let mut open = 0;
            b.set_ports(PORTS, |_, _, _| open += 1);
            assert_eq!(open, i32::from(!hidden));
            assert_eq!(
                b.port_read(0x6000, AccessWidth::W8),
                if hidden { 0xFF } else { 0 }
            );
            b.reset();
            let wrote = h.borrow().log.iter().any(|(write, ..)| *write);
            assert_eq!(wrote, !hidden, "nothing the host keeps is written to");
        }
    }

    #[test]
    fn opening_an_older_functions_ports_leaves_it_silenced() {
        let card = (0, 2, 0);
        let mut host = old_and_new();
        host.port_bar(card, 1, 0x6000, 0xFF);
        LINES.set(1 << 11);
        let (mut b, _) = backend(host);
        b.confine_guest_to_bus(0);
        b.set_lines(LINES_BY_REGISTER, |_| false, |_, _| ());
        b.set_ports(PORTS, |_, _, _| ());
        assert!(b.has_ports());
        let command = b.config_read(bdf(0, 2, 0), OFF_COMMAND, AccessWidth::W16);
        assert_eq!(command & COMMAND_INTX_DISABLE, COMMAND_INTX_DISABLE);
        assert_eq!(heard(&mut b), 0);
        LINES.set(0);
    }

    #[test]
    fn more_port_bars_than_fit_are_refused_and_said() {
        let mut host = Host::default();
        for n in 0..16u8 {
            host.function(0, n, 0, 0x10EC, 0, false);
            host.config.get_mut(&(0, n, 0)).unwrap()[4] = 1;
            for bar in 0..6 {
                let at = 0x1000 + 0x100 * (u32::from(n) * 6 + bar);
                host.port_bar((0, n, 0), bar as usize, at, 0xFF);
            }
        }
        let (mut b, h) = backend(host);
        b.set_ports(PORTS, |_, _, _| panic!("no function is the guest's yet"));
        b.confine_guest_to_bus(0);
        let mut refused = 0;
        b.set_ports(PORTS, |_, _, what| {
            refused += usize::from(what == PortBar::NoRoom)
        });
        assert_eq!(refused, 96 - MAX_PORT_RANGES);
        assert_eq!(b.port_read(0x1000 + 0x100 * 70, AccessWidth::W8), 0xFF);
        // What cannot be put back does not answer after a reset, all or part of it.
        b.reset();
        let decodes = |n: u8| h.borrow().config[&(0, n, 0)][4] & 1 != 0;
        assert!((0..10).all(decodes));
        assert!(!(10..16).any(decodes));
    }

    /// What the guest hears until every look there is has been taken.
    fn heard(b: &mut EcamBackend<Fake>) -> u32 {
        (0..=INTX_REFRESH_CALLS).fold(0, |levels, _| levels | b.intx_levels())
    }

    #[test]
    fn the_board_keeps_intx_disable_for_an_older_function() {
        const OFF: u32 = COMMAND_INTX_DISABLE;
        let (w8, w16, w32) = (AccessWidth::W8, AccessWidth::W16, AccessWidth::W32);
        let card = bdf(0, 2, 0);
        LINES.set(1 << 11);
        let (mut b, h) = backend(old_and_new());
        b.set_lines(LINES_BY_REGISTER, |_| false, |_, _| ());
        b.confine_guest_to_bus(0);
        // Up since before its driver is there: nobody would answer.
        assert_eq!(heard(&mut b), 0);
        assert_eq!(b.config_read(card, OFF_COMMAND, w16), OFF);
        assert_eq!(b.config_read(card, OFF_COMMAND, w32), OFF);
        assert_eq!(b.config_read(card, OFF_COMMAND + 1, w8), OFF >> 8);
        assert_eq!(b.config_read(card, OFF_COMMAND, w8), 0);
        assert_eq!(b.config_read(card, OFF_STATUS, w16), 0);
        assert_eq!(b.config_read(bdf(0, 1, 0), OFF_COMMAND, w16), 0);

        // Neither the rest of COMMAND nor another function's touches it.
        b.config_write(card, OFF_COMMAND, w16, OFF | COMMAND_BUS_MASTER);
        b.config_write(card, OFF_COMMAND, w8, 6);
        b.config_write(card, OFF_STATUS, w16, 0);
        b.config_write(bdf(0, 3, 0), OFF_COMMAND, w16, 0);
        assert_eq!(heard(&mut b), 0);

        for (offset, width, bit) in [
            (OFF_COMMAND, w16, OFF),
            (OFF_COMMAND, w32, OFF),
            (OFF_COMMAND + 1, w8, OFF >> 8),
        ] {
            b.config_write(card, offset, width, 0);
            assert_eq!(b.intx_levels(), 0b0010, "at once");
            assert_eq!(b.config_read(card, OFF_COMMAND, w16) & OFF, 0);
            b.config_write(card, offset, width, bit);
            assert_eq!(b.intx_levels(), 0);
            assert_eq!(
                h.borrow().config[&(0, 2, 0)][5],
                0,
                "the card has no such bit"
            );
        }

        // The machine restarts, with the line still up.
        b.config_write(card, OFF_COMMAND, w16, 0);
        assert_eq!(heard(&mut b), 0b0010);
        b.reset();
        assert_eq!(heard(&mut b), 0);
    }

    #[test]
    fn a_newer_function_can_be_taken_for_an_older_one() {
        LINES.set(0);
        let (mut b, h) = backend(old_and_new());
        b.set_lines(LINES_BY_REGISTER, |f| f.device == 1, |_, _| ());
        start(&mut b);
        // Its own word no longer counts.
        h.borrow_mut().config.get_mut(&(0, 1, 0)).unwrap()[6] = 0x08;
        for _ in 0..=INTX_REFRESH_CALLS {
            assert_eq!(b.intx_levels(), 0);
        }
        LINES.set(1 << 10);
        for _ in 0..=LINE_REFRESH_CALLS {
            b.intx_levels();
        }
        assert_eq!(b.intx_levels(), 0b0101);
    }

    #[test]
    fn looking_for_older_functions_touches_neither_bridges_nor_the_hosts() {
        LINES.set(!0);
        let mut host = old_and_new();
        host.config.get_mut(&(0, 3, 0)).unwrap()[0x0B] = 0x06; // a bridge
        let (mut b, h) = backend(host);
        assert!(b.hide(bdf(0, 2, 0)));
        assert!(b.hide(bdf(0, 4, 0)));
        h.borrow_mut().log.clear();
        b.set_lines(LINES_BY_REGISTER, |_| false, |f, _| panic!("{f:?}"));
        let ours = BASE + (1 << 15)..BASE + (2 << 15);
        assert!(h
            .borrow()
            .log
            .iter()
            .all(|(w, a, _)| !w || ours.contains(a)));
        assert_eq!(b.refused_bridge_writes(), 0);
        // Nobody to watch a line for, so all of them up means nothing.
        for _ in 0..=INTX_REFRESH_CALLS {
            assert_eq!(b.intx_levels(), 0);
        }
    }

    #[test]
    fn a_function_that_vanishes_is_not_an_asserted_line() {
        let mut host = Host::default();
        host.function(0, 1, 0, 0x1AF4, 1, false);
        let (mut b, h) = backend(host);
        h.borrow_mut().config.clear(); // unplugged: reads all-ones
        for _ in 0..=INTX_REFRESH_CALLS {
            assert_eq!(b.intx_levels(), 0);
        }
    }
}
