//! The block-device seam shared by every storage device this machine has
//! presented: [`SECTOR_BYTES`] and the [`BlockDevice`] trait a device's
//! register model reads and writes sectors through.
//!
//! This lived in `gayle.rs` originally -- Gayle IDE was the machine's
//! first storage device, and this trait was its handover to the host,
//! not a general-purpose abstraction designed up front. It moved here
//! once `hostblk` and `mirage` both needed it too, and it now outlives
//! Gayle itself: `hostblk` retired Gayle (`docs/device-ledger.md`), but
//! `hostblk` and `mirage` both still implement their storage against
//! this same trait, and `machine-hosted`'s `FileBlockDevice` still works
//! unchanged behind either of them.

/// Bytes in one sector. LBA28 throughout: 128 GB is far beyond anything
/// this machine will present, and the OS-side limit is lower still.
pub const SECTOR_BYTES: usize = 512;

/// The backing store behind a block device's register interface.
///
/// `machine-core` has no allocator and no file I/O, so the host supplies
/// the storage: a file-backed image in the hosted runner, an embedded
/// image on a bare-metal board layer. Returning `false` from either
/// method surfaces to the guest as a device error rather than a panic --
/// the guest controls the LBA and must not be able to fault the machine.
pub trait BlockDevice {
    /// Total addressable sectors.
    fn sector_count(&self) -> u64;

    /// Read one sector. `false` reports a device error to the guest.
    fn read_sector(&mut self, lba: u64, buf: &mut [u8; SECTOR_BYTES]) -> bool;

    /// Write one sector. `false` reports a device error to the guest.
    fn write_sector(&mut self, lba: u64, buf: &[u8; SECTOR_BYTES]) -> bool;

    /// Read consecutive sectors, as many as `buf` holds, in one go. `false`: not done, for any
    /// reason, and the caller is to read them one by one, which finds out which one is bad.
    /// `buf` may hold anything then.
    /// For a store where each call costs much, such as UEFI's.
    fn read_sectors(&mut self, _lba: u64, _buf: &mut [u8]) -> bool {
        false
    }

    /// Write consecutive sectors, as [`BlockDevice::read_sectors`] reads them. Any of them may
    /// have been written when it returns `false`, those after a bad one too.
    fn write_sectors(&mut self, _lba: u64, _buf: &[u8]) -> bool {
        false
    }
}

/// The image of a CD, in memory: for a board that has read it from a file before it gave the
/// disks away. For `MachineBus::with_hostblk_cd`.
pub struct MemoryCd<'a>(&'a [[u8; SECTOR_BYTES]]);

impl<'a> MemoryCd<'a> {
    /// `None` if it is no ISO 9660 image, by the mark of its first volume descriptor.
    pub fn new(image: &'a [u8]) -> Option<Self> {
        let is_iso = image.get(16 * 2048 + 1..)?.starts_with(b"CD001");
        is_iso.then_some(MemoryCd(image.as_chunks().0))
    }

    /// Whether the volume is bigger than the image, as with one that was not copied to its end.
    pub fn is_cut_off(&self) -> bool {
        // The volume's size in blocks of 2048 bytes, at byte 80 of the descriptor.
        let blocks = self
            .0
            .get(64)
            .map_or(0, |s| u32::from_le_bytes([s[80], s[81], s[82], s[83]]));
        u64::from(blocks) * 4 > self.sector_count()
    }
}

impl BlockDevice for MemoryCd<'_> {
    fn sector_count(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_sector(&mut self, lba: u64, buf: &mut [u8; SECTOR_BYTES]) -> bool {
        let sector = usize::try_from(lba).ok().and_then(|n| self.0.get(n));
        if let Some(sector) = sector {
            *buf = *sector;
        }
        sector.is_some()
    }

    fn write_sector(&mut self, _: u64, _: &[u8; SECTOR_BYTES]) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cd_in_memory_is_read_and_not_written() {
        let mut image = std::vec![0; 17 * 2048 + 100];
        assert!(MemoryCd::new(&image).is_none());
        assert!(MemoryCd::new(&image[..16 * 2048]).is_none());
        image[16 * 2048 + 1..][..5].copy_from_slice(b"CD001");
        image[16 * 2048 + 80] = 18;
        assert!(MemoryCd::new(&image).unwrap().is_cut_off());
        image[16 * 2048 + 80] = 17;
        let mut cd = MemoryCd::new(&image).unwrap();
        assert!(!cd.is_cut_off());
        // What is left at the end is no sector.
        assert_eq!(cd.sector_count(), 17 * 4);
        let mut buf = [0; SECTOR_BYTES];
        assert!(cd.read_sector(64, &mut buf));
        assert_eq!(&buf[..6], b"\0CD001");
        assert!(!cd.read_sector(68, &mut buf));
        assert!(!cd.read_sector(u64::MAX, &mut buf));
        assert!(!cd.write_sector(0, &buf));
    }
}
