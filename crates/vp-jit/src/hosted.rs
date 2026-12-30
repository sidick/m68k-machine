//! Memory to run code from on macOS and Linux.

use core::ptr::{null_mut, NonNull};

use crate::{CodeMemory, Unit};

pub struct HostedCode {
    base: NonNull<Unit>,
    units: usize,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
extern "C" {
    fn pthread_jit_write_protect_np(run: libc::c_int);
    fn sys_icache_invalidate(start: *mut libc::c_void, len: usize);
}

impl HostedCode {
    /// So many bytes. `None` if the system does not allow it.
    pub fn new(bytes: usize) -> Option<Self> {
        #[cfg(target_os = "macos")]
        let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT;
        #[cfg(target_os = "linux")]
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
        // SAFETY: a new mapping, where nothing is.
        let p = unsafe {
            libc::mmap(
                null_mut(),
                bytes,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                flags,
                -1,
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return None;
        }
        Some(HostedCode {
            base: NonNull::new(p.cast())?,
            units: bytes / size_of::<Unit>(),
        })
    }
}

impl Drop for HostedCode {
    fn drop(&mut self) {
        // SAFETY: what `new` mapped.
        unsafe { libc::munmap(self.base.as_ptr().cast(), self.units * size_of::<Unit>()) };
    }
}

// SAFETY: the mapping stays until the object is dropped, and `written` makes the instruction cache see what was written.
unsafe impl CodeMemory for HostedCode {
    fn base(&self) -> *const Unit {
        self.base.as_ptr()
    }
    fn len(&self) -> usize {
        self.units
    }
    fn open(&mut self) -> &mut [Unit] {
        // SAFETY: this thread may write to the mapping from here on, and zeros or code, every unit has a value.
        unsafe {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            pthread_jit_write_protect_np(0);
            core::slice::from_raw_parts_mut(self.base.as_ptr(), self.units)
        }
    }
    /// x86 sees for itself what was written.
    #[cfg(target_arch = "x86_64")]
    fn written(&mut self, _: usize, _: usize) {}
    #[cfg(target_arch = "aarch64")]
    fn written(&mut self, from: usize, to: usize) {
        let (from, to) = (from.min(self.units), to.min(self.units));
        // SAFETY: within the mapping.
        unsafe {
            let start = self.base.as_ptr().add(from);
            #[cfg(target_os = "macos")]
            sys_icache_invalidate(start.cast(), to.saturating_sub(from) * 4);
            #[cfg(target_os = "linux")]
            invalidate(start as usize, self.base.as_ptr().add(to) as usize);
        }
    }
    fn close(&mut self) {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        // SAFETY: only says which of the two this thread may do.
        unsafe {
            pthread_jit_write_protect_np(1)
        };
    }
}

/// Arm ARM B2.4.4: clean to the point of unification, invalidate, and synchronize.
///
/// # Safety
///
/// `from..to` is mapped.
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
unsafe fn invalidate(from: usize, to: usize) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::*;

    #[test]
    fn code_runs_and_runs_again_when_changed() {
        let mut memory = HostedCode::new(1 << 14).expect("memory to run code from");
        for n in [0x12u32, 0x1234_5678, 0xFFFF_0000] {
            let words = memory.open();
            let mut a = Asm::new(words, 0);
            a.movi(0, n);
            #[cfg(target_arch = "x86_64")]
            a.fetch_into(0, crate::x64::RAX);
            a.ret();
            assert!(a.fits());
            let end = a.at();
            memory.written(0, end);
            memory.close();
            // SAFETY: a function that takes nothing and returns `n`.
            let f: extern "C" fn() -> u32 = unsafe { core::mem::transmute(memory.base()) };
            assert_eq!(f(), n);
        }
    }
}
