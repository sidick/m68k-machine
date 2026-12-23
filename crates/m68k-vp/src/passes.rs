//! Flag liveness (docs/cpu-core-proposal.md §4.3), the one pass that has
//! earned its place by measurement.
//!
//! Everything is live at the end of a block: the successor is not known
//! here, and an interrupt taken at the boundary stacks the whole SR. Every
//! op that can raise an exception, or that exposes the CCR as data, is a
//! full read for the same reason. The prototype treated block ends as
//! dead, which is unsound; see docs/cpu-core-c2.md.

use crate::ir::{IrInstr, Op, F_ALL, F_C, F_N, F_NZVC, F_V, F_X, F_Z};

/// CCR bits a condition code reads.
pub fn cond_reads(cond: u8) -> u8 {
    match cond & 15 {
        0 | 1 => 0,
        2 | 3 => F_C | F_Z,
        4 | 5 => F_C,
        6 | 7 => F_Z,
        8 | 9 => F_V,
        10 | 11 => F_N,
        12 | 13 => F_N | F_V,
        _ => F_N | F_V | F_Z,
    }
}

/// `(reads, wanted-mask slot, bits certainly overwritten)`. The kill set
/// is smaller than the written set where an instruction may leave a flag
/// alone depending on its operands.
fn flags_of(op: &mut Op) -> (u8, Option<&mut u8>, u8) {
    use crate::ir::{ShKind, UnOp, XOp};
    match op {
        Op::MovImm { fl, .. }
        | Op::MovRR { fl, .. }
        | Op::Load { fl, .. }
        | Op::Store { fl, .. }
        | Op::MovMM { fl, .. }
        | Op::AluRR { fl, .. }
        | Op::AluRI { fl, .. }
        | Op::AluRM { fl, .. }
        | Op::AluM { fl, .. }
        | Op::AluA { fl, .. }
        | Op::CmpM { fl, .. }
        | Op::Ext { fl, .. }
        | Op::Swap { fl, .. }
        | Op::MulW { fl, .. }
        | Op::MulL { fl, .. }
        | Op::Bf { fl, .. }
        | Op::Bit { fl, .. }
        | Op::Cas { fl, .. }
        | Op::Cas2 { fl, .. } => {
            let k = *fl;
            (0, Some(fl), k)
        }
        Op::Un { op, fl, .. } => {
            let k = *fl;
            let r = if matches!(op, UnOp::NegX | UnOp::Nbcd) {
                F_X | F_Z
            } else {
                0
            };
            (r, Some(fl), k)
        }
        Op::X { op, fl, .. } => {
            let _: &mut XOp = op;
            let k = *fl;
            (F_X | F_Z, Some(fl), k)
        }
        Op::ShiftI { kind, fl, .. } | Op::ShiftM { kind, fl, .. } => {
            let k = *fl;
            let r = if *kind == ShKind::RotX { F_X } else { 0 };
            (r, Some(fl), k)
        }
        // A register count may be zero, which leaves X alone.
        Op::ShiftR { kind, fl, .. } => {
            let r = if *kind == ShKind::RotX { F_X } else { 0 };
            (r, Some(fl), F_NZVC)
        }
        Op::Scc { cond, .. } => (cond_reads(*cond), None, 0),
        // Can trap, and the trap stacks the CCR.
        Op::DivW { fl, .. } | Op::DivL { fl, .. } | Op::Cmp2 { fl, .. } => (F_ALL, Some(fl), 0),
        Op::Chk { .. } | Op::MoveFromCcr { .. } | Op::LogicCcr { .. } => (F_ALL, None, 0),
        Op::MoveToCcr { .. } => (0, None, F_ALL),
        Op::Nop
        | Op::EaMem { .. }
        | Op::LoadTmp { .. }
        | Op::MoveA { .. }
        | Op::Lea { .. }
        | Op::Pea { .. }
        | Op::Exg { .. }
        | Op::MovemStore { .. }
        | Op::MovemLoad { .. }
        | Op::Movep { .. }
        | Op::Move16 { .. }
        | Op::Pack { .. }
        | Op::Unpk { .. }
        | Op::Link { .. }
        | Op::Unlk { .. } => (0, None, 0),
        // Block terminators: live-out is everything already.
        _ => (F_ALL, None, 0),
    }
}

pub fn flag_liveness(block: &mut [IrInstr]) {
    let mut live = F_ALL;
    for instr in block.iter_mut().rev() {
        let (reads, wanted, kills) = flags_of(&mut instr.op);
        if let Some(fl) = wanted {
            *fl &= live;
        }
        live = (live & !kills) | reads;
    }
}
