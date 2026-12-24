//! Message interrupts (MSI and MSI-X) for the guest's PCI functions.
//!
//! A function with this capability raises an interrupt by writing a value to
//! an address. The guest must not choose either: the address is the host's
//! interrupt controller. So the guest's library asks (`docs/pcibridge-protocol.md`
//! section 8a) and [`Messages`] programs the function, over the same
//! [`PciBackend`] accesses the guest's own go through. The virtual bus and a
//! real one therefore run the same code; each only says where messages go
//! ([`PciBackend::message_target`]) and which have come
//! ([`PciBackend::take_messages`]).
//!
//! There are up to [`SLOTS`] *slots* for all functions together, one bit each.
//! A function's vector `n` is the `n`-th lowest slot it holds.
//!
//! The rules of `docs/pcie-library.md` section 8.5.1 hold: every write is read
//! back, a function that already sends messages is not taken over, and after a
//! failed write the slots stay held until the function is seen to be off.
//!
//! While messages are on offer the guest cannot write what is programmed here
//! by another way ([`Messages::refuses_config`], [`Messages::refuses_mem`]).
//! That guards against mistakes. It is no protection against a hostile guest,
//! which can make a bus master write anywhere where there is no IOMMU.

use crate::pci::{AccessWidth, Bdf, PciBackend};

/// The most slots there can be: the bits of one register.
pub const SLOTS: usize = 32;

/// Where a backend's messages go: slot `n` is `data + n` written to `address`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MessageTarget {
    pub address: u64,
    /// A multiple of [`SLOTS`], as a function with several MSI vectors sets
    /// the low bits itself.
    pub data: u32,
    /// How many slots there are, 1 to [`SLOTS`].
    pub count: u32,
}

impl MessageTarget {
    fn is_valid(&self) -> bool {
        (1..=SLOTS as u32).contains(&self.count)
            && self.data.is_multiple_of(SLOTS as u32)
            && self.data <= 0xFFFF
            && self.address & 3 == 0
    }

    fn all(&self) -> u32 {
        u32::MAX >> (SLOTS as u32 - self.count)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Msi,
    MsiX,
}

/// Why a request failed. The values are those of the bridge's `MSG_STATUS`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Error {
    /// The request makes no sense.
    Invalid = 2,
    /// The function (or this host) cannot do it.
    NotSupported = 3,
    NoDevice = 4,
    /// Not enough free slots, or vectors in the function.
    NoMemory = 5,
    /// The function holds slots, or sends messages already.
    Busy = 6,
    /// The function did not take a write, or cannot be read.
    Io = 7,
}

/// A stretch of PCI memory, `[start, end)`.
type Range = (u64, u64);

/// A function that holds slots.
#[derive(Clone, Copy)]
struct Holder {
    bdf: Bdf,
    kind: Kind,
    cap: u16,
    slots: u32,
    /// MSI-X: the vector table, and the pending bits.
    table: Range,
    pba: Range,
    /// Whether the function's INTx was off before [`Messages::open`] turned it off.
    intx_was_off: Option<bool>,
}

const COMMAND: u16 = 0x04;
const COMMAND_MEMORY: u32 = 1 << 1;
const COMMAND_INTX_OFF: u32 = 1 << 10;
const STATUS: u16 = 0x06;
const STATUS_CAP_LIST: u32 = 1 << 4;
const HEADER_TYPE: u16 = 0x0E;
const BAR0: u16 = 0x10;
const BARS_END: u16 = 0x28;
const CAP_POINTER: u16 = 0x34;

const CAP_MSI: u32 = 0x05;
const CAP_MSIX: u32 = 0x11;

const MSI_ENABLE: u32 = 1 << 0;
const MSI_COUNT: u32 = 7 << 4;
const MSI_64BIT: u32 = 1 << 7;
const MSI_MASKABLE: u32 = 1 << 8;

const MSIX_ENABLE: u32 = 1 << 15;
const MSIX_MASK_ALL: u32 = 1 << 14;
const MSIX_CAP_LEN: u16 = 12;
const MSIX_ENTRY: u64 = 16;

/// One function's registers.
struct Function<'b> {
    backend: &'b mut dyn PciBackend,
    bdf: Bdf,
}

impl Function<'_> {
    fn read(&mut self, offset: u16, width: AccessWidth) -> u32 {
        self.backend.config_read(self.bdf, offset, width)
    }

    fn read16(&mut self, offset: u16) -> u32 {
        self.read(offset, AccessWidth::W16)
    }

    fn read32(&mut self, offset: u16) -> u32 {
        self.read(offset, AccessWidth::W32)
    }

    /// Write, and check that the bits in `care` arrived.
    fn write(
        &mut self,
        offset: u16,
        width: AccessWidth,
        value: u32,
        care: u32,
    ) -> Result<(), Error> {
        self.backend.config_write(self.bdf, offset, width, value);
        let got = self.read(offset, width);
        (got & care == value & care).then_some(()).ok_or(Error::Io)
    }

    fn mem_write(&mut self, addr: u64, value: u32) -> Result<(), Error> {
        self.backend.mem_write(addr, AccessWidth::W32, value);
        let got = self.backend.mem_read(addr, AccessWidth::W32);
        (got == value).then_some(()).ok_or(Error::Io)
    }

    /// Set or clear the mask bit of the MSI-X vector at `entry`.
    fn mask_entry(&mut self, entry: u64, mask: bool) -> Result<(), Error> {
        let control = self.backend.mem_read(entry + 12, AccessWidth::W32);
        if control == u32::MAX {
            return Err(Error::Io); // nothing answers
        }
        self.mem_write(entry + 12, control & !1 | mask as u32)
    }

    /// Where capability `id` is, if the function has it.
    fn capability(&mut self, id: u32) -> Result<Option<u16>, Error> {
        let status = self.read16(STATUS);
        if status == 0xFFFF {
            return Err(Error::Io);
        }
        if status & STATUS_CAP_LIST == 0 {
            return Ok(None);
        }
        let mut at = self.read(CAP_POINTER, AccessWidth::W8) as u16 & 0xFC;
        // No more than fit in the space, so that a loop ends.
        for _ in 0..48 {
            if at < 0x40 {
                return Ok(None);
            }
            let head = self.read16(at);
            if head == 0xFFFF {
                return Err(Error::Io);
            }
            if head & 0xFF == id {
                return Ok(Some(at));
            }
            at = (head >> 8) as u16 & 0xFC;
        }
        Err(Error::Io)
    }

    /// A capability's control word.
    fn control(&mut self, cap: u16) -> Result<u32, Error> {
        let control = self.read16(cap + 2);
        (control != 0xFFFF).then_some(control).ok_or(Error::Io)
    }

    /// The address of memory BAR `index`, or `None` if it is none, not
    /// assigned, or the upper half of a 64-bit one.
    fn bar(&mut self, index: u32) -> Option<u64> {
        let mut i = 0;
        while i < 6 {
            let low = self.read32(BAR0 + 4 * i);
            let wide = low & 7 == 4;
            if i as u32 == index {
                if low & 1 != 0 || wide && i == 5 {
                    return None;
                }
                let high = if wide {
                    self.read32(BAR0 + 4 * i + 4)
                } else {
                    0
                };
                let base = (high as u64) << 32 | (low & !0xF) as u64;
                return (base != 0).then_some(base);
            }
            i += if wide { 2 } else { 1 };
        }
        None
    }

    fn set_intx_off(&mut self, off: bool) -> bool {
        let command = self.read16(COMMAND);
        let bit = if off { COMMAND_INTX_OFF } else { 0 };
        let value = command & !COMMAND_INTX_OFF | bit;
        // Not checked: the bit is newer than some cards.
        self.backend
            .config_write(self.bdf, COMMAND, AccessWidth::W16, value);
        command & COMMAND_INTX_OFF != 0
    }
}

impl Holder {
    /// The table entry of the function's vector `n`.
    fn entry(&self, n: u32) -> u64 {
        self.table.0 + MSIX_ENTRY * n as u64
    }

    /// The function's vector numbers for `slots`, as bits.
    fn vectors(&self, slots: u32) -> u32 {
        let mut vectors = 0;
        for (n, slot) in bits(self.slots).enumerate() {
            if slots & 1 << slot != 0 {
                vectors |= 1 << n;
            }
        }
        vectors
    }

    /// Program the function, and leave it silent.
    fn program(&self, f: &mut Function, target: &MessageTarget) -> Result<(), Error> {
        let control = f.control(self.cap)?;
        let (low, high) = (target.address as u32, (target.address >> 32) as u32);
        match self.kind {
            Kind::MsiX => {
                // Some functions show their table only while MSI-X is on. The
                // mask for all of it keeps them quiet meanwhile.
                let both = MSIX_ENABLE | MSIX_MASK_ALL;
                f.write(self.cap + 2, AccessWidth::W16, control | both, both)?;
                let size = (self.table.1 - self.table.0) / MSIX_ENTRY;
                for n in 0..size {
                    f.mask_entry(self.table.0 + MSIX_ENTRY * n, true)?;
                }
                for (n, slot) in bits(self.slots).enumerate() {
                    let entry = self.entry(n as u32);
                    f.mem_write(entry, low)?;
                    f.mem_write(entry + 4, high)?;
                    f.mem_write(entry + 8, target.data + slot)?;
                }
                let off = control & !MSIX_ENABLE | MSIX_MASK_ALL;
                f.write(self.cap + 2, AccessWidth::W16, off, both)
            }
            Kind::Msi => {
                let count = self.slots.count_ones();
                let data = target.data + self.slots.trailing_zeros();
                f.write(self.cap + 4, AccessWidth::W32, low, u32::MAX)?;
                let mut at = self.cap + 8;
                if control & MSI_64BIT != 0 {
                    f.write(at, AccessWidth::W32, high, u32::MAX)?;
                    at += 4;
                }
                f.write(at, AccessWidth::W16, data, 0xFFFF)?;
                if control & MSI_MASKABLE != 0 {
                    let all = u32::MAX >> (32 - count);
                    f.write(at + 4, AccessWidth::W32, all, all)?;
                }
                let value = control & !(MSI_ENABLE | MSI_COUNT) | count.trailing_zeros() << 4;
                let care = MSI_ENABLE | MSI_COUNT;
                f.write(self.cap + 2, AccessWidth::W16, value, care)
            }
        }
    }

    /// Mask or unmask `slots` at the function, as far as it can.
    fn mask(&self, f: &mut Function, slots: u32, mask: bool) -> Result<(), Error> {
        let vectors = self.vectors(slots);
        match self.kind {
            Kind::MsiX => bits(vectors).try_for_each(|n| f.mask_entry(self.entry(n), mask)),
            Kind::Msi => {
                let control = f.control(self.cap)?;
                if control & MSI_MASKABLE == 0 {
                    return Ok(()); // the bridge's own mask has to do
                }
                let wide = control & MSI_64BIT != 0;
                let at = self.cap + if wide { 0x10 } else { 0x0C };
                let old = f.read32(at);
                let new = if mask { old | vectors } else { old & !vectors };
                f.write(at, AccessWidth::W32, new, vectors)
            }
        }
    }

    fn set_enabled(&self, f: &mut Function, on: bool) -> Result<(), Error> {
        let control = f.control(self.cap)?;
        let (value, care) = match self.kind {
            Kind::MsiX => {
                let both = MSIX_ENABLE | MSIX_MASK_ALL;
                let enable = if on { MSIX_ENABLE } else { 0 };
                (control & !both | enable, both)
            }
            Kind::Msi => (control & !MSI_ENABLE | on as u32, MSI_ENABLE),
        };
        f.write(self.cap + 2, AccessWidth::W16, value, care)
    }
}

/// The set bits of `mask`, lowest first.
fn bits(mask: u32) -> impl Iterator<Item = u32> {
    (0..32).filter(move |n| mask & 1 << n != 0)
}

/// Who holds which slots.
pub struct Messages {
    holders: [Option<Holder>; SLOTS],
    /// What spans all tables, so that most accesses need one comparison.
    guarded: Range,
    refused: u32,
}

impl Default for Messages {
    fn default() -> Self {
        Self {
            holders: [None; SLOTS],
            guarded: (0, 0),
            refused: 0,
        }
    }
}

impl Messages {
    /// Where `backend`'s messages go, if it can deliver any.
    pub fn target(backend: &dyn PciBackend) -> Option<MessageTarget> {
        backend.message_target().filter(MessageTarget::is_valid)
    }

    /// Every slot that a function holds.
    pub fn held(&self) -> u32 {
        self.holders
            .iter()
            .flatten()
            .fold(0, |all, h| all | h.slots)
    }

    /// Guest writes dropped by [`Self::refuses_config`] and [`Self::refuses_mem`].
    pub fn refused(&self) -> u32 {
        self.refused
    }

    fn find(&self, bdf: Bdf) -> Option<usize> {
        self.holders
            .iter()
            .position(|h| h.is_some_and(|h| h.bdf == bdf))
    }

    fn set(&mut self, at: usize, holder: Option<Holder>) {
        self.holders[at] = holder;
        self.guarded = self
            .holders
            .iter()
            .flatten()
            .filter(|h| h.kind == Kind::MsiX)
            .map(|h| (h.table.0.min(h.pba.0), h.table.1.max(h.pba.1)))
            .reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))
            .unwrap_or((0, 0));
    }

    /// Give `bdf` between `min` and `max` slots and program it to use them.
    /// Every vector starts masked, and the function sends nothing until
    /// [`Self::open`]. After [`Error::Io`] the function may hold slots all
    /// the same, until [`Self::release`] succeeds.
    pub fn allocate(
        &mut self,
        backend: &mut dyn PciBackend,
        bdf: Bdf,
        kind: Kind,
        min: u32,
        max: u32,
    ) -> Result<u32, Error> {
        if min == 0 || min > max {
            return Err(Error::Invalid);
        }
        let target = Self::target(backend).ok_or(Error::NotSupported)?;
        if self.find(bdf).is_some() {
            return Err(Error::Busy);
        }
        let mut f = Function { backend, bdf };
        if f.read16(0) == 0xFFFF {
            return Err(Error::NoDevice);
        }
        let msi = f.capability(CAP_MSI)?;
        let msix = f.capability(CAP_MSIX)?;
        for (cap, enable) in [(msi, MSI_ENABLE), (msix, MSIX_ENABLE)] {
            if let Some(cap) = cap {
                if f.control(cap)? & enable != 0 {
                    return Err(Error::Busy);
                }
            }
        }
        let cap = match kind {
            Kind::Msi => msi,
            Kind::MsiX => msix,
        }
        .ok_or(Error::NotSupported)?;
        let control = f.control(cap)?;
        let free = target.all() & !self.held();
        let mut holder = Holder {
            bdf,
            kind,
            cap,
            slots: 0,
            table: (0, 0),
            pba: (0, 0),
            intx_was_off: None,
        };
        match kind {
            Kind::MsiX => {
                let size = (control & 0x7FF) + 1;
                (holder.table, holder.pba) =
                    Self::msix_tables(&mut f, cap, size).ok_or(Error::NotSupported)?;
                for slot in bits(free).take(max.min(size) as usize) {
                    holder.slots |= 1 << slot;
                }
                if holder.slots.count_ones() < min {
                    return Err(Error::NoMemory);
                }
            }
            Kind::Msi => {
                if target.address > u32::MAX as u64 && control & MSI_64BIT == 0 {
                    return Err(Error::NotSupported);
                }
                let capable = 1 << (control >> 1 & 7).min(5);
                holder.slots = Self::block(free, min, max.min(capable)).ok_or(Error::NoMemory)?;
            }
        }
        // Each holder has a slot of its own at least, so there is room.
        let at = self
            .holders
            .iter()
            .position(Option::is_none)
            .ok_or(Error::NoMemory)?;
        self.set(at, Some(holder));
        holder.program(&mut f, &target)?;
        Ok(holder.slots)
    }

    /// The largest free block of a power of two between `min` and `max`,
    /// aligned to its size.
    fn block(free: u32, min: u32, max: u32) -> Option<u32> {
        let mut size = 1 << max.checked_ilog2()?;
        while size >= min && size > 0 {
            let block = u32::MAX >> (32 - size);
            let found = (0..SLOTS as u32)
                .step_by(size as usize)
                .map(|at| block << at)
                .find(|b| free & b == *b);
            if found.is_some() {
                return found;
            }
            size /= 2;
        }
        None
    }

    /// Where the vector table and the pending bits are, if both make sense and
    /// can be reached. Whether they end within their BARs is the library's to
    /// check: it has the sizes, and asking a live function moves its BARs.
    fn msix_tables(f: &mut Function, cap: u16, size: u32) -> Option<(Range, Range)> {
        if f.read(HEADER_TYPE, AccessWidth::W8) & 0x7F != 0
            || f.read16(COMMAND) & COMMAND_MEMORY == 0
        {
            return None;
        }
        let mut range = |at: u16, len: u64| {
            let place = f.read32(at);
            let start = f.bar(place & 7)?.checked_add((place & !7) as u64)?;
            Some((start, start.checked_add(len)?))
        };
        let table = range(cap + 4, size as u64 * MSIX_ENTRY)?;
        let pba = range(cap + 8, size.div_ceil(64) as u64 * 8)?;
        (table.1 <= pba.0 || pba.1 <= table.0).then_some((table, pba))
    }

    /// Let the function send the messages of `slots`, which it must hold.
    pub fn open(
        &mut self,
        backend: &mut dyn PciBackend,
        bdf: Bdf,
        slots: u32,
    ) -> Result<(), Error> {
        let (at, mut holder) = self.holding(bdf, slots)?;
        let mut f = Function { backend, bdf };
        if holder.intx_was_off.is_none() {
            // It must not use INTx now, but its status may still show one.
            holder.intx_was_off = Some(f.set_intx_off(true));
            self.set(at, Some(holder));
        }
        holder.set_enabled(&mut f, true)?;
        holder.mask(&mut f, slots, false)
    }

    /// Mask `slots` at the function, if it can do that.
    pub fn close(
        &mut self,
        backend: &mut dyn PciBackend,
        bdf: Bdf,
        slots: u32,
    ) -> Result<(), Error> {
        let (_, holder) = self.holding(bdf, slots)?;
        holder.mask(&mut Function { backend, bdf }, slots, true)
    }

    fn holding(&self, bdf: Bdf, slots: u32) -> Result<(usize, Holder), Error> {
        let at = self.find(bdf).ok_or(Error::Invalid)?;
        let holder = self.holders[at].ok_or(Error::Invalid)?;
        if slots == 0 || slots & !holder.slots != 0 {
            return Err(Error::Invalid);
        }
        Ok((at, holder))
    }

    /// Turn the function's messages off and give its slots back: which these
    /// were. They stay held if it cannot be seen to be off.
    pub fn release(&mut self, backend: &mut dyn PciBackend, bdf: Bdf) -> Result<u32, Error> {
        let Some(at) = self.find(bdf) else {
            return Ok(0);
        };
        let Some(holder) = self.holders[at] else {
            return Ok(0);
        };
        let mut f = Function { backend, bdf };
        // The entries may be out of reach by now. Off is what counts.
        let _ = holder.mask(&mut f, holder.slots, true);
        holder.set_enabled(&mut f, false)?;
        if holder.intx_was_off == Some(false) {
            f.set_intx_off(false);
        }
        self.set(at, None);
        Ok(holder.slots)
    }

    /// Release every function: what the guest's library asks when it starts,
    /// as a guest that was reset has forgotten what it held.
    pub fn release_all(&mut self, backend: &mut dyn PciBackend) -> Result<(), Error> {
        let mut result = Ok(());
        for at in 0..SLOTS {
            if let Some(holder) = self.holders[at] {
                if let Err(error) = self.release(backend, holder.bdf) {
                    result = Err(error);
                }
            }
        }
        result
    }

    /// Whether a guest's config write must be dropped: it would change a
    /// message capability, or move the BARs of a function whose MSI-X table is
    /// in use.
    pub fn refuses_config(
        &mut self,
        backend: &mut dyn PciBackend,
        bdf: Bdf,
        offset: u16,
        width: AccessWidth,
    ) -> bool {
        let end = offset + width.bytes() as u16;
        let refuse = match offset {
            BAR0..BARS_END => self
                .holders
                .iter()
                .flatten()
                .any(|h| h.bdf == bdf && h.kind == Kind::MsiX),
            0x40..0x100 if Self::target(backend).is_some() => {
                let mut f = Function { backend, bdf };
                let mut hits = |id| match f.capability(id) {
                    Ok(Some(cap)) => {
                        let len = match f.read16(cap + 2) {
                            _ if id == CAP_MSIX => MSIX_CAP_LEN,
                            c => {
                                let wide = if c & MSI_64BIT != 0 { 4 } else { 0 };
                                let mask = if c & MSI_MASKABLE != 0 { 10 } else { 0 };
                                10 + wide + mask
                            }
                        };
                        offset < cap + len && cap < end
                    }
                    _ => false,
                };
                hits(CAP_MSI) || hits(CAP_MSIX)
            }
            _ => false,
        };
        self.refused = self.refused.saturating_add(refuse as u32);
        refuse
    }

    /// Whether a guest's write to PCI memory must be dropped: it would change
    /// an MSI-X table in use, or its pending bits.
    pub fn refuses_mem(&mut self, addr: u64, width: AccessWidth) -> bool {
        let end = addr.saturating_add(width.bytes() as u64);
        let within = |r: &Range| addr < r.1 && r.0 < end;
        if !within(&self.guarded) {
            return false;
        }
        let refuse = self
            .holders
            .iter()
            .flatten()
            .any(|h| h.kind == Kind::MsiX && (within(&h.table) || within(&h.pba)));
        self.refused = self.refused.saturating_add(refuse as u32);
        refuse
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    const TARGET: MessageTarget = MessageTarget {
        address: 0xFEE0_1000,
        data: 0x60,
        count: 32,
    };
    const CAP: u16 = 0x50;
    const BAR: u64 = 0x8000_0000;

    fn bdf(device: u8) -> Bdf {
        Bdf {
            bus: 0,
            device,
            function: 0,
        }
    }

    /// Functions 0..n as plain memory: config space, and a page of BAR0 each.
    struct Fake {
        config: Vec<[u8; 256]>,
        mem: Vec<[u8; 0x1000]>,
        target: Option<MessageTarget>,
        /// Config offset, or BAR0 offset from 0x1000 up, that keeps its value.
        stuck: Option<u64>,
        log: Vec<(u64, u32)>,
    }

    impl Fake {
        fn new() -> Self {
            Self {
                config: Vec::new(),
                mem: Vec::new(),
                target: Some(TARGET),
                stuck: None,
                log: Vec::new(),
            }
        }

        fn add(mut self, id: u8, control: u16) -> Self {
            let n = self.config.len() as u32;
            let mut c = [0u8; 256];
            c[..4].copy_from_slice(&0x1234_1AF4u32.to_le_bytes());
            c[4] = 6;
            c[6] = 0x10;
            c[0x34] = CAP as u8;
            c[0x10..0x14].copy_from_slice(&(BAR as u32 + n * 0x1000).to_le_bytes());
            c[CAP as usize] = id;
            c[CAP as usize + 2..][..2].copy_from_slice(&control.to_le_bytes());
            if id == CAP_MSIX as u8 {
                c[CAP as usize + 8..][..4].copy_from_slice(&0x800u32.to_le_bytes());
            }
            self.config.push(c);
            self.mem.push([0; 0x1000]);
            self
        }

        fn msix(self, vectors: u16) -> Self {
            self.add(CAP_MSIX as u8, vectors - 1)
        }

        fn msi(self, control: u16) -> Self {
            self.add(CAP_MSI as u8, control)
        }

        fn long(&self, device: usize, at: usize) -> u32 {
            u32::from_le_bytes(self.mem[device][at..at + 4].try_into().unwrap())
        }

        fn word(&self, device: usize, at: u16) -> u16 {
            let at = at as usize;
            u16::from_le_bytes(self.config[device][at..at + 2].try_into().unwrap())
        }
    }

    fn get(bytes: &[u8], at: usize, width: AccessWidth) -> u32 {
        (0..width.bytes() as usize).fold(0, |v, i| v | (bytes[at + i] as u32) << (8 * i))
    }

    fn put(bytes: &mut [u8], at: usize, width: AccessWidth, value: u32) {
        for i in 0..width.bytes() as usize {
            bytes[at + i] = (value >> (8 * i)) as u8;
        }
    }

    impl PciBackend for Fake {
        fn config_read(&mut self, bdf: Bdf, offset: u16, width: AccessWidth) -> u32 {
            match self.config.get(bdf.device as usize) {
                Some(c) => get(c, offset as usize, width),
                None => crate::pci::all_ones(width),
            }
        }

        fn config_write(&mut self, bdf: Bdf, offset: u16, width: AccessWidth, value: u32) {
            self.log.push((offset as u64, value));
            if self.stuck != Some(offset as u64) {
                if let Some(c) = self.config.get_mut(bdf.device as usize) {
                    put(c, offset as usize, width, value);
                }
            }
        }

        fn mem_read(&mut self, addr: u64, width: AccessWidth) -> u32 {
            let rel = addr.wrapping_sub(BAR);
            match self.mem.get((rel >> 12) as usize) {
                Some(m) => get(m, rel as usize & 0xFFF, width),
                None => crate::pci::all_ones(width),
            }
        }

        fn mem_write(&mut self, addr: u64, width: AccessWidth, value: u32) {
            let rel = addr.wrapping_sub(BAR);
            self.log.push((addr, value));
            if self.stuck != Some(0x1000 + rel) {
                if let Some(m) = self.mem.get_mut((rel >> 12) as usize) {
                    put(m, rel as usize & 0xFFF, width, value);
                }
            }
        }

        fn message_target(&self) -> Option<MessageTarget> {
            self.target
        }

        fn reset(&mut self) {}
    }

    #[test]
    fn msix_is_programmed_masked_and_opened_vector_by_vector() {
        let mut b = Fake::new().msix(3);
        let mut m = Messages::default();
        assert_eq!(m.allocate(&mut b, bdf(0), Kind::MsiX, 1, 2), Ok(0b11));
        assert_eq!(b.word(0, CAP + 2), 0x4002, "off, all masked");
        for n in 0..2 {
            assert_eq!(b.long(0, 16 * n), 0xFEE0_1000);
            assert_eq!(b.long(0, 16 * n + 4), 0);
            assert_eq!(b.long(0, 16 * n + 8), 0x60 + n as u32);
        }
        let masks = |b: &Fake| [0, 1, 2].map(|n| b.long(0, 16 * n + 12));
        assert_eq!(masks(&b), [1, 1, 1], "the vector not given is masked too");

        assert_eq!(m.open(&mut b, bdf(0), 0b10), Ok(()));
        assert_eq!(b.word(0, CAP + 2), 0x8002);
        assert_eq!(masks(&b), [1, 0, 1]);
        assert_eq!(b.word(0, COMMAND), 0x0406, "INTx is off");
        assert_eq!(m.close(&mut b, bdf(0), 0b10), Ok(()));
        assert_eq!(masks(&b), [1, 1, 1]);

        assert_eq!(m.release(&mut b, bdf(0)), Ok(0b11));
        assert_eq!(b.word(0, CAP + 2) & 0x8000, 0);
        assert_eq!(b.word(0, COMMAND), 0x0006, "INTx is as it was");
        assert_eq!(m.held(), 0);
    }

    #[test]
    fn the_msix_table_is_only_written_while_the_function_is_silent() {
        let mut b = Fake::new().msix(4);
        let mut m = Messages::default();
        m.allocate(&mut b, bdf(0), Kind::MsiX, 4, 4).unwrap();
        assert_eq!(b.log[0], (CAP as u64 + 2, 0xC003), "on, all masked");
        assert_eq!(b.log.last(), Some(&(CAP as u64 + 2, 0x4003)));
        let first_data = b.log.iter().position(|w| w.0 == BAR).unwrap();
        let last_mask = b.log.iter().rposition(|w| w.0 == BAR + 60).unwrap();
        assert!(last_mask < first_data);
    }

    #[test]
    fn msi_takes_an_aligned_block_and_the_data_register_of_its_form() {
        // Up to 8 vectors; 64-bit address, maskable.
        let mut b = Fake::new().msix(1).msi(3 << 1 | 1 << 7 | 1 << 8);
        let mut m = Messages::default();
        assert_eq!(m.allocate(&mut b, bdf(0), Kind::MsiX, 1, 1), Ok(1));
        assert_eq!(m.allocate(&mut b, bdf(1), Kind::Msi, 3, 7), Ok(0xF0));
        assert_eq!(get(&b.config[1], 0x54, AccessWidth::W32), 0xFEE0_1000);
        assert_eq!(get(&b.config[1], 0x58, AccessWidth::W32), 0);
        assert_eq!(b.word(1, CAP + 0xC), 0x64);
        assert_eq!(b.config[1][0x60], 0xF, "all masked");
        assert_eq!(b.word(1, CAP + 2) & 0x71, 2 << 4, "four vectors, off");
        assert_eq!(m.open(&mut b, bdf(1), 0x40), Ok(()));
        assert_eq!(b.config[1][0x60], 0b1011);
        assert_eq!(b.word(1, CAP + 2) & 1, 1);

        // The short form.
        let mut b = Fake::new().msi(0);
        let mut m = Messages::default();
        assert_eq!(m.allocate(&mut b, bdf(0), Kind::Msi, 1, 9), Ok(1));
        assert_eq!(b.word(0, CAP + 8), 0x60);
        assert_eq!(m.open(&mut b, bdf(0), 1), Ok(()));
        assert_eq!(m.close(&mut b, bdf(0), 1), Ok(()), "nothing to mask with");
    }

    #[test]
    fn counts_follow_the_rules() {
        let mut m = Messages::default();
        let mut b = Fake::new().msix(2).msi(5 << 1).msix(40);
        for (min, max, kind, want) in [
            (0, 1, Kind::MsiX, Error::Invalid),
            (2, 1, Kind::MsiX, Error::Invalid),
            (3, 8, Kind::MsiX, Error::NoMemory),
            (1, 1, Kind::Msi, Error::NotSupported),
        ] {
            assert_eq!(m.allocate(&mut b, bdf(0), kind, min, max), Err(want));
        }
        // Three is no power of two, and two are too few.
        let r = m.allocate(&mut b, bdf(1), Kind::Msi, 3, 3);
        assert_eq!(r, Err(Error::NoMemory));
        assert!(b.log.is_empty(), "a refusal writes nothing");
        // Shortage: fewer, down to the least that will do.
        assert_eq!(m.allocate(&mut b, bdf(0), Kind::MsiX, 1, 2), Ok(3));
        assert_eq!(
            m.allocate(&mut b, bdf(1), Kind::Msi, 1, 32),
            Ok(0xFFFF_0000)
        );
        assert_eq!(m.allocate(&mut b, bdf(2), Kind::MsiX, 1, 2048), Ok(0xFFFC));
        assert_eq!(m.held(), u32::MAX);
    }

    #[test]
    fn a_function_that_sends_already_is_left_alone() {
        let mut m = Messages::default();
        let mut b = Fake::new().msix(1).msi(1);
        b.config[0][CAP as usize + 3] = 0x80;
        for (device, kind) in [(0, Kind::MsiX), (0, Kind::Msi), (1, Kind::Msi)] {
            let r = m.allocate(&mut b, bdf(device), kind, 1, 1);
            assert_eq!(r, Err(Error::Busy));
        }
        assert!(b.log.is_empty());
        let r = m.allocate(&mut b, bdf(9), Kind::Msi, 1, 1);
        assert_eq!(r, Err(Error::NoDevice));
    }

    #[test]
    fn a_table_that_makes_no_sense_is_refused_before_any_write() {
        let cases: [fn(&mut [u8; 256]); 7] = [
            |c| c[CAP as usize + 4] = 1,     // a BAR that is not there
            |c| c[CAP as usize + 4] = 7,     // no BAR at all
            |c| c[CAP as usize + 9] = 0,     // both in one place
            |c| c[4] = 0,                    // memory decode off
            |c| c[0x10] = 1,                 // an I/O BAR
            |c| c[HEADER_TYPE as usize] = 1, // a bridge
            |c| {
                // the upper half of a 64-bit BAR
                c[0x10] = 4;
                c[0x14] = 0x80;
                c[CAP as usize + 4] = 1;
            },
        ];
        for (n, spoil) in cases.into_iter().enumerate() {
            let mut b = Fake::new().msix(1);
            spoil(&mut b.config[0]);
            let r = Messages::default().allocate(&mut b, bdf(0), Kind::MsiX, 1, 1);
            assert_eq!(r, Err(Error::NotSupported), "case {n}");
            assert!(b.log.is_empty(), "case {n}");
        }
        // A list that never ends.
        let mut b = Fake::new().msi(0);
        b.config[0][CAP as usize] = 9;
        b.config[0][CAP as usize + 1] = CAP as u8;
        let r = Messages::default().allocate(&mut b, bdf(0), Kind::Msi, 1, 1);
        assert_eq!(r, Err(Error::Io));
    }

    #[test]
    fn a_write_that_does_not_arrive_is_an_error_and_keeps_the_slots() {
        // The control word, an entry's data, and its mask.
        for stuck in [CAP as u64 + 2, 0x1008, 0x100C] {
            let mut b = Fake::new().msix(1);
            b.stuck = Some(stuck);
            let mut m = Messages::default();
            let r = m.allocate(&mut b, bdf(0), Kind::MsiX, 1, 1);
            assert_eq!(r, Err(Error::Io), "{stuck:#x}");
            assert_eq!(m.held(), 1);
            let r = m.allocate(&mut b, bdf(0), Kind::MsiX, 1, 1);
            assert_eq!(r, Err(Error::Busy));
        }
        // It cannot be turned off: still held. Then it can.
        let mut b = Fake::new().msi(0);
        let mut m = Messages::default();
        m.allocate(&mut b, bdf(0), Kind::Msi, 1, 1).unwrap();
        m.open(&mut b, bdf(0), 1).unwrap();
        b.stuck = Some(CAP as u64 + 2);
        assert_eq!(m.release(&mut b, bdf(0)), Err(Error::Io));
        assert_eq!(m.release_all(&mut b), Err(Error::Io));
        assert_eq!(m.held(), 1);
        b.stuck = None;
        assert_eq!(m.release_all(&mut b), Ok(()));
        assert_eq!(m.held(), 0);
    }

    #[test]
    fn only_the_holder_can_open_its_slots() {
        let mut b = Fake::new().msix(1).msix(1);
        let mut m = Messages::default();
        m.allocate(&mut b, bdf(0), Kind::MsiX, 1, 1).unwrap();
        for (device, slots) in [(0, 0), (0, 2), (0, 3), (1, 1)] {
            let r = m.open(&mut b, bdf(device), slots);
            assert_eq!(r, Err(Error::Invalid));
            let r = m.close(&mut b, bdf(device), slots);
            assert_eq!(r, Err(Error::Invalid));
        }
        assert_eq!(m.release(&mut b, bdf(1)), Ok(0));
    }

    #[test]
    fn the_guest_cannot_write_what_is_programmed_here() {
        let mut b = Fake::new().msix(1).msi(1 << 7 | 1 << 8);
        let mut m = Messages::default();
        let (w8, w32) = (AccessWidth::W8, AccessWidth::W32);
        let config = |m: &mut Messages, b: &mut Fake, device, offset, width| {
            m.refuses_config(b, bdf(device), offset, width)
        };
        // The capabilities, from first to last byte, whoever holds them.
        for (device, len) in [(0, 12), (1, 24)] {
            assert!(!config(&mut m, &mut b, device, CAP - 4, w32));
            assert!(config(&mut m, &mut b, device, CAP, w32));
            assert!(config(&mut m, &mut b, device, CAP + len - 1, w8));
            assert!(!config(&mut m, &mut b, device, CAP + len, w8));
        }
        // BARs and tables only while in use.
        assert!(!config(&mut m, &mut b, 0, BAR0, w32));
        assert!(!m.refuses_mem(BAR, w32));
        m.allocate(&mut b, bdf(0), Kind::MsiX, 1, 1).unwrap();
        assert!(config(&mut m, &mut b, 0, BAR0, w32));
        assert!(!config(&mut m, &mut b, 1, BAR0, w32));
        assert!(!config(&mut m, &mut b, 0, COMMAND, w32));
        for (offset, refused) in [
            (0, true),
            (0xC, true),
            (0x10, false),
            (0x7FC, false),
            (0x800, true),
            (0x808, false),
            (u64::MAX - BAR, false),
        ] {
            assert_eq!(m.refuses_mem(BAR + offset, w8), refused, "{offset:#x}");
        }
        assert_eq!(m.refused(), 8);
        // A host without messages keeps out of it.
        m.release_all(&mut b).unwrap();
        b.target = None;
        assert!(!config(&mut m, &mut b, 0, CAP, w32));
        let r = m.allocate(&mut b, bdf(0), Kind::MsiX, 1, 1);
        assert_eq!(r, Err(Error::NotSupported));
    }
}
