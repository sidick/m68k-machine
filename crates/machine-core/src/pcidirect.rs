//! PCI memory that the guest has outside the `pcibridge` board
//! (`docs/pcibridge-protocol.md` §5c).
//!
//! The board's aperture is 8 MB, and a graphics card has registers of 16 MB and a frame
//! buffer of 256. A board as large as that would compete with fast RAM for the space where
//! Zorro III boards go. So the guest's library asks for a range of PCI memory, and this finds
//! a place for it above all boards: at its own PCI address if that is free.

/// Zorro III boards and fast RAM end here. If a guest places a board above it all the same,
/// `MachineBus` stops offering these ranges.
pub const BASE: u32 = 0x8000_0000;

/// What is above is a PowerPC's ([`crate::ppc`]), and stays free without one too. On a PC firmware is
/// there, and no card.
const END: u64 = crate::ppc::SHARED_BASE as u64;

/// Ranges start and end at multiples of this.
const PAGE: u64 = 0x1_0000;

/// A range elsewhere than at its PCI address is aligned to its size, but to no more than this.
const MOST_ALIGNED: u64 = 0x100_0000;

/// How many ranges there can be. The library asks only for BARs that suit no slice.
pub const RANGES: usize = 32;

#[derive(Clone, Copy, Default)]
struct Range {
    guest: u32,
    /// `0`: not in use.
    len: u32,
    pci: u64,
}

impl Range {
    fn pci(&self, address: u32) -> Option<u64> {
        let offset = address.checked_sub(self.guest)?;
        (offset < self.len).then(|| self.pci + u64::from(offset))
    }
}

/// The ranges that the guest has.
#[derive(Default)]
pub struct DirectMap {
    ranges: [Range; RANGES],
    count: usize,
    /// The one that was used last: drawing stays within one.
    last: usize,
}

impl DirectMap {
    /// The PCI address behind the guest's `address`.
    pub fn pci(&mut self, address: u32) -> Option<u64> {
        if let Some(pci) = self.ranges[self.last].pci(address) {
            return Some(pci);
        }
        let used = &self.ranges[..self.count];
        let (at, pci) = (used.iter().enumerate()).find_map(|(i, r)| Some((i, r.pci(address)?)))?;
        self.last = at;
        Some(pci)
    }

    /// Whether [`Self::pci`] has an answer.
    pub fn covers(&self, address: u32) -> bool {
        self.ranges[self.last].pci(address).is_some()
            || (self.ranges[..self.count].iter()).any(|r| r.pci(address).is_some())
    }

    /// Give the guest `len` bytes of PCI memory at `pci`. Returns where it has them, or `None`
    /// if there is no room.
    pub fn map(&mut self, pci: u64, len: u32) -> Option<u32> {
        let last = pci.checked_add(u64::from(len.checked_sub(1)?))?;
        let used = &self.ranges[..self.count];
        // A range that has it all already.
        if let Some(r) = used
            .iter()
            .find(|r| pci >= r.pci && last - r.pci < u64::from(r.len))
        {
            return Some(r.guest + (pci - r.pci) as u32);
        }
        let from = pci & !(PAGE - 1);
        let bytes = (last - from) / PAGE * PAGE + PAGE;
        from.checked_add(bytes - 1)?;
        let guest = self
            .is_free(from, bytes)
            .then_some(from)
            .or_else(|| self.room(bytes))?;
        let slot = self.ranges.get_mut(self.count)?;
        *slot = Range {
            guest: guest as u32,
            len: bytes as u32,
            pci: from,
        };
        self.count += 1;
        Some((guest + (pci - from)) as u32)
    }

    /// Whether `bytes` at the guest's address `at` are within bounds and nobody's.
    fn is_free(&self, at: u64, bytes: u64) -> bool {
        at >= u64::from(BASE)
            && at.checked_add(bytes).is_some_and(|end| end <= END)
            && self.in_the_way(at, bytes).is_none()
    }

    /// The end of a range that overlaps.
    fn in_the_way(&self, at: u64, bytes: u64) -> Option<u64> {
        self.ranges[..self.count]
            .iter()
            .map(|r| (u64::from(r.guest), u64::from(r.guest) + u64::from(r.len)))
            .find(|(from, to)| *from < at + bytes && at < *to)
            .map(|(_, to)| to)
    }

    fn room(&self, bytes: u64) -> Option<u64> {
        let align = bytes.checked_next_power_of_two()?.min(MOST_ALIGNED);
        let mut at = u64::from(BASE);
        while at + bytes <= END {
            match self.in_the_way(at, bytes) {
                Some(end) => at = end.next_multiple_of(align),
                None => return Some(at),
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_range_is_over_what_a_powerpc_has() {
        let mut map = DirectMap::default();
        let end = END as u32;
        assert_eq!(map.map(END - 0x1_0000, 0x1_0000), Some(end - 0x1_0000));
        for pci in [END - 0x2_0000, END, 0xFFFE_0000] {
            let at = map.map(pci, 0x3_0000 - 1).unwrap();
            assert!(at < end - 0x3_0000, "{pci:x} at {at:x}");
        }
    }

    #[test]
    fn a_range_is_at_its_own_address_if_it_can_be() {
        let mut map = DirectMap::default();
        assert_eq!(map.map(0xC000_1000, 0x10_0000), Some(0xC000_1000));
        assert_eq!(map.pci(0xC000_1000), Some(0xC000_1000));
        assert_eq!(map.pci(0xC010_0FFF), Some(0xC010_0FFF));
        // Whole pages.
        assert_eq!(map.pci(0xC000_0000), Some(0xC000_0000));
        assert_eq!(map.pci(0xC011_0000), None);
        assert_eq!(map.pci(0xBFFF_FFFF), None);
        assert!(map.covers(0xC000_1000) && !map.covers(0xC011_0000));
        // The same again, and a part of it.
        assert_eq!(map.map(0xC000_1000, 0x10_0000), Some(0xC000_1000));
        assert_eq!(map.map(0xC008_0000, 0x1000), Some(0xC008_0000));
        assert_eq!(map.count, 1);
    }

    #[test]
    fn a_range_that_cannot_be_there_is_put_where_nothing_is() {
        let mut map = DirectMap::default();
        assert_eq!(map.map(0x8000_0000, 0x100_0000), Some(0x8000_0000));
        // Above 4 GiB, and below where boards end.
        let high = 0x40_0000_0000;
        assert_eq!(map.map(high, 0x1000_0000), Some(0x8100_0000));
        assert_eq!(map.map(0x2000_0000, 0x1_0000), Some(0x9100_0000));
        assert_eq!(map.pci(0x8100_0004), Some(high + 4));
        assert_eq!(map.pci(0x90FF_FFFF), Some(high + 0x0FFF_FFFF));
        assert_eq!(map.pci(0x9100_0000), Some(0x2000_0000));
        // Its own address is taken by the one above 4 GiB.
        assert_eq!(map.map(0x8800_0000, 0x10_0000), Some(0x9110_0000));
        assert_eq!(map.pci(0x8800_0000), Some(high + 0x700_0000));
        assert_eq!(map.pci(0x9110_0000), Some(0x8800_0000));
    }

    #[test]
    fn what_does_not_fit_is_refused() {
        let mut map = DirectMap::default();
        assert_eq!(map.map(0x9000_0000, 0), None);
        assert_eq!(map.map(u64::MAX, 2), None);
        assert_eq!(
            map.map(0x1_0000_0000, 0x7FFF_0001),
            None,
            "2 GB are not free"
        );
        assert_eq!(map.map(0x1_0000_0000, u32::MAX), None);
        assert_eq!(map.count, 0);
        // The very end of PCI memory is a place like others, that of the guest's is not.
        assert_eq!(map.map(u64::MAX - 0xFFFF, 0x1_0000), Some(BASE));
        assert_eq!(map.pci(BASE + 0xFFFF), Some(u64::MAX));
        assert_eq!(map.map(0xFFFF_0000, 0x1_0000), Some(BASE + 0x1_0000));
        for i in 2..RANGES as u64 {
            assert!(map.map(i << 40, 0x1_0000).is_some());
        }
        assert_eq!(map.map(1 << 60, 0x1_0000), None, "the table is full");
    }
}
