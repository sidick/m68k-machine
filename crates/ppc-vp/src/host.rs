//! What the host's floating point can do. Its values are only used where they
//! are sure to be the PowerPC's: rounded to nearest, by operations that IEEE
//! 754 defines to the last bit.
//!
//! `core` has no fused multiply-add, hence the only `unsafe` of this crate.
#![allow(unsafe_code)]

/// Whether the target has registers for it. `x86_64-unknown-none` (`board-pc`)
/// is built without, and the interpreter works everything out in integers there.
pub(crate) const FLOAT: bool = cfg!(any(
    all(target_arch = "aarch64", target_feature = "neon"),
    all(target_arch = "x86_64", target_feature = "sse2")
));

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
mod fused {
    use core::arch::aarch64::*;

    pub(crate) fn available() -> bool {
        true
    }

    /// `x * y + z`, rounded once.
    #[inline(always)]
    pub(crate) fn double(x: f64, y: f64, z: f64) -> f64 {
        // SAFETY: this module is only there if the target has NEON.
        unsafe { vget_lane_f64::<0>(vfma_f64(vdup_n_f64(z), vdup_n_f64(x), vdup_n_f64(y))) }
    }

    #[inline(always)]
    pub(crate) fn single(x: f32, y: f32, z: f32) -> f32 {
        // SAFETY: as above.
        unsafe { vget_lane_f32::<0>(vfma_f32(vdup_n_f32(z), vdup_n_f32(x), vdup_n_f32(y))) }
    }
}

/// Whether the processor has FMA3, for native code too where Rust's may not use it.
#[cfg(target_arch = "x86_64")]
mod fma3 {
    use core::arch::x86_64::__cpuid;

    /// Whether the processor has FMA3, and whoever started us has switched on
    /// the registers it needs: firmware need not have.
    pub(crate) fn available() -> bool {
        const FMA: u32 = 1 << 12;
        const OSXSAVE: u32 = 1 << 27;
        const AVX: u32 = 1 << 28;
        const ALL: u32 = FMA | OSXSAVE | AVX;
        // Leaf 1 is on every processor that has 64 bits.
        #[allow(unused_unsafe)] // Safe in newer versions of Rust.
        // SAFETY: as said.
        let features = unsafe { __cpuid(1) }.ecx;
        if features & ALL != ALL {
            return false;
        }
        let enabled: u32;
        // SAFETY: OSXSAVE says that XGETBV may be used; it only reads.
        unsafe {
            core::arch::asm!("xgetbv", in("ecx") 0, out("eax") enabled, out("edx") _,
                options(nomem, nostack, preserves_flags));
        }
        enabled & 6 == 6
    }
}

#[cfg(all(target_arch = "x86_64", target_feature = "sse2"))]
mod fused {
    use core::arch::x86_64::*;

    pub(crate) use super::fma3::available;

    /// `x * y + z`, rounded once. Only if [`available`].
    #[inline(always)]
    pub(crate) fn double(x: f64, y: f64, z: f64) -> f64 {
        #[target_feature(enable = "fma")]
        fn fma(x: f64, y: f64, z: f64) -> f64 {
            _mm_cvtsd_f64(_mm_fmadd_sd(_mm_set_sd(x), _mm_set_sd(y), _mm_set_sd(z)))
        }
        // SAFETY: `run.rs` asks only if `available` said so.
        unsafe { fma(x, y, z) }
    }

    #[inline(always)]
    pub(crate) fn single(x: f32, y: f32, z: f32) -> f32 {
        #[target_feature(enable = "fma")]
        fn fma(x: f32, y: f32, z: f32) -> f32 {
            _mm_cvtss_f32(_mm_fmadd_ss(_mm_set_ss(x), _mm_set_ss(y), _mm_set_ss(z)))
        }
        // SAFETY: as above.
        unsafe { fma(x, y, z) }
    }
}

#[cfg(not(any(
    all(target_arch = "aarch64", target_feature = "neon"),
    all(target_arch = "x86_64", target_feature = "sse2")
)))]
mod fused {
    #[cfg(target_arch = "x86_64")]
    pub(crate) use super::fma3::available;
    #[cfg(not(target_arch = "x86_64"))]
    pub(crate) fn available() -> bool {
        false
    }
    // Never called.
    pub(crate) fn double(_: f64, _: f64, _: f64) -> f64 {
        f64::NAN
    }
    pub(crate) fn single(_: f32, _: f32, _: f32) -> f32 {
        f32::NAN
    }
}

pub(crate) use fused::{available, double, single};

#[cfg(test)]
mod tests {
    extern crate std;

    /// Against `std`'s, which `core` does not have yet.
    #[test]
    fn the_fused_multiply_add_rounds_once() {
        // For CI's log: without it nothing here has shown anything.
        std::println!("the host's fused multiply-add: {}", super::available());
        if !super::available() {
            return;
        }
        let mut bits = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            bits = bits.wrapping_mul(0xD129_1B1A_4F6C_DD1D).wrapping_add(1);
            1.0 + (bits >> 12) as f64 / (1u64 << 52) as f64
        };
        for _ in 0..10_000 {
            // Most of the product goes, and what is left has all of its last bits.
            let (x, y) = (next(), next());
            let z = -(x * y);
            assert_eq!(super::double(x, y, z), f64::mul_add(x, y, z));
            let (x, y) = (x as f32, y as f32);
            assert_eq!(super::single(x, y, -(x * y)), f32::mul_add(x, y, -(x * y)));
        }
    }
}
