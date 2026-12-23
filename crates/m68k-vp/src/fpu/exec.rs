//! Floating-point instructions. Kept out of the integer executor, which
//! hands over [`Op::Fp`](crate::ir::Op::Fp) as a whole.
//!
//! An access the MMU refuses undoes the instruction, and the undo record
//! holds no floating-point state. So nothing here changes any before its last
//! access is known to have worked.

use super::x80::X80;
use super::{hardware, soft, Fpu, FrameKind, FPCR_MASK, FPSR_MASK, VEC_BSUN};
use crate::bus::VpBus;
use crate::cpu::{CpuState, VEC_FORMAT, VEC_PRIVILEGE, VEC_TRAPV};
use crate::interp::{addr, raise, set_reg, store, value, Flow};
use crate::ir::*;

/// Registers of a list, first in memory first, and its length in bytes.
fn listed(cpu: &CpuState, cmd: u16) -> (u8, u32) {
    let list = if cmd & 0x0800 != 0 {
        cpu.r[(cmd >> 4 & 7) as usize] as u8
    } else {
        cmd as u8
    };
    // Bit n for FPn, whichever way round the list came.
    let list = if cmd & 0x1000 != 0 {
        list.reverse_bits()
    } else {
        list
    };
    (list, list.count_ones() * 12)
}

fn read64<B: VpBus>(bus: &mut B, at: u32) -> u64 {
    let hi = bus.read32(at) as u64;
    hi << 32 | bus.read32(at.wrapping_add(4)) as u64
}

fn write64<B: VpBus>(bus: &mut B, at: u32, v: u64) {
    bus.write32(at, (v >> 32) as u32);
    bus.write32(at.wrapping_add(4), v as u32);
}

fn write_x80<B: VpBus>(bus: &mut B, at: u32, v: X80) {
    bus.write32(at, (v.se as u32) << 16);
    write64(bus, at.wrapping_add(4), v.mant);
}

/// A source operand, extended, which is always exact. An immediate
/// longer than a long has been put in the temporaries by the decoder.
#[inline(always)]
fn source<B: VpBus>(cpu: &mut CpuState, bus: &mut B, ea: Ea, format: u16) -> X80 {
    let size = match format {
        FMT_L | FMT_S => Size::L,
        FMT_W => Size::W,
        FMT_B => Size::B,
        _ => {
            let (head, tail) = if let Ea::Reg(_) = ea {
                let t = |n: u8| cpu.r[(R_TMP_ADDR + n) as usize] as u64;
                if format == FMT_D {
                    (0, t(0) << 32 | t(1))
                } else {
                    ((t(0) >> 16) as u16, t(1) << 32 | t(2))
                }
            } else {
                let a = addr(cpu, ea);
                if format == FMT_D {
                    (0, read64(bus, a))
                } else {
                    (bus.read16(a), read64(bus, a.wrapping_add(4)))
                }
            };
            return if format == FMT_D {
                X80::from_f64(tail)
            } else {
                X80 {
                    se: head,
                    mant: tail,
                }
            };
        }
    };
    let v = value(cpu, bus, ea, size);
    match format {
        FMT_S => X80::from_f32(v),
        FMT_L => X80::from_i32(v as i32),
        FMT_W => X80::from_i32(v as i16 as i32),
        _ => X80::from_i32(v as i8 as i32),
    }
}

/// A packed decimal operand, as [`source`] finds one of its length.
fn three_longs<B: VpBus>(cpu: &mut CpuState, bus: &mut B, ea: Ea) -> [u32; 3] {
    if let Ea::Reg(_) = ea {
        return core::array::from_fn(|n| cpu.r[R_TMP_ADDR as usize + n]);
    }
    let a = addr(cpu, ea);
    core::array::from_fn(|n| bus.read32(a.wrapping_add(4 * n as u32)))
}

/// Take the exception an earlier instruction left. With `discard`, one that
/// is not to be taken is dropped, as this instruction overwrites its state.
#[inline(always)]
fn reported<B: VpBus>(cpu: &mut CpuState, bus: &mut B, i: &IrInstr, discard: bool) -> Option<Flow> {
    if cpu.fpu.frame.kind == FrameKind::Idle {
        return None;
    }
    if let Some(vector) = cpu.fpu.pending() {
        cpu.fpu.frame.pending = false;
        return Some(raise(cpu, bus, vector, i.pc, None));
    }
    if discard {
        cpu.fpu.frame.kind = FrameKind::Idle;
    }
    None
}

macro_rules! report {
    ($cpu:expr, $bus:expr, $i:expr, $discard:expr) => {
        if let Some(flow) = reported($cpu, $bus, $i, $discard) {
            return flow;
        }
    };
}

/// A predicate, or the exception it raises instead.
macro_rules! condition {
    ($cpu:expr, $bus:expr, $i:expr, $cond:expr) => {
        match $cpu.fpu.condition($cond) {
            Some(holds) => holds,
            None => return raise($cpu, $bus, VEC_BSUN, $i.pc, None),
        }
    };
}

#[inline(never)]
pub(crate) fn exec<B: VpBus>(cpu: &mut CpuState, bus: &mut B, i: &IrInstr, op: FpOp) -> Flow {
    match op {
        FpOp::Reg { kind, cmd } => {
            cpu.fpu.null = false;
            report!(cpu, bus, i, true);
            let src = cpu.fpu.fp[(cmd >> 10 & 7) as usize];
            cpu.fpu.arithmetic(kind, cmd, src, 0, i.pc);
        }
        FpOp::Load { kind, cmd, src } => {
            cpu.fpu.null = false;
            report!(cpu, bus, i, true);
            let v = source(cpu, bus, src, cmd >> 10 & 7);
            if !bus.faulted() {
                cpu.fpu.arithmetic(kind, cmd, v, 0, i.pc);
            }
        }
        FpOp::Store { cmd, dst } => {
            cpu.fpu.null = false;
            report!(cpu, bus, i, true);
            let v = cpu.fpu.fp[(cmd >> 7 & 7) as usize].canonical();
            let mut env = cpu.fpu.env();
            let (v, size) = match cmd >> 10 & 7 {
                FMT_L => (env.int(v, 32) as u32, Size::L),
                FMT_S => (env.single(v), Size::L),
                FMT_W => (env.int(v, 16) as u32, Size::W),
                FMT_B => (env.int(v, 8) as u32, Size::B),
                format => {
                    let a = addr(cpu, dst);
                    if format == FMT_D {
                        write64(bus, a, env.double(v));
                    } else {
                        write_x80(bus, a, env.extended(v));
                    }
                    if !bus.faulted() {
                        cpu.fpu.set_exceptions(env.exc);
                        cpu.fpu.fpiar = i.pc;
                    }
                    return Flow::Next;
                }
            };
            store(cpu, bus, dst, v, size);
            if !bus.faulted() {
                cpu.fpu.set_exceptions(env.exc);
                cpu.fpu.fpiar = i.pc;
            }
        }
        FpOp::Movem { cmd, ea } => {
            cpu.fpu.null = false;
            report!(cpu, bus, i, false);
            let (list, bytes) = listed(cpu, cmd);
            let mut a = match ea {
                Ea::Pre(n, _) => {
                    cpu.r[n as usize & (REGS - 1)] =
                        cpu.r[n as usize & (REGS - 1)].wrapping_sub(bytes);
                    cpu.r[n as usize & (REGS - 1)]
                }
                Ea::Post(n, _) => {
                    let a = cpu.r[n as usize & (REGS - 1)];
                    cpu.r[n as usize & (REGS - 1)] = a.wrapping_add(bytes);
                    a
                }
                _ => addr(cpu, ea),
            };
            let mut fp = cpu.fpu.fp;
            for (n, v) in fp.iter_mut().enumerate() {
                if list >> n & 1 == 0 {
                    continue;
                }
                if cmd & 0x2000 != 0 {
                    write_x80(bus, a, *v);
                } else {
                    v.se = (bus.read32(a) >> 16) as u16;
                    v.mant = read64(bus, a.wrapping_add(4));
                }
                a = a.wrapping_add(12);
            }
            if !bus.faulted() {
                cpu.fpu.fp = fp;
            }
        }
        FpOp::Ctl { cmd, ea } => {
            cpu.fpu.null = false;
            report!(cpu, bus, i, false);
            ctl(cpu, bus, cmd, ea);
        }
        FpOp::Bcc { cond, target } => {
            report!(cpu, bus, i, true);
            if condition!(cpu, bus, i, cond) {
                return Flow::Jump(target);
            }
        }
        FpOp::Scc { cond, dst } => {
            report!(cpu, bus, i, true);
            let fpsr = cpu.fpu.fpsr;
            let v = if condition!(cpu, bus, i, cond) {
                0xFF
            } else {
                0
            };
            store(cpu, bus, dst, v, Size::B);
            if bus.faulted() {
                cpu.fpu.fpsr = fpsr;
            }
        }
        FpOp::Dbcc { cond, reg, target } => {
            report!(cpu, bus, i, true);
            if !condition!(cpu, bus, i, cond) {
                let n = (cpu.r[reg as usize & 7] as u16).wrapping_sub(1);
                set_reg(cpu, reg, n as u32, Size::W);
                if n != 0xFFFF {
                    return Flow::Jump(target);
                }
            }
        }
        FpOp::Trapcc { cond } => {
            report!(cpu, bus, i, true);
            if condition!(cpu, bus, i, cond) {
                return raise(cpu, bus, VEC_TRAPV, i.next_pc(), Some(i.pc));
            }
        }
        FpOp::Save { ea } => {
            if !cpu.supervisor() {
                return raise(cpu, bus, VEC_PRIVILEGE, i.pc, None);
            }
            let (longs, n) = cpu.fpu.state_frame();
            let a = match ea {
                Ea::Pre(an, _) => {
                    let a = cpu.r[an as usize & (REGS - 1)].wrapping_sub(4 * n as u32);
                    cpu.r[an as usize & (REGS - 1)] = a;
                    a
                }
                _ => addr(cpu, ea),
            };
            for (k, long) in longs[..n].iter().enumerate() {
                bus.write32(a.wrapping_add(4 * k as u32), *long);
            }
            if !bus.faulted() {
                cpu.fpu.frame.kind = FrameKind::Idle;
            }
        }
        FpOp::Restore { ea } => {
            if !cpu.supervisor() {
                return raise(cpu, bus, VEC_PRIVILEGE, i.pc, None);
            }
            return restore(cpu, bus, i, ea);
        }
        FpOp::Constant { cmd, offset } => {
            cpu.fpu.null = false;
            report!(cpu, bus, i, true);
            cpu.fpu.constant(cmd, offset, i.pc);
        }
        FpOp::SoftReg { cmd } => {
            cpu.fpu.null = false;
            report!(cpu, bus, i, true);
            let src = cpu.fpu.fp[(cmd >> 10 & 7) as usize];
            cpu.fpu.software(cmd, src, 0, i.pc);
        }
        FpOp::SoftLoad { cmd, src } => {
            cpu.fpu.null = false;
            report!(cpu, bus, i, true);
            let (v, exc) = match cmd >> 10 & 7 {
                FMT_P => soft::from_packed(three_longs(cpu, bus, src)),
                format => (source(cpu, bus, src, format), 0),
            };
            if bus.faulted() {
                return Flow::Next;
            }
            match hardware(cmd & 0x7F) {
                Some(kind) => cpu.fpu.arithmetic(kind, cmd, v, exc, i.pc),
                None => cpu.fpu.software(cmd, v, exc, i.pc),
            }
        }
        FpOp::StorePacked { cmd, dst } => {
            cpu.fpu.null = false;
            report!(cpu, bus, i, true);
            // The k-factor is in the instruction or in a data register, and
            // that is read before the address moves.
            let k = if cmd >> 10 & 7 == FMT_P {
                cmd as u8
            } else {
                cpu.r[(cmd >> 4 & 7) as usize] as u8
            };
            let v = cpu.fpu.fp[(cmd >> 7 & 7) as usize].canonical();
            let mut env = cpu.fpu.env();
            let longs = soft::to_packed(&mut env, v, k);
            let a = addr(cpu, dst);
            for (n, long) in longs.into_iter().enumerate() {
                bus.write32(a.wrapping_add(4 * n as u32), long);
            }
            if !bus.faulted() {
                cpu.fpu.set_exceptions(env.exc);
                cpu.fpu.fpiar = i.pc;
            }
        }
    }
    Flow::Next
}

/// FMOVE and FMOVEM of FPCR, FPSR and FPIAR, which is also their order in
/// memory.
fn ctl<B: VpBus>(cpu: &mut CpuState, bus: &mut B, cmd: u16, ea: Ea) {
    let mut regs = [cpu.fpu.fpcr, cpu.fpu.fpsr, cpu.fpu.fpiar];
    let to_memory = cmd & 0x2000 != 0;
    // Several immediates are in the temporaries.
    let mut a = match ea {
        Ea::Reg(n) => n as u32,
        Ea::Imm(_) => 0,
        _ => addr(cpu, ea),
    };
    for (n, v) in regs.iter_mut().enumerate() {
        if cmd >> (12 - n) & 1 == 0 {
            continue;
        }
        match (ea, to_memory) {
            (Ea::Reg(_), true) => cpu.r[a as usize & (REGS - 1)] = *v,
            (Ea::Reg(_), false) => *v = cpu.r[a as usize & (REGS - 1)],
            (Ea::Imm(imm), _) => *v = imm,
            (_, true) => bus.write32(a, *v),
            (_, false) => *v = bus.read32(a),
        }
        a = a.wrapping_add(if let Ea::Reg(_) = ea { 1 } else { 4 });
    }
    if !to_memory && !bus.faulted() {
        cpu.fpu.fpcr = regs[0] & FPCR_MASK;
        cpu.fpu.fpsr = regs[1] & FPSR_MASK;
        cpu.fpu.fpiar = regs[2];
    }
}

fn restore<B: VpBus>(cpu: &mut CpuState, bus: &mut B, i: &IrInstr, ea: Ea) -> Flow {
    let a = match ea {
        Ea::Post(an, _) => cpu.r[an as usize & (REGS - 1)],
        _ => addr(cpu, ea),
    };
    let header = bus.read32(a);
    if bus.faulted() {
        return Flow::Next;
    }
    let Some(n) = Fpu::frame_size(header) else {
        return raise(cpu, bus, VEC_FORMAT, i.pc, None);
    };
    let mut state = [0; 24];
    for (k, long) in state[..n].iter_mut().enumerate() {
        *long = bus.read32(a.wrapping_add(4 + 4 * k as u32));
    }
    if let Ea::Post(an, _) = ea {
        cpu.r[an as usize & (REGS - 1)] = a.wrapping_add(4 + 4 * n as u32);
    }
    if !bus.faulted() {
        cpu.fpu.restore_frame(header, &state[..n]);
    }
    Flow::Next
}
