//! Memory without firmware: page tables, whole pieces of RAM, and a heap.
//!
//! The boot loader maps RAM, ACPI's tables and the screen, high up. Nothing else is mapped, so
//! no card is within reach. [`map_low_4g`] adds the first 4 GiB at their own addresses, as
//! UEFI has them, and the code shared with that board can take a physical address for a pointer.

use core::alloc::{GlobalAlloc, Layout};
use core::arch::asm;
use core::cell::UnsafeCell;
use core::ptr::{null_mut, NonNull};

use board_cpu::code::{self, can_run};
use machine_core::fastram::{fits_unboarded, UNBOARDED_RANGE};

use crate::limine::{self, Region};

const PAGE: u64 = 4096;
const LARGE: u64 = 2 << 20;
pub const LOW: u64 = 1 << 32;
const MAX_FREE: usize = 64;

/// The free RAM, as pieces of whole pages.
pub struct Ram {
    free: [(u64, u64); MAX_FREE],
    count: usize,
    direct: u64,
}

impl Ram {
    /// `None` without what is needed from the loader.
    pub fn new() -> Option<Ram> {
        let mut ram = Ram {
            free: [(0, 0); MAX_FREE],
            count: 0,
            direct: limine::direct_map()?,
        };
        for r in limine::memory() {
            // The first MB is left alone: the BIOS and other processors' start-up use it.
            let base = r.base.max(1 << 20);
            if r.kind == Region::USABLE && base < r.end() && ram.count < MAX_FREE {
                ram.free[ram.count] = (base, r.end());
                ram.count += 1;
            }
        }
        (ram.count != 0).then_some(ram)
    }

    pub fn total_mb(&self) -> u64 {
        let all: u64 = self.free[..self.count].iter().map(|(a, b)| b - a).sum();
        all >> 20
    }

    /// The highest `size` bytes within `range`, zeroed: their physical address.
    fn take(&mut self, size: u64, align: u64, range: core::ops::Range<u64>) -> Option<u64> {
        let size = size.next_multiple_of(PAGE);
        let (n, base) = (0..self.count)
            .filter_map(|n| {
                let (start, end) = self.free[n];
                let base = end.min(range.end).checked_sub(size)? & !(align - 1);
                (base >= start.max(range.start)).then_some((n, base))
            })
            .max_by_key(|&(_, base)| base)?;
        let (start, end) = self.free[n];
        let above = (base + size, end);
        self.free[n] = (start, base);
        // With no room in the list what is above is lost, which is no harm.
        if above.0 < above.1 && self.count < MAX_FREE {
            self.free[self.count] = above;
            self.count += 1;
        }
        // SAFETY: usable RAM by the loader's map, which it has mapped, and nobody else's.
        unsafe { ((base + self.direct) as *mut u8).write_bytes(0, size as usize) };
        Some(base)
    }

    /// Memory at a pointer that is its physical address too. Only after [`map_low_4g`].
    fn low(
        &mut self,
        size: u64,
        align: u64,
        range: core::ops::Range<u64>,
    ) -> Option<&'static mut [u8]> {
        let base = self.take(size, align, range)?;
        // SAFETY: just taken, and mapped there as all of `range` is.
        Some(unsafe { core::slice::from_raw_parts_mut(base as *mut u8, size as usize) })
    }

    /// Memory for chip RAM, or for fast RAM as a board. Cards have to reach it, by the address
    /// that it has here.
    pub fn below_4g(&mut self, size: usize) -> Option<&'static mut [u8]> {
        self.low(size as u64, PAGE, 0..LOW)
    }

    /// Fast RAM that the guest can have at its own address (`docs/pcie-library.md` §15): below
    /// where Kickstart starts to place boards, or else past them.
    pub fn same_address(&mut self, size: u64) -> Option<(u32, &'static mut [u8])> {
        const BOARDS: u64 = 0x4000_0000;
        const ROOM: u64 = machine_core::autoconfig::ROOM_FOR_BOARDS;
        for range in [
            UNBOARDED_RANGE.start..BOARDS,
            BOARDS + ROOM..UNBOARDED_RANGE.end,
        ] {
            if let Some(mem) = self.low(size, 1 << 20, range) {
                let base = mem.as_ptr() as u64;
                assert!(fits_unboarded(base, size));
                return Some((base as u32, mem));
            }
        }
        None
    }

    /// Memory that only this board touches, from anywhere.
    pub fn anywhere(&mut self, size: usize) -> Option<&'static mut [u8]> {
        let base = self.take(size as u64, PAGE, 0..u64::MAX)?;
        // SAFETY: just taken, and all RAM is mapped there.
        Some(unsafe { core::slice::from_raw_parts_mut((base + self.direct) as *mut u8, size) })
    }

    /// Memory for native code (docs/jit-plan.md §5.8), from as high up as there is any. The boot loader maps all RAM to be written
    /// and run, by its protocol; that is looked at, as a jump to where it did not would be the end.
    pub fn code(&mut self, size: usize) -> Option<code::Region> {
        let mem = self.anywhere(size)?;
        // SAFETY: ring 0, and the loader has mapped all RAM at `direct`, its page tables too.
        if !unsafe { can_run(mem.as_ptr(), size, self.direct) } {
            return None;
        }
        // SAFETY: just taken, whole pages, and it may be run.
        Some(unsafe { code::Region::new(NonNull::from(mem).cast(), size) })
    }

    /// Give the heap its memory, from anywhere.
    pub fn start_heap(&mut self, size: u64) -> bool {
        let Some(base) = self.take(size, PAGE, 0..u64::MAX) else {
            return false;
        };
        // SAFETY: one processor, no interrupts, and nothing has been allocated yet.
        unsafe { *HEAP.0.get() = (base + self.direct, base + self.direct + size) };
        true
    }
}

/// Map the first 4 GiB at their own addresses, in pages of 2 MiB, which every x86-64 processor
/// has. Those with no RAM in them are uncached. In the rest the MTRRs, which firmware
/// sets up, still keep the caches off what is no RAM.
pub fn map_low_4g(ram: &mut Ram) -> bool {
    const PRESENT: u64 = 1;
    const WRITE: u64 = 1 << 1;
    const UNCACHED: u64 = 0b11 << 3;
    const IS_LARGE: u64 = 1 << 7;
    const ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;

    let direct = ram.direct;
    let Some(tables) = ram.take(5 * PAGE, PAGE, 0..LOW) else {
        return false;
    };
    let is_ram = |base: u64| {
        limine::memory().iter().any(|r| {
            !matches!(r.kind, Region::RESERVED | Region::BAD | Region::FRAMEBUFFER)
                && r.base < base + LARGE
                && r.end() > base
        })
    };
    // SAFETY: five pages of our own, reached through the loader's mapping: one table of four
    // entries, and four of 512 each behind it.
    unsafe {
        let at =
            |table: u64, n: u64| ((tables + table * PAGE + direct) as *mut u64).add(n as usize);
        for gib in 0..4 {
            *at(0, gib) = (tables + (gib + 1) * PAGE) | PRESENT | WRITE;
            for n in 0..512 {
                let base = (gib << 30) + n * LARGE;
                let cache = if is_ram(base) { 0 } else { UNCACHED };
                *at(gib + 1, n) = base | PRESENT | WRITE | IS_LARGE | cache;
            }
        }
        let cr3: u64;
        asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags));
        // The loader's top table. Its lower half is empty since revision 3 of the protocol.
        let top = ((cr3 & ADDRESS) + direct) as *mut u64;
        if *top & PRESENT != 0 {
            return false;
        }
        *top = tables | PRESENT | WRITE;
        asm!("mov cr3, {}", in(reg) cr3, options(nostack, preserves_flags));
    }
    true
}

/// Hands out memory upwards, and takes back only what was handed out last. Enough for a
/// board that allocates while it starts and not after.
struct Heap(UnsafeCell<(u64, u64)>);

// SAFETY: one processor and no interrupts.
unsafe impl Sync for Heap {}

#[global_allocator]
static HEAP: Heap = Heap(UnsafeCell::new((0, 0)));

// SAFETY: every piece is handed out once, from `next` to `end`, aligned as asked.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let (next, end) = unsafe { *self.0.get() };
        let start = next.next_multiple_of(layout.align() as u64);
        match start.checked_add(layout.size() as u64) {
            Some(after) if start != 0 && after <= end => {
                unsafe { (*self.0.get()).0 = after };
                start as *mut u8
            }
            _ => null_mut(),
        }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        let heap = unsafe { &mut *self.0.get() };
        if at as u64 + layout.size() as u64 == heap.0 {
            heap.0 = at as u64;
        }
    }
}
