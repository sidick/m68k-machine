//! What aarch64 does in a way of its own. The registers that programs use most, CR, CTR and all but four FPRs are in the
//! host's, by counts over CoreMark, bzip2, the JPEG programs, vbcc and gcc's C++ (docs/jit-plan.md).

use vp_jit::host::{Float, SP};

use super::super::{JUMP_BITS, TLB_BITS};
use super::*;
use crate::fpu::{Arithmetic, ABOVE_WORD};

// Lost at every access.
pub(super) const T0: R = 16;
pub(super) const T1: R = 17;
const T2: R = 29;
const T3: R = 30;
/// Kept over a look for a page.
pub(super) const EA: R = 22;
// Kept.
const CONTEXT: R = 19;
const STATE: R = 20;
const BUDGET: R = 21;

/// Those of floating point, all lost.
const V0: R = 28;
const V1: R = 29;
const V2: R = 30;
const V3: R = 31;

const NONE: R = 0xFF;
/// Where guest registers are. X18 is the system's.
const HOME: [R; GUESTS] = {
    let mut home = [NONE; GUESTS];
    let mut n = 0;
    while n < 15 {
        if n != 2 {
            home[n] = n as R;
        }
        n += 1;
    }
    home[26] = 23;
    home[27] = 2;
    home[28] = 25;
    home[29] = 26;
    home[30] = 27;
    home[31] = 28;
    home[CR] = 24;
    home[CTR] = 15;
    home
};
/// And FPRs: f14 to f17 are the last that compilers take.
const fn home_f(f: usize) -> R {
    match f {
        0..=13 => f as R,
        14..=17 => NONE,
        _ => f as R - 4,
    }
}

const fn field(at: usize) -> u32 {
    at as u32
}
const fn recorded(at: usize) -> u32 {
    (offset_of!(Context, record) + at) as u32
}

/// After a comparison without signs.
pub(super) const LOWER: u32 = cond::CC;
pub(super) const NOT_ABOVE: u32 = cond::LS;
/// After a subtraction.
pub(super) const NO_BORROW: u32 = cond::CS;
pub(super) const DIVISION_TRAPS: bool = false;

pub(super) fn greater(less: Flags) -> u32 {
    if less == LOWER {
        cond::HI
    } else {
        cond::GT
    }
}

pub(super) fn assembler(words: &mut [Unit], at: usize) -> Asm<'_> {
    Asm::new(words, at)
}

// The address is in a register that is kept anyway.
pub(super) fn keep_address(_: &mut Asm) {}
pub(super) fn address_back(_: &mut Asm) {}

/// Instructions to the budget.
pub(super) fn give_back(a: &mut Asm, n: u32) {
    a.addi(BUDGET, BUDGET, n);
}

/// `d = n + v`. Loses T1.
pub(super) fn add(a: &mut Asm, d: R, n: R, v: u32) {
    let minus = v.wrapping_neg();
    if v == 0 {
        a.mov(d, n);
    } else if v < 4096 {
        a.addi(d, n, v);
    } else if minus < 4096 {
        a.subi(d, n, minus);
    } else {
        a.movi(T1, v);
        a.rrr(Rrr::Add, d, n, T1);
    }
}
/// `d = n & v`. Loses T1, unless `v` is a run of ones.
pub(super) fn and(a: &mut Asm, d: R, n: R, v: u32) {
    match run_of_ones(v) {
        Some((lsb, count)) => a.and_bits(d, n, lsb, count),
        None => logic(a, Rrr::And, d, n, v),
    }
}
pub(super) fn or(a: &mut Asm, d: R, n: R, v: u32) {
    match run_of_ones(v) {
        Some((lsb, count)) => a.orr_bits(d, n, lsb, count),
        None => logic(a, Rrr::Orr, d, n, v),
    }
}
pub(super) fn xor(a: &mut Asm, d: R, n: R, v: u32) {
    match run_of_ones(v) {
        Some((lsb, count)) => a.eor_bits(d, n, lsb, count),
        None => logic(a, Rrr::Eor, d, n, v),
    }
}
fn logic(a: &mut Asm, op: Rrr, d: R, n: R, v: u32) {
    // T3, as `n` can be T1.
    a.movi(T3, v);
    a.rrr(op, d, n, T3);
}

impl Lower<'_, '_> {
    /// The ways out, and then the head: is it valid, does it fit in the budget, and is the mode right for its arithmetic?
    pub(super) fn begin(&mut self, count: u32, number: usize, pc: u32, arithmetic: bool) {
        let a = &mut self.a;
        self.over = a.at();
        a.addi(BUDGET, BUDGET, count);
        self.stale = a.at();
        a.movi2(T1, pc);
        self.leave = a.at();
        a.b(self.stubs.leave);
        self.head = a.at();
        let valid = field(offset_of!(Context, valid)) + number as u32;
        a.addxi_high(T0, CONTEXT, valid & !4095);
        a.load(Width::B, T0, T0, valid & 4095);
        a.cbz(T0, self.stale);
        a.subsi(BUDGET, BUDGET, count);
        a.b_cond(cond::MI, self.over);
        if arithmetic {
            a.load(Width::W, T0, STATE, field(offset_of!(PpcState, fpscr)));
            a.movi(T1, MODE);
            a.rrr(Rrr::And, T0, T0, T1);
            a.movi(T1, GOOD);
            a.rrr(Rrr::Subs, ZR, T0, T1);
            a.b_cond(cond::NE, self.over);
        }
    }

    // Guest registers.

    /// The register that has `g`: its own, or `spare`.
    pub(super) fn get(&mut self, g: G, spare: R) -> R {
        if HOME[g] != NONE {
            return HOME[g];
        }
        self.a.load(Width::W, spare, STATE, offset(g));
        spare
    }
    /// Where to compute `g`, for [`Self::put`].
    pub(super) fn to(&mut self, g: G, spare: R) -> R {
        if HOME[g] != NONE {
            HOME[g]
        } else {
            spare
        }
    }
    /// The host's flags stay.
    pub(super) fn put(&mut self, g: G, from: R) {
        if HOME[g] != NONE {
            self.a.mov(HOME[g], from);
        } else {
            self.a.store(Width::W, from, STATE, offset(g));
        }
    }
    fn get_f(&mut self, f: usize, spare: R) -> R {
        if home_f(f) != NONE {
            return home_f(f);
        }
        self.a.load_f(spare, STATE, offset_f(f));
        spare
    }
    fn to_f(&self, f: usize, spare: R) -> R {
        match home_f(f) {
            NONE => spare,
            home => home,
        }
    }
    fn put_f(&mut self, f: usize, from: R) {
        if home_f(f) != NONE {
            self.a.mov_f(home_f(f), from);
        } else {
            self.a.store_f(from, STATE, offset_f(f));
        }
    }

    // Integers.

    /// The host's flags are those of `v` less `with`. Loses T1.
    pub(super) fn compare_with(&mut self, v: R, with: u32) {
        let minus = with.wrapping_neg();
        if with < 4096 {
            self.a.subsi(ZR, v, with);
        } else if minus < 4096 {
            self.a.addsi(ZR, v, minus);
        } else {
            self.a.movi(T1, with);
            self.a.rrr(Rrr::Subs, ZR, v, T1);
        }
    }
    /// `d = n + m + CA`, or `n - m - 1 + CA`, `m` being 0 if there is none. Returns the host's condition for the new CA.
    pub(super) fn extended(&mut self, subtract: bool, d: u8, n: u8, m: Option<u8>) -> u32 {
        let xer = self.get(XER, T3);
        self.a.ubfx(T3, xer, CA_BIT, 1);
        let x = self.get(n.into(), T0);
        let y = m.map_or(ZR, |m| self.get(m.into(), T1));
        let to = self.to(d.into(), T0);
        self.a.subsi(ZR, T3, 1);
        let op = if subtract { Rr::Sbcs } else { Rr::Adcs };
        self.a.rr(op, to, x, y);
        self.put(d.into(), to);
        cond::CS
    }
    /// SO into the lowest bit of T0.
    pub(super) fn add_so(&mut self) {
        let xer = self.get(XER, T1);
        self.a.lsr(T1, xer, SO_BIT);
        self.a.rrr(Rrr::Orr, T0, T0, T1);
    }
    /// CTR less 1, and the host's flags for whether it is 0.
    pub(super) fn count_down(&mut self) {
        let ctr = self.get(CTR, T0);
        self.a.subsi(ctr, ctr, 1);
        self.put(CTR, ctr);
    }
    /// On to the address in T1.
    pub(super) fn jump(&mut self) {
        let a = &mut self.a;
        a.load(Width::X, T2, CONTEXT, field(offset_of!(Context, jumps)));
        a.ubfx(T0, T1, 2, JUMP_BITS);
        a.addx_lsl(T0, T2, T0, size_of::<Jump>().trailing_zeros());
        a.load(Width::W, T2, T0, field(offset_of!(Jump, pc)));
        a.rrr(Rrr::Subs, ZR, T2, T1);
        a.b_cond(cond::NE, self.leave);
        a.load(Width::X, T0, T0, field(offset_of!(Jump, code)));
        a.br(T0);
    }

    // Memory.

    pub(super) fn address(&mut self, base: Option<G>, disp: u32) {
        self.addr = match base {
            None => {
                self.a.movi(EA, disp);
                EA
            }
            Some(g) => {
                let r = self.get(g, EA);
                if disp == 0 {
                    r
                } else {
                    add(&mut self.a, EA, r, disp);
                    EA
                }
            }
        };
    }
    pub(super) fn address_indexed(&mut self, base: Option<G>, index: G) {
        let x = self.get(index, EA);
        self.addr = match base {
            None => x,
            Some(g) => {
                let r = self.get(g, T0);
                self.a.rrr(Rrr::Add, EA, r, x);
                EA
            }
        };
    }
    /// Down to a multiple of `size`.
    pub(super) fn align_address(&mut self, size: u32) {
        let bits = size.trailing_zeros();
        self.a.and_bits(EA, self.addr, bits, 32 - bits);
        self.addr = EA;
    }
    /// Find the page of the `last + 1` bytes at the address: T2 plus that is the host's address of them.
    pub(super) fn page_of(&mut self, last: u32, write: bool) {
        let addr = self.addr;
        let a = &mut self.a;
        let again = a.at();
        const TLB: u32 = field(offset_of!(Context, tlb));
        let tag = if write {
            offset_of!(Entry, write)
        } else {
            offset_of!(Entry, read)
        };
        a.ubfx(T0, addr, 12, TLB_BITS);
        a.addx_lsl(T0, CONTEXT, T0, size_of::<Entry>().trailing_zeros());
        a.load(Width::W, T2, T0, TLB + field(tag));
        let mut end = addr;
        if last != 0 {
            a.addi(T3, addr, last);
            end = T3;
        }
        a.and_bits(T3, end, 12, 20);
        a.rrr(Rrr::Subs, ZR, T2, T3);
        self.cold_if(
            cond::NE,
            Try::Page(last << 1 | u32::from(write), again, addr),
        );
        self.a
            .load(Width::X, T2, T0, TLB + field(offset_of!(Entry, offset)));
    }
    fn swap(&mut self, d: R, s: R, size: Width) {
        match size {
            Width::B => self.a.mov(d, s),
            Width::H => self.a.rev16(d, s),
            _ => self.a.rev(d, s),
        }
    }
    pub(super) fn load(&mut self, g: G, size: Width, what: What) {
        let d = self.to(g, T0);
        self.a.load_at(size, d, T2, self.addr);
        if what != What::Reversed && size != Width::B {
            self.swap(d, d, size);
        }
        if what == What::Signed {
            self.a.sbfx(d, d, 0, 16);
        }
        self.put(g, d);
    }
    pub(super) fn store(&mut self, g: G, size: Width, what: What) {
        let mut v = self.get(g, T0);
        if what != What::Reversed && size != Width::B {
            self.swap(T0, v, size);
            v = T0;
        }
        self.a.store_at(size, v, T2, self.addr);
    }
    /// All registers from `first` on.
    pub(super) fn each_word(&mut self, first: G, store: bool) {
        self.a.addx_uxtw(T2, T2, self.addr);
        for g in first..32 {
            let at = 4 * (g - first) as u32;
            if store {
                let v = self.get(g, T0);
                self.a.rev(T0, v);
                self.a.store(Width::W, T0, T2, at);
            } else {
                let d = self.to(g, T0);
                self.a.load(Width::W, d, T2, at);
                self.a.rev(d, d);
                self.put(g, d);
            }
        }
    }
    pub(super) fn clear(&mut self, bytes: u32) {
        self.a.addx_uxtw(T2, T2, self.addr);
        for at in (0..bytes).step_by(8) {
            self.a.store(Width::X, ZR, T2, at);
        }
    }
    /// The address into `g`.
    pub(super) fn update(&mut self, g: G) {
        self.put(g, self.addr);
    }

    // Floating point.

    pub(super) fn load_float(&mut self, f: usize, single: bool) {
        let d = self.to_f(f, V0);
        let a = &mut self.a;
        a.load_f_at(single, V0, T2, self.addr);
        a.rev_f(single, if single { V0 } else { d }, V0);
        if single {
            // It would make a signaling NaN a quiet one. The interpreter then loads it into the same register.
            a.to_double(d, V0);
            a.cmp_f(d, d);
            self.unless(cond::VS);
            self.singles |= 1 << f;
        } else {
            self.singles &= !(1 << f);
        }
        self.put_f(f, d);
    }
    pub(super) fn store_float(&mut self, f: usize, single: bool) {
        let v = self.get_f(f, V1);
        let known = self.singles >> f & 1 != 0;
        let a = &mut self.a;
        if single {
            // The bits that `stfs` stores are this number's, if it is one of single precision.
            a.to_single(V0, v);
            if known {
                a.cmp_f(v, v);
                self.unless(cond::VS);
            } else {
                a.to_double(V2, V0);
                a.cmp_f(V2, v);
                self.unless(cond::NE);
            }
        }
        let a = &mut self.a;
        a.rev_f(single, V0, if single { V0 } else { v });
        a.store_f_at(single, V0, T2, self.addr);
    }
    pub(super) fn move_float(&mut self, kind: Kind, d: usize, b: usize) {
        let s = self.get_f(b, V0);
        let to = self.to_f(d, V0);
        match kind {
            Kind::Fneg => self.a.neg_f(to, s),
            Kind::Fabs => self.a.abs_f(to, s),
            _ => return self.put_f(d, s),
        }
        self.put_f(d, to);
    }
    pub(super) fn compare_float(&mut self, i: &IrInstr) {
        let (x, y) = (self.get_f(i.a.into(), V1), self.get_f(i.b.into(), V2));
        self.a.cmp_f(x, y);
        self.unless(cond::VS);
        self.relation(cond::MI, Known::Nothing);
        self.a.orr_bits(T1, T0, COMPARED.trailing_zeros(), 1);
        self.a.store(
            Width::W,
            T1,
            CONTEXT,
            recorded(offset_of!(Record, compared)),
        );
        self.insert(i.d.into());
    }
    /// `fctiwz`.
    pub(super) fn convert_to_word(&mut self, i: &IrInstr) {
        let y = self.get_f(i.b.into(), V1);
        self.a.truncate(T0, y);
        self.a.cmpx_sxtw(T0, T0);
        self.unless(cond::NE);
        self.a.cmp_f(y, y);
        self.unless(cond::VS);
        let a = &mut self.a;
        a.store_f(y, CONTEXT, recorded(offset_of!(Record, operands)));
        a.movi(T1, WORD);
        a.store(Width::W, T1, CONTEXT, recorded(offset_of!(Record, kind)));
        a.movi(T1, (ABOVE_WORD >> 32) as u32);
        a.lslx(T1, T1, 32);
        a.addx_uxtw(T0, T1, T0);
        let d = self.to_f(i.d.into(), V0);
        self.a.f_of_bits(d, T0);
        self.put_f(i.d.into(), d);
    }

    /// The interpreter gets the instruction if `f` is no number of single precision. After that it leaves, as from here on
    /// `f` is taken for one.
    fn need_single(&mut self, f: usize) {
        if self.singles >> f & 1 != 0 {
            return;
        }
        let x = self.get_f(f, V1);
        self.a.to_single(V0, x);
        self.a.to_double(V0, V0);
        self.a.cmp_f(V0, x);
        self.unless(cond::NE);
        self.leave_after_that();
        self.singles |= 1 << f;
    }

    /// An operation, and its number on [`Record`] if it has to go there.
    pub(super) fn calculate(
        &mut self,
        i: &IrInstr,
        operation: Arithmetic,
        single: bool,
        record: Option<u32>,
    ) -> Lowered {
        use Arithmetic as A;
        let (fa, fb, fc) = (usize::from(i.a), usize::from(i.b), usize::from(i.c));
        // Those it has, and those of which one is 0 if the result is without having been rounded to that.
        let (operands, zero): (&[usize], _) = match operation {
            A::Add | A::Subtract => (&[fa, fb], Try::Zero(None, single, 0)),
            A::Multiply => (&[fa, fc], Try::Zero(Some([fa, fc]), single, 0)),
            A::Divide => (&[fa, fb], Try::Zero(Some([fa, fa]), single, 0)),
            A::Round => (&[fb], Try::Zero(Some([fb, fb]), single, 0)),
            // The sign of 0 is another if both operands are negated and not the result.
            A::MultiplyAdd { negate: true, .. } => (&[fa, fb, fc], Try::Nothing),
            A::MultiplyAdd { .. } => (&[fa, fb, fc], Try::Zero(Some([fa, fc]), single, 0)),
            A::SquareRoot => return Err(Call),
        };
        if single && operation != A::Round {
            for &f in operands {
                self.need_single(f);
            }
        }
        match operation {
            A::Round => {
                let y = self.get_f(fb, V1);
                self.a.to_single(V0, y);
            }
            A::MultiplyAdd { subtract, negate } => {
                let (mut x, mut y, mut z) =
                    (self.get_f(fa, V1), self.get_f(fb, V2), self.get_f(fc, V3));
                if single {
                    // Rounding it twice would not do, as it does for the others.
                    self.a.to_single(V1, x);
                    self.a.to_single(V2, y);
                    self.a.to_single(V3, z);
                    (x, y, z) = (V1, V2, V3);
                }
                self.a.fused(single, subtract, negate, V0, x, z, y);
            }
            _ => {
                let (op, second) = match operation {
                    A::Add => (Float::Add, fb),
                    A::Subtract => (Float::Sub, fb),
                    A::Multiply => (Float::Mul, fc),
                    _ => (Float::Div, fb),
                };
                let (x, y) = (self.get_f(fa, V1), self.get_f(second, V2));
                self.a.arithmetic(op, V0, x, y);
                if single {
                    self.a.to_single(V0, V0);
                }
            }
        }
        // By its exponent a normal number, and not the smallest: see `accept` in `run.rs`.
        let a = &mut self.a;
        a.bits_of_f(single, T0, V0);
        let normal = if single {
            a.ubfx(T0, T0, 23, 8);
            0xFD
        } else {
            a.ubfxx(T0, T0, 52, 11);
            0x7FD
        };
        a.subi(T0, T0, 2);
        a.subsi(ZR, T0, normal);
        let good = a.at() + 1;
        let zero = match zero {
            Try::Zero(operands, single, _) => Try::Zero(operands, single, good),
            other => other,
        };
        self.cold_if(cond::CS, zero);
        if self.a.at() != good {
            self.a.fail();
        }
        if single {
            self.a.to_double(V0, V0);
        }
        if let Some(kind) = record {
            const OPERANDS: u32 = recorded(offset_of!(Record, operands));
            let used = |f| {
                if operands.contains(&f) {
                    f
                } else {
                    operands[0]
                }
            };
            let (x, y) = (self.get_f(used(fa), V1), self.get_f(used(fb), V2));
            self.a.store_pair_f(x, y, CONTEXT, OPERANDS);
            let z = self.get_f(used(fc), V1);
            self.a.store_pair_f(z, V0, CONTEXT, OPERANDS + 16);
            self.a.movi(T0, kind);
            self.a
                .store_pair(T0, ZR, CONTEXT, recorded(offset_of!(Record, kind)));
        }
        self.put_f(i.d.into(), V0);
        Ok(())
    }
    /// The result in V0 is good if it is 0, and one of these operands too, if any: on at `good` then.
    pub(super) fn if_zero(&mut self, operands: Option<[usize; 2]>, single: bool, good: usize) {
        self.a.cmp_f_zero(single, V0);
        let Some(operands) = operands else {
            return self.a.b_cond(cond::EQ, good);
        };
        let site = self.a.at();
        self.a.b_cond(cond::NE, site);
        for f in operands {
            let x = self.get_f(f, V1);
            self.a.cmp_f_zero(false, x);
            self.a.b_cond(cond::EQ, good);
        }
        self.a.aim(site, self.a.at());
    }
}

const _: () = assert!(
    offset_of!(Record, result) == offset_of!(Record, operands) + 24
        && offset_of!(Record, compared) == offset_of!(Record, kind) + 4
);

/// The code that all blocks share, and where it ends.
pub(crate) fn stubs(words: &mut [Unit]) -> (Stubs, usize) {
    const SAVED: [(R, R); 6] = [(29, 30), (27, 28), (25, 26), (23, 24), (21, 22), (19, 20)];
    const BUDGET_AT: u32 = field(offset_of!(Context, budget));
    const PC: u32 = field(offset_of!(PpcState, pc));

    /// All guest registers that have places, from or to the state.
    fn registers(a: &mut Asm, load: bool) {
        let mut g = 0;
        while g < GUESTS {
            let (r, at) = (HOME[g], offset(g));
            if r == NONE {
                g += 1;
            } else if g < 31 && HOME[g + 1] != NONE {
                let other = HOME[g + 1];
                if load {
                    a.load_pair(r, other, STATE, at);
                } else {
                    a.store_pair(r, other, STATE, at);
                }
                g += 2;
            } else {
                if load {
                    a.load(Width::W, r, STATE, at);
                } else {
                    a.store(Width::W, r, STATE, at);
                }
                g += 1;
            }
        }
        for f in (0..32).step_by(2).filter(|&f| home_f(f) != NONE) {
            let (r, other) = (home_f(f), home_f(f + 1));
            if load {
                a.load_pair_f(r, other, STATE, offset_f(f));
            } else {
                a.store_pair_f(r, other, STATE, offset_f(f));
            }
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
    for t in [8, 10, 12, 14] {
        a.push_pair_f(t, t + 1);
    }
    a.movx(CONTEXT, 0);
    a.movx(T0, 1);
    a.load(Width::X, STATE, CONTEXT, field(offset_of!(Context, state)));
    a.load(Width::W, BUDGET, CONTEXT, BUDGET_AT);
    registers(&mut a, true);
    a.br(T0);

    s.leave = a.at();
    // T1: where the guest is.
    registers(&mut a, false);
    a.store(Width::W, T1, STATE, PC);
    a.store(Width::W, BUDGET, CONTEXT, BUDGET_AT);
    for t in [14, 12, 10, 8] {
        a.pop_pair_f(t, t + 1);
    }
    for (t, u) in SAVED.into_iter().rev() {
        a.pop_pairx(t, u);
    }
    a.ret();

    s.done = a.at();
    a.rrr(Rrr::Add, BUDGET, BUDGET, T0);
    a.load(Width::W, T1, STATE, PC);
    a.b(s.leave);

    // The two helpers, with T1 and T0 for them, and T0 back.
    for helper in [offset_of!(Context, miss), offset_of!(Context, call)] {
        let at = a.at();
        a.push_pairx(ZR, T3);
        registers(&mut a, false);
        a.movx(0, CONTEXT);
        a.mov(1, T1);
        a.mov(2, T0);
        // A frame that ends the chain, for whatever walks the stack.
        a.addxi(29, SP, 0);
        a.load(Width::X, T0, CONTEXT, field(helper));
        a.blr(T0);
        a.mov(T0, 0);
        registers(&mut a, true);
        a.pop_pairx(ZR, T3);
        a.ret();
        if helper == offset_of!(Context, miss) {
            s.miss = at;
        } else {
            s.call = at;
        }
    }
    debug_assert!(a.fits());
    (s, a.at())
}
