//! `dtboard` -- the Zorro III card that hands the guest the machine's
//! description as a flattened device tree (`docs/devicetree-resource.md`,
//! GitHub issue #19).
//!
//! It is read-only from the guest's side and carries its own guest code: a
//! DiagArea board ROM ([`DIAG_ROM`]) holding `devicetree.resource`, the same
//! arrangement as `pcibridge`'s `pcie.library` ROM, so nothing is installed
//! on a disk and no Kickstart is modified.
//!
//! # Why a doorbell
//!
//! The tree must describe the *final* memory map, and a guest can only know
//! it is final once expansion has finished configuring boards. The resource
//! therefore rings [`reg::LATCH`] from its init; the bus then generates the
//! tree from the live map ([`crate::fdt::build_machine_tree`], addresses from
//! `MachineBus`, never constants) into the borrowed buffer and publishes it
//! here. [`reg::STATUS`] says whether that worked, so a failure is a
//! register value rather than a silently empty tree.
//!
//! # Register file
//!
//! One hot longword per 4-byte slot, big-endian lanes (the project's idiom,
//! `pcibridge`'s `byte_of`). All read-only except [`reg::LATCH`].
//!
//! | Offset | Name | |
//! |---|---|---|
//! | `0x00` | `MAGIC` | `'DTRE'` |
//! | `0x04` | `VERSION` | [`PROTOCOL_VERSION`] |
//! | `0x08` | `FDT_LEN` | blob length, 0 until a latch succeeds |
//! | `0x0C` | `FDT_OFFSET` | [`BLOB_OFFSET`] |
//! | `0x10` | `LATCH` | write: snapshot the live machine |
//! | `0x14` | `STATUS` | [`status`] of the last latch |
//! | [`ROM_BASE`]`..` | board ROM | [`DIAG_ROM`] |
//! | [`BLOB_OFFSET`]`..+len` | the blob | big-endian FDT |
//!
//! Anything unnamed reads `0`. Hostile input: the guest can only write
//! `LATCH` (anything else is discarded), a latch is idempotent (the blob is
//! simply regenerated), and the blob window never serves a byte past the
//! length of the tree actually generated.

use crate::autoconfig::{BoardSpec, ERTF_DIAGVALID, ERT_ZORROIII};

/// Manufacturer shared by every card of this machine.
pub const MANUFACTURER: u16 = 0x07DB;
/// This card's product number: `hostblk` 1, `fastram` 2, `input` 3,
/// `rtgboard` 4, `pktport` 5, `pcibridge` 6 and 7.
pub const PRODUCT: u8 = 8;

/// The value [`reg::VERSION`] reports.
pub const PROTOCOL_VERSION: u32 = 1;
/// `'DTRE'`.
pub const MAGIC: u32 = 0x4454_5245;

/// The embedded board ROM: DiagArea + loader + `devicetree.resource`,
/// rebuilt by `scripts/build-dt-rom.sh` (`--check` in CI-adjacent runs).
pub const DIAG_ROM: &[u8] = include_bytes!("../../../assets/dt-rom/dt-diagrom.bin");

/// Where [`DIAG_ROM`] sits in the window (the loader's `DT_ROM_BASE`;
/// `scripts/build-dt-rom.sh` asserts they agree).
pub const ROM_BASE: u32 = 0x1000;
/// Where the blob starts in the window.
pub const BLOB_OFFSET: u32 = 0x8000;
/// Most blob bytes the window can serve.
pub const BLOB_MAX: usize = 0x8000;

/// A 16 MB Zorro III window (extended-table code 0), like every other
/// Zorro III card here: the registers, ROM and blob live in its first
/// 64 KB and the rest reads `0`.
pub const WINDOW_BYTES: u32 = 0x0100_0000;

const ERFF_ZORRO_III: u8 = 1 << 4;
const ERFF_EXTENDED: u8 = 1 << 5;

/// Register offsets.
pub mod reg {
    pub const MAGIC: u32 = 0x00;
    pub const VERSION: u32 = 0x04;
    pub const FDT_LEN: u32 = 0x08;
    pub const FDT_OFFSET: u32 = 0x0C;
    pub const LATCH: u32 = 0x10;
    pub const STATUS: u32 = 0x14;
}

/// [`reg::STATUS`] values.
pub mod status {
    /// `LATCH` has not been written.
    pub const NEVER: u32 = 0;
    /// The tree was generated; `FDT_LEN`/`FDT_OFFSET` are valid.
    pub const OK: u32 = 1;
    /// Generation failed (buffer too small, ...); `FDT_LEN` is 0.
    pub const FAILED: u32 = 2;
}

/// The card.
pub struct Dtboard<'a> {
    blob: &'a mut [u8],
    len: u32,
    status: u32,
    latch_pending: bool,
    /// A tree the host supplied verbatim (`--dtboard-blob`): a latch serves
    /// it as is instead of generating one. Its length, 0 when generating.
    fixed_len: u32,
}

fn in_slot(offset: u32, base: u32) -> bool {
    (base..base + 4).contains(&offset)
}

fn byte_of(value: u32, lane: u32) -> u8 {
    (value >> (8 * (3 - lane))) as u8
}

impl<'a> Dtboard<'a> {
    /// A card serving trees built into `blob` (at most [`BLOB_MAX`] bytes of
    /// it are ever served).
    pub fn new(blob: &'a mut [u8]) -> Self {
        Dtboard {
            blob,
            len: 0,
            status: status::NEVER,
            latch_pending: false,
            fixed_len: 0,
        }
    }

    /// The reset line: no tree is served until the guest asks for one.
    pub fn reset(&mut self) {
        self.len = 0;
        self.status = status::NEVER;
        self.latch_pending = false;
    }

    /// A card that serves `blob[..len]` exactly as given, whatever it
    /// contains, instead of generating the machine's tree: for operators who
    /// bring their own device tree, and for tests that need a guest to meet a
    /// hostile one. A `len` of 0 or past the window is refused at latch time
    /// ([`status::FAILED`]), like a failed generation.
    pub fn with_fixed_tree(blob: &'a mut [u8], len: usize) -> Self {
        let mut c = Self::new(blob);
        c.fixed_len = u32::try_from(len).unwrap_or(u32::MAX).max(1);
        c
    }

    /// Whether this card serves a host-supplied tree rather than generating.
    pub fn is_fixed(&self) -> bool {
        self.fixed_len != 0
    }

    /// The AUTOCONFIG identity.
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

    /// Read a byte of the window.
    pub fn read(&self, offset: u32) -> u8 {
        match offset {
            o if in_slot(o, reg::MAGIC) => byte_of(MAGIC, o - reg::MAGIC),
            o if in_slot(o, reg::VERSION) => byte_of(PROTOCOL_VERSION, o - reg::VERSION),
            o if in_slot(o, reg::FDT_LEN) => byte_of(self.len, o - reg::FDT_LEN),
            o if in_slot(o, reg::FDT_OFFSET) => byte_of(BLOB_OFFSET, o - reg::FDT_OFFSET),
            o if in_slot(o, reg::LATCH) => 0, // write-only
            o if in_slot(o, reg::STATUS) => byte_of(self.status, o - reg::STATUS),
            o if (ROM_BASE..ROM_BASE + DIAG_ROM.len() as u32).contains(&o) => {
                DIAG_ROM[(o - ROM_BASE) as usize]
            }
            o if o >= BLOB_OFFSET && o - BLOB_OFFSET < self.len => {
                self.blob[(o - BLOB_OFFSET) as usize]
            }
            _ => 0,
        }
    }

    /// Write a byte of the window: only [`reg::LATCH`] does anything, and
    /// only its low-order byte (so a longword store rings it once, however
    /// the bus decomposes it).
    pub fn write(&mut self, offset: u32, value: u8) {
        let _ = value;
        if offset == reg::LATCH + 3 {
            self.latch_pending = true;
        }
    }

    /// Whether the guest rang the doorbell since the last call (clears it).
    /// The bus calls this after every write to the card and, if set,
    /// generates the tree and calls [`Self::publish`].
    pub fn take_latch(&mut self) -> bool {
        core::mem::take(&mut self.latch_pending)
    }

    /// Generate a tree into the card's buffer with `build` (which returns the
    /// blob size) and publish it. A failure, or a tree larger than the
    /// window serves, leaves [`reg::FDT_LEN`] at 0 and reports
    /// [`status::FAILED`].
    pub fn publish<E>(&mut self, build: impl FnOnce(&mut [u8]) -> Result<usize, E>) {
        let cap = self.blob.len().min(BLOB_MAX);
        if self.fixed_len != 0 {
            // Serve the supplied bytes as they are; only the window bounds
            // are the host's to enforce.
            if (self.fixed_len as usize) <= cap {
                self.len = self.fixed_len;
                self.status = status::OK;
            } else {
                self.len = 0;
                self.status = status::FAILED;
            }
            return;
        }
        match build(&mut self.blob[..cap]) {
            Ok(n) if n <= cap => {
                self.len = n as u32;
                self.status = status::OK;
            }
            _ => {
                self.len = 0;
                self.status = status::FAILED;
            }
        }
    }

    /// The published blob, for the host's own checks.
    pub fn blob(&self) -> &[u8] {
        &self.blob[..self.len as usize]
    }

    /// The last latch's outcome ([`status`]).
    pub fn status(&self) -> u32 {
        self.status
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fdt::{build_machine_tree, Fdt, MachineDesc};

    extern crate std;
    use std::vec;

    fn read32(c: &Dtboard<'_>, base: u32) -> u32 {
        (0..4).fold(0, |a, i| (a << 8) | c.read(base + i) as u32)
    }

    fn desc() -> MachineDesc<'static> {
        MachineDesc {
            cpu: "68040",
            memory: [(0, 0x0020_0000), (0x4000_0000, 0x1000_0000)],
            memory_count: 2,
            unannounced: None,
            pci: None,
            i8042: None,
        }
    }

    #[test]
    fn identity_is_a_zorro_iii_board_with_a_diagarea() {
        let s = Dtboard::board_spec();
        assert_eq!(s.manufacturer, 0x07DB);
        assert_eq!(s.product, PRODUCT);
        assert_eq!(s.board_type & 0xC0, ERT_ZORROIII);
        assert_ne!(s.board_type & ERTF_DIAGVALID, 0);
        assert_eq!(s.init_diag_vec as u32, ROM_BASE);
        for other in [
            crate::mirage::PRODUCT,
            crate::hostblk::PRODUCT,
            crate::fastram::PRODUCT,
            crate::input::PRODUCT,
            crate::rtgboard::PRODUCT,
            crate::pktport::PRODUCT,
            crate::pcibridge::PRODUCT,
            crate::pcibridge::PRODUCT_PCIE,
        ] {
            assert_ne!(PRODUCT, other, "product numbers must stay distinct");
        }
    }

    #[test]
    fn registers_before_any_latch() {
        let mut buf = vec![0u8; 4096];
        let c = Dtboard::new(&mut buf);
        assert_eq!(read32(&c, reg::MAGIC), MAGIC);
        assert_eq!(read32(&c, reg::VERSION), PROTOCOL_VERSION);
        assert_eq!(read32(&c, reg::FDT_LEN), 0);
        assert_eq!(read32(&c, reg::FDT_OFFSET), BLOB_OFFSET);
        assert_eq!(read32(&c, reg::STATUS), status::NEVER);
        assert_eq!(c.read(BLOB_OFFSET), 0, "no blob before a latch");
    }

    #[test]
    fn latch_publishes_exactly_the_generated_tree() {
        let mut buf = vec![0u8; 4096];
        let mut c = Dtboard::new(&mut buf);
        assert!(!c.take_latch());
        // a longword store decomposes into four byte writes: rings once
        for i in 0..4 {
            c.write(reg::LATCH + i, 1);
        }
        assert!(c.take_latch());
        assert!(!c.take_latch(), "taking clears it");
        c.publish(|b| build_machine_tree(&desc(), b));
        assert_eq!(read32(&c, reg::STATUS), status::OK);
        let len = read32(&c, reg::FDT_LEN);
        assert!(len > 40);
        let served: std::vec::Vec<u8> = (0..len).map(|i| c.read(BLOB_OFFSET + i)).collect();
        let fdt = Fdt::new(&served).expect("what the guest reads is a valid FDT");
        assert_eq!(fdt.total_size(), len as usize);
        fdt.validate().unwrap();
        assert_eq!(c.read(BLOB_OFFSET + len), 0, "nothing served past the tree");
        assert_eq!(&served[..], c.blob());
    }

    #[test]
    fn a_failed_build_is_a_status_not_an_empty_success() {
        let mut buf = vec![0u8; 64]; // far too small
        let mut c = Dtboard::new(&mut buf);
        c.publish(|b| build_machine_tree(&desc(), b));
        assert_eq!(c.status(), status::FAILED);
        assert_eq!(read32(&c, reg::FDT_LEN), 0);
        assert_eq!(c.read(BLOB_OFFSET), 0);
    }

    #[test]
    fn a_later_failure_clears_an_earlier_success() {
        let mut buf = vec![0u8; 4096];
        let mut c = Dtboard::new(&mut buf);
        c.publish(|b| build_machine_tree(&desc(), b));
        assert_eq!(c.status(), status::OK);
        c.publish(|_| Err::<usize, ()>(()));
        assert_eq!(c.status(), status::FAILED);
        assert_eq!(read32(&c, reg::FDT_LEN), 0);
    }

    #[test]
    fn only_the_latch_is_writable_and_nothing_else_changes() {
        let mut buf = vec![0u8; 4096];
        let mut c = Dtboard::new(&mut buf);
        c.publish(|b| build_machine_tree(&desc(), b));
        let before: std::vec::Vec<u8> = (0..0x20).map(|o| c.read(o)).collect();
        for o in (0..0x20u32).filter(|o| !(reg::LATCH..reg::LATCH + 4).contains(o)) {
            c.write(o, 0xFF);
        }
        c.write(BLOB_OFFSET, 0xFF);
        c.write(ROM_BASE, 0xFF);
        assert!(!c.take_latch(), "no other offset rings the doorbell");
        let after: std::vec::Vec<u8> = (0..0x20).map(|o| c.read(o)).collect();
        assert_eq!(before, after);
        assert_ne!(c.read(BLOB_OFFSET), 0xFF);
    }

    #[test]
    fn a_fixed_tree_is_served_verbatim_even_if_hostile() {
        let mut buf = vec![0xA5u8; 256];
        let mut c = Dtboard::with_fixed_tree(&mut buf, 100);
        assert!(c.is_fixed());
        c.publish(|_| Err::<usize, ()>(())); // generation is never consulted
        assert_eq!(c.status(), status::OK);
        assert_eq!(read32(&c, reg::FDT_LEN), 100);
        assert_eq!(c.read(BLOB_OFFSET), 0xA5);
        assert_eq!(c.read(BLOB_OFFSET + 99), 0xA5);
        assert_eq!(c.read(BLOB_OFFSET + 100), 0);
    }

    #[test]
    fn a_fixed_tree_longer_than_its_buffer_or_empty_fails_closed() {
        let mut buf = vec![0u8; 64];
        let mut c = Dtboard::with_fixed_tree(&mut buf, 65);
        c.publish(|_| Err::<usize, ()>(()));
        assert_eq!(c.status(), status::FAILED);
        assert_eq!(read32(&c, reg::FDT_LEN), 0);
        let mut buf = vec![0u8; 64];
        let mut c = Dtboard::with_fixed_tree(&mut buf, 0);
        assert!(
            c.is_fixed(),
            "len 0 is a fixed, refused tree, not generation"
        );
        c.publish(|_| Err::<usize, ()>(()));
        assert_eq!(
            read32(&c, reg::FDT_LEN),
            1,
            "clamped to 1 byte: the guest rejects it"
        );
    }

    #[test]
    fn the_rom_is_a_well_formed_diagarea_below_the_blob_window() {
        let rom = DIAG_ROM;
        assert!(!rom.is_empty(), "run scripts/build-dt-rom.sh");
        assert_eq!(rom[0], 0x90);
        assert_eq!(rom[1], 0);
        let da_size = u16::from_be_bytes([rom[2], rom[3]]) as usize;
        let diag = u16::from_be_bytes([rom[4], rom[5]]) as usize;
        let boot = u16::from_be_bytes([rom[6], rom[7]]) as usize;
        assert!(da_size > 14 && da_size < rom.len());
        assert!(diag >= 14 && diag < da_size && boot >= 14 && boot < da_size);
        assert_eq!(&rom[8..14], &[0; 6]);
        assert!(ROM_BASE as usize + rom.len() <= BLOB_OFFSET as usize);
        let c_buf = &mut [0u8; 8];
        let c = Dtboard::new(c_buf);
        for (i, want) in rom.iter().enumerate() {
            assert_eq!(c.read(ROM_BASE + i as u32), *want, "ROM byte {i}");
        }
        assert_eq!(c.read(ROM_BASE + rom.len() as u32), 0);
    }

    /// The ROM embeds `devicetree.resource`; a resource rebuilt without
    /// rebuilding the ROM would leave the board shipping stale code.
    /// `scripts/build-dt-rom.sh --check` catches that but needs vasm; this
    /// needs nothing, so plain `cargo test` does: the committed hunk file's
    /// CODE payload must appear verbatim, once, as the blob's image.
    #[test]
    fn rom_embeds_the_committed_resource_not_a_stale_copy() {
        const RES: &[u8] = include_bytes!("../../../m68k/devicetree-resource/devicetree.resource");
        let be = |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
        assert_eq!(be(RES, 0), 0x3F3);
        let mut i = 4;
        while be(RES, i) != 0 {
            i += 4 + 4 * be(RES, i) as usize;
        }
        i += 4;
        assert_eq!((be(RES, i + 4), be(RES, i + 8)), (0, 0), "exactly one hunk");
        i += 12 + 4;
        assert_eq!(be(RES, i), 0x3E9, "a CODE hunk");
        let longs = (be(RES, i + 4) & 0x3FFF_FFFF) as usize;
        let code = &RES[i + 8..i + 8 + 4 * longs];
        let at = DIAG_ROM
            .windows(code.len())
            .position(|w| w == code)
            .expect("the committed resource's code is in the ROM -- run scripts/build-dt-rom.sh");
        assert_eq!(at % 4, 0);
        // the blob header immediately precedes the image: "PCRB", size
        assert_eq!(&DIAG_ROM[at - 16..at - 12], b"PCRB");
        assert_eq!(be(DIAG_ROM, at - 12) as usize, code.len());
        // exactly one copy
        assert_eq!(
            DIAG_ROM.windows(code.len()).filter(|w| *w == code).count(),
            1
        );
    }
}
