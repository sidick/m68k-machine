//! Memory to run code from on macOS and Linux.

use core::ptr::{null_mut, NonNull};

use crate::CodeMemory;

pub struct HostedCode {
    base: NonNull<u32>,
    words: usize,
}

#[cfg(target_os = "macos")]
extern "C" {
    fn pthread_jit_write_protect_np(run: libc::c_int);
    fn sys_icache_invalidate(start: *mut libc::c_void, len: usize);
}

impl HostedCode {
    /// `None` if the system does not allow it.
    pub fn new(words: usize) -> Option<Self> {
        #[cfg(target_os = "macos")]
        let flags = libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT;
        #[cfg(target_os = "linux")]
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS;
        // SAFETY: a new mapping, where nothing is.
        let p = unsafe {
            libc::mmap(
                null_mut(),
                words.checked_mul(4)?,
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
            words,
        })
    }
}

impl Drop for HostedCode {
    fn drop(&mut self) {
        // SAFETY: what `new` mapped.
        unsafe { libc::munmap(self.base.as_ptr().cast(), self.words * 4) };
    }
}

// SAFETY: the mapping stays until the object is dropped, and `written` makes the instruction cache see what was written.
unsafe impl CodeMemory for HostedCode {
    fn base(&self) -> *const u32 {
        self.base.as_ptr()
    }
    fn len(&self) -> usize {
        self.words
    }
    fn open(&mut self) -> &mut [u32] {
        // SAFETY: this thread may write to the mapping from here on, and zeros or code, every word has a value.
        unsafe {
            #[cfg(target_os = "macos")]
            pthread_jit_write_protect_np(0);
            core::slice::from_raw_parts_mut(self.base.as_ptr(), self.words)
        }
    }
    fn written(&mut self, from: usize, to: usize) {
        let (from, to) = (from.min(self.words), to.min(self.words));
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
        #[cfg(target_os = "macos")]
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
#[cfg(target_os = "linux")]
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
    use crate::a64::*;

    #[test]
    fn code_runs_and_runs_again_when_changed() {
        let mut memory = HostedCode::new(1 << 12).expect("memory to run code from");
        for n in [0x12u32, 0x1234_5678, 0xFFFF_0000] {
            let words = memory.open();
            let mut a = Asm::new(words, 0);
            a.movi(0, n);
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
