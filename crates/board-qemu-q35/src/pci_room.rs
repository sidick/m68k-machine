//! The memory below 4 GiB that the PC's one PCI root bridge passes on, when firmware has not
//! given any of it to a card and so does not tell of it (`pci.rs`, `root_bridge_memory`).
//!
//! Two sources have to agree. ACPI's `DSDT` names the bridge's ranges, but only as a table
//! that nobody has run (`machine_core::acpi::find_bridge_memory`). Firmware's own map of the address
//! space, from the DXE Services of the PI specification, says what is memory-mapped I/O
//! that nobody has taken, though not whose.

use crate::pci::{acpi_rsdp, UefiPhys};
use core::ffi::c_void;
use machine_core::pci_ecam::MemWindow;
use uefi::table::cfg::ConfigTableEntry;

/// `EFI_GCD_MEMORY_SPACE_DESCRIPTOR`.
#[repr(C)]
#[derive(Clone, Copy)]
struct Space {
    base: u64,
    length: u64,
    capabilities: u64,
    attributes: u64,
    kind: u32,
    image: *const c_void,
    device: *const c_void,
}

/// `EfiGcdMemoryTypeMemoryMappedIo`.
const MMIO: u32 = 3;
/// `EFI_MEMORY_UC`: firmware has mapped it, and uncached.
const UNCACHED: u64 = 1;

/// `EFI_DXE_SERVICES`, as far as it is needed.
#[repr(C)]
struct DxeServices {
    signature: u64,
    revision: u32,
    header_size: u32,
    crc32: u32,
    reserved: u32,
    others: [*const c_void; 6],
    get_memory_space_map:
        unsafe extern "efiapi" fn(count: *mut usize, map: *mut *mut Space) -> uefi::Status,
}

/// "DXE_SERV".
const SIGNATURE: u64 = u64::from_le_bytes(*b"DXE_SERV");

/// The biggest piece of a range of the bridge's that is free.
pub fn unused_window() -> Option<MemWindow> {
    let rsdp = acpi_rsdp()?;
    let services = uefi::system::with_config_table(|tables| {
        tables
            .iter()
            .find(|t| t.guid == ConfigTableEntry::DXE_SERVICES_GUID)
            .map(|t| t.address.cast::<DxeServices>())
    })?;
    let (mut count, mut map) = (0usize, core::ptr::null_mut::<Space>());
    // SAFETY: firmware's own table of this name, which stays while its boot services run, as they do
    // here; the signature says once more what it is. The call writes both, and the
    // map is `count` descriptors from its pool.
    let spaces = unsafe {
        if (*services).signature != SIGNATURE
            || ((*services).header_size as usize) < size_of::<DxeServices>()
        {
            return None;
        }
        if !((*services).get_memory_space_map)(&mut count, &mut map).is_success() || map.is_null() {
            return None;
        }
        core::slice::from_raw_parts(map, count)
    };
    let mut best: Option<MemWindow> = None;
    machine_core::acpi::find_bridge_memory(&UefiPhys, rsdp, |base, len| {
        let (from, to) = (u64::from(base), u64::from(base) + u64::from(len));
        let free = spaces
            .iter()
            .filter(|s| s.kind == MMIO && s.image.is_null() && s.attributes & UNCACHED != 0);
        for s in free {
            let (first, end) = (s.base.max(from), s.base.saturating_add(s.length).min(to));
            if end > first && best.is_none_or(|b| end - first > b.len) {
                best = Some(MemWindow {
                    base: first,
                    len: end - first,
                });
            }
        }
    });
    // SAFETY: from firmware's pool, and not used after this.
    let _ = unsafe { uefi::boot::free_pool(core::ptr::NonNull::new_unchecked(map.cast())) };
    best
}
