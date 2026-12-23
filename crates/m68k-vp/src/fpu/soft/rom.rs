//! The constants FMOVECR loads.
//!
//! Adapted from m68k-rs (`src/fpu/softfloat.rs`, revision db9cde9), Copyright (c) 2026
//! Ben Letchford, MIT: see `LICENSE-m68k-rs` in this directory.

use super::X80;
use crate::fpu::x80::{Env, Rounding, INEX2};

/// One FMOVECR ROM constant: its sign/exponent word, the mantissa
/// delivered under RN, under RZ and RM, and under RP, and whether the
/// value is inexact (sets INEX2).
struct RomConstant {
    se: u16,
    rn: u64,
    rzrm: u64,
    rp: u64,
    inexact: bool,
}

const fn rom(se: u16, rn: u64, rzrm: u64, rp: u64, inexact: bool) -> RomConstant {
    RomConstant {
        se,
        rn,
        rzrm,
        rp,
        inexact,
    }
}

/// The MC68881/MC68882 constant ROM as Motorola's M68040 FPSP reproduces it
/// for the 68040 (smovecr.sa, tables PIRN..BIGRP in get_op.sa): every
/// constant comes in an RN, an RZ/RM and an RP extended pattern, and the
/// FPSP reports INEX2 for the same set the 6888x does. Note the ROM's RN
/// patterns for log10(2) and e are the truncated values, and log10(e) is
/// delivered without INEX2.
fn rom_constant(offset: usize) -> Option<&'static RomConstant> {
    const PI: RomConstant = rom(
        0x4000,
        0xC90F_DAA2_2168_C235,
        0xC90F_DAA2_2168_C234,
        0xC90F_DAA2_2168_C235,
        true,
    );
    // $0B-$0E: log10(2), e, log2(e), log10(e).
    const SMALL: [RomConstant; 4] = [
        rom(
            0x3FFD,
            0x9A20_9A84_FBCF_F798,
            0x9A20_9A84_FBCF_F798,
            0x9A20_9A84_FBCF_F799,
            true,
        ),
        rom(
            0x4000,
            0xADF8_5458_A2BB_4A9A,
            0xADF8_5458_A2BB_4A9A,
            0xADF8_5458_A2BB_4A9B,
            true,
        ),
        rom(
            0x3FFF,
            0xB8AA_3B29_5C17_F0BC,
            0xB8AA_3B29_5C17_F0BB,
            0xB8AA_3B29_5C17_F0BC,
            true,
        ),
        rom(
            0x3FFD,
            0xDE5B_D8A9_3728_7195,
            0xDE5B_D8A9_3728_7195,
            0xDE5B_D8A9_3728_7195,
            false,
        ),
    ];
    // $30-$3F: ln(2), ln(10), 10^0, 10^1, 10^2, 10^4, ..., 10^4096.
    const BIG: [RomConstant; 16] = [
        rom(
            0x3FFE,
            0xB172_17F7_D1CF_79AC,
            0xB172_17F7_D1CF_79AB,
            0xB172_17F7_D1CF_79AC,
            true,
        ),
        rom(
            0x4000,
            0x935D_8DDD_AAA8_AC17,
            0x935D_8DDD_AAA8_AC16,
            0x935D_8DDD_AAA8_AC17,
            true,
        ),
        rom(
            0x3FFF,
            0x8000_0000_0000_0000,
            0x8000_0000_0000_0000,
            0x8000_0000_0000_0000,
            false,
        ),
        rom(
            0x4002,
            0xA000_0000_0000_0000,
            0xA000_0000_0000_0000,
            0xA000_0000_0000_0000,
            false,
        ),
        rom(
            0x4005,
            0xC800_0000_0000_0000,
            0xC800_0000_0000_0000,
            0xC800_0000_0000_0000,
            false,
        ),
        rom(
            0x400C,
            0x9C40_0000_0000_0000,
            0x9C40_0000_0000_0000,
            0x9C40_0000_0000_0000,
            false,
        ),
        rom(
            0x4019,
            0xBEBC_2000_0000_0000,
            0xBEBC_2000_0000_0000,
            0xBEBC_2000_0000_0000,
            false,
        ),
        rom(
            0x4034,
            0x8E1B_C9BF_0400_0000,
            0x8E1B_C9BF_0400_0000,
            0x8E1B_C9BF_0400_0000,
            false,
        ),
        rom(
            0x4069,
            0x9DC5_ADA8_2B70_B59E,
            0x9DC5_ADA8_2B70_B59D,
            0x9DC5_ADA8_2B70_B59E,
            true,
        ),
        rom(
            0x40D3,
            0xC278_1F49_FFCF_A6D5,
            0xC278_1F49_FFCF_A6D5,
            0xC278_1F49_FFCF_A6D6,
            true,
        ),
        rom(
            0x41A8,
            0x93BA_47C9_80E9_8CE0,
            0x93BA_47C9_80E9_8CDF,
            0x93BA_47C9_80E9_8CE0,
            true,
        ),
        rom(
            0x4351,
            0xAA7E_EBFB_9DF9_DE8E,
            0xAA7E_EBFB_9DF9_DE8D,
            0xAA7E_EBFB_9DF9_DE8E,
            true,
        ),
        rom(
            0x46A3,
            0xE319_A0AE_A60E_91C7,
            0xE319_A0AE_A60E_91C6,
            0xE319_A0AE_A60E_91C7,
            true,
        ),
        rom(
            0x4D48,
            0xC976_7586_8175_0C17,
            0xC976_7586_8175_0C17,
            0xC976_7586_8175_0C18,
            true,
        ),
        rom(
            0x5A92,
            0x9E8B_3B5D_C53D_5DE5,
            0x9E8B_3B5D_C53D_5DE5,
            0x9E8B_3B5D_C53D_5DE6,
            true,
        ),
        rom(
            0x7525,
            0xC460_5202_8A20_979B,
            0xC460_5202_8A20_979A,
            0xC460_5202_8A20_979B,
            true,
        ),
    ];
    match offset {
        0x00 => Some(&PI),
        0x0B..=0x0E => Some(&SMALL[offset - 0x0B]),
        0x30..=0x3F => Some(&BIG[offset - 0x30]),
        _ => None,
    }
}

/// FMOVECR: the constant at ROM `offset`. The rounding mode picks one of the
/// ROM's three patterns, which a single or double precision then rounds in
/// that mode. Offsets with no constant give +0 exactly (M68000PRM FMOVECR,
/// M68040 FPSP smovecr.sa).
pub fn constant(e: &mut Env, offset: usize) -> X80 {
    let Some(c) = rom_constant(offset) else {
        return X80::zero(false);
    };
    let mant = match e.mode {
        Rounding::Nearest => c.rn,
        Rounding::Zero | Rounding::Down => c.rzrm,
        Rounding::Up => c.rp,
    };
    if c.inexact {
        e.exc |= INEX2;
    }
    e.round(X80 { se: c.se, mant })
}
