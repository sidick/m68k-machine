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
use machine_core::pci::AccessWidth;
use machine_core::pci_ecam::{EcamBackend, MemWindow, Mmio};
use machine_core::pcibridge::{reg, status, Personality};
use machine_core::{MachineBus, CHIP_RAM_SIZE, ROM_WINDOW_SIZE};
use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams};
use uefi::proto::pci::configuration::ResourceRangeType;
use uefi::proto::pci::root_bridge::PciRootBridgeIo;
use uefi::table::cfg::ConfigTableEntry;

use super::{print_line, report_check, CHIP_RAM};

/// Reads firmware tables straight out of (identity-mapped) physical memory.
struct UefiPhys;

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
struct VolatileMmio;

impl Mmio for VolatileMmio {
    fn read(&mut self, addr: u64, width: AccessWidth) -> u32 {
        // SAFETY: `addr` is inside the firmware-assigned ECAM window or a
        // root-bridge MMIO range and naturally aligned (the backend's
        // contract); memory is identity-mapped under UEFI.
        unsafe {
            match width {
                AccessWidth::W8 => read_volatile(addr as *const u8) as u32,
                AccessWidth::W16 => read_volatile(addr as *const u16) as u32,
                AccessWidth::W32 => read_volatile(addr as *const u32),
            }
        }
    }

    fn write(&mut self, addr: u64, width: AccessWidth, value: u32) {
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

/// The ACPI RSDP physical address from the UEFI configuration table
/// (ACPI 2.0+ preferred).
fn acpi_rsdp() -> Option<u64> {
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
    let mut out = Vec::new();
    let Ok(handles) = boot::find_handles::<PciRootBridgeIo>() else {
        return out;
    };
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
        for d in descriptors {
            if matches!(d.resource_range_type, ResourceRangeType::Memory) && d.address_length != 0 {
                out.push(MemWindow {
                    base: d.address_min,
                    len: d.address_length,
                });
            }
        }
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

/// Run the M1 check: ECAM discovery, the backend, the bridge, and QEMU's
/// real AHCI controllers read through the whole stack.
pub fn run_check(all_passed: &mut bool) {
    print_line("PCI: milestone 1 -- real ECAM backend under pcibridge");

    let Some(rsdp) = acpi_rsdp() else {
        report_check("PCI: ACPI RSDP in the UEFI config table", false, all_passed);
        return;
    };
    print_line(&format!("PCI: ACPI RSDP at {rsdp:#x}"));
    let Some(region) = find_ecam(&UefiPhys, rsdp) else {
        report_check("PCI: MCFG describes a valid ECAM window", false, all_passed);
        return;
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

    check_through_bridge(&mut backend, region, &windows, all_passed);

    // After the whole check (the bus, and its borrow of the backend, is
    // gone): nothing the check did may have been refused. A refusal means
    // a guest tried to program a bridge, or a function vanished mid-write.
    let refused = backend.refused_bridge_writes();
    print_line(&format!(
        "PCI: {refused} config write(s) to bridges refused, {} to absent functions dropped",
        backend.refused_absent_writes()
    ));
    report_check("PCI: no config write was refused", refused == 0, all_passed);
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

    // Place the bridge: the two-write Zorro III AUTOCONFIG base sequence.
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

    for bdf in ahci {
        check_ahci(&mut bus, bdf, all_passed);
    }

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
