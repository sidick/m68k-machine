//! Memory as normal, cached memory.
//!
//! With the MMU off an ARM processor takes all data for a device's: an access that is not aligned is a fault, and the 68k's often are
//! not. The interpreter reads those by bytes, but native code does not (docs/jit-plan.md §5.8). So the board maps the first
//! GiB, where QEMU's `virt` has its devices, and the second, where its RAM starts, at their own addresses.

use core::arch::asm;
use core::cell::UnsafeCell;

/// One entry for each GiB.
#[repr(align(4096))]
struct Table(UnsafeCell<[u64; 512]>);

// SAFETY: written once, by the only processor, before it is used.
unsafe impl Sync for Table {}

static TABLE: Table = Table(UnsafeCell::new([0; 512]));

/// Turn it on. False if this is not EL1, where QEMU starts the board unless it is told otherwise; all is as it was then.
pub fn on() -> bool {
    const BLOCK: u64 = 1;
    /// The second kind of `mair_el1` below.
    const MEMORY: u64 = 1 << 2;
    const SHARED: u64 = 3 << 8;
    const ACCESSED: u64 = 1 << 10;
    const NO_RUN: u64 = 1 << 53;
    const NO_RUN_BY_USER: u64 = 1 << 54;
    /// Devices without any reordering, and memory with write-back caches.
    const KINDS: u64 = 0xFF << 8;
    /// 39 bits of address from `ttbr0_el1` in pages of 4 KB, the tables cached and shared, nothing from
    /// `ttbr1_el1`, and 40 bits of physical address.
    const CONTROL: u64 = 25 | 1 << 8 | 1 << 10 | 3 << 12 | 1 << 23 | 2 << 32;
    /// The MMU and both caches...
    const ON: u64 = 1 | 1 << 2 | 1 << 12;
    /// ...and neither a fault for what is not aligned nor for running what can be written.
    const OFF: u64 = 1 << 1 | 1 << 19;

    let level: u64;
    // SAFETY: only reads.
    unsafe { asm!("mrs {}, CurrentEL", out(reg) level, options(nomem, nostack)) };
    if level >> 2 & 3 != 1 {
        return false;
    }
    // SAFETY: everything in use keeps its address, the table is this function's, and there is one processor.
    unsafe {
        let table = &mut *TABLE.0.get();
        table[0] = BLOCK | ACCESSED | NO_RUN | NO_RUN_BY_USER;
        table[1] = 1 << 30 | BLOCK | ACCESSED | SHARED | MEMORY | NO_RUN_BY_USER;
        asm!(
            "msr mair_el1, {kinds}",
            "msr tcr_el1, {control}",
            "msr ttbr0_el1, {table}",
            "dsb sy",
            "isb",
            "tlbi vmalle1",
            "ic iallu",
            "dsb sy",
            "isb",
            "mrs {t}, sctlr_el1",
            "orr {t}, {t}, {on}",
            "bic {t}, {t}, {off}",
            "msr sctlr_el1, {t}",
            "isb",
            kinds = in(reg) KINDS,
            control = in(reg) CONTROL,
            table = in(reg) table.as_ptr(),
            on = in(reg) ON,
            off = in(reg) OFF,
            t = out(reg) _,
            options(nostack),
        );
    }
    true
}
