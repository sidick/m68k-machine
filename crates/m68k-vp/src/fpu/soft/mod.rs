//! What a 68040 leaves to its floating-point software package: the
//! transcendentals, FMOVECR's constants, FMOD, FREM and packed decimal.
//!
//! `transcendental.rs`, `dd.rs`, `two_over_pi.rs`, `packed.rs` and `rom.rs`
//! are adapted from m68k-rs (MIT, `LICENSE-m68k-rs`). They run on this
//! core's `x80.rs`, through `softfloat.rs`. The results are within a unit in
//! the last place, not bit for bit what Motorola's package gives.

mod dd;
mod packed;
mod rom;
mod softfloat;
mod transcendental;
mod two_over_pi;

use super::x80::{Env, Rounding, OPERR, UNFL, X80};
use softfloat::{ExcFlags, RoundCtx};

/// What an instruction changes.
pub(super) struct Outcome {
    pub value: X80,
    /// FSINCOS's cosine.
    pub cosine: Option<X80>,
    /// The FPSR's quotient byte, from FMOD and FREM.
    pub quotient: Option<u8>,
}

impl From<X80> for Outcome {
    fn from(value: X80) -> Outcome {
        Outcome {
            value,
            cosine: None,
            quotient: None,
        }
    }
}

/// The instruction `opmode` of canonical operands. It must be one of
/// `software`'s, other than FMOVECR.
pub(super) fn run(e: &mut Env, opmode: u16, dst: X80, src: X80) -> Outcome {
    let ctx = RoundCtx {
        mode: e.mode,
        bits: e.bits,
    };
    let mut f = ExcFlags(e.exc);
    let outcome = match opmode {
        0x01 => return e.whole(src).into(),
        0x03 => {
            e.mode = Rounding::Zero;
            return e.whole(src).into();
        }
        0x1E => return e.get_exponent(src).into(),
        0x1F => return e.get_significand(src).into(),
        0x26 => return e.scale(dst, src).into(),
        0x21 | 0x25 => {
            let r = transcendental::remainder(dst, src, opmode == 0x25, &mut f);
            if r.value.is_denormal() {
                f.raise(UNFL);
            }
            Outcome {
                quotient: Some(r.quotient | (r.quotient_sign as u8) << 7),
                ..r.value.into()
            }
        }
        0x30..=0x37 => {
            let (sin, cos) = transcendental::sincos(src, ctx, &mut f);
            Outcome {
                cosine: Some(cos),
                ..sin.into()
            }
        }
        _ => match transcendental::eval_unary(opmode, src, ctx, &mut f) {
            Some(v) => v.into(),
            None => {
                debug_assert!(false, "opmode {opmode:#x} is not software's");
                f.raise(OPERR);
                X80::NAN.into()
            }
        },
    };
    e.exc = f.0;
    outcome
}

/// FMOVECR. Offsets without a constant give zero.
pub(super) fn constant(e: &mut Env, offset: u16) -> X80 {
    rom::constant(e, offset as usize)
}

/// A packed decimal operand, and INEX1 if it has no exact binary value.
pub(super) fn from_packed(longs: [u32; 3]) -> (X80, u8) {
    let mut f = ExcFlags::default();
    let v = packed::from_packed(bytes(longs), &mut f);
    (v, f.0)
}

/// Packed decimal with a k-factor, of which seven bits count.
pub(super) fn to_packed(e: &mut Env, v: X80, k: u8) -> [u32; 3] {
    let mut f = ExcFlags(e.exc);
    let b = packed::to_packed(v, (k << 1) as i8 >> 1, e.mode, &mut f);
    e.exc = f.0;
    let long = |n: usize| u32::from_be_bytes([b[n], b[n + 1], b[n + 2], b[n + 3]]);
    [long(0), long(4), long(8)]
}

fn bytes(longs: [u32; 3]) -> [u8; 12] {
    let mut out = [0; 12];
    for (to, long) in out.as_chunks_mut::<4>().0.iter_mut().zip(longs) {
        *to = long.to_be_bytes();
    }
    out
}
