//! What each instruction does: PEM chapter 8, under the mnemonic in question.

use core::sync::atomic::{fence, Ordering::SeqCst};

use crate::decode::{Insn, Op};
use crate::fpu::{from_single, to_single, Arithmetic};
use crate::{Bus, PpcState, Stop, CACHE_BLOCK, XER_CA, XER_MASK, XER_OV, XER_SO};

/// `BO` bits (PEM 4.2.4.2, table 4-20), as values of the 5-bit field: don't
/// look at the condition; the condition wanted; don't touch CTR; whether CTR
/// must have become 0.
pub(crate) const BO_ANY_CONDITION: usize = 0b10000;
pub(crate) const BO_CONDITION: usize = 0b01000;
pub(crate) const BO_NO_CTR: usize = 0b00100;
pub(crate) const BO_CTR_ZERO: usize = 0b00010;

/// Special-purpose register numbers a user-mode program has here.
pub(crate) const SPR_XER: u32 = 1;
pub(crate) const SPR_LR: u32 = 8;
pub(crate) const SPR_CTR: u32 = 9;
/// The time base's halves, by `mftb`'s numbers. `mfspr` has them too: the
/// manual warns that processors may not tell the two apart (PEM, mftb), and
/// LLVM's assembler writes `mfspr` for a 750.
const SPR_TBL: u32 = 268;
const SPR_TBU: u32 = 269;
const SPR_PVR: u32 = 287;
/// Of the 603e, 604e and 750, among others. HID1 has the clock's multiplier.
const SPR_HID0: u32 = 1008;
const SPR_HID1: u32 = 1009;
/// The bit in a special register's number that makes it a supervisor's (PEM
/// 8.2, mfspr).
const SPR_PRIVILEGED: u32 = 0x10;

/// The machine state register in supervisor mode (PEM 2.3.1): interrupts (EE),
/// floating point (FP), machine checks (ME) and address translation (IR, DR)
/// on, and recoverable (RI).
const MSR_SUPERVISOR: u32 = 0x8000 | 0x2000 | 0x1000 | 0x20 | 0x10 | 0x2;

/// A rotate instruction's mask: ones from bit `mb` to bit `me`, around the end
/// of the word if `mb` is the later.
#[inline]
pub(crate) fn mask(mb: u32, me: u32) -> u32 {
    let from = u32::MAX >> mb;
    let to = u32::MAX << (31 - me);
    if mb <= me {
        from & to
    } else {
        from | to
    }
}

impl PpcState {
    /// For an `mfspr` or `mtspr` of a register that isn't here.
    fn no_such_spr(&self, op: Op, insn: Insn) -> Stop {
        if insn.spr() & SPR_PRIVILEGED != 0 && !self.supervisor {
            Stop::Privileged(op, insn)
        } else {
            Stop::Unsupported(op, insn)
        }
    }

    /// `(rA|0)`: a register, but 0 for r0.
    #[inline]
    fn a_or_zero(&self, insn: Insn) -> u32 {
        match insn.a() {
            0 => 0,
            a => self.gpr[a],
        }
    }

    /// CR bit `bit`, 0 being the most significant.
    #[inline]
    fn cr_bit(&self, bit: usize) -> bool {
        self.cr & (0x8000_0000 >> bit) != 0
    }

    #[inline]
    fn set_cr_bit(&mut self, bit: usize, value: bool) {
        let mask = 0x8000_0000 >> bit;
        self.cr = if value {
            self.cr | mask
        } else {
            self.cr & !mask
        };
    }

    /// Sets the four bits of CR field `field`.
    #[inline]
    pub(crate) fn set_cr_field(&mut self, field: u32, value: u32) {
        let shift = 28 - 4 * field;
        self.cr = self.cr & !(0xF << shift) | value << shift;
    }

    /// Sets CR field `field` to how `a` compares with `b`, and SO.
    #[inline]
    fn compare<T: Ord>(&mut self, field: u32, a: T, b: T) {
        let relation = match a.cmp(&b) {
            core::cmp::Ordering::Less => 0b1000,
            core::cmp::Ordering::Greater => 0b0100,
            core::cmp::Ordering::Equal => 0b0010,
        };
        let so = u32::from(self.xer & XER_SO != 0);
        self.set_cr_field(field, relation | so);
    }

    /// The end of an instruction with an `Rc` bit: `result` into register
    /// `to`, and if asked its comparison with 0 into CR0. After XER is set:
    /// CR0 has the new SO.
    #[inline]
    fn result(&mut self, insn: Insn, to: usize, result: u32) {
        self.gpr[to] = result;
        if insn.rc() {
            self.compare(0, result as i32, 0);
        }
    }

    #[inline]
    fn set_carry(&mut self, carry: bool) {
        self.xer = self.xer & !XER_CA | if carry { XER_CA } else { 0 };
    }

    /// The end of an instruction with an `OE` bit too.
    #[inline]
    fn result_oe(&mut self, insn: Insn, result: u32, overflow: bool) {
        if insn.oe() {
            self.xer = if overflow {
                self.xer | XER_OV | XER_SO
            } else {
                self.xer & !XER_OV
            };
        }
        self.result(insn, insn.d(), result);
    }

    /// `a + b + carry_in`: every add and subtract instruction is this one,
    /// subtraction with the complement of what it takes away.
    #[inline]
    fn add(&mut self, insn: Insn, a: u32, b: u32, carry_in: bool, set_carry: bool) {
        let sum = u64::from(a) + u64::from(b) + u64::from(carry_in);
        let result = sum as u32;
        if set_carry {
            self.set_carry(sum >> 32 != 0);
        }
        // Two of one sign, and a result of the other.
        let overflow = (a ^ result) & (b ^ result) & 0x8000_0000 != 0;
        self.result_oe(insn, result, overflow);
    }

    /// A shift right with sign: `amount` of 32 or more leaves only sign bits.
    /// Carry is whether a negative number lost any ones, for `addze` to make
    /// a division of it.
    #[inline]
    fn shift_right_algebraic(&mut self, insn: Insn, amount: u32) {
        let value = self.gpr[insn.d()] as i32;
        let shifted = i64::from(value) >> amount;
        self.set_carry(value < 0 && shifted << amount != i64::from(value));
        self.result(insn, insn.a(), shifted as u32);
    }

    /// Whether a conditional branch is taken, counting CTR down if its `BO`
    /// says so.
    #[inline]
    fn branch_condition(&mut self, insn: Insn) -> bool {
        let bo = insn.d();
        let ctr_ok = bo & BO_NO_CTR != 0 || {
            self.ctr = self.ctr.wrapping_sub(1);
            (self.ctr == 0) == (bo & BO_CTR_ZERO != 0)
        };
        let condition_ok =
            bo & BO_ANY_CONDITION != 0 || self.cr_bit(insn.a()) == (bo & BO_CONDITION != 0);
        ctr_ok && condition_ok
    }

    /// A load into rD of what `read` finds at `ea`. With `UPDATE`, `ea` goes
    /// into rA, which must then be neither r0 nor rD (an invalid form: which
    /// of the two values would it get?).
    #[inline]
    fn load<const UPDATE: bool>(
        &mut self,
        insn: Insn,
        ea: u32,
        read: impl FnOnce(u32) -> Option<u32>,
    ) -> Result<(), Stop> {
        if UPDATE && (insn.a() == 0 || insn.a() == insn.d()) {
            return Err(Stop::Illegal(insn));
        }
        let value = read(ea).ok_or(Stop::BadAccess {
            addr: ea,
            write: false,
        })?;
        if UPDATE {
            self.gpr[insn.a()] = ea;
        }
        self.gpr[insn.d()] = value;
        Ok(())
    }

    /// A store of rS by `write` at `ea`, with `UPDATE` as for [`Self::load`],
    /// but that rA may be rS: the old value is stored.
    #[inline]
    fn store<const UPDATE: bool>(
        &mut self,
        insn: Insn,
        ea: u32,
        write: impl FnOnce(u32, u32) -> Option<()>,
    ) -> Result<(), Stop> {
        if UPDATE && insn.a() == 0 {
            return Err(Stop::Illegal(insn));
        }
        write(ea, self.gpr[insn.d()]).ok_or(Stop::BadAccess {
            addr: ea,
            write: true,
        })?;
        if UPDATE {
            self.gpr[insn.a()] = ea;
        }
        Ok(())
    }

    /// [`Self::load`] into frD, of a double or, if `SINGLE`, a single-precision
    /// number. With `UPDATE` rA must not be r0.
    #[inline]
    fn load_fp<B: Bus, const SINGLE: bool, const UPDATE: bool>(
        &mut self,
        bus: &mut B,
        insn: Insn,
        ea: u32,
    ) -> Result<(), Stop> {
        if UPDATE && insn.a() == 0 {
            return Err(Stop::Illegal(insn));
        }
        let mut read = |addr| {
            bus.read32(addr)
                .ok_or(Stop::BadAccess { addr, write: false })
        };
        let first = read(ea)?;
        self.fpr[insn.d()] = if SINGLE {
            from_single(first)
        } else {
            u64::from(first) << 32 | u64::from(read(ea.wrapping_add(4))?)
        };
        if UPDATE {
            self.gpr[insn.a()] = ea;
        }
        Ok(())
    }

    /// The reverse.
    #[inline]
    fn store_fp<B: Bus, const SINGLE: bool, const UPDATE: bool>(
        &mut self,
        bus: &mut B,
        insn: Insn,
        ea: u32,
    ) -> Result<(), Stop> {
        if UPDATE && insn.a() == 0 {
            return Err(Stop::Illegal(insn));
        }
        let mut write = |addr, value| {
            bus.write32(addr, value)
                .ok_or(Stop::BadAccess { addr, write: true })
        };
        let value = self.fpr[insn.d()];
        if SINGLE {
            write(ea, to_single(value))?;
        } else {
            write(ea, (value >> 32) as u32)?;
            write(ea.wrapping_add(4), value as u32)?;
        }
        if UPDATE {
            self.gpr[insn.a()] = ea;
        }
        Ok(())
    }

    /// `lswi`, `lswx`: `count` bytes into the registers from rD, going on
    /// from r31 to r0, with zeros in what is left of the last.
    fn load_string<B: Bus>(
        &mut self,
        bus: &mut B,
        insn: Insn,
        ea: u32,
        count: u32,
    ) -> Result<(), Stop> {
        let mut gpr = self.gpr;
        for i in 0..count {
            let addr = ea.wrapping_add(i);
            let byte = bus
                .read8(addr)
                .ok_or(Stop::BadAccess { addr, write: false })?;
            let register = &mut gpr[(insn.d() + i as usize / 4) % 32];
            if i % 4 == 0 {
                *register = 0;
            }
            *register |= u32::from(byte) << (24 - 8 * (i % 4));
        }
        self.gpr = gpr;
        Ok(())
    }

    /// `stswi`, `stswx`: the reverse.
    fn store_string<B: Bus>(
        &mut self,
        bus: &mut B,
        insn: Insn,
        ea: u32,
        count: u32,
    ) -> Result<(), Stop> {
        for i in 0..count {
            let addr = ea.wrapping_add(i);
            let register = self.gpr[(insn.d() + i as usize / 4) % 32];
            bus.write8(addr, (register >> (24 - 8 * (i % 4))) as u8)
                .ok_or(Stop::BadAccess { addr, write: true })?;
        }
        Ok(())
    }

    /// `tw`, `twi`: whether `a` and `b` are in one of the relations `TO` asks
    /// for.
    #[inline]
    fn trap_condition(insn: Insn, a: u32, b: u32) -> bool {
        let relations = [
            (a as i32) < (b as i32),
            (a as i32) > (b as i32),
            a == b,
            a < b,
            a > b,
        ];
        relations
            .iter()
            .enumerate()
            .any(|(bit, &holds)| holds && insn.d() & (0b10000 >> bit) != 0)
    }

    /// Executes `insn`, which is an `op`, and moves `pc` on. On `Err` no
    /// register has changed.
    #[inline(always)]
    pub(crate) fn execute<B: Bus>(&mut self, bus: &mut B, op: Op, insn: Insn) -> Result<(), Stop> {
        let (d, a, b) = (insn.d(), insn.a(), insn.b());
        let (ra, rb) = (self.gpr[a], self.gpr[b]);
        // The logical, rotate and shift instructions go from rS to rA.
        let rs = self.gpr[d];
        let ca = self.xer & XER_CA != 0;
        // What a load or store addresses, by its form: rA and a displacement,
        // or rA and rB.
        let ea_d = self.a_or_zero(insn).wrapping_add(insn.simm());
        let ea_x = self.a_or_zero(insn).wrapping_add(rb);
        let next = self.pc.wrapping_add(4);
        let mut target = next;

        match op {
            Op::Addi => self.gpr[d] = self.a_or_zero(insn).wrapping_add(insn.simm()),
            Op::Addis => self.gpr[d] = self.a_or_zero(insn).wrapping_add(insn.uimm() << 16),
            Op::Addic | Op::AddicDot | Op::Subfic => {
                let (x, carry_in) = match op {
                    Op::Subfic => (!ra, 1),
                    _ => (ra, 0),
                };
                let sum = u64::from(x) + u64::from(insn.simm()) + carry_in;
                self.set_carry(sum >> 32 != 0);
                self.gpr[d] = sum as u32;
                if op == Op::AddicDot {
                    self.compare(0, sum as i32, 0);
                }
            }
            Op::Mulli => self.gpr[d] = ra.wrapping_mul(insn.simm()),

            Op::Add => self.add(insn, ra, rb, false, false),
            Op::Addc => self.add(insn, ra, rb, false, true),
            Op::Adde => self.add(insn, ra, rb, ca, true),
            Op::Addme => self.add(insn, ra, u32::MAX, ca, true),
            Op::Addze => self.add(insn, ra, 0, ca, true),
            Op::Subf => self.add(insn, !ra, rb, true, false),
            Op::Subfc => self.add(insn, !ra, rb, true, true),
            Op::Subfe => self.add(insn, !ra, rb, ca, true),
            Op::Subfme => self.add(insn, !ra, u32::MAX, ca, true),
            Op::Subfze => self.add(insn, !ra, 0, ca, true),
            Op::Neg => self.add(insn, !ra, 0, true, false),

            Op::Mullw => {
                let product = i64::from(ra as i32) * i64::from(rb as i32);
                let overflow = i32::try_from(product).is_err();
                self.result_oe(insn, product as u32, overflow);
            }
            Op::Mulhw => {
                let product = i64::from(ra as i32) * i64::from(rb as i32);
                self.result(insn, d, (product >> 32) as u32);
            }
            Op::Mulhwu => {
                let product = u64::from(ra) * u64::from(rb);
                self.result(insn, d, (product >> 32) as u32);
            }
            // The manual leaves the result of a division by 0, and of
            // -2^31 / -1, undefined. Here it is the dividend's sign bit all
            // over, and 0 for the unsigned one.
            Op::Divw => {
                let quotient = (ra as i32).checked_div(rb as i32);
                let undefined = (ra as i32) >> 31;
                self.result_oe(
                    insn,
                    quotient.unwrap_or(undefined) as u32,
                    quotient.is_none(),
                );
            }
            Op::Divwu => {
                let quotient = ra.checked_div(rb);
                self.result_oe(insn, quotient.unwrap_or(0), quotient.is_none());
            }

            Op::Cmpi => self.compare(insn.crf_d(), ra as i32, insn.simm() as i32),
            Op::Cmpli => self.compare(insn.crf_d(), ra, insn.uimm()),
            Op::Cmp => self.compare(insn.crf_d(), ra as i32, rb as i32),
            Op::Cmpl => self.compare(insn.crf_d(), ra, rb),

            Op::Ori => self.gpr[a] = rs | insn.uimm(),
            Op::Oris => self.gpr[a] = rs | insn.uimm() << 16,
            Op::Xori => self.gpr[a] = rs ^ insn.uimm(),
            Op::Xoris => self.gpr[a] = rs ^ insn.uimm() << 16,
            Op::AndiDot | Op::AndisDot => {
                let mask = match op {
                    Op::AndisDot => insn.uimm() << 16,
                    _ => insn.uimm(),
                };
                self.gpr[a] = rs & mask;
                self.compare(0, self.gpr[a] as i32, 0);
            }
            Op::And => self.result(insn, a, rs & rb),
            Op::Andc => self.result(insn, a, rs & !rb),
            Op::Or => self.result(insn, a, rs | rb),
            Op::Orc => self.result(insn, a, rs | !rb),
            Op::Xor => self.result(insn, a, rs ^ rb),
            Op::Eqv => self.result(insn, a, !(rs ^ rb)),
            Op::Nand => self.result(insn, a, !(rs & rb)),
            Op::Nor => self.result(insn, a, !(rs | rb)),
            Op::Extsb => self.result(insn, a, rs as i8 as u32),
            Op::Extsh => self.result(insn, a, rs as i16 as u32),
            Op::Cntlzw => self.result(insn, a, rs.leading_zeros()),

            Op::Rlwinm => {
                let rotated = rs.rotate_left(b as u32);
                self.result(insn, a, rotated & mask(insn.mb(), insn.me()));
            }
            Op::Rlwnm => {
                let rotated = rs.rotate_left(rb & 31);
                self.result(insn, a, rotated & mask(insn.mb(), insn.me()));
            }
            Op::Rlwimi => {
                let mask = mask(insn.mb(), insn.me());
                let rotated = rs.rotate_left(b as u32);
                self.result(insn, a, rotated & mask | ra & !mask);
            }

            // Six bits of the shift count matter: 32 to 63 shift all out.
            Op::Slw => self.result(insn, a, rs.checked_shl(rb & 63).unwrap_or(0)),
            Op::Srw => self.result(insn, a, rs.checked_shr(rb & 63).unwrap_or(0)),
            Op::Sraw => self.shift_right_algebraic(insn, (rb & 63).min(32)),
            Op::Srawi => self.shift_right_algebraic(insn, b as u32),

            Op::Crand => self.set_cr_bit(d, self.cr_bit(a) & self.cr_bit(b)),
            Op::Crandc => self.set_cr_bit(d, self.cr_bit(a) & !self.cr_bit(b)),
            Op::Creqv => self.set_cr_bit(d, self.cr_bit(a) == self.cr_bit(b)),
            Op::Crnand => self.set_cr_bit(d, !(self.cr_bit(a) & self.cr_bit(b))),
            Op::Crnor => self.set_cr_bit(d, !(self.cr_bit(a) | self.cr_bit(b))),
            Op::Cror => self.set_cr_bit(d, self.cr_bit(a) | self.cr_bit(b)),
            Op::Crorc => self.set_cr_bit(d, self.cr_bit(a) | !self.cr_bit(b)),
            Op::Crxor => self.set_cr_bit(d, self.cr_bit(a) != self.cr_bit(b)),
            Op::Mcrf => self.set_cr_field(insn.crf_d(), self.cr >> (28 - 4 * insn.crf_s()) & 0xF),
            Op::Mcrxr => {
                self.set_cr_field(insn.crf_d(), self.xer >> 28);
                self.xer &= 0x0FFF_FFFF;
            }
            Op::Mfcr => self.gpr[d] = self.cr,
            Op::Mtcrf => {
                for field in (0..8).filter(|field| insn.crm() & 0x80 >> field != 0) {
                    self.set_cr_field(field, rs >> (28 - 4 * field) & 0xF);
                }
            }

            Op::Mfspr => {
                self.gpr[d] = match insn.spr() {
                    SPR_XER => self.xer,
                    SPR_LR => self.lr,
                    SPR_CTR => self.ctr,
                    SPR_TBL => bus.time_base() as u32,
                    SPR_TBU => (bus.time_base() >> 32) as u32,
                    SPR_PVR if !self.strict => self.pvr,
                    SPR_HID0 | SPR_HID1 if self.supervisor => 0,
                    _ => return Err(self.no_such_spr(op, insn)),
                }
            }
            Op::Mtspr => match insn.spr() {
                SPR_XER => self.xer = rs & XER_MASK,
                SPR_LR => self.lr = rs,
                SPR_CTR => self.ctr = rs,
                _ => return Err(self.no_such_spr(op, insn)),
            },

            Op::Mftb => {
                self.gpr[d] = match insn.spr() {
                    SPR_TBL => bus.time_base() as u32,
                    SPR_TBU => (bus.time_base() >> 32) as u32,
                    _ => return Err(Stop::Illegal(insn)),
                }
            }

            Op::Lwz => self.load::<false>(insn, ea_d, |ea| bus.read32(ea))?,
            Op::Lwzu => self.load::<true>(insn, ea_d, |ea| bus.read32(ea))?,
            Op::Lwzx => self.load::<false>(insn, ea_x, |ea| bus.read32(ea))?,
            Op::Lwzux => self.load::<true>(insn, ea_x, |ea| bus.read32(ea))?,
            Op::Lbz => self.load::<false>(insn, ea_d, |ea| bus.read8(ea).map(u32::from))?,
            Op::Lbzu => self.load::<true>(insn, ea_d, |ea| bus.read8(ea).map(u32::from))?,
            Op::Lbzx => self.load::<false>(insn, ea_x, |ea| bus.read8(ea).map(u32::from))?,
            Op::Lbzux => self.load::<true>(insn, ea_x, |ea| bus.read8(ea).map(u32::from))?,
            Op::Lhz => self.load::<false>(insn, ea_d, |ea| bus.read16(ea).map(u32::from))?,
            Op::Lhzu => self.load::<true>(insn, ea_d, |ea| bus.read16(ea).map(u32::from))?,
            Op::Lhzx => self.load::<false>(insn, ea_x, |ea| bus.read16(ea).map(u32::from))?,
            Op::Lhzux => self.load::<true>(insn, ea_x, |ea| bus.read16(ea).map(u32::from))?,
            Op::Lha => self.load::<false>(insn, ea_d, |ea| {
                bus.read16(ea).map(|half| half as i16 as u32)
            })?,
            Op::Lhau => self.load::<true>(insn, ea_d, |ea| {
                bus.read16(ea).map(|half| half as i16 as u32)
            })?,
            Op::Lhax => self.load::<false>(insn, ea_x, |ea| {
                bus.read16(ea).map(|half| half as i16 as u32)
            })?,
            Op::Lhaux => self.load::<true>(insn, ea_x, |ea| {
                bus.read16(ea).map(|half| half as i16 as u32)
            })?,

            Op::Stw => self.store::<false>(insn, ea_d, |ea, value| bus.write32(ea, value))?,
            Op::Stwu => self.store::<true>(insn, ea_d, |ea, value| bus.write32(ea, value))?,
            Op::Stwx => self.store::<false>(insn, ea_x, |ea, value| bus.write32(ea, value))?,
            Op::Stwux => self.store::<true>(insn, ea_x, |ea, value| bus.write32(ea, value))?,
            Op::Stb => self.store::<false>(insn, ea_d, |ea, value| bus.write8(ea, value as u8))?,
            Op::Stbu => self.store::<true>(insn, ea_d, |ea, value| bus.write8(ea, value as u8))?,
            Op::Stbx => self.store::<false>(insn, ea_x, |ea, value| bus.write8(ea, value as u8))?,
            Op::Stbux => self.store::<true>(insn, ea_x, |ea, value| bus.write8(ea, value as u8))?,
            Op::Sth => {
                self.store::<false>(insn, ea_d, |ea, value| bus.write16(ea, value as u16))?
            }
            Op::Sthu => {
                self.store::<true>(insn, ea_d, |ea, value| bus.write16(ea, value as u16))?
            }
            Op::Sthx => {
                self.store::<false>(insn, ea_x, |ea, value| bus.write16(ea, value as u16))?
            }
            Op::Sthux => {
                self.store::<true>(insn, ea_x, |ea, value| bus.write16(ea, value as u16))?
            }

            Op::Lwbrx => {
                self.load::<false>(insn, ea_x, |ea| bus.read32(ea).map(u32::swap_bytes))?;
            }
            Op::Lhbrx => self.load::<false>(insn, ea_x, |ea| {
                bus.read16(ea).map(|half| u32::from(half.swap_bytes()))
            })?,
            Op::Stwbrx => {
                self.store::<false>(insn, ea_x, |ea, value| bus.write32(ea, value.swap_bytes()))?;
            }
            Op::Sthbrx => self.store::<false>(insn, ea_x, |ea, value| {
                bus.write16(ea, (value as u16).swap_bytes())
            })?,

            // rA among the registers loaded is an invalid form, but has one
            // sensible meaning: the address is that from before.
            Op::Lmw => {
                let mut gpr = self.gpr;
                for (i, register) in gpr[d..].iter_mut().enumerate() {
                    let addr = ea_d.wrapping_add(4 * i as u32);
                    *register = bus
                        .read32(addr)
                        .ok_or(Stop::BadAccess { addr, write: false })?;
                }
                self.gpr = gpr;
            }
            Op::Stmw => {
                for (i, &register) in self.gpr[d..].iter().enumerate() {
                    let addr = ea_d.wrapping_add(4 * i as u32);
                    bus.write32(addr, register)
                        .ok_or(Stop::BadAccess { addr, write: true })?;
                }
            }
            Op::Lswi | Op::Stswi => {
                let count = if b == 0 { 32 } else { b as u32 };
                match op {
                    Op::Lswi => self.load_string(bus, insn, self.a_or_zero(insn), count)?,
                    _ => self.store_string(bus, insn, self.a_or_zero(insn), count)?,
                }
            }
            Op::Lswx => self.load_string(bus, insn, ea_x, self.xer & 0x7F)?,
            Op::Stswx => self.store_string(bus, insn, ea_x, self.xer & 0x7F)?,

            Op::Lwarx | Op::Stwcx if ea_x & 3 != 0 => {
                return Err(Stop::Alignment { addr: ea_x });
            }
            Op::Lwarx => {
                self.load::<false>(insn, ea_x, |ea| bus.read32(ea))?;
                self.reservation = Some(ea_x);
                self.reserved = self.gpr[d];
            }
            // With a reservation for another address, whether it stores is
            // undefined; here it does not.
            Op::Stwcx => {
                let mut stored = false;
                if self.reservation == Some(ea_x) {
                    let old = self.reserved;
                    self.store::<false>(insn, ea_x, |ea, new| {
                        stored = bus.store_conditional(ea, old, new)?;
                        Some(())
                    })?;
                }
                self.reservation = None;
                let so = u32::from(self.xer & XER_SO != 0);
                self.set_cr_field(0, u32::from(stored) << 1 | so);
            }
            // The other cache instructions change no memory.
            Op::Dcbz => {
                let block = ea_x & !(CACHE_BLOCK - 1);
                for addr in (block..=block | (CACHE_BLOCK - 1)).step_by(4) {
                    bus.write32(addr, 0)
                        .ok_or(Stop::BadAccess { addr, write: true })?;
                }
            }
            Op::Dcbst | Op::Dcbf | Op::Dcbt | Op::Dcbtst | Op::Dcba | Op::Icbi => {}
            // The 68k has the same memory. After a load and a branch, isync keeps later loads from coming first.
            Op::Sync | Op::Isync | Op::Eieio => fence(SeqCst),

            Op::Sc => return Err(Stop::SystemCall),
            Op::Tw if Self::trap_condition(insn, ra, rb) => return Err(Stop::Trap(insn)),
            Op::Twi if Self::trap_condition(insn, ra, insn.simm()) => {
                return Err(Stop::Trap(insn));
            }
            Op::Tw | Op::Twi => {}

            Op::B => {
                let base = if insn.aa() { 0 } else { self.pc };
                target = base.wrapping_add(insn.li());
            }
            Op::Bc => {
                if self.branch_condition(insn) {
                    let base = if insn.aa() { 0 } else { self.pc };
                    target = base.wrapping_add(insn.bd());
                }
            }
            Op::Bclr => {
                if self.branch_condition(insn) {
                    target = self.lr & !3;
                }
            }
            // Counting CTR down here is an invalid form (PEM, bcctr).
            Op::Bcctr if d & BO_NO_CTR == 0 => return Err(Stop::Illegal(insn)),
            Op::Bcctr => {
                if self.branch_condition(insn) {
                    target = self.ctr & !3;
                }
            }

            Op::Lfs => self.load_fp::<B, true, false>(bus, insn, ea_d)?,
            Op::Lfsu => self.load_fp::<B, true, true>(bus, insn, ea_d)?,
            Op::Lfsx => self.load_fp::<B, true, false>(bus, insn, ea_x)?,
            Op::Lfsux => self.load_fp::<B, true, true>(bus, insn, ea_x)?,
            Op::Lfd => self.load_fp::<B, false, false>(bus, insn, ea_d)?,
            Op::Lfdu => self.load_fp::<B, false, true>(bus, insn, ea_d)?,
            Op::Lfdx => self.load_fp::<B, false, false>(bus, insn, ea_x)?,
            Op::Lfdux => self.load_fp::<B, false, true>(bus, insn, ea_x)?,
            Op::Stfs => self.store_fp::<B, true, false>(bus, insn, ea_d)?,
            Op::Stfsu => self.store_fp::<B, true, true>(bus, insn, ea_d)?,
            Op::Stfsx => self.store_fp::<B, true, false>(bus, insn, ea_x)?,
            Op::Stfsux => self.store_fp::<B, true, true>(bus, insn, ea_x)?,
            Op::Stfd => self.store_fp::<B, false, false>(bus, insn, ea_d)?,
            Op::Stfdu => self.store_fp::<B, false, true>(bus, insn, ea_d)?,
            Op::Stfdx => self.store_fp::<B, false, false>(bus, insn, ea_x)?,
            Op::Stfdux => self.store_fp::<B, false, true>(bus, insn, ea_x)?,
            Op::Stfiwx => {
                let word = self.fpr[d] as u32;
                bus.write32(ea_x, word).ok_or(Stop::BadAccess {
                    addr: ea_x,
                    write: true,
                })?;
            }

            Op::Fadd | Op::Fadds => self.arithmetic(insn, Arithmetic::Add, op == Op::Fadds),
            Op::Fsub | Op::Fsubs => self.arithmetic(insn, Arithmetic::Subtract, op == Op::Fsubs),
            Op::Fmul | Op::Fmuls => self.arithmetic(insn, Arithmetic::Multiply, op == Op::Fmuls),
            Op::Fdiv | Op::Fdivs => self.arithmetic(insn, Arithmetic::Divide, op == Op::Fdivs),
            Op::Fsqrt | Op::Fsqrts => {
                self.arithmetic(insn, Arithmetic::SquareRoot, op == Op::Fsqrts);
            }
            Op::Frsp => self.arithmetic(insn, Arithmetic::Round, true),
            Op::Fmadd | Op::Fmadds => self.multiply_add(insn, false, false, op == Op::Fmadds),
            Op::Fmsub | Op::Fmsubs => self.multiply_add(insn, true, false, op == Op::Fmsubs),
            Op::Fnmadd | Op::Fnmadds => self.multiply_add(insn, false, true, op == Op::Fnmadds),
            Op::Fnmsub | Op::Fnmsubs => self.multiply_add(insn, true, true, op == Op::Fnmsubs),
            Op::Fres => self.estimate(insn, false),
            Op::Frsqrte => self.estimate(insn, true),
            Op::Fctiw => self.convert_to_word(insn, self.fpscr & 3),
            Op::Fctiwz => self.convert_to_word(insn, 1),
            Op::Fcmpu => self.compare_fp(insn, false),
            Op::Fcmpo => self.compare_fp(insn, true),
            Op::Fsel => self.select(insn),
            // These four are about the sign bit, whatever the rest is.
            Op::Fmr | Op::Fneg | Op::Fabs | Op::Fnabs => {
                const SIGN: u64 = 1 << 63;
                let value = self.fpr[b];
                self.fpr[d] = match op {
                    Op::Fneg => value ^ SIGN,
                    Op::Fabs => value & !SIGN,
                    Op::Fnabs => value | SIGN,
                    _ => value,
                };
                self.record_fp(insn);
            }

            Op::Mffs => self.move_from_fpscr(insn),
            Op::Mcrfs => self.move_fpscr_to_cr(insn),
            Op::Mtfsf => {
                let mask = (0..8)
                    .filter(|field| insn.fm() & 0x80 >> field != 0)
                    .fold(0, |mask, field| mask | 0xF000_0000 >> (4 * field));
                self.move_to_fpscr(insn, mask, self.fpr[b] as u32);
            }
            Op::Mtfsfi => {
                let shift = 28 - 4 * insn.crf_d();
                self.move_to_fpscr(insn, 0xF << shift, insn.imm() << shift);
            }
            Op::Mtfsb0 => self.move_to_fpscr(insn, 0x8000_0000 >> d, 0),
            Op::Mtfsb1 => self.set_fpscr_bit(insn),

            // A supervisor's.
            Op::Rfi | Op::Mfmsr | Op::Mtmsr | Op::Dcbi if !self.supervisor => {
                return Err(Stop::Privileged(op, insn));
            }
            Op::Mfmsr => self.gpr[d] = MSR_SUPERVISOR,
            Op::Rfi | Op::Mtmsr | Op::Dcbi | Op::Eciwx | Op::Ecowx => {
                return Err(Stop::Unsupported(op, insn));
            }
        }

        // Taken or not (PEM, bc); after a bclr has read the old one.
        if insn.lk() && matches!(op, Op::B | Op::Bc | Op::Bclr | Op::Bcctr) {
            self.lr = next;
        }
        self.pc = target;
        Ok(())
    }
}
