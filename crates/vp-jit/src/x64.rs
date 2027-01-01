//! An assembler for x86-64 that takes the same orders as [`crate::a64`]: three registers to an instruction, of 32, and all 31
//! of them. Those that are not in one of the host's registers are in memory, at RBP. [`HOME`] says which are where.
//!
//! RAX and RCX are the assembler's own, and are lost everywhere. Results are computed there unless they can be where they
//! belong, so a destination may be a source as well.
//!
//! Only what is in the baseline of x86-64, and LAHF, which its first few models lacked: [`usable`].
//!
//! Many instructions change the flags here that do not on aarch64. The ones that do not are `movi`, `mov`, `addi`, `subi`,
//! `add_scaled`, loads, stores, `cset`, `csel`, branches, and `bfi` of the low 8 or 16 bits; after all others
//! [`Asm::lost`] is true.

/// Whether this processor has all that is used here.
#[cfg(target_arch = "x86_64")]
pub fn usable() -> bool {
    use core::arch::x86_64::__cpuid;
    const MORE: u32 = 0x8000_0001;
    __cpuid(0x8000_0000).eax >= MORE && __cpuid(MORE).ecx & 1 != 0
}

pub type R = u32;
pub const ZR: R = 31;

/// A register of the host's.
pub type H = u8;
pub const RAX: H = 0;
pub const RCX: H = 1;
pub const RDX: H = 2;
pub const RBX: H = 3;
pub const RSP: H = 4;
pub const RBP: H = 5;
pub const RSI: H = 6;
pub const RDI: H = 7;

const NONE: H = 0xFF;

/// Where each register is: the busiest nine of the 68k's in Kickstart, Workbench and its programs
/// (`docs/jit-plan.md`), two that are kept across a call of the host's, and RDX, which a multiplication or division loses.
pub const HOME: [H; 32] = {
    let mut home = [NONE; 32];
    home[0] = RSI; // D0
    home[1] = 9; // D1
    home[8] = 8; // A0
    home[9] = 10; // A1
    home[10] = 15; // A2
    home[11] = 14; // A3
    home[13] = 13; // A5
    home[14] = 11; // A6
    home[15] = RDI; // A7
    home[25] = 12;
    home[27] = RBX;
    home[29] = RDX;
    home
};

/// RBP is this far into the registers' places, of 8 bytes each, so that all of them have a short distance.
pub const BIAS: i32 = 128;

/// Conditions, as the instructions number them. An opposite is one bit away. Carry is a borrow after a subtraction.
pub mod cond {
    pub const VS: u32 = 0;
    pub const VC: u32 = 1;
    pub const CS: u32 = 2;
    pub const CC: u32 = 3;
    pub const EQ: u32 = 4;
    pub const NE: u32 = 5;
    pub const LS: u32 = 6;
    pub const HI: u32 = 7;
    pub const MI: u32 = 8;
    pub const PL: u32 = 9;
    pub const LT: u32 = 12;
    pub const GE: u32 = 13;
    pub const LE: u32 = 14;
    pub const GT: u32 = 15;
}

/// Two registers in and one out. The flags are only good for equal, zero and negative, as the carry is the host's.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Rrr {
    Add,
    Adds,
    Sub,
    Subs,
    And,
    Ands,
    Bic,
    Orr,
    Orn,
    Eor,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Rr {
    Lsl,
    Lsr,
    Asr,
    Ror,
    /// Not by 0.
    Udiv,
    /// Not by 0. The one quotient that does not fit is the dividend, as on aarch64.
    Sdiv,
}

/// The host's arithmetic, by the number that its instructions have for it.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Alu {
    Add = 0,
    Or = 1,
    Adc = 2,
    Sbb = 3,
    And = 4,
    Sub = 5,
    Xor = 6,
    Cmp = 7,
}

/// Sizes of operands. Loads are zero-extended.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Width {
    B = 0,
    H = 1,
    W = 2,
    X = 3,
}

/// An operand that may be in memory.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum M {
    R(H),
    /// Base and distance.
    At(H, i32),
    /// Base, index, the shift of that, and distance.
    Ix(H, H, u8, i32),
    /// No base.
    Sc(H, u8, i32),
}

/// An XMM register.
pub type X = u8;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum Float {
    Add = 0x0F58,
    Mul = 0x0F59,
    Sub = 0x0F5C,
    Div = 0x0F5E,
}

/// The condition after [`Asm::cmp_f`] with a NaN.
pub const PARITY: u32 = 10;

fn scalar(single: bool) -> u8 {
    if single {
        0xF3
    } else {
        0xF2
    }
}

const SHL: u8 = 4;
const SHR: u8 = 5;
const SAR: u8 = 7;
const ROL: u8 = 0;
const ROR: u8 = 1;

/// Where each register is, [`ZR`] being nowhere.
pub type Places = [M; 72];

/// [`HOME`], and the others at RBP.
const PLACES: Places = {
    let mut places = [M::At(RBP, 0); 72];
    let mut r = 0;
    while r < 72 {
        places[r] = if r < 32 && HOME[r] != NONE {
            M::R(HOME[r])
        } else {
            M::At(RBP, 8 * r as i32 - BIAS)
        };
        r += 1;
    }
    places
};

pub struct Asm<'a> {
    bytes: &'a mut [u8],
    n: usize,
    failed: bool,
    lost: bool,
    places: &'static Places,
}

impl<'a> Asm<'a> {
    /// Write into `bytes` from `n` on.
    pub fn new(bytes: &'a mut [u8], n: usize) -> Self {
        Self::with(bytes, n, &PLACES)
    }
    /// With registers elsewhere than [`HOME`] has them. One that is in 4 bytes of memory is not to be the result of an order for 64 bits.
    pub fn with(bytes: &'a mut [u8], n: usize, places: &'static Places) -> Self {
        Asm {
            bytes,
            n,
            failed: false,
            lost: true,
            places,
        }
    }
    pub fn at(&self) -> usize {
        self.n
    }
    /// Everything so far could be written.
    pub fn fits(&self) -> bool {
        !self.failed
    }
    /// An instruction has changed the flags since [`Asm::keep`].
    pub fn lost(&self) -> bool {
        self.lost
    }
    /// The flags are as they should be.
    pub fn keep(&mut self) {
        self.lost = false;
    }
    pub fn rewind(&mut self, to: usize) {
        self.n = to;
        self.lost = true;
    }
    /// It is not to be used.
    pub fn fail(&mut self) {
        self.failed = true;
    }
    fn byte(&mut self, b: u8) {
        match self.bytes.get_mut(self.n) {
            Some(p) => *p = b,
            None => self.failed = true,
        }
        self.n += 1;
    }
    fn four(&mut self, v: u32) {
        v.to_le_bytes().into_iter().for_each(|b| self.byte(b));
    }

    // The host's instructions.

    /// One with a register or an opcode's extension `reg`, and `m`. `op` may have 0F before its last byte. For a `w`
    /// of B, `reg` is an 8-bit register if `of_reg`, and `m`'s is one always.
    fn ins(&mut self, w: Width, op: u16, reg: H, of_reg: bool, m: M) {
        if w == Width::H {
            self.byte(0x66);
        }
        self.coded(w == Width::X, w == Width::B, op, reg, of_reg, m);
    }
    fn coded(&mut self, wide: bool, low: bool, op: u16, reg: H, of_reg: bool, m: M) {
        let (b, x) = match m {
            M::R(r) => (r, 0),
            M::At(b, _) => (b, 0),
            M::Ix(b, x, ..) => (b, x),
            M::Sc(x, ..) => (0, x),
        };
        let rex = u8::from(wide) << 3 | (reg >> 3) << 2 | (x >> 3) << 1 | b >> 3;
        // Without a prefix 4 to 7 are AH to BH.
        let new = |r: H| (4..8).contains(&r);
        let needed = low && (of_reg && new(reg) || matches!(m, M::R(r) if new(r)));
        if rex != 0 || needed {
            self.byte(0x40 | rex);
        }
        if op > 0xFF {
            self.byte((op >> 8) as u8);
        }
        self.byte(op as u8);
        let reg = (reg & 7) << 3;
        let short = |b: H, d: i32| match d {
            0 if b & 7 != 5 => 0,
            -128..=127 => 0x40,
            _ => 0x80,
        };
        let (mode, d) = match m {
            M::R(r) => return self.byte(0xC0 | reg | r & 7),
            M::At(b, d) => {
                let mode = short(b, d);
                self.byte(mode | reg | b & 7);
                if b & 7 == 4 {
                    self.byte(0x24);
                }
                (mode, d)
            }
            M::Ix(b, x, sh, d) => {
                self.failed |= x == RSP;
                let mode = short(b, d);
                self.byte(mode | reg | 4);
                self.byte(sh << 6 | (x & 7) << 3 | b & 7);
                (mode, d)
            }
            M::Sc(x, sh, d) => {
                self.failed |= x == RSP;
                self.byte(reg | 4);
                self.byte(sh << 6 | (x & 7) << 3 | 5);
                (0x80, d)
            }
        };
        match mode {
            0 => {}
            0x40 => self.byte(d as u8),
            _ => self.four(d as u32),
        }
    }

    /// `reg` from `m`, zero-extended.
    pub fn load_m(&mut self, w: Width, reg: H, m: M) {
        match w {
            Width::B => self.coded(false, true, 0x0FB6, reg, false, m),
            Width::H => self.coded(false, false, 0x0FB7, reg, false, m),
            _ => match m {
                M::R(from) => self.store_m(w, from, M::R(reg)),
                m => self.ins(w, 0x8B, reg, false, m),
            },
        }
    }
    /// Sign-extended to 32 bits, or to 64 from any size.
    pub fn load_signed(&mut self, wide: bool, w: Width, reg: H, m: M) {
        match w {
            Width::B => self.coded(wide, true, 0x0FBE, reg, false, m),
            Width::H => self.coded(wide, false, 0x0FBF, reg, false, m),
            _ => self.coded(wide, false, 0x63, reg, false, m),
        }
    }
    /// The low `w` of `reg` to `m`, of which the rest stays if it is a register.
    pub fn store_m(&mut self, w: Width, reg: H, m: M) {
        self.ins(w, if w == Width::B { 0x88 } else { 0x89 }, reg, true, m);
    }
    /// A constant to memory.
    pub fn store_i(&mut self, w: Width, v: u32, m: M) {
        self.ins(w, if w == Width::B { 0xC6 } else { 0xC7 }, 0, false, m);
        match w {
            Width::B => self.byte(v as u8),
            Width::H => {
                self.byte(v as u8);
                self.byte((v >> 8) as u8);
            }
            _ => self.four(v),
        }
    }
    pub fn mov_h(&mut self, d: H, s: H) {
        if d != s {
            self.store_m(Width::W, s, M::R(d));
        }
    }
    pub fn mov_i(&mut self, d: H, v: u32) {
        if d > 7 {
            self.byte(0x41);
        }
        self.byte(0xB8 | d & 7);
        self.four(v);
    }
    pub fn lea(&mut self, wide: bool, d: H, m: M) {
        self.coded(wide, false, 0x8D, d, false, m);
    }
    /// `d = d op s`, and the flags of that size.
    pub fn alu_rm(&mut self, w: Width, op: Alu, d: H, s: M) {
        self.lost = true;
        let code = (op as u16) << 3 | if w == Width::B { 2 } else { 3 };
        self.ins(w, code, d, true, s);
    }
    pub fn alu_mr(&mut self, w: Width, op: Alu, d: M, s: H) {
        self.lost = true;
        let code = (op as u16) << 3 | if w == Width::B { 0 } else { 1 };
        self.ins(w, code, s, true, d);
    }
    /// Of the constant the bits of the size count. Not of 64 bits. Loses RAX if it is of 16 and long, as the instruction for that is
    /// slow to decode.
    pub fn alu_mi(&mut self, w: Width, op: Alu, d: M, v: u32) {
        self.lost = true;
        let short = match w {
            Width::B => true,
            Width::H => (v as i16 as i32) == i32::from(v as i8),
            _ => v as i32 == i32::from(v as i8),
        };
        if w == Width::B || short {
            let code = if w == Width::B { 0x80 } else { 0x83 };
            self.ins(w, code, op as u8, false, d);
            self.byte(v as u8);
        } else if w == Width::H {
            self.mov_i(RAX, v & 0xFFFF);
            self.alu_mr(w, op, d, RAX);
        } else {
            self.ins(w, 0x81, op as u8, false, d);
            self.four(v);
        }
    }
    pub fn test_h(&mut self, w: Width, a: H, b: H) {
        self.lost = true;
        self.ins(w, if w == Width::B { 0x84 } else { 0x85 }, a, true, M::R(b));
    }
    pub fn neg_h(&mut self, w: Width, d: H) {
        self.lost = true;
        self.ins(
            w,
            if w == Width::B { 0xF6 } else { 0xF7 },
            3,
            false,
            M::R(d),
        );
    }
    fn not_h(&mut self, d: H) {
        self.ins(Width::W, 0xF7, 2, false, M::R(d));
    }
    fn shift_i(&mut self, w: Width, kind: u8, d: H, by: u32) {
        if by != 0 {
            self.lost = true;
            self.ins(w, 0xC1, kind, false, M::R(d));
            self.byte(by as u8);
        }
    }
    pub fn shr_h(&mut self, d: H, by: u32) {
        self.shift_i(Width::W, SHR, d, by);
    }
    fn shift_cl(&mut self, w: Width, kind: u8, d: H) {
        self.lost = true;
        self.ins(w, 0xD3, kind, false, M::R(d));
    }
    pub fn bswap(&mut self, d: H) {
        if d > 7 {
            self.byte(0x41);
        }
        self.byte(0x0F);
        self.byte(0xC8 | d & 7);
    }
    /// All 64 bits.
    pub fn bswapx(&mut self, d: H) {
        self.byte(if d > 7 { 0x49 } else { 0x48 });
        self.byte(0x0F);
        self.byte(0xC8 | d & 7);
    }
    /// The two low bytes change places.
    pub fn swap16(&mut self, d: H) {
        self.shift_i(Width::H, ROL, d, 8);
    }
    /// Carry is the lowest bit of `m`.
    pub fn bit_to_carry(&mut self, m: M) {
        self.lost = true;
        self.ins(Width::W, 0x0FBA, 4, false, m);
        self.byte(0);
    }
    fn imul(&mut self, w: Width, d: H, s: M) {
        self.lost = true;
        self.ins(w, 0x0FAF, d, false, s);
    }
    pub fn cmov(&mut self, cond: u32, d: H, s: M) {
        self.ins(Width::W, 0x0F40 | cond as u16, d, false, s);
    }
    pub fn setcc(&mut self, cond: u32, d: H) {
        self.coded(false, true, 0x0F90 | cond as u16, 0, false, M::R(d));
    }
    /// Zero-extended.
    fn set_whole(&mut self, cond: u32, d: H) {
        self.setcc(cond, d);
        self.load_m(Width::B, d, M::R(d));
    }
    pub fn push(&mut self, r: H) {
        if r > 7 {
            self.byte(0x41);
        }
        self.byte(0x50 | r & 7);
    }
    pub fn pop(&mut self, r: H) {
        if r > 7 {
            self.byte(0x41);
        }
        self.byte(0x58 | r & 7);
    }
    /// 64 bits.
    pub fn addx_h(&mut self, d: H, s: M) {
        self.alu_rm(Width::X, Alu::Add, d, s);
    }
    pub fn call_m(&mut self, m: M) {
        self.ins(Width::W, 0xFF, 2, false, m);
    }
    pub fn jmp_m(&mut self, m: M) {
        self.ins(Width::W, 0xFF, 4, false, m);
    }

    // Floating point, in the XMM registers.

    fn sse(&mut self, prefix: u8, wide: bool, op: u16, x: X, m: M) {
        self.byte(prefix);
        self.coded(wide, false, op, x, false, m);
    }
    /// `x` from memory or another. The rest of the register is 0 or, from another, stays.
    pub fn load_f(&mut self, single: bool, x: X, m: M) {
        self.sse(scalar(single), false, 0x0F10, x, m);
    }
    pub fn store_f(&mut self, single: bool, x: X, m: M) {
        self.sse(scalar(single), false, 0x0F11, x, m);
    }
    /// All of the register.
    pub fn mov_f(&mut self, d: X, s: X) {
        self.coded(false, false, 0x0F28, d, false, M::R(s));
    }
    /// `d = d op s`.
    pub fn arithmetic(&mut self, single: bool, op: Float, d: X, s: M) {
        self.sse(scalar(single), false, op as u16, d, s);
    }
    /// The bits of `x` into a general register, zero-extended.
    pub fn bits_of_f(&mut self, single: bool, d: H, x: X) {
        self.sse(0x66, !single, 0x0F7E, x, M::R(d));
    }
    pub fn f_of_bits(&mut self, single: bool, x: X, s: H) {
        self.sse(0x66, !single, 0x0F6E, x, M::R(s));
    }
    pub fn to_double(&mut self, d: X, s: M) {
        self.sse(0xF3, false, 0x0F5A, d, s);
    }
    pub fn to_single(&mut self, d: X, s: M) {
        self.sse(0xF2, false, 0x0F5A, d, s);
    }
    /// Less is CS then, greater HI. For a NaN [`PARITY`] holds, and all but HI.
    pub fn cmp_f(&mut self, single: bool, x: X, m: M) {
        self.lost = true;
        if !single {
            self.byte(0x66);
        }
        self.coded(false, false, 0x0F2E, x, false, m);
    }
    /// The integer of 64 bits that `m` is without its fraction, or the lowest there is.
    pub fn truncate(&mut self, d: H, m: M) {
        self.sse(0xF2, true, 0x0F2C, d, m);
    }
    /// `d = d * m + a`, or `- a`, rounded once, and the result negated or not. Needs FMA3.
    #[allow(clippy::too_many_arguments)]
    pub fn fused(&mut self, single: bool, sub: bool, neg: bool, d: X, m: X, a: X) {
        // The host's names are for the sign of the product and that of the sum.
        let op = match (sub, neg) {
            (false, false) => 0xA9,
            (true, false) => 0xAB,
            (false, true) => 0xAF,
            (true, true) => 0xAD,
        };
        self.failed |= d > 7 || m > 15 || a > 7;
        self.byte(0xC4);
        self.byte(0xE2);
        self.byte(u8::from(!single) << 7 | (!m & 15) << 3 | 1);
        self.byte(op);
        self.byte(0xC0 | (d & 7) << 3 | a & 7);
    }

    // Registers and their places.

    /// Where `r` is, which is not [`ZR`].
    pub fn place(&mut self, r: R) -> M {
        self.failed |= r == ZR || r as usize >= self.places.len();
        self.places[r as usize % self.places.len()]
    }
    /// The host's register that `r` is in.
    pub fn home(&self, r: R) -> Option<H> {
        match self.places.get(r as usize) {
            Some(&M::R(h)) if r != ZR => Some(h),
            _ => None,
        }
    }
    /// `r` in a register: its own, or `spare`.
    pub fn fetch(&mut self, r: R, spare: H) -> H {
        if let Some(h) = self.home(r) {
            return h;
        }
        self.fetch_into(r, spare);
        spare
    }
    pub fn fetch_into(&mut self, r: R, to: H) {
        self.fetch_wide(Width::W, r, to);
    }
    fn fetch_wide(&mut self, w: Width, r: R, to: H) {
        if r == ZR {
            return self.mov_i(to, 0);
        }
        let m = self.place(r);
        if m != M::R(to) {
            self.load_m(w, to, m);
        }
    }
    /// `d` gets what is in `from`.
    pub fn settle(&mut self, d: R, from: H) {
        self.settle_wide(Width::W, d, from);
    }
    fn settle_wide(&mut self, w: Width, d: R, from: H) {
        let m = self.place(d);
        if m != M::R(from) {
            self.store_m(w, from, m);
        }
    }
    /// Where to compute `d`: its register, if that is not one of `sources`, or RAX.
    fn target(&self, d: R, sources: &[R]) -> H {
        match self.home(d) {
            Some(h) if !sources.contains(&d) => h,
            _ => RAX,
        }
    }
    /// `d = f(n)`, in place if it can be.
    fn change(&mut self, w: Width, d: R, n: R, f: impl FnOnce(&mut Self, H)) {
        let t = self.home(d).unwrap_or(RAX);
        self.fetch_wide(w, n, t);
        f(self, t);
        self.settle_wide(w, d, t);
    }

    // What the JITs ask of every host. The names with an `x` are of 64 bits.

    pub fn movi(&mut self, d: R, v: u32) {
        match self.place(d) {
            M::R(h) => self.mov_i(h, v),
            m => self.store_i(Width::W, v, m),
        }
    }
    /// At least as long as a branch.
    pub fn movi2(&mut self, d: R, v: u32) {
        self.movi(d, v);
    }
    pub fn mov(&mut self, d: R, s: R) {
        if d != s {
            let h = self.fetch(s, self.home(d).unwrap_or(RAX));
            self.settle(d, h);
        }
    }
    pub fn rrr(&mut self, op: Rrr, d: R, n: R, m: R) {
        self.rrr_lsl(op, d, n, m, 0);
    }
    pub fn rrr_lsl(&mut self, op: Rrr, d: R, n: R, m: R, sh: u32) {
        self.failed |= sh >= 32;
        let (alu, invert) = match op {
            Rrr::Add | Rrr::Adds => (Alu::Add, false),
            Rrr::Sub | Rrr::Subs => (Alu::Sub, false),
            Rrr::And | Rrr::Ands => (Alu::And, false),
            Rrr::Bic => (Alu::And, true),
            Rrr::Orr => (Alu::Or, false),
            Rrr::Orn => (Alu::Or, true),
            Rrr::Eor => (Alu::Xor, false),
        };
        let mut second = None;
        if sh != 0 || invert || m == ZR {
            self.fetch_into(m, RCX);
            self.shift_i(Width::W, SHL, RCX, sh);
            if invert {
                self.not_h(RCX);
            }
            second = Some(M::R(RCX));
        }
        let second = match second {
            Some(m) => m,
            None => self.place(m),
        };
        if d == ZR {
            self.fetch_into(n, RAX);
            return self.alu_rm(Width::W, alu, RAX, second);
        }
        if d == n {
            // Perhaps in memory, both of them.
            let to = self.place(d);
            let with = match second {
                M::R(h) => h,
                m => {
                    self.load_m(Width::W, RCX, m);
                    RCX
                }
            };
            return self.alu_mr(Width::W, alu, to, with);
        }
        let t = self.target(d, &[m]);
        self.fetch_into(n, t);
        self.alu_rm(Width::W, alu, t, second);
        self.settle(d, t);
    }
    /// `d = n + v`, of any size.
    pub fn addi(&mut self, d: R, n: R, v: u32) {
        if n == ZR {
            return self.movi(d, v);
        }
        if v == 0 {
            return self.mov(d, n);
        }
        let n = self.fetch(n, RAX);
        let t = self.home(d).unwrap_or(RAX);
        self.lea(false, t, M::At(n, v as i32));
        self.settle(d, t);
    }
    pub fn subi(&mut self, d: R, n: R, v: u32) {
        self.addi(d, n, v.wrapping_neg());
    }
    /// `d = n + m` in 64 bits, `m` being 32 wide. `n` is in one of the host's registers.
    pub fn addx_uxtw(&mut self, d: R, n: R, m: R) {
        let (n, m) = (self.fetch(n, RAX), self.fetch(m, RCX));
        let t = self.home(d).unwrap_or(RAX);
        self.lea(true, t, M::Ix(n, m, 0, 0));
        self.settle_wide(Width::X, d, t);
    }
    /// `d = n + (m << sh) + v`, `n` being perhaps [`ZR`].
    pub fn add_scaled(&mut self, d: R, n: R, m: H, sh: u8, v: u32) {
        let t = self.home(d).unwrap_or(RAX);
        if n == ZR {
            self.lea(false, t, M::Sc(m, sh, v as i32));
        } else {
            let n = self.fetch(n, RAX);
            self.lea(false, t, M::Ix(n, m, sh, v as i32));
        }
        self.settle(d, t);
    }
    /// And with the `count` lowest bits, moved up by `lsb`.
    pub fn and_bits(&mut self, d: R, n: R, lsb: u32, count: u32) {
        self.change(Width::W, d, n, |a, t| {
            a.alu_mi(Width::W, Alu::And, M::R(t), ones(count) << lsb)
        });
    }
    pub fn eor_bits(&mut self, d: R, n: R, lsb: u32, count: u32) {
        self.change(Width::W, d, n, |a, t| {
            a.alu_mi(Width::W, Alu::Xor, M::R(t), ones(count) << lsb)
        });
    }
    pub fn tst_bits(&mut self, n: R, lsb: u32, count: u32) {
        self.lost = true;
        let m = self.place(n);
        self.ins(Width::W, 0xF7, 0, false, m);
        self.four(ones(count) << lsb);
    }
    /// The number of zeros above the highest one.
    pub fn clz(&mut self, d: R, n: R) {
        let n = self.place(n);
        self.lost = true;
        self.ins(Width::W, 0x0FBD, RAX, false, n); // bsr
        self.mov_i(RCX, 63);
        self.cmov(cond::EQ, RAX, M::R(RCX));
        self.alu_mi(Width::W, Alu::Xor, M::R(RAX), 31);
        self.settle(d, RAX);
    }
    pub fn tst(&mut self, r: R) {
        match self.place(r) {
            M::R(h) => self.test_h(Width::W, h, h),
            m => self.alu_mi(Width::W, Alu::Cmp, m, 0),
        }
    }
    /// All 64 bits.
    pub fn tstx(&mut self, r: R) {
        self.fetch_wide(Width::X, r, RAX);
        self.test_h(Width::X, RAX, RAX);
    }
    fn shifted(&mut self, w: Width, kind: u8, d: R, n: R, sh: u32) {
        self.change(w, d, n, |a, t| a.shift_i(w, kind, t, sh));
    }
    pub fn lsl(&mut self, d: R, n: R, sh: u32) {
        self.shifted(Width::W, SHL, d, n, sh % 32);
    }
    pub fn lsr(&mut self, d: R, n: R, sh: u32) {
        self.shifted(Width::W, SHR, d, n, sh % 32);
    }
    pub fn asrx(&mut self, d: R, n: R, sh: u32) {
        self.shifted(Width::X, SAR, d, n, sh % 64);
    }
    pub fn asr(&mut self, d: R, n: R, sh: u32) {
        self.shifted(Width::W, SAR, d, n, sh % 32);
    }
    pub fn ror(&mut self, d: R, n: R, sh: u32) {
        self.shifted(Width::W, ROR, d, n, sh % 32);
    }
    pub fn lslx(&mut self, d: R, n: R, sh: u32) {
        self.shifted(Width::X, SHL, d, n, sh % 64);
    }
    pub fn lsrx(&mut self, d: R, n: R, sh: u32) {
        self.shifted(Width::X, SHR, d, n, sh % 64);
    }
    /// `count` bits of `n` from `lsb` up, zero- or sign-extended.
    pub fn ubfx(&mut self, d: R, n: R, lsb: u32, count: u32) {
        self.failed |= lsb + count > 32 || count == 0;
        let w = match (lsb, count) {
            (0, 8) => Width::B,
            (0, 16) => Width::H,
            (0, 32) => return self.mov(d, n),
            _ => {
                return self.change(Width::W, d, n, |a, t| {
                    a.shift_i(Width::W, SHR, t, lsb);
                    if lsb + count < 32 {
                        a.alu_mi(Width::W, Alu::And, M::R(t), ones(count));
                    }
                })
            }
        };
        let t = self.home(d).unwrap_or(RAX);
        let m = self.place(n);
        self.load_m(w, t, m);
        self.settle(d, t);
    }
    pub fn sbfx(&mut self, d: R, n: R, lsb: u32, count: u32) {
        self.failed |= lsb + count > 32 || count == 0;
        let w = match (lsb, count) {
            (0, 8) => Width::B,
            (0, 16) => Width::H,
            _ => {
                return self.change(Width::W, d, n, |a, t| {
                    a.shift_i(Width::W, SHL, t, 32 - lsb - count);
                    a.shift_i(Width::W, SAR, t, 32 - count);
                })
            }
        };
        let t = self.home(d).unwrap_or(RAX);
        let m = self.place(n);
        self.load_signed(false, w, t, m);
        self.settle(d, t);
    }
    /// Of 64 bits, for `lsb` 0 and up to 32 of them, or for one bit.
    pub fn ubfxx(&mut self, d: R, n: R, lsb: u32, count: u32) {
        if lsb == 0 && count <= 32 {
            return self.ubfx(d, n, 0, count);
        }
        self.failed |= lsb > 63 || count != 1;
        self.change(Width::X, d, n, |a, t| {
            a.shift_i(Width::X, SHR, t, lsb);
            a.alu_mi(Width::W, Alu::And, M::R(t), 1);
        });
    }
    /// The `from` low bits of `n`, which are 8, 16 or 32, sign-extended to 64.
    pub fn sextx(&mut self, d: R, n: R, from: u32) {
        let w = match from {
            8 => Width::B,
            16 => Width::H,
            _ => Width::W,
        };
        self.failed |= from != 8 && from != 16 && from != 32;
        let t = self.home(d).unwrap_or(RAX);
        let m = self.place(n);
        self.load_signed(true, w, t, m);
        self.settle_wide(Width::X, d, t);
    }
    /// The `count` low bits of `n` over those of `d` from `lsb` up.
    pub fn bfi(&mut self, d: R, n: R, lsb: u32, count: u32) {
        self.failed |= lsb + count > 32 || count == 0;
        let w = match (lsb, count) {
            (0, 8) => Width::B,
            (0, 16) => Width::H,
            (0, 32) => return self.mov(d, n),
            _ => {
                self.fetch_into(n, RCX);
                self.alu_mi(Width::W, Alu::And, M::R(RCX), ones(count));
                self.shift_i(Width::W, SHL, RCX, lsb);
                let to = self.place(d);
                self.alu_mi(Width::W, Alu::And, to, !(ones(count) << lsb));
                return self.alu_mr(Width::W, Alu::Or, to, RCX);
            }
        };
        let s = self.fetch(n, RCX);
        match self.place(d) {
            m @ M::R(_) => self.store_m(w, s, m),
            // Not a store of less than what is loaded next, which would have to wait for it.
            m => {
                self.load_m(Width::W, RAX, m);
                self.store_m(w, s, M::R(RAX));
                self.store_m(Width::W, RAX, m);
            }
        }
    }
    pub fn mul(&mut self, d: R, n: R, m: R) {
        let t = self.target(d, &[m]);
        self.fetch_into(n, t);
        let m = self.place(m);
        self.imul(Width::W, t, m);
        self.settle(d, t);
    }
    /// `d = a - n * m`
    pub fn msub(&mut self, d: R, n: R, m: R, a: R) {
        self.fetch_into(n, RCX);
        let m = self.place(m);
        self.imul(Width::W, RCX, m);
        self.fetch_into(a, RAX);
        self.alu_rm(Width::W, Alu::Sub, RAX, M::R(RCX));
        self.settle(d, RAX);
    }
    /// The whole product.
    pub fn mulx(&mut self, signed: bool, d: R, n: R, m: R) {
        for (r, to) in [(n, RAX), (m, RCX)] {
            let place = self.place(r);
            if signed {
                self.load_signed(true, Width::W, to, place);
            } else {
                self.load_m(Width::W, to, place);
            }
        }
        self.imul(Width::X, RAX, M::R(RCX));
        self.settle_wide(Width::X, d, RAX);
    }
    /// Compare all 64 bits.
    pub fn cmpx(&mut self, n: R, m: R) {
        self.fetch_wide(Width::X, n, RCX);
        let m = self.place(m);
        self.alu_rm(Width::X, Alu::Cmp, RCX, m);
    }
    /// Compare `n` with the low half of `m`, sign-extended.
    pub fn cmpx_sxtw(&mut self, n: R, m: R) {
        let (n, m) = (self.place(n), self.place(m));
        self.load_signed(true, Width::W, RCX, m);
        self.alu_rm(Width::X, Alu::Cmp, RCX, n);
    }
    /// A division loses RDX.
    pub fn rr(&mut self, op: Rr, d: R, n: R, m: R) {
        self.fetch_into(m, RCX);
        self.fetch_into(n, RAX);
        match op {
            Rr::Udiv => {
                self.mov_i(RDX, 0);
                self.divide(6);
            }
            Rr::Sdiv => {
                // By -1 it is a negation, as the host has an exception for the one that does not fit.
                self.alu_mi(Width::W, Alu::Cmp, M::R(RCX), u32::MAX);
                let by_more = self.at();
                self.b_cond(cond::NE, by_more);
                self.neg_h(Width::W, RAX);
                let done = self.at();
                self.b(done);
                self.aim(by_more, self.at());
                self.byte(0x99); // cdq
                self.divide(7);
                self.divert(done, self.at());
            }
            _ => self.shift_cl(Width::W, shift(op), RAX),
        }
        self.settle(d, RAX);
    }
    fn divide(&mut self, kind: u8) {
        self.lost = true;
        self.ins(Width::W, 0xF7, kind, false, M::R(RCX));
    }
    /// Shifts only.
    pub fn rrx(&mut self, op: Rr, d: R, n: R, m: R) {
        self.failed |= matches!(op, Rr::Udiv | Rr::Sdiv);
        self.fetch_into(m, RCX);
        self.fetch_wide(Width::X, n, RAX);
        self.shift_cl(Width::X, shift(op), RAX);
        self.settle_wide(Width::X, d, RAX);
    }
    pub fn csel(&mut self, d: R, n: R, m: R, cond: u32) {
        self.fetch_into(m, RAX);
        let n = if n == ZR {
            self.mov_i(RCX, 0);
            M::R(RCX)
        } else {
            self.place(n)
        };
        self.cmov(cond, RAX, n);
        self.settle(d, RAX);
    }
    pub fn cset(&mut self, d: R, cond: u32) {
        self.set_whole(cond, RAX);
        self.settle(d, RAX);
    }
    /// All ones, or 0.
    pub fn csetm(&mut self, d: R, cond: u32) {
        self.set_whole(cond, RAX);
        self.neg_h(Width::W, RAX);
        self.settle(d, RAX);
    }
    /// Overflow in bit 0, and the others as in the high half of AX: carry in bit 8, zero in 14, and the sign in 15. Those between are
    /// not specified, but for 1 to 7, which are clear.
    pub fn read_flags(&mut self, d: R) {
        self.setcc(cond::VS, RAX);
        self.byte(0x9F); // lahf
        self.settle(d, RAX);
    }
    pub fn write_flags(&mut self, s: R) {
        self.fetch_into(s, RAX);
        self.lost = true;
        self.byte(0x04); // add al, 7F
        self.byte(0x7F);
        self.byte(0x9E); // sahf
    }

    // Memory. The base is in a register of the host's.

    pub fn load(&mut self, w: Width, t: R, base: R, at: u32) {
        let base = self.fetch(base, RCX);
        let h = self.home(t).unwrap_or(RAX);
        self.load_m(w, h, M::At(base, at as i32));
        self.settle_wide(Width::X, t, h);
    }
    pub fn store(&mut self, w: Width, t: R, base: R, at: u32) {
        let base = self.fetch(base, RCX);
        let h = self.fetch(t, RAX);
        self.store_m(w, h, M::At(base, at as i32));
    }

    // Branches, to a byte of the slice. All have the longest distance.

    fn distance(&mut self, site: usize, to: usize) -> u32 {
        let d = to as i64 - site as i64;
        self.failed |= i32::try_from(d).is_err();
        d as u32
    }
    pub fn b(&mut self, to: usize) {
        let d = self.distance(self.n + 5, to);
        self.byte(0xE9);
        self.four(d);
    }
    pub fn bl(&mut self, to: usize) {
        let d = self.distance(self.n + 5, to);
        self.byte(0xE8);
        self.four(d);
    }
    pub fn b_cond(&mut self, cond: u32, to: usize) {
        let d = self.distance(self.n + 6, to);
        self.byte(0x0F);
        self.byte(0x80 | cond as u8);
        self.four(d);
    }
    /// If zero, or if not. Returns where the branch is, for `aim`.
    pub fn cbz(&mut self, r: R, to: usize) -> usize {
        self.tst(r);
        let site = self.n;
        self.b_cond(cond::EQ, to);
        site
    }
    pub fn cbnz(&mut self, r: R, to: usize) {
        self.tst(r);
        self.b_cond(cond::NE, to);
    }
    /// Every access before it is done, for the other processors, before any after it. The flags stay.
    pub fn fence(&mut self) {
        for b in [0x0F, 0xAE, 0xF0] {
            self.byte(b);
        }
    }
    pub fn ret(&mut self) {
        self.byte(0xC3);
    }
    fn patch(&mut self, at: usize, v: u32) {
        if let Some(p) = self.bytes.get_mut(at..at + 4) {
            p.copy_from_slice(&v.to_le_bytes());
        }
    }
    /// The conditional branch at `site`, emitted with any target, goes to `to`.
    pub fn aim(&mut self, site: usize, to: usize) {
        let d = self.distance(site + 6, to);
        self.patch(site + 2, d);
    }
    /// What is at `site`, which has at least five bytes, becomes a branch to `to`.
    pub fn divert(&mut self, site: usize, to: usize) {
        let d = self.distance(site + 5, to);
        if let Some(p) = self.bytes.get_mut(site) {
            *p = 0xE9;
        }
        self.patch(site + 1, d);
    }
}

fn shift(op: Rr) -> u8 {
    match op {
        Rr::Lsl => SHL,
        Rr::Lsr => SHR,
        Rr::Asr => SAR,
        _ => ROR,
    }
}

/// `count` ones, up to 32.
fn ones(count: u32) -> u32 {
    (u64::MAX >> (64 - count.clamp(1, 32))) as u32
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// Against the bytes that LLVM's assembler gives.
    #[test]
    fn encodings() {
        let mut wrong = Vec::new();
        let mut check = |f: fn(&mut Asm), bytes: &[u8], what: &'static str| {
            let mut b = [0; 64];
            let mut a = Asm::new(&mut b, 0);
            f(&mut a);
            assert!(a.fits());
            let n = a.at();
            if b[..n] != *bytes {
                wrong.push((what, b[..n].to_vec(), bytes.to_vec()));
            }
        };
        include!("x64_bytes.rs");
        assert!(wrong.is_empty(), "{wrong:02x?}");
    }

    #[test]
    fn branches_go_where_they_are_aimed() {
        let mut b = [0; 32];
        let mut a = Asm::new(&mut b, 0);
        let site = a.at();
        a.b_cond(cond::NE, site);
        a.movi2(17, 1);
        let to = a.at();
        a.aim(site, to);
        a.divert(site + 6, 0);
        assert!(a.fits());
        assert_eq!(
            b[..11],
            [0x0F, 0x85, 7, 0, 0, 0, 0xE9, 0xF5, 0xFF, 0xFF, 0xFF]
        );
    }

    #[test]
    fn what_does_not_fit_is_noted() {
        let mut b = [0; 4];
        let mut a = Asm::new(&mut b, 0);
        a.b(0);
        assert!(!a.fits());
    }
}
