//! The IR: a flat run of fixed-width ops per basic block.
//!
//! Granularity is one op per 68k instruction, with two exceptions that use
//! the temporaries of docs/cpu-core-proposal.md §4.2: a memory-indirect
//! addressing mode becomes an [`Op::EaMem`] that leaves the final address
//! in a temporary, and a MOVE whose *destination* is memory-indirect first
//! loads its source into another (the source access must come first, and
//! its `(An)+` must be visible to the destination's address calculation).
//! `movem` is one op here, not one per register: the interpreter's tight
//! loop over a decoded list is the mitigation §4.2 asks for, and an
//! emitter can expand it when it lowers.
//!
//! Register slots: 0..8 = D0-D7, 8..16 = A0-A7, 16 always reads zero (the
//! suppressed base or index of a full-format EA), 24..28 temporaries.
//!
//! Flag-producing ops carry a wanted mask in CCR bit positions. The
//! decoder writes the full set the instruction defines and `passes.rs`
//! narrows it.

pub type Reg = u8;

pub const R_ZERO: Reg = 16;
pub const R_TMP_ADDR: Reg = 24;
pub const R_TMP_ADDR2: Reg = 25;
pub const R_TMP_VAL: Reg = 26;
/// Register-file slots. A power of two above every slot in use, so an
/// index masked with `REGS - 1` needs no bounds check.
pub const REGS: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Size {
    B,
    W,
    L,
}

impl Size {
    #[inline(always)]
    pub const fn bytes(self) -> u32 {
        1 << self as u32
    }
    #[inline(always)]
    pub const fn bits(self) -> u32 {
        8 << self as u32
    }
    #[inline(always)]
    pub const fn mask(self) -> u32 {
        u32::MAX >> self.shift()
    }
    /// Left shift that puts an operand of this size at the top of a u32.
    #[inline(always)]
    pub const fn shift(self) -> u32 {
        32 - self.bits()
    }
}

pub const F_C: u8 = 1 << 0;
pub const F_V: u8 = 1 << 1;
pub const F_Z: u8 = 1 << 2;
pub const F_N: u8 = 1 << 3;
pub const F_X: u8 = 1 << 4;
pub const F_NZVC: u8 = F_C | F_V | F_Z | F_N;
pub const F_ALL: u8 = F_NZVC | F_X;

/// An operand. PC-relative modes do not appear: the decoder folds the PC
/// in, giving `Abs`, or `Idx` with a zero base.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ea {
    Reg(Reg),
    Imm(u32),
    Ind(Reg),
    /// `(An)+` and `-(An)` with their step, so the byte-access-to-A7
    /// special case is settled at decode time.
    Post(Reg, u8),
    Pre(Reg, u8),
    Disp(Reg, i16),
    Abs(u32),
    /// `base + index * scale + disp`; `sc` is the scale shift in bits 0-1
    /// and "index is long" in bit 2.
    Idx {
        base: Reg,
        idx: Reg,
        sc: u8,
        disp: i32,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AluOp {
    Add,
    Sub,
    And,
    Or,
    Eor,
    /// Flags only.
    Cmp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    NegX,
    Not,
    Clr,
    Tst,
    Nbcd,
    Tas,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShKind {
    Arith,
    Logic,
    RotX,
    Rot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitOp {
    Tst,
    Chg,
    Clr,
    Set,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BfOp {
    Tst,
    ExtU,
    Chg,
    ExtS,
    Clr,
    Ffo,
    Set,
    Ins,
}

/// Two-operand forms sharing the "both registers or both `-(An)`" shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum XOp {
    AddX,
    SubX,
    Abcd,
    Sbcd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Nop,
    /// `tmp <- [base + bd + (pre-index)] + (post-index) + od`.
    EaMem {
        dst: Reg,
        base: Reg,
        idx: Reg,
        sc: u8,
        post: bool,
        bd: i32,
        od: i32,
    },
    /// Load a value into a temporary, no flags.
    LoadTmp {
        src: Ea,
        size: Size,
    },

    MovImm {
        dst: Reg,
        imm: u32,
        fl: u8,
    },
    /// Register source and data-register destination.
    MovRR {
        dst: Reg,
        src: Reg,
        size: Size,
        fl: u8,
    },
    /// Memory to data register.
    Load {
        dst: Reg,
        src: Ea,
        size: Size,
        fl: u8,
    },
    /// Register to memory.
    Store {
        src: Reg,
        dst: Ea,
        size: Size,
        fl: u8,
    },
    /// Memory or immediate to memory.
    MovMM {
        src: Ea,
        dst: Ea,
        size: Size,
        fl: u8,
    },
    MoveA {
        dst: Reg,
        src: Ea,
        size: Size,
    },
    Lea {
        dst: Reg,
        ea: Ea,
    },
    Pea {
        ea: Ea,
    },

    AluRR {
        op: AluOp,
        dst: Reg,
        src: Reg,
        size: Size,
        fl: u8,
    },
    AluRI {
        op: AluOp,
        dst: Reg,
        imm: u32,
        size: Size,
        fl: u8,
    },
    /// Memory source, data-register destination.
    AluRM {
        op: AluOp,
        dst: Reg,
        src: Ea,
        size: Size,
        fl: u8,
    },
    /// Register or immediate source, memory destination.
    AluM {
        op: AluOp,
        src: Ea,
        dst: Ea,
        size: Size,
        fl: u8,
    },
    /// ADDA/SUBA (no flags) and CMPA; the source is sign-extended.
    AluA {
        op: AluOp,
        dst: Reg,
        src: Ea,
        size: Size,
        fl: u8,
    },
    CmpM {
        ay: Ea,
        ax: Ea,
        size: Size,
        fl: u8,
    },
    X {
        op: XOp,
        src: Ea,
        dst: Ea,
        size: Size,
        fl: u8,
    },
    Un {
        op: UnOp,
        dst: Ea,
        size: Size,
        fl: u8,
    },
    /// Sign-extend: `from` B or W, writing `to` W or L.
    Ext {
        dst: Reg,
        from: Size,
        to: Size,
        fl: u8,
    },
    Swap {
        dst: Reg,
        fl: u8,
    },
    Exg {
        a: Reg,
        b: Reg,
    },
    MulW {
        signed: bool,
        dst: Reg,
        src: Ea,
        fl: u8,
    },
    DivW {
        signed: bool,
        dst: Reg,
        src: Ea,
        fl: u8,
    },
    /// `ext` is the instruction's own extension word.
    MulL {
        src: Ea,
        ext: u16,
        fl: u8,
    },
    DivL {
        src: Ea,
        ext: u16,
        fl: u8,
    },
    ShiftI {
        kind: ShKind,
        left: bool,
        dst: Reg,
        count: u8,
        size: Size,
        fl: u8,
    },
    ShiftR {
        kind: ShKind,
        left: bool,
        dst: Reg,
        count: Reg,
        size: Size,
        fl: u8,
    },
    /// Memory word, by one.
    ShiftM {
        kind: ShKind,
        left: bool,
        dst: Ea,
        fl: u8,
    },
    /// `num` is `Reg` or `Imm`. A register destination is 32 bits wide,
    /// memory is a byte.
    Bit {
        op: BitOp,
        dst: Ea,
        num: Ea,
        fl: u8,
    },
    Bf {
        op: BfOp,
        ea: Ea,
        ext: u16,
        fl: u8,
    },
    Scc {
        cond: u8,
        dst: Ea,
    },
    MovemStore {
        mask: u16,
        size: Size,
        ea: Ea,
    },
    MovemLoad {
        mask: u16,
        size: Size,
        ea: Ea,
    },
    Movep {
        reg: Reg,
        an: Reg,
        disp: i16,
        size: Size,
        to_mem: bool,
    },
    Move16 {
        src: Ea,
        dst: Ea,
    },
    Cas {
        size: Size,
        ea: Ea,
        dc: Reg,
        du: Reg,
        fl: u8,
    },
    /// Two of them at once, or neither: address, compare and update register
    /// of each.
    Cas2 {
        size: Size,
        an: [Reg; 2],
        dc: [Reg; 2],
        du: [Reg; 2],
        fl: u8,
    },
    /// CMP2/CHK2. Only Z and C are architecturally defined.
    Cmp2 {
        size: Size,
        ea: Ea,
        reg: Reg,
        trap: bool,
        fl: u8,
    },
    Chk {
        size: Size,
        src: Ea,
        reg: Reg,
    },
    Pack {
        src: Ea,
        dst: Ea,
        adj: u16,
    },
    Unpk {
        src: Ea,
        dst: Ea,
        adj: u16,
    },
    Link {
        reg: Reg,
        disp: i32,
    },
    Unlk {
        reg: Reg,
    },
    MoveFromCcr {
        dst: Ea,
    },
    MoveToCcr {
        src: Ea,
    },
    LogicCcr {
        op: AluOp,
        imm: u8,
    },

    // Everything below ends its block.
    Bcc {
        cond: u8,
        target: u32,
    },
    Bra {
        target: u32,
    },
    Dbcc {
        cond: u8,
        reg: Reg,
        target: u32,
    },
    Bsr {
        target: u32,
    },
    Jmp {
        ea: Ea,
    },
    Jsr {
        ea: Ea,
    },
    Rts,
    Rtd {
        disp: i16,
    },
    Rtr,
    Rte,
    /// TRAPcc and TRAPV.
    Trapcc {
        cond: u8,
    },
    Trap {
        n: u8,
    },
    Bkpt {
        n: u8,
    },
    Illegal,
    Aline,
    Fline,
    /// Privilege violation unless in supervisor state, ahead of the rest of
    /// a privileged instruction.
    Privileged,
    MoveFromSr {
        dst: Ea,
    },
    MoveToSr {
        src: Ea,
    },
    LogicSr {
        op: AluOp,
        imm: u16,
    },
    MoveUsp {
        an: Reg,
        to_usp: bool,
    },
    Movec {
        ext: u16,
        to_ctl: bool,
    },
    Reset,
    Stop {
        sr: u16,
    },
    /// CINV/CPUSH. `code`: the instruction cache is named, which is the
    /// point at which translated code is discarded. A data-cache push does
    /// not make new code visible on a 68040 either.
    CacheOp {
        code: bool,
    },
    /// PFLUSH: privileged. Every form empties the whole translation cache.
    Pflush,
    /// Search the tables for `an` in DFC's space; the result goes to MMUSR.
    Ptest {
        an: Reg,
        write: bool,
    },
    /// Move to DFC's space or from SFC's. `reg` counts A0-A7 as 8-15.
    Moves {
        size: Size,
        ea: Ea,
        reg: Reg,
        store: bool,
    },
    /// Implemented by the 68040 but not by this core yet.
    Callout,
    /// Anything for the FPU.
    Fp(FpOp),
}

/// What the FPU has in hardware.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpKind {
    Move,
    Sqrt,
    Abs,
    Neg,
    Div,
    Add,
    Mul,
    SglDiv,
    SglMul,
    Sub,
    Cmp,
    Tst,
}

/// Memory formats, as the command word numbers them.
pub const FMT_L: u16 = 0;
pub const FMT_S: u16 = 1;
pub const FMT_X: u16 = 2;
pub const FMT_P: u16 = 3;
pub const FMT_W: u16 = 4;
pub const FMT_D: u16 = 5;
pub const FMT_B: u16 = 6;

/// `cmd` is the instruction's command word. An immediate longer than a long
/// is loaded into the temporaries first, and `Ea::Reg` names the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FpOp {
    /// FPm to FPn.
    Reg {
        kind: FpKind,
        cmd: u16,
    },
    Load {
        kind: FpKind,
        cmd: u16,
        src: Ea,
    },
    Store {
        cmd: u16,
        dst: Ea,
    },
    /// Data registers. The step of `Post` and `Pre` is left to execution.
    Movem {
        cmd: u16,
        ea: Ea,
    },
    /// Control registers.
    Ctl {
        cmd: u16,
        ea: Ea,
    },
    Bcc {
        cond: u8,
        target: u32,
    },
    Scc {
        cond: u8,
        dst: Ea,
    },
    Dbcc {
        cond: u8,
        reg: Reg,
        target: u32,
    },
    Trapcc {
        cond: u8,
    },
    /// Both privileged. The step is left to execution here too.
    Save {
        ea: Ea,
    },
    Restore {
        ea: Ea,
    },
    /// FMOVECR.
    Constant {
        cmd: u16,
        offset: u16,
    },
    /// What a 68040 leaves to software: some operations, FPm to FPn...
    SoftReg {
        cmd: u16,
    },
    /// ...or from memory, and any operation on packed decimal.
    SoftLoad {
        cmd: u16,
        src: Ea,
    },
    StorePacked {
        cmd: u16,
        dst: Ea,
    },
}

impl Op {
    pub fn ends_block(&self) -> bool {
        use Op::*;
        matches!(
            self,
            Bcc { .. }
                | Bra { .. }
                | Dbcc { .. }
                | Bsr { .. }
                | Jmp { .. }
                | Jsr { .. }
                | Rts
                | Rtd { .. }
                | Rtr
                | Rte
                | Trapcc { .. }
                | Trap { .. }
                | Bkpt { .. }
                | Illegal
                | Aline
                | Fline
                | MoveFromSr { .. }
                | MoveToSr { .. }
                | LogicSr { .. }
                | MoveUsp { .. }
                | Movec { .. }
                | Reset
                | Stop { .. }
                | CacheOp { .. }
                | Pflush
                | Ptest { .. }
                | Moves { .. }
                | Callout
                | Fp(FpOp::Bcc { .. } | FpOp::Dbcc { .. } | FpOp::Trapcc { .. })
        )
    }
}

/// An op plus §4.2's per-op metadata. `len` is the whole source
/// instruction's length on every op of an expanded instruction; `retire`
/// is set on the last one only.
#[derive(Clone, Copy, Debug)]
pub struct IrInstr {
    pub op: Op,
    pub pc: u32,
    pub len: u8,
    pub retire: bool,
}

impl IrInstr {
    pub const EMPTY: IrInstr = IrInstr {
        op: Op::Nop,
        pc: 0,
        len: 0,
        retire: false,
    };
    #[inline(always)]
    pub fn next_pc(&self) -> u32 {
        self.pc.wrapping_add(self.len as u32)
    }
}

/// Ops a block may hold. Decoding stops early enough that a whole
/// instruction's expansion always fits.
pub const MAX_OPS: usize = 64;
/// Longest expansion of one instruction: two address temporaries, a value
/// temporary and the operation.
pub const MAX_EXPANSION: usize = 4;
