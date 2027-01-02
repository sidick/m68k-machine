//! Runs decoded blocks.
//!
//! Two rules keep this exact. An instruction that does not go smoothly here (no
//! memory, a result with an exception) has changed nothing yet, and is
//! executed again by `exec.rs`, which knows all the rules. And FPSCR is
//! complete whenever something can look at it.

use core::ops::Range;

use crate::cache::BlockCache;
use crate::decode::{decode, Insn, Op};
use crate::fpu::{self, Arithmetic, EXCEPTIONS, FEX, FI, FPRF, FPRF_SHIFT, FR, RN, VX, XX};
use crate::host;
use crate::ir::{IrInstr, Kind};
use crate::{Bus, PpcState, Stop, XER_CA};

/// How the last result was rounded, FPSCR's FR and FI, takes longer to find
/// out than the result, and hardly any program asks. So the question is kept.
#[derive(Clone, Copy)]
pub(crate) enum Owed {
    Nothing,
    Arithmetic {
        operation: Arithmetic,
        single: bool,
        operands: [u64; 3],
    },
    Word(u64),
}

/// The processor: its registers, its decoded code, and where the caller's
/// functions are.
pub struct Ppc<'a> {
    /// The registers. Free to change between runs.
    pub state: PpcState,
    /// The decoded code.
    pub cache: BlockCache<'a>,
    pub(crate) stubs: Range<u32>,
    /// Whether the host has a fused multiply-add. Of a target without floating point only native code may use it.
    pub(crate) fused: bool,
    /// Whether an enabled floating-point exception stops the program, with
    /// [`Stop::FloatException`]: a processor's `MSR[FE0]` and `MSR[FE1]`.
    pub float_traps: bool,
    /// Native code, if there is to be any.
    #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
    pub jit: Option<crate::jit::Jit<'a>>,
}

fn not_nan(bits: u64) -> bool {
    bits << 1 <= 0x7FF << 53
}

fn add_carry(state: &mut PpcState, a: u32, b: u32, carry_in: bool) -> u32 {
    let sum = u64::from(a) + u64::from(b) + u64::from(carry_in);
    state.xer = state.xer & !XER_CA | if sum >> 32 != 0 { XER_CA } else { 0 };
    sum as u32
}

/// Puts how `a` compares with `b`, and SO, into the CR field `shift` from the
/// right. Returns the field.
#[inline(always)]
fn compare<T: Ord>(state: &mut PpcState, shift: u8, a: T, b: T) -> u32 {
    let relation = u32::from(a < b) << 3 | u32::from(a > b) << 2 | u32::from(a == b) << 1;
    let field = relation | state.xer >> 31;
    state.cr = state.cr & !(0xF << (shift & 31)) | field << (shift & 31);
    field
}

impl PpcState {
    /// Takes a result of the host's into frD, if it is sure to be right and to
    /// go with no exception that FPSCR does not have yet; if not, nothing has
    /// happened. `exact` is only asked if it matters.
    ///
    /// `result` is `value` in the format of the operation, by which `normal`
    /// says that it is not 0, an infinity, a NaN, a denormalized number, or
    /// the smallest one that isn't, which may have been too small before it was
    /// rounded.
    #[inline(always)]
    fn accept(
        &mut self,
        d: usize,
        value: f64,
        normal: bool,
        exact_zero: bool,
        exact: impl FnOnce() -> bool,
    ) -> bool {
        let zero = exact_zero && value == 0.0;
        // With FEX set `exec.rs` has to find out whose exception it is.
        if self.fpscr & (RN | FEX) != 0 || !(normal || zero) {
            return false;
        }
        if self.fpscr & XX == 0 && !zero && !exact() {
            return false;
        }
        let bits = value.to_bits();
        self.fpr[d] = bits;
        let class = match (zero, bits >> 63 != 0) {
            (false, false) => 0b00100,
            (false, true) => 0b01000,
            (true, false) => 0b00010,
            (true, true) => 0b10010,
        };
        self.fpscr = self.fpscr & !FPRF | class << FPRF_SHIFT;
        true
    }

    #[inline(always)]
    fn accept_double(
        &mut self,
        d: usize,
        value: f64,
        exact_zero: bool,
        exact: impl FnOnce() -> bool,
    ) -> bool {
        let exponent = (value.to_bits() >> 52 & 0x7FF) as u32;
        let normal = exponent.wrapping_sub(2) < 0x7FD;
        // Below this what is left of an inexact product may be nothing.
        self.accept(d, value, normal, exact_zero, || exponent > 128 && exact())
    }

    #[inline(always)]
    fn accept_single(
        &mut self,
        d: usize,
        value: f32,
        exact_zero: bool,
        exact: impl FnOnce() -> bool,
    ) -> bool {
        let exponent = value.to_bits() >> 23 & 0xFF;
        let normal = exponent.wrapping_sub(2) < 0xFD;
        self.accept(d, f64::from(value), normal, exact_zero, exact)
    }

    /// `fctiwz`.
    #[inline(always)]
    fn accept_word(&mut self, d: usize, value: f64) -> bool {
        if self.fpscr & FEX != 0 {
            return false;
        }
        // Not for a NaN.
        if !(value > -2_147_483_649.0 && value < 2_147_483_648.0) {
            return false;
        }
        let word = value as i32;
        if self.fpscr & XX == 0 && f64::from(word) != value {
            return false;
        }
        self.fpr[d] = fpu::ABOVE_WORD | u64::from(word as u32);
        true
    }

    pub(crate) fn settle(&mut self, owed: &mut Owed) {
        let flags = match core::mem::replace(owed, Owed::Nothing) {
            Owed::Nothing => return,
            Owed::Arithmetic {
                operation,
                single,
                operands,
            } => operation.rounding(single, operands, self.fpscr),
            Owed::Word(value) => fpu::word_rounding(value, 1),
        };
        self.fpscr = self.fpscr & !(FR | FI) | flags;
    }
}

/// Whether `a + b`, which is `sum`, was not rounded (Knuth's TwoSum).
macro_rules! exact_sum {
    ($a:expr, $b:expr, $sum:expr) => {{
        let (a, b, sum) = ($a, $b, $sum);
        let rest = sum - a;
        (a - (sum - rest)) + (b - rest) == 0.0
    }};
}

/// The single-precision numbers that `bits` are, if they all are.
#[inline(always)]
fn singles<const N: usize>(bits: [u64; N]) -> Option<[f32; N]> {
    let values = bits.map(|bits| f64::from_bits(bits) as f32);
    let same = values
        .iter()
        .zip(bits)
        .all(|(&value, bits)| f64::from(value).to_bits() == bits);
    same.then_some(values)
}

impl<'a> Ppc<'a> {
    /// All registers 0.
    pub fn new(cache: BlockCache<'a>) -> Self {
        Ppc {
            state: PpcState::default(),
            cache,
            stubs: 0..0,
            fused: host::available(),
            float_traps: false,
            #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
            jit: None,
        }
    }

    /// Makes reaching any address in `stubs` stop with [`Stop::Stub`], in
    /// place of any range given before.
    pub fn set_stubs(&mut self, stubs: Range<u32>) {
        self.stubs = stubs;
        // No block goes on into them.
        self.cache.flush();
        #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
        if let Some(jit) = &mut self.jit {
            jit.empty();
        }
    }

    /// Whether the program may use the FPRs, a processor's `MSR[FP]`. It may to
    /// begin with. If not, it stops with [`Stop::NoFloat`].
    pub fn set_float(&mut self, float: bool) {
        self.cache.set_float(float);
    }

    /// To be called when code was changed by anyone but the program.
    pub fn flush_cache(&mut self) {
        self.cache.flush();
        #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
        if let Some(jit) = &mut self.jit {
            jit.invalidate();
        }
    }

    /// Runs up to `limit` instructions from [`PpcState::pc`]. Returns why it
    /// stopped and how many it executed.
    pub fn run<B: Bus>(&mut self, bus: &mut B, limit: u64) -> (Stop, u64) {
        let mut done = 0;
        let mut owed = Owed::Nothing;
        let stop = loop {
            let pc = self.state.pc & !3;
            self.state.pc = pc;
            if done == limit {
                // A run ending in a call reports the call.
                break if self.stubs.contains(&pc) {
                    Stop::Stub
                } else {
                    Stop::Limit
                };
            }
            #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
            if let Some((count, stop)) = self.run_native(bus, limit - done, &mut owed) {
                done += u64::from(count);
                match stop {
                    Some(stop) => break stop,
                    None if count != 0 => continue,
                    // It is the interpreter's turn, if only for this block.
                    None => {}
                }
            }
            let slot = match self.cache.get(bus, pc, &self.stubs) {
                Ok(slot) => slot,
                Err(stop) => break stop,
            };
            if u64::from(slot.insns) > limit - done {
                self.state.settle(&mut owed);
                if let Err(stop) = self.step(bus) {
                    break stop;
                }
                done += 1;
                continue;
            }
            let ops = self.cache.ops(slot);
            let (count, end) = block(
                &mut self.state,
                &mut owed,
                bus,
                ops,
                slot.insns,
                host::FLOAT && self.fused,
                self.float_traps,
            );
            done += u64::from(count);
            self.cache.ran(count);
            match end {
                End::Next => {}
                End::Flush => self.flush_cache(),
                End::Stop(stop) => break stop,
            }
        };
        self.state.settle(&mut owed);
        (stop, done)
    }

    /// One instruction, from memory and not from the cache.
    #[cold]
    #[inline(never)]
    fn step<B: Bus>(&mut self, bus: &mut B) -> Result<(), Stop> {
        let pc = self.state.pc;
        if self.stubs.contains(&pc) {
            return Err(Stop::Stub);
        }
        let insn = Insn(bus.fetch(pc).ok_or(Stop::NoMemory)?);
        let op = decode(insn).ok_or(Stop::Illegal(insn))?;
        if !self.cache.float() && insn.needs_float() {
            return Err(Stop::NoFloat);
        }
        if self.float_traps && matches!(insn.0 >> 26, 59 | 63) {
            slow_trapping(&mut self.state, bus, op, insn)?;
        } else {
            self.state.execute(bus, op, insn)?;
        }
        if op == Op::Icbi {
            self.flush_cache();
        }
        self.cache.ran(1);
        Ok(())
    }
}

/// How a block ended.
enum End {
    /// PC is where it goes on.
    Next,
    /// So it is, and code may have changed.
    Flush,
    /// PC is the instruction that stopped it.
    Stop(Stop),
}

#[inline(never)]
fn slow<B: Bus>(state: &mut PpcState, bus: &mut B, op: Op, insn: Insn) -> Result<(), Stop> {
    state.execute(bus, op, insn)
}

/// The exceptions in `fpscr` that it enables, VX to XX: the bits that do so are
/// VE to XE, in the same order.
fn enabled(fpscr: u32) -> u32 {
    fpscr & fpscr << 22 & (VX | VX >> 1 | VX >> 2 | VX >> 3 | XX)
}

/// [`slow`] for arithmetic, if exceptions stop the program. Which ones are this
/// instruction's cannot be seen in FPSCR if they were there before: so it is
/// executed without those first.
#[cold]
#[inline(never)]
pub(crate) fn slow_trapping<B: Bus>(
    state: &mut PpcState,
    bus: &mut B,
    op: Op,
    insn: Insn,
) -> Result<(), Stop> {
    let pc = state.pc;
    let mut alone = state.clone();
    alone.fpscr &= !(EXCEPTIONS | VX | FEX);
    alone.execute(bus, op, insn)?;
    let before = state.fpscr;
    state.execute(bus, op, insn)?;
    // Or it has enabled one that was there.
    if alone.fpscr & FEX != 0 || enabled(state.fpscr) & !enabled(before) != 0 {
        state.pc = pc;
        return Err(Stop::FloatException);
    }
    Ok(())
}

/// Runs the block `ops`, of `insns` instructions, which is at PC. Returns how
/// many were executed, and sets PC.
#[inline(always)]
fn block<B: Bus>(
    state: &mut PpcState,
    owed: &mut Owed,
    bus: &mut B,
    ops: &[IrInstr],
    insns: u16,
    fused: bool,
    float_traps: bool,
) -> (u32, End) {
    let pc = state.pc;
    for ir in ops {
        // They are below 32. This way the compiler knows.
        let (d, a, b, c) = (
            usize::from(ir.d & 31),
            usize::from(ir.a & 31),
            usize::from(ir.b & 31),
            usize::from(ir.c & 31),
        );
        let at = || pc.wrapping_add(4 * u32::from(ir.at));

        macro_rules! slow {
            () => {{
                state.pc = at();
                if let Err(stop) = slow(state, bus, ir.op, ir.insn) {
                    return (u32::from(ir.at), End::Stop(stop));
                }
            }};
        }
        macro_rules! slow_float {
            () => {{
                state.settle(owed);
                if float_traps {
                    state.pc = at();
                    if let Err(stop) = slow_trapping(state, bus, ir.op, ir.insn) {
                        return (u32::from(ir.at), End::Stop(stop));
                    }
                } else {
                    slow!();
                }
            }};
        }
        macro_rules! go {
            ($target:expr) => {{
                state.pc = $target;
                return (u32::from(ir.at) + 1, End::Next);
            }};
        }
        macro_rules! compare_go {
            ($shift:expr, $x:expr, $y:expr) => {{
                let (x, y) = ($x, $y);
                let field = compare(state, $shift, x, y);
                if field >> (ir.c & 3) & 1 == u32::from(ir.c >> 2) {
                    go!(ir.imm)
                }
            }};
        }
        // `$form`: rA and a displacement, or rA and rB. `$update`: that into rA.
        macro_rules! ea {
            (d) => {
                state.gpr[a].wrapping_add(ir.imm)
            };
            (x) => {
                state.gpr[a].wrapping_add(state.gpr[b])
            };
        }
        macro_rules! load {
            ($read:ident, $form:ident, $register:ident, |$value:ident| $convert:expr $(, $update:ident)?) => {{
                let ea = ea!($form);
                match bus.$read(ea) {
                    Some($value) => {
                        state.$register[d] = $convert;
                        $(state.$update[a] = ea;)?
                    }
                    None => slow!(),
                }
            }};
        }
        macro_rules! store {
            ($write:ident, $form:ident, $value:expr $(, $update:ident)?) => {{
                let ea = ea!($form);
                match bus.$write(ea, $value) {
                    Some(()) => { $(state.$update[a] = ea;)? }
                    None => slow!(),
                }
            }};
        }
        // An operation, in both formats. Its operands are kept for FPSCR: frD,
        // which is written first, may be one of them.
        macro_rules! float {
            ($operation:expr, |$x:ident, $y:ident, $z:ident| $value:expr, $zero:expr, $exact:expr) => {{
                let operands = [state.fpr[a], state.fpr[b], state.fpr[c]];
                let [$x, $y, $z] = operands.map(f64::from_bits);
                let value: f64 = $value;
                let exact = $exact;
                if state.accept_double(d, value, $zero, || exact(value)) {
                    *owed = Owed::Arithmetic {
                        operation: $operation,
                        single: false,
                        operands,
                    };
                } else {
                    slow_float!();
                }
            }};
        }
        macro_rules! float_single {
            ($operation:expr, [$($register:ident $x:ident),+], $value:expr, $zero:expr, $exact:expr) => {{
                let operands = [state.fpr[a], state.fpr[b], state.fpr[c]];
                let fine = match singles([$(state.fpr[$register]),+]) {
                    Some([$($x),+]) => {
                        let value: f32 = $value;
                        let exact = $exact;
                        state.accept_single(d, value, $zero, || exact(value))
                    }
                    None => false,
                };
                if fine {
                    *owed = Owed::Arithmetic {
                        operation: $operation,
                        single: true,
                        operands,
                    };
                } else {
                    slow_float!();
                }
            }};
        }
        macro_rules! fused {
            ($subtract:expr, $negate:expr) => {{
                let operation = Arithmetic::MultiplyAdd {
                    subtract: $subtract,
                    negate: $negate,
                };
                if fused {
                    float!(
                        operation,
                        |x, y, z| {
                            let value = host::double(x, z, if $subtract { -y } else { y });
                            if $negate {
                                -value
                            } else {
                                value
                            }
                        },
                        false,
                        |_| false
                    )
                } else {
                    slow_float!()
                }
            }};
        }
        macro_rules! fused_single {
            ($subtract:expr, $negate:expr) => {{
                let operation = Arithmetic::MultiplyAdd {
                    subtract: $subtract,
                    negate: $negate,
                };
                if fused {
                    float_single!(
                        operation,
                        [a x, b y, c z],
                        {
                            let value = host::single(x, z, if $subtract { -y } else { y });
                            if $negate { -value } else { value }
                        },
                        false,
                        |_| false
                    )
                } else {
                    slow_float!()
                }
            }};
        }

        // With nothing but integers for it. Native code can have the host's.
        if !host::FLOAT && ir.kind.calculates() {
            slow_float!();
            continue;
        }
        let gpr = &mut state.gpr;
        match ir.kind {
            Kind::Slow => slow!(),
            Kind::SlowFloat => slow_float!(),
            Kind::Record => {
                let value = gpr[a] as i32;
                compare(state, 28, value, 0);
            }

            Kind::LoadImmediate => gpr[d] = ir.imm,
            Kind::AddImmediate => gpr[d] = gpr[a].wrapping_add(ir.imm),
            Kind::Add => gpr[d] = gpr[a].wrapping_add(gpr[b]),
            Kind::Subf => gpr[d] = gpr[b].wrapping_sub(gpr[a]),
            Kind::Neg => gpr[d] = gpr[a].wrapping_neg(),
            Kind::Mulli => gpr[d] = gpr[a].wrapping_mul(ir.imm),
            Kind::Mullw => gpr[d] = gpr[a].wrapping_mul(gpr[b]),
            Kind::Mulhw => {
                gpr[d] = ((i64::from(gpr[a] as i32) * i64::from(gpr[b] as i32)) >> 32) as u32;
            }
            Kind::Mulhwu => gpr[d] = ((u64::from(gpr[a]) * u64::from(gpr[b])) >> 32) as u32,
            // What is undefined: see `exec.rs`.
            Kind::Divw => {
                let dividend = gpr[a] as i32;
                gpr[d] = dividend
                    .checked_div(gpr[b] as i32)
                    .unwrap_or(dividend >> 31) as u32;
            }
            Kind::Divwu => gpr[d] = gpr[a].checked_div(gpr[b]).unwrap_or(0),
            Kind::Addic => {
                let value = gpr[a];
                state.gpr[d] = add_carry(state, value, ir.imm, false);
            }
            Kind::Subfic => {
                let value = !gpr[a];
                state.gpr[d] = add_carry(state, value, ir.imm, true);
            }
            Kind::Addc | Kind::Adde | Kind::Subfc | Kind::Subfe | Kind::Addze => {
                let x = match ir.kind {
                    Kind::Subfc | Kind::Subfe => !gpr[a],
                    _ => gpr[a],
                };
                let y = if ir.kind == Kind::Addze { 0 } else { gpr[b] };
                let carry = match ir.kind {
                    Kind::Addc => false,
                    Kind::Subfc => true,
                    _ => state.xer & XER_CA != 0,
                };
                state.gpr[d] = add_carry(state, x, y, carry);
            }
            Kind::OrImmediate => gpr[a] = gpr[d] | ir.imm,
            Kind::XorImmediate => gpr[a] = gpr[d] ^ ir.imm,
            Kind::AndImmediate => gpr[a] = gpr[d] & ir.imm,
            Kind::And => gpr[a] = gpr[d] & gpr[b],
            Kind::Andc => gpr[a] = gpr[d] & !gpr[b],
            Kind::Or => gpr[a] = gpr[d] | gpr[b],
            Kind::Nor => gpr[a] = !(gpr[d] | gpr[b]),
            Kind::Xor => gpr[a] = gpr[d] ^ gpr[b],
            Kind::Extsb => gpr[a] = gpr[d] as i8 as u32,
            Kind::Extsh => gpr[a] = gpr[d] as i16 as u32,
            Kind::Cntlzw => gpr[a] = gpr[d].leading_zeros(),
            Kind::Rlwinm => gpr[a] = gpr[d].rotate_left(b as u32) & ir.imm,
            Kind::Rlwimi => {
                gpr[a] = gpr[d].rotate_left(b as u32) & ir.imm | gpr[a] & !ir.imm;
            }
            Kind::Slw => gpr[a] = gpr[d].checked_shl(gpr[b] & 63).unwrap_or(0),
            Kind::Srw => gpr[a] = gpr[d].checked_shr(gpr[b] & 63).unwrap_or(0),
            Kind::Sraw | Kind::Srawi => {
                let amount = match ir.kind {
                    Kind::Srawi => b as u32,
                    _ => (gpr[b] & 63).min(32),
                };
                let value = i64::from(gpr[d] as i32);
                let shifted = value >> amount;
                gpr[a] = shifted as u32;
                let carry = value < 0 && shifted << amount != value;
                state.xer = state.xer & !XER_CA | if carry { XER_CA } else { 0 };
            }

            Kind::Cmpi => {
                let value = gpr[a] as i32;
                compare(state, ir.d, value, ir.imm as i32);
            }
            Kind::Cmpli => {
                let value = gpr[a];
                compare(state, ir.d, value, ir.imm);
            }
            Kind::Cmp => {
                let (x, y) = (gpr[a] as i32, gpr[b] as i32);
                compare(state, ir.d, x, y);
            }
            Kind::Cmpl => {
                let (x, y) = (gpr[a], gpr[b]);
                compare(state, ir.d, x, y);
            }

            Kind::CmpiIf => compare_go!(ir.d, gpr[a] as i32, ir.insn.simm() as i32),
            Kind::CmpliIf => compare_go!(ir.d, gpr[a], ir.insn.uimm()),
            Kind::CmpIf => compare_go!(ir.d, gpr[a] as i32, gpr[b] as i32),
            Kind::CmplIf => compare_go!(ir.d, gpr[a], gpr[b]),
            Kind::RecordIf => compare_go!(28, gpr[a] as i32, 0),

            Kind::MoveFromLr => gpr[d] = state.lr,
            Kind::MoveToLr => state.lr = gpr[d],
            Kind::MoveFromCtr => gpr[d] = state.ctr,
            Kind::MoveToCtr => state.ctr = gpr[d],

            Kind::Lwz => load!(read32, d, gpr, |value| value),
            Kind::Lwzu => load!(read32, d, gpr, |value| value, gpr),
            Kind::Lwzx => load!(read32, x, gpr, |value| value),
            Kind::Lbz => load!(read8, d, gpr, |value| u32::from(value)),
            Kind::Lbzu => load!(read8, d, gpr, |value| u32::from(value), gpr),
            Kind::Lbzx => load!(read8, x, gpr, |value| u32::from(value)),
            Kind::Lhz => load!(read16, d, gpr, |value| u32::from(value)),
            Kind::Lhzu => load!(read16, d, gpr, |value| u32::from(value), gpr),
            Kind::Lhzx => load!(read16, x, gpr, |value| u32::from(value)),
            Kind::Lha => load!(read16, d, gpr, |value| value as i16 as u32),
            Kind::Lhax => load!(read16, x, gpr, |value| value as i16 as u32),
            Kind::Stw => store!(write32, d, state.gpr[d]),
            Kind::Stwu => store!(write32, d, state.gpr[d], gpr),
            Kind::Stwx => store!(write32, x, state.gpr[d]),
            Kind::Stb => store!(write8, d, state.gpr[d] as u8),
            Kind::Stbu => store!(write8, d, state.gpr[d] as u8, gpr),
            Kind::Stbx => store!(write8, x, state.gpr[d] as u8),
            Kind::Sth => store!(write16, d, state.gpr[d] as u16),
            Kind::Sthu => store!(write16, d, state.gpr[d] as u16, gpr),
            Kind::Sthx => store!(write16, x, state.gpr[d] as u16),
            Kind::Lfs => load!(read32, d, fpr, |value| fpu::from_single(value)),
            Kind::Lfsu => load!(read32, d, fpr, |value| fpu::from_single(value), gpr),
            Kind::Lfsx => load!(read32, x, fpr, |value| fpu::from_single(value)),
            Kind::Lfd => load!(read64, d, fpr, |value| value),
            Kind::Lfdu => load!(read64, d, fpr, |value| value, gpr),
            Kind::Lfdx => load!(read64, x, fpr, |value| value),
            Kind::Stfs => store!(write32, d, fpu::to_single(state.fpr[d])),
            Kind::Stfsu => store!(write32, d, fpu::to_single(state.fpr[d]), gpr),
            Kind::Stfsx => store!(write32, x, fpu::to_single(state.fpr[d])),
            Kind::Stfd => store!(write64, d, state.fpr[d]),
            Kind::Stfdu => store!(write64, d, state.fpr[d], gpr),
            Kind::Stfdx => store!(write64, x, state.fpr[d]),

            Kind::Fmr => state.fpr[d] = state.fpr[b],
            Kind::Fneg => state.fpr[d] = state.fpr[b] ^ 1 << 63,
            Kind::Fabs => state.fpr[d] = state.fpr[b] & !(1 << 63),
            Kind::Fcmp => {
                if not_nan(state.fpr[a]) && not_nan(state.fpr[b]) {
                    let (x, y) = (f64::from_bits(state.fpr[a]), f64::from_bits(state.fpr[b]));
                    let relation =
                        u32::from(x < y) << 3 | u32::from(x > y) << 2 | u32::from(x == y) << 1;
                    state.fpscr = state.fpscr & !(0xF << FPRF_SHIFT) | relation << FPRF_SHIFT;
                    state.cr = state.cr & !(0xF << d) | relation << d;
                } else {
                    slow_float!()
                }
            }
            Kind::Fadd => float!(Arithmetic::Add, |x, y, _z| x + y, true, |sum| exact_sum!(
                x, y, sum
            )),
            Kind::Fsub => float!(Arithmetic::Subtract, |x, y, _z| x - y, true, |sum| {
                exact_sum!(x, -y, sum)
            }),
            Kind::Fmul => float!(
                Arithmetic::Multiply,
                |x, _y, z| x * z,
                x == 0.0 || z == 0.0,
                |product: f64| fused && host::double(x, z, -product) == 0.0
            ),
            Kind::Fdiv => float!(Arithmetic::Divide, |x, y, _z| x / y, x == 0.0, |quotient| {
                fused && x.abs() > 1e-250 && host::double(quotient, y, -x) == 0.0
            }),
            Kind::Fmadd => fused!(false, false),
            Kind::Fmsub => fused!(true, false),
            Kind::Fnmadd => fused!(false, true),
            Kind::Fnmsub => fused!(true, true),
            Kind::Fadds => {
                float_single!(Arithmetic::Add, [a x, b y], x + y, true, |sum| exact_sum!(
                    x, y, sum
                ))
            }
            Kind::Fsubs => {
                float_single!(Arithmetic::Subtract, [a x, b y], x - y, true, |sum| {
                    exact_sum!(x, -y, sum)
                })
            }
            // In double precision a product of two singles is exact.
            Kind::Fmuls => float_single!(
                Arithmetic::Multiply,
                [a x, c z],
                x * z,
                x == 0.0 || z == 0.0,
                |product: f32| f64::from(x) * f64::from(z) == f64::from(product)
            ),
            Kind::Fdivs => float_single!(
                Arithmetic::Divide,
                [a x, b y],
                x / y,
                x == 0.0,
                |quotient: f32| f64::from(quotient) * f64::from(y) == f64::from(x)
            ),
            Kind::Fmadds => fused_single!(false, false),
            Kind::Fmsubs => fused_single!(true, false),
            Kind::Fnmadds => fused_single!(false, true),
            Kind::Fnmsubs => fused_single!(true, true),
            Kind::Frsp => {
                let operands = [state.fpr[a], state.fpr[b], state.fpr[c]];
                let y = f64::from_bits(operands[1]);
                let value = y as f32;
                if state.accept_single(d, value, y == 0.0, || f64::from(value) == y) {
                    *owed = Owed::Arithmetic {
                        operation: Arithmetic::Round,
                        single: true,
                        operands,
                    };
                } else {
                    slow_float!();
                }
            }
            Kind::Fctiwz => {
                let bits = state.fpr[b];
                if state.accept_word(d, f64::from_bits(bits)) {
                    *owed = Owed::Word(bits);
                } else {
                    slow_float!();
                }
            }

            Kind::Jump => go!(ir.imm),
            Kind::JumpAndLink => {
                state.lr = at().wrapping_add(4);
                go!(ir.imm)
            }
            Kind::IfSet => {
                if state.cr >> a & 1 != 0 {
                    go!(ir.imm)
                }
            }
            Kind::IfClear => {
                if state.cr >> a & 1 == 0 {
                    go!(ir.imm)
                }
            }
            Kind::CountDown => {
                state.ctr = state.ctr.wrapping_sub(1);
                if state.ctr != 0 {
                    go!(ir.imm)
                }
            }
            Kind::ToLr => go!(state.lr),
            Kind::ToCtr => go!(state.ctr),
            Kind::ToCtrAndLink => {
                let target = state.ctr;
                state.lr = at().wrapping_add(4);
                go!(target)
            }
        }
    }

    // Its last instruction was executed by `exec.rs`, which has set PC, or it
    // is one that just goes on.
    let last = ops.last().map_or(Kind::Record, |ir| ir.kind);
    if !matches!(last, Kind::Slow | Kind::SlowFloat) {
        state.pc = pc.wrapping_add(4 * u32::from(insns));
    }
    let flush = ops.last().is_some_and(|ir| ir.op == Op::Icbi);
    (u32::from(insns), if flush { End::Flush } else { End::Next })
}
