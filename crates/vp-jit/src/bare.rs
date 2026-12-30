//! Memory to run code from where there is no operating system: a piece of RAM that may be written and run at once.
//!
//! Whoever has the RAM sees to that. [`can_run`] tells whether the page tables really allow it, as firmware may not, and the
//! first jump there would be the end.

use core::ptr::NonNull;

use crate::{CodeMemory, Unit};

pub struct Region {
    base: NonNull<Unit>,
    units: usize,
}

impl Region {
    /// # Safety
    ///
    /// The `bytes` from `base` on are RAM, mapped as normal cached memory that this processor may read, write and run. They
    /// are nobody else's for as long as the object lives. `base` is a multiple of 16.
    pub unsafe fn new(base: NonNull<u8>, bytes: usize) -> Self {
        Region {
            base: base.cast(),
            units: bytes / size_of::<Unit>(),
        }
    }

    pub fn address(&self) -> usize {
        self.base.as_ptr() as usize
    }
}

// SAFETY: as `new`'s caller has said, and `written` makes the instruction cache see what was written.
unsafe impl CodeMemory for Region {
    fn base(&self) -> *const Unit {
        self.base.as_ptr()
    }
    fn len(&self) -> usize {
        self.units
    }
    fn open(&mut self) -> &mut [Unit] {
        // SAFETY: as `new`'s caller has said, and RAM has a value whatever it is.
        unsafe { core::slice::from_raw_parts_mut(self.base.as_ptr(), self.units) }
    }
    /// x86 sees for itself what was written.
    #[cfg(not(target_arch = "aarch64"))]
    fn written(&mut self, _: usize, _: usize) {}
    #[cfg(target_arch = "aarch64")]
    fn written(&mut self, from: usize, to: usize) {
        let (from, to) = (from.min(self.units), to.min(self.units));
        // SAFETY: within the region.
        unsafe {
            let at = |unit| self.base.as_ptr().add(unit) as usize;
            invalidate(at(from), at(to));
        }
    }
    fn close(&mut self) {}
}

/// Arm ARM B2.4.4: clean to the point of unification, invalidate, and synchronize.
///
/// # Safety
///
/// `from..to` is mapped.
#[cfg(target_arch = "aarch64")]
pub(crate) unsafe fn invalidate(from: usize, to: usize) {
    use core::arch::asm;
    let ctr: usize;
    asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack));
    let (code, data) = (4usize << (ctr & 15), 4usize << (ctr >> 16 & 15));
    for at in (from & !(data - 1)..to).step_by(data) {
        asm!("dc cvau, {}", in(reg) at, options(nostack));
    }
    asm!("dsb ish", options(nostack));
    for at in (from & !(code - 1)..to).step_by(code) {
        asm!("ic ivau, {}", in(reg) at, options(nostack));
    }
    asm!("dsb ish", "isb", options(nostack));
}

const PRESENT: u64 = 1;
const WRITE: u64 = 1 << 1;
const LARGE: u64 = 1 << 7;
const NO_RUN: u64 = 1 << 63;
const ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;

/// Whether the tables of `levels` levels at `top` let the processor write to and run from all of `from..to`. `entry` reads the
/// table entry at a physical address.
#[cfg_attr(not(any(test, target_arch = "x86_64")), allow(dead_code))]
fn allowed(top: u64, levels: u32, from: u64, to: u64, entry: impl Fn(u64) -> u64) -> bool {
    let mut at = from;
    while at < to {
        let mut table = top & ADDRESS;
        let mut level = levels;
        let size = loop {
            level -= 1;
            let shift = 12 + 9 * level;
            let e = entry(table + (at >> shift & 511) * 8);
            if e & (PRESENT | WRITE | NO_RUN) != PRESENT | WRITE {
                return false;
            }
            if level == 0 || (level <= 2 && e & LARGE != 0) {
                break 1u64 << shift;
            }
            table = e & ADDRESS;
        };
        match (at & !(size - 1)).checked_add(size) {
            Some(next) => at = next,
            None => break,
        }
    }
    true
}

/// Whether this processor may write to and run from the `bytes` at `base`, by its page tables. These are found at their physical address
/// plus `direct`.
///
/// # Safety
///
/// This is the processor's most privileged mode, and all page tables can be read there.
#[cfg(target_arch = "x86_64")]
pub unsafe fn can_run(base: *const u8, bytes: usize, direct: u64) -> bool {
    use core::arch::asm;
    let (cr3, cr4): (u64, u64);
    asm!("mov {}, cr3", "mov {}, cr4", out(reg) cr3, out(reg) cr4, options(nomem, nostack, preserves_flags));
    const FIVE_LEVELS: u64 = 1 << 12;
    let levels = if cr4 & FIVE_LEVELS != 0 { 5 } else { 4 };
    let from = base as u64;
    allowed(cr3, levels, from, from + bytes as u64, |at| {
        ((at + direct) as *const u64).read_volatile()
    })
}

/// What an ARM processor's translation of the lower addresses is, from its registers.
#[cfg_attr(not(any(test, target_arch = "aarch64")), allow(dead_code))]
#[derive(Clone, Copy)]
struct ArmTables {
    ttbr: u64,
    tcr: u64,
    sctlr: u64,
    /// EL1, or EL2 as a host's: with a level for users below it, and two bits against running.
    users: bool,
}

/// As [`allowed`], for an ARM processor. False too for what is not understood here: other pages than of 4 KB, and no MMU at all, without
/// which data that is not aligned is a fault. Of a table that forbids it for all below, `TCR` may say that it does not
/// count. That is not looked at.
#[cfg_attr(not(any(test, target_arch = "aarch64")), allow(dead_code))]
fn allowed_arm(t: ArmTables, from: u64, to: u64, entry: impl Fn(u64) -> u64) -> bool {
    const VALID: u64 = 1;
    const TABLE: u64 = 1 << 1;
    const FOR_USERS: u64 = 1 << 6;
    const READ_ONLY: u64 = 1 << 7;
    const WXN: u64 = 1 << 19;
    // In an entry for memory, and in one for a table.
    let (no_run, table_no_run) = if t.users {
        (1u64 << 53, 1u64 << 59)
    } else {
        (1 << 54, 1 << 60)
    };
    const TABLE_READ_ONLY: u64 = 1 << 62;
    const NEXT: u64 = 0x0000_FFFF_FFFF_F000;
    let bits = 64 - (t.tcr & 63) as u32;
    let pages_of_4k = t.tcr >> 14 & 3 == 0;
    if t.sctlr & 1 == 0 || t.sctlr & WXN != 0 || !pages_of_4k || !(25..=48).contains(&bits) {
        return false;
    }
    if to > 1 << bits {
        return false;
    }
    let levels = (bits - 12).div_ceil(9);
    let mut at = from;
    while at < to {
        let mut table = t.ttbr & NEXT;
        let mut level = levels;
        let size = loop {
            level -= 1;
            let shift = 12 + 9 * level;
            let e = entry(table + (at >> shift & 511) * 8);
            if e & VALID == 0 {
                return false;
            }
            if level != 0 && e & TABLE != 0 {
                if e & (table_no_run | TABLE_READ_ONLY) != 0 {
                    return false;
                }
                table = e & NEXT;
                continue;
            }
            // What users may write to is never run at EL1.
            let users_write = t.users && e & FOR_USERS != 0;
            if e & (no_run | READ_ONLY) != 0 || users_write || (level == 0 && e & TABLE == 0) {
                return false;
            }
            break 1u64 << shift;
        };
        at = (at & !(size - 1)) + size;
    }
    true
}

/// As for x86-64.
///
/// # Safety
///
/// This is EL1 or EL2, and all page tables can be read there.
#[cfg(target_arch = "aarch64")]
pub unsafe fn can_run(base: *const u8, bytes: usize, direct: u64) -> bool {
    use core::arch::asm;
    let (el, ttbr, tcr, sctlr): (u64, u64, u64, u64);
    asm!("mrs {}, CurrentEL", out(reg) el, options(nomem, nostack, preserves_flags));
    let users = match el >> 2 & 3 {
        1 => {
            asm!("mrs {}, ttbr0_el1", "mrs {}, tcr_el1", "mrs {}, sctlr_el1",
                out(reg) ttbr, out(reg) tcr, out(reg) sctlr, options(nomem, nostack, preserves_flags));
            true
        }
        2 => {
            let hcr: u64;
            asm!("mrs {}, ttbr0_el2", "mrs {}, tcr_el2", "mrs {}, sctlr_el2", "mrs {}, hcr_el2",
                out(reg) ttbr, out(reg) tcr, out(reg) sctlr, out(reg) hcr, options(nomem, nostack, preserves_flags));
            const E2H: u64 = 1 << 34;
            hcr & E2H != 0
        }
        _ => return false,
    };
    let tables = ArmTables {
        ttbr,
        tcr,
        sctlr,
        users,
    };
    let from = base as u64;
    allowed_arm(tables, from, from + bytes as u64, |at| {
        ((at + direct) as *const u64).read_volatile()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 39 bits: three levels. A block of 1 GiB at 0, and tables for the next two.
    fn arm(at: u64) -> u64 {
        const PAGE: u64 = 3;
        match at {
            0x1000 => 1,
            0x1008 => 0x2000 | 3,
            0x1010 => 0x2000 | 3 | 1 << 59,
            0x2000 => 0x3000 | 3,
            0x2008 => 1 | 1 << 53,
            0x2010 => 1 | 1 << 54,
            0x2018 => 1 | 1 << 7,
            0x2020 => 1 | 1 << 6,
            0x3000..0x3FF8 => PAGE,
            0x3FF8 => 1,
            _ => 0,
        }
    }

    #[test]
    fn every_page_has_to_allow_it_on_arm_too() {
        const M: u64 = 1 << 20;
        const G: u64 = 1 << 30;
        let el1 = ArmTables {
            ttbr: 0x1000,
            tcr: 25,
            sctlr: 1,
            users: true,
        };
        let el2 = ArmTables {
            users: false,
            ..el1
        };
        let ok = |t, from, to| allowed_arm(t, from, to, arm);
        assert!(ok(el1, 0, G), "a block of 1 GiB");
        assert!(ok(el1, G - 4096, G + 4096), "over into pages");
        assert!(!ok(el1, G, G + 2 * M), "the last page is not one");
        assert!(!ok(el1, G + 2 * M, G + 4 * M), "not run at EL1");
        assert!(ok(el2, G + 2 * M, G + 4 * M), "a bit that EL2 has not");
        assert!(ok(el1, G + 4 * M, G + 6 * M), "only users do not run it");
        assert!(!ok(el2, G + 4 * M, G + 6 * M), "not run at EL2");
        assert!(!ok(el1, G + 6 * M, G + 8 * M), "read only");
        assert!(!ok(el1, G + 8 * M, G + 10 * M), "users may write");
        assert!(!ok(el1, G + 10 * M, G + 12 * M), "nothing there");
        assert!(!ok(el1, 2 * G, 2 * G + 4096), "forbidden further up");
        assert!(!ok(el1, 1 << 39, (1 << 39) + 4096), "past the end");
        for bad in [
            ArmTables { sctlr: 0, ..el1 },
            ArmTables {
                sctlr: 1 | 1 << 19,
                ..el1
            },
            ArmTables {
                tcr: 25 | 1 << 14,
                ..el1
            },
        ] {
            assert!(!ok(bad, 0, G));
        }
    }

    /// Four levels: a large page at 0, a table for the next 2 MiB, and nothing after that.
    fn tables(at: u64) -> u64 {
        const ALL: u64 = PRESENT | WRITE;
        match at {
            0x1000 => 0x2000 | ALL,
            0x2000 => 0x3000 | ALL,
            0x2008 => 0x4000_0000 | ALL | LARGE,
            0x2010 => 0x3000 | ALL | NO_RUN,
            0x3000 => ALL | LARGE,
            0x3008 => 0x4000 | ALL,
            0x4000..0x4800 => (0x20_0000 + (at - 0x4000) * 512) | ALL,
            0x4800 => 0x30_0000 | ALL | NO_RUN,
            0x4808 => 0x30_1000 | PRESENT,
            _ => 0,
        }
    }

    #[test]
    fn every_page_has_to_allow_it() {
        let ok = |from, to| allowed(0x1000, 4, from, to, tables);
        assert!(ok(0, 0x20_0000));
        assert!(ok(0x1F_F000, 0x30_0000));
        assert!(!ok(0x1F_F000, 0x30_1000), "one page may not be run");
        assert!(!ok(0x30_1000, 0x30_2000), "one may not be written");
        assert!(!ok(0x30_2000, 0x30_3000), "one is not there");
        assert!(ok(0x4000_0000, 0x8000_0000), "a page of 1 GiB");
        assert!(!ok(0x4000_0000, 0x8000_1000), "forbidden further up");
    }

    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    #[cfg(all(feature = "hosted", target_os = "linux"))]
    #[test]
    fn code_runs_from_it() {
        use crate::host::*;
        let memory = crate::hosted::HostedCode::new(1 << 14).expect("memory to run code from");
        let base = NonNull::new(memory.base().cast_mut().cast()).unwrap();
        // SAFETY: mapped for all three, and `memory` is not used while this lives.
        let mut region = unsafe { Region::new(base, 1 << 14) };
        for n in [1u32, 0x1234_5678] {
            let mut a = Asm::new(region.open(), 0);
            a.movi(0, n);
            #[cfg(target_arch = "x86_64")]
            a.fetch_into(0, crate::x64::RAX);
            a.ret();
            let end = a.at();
            region.written(0, end);
            region.close();
            // SAFETY: a function that takes nothing and returns `n`.
            let f: extern "C" fn() -> u32 = unsafe { core::mem::transmute(region.base()) };
            assert_eq!(f(), n);
        }
    }
}
