//! An assembler for aarch64, with the instructions that the JITs use. Register 31 is the zero register, or the stack
//! pointer where the instruction has that instead.
//!
//! It cannot fail in the middle: a word that does not fit, or a distance or number that an instruction has no room for, is
//! noted, and [`Asm::fits`] says so at the end.

/// Whether this processor has all that is used here.
pub fn usable() -> bool {
    true
}

pub type R = u32;
pub const ZR: R = 31;
pub const SP: R = 31;

/// Conditions, as the instructions number them. An opposite is one bit away.
pub mod cond {
    pub const EQ: u32 = 0;
    pub const NE: u32 = 1;
    pub const CS: u32 = 2;
    pub const CC: u32 = 3;
    pub const MI: u32 = 4;
    pub const PL: u32 = 5;
    pub const VS: u32 = 6;
    pub const VC: u32 = 7;
    pub const HI: u32 = 8;
    pub const LS: u32 = 9;
    pub const GE: u32 = 10;
    pub const LT: u32 = 11;
    pub const GT: u32 = 12;
    pub const LE: u32 = 13;
}

/// Two registers in and one out, the second shifted left by `sh`.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Rrr {
    Add = 0x0B00_0000,
    Adds = 0x2B00_0000,
    Sub = 0x4B00_0000,
    Subs = 0x6B00_0000,
    And = 0x0A00_0000,
    Ands = 0x6A00_0000,
    Bic = 0x0A20_0000,
    Orr = 0x2A00_0000,
    Orn = 0x2A20_0000,
    Eor = 0x4A00_0000,
}

/// With no shift: by a register, or a division.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Rr {
    Lsl = 0x1AC0_2000,
    Lsr = 0x1AC0_2400,
    Asr = 0x1AC0_2800,
    Ror = 0x1AC0_2C00,
    Udiv = 0x1AC0_0800,
    Sdiv = 0x1AC0_0C00,
    /// `n + m + C`, and the flags.
    Adcs = 0x3A00_0000,
    /// `n - m - 1 + C`, and the flags.
    Sbcs = 0x7A00_0000,
}

/// Loads and stores of a size, zero-extended.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Width {
    B = 0,
    H = 1,
    W = 2,
    X = 3,
}

/// In 64 bits.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Float {
    Add = 0x1E60_2800,
    Sub = 0x1E60_3800,
    Mul = 0x1E60_0800,
    Div = 0x1E60_1800,
}

pub struct Asm<'a> {
    words: &'a mut [u32],
    n: usize,
    failed: bool,
}

const X64: u32 = 1 << 31;

impl<'a> Asm<'a> {
    /// Write into `words` from `n` on.
    pub fn new(words: &'a mut [u32], n: usize) -> Self {
        Asm {
            words,
            n,
            failed: false,
        }
    }
    pub fn at(&self) -> usize {
        self.n
    }
    /// Everything so far could be written.
    pub fn fits(&self) -> bool {
        !self.failed
    }
    /// Whether the flags that an op has set may be gone. Here only what is meant to changes them.
    pub fn lost(&self) -> bool {
        false
    }
    pub fn rewind(&mut self, to: usize) {
        self.n = to;
    }
    pub fn emit(&mut self, word: u32) {
        match self.words.get_mut(self.n) {
            Some(w) => *w = word,
            None => self.failed = true,
        }
        self.n += 1;
    }
    /// It is not to be used.
    pub fn fail(&mut self) {
        self.failed = true;
    }
    fn check(&mut self, ok: bool) {
        self.failed |= !ok;
    }

    // Data processing. The names with an `x` are of 64 bits.

    pub fn movi(&mut self, d: R, v: u32) {
        if v >> 16 == 0xFFFF {
            self.emit(0x1280_0000 | (!v & 0xFFFF) << 5 | d); // movn
        } else if v & 0xFFFF == 0 && v != 0 {
            self.emit(0x52A0_0000 | (v >> 16) << 5 | d);
        } else {
            self.emit(0x5280_0000 | (v & 0xFFFF) << 5 | d);
            if v >> 16 != 0 {
                self.emit(0x72A0_0000 | (v >> 16) << 5 | d);
            }
        }
    }
    /// Always two instructions.
    pub fn movi2(&mut self, d: R, v: u32) {
        self.emit(0x5280_0000 | (v & 0xFFFF) << 5 | d);
        self.emit(0x72A0_0000 | (v >> 16) << 5 | d);
    }
    pub fn mov(&mut self, d: R, s: R) {
        if d != s {
            self.emit(0x2A00_03E0 | s << 16 | d);
        }
    }
    pub fn movx(&mut self, d: R, s: R) {
        self.emit(0xAA00_03E0 | s << 16 | d);
    }
    pub fn rrr(&mut self, op: Rrr, d: R, n: R, m: R) {
        self.rrr_lsl(op, d, n, m, 0);
    }
    pub fn rrr_lsl(&mut self, op: Rrr, d: R, n: R, m: R, sh: u32) {
        self.check(sh < 32);
        self.emit(op as u32 | m << 16 | (sh & 31) << 10 | n << 5 | d);
    }
    pub fn addx_lsl(&mut self, d: R, n: R, m: R, sh: u32) {
        self.emit(X64 | Rrr::Add as u32 | m << 16 | (sh & 63) << 10 | n << 5 | d);
    }
    /// `d = n + m`, `m` being 32 bits wide.
    pub fn addx_uxtw(&mut self, d: R, n: R, m: R) {
        self.emit(0x8B20_4000 | m << 16 | n << 5 | d);
    }
    /// Compare all 64 bits.
    pub fn cmpx(&mut self, n: R, m: R) {
        self.emit(X64 | Rrr::Subs as u32 | m << 16 | n << 5 | ZR);
    }
    /// Compare `n` with the low half of `m`, sign-extended.
    pub fn cmpx_sxtw(&mut self, n: R, m: R) {
        self.emit(0xEB20_C000 | m << 16 | n << 5 | ZR);
    }
    pub fn rr(&mut self, op: Rr, d: R, n: R, m: R) {
        self.emit(op as u32 | m << 16 | n << 5 | d);
    }
    pub fn rrx(&mut self, op: Rr, d: R, n: R, m: R) {
        self.emit(X64 | op as u32 | m << 16 | n << 5 | d);
    }
    fn imm12(&mut self, op: u32, d: R, n: R, v: u32) {
        self.check(v < 4096);
        self.emit(op | (v & 4095) << 10 | n << 5 | d);
    }
    // For these four `n`, and `d` without flags, is the stack pointer if 31.
    pub fn addi(&mut self, d: R, n: R, v: u32) {
        self.imm12(0x1100_0000, d, n, v);
    }
    pub fn subi(&mut self, d: R, n: R, v: u32) {
        self.imm12(0x5100_0000, d, n, v);
    }
    pub fn addsi(&mut self, d: R, n: R, v: u32) {
        self.imm12(0x3100_0000, d, n, v);
    }
    pub fn subsi(&mut self, d: R, n: R, v: u32) {
        self.imm12(0x7100_0000, d, n, v);
    }
    pub fn addxi(&mut self, d: R, n: R, v: u32) {
        self.imm12(0x9100_0000, d, n, v);
    }
    /// `v` a multiple of 4096.
    pub fn addxi_high(&mut self, d: R, n: R, v: u32) {
        self.check(v & 4095 == 0);
        self.imm12(0x9140_0000, d, n, v >> 12);
    }
    /// And with the `count` lowest bits, moved up by `lsb`.
    pub fn and_bits(&mut self, d: R, n: R, lsb: u32, count: u32) {
        self.emit(0x1200_0000 | bits(lsb, count) | n << 5 | d);
    }
    pub fn tst_bits(&mut self, n: R, lsb: u32, count: u32) {
        self.emit(0x7200_0000 | bits(lsb, count) | n << 5 | ZR);
    }
    pub fn eor_bits(&mut self, d: R, n: R, lsb: u32, count: u32) {
        self.emit(0x5200_0000 | bits(lsb, count) | n << 5 | d);
    }
    pub fn orr_bits(&mut self, d: R, n: R, lsb: u32, count: u32) {
        self.emit(0x3200_0000 | bits(lsb, count) | n << 5 | d);
    }
    pub fn tst(&mut self, r: R) {
        self.rrr(Rrr::Ands, ZR, r, r);
    }
    /// All 64 bits.
    pub fn tstx(&mut self, r: R) {
        self.emit(X64 | Rrr::Ands as u32 | r << 16 | r << 5 | ZR);
    }
    pub fn lsl(&mut self, d: R, n: R, sh: u32) {
        self.emit(0x5300_0000 | ((32 - sh) % 32) << 16 | (31 - sh % 32) << 10 | n << 5 | d);
    }
    pub fn lsr(&mut self, d: R, n: R, sh: u32) {
        self.emit(0x5300_0000 | (sh % 32) << 16 | 31 << 10 | n << 5 | d);
    }
    pub fn asr(&mut self, d: R, n: R, sh: u32) {
        self.emit(0x1300_0000 | (sh % 32) << 16 | 31 << 10 | n << 5 | d);
    }
    pub fn ror(&mut self, d: R, n: R, sh: u32) {
        self.emit(0x1380_0000 | n << 16 | (sh % 32) << 10 | n << 5 | d);
    }
    pub fn lslx(&mut self, d: R, n: R, sh: u32) {
        self.emit(0xD340_0000 | ((64 - sh) % 64) << 16 | (63 - sh % 64) << 10 | n << 5 | d);
    }
    pub fn lsrx(&mut self, d: R, n: R, sh: u32) {
        self.emit(0xD340_0000 | (sh % 64) << 16 | 63 << 10 | n << 5 | d);
    }
    pub fn asrx(&mut self, d: R, n: R, sh: u32) {
        self.emit(0x9340_0000 | (sh % 64) << 16 | 63 << 10 | n << 5 | d);
    }
    /// `count` bits of `n` from `lsb` up, zero- or sign-extended.
    pub fn ubfx(&mut self, d: R, n: R, lsb: u32, count: u32) {
        self.check(lsb + count <= 32 && count != 0);
        self.emit(0x5300_0000 | lsb << 16 | (lsb + count - 1) << 10 | n << 5 | d);
    }
    pub fn sbfx(&mut self, d: R, n: R, lsb: u32, count: u32) {
        self.check(lsb + count <= 32 && count != 0);
        self.emit(0x1300_0000 | lsb << 16 | (lsb + count - 1) << 10 | n << 5 | d);
    }
    pub fn ubfxx(&mut self, d: R, n: R, lsb: u32, count: u32) {
        self.check(lsb + count <= 64 && count != 0);
        self.emit(0xD340_0000 | lsb << 16 | (lsb + count - 1) << 10 | n << 5 | d);
    }
    /// The `from` low bits of `n`, sign-extended to 64.
    pub fn sextx(&mut self, d: R, n: R, from: u32) {
        self.emit(0x9340_0000 | (from - 1) << 10 | n << 5 | d);
    }
    /// The `count` low bits of `n` over those of `d` from `lsb` up.
    pub fn bfi(&mut self, d: R, n: R, lsb: u32, count: u32) {
        self.check(lsb + count <= 32 && count != 0);
        self.emit(0x3300_0000 | ((32 - lsb) % 32) << 16 | (count - 1) << 10 | n << 5 | d);
    }
    pub fn rev(&mut self, d: R, n: R) {
        self.emit(0x5AC0_0800 | n << 5 | d);
    }
    /// In each half.
    pub fn rev16(&mut self, d: R, n: R) {
        self.emit(0x5AC0_0400 | n << 5 | d);
    }
    pub fn clz(&mut self, d: R, n: R) {
        self.emit(0x5AC0_1000 | n << 5 | d);
    }
    pub fn mul(&mut self, d: R, n: R, m: R) {
        self.emit(0x1B00_7C00 | m << 16 | n << 5 | d);
    }
    /// `d = a - n * m`
    pub fn msub(&mut self, d: R, n: R, m: R, a: R) {
        self.emit(0x1B00_8000 | m << 16 | a << 10 | n << 5 | d);
    }
    /// The whole product.
    pub fn mulx(&mut self, signed: bool, d: R, n: R, m: R) {
        self.emit(if signed { 0x9B20_7C00 } else { 0x9BA0_7C00 } | m << 16 | n << 5 | d);
    }
    pub fn csel(&mut self, d: R, n: R, m: R, cond: u32) {
        self.emit(0x1A80_0000 | m << 16 | cond << 12 | n << 5 | d);
    }
    pub fn cset(&mut self, d: R, cond: u32) {
        self.emit(0x1A9F_07E0 | (cond ^ 1) << 12 | d);
    }
    /// All ones, or 0.
    pub fn csetm(&mut self, d: R, cond: u32) {
        self.emit(0x5A9F_03E0 | (cond ^ 1) << 12 | d);
    }
    pub fn read_flags(&mut self, d: R) {
        self.emit(0xD53B_4200 | d);
    }
    pub fn write_flags(&mut self, s: R) {
        self.emit(0xD51B_4200 | s);
    }

    // Memory.

    pub fn load(&mut self, w: Width, t: R, base: R, at: u32) {
        self.memory(0x3940_0000, w, t, base, at);
    }
    pub fn store(&mut self, w: Width, t: R, base: R, at: u32) {
        self.memory(0x3900_0000, w, t, base, at);
    }
    fn memory(&mut self, op: u32, w: Width, t: R, base: R, at: u32) {
        let scale = w as u32;
        self.check(at.is_multiple_of(1 << scale) && at >> scale < 4096);
        self.emit(op | scale << 30 | (at >> scale & 4095) << 10 | base << 5 | t);
    }
    /// At `base` and a 32-bit `index`.
    pub fn load_at(&mut self, w: Width, t: R, base: R, index: R) {
        self.emit(0x3860_4800 | (w as u32) << 30 | index << 16 | base << 5 | t);
    }
    pub fn store_at(&mut self, w: Width, t: R, base: R, index: R) {
        self.emit(0x3820_4800 | (w as u32) << 30 | index << 16 | base << 5 | t);
    }
    /// Two of 32 bits.
    pub fn load_pair(&mut self, t: R, u: R, base: R, at: u32) {
        self.check(at.is_multiple_of(4) && at < 256);
        self.emit(0x2940_0000 | ((at / 4) & 63) << 15 | u << 10 | base << 5 | t);
    }
    pub fn store_pair(&mut self, t: R, u: R, base: R, at: u32) {
        self.check(at.is_multiple_of(4) && at < 256);
        self.emit(0x2900_0000 | ((at / 4) & 63) << 15 | u << 10 | base << 5 | t);
    }
    pub fn push_pairx(&mut self, t: R, u: R) {
        self.emit(0xA9BF_0000 | u << 10 | SP << 5 | t);
    }
    pub fn pop_pairx(&mut self, t: R, u: R) {
        self.emit(0xA8C1_0000 | u << 10 | SP << 5 | t);
    }

    // Floating point. Registers are of 64 bits, or of 32 where `single` or a name with an `s` says so.

    pub fn load_f(&mut self, t: R, base: R, at: u32) {
        self.check(at.is_multiple_of(8) && at < 1 << 15);
        self.emit(0xFD40_0000 | ((at / 8) & 4095) << 10 | base << 5 | t);
    }
    pub fn store_f(&mut self, t: R, base: R, at: u32) {
        self.check(at.is_multiple_of(8) && at < 1 << 15);
        self.emit(0xFD00_0000 | ((at / 8) & 4095) << 10 | base << 5 | t);
    }
    pub fn load_pair_f(&mut self, t: R, u: R, base: R, at: u32) {
        self.check(at.is_multiple_of(8) && at < 512);
        self.emit(0x6D40_0000 | ((at / 8) & 63) << 15 | u << 10 | base << 5 | t);
    }
    pub fn store_pair_f(&mut self, t: R, u: R, base: R, at: u32) {
        self.check(at.is_multiple_of(8) && at < 512);
        self.emit(0x6D00_0000 | ((at / 8) & 63) << 15 | u << 10 | base << 5 | t);
    }
    pub fn push_pair_f(&mut self, t: R, u: R) {
        self.emit(0x6DBF_0000 | u << 10 | SP << 5 | t);
    }
    pub fn pop_pair_f(&mut self, t: R, u: R) {
        self.emit(0x6CC1_0000 | u << 10 | SP << 5 | t);
    }
    /// At `base` and a 32-bit `index`.
    pub fn load_f_at(&mut self, single: bool, t: R, base: R, index: R) {
        self.emit(double(single, 0xBC60_4800, 1 << 30) | index << 16 | base << 5 | t);
    }
    pub fn store_f_at(&mut self, single: bool, t: R, base: R, index: R) {
        self.emit(double(single, 0xBC20_4800, 1 << 30) | index << 16 | base << 5 | t);
    }
    /// The bytes the other way round.
    pub fn rev_f(&mut self, single: bool, d: R, n: R) {
        self.emit(if single { 0x2E20_0800 } else { 0x0E20_0800 } | n << 5 | d);
    }
    pub fn mov_f(&mut self, d: R, n: R) {
        if d != n {
            self.emit(0x1E60_4000 | n << 5 | d);
        }
    }
    /// The bits of `n` into a general register.
    pub fn bits_of_f(&mut self, single: bool, d: R, n: R) {
        self.emit(if single { 0x1E26_0000 } else { 0x9E66_0000 } | n << 5 | d);
    }
    pub fn f_of_bits(&mut self, d: R, n: R) {
        self.emit(0x9E67_0000 | n << 5 | d);
    }
    pub fn to_double(&mut self, d: R, n: R) {
        self.emit(0x1E22_C000 | n << 5 | d);
    }
    pub fn to_single(&mut self, d: R, n: R) {
        self.emit(0x1E62_4000 | n << 5 | d);
    }
    pub fn arithmetic(&mut self, op: Float, d: R, n: R, m: R) {
        self.emit(op as u32 | m << 16 | n << 5 | d);
    }
    pub fn neg_f(&mut self, d: R, n: R) {
        self.emit(0x1E61_4000 | n << 5 | d);
    }
    pub fn abs_f(&mut self, d: R, n: R) {
        self.emit(0x1E60_C000 | n << 5 | d);
    }
    /// `d = n * m + a`, or `- a`, rounded once, and the result negated or not.
    #[allow(clippy::too_many_arguments)]
    pub fn fused(&mut self, single: bool, sub: bool, neg: bool, d: R, n: R, m: R, a: R) {
        // The host's names are for the sign of the product and that of the sum.
        let op = match (sub, neg) {
            (false, false) => 0x1F00_0000,
            (true, false) => 0x1F20_8000,
            (false, true) => 0x1F20_0000,
            (true, true) => 0x1F00_8000,
        };
        self.emit(double(single, op, 1 << 22) | m << 16 | a << 10 | n << 5 | d);
    }
    /// Less is MI then, greater GT, and VS is for a NaN.
    pub fn cmp_f(&mut self, n: R, m: R) {
        self.emit(0x1E60_2000 | m << 16 | n << 5);
    }
    pub fn cmp_f_zero(&mut self, single: bool, n: R) {
        self.emit(double(single, 0x1E20_2008, 1 << 22) | n << 5);
    }
    /// The integer of 64 bits that `n` is without its fraction, or the nearest there is.
    pub fn truncate(&mut self, d: R, n: R) {
        self.emit(0x9E78_0000 | n << 5 | d);
    }

    // Branches, to a word of the slice.

    pub fn b(&mut self, to: usize) {
        let d = self.distance(self.n, to, 26);
        self.emit(0x1400_0000 | d);
    }
    pub fn bl(&mut self, to: usize) {
        let d = self.distance(self.n, to, 26);
        self.emit(0x9400_0000 | d);
    }
    pub fn b_cond(&mut self, cond: u32, to: usize) {
        let d = self.distance(self.n, to, 19);
        self.emit(0x5400_0000 | d << 5 | cond);
    }
    /// If zero, or if not. Returns where the branch is, for `aim`.
    pub fn cbz(&mut self, r: R, to: usize) -> usize {
        let d = self.distance(self.n, to, 19);
        self.emit(0x3400_0000 | d << 5 | r);
        self.n - 1
    }
    pub fn cbnz(&mut self, r: R, to: usize) {
        let d = self.distance(self.n, to, 19);
        self.emit(0x3500_0000 | d << 5 | r);
    }
    /// If bit 31 is set.
    pub fn b_negative(&mut self, r: R, to: usize) {
        let d = self.distance(self.n, to, 14);
        self.emit(0x3700_0000 | 31 << 19 | d << 5 | r);
    }
    pub fn br(&mut self, r: R) {
        self.emit(0xD61F_0000 | r << 5);
    }
    pub fn blr(&mut self, r: R) {
        self.emit(0xD63F_0000 | r << 5);
    }
    /// Every access before it is done, for the other processors, before any after it.
    pub fn fence(&mut self) {
        self.emit(0xD503_3BBF);
    }
    pub fn ret(&mut self) {
        self.emit(0xD65F_03C0);
    }
    /// The conditional branch at `site`, emitted with any target, goes to `to`.
    pub fn aim(&mut self, site: usize, to: usize) {
        let d = self.distance(site, to, 19);
        if let Some(w) = self.words.get_mut(site) {
            *w = *w & !(0x7_FFFF << 5) | d << 5;
        }
    }
    /// The word at `site` becomes a branch to `to`.
    pub fn divert(&mut self, site: usize, to: usize) {
        let d = self.distance(site, to, 26);
        if let Some(w) = self.words.get_mut(site) {
            *w = 0x1400_0000 | d;
        }
    }
    fn distance(&mut self, from: usize, to: usize, width: u32) -> u32 {
        let d = to as i64 - from as i64;
        let half = 1i64 << (width - 1);
        self.check((-half..half).contains(&d));
        d as u32 & ((1 << width) - 1)
    }
}

/// `op`, with `bit` in it for 64 bits.
fn double(single: bool, op: u32, bit: u32) -> u32 {
    if single {
        op
    } else {
        op | bit
    }
}

/// The immediate of a 32-bit logical instruction: `count` ones from `lsb` up, fewer than 32.
fn bits(lsb: u32, count: u32) -> u32 {
    debug_assert!(count != 0 && count < 32 && lsb < 32);
    ((32 - lsb) % 32) << 16 | (count - 1) << 10
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Against the words that LLVM's assembler gives.
    #[test]
    fn encodings() {
        fn one(f: impl FnOnce(&mut Asm)) -> u32 {
            let mut w = [0; 2];
            let mut a = Asm::new(&mut w, 0);
            f(&mut a);
            assert!(a.fits() && a.at() == 1);
            w[0]
        }
        include!("a64_words.rs");
    }

    #[test]
    fn what_does_not_fit_is_noted() {
        let mut w = [0; 1];
        let mut a = Asm::new(&mut w, 0);
        a.ret();
        assert!(a.fits());
        a.ret();
        assert!(!a.fits());
        let mut w = [0; 4];
        let mut a = Asm::new(&mut w, 0);
        a.addi(0, 0, 4096);
        assert!(!a.fits());
        let mut a = Asm::new(&mut w, 0);
        a.b_negative(0, 1 << 13);
        assert!(!a.fits());
    }
}
