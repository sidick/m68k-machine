//! The interface m68k-rs's kernels expect of their soft-float engine, over
//! this core's own (`x80.rs`). `to_f64` and `from_f64` follow m68k-rs's
//! `src/fpu/types.rs` (see `LICENSE-m68k-rs`): the kernels choose their
//! reductions by them, and only `to_f64` cutting off matters.

pub use crate::fpu::x80::Rounding as RoundMode;
use crate::fpu::x80::{Env, Num, X80};
use core::cmp::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RoundCtx {
    pub mode: RoundMode,
    /// Significand bits kept.
    pub bits: u32,
}

impl RoundCtx {
    pub const NEAREST_EXT: RoundCtx = RoundCtx {
        mode: RoundMode::Nearest,
        bits: 64,
    };
}

/// Exceptions raised, as in the FPSR's exception byte.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExcFlags(pub u8);

impl ExcFlags {
    pub const SNAN: u8 = crate::fpu::x80::SNAN;
    pub const OPERR: u8 = crate::fpu::x80::OPERR;
    #[cfg(test)]
    pub const OVFL: u8 = crate::fpu::x80::OVFL;
    pub const UNFL: u8 = crate::fpu::x80::UNFL;
    pub const DZ: u8 = crate::fpu::x80::DZ;
    pub const INEX2: u8 = crate::fpu::x80::INEX2;
    /// Decimal input that was not exact.
    pub const INEX1: u8 = 0x01;

    pub fn raise(&mut self, bits: u8) {
        self.0 |= bits;
    }
    pub fn has(self, bits: u8) -> bool {
        self.0 & bits != 0
    }
}

#[inline]
fn with(ctx: RoundCtx, f: &mut ExcFlags, op: impl FnOnce(&mut Env) -> X80) -> X80 {
    let mut e = Env {
        mode: ctx.mode,
        bits: ctx.bits,
        wide: false,
        exc: 0,
        raw: None,
    };
    let v = op(&mut e);
    f.raise(e.exc);
    v
}

pub fn add(a: X80, b: X80, ctx: RoundCtx, f: &mut ExcFlags) -> X80 {
    with(ctx, f, |e| e.add(a, b))
}
pub fn sub(a: X80, b: X80, ctx: RoundCtx, f: &mut ExcFlags) -> X80 {
    with(ctx, f, |e| e.sub(a, b))
}
pub fn mul(a: X80, b: X80, ctx: RoundCtx, f: &mut ExcFlags) -> X80 {
    with(ctx, f, |e| e.mul(a, b))
}
pub fn div(a: X80, b: X80, ctx: RoundCtx, f: &mut ExcFlags) -> X80 {
    with(ctx, f, |e| e.div(a, b))
}
pub fn sqrt(a: X80, ctx: RoundCtx, f: &mut ExcFlags) -> X80 {
    with(ctx, f, |e| e.sqrt(a))
}
pub fn neg(a: X80) -> X80 {
    a.negated()
}
pub fn abs(a: X80) -> X80 {
    a.abs()
}

/// `None` if unordered.
pub fn compare(a: X80, b: X80, f: &mut ExcFlags) -> Option<Ordering> {
    let mut order = None;
    with(RoundCtx::NEAREST_EXT, f, |e| {
        order = e.compare(a, b);
        a
    });
    order
}

pub fn propagate_nan(a: X80, b: X80, f: &mut ExcFlags) -> X80 {
    with(RoundCtx::NEAREST_EXT, f, |e| e.nan(a, b))
}

/// `a * 2^n`, rounded.
pub fn scale(a: X80, n: i32, ctx: RoundCtx, f: &mut ExcFlags) -> X80 {
    with(ctx, f, |e| e.scale_by(a, n))
}

/// A finite nonzero `a` moved off its value by less than half a unit in the
/// last place, away from zero or toward it, and rounded.
pub fn round_inexact(a: X80, away: bool, ctx: RoundCtx, f: &mut ExcFlags) -> X80 {
    let n = a.num();
    let v = (n.mant as u128) << 64;
    let v = if away { v | 1 } else { v - 1 };
    with(ctx, f, |e| e.pack(Num::new(n.neg, n.exp, v)))
}

pub fn getman(a: X80, f: &mut ExcFlags) -> X80 {
    with(RoundCtx::NEAREST_EXT, f, |e| e.get_significand(a))
}

/// The exponent of a finite nonzero number, else 0.
pub fn exponent(a: X80) -> i32 {
    if a.is_zero() || a.is_inf() || a.is_nan() {
        0
    } else {
        a.exponent()
    }
}

pub fn from_u64(v: u64, neg: bool) -> X80 {
    X80::from_u64(v, neg)
}

/// The FMOVECR constant at `offset`, to the nearest in extended precision.
#[cfg(test)]
pub fn const_rom(offset: usize) -> X80 {
    with(RoundCtx::NEAREST_EXT, &mut ExcFlags::default(), |e| {
        super::rom::constant(e, offset)
    })
}

/// Exact.
pub fn from_f64(v: f64) -> X80 {
    X80::from_f64(v.to_bits())
}

/// Halves away from zero. Only for what fits an i64.
pub fn nearest(v: f64) -> f64 {
    let whole = v as i64 as f64;
    if (v - whole).abs() >= 0.5 {
        whole + 1f64.copysign(v)
    } else {
        whole
    }
}

impl X80 {
    /// Cut off to a double. Beyond its normalized range, zero or infinity.
    pub fn to_f64(self) -> f64 {
        if self.is_nan() {
            return f64::NAN;
        }
        let sign = (self.is_neg() as u64) << 63;
        let exp = self.exp() as i32 - 0x3FFF + 1023;
        f64::from_bits(if self.is_zero() || exp <= 0 {
            sign
        } else if self.is_inf() || exp >= 2047 {
            sign | 0x7FF << 52
        } else {
            sign | (exp as u64) << 52 | self.mant << 1 >> 12
        })
    }
}
