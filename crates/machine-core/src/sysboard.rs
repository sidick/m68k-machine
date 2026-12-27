//! The system board: the machine's own small functions on one Zorro III board
//! (`docs/system-board.md`).
//!
//! Each [`Function`] has 64 KB with its registers, and its ROM at `0x1000`, as if it were a board
//! of its own. The board's ROM (`m68k/system-rom/`) starts those of the functions that are there.

use crate::autoconfig::{BoardSpec, ERTF_DIAGVALID, ERT_ZORROIII};

pub const MANUFACTURER: u16 = 0x07DB;
pub const PRODUCT: u8 = 10;
pub const MAGIC: u32 = 0x5359_5354; // "SYST"
pub const PROTOCOL_VERSION: u32 = 1;
pub const ROM_BASE: u32 = 0x1000;
pub const WINDOW_BYTES: u32 = 0x0100_0000;
/// What each function has, and the board itself, which comes first.
pub const FUNCTION_BYTES: u32 = 0x1_0000;

pub const DIAG_ROM: &[u8] = include_bytes!("../../../assets/system-rom/system-diagrom.bin");

const ERFF_ZORRO_III: u8 = 1 << 4;
const ERFF_EXTENDED: u8 = 1 << 5;

pub mod reg {
    pub const MAGIC: u32 = 0x00;
    pub const VERSION: u32 = 0x04;
    /// Bit `n` is for the function at `(n + 1) * FUNCTION_BYTES`.
    pub const FUNCTIONS: u32 = 0x08;
}

/// In the order in which the ROM starts them. The guest knows them by these numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Function {
    /// First, as other boards' drivers look for `devicetree.resource`.
    DeviceTree = 1,
    Input = 2,
    Clock = 3,
    /// Without a ROM: drivers find it in the device tree.
    Timer = 4,
}

impl Function {
    /// Where on the board it is.
    pub const fn offset(self) -> u32 {
        self as u32 * FUNCTION_BYTES
    }

    /// Its bit in [`reg::FUNCTIONS`].
    pub const fn bit(self) -> u32 {
        1 << (self as u32 - 1)
    }

    /// Whose the address is, and where in its part. `None` for the board's own part, and past
    /// the last.
    pub fn at(offset: u32) -> Option<(Self, u32)> {
        [Self::DeviceTree, Self::Input, Self::Clock, Self::Timer]
            .into_iter()
            .find(|f| offset & !(FUNCTION_BYTES - 1) == f.offset())
            .map(|f| (f, offset & (FUNCTION_BYTES - 1)))
    }
}

pub fn board_spec() -> BoardSpec {
    BoardSpec {
        // extended-table code 0 == 16 MB, with a board ROM
        board_type: ERT_ZORROIII | ERTF_DIAGVALID,
        product: PRODUCT,
        flags: ERFF_ZORRO_III | ERFF_EXTENDED,
        manufacturer: MANUFACTURER,
        serial: 0,
        init_diag_vec: ROM_BASE as u16,
        size_bytes: WINDOW_BYTES,
    }
}

/// The board's own part, which cannot be written. `functions` has the bits of those there.
pub fn read(offset: u32, functions: u32) -> u8 {
    let lane = (offset & 3) as usize;
    match offset & !3 {
        reg::MAGIC => MAGIC.to_be_bytes()[lane],
        reg::VERSION => PROTOCOL_VERSION.to_be_bytes()[lane],
        reg::FUNCTIONS => functions.to_be_bytes()[lane],
        _ => offset
            .checked_sub(ROM_BASE)
            .and_then(|at| DIAG_ROM.get(at as usize))
            .copied()
            .unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_function_has_its_own_part() {
        assert_eq!(Function::at(0xFFFF), None);
        assert_eq!(Function::at(0x1_0000), Some((Function::DeviceTree, 0)));
        assert_eq!(Function::at(0x2_1004), Some((Function::Input, 0x1004)));
        assert_eq!(Function::at(0x3_FFFF), Some((Function::Clock, 0xFFFF)));
        assert_eq!(Function::at(0x4_00F0), Some((Function::Timer, 0xF0)));
        assert_eq!(Function::at(0x5_0000), None);
        assert_eq!(Function::at(u32::MAX), None);
        assert_eq!(read(u32::MAX, 0), 0);
        assert_eq!(read(reg::FUNCTIONS + 3, 5), 5);
        // As the 68k code finds them.
        for f in [
            Function::DeviceTree,
            Function::Input,
            Function::Clock,
            Function::Timer,
        ] {
            assert_eq!((f.bit().trailing_zeros() + 1) << 16, f.offset());
        }
        // The ROMs of the functions fit.
        for rom in [
            crate::dtboard::DIAG_ROM,
            crate::input::DIAG_ROM,
            crate::clock::DIAG_ROM,
            DIAG_ROM,
        ] {
            assert!(ROM_BASE as usize + rom.len() <= FUNCTION_BYTES as usize);
        }
    }
}
