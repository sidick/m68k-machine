//! What x86-64 does in a way of its own. Nine of the guest's registers and CR are in the host's, and all others are used where
//! they are in [`PpcState`], the FPRs too: the host's instructions take an operand from memory.

use vp_jit::x64::{Alu, Float, Places, H, M, PARITY, RAX, RBP, RBX, RCX, RDI, RDX, RSI, RSP};

use super::super::{JUMP_BITS, TLB_BITS};
use super::*;
use crate::fpu::{Arithmetic, ABOVE_WORD};

/// RBP is this far into [`PpcState`], so that all of the GPRs and half of the FPRs have a short distance.
const BIAS: i32 = 128;
const CONTEXT: H = 12;

/// RDX, which a multiplication or division loses.
pub(super) const T0: R = 0;
// In memory.
pub(super) const T1: R = 1;
pub(super) const EA: R = 2;
const BUDGET: R = 3;
/// r0, and the others after it.
const FIRST: usize = 32;

const PLACES: Places = {
    let mut places = [M::At(CONTEXT, 0); 72];
    places[T0 as usize] = M::R(RDX);
    places[T1 as usize] = slot(0);
    places[EA as usize] = slot(1);
    places[BUDGET as usize] = slot(2);
    let mut g = 0;
    while g < GUESTS {
        places[FIRST + g] = in_state(offset(g));
        g += 1;
    }
    // The busiest: see `on_a64.rs`.
    places[FIRST] = M::R(9);
    places[FIRST + 3] = M::R(RSI);
    places[FIRST + 4] = M::R(RDI);
    places[FIRST + 6] = M::R(8);
    places[FIRST + 8] = M::R(13);
    places[FIRST + 9] = M::R(10);
    places[FIRST + 10] = M::R(11);
    places[FIRST + 11] = M::R(14);
    places[FIRST + 12] = M::R(15);
    places[FIRST + CR] = M::R(RBX);
    places
};

const fn in_state(offset: u32) -> M {
    M::At(RBP, offset as i32 - BIAS)
}
const fn slot(n: usize) -> M {
    M::At(CONTEXT, (offset_of!(Context, slots) + 8 * n) as i32)
}
fn fpr(f: usize) -> M {
    in_state(offset_f(f))
}
fn at(field: usize) -> M {
    M::At(CONTEXT, field as i32)
}
fn record(field: usize) -> M {
    at(offset_of!(Context, record) + field)
}

/// After a comparison without signs, or of floating point.
pub(super) const LOWER: u32 = cond::CS;
pub(super) const NOT_ABOVE: u32 = cond::LS;
/// After a subtraction.
pub(super) const NO_BORROW: u32 = cond::CC;
pub(super) const DIVISION_TRAPS: bool = true;

pub(super) fn greater(less: Flags) -> u32 {
    if less == LOWER {
        cond::HI
    } else {
        cond::GT
    }
}

pub(super) fn assembler(bytes: &mut [Unit], at: usize) -> Asm<'_> {
    Asm::with(bytes, at, &PLACES)
}

/// The address of an access is in RCX, which a call loses.
pub(super) fn keep_address(a: &mut Asm) {
    a.settle(EA, RCX);
}
pub(super) fn address_back(a: &mut Asm) {
    a.fetch_into(EA, RCX);
}

/// Instructions to the budget.
pub(super) fn give_back(a: &mut Asm, n: u32) {
    let budget = a.place(BUDGET);
    a.alu_mi(Width::W, Alu::Add, budget, n);
}

pub(super) fn add(a: &mut Asm, d: R, n: R, v: u32) {
    a.addi(d, n, v);
}
fn logic(a: &mut Asm, op: Alu, d: R, n: R, v: u32) {
    let t = a.home(d).unwrap_or(RAX);
    a.fetch_into(n, t);
    a.alu_mi(Width::W, op, M::R(t), v);
    a.settle(d, t);
}
pub(super) fn and(a: &mut Asm, d: R, n: R, v: u32) {
    logic(a, Alu::And, d, n, v);
}
pub(super) fn or(a: &mut Asm, d: R, n: R, v: u32) {
    logic(a, Alu::Or, d, n, v);
}
pub(super) fn xor(a: &mut Asm, d: R, n: R, v: u32) {
    logic(a, Alu::Xor, d, n, v);
}

/// Where the bytes of an access are, after [`Lower::page_of`].
const FOUND: M = M::Ix(RDX, RCX, 0, 0);

fn swap(a: &mut Asm, h: H, size: Width) {
    match size {
        Width::B => {}
        Width::H => a.swap16(h),
        Width::W => a.bswap(h),
        Width::X => a.bswapx(h),
    }
}

impl Lower<'_, '_> {
    /// The ways out, and then the head: is it valid, does it fit in the budget, and is the mode right for its arithmetic?
    pub(super) fn begin(&mut self, count: u32, number: usize, pc: u32, arithmetic: bool) {
        let a = &mut self.a;
        let budget = a.place(BUDGET);
        self.over = a.at();
        a.alu_mi(Width::W, Alu::Add, budget, count);
        self.stale = a.at();
        a.movi2(T1, pc);
        self.leave = a.at();
        a.b(self.stubs.leave);
        self.head = a.at();
        let valid = at(offset_of!(Context, valid) + number);
        a.alu_mi(Width::B, Alu::Cmp, valid, 0);
        a.b_cond(cond::EQ, self.stale);
        a.alu_mi(Width::W, Alu::Sub, budget, count);
        a.b_cond(cond::MI, self.over);
        if arithmetic {
            a.load_m(Width::W, RAX, in_state(offset_of!(PpcState, fpscr) as u32));
            a.alu_mi(Width::W, Alu::And, M::R(RAX), MODE);
            a.alu_mi(Width::W, Alu::Cmp, M::R(RAX), GOOD);
            a.b_cond(cond::NE, self.over);
        }
    }

    // Guest registers: the assembler knows where they are.

    pub(super) fn get(&mut self, g: G, _: R) -> R {
        (FIRST + g) as R
    }
    pub(super) fn to(&mut self, g: G, _: R) -> R {
        (FIRST + g) as R
    }
    /// The host's flags stay.
    pub(super) fn put(&mut self, g: G, from: R) {
        self.a.mov((FIRST + g) as R, from);
    }

    // Integers.

    /// The host's flags are those of `v` less `with`.
    pub(super) fn compare_with(&mut self, v: R, with: u32) {
        match self.a.place(v) {
            M::R(h) if with == 0 => self.a.test_h(Width::W, h, h),
            m => self.a.alu_mi(Width::W, Alu::Cmp, m, with),
        }
    }
    /// `d = n + m + CA`, or `n - m - 1 + CA`, `m` being 0 if there is none. Returns the host's condition for the new CA.
    pub(super) fn extended(&mut self, subtract: bool, d: u8, n: u8, m: Option<u8>) -> u32 {
        let (xer, d, n) = (
            self.get(XER, T0),
            self.get(d.into(), T0),
            self.get(n.into(), T0),
        );
        let m = m.map(|m| self.get(m.into(), T0));
        let a = &mut self.a;
        a.lsr(T0, xer, CA_BIT);
        if subtract {
            // A borrow is no carry.
            a.eor_bits(T0, T0, 0, 1);
        }
        a.fetch_into(n, RAX);
        let second = match m {
            Some(m) => a.place(m),
            None => {
                a.mov_i(RCX, 0);
                M::R(RCX)
            }
        };
        a.bit_to_carry(M::R(RDX));
        let op = if subtract { Alu::Sbb } else { Alu::Adc };
        a.alu_rm(Width::W, op, RAX, second);
        a.settle(d, RAX);
        if subtract {
            NO_BORROW
        } else {
            cond::CS
        }
    }
    /// SO into the lowest bit of T0.
    pub(super) fn add_so(&mut self) {
        let xer = self.get(XER, T1);
        let a = &mut self.a;
        a.fetch_into(xer, RAX);
        a.shr_h(RAX, SO_BIT);
        a.alu_rm(Width::W, Alu::Or, RDX, M::R(RAX));
    }
    /// CTR less 1, and the host's flags for whether it is 0.
    pub(super) fn count_down(&mut self) {
        let ctr = self.get(CTR, T0);
        let ctr = self.a.place(ctr);
        self.a.alu_mi(Width::W, Alu::Sub, ctr, 1);
    }
    /// On to the address in T1.
    pub(super) fn jump(&mut self) {
        const SCALE: u8 = size_of::<Jump>().trailing_zeros() as u8 - 2;
        let a = &mut self.a;
        a.fetch_into(T1, RAX);
        a.mov_h(RDX, RAX);
        a.alu_mi(Width::W, Alu::And, M::R(RDX), ((1 << JUMP_BITS) - 1) << 2);
        a.load_m(Width::X, RCX, at(offset_of!(Context, jumps)));
        let entry = |field: usize| M::Ix(RCX, RDX, SCALE, field as i32);
        a.alu_mr(Width::W, Alu::Cmp, entry(offset_of!(Jump, pc)), RAX);
        a.b_cond(cond::NE, self.leave);
        a.jmp_m(entry(offset_of!(Jump, code)));
    }

    // Memory.

    pub(super) fn address(&mut self, base: Option<G>, disp: u32) {
        self.addr = EA;
        let Some(g) = base else {
            return self.a.mov_i(RCX, disp);
        };
        let r = self.get(g, EA);
        let h = self.a.fetch(r, RCX);
        self.a.lea(false, RCX, M::At(h, disp as i32));
    }
    pub(super) fn address_indexed(&mut self, base: Option<G>, index: G) {
        self.addr = EA;
        let x = self.get(index, EA);
        self.a.fetch_into(x, RCX);
        if let Some(g) = base {
            let r = self.get(g, EA);
            let m = self.a.place(r);
            self.a.alu_rm(Width::W, Alu::Add, RCX, m);
        }
    }
    /// Down to a multiple of `size`.
    pub(super) fn align_address(&mut self, size: u32) {
        self.a
            .alu_mi(Width::W, Alu::And, M::R(RCX), size.wrapping_neg());
    }
    /// Find the page of the `last + 1` bytes at the address: RDX plus that is the host's address of them.
    pub(super) fn page_of(&mut self, last: u32, write: bool) {
        const TLB: usize = offset_of!(Context, tlb);
        const SHIFT: u32 = size_of::<Entry>().trailing_zeros();
        let a = &mut self.a;
        let again = a.at();
        let tag = if write {
            offset_of!(Entry, write)
        } else {
            offset_of!(Entry, read)
        };
        let entry = |field: usize| M::Ix(CONTEXT, RAX, 0, (TLB + field) as i32);
        a.mov_h(RAX, RCX);
        a.shr_h(RAX, 12 - SHIFT);
        a.alu_mi(
            Width::W,
            Alu::And,
            M::R(RAX),
            ((1 << TLB_BITS) - 1) << SHIFT,
        );
        a.lea(false, RDX, M::At(RCX, last as i32));
        a.alu_mi(Width::W, Alu::And, M::R(RDX), !0xFFF);
        a.alu_mr(Width::W, Alu::Cmp, entry(tag), RDX);
        self.cold_if(cond::NE, Try::Page(last << 1 | u32::from(write), again, EA));
        self.a
            .load_m(Width::X, RDX, entry(offset_of!(Entry, offset)));
    }
    pub(super) fn load(&mut self, g: G, size: Width, what: What) {
        let d = self.get(g, T0);
        let a = &mut self.a;
        let h = a.home(d).unwrap_or(RAX);
        a.load_m(size, h, FOUND);
        if what != What::Reversed {
            swap(a, h, size);
        }
        if what == What::Signed {
            a.load_signed(false, Width::H, h, M::R(h));
        }
        a.settle(d, h);
    }
    pub(super) fn store(&mut self, g: G, size: Width, what: What) {
        let v = self.get(g, T0);
        let a = &mut self.a;
        a.fetch_into(v, RAX);
        if what != What::Reversed {
            swap(a, RAX, size);
        }
        a.store_m(size, RAX, FOUND);
    }
    /// All registers from `first` on.
    pub(super) fn each_word(&mut self, first: G, store: bool) {
        self.a.addx_h(RDX, M::R(RCX));
        for g in first..32 {
            let m = M::At(RDX, 4 * (g - first) as i32);
            let r = self.get(g, T0);
            let a = &mut self.a;
            if store {
                a.fetch_into(r, RAX);
                a.bswap(RAX);
                a.store_m(Width::W, RAX, m);
            } else {
                a.load_m(Width::W, RAX, m);
                a.bswap(RAX);
                a.settle(r, RAX);
            }
        }
    }
    pub(super) fn clear(&mut self, bytes: u32) {
        self.a.addx_h(RDX, M::R(RCX));
        for at in (0..bytes as i32).step_by(8) {
            self.a.store_i(Width::X, 0, M::At(RDX, at));
        }
    }
    /// The address into `g`.
    pub(super) fn update(&mut self, g: G) {
        let r = self.get(g, T0);
        self.a.settle(r, RCX);
    }

    // Floating point, in XMM0 to XMM2.

    pub(super) fn load_float(&mut self, f: usize, single: bool) {
        let a = &mut self.a;
        if single {
            a.load_m(Width::W, RAX, FOUND);
            a.bswap(RAX);
            // It would make a signaling NaN a quiet one.
            a.f_of_bits(true, 0, RAX);
            a.to_double(0, M::R(0));
            a.cmp_f(false, 0, M::R(0));
            self.unless(PARITY);
            self.a.store_f(false, 0, fpr(f));
            self.singles |= 1 << f;
        } else {
            a.load_m(Width::X, RAX, FOUND);
            a.bswapx(RAX);
            a.store_m(Width::X, RAX, fpr(f));
            self.singles &= !(1 << f);
        }
    }
    pub(super) fn store_float(&mut self, f: usize, single: bool) {
        if !single {
            let a = &mut self.a;
            a.load_m(Width::X, RAX, fpr(f));
            a.bswapx(RAX);
            return a.store_m(Width::X, RAX, FOUND);
        }
        // The bits that `stfs` stores are this number's, if it is one of single precision.
        self.a.to_single(0, fpr(f));
        if self.singles >> f & 1 != 0 {
            self.a.cmp_f(true, 0, M::R(0));
        } else {
            self.a.to_double(1, M::R(0));
            self.a.cmp_f(false, 1, fpr(f));
            self.unless(cond::NE);
        }
        self.unless(PARITY);
        let a = &mut self.a;
        a.bits_of_f(true, RAX, 0);
        a.bswap(RAX);
        a.store_m(Width::W, RAX, FOUND);
    }
    pub(super) fn move_float(&mut self, kind: Kind, d: usize, b: usize) {
        let a = &mut self.a;
        a.load_m(Width::X, RDX, fpr(b));
        match kind {
            Kind::Fneg => {
                a.mov_i(RAX, 0x80);
                a.bswapx(RAX); // to the other end
                a.alu_rm(Width::X, Alu::Xor, RDX, M::R(RAX));
            }
            Kind::Fabs => {
                a.lslx(T0, T0, 1);
                a.lsrx(T0, T0, 1);
            }
            _ => {}
        }
        a.store_m(Width::X, RDX, fpr(d));
    }
    pub(super) fn compare_float(&mut self, i: &IrInstr) {
        self.a.load_f(false, 0, fpr(i.a.into()));
        self.a.cmp_f(false, 0, fpr(i.b.into()));
        self.unless(PARITY);
        self.relation(cond::CS, Known::Nothing);
        self.a.lea(false, RAX, M::At(RDX, COMPARED as i32));
        self.a
            .store_m(Width::W, RAX, record(offset_of!(Record, compared)));
        self.insert(i.d.into());
    }
    /// `fctiwz`.
    pub(super) fn convert_to_word(&mut self, i: &IrInstr) {
        let b = fpr(i.b.into());
        // Out of range, or a NaN, it is the lowest number of 64 bits.
        self.a.truncate(RDX, b);
        self.a.cmpx_sxtw(T0, T0);
        self.unless(cond::NE);
        let a = &mut self.a;
        a.load_m(Width::X, RAX, b);
        a.store_m(Width::X, RAX, record(offset_of!(Record, operands)));
        a.store_i(Width::W, WORD, record(offset_of!(Record, kind)));
        a.store_m(Width::W, RDX, M::R(RAX));
        a.mov_i(RDX, (ABOVE_WORD >> 32) as u32);
        a.lslx(T0, T0, 32);
        a.alu_rm(Width::X, Alu::Or, RAX, M::R(RDX));
        a.store_m(Width::X, RAX, fpr(i.d.into()));
    }

    /// The interpreter gets the instruction if `f` is no number of single precision. After that it leaves, as from here on
    /// `f` is taken for one.
    fn need_single(&mut self, f: usize) {
        if self.singles >> f & 1 != 0 {
            return;
        }
        self.a.to_single(0, fpr(f));
        self.a.to_double(0, M::R(0));
        self.a.cmp_f(false, 0, fpr(f));
        self.unless(cond::NE);
        self.leave_after_that();
        self.unless(PARITY);
        self.leave_after_that();
        self.singles |= 1 << f;
    }

    /// An operation, and its number on [`Record`] if it has to go there.
    pub(super) fn calculate(
        &mut self,
        i: &IrInstr,
        operation: Arithmetic,
        single: bool,
        kind: Option<u32>,
    ) -> Lowered {
        use Arithmetic as A;
        let (fa, fb, fc) = (usize::from(i.a), usize::from(i.b), usize::from(i.c));
        // Those it has, and those of which one is 0 if the result is without having been rounded to that.
        let ([a, b, c], zero) = match operation {
            A::Add | A::Subtract => ([true, true, false], Some(None)),
            A::Multiply => ([true, false, true], Some(Some([fa, fc]))),
            A::Divide => ([true, true, false], Some(Some([fa, fa]))),
            A::Round => ([false, true, false], Some(Some([fb, fb]))),
            // The sign of 0 is another if both operands are negated and not the result.
            A::MultiplyAdd { negate, .. } if self.fused => {
                ([true; 3], (!negate).then_some(Some([fa, fc])))
            }
            _ => return Err(Call),
        };
        let operands = [(a, fa), (b, fb), (c, fc)];
        if single && operation != A::Round {
            for (_, f) in operands.into_iter().filter(|o| o.0) {
                self.need_single(f);
            }
        }
        let x = &mut self.a;
        match operation {
            A::Round => x.to_single(0, fpr(fb)),
            A::MultiplyAdd { subtract, negate } => {
                for (n, f) in [(0, fa), (1, fb), (2, fc)] {
                    if single {
                        x.to_single(n, fpr(f));
                    } else {
                        x.load_f(false, n, fpr(f));
                    }
                }
                x.fused(single, subtract, negate, 0, 2, 1);
            }
            _ => {
                let (op, second) = match operation {
                    A::Add => (Float::Add, fb),
                    A::Subtract => (Float::Sub, fb),
                    A::Multiply => (Float::Mul, fc),
                    _ => (Float::Div, fb),
                };
                x.load_f(false, 0, fpr(fa));
                x.arithmetic(false, op, 0, fpr(second));
                // Rounded twice, for single precision, but that is as good as once for these.
                if single {
                    x.to_single(0, M::R(0));
                }
            }
        }
        // By its exponent a normal number, and not the smallest: see `accept` in `run.rs`.
        x.bits_of_f(single, RDX, 0);
        let normal = if single {
            x.ubfx(T0, T0, 23, 8);
            0xFD
        } else {
            x.lsrx(T0, T0, 52);
            x.and_bits(T0, T0, 0, 11);
            0x7FD
        };
        x.lea(false, RAX, M::At(RDX, -2));
        x.alu_mi(Width::W, Alu::Cmp, M::R(RAX), normal);
        self.cold_if(cond::CC, Try::Nothing);
        let good = self.a.at();
        if let (Some(operands), Some(cold)) = (zero, self.cold.get_mut(self.n_cold - 1)) {
            cold.first = Try::Zero(operands, single, good);
        }
        let x = &mut self.a;
        if single {
            x.to_double(0, M::R(0));
        }
        if let Some(kind) = kind {
            let at = offset_of!(Record, operands);
            for (n, (_, f)) in operands.into_iter().enumerate().filter(|o| o.1 .0) {
                x.load_f(false, 1, fpr(f));
                x.store_f(false, 1, record(at + 8 * n));
            }
            x.store_f(false, 0, record(offset_of!(Record, result)));
            x.store_i(Width::W, kind, record(offset_of!(Record, kind)));
            x.store_i(Width::W, 0, record(offset_of!(Record, compared)));
        }
        x.store_f(false, 0, fpr(i.d.into()));
        Ok(())
    }
    /// The result in XMM0 is good if it is 0, and one of these operands too, if any: on at `good` then.
    pub(super) fn if_zero(&mut self, operands: Option<[usize; 2]>, single: bool, good: usize) {
        let a = &mut self.a;
        a.bits_of_f(single, RDX, 0);
        a.lslx(T0, T0, if single { 33 } else { 1 });
        a.tstx(T0);
        let Some(operands) = operands else {
            return a.b_cond(cond::EQ, good);
        };
        let site = a.at();
        a.b_cond(cond::NE, site);
        for f in operands {
            a.load_m(Width::X, RDX, fpr(f));
            a.lslx(T0, T0, 1);
            a.tstx(T0);
            a.b_cond(cond::EQ, good);
        }
        a.aim(site, a.at());
    }
}

/// The code that all blocks share, and where it ends.
pub(crate) fn stubs(bytes: &mut [Unit]) -> (Stubs, usize) {
    const SAVED: [H; 6] = [RBX, RBP, 12, 13, 14, 15];
    let pc = in_state(offset_of!(PpcState, pc) as u32);

    /// All guest registers that have places, from or to the state.
    fn registers(a: &mut Asm, load: bool) {
        for g in 0..GUESTS {
            if let M::R(h) = PLACES[FIRST + g] {
                if load {
                    a.load_m(Width::W, h, in_state(offset(g)));
                } else {
                    a.store_m(Width::W, h, in_state(offset(g)));
                }
            }
        }
    }

    let mut a = assembler(bytes, 16); // no code is at 0
    let mut s = Stubs {
        enter: a.at(),
        ..Stubs::default()
    };
    SAVED.into_iter().for_each(|r| a.push(r));
    // Where to begin, and the stack is as calls need it.
    a.push(RSI);
    a.store_m(Width::X, RDI, M::R(CONTEXT));
    a.load_m(Width::X, RBP, at(offset_of!(Context, state)));
    a.lea(true, RBP, M::At(RBP, BIAS));
    a.load_m(Width::W, RAX, at(offset_of!(Context, budget)));
    a.settle(BUDGET, RAX);
    registers(&mut a, true);
    a.jmp_m(M::At(RSP, 0));

    s.leave = a.at();
    // T1: where the guest is.
    registers(&mut a, false);
    a.fetch_into(T1, RAX);
    a.store_m(Width::W, RAX, pc);
    a.fetch_into(BUDGET, RAX);
    a.store_m(Width::W, RAX, at(offset_of!(Context, budget)));
    a.pop(RCX);
    SAVED.into_iter().rev().for_each(|r| a.pop(r));
    a.ret();

    s.done = a.at();
    let budget = a.place(BUDGET);
    a.alu_mr(Width::W, Alu::Add, budget, RDX);
    a.load_m(Width::W, RAX, pc);
    a.settle(T1, RAX);
    a.b(s.leave);

    // The two helpers, with T1 and T0 for them, and T0 back.
    for helper in [offset_of!(Context, miss), offset_of!(Context, call)] {
        let start = a.at();
        a.push(RAX); // for the stack
        registers(&mut a, false);
        a.fetch_into(T1, RSI);
        a.store_m(Width::X, CONTEXT, M::R(RDI));
        a.call_m(at(helper));
        a.settle(T0, RAX);
        registers(&mut a, true);
        a.pop(RAX);
        a.ret();
        if helper == offset_of!(Context, miss) {
            s.miss = start;
        } else {
            s.call = start;
        }
    }
    debug_assert!(a.fits());
    (s, a.at())
}
