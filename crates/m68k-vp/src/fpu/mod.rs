//! The 68040's floating-point unit: registers, status, exceptions and the
//! state frames of FSAVE and FRESTORE. `x80.rs` does the arithmetic and
//! `exec.rs` the instructions.
//!
//! What the hardware leaves to software (the transcendentals, FMOVECR,
//! packed decimal) is done here at once, by `soft`. So
//! that division never shows: denormalized numbers just work, and an
//! overflow or underflow stores its result and traps only if enabled, as
//! after a pass through Motorola's support package (M68040UM 9.7).
//!
//! An enabled exception is held, with the frame a handler's FSAVE wants,
//! until the next floating-point instruction, which it interrupts before
//! that has done anything.

pub(crate) mod exec;
mod soft;
mod x80;

pub use x80::X80;

use crate::ir::FpKind;
use core::cmp::Ordering;
use x80::{Env, Num, Rounding, DZ, INEX2, OPERR, OVFL, SNAN, UNFL};

pub const VEC_BSUN: u8 = 48;
const VEC_INEX: u8 = 49;
const VEC_DZ: u8 = 50;
const VEC_UNFL: u8 = 51;
const VEC_OPERR: u8 = 52;
const VEC_OVFL: u8 = 53;
const VEC_SNAN: u8 = 54;
const VEC_UNSUPPORTED: u8 = 55;

/// FPSR condition codes.
const N: u32 = 1 << 27;
const Z: u32 = 1 << 26;
const I: u32 = 1 << 25;
const NAN: u32 = 1 << 24;
/// BSUN in the exception byte, with its accrued IOP.
const BSUN_IOP: u32 = 0x8080;

/// Bits that exist. The rest read as zero.
const FPCR_MASK: u32 = 0x0000_FFF0;
const FPSR_MASK: u32 = 0x0FFF_FFF8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameKind {
    Idle,
    /// 26 words: what the conversion unit found wrong with the operands.
    Short,
    /// 50 words: adds the normalization unit's result.
    Busy,
}

/// The exceptional state FSAVE writes and FRESTORE reads. `longs` is a busy
/// frame without its header; a short frame is the last part of one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Frame {
    kind: FrameKind,
    /// The exception it describes has yet to be taken.
    pending: bool,
    longs: [u32; Frame::LONGS],
}

/// Field offsets in a busy frame, header included (M68040UM figure 9-9).
mod at {
    pub const CU_SAVEPC: usize = 0x08;
    pub const WBTEMP: usize = 0x18;
    pub const FPSR_SHADOW: usize = 0x24;
    pub const FPIARCU: usize = 0x28;
    pub const CMDREG3B: usize = 0x34;
    pub const NMNEXC: usize = 0x38;
    /// Overflow in bit 6. Frames saved by a real 68040 have it set beside E3
    /// (m68k-rs PR #328).
    pub const NMCEXC: usize = 0x39;
    /// Source tag; WBTEMP's guard and round bits.
    pub const STAG: usize = 0x3C;
    /// WBTEMP's sticky bit.
    pub const STICKY: usize = 0x3D;
    pub const CMDREG1B: usize = 0x40;
    pub const DTAG: usize = 0x44;
    /// Bit 15 of WBTEMP's exponent.
    pub const WBTE15: usize = 0x45;
    pub const FLAGS: usize = 0x48;
    pub const FPTEMP: usize = 0x4C;
    pub const ETEMP: usize = 0x58;
}

/// Bits of `at::FLAGS`: which unit found the exception, and whether the
/// shadow FPSR carries some to report.
const E1: u8 = 4;
const E3: u8 = 2;
const SHADOWED: u8 = 1;
/// Exponent bit 15 in a tag byte. It is inverted: set for the lower half.
const E15: u8 = 0x10;

impl Frame {
    const LONGS: usize = 24;
    const IDLE: Frame = Frame {
        kind: FrameKind::Idle,
        pending: false,
        longs: [0; Frame::LONGS],
    };

    fn long(&self, at: usize) -> u32 {
        self.longs[at / 4 - 1]
    }
    fn byte(&self, at: usize) -> u8 {
        self.long(at).to_be_bytes()[at % 4]
    }
    fn set_byte(&mut self, at: usize, v: u8) {
        let mut b = self.long(at).to_be_bytes();
        b[at % 4] = v;
        self.longs[at / 4 - 1] = u32::from_be_bytes(b);
    }
    fn set_extended(&mut self, at: usize, se: u16, mant: u64) {
        let i = at / 4 - 1;
        self.longs[i] = (se as u32) << 16;
        self.longs[i + 1] = (mant >> 32) as u32;
        self.longs[i + 2] = mant as u32;
    }

    /// An operand as a handler left it. An exponent below zero, which `e15`
    /// tells from one above the middle, is how a normalized denormal looks.
    fn operand(&self, at: usize, tag: usize) -> X80 {
        let i = at / 4 - 1;
        let se = (self.longs[i] >> 16) as u16;
        let mant = (self.longs[i + 1] as u64) << 32 | self.longs[i + 2] as u64;
        let exp = se & 0x7FFF;
        if self.byte(tag) & E15 == 0 || exp < 0x4000 {
            return X80 { se, mant };
        }
        X80 {
            se: se & 0x8000,
            mant: mant.checked_shr(0x8000 - exp as u32).unwrap_or(0),
        }
    }

    /// The first state long of a frame whose size byte is `size`.
    fn start(size: usize) -> usize {
        Frame::LONGS - size / 4
    }
}

/// A tag byte: the operand's class, and E15.
fn tag(v: X80) -> u8 {
    let class = if v.is_zero() {
        1
    } else if v.is_inf() {
        2
    } else if v.is_nan() {
        3
    } else if v.mant >> 63 == 0 {
        4 // denormalized or unnormalized
    } else {
        0
    };
    class << 5 | if v.exp() < 0x4000 { E15 } else { 0 }
}

/// The programmer's model, and what an exception leaves behind.
#[derive(Clone, Debug, PartialEq)]
pub struct Fpu {
    pub fp: [X80; 8],
    pub fpcr: u32,
    pub fpsr: u32,
    pub fpiar: u32,
    /// Untouched since reset or a null FRESTORE: FSAVE writes a null frame.
    pub null: bool,
    frame: Frame,
}

impl Default for Fpu {
    fn default() -> Self {
        Self::new()
    }
}

/// What the hardware does for an opmode, or `None` if it does not.
pub(crate) fn hardware(opmode: u16) -> Option<FpKind> {
    // The forms that round to single or double wherever the FPCR points
    // are the plain ones plus $40 or $44, but for FSQRT's.
    let base = match opmode {
        0x40 | 0x44 | 0x58 | 0x5A | 0x5C | 0x5E => opmode & 0x1B,
        0x41 | 0x45 => 0x04,
        0x60 | 0x62..=0x64 | 0x66..=0x68 | 0x6C => opmode & 0x2B,
        0x40.. => return None,
        plain => plain,
    };
    Some(match base {
        0x00 => FpKind::Move,
        0x04 => FpKind::Sqrt,
        0x18 => FpKind::Abs,
        0x1A => FpKind::Neg,
        0x20 => FpKind::Div,
        0x22 => FpKind::Add,
        0x23 => FpKind::Mul,
        0x24 => FpKind::SglDiv,
        0x27 => FpKind::SglMul,
        0x28 => FpKind::Sub,
        0x38 => FpKind::Cmp,
        0x3A => FpKind::Tst,
        _ => return None,
    })
}

/// Opmodes left to software (M68040UM table 9-10, and FLOG2).
pub(crate) fn software(opmode: u16) -> bool {
    matches!(
        opmode,
        0x01..=0x03
            | 0x06
            | 0x08..=0x0A
            | 0x0C..=0x12
            | 0x14..=0x16
            | 0x19
            | 0x1C..=0x1F
            | 0x21
            | 0x25
            | 0x26
            | 0x30..=0x37
    )
}

impl Fpu {
    pub const fn new() -> Fpu {
        Fpu {
            fp: [X80::NAN; 8],
            fpcr: 0,
            fpsr: 0,
            fpiar: 0,
            null: true,
            frame: Frame::IDLE,
        }
    }

    fn env(&self) -> Env {
        Env {
            mode: match self.fpcr >> 4 & 3 {
                0 => Rounding::Nearest,
                1 => Rounding::Zero,
                2 => Rounding::Down,
                _ => Rounding::Up,
            },
            bits: match self.fpcr >> 6 & 3 {
                1 => 24,
                2 => 53,
                _ => 64,
            },
            wide: false,
            exc: 0,
            raw: None,
        }
    }

    /// Replace the exception byte and add to the accrued one.
    #[inline(always)]
    fn set_exceptions(&mut self, exc: u8) {
        self.fpsr &= !0xFF00;
        if exc == 0 {
            return;
        }
        let bit = |on: bool, n: u32| (on as u32) << n;
        self.fpsr |= (exc as u32) << 8
            // BSUN (bit 7) and INEX1 (bit 0) can come with a restored frame.
            | bit(exc & (0x80 | SNAN | OPERR) != 0, 7)
            | bit(exc & OVFL != 0, 6)
            | bit(exc & (UNFL | INEX2) == UNFL | INEX2, 5)
            | bit(exc & DZ != 0, 4)
            | bit(exc & (OVFL | INEX2 | 1) != 0, 3);
    }

    fn set_cc(&mut self, v: X80) {
        let class = if v.is_nan() {
            NAN
        } else if v.is_inf() {
            I
        } else if v.is_zero() {
            Z
        } else {
            0
        };
        self.fpsr = self.fpsr & !(N | Z | I | NAN) | class | if v.is_neg() { N } else { 0 };
    }

    /// Compute, and set FPSR. FCMP and FTST have no result.
    #[inline(always)]
    fn compute(&mut self, kind: FpKind, opmode: u16, src: X80, dst: X80, exc: u8) -> (Env, X80) {
        let mut e = self.env();
        e.exc = exc;
        if opmode & 0x40 != 0 {
            e.bits = if opmode & 4 != 0 { 53 } else { 24 };
        }
        let (s, d) = (src.canonical(), dst.canonical());
        let v = match kind {
            FpKind::Add => e.add(d, s),
            FpKind::Sub => e.sub(d, s),
            FpKind::Mul => e.mul(d, s),
            FpKind::Div => e.div(d, s),
            FpKind::Move => e.round(s),
            FpKind::Abs => e.round(s.abs()),
            FpKind::Neg => e.round(s.negated()),
            FpKind::Sqrt => e.sqrt(s),
            FpKind::SglDiv => {
                (e.bits, e.wide) = (24, true);
                e.div(d, s)
            }
            FpKind::SglMul => {
                (e.bits, e.wide) = (24, true);
                e.mul(d.single_significand(), s.single_significand())
            }
            FpKind::Tst => {
                e.check(s);
                s
            }
            FpKind::Cmp => {
                let cc = match e.compare(d, s) {
                    None => NAN,
                    Some(Ordering::Less) => N,
                    Some(Ordering::Greater) => 0,
                    // Equal infinities show their sign.
                    Some(Ordering::Equal) if d.is_inf() && d.is_neg() => Z | N,
                    Some(Ordering::Equal) => Z,
                };
                self.fpsr = self.fpsr & !(N | Z | I | NAN) | cc;
                self.set_exceptions(e.exc);
                return (e, dst);
            }
        };
        self.set_cc(v);
        self.set_exceptions(e.exc);
        (e, if kind == FpKind::Tst { dst } else { v })
    }

    /// The enabled exception of the highest priority among `exc`. An
    /// overflow counts as inexact too (M68040UM 9.7.7).
    #[inline(always)]
    fn vector(&self, exc: u32) -> Option<u8> {
        let on = (exc | (exc & OVFL as u32) >> 3) & self.fpcr >> 8 & 0x7F;
        if on == 0 {
            return None;
        }
        Some(match on as u8 {
            e if e & SNAN != 0 => VEC_SNAN,
            e if e & OPERR != 0 => VEC_OPERR,
            e if e & OVFL != 0 => VEC_OVFL,
            e if e & UNFL != 0 => VEC_UNFL,
            e if e & DZ != 0 => VEC_DZ,
            _ => VEC_INEX,
        })
    }

    /// A general instruction with a register destination. `src` is already
    /// extended, which raised `exc`.
    #[inline(always)]
    fn arithmetic(&mut self, kind: FpKind, cmd: u16, src: X80, exc: u8, pc: u32) {
        let n = (cmd >> 7 & 7) as usize;
        let before = self.fp[n];
        let (env, result) = self.compute(kind, cmd & 0x7F, src, before, exc);
        self.fpiar = pc;
        // The frame shows a signaling NaN from memory made quiet (M68040UM
        // 9.7.2.2). One in extended precision, or from a register, stays as
        // it was, as m68k-rs has it; the manual may mean those too.
        let src = match cmd >> 10 {
            0x11 | 0x15 if src.is_nan() => src.quiet(),
            _ => src,
        };
        match self.vector(self.fpsr >> 8) {
            None => self.fp[n] = result,
            Some(vector) => {
                if self.hold(vector, Some(kind), cmd, (src, before), env.raw, result, pc) {
                    self.fp[n] = result;
                }
            }
        }
    }

    /// An instruction the hardware leaves to software. `exc` is as for
    /// [`Fpu::arithmetic`].
    #[cold]
    fn software(&mut self, cmd: u16, src: X80, exc: u8, pc: u32) {
        let mut e = self.env();
        e.exc = exc;
        let n = (cmd >> 7 & 7) as usize;
        let outcome = soft::run(&mut e, cmd & 0x7F, self.fp[n].canonical(), src.canonical());
        if let Some(q) = outcome.quotient {
            self.fpsr = self.fpsr & !0x00FF_0000 | (q as u32) << 16;
        }
        // With one register for both, the sine wins.
        let cosine = outcome.cosine.map(|v| ((cmd & 7) as usize, v));
        self.finish(cmd, src, e.exc, outcome.value, cosine, pc);
    }

    /// FMOVECR.
    #[cold]
    fn constant(&mut self, cmd: u16, offset: u16, pc: u32) {
        let mut e = self.env();
        let v = soft::constant(&mut e, offset);
        self.finish(cmd, X80::zero(false), e.exc, v, None, pc);
    }

    fn finish(
        &mut self,
        cmd: u16,
        src: X80,
        exc: u8,
        result: X80,
        cosine: Option<(usize, X80)>,
        pc: u32,
    ) {
        let n = (cmd >> 7 & 7) as usize;
        self.set_cc(result);
        self.set_exceptions(exc);
        self.fpiar = pc;
        let store = match self.vector(self.fpsr >> 8) {
            None => true,
            Some(vector) => {
                // As in `arithmetic`.
                let src = match cmd >> 10 {
                    0x11 | 0x15 if src.is_nan() => src.quiet(),
                    _ => src,
                };
                self.hold(vector, None, cmd, (src, self.fp[n]), None, result, pc)
            }
        };
        if store {
            if let Some((c, v)) = cosine {
                self.fp[c] = v;
            }
            self.fp[n] = result;
        }
    }

    /// Hold an exception for the next instruction, with its frame (M68040UM
    /// table 9-16). An instruction left to software has no `kind`, and no
    /// `raw` result to show, only what it stored. Returns whether the result is stored all the same.
    #[cold]
    #[allow(clippy::too_many_arguments)]
    fn hold(
        &mut self,
        vector: u8,
        kind: Option<FpKind>,
        cmd: u16,
        (src, dst): (X80, X80),
        raw: Option<Num>,
        result: X80,
        pc: u32,
    ) -> bool {
        let operands = matches!(vector, VEC_SNAN | VEC_OPERR | VEC_DZ);
        let moves = matches!(
            kind,
            Some(FpKind::Move | FpKind::Abs | FpKind::Neg | FpKind::Cmp | FpKind::Tst)
        );
        let mut f = Frame::IDLE;
        f.pending = true;
        // FSQRT is latched with a different opmode, and CMDREG3B shuffles
        // the opmode's bits.
        let latched = if cmd & 0xA07F == 4 { cmd | 1 } else { cmd };
        f.longs[at::CMDREG1B / 4 - 1] = (latched as u32) << 16;
        f.longs[at::CMDREG3B / 4 - 1] =
            ((cmd & 0x03C3 | (cmd & 0x38) >> 1 | (cmd & 4) << 3) as u32) << 16;
        f.longs[at::FPIARCU / 4 - 1] = pc;
        f.set_extended(at::ETEMP, src.se, src.mant);
        f.set_byte(at::STAG, tag(src));
        f.set_extended(at::FPTEMP, dst.se, dst.mant);
        f.set_byte(at::DTAG, tag(dst));
        // The result before rounding, or if it overflowed only before
        // confining its exponent.
        let shown = raw.map(|n| {
            let (exp, mant, rest) = if vector == VEC_OVFL {
                let (exp, mant, _) = n.rounded(self.env().mode, self.precision(kind, cmd));
                // Guard and round go into the rounding; the sticky bit stays.
                (exp, mant, n.rest & (u64::MAX >> 2))
            } else {
                (n.exp, n.mant, n.rest)
            };
            let se = (n.neg as u16) << 15 | exp as u16 & 0x7FFF;
            (se, mant, rest, if exp < 0x4000 { E15 } else { 0 })
        });
        if operands || moves {
            f.kind = FrameKind::Short;
            f.set_byte(at::FLAGS, E1);
            if let (false, Some((se, mant, _, e15))) = (operands, shown) {
                f.set_extended(at::FPTEMP, se, mant);
                f.set_byte(at::DTAG, e15);
            }
        } else {
            f.kind = FrameKind::Busy;
            f.set_byte(at::FLAGS, E3);
            if vector == VEC_OVFL && kind.is_some() {
                f.set_byte(at::NMCEXC, 0x40);
            }
            let e15 = tag(result) & E15;
            let (se, mant, rest, e15) = shown.unwrap_or((result.se, result.mant, 0, e15));
            f.set_extended(at::WBTEMP, se, mant);
            f.set_byte(at::WBTE15, e15);
            f.set_byte(at::STAG, tag(src) | (rest >> 62) as u8);
            f.set_byte(at::STICKY, ((rest << 2 != 0) as u8) << 7);
            f.longs[at::FPSR_SHADOW / 4 - 1] = self.fpsr;
        }
        self.frame = f;
        !operands
    }

    /// Significand bits `cmd` rounds to.
    fn precision(&self, kind: Option<FpKind>, cmd: u16) -> u32 {
        match (kind, cmd & 0x44) {
            (Some(FpKind::SglDiv | FpKind::SglMul), _) | (_, 0x40) => 24,
            (_, 0x44) => 53,
            _ => self.env().bits,
        }
    }

    /// What the next instruction that reports exceptions has to take first.
    fn pending(&self) -> Option<u8> {
        let f = &self.frame;
        let flags = f.byte(at::FLAGS);
        if !f.pending || flags & (E1 | E3) == 0 {
            return None;
        }
        let mut exc = self.fpsr >> 8 & 0xFF;
        let mut unsupported = false;
        if f.kind == FrameKind::Busy {
            if flags & E3 != 0 {
                exc |= f.long(at::FPSR_SHADOW) >> 8 & 0xFF;
            }
            // Overflow and underflow, of either unit.
            let nmc = f.byte(at::NMCEXC);
            exc |= ((nmc & 3 | nmc >> 5 & 3) as u32) << 3;
            unsupported = nmc & 0x10 != 0 || f.byte(at::NMNEXC) & 2 != 0;
        }
        self.vector(exc).or(unsupported.then_some(VEC_UNSUPPORTED))
    }

    /// The frame FSAVE writes now, header first, and its length in longs.
    pub fn state_frame(&self) -> ([u32; 1 + Frame::LONGS], usize) {
        let mut out = [0; 1 + Frame::LONGS];
        let size = match self.frame.kind {
            FrameKind::Idle if self.null => return (out, 1),
            FrameKind::Idle => 0,
            FrameKind::Short => 0x30,
            FrameKind::Busy => 0x60,
        };
        out[0] = 0x4100_0000 | (size as u32) << 16;
        let state = &self.frame.longs[Frame::start(size)..];
        out[1..=state.len()].copy_from_slice(state);
        (out, 1 + state.len())
    }

    /// State longs that follow a frame's header; `None` if it is not one of
    /// a 68040's.
    pub fn frame_size(header: u32) -> Option<usize> {
        match (header >> 24, header >> 16 & 0xFF) {
            (0, _) => Some(0),
            (0x40 | 0x41, size @ (0 | 0x28 | 0x30 | 0x60)) => Some(size as usize / 4),
            _ => None,
        }
    }

    /// FRESTORE, with the header already checked by [`Fpu::frame_size`].
    pub fn restore_frame(&mut self, header: u32, state: &[u32]) {
        if header >> 24 == 0 {
            *self = Fpu::new();
            return;
        }
        self.null = false;
        self.frame = Frame::IDLE;
        if state.is_empty() {
            return;
        }
        let mut f = Frame::IDLE;
        f.longs[Frame::LONGS - state.len()..].copy_from_slice(state);
        let busy = state.len() == Frame::LONGS;
        f.kind = if busy {
            FrameKind::Busy
        } else {
            FrameKind::Short
        };
        f.pending = f.byte(at::FLAGS) & (E1 | E3) != 0;
        if busy && f.byte(at::CU_SAVEPC) == 0xFE {
            self.resume(&f);
        } else if f.pending || !busy {
            self.frame = f;
        }
    }

    /// A handler repaired the operands and wants the instruction run again
    /// from the frame.
    fn resume(&mut self, f: &Frame) {
        let cmd = (f.long(at::CMDREG1B) >> 16) as u16;
        let cmd = if cmd & 0x7F == 5 { cmd & !1 } else { cmd };
        let Some(kind) = hardware(cmd & 0x7F) else {
            return;
        };
        if cmd & 0xA000 != 0 {
            return;
        }
        let n = (cmd >> 7 & 7) as usize;
        let src = f.operand(at::ETEMP, at::STAG);
        let dst = if cmd & 0x30 == 0x20 || kind == FpKind::Cmp {
            f.operand(at::FPTEMP, at::DTAG)
        } else {
            self.fp[n]
        };
        let exc = if f.byte(at::FLAGS) & SHADOWED != 0 {
            (f.long(at::FPSR_SHADOW) >> 8) as u8
        } else {
            0
        };
        let (env, result) = self.compute(kind, cmd & 0x7F, src, dst, exc);
        let store = match self.vector(self.fpsr >> 8) {
            None => true,
            Some(vector) => {
                let pc = f.long(at::FPIARCU);
                self.hold(vector, Some(kind), cmd, (src, dst), env.raw, result, pc)
            }
        };
        if store && !matches!(kind, FpKind::Cmp | FpKind::Tst) {
            self.fp[n] = result;
        }
    }

    /// Evaluate a conditional predicate. The upper sixteen also complain
    /// about NaNs; `None` is that complaint, enabled.
    fn condition(&mut self, cond: u8) -> Option<bool> {
        let nan = self.fpsr & NAN != 0;
        if cond & 0x10 != 0 && nan {
            self.fpsr |= BSUN_IOP;
            if self.fpcr & 0x8000 != 0 {
                return None;
            }
        }
        let (n, z) = (self.fpsr & N != 0, self.fpsr & Z != 0);
        // Software can set any mixture of the bits, so these are the
        // manual's equations and not simplified.
        Some(match cond & 15 {
            0 => false,
            1 => z,
            2 => !(nan | z | n),
            3 => z | !(nan | n),
            4 => n & !(nan | z),
            5 => z | n & !nan,
            6 => !(nan | z),
            7 => !nan,
            8 => nan,
            9 => nan | z,
            10 => nan | !(n | z),
            11 => nan | z | !n,
            12 => nan | n & !z,
            13 => nan | z | n,
            14 => !z,
            _ => true,
        })
    }
}
