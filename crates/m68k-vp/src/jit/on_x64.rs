//! What x86-64 does in a way of its own. Nine of the guest's registers are in the host's, and all else but A, V and T2 is in
//! memory, in [`Context::slots`] (`vp_jit::x64::HOME`). The host's carry is always the guest's, and an op of 8 or 16
//! bits leaves the rest of a register alone, as the 68k's do.

use core::mem::offset_of;

use vp_jit::x64::{Alu, BIAS, H, M, RAX, RBP, RBX, RCX, RDI, RDX, RSI, RSP};

use super::super::JUMP_BITS;
use super::*;
use crate::mmu::{fixed_slot, FIXED_PAGES, NATIVE_BITS};

// What `read_flags` gives.
pub(super) const BIT_V: u32 = 0;
pub(super) const BIT_C: u32 = 8;
/// N is next to it.
pub(super) const BIT_Z: u32 = 14;
pub(super) const BIT_N: u32 = 15;

/// The guest's flags to the host.
pub(super) fn write_flags(a: &mut Asm, _: Host) {
    a.write_flags(FLAGS);
    a.keep();
}

/// In the context.
fn at(field: usize) -> M {
    M::At(RBP, field as i32 - BIAS)
}

/// The host's address of guest register `addr`: T2 plus that.
fn found(a: &mut Asm, addr: R) -> M {
    let addr = a.fetch(addr, RCX);
    M::Ix(RDX, addr, 0, 0)
}

fn swap(a: &mut Asm, h: H, size: Size) {
    match size {
        Size::B => {}
        Size::W => a.swap16(h),
        Size::L => a.bswap(h),
    }
}

/// `v` to `m`, which RCX may be part of.
fn store(a: &mut Asm, v: R, m: M, size: Size) {
    if v == ZR {
        return a.store_i(width(size), 0, m);
    }
    let mut from = a.fetch(v, RAX);
    if size != Size::B {
        a.mov_h(RAX, from);
        from = RAX;
        swap(a, from, size);
    }
    a.store_m(width(size), from, m);
}

impl Lower<'_, '_> {
    /// The ways out, and then the head: is it valid, and does it fit in the budget?
    pub(super) fn begin(&mut self, count: u32, number: usize) {
        let a = &mut self.a;
        let budget = a.place(BUDGET);
        self.over = a.at();
        a.alu_mi(Width::W, Alu::Add, budget, count);
        self.stale = a.at();
        a.movi2(T1, self.pc);
        self.leave = a.at();
        a.b(self.stubs.leave);
        self.head = a.at();
        a.alu_mi(
            Width::B,
            Alu::Cmp,
            at(offset_of!(Context, valid) + number),
            0,
        );
        a.b_cond(cond::EQ, self.stale);
        a.alu_mi(Width::W, Alu::Sub, budget, count);
        a.b_cond(cond::MI, self.over);
    }

    /// Find the page of the `last + 1` bytes at `addr`: T2 plus `addr` is the host's address of them.
    pub(super) fn page_of(&mut self, addr: R, last: u32, write: bool) {
        let retry = self.a.at();
        let known = self
            .known
            .take()
            .filter(|&(r, at)| r == addr && (at & 0xFFF) + last <= 0xFFF);
        let a = &mut self.a;
        let tag = if write {
            offset_of!(NativeEntry, write)
        } else {
            offset_of!(NativeEntry, read)
        } as i32;
        let offset = offset_of!(NativeEntry, offset) as i32;
        let tlb = a.place(TLB);
        if let Some((_, at)) = known {
            let entry = (fixed_slot(at) * size_of::<NativeEntry>()) as i32;
            a.load_m(Width::X, RAX, tlb);
            a.alu_mi(Width::W, Alu::Cmp, M::At(RAX, entry + tag), at & !0xFFF);
            let site = a.at();
            a.b_cond(cond::NE, site);
            a.load_m(Width::X, RDX, M::At(RAX, entry + offset));
            return self.miss(site, retry, addr, last << 1 | write as u32 | FIXED);
        }
        const FIRST: i32 = (FIXED_PAGES * size_of::<NativeEntry>()) as i32;
        const SHIFT: u32 = size_of::<NativeEntry>().trailing_zeros();
        let h = a.fetch(addr, RCX);
        a.mov_h(RAX, h);
        a.shr_h(RAX, 12 - SHIFT);
        a.alu_mi(
            Width::W,
            Alu::And,
            M::R(RAX),
            ((1 << NATIVE_BITS) - 1) << SHIFT,
        );
        a.addx_h(RAX, tlb);
        if last != 0 {
            a.lea(false, RCX, M::At(h, last as i32));
        } else {
            a.mov_h(RCX, h);
        }
        a.alu_mi(Width::W, Alu::And, M::R(RCX), !0xFFF);
        a.alu_mr(Width::W, Alu::Cmp, M::At(RAX, FIRST + tag), RCX);
        let site = a.at();
        a.b_cond(cond::NE, site);
        a.load_m(Width::X, RDX, M::At(RAX, FIRST + offset));
        self.miss(site, retry, addr, last << 1 | write as u32);
    }

    pub(super) fn read_found(&mut self, d: R, addr: R, size: Size) {
        let a = &mut self.a;
        let m = found(a, addr);
        let h = Asm::home(d).unwrap_or(RAX);
        a.load_m(width(size), h, m);
        swap(a, h, size);
        a.settle(d, h);
    }
    pub(super) fn write_found(&mut self, v: R, addr: R, size: Size) {
        let m = found(&mut self.a, addr);
        store(&mut self.a, v, m, size);
    }
    /// The low bits of `v` to T2 plus `at`.
    pub(super) fn store_big(&mut self, v: R, at: u32, size: Size) {
        store(&mut self.a, v, M::At(RDX, at as i32), size);
    }
    /// Guest register `d` from T2 plus `at`, sign-extended.
    pub(super) fn load_big(&mut self, d: R, at: u32, size: Size) {
        let a = &mut self.a;
        let h = Asm::home(d).unwrap_or(RAX);
        a.load_m(width(size), h, M::At(RDX, at as i32));
        swap(a, h, size);
        if size == Size::W {
            a.load_signed(false, Width::H, h, M::R(h));
        }
        a.settle(d, h);
    }

    /// `d = n + v`.
    pub(super) fn add(&mut self, d: R, n: R, v: u32) {
        self.a.addi(d, n, v);
    }
    /// The address `base` plus `x`, extended and scaled as `sc` says, plus `disp`.
    pub(super) fn indexed(&mut self, t: R, base: R, x: R, sc: u8, disp: u32) {
        let a = &mut self.a;
        let x = if sc & 4 == 0 {
            let m = a.place(x);
            a.load_signed(false, Width::H, RCX, m);
            RCX
        } else {
            a.fetch(x, RCX)
        };
        a.add_scaled(t, base, x, sc & 3, disp);
    }

    // Flags.

    /// The host has just set them.
    pub(super) fn keep_flags(&mut self, host: Host, fl: u8) {
        let a = &mut self.a;
        a.keep();
        if fl & F_X != 0 && host != Host::Logic {
            a.cset(X, cond::CS);
        }
        if fl & F_NZVC != 0 {
            a.read_flags(FLAGS);
        }
        self.host = Some(host);
    }
    /// N and Z of `v`, with V and C clear.
    pub(super) fn flags_of(&mut self, v: R, size: Size, fl: u8) {
        if fl & F_NZVC != 0 {
            let a = &mut self.a;
            match a.place(v) {
                M::R(h) => a.test_h(width(size), h, h),
                m => a.alu_mi(width(size), Alu::Cmp, m, 0),
            }
            self.keep_flags(Host::Logic, fl);
        }
    }
    /// The host's condition for the guest's, one of 2 to 15.
    pub(super) fn condition(&mut self, cc: u8) -> u32 {
        if self.host.is_none() || self.a.lost() {
            write_flags(&mut self.a, Host::Logic);
            self.host = Some(Host::Logic);
        }
        [
            0,
            0,
            cond::HI,
            cond::LS,
            cond::CC,
            cond::CS,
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

    /// `d = a op b`, its bits above the size unspecified.
    pub(super) fn alu(&mut self, op: AluOp, d: R, a: R, b: Operand, size: Size, fl: u8) {
        let (host, code) = match op {
            AluOp::Add => (Host::Add, Alu::Add),
            AluOp::Sub => (Host::Sub, Alu::Sub),
            AluOp::Cmp => (Host::Sub, Alu::Cmp),
            AluOp::And => (Host::Logic, Alu::And),
            AluOp::Or => (Host::Logic, Alu::Or),
            _ => (Host::Logic, Alu::Xor),
        };
        let w = width(size);
        let x = &mut self.a;
        if op == AluOp::Cmp {
            if fl == 0 {
                return;
            }
            let a = x.place(a);
            match b {
                Operand::Imm(v) => x.alu_mi(w, code, a, v),
                Operand::Reg(b) => {
                    let b = x.fetch(b, RCX);
                    x.alu_mr(w, code, a, b);
                }
            }
            return self.keep_flags(host, fl);
        }
        if let (ZR, Operand::Reg(b)) = (a, b) {
            // Only NEG has a zero.
            x.fetch_into(b, RAX);
            x.neg_h(w, RAX);
            x.settle(d, RAX);
            return self.keep_flags(host, fl);
        }
        // In place, or in RCX, which no instruction here needs for anything else.
        let to = match Asm::home(d) {
            Some(h) if d == a => h,
            _ => {
                x.fetch_into(a, RCX);
                RCX
            }
        };
        match b {
            Operand::Imm(v) => x.alu_mi(w, code, M::R(to), v),
            Operand::Reg(b) => {
                let b = x.place(b);
                x.alu_rm(w, code, to, b);
            }
        }
        x.settle(d, to);
        if fl != 0 {
            self.keep_flags(host, fl);
        }
    }
    /// An ALU op on guest register `d`.
    pub(super) fn alu_to(&mut self, op: AluOp, d: R, b: Operand, size: Size, fl: u8) {
        self.alu(op, d, d, b, size, fl);
    }
    /// ADDX.L or SUBX.L, but for Z.
    pub(super) fn alu_with_x(&mut self, sub: bool, d: R, s: R) {
        let a = &mut self.a;
        a.fetch_into(d, RCX);
        let (x, s) = (a.place(X), a.place(s));
        a.bit_to_carry(x);
        a.alu_rm(Width::W, if sub { Alu::Sbb } else { Alu::Adc }, RCX, s);
        a.settle(d, RCX);
    }

    /// On to the address in T1.
    pub(super) fn jump(&mut self) {
        const SHIFT: u32 = size_of::<Jump>().trailing_zeros();
        let a = &mut self.a;
        a.fetch_into(T1, RCX);
        // Bit 1 of the address is the lowest of the index.
        a.lea(false, RAX, M::Sc(RCX, SHIFT as u8 - 1, 0));
        a.alu_mi(
            Width::W,
            Alu::And,
            M::R(RAX),
            ((1 << JUMP_BITS) - 1) << SHIFT,
        );
        let jumps = a.place(JUMPS);
        a.addx_h(RAX, jumps);
        a.alu_mr(
            Width::W,
            Alu::Cmp,
            M::At(RAX, offset_of!(Jump, pc) as i32),
            RCX,
        );
        a.b_cond(cond::NE, self.leave);
        a.jmp_m(M::At(RAX, offset_of!(Jump, code) as i32));
    }
}

/// The code that all blocks share, and where it ends. It is called as the C of Unix is.
pub(crate) fn stubs(bytes: &mut [Unit]) -> (Stubs, usize) {
    const SAVED: [H; 6] = [RBP, RBX, 12, 13, 14, 15];
    /// The CPU's state is at T2.
    fn regs(a: &mut Asm, load: bool) {
        for r in 0..16 {
            let m = M::At(RDX, (offset_of!(CpuState, r) + 4 * r as usize) as i32);
            if load {
                let h = Asm::home(r).unwrap_or(RAX);
                a.load_m(Width::W, h, m);
                a.settle(r, h);
            } else {
                let h = a.fetch(r, RAX);
                a.store_m(Width::W, h, m);
            }
        }
    }

    let mut a = Asm::new(bytes, 16); // no code is at 0
    let mut s = Stubs {
        enter: a.at(),
        ..Stubs::default()
    };
    SAVED.into_iter().for_each(|r| a.push(r));
    // Where to begin, and the stack is as calls need it.
    a.push(RSI);
    a.lea(true, RBP, M::At(RDI, BIAS));
    for (field, r) in [
        (offset_of!(Context, tlb), TLB),
        (offset_of!(Context, jumps), JUMPS),
    ] {
        a.load_m(Width::X, RAX, at(field));
        let to = a.place(r);
        a.store_m(Width::X, RAX, to);
    }
    a.load_m(Width::W, RAX, at(offset_of!(Context, budget)));
    a.settle(BUDGET, RAX);
    a.load_m(Width::X, RDX, at(offset_of!(Context, cpu)));
    load_flags(&mut a, T2);
    regs(&mut a, true);
    a.jmp_m(M::At(RSP, 0));

    s.leave = a.at();
    // T1: where the guest is.
    a.load_m(Width::X, RDX, at(offset_of!(Context, cpu)));
    regs(&mut a, false);
    store_flags(&mut a, T2);
    a.store(Width::W, T1, T2, field(offset_of!(CpuState, pc)));
    a.fetch_into(BUDGET, RAX);
    a.store_m(Width::W, RAX, at(offset_of!(Context, budget)));
    a.pop(RCX);
    SAVED.into_iter().rev().for_each(|r| a.pop(r));
    a.ret();

    s.done = a.at();
    let budget = a.place(BUDGET);
    a.fetch_into(T0, RAX);
    a.alu_mr(Width::W, Alu::Add, budget, RAX);
    a.load_m(Width::X, RDX, at(offset_of!(Context, cpu)));
    a.load(Width::W, T1, T2, field(offset_of!(CpuState, pc)));
    a.b(s.leave);

    // The two helpers, with T1 and T0 for them, and T0 back.
    for (helper, flags) in [
        (offset_of!(Context, miss), false),
        (offset_of!(Context, call), true),
    ] {
        let start = a.at();
        a.push(RDX);
        a.load_m(Width::W, RAX, at(offset_of!(Context, slow)));
        a.alu_mr(Width::W, Alu::Sub, budget, RAX);
        a.load_m(Width::X, RDX, at(offset_of!(Context, cpu)));
        regs(&mut a, false);
        if flags {
            store_flags(&mut a, T2);
        }
        a.fetch_into(T1, RSI);
        a.fetch_into(T0, RDX);
        a.lea(true, RDI, M::At(RBP, -BIAS));
        a.call_m(at(helper));
        a.settle(T0, RAX);
        a.load_m(Width::X, RDX, at(offset_of!(Context, cpu)));
        if flags {
            load_flags(&mut a, T2);
        }
        regs(&mut a, true);
        a.pop(RDX);
        a.ret();
        if flags {
            s.call = start;
        } else {
            s.miss = start;
        }
    }
    debug_assert!(a.fits());
    (s, a.at())
}

const _: () = assert!(offset_of!(Context, slots) == 0);
