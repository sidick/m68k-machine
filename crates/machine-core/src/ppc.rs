//! What a PowerPC beside the 68k needs of the machine, for Emu68's `powerpc.library`
//! (`docs/powerpc-library-notes.md` section 3).
//!
//! The processor is not here: whoever runs the machine runs it too, and hands the interrupts
//! over, in turns on one thread, or through [`crate::link`] if the PowerPC has a thread of its own
//! ([`PpcSide::runs_by_itself`]). Both processors have the same memory. Beside it there is the PowerPC's ROM, a
//! little RAM below that, and a doorbell in each direction.
//!
//! These addresses are the library's own, written into both of its halves. AUTOCONFIG has no
//! say in them, and places nothing that high.

use crate::link::Other;
use crate::ram::{Page, Ram, Region, PAGE_SIZE};

/// Where the RAM is in which the two halves find each other. The PowerPC's boot stack is in it too.
pub const SHARED_BASE: u32 = 0xFFEF_0000;
/// How much of it there is.
pub const SHARED_BYTES: usize = 0x1_0000;
/// Where the PowerPC's ROM is, the vectors of a PowerPC after a reset.
pub const ROM_BASE: u32 = SHARED_BASE + SHARED_BYTES as u32;
/// The most there is room for.
pub const ROM_MAX: usize = 0x10_0000;

/// The 68k's `MOVEC` register with the doorbells.
pub const DOORBELL: u16 = 0x1E0;
/// Written to [`DOORBELL`]: interrupt the PowerPC.
const RING_PPC: u32 = 1 << 31;
/// Read from it: the PowerPC has asked for an interrupt. Written: that was seen.
const FROM_PPC: u32 = 1 << 30;

/// A longword written here is the address of text for the log, up to a 0. Both halves
/// write some. The CIAs are not selected at this address on a real Amiga.
pub const LOG: u32 = 0x00BF_FF04;
/// The most of one text.
const LOG_LINE: usize = 256;

/// When the PowerPC goes on after a wait for a word of the shared RAM, or a reset, the 68k's rings are kept back until it waits again, or for so many
/// instructions. In `powerpc.library` such a word is the start of the PowerPC's kernel, which takes some 7,500 up to its first wait. The 68k
/// rings some microseconds after it has written it, and a ring in the middle of the start gets the PowerPC out of it, for good. That the word
/// has changed is not what decides: the kernel looks itself, and may see it first.
/// (For turns it is kept in [`PpcSide::begin_turn`]. [`crate::link`] has the same rule for a PowerPC on a thread of its own.)
pub const START: u64 = 100_000;

/// Whether the 68k starts the PowerPC's kernel by a word like this.
pub fn is_shared(word: u32) -> bool {
    word.wrapping_sub(SHARED_BASE) < SHARED_BYTES as u32
}

/// What the PowerPC is to do before its turn: see [`PpcSide::begin_turn`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Begin {
    /// Start again at the reset vector.
    pub restart: bool,
    /// Take an external interrupt.
    pub interrupt: bool,
}

/// The version of Emu68 in the device tree, without which the library declines. It is that of
/// the release its files are taken from (`scripts/fetch-powerpc-library.sh`).
pub const EMU68_VERSION: [u32; 3] = [26, 0, 0];

/// See the module's documentation.
pub struct PpcSide<'a> {
    shared: Ram<'a, [u8]>,
    rom: &'a [u8],
    /// The PowerPC, if it runs by itself. The seven after this are for turns.
    other: Option<&'a mut dyn Other>,
    to_ppc: bool,
    to_68k: bool,
    restart: bool,
    /// The word that the PowerPC waits for, and whether the 68k has written there since.
    watched: Option<u32>,
    written: bool,
    /// The PowerPC's kernel may be starting, until it has run so many instructions.
    starting: u64,
    /// Its last turn ended in a wait for a word of the shared RAM.
    waited: bool,
    log: &'a mut [u8],
    logged: usize,
    lost: bool,
}

impl<'a> PpcSide<'a> {
    /// `None` if `shared`, which is [`SHARED_BYTES`], or `rom` does not fit where it belongs. `log`
    /// keeps text until it is fetched. More is lost, which is said.
    ///
    /// All of it is the caller's: a board puts its [`crate::MachineBus`] together on the
    /// firmware's stack, with copies, and has no room there for a buffer in it.
    pub fn new(shared: &'a mut [u8], rom: &'a [u8], log: &'a mut [u8]) -> Option<Self> {
        let fits = shared.len() == SHARED_BYTES && !rom.is_empty() && rom.len() <= ROM_MAX;
        fits.then_some(PpcSide {
            shared: Ram::new(shared),
            rom,
            other: None,
            to_ppc: false,
            to_68k: false,
            restart: true,
            watched: None,
            written: false,
            starting: START,
            waited: false,
            log,
            logged: 0,
            lost: false,
        })
    }

    /// The PowerPC runs by itself from now on, and `other` is how to reach it.
    pub fn runs_by_itself(&mut self, other: &'a mut dyn Other) {
        self.other = Some(other);
    }

    /// The PowerPC that runs by itself.
    pub fn other(&mut self) -> Option<&mut (dyn Other + 'a)> {
        self.other.as_deref_mut()
    }

    /// The Amiga is about to be reset. A PowerPC that runs by itself has to let go of everything first.
    pub(crate) fn before_reset(&mut self) {
        if let Some(other) = &mut self.other {
            other.reset();
        }
    }

    /// The Amiga was reset. The PowerPC starts again too, and no interrupt from before is
    /// left. The RAM stays as it is.
    pub fn reset(&mut self) {
        if let Some(other) = &mut self.other {
            other.let_go();
        }
        self.to_ppc = false;
        self.to_68k = false;
        self.restart = true;
        self.watch(None);
    }

    /// The ROM or the RAM here, and where in it.
    #[inline]
    fn region(&self, address: u32) -> Option<(Region<'_>, usize)> {
        let offset = address.checked_sub(SHARED_BASE)? as usize;
        Some(match offset.checked_sub(SHARED_BYTES) {
            None => (self.shared.region(), offset),
            Some(offset) => (self.rom.into(), offset),
        })
    }

    /// In one access, if all of it is in one of the two.
    #[inline]
    pub(crate) fn read<const N: usize>(&self, address: u32) -> Option<[u8; N]> {
        let (region, offset) = self.region(address)?;
        region.read(offset)
    }

    /// A write of the 68k's to the RAM, in one access. Whether the PowerPC has waited for this, or `None` if not all of it is there.
    pub(crate) fn write<const N: usize>(&mut self, address: u32, bytes: [u8; N]) -> Option<bool> {
        let offset = address.wrapping_sub(SHARED_BASE) as usize;
        self.shared.region_mut().write(offset, bytes)?;
        Some(self.note_write(address, N as u32))
    }

    /// The 68k writes `len` bytes there. Whether the PowerPC has waited for this, and is to have its turn.
    pub(crate) fn note_write(&mut self, address: u32, len: u32) -> bool {
        if let Some(other) = &mut self.other {
            other.wrote(address, len);
            return false;
        }
        let seen = (self.watched).is_some_and(|w| address & !3 <= w && w <= address + (len - 1));
        self.written |= seen;
        seen
    }

    /// The page with `address` in it, for the PowerPC to use without asking. It is there for as long as the machine.
    /// The 68k does not get it for plain accesses, as its writes have to be seen here.
    pub fn page(&self, address: u32) -> Option<Page> {
        let (region, offset) = self.region(address & !(PAGE_SIZE as u32 - 1))?;
        Some(Page {
            memory: region.page(offset)?,
            writable: address < ROM_BASE,
        })
    }

    /// The RAM, [`SHARED_BYTES`], and the ROM, for a PowerPC that runs by itself. They are there as long as the machine.
    pub fn memory(&self) -> (core::ptr::NonNull<u8>, &'a [u8]) {
        let ram = self.shared.region().page(0);
        (ram.expect("more than a page"), self.rom)
    }

    /// The PowerPC waits for this word to change, or for none. Where both processors run together it sees that at once. So a
    /// write there ends the 68k's run, if the word is in the RAM here.
    fn watch(&mut self, word: Option<u32>) {
        self.watched = word.map(|word| word & !3);
        self.written = false;
    }

    /// Whether the 68k has written the word that is watched. Asking takes it.
    fn take_written(&mut self) -> bool {
        core::mem::take(&mut self.written)
    }

    /// The PowerPC, which has run so many instructions, is about to have its turn. Asking takes what is said.
    pub fn begin_turn(&mut self, instructions: u64) -> Begin {
        let restart = core::mem::take(&mut self.restart);
        if restart {
            self.starting = instructions + START;
            self.waited = false;
        }
        let written = self.take_written();
        // A ring without a write was before the start.
        let interrupt = !written && instructions >= self.starting && self.take_interrupt();
        if written || core::mem::take(&mut self.waited) {
            self.starting = instructions + START;
        }
        Begin { restart, interrupt }
    }

    /// Its turn is over, and it has run so many by now. `wait` if it waits, with the word whose change ends that, if one does.
    /// Whether it is to have another turn at once, for an interrupt that was kept back.
    pub fn end_turn(&mut self, instructions: u64, wait: Option<Option<u32>>) -> bool {
        self.watch(wait.flatten());
        let Some(word) = wait else { return false };
        let kept = instructions < self.starting && self.to_ppc;
        self.starting = 0;
        self.waited = word.is_some_and(is_shared);
        kept
    }

    /// A whole longword of the ROM or the RAM here, for the PowerPC, which has its stack and
    /// its tables in them. `None`: ask the bus.
    #[inline]
    pub fn read_long(&self, address: u32) -> Option<u32> {
        self.read(address).map(u32::from_be_bytes)
    }

    /// Writes one to the RAM. Whether it was there.
    #[inline]
    pub fn write_long(&mut self, address: u32, value: u32) -> bool {
        let offset = address.wrapping_sub(SHARED_BASE) as usize;
        let mut ram = self.shared.region_mut();
        ram.write(offset, value.to_be_bytes()).is_some()
    }

    /// The 68k reads [`DOORBELL`].
    pub(crate) fn doorbell(&self) -> u32 {
        if self.rung() {
            FROM_PPC
        } else {
            0
        }
    }

    /// Whether the PowerPC has asked for an interrupt that the 68k has not seen yet.
    pub(crate) fn rung(&self) -> bool {
        self.other.as_ref().map_or(self.to_68k, |o| o.rung())
    }

    /// The PowerPC, in its turn, asks for an interrupt.
    pub(crate) fn ring_68k(&mut self) {
        self.to_68k = true;
    }

    /// The 68k writes it. Whether it rings, and the PowerPC is to have its turn.
    pub(crate) fn write_doorbell(&mut self, value: u32) -> bool {
        if let Some(other) = &mut self.other {
            if value & FROM_PPC != 0 {
                other.ring_seen();
            }
            if value & RING_PPC != 0 {
                other.ring();
            }
            return false;
        }
        if value & FROM_PPC != 0 {
            self.to_68k = false;
        }
        self.to_ppc |= value & RING_PPC != 0;
        value & RING_PPC != 0
    }

    /// Whether the PowerPC is to get an external interrupt. Asking takes it.
    fn take_interrupt(&mut self) -> bool {
        core::mem::take(&mut self.to_ppc)
    }

    /// Takes the text at `at` for the log, up to a 0. `ram` reads the machine's RAM: it is
    /// there, or on the PowerPC's boot stack here.
    #[cold]
    pub(crate) fn log(&mut self, at: u32, ram: impl Fn(u32) -> Option<u8>) {
        for i in 0..LOG_LINE as u32 {
            let address = at.wrapping_add(i);
            let byte = ram(address)
                .or_else(|| self.read(address).map(|[byte]| byte))
                .unwrap_or(0);
            if byte == 0 {
                break;
            }
            match self.log.get_mut(self.logged) {
                Some(slot) => {
                    *slot = byte;
                    self.logged += 1;
                }
                None => self.lost = true,
            }
        }
    }

    /// Gives what has been logged to `text`, and whether some was lost after it.
    pub fn take_log(&mut self, text: impl FnOnce(&[u8], bool)) {
        if self.logged != 0 {
            text(&self.log[..self.logged], self.lost);
            self.logged = 0;
            self.lost = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{chipset, cia, MachineBus, CHIP_RAM_SIZE, OPEN_BUS_BYTE};
    use std::vec;

    const LOG_BYTES: usize = 1000;

    fn with_bus(rom: &[u8], test: impl FnOnce(&mut MachineBus)) {
        let mut chip = vec![0u8; CHIP_RAM_SIZE];
        let mut shared = vec![0u8; SHARED_BYTES];
        let mut log = [0; LOG_BYTES];
        let side = PpcSide::new(&mut shared, rom, &mut log).unwrap();
        let mut bus =
            MachineBus::new((&mut chip[..]).try_into().unwrap(), &[0; 4096]).with_ppc(side);
        test(&mut bus);
    }

    fn ports(bus: &MachineBus) -> bool {
        bus.chipset.intreq & (1 << chipset::intbit::PORTS) != 0
    }

    #[test]
    fn only_what_fits_is_taken() {
        let mut shared = [0u8; SHARED_BYTES];
        assert!(PpcSide::new(&mut shared, &[], &mut []).is_none());
        assert!(PpcSide::new(&mut shared[1..], &[1], &mut []).is_none());
        assert!(PpcSide::new(&mut shared, &vec![0; ROM_MAX + 1], &mut []).is_none());
        assert!(PpcSide::new(&mut shared, &vec![0; ROM_MAX], &mut []).is_some());
    }

    #[test]
    fn the_rom_and_the_shared_ram_are_where_the_library_looks() {
        with_bus(&[1, 2, 3, 4, 5, 6], |bus| {
            assert_eq!(bus.read_long(ROM_BASE), 0x0102_0304);
            // What the ROM does not fill, and a write to it.
            assert_eq!(bus.read_long(ROM_BASE + 4), 0x0506_FFFF);
            bus.write_long(ROM_BASE, 0);
            assert_eq!(bus.read_long(ROM_BASE), 0x0102_0304);
            bus.write_long(SHARED_BASE, 0x1122_3344);
            bus.write_long(ROM_BASE - 4, 0x5566_7788);
            assert_eq!(bus.read_word(SHARED_BASE + 2), 0x3344);
            assert_eq!(bus.read_long(ROM_BASE - 2), 0x7788_0102);
            let side = bus.ppc().unwrap();
            assert_eq!(side.read_long(ROM_BASE), Some(0x0102_0304));
            assert_eq!(side.read_long(ROM_BASE - 4), Some(0x5566_7788));
            for elsewhere in [SHARED_BASE - 4, ROM_BASE - 2, ROM_BASE + 4, u32::MAX] {
                assert_eq!(side.read_long(elsewhere), None);
            }
            assert!(side.write_long(ROM_BASE - 4, 9) && !side.write_long(ROM_BASE - 2, 9));
            assert!(!side.write_long(SHARED_BASE - 4, 9));
            assert_eq!(bus.read_long(ROM_BASE - 4), 9);
            assert_eq!(bus.read_byte(SHARED_BASE - 1), OPEN_BUS_BYTE);
        });
    }

    /// A 68k that went on would be far ahead of a PowerPC that had not begun.
    #[test]
    fn a_write_that_the_powerpc_waits_for_ends_the_68ks_run() {
        with_bus(&[0], |bus| {
            let word = SHARED_BASE + 0x80;
            bus.write_long(word, 1);
            assert!(!bus.take_boundary_request() && !bus.ppc().unwrap().take_written());

            bus.ppc().unwrap().watch(Some(word));
            bus.write_long(word + 4, 1);
            bus.write_long(word - 4, 1);
            assert!(!bus.take_boundary_request() && !bus.ppc().unwrap().take_written());
            bus.write_word(word + 2, 2);
            assert!(bus.take_boundary_request());
            let side = bus.ppc().unwrap();
            assert!(side.take_written() && !side.take_written());

            side.watch(None);
            bus.write_long(word, 3);
            assert!(!bus.take_boundary_request() && !bus.ppc().unwrap().take_written());
        });
    }

    #[test]
    fn the_68k_may_lock_what_is_shared() {
        with_bus(&vec![0x5A; ROM_MAX], |bus| {
            let word = SHARED_BASE + 0x1080;
            bus.write_long(word, 0x0102_0304);
            assert!(bus.lend_page(word).is_none());
            let page = bus.lock_page(word).unwrap();
            // SAFETY: the page is there, and no reference to it.
            assert_eq!(unsafe { page.memory.add(0x81).read() }, 2);
            assert!(!bus.take_boundary_request());
            bus.ppc().unwrap().watch(Some(word));
            assert!(bus.lock_page(word + 4).is_some() && !bus.take_boundary_request());
            assert!(bus.lock_page(word).is_some() && bus.take_boundary_request());
            assert!(bus.ppc().unwrap().take_written());

            for elsewhere in [SHARED_BASE - 1, ROM_BASE, 0x00DF_F000] {
                assert!(bus.lock_page(elsewhere).is_none(), "{elsewhere:#x}");
            }
            // The ROM is there until the overlay goes.
            assert!(bus.lock_page(0x1000).is_none());
            bus.set_overlay(false);
            assert!(bus.lock_page(0x1000).is_some());
            let side = bus.ppc().unwrap();
            assert!(side.page(word).unwrap().writable && !side.page(ROM_BASE).unwrap().writable);
            assert!(side.page(SHARED_BASE - 1).is_none());
        });
    }

    /// What the PowerPC writes at once, the 68k must not see half of, and the other way round.
    #[test]
    #[cfg_attr(miri, ignore = "two threads race here on purpose")]
    fn a_word_that_is_shared_is_never_seen_half_written() {
        use core::sync::atomic::{AtomicBool, Ordering};
        const ALL: [u32; 2] = [0, 0xFFFF_FFFF];
        let (here, there) = (SHARED_BASE + 0x100, SHARED_BASE + 0x200);
        with_bus(&[0], |bus| {
            let page = bus.ppc().unwrap().page(here).unwrap().memory;
            let (over, torn) = (AtomicBool::new(false), AtomicBool::new(false));
            let address = page.as_ptr() as usize;
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let at = |offset: usize| (address + offset) as *mut [u8; 4];
                    for value in ALL.iter().cycle() {
                        if over.load(Ordering::Relaxed) {
                            break;
                        }
                        // SAFETY: the shared area outlives this thread, and both sides' accesses are volatile.
                        let seen = unsafe {
                            at(0x100).write_volatile(value.to_be_bytes());
                            at(0x200).read_volatile()
                        };
                        if !ALL.contains(&u32::from_be_bytes(seen)) {
                            torn.store(true, Ordering::Relaxed);
                        }
                    }
                });
                let mut wrong = 0;
                for i in 0..2_000_000 {
                    bus.write_long(there, ALL[i % 2]);
                    wrong += u32::from(!ALL.contains(&bus.read_long(here)));
                    wrong += u32::from(![0, 0xFFFF].contains(&bus.read_word(here)));
                }
                let whole = !torn.load(Ordering::Relaxed);
                // By bytes it does go wrong, so this test can tell.
                let (start, mut mixed) = (std::time::Instant::now(), false);
                while !(mixed && torn.load(Ordering::Relaxed)) && start.elapsed().as_secs() < 60 {
                    let value = ALL[usize::from(bus.read_byte(there) == 0)].to_be_bytes();
                    for (i, byte) in value.into_iter().enumerate() {
                        bus.write_byte(there + i as u32, byte);
                    }
                    let seen = [0, 1, 2, 3].map(|i| bus.read_byte(here + i));
                    mixed |= seen != [seen[0]; 4];
                }
                over.store(true, Ordering::Relaxed);
                assert!(whole && wrong == 0, "{wrong}");
                assert!(mixed && torn.load(Ordering::Relaxed));
            });
        });
    }

    #[test]
    fn the_doorbells_ring_until_they_are_answered() {
        with_bus(&[0], |bus| {
            assert_eq!(bus.read_control(DOORBELL + 1), None);
            assert_eq!(bus.read_control(DOORBELL), Some(0));
            bus.take_boundary_request();
            bus.write_control(DOORBELL, RING_PPC);
            assert!(bus.take_boundary_request());
            let side = bus.ppc().unwrap();
            assert!(side.take_interrupt() && !side.take_interrupt());

            bus.ppc_rings();
            assert_eq!(bus.read_control(DOORBELL), Some(FROM_PPC));
            // It is a level: clearing Paula's bit alone does not do.
            bus.write_word(0x00DF_F09C, 1 << chipset::intbit::PORTS);
            bus.tick(100_000);
            assert!(ports(bus));
            bus.write_control(DOORBELL, FROM_PPC);
            bus.write_word(0x00DF_F09C, 1 << chipset::intbit::PORTS);
            bus.tick(100_000);
            assert!(!ports(bus));
            assert_eq!(bus.read_control(DOORBELL), Some(0));
        });
    }

    #[test]
    fn a_reset_restarts_it_and_forgets_the_interrupts() {
        with_bus(&[0], |bus| {
            assert!(bus.ppc().unwrap().begin_turn(0).restart);
            assert!(!bus.ppc().unwrap().begin_turn(0).restart);
            bus.write_control(DOORBELL, RING_PPC);
            bus.ppc_rings();
            bus.reset_devices();
            assert_eq!(bus.read_control(DOORBELL), Some(0));
            let side = bus.ppc().unwrap();
            let begin = side.begin_turn(START);
            assert!(begin.restart && !begin.interrupt);
        });
    }

    /// The start of the library's kernel, which a ring in the middle of it would end for good.
    #[test]
    fn a_ring_is_kept_back_while_the_kernel_starts() {
        with_bus(&[0], |bus| {
            let word = SHARED_BASE + 0x80;
            let ring = |bus: &mut MachineBus| bus.write_control(DOORBELL, RING_PPC);
            let begin = |bus: &mut MachineBus, at| bus.ppc().unwrap().begin_turn(at).interrupt;
            let end = |bus: &mut MachineBus, at, wait| bus.ppc().unwrap().end_turn(at, wait);

            // After a reset, up to its first wait. Then it gets it at once.
            ring(bus);
            assert!(!begin(bus, 0) && !end(bus, 2048, None));
            assert!(!begin(bus, 2048));
            assert!(end(bus, 3000, Some(None)) && begin(bus, 3000));

            // The word it waits for, and a ring right behind it.
            assert!(!end(bus, 4000, Some(Some(word))));
            bus.write_long(word, 1);
            ring(bus);
            assert!(!begin(bus, 4000) && !end(bus, 6000, None) && !begin(bus, 6000));
            assert!(end(bus, 11_000, Some(None)) && begin(bus, 11_000));

            // It has seen the word itself, before the turn that tells of the write.
            assert!(!end(bus, 12_000, Some(Some(word))));
            assert!(!begin(bus, 12_000));
            ring(bus);
            assert!(!end(bus, 14_000, None) && !begin(bus, 14_000));
            // Not for ever.
            assert!(!end(bus, 12_000 + START, None) && begin(bus, 12_000 + START));

            // A wait for a word elsewhere is no start.
            assert!(!end(bus, 200_000, Some(Some(0x1000))) && !begin(bus, 200_000));
            ring(bus);
            assert!(begin(bus, 200_001));
        });
    }

    #[test]
    fn text_for_the_log_comes_from_ram_and_ends() {
        with_bus(b"rom\0", |bus| {
            for (i, &byte) in b"chip\0no".iter().enumerate() {
                bus.write_byte(0x1000 + i as u32, byte);
            }
            bus.write_long(LOG, 0x1000);
            bus.write_long(LOG, ROM_BASE);
            bus.write_long(LOG, 0x7000_0000); // nothing there
            bus.ppc()
                .unwrap()
                .take_log(|text, lost| assert_eq!((text, lost), (&b"chiprom"[..], false)));
            for at in 0x1000..0x1400 {
                bus.write_byte(at, b'x');
            }
            for _ in 0..LOG_BYTES / LOG_LINE + 1 {
                bus.write_long(LOG, 0x1000);
            }
            let side = bus.ppc().unwrap();
            side.take_log(|text, lost| assert_eq!((text.len(), lost), (LOG_BYTES, true)));
            side.take_log(|_, _| panic!("it was taken"));
        });
    }

    #[test]
    fn neither_cia_is_at_the_address_of_the_log() {
        let mut chip = vec![0u8; CHIP_RAM_SIZE];
        let mut bus = MachineBus::new((&mut chip[..]).try_into().unwrap(), &[0; 4096]);
        let crb = u32::from(cia::reg::CRB) << 8;
        bus.write_byte(0x00BF_E001 + crb, 0x08);
        bus.write_byte(0x00BF_D000 + crb, 0x08);
        bus.write_long(LOG, 0xFFFF_FFFF);
        assert_eq!(bus.read_long(LOG), 0xFFFF_FFFF);
        assert_eq!(bus.read_byte(0x00BF_E001 + crb), 0x08);
        assert_eq!(bus.read_byte(0x00BF_D000 + crb), 0x08);
    }
}
