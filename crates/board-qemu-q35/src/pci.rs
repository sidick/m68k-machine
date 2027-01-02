//! The real-PCIe half of this board: find the host's ECAM window, build a
//! [`machine_core::pci_ecam::EcamBackend`] over it, attach the unchanged
//! `pcibridge` to that backend, and prove the whole path with whatever QEMU
//! provides on the bus (`docs/pcie-library.md` and the roadmap's Phase 4:
//! "QEMU/KVM devices simply appear on the guest's PCI bus").
//!
//! Everything platform-specific and `unsafe` is here and nowhere else: the
//! physical-memory readers the ACPI parser and the ECAM backend sit on. The
//! parsing, the address maths, the allow-list and the INTx polling are all
//! `machine-core`, unit-tested on the host.
//!
//! UEFI specifics this milestone leans on, and what replaces them later:
//!
//! - ECAM base: ACPI `MCFG`, found through the UEFI configuration table's
//!   RSDP. (A bare-metal boot has the RSDP from its bootloader; the parser
//!   is the same.)
//! - The aperture allow-list: the root bridge's firmware-assigned MMIO
//!   ranges, from `EFI_PCI_ROOT_BRIDGE_IO_PROTOCOL.Configuration()`. This is
//!   the one UEFI-only dependency; without UEFI the same ranges come from
//!   the ACPI `_CRS` of the host bridge.
//! - Physical memory is identity-mapped (UEFI's page tables), so a physical
//!   address is a pointer.

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::ptr::{addr_of_mut, read_volatile, write_volatile};

use machine_core::acpi::{find_ecam, EcamRegion, PhysRead};
use machine_core::i8042::I8042;
use machine_core::pci::{AccessWidth, Bdf, PciBackend};
use machine_core::pci_ecam::{
    find_room, BridgeState, EcamBackend, HostLines, HostPorts, MemWindow, Mmio, PortBar,
};
use machine_core::pcibridge::{
    features, msg_op, msg_status, reg, status, Personality, APERTURE_BASE_OFFSET,
    PORT_WINDOW_OFFSET,
};
use machine_core::{MachineBus, CHIP_RAM_SIZE, ROM_WINDOW_SIZE};
use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams};
use uefi::proto::device_path::DevicePath;
use uefi::proto::pci::configuration::ResourceRangeType;
use uefi::proto::pci::root_bridge::PciRootBridgeIo;
use uefi::table::cfg::ConfigTableEntry;
use uefi::Handle;

use super::{print_line, report_check, CHIP_RAM};

/// The real-ECAM backend this board builds, kept alive after the M1/M2
/// check so the guest machine's pcibridge can sit on the very same bus.
pub type EcamHost = EcamBackend<VolatileMmio>;

/// Reads firmware tables straight out of (identity-mapped) physical memory.
pub(crate) struct UefiPhys;

impl PhysRead for UefiPhys {
    fn read(&self, addr: u64, buf: &mut [u8]) -> bool {
        // The addresses come from ACPI tables the firmware published as
        // reserved memory and `machine_core::acpi` has bounds-checked; a
        // null/overflowing span is refused here as well.
        if addr == 0 || addr.checked_add(buf.len() as u64).is_none() {
            return false;
        }
        for (i, b) in buf.iter_mut().enumerate() {
            // SAFETY: firmware-published, identity-mapped physical memory
            // (see the module docs); read one byte at a time with a
            // volatile load so nothing is assumed about alignment.
            *b = unsafe { read_volatile((addr + i as u64) as *const u8) };
        }
        true
    }
}

/// Volatile ECAM/BAR access. The `EcamBackend` has already confined every
/// address (to the ECAM window or an allow-listed MMIO range) and checked
/// natural alignment.
pub struct VolatileMmio;

/// A 68k driver fills a ring in memory and then writes a doorbell, or reads a status
/// register and then the memory that the device has filled. It counts on that order, which
/// ARM does not keep between memory and device registers by itself. x86 does.
#[inline(always)]
fn memory_barrier() {
    #[cfg(target_arch = "aarch64")]
    // SAFETY: only orders memory accesses.
    unsafe {
        core::arch::asm!("dmb osh", options(nostack, preserves_flags));
    }
}

impl Mmio for VolatileMmio {
    fn read(&mut self, addr: u64, width: AccessWidth) -> u32 {
        // SAFETY: `addr` is inside the firmware-assigned ECAM window or a
        // root-bridge MMIO range and naturally aligned (the backend's
        // contract); memory is identity-mapped under UEFI.
        let value = unsafe {
            match width {
                AccessWidth::W8 => read_volatile(addr as *const u8) as u32,
                AccessWidth::W16 => read_volatile(addr as *const u16) as u32,
                AccessWidth::W32 => read_volatile(addr as *const u32),
            }
        };
        memory_barrier();
        value
    }

    fn write(&mut self, addr: u64, width: AccessWidth, value: u32) {
        memory_barrier();
        // SAFETY: as for `read`.
        unsafe {
            match width {
                AccessWidth::W8 => write_volatile(addr as *mut u8, value as u8),
                AccessWidth::W16 => write_volatile(addr as *mut u16, value as u16),
                AccessWidth::W32 => write_volatile(addr as *mut u32, value),
            }
        }
    }
}

/// How this host reaches PCI I/O space: a PC has instructions for it. An ARM machine maps
/// it into memory, at an address that its firmware names; that is not wired up.
#[cfg(target_arch = "x86_64")]
fn host_ports() -> Option<HostPorts> {
    use core::arch::asm;
    // SAFETY, of both: the backend asks only for aligned accesses to the ports of the
    // guest's own functions (`machine_core::pci_ecam`, "Port I/O").
    Some(HostPorts {
        read: |port, width| unsafe {
            let value: u32;
            match width {
                AccessWidth::W8 => {
                    let v: u8;
                    asm!("in al, dx", out("al") v, in("dx") port, options(nomem, nostack, preserves_flags));
                    value = v.into();
                }
                AccessWidth::W16 => {
                    let v: u16;
                    asm!("in ax, dx", out("ax") v, in("dx") port, options(nomem, nostack, preserves_flags));
                    value = v.into();
                }
                AccessWidth::W32 => {
                    asm!("in eax, dx", out("eax") value, in("dx") port, options(nomem, nostack, preserves_flags));
                }
            }
            value
        },
        // Not `nomem`: it may start a transfer from memory that was written just before.
        write: |port, width, value| unsafe {
            match width {
                AccessWidth::W8 => {
                    asm!("out dx, al", in("dx") port, in("al") value as u8, options(nostack, preserves_flags))
                }
                AccessWidth::W16 => {
                    asm!("out dx, ax", in("dx") port, in("ax") value as u16, options(nostack, preserves_flags))
                }
                AccessWidth::W32 => {
                    asm!("out dx, eax", in("dx") port, in("eax") value, options(nostack, preserves_flags))
                }
            }
        },
    })
}

#[cfg(not(target_arch = "x86_64"))]
fn host_ports() -> Option<HostPorts> {
    None
}

/// Give the guest the ports of its functions, if this host has any to give.
fn offer_ports(host: &mut EcamHost) {
    let Some(ports) = host_ports() else {
        print_line("PCI: no port I/O on this host yet: cards that need it cannot be used");
        return;
    };
    host.set_ports(ports, |b, bar, what| {
        let name = format!("{:02x}:{:02x}.{} BAR{bar}", b.bus, b.device, b.function);
        print_line(&match what {
            PortBar::Open(first, last) => {
                format!("PCI: {name}: I/O ports {first:#06x} to {last:#06x} are the guest's")
            }
            PortBar::Misplaced(at) => {
                format!("PCI: {name}: I/O ports at {at:#x}, where no card may have any -- NOT the guest's")
            }
            PortBar::NoRoom => format!("PCI: {name}: I/O ports, and the table is full -- NOT the guest's"),
        });
    });
}

/// The ACPI RSDP physical address from the UEFI configuration table
/// (ACPI 2.0+ preferred).
pub(crate) fn acpi_rsdp() -> Option<u64> {
    uefi::system::with_config_table(|tables| {
        let find = |guid| {
            tables
                .iter()
                .find(|t| t.guid == guid)
                .map(|t| t.address as u64)
        };
        find(ConfigTableEntry::ACPI2_GUID).or_else(|| find(ConfigTableEntry::ACPI_GUID))
    })
}

/// The root bridge's memory ranges as firmware assigned them: the only
/// places the guest's aperture may reach.
fn root_bridge_windows() -> Vec<MemWindow> {
    root_bridge_memory(None)
}

/// The memory ranges of every root bridge, or of the one that has `bus` (of segment 0).
fn root_bridge_memory(bus: Option<u8>) -> Vec<MemWindow> {
    let mut out = Vec::new();
    let Ok(handles) = boot::find_handles::<PciRootBridgeIo>() else {
        return out;
    };
    let one = handles.len() == 1;
    for handle in handles {
        // `GetProtocol`: firmware's own PCI driver has the protocol open,
        // and an exclusive open would be refused. We only read the
        // configuration, never use the protocol for I/O.
        //
        // SAFETY: the protocol is only used for the read-only
        // `configuration()` call within this scope.
        let Ok(rb) = (unsafe {
            boot::open_protocol::<PciRootBridgeIo>(
                OpenProtocolParams {
                    handle,
                    agent: boot::image_handle(),
                    controller: None,
                },
                OpenProtocolAttributes::GetProtocol,
            )
        }) else {
            continue;
        };
        let Ok(descriptors) = rb.configuration() else {
            continue;
        };
        let has = |bus: u8| {
            rb.segment_nr() == 0
                && descriptors.iter().any(|d| {
                    matches!(d.resource_range_type, ResourceRangeType::Bus)
                        && (d.address_min..=d.address_max).contains(&u64::from(bus))
                })
        };
        if bus.is_some_and(|bus| !has(bus)) {
            continue;
        }
        for d in descriptors {
            if matches!(d.resource_range_type, ResourceRangeType::Memory) && d.address_length != 0 {
                out.push(MemWindow {
                    base: d.address_min,
                    len: d.address_length,
                });
            }
        }
    }
    // Firmware tells only of what it has given to cards. If all of them take 64 bits it may have
    // put all of them above 4 GiB, and then there is no room below for the guest's.
    if cfg!(target_arch = "aarch64")
        && one
        && !out.is_empty()
        && out.iter().all(|w| w.base > u64::from(u32::MAX))
    {
        out.extend(crate::pci_room::unused_window());
    }
    out
}

// ---- driving the pcibridge the way a guest does ------------------------

/// Where this self-check places the pcibridge in the 68k Zorro III space.
/// A self-test choice, not a guest-visible convention: the real placement
/// is AUTOCONFIG's.
const BRIDGE_BASE: u32 = 0x6000_0000;

fn put32(bus: &mut MachineBus, addr: u32, value: u32) {
    for (i, b) in value.to_be_bytes().iter().enumerate() {
        bus.write_byte(addr + i as u32, *b);
    }
}

fn get32(bus: &mut MachineBus, addr: u32) -> u32 {
    u32::from_be_bytes([
        bus.read_byte(addr),
        bus.read_byte(addr + 1),
        bus.read_byte(addr + 2),
        bus.read_byte(addr + 3),
    ])
}

/// One config cycle through the bridge's register file
/// (`docs/pcibridge-protocol.md` §4). Returns `None` if the bridge rejected
/// it.
fn cfg(
    bus: &mut MachineBus,
    bdf: (u8, u8, u8),
    offset: u16,
    width: u8,
    write: Option<u32>,
) -> Option<u32> {
    let addr = (bdf.0 as u32) << 20 | (bdf.1 as u32) << 15 | (bdf.2 as u32) << 12 | offset as u32;
    if let Some(v) = write {
        put32(bus, BRIDGE_BASE + reg::CFG_DATA, v);
    }
    put32(bus, BRIDGE_BASE + reg::CFG_ADDR, addr);
    bus.write_byte(BRIDGE_BASE + reg::CFG_WIDTH + 3, width);
    bus.write_byte(BRIDGE_BASE + reg::CFG_OP + 3, write.is_some() as u8);
    let st = bus.read_byte(BRIDGE_BASE + reg::CFG_STATUS + 3);
    bus.write_byte(BRIDGE_BASE + reg::CFG_STATUS + 3, 0xFF);
    if st & status::COMPLETED == 0 {
        return None;
    }
    Some(get32(bus, BRIDGE_BASE + reg::CFG_DATA))
}

/// The host's ECAM window from ACPI MCFG, for other users of config space
/// on this board (`virtio_input.rs`).
pub fn ecam_region() -> Option<EcamRegion> {
    find_ecam(&UefiPhys, acpi_rsdp()?)
}

/// What to say of the PC's IOMMUs, if it has any. One that is on puts cards at addresses of
/// firmware's making, not the memory's, and then no DMA of the guest's drivers can work.
pub fn iommu_report() -> Option<String> {
    let (mut all, mut on) = (0, 0);
    let rsdp = acpi_rsdp()?;
    machine_core::acpi::find_iommus(&UefiPhys, rsdp, |iommu| {
        let (register, bit) = iommu.enabled_bit();
        // SAFETY: an aligned register, in a page that a checksummed firmware table says is
        // the IOMMU's. The board runs with firmware's identity mapping; reading it has no effect.
        let value = unsafe { read_volatile(register as *const u32) };
        all += 1;
        on += u32::from(value != u32::MAX && value & bit != 0);
    });
    (all != 0).then(|| {
        format!(
            "PCI: {all} IOMMU unit(s) in the firmware's tables, {on} on{}",
            if on != 0 {
                " -- WARNING: PCI cards may not reach the guest's memory; turn VT-d or AMD-Vi \
                 off in the PC's setup if a driver does not work"
            } else {
                ""
            }
        )
    })
}

// ---- interactive mode: sharing the bus with the guest -------------------

/// `EFI_PCI_IO_PROTOCOL`, only for `GetLocation` and `GetBarAttributes`.
#[repr(transparent)]
#[uefi::proto::unsafe_protocol(uefi_raw::protocol::pci::io::PciIoProtocol::GUID)]
struct PciIo(uefi_raw::protocol::pci::io::PciIoProtocol);

const VENDOR_VIRTIO: u32 = 0x1AF4;
const DEVICE_VIRTIO_INPUT: u32 = 0x1052;

/// The memory that firmware gave the BARs of a PCI I/O handle's function. Firmware knows
/// their sizes, so nothing has to be asked of a function that may be at work.
fn bar_memory(handle: Handle) -> Vec<MemWindow> {
    /// A QWord address space descriptor (ACPI, "Resource Data Types for ACPI").
    const DESCRIPTOR: u8 = 0x8A;
    const DESCRIPTOR_LEN: usize = 46;
    const TYPE: usize = 3;
    const BASE: usize = 14;
    const LENGTH: usize = 38;
    const MEMORY: u8 = 0;

    let mut out = Vec::new();
    // SAFETY: as in `pci_location`; `GetBarAttributes` only reports.
    let Ok(mut io) = (unsafe {
        boot::open_protocol::<PciIo>(
            OpenProtocolParams {
                handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    }) else {
        return out;
    };
    let this: *mut uefi_raw::protocol::pci::io::PciIoProtocol = &mut io.0;
    for bar in 0..6 {
        let mut list = core::ptr::null_mut();
        // SAFETY: a valid protocol instance; the attributes may be left out.
        let status =
            unsafe { ((*this).get_bar_attributes)(this, bar, core::ptr::null_mut(), &mut list) };
        let Some(list) = core::ptr::NonNull::new(list.cast::<u8>()) else {
            continue;
        };
        if status.is_success() {
            // SAFETY: firmware returns a list of descriptors with an end tag, so the
            // first has its full length if it is one.
            let first = unsafe {
                (list.read() == DESCRIPTOR)
                    .then(|| list.cast::<[u8; DESCRIPTOR_LEN]>().read_unaligned())
            };
            if let Some(d) = first.filter(|d| d[TYPE] == MEMORY) {
                let u64_at = |at: usize| {
                    let mut bytes = [0; 8];
                    bytes.copy_from_slice(&d[at..at + 8]);
                    u64::from_le_bytes(bytes)
                };
                let (base, len) = (u64_at(BASE), u64_at(LENGTH));
                if base != 0 && len != 0 {
                    out.push(MemWindow { base, len });
                }
            }
        }
        // SAFETY: firmware allocated it from the pool, for the caller to free.
        let _ = unsafe { boot::free_pool(list) };
    }
    out
}

/// The memory BARs of a function: offset and address, and whether it is a 64-bit one.
fn memory_bars(host: &mut EcamHost, bdf: Bdf) -> Vec<(u16, u64, bool)> {
    let mut out = Vec::new();
    let header = host.host_config_read(bdf, 0x0E, AccessWidth::W8) & 0x7F;
    let end = if header == 0 { 0x28 } else { 0x18 };
    let mut offset = 0x10;
    while offset < end {
        let low = host.host_config_read(bdf, offset, AccessWidth::W32);
        let wide = low & 0b111 == 0b100;
        let mut address = u64::from(low & !0xF);
        if wide {
            address |= u64::from(host.host_config_read(bdf, offset + 4, AccessWidth::W32)) << 32;
        }
        if low & 1 == 0 && address != 0 {
            out.push((offset, address, wide));
        }
        offset += if wide { 8 } else { 4 };
    }
    out
}

/// What a bridge passes on to the bus behind it: memory, and prefetchable memory.
fn passed_on(host: &mut EcamHost, bridge: Bdf) -> (Option<MemWindow>, Option<MemWindow>) {
    let mut window = |offset| {
        let range = host.host_config_read(bridge, offset, AccessWidth::W32);
        let (mut base, mut last) = (
            u64::from(range & 0xFFF0) << 16,
            u64::from(range & 0xFFF0_0000) | 0xF_FFFF,
        );
        if offset == 0x24 && range & 0xF == 1 {
            base |= u64::from(host.host_config_read(bridge, 0x28, AccessWidth::W32)) << 32;
            last |= u64::from(host.host_config_read(bridge, 0x2C, AccessWidth::W32)) << 32;
        }
        (base <= last).then(|| MemWindow {
            base,
            len: last - base + 1,
        })
    };
    (window(0x20), window(0x24))
}

/// The bridge that `bus` is behind, on one of the guest's buses.
fn bridge_to(host: &mut EcamHost, bus: u8) -> Option<Bdf> {
    let from: Vec<u8> = host.guest_buses().filter(|b| *b < bus).collect();
    from.into_iter()
        .flat_map(|bus| (0..=u8::MAX).map(move |n| (bus, n)))
        .map(|(bus, n)| Bdf {
            bus,
            device: n >> 3,
            function: n & 7,
        })
        .find(|b| {
            host.host_config_read(*b, 0x0E, AccessWidth::W8) & 0x7F == 1
                && host.host_config_read(*b, 0x19, AccessWidth::W8) == u32::from(bus)
        })
}

/// Everything on `bus` that takes up PCI memory. `None` if something does of which
/// firmware does not say how much.
fn taken_memory(host: &mut EcamHost, bus: u8, handles: &[(Bdf, Handle)]) -> Option<Vec<MemWindow>> {
    let mut taken: Vec<MemWindow> = Vec::new();
    for (_, handle) in handles {
        taken.extend(bar_memory(*handle));
    }
    for n in 0..=u8::MAX {
        let bdf = Bdf {
            bus,
            device: n >> 3,
            function: n & 7,
        };
        if host.host_config_read(bdf, 0, AccessWidth::W16) == 0xFFFF {
            continue;
        }
        for (_, address, _) in memory_bars(host, bdf) {
            if !taken.iter().any(|t| t.base == address) {
                return None;
            }
        }
        let bridge = host.host_config_read(bdf, 0x0E, AccessWidth::W8) & 0x7F == 1;
        let rom = if bridge { 0x38 } else { 0x30 };
        if host.host_config_read(bdf, rom, AccessWidth::W32) & 1 != 0 {
            return None; // an expansion ROM that is switched on
        }
        if bridge {
            let (memory, prefetchable) = passed_on(host, bdf);
            taken.extend(memory);
            taken.extend(prefetchable);
        }
    }
    Some(taken)
}

/// Move the guest's BARs that firmware put above 4 GiB to free room below, where there is
/// any. The calls of `pcie.library` give a driver 32 bits for a PCI address
/// (`docs/pcie-library.md` section 7.2), so it could not map them where they are. Behind a
/// bridge the room is what the bridge passes on.
fn lower_bars(host: &mut EcamHost, bus: u8, guests: &[Bdf], handles: &[(Bdf, Handle)]) {
    const LIMIT: u64 = 1 << 32;
    let mut high = Vec::new();
    for bdf in guests.iter().filter(|b| b.bus == bus) {
        for (offset, address, wide) in memory_bars(host, *bdf) {
            if wide && address >= LIMIT {
                high.push((*bdf, offset, address));
            }
        }
    }
    if high.is_empty() {
        return;
    }
    let Some(mut taken) = taken_memory(host, bus, handles) else {
        print_line("PCI: BARs above 4 GiB stay there, as firmware does not say what is free below");
        return;
    };
    // The one window that the guest's library is told of: it leaves alone a BAR that is
    // elsewhere below 4 GiB. And only if it is this bus's: with several root bridges it
    // can be another's, where nothing would reach the function.
    let window = host
        .host_layout()
        .map(|layout| MemWindow {
            base: layout.window_base,
            len: layout.window_len,
        })
        .and_then(|window| match bridge_to(host, bus) {
            None => root_bridge_memory(Some(bus))
                .contains(&window)
                .then_some(window),
            Some(bridge) => {
                let (memory, _) = passed_on(host, bridge);
                memory
                    .filter(|m| m.base >= window.base && m.base + m.len <= window.base + window.len)
            }
        });
    let Some(window) = window else {
        print_line(
            "PCI: BARs above 4 GiB stay there, as this bus has no window that the guest knows",
        );
        return;
    };
    for (bdf, offset, from) in high {
        let name = format!(
            "{:02x}:{:02x}.{} BAR{}",
            bdf.bus,
            bdf.device,
            bdf.function,
            (offset - 0x10) / 4
        );
        let size = taken.iter().find(|t| t.base == from).map_or(0, |t| t.len);
        match find_room(window, &taken, size) {
            Some(to) if host.move_bar(bdf, offset, to as u32) => {
                print_line(&format!(
                    "PCI: {name} ({size:#x} bytes) moved from {from:#x} to {to:#x}, within a driver's reach"
                ));
                taken.push(MemWindow { base: to, len: size });
            }
            Some(_) => print_line(&format!("PCI: {name} would not move from {from:#x}")),
            None => print_line(&format!(
                "PCI: {name} stays at {from:#x}, as there is no room for its {size:#x} bytes below 4 GiB"
            )),
        }
    }
}

/// Where a PCI I/O handle's function sits on the bus.
fn pci_location(handle: Handle) -> Option<Bdf> {
    // SAFETY: `GetProtocol` (firmware's own driver may hold the protocol
    // BY_DRIVER); used only for the read-only `GetLocation` in this scope.
    let mut io = unsafe {
        boot::open_protocol::<PciIo>(
            OpenProtocolParams {
                handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    }
    .ok()?;
    let (mut seg, mut bus, mut dev, mut func) = (0usize, 0usize, 0usize, 0usize);
    let this: *mut uefi_raw::protocol::pci::io::PciIoProtocol = &mut io.0;
    // SAFETY: a valid protocol instance from firmware; `GetLocation` only
    // writes the four out-parameters.
    let st = unsafe { ((*this).get_location)(this, &mut seg, &mut bus, &mut dev, &mut func) };
    (st.is_success() && seg == 0 && bus < 256 && dev < 32 && func < 8).then_some(Bdf {
        bus: bus as u8,
        device: dev as u8,
        function: func as u8,
    })
}

fn device_path(handle: Handle) -> Option<boot::ScopedProtocol<DevicePath>> {
    // SAFETY: `GetProtocol`, and the callers only read the device path.
    unsafe {
        boot::open_protocol::<DevicePath>(
            OpenProtocolParams {
                handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    }
    .ok()
}

/// Whether there is a device behind `handle`, on PCI or not. What firmware makes up for
/// itself, such as its console splitter, has no device path.
pub fn is_a_device(handle: Handle) -> bool {
    device_path(handle).is_some()
}

/// The PCI function `handle`'s device sits behind (a disk's controller, a
/// GOP's display device), or `None` if it is not on PCI (QEMU's `ramfb`).
pub fn pci_function_behind(handle: Handle) -> Option<Bdf> {
    let path = device_path(handle)?;
    let mut rest: &DevicePath = &path;
    pci_location(boot::locate_device_path::<PciIo>(&mut rest).ok()?)
}

/// The USB controller that `handle`'s device sits behind, and whether it is an xHCI: the
/// guest has no driver for the older kinds (docs/usb.md).
pub fn usb_controller_behind(host: &mut EcamHost, handle: Handle) -> Option<(Bdf, bool)> {
    /// Serial bus controller, USB: subclass and class, at 0x0A.
    const USB: u32 = 0x0C03;
    /// The programming interface, at 0x09.
    const XHCI: u32 = 0x30;
    let bdf = pci_function_behind(handle)?;
    (host.host_config_read(bdf, 0x0A, AccessWidth::W16) == USB).then(|| {
        let kind = host.host_config_read(bdf, 0x09, AccessWidth::W8);
        (bdf, kind == XHCI)
    })
}

/// Whether `handle` is firmware's keyboard or mouse on the PC's PS/2 controller.
pub fn is_ps2(handle: Handle) -> bool {
    use uefi::proto::device_path::{DeviceSubType, DeviceType};
    /// PNP03xx, a keyboard, and PNP0Fxx, a mouse, as ACPI packs such names.
    const KINDS: [[u8; 3]; 2] = [[0xD0, 0x41, 0x03], [0xD0, 0x41, 0x0F]];
    let Some(path) = device_path(handle) else {
        return false;
    };
    // Firmware may put a node of its own after this one, or use the longer form, which has the
    // name of a compatible device at byte 8.
    let is_one = |node: &uefi::proto::device_path::DevicePathNode| {
        let names: &[usize] = match node.full_type() {
            (DeviceType::ACPI, DeviceSubType::ACPI) => &[0],
            (DeviceType::ACPI, DeviceSubType::ACPI_EXPANDED) => &[0, 8],
            _ => &[],
        };
        names.iter().any(|&at| {
            node.data()
                .get(at..at + 4)
                .is_some_and(|id| KINDS.contains(&[id[0], id[1], id[3]]))
        })
    };
    path.node_iter().any(is_one)
}

/// Take the PS/2 controller from firmware and give it to the guest. The error says why not;
/// firmware then has it again.
pub fn give_ps2(host: &mut EcamHost) -> Result<(), &'static str> {
    let ports = host_ports().ok_or("this host has no such controller")?;
    // Not only those that are a keyboard or a pointer: one may be the child of the device that
    // the driver is on, and stopping it on the child stops nothing.
    let mut handles =
        boot::find_handles::<DevicePath>().map_err(|_| "firmware will not list its devices")?;
    handles.retain(|&h| is_ps2(h));
    let let_go = handles
        .iter()
        .all(|&h| match boot::disconnect_controller(h, None, None) {
            Ok(()) => true,
            // Nothing is on it, or it went away with its parent.
            Err(e) => matches!(
                e.status(),
                uefi::Status::NOT_FOUND | uefi::Status::INVALID_PARAMETER
            ),
        });
    let given = if let_go {
        I8042::new(ports).ok_or("no controller answers at ports 0x60 and 0x64")
    } else {
        Err("firmware's driver would not let go of it")
    };
    match given {
        Ok(controller) => {
            host.set_i8042(controller);
            Ok(())
        }
        Err(why) => {
            for h in handles {
                let _ = boot::connect_controller(h, &[], None, true);
            }
            Err(why)
        }
    }
}

/// The device path of the disk that `handle` is a partition of, or `None` if it is none.
pub fn disk_of_partition(handle: Handle) -> Option<Vec<u8>> {
    use uefi::proto::device_path::{DeviceSubType, DeviceType};
    let path = device_path(handle)?;
    let mut disk = Vec::new();
    let mut nodes = path.node_iter().peekable();
    while let Some(node) = nodes.next() {
        if nodes.peek().is_none() {
            let partition = (DeviceType::MEDIA, DeviceSubType::MEDIA_HARD_DRIVE);
            return (node.full_type() == partition).then_some(disk);
        }
        disk.extend_from_slice(&[node.device_type().0, node.sub_type().0]);
        disk.extend_from_slice(&node.length().to_le_bytes());
        disk.extend_from_slice(node.data());
    }
    None
}

/// The disk with the partition that firmware started the board from.
pub fn own_disk() -> Option<Vec<u8>> {
    // SAFETY: `GetProtocol`, read-only use of our own image's `DeviceHandle` in this scope.
    let image = unsafe {
        boot::open_protocol::<uefi::proto::loaded_image::LoadedImage>(
            OpenProtocolParams {
                handle: boot::image_handle(),
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    }
    .ok()?;
    disk_of_partition(image.device()?)
}

/// Where `handle`'s device sits, for the log: `PCI bb:dd.f`, or `not on
/// PCI`.
pub fn describe_location(handle: Handle) -> String {
    match pci_function_behind(handle) {
        Some(b) => format!("PCI {:02x}:{:02x}.{}", b.bus, b.device, b.function),
        None => String::from("not on PCI"),
    }
}

/// Let the guest have message interrupts, if this host can take them.
fn offer_messages(host: &mut EcamHost) -> bool {
    match super::irq::Messages::new() {
        Ok(messages) => {
            host.set_messages(messages.target, messages.take);
            print_line(&format!(
                "PCI: IRQ SELFTEST PASSED -- MSI and MSI-X go to {:#x}, vectors {:#x} to {:#x}",
                messages.target.address,
                messages.target.data,
                messages.target.data + messages.target.count - 1
            ));
            true
        }
        Err(why) => {
            print_line(&format!("PCI: no MSI or MSI-X, as {why}"));
            false
        }
    }
}

/// The real ECAM bus for an interactive session: the same backend the
/// self-check builds, without the self-check (which reprograms an AHCI
/// controller that may carry the user's disk). `old_cards` are to have no message
/// interrupts.
pub fn guest_bus(old_cards: bool) -> Option<EcamHost> {
    let region = ecam_region()?;
    let windows = root_bridge_windows();
    let mut host = EcamBackend::new(VolatileMmio, region, &windows);
    if host.windows_truncated() || host.functions_truncated() {
        print_line("PCI: the bus does not fit the backend's tables -- guest gets no PCI");
        return None;
    }
    if !old_cards {
        offer_messages(&mut host);
    }
    Some(host)
}

/// Watch the PC's own interrupt lines for the guest's functions older than PCI 2.3, and
/// for those that `as_old` picks.
fn watch_lines(host: &mut EcamHost, as_old: impl Fn(Bdf) -> bool) {
    // Without lines there may still be functions that need them, and the log has to say so.
    let (lines, why) = match board_cpu::pic::lines() {
        Ok(lines) => (lines, "firmware names no usable line"),
        Err(why) => {
            let none = HostLines {
                levels: || 0,
                line_of: |_, _, _| None,
            };
            (none, why)
        }
    };
    host.set_lines(lines, as_old, |b, line| {
        let name = format!("{:02x}:{:02x}.{}", b.bus, b.device, b.function);
        print_line(&match line {
            Some(line) => format!(
                "PCI: {name}: an older card, its interrupts come by line {line}{}",
                if (lines.levels)() >> line & 1 != 0 {
                    " (up already)"
                } else {
                    ""
                }
            ),
            None => format!("PCI: {name}: an older card, and its interrupts are LOST, as {why}"),
        });
    });
}

/// Whether a function is there for the guest, after [`hand_over`].
pub fn guest_sees(host: &mut EcamHost, bdf: Bdf) -> bool {
    // As the guest reads it: all ones where there is nothing for it.
    host.guest_buses().any(|bus| bus == bdf.bus)
        && host.config_read(bdf, 0, AccessWidth::W16) != 0xFFFF
}

/// The display that the board draws on through firmware, and that a driver of the guest's may
/// claim (`docs/pcie-library.md` §14.8).
pub struct SharedDisplay {
    pub bdf: Bdf,
    handle: Handle,
    /// Its firmware driver talks to it through rings in memory, and waits for the answers. So
    /// it has to stop before another driver resets the device. Any other card is left as it is:
    /// its driver does nothing unless called, and to stop it could turn off a screen
    /// that the next one expects to be on.
    virtio: bool,
    /// Its config space in memory.
    config: u64,
    /// What firmware had enabled on the function.
    attributes: uefi_raw::protocol::pci::io::PciIoProtocolAttributes,
}

impl SharedDisplay {
    pub fn new(host: &mut EcamHost, bdf: Bdf) -> Option<SharedDisplay> {
        let handle = boot::find_handles::<PciIo>()
            .ok()?
            .into_iter()
            .find(|&h| pci_location(h) == Some(bdf))?;
        Some(SharedDisplay {
            bdf,
            handle,
            virtio: host.host_config_read(bdf, 0, AccessWidth::W16) == VENDOR_VIRTIO,
            config: host.region().base
                + (u64::from(bdf.bus) << 20
                    | u64::from(bdf.device) << 15
                    | u64::from(bdf.function) << 12),
            attributes: Default::default(),
        })
    }

    /// Whether firmware still draws on the card when something is written to its console.
    pub fn console_draws(&self) -> bool {
        !self.virtio
    }

    /// Firmware is to leave the card alone from now on.
    pub fn give(&mut self) -> Result<&'static str, uefi::Status> {
        use uefi_raw::protocol::pci::io::PciIoProtocolAttributeOperation as Operation;
        self.attributes = pci_attributes(self.handle, Operation::GET, Default::default())?;
        if !self.virtio {
            return Ok("firmware's driver is not called any more");
        }
        // A driver that stops may turn decoding off. The guest's library has turned it on, and
        // tells its drivers that it is.
        let decode = |how| {
            pci_attributes(
                self.handle,
                Operation::ENABLE,
                uefi_raw::protocol::pci::io::PciIoProtocolAttributes::MEMORY,
            )
            .map(|_| how)
            .inspect_err(|_| {
                let _ = boot::connect_controller(self.handle, &[], None, true);
            })
        };
        match boot::disconnect_controller(self.handle, None, None) {
            Ok(()) => decode("firmware's driver disconnected"),
            Err(e) if e.status() == uefi::Status::NOT_FOUND => decode("no firmware driver"),
            Err(e) => {
                // It may have stopped in part.
                let _ = boot::connect_controller(self.handle, &[], None, true);
                Err(e.status())
            }
        }
    }

    /// Firmware is to have the card again, in whatever state it is.
    pub fn take_back(&mut self) -> Result<(), uefi::Status> {
        use uefi_raw::protocol::pci::io::PciIoProtocolAttributeOperation as Operation;
        if self.virtio {
            // One that is a VGA as well shows the last picture of the guest's until then, and
            // firmware's driver for the VGA does not know.
            if !super::virtio_input::reset_function(self.config) {
                print_line("display: the device does not answer to a reset");
            }
            return boot::connect_controller(self.handle, &[], None, true).map_err(|e| e.status());
        }
        pci_attributes(self.handle, Operation::ENABLE, self.attributes).map(|_| ())
    }
}

/// Firmware's own `Attributes` call for a PCI function.
fn pci_attributes(
    handle: Handle,
    operation: uefi_raw::protocol::pci::io::PciIoProtocolAttributeOperation,
    attributes: uefi_raw::protocol::pci::io::PciIoProtocolAttributes,
) -> Result<uefi_raw::protocol::pci::io::PciIoProtocolAttributes, uefi::Status> {
    // SAFETY: `GetProtocol`, as in `pci_location`; the protocol is used in this scope only.
    let mut io = unsafe {
        boot::open_protocol::<PciIo>(
            OpenProtocolParams {
                handle,
                agent: boot::image_handle(),
                controller: None,
            },
            OpenProtocolAttributes::GetProtocol,
        )
    }
    .map_err(|e| e.status())?;
    let this: *mut uefi_raw::protocol::pci::io::PciIoProtocol = &mut io.0;
    let mut result = Default::default();
    // SAFETY: a valid protocol instance from firmware, and an out-parameter that lives longer.
    let status = unsafe { ((*this).attributes)(this, operation, attributes, &mut result) };
    if status.is_success() {
        Ok(result)
    } else {
        Err(status)
    }
}

/// Let firmware's drivers have their devices again: `only` that function, or all of them
/// after a [`hand_over`] that failed halfway. Firmware may have stopped some of a
/// function's drivers before it refused to stop the last.
pub fn take_back(only: Option<Bdf>) {
    for handle in boot::find_handles::<PciIo>().unwrap_or_default() {
        if only.is_none() || pci_location(handle) == only {
            // One with no driver fails, and is as it was.
            let _ = boot::connect_controller(handle, &[], None, true);
        }
    }
}

/// Split the bus between the host and the guest for an interactive
/// session (`docs/pcie-library.md` §14.3).
///
/// - The guest has bus 0 and every bus behind it ([`EcamBackend::confine_guest_below`]).
///   Those of another root bridge stay the host's, hidden, with their firmware drivers.
/// - Of those the host keeps every function behind a handle in `in_use`
///   (the hostblk disk, the ESP, the display it presents on, its console
///   input and serial devices) and every virtio input device
///   (`virtio_input.rs` drives them): those are hidden from the guest.
/// - Bridges are never kept or hidden: they stay visible, read-only as
///   always (an ISA serial port's handle leads to q35's LPC bridge).
/// - A device whose function 0 ends up hidden -- kept, or its firmware
///   driver will not let go -- has all its functions hidden, none of them
///   disconnected, since a guest scan that finds function 0 absent looks
///   no further.
/// - Every other function goes to the guest after firmware's driver is
///   disconnected from it, so firmware and the guest never drive one
///   device; one whose driver will not let go is hidden instead.
///
/// Returns `false` if something that must be hidden could not be (the
/// list is full), having said why; the caller must then not attach the
/// bus. Everything the host keeps is hidden before any driver is
/// disconnected, and a full list met later, at a refusing driver, stops
/// before any further disconnect.
///
/// `old_cards` takes all of the guest's functions for older than PCI 2.3.
///
/// With `keep_disks` the host also keeps every controller of internal disks
/// ([`EcamBackend::is_disk_controller`]), whoever uses it.
///
/// `shared` is the guest's to see and firmware's to go on with, until a driver claims it.
pub fn hand_over(
    host: &mut EcamHost,
    in_use: &[Handle],
    old_cards: bool,
    keep_disks: bool,
    shared: Option<Bdf>,
) -> bool {
    /// The one that the guest's libraries start from.
    const GUEST_BUS: u8 = 0;
    host.confine_guest_below(GUEST_BUS);
    let guest_buses: Vec<u8> = host.guest_buses().collect();
    let wanted: Vec<Bdf> = in_use
        .iter()
        .filter_map(|&h| pci_function_behind(h))
        .collect();
    for b in wanted.iter().filter(|b| !guest_buses.contains(&b.bus)) {
        print_line(&format!(
            "PCI: {:02x}:{:02x}.{}: the host uses it; off the guest's buses, so hidden with the rest",
            b.bus, b.device, b.function
        ));
    }
    let region = host.region();
    if !(region.start_bus..=region.end_bus).contains(&GUEST_BUS) {
        print_line("PCI: the ECAM window does not cover bus 0 -- the guest gets no functions");
        return true;
    }
    let pci_handles: Vec<(Bdf, Handle)> = boot::find_handles::<PciIo>()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|h| Some((pci_location(h)?, h)))
        .collect();

    // Pass 1: every present function on the guest's buses, by device.
    struct Function {
        bdf: Bdf,
        name: String,
        bridge: bool,
        kept: bool,
    }
    let mut devices: Vec<Vec<Function>> = Vec::new();
    let mut disks = 0;
    for (bus, device) in guest_buses
        .iter()
        .flat_map(|bus| (0u8..32).map(move |device| (*bus, device)))
    {
        let mut functions = Vec::new();
        for function in 0u8..8 {
            let bdf = Bdf {
                bus,
                device,
                function,
            };
            let id = host.host_config_read(bdf, 0, AccessWidth::W32);
            // Nothing is hidden yet but what is no device of its own.
            if id & 0xFFFF == 0xFFFF || host.is_hidden(bdf) {
                if function == 0 {
                    break;
                }
                continue;
            }
            let class = host.host_config_read(bdf, 0x0B, AccessWidth::W8);
            let header = host.host_config_read(bdf, 0x0E, AccessWidth::W8);
            let bridge = class == 0x06 || matches!(header & 0x7F, 1 | 2);
            let disk = keep_disks && !bridge && host.is_disk_controller(bdf);
            disks += usize::from(disk);
            let virtio_input = id & 0xFFFF == VENDOR_VIRTIO && id >> 16 == DEVICE_VIRTIO_INPUT;
            functions.push(Function {
                bdf,
                name: format!(
                    "{:02x}:{:02x}.{} {:04x}:{:04x} class {class:02x}",
                    bus,
                    device,
                    function,
                    id & 0xFFFF,
                    id >> 16
                ),
                bridge,
                kept: !bridge && (virtio_input || disk || wanted.contains(&bdf)),
            });
            if function == 0 && header & 0x80 == 0 {
                break; // single-function device
            }
        }
        if !functions.is_empty() {
            devices.push(functions);
        }
    }

    if keep_disks {
        print_line(&format!(
            "PCI: internal_disks = no: {disks} controller(s) of internal disks, none for the guest"
        ));
    }

    // Hide `fs`, bridges excepted, saying `why`; `false` once the list is
    // full.
    let hide = |host: &mut EcamHost, fs: &[Function], why: &str| -> bool {
        for f in fs {
            if f.bridge {
                print_line(&format!("PCI: {}: bridge, visible read-only", f.name));
            } else if host.hide(f.bdf) {
                print_line(&format!("PCI: {}: {why} (hidden from the guest)", f.name));
            } else {
                print_line(&format!(
                    "PCI: {}: must be hidden but the list is full (MAX_HIDDEN)",
                    f.name
                ));
                return false;
            }
        }
        true
    };

    // A guest that finds no function 0 looks no further, and does not find a bridge beside it.
    // What is behind that one stays the host's, with its drivers.
    let keep_behind = |host: &mut EcamHost, fs: &[Function]| {
        for f in fs.iter().filter(|f| f.bridge) {
            let had = host.guest_buses().count();
            host.keep_buses_behind(f.bdf);
            if host.guest_buses().count() != had {
                print_line(&format!(
                    "PCI: {}: the guest cannot find this bridge, so the host keeps what is behind it",
                    f.name
                ));
            }
        }
    };

    // Pass 2: hide what the host keeps -- whole devices when function 0 is
    // kept -- before touching any firmware driver.
    for fs in &devices {
        let ok = if fs[0].kept {
            keep_behind(host, fs);
            hide(host, fs, "the host keeps it")
        } else {
            fs.iter()
                .filter(|f| f.kept)
                .all(|f| hide(host, core::slice::from_ref(f), "the host keeps it"))
        };
        if !ok {
            return false;
        }
    }

    // Pass 3: the rest is the guest's, once firmware lets go of it --
    // function 0 first, so a refusal there hides the device whole.
    let disconnect = |bdf: Bdf| match pci_handles.iter().find(|(b, _)| *b == bdf) {
        Some((_, h)) => match boot::disconnect_controller(*h, None, None) {
            Ok(()) => Some("firmware's driver disconnected"),
            Err(e) if e.status() == uefi::Status::NOT_FOUND => Some("no firmware driver"),
            Err(_) => None,
        },
        None => Some("no firmware handle"),
    };
    const REFUSED: &str = "firmware's driver would not disconnect";
    for fs in devices.iter().filter(|fs| !fs[0].kept) {
        // By bus, so a bridge comes before what is behind it.
        if !host.guest_buses().any(|bus| bus == fs[0].bdf.bus) {
            continue;
        }
        for (n, f) in fs.iter().enumerate() {
            if f.kept {
                continue; // hidden in pass 2
            }
            if f.bridge {
                print_line(&format!("PCI: {}: bridge, visible read-only", f.name));
                continue;
            }
            if shared == Some(f.bdf) {
                print_line(&format!(
                    "PCI: {}: the guest's once a driver claims it; the board draws there till then",
                    f.name
                ));
                continue;
            }
            match disconnect(f.bdf) {
                Some(what) => print_line(&format!("PCI: {}: the guest's ({what})", f.name)),
                None if n == 0 => {
                    keep_behind(host, fs);
                    // The whole device; pass 2's hides are not repeated.
                    let rest: Vec<&Function> = fs.iter().filter(|g| !g.kept).collect();
                    for g in rest {
                        if !hide(host, core::slice::from_ref(g), REFUSED) {
                            return false;
                        }
                    }
                    break;
                }
                None => {
                    if !hide(host, core::slice::from_ref(f), REFUSED) {
                        return false;
                    }
                }
            }
        }
    }

    // Nobody uses the guest's functions now.
    let guests: Vec<Bdf> = devices
        .iter()
        .flatten()
        .filter(|f| !f.bridge && !host.is_hidden(f.bdf) && shared != Some(f.bdf))
        .map(|f| f.bdf)
        .collect();
    host.open_bridges(|b, behind, state| {
        print_line(&format!(
            "PCI: {:02x}:{:02x}.{}: bus {behind:02x} is behind it{}",
            b.bus,
            b.device,
            b.function,
            match state {
                BridgeState::WasOn => "",
                BridgeState::TurnedOn => ", turned on",
                BridgeState::PartlyOff =>
                    ", but firmware gave the bridge itself no address: not all of it is turned on",
            }
        ));
    });
    for bus in host.guest_buses().collect::<Vec<u8>>() {
        lower_bars(host, bus, &guests, &pci_handles);
    }
    watch_lines(host, |_| old_cards);
    offer_ports(host);
    true
}

/// Run the M1 check: ECAM discovery, the backend, the bridge, and QEMU's
/// real AHCI controllers read through the whole stack.
pub fn run_check(all_passed: &mut bool) -> Option<EcamHost> {
    print_line("PCI: milestone 1 -- real ECAM backend under pcibridge");

    let Some(rsdp) = acpi_rsdp() else {
        report_check("PCI: ACPI RSDP in the UEFI config table", false, all_passed);
        return None;
    };
    print_line(&format!("PCI: ACPI RSDP at {rsdp:#x}"));
    let Some(region) = find_ecam(&UefiPhys, rsdp) else {
        report_check("PCI: MCFG describes a valid ECAM window", false, all_passed);
        return None;
    };
    print_line(&format!(
        "PCI: ECAM base {:#x}, segment {}, buses {}..={} ({} MiB)",
        region.base,
        region.segment,
        region.start_bus,
        region.end_bus,
        region.len() >> 20
    ));
    report_check("PCI: MCFG describes a valid ECAM window", true, all_passed);

    let windows = root_bridge_windows();
    for w in &windows {
        print_line(&format!(
            "PCI: root bridge MMIO window {:#x}..{:#x}",
            w.base,
            w.base + w.len
        ));
    }
    report_check(
        "PCI: root bridge reports at least one MMIO window",
        !windows.is_empty(),
        all_passed,
    );

    let mut backend = EcamBackend::new(VolatileMmio, region, &windows);
    print_line(&format!(
        "PCI: {} function(s) with an interrupt pin are polled for INTx",
        backend.polled_functions()
    ));

    report_check(
        "PCI: no MMIO window or INTx function was dropped for lack of table space",
        !backend.windows_truncated() && !backend.functions_truncated(),
        all_passed,
    );

    let messages = offer_messages(&mut backend);
    report_check(
        "PCI: this host takes message interrupts if it is a PC",
        messages == cfg!(target_arch = "x86_64"),
        all_passed,
    );

    check_through_bridge(&mut backend, region, &windows, all_passed);
    if cfg!(target_arch = "x86_64") {
        check_lines(region, &windows, all_passed);
        check_ports(region, &windows, all_passed);
    }

    // After the whole check (the bus, and its borrow of the backend, is
    // gone): nothing the check did may have been refused. A refusal means
    // a guest tried to program a bridge, or a function vanished mid-write.
    let refused = backend.refused_bridge_writes();
    print_line(&format!(
        "PCI: {refused} config write(s) to bridges refused, {} to absent functions dropped",
        backend.refused_absent_writes()
    ));
    report_check("PCI: no config write was refused", refused == 0, all_passed);
    // Nothing is handed over to the guest that boots next: firmware still drives its
    // devices, and nobody turns on the bridges.
    backend.show_only_bus(region.start_bus);
    Some(backend)
}

/// Place the bridge: the two-write Zorro III AUTOCONFIG base sequence.
fn place_bridge(bus: &mut MachineBus) {
    bus.write_byte(
        machine_core::autoconfig::AUTOCONFIG_BASE + machine_core::autoconfig::ec::Z3_BASEADDRESS,
        (BRIDGE_BASE >> 24) as u8,
    );
    bus.write_byte(
        machine_core::autoconfig::AUTOCONFIG_BASE
            + machine_core::autoconfig::ec::Z3_BASEADDRESS
            + 1,
        (BRIDGE_BASE >> 16) as u8,
    );
}

fn check_through_bridge(
    backend: &mut EcamBackend<VolatileMmio>,
    region: EcamRegion,
    windows: &[MemWindow],
    all_passed: &mut bool,
) {
    // SAFETY: single-threaded; this static is also used by `run_checks` and
    // `boot_aros`, but only ever one at a time (this function returns, and
    // its bus is dropped, before either starts).
    let chip_ram: &mut [u8; CHIP_RAM_SIZE] = unsafe { &mut *addr_of_mut!(CHIP_RAM) };
    static ROM: [u8; ROM_WINDOW_SIZE / 4] = [0; ROM_WINDOW_SIZE / 4];
    let mut bus =
        MachineBus::new(chip_ram, &ROM).with_pcibridge_personality(backend, Personality::PcieDisk);

    place_bridge(&mut bus);
    report_check(
        "PCI: pcibridge placed and answering (VERSION 2)",
        bus.pcibridge_board_base() == Some(BRIDGE_BASE)
            && get32(&mut bus, BRIDGE_BASE + reg::VERSION) == 2,
        all_passed,
    );

    // Walk bus 0 exactly as the guest library does: every device's function
    // 0, and the other functions where the header says multifunction.
    let first_bus = region.start_bus;
    let mut found = 0u32;
    let mut ahci: Vec<(u8, u8, u8)> = Vec::new();
    for dev in 0u8..32 {
        let Some(id) = cfg(&mut bus, (first_bus, dev, 0), 0, 4, None) else {
            continue;
        };
        if id & 0xFFFF == 0xFFFF {
            continue;
        }
        let multi =
            cfg(&mut bus, (first_bus, dev, 0), 0x0C, 4, None).unwrap_or(0) >> 16 & 0x80 != 0;
        for func in 0u8..(if multi { 8 } else { 1 }) {
            let bdf = (first_bus, dev, func);
            let Some(id) = cfg(&mut bus, bdf, 0, 4, None) else {
                continue;
            };
            if id & 0xFFFF == 0xFFFF {
                continue;
            }
            let class = cfg(&mut bus, bdf, 8, 4, None).unwrap_or(0) >> 8;
            print_line(&format!(
                "PCI: {:02x}:{:02x}.{} {:04x}:{:04x} class {:06x}",
                bdf.0,
                bdf.1,
                bdf.2,
                id & 0xFFFF,
                id >> 16,
                class
            ));
            found += 1;
            if class == 0x010601 {
                ahci.push(bdf);
            }
        }
    }
    report_check(
        "PCI: bus 0 enumerates through the bridge",
        found >= 2,
        all_passed,
    );
    print_line(&format!(
        "PCI: {found} function(s), {} AHCI controller(s)",
        ahci.len()
    ));
    report_check(
        "PCI: an AHCI controller (class 010601) is visible",
        !ahci.is_empty(),
        all_passed,
    );

    for bdf in &ahci {
        check_ahci(&mut bus, *bdf, all_passed);
    }

    // M2: what the bridge tells the guest about this host, checked against
    // what the host really is -- and then the real thing: an AHCI IDENTIFY
    // through the DMA table.
    check_host_layout(&mut bus, windows, first_bus, all_passed);
    // QEMU's built-in ICH9 AHCI is the controller UEFI itself drives (it
    // holds the ESP), at the fixed q35 slot 00:1f.2; the extra controller
    // `scripts/run-qemu-q35.sh` adds is the one this check may reprogram.
    // Exclude the firmware's by that address, so a different QEMU layout
    // makes the check FAIL (no controller picked) instead of ever touching
    // firmware's.
    let target = ahci.iter().copied().find(|b| *b != (first_bus, 0x1f, 2));
    report_check(
        "PCI: a second AHCI controller (not the firmware's) is available for the DMA check",
        target.is_some(),
        all_passed,
    );
    if let Some(bdf) = target {
        ahci_identify(&mut bus, bdf, all_passed);
    }

    check_interrupts(&mut bus, first_bus, all_passed);

    // The aperture's allow-list: addresses outside the root bridge's MMIO
    // windows must read all-ones, even when the guest names them. Targets
    // are derived, not assumed: low memory, the ECAM window itself, and the
    // byte just below and just above every window. Anything that happens to
    // fall inside some window is not a valid "outside" probe and is
    // skipped, but the check fails unless enough real probes were made, so
    // it can never pass by testing nothing.
    let inside = |a: u64| windows.iter().any(|w| a >= w.base && a - w.base < w.len);
    // (address, is a window-edge probe). A window whose end would overflow
    // has no "just above" address; it simply contributes no such probe.
    let mut targets: Vec<(u64, bool)> =
        vec![(0x1000, false), (0xF_0000, false), (region.base, false)];
    for w in windows {
        targets.push((w.base.saturating_sub(0x1000), true)); // 4 KiB below
        if let Some(end) = w.base.checked_add(w.len) {
            targets.push((end, true)); // first address past the window
        }
    }
    let (mut probed, mut edges, mut leaked) = (0u32, 0u32, 0u32);
    for (t, edge) in targets {
        // The bridge's APERTURE_BASE is 32 bits; a higher target cannot be
        // named by the guest at all.
        if t > u32::MAX as u64 || inside(t) {
            continue;
        }
        put32(&mut bus, BRIDGE_BASE + reg::APERTURE_BASE, t as u32);
        probed += 1;
        edges += edge as u32;
        if bus.read_long(BRIDGE_BASE + machine_core::pcibridge::APERTURE_BASE_OFFSET) != 0xFFFF_FFFF
        {
            leaked += 1;
        }
    }
    print_line(&format!(
        "PCI: aperture probed {probed} address(es) outside the windows ({edges} at a window edge), {leaked} answered"
    ));
    report_check(
        "PCI: CPU aperture refuses addresses outside the root bridge's windows (device DMA is not confined)",
        probed >= 3 && edges >= 1 && leaked == 0,
        all_passed,
    );

    report_check(
        "PCI: INTX_STATUS reads idle (0) with nothing asserting",
        get32(&mut bus, BRIDGE_BASE + reg::INTX_STATUS) == 0,
        all_passed,
    );
}

/// Read one AHCI controller's ABAR registers through the bridge's aperture:
/// the real controller QEMU emulates answering, byte-lane-correct.
fn check_ahci(bus: &mut MachineBus, bdf: (u8, u8, u8), all_passed: &mut bool) {
    let name: String = format!("{:02x}:{:02x}.{}", bdf.0, bdf.1, bdf.2);
    let command = cfg(bus, bdf, 4, 2, None).unwrap_or(0);
    let bar5 = cfg(bus, bdf, 0x24, 4, None).unwrap_or(0);
    print_line(&format!(
        "PCI: {name} COMMAND {command:#06x} BAR5 {bar5:#010x}"
    ));
    // memory BAR (bit 0 clear), 32-bit (type bits 2:1 == 0), assigned
    let usable = bar5 & 1 == 0 && (bar5 >> 1) & 3 == 0 && bar5 & !0xF != 0;
    report_check(
        &format!("PCI: {name} has an assigned 32-bit memory BAR5 (ABAR)"),
        usable,
        all_passed,
    );
    if !usable {
        return;
    }
    // Firmware normally has memory decode on; make it so if it does not
    // (the guest library does the same during BAR assignment).
    if command & 2 == 0 {
        cfg(bus, bdf, 4, 2, Some(command | 2));
    }

    put32(bus, BRIDGE_BASE + reg::APERTURE_BASE, bar5 & !0xF);
    let ap = BRIDGE_BASE + machine_core::pcibridge::APERTURE_BASE_OFFSET;
    // The aperture is address-invariant: byte k of the window is byte k of
    // PCI memory, so a big-endian 68k long load of a little-endian register
    // arrives byte-swapped and `swap_bytes` recovers the register value --
    // exactly what pcie.library's pci_inl does.
    let reg_le = |bus: &mut MachineBus, off: u32| bus.read_long(ap + off).swap_bytes();
    let cap = reg_le(bus, 0x00);
    let vs = reg_le(bus, 0x10);
    let pi = reg_le(bus, 0x0C);
    print_line(&format!(
        "PCI: {name} AHCI CAP {cap:#010x} VS {vs:#010x} PI {pi:#010x}"
    ));
    report_check(
        &format!("PCI: {name} AHCI version register reads 1.x through the aperture"),
        (0x0001_0000..0x0002_0000).contains(&vs),
        all_passed,
    );
    report_check(
        &format!("PCI: {name} AHCI implements at least one port (PI != 0)"),
        pi != 0,
        all_passed,
    );
    // Sized accesses reach the device at natural width: the version's two
    // halves read back as the same 16-bit values.
    let lo = bus.read_word(ap + 0x10).swap_bytes() as u32;
    let hi = bus.read_word(ap + 0x12).swap_bytes() as u32;
    report_check(
        &format!("PCI: {name} word accesses agree with the long access"),
        hi << 16 | lo == vs,
        all_passed,
    );
}

// ---- M2: host layout and DMA, proven on the real controller ----------------

/// A little-endian 32-bit store into guest RAM (AHCI's structures are LE;
/// the 68k bus is big-endian).
fn put_le32(bus: &mut MachineBus, guest: u32, v: u32) {
    for (i, b) in v.to_le_bytes().iter().enumerate() {
        bus.write_byte(guest + i as u32, *b);
    }
}

fn get_le32(bus: &mut MachineBus, guest: u32) -> u32 {
    u32::from_le_bytes([
        bus.read_byte(guest),
        bus.read_byte(guest + 1),
        bus.read_byte(guest + 2),
        bus.read_byte(guest + 3),
    ])
}

/// The bridge's host-layout registers, against the facts: the window is the
/// root bridge's own, every 32-bit memory BAR the firmware assigned lies
/// inside it, and the DMA table's chip-RAM entry is the real address of the
/// board's chip RAM buffer.
fn check_host_layout(
    bus: &mut MachineBus,
    windows: &[MemWindow],
    first_bus: u8,
    all_passed: &mut bool,
) {
    let feat = get32(bus, BRIDGE_BASE + reg::FEATURES);
    let (base, len) = (
        get32(bus, BRIDGE_BASE + reg::WINDOW_BASE),
        get32(bus, BRIDGE_BASE + reg::WINDOW_LEN),
    );
    print_line(&format!(
        "PCI: bridge FEATURES {feat:#x}, window {base:#010x}+{len:#x}, DMA regions {}",
        get32(bus, BRIDGE_BASE + reg::DMA_COUNT)
    ));
    let want = machine_core::pcibridge::features::HOST_WINDOW
        | machine_core::pcibridge::features::BARS_PREASSIGNED
        | machine_core::pcibridge::features::DMA_MAP
        | machine_core::pcibridge::features::SLICES
        | machine_core::pcibridge::features::DIRECT;
    // `check_interrupts` is about the other one.
    let feat = feat & !features::MESSAGES;
    report_check(
        "PCI: the bridge advertises a host window, preassigned BARs, a DMA map, aperture slices and places outside the board",
        feat == want,
        all_passed,
    );
    let lowest = windows
        .iter()
        .filter(|w| w.base <= u32::MAX as u64)
        .min_by_key(|w| w.base);
    report_check(
        "PCI: the advertised window is the root bridge's lowest 32-bit window",
        lowest.is_some_and(|w| w.base == base as u64 && w.len == len as u64),
        all_passed,
    );

    // Every 32-bit memory BAR of every function: inside the window, or the
    // "firmware assigned all of them there" claim is false. (64-bit BARs
    // and I/O BARs are not what a 32-bit library maps, so they are skipped.)
    let (mut seen, mut outside) = (0u32, 0u32);
    for dev in 0u8..32 {
        for func in 0u8..8 {
            let bdf = (first_bus, dev, func);
            let Some(id) = cfg(bus, bdf, 0, 4, None) else {
                continue;
            };
            if id & 0xFFFF == 0xFFFF {
                continue;
            }
            let header = cfg(bus, bdf, 0x0C, 4, None).unwrap_or(0) >> 16 & 0x7F;
            if header != 0 {
                continue;
            }
            let mut bar = 0u16;
            while bar < 6 {
                let v = cfg(bus, bdf, 0x10 + 4 * bar, 4, None).unwrap_or(0);
                let at = bar;
                bar += 1;
                if v & 1 != 0 {
                    continue; // I/O
                }
                if (v >> 1) & 3 == 2 {
                    bar += 1; // 64-bit: its upper half is not a BAR of its own
                    continue;
                }
                if v & !0xF == 0 {
                    continue; // unassigned
                }
                seen += 1;
                if (v as u64) < base as u64 || (v as u64) >= base as u64 + len as u64 {
                    outside += 1;
                    print_line(&format!(
                        "PCI: {:02x}:{:02x}.{} BAR{at} at {v:#010x} is OUTSIDE the window",
                        bdf.0, bdf.1, bdf.2
                    ));
                }
            }
        }
    }
    print_line(&format!(
        "PCI: {seen} firmware-assigned 32-bit memory BAR(s), {outside} outside the window"
    ));
    report_check(
        "PCI: every firmware-assigned 32-bit memory BAR lies inside the advertised window",
        seen > 0 && outside == 0,
        all_passed,
    );

    // The DMA table's chip-RAM entry: guest 0, the full size, and bus base =
    // the real address of the buffer the board gave MachineBus as chip RAM.
    let entry = BRIDGE_BASE + reg::DMA_TABLE;
    let real = core::ptr::addr_of!(CHIP_RAM) as usize as u64;
    let got = (get32(bus, entry) as u64, get32(bus, entry + 4) as u64);
    let bus_base = (get32(bus, entry + 8) as u64) << 32 | get32(bus, entry + 12) as u64;
    print_line(&format!(
        "PCI: DMA table chip RAM: guest {:#x}+{:#x} -> bus {bus_base:#x} (the buffer is at {real:#x})",
        got.0, got.1
    ));
    report_check(
        "PCI: the DMA table maps chip RAM at the buffer's real (host physical) address",
        got == (0, CHIP_RAM_SIZE as u64) && bus_base == real,
        all_passed,
    );
    report_check(
        "PCI: that bus address fits the 32 bits a driver can express",
        bus_base < (1 << 32) && bus_base + CHIP_RAM_SIZE as u64 <= (1 << 32),
        all_passed,
    );
}

/// AHCI HBA / port register offsets (AHCI 1.3.1).
mod ahci_reg {
    pub const GHC: u32 = 0x04;
    pub const IS: u32 = 0x08;
    pub const PI: u32 = 0x0C;
    pub const PORT0: u32 = 0x100;
    pub const PORT_STRIDE: u32 = 0x80;
    pub const CLB: u32 = 0x00;
    pub const CLBU: u32 = 0x04;
    pub const FB: u32 = 0x08;
    pub const FBU: u32 = 0x0C;
    pub const P_IS: u32 = 0x10;
    pub const P_IE: u32 = 0x14;
    pub const CMD: u32 = 0x18;
    pub const TFD: u32 = 0x20;
    pub const SIG: u32 = 0x24;
    pub const SSTS: u32 = 0x28;
    pub const SERR: u32 = 0x30;
    pub const CI: u32 = 0x38;
}

/// Program QEMU's real AHCI controller the way `sata.device` does and
/// IDENTIFY its disk, with the controller DMAing into **guest RAM at bus
/// addresses taken from the bridge's DMA table**. If that table were wrong
/// the 512 bytes would land elsewhere (or the controller would fault); the
/// model string arriving in our buffer is the proof.
fn ahci_identify(bus: &mut MachineBus, bdf: (u8, u8, u8), all_passed: &mut bool) {
    let name = format!("{:02x}:{:02x}.{}", bdf.0, bdf.1, bdf.2);
    let bar5 = cfg(bus, bdf, 0x24, 4, None).unwrap_or(0) & !0xF;
    // Memory decode and bus mastering, as pcie.library (and sata.device)
    // set them: the controller cannot fetch its command list without
    // mastering, and the check must not depend on what firmware left on.
    let command = cfg(bus, bdf, 4, 2, None).unwrap_or(0);
    cfg(bus, bdf, 4, 2, Some(command | 0x6));
    put32(bus, BRIDGE_BASE + reg::APERTURE_BASE, bar5);
    let ap = BRIDGE_BASE + machine_core::pcibridge::APERTURE_BASE_OFFSET;
    let rd = |bus: &mut MachineBus, off: u32| bus.read_long(ap + off).swap_bytes();
    let wr = |bus: &mut MachineBus, off: u32, v: u32| bus.write_long(ap + off, v.swap_bytes());

    // Bus address of guest RAM address `g`, from the bridge's table.
    let entry = BRIDGE_BASE + reg::DMA_TABLE;
    let (base_hi, base_lo) = (get32(bus, entry + 8), get32(bus, entry + 12));
    // Checked: a table whose bus range does not fit 32 bits must stop this
    // check, not wrap into an address the controller would DMA to.
    let in_range = |g: u32| base_lo.checked_add(g);
    if base_hi != 0 || in_range(CHIP_RAM_SIZE as u32).is_none() {
        report_check(
            &format!("PCI: {name} DMA table bus range fits below 4 GiB"),
            false,
            all_passed,
        );
        return;
    }
    // Every guest address used below lies inside chip RAM, which the check
    // above proved fits, so this plain add cannot wrap.
    let to_bus = |g: u32| -> u32 { base_lo + g };

    // AHCI enable, find the port with a device on it.
    let ghc = rd(bus, ahci_reg::GHC);
    wr(bus, ahci_reg::GHC, ghc | 0x8000_0000);
    let pi = rd(bus, ahci_reg::PI);
    let port = (0..32u32).find(|p| {
        pi & (1 << p) != 0
            && rd(
                bus,
                ahci_reg::PORT0 + p * ahci_reg::PORT_STRIDE + ahci_reg::SSTS,
            ) & 0xF
                == 3
    });
    let Some(port) = port else {
        report_check(
            &format!("PCI: {name} has a port with a device present"),
            false,
            all_passed,
        );
        return;
    };
    let p = ahci_reg::PORT0 + port * ahci_reg::PORT_STRIDE;
    print_line(&format!(
        "PCI: {name} port {port} has a device (SSTS {:#x})",
        rd(bus, p + ahci_reg::SSTS)
    ));

    let wait = |bus: &mut MachineBus, off: u32, mask: u32, want: u32| -> bool {
        for _ in 0..200_000 {
            if rd(bus, off) & mask == want {
                return true;
            }
        }
        false
    };

    // Stop the engine (FRE/ST off, wait CR/FR clear), as sata.device does.
    let cmd = rd(bus, p + ahci_reg::CMD);
    wr(bus, p + ahci_reg::CMD, cmd & !1);
    let stopped = wait(bus, p + ahci_reg::CMD, 1 << 15, 0);
    let cmd = rd(bus, p + ahci_reg::CMD);
    wr(bus, p + ahci_reg::CMD, cmd & !0x10);
    let stopped = stopped && wait(bus, p + ahci_reg::CMD, 1 << 14, 0);
    report_check(
        &format!("PCI: {name} port {port} engine stops"),
        stopped,
        all_passed,
    );
    if !stopped {
        return;
    }

    // Guest RAM layout (chip RAM, at a guest address well inside it): the
    // command list (1 KiB-aligned), the received-FIS area, the command
    // table (128-byte-aligned) and the data buffer -- sata.device's own.
    //
    // AHCI wants the command list 1 KiB-aligned *as the controller sees it*
    // -- a bus address. The board's chip RAM buffer is not itself aligned
    // (it sits at an arbitrary address in the UEFI image), so the guest
    // address is nudged until its bus address is, exactly the adjustment
    // sata.device computes from pci_logic_to_physic_addr().
    // (Well above the 512 KB ROM overlay a freshly reset MachineBus maps at
    // address 0: below it, guest reads would see the ROM, not the RAM the
    // controller DMAs into.)
    const BUFFER_AT: u32 = 0x0010_0000;
    let adjust = 0u32.wrapping_sub(to_bus(BUFFER_AT)) & 1023;
    let g = BUFFER_AT + adjust;
    print_line(&format!(
        "PCI: {name} command list at guest {g:#x}, bus {:#x}",
        to_bus(g)
    ));
    let (list, fis, table, data) = (g, g + 1024, g + 1280, g + 2048);
    for off in (0..4096).step_by(4) {
        put_le32(bus, g + off, 0);
    }
    wr(bus, p + ahci_reg::CLB, to_bus(list));
    wr(bus, p + ahci_reg::CLBU, 0);
    wr(bus, p + ahci_reg::FB, to_bus(fis));
    wr(bus, p + ahci_reg::FBU, 0);
    wr(bus, p + ahci_reg::SERR, !0);
    wr(bus, p + ahci_reg::P_IS, !0);
    wr(bus, ahci_reg::IS, 1 << port);
    wr(bus, p + ahci_reg::P_IE, 0x0040_004F);
    let cmd = rd(bus, p + ahci_reg::CMD);
    wr(bus, p + ahci_reg::CMD, cmd | 0x10);
    wr(bus, p + ahci_reg::CMD, cmd | 0x11);
    report_check(
        &format!("PCI: {name} device ready (SIG 0x101, not busy)"),
        rd(bus, p + ahci_reg::SIG) == 0x101 && wait(bus, p + ahci_reg::TFD, 0x88, 0),
        all_passed,
    );

    // One command: IDENTIFY DEVICE (0xEC), one PRD for the 512-byte buffer.
    put_le32(bus, list, 5 | 1 << 16); // CFL = 5 dwords, PRDTL = 1
    put_le32(bus, list + 8, to_bus(table));
    // H2D register FIS, byte 0 = type 0x27, byte 1 = C bit (0x80), byte 2 = command 0xEC
    put_le32(bus, table, 0x00EC_8027);
    put_le32(bus, table + 128, to_bus(data)); // PRD: data base
    put_le32(bus, table + 128 + 12, 511 | 1 << 31); // 512 bytes, interrupt on completion
    wr(bus, ahci_reg::GHC, 0x8000_0002); // AE | IE
    wr(bus, p + ahci_reg::CI, 1);
    let done = wait(bus, p + ahci_reg::CI, 1, 0);
    report_check(
        &format!("PCI: {name} IDENTIFY command completes"),
        done,
        all_passed,
    );
    // The controller writes the byte count it moved back into the command
    // header it fetched from guest RAM: a second read of memory it reached
    // through the translated address.
    report_check(
        &format!(
            "PCI: {name} the controller wrote PRDBC = 512 into the command header in guest RAM"
        ),
        get_le32(bus, list + 4) == 512,
        all_passed,
    );

    // The controller raised its interrupt: the polled INTx path with a live
    // device (what M1 could not test). Read until it shows or we give up.
    let mut intx = 0;
    for _ in 0..100_000 {
        intx = get32(bus, BRIDGE_BASE + reg::INTX_STATUS);
        if intx != 0 {
            break;
        }
    }
    print_line(&format!(
        "PCI: {name} INTX_STATUS after completion {intx:#x}"
    ));
    report_check(
        &format!("PCI: {name} completion interrupt reaches INTX_STATUS"),
        intx != 0,
        all_passed,
    );
    // Acknowledge it the way sata.device does (port IS, then HBA IS) and the
    // line must fall -- a stale 'asserted' would be an interrupt storm.
    let pis = rd(bus, p + ahci_reg::P_IS);
    wr(bus, p + ahci_reg::P_IS, pis);
    wr(bus, ahci_reg::IS, 1 << port);
    let mut after = !0;
    for _ in 0..100_000 {
        after = get32(bus, BRIDGE_BASE + reg::INTX_STATUS);
        if after == 0 {
            break;
        }
    }
    report_check(
        &format!("PCI: {name} INTX_STATUS falls once the guest acknowledges it"),
        after == 0,
        all_passed,
    );

    // The data: arrived in OUR buffer, through the translated address.
    let mut bytes = [0u8; 512];
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = bus.read_byte(data + i as u32);
    }
    // ATA strings are byte-swapped within each 16-bit word.
    let ata_string = |first: usize, words: usize| -> String {
        let mut s = String::new();
        for w in first..first + words {
            s.push(bytes[2 * w + 1] as char);
            s.push(bytes[2 * w] as char);
        }
        String::from(s.trim_end())
    };
    let model = ata_string(27, 20);
    let sectors = u32::from_le_bytes([bytes[120], bytes[121], bytes[122], bytes[123]]);
    print_line(&format!(
        "PCI: {name} IDENTIFY model {model:?}, {sectors} sectors"
    ));
    report_check(
        &format!("PCI: {name} IDENTIFY data landed in guest RAM through the DMA table (model QEMU HARDDISK)"),
        model.starts_with("QEMU HARDDISK"),
        all_passed,
    );
    report_check(
        &format!("PCI: {name} IDENTIFY reports the 16 MiB null disk (32768 sectors)"),
        sectors == 32768,
        all_passed,
    );

    // Leave the controller as found: engine stopped, interrupts off.
    wr(bus, ahci_reg::GHC, 0x8000_0000);
    let cmd = rd(bus, p + ahci_reg::CMD);
    wr(bus, p + ahci_reg::CMD, cmd & !1);
    let _ = wait(bus, p + ahci_reg::CMD, 1 << 15, 0);
    let cmd = rd(bus, p + ahci_reg::CMD);
    wr(bus, p + ahci_reg::CMD, cmd & !0x10);
    let _ = wait(bus, p + ahci_reg::CMD, 1 << 14, 0);
    wr(bus, p + ahci_reg::P_IE, 0);
}

// ---- interrupts, from devices that send them when told to -----------------

/// QEMU's device for teaching drivers: it interrupts on a register write, by INTx or
/// MSI (one vector). Its registers are in BAR0 (QEMU's `docs/specs/edu.rst`).
mod edu {
    pub const ID: u32 = 0x11E8_1234;
    pub const STATUS: u32 = 0x24;
    pub const RAISE: u32 = 0x60;
    pub const ACKNOWLEDGE: u32 = 0x64;
}

/// Intel's 82574L network controller, which has MSI-X. Software can set its interrupt
/// causes (the datasheet's section 10.2.4). Registers in BAR0.
mod e1000e {
    pub const ID: u32 = 0x10D3_8086;
    /// Which cause goes to which vector, four bits each: the vector and a valid bit.
    /// `OTHER` is in bits 19-16.
    pub const IVAR: u32 = 0xE4;
    pub const CAUSE: u32 = 0xC0;
    pub const CAUSE_SET: u32 = 0xC8;
    pub const MASK_SET: u32 = 0xD0;
    pub const MASK_CLEAR: u32 = 0xD8;
    pub const LINK_CHANGED: u32 = 1 << 2;
    pub const OTHER: u32 = 1 << 24;
}

const COMMAND_MEMORY_MASTER: u32 = 0x0006;
const COMMAND_INTX_DISABLE: u32 = 0x0400;

/// A function's register, through the aperture. PCI is little-endian, the guest is not.
fn rd(bus: &mut MachineBus, register: u32) -> u32 {
    bus.read_long(BRIDGE_BASE + APERTURE_BASE_OFFSET + register)
        .swap_bytes()
}

fn wr(bus: &mut MachineBus, register: u32, value: u32) {
    let at = BRIDGE_BASE + APERTURE_BASE_OFFSET + register;
    bus.write_long(at, value.swap_bytes());
}

/// One operation on a function's messages, as the guest's library asks for it.
/// Returns the status, and the slots.
fn message_op(
    bus: &mut MachineBus,
    bdf: (u8, u8, u8),
    op: u8,
    count: u32,
    slots: u32,
) -> (u8, u32) {
    let function = u32::from(bdf.0) << 20 | u32::from(bdf.1) << 15 | u32::from(bdf.2) << 12;
    put32(bus, BRIDGE_BASE + reg::MSG_FUNCTION, function);
    put32(bus, BRIDGE_BASE + reg::MSG_COUNT, count);
    put32(bus, BRIDGE_BASE + reg::MSG_SLOTS, slots);
    bus.write_byte(BRIDGE_BASE + reg::MSG_OP + 3, op);
    (
        bus.read_byte(BRIDGE_BASE + reg::MSG_STATUS + 3),
        get32(bus, BRIDGE_BASE + reg::MSG_SLOTS),
    )
}

/// Wait up to 100 ms for a bridge register to become `want`.
fn settles(bus: &mut MachineBus, register: u32, want: u32) -> bool {
    (0..1000).any(|_| {
        get32(bus, BRIDGE_BASE + register) == want || {
            boot::stall(core::time::Duration::from_micros(100));
            false
        }
    })
}

/// Real interrupts from real functions, through the bridge's registers: INTx on every
/// host, and MSI and MSI-X on those that take them.
fn check_interrupts(bus: &mut MachineBus, first_bus: u8, all_passed: &mut bool) {
    let mut find = |id: u32| {
        (0..32)
            .map(|device| (first_bus, device, 0))
            .find(|bdf| cfg(bus, *bdf, 0, 4, None) == Some(id))
    };
    let (edu, e1000e) = (find(edu::ID), find(e1000e::ID));
    report_check(
        "PCI: the two devices for the interrupt checks are there (edu, e1000e)",
        edu.is_some() && e1000e.is_some(),
        all_passed,
    );
    let messages = get32(bus, BRIDGE_BASE + reg::FEATURES) & features::MESSAGES != 0;
    if let Some(bdf) = edu {
        check_edu(bus, bdf, messages, all_passed);
    }
    if let (Some(bdf), true) = (e1000e, messages) {
        check_e1000e(bus, bdf, all_passed);
    }
}

/// Turn a function on and point the aperture at its BAR0. Returns its COMMAND from before.
fn open_function(bus: &mut MachineBus, bdf: (u8, u8, u8)) -> u32 {
    let command = cfg(bus, bdf, 4, 2, None).unwrap_or(0);
    cfg(bus, bdf, 4, 2, Some(command | COMMAND_MEMORY_MASTER));
    let bar0 = cfg(bus, bdf, 0x10, 4, None).unwrap_or(0) & !0xF;
    put32(bus, BRIDGE_BASE + reg::APERTURE_BASE, bar0);
    command
}

/// The bus with nothing on it for the guest but the first function that `wanted` picks by
/// its place and its first register. On a bus of its own, as firmware still drives other
/// functions here, and some of what [`EcamBackend`] can do writes to all that are not hidden.
fn bus_of_one(
    region: EcamRegion,
    windows: &[MemWindow],
    wanted: impl Fn(Bdf, u32) -> bool,
) -> Option<(EcamHost, Bdf)> {
    let mut host = EcamBackend::new(VolatileMmio, region, windows);
    host.confine_guest_to_bus(region.start_bus);
    let mut one = None;
    for n in 0..=u8::MAX {
        let bdf = Bdf {
            bus: region.start_bus,
            device: n >> 3,
            function: n & 7,
        };
        let id = host.host_config_read(bdf, 0, AccessWidth::W32);
        if id & 0xFFFF == 0xFFFF {
            continue;
        }
        if one.is_none() && wanted(bdf, id) {
            one = Some(bdf);
        } else if !host.hide(bdf) {
            return None;
        }
    }
    Some((host, one?))
}

/// An older card's way to interrupt: edu, taken for one, has to be seen on the PC's own
/// line.
fn check_lines(region: EcamRegion, windows: &[MemWindow], all_passed: &mut bool) {
    let passed =
        bus_of_one(region, windows, |_, id| id == edu::ID).is_some_and(|(mut host, bdf)| {
            watch_lines(&mut host, |b| b == bdf);
            edu_by_line(&mut host, bdf)
        });
    report_check(
        "PCI: edu, taken for an older card, interrupts by the PC's own line, and stops when acknowledged",
        passed,
        all_passed,
    );
}

/// Port I/O through the bridge: an AHCI controller has its registers a second time behind
/// two ports, an index and the data (the AHCI specification's section 10.14; Intel's have them at 0x10
/// and 0x14 of BAR4). What they say has to be what the memory BAR says.
fn check_ports(region: EcamRegion, windows: &[MemWindow], all_passed: &mut bool) {
    const AHCI: u32 = 0x2922_8086;
    // Not firmware's, which is at 1f.2 (see `check_through_bridge`).
    let found = bus_of_one(region, windows, |b, id| id == AHCI && b.device != 0x1F);
    let passed = found.is_some_and(|(mut host, bdf)| {
        offer_ports(&mut host);
        ahci_by_ports(&mut host, bdf)
    });
    report_check(
        "PCI: an AHCI controller's registers read the same by its I/O ports as by memory, and the host's own ports stay shut",
        passed,
        all_passed,
    );
}

fn ahci_by_ports(host: &mut EcamHost, bdf: Bdf) -> bool {
    let command = host.host_config_read(bdf, 4, AccessWidth::W16);
    // SAFETY: as in `check_through_bridge`, whose bus is gone by now.
    let chip_ram: &mut [u8; CHIP_RAM_SIZE] = unsafe { &mut *addr_of_mut!(CHIP_RAM) };
    static ROM: [u8; ROM_WINDOW_SIZE / 4] = [0; ROM_WINDOW_SIZE / 4];
    let mut bus =
        MachineBus::new(chip_ram, &ROM).with_pcibridge_personality(host, Personality::PcieDisk);
    place_bridge(&mut bus);
    let at = (bdf.bus, bdf.device, bdf.function);
    cfg(&mut bus, at, 4, 2, Some(command | 3)); // I/O and memory
    let ports = cfg(&mut bus, at, 0x20, 4, None).unwrap_or(0) & !3;
    let abar = cfg(&mut bus, at, 0x24, 4, None).unwrap_or(0) & !0xF;
    put32(&mut bus, BRIDGE_BASE + reg::APERTURE_BASE, abar);
    let window = BRIDGE_BASE + PORT_WINDOW_OFFSET;
    let (index, data) = (window + ports + 0x10, window + ports + 0x14);

    let offered = get32(&mut bus, BRIDGE_BASE + reg::FEATURES) & features::PORTS != 0;
    let mut same = true;
    // Its version, its capabilities, and which SATA ports it has.
    for register in [0x10, 0x00, ahci_reg::PI] {
        bus.write_long(index, register.swap_bytes());
        let by_ports = bus.read_long(data).swap_bytes();
        let by_memory = rd(&mut bus, register);
        print_line(&format!(
            "PCI: AHCI register {register:#04x}: {by_ports:#010x} by port {ports:#06x}, {by_memory:#010x} by memory"
        ));
        // And its low half, by a word.
        same &= by_ports == by_memory
            && by_ports != u32::MAX
            && u32::from(bus.read_word(data).swap_bytes()) == by_memory & 0xFFFF;
    }
    // COM1's line status and the PC's control port: there, and not for the guest.
    let shut = host_ports().is_some_and(|ports| {
        [0x3FD, 0x92].into_iter().all(|port| {
            (ports.read)(port, AccessWidth::W8) != 0xFF
                && bus.read_byte(window + u32::from(port)) == 0xFF
        })
    });
    cfg(&mut bus, at, 4, 2, Some(command));
    offered && same && shut
}

fn edu_by_line(host: &mut EcamHost, bdf: Bdf) -> bool {
    let command = host.config_read(bdf, 4, AccessWidth::W16);
    // The board keeps this bit for an older card, set until a driver clears it.
    let silent = command & COMMAND_INTX_DISABLE != 0;
    let on = (command | COMMAND_MEMORY_MASTER) & !COMMAND_INTX_DISABLE;
    host.config_write(bdf, 4, AccessWidth::W16, on);
    let bar0 = u64::from(host.config_read(bdf, 0x10, AccessWidth::W32) & !0xF);
    let write = |host: &mut EcamHost, register: u32| {
        host.mem_write(bar0 + u64::from(register), AccessWidth::W32, 1);
    };
    let becomes = |host: &mut EcamHost, up: bool| {
        (0..1000).any(|_| {
            boot::stall(core::time::Duration::from_micros(10));
            (host.intx_levels() != 0) == up
        })
    };
    // Twice, as a line that is not set to tell its level would stay up after the first.
    let passed = becomes(host, false)
        && (0..2).all(|_| {
            write(host, edu::RAISE);
            let rose = becomes(host, true);
            write(host, edu::ACKNOWLEDGE);
            rose && becomes(host, false)
        });
    host.config_write(bdf, 4, AccessWidth::W16, command);
    silent && passed && host.line_interrupts() == 2
}

fn check_edu(bus: &mut MachineBus, bdf: (u8, u8, u8), messages: bool, all_passed: &mut bool) {
    let command = open_function(bus, bdf);
    let interrupt = |bus: &mut MachineBus| wr(bus, edu::RAISE, 1);
    let acknowledge = |bus: &mut MachineBus| wr(bus, edu::ACKNOWLEDGE, 1);

    interrupt(bus);
    let rose = (0..1000).any(|_| get32(bus, BRIDGE_BASE + reg::INTX_STATUS) != 0);
    acknowledge(bus);
    report_check(
        "PCI: edu interrupts by INTx, and stops when acknowledged",
        rose && settles(bus, reg::INTX_STATUS, 0),
        all_passed,
    );

    if messages {
        let (status, slots) = message_op(bus, bdf, msg_op::ALLOCATE_MSI, 1 << 16 | 4, 0);
        let got = status == msg_status::OK && slots.count_ones() == 1;
        report_check("PCI: edu gets its one MSI vector", got, all_passed);
        interrupt(bus);
        boot::stall(core::time::Duration::from_millis(1));
        let silent = get32(bus, BRIDGE_BASE + reg::MSG_PENDING) == 0;
        acknowledge(bus);
        report_check("PCI: edu sends no MSI before it may", silent, all_passed);

        let opened = message_op(bus, bdf, msg_op::OPEN, 0, slots).0 == msg_status::OK;
        put32(bus, BRIDGE_BASE + reg::MSG_ENABLE, slots);
        // Twice, as one that was not acknowledged at the APIC would block the next.
        let come = (0..2).all(|_| {
            interrupt(bus);
            let come = settles(bus, reg::MSG_PENDING, slots);
            let int2 = bus.pcibridge_mut().is_some_and(|b| b.message_irq_pending());
            let intx = get32(bus, BRIDGE_BASE + reg::INTX_STATUS);
            let raised = rd(bus, edu::STATUS);
            acknowledge(bus);
            put32(bus, BRIDGE_BASE + reg::MSG_PENDING, slots);
            let cleared = get32(bus, BRIDGE_BASE + reg::MSG_PENDING) == 0;
            come && int2 && intx == 0 && raised == 1 && cleared
        });
        report_check(
            "PCI: edu MSI interrupts the processor and reaches MSG_PENDING, INT2 and not INTX_STATUS",
            opened && come,
            all_passed,
        );

        let released = message_op(bus, bdf, msg_op::RELEASE, 0, 0).0 == msg_status::OK;
        interrupt(bus);
        boot::stall(core::time::Duration::from_millis(1));
        let silent = get32(bus, BRIDGE_BASE + reg::MSG_PENDING) == 0;
        acknowledge(bus);
        report_check(
            "PCI: edu sends no MSI once released",
            released && silent,
            all_passed,
        );
    }
    cfg(bus, bdf, 4, 2, Some(command));
}

fn check_e1000e(bus: &mut MachineBus, bdf: (u8, u8, u8), all_passed: &mut bool) {
    let command = open_function(bus, bdf);
    wr(bus, e1000e::MASK_CLEAR, !0);
    let (status, slots) = message_op(bus, bdf, msg_op::ALLOCATE_MSIX, 3 << 16 | 3, 0);
    let got = status == msg_status::OK && slots.count_ones() == 3;
    report_check("PCI: e1000e gets three MSI-X vectors", got, all_passed);
    let opened = message_op(bus, bdf, msg_op::OPEN, 0, slots).0 == msg_status::OK;

    // The same cause, sent to each vector in turn: its message must come, and no other.
    let mut left = if got { slots } else { 0 };
    let mut right = 0;
    for vector in 0..3 {
        let slot = left.isolate_lowest_one();
        left ^= slot;
        wr(bus, e1000e::IVAR, (8 | vector) << 16);
        wr(bus, e1000e::MASK_SET, e1000e::OTHER | e1000e::LINK_CHANGED);
        wr(bus, e1000e::CAUSE_SET, e1000e::OTHER | e1000e::LINK_CHANGED);
        let come = settles(bus, reg::MSG_PENDING, slot);
        wr(bus, e1000e::MASK_CLEAR, !0);
        rd(bus, e1000e::CAUSE);
        wr(bus, e1000e::CAUSE, !0);
        // The card limits how often it interrupts, and sends what it held back 128 us
        // later, which QEMU's own timers can make more than 2 ms on a busy host. That must
        // not be taken for the next vector's, nor go anywhere else.
        boot::stall(core::time::Duration::from_millis(20));
        let pending = get32(bus, BRIDGE_BASE + reg::MSG_PENDING);
        print_line(&format!(
            "PCI: e1000e vector {vector}, slot bit {slot:#x}: MSG_PENDING {pending:#x}"
        ));
        put32(bus, BRIDGE_BASE + reg::MSG_PENDING, !0);
        right += u32::from(come && pending == slot && slot != 0);
    }
    report_check(
        "PCI: e1000e MSI-X interrupts the processor, each vector on its own slot",
        opened && right == 3,
        all_passed,
    );
    let released = message_op(bus, bdf, msg_op::RELEASE, 0, 0).0 == msg_status::OK;
    report_check("PCI: e1000e gives its vectors back", released, all_passed);
    cfg(bus, bdf, 4, 2, Some(command));
}
