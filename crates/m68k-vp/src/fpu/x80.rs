//! 80-bit extended-precision arithmetic, in integers only.
//!
//! A finite nonzero operand is taken apart into a [`Num`]: a significand
//! with its top bit set, a word of further fraction bits below it, and an
//! exponent that may lie outside the format. Every operation produces an
//! exact or sticky `Num`, and [`Env::pack`] is the only place that rounds.
//!
//! The 68k format differs from the x87's: a zero exponent field weighs one
//! less than a field of 1, so the smallest exponent still has an integer bit
//! (M68000PRM 1.6.2), and an infinity's integer bit means nothing.

use core::cmp::Ordering;

/// Exponent field of 1.0.
const BIAS: i32 = 0x3FFF;
const TOP: u64 = 1 << 63;

/// FPSR exception status byte.
pub const SNAN: u8 = 0x40;
pub const OPERR: u8 = 0x20;
pub const OVFL: u8 = 0x10;
pub const UNFL: u8 = 0x08;
pub const DZ: u8 = 0x04;
pub const INEX2: u8 = 0x02;

/// A register's contents: sign and exponent word, explicit significand.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct X80 {
    pub se: u16,
    pub mant: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounding {
    Nearest,
    Zero,
    Down,
    Up,
}

impl Rounding {
    /// Whether to go to the next larger magnitude. `rest` is what is being
    /// dropped, aligned so that half a unit is the top bit.
    #[inline(always)]
    fn away(self, neg: bool, odd: bool, rest: u64) -> bool {
        match self {
            Rounding::Nearest => (rest > TOP) | ((rest == TOP) & odd),
            Rounding::Zero => false,
            Rounding::Down => neg & (rest != 0),
            Rounding::Up => !neg & (rest != 0),
        }
    }

    /// Whether an overflow gives infinity rather than the largest number.
    fn overflows_to_infinity(self, neg: bool) -> bool {
        match self {
            Rounding::Nearest => true,
            Rounding::Zero => false,
            Rounding::Down => neg,
            Rounding::Up => !neg,
        }
    }
}

/// A finite nonzero value: `mant` has its top bit set, `rest` continues it
/// downwards with bit 0 sticky, `exp` is the unconfined exponent field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Num {
    pub neg: bool,
    pub exp: i32,
    pub mant: u64,
    pub rest: u64,
}

/// Shift right, collecting what falls out in bit 0.
fn shr_sticky(v: u128, n: u32) -> u128 {
    match n {
        0 => v,
        1..=127 => v >> n | (v << (128 - n) != 0) as u128,
        _ => (v != 0) as u128,
    }
}

impl Num {
    /// `v` scaled so that its top bit weighs `exp`.
    pub fn new(neg: bool, exp: i32, v: u128) -> Num {
        debug_assert!(v != 0);
        let lead = v.leading_zeros();
        let v = v << lead;
        Num {
            neg,
            exp: exp - lead as i32,
            mant: (v >> 64) as u64,
            rest: v as u64,
        }
    }

    /// Keep `bits` of the significand. Also says whether that was inexact.
    #[inline(always)]
    pub fn rounded(self, mode: Rounding, bits: u32) -> (i32, u64, bool) {
        let drop = 64 - bits;
        let (kept, rest) = if drop == 0 {
            (self.mant, self.rest)
        } else {
            let sticky = (self.rest != 0) as u64;
            (self.mant >> drop << drop, self.mant << bits | sticky)
        };
        let unit = 1 << drop;
        if !mode.away(self.neg, kept & unit != 0, rest) {
            return (self.exp, kept, rest != 0);
        }
        match kept.overflowing_add(unit) {
            (_, true) => (self.exp + 1, TOP, true),
            (m, false) => (self.exp, m, true),
        }
    }
}

/// Rounding mode, precision in significand bits, and the exceptions raised
/// so far. An operation adds to `exc` and leaves its last finite result, as
/// it was before rounding, in `raw`.
#[derive(Clone, Copy, Debug)]
pub struct Env {
    pub mode: Rounding,
    pub bits: u32,
    /// Keep the extended format's exponent range whatever the precision, as
    /// FSGLDIV and FSGLMUL do.
    pub wide: bool,
    pub exc: u8,
    pub raw: Option<Num>,
}

impl X80 {
    /// What an invalid operation gives, and a reset leaves in registers.
    pub const NAN: X80 = X80 {
        se: 0x7FFF,
        mant: u64::MAX,
    };

    const fn new(neg: bool, exp: u16, mant: u64) -> X80 {
        X80 {
            se: (neg as u16) << 15 | exp,
            mant,
        }
    }
    pub const fn zero(neg: bool) -> X80 {
        X80::new(neg, 0, 0)
    }
    pub const fn infinity(neg: bool) -> X80 {
        X80::new(neg, 0x7FFF, 0)
    }

    pub fn is_neg(self) -> bool {
        self.se >> 15 != 0
    }
    pub fn exp(self) -> u16 {
        self.se & 0x7FFF
    }
    pub fn is_nan(self) -> bool {
        self.exp() == 0x7FFF && self.mant << 1 != 0
    }
    pub fn is_inf(self) -> bool {
        self.exp() == 0x7FFF && self.mant << 1 == 0
    }
    pub fn is_zero(self) -> bool {
        self.exp() != 0x7FFF && self.mant == 0
    }
    pub fn is_signaling(self) -> bool {
        self.is_nan() && self.mant & TOP >> 1 == 0
    }
    /// Too small to be normalized. Only meaningful after `canonical`.
    pub fn is_denormal(self) -> bool {
        self.exp() == 0 && self.mant != 0 && self.mant & TOP == 0
    }
    pub fn quiet(self) -> X80 {
        X80 {
            mant: self.mant | TOP >> 1,
            ..self
        }
    }
    pub fn negated(self) -> X80 {
        X80 {
            se: self.se ^ 0x8000,
            ..self
        }
    }
    pub fn abs(self) -> X80 {
        X80 {
            se: self.se & 0x7FFF,
            ..self
        }
    }

    /// The value as the FPU computes with it. FMOVEM loads registers as they
    /// are, so one can hold a zero with an exponent, or a number whose
    /// integer bit is clear although its exponent would allow normalizing.
    #[inline(always)]
    pub fn canonical(self) -> X80 {
        if self.mant & TOP != 0 || self.exp() == 0x7FFF || self.exp() == 0 {
            return self;
        }
        if self.mant == 0 {
            return X80::zero(self.is_neg());
        }
        let n = self.mant.leading_zeros().min(self.exp() as u32);
        X80 {
            se: self.se - n as u16,
            mant: self.mant << n,
        }
    }

    /// The top 24 bits of the significand: what FSGLMUL multiplies.
    pub fn single_significand(self) -> X80 {
        if self.exp() == 0x7FFF {
            return self;
        }
        X80 {
            mant: self.mant & 0xFFFF_FF00_0000_0000,
            ..self
        }
    }

    pub fn from_i32(v: i32) -> X80 {
        X80::from_u64(v.unsigned_abs() as u64, v < 0)
    }

    /// Exact, with the sign given separately.
    pub fn from_u64(v: u64, neg: bool) -> X80 {
        if v == 0 {
            return X80::zero(neg);
        }
        let lead = v.leading_zeros();
        X80::new(neg, (BIAS + 63) as u16 - lead as u16, v << lead)
    }

    /// The exponent of a finite nonzero number's top significant bit.
    pub fn exponent(self) -> i32 {
        self.num().exp - BIAS
    }

    pub fn from_f32(bits: u32) -> X80 {
        let frac = (bits as u64 & 0x007F_FFFF) << 40;
        X80::from_ieee(bits >> 31 != 0, bits >> 23 & 0xFF, 0xFF, frac)
    }

    pub fn from_f64(bits: u64) -> X80 {
        let frac = (bits & 0x000F_FFFF_FFFF_FFFF) << 11;
        let exp = (bits >> 52) as u32 & 0x7FF;
        X80::from_ieee(bits >> 63 != 0, exp, 0x7FF, frac)
    }

    /// `frac` is the fraction aligned below an integer bit at the top. Always
    /// exact; a signaling NaN stays one, for the arithmetic to report.
    fn from_ieee(neg: bool, exp: u32, max: u32, frac: u64) -> X80 {
        let bias = BIAS as u32 - max / 2;
        match exp {
            0 if frac == 0 => X80::zero(neg),
            0 => {
                let n = frac.leading_zeros();
                X80::new(neg, (bias + 1 - n) as u16, frac << n)
            }
            e if e == max && frac == 0 => X80::infinity(neg),
            e if e == max => X80::new(neg, 0x7FFF, TOP | frac),
            e => X80::new(neg, (bias + e) as u16, TOP | frac),
        }
    }

    /// A finite nonzero value taken apart.
    #[inline(always)]
    pub fn num(self) -> Num {
        let lead = self.mant.leading_zeros();
        Num {
            neg: self.is_neg(),
            exp: self.exp() as i32 - lead as i32,
            mant: self.mant << lead,
            rest: 0,
        }
    }
}

impl Env {
    fn invalid(&mut self) -> X80 {
        self.exc |= OPERR;
        X80::NAN
    }

    /// The destination's NaN wins over the source's (M68040UM 9.5.2).
    #[cold]
    pub fn nan(&mut self, dst: X80, src: X80) -> X80 {
        if dst.is_signaling() || src.is_signaling() {
            self.exc |= SNAN;
        }
        if dst.is_nan() { dst } else { src }.quiet()
    }

    /// The lowest and highest exponent field of a normalized result.
    #[inline(always)]
    fn range(&self) -> (i32, i32) {
        match self.bits {
            24 if !self.wide => (BIAS - 126, BIAS + 127),
            53 if !self.wide => (BIAS - 1022, BIAS + 1023),
            _ => (0, 0x7FFE),
        }
    }

    /// Round to this environment's precision, within its exponent range.
    #[inline(always)]
    pub fn pack(&mut self, n: Num) -> X80 {
        self.raw = Some(n);
        let (lowest, highest) = self.range();
        if n.exp < lowest {
            return self.pack_small(n, lowest);
        }
        let (exp, mant, inexact) = n.rounded(self.mode, self.bits);
        self.exc |= inexact as u8 * INEX2;
        if exp > highest {
            self.exc |= OVFL;
            return if self.mode.overflows_to_infinity(n.neg) {
                X80::infinity(n.neg)
            } else {
                let drop = if self.wide { 0 } else { 64 - self.bits };
                X80::new(n.neg, highest as u16, u64::MAX >> drop << drop)
            };
        }
        X80::new(n.neg, exp as u16, mant)
    }

    /// Below the normalized range: an underflow, exact or not.
    #[cold]
    fn pack_small(&mut self, n: Num, lowest: i32) -> X80 {
        self.exc |= UNFL;
        let v = shr_sticky(
            (n.mant as u128) << 64 | n.rest as u128,
            (lowest - n.exp) as u32,
        );
        let n = Num {
            exp: lowest,
            mant: (v >> 64) as u64,
            rest: v as u64,
            ..n
        };
        let (_, mant, inexact) = n.rounded(self.mode, self.bits);
        self.exc |= inexact as u8 * INEX2;
        // A single or double denormal is an ordinary number in a register.
        X80::new(n.neg, lowest as u16, mant).canonical()
    }

    /// FMOVE: only rounds.
    pub fn round(&mut self, v: X80) -> X80 {
        if v.is_nan() {
            self.nan(v, v)
        } else if v.is_inf() || v.is_zero() {
            v
        } else {
            self.pack(v.num())
        }
    }

    pub fn add(&mut self, a: X80, b: X80) -> X80 {
        if a.is_nan() || b.is_nan() {
            return self.nan(a, b);
        }
        self.sum(a, b)
    }

    /// `a - b`. A NaN operand keeps its sign.
    pub fn sub(&mut self, a: X80, b: X80) -> X80 {
        if a.is_nan() || b.is_nan() {
            return self.nan(a, b);
        }
        self.sum(a, b.negated())
    }

    fn sum(&mut self, a: X80, b: X80) -> X80 {
        if a.is_inf() || b.is_inf() {
            return if !b.is_inf() {
                a
            } else if a.is_inf() && a.is_neg() != b.is_neg() {
                self.invalid()
            } else if a.is_inf() {
                a
            } else {
                b
            };
        }
        let nothing = self.mode == Rounding::Down;
        match (a.is_zero(), b.is_zero()) {
            (true, true) if a.is_neg() == b.is_neg() => return X80::zero(a.is_neg()),
            (true, true) => return X80::zero(nothing),
            (true, false) => return self.pack(b.num()),
            (false, true) => return self.pack(a.num()),
            _ => {}
        }
        let (a, b) = (a.num(), b.num());
        let (big, small) = if (a.exp, a.mant) >= (b.exp, b.mant) {
            (a, b)
        } else {
            (b, a)
        };
        // One bit of headroom for the carry.
        let x = (big.mant as u128) << 63;
        let y = shr_sticky((small.mant as u128) << 63, (big.exp - small.exp) as u32);
        let v = if big.neg == small.neg { x + y } else { x - y };
        if v == 0 {
            return X80::zero(nothing);
        }
        self.pack(Num::new(big.neg, big.exp + 1, v))
    }

    pub fn mul(&mut self, a: X80, b: X80) -> X80 {
        if a.is_nan() || b.is_nan() {
            return self.nan(a, b);
        }
        let neg = a.is_neg() != b.is_neg();
        if a.is_inf() || b.is_inf() {
            return if a.is_zero() || b.is_zero() {
                self.invalid()
            } else {
                X80::infinity(neg)
            };
        }
        if a.is_zero() || b.is_zero() {
            return X80::zero(neg);
        }
        let (a, b) = (a.num(), b.num());
        let v = a.mant as u128 * b.mant as u128;
        self.pack(Num::new(neg, a.exp + b.exp - BIAS + 1, v))
    }

    /// `a / b`.
    pub fn div(&mut self, a: X80, b: X80) -> X80 {
        if a.is_nan() || b.is_nan() {
            return self.nan(a, b);
        }
        let neg = a.is_neg() != b.is_neg();
        match (a.is_inf(), b.is_inf()) {
            (true, true) => return self.invalid(),
            (true, false) => return X80::infinity(neg),
            (false, true) => return X80::zero(neg),
            _ => {}
        }
        match (a.is_zero(), b.is_zero()) {
            (true, true) => return self.invalid(),
            (true, false) => return X80::zero(neg),
            (false, true) => {
                self.exc |= DZ;
                return X80::infinity(neg);
            }
            _ => {}
        }
        let (a, b) = (a.num(), b.num());
        // Pick the scale that gives a quotient of exactly 64 bits.
        let below = a.mant < b.mant;
        let n = (a.mant as u128) << (63 + below as u32);
        let d = b.mant as u128;
        let (q, r) = (n / d, n % d);
        let r = r << 64;
        self.pack(Num {
            neg,
            exp: a.exp - b.exp + BIAS - below as i32,
            mant: q as u64,
            rest: (r / d) as u64 | (r % d != 0) as u64,
        })
    }

    pub fn sqrt(&mut self, v: X80) -> X80 {
        if v.is_nan() {
            return self.nan(v, v);
        }
        if v.is_zero() {
            return v;
        }
        if v.is_neg() {
            return self.invalid();
        }
        if v.is_inf() {
            return v;
        }
        let v = v.num();
        let e = v.exp - BIAS;
        // An even exponent, and a radicand whose root has exactly 64 bits.
        let n = (v.mant as u128) << (63 + (e & 1));
        let (root, r) = isqrt(n);
        // Beyond half a unit exactly when the remainder exceeds the root,
        // and never at half.
        let rest = match r {
            0 => 0,
            r if r > root as u128 => TOP | 1,
            _ => 1,
        };
        self.pack(Num {
            neg: false,
            exp: (e >> 1) + BIAS,
            mant: root,
            rest,
        })
    }

    /// FCMP: `None` if unordered.
    pub fn compare(&mut self, a: X80, b: X80) -> Option<Ordering> {
        if a.is_nan() || b.is_nan() {
            self.nan(a, b);
            return None;
        }
        let key = |v: X80| {
            // An infinity's integer bit does not count.
            let mant = if v.is_inf() { 0 } else { v.mant };
            let m = (v.exp() as i128) << 64 | mant as i128;
            if v.is_zero() {
                0
            } else if v.is_neg() {
                -m
            } else {
                m
            }
        };
        Some(key(a).cmp(&key(b)))
    }

    /// Reports a signaling NaN, as FTST does.
    pub fn check(&mut self, v: X80) {
        if v.is_signaling() {
            self.exc |= SNAN;
        }
    }

    /// The nearest `size`-bit signed integer, saturating. A NaN gives the top
    /// bits of its significand, and SNAN if it is signaling, OPERR if not
    /// (M68040UM 9.7.2.2, 9.7.3.2 and table 9-11).
    pub fn int(&mut self, v: X80, size: u32) -> i32 {
        let max = (1i64 << (size - 1)) - 1;
        let min = -max - 1;
        if v.is_nan() {
            self.exc |= if v.is_signaling() { SNAN } else { OPERR };
            return (v.quiet().mant >> (64 - size)) as i32;
        }
        if v.is_inf() {
            self.exc |= OPERR;
            return if v.is_neg() { min } else { max } as i32;
        }
        if v.is_zero() {
            return 0;
        }
        let n = v.num();
        // Anything from 2^63 on is far out of range.
        let mag = self.integer(n).unwrap_or(u64::MAX).min(u64::MAX >> 1) as i64;
        let v = if n.neg { -mag } else { mag };
        if !(min..=max).contains(&v) {
            self.exc |= OPERR;
        }
        v.clamp(min, max) as i32
    }

    /// The magnitude rounded to an integer. From 2^63 on it is one already,
    /// and `None`.
    fn integer(&mut self, n: Num) -> Option<u64> {
        let shift = BIAS + 63 - n.exp;
        if shift <= 0 {
            return None;
        }
        // Fixed point with 64 fraction bits.
        let fixed = shr_sticky((n.mant as u128) << 64, shift as u32);
        let (whole, rest) = ((fixed >> 64) as u64, fixed as u64);
        self.exc |= (rest != 0) as u8 * INEX2;
        Some(whole + self.mode.away(n.neg, whole & 1 != 0, rest) as u64)
    }

    /// FINT: an integer in extended precision, whatever the FPCR's.
    pub fn whole(&mut self, v: X80) -> X80 {
        if v.is_nan() {
            return self.nan(v, v);
        }
        if v.is_inf() || v.is_zero() {
            return v;
        }
        match self.integer(v.num()) {
            Some(mag) => X80::from_u64(mag, v.is_neg()),
            None => v,
        }
    }

    /// FGETEXP.
    pub fn get_exponent(&mut self, v: X80) -> X80 {
        if v.is_nan() {
            self.nan(v, v)
        } else if v.is_inf() {
            self.invalid()
        } else if v.is_zero() {
            v
        } else {
            X80::from_i32(v.exponent())
        }
    }

    /// FGETMAN: at least 1 and below 2.
    pub fn get_significand(&mut self, v: X80) -> X80 {
        if v.is_nan() {
            self.nan(v, v)
        } else if v.is_inf() {
            self.invalid()
        } else if v.is_zero() {
            v
        } else {
            X80::new(v.is_neg(), BIAS as u16, v.num().mant)
        }
    }

    /// FSCALE: `v` times two to the power of `by`, whose fraction is cut off
    /// without being reported.
    pub fn scale(&mut self, v: X80, by: X80) -> X80 {
        if v.is_nan() || by.is_nan() {
            return self.nan(v, by);
        }
        if by.is_inf() {
            return self.invalid();
        }
        let mut cut = Env {
            mode: Rounding::Zero,
            ..*self
        };
        let by = cut.int(by, 32);
        self.scale_by(v, by)
    }

    pub fn scale_by(&mut self, v: X80, by: i32) -> X80 {
        if v.is_nan() {
            return self.nan(v, v);
        }
        if v.is_inf() || v.is_zero() {
            return v;
        }
        // Far outside the range either way.
        let mut n = v.num();
        n.exp += by.clamp(-100_000, 100_000);
        self.pack(n)
    }

    pub fn single(&mut self, v: X80) -> u32 {
        self.ieee(v, 23, 8) as u32
    }

    pub fn double(&mut self, v: X80) -> u64 {
        self.ieee(v, 52, 11)
    }

    fn ieee(&mut self, v: X80, frac_bits: u32, exp_bits: u32) -> u64 {
        let sign = (v.is_neg() as u64) << (frac_bits + exp_bits);
        let max = (1u64 << exp_bits) - 1;
        let infinity = sign | max << frac_bits;
        if v.is_nan() {
            self.check(v);
            return infinity | v.quiet().mant << 1 >> (64 - frac_bits);
        }
        if v.is_inf() {
            return infinity;
        }
        if v.is_zero() {
            return sign;
        }
        let mut n = v.num();
        n.exp += (max >> 1) as i32 - BIAS;
        let small = n.exp < 1;
        if small {
            // This format does treat a zero field like a field of 1.
            let v = shr_sticky((n.mant as u128) << 64, (1 - n.exp) as u32);
            (n.exp, n.mant, n.rest) = (1, (v >> 64) as u64, v as u64);
            self.exc |= UNFL;
        }
        let (exp, mant, inexact) = n.rounded(self.mode, frac_bits + 1);
        self.exc |= inexact as u8 * INEX2;
        if exp >= max as i32 {
            self.exc |= OVFL;
            return if self.mode.overflows_to_infinity(n.neg) {
                infinity
            } else {
                infinity - 1
            };
        }
        // The integer bit carries into the exponent field, so that a
        // denormal gets a zero there and one rounded up to normal a 1.
        sign | ((((exp - 1) as u64) << frac_bits) + (mant >> (63 - frac_bits)))
    }

    /// FMOVE.X to memory: never rounds.
    pub fn extended(&mut self, v: X80) -> X80 {
        if v.is_signaling() {
            self.exc |= SNAN;
            return v.quiet();
        }
        if v.is_denormal() {
            self.exc |= UNFL;
        }
        v
    }
}

/// Root and remainder of a value of at least 2^126, one bit at a time.
fn isqrt(n: u128) -> (u64, u128) {
    let (mut root, mut r) = (0u64, 0u128);
    for i in (0..64).rev() {
        r = r << 2 | n >> (2 * i) & 3;
        let t = (root as u128) << 2 | 1;
        root <<= 1;
        if r >= t {
            r -= t;
            root |= 1;
        }
    }
    (root, r)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A value the host's double holds, with an exponent far enough from
    /// the ends that no result leaves the double range.
    fn double(seed: &mut u64) -> f64 {
        *seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(0x9E37_79B9);
        let v = *seed ^ *seed >> 29;
        // Few significant bits now and then, for exact results and ties.
        let frac = match v >> 60 {
            0..=3 => v & 0xF_FFFF_0000_0000,
            4 | 5 => v & 0xF_FFFF_FE00_0000,
            _ => v & 0xF_FFFF_FFFF_FFFF,
        };
        f64::from_bits(v & 1 << 63 | (0x3E0 + (v >> 52 & 0x3F)) << 52 | frac)
    }

    /// The host's own FPU as an oracle: m68k-rs has no part in this.
    #[test]
    fn arithmetic_matches_the_host() {
        let mut seed = 1;
        let x = |v: f64| X80::from_f64(v.to_bits());
        for _ in 0..if cfg!(debug_assertions) {
            100_000
        } else {
            5_000_000
        } {
            let (a, b) = (double(&mut seed), double(&mut seed));
            let mut e = Env {
                mode: Rounding::Nearest,
                bits: 53,
                wide: false,
                exc: 0,
                raw: None,
            };
            for (ours, host) in [
                (e.add(x(a), x(b)), a + b),
                (e.sub(x(a), x(b)), a - b),
                (e.mul(x(a), x(b)), a * b),
                (e.div(x(a), x(b)), a / b),
                (e.sqrt(x(a.abs())), a.abs().sqrt()),
            ] {
                assert_eq!(ours, x(host), "{a:e} {b:e}");
                assert_eq!(e.double(ours), host.to_bits());
            }
            assert_eq!(e.compare(x(a), x(b)), a.partial_cmp(&b));
            assert_eq!(e.single(x(a)), (a as f32).to_bits());
            assert_eq!(e.int(x(a), 32), a.round_ties_even() as i32);

            let (a, b) = (a as f32, b as f32);
            e.bits = 24;
            for (ours, host) in [
                (e.add(x(a.into()), x(b.into())), a + b),
                (e.mul(x(a.into()), x(b.into())), a * b),
                (e.div(x(a.into()), x(b.into())), a / b),
            ] {
                assert_eq!(ours, x(host.into()), "{a:e} {b:e}");
            }
        }
    }

    /// The same over every exponent, so that results overflow, underflow and
    /// lose bits as denormals, in both precisions.
    #[test]
    fn the_range_of_a_precision_matches_the_host() {
        let mut seed = 5;
        let x = |v: f64| X80::from_f64(v.to_bits());
        let (mut over, mut under) = (0, 0);
        let mut check = |ours: X80, e: &mut Env, host: f64, tiny: bool| {
            assert_eq!(ours, x(host));
            assert_eq!(e.exc & OVFL != 0, host.is_infinite());
            assert!(e.exc & UNFL != 0 || !tiny);
            over += host.is_infinite() as u32;
            under += tiny as u32;
            e.exc = 0;
        };
        for _ in 0..200_000 {
            let mut next = |bits: u32| {
                double(&mut seed);
                let v = seed ^ seed >> 29;
                let exp = (v >> 3) % ((1 << bits) - 1);
                (
                    v >> 63,
                    exp,
                    double(&mut seed).to_bits() & 0xF_FFFF_FFFF_FFFF,
                )
            };
            let mut e = Env {
                mode: Rounding::Nearest,
                bits: 53,
                wide: false,
                exc: 0,
                raw: None,
            };
            let [a, b] = [(); 2].map(|()| {
                let (s, exp, frac) = next(11);
                f64::from_bits(s << 63 | exp << 52 | frac)
            });
            let [c, d] = [(); 2].map(|()| {
                let (s, exp, frac) = next(8);
                f32::from_bits((s << 31 | exp << 23 | frac >> 29) as u32)
            });
            for (op, host) in [
                (Env::add as fn(&mut Env, X80, X80) -> X80, a + b),
                (Env::mul, a * b),
            ] {
                let v = op(&mut e, x(a), x(b));
                check(v, &mut e, host, host.is_subnormal());
            }
            if b != 0.0 {
                let v = e.div(x(a), x(b));
                check(v, &mut e, a / b, (a / b).is_subnormal());
            }
            e.bits = 24;
            let [xc, xd] = [c, d].map(|v| x(v.into()));
            let v = e.mul(xc, xd);
            check(v, &mut e, (c * d).into(), (c * d).is_subnormal());
            if d != 0.0 {
                let v = e.div(xc, xd);
                check(v, &mut e, (c / d).into(), (c / d).is_subnormal());
            }
        }
        assert!(over > 10_000 && under > 10_000, "{over} {under}");

        // Directed rounding stops at the largest number of the precision;
        // FSGLMUL goes on.
        let big = x(1e30);
        for (mode, wide, want) in [
            (Rounding::Nearest, false, x(f64::INFINITY)),
            (Rounding::Zero, false, x(f32::MAX.into())),
            (Rounding::Down, false, x(f32::MAX.into())),
            (Rounding::Up, false, x(f64::INFINITY)),
        ] {
            let mut e = Env {
                mode,
                bits: 24,
                wide,
                exc: 0,
                raw: None,
            };
            assert_eq!(e.mul(big, big), want);
            assert_ne!(e.exc & OVFL, 0);
            (e.wide, e.exc) = (true, 0);
            assert!(!e.mul(big, big).is_inf() && e.exc & OVFL == 0);
        }
    }

    /// Integers that need all 64 bits, which no double holds.
    #[test]
    fn extended_results_are_exact_to_the_last_bit() {
        let whole = |v: u64| {
            if v == 0 {
                return X80::zero(false);
            }
            let n = v.leading_zeros();
            X80::new(false, (BIAS + 63 - n as i32) as u16, v << n)
        };
        let mut e = Env {
            mode: Rounding::Nearest,
            bits: 64,
            wide: false,
            exc: 0,
            raw: None,
        };
        let mut v = 0x9E37_79B9u64;
        for _ in 0..100_000 {
            v = v.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            let (a, b) = (v >> 32 | 1, v & 0xFFFF_FFFF | 1);
            assert_eq!(e.mul(whole(a), whole(b)), whole(a * b));
            assert_eq!(e.div(whole(a * b), whole(b)), whole(a));
            assert_eq!(e.sqrt(whole(a * a)), whole(a));
            assert_eq!(e.add(whole(v | 1), whole(0)), whole(v | 1));
            assert_eq!(
                e.sub(whole(v | 1 << 63), whole(v >> 1)),
                whole((v | 1 << 63) - (v >> 1))
            );
        }
        assert_eq!(e.exc, 0, "all exact");
        // One third, by hand: 1010...1011, rounded up.
        let third = e.div(whole(1), whole(3));
        assert_eq!((third.se, third.mant), (0x3FFD, 0xAAAA_AAAA_AAAA_AAAB));
        assert_eq!(e.exc, INEX2);
    }
}
