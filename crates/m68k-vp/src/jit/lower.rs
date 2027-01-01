//! From IR to the host's code, by way of `vp-jit`'s macro assembler. What a host does in a way of its own is in
//! `on_a64.rs` and `on_x64.rs`.
//!
//! Every guest register has its place for good, so an op is a template with register numbers in it. The flags are
//! kept in the host's order, but with the guest's carry, and X apart from them. The assembler's `lost` says whether the
//! host still has them itself.
//!
//! An access that native code cannot make leaves at the start of its instruction, and the interpreter does all of it. So **no
//! guest register or flag changes before the instruction's last access has found its page**: `ea` gives the change of an
//! address register back to be made later. An op with no template is left to [`super::call`].

use core::mem::offset_of;

use vp_jit::host::{cond, Asm, Rr, Rrr, Width, R, ZR};
use vp_jit::Unit;

use super::{Block, Context, CpuState, Jump, Stubs, FIXED};
use crate::ir::*;
use crate::mmu::NativeEntry;

#[cfg(target_arch = "aarch64")]
#[path = "on_a64.rs"]
mod on;
#[cfg(target_arch = "x86_64")]
#[path = "on_x64.rs"]
mod on;

pub(super) use on::stubs;
use on::{BIT_C, BIT_N, BIT_V, BIT_Z};

// D0-D7 and A0-A7 are 0 to 15. On aarch64 these are the numbers of the host's registers.
const A7: R = 15;

// Lost at every access.
const T0: R = 16;
const T1: R = 17;
const T2: R = 29;
// Kept by accesses, but not from one instruction to the next.
const A: R = 25;
const B: R = 20;
const S: R = 26;
const V: R = 27;
// Kept.
const TLB: R = 21;
const FLAGS: R = 22;
const X: R = 23;
const BUDGET: R = 24;
const JUMPS: R = 28;

/// What the host's carry is after which kind of op.
#[derive(Clone, Copy, PartialEq)]
enum Host {
    /// The opposite of the guest's.
    Sub,
    /// The guest's.
    Add,
    /// Clear, as V.
    Logic,
}

#[derive(Clone, Copy)]
enum Operand {
    Reg(R),
    Imm(u32),
}

/// No template: the interpreter is called.
struct Call;
type Lowered<T = ()> = Result<T, Call>;

/// The change that an addressing mode makes to its register.
#[derive(Clone, Copy)]
enum Step {
    None,
    Add(R, u32),
    Set(R, R),
}

#[derive(Clone, Copy)]
struct Miss {
    /// The branch taken, and where to look again.
    site: usize,
    retry: usize,
    addr: R,
    what: u32,
    /// The instruction, for the interpreter, and how many of the block follow it.
    op: u32,
    after: u32,
    /// Where they go on, and what they take the host's flags for.
    resume: usize,
    host: Option<Host>,
}

/// [`Miss::what`] for no access: the instruction is the interpreter's this time.
const LEAVE: u32 = u32::MAX;

const MAX_MISSES: usize = 3 * MAX_OPS;

pub(super) struct Made {
    /// 0: none.
    pub(super) head: usize,
    pub(super) end: usize,
    /// Of the source.
    pub(super) bytes: u32,
    /// Instructions.
    pub(super) count: u32,
    /// How many ops of the interpreter's there are now.
    pub(super) ops: usize,
    /// Three words that leave, and for where.
    pub(super) exits: [Option<(usize, u32)>; 2],
    /// Where the code of each instruction starts, and where that of the last one ends.
    pub(super) starts: [u32; MAX_OPS + 1],
    /// How many ops of the block it is the code of: not a last instruction that is the run loop's.
    pub(super) lowered: usize,
}

impl Default for Made {
    fn default() -> Self {
        Made {
            head: 0,
            end: 0,
            bytes: 0,
            count: 0,
            ops: 0,
            exits: [None; 2],
            starts: [0; MAX_OPS + 1],
            lowered: 0,
        }
    }
}

struct Lower<'a, 'w> {
    a: Asm<'w>,
    stubs: &'a Stubs,
    /// Translation is on: another page's code is looked up.
    mapped: bool,
    /// Another processor has the same memory, so NOP orders this one's accesses.
    beside_another: bool,
    page: u32,
    head: usize,
    /// Two ways out: with all of the budget back, and with all of it still there. The branch at the end of both.
    over: usize,
    stale: usize,
    leave: usize,
    /// A register that has just been given an address, and that. [`Self::page_of`] takes it.
    known: Option<(R, u32)>,
    /// What the host's flags have of the guest's.
    host: Option<Host>,
    misses: [Miss; MAX_MISSES],
    n: usize,
    pc: u32,
    unrun: u32,
    exits: [Option<(usize, u32)>; 2],
}

const fn field(at: usize) -> u32 {
    at as u32
}

fn guest(n: Reg) -> Lowered<R> {
    if n < 16 {
        Ok(R::from(n))
    } else {
        Err(Call)
    }
}

fn width(size: Size) -> Width {
    match size {
        Size::B => Width::B,
        Size::W => Width::H,
        Size::L => Width::W,
    }
}

/// Whether the address of `ea` depends on register `n`.
fn uses(ea: Ea, n: Reg) -> bool {
    match ea {
        Ea::Ind(r) | Ea::Post(r, _) | Ea::Pre(r, _) | Ea::Disp(r, _) => r == n,
        Ea::Idx { base, idx, .. } => base == n || idx == n,
        Ea::Reg(_) | Ea::Imm(_) | Ea::Abs(_) => false,
    }
}

fn changes(ea: Ea) -> Option<Reg> {
    match ea {
        Ea::Post(r, _) | Ea::Pre(r, _) => Some(r),
        _ => None,
    }
}

/// A block's last op that native code can do by itself. The others are the run loop's: they can change what it looks at
/// between blocks.
fn ends_natively(op: &Op) -> bool {
    let plain = |ea: Ea| match ea {
        Ea::Ind(r) | Ea::Disp(r, _) => r < 16,
        Ea::Idx { base, idx, .. } => base <= R_ZERO && idx <= R_ZERO,
        Ea::Abs(_) => true,
        _ => false,
    };
    match *op {
        Op::Bcc { .. }
        | Op::Bra { .. }
        | Op::Bsr { .. }
        | Op::Dbcc { .. }
        | Op::Rts
        | Op::Rtd { .. } => true,
        Op::Jmp { ea } | Op::Jsr { ea } => plain(ea),
        _ => false,
    }
}

/// The code for block `number`, from `at` on. Ops for the interpreter go into `ops` from `n_ops` on.
#[allow(clippy::too_many_arguments)]
pub(super) fn block(
    words: &mut [Unit],
    at: usize,
    stubs: &Stubs,
    number: usize,
    mapped: bool,
    beside_another: bool,
    ir: &[IrInstr],
    ops: &mut [IrInstr],
    mut n_ops: usize,
) -> Made {
    // Up to the first instruction that has to be the run loop's.
    let mut len = 0;
    let mut count = 0;
    while let Some(n) = ir[len..].iter().position(|i| i.retire) {
        let last = &ir[len + n].op;
        if last.ends_block() && !(n == 0 && ends_natively(last)) {
            break;
        }
        len += n + 1;
        count += 1;
    }
    let ir = &ir[..len];
    let Some(first) = ir.first() else {
        return Made::default();
    };
    let pc = first.pc;
    let mut l = Lower {
        a: Asm::new(words, at),
        stubs,
        mapped,
        beside_another,
        page: pc & !0xFFF,
        head: 0,
        over: 0,
        stale: 0,
        leave: 0,
        known: None,
        host: None,
        misses: [Miss {
            site: 0,
            retry: 0,
            addr: 0,
            what: 0,
            op: 0,
            after: 0,
            resume: 0,
            host: None,
        }; MAX_MISSES],
        n: 0,
        pc,
        unrun: count,
        exits: [None; 2],
    };
    l.begin(count, number);

    let mut starts = [0; MAX_OPS + 1];
    let mut done_so_far = 0;
    let mut rest = ir;
    while let Some(n) = rest.iter().position(|i| i.retire) {
        let (these, after) = rest.split_at(n + 1);
        rest = after;
        let i = &these[0];
        l.pc = i.pc;
        let (start, misses, host) = (l.a.at(), l.n, l.host);
        starts[done_so_far] = start as u32;
        done_so_far += 1;
        let done = if n == 0 { l.op(i) } else { Err(Call) };
        if done.is_err() {
            l.a.rewind(start);
            (l.n, l.host) = (misses, host);
            let Some(room) = ops.get_mut(n_ops..n_ops + these.len()) else {
                return Made::default();
            };
            room.copy_from_slice(these);
            l.call(n_ops as u32, these.len() as u32);
            n_ops += these.len();
        } else if l.n > misses {
            // The interpreter does it whenever an access is to no plain memory.
            let Some(room) = ops.get_mut(n_ops) else {
                return Made::default();
            };
            *room = *i;
            let host = l.host.filter(|_| !l.a.lost());
            let (resume, after) = (l.a.at(), l.unrun - 1);
            for m in l.misses.iter_mut().take(l.n).skip(misses) {
                (m.op, m.after, m.resume, m.host) = (n_ops as u32, after, resume, host);
            }
            n_ops += 1;
        }
        l.unrun -= 1;
    }
    starts[done_so_far] = l.a.at() as u32;
    let last = &ir[ir.len() - 1];
    if !last.op.ends_block() {
        l.go(last.next_pc());
    }
    l.cold();
    if !l.a.fits() {
        return Made::default();
    }
    Made {
        head: l.head,
        end: l.a.at(),
        bytes: last.next_pc().wrapping_sub(pc),
        count,
        ops: n_ops,
        exits: l.exits,
        starts,
        lowered: ir.len(),
    }
}

impl Lower<'_, '_> {
    // Memory.

    /// A branch at `site` that is taken when the page is not found.
    fn miss(&mut self, site: usize, retry: usize, addr: R, what: u32) {
        if let Some(m) = self.misses.get_mut(self.n) {
            *m = Miss {
                site,
                retry,
                addr,
                what,
                op: 0,
                after: 0,
                resume: 0,
                host: None,
            };
        }
        self.n += 1;
    }
    /// The interpreter does this instruction after all if `r` is 0. Nothing may have changed yet.
    fn leave_if_zero(&mut self, r: R) {
        self.a.tst(r);
        let site = self.a.at();
        self.a.b_cond(cond::EQ, site);
        self.miss(site, site, ZR, LEAVE);
    }

    /// What follows the block: for each access, how to find its page. If there is none to be had, as for a device's, the
    /// interpreter does the instruction.
    fn cold(&mut self) {
        if self.n > MAX_MISSES {
            return self.a.fail();
        }
        // The last such instruction, and where the call for it is.
        let mut called = (u32::MAX, 0);
        for m in &self.misses[..self.n] {
            let a = &mut self.a;
            a.aim(m.site, a.at());
            if m.what != LEAVE {
                a.mov(T1, m.addr);
                a.movi(T0, m.what);
                a.bl(self.stubs.miss);
                a.cbnz(T0, m.retry);
            }
            if called.0 == m.op {
                a.b(called.1);
                continue;
            }
            called = (m.op, a.at());
            a.movi(T1, m.op);
            a.movi(T0, 1);
            a.bl(self.stubs.call);
            let on = a.cbz(T0, a.at());
            a.movi(T0, m.after);
            a.b(self.stubs.done);
            a.aim(on, a.at());
            if let Some(host) = m.host {
                on::write_flags(a, host);
            }
            a.b(m.resume);
        }
    }

    /// The value at `addr`, zero-extended, into `d`, which may be a guest register if this is the last access.
    fn read(&mut self, d: R, addr: R, size: Size) {
        self.page_of(addr, size.bytes() - 1, false);
        self.read_found(d, addr, size);
    }
    /// The low bits of `v` to `addr`. `v` is not T0 to T3.
    fn write(&mut self, v: R, addr: R, size: Size) {
        self.page_of(addr, size.bytes() - 1, true);
        self.write_found(v, addr, size);
    }
    /// The register that has the address of a memory operand, which is `t` or a guest register, and what is still to
    /// be done to its base. Loses T0.
    fn ea(&mut self, ea: Ea, t: R) -> Lowered<(R, Step)> {
        self.known = None;
        Ok(match ea {
            Ea::Ind(n) => (guest(n)?, Step::None),
            Ea::Post(n, step) => {
                let r = guest(n)?;
                (r, Step::Add(r, step.into()))
            }
            Ea::Pre(n, step) => {
                let r = guest(n)?;
                self.a.subi(t, r, step.into());
                (t, Step::Set(r, t))
            }
            Ea::Disp(n, 0) => (guest(n)?, Step::None),
            Ea::Disp(n, d) => {
                let r = guest(n)?;
                self.add(t, r, d as u32);
                (t, Step::None)
            }
            Ea::Abs(at) => {
                self.a.movi(t, at);
                self.known = Some((t, at));
                (t, Step::None)
            }
            Ea::Idx {
                base,
                idx,
                sc,
                disp,
            } => {
                let base = if base == R_ZERO { ZR } else { guest(base)? };
                if idx == R_ZERO {
                    if base == ZR {
                        self.a.movi(t, disp as u32);
                    } else {
                        self.add(t, base, disp as u32);
                    }
                } else {
                    self.indexed(t, base, guest(idx)?, sc, disp as u32);
                }
                (t, Step::None)
            }
            Ea::Reg(_) | Ea::Imm(_) => return Err(Call),
        })
    }
    fn step(&mut self, step: Step) {
        match step {
            Step::None => {}
            Step::Add(r, n) => self.a.addi(r, r, n),
            Step::Set(r, to) => self.a.mov(r, to),
        }
    }

    /// An operand's value: its register, or loaded into `t`. The bits above the size are unspecified. It is the
    /// instruction's last access, and its base has been changed. Loses A.
    fn value(&mut self, ea: Ea, size: Size, t: R) -> Lowered<Operand> {
        Ok(match ea {
            Ea::Reg(n) => Operand::Reg(guest(n)?),
            Ea::Imm(v) => Operand::Imm(v),
            _ => {
                let (at, step) = self.ea(ea, A)?;
                self.read(t, at, size);
                self.step(step);
                Operand::Reg(t)
            }
        })
    }
    fn in_reg(&mut self, o: Operand, t: R) -> R {
        match o {
            Operand::Reg(r) => r,
            Operand::Imm(v) => {
                self.a.movi(t, v);
                t
            }
        }
    }
    /// The low bits of guest register `d`.
    fn set(&mut self, d: R, v: R, size: Size) {
        if size == Size::L {
            self.a.mov(d, v);
        } else {
            self.a.bfi(d, v, 0, size.bits());
        }
    }

    // Flags.

    // Leaving.

    /// The interpreter does the instruction.
    fn call(&mut self, at: u32, len: u32) {
        self.host = None;
        self.a.movi(T1, at);
        self.a.movi(T0, len);
        self.a.bl(self.stubs.call);
        let on = self.a.cbz(T0, self.a.at());
        self.a.movi(T0, self.unrun - 1);
        self.a.b(self.stubs.done);
        self.a.aim(on, self.a.at());
    }
    /// On to a known address.
    fn go(&mut self, pc: u32) {
        let site = self.a.at();
        self.a.movi2(T1, pc);
        if self.mapped && pc & !0xFFF != self.page {
            return self.jump();
        }
        let free = self.exits.iter_mut().find(|e| e.is_none());
        if let Some(e) = free.filter(|_| pc & 1 == 0) {
            *e = Some((site, pc));
        }
        self.a.b(self.stubs.leave);
    }
    /// Loses A.
    fn push(&mut self, v: R) {
        self.a.subi(A, A7, 4);
        self.write(v, A, Size::L);
        self.a.mov(A7, A);
    }

    fn op(&mut self, i: &IrInstr) -> Lowered {
        // Most ops lose the host's flags, if only by looking for a page.
        let host = self.host.take();
        self.known = None;
        match i.op {
            Op::Nop => {
                if self.beside_another {
                    self.a.fence();
                }
                self.host = host;
            }
            Op::MovImm { dst, imm, fl } => {
                self.a.movi(guest(dst)?, imm);
                if fl & F_NZVC != 0 {
                    self.a
                        .movi(FLAGS, (imm >> 31) << BIT_N | u32::from(imm == 0) << BIT_Z);
                }
            }
            Op::MovRR { dst, src, size, fl } => {
                let (d, s) = (guest(dst)?, guest(src)?);
                self.set(d, s, size);
                self.flags_of(d, size, fl);
            }
            Op::Load {
                dst,
                src: Ea::Imm(v),
                size,
                fl,
            } => {
                self.a.movi(V, v);
                self.set(guest(dst)?, V, size);
                self.flags_of(V, size, fl);
            }
            Op::Load { dst, src, size, fl } => {
                let d = guest(dst)?;
                let (at, step) = self.ea(src, A)?;
                let v = if size == Size::L { d } else { V };
                self.read(v, at, size);
                self.step(step);
                self.set(d, v, size);
                self.flags_of(v, size, fl);
            }
            Op::Store { src, dst, size, fl } => {
                let mut s = guest(src)?;
                let (at, step) = self.ea(dst, A)?;
                self.write(s, at, size);
                if changes(dst) == Some(src) {
                    self.a.mov(V, s);
                    s = V;
                }
                self.step(step);
                self.flags_of(s, size, fl);
            }
            Op::MovMM { src, dst, size, fl } => {
                let mut step = Step::None;
                if let Ea::Imm(v) = src {
                    self.a.movi(V, v);
                } else {
                    if changes(src).is_some_and(|r| uses(dst, r)) {
                        return Err(Call);
                    }
                    let (from, s) = self.ea(src, B)?;
                    step = s;
                    self.read(V, from, size);
                }
                let (to, last) = self.ea(dst, A)?;
                self.write(V, to, size);
                self.step(step);
                self.step(last);
                self.flags_of(V, size, fl);
            }
            Op::MoveA { dst, src, size } => {
                let d = guest(dst)?;
                match self.value(src, size, V)? {
                    Operand::Imm(v) if size == Size::W => self.a.movi(d, v as i16 as u32),
                    Operand::Imm(v) => self.a.movi(d, v),
                    Operand::Reg(s) if size == Size::W => self.a.sbfx(d, s, 0, 16),
                    Operand::Reg(s) => self.a.mov(d, s),
                }
            }
            Op::Lea { dst, ea } => {
                let d = guest(dst)?;
                let (at, _) = self.ea(ea, d)?;
                self.a.mov(d, at);
            }
            Op::Pea { ea } => {
                let (at, _) = self.ea(ea, V)?;
                self.push(at);
            }

            Op::AluRR {
                op,
                dst,
                src,
                size,
                fl,
            } => {
                let b = Operand::Reg(guest(src)?);
                self.alu_to(op, guest(dst)?, b, size, fl);
            }
            Op::AluRI {
                op,
                dst,
                imm,
                size,
                fl,
            } => self.alu_to(op, guest(dst)?, Operand::Imm(imm), size, fl),
            Op::AluRM {
                op,
                dst,
                src,
                size,
                fl,
            } => {
                let d = guest(dst)?;
                let b = self.value(src, size, V)?;
                self.alu_to(op, d, b, size, fl);
            }
            Op::AluM {
                op,
                src,
                dst,
                size,
                fl,
            } => {
                let b = match src {
                    Ea::Reg(n) => Operand::Reg(guest(n)?),
                    Ea::Imm(v) => Operand::Imm(v),
                    _ => return Err(Call),
                };
                let (at, step) = self.ea(dst, A)?;
                self.page_of(at, size.bytes() - 1, op != AluOp::Cmp);
                self.read_found(V, at, size);
                self.alu(op, V, V, b, size, fl);
                if op != AluOp::Cmp {
                    self.write_found(V, at, size);
                }
                self.step(step);
            }
            Op::AluA {
                op,
                dst,
                src,
                size,
                fl,
            } => {
                let d = guest(dst)?;
                let b = match self.value(src, size, V)? {
                    Operand::Imm(v) if size == Size::W => Operand::Imm(v as i16 as u32),
                    Operand::Reg(s) if size == Size::W => {
                        self.a.sbfx(V, s, 0, 16);
                        Operand::Reg(V)
                    }
                    b => b,
                };
                self.alu(op, d, d, b, Size::L, fl);
            }
            Op::CmpM { ay, ax, size, fl } => {
                if changes(ay).is_some_and(|r| uses(ax, r)) {
                    return Err(Call);
                }
                let (y, first) = self.ea(ay, B)?;
                self.read(V, y, size);
                let (x, second) = self.ea(ax, A)?;
                self.read(S, x, size);
                self.step(first);
                self.step(second);
                self.alu(AluOp::Cmp, ZR, S, Operand::Reg(V), size, fl);
            }
            Op::Un {
                op: UnOp::Tst,
                dst,
                size,
                fl,
            } => {
                let v = self.value(dst, size, V)?;
                let v = self.in_reg(v, V);
                self.flags_of(v, size, fl);
            }
            Op::Un {
                op: UnOp::Clr,
                dst,
                size,
                fl,
            } => {
                if let Ea::Reg(n) = dst {
                    self.set(guest(n)?, ZR, size);
                } else {
                    let (at, step) = self.ea(dst, A)?;
                    self.write(ZR, at, size);
                    self.step(step);
                }
                if fl & F_NZVC != 0 {
                    self.a.movi(FLAGS, 1 << BIT_Z);
                }
            }
            Op::Un {
                op: op @ (UnOp::Neg | UnOp::Not),
                dst,
                size,
                fl,
            } => {
                let place = match dst {
                    Ea::Reg(n) => Err(guest(n)?),
                    _ => Ok(self.ea(dst, A)?),
                };
                let s = match place {
                    Err(r) => r,
                    Ok((at, _)) => {
                        self.page_of(at, size.bytes() - 1, true);
                        self.read_found(V, at, size);
                        V
                    }
                };
                if op == UnOp::Neg {
                    self.alu(AluOp::Sub, V, ZR, Operand::Reg(s), size, fl);
                } else {
                    self.a.rrr(Rrr::Orn, V, ZR, s);
                    self.flags_of(V, size, fl);
                }
                match place {
                    Err(r) => self.set(r, V, size),
                    Ok((at, step)) => {
                        self.write_found(V, at, size);
                        self.step(step);
                    }
                }
            }
            Op::Ext { dst, from, to, fl } => {
                let d = guest(dst)?;
                self.a.sbfx(V, d, 0, from.bits());
                self.set(d, V, to);
                self.flags_of(V, to, fl);
            }
            Op::Swap { dst, fl } => {
                let d = guest(dst)?;
                self.a.ror(d, d, 16);
                self.flags_of(d, Size::L, fl);
            }
            Op::Exg { a, b } => {
                let (a, b) = (guest(a)?, guest(b)?);
                self.a.mov(T0, a);
                self.a.mov(a, b);
                self.a.mov(b, T0);
                self.host = host;
            }
            Op::MulW {
                signed,
                dst,
                src,
                fl,
            } => {
                let d = guest(dst)?;
                let b = self.value(src, Size::W, V)?;
                let b = self.in_reg(b, V);
                if signed {
                    self.a.sbfx(T0, d, 0, 16);
                    self.a.sbfx(T1, b, 0, 16);
                } else {
                    self.a.ubfx(T0, d, 0, 16);
                    self.a.ubfx(T1, b, 0, 16);
                }
                self.a.mul(d, T0, T1);
                self.flags_of(d, Size::L, fl);
            }
            Op::MulL { src, ext, fl } => self.mul_l(src, ext, fl)?,
            Op::DivW {
                signed,
                dst,
                src,
                fl,
            } => self.div_w(signed, guest(dst)?, src, fl)?,
            Op::DivL { src, ext, fl } => self.div_l(src, ext, fl)?,
            Op::X {
                op: op @ (XOp::AddX | XOp::SubX),
                src: Ea::Reg(s),
                dst: Ea::Reg(d),
                size: Size::L,
                fl,
            } => self.with_x(op == XOp::SubX, guest(d)?, guest(s)?, fl),
            Op::ShiftR {
                kind: ShKind::Rot,
                left,
                dst,
                count,
                size,
                fl,
            } => self.rotate(left, guest(dst)?, guest(count)?, size, fl),
            Op::ShiftI {
                kind,
                left,
                dst,
                count,
                size,
                fl,
            } => self.shift_by(kind, left, guest(dst)?, count.into(), size, fl)?,
            Op::ShiftR {
                kind,
                left,
                dst,
                count,
                size,
                fl,
            } => self.shift(kind, left, guest(dst)?, guest(count)?, size, fl)?,
            Op::Bit { op, dst, num, fl } => self.bit(op, dst, num, fl)?,
            Op::Bf {
                op: op @ (BfOp::ExtU | BfOp::ExtS | BfOp::Tst),
                ea,
                ext,
                fl,
            } if ext & 0x0820 == 0 => {
                let d = R::from(ext >> 12 & 7);
                let offset = u32::from(ext >> 6 & 31);
                let count = (u32::from(ext).wrapping_sub(1) & 31) + 1;
                if let Ea::Reg(n) = ea {
                    self.a.ror(V, guest(n)?, 32 - offset);
                } else {
                    let (skip, used) = (offset / 8, offset % 8 + count);
                    let size = match used {
                        0..=8 => Size::B,
                        9..=16 => Size::W,
                        17..=32 => Size::L,
                        _ => return Err(Call), // five bytes
                    };
                    let (mut at, _) = self.ea(ea, A)?;
                    if skip != 0 {
                        self.a.addi(A, at, skip);
                        at = A;
                        self.known = None;
                    }
                    self.read(V, at, size);
                    self.a.lsl(V, V, size.shift() + offset % 8);
                }
                // The field is at the top now.
                if op == BfOp::ExtU {
                    self.a.lsr(S, V, 32 - count);
                } else {
                    self.a.asr(S, V, 32 - count);
                }
                if fl & F_NZVC != 0 {
                    self.a.lsr(V, V, 32 - count);
                    self.a.lsl(V, V, 32 - count);
                    self.flags_of(V, Size::L, fl);
                }
                if op != BfOp::Tst {
                    self.a.mov(d, S);
                }
            }
            Op::Scc { cond: cc, dst } => {
                self.host = host;
                match cc {
                    0 => self.a.movi(S, 0xFF),
                    1 => self.a.movi(S, 0),
                    _ => {
                        let c = self.condition(cc);
                        self.a.csetm(S, c);
                    }
                }
                if let Ea::Reg(n) = dst {
                    self.set(guest(n)?, S, Size::B);
                } else {
                    let (at, step) = self.ea(dst, A)?;
                    self.write(S, at, Size::B);
                    self.step(step);
                    self.host = None;
                }
            }
            Op::MovemStore { mask, size, ea } => self.movem_store(mask, size, ea)?,
            Op::MovemLoad { mask, size, ea } => self.movem_load(mask, size, ea)?,
            Op::Link { reg, disp } => {
                let r = guest(reg)?;
                if r == A7 {
                    return Err(Call);
                }
                self.push(r);
                self.a.mov(r, A7);
                self.add(A7, A7, disp as u32);
            }
            Op::Unlk { reg } => {
                let r = guest(reg)?;
                self.read(V, r, Size::L);
                self.a.addi(A7, r, 4);
                self.a.mov(r, V);
            }

            Op::Bcc { cond: cc, target } => match cc {
                0 => self.go(target),
                1 => self.go(i.next_pc()),
                _ => {
                    self.host = host;
                    let c = self.condition(cc);
                    let site = self.a.at();
                    self.a.b_cond(c, site);
                    self.go(i.next_pc());
                    self.a.aim(site, self.a.at());
                    self.go(target);
                }
            },
            Op::Bra { target } => self.go(target),
            Op::Dbcc {
                cond: cc,
                reg,
                target,
            } => {
                let r = guest(reg)?;
                self.host = host;
                let mut met = None;
                match cc {
                    0 => {
                        self.go(i.next_pc());
                        return Ok(());
                    }
                    1 => {}
                    _ => {
                        let c = self.condition(cc);
                        met = Some(self.a.at());
                        self.a.b_cond(c, self.a.at());
                    }
                }
                self.a.tst_bits(r, 0, 16);
                self.a.subi(T0, r, 1);
                self.a.bfi(r, T0, 0, 16);
                let site = self.a.at();
                self.a.b_cond(cond::NE, site);
                if let Some(met) = met {
                    self.a.aim(met, self.a.at());
                }
                self.go(i.next_pc());
                self.a.aim(site, self.a.at());
                self.go(target);
            }
            Op::Bsr { target } => {
                self.a.movi(V, i.next_pc());
                self.push(V);
                self.go(target);
            }
            Op::Jmp { ea: Ea::Abs(to) } => self.go(to),
            Op::Jmp { ea } => {
                let (at, _) = self.ea(ea, A)?;
                self.a.mov(T1, at);
                self.jump();
            }
            Op::Jsr { ea } => {
                let (at, _) = self.ea(ea, B)?;
                self.a.mov(B, at);
                self.a.movi(V, i.next_pc());
                self.push(V);
                if let Ea::Abs(to) = ea {
                    self.go(to);
                } else {
                    self.a.mov(T1, B);
                    self.jump();
                }
            }
            Op::Rts => {
                self.read(T1, A7, Size::L);
                self.a.addi(A7, A7, 4);
                self.jump();
            }
            Op::Rtd { disp } => {
                self.read(T1, A7, Size::L);
                self.add(A7, A7, (disp as u32).wrapping_add(4));
                self.jump();
            }
            _ => return Err(Call),
        }
        Ok(())
    }

    fn mul_l(&mut self, src: Ea, ext: u16, fl: u8) -> Lowered {
        let (dl, dh) = (R::from(ext >> 12 & 7), R::from(ext & 7));
        let (signed, wide) = (ext & 0x800 != 0, ext & 0x400 != 0);
        let s = self.value(src, Size::L, V)?;
        let s = self.in_reg(s, V);
        if !wide && fl & F_NZVC == 0 {
            self.a.mul(dl, dl, s);
            return Ok(());
        }
        self.a.mulx(signed, S, s, dl);
        if fl & F_NZVC != 0 {
            if wide {
                // N and Z of 64 bits.
                self.a.tstx(S);
                self.a.read_flags(FLAGS);
            } else {
                if signed {
                    self.a.cmpx_sxtw(S, S);
                    self.a.cset(T1, cond::NE);
                } else {
                    self.a.lsrx(T1, S, 32);
                    self.a.tst(T1);
                    self.a.cset(T1, cond::NE);
                }
                self.a.tst(S);
                self.a.read_flags(FLAGS);
                self.a.bfi(FLAGS, T1, BIT_V, 1);
            }
        }
        if wide {
            self.a.lsrx(dh, S, 32);
        }
        self.a.mov(dl, S);
        Ok(())
    }

    /// Of 32 bits by 16. By zero is an exception, and the interpreter's.
    fn div_w(&mut self, signed: bool, d: R, src: Ea, fl: u8) -> Lowered {
        let by = self.divisor(src, Size::W)?;
        if signed {
            self.a.sbfx(T1, by, 0, 16);
        } else {
            self.a.ubfx(T1, by, 0, 16);
        }
        if !matches!(src, Ea::Imm(_)) {
            self.leave_if_zero(T1);
        }
        self.a
            .rr(if signed { Rr::Sdiv } else { Rr::Udiv }, S, d, T1);
        self.a.msub(V, S, T1, d);
        // Does it fit?
        if signed {
            self.a.sbfx(T0, S, 0, 16);
        } else {
            self.a.ubfx(T0, S, 0, 16);
        }
        self.a.rrr(Rrr::Subs, ZR, T0, S);
        self.a.cset(A, cond::EQ);
        if fl & F_NZVC != 0 {
            self.old_flags_and_v();
            self.a.rrr_lsl(Rrr::Adds, ZR, ZR, S, 16);
            self.a.read_flags(FLAGS);
        }
        self.a.bfi(S, V, 16, 16); // remainder and quotient
        self.a.tst(A);
        self.a.csel(d, S, d, cond::NE);
        if fl & F_NZVC != 0 {
            self.a.csel(FLAGS, FLAGS, B, cond::NE);
        }
        Ok(())
    }

    /// Of 32 bits by 32.
    fn div_l(&mut self, src: Ea, ext: u16, fl: u8) -> Lowered {
        let (dq, dr) = (R::from(ext >> 12 & 7), R::from(ext & 7));
        let (signed, wide) = (ext & 0x800 != 0, ext & 0x400 != 0);
        if wide {
            return Err(Call);
        }
        let by = self.divisor(src, Size::L)?;
        self.a.mov(T1, by);
        if !matches!(src, Ea::Imm(_)) {
            self.leave_if_zero(T1);
        }
        self.a
            .rr(if signed { Rr::Sdiv } else { Rr::Udiv }, S, dq, T1);
        self.a.msub(V, S, T1, dq);
        if fl & F_NZVC != 0 {
            if signed {
                self.old_flags_and_v();
            }
            self.a.tst(S);
            self.a.read_flags(FLAGS);
        }
        if signed {
            // Only -2^31 by -1 does not fit: all three are negative then, which is never right.
            self.a.rrr(Rrr::And, A, S, dq);
            self.a.rrr(Rrr::Ands, ZR, A, T1);
            if dr != dq {
                self.a.csel(dr, V, dr, cond::PL);
            }
            self.a.csel(dq, S, dq, cond::PL);
            if fl & F_NZVC != 0 {
                self.a.csel(FLAGS, FLAGS, B, cond::PL);
            }
        } else {
            self.a.mov(dr, V);
            self.a.mov(dq, S);
        }
        Ok(())
    }

    /// The register that has it. Its address must not have changed a register, as it may be zero.
    fn divisor(&mut self, src: Ea, size: Size) -> Lowered<R> {
        let zero = matches!(src, Ea::Imm(v) if v & (u32::MAX >> size.shift()) == 0);
        if zero || changes(src).is_some() {
            return Err(Call);
        }
        let v = self.value(src, size, V)?;
        Ok(self.in_reg(v, V))
    }

    /// Into B: the flags of a quotient that does not fit, which are N and Z as they were, and V. Loses T0.
    fn old_flags_and_v(&mut self) {
        self.a.ubfx(T0, FLAGS, BIT_Z, 2);
        self.a.movi(B, 1 << BIT_V);
        self.a.bfi(B, T0, BIT_Z, 2);
    }

    /// ADDX.L or SUBX.L of registers.
    fn with_x(&mut self, sub: bool, d: R, s: R, fl: u8) {
        self.a.ubfx(T1, FLAGS, BIT_Z, 1);
        self.alu_with_x(sub, d, s);
        self.keep_flags(if sub { Host::Sub } else { Host::Add }, fl);
        if fl & F_NZVC != 0 {
            // Z is only ever cleared.
            self.a.ubfx(T0, FLAGS, BIT_Z, 1);
            self.a.rrr(Rrr::And, T0, T0, T1);
            self.a.bfi(FLAGS, T0, BIT_Z, 1);
        }
        self.host = None;
    }

    /// ROL and ROR by a register.
    fn rotate(&mut self, left: bool, d: R, n: R, size: Size, fl: u8) {
        let s = self.all_over(d, size);
        let mut by = n;
        if left {
            self.a.rrr(Rrr::Sub, T0, ZR, n);
            by = T0;
        }
        self.a.rr(Rr::Ror, V, s, by);
        let flags = fl & F_NZVC != 0;
        if flags {
            let last = if left { 0 } else { size.bits() - 1 };
            self.a.ubfx(T1, V, last, 1);
            self.a.tst_bits(n, 0, 6);
            self.a.csel(T1, T1, ZR, cond::NE);
        }
        self.set(d, V, size);
        if flags {
            self.flags_of(V, size, fl);
            self.a.bfi(FLAGS, T1, BIT_C, 1);
            self.host = None;
        }
    }

    /// The register that has the operand in `d` over and over, which is V or `d`.
    fn all_over(&mut self, d: R, size: Size) -> R {
        if size == Size::L {
            return d;
        }
        self.a.ubfx(V, d, 0, size.bits());
        if size == Size::B {
            self.a.rrr_lsl(Rrr::Orr, V, V, V, 8);
        }
        self.a.rrr_lsl(Rrr::Orr, V, V, V, 16);
        V
    }

    /// By a constant.
    fn shift_by(&mut self, kind: ShKind, left: bool, d: R, n: u32, size: Size, fl: u8) -> Lowered {
        let bits = size.bits();
        if n == 0 || n >= bits || kind == ShKind::RotX {
            return Err(Call);
        }
        let flags = fl & F_NZVC != 0;
        if kind == ShKind::Rot {
            let right = if left { bits - n } else { n };
            let s = self.all_over(d, size);
            self.a.ror(V, s, right);
            self.set(d, V, size);
            if flags {
                self.a.ubfx(T1, V, if left { 0 } else { bits - 1 }, 1);
                self.flags_of(V, size, fl);
                self.a.bfi(FLAGS, T1, BIT_C, 1);
                self.host = None;
            }
            return Ok(());
        }
        if fl != 0 {
            self.a.ubfx(T1, d, if left { bits - n } else { n - 1 }, 1);
        }
        let overflow = kind == ShKind::Arith && left && fl & F_V != 0;
        if overflow {
            // Shifted back, it is no longer what it was.
            self.a.lsl(T0, d, size.shift());
            self.a.lsl(S, T0, n);
            self.a.asr(S, S, n);
            self.a.rrr(Rrr::Subs, ZR, S, T0);
            self.a.cset(S, cond::NE);
        }
        match (left, kind) {
            (true, _) => self.a.lsl(V, d, n),
            (false, ShKind::Arith) => self.a.sbfx(V, d, n, bits - n),
            _ => self.a.ubfx(V, d, n, bits - n),
        }
        self.set(d, V, size);
        if flags {
            self.flags_of(V, size, fl);
            self.a.bfi(FLAGS, T1, BIT_C, 1);
            if overflow {
                self.a.bfi(FLAGS, S, BIT_V, 1);
            }
            self.host = None;
        }
        if fl & F_X != 0 {
            self.a.mov(X, T1);
        }
        Ok(())
    }

    /// By a register: up to 63, in 64 bits.
    fn shift(&mut self, kind: ShKind, left: bool, d: R, n: R, size: Size, fl: u8) -> Lowered {
        let bits = size.bits();
        if matches!(kind, ShKind::Rot | ShKind::RotX)
            || kind == ShKind::Arith && left && fl & F_V != 0
        {
            return Err(Call);
        }
        // The bit that goes last ends up beside the result.
        if left {
            self.a.ubfxx(V, d, 0, bits);
            self.a.rrx(Rr::Lsl, V, V, n);
            if fl != 0 {
                self.a.ubfxx(T1, V, bits, 1);
            }
        } else {
            if kind == ShKind::Arith {
                self.a.sextx(V, d, bits);
            } else {
                self.a.ubfxx(V, d, 0, bits);
            }
            self.a.lslx(V, V, 1);
            let op = if kind == ShKind::Arith {
                Rr::Asr
            } else {
                Rr::Lsr
            };
            self.a.rrx(op, V, V, n);
            if fl != 0 {
                self.a.ubfx(T1, V, 0, 1);
            }
            self.a.lsrx(V, V, 1);
        }
        if fl & F_X != 0 {
            // Not at all is not a shift that X takes part in.
            self.a.tst_bits(n, 0, 6);
            self.a.csel(X, T1, X, cond::NE);
        }
        self.set(d, V, size);
        if fl & F_NZVC != 0 {
            self.flags_of(V, size, fl);
            self.a.bfi(FLAGS, T1, BIT_C, 1);
            self.host = None;
        }
        Ok(())
    }

    fn bit(&mut self, op: BitOp, dst: Ea, num: Ea, fl: u8) -> Lowered {
        let place = match dst {
            Ea::Reg(n) => Err(guest(n)?),
            Ea::Imm(_) => return Err(Call),
            _ => Ok(self.ea(dst, A)?),
        };
        let v = match place {
            Err(r) => r,
            Ok((at, _)) => {
                self.page_of(at, 0, op != BitOp::Tst);
                self.read_found(V, at, Size::B);
                V
            }
        };
        let mask = if place.is_ok() { 7 } else { 31 };
        match num {
            Ea::Imm(n) => self.a.movi(T1, 1 << (n & mask)),
            Ea::Reg(n) => {
                let mut n = guest(n)?;
                if place.is_ok() {
                    self.a.and_bits(T0, n, 0, 3);
                    n = T0;
                }
                self.a.movi(S, 1);
                self.a.rr(Rr::Lsl, T1, S, n);
            }
            _ => return Err(Call),
        }
        if fl & F_Z != 0 {
            self.a.rrr(Rrr::Ands, ZR, v, T1);
            self.a.cset(T0, cond::EQ);
            self.a.bfi(FLAGS, T0, BIT_Z, 1);
        }
        let op = match op {
            BitOp::Tst => None,
            BitOp::Chg => Some(Rrr::Eor),
            BitOp::Clr => Some(Rrr::Bic),
            BitOp::Set => Some(Rrr::Orr),
        };
        if let Some(op) = op {
            self.a.rrr(op, v, v, T1);
        }
        if let Ok((at, step)) = place {
            if op.is_some() {
                self.write_found(v, at, Size::B);
            }
            self.step(step);
        }
        Ok(())
    }

    /// All in one page, so that none is stored before all may be.
    fn movem_store(&mut self, mask: u16, size: Size, ea: Ea) -> Lowered {
        let step = size.bytes();
        let all = mask.count_ones() * step;
        if all == 0 {
            return Err(Call);
        }
        let mut mask = mask;
        let mut down = None;
        let at = if let Ea::Pre(an, _) = ea {
            let an = guest(an)?;
            self.a.subi(A, an, all);
            down = Some(an);
            mask = mask.reverse_bits();
            A
        } else {
            self.ea(ea, A)?.0
        };
        self.page_of(at, all - 1, true);
        self.a.addx_uxtw(T2, T2, at);
        let mut offset = 0;
        for n in (0..16).filter(|n| mask & 1 << n != 0) {
            let mut v = n;
            if down == Some(n) {
                self.a.subi(V, n, step);
                v = V;
            }
            self.store_big(v, offset, size);
            offset += step;
        }
        if let Some(an) = down {
            self.a.mov(an, A);
        }
        Ok(())
    }

    fn movem_load(&mut self, mask: u16, size: Size, ea: Ea) -> Lowered {
        let step = size.bytes();
        let all = mask.count_ones() * step;
        if all == 0 {
            return Err(Call);
        }
        let (at, post) = match ea {
            Ea::Post(an, _) => (guest(an)?, Some(guest(an)?)),
            _ => (self.ea(ea, A)?.0, None),
        };
        self.page_of(at, all - 1, false);
        self.a.addx_uxtw(T2, T2, at);
        let mut offset = 0;
        for n in (0..16).filter(|n| mask & 1 << n != 0) {
            // The address wins over what is loaded into its register.
            if post != Some(n) {
                self.load_big(n, offset, size);
            }
            offset += step;
        }
        if let Some(an) = post {
            self.a.addi(an, an, all);
        }
        Ok(())
    }
}

/// From the CCR's order to the host's. Loses A, B, S and V.
fn load_flags(a: &mut Asm, cpu: R) {
    a.load(Width::B, S, cpu, field(offset_of!(CpuState, ccr)));
    a.ubfx(A, S, 1, 1);
    a.ubfx(B, S, 2, 2);
    a.ubfx(X, S, 4, 1);
    a.ubfx(FLAGS, S, 0, 1);
    a.lsl(FLAGS, FLAGS, BIT_C);
    a.bfi(FLAGS, A, BIT_V, 1);
    a.bfi(FLAGS, B, BIT_Z, 2);
}
fn store_flags(a: &mut Asm, cpu: R) {
    a.ubfx(V, FLAGS, BIT_C, 1);
    a.ubfx(A, FLAGS, BIT_V, 1);
    a.ubfx(B, FLAGS, BIT_Z, 2);
    a.bfi(V, A, 1, 1);
    a.bfi(V, B, 2, 2);
    a.bfi(V, X, 4, 1);
    a.store(Width::B, V, cpu, field(offset_of!(CpuState, ccr)));
}

// `page_of` and `jump` multiply an index by these with a shift.
const _: () = assert!(size_of::<NativeEntry>() == 16 && size_of::<Jump>() == 16);
const _: () = assert!(size_of::<Block>() == 24);
