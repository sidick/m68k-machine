//! What a block is made of: an instruction with its fields taken apart, and a
//! kind that says all about its form, so that running it asks nothing twice.

use crate::decode::{Insn, Op};
use crate::exec::{mask, BO_ANY_CONDITION, BO_CONDITION, BO_CTR_ZERO, BO_NO_CTR, SPR_CTR, SPR_LR};

/// What [`crate::Ppc::run`] does itself. Anything else is [`Kind::Slow`], or
/// [`Kind::SlowFloat`] if FPSCR has to be complete for it, and executed as
/// `volamos-ppc` does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Kind {
    Slow,
    SlowFloat,
    /// The end of an instruction with `Rc`: how rA compares with 0, into CR0.
    /// It has a place of its own after the instruction's.
    Record,

    LoadImmediate,
    AddImmediate,
    Add,
    Subf,
    Neg,
    Mulli,
    Mullw,
    Mulhw,
    Mulhwu,
    Divw,
    Divwu,
    Addic,
    Subfic,
    Addc,
    Adde,
    Addze,
    Subfc,
    Subfe,
    OrImmediate,
    XorImmediate,
    AndImmediate,
    And,
    Andc,
    Or,
    Nor,
    Xor,
    Extsb,
    Extsh,
    Cntlzw,
    Rlwinm,
    Rlwimi,
    Slw,
    Srw,
    Sraw,
    Srawi,

    Cmpi,
    Cmpli,
    Cmp,
    Cmpl,

    /// One of these four, or [`Kind::Record`], and the `IfSet` or `IfClear` after
    /// it that looks at the same CR field: see [`fuse`].
    CmpiIf,
    CmpliIf,
    CmpIf,
    CmplIf,
    RecordIf,

    MoveFromLr,
    MoveToLr,
    MoveFromCtr,
    MoveToCtr,

    Lwz,
    Lwzu,
    Lwzx,
    Lbz,
    Lbzu,
    Lbzx,
    Lhz,
    Lhzu,
    Lhzx,
    Lha,
    Lhax,
    Stw,
    Stwu,
    Stwx,
    Stb,
    Stbu,
    Stbx,
    Sth,
    Sthu,
    Sthx,
    Lfs,
    Lfsu,
    Lfsx,
    Lfd,
    Lfdu,
    Lfdx,
    Stfs,
    Stfsu,
    Stfsx,
    Stfd,
    Stfdu,
    Stfdx,

    Fmr,
    Fneg,
    Fabs,
    Fcmp,
    Fadd,
    Fsub,
    Fmul,
    Fdiv,
    Fmadd,
    Fmsub,
    Fnmadd,
    Fnmsub,
    Fadds,
    Fsubs,
    Fmuls,
    Fdivs,
    Fmadds,
    Fmsubs,
    Fnmadds,
    Fnmsubs,
    Frsp,
    Fctiwz,

    /// To `imm`.
    Jump,
    JumpAndLink,
    /// To `imm` if bit `a` of CR, 0 being the least significant here, is 1; or
    /// 0.
    IfSet,
    IfClear,
    /// To `imm` unless counting CTR down makes it 0.
    CountDown,
    ToLr,
    ToCtr,
    ToCtrAndLink,
}

/// One instruction of a block, or the second half of one.
#[derive(Clone, Copy, Debug)]
pub struct IrInstr {
    pub(crate) kind: Kind,
    /// rD, rS, frD, frS; for a comparison how far its CR field is from the
    /// right.
    pub(crate) d: u8,
    pub(crate) a: u8,
    pub(crate) b: u8,
    /// frC.
    pub(crate) c: u8,
    pub(crate) op: Op,
    /// Which instruction of the block it is.
    pub(crate) at: u8,
    /// An immediate value, displacement, mask, or a branch's target.
    pub(crate) imm: u32,
    pub(crate) insn: Insn,
}

impl IrInstr {
    /// To fill an arena with.
    pub const EMPTY: IrInstr = IrInstr {
        kind: Kind::Slow,
        d: 0,
        a: 0,
        b: 0,
        c: 0,
        op: Op::Sync,
        at: 0,
        imm: 0,
        insn: Insn(0),
    };
}

/// Whether a block ends with it: it goes elsewhere for certain or by rules of
/// its own, or what comes after may not be what it was.
pub(crate) fn ends_block(op: Op, insn: Insn) -> bool {
    match op {
        Op::B | Op::Bclr | Op::Bcctr => true,
        Op::Bc => matches!(branch(insn), Kind::Slow | Kind::Jump),
        Op::Sc | Op::Rfi | Op::Mtmsr | Op::Isync | Op::Icbi => true,
        _ => false,
    }
}

/// The kind of a `bc`.
fn branch(insn: Insn) -> Kind {
    let bo = insn.d();
    let any = bo & BO_ANY_CONDITION != 0;
    let count = bo & BO_NO_CTR == 0;
    match (any, count) {
        _ if insn.lk() => Kind::Slow,
        (true, false) => Kind::Jump,
        (true, true) if bo & BO_CTR_ZERO == 0 => Kind::CountDown,
        (false, false) if bo & BO_CONDITION != 0 => Kind::IfSet,
        (false, false) => Kind::IfClear,
        _ => Kind::Slow,
    }
}

/// Makes one of a comparison and the branch `next` that depends on it, if they
/// are that: nearly all branches come so. The comparison's immediate value is then only
/// in `insn`, `imm` is the target, and `c` the bit of the field, with 4 more if
/// it has to be set.
pub(crate) fn fuse(ir: &mut IrInstr, next: &IrInstr) -> bool {
    let set = match next.kind {
        Kind::IfSet => 4,
        Kind::IfClear => 0,
        _ => return false,
    };
    let field = if ir.kind == Kind::Record { 28 } else { ir.d };
    let kind = match ir.kind {
        Kind::Cmpi => Kind::CmpiIf,
        Kind::Cmpli => Kind::CmpliIf,
        Kind::Cmp => Kind::CmpIf,
        Kind::Cmpl => Kind::CmplIf,
        Kind::Record => Kind::RecordIf,
        _ => return false,
    };
    if next.a & !3 != field {
        return false;
    }
    *ir = IrInstr {
        kind,
        c: next.a & 3 | set,
        at: next.at,
        imm: next.imm,
        ..*ir
    };
    true
}

/// What to run for `insn`, an `op`, at `pc`, which is number `at` of its
/// block.
pub(crate) fn lower(op: Op, insn: Insn, pc: u32, at: u8) -> (IrInstr, Option<IrInstr>) {
    use Kind as K;
    let always = |bo: usize| bo & BO_ANY_CONDITION != 0 && bo & BO_NO_CTR != 0;
    let mut ir = IrInstr {
        kind: K::Slow,
        d: insn.d() as u8,
        a: insn.a() as u8,
        b: insn.b() as u8,
        c: insn.c() as u8,
        op,
        at,
        imm: insn.simm(),
        insn,
    };
    let r0 = ir.a == 0;
    // With update, r0 for rA is an invalid form, and so is rA for rD in a load.
    let load_update = !r0 && ir.a != ir.d;
    // The register that `Rc` is about.
    let mut result = ir.a;
    let mut rc = insn.rc();
    let kind = match op {
        Op::Addi | Op::Addis => {
            if op == Op::Addis {
                ir.imm <<= 16;
            }
            rc = false;
            if r0 {
                K::LoadImmediate
            } else {
                K::AddImmediate
            }
        }
        Op::Mulli | Op::Subfic | Op::Addic => {
            rc = false;
            match op {
                Op::Mulli => K::Mulli,
                Op::Subfic => K::Subfic,
                _ => K::Addic,
            }
        }
        Op::AddicDot => {
            rc = true;
            result = ir.d;
            K::Addic
        }
        Op::Add
        | Op::Subf
        | Op::Neg
        | Op::Mullw
        | Op::Divw
        | Op::Divwu
        | Op::Addc
        | Op::Adde
        | Op::Addze
        | Op::Subfc
        | Op::Subfe
            if insn.oe() =>
        {
            K::Slow
        }
        Op::Add
        | Op::Subf
        | Op::Neg
        | Op::Mullw
        | Op::Mulhw
        | Op::Mulhwu
        | Op::Divw
        | Op::Divwu
        | Op::Addc
        | Op::Adde
        | Op::Addze
        | Op::Subfc
        | Op::Subfe => {
            result = ir.d;
            match op {
                Op::Add => K::Add,
                Op::Subf => K::Subf,
                Op::Neg => K::Neg,
                Op::Mullw => K::Mullw,
                Op::Mulhw => K::Mulhw,
                Op::Mulhwu => K::Mulhwu,
                Op::Divw => K::Divw,
                Op::Divwu => K::Divwu,
                Op::Addc => K::Addc,
                Op::Adde => K::Adde,
                Op::Addze => K::Addze,
                Op::Subfc => K::Subfc,
                _ => K::Subfe,
            }
        }
        Op::Ori | Op::Oris | Op::Xori | Op::Xoris | Op::AndiDot | Op::AndisDot => {
            let shift = matches!(op, Op::Oris | Op::Xoris | Op::AndisDot);
            ir.imm = insn.uimm() << if shift { 16 } else { 0 };
            rc = matches!(op, Op::AndiDot | Op::AndisDot);
            match op {
                Op::Ori | Op::Oris => K::OrImmediate,
                Op::Xori | Op::Xoris => K::XorImmediate,
                _ => K::AndImmediate,
            }
        }
        Op::And => K::And,
        Op::Andc => K::Andc,
        Op::Or => K::Or,
        Op::Nor => K::Nor,
        Op::Xor => K::Xor,
        Op::Extsb => K::Extsb,
        Op::Extsh => K::Extsh,
        Op::Cntlzw => K::Cntlzw,
        Op::Slw => K::Slw,
        Op::Srw => K::Srw,
        Op::Sraw => K::Sraw,
        Op::Srawi => K::Srawi,
        Op::Rlwinm | Op::Rlwimi => {
            ir.imm = mask(insn.mb(), insn.me());
            if op == Op::Rlwinm {
                K::Rlwinm
            } else {
                K::Rlwimi
            }
        }

        Op::Cmpi | Op::Cmpli | Op::Cmp | Op::Cmpl => {
            ir.d = 28 - 4 * insn.crf_d() as u8;
            rc = false;
            match op {
                Op::Cmpi => K::Cmpi,
                Op::Cmpli => {
                    ir.imm = insn.uimm();
                    K::Cmpli
                }
                Op::Cmp => K::Cmp,
                _ => K::Cmpl,
            }
        }
        Op::Mfspr | Op::Mtspr => {
            rc = false;
            match (op, insn.spr()) {
                (Op::Mfspr, SPR_LR) => K::MoveFromLr,
                (Op::Mfspr, SPR_CTR) => K::MoveFromCtr,
                (Op::Mtspr, SPR_LR) => K::MoveToLr,
                (Op::Mtspr, SPR_CTR) => K::MoveToCtr,
                _ => K::Slow,
            }
        }

        // The rest have no `Rc`, or one that is about CR1.
        _ => {
            rc = false;
            match op {
                Op::Lwz if !r0 => K::Lwz,
                Op::Lwzx if !r0 => K::Lwzx,
                Op::Lwzu if load_update => K::Lwzu,
                Op::Lbz if !r0 => K::Lbz,
                Op::Lbzx if !r0 => K::Lbzx,
                Op::Lbzu if load_update => K::Lbzu,
                Op::Lhz if !r0 => K::Lhz,
                Op::Lhzx if !r0 => K::Lhzx,
                Op::Lhzu if load_update => K::Lhzu,
                Op::Lha if !r0 => K::Lha,
                Op::Lhax if !r0 => K::Lhax,
                Op::Stw if !r0 => K::Stw,
                Op::Stwx if !r0 => K::Stwx,
                Op::Stwu if !r0 => K::Stwu,
                Op::Stb if !r0 => K::Stb,
                Op::Stbx if !r0 => K::Stbx,
                Op::Stbu if !r0 => K::Stbu,
                Op::Sth if !r0 => K::Sth,
                Op::Sthx if !r0 => K::Sthx,
                Op::Sthu if !r0 => K::Sthu,
                Op::Lfs if !r0 => K::Lfs,
                Op::Lfsx if !r0 => K::Lfsx,
                Op::Lfsu if !r0 => K::Lfsu,
                Op::Lfd if !r0 => K::Lfd,
                Op::Lfdx if !r0 => K::Lfdx,
                Op::Lfdu if !r0 => K::Lfdu,
                Op::Stfs if !r0 => K::Stfs,
                Op::Stfsx if !r0 => K::Stfsx,
                Op::Stfsu if !r0 => K::Stfsu,
                Op::Stfd if !r0 => K::Stfd,
                Op::Stfdx if !r0 => K::Stfdx,
                Op::Stfdu if !r0 => K::Stfdu,

                Op::B => {
                    let base = if insn.aa() { 0 } else { pc };
                    ir.imm = base.wrapping_add(insn.li());
                    if insn.lk() {
                        K::JumpAndLink
                    } else {
                        K::Jump
                    }
                }
                Op::Bc => {
                    let kind = branch(insn);
                    if kind != K::Slow {
                        let base = if insn.aa() { 0 } else { pc };
                        ir.imm = base.wrapping_add(insn.bd());
                        ir.a = 31 - ir.a;
                    }
                    kind
                }
                Op::Bclr if always(insn.d()) && !insn.lk() => K::ToLr,
                Op::Bcctr if always(insn.d()) && insn.lk() => K::ToCtrAndLink,
                Op::Bcctr if always(insn.d()) => K::ToCtr,

                _ if matches!(insn.0 >> 26, 59 | 63) => float(op, insn, &mut ir),
                _ => K::Slow,
            }
        }
    };
    ir.kind = kind;
    let record = (rc && kind != K::Slow).then_some(IrInstr {
        kind: K::Record,
        a: result,
        ..ir
    });
    (ir, record)
}

impl Kind {
    /// Whether the interpreter does this with the host's floating point.
    pub(crate) fn calculates(self) -> bool {
        (Kind::Fcmp as u8..=Kind::Fctiwz as u8).contains(&(self as u8))
    }
}

/// The kind of an instruction on the FPRs.
fn float(op: Op, insn: Insn, ir: &mut IrInstr) -> Kind {
    use Kind as K;
    if insn.rc() && !matches!(op, Op::Fcmpu | Op::Fcmpo) {
        return K::SlowFloat;
    }
    match op {
        Op::Fmr => K::Fmr,
        Op::Fneg => K::Fneg,
        Op::Fabs => K::Fabs,
        Op::Fcmpu | Op::Fcmpo => {
            ir.d = 28 - 4 * insn.crf_d() as u8;
            K::Fcmp
        }
        Op::Fadd => K::Fadd,
        Op::Fsub => K::Fsub,
        Op::Fmul => K::Fmul,
        Op::Fdiv => K::Fdiv,
        Op::Fmadd => K::Fmadd,
        Op::Fmsub => K::Fmsub,
        Op::Fnmadd => K::Fnmadd,
        Op::Fnmsub => K::Fnmsub,
        Op::Fadds => K::Fadds,
        Op::Fsubs => K::Fsubs,
        Op::Fmuls => K::Fmuls,
        Op::Fdivs => K::Fdivs,
        Op::Fmadds => K::Fmadds,
        Op::Fmsubs => K::Fmsubs,
        Op::Fnmadds => K::Fnmadds,
        Op::Fnmsubs => K::Fnmsubs,
        Op::Frsp => K::Frsp,
        Op::Fctiwz => K::Fctiwz,
        _ => K::SlowFloat,
    }
}
