//! Memory for the JIT's native code (docs/jit-plan.md §5.8).
//!
//! Firmware may say of any memory that it holds no code. So the pages are asked for as a program's code, and then looked at: a jump to
//! one that may not be run would be the board's end, and a machine without native code is still a machine.

use alloc::boxed::Box;
use alloc::string::String;
use core::ptr::NonNull;

use board_cpu::code::Region;
use uefi::boot::{self, AllocateType, MemoryType};
use uefi::mem::memory_map::{MemoryAttribute, MemoryMap};
use uefi::proto::security::MemoryProtection;

const SIZES: [usize; 2] = [16 << 20, 4 << 20];

/// Memory that may be written and run, and where it is. Above 4 GiB if the computer has any there: the Amiga does not
/// miss that, and a card that is given a wrong address of 32 bits cannot reach it.
pub fn region() -> Result<(&'static mut Region, String), &'static str> {
    let (base, bytes) = SIZES
        .into_iter()
        .find_map(|bytes| {
            Some((
                above_4g(bytes).or_else(|| allocate(AllocateType::AnyPages, bytes))?,
                bytes,
            ))
        })
        .ok_or("firmware has no memory for native code")?;
    let addr = base.as_ptr() as u64;
    let how = if may_run(addr, bytes) {
        "as firmware gives it"
    } else {
        // SAFETY: nobody else's pages, and nothing relies on what they may not do.
        unsafe { allow(addr, bytes) };
        if !may_run(addr, bytes) {
            return Err("firmware does not let code run from memory that can be written");
        }
        "once firmware was told so"
    };
    let what = alloc::format!("{} MB at {addr:#x}, which may be run {how}", bytes >> 20);
    // SAFETY: just allocated, on a page's boundary, never freed, and looked at.
    let region = unsafe { Region::new(base, bytes) };
    Ok((Box::leak(Box::new(region)), what))
}

fn allocate(kind: AllocateType, bytes: usize) -> Option<NonNull<u8>> {
    boot::allocate_pages(kind, MemoryType::LOADER_CODE, bytes / boot::PAGE_SIZE).ok()
}

fn above_4g(bytes: usize) -> Option<NonNull<u8>> {
    let map = boot::memory_map(MemoryType::LOADER_DATA).ok()?;
    map.entries()
        .filter(|d| d.ty == MemoryType::CONVENTIONAL)
        .filter_map(|d| {
            let end = d.phys_start + d.page_count * boot::PAGE_SIZE as u64;
            let base = end.checked_sub(bytes as u64)?;
            (base >= d.phys_start.max(1 << 32)).then_some(base)
        })
        .find_map(|base| allocate(AllocateType::Address(base), bytes))
}

/// By the page tables, which cannot be wrong about it.
#[cfg(target_arch = "x86_64")]
fn may_run(base: u64, bytes: usize) -> bool {
    // SAFETY: a UEFI application is in ring 0, with all memory at its own address.
    unsafe { board_cpu::code::can_run(base as *const u8, bytes, 0) }
}

/// By what firmware says. One without the protocol has no way to forbid it that a program could undo.
#[cfg(target_arch = "aarch64")]
fn may_run(base: u64, bytes: usize) -> bool {
    let forbidden = MemoryAttribute::EXECUTE_PROTECT | MemoryAttribute::READ_ONLY;
    protection().is_none_or(|p| {
        p.get_memory_attributes(base..base + bytes as u64)
            .is_ok_and(|a| !a.intersects(forbidden))
    })
}

fn protection() -> Option<boot::ScopedProtocol<MemoryProtection>> {
    let handle = boot::get_handle_for_protocol::<MemoryProtection>().ok()?;
    boot::open_protocol_exclusive(handle).ok()
}

/// # Safety
///
/// As for `clear_memory_attributes`.
unsafe fn allow(base: u64, bytes: usize) {
    if let Some(mut p) = protection() {
        let all = MemoryAttribute::EXECUTE_PROTECT | MemoryAttribute::READ_ONLY;
        // Whether it did is looked at next.
        let _ = unsafe { p.clear_memory_attributes(base..base + bytes as u64, all) };
    }
}
