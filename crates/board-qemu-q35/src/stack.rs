//! A stack of the board's own.
//!
//! Firmware's has 128 KB, by the specification and on ArmVirtQemu. The machine, which is built by value, and the JITs' translators need nearly
//! all of that together, and what does not fit is the board's end.

use core::arch::asm;

use crate::fast_ram;

const BYTES: usize = 1 << 20;

/// Call `f` with a stack of its own, or on firmware's if there is no memory for one.
pub fn with_own(f: extern "C" fn()) {
    let Some(stack) = fast_ram::pages(BYTES, false) else {
        crate::print_line("stack: firmware's, as there is no memory for another");
        return f();
    };
    let top = stack.as_mut_ptr_range().end;
    // SAFETY: `top` is on a page's boundary, and the memory below it nobody else's and never freed. The old stack pointer is kept in a register that a
    // function has to leave as it was.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        // Firmware's calling convention has the caller leave 32 bytes.
        asm!("mov r12, rsp", "mov rsp, {top}", "sub rsp, 32", "call {f}", "mov rsp, r12",
            top = in(reg) top, f = in(reg) f, out("r12") _, clobber_abi("C"));
    }
    #[cfg(target_arch = "aarch64")]
    unsafe {
        asm!("mov x20, sp", "mov sp, {top}", "blr {f}", "mov sp, x20",
            top = in(reg) top, f = in(reg) f, out("x20") _, clobber_abi("C"));
    }
}
