//! Floating-point arithmetic against the host's, which is IEEE 754's too but
//! says only what the nearest number is, and against what must hold between
//! the rounding modes. From volamos, whose `tools/compare_ppc_qemu.py` compares
//! the rest, but for FPSCR[FR] and `fsqrt`, which QEMU does not have.

use std::hint::black_box;

use ppc_vp::cache::MAX_OPS;
use ppc_vp::{BlockCache, BlockSlot, Bus, IrInstr, Ppc, Stop};

const XX: u32 = 1 << 25;
const FR: u32 = 1 << 18;
const FI: u32 = 1 << 17;

/// One instruction, wherever it is run.
struct One(u32);

impl Bus for One {
    fn fetch(&mut self, _: u32) -> Option<u32> {
        Some(self.0)
    }
    fn read8(&mut self, _: u32) -> Option<u8> {
        None
    }
    fn read16(&mut self, _: u32) -> Option<u16> {
        None
    }
    fn read32(&mut self, _: u32) -> Option<u32> {
        None
    }
    fn write8(&mut self, _: u32, _: u8) -> Option<()> {
        None
    }
    fn write16(&mut self, _: u32, _: u16) -> Option<()> {
        None
    }
    fn write32(&mut self, _: u32, _: u32) -> Option<()> {
        None
    }
    fn time_base(&mut self) -> u64 {
        0
    }
}

/// f1 and FPSCR after instruction `word` on f2, f3 and f4.
fn run(word: u32, operands: [f64; 3], fpscr: u32) -> (f64, u32) {
    let (mut slots, mut ops) = ([BlockSlot::EMPTY; 1], [IrInstr::EMPTY; MAX_OPS]);
    let mut ppc = Ppc::new(BlockCache::new(&mut slots, &mut ops));
    for (fpr, operand) in ppc.state.fpr[2..].iter_mut().zip(operands) {
        *fpr = operand.to_bits();
    }
    ppc.state.fpscr = fpscr;
    assert_eq!(ppc.run(&mut One(word), 1), (Stop::Limit, 1));
    (f64::from_bits(ppc.state.fpr[1]), ppc.state.fpscr)
}

/// An arithmetic instruction: opcode, extended opcode, and which of f2, f3, f4
/// are its frA, frB and frC.
fn word(single: bool, extended: u32, [a, b, c]: [u32; 3]) -> u32 {
    let opcode = if single { 59 } else { 63 };
    opcode << 26 | 1 << 21 | a << 16 | b << 11 | c << 6 | extended << 1
}

/// A xorshift generator: the same numbers in every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A number of any size, or of one near 1, where sums are of numbers that
    /// matter to each other. Few of its bits are set as often as many.
    fn number(&mut self) -> f64 {
        let mut bits = self.next();
        if self.next() & 1 != 0 {
            bits &= u64::MAX << (self.next() % 52);
        }
        if self.next() & 1 != 0 {
            let exponent = 1023 - 60 + self.next() % 120;
            bits = bits & 0x800F_FFFF_FFFF_FFFF | exponent << 52;
        }
        f64::from_bits(bits)
    }
}

type Host<T> = fn(T, T, T) -> T;
/// Extended opcode, registers for [`word`], and the host's.
type Instruction = (u32, [u32; 3], Host<f64>, Host<f32>);

/// Each arithmetic instruction, and the same in the host's double and single
/// precision, on f2, f3 and f4 in order.
const INSTRUCTIONS: [Instruction; 9] = [
    (21, [2, 3, 0], |a, b, _| a + b, |a, b, _| a + b),
    (20, [2, 3, 0], |a, b, _| a - b, |a, b, _| a - b),
    (25, [2, 0, 3], |a, b, _| a * b, |a, b, _| a * b),
    (18, [2, 3, 0], |a, b, _| a / b, |a, b, _| a / b),
    (22, [0, 2, 0], |a, _, _| a.sqrt(), |a, _, _| a.sqrt()),
    (29, [2, 4, 3], f64::mul_add, f32::mul_add),
    (
        28,
        [2, 4, 3],
        |a, c, b| a.mul_add(c, -b),
        |a, c, b| a.mul_add(c, -b),
    ),
    (
        31,
        [2, 4, 3],
        |a, c, b| -black_box(a.mul_add(c, b)),
        |a, c, b| -black_box(a.mul_add(c, b)),
    ),
    (
        30,
        [2, 4, 3],
        |a, c, b| -black_box(a.mul_add(c, -b)),
        |a, c, b| -black_box(a.mul_add(c, -b)),
    ),
];

/// Both have the same bits, or are NaNs: those differ between hosts.
fn same(ours: f64, host: f64) -> bool {
    ours.to_bits() == host.to_bits() || ours.is_nan() && host.is_nan()
}

/// The four rounding modes agree on what is exact, and on where between two
/// numbers a result is: FI and FR say so in each of them.
fn check_modes(what: &str, word: u32, operands: [f64; 3]) {
    let [nearest, zero, mut up, mut down] =
        std::array::from_fn(|rn| run(word, operands, rn as u32));
    if what.ends_with("/30") || what.ends_with("/31") {
        // fnmsub and fnmadd negate what they have rounded.
        std::mem::swap(&mut up, &mut down);
    }
    if nearest.0.is_nan() || [nearest, zero, up, down].iter().any(|r| r.0.is_infinite()) {
        return;
    }
    let inexact = up.0 != down.0;
    let context = || format!("{what} {operands:x?}: {nearest:x?} {zero:x?} {up:x?} {down:x?}");
    assert!(down.0 <= nearest.0 && nearest.0 <= up.0, "{}", context());
    assert!(nearest.0 == down.0 || nearest.0 == up.0, "{}", context());
    assert_eq!(zero.1 & FR, 0, "{}", context());
    for (value, fpscr) in [nearest, zero, up, down] {
        assert_eq!(fpscr & FI != 0, inexact, "{}", context());
        assert_eq!(fpscr & XX != 0, inexact, "{}", context());
        assert_eq!(fpscr & FR != 0, value.abs() > zero.0.abs(), "{}", context());
    }
}

#[test]
fn arithmetic_gives_the_hosts_values_and_the_modes_agree() {
    let mut random = Random(0x2545_F491_4F6C_DD1D);
    for _ in 0..20_000 {
        let operands = [random.number(), random.number(), random.number()];
        for (extended, registers, double, single) in INSTRUCTIONS {
            let what = format!("63/{extended}");
            let word_double = word(false, extended, registers);
            let (ours, _) = run(word_double, operands, 0);
            let [a, b, c] = operands;
            let host = double(a, b, c);
            assert!(
                same(ours, host),
                "{what} {operands:?}: {ours:e}, not {host:e}"
            );
            check_modes(&what, word_double, operands);

            let what = format!("59/{extended}");
            let [a, b, c] = operands.map(|n| n as f32);
            let operands = [a, b, c].map(f64::from);
            let word_single = word(true, extended, registers);
            let (ours, _) = run(word_single, operands, 0);
            let host = f64::from(single(a, b, c));
            assert!(
                same(ours, host),
                "{what} {operands:?}: {ours:e}, not {host:e}"
            );
            check_modes(&what, word_single, operands);
        }

        // frsp, extended opcode 12 of 10 bits
        let round = 63 << 26 | 1 << 21 | 2 << 11 | 12 << 1;
        let (ours, _) = run(round, operands, 0);
        let host = f64::from(operands[0] as f32);
        assert!(
            same(ours, host),
            "frsp {operands:?}: {ours:e}, not {host:e}"
        );
        check_modes("frsp", round, operands);
    }
}

#[test]
fn the_estimates_are_as_close_as_the_manual_asks() {
    let mut random = Random(1);
    for _ in 0..20_000 {
        let b = f64::from(random.number().abs() as f32);
        let root = run(word(false, 26, [0, 2, 0]), [b, 0.0, 0.0], 0).0;
        let reciprocal = run(word(true, 24, [0, 2, 0]), [b, 0.0, 0.0], 0).0;
        if b.is_normal() {
            assert!(
                (root * b.sqrt() - 1.0).abs() <= 1.0 / 32.0,
                "frsqrte {b:e}: {root:e}"
            );
            // Outside this the result may be denormalized.
            if (1e-37..1e37).contains(&b) {
                assert!(
                    (reciprocal * b - 1.0).abs() <= 1.0 / 256.0,
                    "fres {b:e}: {reciprocal:e}"
                );
            }
        }
    }
}

/// Whatever is in the registers, single-precision instructions with operands
/// that are not single-precision numbers and enabled exceptions included: the
/// result may be undefined, but there is one.
#[test]
fn no_operands_or_modes_stop_it() {
    let mut random = Random(2);
    for _ in 0..20_000 {
        let operands = [random.number(), random.number(), random.number()];
        let fpscr = random.next() as u32 & 0xFF;
        for (extended, registers, ..) in INSTRUCTIONS {
            for single in [false, true] {
                run(word(single, extended, registers), operands, fpscr);
            }
        }
        run(word(false, 26, [0, 2, 0]), operands, fpscr);
        run(word(true, 24, [0, 2, 0]), operands, fpscr);
        for extended in [12, 14, 15] {
            run(
                63 << 26 | 1 << 21 | 2 << 11 | extended << 1,
                operands,
                fpscr,
            );
        }
    }
}
