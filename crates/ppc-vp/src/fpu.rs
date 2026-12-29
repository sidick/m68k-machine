//! Floating point: PEM chapter 3.3, and the instructions of chapter 8 that
//! work on the FPRs.
//!
//! # In integers
//!
//! The host's floating point would give the values, but not what goes with
//! them: whether a result was rounded and which way, what is tiny, the four
//! rounding modes, which NaN comes out, and a single-precision result rounded
//! once. So a register is its bits, and an operation makes an exact [`Number`],
//! or one with enough bits and a last one for "and some more", which
//! [`Number::round`] turns into the result and its flags at once. That also
//! makes it the same on every host.
//!
//! # What the manual leaves open
//!
//! - The estimates, `fres` and `frsqrte`, are the correctly rounded values,
//!   and FPSCR has FR and FI 0 after them.
//! - Single-precision instructions with operands that are not single-precision
//!   numbers round the exact result, once.
//! - FPSCR[NI], "non-IEEE mode", changes nothing: results that a processor may
//!   make 0 then stay denormalized numbers.
//! - The high word of `fctiw`'s result, and of `mffs`', is 0xFFF80000, so that
//!   as a number it is a NaN.
//! - `stfs` of a number too small for any single-precision one stores 0.
//! - Floating-point exceptions cause no program exception: MSR[FE0,FE1] are 0,
//!   as WarpOS has them for a program that doesn't ask. The enable bits in
//!   FPSCR still have their effect on the results.

use crate::decode::Insn;
use crate::PpcState;

/// FPSCR bits (PEM table 3-9). Any exception, since it was last cleared.
const FX: u32 = 1 << 31;
/// An enabled exception.
pub(crate) const FEX: u32 = 1 << 30;
/// Any of the invalid operations.
pub(crate) const VX: u32 = 1 << 29;
const OX: u32 = 1 << 28;
const UX: u32 = 1 << 27;
const ZX: u32 = 1 << 26;
pub(crate) const XX: u32 = 1 << 25;
const VXSNAN: u32 = 1 << 24;
const VXISI: u32 = 1 << 23;
const VXIDI: u32 = 1 << 22;
const VXZDZ: u32 = 1 << 21;
const VXIMZ: u32 = 1 << 20;
const VXVC: u32 = 1 << 19;
/// The last result's fraction was incremented in rounding.
pub(crate) const FR: u32 = 1 << 18;
/// The last result was rounded.
pub(crate) const FI: u32 = 1 << 17;
/// The class of the last result.
pub(crate) const FPRF: u32 = 0x1F << FPRF_SHIFT;
pub(crate) const FPRF_SHIFT: u32 = 12;
/// The part of FPRF a comparison sets.
const FPCC: u32 = 0xF << FPRF_SHIFT;
const RESERVED: u32 = 1 << 11;
const VXSOFT: u32 = 1 << 10;
const VXSQRT: u32 = 1 << 9;
const VXCVI: u32 = 1 << 8;
const VE: u32 = 1 << 7;
const OE: u32 = 1 << 6;
const UE: u32 = 1 << 5;
const ZE: u32 = 1 << 4;
/// The rounding mode. Before it are XE and NI, which change no result here.
pub(crate) const RN: u32 = 3;

const INVALID: u32 = VXSNAN | VXISI | VXIDI | VXZDZ | VXIMZ | VXVC | VXSOFT | VXSQRT | VXCVI;
/// All that `mcrfs` clears.
pub(crate) const EXCEPTIONS: u32 = FX | OX | UX | ZX | XX | INVALID;

const SIGN: u64 = 1 << 63;
const INFINITY: u64 = 0x7FF0_0000_0000_0000;
const FRACTION: u64 = (1 << 52) - 1;
const QUIET: u64 = 1 << 51;
/// The NaN of an invalid operation.
const DEFAULT_NAN: u64 = INFINITY | QUIET;
/// What a word in an FPR has above it, where the manual leaves it undefined.
pub(crate) const ABOVE_WORD: u64 = 0xFFF8_0000_0000_0000;

fn is_nan(bits: u64) -> bool {
    bits & !SIGN > INFINITY
}

fn is_signaling(bits: u64) -> bool {
    is_nan(bits) && bits & QUIET == 0
}

fn is_infinite(bits: u64) -> bool {
    bits & !SIGN == INFINITY
}

fn is_zero(bits: u64) -> bool {
    bits & !SIGN == 0
}

fn is_negative(bits: u64) -> bool {
    bits & SIGN != 0
}

/// `bits` with `negative` as its sign.
fn signed(bits: u64, negative: bool) -> u64 {
    bits & !SIGN | u64::from(negative) << 63
}

/// A finite number: `significand * 2^exponent`. Where bits were lost, its last
/// one is set.
#[derive(Debug, Clone, Copy)]
struct Number {
    negative: bool,
    significand: u128,
    exponent: i32,
}

/// A format to round to.
#[derive(Debug, Clone, Copy)]
struct Format {
    /// Significant bits, with the implied one.
    precision: i32,
    /// The exponent of the largest numbers; `1 - max` is that of the smallest
    /// normalized ones.
    max: i32,
    /// What an enabled overflow or underflow adjusts the exponent by (PEM
    /// tables 3-14, 3-16).
    adjust: i32,
}

const SINGLE: Format = Format {
    precision: 24,
    max: 127,
    adjust: 192,
};
const DOUBLE: Format = Format {
    precision: 53,
    max: 1023,
    adjust: 1536,
};

/// How a number came out of rounding.
struct Rounded {
    bits: u64,
    /// OX, UX, XX, FR, FI.
    flags: u32,
}

/// `value >> by`, its last bit set if any was lost.
fn shift_right_sticky(value: u128, by: u32) -> u128 {
    match value.checked_shr(by) {
        Some(shifted) => shifted | u128::from(shifted << by != value),
        None => u128::from(value != 0),
    }
}

/// `value / 2^drop` rounded by mode `rn`; whether it was inexact, and whether
/// that went up in magnitude.
fn round_shift(value: u128, drop: i32, negative: bool, rn: u32) -> (u128, bool, bool) {
    if drop <= 0 {
        return (value << -drop, false, false);
    }
    // Two bits more than are kept: the half, and whether there is any rest.
    let with_rest = match drop {
        1 => value << 1,
        _ => shift_right_sticky(value, drop as u32 - 2),
    };
    let (kept, rest) = (with_rest >> 2, with_rest & 3);
    let up = match rn {
        0 => rest == 3 || rest == 2 && kept & 1 != 0,
        1 => false,
        2 => rest != 0 && !negative,
        _ => rest != 0 && negative,
    };
    (kept + u128::from(up), rest != 0, up)
}

impl Number {
    /// The number `bits` are; not a NaN or an infinity.
    fn new(bits: u64) -> Self {
        let exponent = (bits >> 52 & 0x7FF) as i32;
        let fraction = bits & FRACTION;
        let (significand, exponent) = match exponent {
            0 => (fraction, 1),
            _ => (fraction | 1 << 52, exponent),
        };
        Number {
            negative: is_negative(bits),
            significand: significand.into(),
            exponent: exponent - 1075,
        }
    }

    fn times(self, other: Number) -> Number {
        Number {
            negative: self.negative != other.negative,
            significand: self.significand * other.significand,
            exponent: self.exponent + other.exponent,
        }
    }

    /// `self`, not 0, with its first bit at bit 126.
    fn normalized(self) -> Number {
        let shift = self.significand.leading_zeros() as i32 - 1;
        Number {
            significand: self.significand << shift,
            exponent: self.exponent - shift,
            ..self
        }
    }

    /// The sum of two numbers that aren't 0. If it is, that has the sign mode
    /// `rn` gives it.
    fn plus(self, other: Number, rn: u32) -> Number {
        let (mut large, mut small) = (self.normalized(), other.normalized());
        if (large.exponent, large.significand) < (small.exponent, small.significand) {
            (large, small) = (small, large);
        }
        // Where bits are lost, the large one has 0 in the last place, so the
        // last bit of the sum or difference still says so: a product has 106
        // bits of these 127.
        let distance = (large.exponent - small.exponent) as u32;
        let addend = shift_right_sticky(small.significand, distance);
        let significand = if large.negative == small.negative {
            large.significand + addend
        } else {
            large.significand - addend
        };
        Number {
            negative: if significand == 0 {
                rn == 3
            } else {
                large.negative
            },
            significand,
            exponent: large.exponent,
        }
    }

    /// The quotient by a number that isn't 0.
    fn over(self, divisor: Number) -> Number {
        // Both have 53 bits at most. Shifted to bit 126, the dividend leaves at
        // least 74 for the quotient.
        let dividend = self.normalized();
        let quotient = dividend.significand / divisor.significand;
        let exact = quotient * divisor.significand == dividend.significand;
        Number {
            negative: self.negative != divisor.negative,
            significand: quotient | u128::from(!exact),
            exponent: dividend.exponent - divisor.exponent,
        }
    }

    fn square_root(self) -> Number {
        let mut square = self.normalized();
        if square.exponent % 2 != 0 {
            square.significand >>= 1; // its last bits are 0
            square.exponent += 1;
        }
        let root = square.significand.isqrt();
        Number {
            significand: root | u128::from(root * root != square.significand),
            exponent: square.exponent / 2,
            ..self
        }
    }

    /// The nearest number of `format` by the mode in `fpscr`, with overflow and
    /// underflow as its enable bits have them (PEM 3.3.6.2).
    fn round(self, format: Format, fpscr: u32) -> Rounded {
        if self.significand == 0 {
            return Rounded {
                bits: signed(0, self.negative),
                flags: 0,
            };
        }
        let rn = fpscr & RN;
        let min = 1 - format.max;
        // Of the first bit.
        let top = self.exponent + 127 - self.significand.leading_zeros() as i32;
        let mut exponent = self.exponent;
        let mut flags = 0;
        // Before rounding.
        let tiny = top < min;
        let first = if tiny && fpscr & UE != 0 {
            flags |= UX;
            exponent += format.adjust;
            // Even if that is still too small for a single-precision number:
            // it goes into a register, which has room. (Unless the operands
            // were no single-precision numbers, and anything goes.)
            (top + format.adjust).max(1 - DOUBLE.max)
        } else {
            top.max(min)
        };
        // Of the last bit of the result.
        let mut last = first - (format.precision - 1);
        let (mut significand, inexact, up) =
            round_shift(self.significand, last - exponent, self.negative, rn);
        if inexact {
            flags |= XX | FI;
            if up {
                flags |= FR;
            }
            if tiny {
                flags |= UX;
            }
        }
        if significand >> format.precision != 0 {
            // Up to the next power of 2.
            significand >>= 1;
            last += 1;
        }
        let first_bit = |significand: u128, last| last + 127 - significand.leading_zeros() as i32;
        if significand != 0 && first_bit(significand, last) > format.max {
            flags |= OX;
            if fpscr & OE != 0 {
                last -= format.adjust;
            } else {
                flags |= XX | FI;
                let away = match rn {
                    0 => true,
                    1 => false,
                    2 => !self.negative,
                    _ => self.negative,
                };
                if away {
                    return Rounded {
                        bits: signed(INFINITY, self.negative),
                        flags,
                    };
                }
                significand = (1 << format.precision) - 1;
                last = format.max - (format.precision - 1);
            }
        }

        // All in the double format, which has every number of the single one.
        let magnitude = if significand == 0 {
            0
        } else {
            let top = first_bit(significand, last);
            if top > DOUBLE.max {
                INFINITY // as above
            } else if top >= 1 - DOUBLE.max {
                let fraction = (significand << (52 - (top - last))) as u64 & FRACTION;
                ((top + 1023) as u64) << 52 | fraction
            } else {
                (significand << (last + 1074)) as u64
            }
        };
        Rounded {
            bits: signed(magnitude, self.negative),
            flags,
        }
    }
}

/// FPRF for a result (PEM table 3-10). `min`: the exponent of the smallest
/// normalized number of its format.
fn class(bits: u64, format: Format) -> u32 {
    let smallest = ((1 - format.max + 1023) as u64) << 52;
    let class = match bits & !SIGN {
        0 if is_negative(bits) => 0b10010,
        0 => 0b00010,
        INFINITY if is_negative(bits) => 0b01001,
        INFINITY => 0b00101,
        magnitude if magnitude > INFINITY => 0b10001,
        magnitude => {
            let denormalized = if magnitude < smallest { 0b10000 } else { 0 };
            denormalized | if is_negative(bits) { 0b01000 } else { 0b00100 }
        }
    };
    class << FPRF_SHIFT
}

/// What an operation gives before the rules of chapter 3.3.6.
enum Answer {
    /// To round.
    Number(Number),
    /// As it is: an infinity, or a NaN.
    Exact(u64),
    /// An infinity out of finite numbers: a division by 0.
    Pole(bool),
    /// An invalid operation, by its bit.
    Invalid(u32),
}

/// The arithmetic instructions, but the estimates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Arithmetic {
    Add,
    Subtract,
    Multiply,
    Divide,
    SquareRoot,
    /// `frsp`.
    Round,
    /// `frA * frC + frB`, or `-`, and the result negated or not.
    MultiplyAdd {
        subtract: bool,
        negate: bool,
    },
}

/// `a + b` for numbers of any kind but NaNs, `a` being the product
/// `a * c` if there is a `c`.
fn sum(a: u64, c: Option<u64>, b: u64, rn: u32) -> Answer {
    let infinite = is_infinite(a) || c.is_some_and(is_infinite);
    let zero = is_zero(a) || c.is_some_and(is_zero);
    let negative = is_negative(a) != c.is_some_and(is_negative);
    if infinite {
        return if is_infinite(b) && is_negative(b) != negative {
            Answer::Invalid(VXISI)
        } else {
            Answer::Exact(signed(INFINITY, negative))
        };
    }
    if is_infinite(b) {
        return Answer::Exact(b);
    }
    let addend = Number::new(b);
    if zero {
        let both = is_zero(b);
        let negative = if both && negative != addend.negative {
            rn == 3
        } else {
            addend.negative
        };
        return Answer::Number(Number { negative, ..addend });
    }
    let augend = match c {
        Some(c) => Number::new(a).times(Number::new(c)),
        None => Number::new(a),
    };
    Answer::Number(if is_zero(b) {
        augend
    } else {
        augend.plus(addend, rn)
    })
}

/// A number loaded by `lfs`, in the registers' format (PEM D.6).
pub(crate) fn from_single(word: u32) -> u64 {
    let negative = word >> 31 != 0;
    let (exponent, fraction) = (word >> 23 & 0xFF, u64::from(word & 0x7F_FFFF));
    let magnitude = match exponent {
        // Also zeros. All of these are normalized numbers in this format.
        0 if fraction != 0 => {
            let shift = fraction.leading_zeros() - 11;
            u64::from(897 - (shift - 29)) << 52 | (fraction << shift) & FRACTION
        }
        0 => 0,
        0xFF => INFINITY | fraction << 29,
        _ => u64::from(exponent + 896) << 52 | fraction << 29,
    };
    signed(magnitude, negative)
}

/// The word `stfs` stores (PEM D.7): no rounding, the bits that fit.
pub(crate) fn to_single(bits: u64) -> u32 {
    let sign = (bits >> 32) as u32 & 0x8000_0000;
    match (bits >> 52 & 0x7FF) as u32 {
        exponent @ 874..=896 => {
            sign | ((bits & FRACTION | 1 << 52) >> (29 + 897 - exponent)) as u32
        }
        0..874 => sign,
        _ => (bits >> 32) as u32 & 0xC000_0000 | (bits >> 29) as u32 & 0x3FFF_FFFF,
    }
}

/// The operands' part of an operation: its result if one is a NaN, the
/// first in the order given, and VXSNAN if one is signaling.
fn nan_operand(operands: &[u64]) -> (Option<Answer>, u32) {
    let nan = operands.iter().find(|&&bits| is_nan(bits));
    let signaling = operands.iter().any(|&bits| is_signaling(bits));
    (
        nan.map(|&bits| Answer::Exact(bits | QUIET)),
        if signaling { VXSNAN } else { 0 },
    )
}

impl Arithmetic {
    /// What it gives for frA, frB and frC in rounding mode `rn`, and the
    /// exceptions of its operands.
    fn answer(self, [a, b, c]: [u64; 3], rn: u32) -> (Answer, u32) {
        let operands: &[u64] = match self {
            Arithmetic::Add | Arithmetic::Subtract | Arithmetic::Divide => &[a, b],
            Arithmetic::Multiply => &[a, c],
            Arithmetic::SquareRoot | Arithmetic::Round => &[b],
            Arithmetic::MultiplyAdd { .. } => &[a, b, c],
        };
        let (nan, mut exceptions) = nan_operand(operands);
        let infinity_times_zero = is_infinite(a) && is_zero(c) || is_zero(a) && is_infinite(c);
        if let Some(nan) = nan {
            // Also if what is added to it is a NaN.
            if matches!(self, Arithmetic::MultiplyAdd { .. }) && infinity_times_zero {
                exceptions |= VXIMZ;
            }
            let nan = match (self, nan) {
                (Arithmetic::Round, Answer::Exact(bits)) => Answer::Exact(bits >> 29 << 29),
                (_, nan) => nan,
            };
            return (nan, exceptions);
        }

        let negative = is_negative(a) != is_negative(b);
        let answer = match self {
            Arithmetic::Add => sum(a, None, b, rn),
            Arithmetic::Subtract => sum(a, None, b ^ SIGN, rn),
            Arithmetic::Multiply | Arithmetic::MultiplyAdd { .. } if infinity_times_zero => {
                Answer::Invalid(VXIMZ)
            }
            Arithmetic::Multiply if is_infinite(a) || is_infinite(c) => {
                Answer::Exact(signed(INFINITY, is_negative(a) != is_negative(c)))
            }
            Arithmetic::Multiply => Answer::Number(Number::new(a).times(Number::new(c))),
            Arithmetic::MultiplyAdd { subtract, .. } => {
                let b = if subtract { b ^ SIGN } else { b };
                sum(a, Some(c), b, rn)
            }
            Arithmetic::Divide => match (is_infinite(a), is_infinite(b)) {
                (true, true) => Answer::Invalid(VXIDI),
                (true, false) => Answer::Exact(signed(INFINITY, negative)),
                (false, true) => Answer::Exact(signed(0, negative)),
                _ if is_zero(b) && is_zero(a) => Answer::Invalid(VXZDZ),
                _ if is_zero(b) => Answer::Pole(negative),
                _ if is_zero(a) => Answer::Exact(signed(0, negative)),
                _ => Answer::Number(Number::new(a).over(Number::new(b))),
            },
            Arithmetic::SquareRoot if is_zero(b) => Answer::Exact(b),
            Arithmetic::SquareRoot if is_negative(b) => Answer::Invalid(VXSQRT),
            Arithmetic::SquareRoot | Arithmetic::Round if is_infinite(b) => Answer::Exact(b),
            Arithmetic::SquareRoot => Answer::Number(Number::new(b).square_root()),
            Arithmetic::Round => Answer::Number(Number::new(b)),
        };
        (answer, exceptions)
    }

    /// FR and FI after it: how its result came out of rounding.
    pub(crate) fn rounding(self, single: bool, operands: [u64; 3], fpscr: u32) -> u32 {
        let format = if single { SINGLE } else { DOUBLE };
        match self.answer(operands, fpscr & RN).0 {
            Answer::Number(number) => number.round(format, fpscr).flags & (FR | FI),
            _ => 0,
        }
    }
}

/// FR and FI after an `fctiw` of `b`, which is in range, by mode `rn`.
pub(crate) fn word_rounding(b: u64, rn: u32) -> u32 {
    let number = Number::new(b);
    match round_shift(number.significand, -number.exponent, number.negative, rn) {
        (_, true, true) => FI | FR,
        (_, true, false) => FI,
        _ => 0,
    }
}

impl PpcState {
    /// VX and FEX, which are what the others make them.
    fn summarize(&mut self) {
        self.fpscr &= !(VX | FEX | RESERVED);
        if self.fpscr & INVALID != 0 {
            self.fpscr |= VX;
        }
        // An exception bit and its enable bit are 22 apart.
        if self.fpscr & (self.fpscr << 22) & (VX | OX | UX | ZX | XX) != 0 {
            self.fpscr |= FEX;
        }
    }

    /// Sets exception bits, and FX if any is new.
    fn raise(&mut self, exceptions: u32) {
        if exceptions & !self.fpscr != 0 {
            self.fpscr |= FX;
        }
        self.fpscr |= exceptions;
        self.summarize();
    }

    /// The end of every instruction on the FPRs with an `Rc` bit: CR1.
    pub(crate) fn record_fp(&mut self, insn: Insn) {
        if insn.rc() {
            self.set_cr_field(1, self.fpscr >> 28);
        }
    }

    /// Puts an operation's result into frD and FPSCR, by the rules of PEM
    /// 3.3.6. `exceptions` are its operands', if any is a signaling NaN. With
    /// `negate`, the result is negated, after rounding, unless it is a NaN.
    fn conclude(
        &mut self,
        insn: Insn,
        format: Format,
        exceptions: u32,
        answer: Answer,
        negate: bool,
    ) {
        self.fpscr &= !(FR | FI);
        let (bits, flags) = match answer {
            Answer::Number(number) => {
                let rounded = number.round(format, self.fpscr);
                (rounded.bits, rounded.flags)
            }
            Answer::Exact(bits) => (bits, 0),
            Answer::Pole(negative) => (signed(INFINITY, negative), ZX),
            Answer::Invalid(exception) => (DEFAULT_NAN, exception),
        };
        self.fpscr |= flags & (FR | FI);
        let exceptions = exceptions | flags & !(FR | FI);
        self.raise(exceptions);
        let suppressed = exceptions & INVALID != 0 && self.fpscr & VE != 0
            || exceptions & ZX != 0 && self.fpscr & ZE != 0;
        if !suppressed {
            let negate = negate && !is_nan(bits);
            let bits = bits ^ if negate { SIGN } else { 0 };
            self.fpr[insn.d()] = bits;
            // An enabled underflow's is normalized, by the register's format.
            let adjusted = flags & UX != 0 && self.fpscr & UE != 0;
            let format = if adjusted { DOUBLE } else { format };
            self.fpscr = self.fpscr & !FPRF | class(bits, format);
        }
        self.record_fp(insn);
    }

    /// An arithmetic instruction.
    pub(crate) fn arithmetic(&mut self, insn: Insn, operation: Arithmetic, single: bool) {
        let format = if single { SINGLE } else { DOUBLE };
        let operands = [self.fpr[insn.a()], self.fpr[insn.b()], self.fpr[insn.c()]];
        let (answer, exceptions) = operation.answer(operands, self.fpscr & RN);
        let negate = matches!(operation, Arithmetic::MultiplyAdd { negate: true, .. });
        self.conclude(insn, format, exceptions, answer, negate);
    }

    /// `fmadd` and the three like it.
    pub(crate) fn multiply_add(&mut self, insn: Insn, subtract: bool, negate: bool, single: bool) {
        self.arithmetic(insn, Arithmetic::MultiplyAdd { subtract, negate }, single);
    }

    /// `fres` and, if `root`, `frsqrte`.
    pub(crate) fn estimate(&mut self, insn: Insn, root: bool) {
        let b = self.fpr[insn.b()];
        let format = if root { DOUBLE } else { SINGLE };
        let (nan, exceptions) = nan_operand(&[b]);
        let answer = match nan {
            Some(nan) => nan,
            None if is_zero(b) => Answer::Pole(is_negative(b)),
            None if root && is_negative(b) => Answer::Invalid(VXSQRT),
            None if is_infinite(b) => Answer::Exact(b & SIGN),
            None => {
                let one = Number {
                    negative: false,
                    significand: 1,
                    exponent: 0,
                };
                let divisor = if root {
                    Number::new(b).square_root()
                } else {
                    Number::new(b)
                };
                let quotient = one.over(divisor).round(format, self.fpscr);
                // Neither is said to be inexact.
                self.raise(quotient.flags & (OX | UX));
                Answer::Exact(quotient.bits)
            }
        };
        self.conclude(insn, format, exceptions, answer, false);
    }

    /// `fctiw`, and `fctiwz` with mode 1.
    pub(crate) fn convert_to_word(&mut self, insn: Insn, rn: u32) {
        let b = self.fpr[insn.b()];
        self.fpscr &= !(FR | FI);
        let negative = is_negative(b);
        let mut word = None;
        if !is_nan(b) && !is_infinite(b) {
            let number = Number::new(b);
            // Any larger is out of range, however it is rounded.
            if number.exponent <= 0 {
                let (magnitude, inexact, up) =
                    round_shift(number.significand, -number.exponent, negative, rn);
                let limit = if negative { 1 << 31 } else { (1 << 31) - 1 };
                if magnitude <= limit {
                    word = Some(if negative {
                        (magnitude as u32).wrapping_neg()
                    } else {
                        magnitude as u32
                    });
                    if inexact {
                        self.fpscr |= FI | if up { FR } else { 0 };
                        self.raise(XX);
                    }
                }
            }
        }
        let word = match word {
            Some(word) => Some(word),
            None => {
                self.raise(VXCVI | if is_signaling(b) { VXSNAN } else { 0 });
                let limit = if negative || is_nan(b) {
                    0x8000_0000
                } else {
                    0x7FFF_FFFF
                };
                (self.fpscr & VE == 0).then_some(limit)
            }
        };
        if let Some(word) = word {
            self.fpr[insn.d()] = ABOVE_WORD | u64::from(word);
        }
        self.record_fp(insn);
    }

    /// `fcmpu` and, if `ordered`, `fcmpo`.
    pub(crate) fn compare_fp(&mut self, insn: Insn, ordered: bool) {
        let (a, b) = (self.fpr[insn.a()], self.fpr[insn.b()]);
        // As integers, the magnitudes are in the numbers' order.
        let key = |bits: u64| {
            let magnitude = (bits & !SIGN) as i64;
            if is_negative(bits) {
                -magnitude
            } else {
                magnitude
            }
        };
        let relation = if is_nan(a) || is_nan(b) {
            0b0001
        } else {
            match key(a).cmp(&key(b)) {
                core::cmp::Ordering::Less => 0b1000,
                core::cmp::Ordering::Greater => 0b0100,
                core::cmp::Ordering::Equal => 0b0010,
            }
        };
        self.fpscr = self.fpscr & !FPCC | relation << FPRF_SHIFT;
        self.set_cr_field(insn.crf_d(), relation);
        if is_signaling(a) || is_signaling(b) {
            let compare = ordered && self.fpscr & VE == 0;
            self.raise(VXSNAN | if compare { VXVC } else { 0 });
        } else if ordered && relation == 0b0001 {
            self.raise(VXVC);
        }
    }

    /// `fsel`: frC if frA is 0 or more, or else frB.
    pub(crate) fn select(&mut self, insn: Insn) {
        let a = self.fpr[insn.a()];
        let from = if is_nan(a) || is_negative(a) && !is_zero(a) {
            insn.b()
        } else {
            insn.c()
        };
        self.fpr[insn.d()] = self.fpr[from];
        self.record_fp(insn);
    }

    /// `mffs`.
    pub(crate) fn move_from_fpscr(&mut self, insn: Insn) {
        self.fpr[insn.d()] = ABOVE_WORD | u64::from(self.fpscr);
        self.record_fp(insn);
    }

    /// `mtfsf`, `mtfsfi`, `mtfsb0`: `value` for the bits of `mask`. FX comes
    /// from there too, or stays.
    pub(crate) fn move_to_fpscr(&mut self, insn: Insn, mask: u32, value: u32) {
        self.fpscr = self.fpscr & !mask | value & mask;
        self.summarize();
        self.record_fp(insn);
    }

    /// `mtfsb1`, which does set FX with an exception.
    pub(crate) fn set_fpscr_bit(&mut self, insn: Insn) {
        let bit = 0x8000_0000 >> insn.d();
        if bit & EXCEPTIONS != 0 {
            self.raise(bit);
        } else {
            self.fpscr |= bit;
            self.summarize();
        }
        self.record_fp(insn);
    }

    /// `mcrfs`: a field of FPSCR into CR, its exceptions then being cleared.
    pub(crate) fn move_fpscr_to_cr(&mut self, insn: Insn) {
        let shift = 28 - 4 * insn.crf_s();
        self.set_cr_field(insn.crf_d(), self.fpscr >> shift & 0xF);
        self.fpscr &= !(EXCEPTIONS & 0xF << shift);
        self.summarize();
    }
}
