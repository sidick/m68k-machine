//! Which instruction a word is.
//!
//! From Motorola's *PowerPC Microprocessor Family: The Programming
//! Environments for 32-Bit Microprocessors* (MPCFPE32B/AD, rev. 1, 1/97; "PEM"
//! in this crate), appendix A.2, "Instructions Sorted by Opcode". Every
//! user-mode instruction is here, and the supervisor ones a program might try
//! that are not about the MMU, so that a stop can name what the program ran
//! into; [`crate::Ppc`] does not execute those.
//!
//! Reserved fields are not looked at: the manual lets an implementation run
//! such an "invalid form" or refuse it (4.1.3.2.2), and `lwsync`, a `sync`
//! with a bit set that older processors ignore, must run.

/// An instruction word, with its fields by the manual's names (PEM 8.1.2).
/// Bit 0 is the most significant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Insn(pub u32);

impl Insn {
    /// The `len` bits from bit `start`.
    #[inline]
    fn field(self, start: u32, len: u32) -> u32 {
        (self.0 >> (32 - start - len)) & ((1 << len) - 1)
    }

    /// `rD`/`rS`, and `BO`, `crbD`: bits 6-10.
    #[inline]
    pub(crate) fn d(self) -> usize {
        self.field(6, 5) as usize
    }

    /// `rA`, and `BI`, `crbA`: bits 11-15.
    #[inline]
    pub(crate) fn a(self) -> usize {
        self.field(11, 5) as usize
    }

    /// `rB`, and `SH`, `crbB`: bits 16-20.
    #[inline]
    pub(crate) fn b(self) -> usize {
        self.field(16, 5) as usize
    }

    /// `frC`: bits 21-25.
    #[inline]
    pub(crate) fn c(self) -> usize {
        self.field(21, 5) as usize
    }

    /// `FM`: bits 7-14.
    #[inline]
    pub(crate) fn fm(self) -> u32 {
        self.field(7, 8)
    }

    /// `IMM`: bits 16-19.
    #[inline]
    pub(crate) fn imm(self) -> u32 {
        self.field(16, 4)
    }

    /// `MB`: bits 21-25.
    #[inline]
    pub(crate) fn mb(self) -> u32 {
        self.field(21, 5)
    }

    /// `ME`: bits 26-30.
    #[inline]
    pub(crate) fn me(self) -> u32 {
        self.field(26, 5)
    }

    /// `crfD`: bits 6-8.
    #[inline]
    pub(crate) fn crf_d(self) -> u32 {
        self.field(6, 3)
    }

    /// `crfS`: bits 11-13.
    #[inline]
    pub(crate) fn crf_s(self) -> u32 {
        self.field(11, 3)
    }

    /// `CRM`: bits 12-19.
    #[inline]
    pub(crate) fn crm(self) -> u32 {
        self.field(12, 8)
    }

    /// `SIMM`: the low half, sign-extended.
    #[inline]
    pub(crate) fn simm(self) -> u32 {
        self.0 as i16 as u32
    }

    /// `UIMM`: the low half.
    #[inline]
    pub(crate) fn uimm(self) -> u32 {
        self.0 & 0xFFFF
    }

    /// `Rc`: whether the instruction sets CR0 (or CR1) from its result.
    #[inline]
    pub(crate) fn rc(self) -> bool {
        self.0 & 1 != 0
    }

    /// `LK`: whether a branch sets LR. The same bit as `Rc`.
    #[inline]
    pub(crate) fn lk(self) -> bool {
        self.0 & 1 != 0
    }

    /// `AA`: whether a branch's displacement is an address.
    #[inline]
    pub(crate) fn aa(self) -> bool {
        self.0 & 2 != 0
    }

    /// `OE`: whether the instruction sets `XER[SO,OV]`.
    #[inline]
    pub(crate) fn oe(self) -> bool {
        self.0 & 0x400 != 0
    }

    /// `LI || 0b00`, sign-extended: an I-form branch's displacement.
    #[inline]
    pub(crate) fn li(self) -> u32 {
        (((self.0 & 0x03FF_FFFC) << 6) as i32 >> 6) as u32
    }

    /// `BD || 0b00`, sign-extended: a B-form branch's displacement.
    #[inline]
    pub(crate) fn bd(self) -> u32 {
        (self.0 & 0xFFFC) as i16 as u32
    }

    /// Whether it is one that `MSR[FP]` has to allow: arithmetic, and all that
    /// load or store an FPR.
    pub(crate) fn needs_float(self) -> bool {
        match self.0 >> 26 {
            48..=55 | 59 | 63 => true,
            // lfsx, lfsux, lfdx, lfdux, their stores, and stfiwx
            31 => matches!(
                self.field(21, 10),
                535 | 567 | 599 | 631 | 663 | 695 | 727 | 759 | 983
            ),
            _ => false,
        }
    }

    /// `spr`: its two halves are swapped in the instruction.
    #[inline]
    pub(crate) fn spr(self) -> u32 {
        self.field(16, 5) << 5 | self.field(11, 5)
    }
}

macro_rules! ops {
    ($($variant:ident $name:literal,)*) => {
        /// An instruction, by the manual's mnemonic without `o`, `.`, `l` and
        /// `a` where a bit of the instruction says them.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[allow(missing_docs)] // The mnemonics say it.
        pub enum Op {
            $($variant,)*
        }

        impl Op {
            /// The mnemonic, for messages.
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }
        }
    };
}

ops! {
    Twi "twi",
    Mulli "mulli",
    Subfic "subfic",
    Cmpli "cmpli",
    Cmpi "cmpi",
    Addic "addic",
    AddicDot "addic.",
    Addi "addi",
    Addis "addis",
    Bc "bc",
    Sc "sc",
    B "b",
    Rlwimi "rlwimi",
    Rlwinm "rlwinm",
    Rlwnm "rlwnm",
    Ori "ori",
    Oris "oris",
    Xori "xori",
    Xoris "xoris",
    AndiDot "andi.",
    AndisDot "andis.",
    Lwz "lwz",
    Lwzu "lwzu",
    Lbz "lbz",
    Lbzu "lbzu",
    Stw "stw",
    Stwu "stwu",
    Stb "stb",
    Stbu "stbu",
    Lhz "lhz",
    Lhzu "lhzu",
    Lha "lha",
    Lhau "lhau",
    Sth "sth",
    Sthu "sthu",
    Lmw "lmw",
    Stmw "stmw",
    Lfs "lfs",
    Lfsu "lfsu",
    Lfd "lfd",
    Lfdu "lfdu",
    Stfs "stfs",
    Stfsu "stfsu",
    Stfd "stfd",
    Stfdu "stfdu",
    Mcrf "mcrf",
    Bclr "bclr",
    Crnor "crnor",
    Rfi "rfi",
    Crandc "crandc",
    Isync "isync",
    Crxor "crxor",
    Crnand "crnand",
    Crand "crand",
    Creqv "creqv",
    Crorc "crorc",
    Cror "cror",
    Bcctr "bcctr",
    Subfc "subfc",
    Addc "addc",
    Mulhwu "mulhwu",
    Subf "subf",
    Mulhw "mulhw",
    Neg "neg",
    Subfe "subfe",
    Adde "adde",
    Subfze "subfze",
    Addze "addze",
    Subfme "subfme",
    Addme "addme",
    Mullw "mullw",
    Add "add",
    Divwu "divwu",
    Divw "divw",
    Cmp "cmp",
    Tw "tw",
    Mfcr "mfcr",
    Lwarx "lwarx",
    Lwzx "lwzx",
    Slw "slw",
    Cntlzw "cntlzw",
    Cmpl "cmpl",
    Dcbst "dcbst",
    Lwzux "lwzux",
    Andc "andc",
    Mfmsr "mfmsr",
    Dcbf "dcbf",
    Lbzx "lbzx",
    Lbzux "lbzux",
    Nor "nor",
    Mtcrf "mtcrf",
    Mtmsr "mtmsr",
    Stwcx "stwcx.",
    Stwx "stwx",
    Stwux "stwux",
    Stbx "stbx",
    Dcbtst "dcbtst",
    Stbux "stbux",
    Dcbt "dcbt",
    Lhzx "lhzx",
    Eqv "eqv",
    Eciwx "eciwx",
    Lhzux "lhzux",
    Xor "xor",
    Mfspr "mfspr",
    Lhax "lhax",
    Mftb "mftb",
    Lhaux "lhaux",
    Sthx "sthx",
    Orc "orc",
    Ecowx "ecowx",
    Sthux "sthux",
    Mtspr "mtspr",
    Dcbi "dcbi",
    Nand "nand",
    Mcrxr "mcrxr",
    Lswx "lswx",
    Lwbrx "lwbrx",
    Lfsx "lfsx",
    Srw "srw",
    Lfsux "lfsux",
    Lswi "lswi",
    Sync "sync",
    Lfdx "lfdx",
    Lfdux "lfdux",
    Stswx "stswx",
    Stwbrx "stwbrx",
    Stfsx "stfsx",
    Stfsux "stfsux",
    Stswi "stswi",
    Stfdx "stfdx",
    Dcba "dcba",
    Stfdux "stfdux",
    Lhbrx "lhbrx",
    Sraw "sraw",
    Srawi "srawi",
    Eieio "eieio",
    Sthbrx "sthbrx",
    Extsh "extsh",
    Extsb "extsb",
    Icbi "icbi",
    Stfiwx "stfiwx",
    Dcbz "dcbz",
    And "and",
    Or "or",
    Fdivs "fdivs",
    Fsubs "fsubs",
    Fadds "fadds",
    Fsqrts "fsqrts",
    Fres "fres",
    Fmuls "fmuls",
    Fmsubs "fmsubs",
    Fmadds "fmadds",
    Fnmsubs "fnmsubs",
    Fnmadds "fnmadds",
    Fdiv "fdiv",
    Fsub "fsub",
    Fadd "fadd",
    Fsqrt "fsqrt",
    Fsel "fsel",
    Fmul "fmul",
    Frsqrte "frsqrte",
    Fmsub "fmsub",
    Fmadd "fmadd",
    Fnmsub "fnmsub",
    Fnmadd "fnmadd",
    Fcmpu "fcmpu",
    Frsp "frsp",
    Fctiw "fctiw",
    Fctiwz "fctiwz",
    Fcmpo "fcmpo",
    Mtfsb1 "mtfsb1",
    Fneg "fneg",
    Mcrfs "mcrfs",
    Mtfsb0 "mtfsb0",
    Fmr "fmr",
    Mtfsfi "mtfsfi",
    Fnabs "fnabs",
    Fabs "fabs",
    Mffs "mffs",
    Mtfsf "mtfsf",
}

/// The instruction `insn` is, or `None` if the architecture has none there
/// (or one only of the MMU's or of 64-bit processors).
#[inline]
pub fn decode(insn: Insn) -> Option<Op> {
    Some(match insn.0 >> 26 {
        3 => Op::Twi,
        7 => Op::Mulli,
        8 => Op::Subfic,
        10 => Op::Cmpli,
        11 => Op::Cmpi,
        12 => Op::Addic,
        13 => Op::AddicDot,
        14 => Op::Addi,
        15 => Op::Addis,
        16 => Op::Bc,
        17 => Op::Sc,
        18 => Op::B,
        19 => match insn.field(21, 10) {
            0 => Op::Mcrf,
            16 => Op::Bclr,
            33 => Op::Crnor,
            50 => Op::Rfi,
            129 => Op::Crandc,
            150 => Op::Isync,
            193 => Op::Crxor,
            225 => Op::Crnand,
            257 => Op::Crand,
            289 => Op::Creqv,
            417 => Op::Crorc,
            449 => Op::Cror,
            528 => Op::Bcctr,
            _ => return None,
        },
        20 => Op::Rlwimi,
        21 => Op::Rlwinm,
        23 => Op::Rlwnm,
        24 => Op::Ori,
        25 => Op::Oris,
        26 => Op::Xori,
        27 => Op::Xoris,
        28 => Op::AndiDot,
        29 => Op::AndisDot,
        31 => return decode_31(insn),
        32 => Op::Lwz,
        33 => Op::Lwzu,
        34 => Op::Lbz,
        35 => Op::Lbzu,
        36 => Op::Stw,
        37 => Op::Stwu,
        38 => Op::Stb,
        39 => Op::Stbu,
        40 => Op::Lhz,
        41 => Op::Lhzu,
        42 => Op::Lha,
        43 => Op::Lhau,
        44 => Op::Sth,
        45 => Op::Sthu,
        46 => Op::Lmw,
        47 => Op::Stmw,
        48 => Op::Lfs,
        49 => Op::Lfsu,
        50 => Op::Lfd,
        51 => Op::Lfdu,
        52 => Op::Stfs,
        53 => Op::Stfsu,
        54 => Op::Stfd,
        55 => Op::Stfdu,
        59 => match insn.field(26, 5) {
            18 => Op::Fdivs,
            20 => Op::Fsubs,
            21 => Op::Fadds,
            22 => Op::Fsqrts,
            24 => Op::Fres,
            25 => Op::Fmuls,
            28 => Op::Fmsubs,
            29 => Op::Fmadds,
            30 => Op::Fnmsubs,
            31 => Op::Fnmadds,
            _ => return None,
        },
        // The arithmetic instructions have a third operand where the others
        // have the rest of a 10-bit extended opcode.
        63 => match insn.field(26, 5) {
            18 => Op::Fdiv,
            20 => Op::Fsub,
            21 => Op::Fadd,
            22 => Op::Fsqrt,
            23 => Op::Fsel,
            25 => Op::Fmul,
            26 => Op::Frsqrte,
            28 => Op::Fmsub,
            29 => Op::Fmadd,
            30 => Op::Fnmsub,
            31 => Op::Fnmadd,
            _ => match insn.field(21, 10) {
                0 => Op::Fcmpu,
                12 => Op::Frsp,
                14 => Op::Fctiw,
                15 => Op::Fctiwz,
                32 => Op::Fcmpo,
                38 => Op::Mtfsb1,
                40 => Op::Fneg,
                64 => Op::Mcrfs,
                70 => Op::Mtfsb0,
                72 => Op::Fmr,
                134 => Op::Mtfsfi,
                136 => Op::Fnabs,
                264 => Op::Fabs,
                583 => Op::Mffs,
                711 => Op::Mtfsf,
                _ => return None,
            },
        },
        _ => return None,
    })
}

/// Opcode 31, which has most of the integer instructions.
#[inline]
fn decode_31(insn: Insn) -> Option<Op> {
    // `n | n + 512` is an XO-form instruction, where that bit is OE.
    Some(match insn.field(21, 10) {
        0 => Op::Cmp,
        4 => Op::Tw,
        8 | 520 => Op::Subfc,
        10 | 522 => Op::Addc,
        11 => Op::Mulhwu,
        19 => Op::Mfcr,
        20 => Op::Lwarx,
        23 => Op::Lwzx,
        24 => Op::Slw,
        26 => Op::Cntlzw,
        28 => Op::And,
        32 => Op::Cmpl,
        40 | 552 => Op::Subf,
        54 => Op::Dcbst,
        55 => Op::Lwzux,
        60 => Op::Andc,
        75 => Op::Mulhw,
        83 => Op::Mfmsr,
        86 => Op::Dcbf,
        87 => Op::Lbzx,
        104 | 616 => Op::Neg,
        119 => Op::Lbzux,
        124 => Op::Nor,
        136 | 648 => Op::Subfe,
        138 | 650 => Op::Adde,
        144 => Op::Mtcrf,
        146 => Op::Mtmsr,
        // Only with its last bit set (PEM, stwcx.).
        150 if insn.rc() => Op::Stwcx,
        151 => Op::Stwx,
        183 => Op::Stwux,
        200 | 712 => Op::Subfze,
        202 | 714 => Op::Addze,
        215 => Op::Stbx,
        232 | 744 => Op::Subfme,
        234 | 746 => Op::Addme,
        235 | 747 => Op::Mullw,
        246 => Op::Dcbtst,
        247 => Op::Stbux,
        266 | 778 => Op::Add,
        278 => Op::Dcbt,
        279 => Op::Lhzx,
        284 => Op::Eqv,
        310 => Op::Eciwx,
        311 => Op::Lhzux,
        316 => Op::Xor,
        339 => Op::Mfspr,
        343 => Op::Lhax,
        371 => Op::Mftb,
        375 => Op::Lhaux,
        407 => Op::Sthx,
        412 => Op::Orc,
        438 => Op::Ecowx,
        439 => Op::Sthux,
        444 => Op::Or,
        459 | 971 => Op::Divwu,
        467 => Op::Mtspr,
        470 => Op::Dcbi,
        476 => Op::Nand,
        491 | 1003 => Op::Divw,
        512 => Op::Mcrxr,
        533 => Op::Lswx,
        534 => Op::Lwbrx,
        535 => Op::Lfsx,
        536 => Op::Srw,
        567 => Op::Lfsux,
        597 => Op::Lswi,
        598 => Op::Sync,
        599 => Op::Lfdx,
        631 => Op::Lfdux,
        661 => Op::Stswx,
        662 => Op::Stwbrx,
        663 => Op::Stfsx,
        695 => Op::Stfsux,
        725 => Op::Stswi,
        727 => Op::Stfdx,
        758 => Op::Dcba,
        759 => Op::Stfdux,
        790 => Op::Lhbrx,
        792 => Op::Sraw,
        824 => Op::Srawi,
        854 => Op::Eieio,
        918 => Op::Sthbrx,
        922 => Op::Extsh,
        954 => Op::Extsb,
        982 => Op::Icbi,
        983 => Op::Stfiwx,
        1014 => Op::Dcbz,
        _ => return None,
    })
}
