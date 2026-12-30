//! What aarch64 does in a way of its own. Every guest register is in one of the host's, and so is everything else.
//! The host's carry is the opposite of the guest's after a subtraction.

use core::mem::offset_of;

use vp_jit::host::SP;

use super::super::JUMP_BITS;
use super::*;
use crate::mmu::{fixed_slot, FIXED_PAGES, NATIVE_BITS};

/// Lost at every access, as T0 to T2 are.
const T3: R = 30;
const CONTEXT: R = 19;

pub(super) const BIT_V: u32 = 28;
pub(super) const BIT_C: u32 = 29;
/// N is next to it.
pub(super) const BIT_Z: u32 = 30;
pub(super) const BIT_N: u32 = 31;

/// The guest's flags to the host, as if an op of that kind had set them. Loses T0.
pub(super) fn write_flags(a: &mut Asm, host: Host) {
    if host == Host::Sub {
        a.eor_bits(T0, FLAGS, BIT_C, 1);
        a.write_flags(T0);
    } else {
        a.write_flags(FLAGS);
    }
}

impl Lower<'_, '_> {
    /// The ways out, and then the head: is it valid, and does it fit in the budget?
    pub(super) fn begin(&mut self, count: u32, number: usize) {
        let a = &mut self.a;
        self.over = a.at();
        a.addi(BUDGET, BUDGET, count);
        self.stale = a.at();
        a.movi2(T1, self.pc);
        self.leave = a.at();
        a.b(self.stubs.leave);
        self.head = a.at();
        let valid = field(offset_of!(Context, valid)) + number as u32;
        if valid < 4096 {
            a.load(Width::B, T0, CONTEXT, valid);
        } else {
            a.addxi_high(T0, CONTEXT, valid & !4095);
            a.load(Width::B, T0, T0, valid & 4095);
        }
        a.cbz(T0, self.stale);
        a.subsi(BUDGET, BUDGET, count);
        a.b_cond(cond::MI, self.over);
    }

    /// Find the page of the `last + 1` bytes at `addr`: T2 plus `addr` is the host's address of them. Loses T0 to T3.
    pub(super) fn page_of(&mut self, addr: R, last: u32, write: bool) {
        let retry = self.a.at();
        let known = self
            .known
            .take()
            .filter(|&(r, at)| r == addr && (at & 0xFFF) + last <= 0xFFF);
        let a = &mut self.a;
        if let Some((_, at)) = known {
            let entry = (fixed_slot(at) * size_of::<NativeEntry>()) as u32;
            let tag = if write {
                offset_of!(NativeEntry, write)
            } else {
                offset_of!(NativeEntry, read)
            };
            a.load(Width::W, T2, TLB, entry + field(tag));
            let page = at & !0xFFF;
            if page != 0 {
                a.movi(T3, page);
            }
            a.rrr(Rrr::Subs, ZR, T2, if page == 0 { ZR } else { T3 });
            let site = a.at();
            a.b_cond(cond::NE, site);
            a.load(
                Width::X,
                T2,
                TLB,
                entry + field(offset_of!(NativeEntry, offset)),
            );
            return self.miss(site, retry, addr, last << 1 | write as u32 | FIXED);
        }
        const FIRST: u32 = (FIXED_PAGES * size_of::<NativeEntry>()) as u32;
        a.ubfx(T0, addr, 12, NATIVE_BITS);
        a.addx_lsl(T0, TLB, T0, size_of::<NativeEntry>().trailing_zeros());
        let tag = if write {
            offset_of!(NativeEntry, write)
        } else {
            offset_of!(NativeEntry, read)
        };
        a.load(Width::W, T2, T0, FIRST + field(tag));
        let mut end = addr;
        if last != 0 {
            a.addi(T3, addr, last);
            end = T3;
        }
        a.and_bits(T3, end, 12, 20);
        a.rrr(Rrr::Subs, ZR, T2, T3);
        let site = a.at();
        a.b_cond(cond::NE, site);
        a.load(
            Width::X,
            T2,
            T0,
            FIRST + field(offset_of!(NativeEntry, offset)),
        );
        self.miss(site, retry, addr, last << 1 | write as u32);
    }

    fn swap(&mut self, d: R, s: R, size: Size) {
        match size {
            Size::B => self.a.mov(d, s),
            Size::W => self.a.rev16(d, s),
            Size::L => self.a.rev(d, s),
        }
    }
    pub(super) fn read_found(&mut self, d: R, addr: R, size: Size) {
        self.a.load_at(width(size), d, T2, addr);
        if size != Size::B {
            self.swap(d, d, size);
        }
    }
    /// Loses T0.
    pub(super) fn write_found(&mut self, mut v: R, addr: R, size: Size) {
        if size != Size::B && v != ZR {
            self.swap(T0, v, size);
            v = T0;
        }
        self.a.store_at(width(size), v, T2, addr);
    }

    /// The low bits of `v` to T2 plus `at`. Loses T0.
    pub(super) fn store_big(&mut self, v: R, at: u32, size: Size) {
        self.swap(T0, v, size);
        self.a.store(width(size), T0, T2, at);
    }
    /// Guest register `d` from T2 plus `at`, sign-extended.
    pub(super) fn load_big(&mut self, d: R, at: u32, size: Size) {
        self.a.load(width(size), d, T2, at);
        self.swap(d, d, size);
        if size == Size::W {
            self.a.sbfx(d, d, 0, 16);
        }
    }

    /// `d = n + v`. Loses T0.
    pub(super) fn add(&mut self, d: R, n: R, v: u32) {
        let minus = v.wrapping_neg();
        if v == 0 {
            self.a.mov(d, n);
        } else if v < 4096 {
            self.a.addi(d, n, v);
        } else if minus < 4096 {
            self.a.subi(d, n, minus);
        } else {
            self.a.movi(T0, v);
            self.a.rrr(Rrr::Add, d, n, T0);
        }
    }

    /// The address `base` plus `x`, extended and scaled as `sc` says, plus `disp`. Loses T0.
    pub(super) fn indexed(&mut self, t: R, base: R, mut x: R, sc: u8, disp: u32) {
        if sc & 4 == 0 {
            self.a.sbfx(T0, x, 0, 16);
            x = T0;
        }
        self.a.rrr_lsl(Rrr::Add, t, base, x, u32::from(sc & 3));
        self.add(t, t, disp);
    }

    /// The host has just set them.
    pub(super) fn keep_flags(&mut self, host: Host, fl: u8) {
        if fl & F_X != 0 && host != Host::Logic {
            let carry = if host == Host::Sub {
                cond::CC
            } else {
                cond::CS
            };
            self.a.cset(X, carry);
        }
        if fl & F_NZVC != 0 {
            self.a.read_flags(FLAGS);
            if host == Host::Sub {
                self.a.eor_bits(FLAGS, FLAGS, BIT_C, 1);
            }
        }
        self.host = Some(host);
    }
    /// N and Z of `v`, with V and C clear.
    pub(super) fn flags_of(&mut self, v: R, size: Size, fl: u8) {
        if fl & F_NZVC != 0 {
            if size == Size::L {
                self.a.tst(v);
            } else {
                self.a.rrr_lsl(Rrr::Adds, ZR, ZR, v, size.shift());
            }
            self.keep_flags(Host::Logic, fl);
        }
    }
    /// The host's condition for the guest's, one of 2 to 15.
    pub(super) fn condition(&mut self, cc: u8) -> u32 {
        let now = match (self.host, cc) {
            // C is clear.
            (Some(Host::Logic), 2) => return cond::NE,
            (Some(Host::Logic), 3) => return cond::EQ,
            (Some(Host::Add), 4) => return cond::CC,
            (Some(Host::Add), 5) => return cond::CS,
            (Some(Host::Sub), _) => true,
            (Some(_), _) => cc > 5,
            (None, _) => false,
        };
        if !now {
            write_flags(&mut self.a, Host::Sub);
            self.host = Some(Host::Sub);
        }
        [
            0,
            0,
            cond::HI,
            cond::LS,
            cond::CS,
            cond::CC,
            cond::NE,
            cond::EQ,
            cond::VC,
            cond::VS,
            cond::PL,
            cond::MI,
            cond::GE,
            cond::LT,
            cond::GT,
            cond::LE,
        ][usize::from(cc & 15)]
    }

    /// `d = a op b`, its bits above the size unspecified. Loses T0 and T1; `b` is not T0.
    pub(super) fn alu(&mut self, op: AluOp, d: R, a: R, b: Operand, size: Size, fl: u8) {
        let sub = matches!(op, AluOp::Sub | AluOp::Cmp);
        if op != AluOp::Add && !sub {
            let b = self.in_reg(b, T1);
            let op = match op {
                AluOp::And if size == Size::L && fl & F_NZVC != 0 => {
                    self.a.rrr(Rrr::Ands, d, a, b);
                    return self.keep_flags(Host::Logic, fl);
                }
                AluOp::And => Rrr::And,
                AluOp::Or => Rrr::Orr,
                _ => Rrr::Eor,
            };
            self.a.rrr(op, d, a, b);
            return self.flags_of(d, size, fl);
        }
        if fl == 0 {
            if op != AluOp::Cmp {
                match b {
                    Operand::Imm(v) => self.add(d, a, if sub { v.wrapping_neg() } else { v }),
                    Operand::Reg(b) => self.a.rrr(if sub { Rrr::Sub } else { Rrr::Add }, d, a, b),
                }
            }
            return;
        }
        let d = if op == AluOp::Cmp { ZR } else { d };
        let set = if sub { Rrr::Subs } else { Rrr::Adds };
        // At the top of the word the host's carry and sign are the guest's.
        let sh = size.shift();
        let mut a = a;
        if sh != 0 {
            self.a.lsl(T0, a, sh);
            a = T0;
        }
        match b {
            Operand::Imm(v) if v << sh < 4096 && sub => self.a.subsi(d, a, v << sh),
            Operand::Imm(v) if v << sh < 4096 => self.a.addsi(d, a, v << sh),
            Operand::Imm(v) => {
                self.a.movi(T1, v << sh);
                self.a.rrr(set, d, a, T1);
            }
            Operand::Reg(b) => self.a.rrr_lsl(set, d, a, b, sh),
        }
        self.keep_flags(if sub { Host::Sub } else { Host::Add }, fl);
        if sh != 0 && op != AluOp::Cmp {
            self.a.lsr(d, d, sh);
        }
    }
    /// An ALU op on guest register `d`.
    pub(super) fn alu_to(&mut self, op: AluOp, d: R, b: Operand, size: Size, fl: u8) {
        if size == Size::L {
            self.alu(op, d, d, b, size, fl);
        } else {
            self.alu(op, S, d, b, size, fl);
            if op != AluOp::Cmp {
                self.set(d, S, size);
            }
        }
    }

    /// ADDX.L or SUBX.L, but for Z.
    pub(super) fn alu_with_x(&mut self, sub: bool, d: R, s: R) {
        // The host's carry in is no borrow for a subtraction.
        if sub {
            self.a.rrr(Rrr::Subs, ZR, ZR, X);
            self.a.rr(Rr::Sbcs, d, d, s);
        } else {
            self.a.subsi(ZR, X, 1);
            self.a.rr(Rr::Adcs, d, d, s);
        }
    }

    /// On to the address in T1.
    pub(super) fn jump(&mut self) {
        self.a.ubfx(T0, T1, 1, JUMP_BITS);
        self.a
            .addx_lsl(T0, JUMPS, T0, size_of::<Jump>().trailing_zeros());
        self.a.load(Width::W, T2, T0, field(offset_of!(Jump, pc)));
        self.a.rrr(Rrr::Subs, ZR, T2, T1);
        self.a.b_cond(cond::NE, self.leave);
        self.a.load(Width::X, T0, T0, field(offset_of!(Jump, code)));
        self.a.br(T0);
    }
}

/// The code that all blocks share, and where it ends.
pub(crate) fn stubs(words: &mut [Unit]) -> (Stubs, usize) {
    const SAVED: [(R, R); 6] = [(29, 30), (27, 28), (25, 26), (23, 24), (21, 22), (19, 20)];
    const REGS: u32 = field(offset_of!(CpuState, r));
    const PC: u32 = field(offset_of!(CpuState, pc));
    const CPU: u32 = field(offset_of!(Context, cpu));

    fn load_regs(a: &mut Asm, cpu: R) {
        for r in (0..16).step_by(2) {
            a.load_pair(r, r + 1, cpu, REGS + 4 * r);
        }
    }
    fn store_regs(a: &mut Asm, cpu: R) {
        for r in (0..16).step_by(2) {
            a.store_pair(r, r + 1, cpu, REGS + 4 * r);
        }
    }
    let mut a = Asm::new(words, 1); // no code is at 0
    let mut s = Stubs {
        enter: a.at(),
        ..Stubs::default()
    };
    for (t, u) in SAVED {
        a.push_pairx(t, u);
    }
    a.movx(CONTEXT, 0);
    a.movx(T0, 1);
    a.load(Width::X, T1, CONTEXT, CPU);
    a.load(Width::X, TLB, CONTEXT, field(offset_of!(Context, tlb)));
    a.load(Width::X, JUMPS, CONTEXT, field(offset_of!(Context, jumps)));
    a.load(
        Width::W,
        BUDGET,
        CONTEXT,
        field(offset_of!(Context, budget)),
    );
    load_flags(&mut a, T1);
    load_regs(&mut a, T1);
    a.br(T0);

    s.leave = a.at();
    // T1: where the guest is.
    a.load(Width::X, T2, CONTEXT, CPU);
    store_regs(&mut a, T2);
    store_flags(&mut a, T2);
    a.store(Width::W, T1, T2, PC);
    a.store(
        Width::W,
        BUDGET,
        CONTEXT,
        field(offset_of!(Context, budget)),
    );
    for (t, u) in SAVED.into_iter().rev() {
        a.pop_pairx(t, u);
    }
    a.ret();

    s.done = a.at();
    a.rrr(Rrr::Add, BUDGET, BUDGET, T0);
    a.load(Width::X, T2, CONTEXT, CPU);
    a.load(Width::W, T1, T2, PC);
    a.b(s.leave);

    // The two helpers, with T1 and T0 for them, and T0 back.
    for (helper, flags) in [
        (offset_of!(Context, miss), false),
        (offset_of!(Context, call), true),
    ] {
        let at = a.at();
        a.push_pairx(ZR, T3);
        a.load(Width::W, T2, CONTEXT, field(offset_of!(Context, slow)));
        a.rrr(Rrr::Sub, BUDGET, BUDGET, T2);
        a.load(Width::X, T2, CONTEXT, CPU);
        store_regs(&mut a, T2);
        if flags {
            store_flags(&mut a, T2);
        }
        a.movx(0, CONTEXT);
        a.mov(1, T1);
        a.mov(2, T0);
        // A frame that ends the chain, for whatever walks the stack.
        a.addxi(29, SP, 0);
        a.load(Width::X, T0, CONTEXT, field(helper));
        a.blr(T0);
        a.mov(T0, 0);
        a.load(Width::X, T2, CONTEXT, CPU);
        if flags {
            load_flags(&mut a, T2);
        }
        load_regs(&mut a, T2);
        a.pop_pairx(ZR, T3);
        a.ret();
        if flags {
            s.call = at;
        } else {
            s.miss = at;
        }
    }
    debug_assert!(a.fits());
    (s, a.at())
}
