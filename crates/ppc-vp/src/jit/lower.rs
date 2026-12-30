//! From IR to the host's code, by way of `vp-jit`'s macro assembler. What a host does in a way of its own, all of the floating point
//! among it, is in `on_a64.rs` and `on_x64.rs`.
//!
//! The guest's busiest registers have places in the host's for good, and the others are used where they are in [`PpcState`]. CR
//! is always complete, but for a field that the same block writes again before anything can look.
//!
//! As in `run.rs`, an instruction that does not go smoothly has changed nothing, and the interpreter does all of it: **no
//! guest register changes before the instruction's last branch to [`Cold`] code**.

use core::mem::offset_of;

use vp_jit::host::{cond, Asm, Rr, Rrr, Width, R, ZR};
use vp_jit::Unit;

use super::{Called, Context, Entry, Jump, Record, Stubs, COMPARED, GOOD, MODE, RECORDED, WORD};
use crate::cache::MAX_INSNS;
use crate::decode::{Insn, Op};
use crate::exec::{
    BO_ANY_CONDITION, BO_CONDITION, BO_CTR_ZERO, BO_NO_CTR, SPR_CTR, SPR_LR, SPR_XER,
};
use crate::ir::{IrInstr, Kind};
use crate::{PpcState, CACHE_BLOCK};

#[cfg(target_arch = "aarch64")]
#[path = "on_a64.rs"]
mod on;
#[cfg(target_arch = "x86_64")]
#[path = "on_x64.rs"]
mod on;

pub(super) use on::stubs;
use on::{EA, T0, T1};

/// A guest register: these, after r0 to r31.
type G = usize;
const CR: G = 32;
const LR: G = 33;
const CTR: G = 34;
const XER: G = 35;
const GUESTS: usize = 36;

/// Where a guest register is in [`PpcState`].
const fn offset(g: G) -> u32 {
    (match g {
        CR => offset_of!(PpcState, cr),
        LR => offset_of!(PpcState, lr),
        CTR => offset_of!(PpcState, ctr),
        XER => offset_of!(PpcState, xer),
        _ => offset_of!(PpcState, gpr) + 4 * g,
    }) as u32
}
const fn offset_f(f: usize) -> u32 {
    (offset_of!(PpcState, fpr) + 8 * f) as u32
}

const CA_BIT: u32 = crate::XER_CA.trailing_zeros();
const SO_BIT: u32 = crate::XER_SO.trailing_zeros();

/// Each conditional branch, and where the block goes on.
pub(super) const MAX_EXITS: usize = MAX_INSNS as usize + 1;
const MAX_COLD: usize = 256;

/// A block to be translated.
pub(super) struct Source<'a> {
    pub(super) pc: u32,
    pub(super) number: usize,
    pub(super) insns: u32,
    pub(super) ops: &'a [IrInstr],
    /// The host has a fused multiply-add.
    pub(super) fused: bool,
}

pub(super) struct Made {
    pub(super) head: usize,
    pub(super) end: usize,
    /// How many of the interpreter's instructions there are now.
    pub(super) called: usize,
    /// Code that leaves, and for where.
    pub(super) exits: [(u32, u32); MAX_EXITS],
    pub(super) n_exits: usize,
}

/// No template: the interpreter is called.
struct Call;
type Lowered = Result<(), Call>;

/// What to try before the interpreter gets the instruction.
#[derive(Clone, Copy)]
enum Try {
    Nothing,
    /// To find the page, by [`super::find_page`]'s `what`, and look again at this place, for the address in a register.
    Page(u32, usize, R),
    /// Whether the result is 0, and one of these operands, if any: then it is good, and this is where to go on.
    Zero(Option<[usize; 2]>, bool, usize),
}

#[derive(Clone, Copy)]
struct Cold {
    /// The branch taken.
    site: usize,
    first: Try,
    /// The instruction, for the interpreter, how many of the block follow it, and where they go on.
    called: u32,
    after: u32,
    resume: usize,
    /// Leave after it, as what follows takes for granted what is not so.
    leave: bool,
}

/// What is known of a comparison where its result goes into CR.
#[derive(Clone, Copy, PartialEq)]
enum Known {
    Nothing,
    Less,
    Greater,
    Equal,
    NotLess,
    NotGreater,
    NotEqual,
}

/// A branch taken at `site`, with the host's flags of a comparison of which CR field `shift` does not know yet.
#[derive(Clone, Copy)]
struct Taken {
    site: usize,
    to: u32,
    /// Instructions of the block that did not run, which the budget gets back.
    after: u32,
    compared: Option<(u32, Flags, Known)>,
}

/// The host's condition for "less" after a comparison.
type Flags = u32;

/// An access to memory.
#[derive(Clone, Copy)]
struct Access {
    size: Width,
    store: bool,
    what: What,
    update: bool,
    indexed: bool,
}
#[derive(Clone, Copy, PartialEq)]
enum What {
    Integer,
    Signed,
    /// Its bytes are the other way round.
    Reversed,
    Single,
    Double,
}

struct Lower<'a, 'w> {
    a: Asm<'w>,
    stubs: &'a Stubs,
    head: usize,
    /// Two ways out: with all of the budget back, and with all of it still there. The branch at the end of both.
    over: usize,
    stale: usize,
    leave: usize,
    cold: [Cold; MAX_COLD],
    n_cold: usize,
    taken: [Taken; MAX_INSNS as usize],
    n_taken: usize,
    exits: [(u32, u32); MAX_EXITS],
    n_exits: usize,
    /// The FPRs that have a number of single precision, or a NaN.
    singles: u32,
    /// The register that has the address of an access.
    addr: R,
    pc: u32,
    /// Instructions of the block after this one.
    after: u32,
    #[cfg_attr(target_arch = "aarch64", allow(dead_code))]
    fused: bool,
}

/// The run of ones that `v` is, perhaps around the end: its lowest bit's number, and how many.
fn run_of_ones(v: u32) -> Option<(u32, u32)> {
    let count = v.count_ones();
    if count == 0 || count == 32 {
        return None;
    }
    // Where a one follows a zero.
    let low = v & !v.rotate_left(1);
    low.is_power_of_two()
        .then_some((low.trailing_zeros(), count))
}

/// It cannot leave the block or fail, and does not look at CR.
fn is_quiet(kind: Kind) -> bool {
    use Kind as K;
    !matches!(kind, K::Slow | K::SlowFloat | K::Divw | K::Divwu) && (kind as u8) < K::CmpiIf as u8
        || matches!(
            kind,
            K::MoveFromLr
                | K::MoveToLr
                | K::MoveFromCtr
                | K::MoveToCtr
                | K::Fmr
                | K::Fneg
                | K::Fabs
        )
}

/// The CR field that it writes, as its distance from the right.
fn field_written(i: &IrInstr) -> Option<u32> {
    use Kind as K;
    match i.kind {
        K::Record | K::RecordIf => Some(28),
        K::Cmpi | K::Cmpli | K::Cmp | K::Cmpl => Some(i.d.into()),
        K::CmpiIf | K::CmpliIf | K::CmpIf | K::CmplIf => Some(i.d.into()),
        _ => None,
    }
}

/// Whether CR field `shift` is written again before anything can look.
fn is_lost(rest: &[IrInstr], shift: u32) -> bool {
    for i in rest {
        if field_written(i) == Some(shift) {
            return true;
        }
        if !is_quiet(i.kind) {
            return false;
        }
    }
    false
}

/// Whether other arithmetic follows before anything can look at FPSCR. That sets all that is on record, however it goes, as no
/// exception is enabled ([`GOOD`]).
fn is_followed(rest: &[IrInstr]) -> bool {
    for i in rest {
        if RECORDED.iter().any(|r| r.0 == i.kind) {
            return true;
        }
        if !is_quiet(i.kind) {
            return false;
        }
    }
    false
}

/// What `op` does in memory, if there is a template for it.
fn access(op: Op) -> Option<Access> {
    use What::*;
    use Width::{B, H, W, X};
    let (size, store, what, update, indexed) = match op {
        Op::Lwz => (W, false, Integer, false, false),
        Op::Lwzu => (W, false, Integer, true, false),
        Op::Lwzx => (W, false, Integer, false, true),
        Op::Lwzux => (W, false, Integer, true, true),
        Op::Lbz => (B, false, Integer, false, false),
        Op::Lbzu => (B, false, Integer, true, false),
        Op::Lbzx => (B, false, Integer, false, true),
        Op::Lbzux => (B, false, Integer, true, true),
        Op::Lhz => (H, false, Integer, false, false),
        Op::Lhzu => (H, false, Integer, true, false),
        Op::Lhzx => (H, false, Integer, false, true),
        Op::Lhzux => (H, false, Integer, true, true),
        Op::Lha => (H, false, Signed, false, false),
        Op::Lhau => (H, false, Signed, true, false),
        Op::Lhax => (H, false, Signed, false, true),
        Op::Lhaux => (H, false, Signed, true, true),
        Op::Lwbrx => (W, false, Reversed, false, true),
        Op::Lhbrx => (H, false, Reversed, false, true),
        Op::Stw => (W, true, Integer, false, false),
        Op::Stwu => (W, true, Integer, true, false),
        Op::Stwx => (W, true, Integer, false, true),
        Op::Stwux => (W, true, Integer, true, true),
        Op::Stb => (B, true, Integer, false, false),
        Op::Stbu => (B, true, Integer, true, false),
        Op::Stbx => (B, true, Integer, false, true),
        Op::Stbux => (B, true, Integer, true, true),
        Op::Sth => (H, true, Integer, false, false),
        Op::Sthu => (H, true, Integer, true, false),
        Op::Sthx => (H, true, Integer, false, true),
        Op::Sthux => (H, true, Integer, true, true),
        Op::Stwbrx => (W, true, Reversed, false, true),
        Op::Sthbrx => (H, true, Reversed, false, true),
        Op::Lfs => (W, false, Single, false, false),
        Op::Lfsu => (W, false, Single, true, false),
        Op::Lfsx => (W, false, Single, false, true),
        Op::Lfsux => (W, false, Single, true, true),
        Op::Lfd => (X, false, Double, false, false),
        Op::Lfdu => (X, false, Double, true, false),
        Op::Lfdx => (X, false, Double, false, true),
        Op::Lfdux => (X, false, Double, true, true),
        Op::Stfs => (W, true, Single, false, false),
        Op::Stfsu => (W, true, Single, true, false),
        Op::Stfsx => (W, true, Single, false, true),
        Op::Stfsux => (W, true, Single, true, true),
        Op::Stfd => (X, true, Double, false, false),
        Op::Stfdu => (X, true, Double, true, false),
        Op::Stfdx => (X, true, Double, false, true),
        Op::Stfdux => (X, true, Double, true, true),
        _ => return None,
    };
    Some(Access {
        size,
        store,
        what,
        update,
        indexed,
    })
}

fn is_float(insn: Insn) -> bool {
    matches!(insn.0 >> 26, 59 | 63)
}

/// The code for a block, from `at` on. Instructions for the interpreter go into `called` from `n_called` on.
pub(super) fn block(
    words: &mut [Unit],
    at: usize,
    stubs: &Stubs,
    source: Source,
    called: &mut [Called],
    mut n_called: usize,
) -> Option<Made> {
    let Source {
        pc,
        number,
        insns,
        ops,
        fused,
    } = source;
    let mut l = Lower {
        a: on::assembler(words, at),
        stubs,
        head: 0,
        over: 0,
        stale: 0,
        leave: 0,
        cold: [Cold {
            site: 0,
            first: Try::Nothing,
            called: 0,
            after: 0,
            resume: 0,
            leave: false,
        }; MAX_COLD],
        n_cold: 0,
        taken: [Taken {
            site: 0,
            to: 0,
            after: 0,
            compared: None,
        }; MAX_INSNS as usize],
        n_taken: 0,
        exits: [(0, 0); MAX_EXITS],
        n_exits: 0,
        singles: 0,
        addr: EA,
        pc,
        after: 0,
        fused,
    };
    let arithmetic = |i: &IrInstr| i.kind == Kind::Fctiwz || RECORDED.iter().any(|r| r.0 == i.kind);
    l.begin(insns, number, pc, ops.iter().any(arithmetic));
    for (n, i) in ops.iter().enumerate() {
        l.pc = pc.wrapping_add(4 * u32::from(i.at));
        l.after = insns - 1 - u32::from(i.at);
        let (start, cold) = (l.a.at(), l.n_cold);
        // A fused comparison's place in the block is that of its branch, and it does not get here.
        let interpreted = Called {
            insn: i.insn,
            op: i.op,
            float: is_float(i.insn),
            pc: l.pc,
        };
        let done = l.op(i, &ops[n + 1..]);
        if done.is_err() {
            l.a.rewind(start);
            l.n_cold = cold;
            l.singles = 0;
            l.call(n_called as u32);
        }
        if done.is_err() || l.n_cold > cold {
            *called.get_mut(n_called)? = interpreted;
            let (after, resume) = (l.after, l.a.at());
            for c in l.cold.iter_mut().take(l.n_cold).skip(cold) {
                (c.called, c.after, c.resume) = (n_called as u32, after, resume);
            }
            n_called += 1;
        }
    }
    use Kind as K;
    let last = ops.last().map_or(K::Slow, |i| i.kind);
    if !matches!(
        last,
        K::Jump | K::JumpAndLink | K::ToLr | K::ToCtr | K::ToCtrAndLink
    ) {
        l.go(pc.wrapping_add(4 * insns));
    }
    l.taken();
    l.cold();
    l.a.fits().then_some(Made {
        head: l.head,
        end: l.a.at(),
        called: n_called,
        exits: l.exits,
        n_exits: l.n_exits,
    })
}

impl Lower<'_, '_> {
    // Leaving.

    /// On to a known address.
    fn go(&mut self, pc: u32) {
        let site = self.a.at();
        self.a.movi2(T1, pc);
        self.a.b(self.stubs.leave);
        match self.exits.get_mut(self.n_exits) {
            Some(e) => *e = (site as u32, pc),
            None => self.a.fail(),
        }
        self.n_exits += 1;
    }
    /// The interpreter does the instruction.
    fn call(&mut self, called: u32) {
        self.a.movi(T1, called);
        self.a.bl(self.stubs.call);
        let on = self.a.cbz(T0, self.a.at());
        self.a.movi(T0, self.after);
        self.a.b(self.stubs.done);
        self.a.aim(on, self.a.at());
    }
    /// A branch to `to` if `cond`, with what CR does not know yet.
    fn branch(&mut self, cond: u32, to: u32, compared: Option<(u32, Flags, Known)>) {
        let site = self.a.at();
        self.a.b_cond(cond, site);
        match self.taken.get_mut(self.n_taken) {
            Some(t) => {
                *t = Taken {
                    site,
                    to,
                    after: self.after,
                    compared,
                }
            }
            None => self.a.fail(),
        }
        self.n_taken += 1;
    }
    /// The interpreter does the instruction after all if `cond`. Nothing may have changed yet.
    fn unless(&mut self, cond: u32) {
        self.cold_if(cond, Try::Nothing);
    }
    fn cold_if(&mut self, cond: u32, first: Try) {
        let site = self.a.at();
        self.a.b_cond(cond, site);
        match self.cold.get_mut(self.n_cold) {
            Some(c) => {
                *c = Cold {
                    site,
                    first,
                    called: 0,
                    after: 0,
                    resume: 0,
                    leave: false,
                }
            }
            None => return self.a.fail(),
        }
        self.n_cold += 1;
    }

    /// The last branch of those: what follows it takes for granted what is not so.
    fn leave_after_that(&mut self) {
        match self.cold.get_mut(self.n_cold.wrapping_sub(1)) {
            Some(c) => c.leave = true,
            None => self.a.fail(),
        }
    }

    /// What follows the block: the branches taken...
    fn taken(&mut self) {
        for n in 0..self.n_taken.min(self.taken.len()) {
            let t = self.taken[n];
            self.a.aim(t.site, self.a.at());
            if let Some((shift, less, known)) = t.compared {
                self.set_field(shift, less, known);
            }
            if t.after != 0 {
                on::give_back(&mut self.a, t.after);
            }
            self.go(t.to);
        }
    }
    /// ...and what is rare.
    fn cold(&mut self) {
        for n in 0..self.n_cold {
            let c = self.cold[n];
            let a = &mut self.a;
            a.aim(c.site, a.at());
            match c.first {
                Try::Nothing => {}
                Try::Page(what, again, addr) => {
                    on::keep_address(a);
                    a.mov(T1, addr);
                    a.movi(T0, what);
                    a.bl(self.stubs.miss);
                    let none = a.cbz(T0, a.at());
                    on::address_back(a);
                    a.b(again);
                    a.aim(none, a.at());
                }
                Try::Zero(operands, single, good) => self.if_zero(operands, single, good),
            }
            let a = &mut self.a;
            a.movi(T1, c.called);
            a.bl(self.stubs.call);
            if !c.leave {
                a.tst(T0);
                a.b_cond(cond::EQ, c.resume);
            }
            a.movi(T0, c.after);
            a.b(self.stubs.done);
        }
    }

    // CR.

    /// The host's flags are those of a comparison: its relation, as LT, GT, EQ and 0, into T0. Loses T1.
    fn relation(&mut self, less: Flags, known: Known) {
        let a = &mut self.a;
        let one_of = match known {
            Known::Less => return a.movi(T0, 8),
            Known::Greater => return a.movi(T0, 4),
            Known::Equal => return a.movi(T0, 2),
            Known::NotLess => (4, 2, cond::EQ),
            Known::NotGreater => (8, 2, cond::EQ),
            Known::NotEqual | Known::Nothing => (4, 8, less),
        };
        a.movi(T0, one_of.0);
        a.movi(T1, one_of.1);
        a.csel(T0, T1, T0, one_of.2);
        if known == Known::Nothing {
            a.movi(T1, 2);
            a.csel(T0, T1, T0, cond::EQ);
        }
    }
    /// And with SO into its field.
    fn set_field(&mut self, shift: u32, less: Flags, known: Known) {
        self.relation(less, known);
        self.add_so();
        self.insert(shift);
    }
    /// The low four bits of T0 into CR.
    fn insert(&mut self, shift: u32) {
        let cr = self.get(CR, T1);
        self.a.bfi(cr, T0, shift, 4);
        self.put(CR, cr);
    }
    /// The host has just compared, for `i`: that into CR, and the branch if it has one.
    fn compared(&mut self, i: &IrInstr, rest: &[IrInstr], shift: u32, less: Flags) {
        use Kind as K;
        let branches = matches!(
            i.kind,
            K::CmpiIf | K::CmpliIf | K::CmpIf | K::CmplIf | K::RecordIf
        );
        let mut known = Known::Nothing;
        if branches {
            let (bit, set) = (i.c & 3, i.c & 4 != 0);
            let (cond, yes, no) = match bit {
                3 => (less, Known::Less, Known::NotLess),
                2 => (on::greater(less), Known::Greater, Known::NotGreater),
                1 => (cond::EQ, Known::Equal, Known::NotEqual),
                _ => {
                    // SO is not of the comparison.
                    self.set_field(shift, less, known);
                    return self.branch_if(shift, set, i.imm);
                }
            };
            let (cond, yes, no) = if set {
                (cond, yes, no)
            } else {
                (cond ^ 1, no, yes)
            };
            self.branch(cond, i.imm, Some((shift, less, yes)));
            known = no;
        }
        if !is_lost(rest, shift) {
            self.set_field(shift, less, known);
        }
    }
    /// A branch to `to` if bit `bit` of CR is as wanted.
    fn branch_if(&mut self, bit: u32, set: bool, to: u32) {
        let cond = self.test_cr(bit, set);
        self.branch(cond, to, None);
    }
    /// The host's condition for that.
    fn test_cr(&mut self, bit: u32, set: bool) -> u32 {
        let cr = self.get(CR, T0);
        self.a.tst_bits(cr, bit, 1);
        if set {
            cond::NE
        } else {
            cond::EQ
        }
    }

    // XER.

    /// CA from the low bit of T0. Loses T1.
    fn set_ca(&mut self) {
        let xer = self.get(XER, T1);
        self.a.bfi(xer, T0, CA_BIT, 1);
        self.put(XER, xer);
    }

    // Instructions.

    /// `d = a op b`, each of 32 bits.
    fn alu(&mut self, op: Rrr, d: u8, a: u8, b: u8) {
        let (x, y) = (self.get(a.into(), T0), self.get(b.into(), T1));
        let to = self.to(d.into(), T0);
        self.a.rrr(op, to, x, y);
        self.put(d.into(), to);
    }
    /// `d = f(a)`.
    fn change(&mut self, d: u8, a: u8, f: impl FnOnce(&mut Asm, R, R)) {
        let x = self.get(a.into(), T0);
        let to = self.to(d.into(), T0);
        f(&mut self.a, to, x);
        self.put(d.into(), to);
    }
    fn copy(&mut self, d: G, from: G) {
        let x = self.get(from, T0);
        self.put(d, x);
    }

    fn rotate(&mut self, i: &IrInstr) {
        let (by, mask) = (u32::from(i.b), i.imm);
        let right = (32 - by) % 32;
        let run = run_of_ones(mask).filter(|&(lsb, count)| lsb + count <= 32);
        self.change(i.a, i.d, |a, d, s| match run {
            // Shifts, and fields taken out.
            Some((lsb, count)) if by != 0 && lsb == by && lsb + count == 32 => a.lsl(d, s, by),
            Some((0, count)) if by != 0 && right + count == 32 => a.lsr(d, s, right),
            Some((0, count)) if right + count <= 32 => a.ubfx(d, s, right, count),
            _ if by == 0 => on::and(a, d, s, mask),
            _ => {
                a.ror(d, s, right);
                if mask != u32::MAX {
                    on::and(a, d, d, mask);
                }
            }
        });
    }
    fn insert_rotated(&mut self, i: &IrInstr) {
        let (by, mask) = (u32::from(i.b), i.imm);
        let s = self.get(i.d.into(), T0);
        match run_of_ones(mask).filter(|&(lsb, count)| lsb + count <= 32) {
            Some((lsb, count)) => {
                let right = (32 + lsb - by) % 32;
                let mut from = s;
                if right != 0 {
                    self.a.ror(T0, s, right);
                    from = T0;
                }
                let d = self.get(i.a.into(), T1);
                self.a.bfi(d, from, lsb, count);
                self.put(i.a.into(), d);
            }
            None => {
                self.a.ror(T0, s, (32 - by) % 32);
                if mask != u32::MAX {
                    on::and(&mut self.a, T0, T0, mask);
                    let d = self.get(i.a.into(), T1);
                    on::and(&mut self.a, T1, d, !mask);
                    self.a.rrr(Rrr::Orr, T0, T0, T1);
                }
                self.put(i.a.into(), T0);
            }
        }
    }
    /// `srawi`, and `sraw`: CA is whether a negative number has lost ones.
    fn shift_signed(&mut self, i: &IrInstr) {
        let s = self.get(i.d.into(), T0);
        if i.kind == Kind::Srawi {
            let by = u32::from(i.b);
            if by == 0 {
                self.a.mov(T1, s);
                self.a.movi(T0, 0);
            } else {
                self.a.asr(T1, s, by);
                // The sign is among the bits that T1 has above.
                self.a.lsr(EA, T1, 31);
                self.a.tst_bits(s, 0, by);
                self.a.csel(T0, EA, ZR, cond::NE);
            }
            self.put(i.a.into(), T1);
            return self.set_ca();
        }
        let by = self.get(i.b.into(), T1);
        self.a.sextx(T0, s, 32);
        self.a.rrx(Rr::Asr, EA, T0, by);
        self.a.rrx(Rr::Lsl, T1, EA, by);
        self.a.cmpx(T1, T0);
        self.a.cset(T1, cond::NE);
        self.a.lsr(T0, T0, 31);
        self.a.rrr(Rrr::And, T0, T0, T1);
        self.put(i.a.into(), EA);
        self.set_ca();
    }
    fn shift(&mut self, i: &IrInstr) {
        let s = self.get(i.d.into(), T0);
        let by = self.get(i.b.into(), T1);
        // By up to 63 in 64 bits, with zeros above.
        self.a.mov(T0, s);
        let op = if i.kind == Kind::Slw {
            Rr::Lsl
        } else {
            Rr::Lsr
        };
        self.a.rrx(op, T0, T0, by);
        self.put(i.a.into(), T0);
    }
    fn divide(&mut self, i: &IrInstr) {
        let y = self.get(i.b.into(), T1);
        if i.kind == Kind::Divw {
            // By 0, and by -1, which has one quotient that does not fit.
            self.a.addi(T0, y, 1);
            self.compare_with(T0, 1);
            self.unless(on::NOT_ABOVE);
        } else if on::DIVISION_TRAPS {
            self.a.tst(y);
            self.unless(cond::EQ);
        }
        let x = self.get(i.a.into(), T0);
        let d = self.to(i.d.into(), EA);
        let op = if i.kind == Kind::Divw {
            Rr::Sdiv
        } else {
            Rr::Udiv
        };
        self.a.rr(op, d, x, y);
        self.put(i.d.into(), d);
    }
    fn multiply_high(&mut self, i: &IrInstr) {
        let (x, y) = (self.get(i.a.into(), T0), self.get(i.b.into(), T1));
        self.a.mulx(i.kind == Kind::Mulhw, T0, x, y);
        self.a.lsrx(T0, T0, 32);
        self.put(i.d.into(), T0);
    }

    /// `addic` to `subfe`.
    fn with_carry(&mut self, i: &IrInstr) {
        use Kind as K;
        let x = self.get(i.a.into(), T0);
        let carry = match i.kind {
            K::Addic => {
                self.a.movi(T1, i.imm);
                self.add_carry(i.d, x, T1)
            }
            K::Subfic => {
                self.a.movi(T1, i.imm);
                self.subtract_carry(i.d, T1, x)
            }
            K::Addc => {
                let y = self.get(i.b.into(), T1);
                self.add_carry(i.d, x, y)
            }
            K::Subfc => {
                let y = self.get(i.b.into(), T1);
                self.subtract_carry(i.d, y, x)
            }
            K::Addze => self.extended(false, i.d, i.a, None),
            K::Adde => self.extended(false, i.d, i.a, Some(i.b)),
            // `b - a - 1 + CA`
            _ => self.extended(true, i.d, i.b, Some(i.a)),
        };
        self.a.cset(T0, carry);
        self.set_ca();
    }
    /// Returns the host's condition for CA.
    fn add_carry(&mut self, d: u8, x: R, y: R) -> u32 {
        let to = self.to(d.into(), T0);
        self.a.rrr(Rrr::Adds, to, x, y);
        self.put(d.into(), to);
        cond::CS
    }
    fn subtract_carry(&mut self, d: u8, x: R, y: R) -> u32 {
        let to = self.to(d.into(), T0);
        self.a.rrr(Rrr::Subs, to, x, y);
        self.put(d.into(), to);
        on::NO_BORROW
    }

    fn access(&mut self, i: &IrInstr, m: Access) -> Lowered {
        // With update, r0 for rA is an invalid form, and so is rA for rD in a load.
        let load = !m.store && !matches!(m.what, What::Single | What::Double);
        if m.update && (i.a == 0 || load && i.a == i.d) {
            return Err(Call);
        }
        let base = (i.a != 0).then_some(usize::from(i.a));
        if m.indexed {
            self.address_indexed(base, i.b.into());
        } else {
            // Not `imm`, which only the kinds with a register have.
            self.address(base, i.insn.simm());
        }
        self.page_of((1 << m.size as u32) - 1, m.store);
        match (m.what, m.store) {
            (What::Single | What::Double, false) => {
                self.load_float(i.d.into(), m.what == What::Single)
            }
            (What::Single | What::Double, true) => {
                self.store_float(i.d.into(), m.what == What::Single)
            }
            (_, false) => self.load(i.d.into(), m.size, m.what),
            (_, true) => self.store(i.d.into(), m.size, m.what),
        }
        if m.update {
            self.update(i.a.into());
        }
        Ok(())
    }
    /// `lmw` and `stmw`, if it is all on one page.
    fn multiple(&mut self, i: &IrInstr, store: bool) -> Lowered {
        let (first, base) = (usize::from(i.d), usize::from(i.a));
        // Loading rA is an invalid form, and r0 is one if it is all of them.
        if !store && base >= first {
            return Err(Call);
        }
        self.address((base != 0).then_some(base), i.insn.simm());
        self.page_of(4 * (32 - i.d as u32) - 1, store);
        self.each_word(first, store);
        Ok(())
    }

    /// The branches that the IR has no kind for: to LR or CTR, with a condition or a link, or counting.
    fn any_branch(&mut self, i: &IrInstr) -> Lowered {
        let (insn, bo) = (i.insn, i.insn.d());
        let next = self.pc.wrapping_add(4);
        if i.op == Op::Bcctr && bo & BO_NO_CTR == 0 {
            return Err(Call);
        }
        // What is kept over the tests.
        match i.op {
            Op::Bc => {}
            _ => {
                let from = self.get(if i.op == Op::Bclr { LR } else { CTR }, EA);
                self.a.mov(EA, from);
            }
        }
        if insn.lk() {
            self.a.movi(T0, next);
            self.put(LR, T0);
        }
        let mut skips = [None; 2];
        if bo & BO_NO_CTR == 0 {
            self.count_down();
            let site = self.a.at();
            let wanted = if bo & BO_CTR_ZERO != 0 {
                cond::EQ
            } else {
                cond::NE
            };
            self.a.b_cond(wanted ^ 1, site);
            skips[0] = Some(site);
        }
        if bo & BO_ANY_CONDITION == 0 {
            let set = bo & BO_CONDITION != 0;
            let cond = self.test_cr(31 - insn.a() as u32, set);
            let site = self.a.at();
            self.a.b_cond(cond ^ 1, site);
            skips[1] = Some(site);
        }
        if i.op == Op::Bc {
            let base = if insn.aa() { 0 } else { self.pc };
            self.go(base.wrapping_add(insn.bd()));
        } else {
            self.a.mov(T1, EA);
            self.jump();
        }
        for site in skips.into_iter().flatten() {
            self.a.aim(site, self.a.at());
        }
        Ok(())
    }

    fn cr_logic(&mut self, i: &IrInstr) {
        let bit = |n: usize| 31 - n as u32;
        let (d, a, b) = (bit(i.insn.d()), bit(i.insn.a()), bit(i.insn.b()));
        let cr = self.get(CR, EA);
        self.a.lsr(T0, cr, a);
        self.a.lsr(T1, cr, b);
        let (op, negated) = match i.op {
            Op::Crand => (Rrr::And, false),
            Op::Crandc => (Rrr::Bic, false),
            Op::Creqv => (Rrr::Eor, true),
            Op::Crnand => (Rrr::And, true),
            Op::Crnor => (Rrr::Orr, true),
            Op::Cror => (Rrr::Orr, false),
            Op::Crorc => (Rrr::Orn, false),
            _ => (Rrr::Eor, false),
        };
        self.a.rrr(op, T0, T0, T1);
        if negated {
            self.a.eor_bits(T0, T0, 0, 1);
        }
        self.a.bfi(cr, T0, d, 1);
        self.put(CR, cr);
    }

    /// What `run.rs` leaves to `exec.rs`, but is not so rare.
    fn slow(&mut self, i: &IrInstr) -> Lowered {
        let insn = i.insn;
        match i.op {
            Op::Bc | Op::Bclr | Op::Bcctr => self.any_branch(i),
            Op::Crand
            | Op::Crandc
            | Op::Creqv
            | Op::Crnand
            | Op::Crnor
            | Op::Cror
            | Op::Crorc
            | Op::Crxor => {
                self.cr_logic(i);
                Ok(())
            }
            Op::Mcrf => {
                let cr = self.get(CR, T1);
                self.a.lsr(T0, cr, 28 - 4 * insn.crf_s());
                self.insert(28 - 4 * insn.crf_d());
                Ok(())
            }
            Op::Mfcr => {
                self.copy(insn.d(), CR);
                Ok(())
            }
            Op::Mtcrf => {
                let s = self.get(insn.d(), T0);
                let fields = |mask: u32, field: u32| match insn.crm() & 0x80 >> field {
                    0 => mask,
                    _ => mask | 0xF000_0000 >> (4 * field),
                };
                match (0..8).fold(0, fields) {
                    0 => {}
                    u32::MAX => self.put(CR, s),
                    mask => {
                        let cr = self.get(CR, EA);
                        on::and(&mut self.a, T0, s, mask);
                        on::and(&mut self.a, T1, cr, !mask);
                        self.a.rrr(Rrr::Orr, T0, T0, T1);
                        self.put(CR, T0);
                    }
                }
                Ok(())
            }
            Op::Mfspr if insn.spr() == SPR_XER => {
                self.copy(insn.d(), XER);
                Ok(())
            }
            Op::Mtspr if insn.spr() == SPR_XER => {
                let s = self.get(insn.d(), T0);
                on::and(&mut self.a, T0, s, crate::XER_MASK);
                self.put(XER, T0);
                Ok(())
            }
            Op::Mfspr if insn.spr() == SPR_LR => {
                self.copy(insn.d(), LR);
                Ok(())
            }
            Op::Mfspr if insn.spr() == SPR_CTR => {
                self.copy(insn.d(), CTR);
                Ok(())
            }
            // There is nothing to wait for with one thread (docs/powerpc-library-notes.md section 5).
            Op::Sync | Op::Isync | Op::Eieio => Ok(()),
            Op::Dcbst | Op::Dcbf | Op::Dcbt | Op::Dcbtst | Op::Dcba => Ok(()),
            Op::Dcbz => {
                let base = (i.a != 0).then_some(usize::from(i.a));
                self.address_indexed(base, i.b.into());
                self.align_address(CACHE_BLOCK);
                self.page_of(CACHE_BLOCK - 1, true);
                self.clear(CACHE_BLOCK);
                Ok(())
            }
            Op::Lmw => self.multiple(i, false),
            Op::Stmw => self.multiple(i, true),
            _ => match access(i.op) {
                Some(m) => self.access(i, m),
                None => Err(Call),
            },
        }
    }

    fn op(&mut self, i: &IrInstr, rest: &[IrInstr]) -> Lowered {
        use Kind as K;
        match i.kind {
            K::Slow => return self.slow(i),
            K::SlowFloat => return Err(Call),

            K::LoadImmediate => {
                let d = self.to(i.d.into(), T0);
                self.a.movi(d, i.imm);
                self.put(i.d.into(), d);
            }
            K::AddImmediate => self.change(i.d, i.a, |a, d, s| on::add(a, d, s, i.imm)),
            K::Add => self.alu(Rrr::Add, i.d, i.a, i.b),
            K::Subf => self.alu(Rrr::Sub, i.d, i.b, i.a),
            K::Neg => self.change(i.d, i.a, |a, d, s| a.rrr(Rrr::Sub, d, ZR, s)),
            K::Mulli => {
                self.a.movi(T1, i.imm);
                self.change(i.d, i.a, |a, d, s| a.mul(d, s, T1));
            }
            K::Mullw => {
                let y = self.get(i.b.into(), T1);
                self.change(i.d, i.a, |a, d, s| a.mul(d, s, y));
            }
            K::Mulhw | K::Mulhwu => self.multiply_high(i),
            K::Divw | K::Divwu => self.divide(i),
            K::Addic | K::Subfic | K::Addc | K::Adde | K::Addze | K::Subfc | K::Subfe => {
                self.with_carry(i)
            }
            K::OrImmediate if i.imm == 0 => {
                if i.a != i.d {
                    self.copy(i.a.into(), i.d.into());
                }
            }
            K::OrImmediate => self.change(i.a, i.d, |a, d, s| on::or(a, d, s, i.imm)),
            K::XorImmediate => self.change(i.a, i.d, |a, d, s| on::xor(a, d, s, i.imm)),
            K::AndImmediate => self.change(i.a, i.d, |a, d, s| on::and(a, d, s, i.imm)),
            K::And => self.alu(Rrr::And, i.a, i.d, i.b),
            K::Andc => self.alu(Rrr::Bic, i.a, i.d, i.b),
            K::Or if i.d == i.b => {
                if i.a != i.d {
                    self.copy(i.a.into(), i.d.into());
                }
            }
            K::Or => self.alu(Rrr::Orr, i.a, i.d, i.b),
            K::Nor => {
                let (x, y) = (self.get(i.d.into(), T0), self.get(i.b.into(), T1));
                let d = self.to(i.a.into(), T0);
                self.a.rrr(Rrr::Orr, T0, x, y);
                self.a.rrr(Rrr::Orn, d, ZR, T0);
                self.put(i.a.into(), d);
            }
            K::Xor => self.alu(Rrr::Eor, i.a, i.d, i.b),
            K::Extsb => self.change(i.a, i.d, |a, d, s| a.sbfx(d, s, 0, 8)),
            K::Extsh => self.change(i.a, i.d, |a, d, s| a.sbfx(d, s, 0, 16)),
            K::Cntlzw => self.change(i.a, i.d, |a, d, s| a.clz(d, s)),
            K::Rlwinm => self.rotate(i),
            K::Rlwimi => self.insert_rotated(i),
            K::Slw | K::Srw => self.shift(i),
            K::Sraw | K::Srawi => self.shift_signed(i),

            K::Record | K::RecordIf => {
                let v = self.get(i.a.into(), T0);
                self.compare_with(v, 0);
                self.compared(i, rest, 28, cond::LT);
            }
            K::Cmpi | K::CmpiIf | K::Cmpli | K::CmpliIf => {
                let signed = matches!(i.kind, K::Cmpi | K::CmpiIf);
                let v = self.get(i.a.into(), T0);
                let with = if signed { i.insn.simm() } else { i.insn.uimm() };
                self.compare_with(v, with);
                let less = if signed { cond::LT } else { on::LOWER };
                self.compared(i, rest, i.d.into(), less);
            }
            K::Cmp | K::CmpIf | K::Cmpl | K::CmplIf => {
                let signed = matches!(i.kind, K::Cmp | K::CmpIf);
                let (x, y) = (self.get(i.a.into(), T0), self.get(i.b.into(), T1));
                self.a.rrr(Rrr::Subs, ZR, x, y);
                let less = if signed { cond::LT } else { on::LOWER };
                self.compared(i, rest, i.d.into(), less);
            }

            K::MoveFromLr => self.copy(i.d.into(), LR),
            K::MoveToLr => self.copy(LR, i.d.into()),
            K::MoveFromCtr => self.copy(i.d.into(), CTR),
            K::MoveToCtr => self.copy(CTR, i.d.into()),

            K::Fmr | K::Fneg | K::Fabs => {
                self.move_float(i.kind, i.d.into(), i.b.into());
                let single = self.singles >> i.b & 1;
                self.singles = self.singles & !(1 << i.d) | single << i.d;
            }
            K::Fcmp => self.compare_float(i),
            K::Fctiwz => {
                self.convert_to_word(i);
                self.singles &= !(1 << i.d);
            }
            _ if RECORDED.iter().any(|r| r.0 == i.kind) => return self.arithmetic(i, rest),

            K::Jump => self.go(i.imm),
            K::JumpAndLink => {
                self.a.movi(T0, self.pc.wrapping_add(4));
                self.put(LR, T0);
                self.go(i.imm);
            }
            K::IfSet | K::IfClear => self.branch_if(i.a.into(), i.kind == K::IfSet, i.imm),
            K::CountDown => {
                self.count_down();
                self.branch(cond::NE, i.imm, None);
            }
            K::ToLr => {
                let to = self.get(LR, T1);
                self.a.mov(T1, to);
                self.jump();
            }
            K::ToCtr | K::ToCtrAndLink => {
                let to = self.get(CTR, T1);
                self.a.mov(T1, to);
                if i.kind == K::ToCtrAndLink {
                    self.a.movi(T0, self.pc.wrapping_add(4));
                    self.put(LR, T0);
                }
                self.jump();
            }

            // All others are loads and stores.
            _ => {
                let m = access(i.op).ok_or(Call)?;
                return self.access(i, m);
            }
        }
        Ok(())
    }

    /// Floating-point arithmetic, for which FPSCR is computed when it is asked for.
    fn arithmetic(&mut self, i: &IrInstr, rest: &[IrInstr]) -> Lowered {
        let Some(n) = RECORDED.iter().position(|r| r.0 == i.kind) else {
            return Err(Call);
        };
        let (_, operation, single) = RECORDED[n];
        let record = (!is_followed(rest)).then_some(n as u32 + 1);
        self.calculate(i, operation, single, record)?;
        if single {
            self.singles |= 1 << i.d;
        } else {
            self.singles &= !(1 << i.d);
        }
        Ok(())
    }
}
