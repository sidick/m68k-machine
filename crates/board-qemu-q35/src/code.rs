//! Memory for the JIT's native code (docs/jit-plan.md §5.8).
//!
//! Firmware may say of any memory that it holds no code. So the pages are asked for as a program's code, and then looked at: a jump to
//! one that may not be run would be the board's end, and a machine without native code is still a machine.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::NonNull;

use board_cpu::code::Region;
use uefi::boot::{self, AllocateType, MemoryType};
use uefi::mem::memory_map::{MemoryAttribute, MemoryMap};
use uefi::proto::security::MemoryProtection;

const SIZES: [usize; 2] = [16 << 20, 4 << 20];

/// Memory that may be written and run, and where it is. Above 4 GiB if the computer has any there: the Amiga does not
/// miss that, and a card that is given a wrong address of 32 bits cannot reach it.
pub fn region() -> Result<(&'static mut Region, String), &'static str> {
    // Kept while others are tried, or the next request could get the same again.
    let mut refused = Vec::new();
    let found = search(&mut refused);
    // Without the protocol their rights are as firmware gave them. With it they may not be, and firmware does not get them back.
    if protection().is_none() {
        for &(base, bytes) in &refused {
            // SAFETY: `search` allocated it, and nobody uses it.
            let _ = unsafe { boot::free_pages(base, bytes / boot::PAGE_SIZE) };
        }
    }
    let Some((base, bytes, how)) = found else {
        return Err(if refused.is_empty() {
            "firmware has no memory for native code"
        } else {
            "firmware does not let code run from memory that can be written"
        });
    };
    let what = alloc::format!("{} MB at {base:p}, which may be run {how}", bytes >> 20);
    // SAFETY: just allocated, on a page's boundary, never freed, and looked at.
    let region = unsafe { Region::new(base, bytes) };
    Ok((Box::leak(Box::new(region)), what))
}

/// Firmware need not treat all memory alike, so more than one piece is tried.
fn search(refused: &mut Vec<(NonNull<u8>, usize)>) -> Option<(NonNull<u8>, usize, &'static str)> {
    let anywhere = |bytes| allocate(AllocateType::AnyPages, bytes);
    for bytes in SIZES {
        for find in [above_4g as fn(usize) -> _, anywhere] {
            let Some(base) = find(bytes) else {
                continue;
            };
            if let Some(how) = made_to_run(base.as_ptr() as u64, bytes) {
                return Some((base, bytes, how));
            }
            refused.push((base, bytes));
        }
    }
    None
}

/// `None` if code may not run there, whatever firmware is told.
fn made_to_run(base: u64, bytes: usize) -> Option<&'static str> {
    if may_run(base, bytes) {
        return Some("as firmware gives it");
    }
    // SAFETY: nobody else's pages, and nothing relies on what they may not do.
    unsafe { allow(base, bytes) };
    may_run(base, bytes).then_some("once firmware was told so")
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
fn may_run(base: u64, bytes: usize) -> bool {
    // SAFETY: a UEFI application is in ring 0, or at EL1 or EL2, with all memory at its own address.
    unsafe { board_cpu::code::can_run(base as *const u8, bytes, 0) }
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
