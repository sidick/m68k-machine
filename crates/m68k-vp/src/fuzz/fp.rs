//! The floating-point half of the comparison: sequences of instructions
//! that hold exceptions, take them, and save and restore the state between.

use super::*;
use crate::fpu::{Fpu, X80};
use crate::ir::{FMT_B, FMT_L, FMT_W};

/// A register file for both cores.
#[derive(Clone)]
pub(super) struct FpRegs {
    fp: [(u16, u64); 8],
    fpcr: u32,
    fpsr: u32,
    null: bool,
}

/// Significands around the places where rounding decisions are made.
fn significand(rng: &mut Rng) -> u64 {
    let wide = (rng.next() as u64) << 32 | rng.next() as u64;
    match rng.next() % 6 {
        0 => 1 << 63,
        1 => u64::MAX << (rng.next() & 63),
        // Near a tie at single or double precision, or right on it.
        n @ (2 | 3) => {
            let half = if n == 2 { 1 << 39 } else { 1 << 10 };
            let off = [0, 1, half - 1, half, half + 1][rng.next() as usize % 5];
            (wide & !(half * 2 - 1)) | off
        }
        _ => wide,
    }
}

/// An extended value of any class, NaNs and denormals included.
fn extended(rng: &mut Rng) -> (u16, u64) {
    let sign = (rng.next() as u16 & 1) << 15;
    let mant = significand(rng);
    let near = |rng: &mut Rng, at: u16| at.wrapping_add((rng.next() % 5) as u16).wrapping_sub(2);
    let (exp, mant) = match rng.next() % 16 {
        0 => (0, 0),
        1 => (0x7FFF, if rng.next() & 1 == 0 { 0 } else { 1 << 63 }),
        2 => (0x7FFF, mant),
        3 => (0, mant >> (rng.next() & 63)),
        4 => (rng.next() as u16 & 0x7FFF, mant >> (rng.next() & 63)),
        5 => (rng.next() as u16 & 0x7FFF, 0),
        // The ends of the single, double and extended ranges.
        6 => (near(rng, 0x3F81), mant | 1 << 63),
        7 => (near(rng, 0x407E), mant | 1 << 63),
        8 => (near(rng, 0x3C01), mant | 1 << 63),
        9 => (near(rng, 0x43FE), mant | 1 << 63),
        10 => (2 + (rng.next() & 0x3F) as u16, mant | 1 << 63),
        11 => (0x7FFE - (rng.next() & 0x3F) as u16, mant | 1 << 63),
        _ => (0x3FF0 + (rng.next() % 0x50) as u16, mant | 1 << 63),
    };
    (sign | exp & 0x7FFF, mant)
}

impl FpRegs {
    pub(super) const RESET: FpRegs = FpRegs {
        fp: [(0x7FFF, u64::MAX); 8],
        fpcr: 0,
        fpsr: 0,
        null: true,
    };

    pub(super) fn random(rng: &mut Rng) -> FpRegs {
        FpRegs {
            fp: std::array::from_fn(|_| extended(rng)),
            fpcr: rng.next() & 0xF0
                | match rng.next() % 4 {
                    0 => rng.next() & 0xFF00,
                    1 => 0x100 << (rng.next() & 7),
                    _ => 0,
                },
            fpsr: rng.next() & 0x0FFF_FFF8,
            null: rng.next().is_multiple_of(8),
        }
    }

    pub(super) fn give(&self, cpu: &mut CpuCore) {
        for (to, (se, mant)) in cpu.fpr.iter_mut().zip(self.fp) {
            (to.sign_exp, to.mantissa) = (se, mant);
        }
        (cpu.fpcr, cpu.fpsr) = (self.fpcr, self.fpsr);
        cpu.fpu_just_reset = self.null;
    }

    pub(super) fn load(&self, fpu: &mut Fpu) {
        fpu.fp = self.fp.map(|(se, mant)| X80 { se, mant });
        (fpu.fpcr, fpu.fpsr) = (self.fpcr, self.fpsr);
        fpu.null = self.null;
    }
}

/// Compare the floating-point registers.
pub(super) fn diff_fpu(rs: &CpuCore, vp: &Fpu) -> Option<String> {
    for (n, (a, b)) in vp.fp.iter().zip(&rs.fpr).enumerate() {
        if (a.se, a.mant) != (b.sign_exp, b.mantissa) {
            return Some(format!(
                "FP{n} vp={:04x}:{:016x} rs={:04x}:{:016x}",
                a.se, a.mant, b.sign_exp, b.mantissa
            ));
        }
    }
    for (name, a, b) in [
        ("FPCR", vp.fpcr, rs.fpcr),
        ("FPSR", vp.fpsr, rs.fpsr),
        ("FPIAR", vp.fpiar, rs.fpiar),
        ("null", vp.null as u32, rs.fpu_just_reset as u32),
    ] {
        if a != b {
            return Some(format!("{name} vp={a:#x} rs={b:#x}"));
        }
    }
    None
}

/// Where operands live, and where exceptions go.
const DATA: u32 = 0x1000;
const HANDLER: u32 = 0x0C00;
const FRAME: u32 = 0x1900;
const FRAMES: u32 = 12;

/// Opmodes in hardware.
const OPS: [u16; 28] = [
    0x00, 0x04, 0x18, 0x1A, 0x20, 0x22, 0x23, 0x24, 0x27, 0x28, 0x38, 0x3A, 0x40, 0x41, 0x44, 0x45,
    0x58, 0x5A, 0x5C, 0x5E, 0x60, 0x62, 0x63, 0x64, 0x66, 0x67, 0x68, 0x6C,
];

/// Opmodes left to software.
const SOFT: [u16; 35] = [
    0x01, 0x02, 0x03, 0x06, 0x08, 0x09, 0x0A, 0x0C, 0x0D, 0x0E, 0x0F, 0x10, 0x11, 0x12, 0x14, 0x15,
    0x16, 0x19, 0x1C, 0x1D, 0x1E, 0x1F, 0x21, 0x25, 0x26, 0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36,
    0x37, 0x21, 0x25,
];

/// The same instructions, and what a 68040 leaves to software.
fn soft_instruction(pick: &mut impl FnMut(u32) -> u16, ea: u16) -> (u16, u16) {
    let to = pick(8) << 7;
    match pick(8) {
        0 | 1 => (0xF200, pick(8) << 10 | to | SOFT[pick(35) as usize]),
        2 | 3 => (
            0xF200 | ea,
            0x4000 | [0, 1, 2, 4, 5, 6][pick(6) as usize] << 10 | to | SOFT[pick(35) as usize],
        ),
        4 => {
            let op = [&OPS[..], &SOFT[..]][pick(2) as usize];
            (
                0xF200 | ea,
                0x4C00 | to | op[pick(op.len() as u32) as usize],
            )
        }
        // FMOVECR in both its forms.
        5 if pick(4) == 0 => (0xF200, pick(8) << 10 | to | 0x17),
        5 => (0xF200, 0x5C00 | to | pick(128)),
        // Static and dynamic k-factors.
        _ => (0xF200 | ea, 0x6C00 | pick(2) << 12 | to | pick(128)),
    }
}

/// One instruction, mostly valid.
fn instruction(rng: &mut Rng) -> Vec<u16> {
    let mut pick = |n: u32| (rng.next() % n) as u16;
    // Dn, (An), (An)+, -(An), (d16,An), #imm
    let ea = match pick(8) {
        0 | 1 => pick(8),
        2 => 0x3C,
        n => 0x10 + (n - 3) % 4 * 8 + pick(6),
    };
    let (op, cmd) = match pick(20) {
        16.. => soft_instruction(&mut pick, ea),
        0..=5 => (
            0xF200 | ea,
            0x4000
                | [0, 1, 2, 4, 5, 6][pick(6) as usize] << 10
                | pick(8) << 7
                | OPS[pick(28) as usize],
        ),
        6..=8 => (
            0xF200,
            pick(8) << 10 | pick(8) << 7 | OPS[pick(28) as usize],
        ),
        9 | 10 => (
            0xF200 | ea,
            0x6000 | [0, 1, 2, 4, 5, 6][pick(6) as usize] << 10 | pick(8) << 7,
        ),
        11 => (0xF200 | ea, 0x8000 | pick(2) << 13 | pick(8) << 10),
        12 => (
            0xF200 | ea,
            0xC000 | pick(2) << 13 | pick(4) << 11 | pick(256),
        ),
        13 => (0xF240 | ea, pick(64)),
        14 => (0xF300 | pick(2) << 6 | ea, pick(16) * 4),
        _ => (0xF280 | pick(64), 2),
    };
    let mut code = vec![op, cmd];
    code.extend((0..6).map(|_| rng.next() as u16));
    if ea >> 3 == 5 {
        code[if op & 0x0100 != 0 { 1 } else { 2 }] = (rng.next() as u16 & 0xFF) * 4;
    }
    let mut bytes = vec![0u8; 32];
    for (b, w) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(&code) {
        b.copy_from_slice(&w.to_be_bytes());
    }
    let mut out = [IrInstr::EMPTY; MAX_EXPANSION];
    decode_block(&mut VpMemory::new(&mut bytes), 0, &mut out, false);
    code.truncate(out[0].len as usize / 2);
    code
}

/// What a sequence needs around its code.
fn furnish(mem: &mut [u8], seed: u64) {
    let mut rng = Rng(seed);
    let mut put = |at: u32, v: &[u8]| mem[at as usize..][..v.len()].copy_from_slice(v);
    for slot in 0..0x40 {
        let at = DATA + slot * 12;
        let (se, mant) = extended(&mut rng);
        match rng.next() % 5 {
            // Packed decimal, some of it with digits above nine.
            4 => {
                let sloppy = rng.next().is_multiple_of(8);
                let mut digits = |n: u32| {
                    (0..n).fold(0, |v, _| {
                        let d = rng.next() & 15;
                        v << 4 | if sloppy { d } else { d % 10 }
                    })
                };
                let (exp, tail) = (digits(3), [digits(8), digits(8)]);
                let first = digits(1);
                // Mostly small exponents, or few numbers would be normal.
                let exp = exp >> [0, 4, 8][rng.next() as usize % 3];
                let signs = match rng.next() % 16 {
                    0 => 0x7FFF_0000,
                    _ => exp << 16 | (rng.next() & 3) << 30,
                };
                put(at, &(signs | first).to_be_bytes());
                for (k, v) in tail.into_iter().enumerate() {
                    let v = if rng.next() & 1 == 0 { v } else { 0 };
                    put(at + 4 + 4 * k as u32, &v.to_be_bytes());
                }
            }
            0 => {
                put(at, &(se as u32).to_be_bytes());
                put(at, &se.to_be_bytes());
                put(at + 4, &mant.to_be_bytes());
            }
            1 => {
                // Doubles over the whole range of classes, singles too.
                let exp = match rng.next() % 6 {
                    0 => 0,
                    1 => 0x7FF,
                    _ => rng.next() as u64 & 0x7FF,
                };
                let frac = if rng.next().is_multiple_of(4) {
                    0
                } else {
                    mant >> 12
                };
                let v = (se as u64 >> 15) << 63 | exp << 52 | frac;
                put(at, &v.to_be_bytes());
            }
            2 => {
                for k in 0..3 {
                    let exp = match rng.next() % 6 {
                        0 => 0,
                        1 => 0xFF,
                        _ => rng.next() & 0xFF,
                    };
                    let frac = if rng.next().is_multiple_of(4) {
                        0
                    } else {
                        rng.next() >> 9
                    };
                    let v = rng.next() & 1 << 31 | exp << 23 | frac;
                    put(at + k * 4, &v.to_be_bytes());
                }
            }
            _ => {
                for k in 0..3 {
                    put(at + k * 4, &rng.operand().to_be_bytes());
                }
            }
        }
    }
    // State frames for A5, half of them asking for a restart.
    for n in 0..FRAMES {
        let at = FRAME + n * 0x64;
        let size = [0x30u32, 0x60, 0x60, 0x60, 0x28, 0][rng.next() as usize % 6];
        put(at, &(0x4100_0000 | size << 16).to_be_bytes());
        // Fields are counted back from the last long.
        let last = at + size;
        for (back, v) in [
            (0x58, if rng.next() & 1 == 0 { 0xFE00_0000 } else { 0 }), // CU_SAVEPC
            (0x3C, rng.next() & 0xFF00),                               // FPSR_SHADOW
            (0x38, rng.next()),                                        // FPIARCU
            (0x28, rng.next() & rng.next() & 0x0273_0000),             // NMNEXC, NMCEXC
            (0x24, rng.next() & 0xF000_0000),                          // STAG
            (0x1C, rng.next() & 0xF000_0000),                          // DTAG
            (0x18, rng.next() & 0x0700_0000),                          // E1, E3, shadow
        ] {
            if back < size {
                put(last - back, &v.to_be_bytes());
            }
        }
        if size == 0 {
            continue;
        }
        // FSQRT shows up in a frame as $05 as well.
        let opmode = match OPS[rng.next() as usize % OPS.len()] {
            0x04 => 0x04 | rng.next() as u16 & 1,
            opmode => opmode,
        };
        let mut cmd = opmode | (rng.next() as u16 & 0x5F80);
        if cmd & 0xFC00 == 0x5C00 {
            cmd &= !0x4000; // not FMOVECR, which has no opmode
        }
        put(last - 0x20, &cmd.to_be_bytes());
        for back in [0x14, 0x08] {
            let (se, mant) = extended(&mut rng);
            put(last - back, &se.to_be_bytes());
            put(last - back + 4, &mant.to_be_bytes());
        }
    }
    // FSAVE -(A7); FRESTORE (A7)+; FSAVE -(A7); FNOP; FNOP
    for vector in [7u32, 8, 11, 14].into_iter().chain(48..56) {
        put(vector * 4, &HANDLER.to_be_bytes());
    }
    for (k, w) in [0xF327u16, 0xF35F, 0xF327, 0xF280, 0, 0xF280, 0]
        .iter()
        .enumerate()
    {
        put(HANDLER + 2 * k as u32, &w.to_be_bytes());
    }
}

/// m68k-rs notes that an instruction ran before it finds out that there is
/// no such instruction.
pub(super) fn no_instruction(rs: &mut CpuCore, vp: &Fpu) {
    rs.fpiar = vp.fpiar;
    rs.fpu_just_reset = vp.null;
    for (to, from) in rs.fpr.iter_mut().zip(&vp.fp) {
        (to.sign_exp, to.mantissa) = (from.se, from.mant);
    }
}

/// Whether an instruction that was undone has left a mark.
pub(super) fn disturbed(before: &FpRegs, vp: &Fpu) -> bool {
    let mut was = Fpu::new();
    before.load(&mut was);
    (vp.fp, vp.fpcr, vp.fpsr, vp.fpiar) != (was.fp, was.fpcr, was.fpsr, was.fpiar)
}

/// FDBcc, FSAVE, FRESTORE and FMOVEM.
pub(super) fn synchronizes(words: &[u16]) -> bool {
    match words[0] & 0xFFC0 {
        0xF240 => words[0] & 0x38 == 8,
        0xF300 | 0xF340 => true,
        0xF200 => words[1] >= 0xC000,
        _ => false,
    }
}

/// Addressing modes no 68040 instruction has but m68k-rs accepts: FMOVEM in the
/// wrong direction for its increment, and PC-relative destinations.
pub(super) fn not_an_ea(words: &[u16]) -> bool {
    let (op, cmd) = (words[0], words[1]);
    let (mode, pc_relative) = (op >> 3 & 7, op & 0x3E == 0x3A);
    match op & 0xFFC0 {
        0xF200 => match cmd >> 13 {
            6 => mode == 4,
            7 => mode == 3 || pc_relative,
            3 | 5 => pc_relative,
            _ => false,
        },
        _ => false,
    }
}

/// FCMP of two infinities whose integer bits differ. The bit means nothing,
/// but m68k-rs compares it (`known_bugs`).
fn infinities_differ(words: &[u16], rs: &CpuCore, vp: &Fpu) -> bool {
    const Z: u32 = 1 << 26;
    const N: u32 = 1 << 27;
    let (op, cmd) = (words[0], words[1]);
    let fcmp = op & 0xFFC0 == 0xF200
        && matches!(cmd & 0xE07F, 0x0038 | 0x4038)
        && rs.fpr[(cmd >> 7 & 7) as usize].is_inf();
    // FRESTORE can restart an FCMP with both operands in the frame.
    let restarted = op & 0xFFC0 == 0xF340 && (vp.fpsr ^ rs.fpsr) & !(N | Z) == 0;
    (fcmp || restarted) && vp.fpsr & Z != 0 && rs.fpsr & Z == 0
}

/// FMOVE of a NaN to an integer, where m68k-rs stores the wrong value
/// (`known_bugs`). The register is the same before and after.
pub(super) fn nan_to_integer(words: &[u16], rs: &CpuCore) -> bool {
    let (op, cmd) = (words[0], words.get(1).copied().unwrap_or(0));
    op & 0xFFC0 == 0xF200
        && cmd >> 13 == 3
        && [FMT_L, FMT_W, FMT_B].contains(&(cmd >> 10 & 7))
        && rs.fpr[(cmd >> 7 & 7) as usize].is_nan()
}

/// A result beyond the range of the single or double precision it was
/// rounded to. m68k-rs keeps the extended range there (`known_bugs`), and
/// for most of these has the wrong value too. Looks at m68k-rs's result.
pub(super) fn out_of_range(words: &[u16], rs: &CpuCore) -> bool {
    let (op, cmd) = (words[0], words.get(1).copied().unwrap_or(0));
    let opmode = match cmd {
        // FMOVECR, whose offset is no opmode.
        0x5C00..=0x5FFF => 0x17,
        _ => cmd & 0x7F,
    };
    let (lowest, highest) = match (opmode & 0x44, rs.fpcr >> 6 & 3) {
        (0x40, _) => (0x3F81, 0x407E),
        (0x44, _) => (0x3C01, 0x43FE),
        (_, 1) => (0x3F81, 0x407E),
        (_, 2) => (0x3C01, 0x43FE),
        _ => return false,
    };
    // Rounding can lift a result onto the lowest exponent.
    let v = rs.fpr[(cmd >> 7 & 7) as usize];
    op & 0xFFC0 == 0xF200
        && cmd & 0xA000 == 0
        // The rest are not rounded to that precision.
        && !matches!(opmode, 0x24 | 0x27 | 0x38 | 0x3A)
        && !matches!(opmode, 0x01 | 0x03 | 0x1E | 0x1F | 0x21 | 0x25)
        && !v.is_zero()
        && !(lowest + 1..=highest).contains(&(v.sign_exp & 0x7FFF))
        && v.sign_exp & 0x7FFF != 0x7FFF
}

/// FETOXM1 of a number so large that m68k-rs gets a NaN, or below zero
/// exactly -1 (`known_bugs`). Looks at m68k-rs's result.
pub(super) fn huge_etoxm1(words: &[u16], rs: &CpuCore) -> bool {
    let (op, cmd) = (words[0], words.get(1).copied().unwrap_or(0));
    let v = rs.fpr[(cmd >> 7 & 7) as usize];
    op & 0xFFC0 == 0xF200
        && cmd & 0xA07F == 8
        && !(0x5C00..0x6000).contains(&cmd)
        && ((v.sign_exp | 0x8000, v.mantissa) == (0xFFFF, u64::MAX)
            || (v.sign_exp, v.mantissa) == (0xBFFF, 1 << 63))
}

/// Three more of the kernels' mistakes that this core's copy does not have
/// (`known_bugs`): FATAN of a number so large that it gives a NaN, FSINH of a
/// large negative one rounded down or up, and FLOG2 of a power of two, which
/// comes out beside the integer or as an inexact one. Looks at m68k-rs's result.
pub(super) fn inexact_kernel(words: &[u16], rs: &CpuCore) -> bool {
    let (op, cmd) = (words[0], words.get(1).copied().unwrap_or(0));
    if op & 0xFFC0 != 0xF200 || cmd & 0xA000 != 0 || (0x5C00..0x6000).contains(&cmd) {
        return false;
    }
    let v = rs.fpr[(cmd >> 7 & 7) as usize];
    let exp = v.sign_exp & 0x7FFF;
    match cmd & 0x7F {
        0x0A => (exp, v.mantissa) == (0x7FFF, u64::MAX),
        0x02 => rs.fpcr & 0x20 != 0 && v.sign_exp >> 15 != 0 && exp > 0x7D00,
        // Its fraction is within a few units, of the precision, of nothing.
        0x16 if (0x3FFE..0x400E).contains(&exp) => {
            let shift = exp - 0x3FFE;
            let near = [4u64, 4 << 40, 4 << 11, 4][(rs.fpcr >> 6 & 3) as usize] << shift;
            (v.mantissa << shift).wrapping_add(near) <= 2 * near
        }
        _ => false,
    }
}

/// An FScc that raised BSUN. m68k-rs does that before it fetches the rest of
/// the instruction or a pointer in memory, this core after, so different
/// pages are marked as used.
pub(super) fn early_bsun(case: &Case, rs: &CpuCore) -> bool {
    case.mmu.is_some() && rs.fpsr & 0x8000 != 0 && case.code.iter().any(|w| w & 0xFFC0 == 0xF240)
}

#[test]
fn float_sequences_match_m68k_rs() {
    let rounds = env(
        "VP_FUZZ_FLOATS",
        if cfg!(debug_assertions) {
            20_000
        } else {
            200_000
        },
    );
    let mut rng = Rng(env("VP_FUZZ_SEED", 1) << 32 | 0xF10A7);
    let mut store = Storage::new();
    let mut core = store.core();
    let mut buf = vec![0u8; MEM];
    let (mut ran, mut taken, mut frames, mut failures) = (0u64, 0u64, 0u64, 0u64);
    // How often each software opmode, FMOVECR ($40) and packed store ($41) ran.
    let mut soft = [0u32; 0x42];
    let mut bad: BTreeMap<String, (u32, String)> = BTreeMap::new();
    for _ in 0..rounds {
        let mut code = Vec::new();
        if rng.next().is_multiple_of(4) {
            code.push(0xF355); // FRESTORE (A5)
        }
        for _ in 0..6 {
            code.extend(instruction(&mut rng));
        }
        let mut case = Case::random(&mut rng, code);
        case.sr |= SR_S;
        case.sr &= !SR_T0;
        for r in &mut case.regs[8..15] {
            *r = DATA + 0x90 + rng.next() % 0x20 * 12;
        }
        case.regs[13] = FRAME + rng.next() % FRAMES * 0x64;
        let mut o = case.oracle();
        furnish(o.bus.as_mut_slice(), case.mem_seed);
        case.load(&mut core, &mut buf);
        furnish(&mut buf, case.mem_seed);
        let mut last = String::new();
        for _ in 0..12 {
            let pc = core.cpu.pc;
            if !(CODE..CODE + 2 * case.code.len() as u32).contains(&pc)
                && !(HANDLER..HANDLER + 14).contains(&pc)
            {
                break;
            }
            let words = &buf[pc as usize..][..16];
            let words: Vec<u16> = words
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_be_bytes(*b))
                .collect();
            // Both cores decode afresh, so code may be written over.
            core.flush_cache();
            let r = core.run_hooked(&mut VpMemory::new(&mut buf), 1, |_, _| true);
            if r.exit == VpExit::Unimplemented {
                break;
            }
            let rs = o.cpu.step(&mut o.bus);
            if r.exit == VpExit::Fline && matches!(rs, StepResult::Ok { .. }) {
                // m68k-rs takes a held exception before noticing that this is
                // no instruction.
                if core.cpu.fpu.state_frame().1 > 1 || not_an_ea(&words) {
                    break;
                }
            }
            if infinities_differ(&words, &o.cpu, &core.cpu.fpu)
                || nan_to_integer(&words, &o.cpu)
                || out_of_range(&words, &o.cpu)
                || huge_etoxm1(&words, &o.cpu)
                || inexact_kernel(&words, &o.cpu)
            {
                break;
            }
            let d = if !same_exit(r.exit, rs) {
                Some(format!("exit vp={:?} rs={rs:?}", r.exit))
            } else {
                if r.exit == VpExit::Fline {
                    let mut mem = VpMemory::new(&mut buf);
                    core.cpu.exception(&mut mem, VEC_FLINE, pc, None);
                    o.cpu.take_fline_exception(&mut o.bus);
                    no_instruction(&mut o.cpu, &core.cpu.fpu);
                }
                diff(&o, &core, &buf, 0, None).or_else(|| diff_fpu(&o.cpu, &core.cpu.fpu))
            };
            // The same as `out_of_range`, for an instruction FRESTORE restarted.
            let restarted = words[0] & 0xFFC0 == 0xF340;
            if d.is_some() && restarted && core.cpu.fpu.fpsr & 0x1800 != 0 {
                break;
            }
            if let Some(d) = d {
                failures += 1;
                let key = format!(
                    "{:04x} {:x} {}",
                    words[0] & 0xFFC0,
                    words[1] >> 13,
                    d.split(' ').next().unwrap()
                );
                let what = format!(
                    "{words:04x?} fpcr={:x}: {d} (after{last})",
                    core.cpu.fpu.fpcr
                );
                bad.entry(key).or_insert((0, what)).0 += 1;
                break;
            }
            ran += 1;
            if words[0] & 0xFFC0 == 0xF200 && r.exit != VpExit::Fline {
                match (words[1] >> 13, words[1] >> 10 & 7, words[1] & 0x7F) {
                    (0, _, 0x17) | (2, 7, _) => soft[0x40] += 1,
                    (0 | 2, _, op) if crate::fpu::software(op) => soft[op as usize] += 1,
                    (3, 3 | 7, _) => soft[0x41] += 1,
                    _ => {}
                }
            }
            last += &format!(" {:04x}.{:04x}", words[0], words[1]);
            taken += (core.cpu.pc == HANDLER) as u64;
            frames += (words[0] == 0xF327 && buf[core.cpu.r[15] as usize + 1] >= 0x30) as u64;
            if r.exit != VpExit::BudgetExhausted {
                break;
            }
        }
    }
    std::println!("floats: {ran} matched, {taken} exceptions, {frames} frames, {failures} failed");
    for (n, what) in bad.values().take(60) {
        std::println!("  x{n:<4} {what}");
    }
    assert_eq!(failures, 0);
    let covered = |op: usize| op >= 0x40 || crate::fpu::software(op as u16);
    for (op, &n) in soft.iter().enumerate().filter(|(op, _)| covered(*op)) {
        assert!(rounds < 10_000 || n > 50, "opmode {op:#x} ran {n} times");
    }
}
