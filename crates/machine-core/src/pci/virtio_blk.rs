//! A virtio disk (virtio 1.x section 5.2) over a [`BlockDevice`], for a virtual PCI bus:
//! what QEMU's `virtio-blk-pci` is on the UEFI board, so that a 68k driver for that can be run,
//! and tested, without QEMU (`docs/virtio-disk.md`).
//!
//! **It is as strict as hardware where that costs a driver nothing but its bugs.** It looks at
//! its queue only after a write to the doorbell, and not at all while the function is no bus
//! master or the driver has not said `DRIVER_OK`. [`super::VirtioNetStub`] forgives all three.
//!
//! **Hostile input.** A request that is well formed, but asks for what is not there, gets an
//! error status, as the specification has it. A chain that is no request (no header, nowhere to
//! put the status, a loop, an address outside RAM) stops the device until the driver resets it.
//! Nothing is read or written before the whole chain has been checked.

use super::virtio::{desc_flags, Transport, F_VERSION_1};
use super::{AccessWidth, ConfigSpaceIdentity, PciDevice};
use crate::block::{BlockDevice, SECTOR_BYTES};
use crate::GuestMemory;

/// Feature bits, section 5.2.3.
mod feature {
    pub const RO: u64 = 1 << 5;
    pub const BLK_SIZE: u64 = 1 << 6;
    pub const FLUSH: u64 = 1 << 9;
}

/// Request types and status bytes, section 5.2.6.
mod request {
    pub const IN: u32 = 0;
    pub const OUT: u32 = 1;
    pub const FLUSH: u32 = 4;
    pub const GET_ID: u32 = 8;

    pub const OK: u8 = 0;
    pub const IOERR: u8 = 1;
    pub const UNSUPP: u8 = 2;

    /// Type, a reserved long, and the sector: before the data.
    pub const HEADER: u64 = 16;
}

/// `struct virtio_blk_config`, up to `blk_size` at 20. The fields between belong to features
/// that are not offered, and read 0.
const CONFIG_LEN: usize = 24;

const QUEUE: usize = 0;

/// A descriptor chain that has been checked: what the device may read, then what it may write.
#[derive(Clone, Copy)]
struct Chain {
    head: u16,
    readable: u64,
    writable: u64,
}

pub struct VirtioBlk<'a> {
    transport: Transport<1>,
    device: &'a mut dyn BlockDevice,
    read_only: bool,
    config: [u8; CONFIG_LEN],
}

impl<'a> VirtioBlk<'a> {
    pub const VENDOR_ID: u16 = 0x1AF4;
    /// Modern (non-transitional) virtio-blk.
    pub const DEVICE_ID: u16 = 0x1042;
    /// What the disk answers when asked for its name: at most 20 bytes, zeros after it.
    const ID: &'static [u8; 20] = b"m68k-machine disk\0\0\0";

    pub fn new(device: &'a mut dyn BlockDevice, read_only: bool) -> Self {
        let identity = ConfigSpaceIdentity {
            vendor_id: Self::VENDOR_ID,
            device_id: Self::DEVICE_ID,
            revision: 1,
            // Mass storage, SCSI: what QEMU's has.
            class_base: 0x01,
            class_sub: 0x00,
            prog_if: 0x00,
            subsystem_vendor: Self::VENDOR_ID,
            subsystem_id: 0x0002,
            interrupt_pin: 1,
        };
        let mut offered = F_VERSION_1 | feature::BLK_SIZE | feature::FLUSH;
        if read_only {
            offered |= feature::RO;
        }
        let mut config = [0; CONFIG_LEN];
        config[..8].copy_from_slice(&device.sector_count().to_le_bytes());
        config[20..].copy_from_slice(&(SECTOR_BYTES as u32).to_le_bytes());
        Self {
            transport: Transport::new(identity, offered),
            device,
            read_only,
            config,
        }
    }

    /// The same disk with MSI-X.
    pub fn with_msix(mut self) -> Self {
        self.transport = self.transport.with_msix();
        self
    }

    /// Call `visit` with the place and length of each part of the bytes `from..from + len` of
    /// the chain, which count from its start or, with `write`, from its first writable one.
    /// `None` when `visit` said so, or the chain is not that long.
    fn walk(
        &self,
        mem: &mut dyn GuestMemory,
        chain: Chain,
        write: bool,
        from: u64,
        len: u64,
        visit: &mut dyn FnMut(&mut dyn GuestMemory, u32, u32) -> Option<()>,
    ) -> Option<()> {
        let (mut skip, mut left, mut idx) = (from, len, chain.head);
        // Bounded again, though the chain was checked: a read may have written over it.
        for _ in 0..self.transport.effective_queue_size(QUEUE) {
            if left == 0 {
                break;
            }
            let (addr, size, flags, next) = self.transport.descriptor(mem, QUEUE, idx)?;
            if (flags & desc_flags::WRITE != 0) == write {
                let size = u64::from(size);
                if skip < size {
                    let part = (size - skip).min(left);
                    let at = u32::try_from(addr.checked_add(skip)?).ok()?;
                    visit(mem, at, part as u32)?;
                    left -= part;
                    skip = 0;
                } else {
                    skip -= size;
                }
            }
            if flags & desc_flags::NEXT == 0 {
                break;
            }
            idx = next;
        }
        (left == 0).then_some(())
    }

    /// Check the chain at `head`. `None`: it is no request.
    fn check(&self, mem: &dyn GuestMemory, head: u16) -> Option<Chain> {
        let mut chain = Chain {
            head,
            readable: 0,
            writable: 0,
        };
        let mut idx = head;
        // A chain cannot be longer than the queue, so a longer one goes in circles.
        for _ in 0..self.transport.effective_queue_size(QUEUE) {
            let (addr, len, flags, next) = self.transport.descriptor(mem, QUEUE, idx)?;
            if flags & desc_flags::INDIRECT != 0 {
                return None; // not offered
            }
            if len > 0 {
                mem.ram_slice(u32::try_from(addr).ok()?, len)?;
            }
            if flags & desc_flags::WRITE != 0 {
                chain.writable += u64::from(len);
            } else if chain.writable > 0 {
                return None; // section 2.7.4.2: what the device reads comes first
            } else {
                chain.readable += u64::from(len);
            }
            if flags & desc_flags::NEXT == 0 {
                let whole = chain.readable >= request::HEADER && chain.writable >= 1;
                return whole.then_some(chain);
            }
            idx = next;
        }
        None
    }

    /// Copy `bytes` into the writable part of the chain, `from` bytes into it.
    fn put(&self, mem: &mut dyn GuestMemory, chain: Chain, from: u64, bytes: &[u8]) -> Option<()> {
        let mut rest = bytes;
        self.walk(
            mem,
            chain,
            true,
            from,
            bytes.len() as u64,
            &mut |mem, at, len| {
                let (part, after) = rest.split_at(len as usize);
                mem.ram_slice_mut(at, len)?.copy_from_slice(part);
                rest = after;
                Some(())
            },
        )
    }

    /// Copy the readable part of the chain, `from` bytes into it, to `bytes`.
    fn get(
        &self,
        mem: &mut dyn GuestMemory,
        chain: Chain,
        from: u64,
        bytes: &mut [u8],
    ) -> Option<()> {
        let mut done = 0;
        self.walk(
            mem,
            chain,
            false,
            from,
            bytes.len() as u64,
            &mut |mem, at, len| {
                let end = done + len as usize;
                bytes[done..end].copy_from_slice(mem.ram_slice(at, len)?);
                done = end;
                Some(())
            },
        )
    }

    /// Move `len` bytes between the disk, from `sector`, and the chain. The status, or `None` if
    /// the chain changed under us.
    fn transfer(
        &mut self,
        mem: &mut dyn GuestMemory,
        chain: Chain,
        write: bool,
        sector: u64,
        len: u64,
    ) -> Option<u8> {
        let count = len / SECTOR_BYTES as u64;
        let fits = sector
            .checked_add(count)
            .is_some_and(|end| end <= self.device.sector_count());
        if !len.is_multiple_of(SECTOR_BYTES as u64) || !fits || (write && self.read_only) {
            return Some(request::IOERR);
        }

        // The usual case, one part for all of the data, in one go.
        let from = if write { request::HEADER } else { 0 };
        let mut parts = 0;
        let mut only = (0, 0);
        self.walk(mem, chain, !write, from, len, &mut |_, at, len| {
            parts += 1;
            only = (at, len);
            Some(())
        })?;
        if parts == 1 {
            let done = if write {
                self.device
                    .write_sectors(sector, mem.ram_slice(only.0, only.1)?)
            } else {
                self.device
                    .read_sectors(sector, mem.ram_slice_mut(only.0, only.1)?)
            };
            if done {
                return Some(request::OK);
            }
        }

        // One by one: a sector may lie across parts, and a bad one ends the request.
        let mut buf = [0; SECTOR_BYTES];
        for n in 0..count {
            let at = from + n * SECTOR_BYTES as u64;
            if write {
                self.get(mem, chain, at, &mut buf)?;
                if !self.device.write_sector(sector + n, &buf) {
                    return Some(request::IOERR);
                }
            } else {
                if !self.device.read_sector(sector + n, &mut buf) {
                    return Some(request::IOERR);
                }
                self.put(mem, chain, at, &buf)?;
            }
        }
        Some(request::OK)
    }

    /// Do the request at `head`: how many bytes of the chain were written, for the used ring.
    /// `None` if it is no request.
    fn serve(&mut self, mem: &mut dyn GuestMemory, head: u16) -> Option<u32> {
        let chain = self.check(mem, head)?;
        let mut header = [0; request::HEADER as usize];
        self.get(mem, chain, 0, &mut header)?;
        let kind = u32::from_le_bytes(header[..4].try_into().ok()?);
        let sector = u64::from_le_bytes(header[8..].try_into().ok()?);

        // The status is the chain's last byte, and what is before it is for the data.
        let room = chain.writable - 1;
        let (status, written) = match kind {
            request::IN => {
                let status = self.transfer(mem, chain, false, sector, room)?;
                (status, if status == request::OK { room } else { 0 })
            }
            request::OUT => {
                let len = chain.readable - request::HEADER;
                (self.transfer(mem, chain, true, sector, len)?, 0)
            }
            // Every write is with the host before its request ends, as with `hostblk`.
            request::FLUSH => (request::OK, 0),
            request::GET_ID => {
                let len = room.min(Self::ID.len() as u64);
                self.put(mem, chain, 0, &Self::ID[..len as usize])?;
                (request::OK, len)
            }
            _ => (request::UNSUPP, 0),
        };
        self.put(mem, chain, room, &[status])?;
        // The used ring's length counts from the chain's start, so the status only counts when
        // everything before it was written.
        let used = if written == room { room + 1 } else { written };
        Some(u32::try_from(used).unwrap_or(u32::MAX))
    }
}

impl PciDevice for VirtioBlk<'_> {
    fn reset(&mut self) {
        self.transport.reset_function();
    }

    fn config_read(&mut self, offset: u16, width: AccessWidth) -> u32 {
        self.transport.config.read(offset, width)
    }

    fn config_write(&mut self, offset: u16, width: AccessWidth, value: u32) {
        self.transport.config_write(offset, width, value);
    }

    fn bar_window(&self, bar: usize) -> Option<(u64, u64)> {
        self.transport.config.bar_window(bar)
    }

    fn bar_read(&mut self, bar: usize, offset: u64, width: AccessWidth) -> u32 {
        self.transport.bar_read(bar, offset, width, &self.config)
    }

    fn bar_write(&mut self, bar: usize, offset: u64, width: AccessWidth, value: u32) {
        self.transport.bar_write(bar, offset, width, value);
    }

    fn intx_level(&self) -> bool {
        self.transport.intx_level()
    }

    fn take_message(&mut self) -> Option<(u64, u32)> {
        self.transport.take_message()
    }

    fn tick(&mut self, mem: &mut dyn GuestMemory) {
        if !self.transport.running()
            || !self.transport.bus_master()
            || !self.transport.take_notified(QUEUE)
        {
            return;
        }
        while let Some(head) = self.transport.next_available(mem, QUEUE) {
            let done = self
                .serve(mem, head)
                .is_some_and(|len| self.transport.complete_used(mem, QUEUE, head, len));
            if !done {
                self.transport.fail_closed();
                return;
            }
            self.transport.consume(QUEUE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::virtio::{common_off, status_bits};
    use super::super::{off, VirtualPciBus};
    use super::*;
    use std::vec::Vec;

    const DESC: u32 = 0x0000;
    const AVAIL: u32 = 0x1000;
    const USED: u32 = 0x2000;
    const HEADER: u32 = 0x3000;
    const STATUS: u32 = 0x3100;
    const DATA: u32 = 0x4000;
    const NEXT: u16 = desc_flags::NEXT;
    const WRITE: u16 = desc_flags::WRITE;

    struct Ram(Vec<u8>);

    impl GuestMemory for Ram {
        fn ram_slice(&self, addr: u32, len: u32) -> Option<&[u8]> {
            self.0.get(addr as usize..addr.checked_add(len)? as usize)
        }

        fn ram_slice_mut(&mut self, addr: u32, len: u32) -> Option<&mut [u8]> {
            self.0
                .get_mut(addr as usize..addr.checked_add(len)? as usize)
        }
    }

    impl Ram {
        fn put(&mut self, addr: u32, bytes: &[u8]) {
            self.0[addr as usize..addr as usize + bytes.len()].copy_from_slice(bytes);
        }

        fn long(&self, addr: u32) -> u32 {
            u32::from_le_bytes(self.0[addr as usize..][..4].try_into().unwrap())
        }

        fn used_idx(&self) -> u16 {
            (self.long(USED) >> 16) as u16
        }
    }

    /// A disk in memory, with one sector that cannot be read or written, and the choice of
    /// whether it takes several sectors at once.
    struct Disk {
        bytes: Vec<u8>,
        bad: Option<u64>,
        whole: bool,
    }

    impl Disk {
        fn new(sectors: usize) -> Self {
            let bytes = (0..sectors * SECTOR_BYTES).map(|n| (n / 512 + n) as u8);
            Self {
                bytes: bytes.collect(),
                bad: None,
                whole: false,
            }
        }
    }

    impl BlockDevice for Disk {
        fn sector_count(&self) -> u64 {
            (self.bytes.len() / SECTOR_BYTES) as u64
        }

        fn read_sector(&mut self, lba: u64, buf: &mut [u8; SECTOR_BYTES]) -> bool {
            buf.copy_from_slice(&self.bytes[lba as usize * 512..][..512]);
            self.bad != Some(lba)
        }

        fn write_sector(&mut self, lba: u64, buf: &[u8; SECTOR_BYTES]) -> bool {
            if self.bad == Some(lba) {
                return false;
            }
            self.bytes[lba as usize * 512..][..512].copy_from_slice(buf);
            true
        }

        fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> bool {
            if self.whole {
                buf.copy_from_slice(&self.bytes[lba as usize * 512..][..buf.len()]);
            }
            self.whole
        }

        fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> bool {
            if self.whole {
                self.bytes[lba as usize * 512..][..buf.len()].copy_from_slice(buf);
            }
            self.whole
        }
    }

    fn common(blk: &mut VirtioBlk, at: u32, width: AccessWidth, value: u32) {
        blk.bar_write(0, at.into(), width, value);
    }

    fn status(blk: &mut VirtioBlk) -> u8 {
        blk.bar_read(0, common_off::DEVICE_STATUS.into(), AccessWidth::W8) as u8
    }

    /// Bring the device up as a driver does, all but bus mastering, with a queue of 8.
    fn start(blk: &mut VirtioBlk) {
        use AccessWidth::{W16, W32, W8};
        let up = status_bits::ACKNOWLEDGE | status_bits::DRIVER;
        common(blk, common_off::DEVICE_STATUS, W8, up.into());
        for select in 0..2 {
            common(blk, common_off::DEVICE_FEATURE_SELECT, W32, select);
            let offered = blk.bar_read(0, common_off::DEVICE_FEATURE.into(), W32);
            common(blk, common_off::DRIVER_FEATURE_SELECT, W32, select);
            common(blk, common_off::DRIVER_FEATURE, W32, offered);
        }
        let up = up | status_bits::FEATURES_OK;
        common(blk, common_off::DEVICE_STATUS, W8, up.into());
        common(blk, common_off::QUEUE_SIZE, W16, 8);
        common(blk, common_off::QUEUE_DESC, W32, DESC);
        common(blk, common_off::QUEUE_DRIVER, W32, AVAIL);
        common(blk, common_off::QUEUE_DEVICE, W32, USED);
        common(blk, common_off::QUEUE_ENABLE, W16, 1);
        let up = up | status_bits::DRIVER_OK;
        common(blk, common_off::DEVICE_STATUS, W8, up.into());
        assert_eq!(status(blk), up);
    }

    fn master(blk: &mut VirtioBlk) {
        blk.config_write(off::COMMAND, AccessWidth::W16, 6);
    }

    fn ring(blk: &mut VirtioBlk) {
        blk.bar_write(0, 0x1000, AccessWidth::W16, 0);
    }

    fn ready(blk: &mut VirtioBlk) {
        start(blk);
        master(blk);
    }

    /// Put a request's header and descriptors in memory, and make it available as number `n`.
    fn queue(ram: &mut Ram, n: u16, kind: u32, sector: u64, chain: &[(u32, u32, u16)]) {
        ram.put(HEADER, &kind.to_le_bytes());
        ram.put(HEADER + 8, &sector.to_le_bytes());
        ram.put(STATUS, &[0xEE]);
        for (i, &(addr, len, flags)) in chain.iter().enumerate() {
            let at = DESC + 16 * i as u32;
            ram.put(at, &u64::from(addr).to_le_bytes());
            ram.put(at + 8, &len.to_le_bytes());
            ram.put(at + 12, &flags.to_le_bytes());
            ram.put(at + 14, &(i as u16 + 1).to_le_bytes());
        }
        ram.put(AVAIL + 4 + 2 * u32::from(n % 8), &[0, 0]);
        ram.put(AVAIL + 2, &(n + 1).to_le_bytes());
    }

    /// One request on a fresh device. The request's status and the used length, or `None` if
    /// the device stopped.
    fn one(
        disk: &mut Disk,
        read_only: bool,
        ram: &mut Ram,
        kind: u32,
        sector: u64,
        chain: &[(u32, u32, u16)],
    ) -> Option<(u8, u32)> {
        let mut blk = VirtioBlk::new(disk, read_only);
        ready(&mut blk);
        ram.put(USED, &[0; 64]);
        queue(ram, 0, kind, sector, chain);
        ring(&mut blk);
        blk.tick(ram);
        if status(&mut blk) & status_bits::DEVICE_NEEDS_RESET != 0 {
            assert_eq!(ram.used_idx(), 0);
            assert!(blk.intx_level(), "the driver is told");
            assert_eq!(blk.bar_read(0, 0x2000, AccessWidth::W8), 2);
            assert!(!blk.intx_level());
            ring(&mut blk);
            blk.tick(ram);
            assert!(!blk.intx_level(), "once");
            return None;
        }
        assert_eq!(ram.used_idx(), 1);
        assert!(blk.intx_level());
        Some((ram.0[STATUS as usize], ram.long(USED + 8)))
    }

    fn ram() -> Ram {
        Ram(std::vec![0; 0x10000])
    }

    /// Address, length and flags of a descriptor.
    type Part = (u32, u32, u16);
    const HEAD: Part = (HEADER, 16, NEXT);
    const TAIL: Part = (STATUS, 1, WRITE);

    #[test]
    fn it_says_what_it_is() {
        let mut disk = Disk::new(100);
        let mut blk = VirtioBlk::new(&mut disk, true);
        assert_eq!(blk.config_read(0, AccessWidth::W32), 0x1042_1AF4);
        assert_eq!(blk.config_read(8, AccessWidth::W32), 0x0100_0001);
        let low = blk.bar_read(0, common_off::DEVICE_FEATURE.into(), AccessWidth::W32);
        assert_eq!(
            low,
            (feature::RO | feature::BLK_SIZE | feature::FLUSH) as u32
        );
        assert_eq!(blk.bar_read(0, 0x3000, AccessWidth::W32), 100);
        assert_eq!(blk.bar_read(0, 0x3004, AccessWidth::W32), 0);
        assert_eq!(blk.bar_read(0, 0x3014, AccessWidth::W32), 512);
        assert_eq!(blk.bar_read(0, 0x3018, AccessWidth::W32), 0);
        assert_eq!(blk.bar_read(0, 0x3FFC, AccessWidth::W32), 0);
        let mut disk = Disk::new(1);
        let mut blk = VirtioBlk::new(&mut disk, false);
        let low = blk.bar_read(0, common_off::DEVICE_FEATURE.into(), AccessWidth::W32);
        assert_eq!(low, (feature::BLK_SIZE | feature::FLUSH) as u32);
    }

    #[test]
    fn it_reads_and_writes_whichever_way_the_data_is_cut_up() {
        let cuts: [&[u32]; 4] = [&[1536], &[512, 1024], &[100, 1000, 436], &[1, 1535]];
        for whole in [false, true] {
            for cut in cuts {
                let mut disk = Disk::new(20);
                disk.whole = whole;
                let before = disk.bytes.clone();
                let mut ram = ram();
                let parts = |flags: u16| {
                    let mut chain = std::vec![HEAD];
                    let mut at = DATA;
                    for &len in cut {
                        chain.push((at, len, flags | NEXT));
                        at += len;
                    }
                    chain.push(TAIL);
                    chain
                };
                let data = DATA as usize..DATA as usize + 1536;
                let got = one(&mut disk, false, &mut ram, request::IN, 5, &parts(WRITE));
                assert_eq!(got, Some((request::OK, 1537)));
                assert_eq!(ram.0[data.clone()], before[5 * 512..8 * 512]);
                assert_eq!(ram.0[data.end], 0);

                ram.0[data.clone()].fill(0xA5);
                let got = one(&mut disk, false, &mut ram, request::OUT, 17, &parts(0));
                assert_eq!(got, Some((request::OK, 1)));
                assert_eq!(disk.bytes[..17 * 512], before[..17 * 512]);
                assert!(disk.bytes[17 * 512..].iter().all(|&b| b == 0xA5));
            }
        }
    }

    #[test]
    fn header_and_status_need_no_descriptors_of_their_own() {
        let mut disk = Disk::new(20);
        let mut ram = ram();
        // The header in two, and data and status in one.
        let chain = [(HEADER, 9, NEXT), (HEADER + 9, 7, NEXT), (DATA, 513, WRITE)];
        ram.put(DATA + 512, &[0xEE]);
        one(&mut disk, false, &mut ram, request::IN, 2, &chain);
        assert_eq!(ram.0[DATA as usize..][..512], disk.bytes[1024..1536]);
        assert_eq!(ram.0[DATA as usize + 512], request::OK);
        assert_eq!(ram.long(USED + 8), 513);
    }

    #[test]
    fn what_is_not_there_is_an_error_and_not_the_end() {
        let mut disk = Disk::new(20);
        let before = disk.bytes.clone();
        let mut ram = ram();
        let error = Some((request::IOERR, 0));
        for (sector, len) in [(20, 512), (19, 1024), (u64::MAX, 512), (0, 511), (0, 513)] {
            let chain = [HEAD, (DATA, len, WRITE | NEXT), TAIL];
            let got = one(&mut disk, false, &mut ram, request::IN, sector, &chain);
            assert_eq!(got, error, "read {sector} {len}");
            let chain = [HEAD, (DATA, len, NEXT), TAIL];
            let got = one(&mut disk, false, &mut ram, request::OUT, sector, &chain);
            assert_eq!(got.unwrap().0, request::IOERR, "write {sector} {len}");
        }
        let chain = [HEAD, (DATA, 512, NEXT), TAIL];
        let got = one(&mut disk, true, &mut ram, request::OUT, 0, &chain);
        assert_eq!(got.unwrap().0, request::IOERR, "a read-only disk");
        assert_eq!(disk.bytes, before);

        disk.bad = Some(3);
        let chain = [HEAD, (DATA, 1024, WRITE | NEXT), TAIL];
        let got = one(&mut disk, false, &mut ram, request::IN, 2, &chain);
        assert_eq!(got, error, "a bad sector");
        let got = one(&mut disk, false, &mut ram, request::IN, 4, &chain);
        assert_eq!(got, Some((request::OK, 1025)), "the ones after it");
    }

    #[test]
    fn the_requests_without_data() {
        let mut disk = Disk::new(1);
        let mut ram = ram();
        let got = one(&mut disk, false, &mut ram, request::FLUSH, 0, &[HEAD, TAIL]);
        assert_eq!(got, Some((request::OK, 1)));
        let got = one(&mut disk, false, &mut ram, 77, 0, &[HEAD, TAIL]);
        assert_eq!(got.unwrap().0, request::UNSUPP);
        let chain = [HEAD, (DATA, 20, WRITE | NEXT), TAIL];
        let got = one(&mut disk, false, &mut ram, request::GET_ID, 0, &chain);
        assert_eq!(got, Some((request::OK, 21)));
        assert_eq!(&ram.0[DATA as usize..][..20], VirtioBlk::ID);
        let chain = [HEAD, (DATA, 4, WRITE | NEXT), TAIL];
        ram.0[DATA as usize..][..20].fill(1);
        one(&mut disk, false, &mut ram, request::GET_ID, 0, &chain);
        assert_eq!(&ram.0[DATA as usize..][..5], b"m68k\x01");
    }

    #[test]
    fn a_chain_that_is_no_request_stops_the_device() {
        let chains: [(&str, &[Part]); 9] = [
            ("no status", &[(HEADER, 16, 0)]),
            ("a short header", &[(HEADER, 15, NEXT), TAIL]),
            ("an empty status", &[HEAD, (STATUS, 0, WRITE)]),
            ("no header", &[TAIL]),
            (
                "data outside RAM",
                &[HEAD, (0xFFFF, 512, WRITE | NEXT), TAIL],
            ),
            (
                "data past 4 GB",
                &[HEAD, (u32::MAX, 512, WRITE | NEXT), TAIL],
            ),
            ("indirect", &[HEAD, (DATA, 512, WRITE | NEXT | 4), TAIL]),
            ("the wrong way round", &[TAIL_FIRST, (HEADER, 16, 0)]),
            (
                "past the table",
                &[HEAD, HEAD, HEAD, HEAD, HEAD, HEAD, HEAD, HEAD],
            ),
        ];
        const TAIL_FIRST: Part = (STATUS, 1, WRITE | NEXT);
        for (what, chain) in chains {
            let mut disk = Disk::new(20);
            let mut ram = ram();
            let got = one(&mut disk, false, &mut ram, request::IN, 0, chain);
            assert_eq!(got, None, "{what}");
            assert_eq!(ram.0[STATUS as usize], 0xEE, "{what}");
        }
        // A loop: the second descriptor goes on with itself.
        let mut disk = Disk::new(20);
        let mut blk = VirtioBlk::new(&mut disk, false);
        ready(&mut blk);
        let mut ram = ram();
        let chain = [HEAD, (DATA, 512, WRITE | NEXT)];
        queue(&mut ram, 0, request::IN, 0, &chain);
        ram.put(DESC + 16 + 14, &[1, 0]);
        ring(&mut blk);
        blk.tick(&mut ram);
        assert_ne!(status(&mut blk) & status_bits::DEVICE_NEEDS_RESET, 0);

        // And a reset brings it back.
        common(&mut blk, common_off::DEVICE_STATUS, AccessWidth::W8, 0);
        ready(&mut blk);
        queue(&mut ram, 0, request::FLUSH, 0, &[HEAD, TAIL]);
        ring(&mut blk);
        blk.tick(&mut ram);
        assert_eq!(ram.0[STATUS as usize], request::OK);
    }

    #[test]
    fn more_buffers_than_the_queue_holds_stop_the_device() {
        let mut disk = Disk::new(1);
        let mut blk = VirtioBlk::new(&mut disk, false);
        ready(&mut blk);
        let mut ram = ram();
        queue(&mut ram, 0, request::FLUSH, 0, &[HEAD, TAIL]);
        ram.put(AVAIL + 2, &9u16.to_le_bytes());
        ring(&mut blk);
        blk.tick(&mut ram);
        assert_ne!(status(&mut blk) & status_bits::DEVICE_NEEDS_RESET, 0);
        assert_eq!(ram.used_idx(), 0);
    }

    /// The data goes over the descriptor table, sector by sector, while it is walked.
    #[test]
    fn a_read_over_its_own_descriptors_ends() {
        let mut disk = Disk::new(8);
        // What the table becomes: every entry empty and followed by itself.
        for (n, entry) in disk.bytes.chunks_mut(16).enumerate() {
            entry.fill(0);
            entry[12] = NEXT as u8;
            entry[14] = (n % 8) as u8;
        }
        let mut ram = ram();
        let chain = [
            HEAD,
            (DESC, 512, WRITE | NEXT),
            (DATA, 1024, WRITE | NEXT),
            TAIL,
        ];
        assert_eq!(
            one(&mut disk, false, &mut ram, request::IN, 0, &chain),
            None
        );
    }

    #[test]
    fn it_waits_for_the_doorbell_and_for_bus_mastering() {
        let mut disk = Disk::new(1);
        let mut blk = VirtioBlk::new(&mut disk, false);
        start(&mut blk);
        let mut ram = ram();
        queue(&mut ram, 0, request::FLUSH, 0, &[HEAD, TAIL]);
        blk.tick(&mut ram);
        ring(&mut blk);
        blk.tick(&mut ram);
        assert_eq!(ram.used_idx(), 0, "no bus master");
        master(&mut blk);
        blk.tick(&mut ram);
        assert_eq!(ram.used_idx(), 1);
        queue(&mut ram, 1, request::FLUSH, 0, &[HEAD, TAIL]);
        blk.tick(&mut ram);
        // Another queue's number, the wrong place, and a byte are no doorbell.
        blk.bar_write(0, 0x1000, AccessWidth::W16, 1);
        blk.bar_write(0, 0x1004, AccessWidth::W16, 0);
        blk.bar_write(0, 0x1000, AccessWidth::W8, 0);
        blk.tick(&mut ram);
        assert_eq!(ram.used_idx(), 1, "no doorbell");
        ring(&mut blk);
        blk.tick(&mut ram);
        assert_eq!(ram.used_idx(), 2);
    }

    #[test]
    fn it_interrupts_by_line_or_by_message() {
        let mut disk = Disk::new(1);
        let mut blk = VirtioBlk::new(&mut disk, false);
        ready(&mut blk);
        let mut ram = ram();
        queue(&mut ram, 0, request::FLUSH, 0, &[HEAD, TAIL]);
        ring(&mut blk);
        blk.tick(&mut ram);
        assert!(blk.intx_level());
        assert_eq!(blk.bar_read(0, 0x2000, AccessWidth::W8), 1);
        assert!(!blk.intx_level(), "reading the status ends it");

        let target = VirtualPciBus::MESSAGE_TARGET;
        let mut blk = VirtioBlk::new(&mut disk, false).with_msix();
        // Two vectors: the queue's and the configuration's.
        let cap = blk.config_read(0x34, AccessWidth::W8) as u16;
        let mut at = cap;
        while blk.config_read(at, AccessWidth::W8) != 0x11 {
            at = blk.config_read(at + 1, AccessWidth::W8) as u16;
        }
        assert_eq!(blk.config_read(at + 2, AccessWidth::W16) & 0x7FF, 1);
        blk.config_write(at + 2, AccessWidth::W16, 0x8000);
        blk.bar_write(1, 0, AccessWidth::W32, target.address as u32);
        blk.bar_write(1, 8, AccessWidth::W32, target.data + 3);
        blk.bar_write(1, 12, AccessWidth::W32, 0);
        common(&mut blk, common_off::QUEUE_MSIX_VECTOR, AccessWidth::W16, 0);
        ready(&mut blk);
        queue(&mut ram, 0, request::FLUSH, 0, &[HEAD, TAIL]);
        ring(&mut blk);
        blk.tick(&mut ram);
        assert_eq!(blk.take_message(), Some((target.address, target.data + 3)));
        assert_eq!(blk.take_message(), None);
        assert!(!blk.intx_level());
        // A configuration change has a vector of its own.
        blk.bar_write(1, 16, AccessWidth::W32, target.address as u32);
        blk.bar_write(1, 24, AccessWidth::W32, target.data + 4);
        blk.bar_write(1, 28, AccessWidth::W32, 0);
        common(&mut blk, common_off::MSIX_CONFIG, AccessWidth::W16, 1);
        queue(&mut ram, 1, request::FLUSH, 0, &[(HEADER, 16, 0)]);
        ring(&mut blk);
        blk.tick(&mut ram);
        assert_eq!(blk.take_message(), Some((target.address, target.data + 4)));
        assert_eq!(blk.take_message(), None);
        assert!(!blk.intx_level());
        // The third entry is not there.
        assert_eq!(blk.bar_read(1, 32, AccessWidth::W32), 0);
        common(&mut blk, common_off::QUEUE_MSIX_VECTOR, AccessWidth::W16, 2);
        let read = blk.bar_read(0, common_off::QUEUE_MSIX_VECTOR.into(), AccessWidth::W16);
        assert_eq!(read, 0xFFFF);
    }
}
