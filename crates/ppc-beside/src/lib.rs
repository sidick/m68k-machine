//! A PowerPC on a host processor of its own, at the same time as the 68k (`docs/smp-plan.md` section 7.3): what is the same on a thread of
//! the hosted runner and on a board's second processor.
//!
//! The 68k's side has the machine. The PowerPC's has a [`View`] of it: RAM, ROM, its own ROM, what both halves of the
//! library share, and the display board's memory. For any other address it asks the 68k's, by [`machine_core::link`], and waits.
//!
//! The view's [`Map`] is changed by the 68k's side, and only while the PowerPC stands still.
//!
//! How either side sleeps is the host's ([`machine_core::link::Sleep`]), in the units of the clock that the machine keeps time by.
#![no_std]

use core::cell::UnsafeCell;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use machine_core::link::{bits, Host, Leave, Request, Second};
use machine_core::ppc::{is_shared, ROM_BASE, SHARED_BASE, SHARED_BYTES, START};
use machine_core::rtgboard::{Marks, VRAM_BASE};
use machine_core::timer::HostClock;
use machine_core::MachineBus;
use ppc_vp::jit::{Jit, JitStats};
use ppc_vp::{Event, HostPage, System};

/// Instructions between two looks at the link.
pub const SLICE: u64 = 2048;
/// A word that the PowerPC waits for outside the shared RAM is looked at this often, as nobody says that it was written: at first, and at last, in
/// nanoseconds.
const LOOKS: [u64; 2] = [20_000, 1_000_000];
/// No wait for the word of the kernel's start is longer, in nanoseconds: a `TAS` there says that it writes before it does.
const LONGEST: u64 = 10_000_000;
/// That the PowerPC sleeps for so long though it was rung for is a mistake of ours, in nanoseconds.
const STUCK: u64 = 1_000_000_000;

/// What [`Map`] has an entry for: 64 KB, as no board is smaller or anywhere else.
pub const PAGE_BITS: u32 = 16;
pub const PAGES: usize = 1 << (32 - PAGE_BITS);

/// What is at a page of the guest's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// The 68k's side knows.
    Ask,
    Ram,
    Rom,
    /// Nothing, for which the PowerPC need not ask.
    Open,
}

/// The display board's memory: where the guest has it, where it is here, and how much.
#[derive(Clone, Copy)]
struct Vram {
    guest: u32,
    memory: NonNull<u8>,
    len: u32,
}

/// What the PowerPC can reach by itself.
pub struct Map {
    generation: u64,
    kinds: &'static mut [Kind; PAGES],
    /// Where RAM and ROM are here.
    memory: &'static mut [*mut u8; PAGES],
    vram: Option<Vram>,
}

impl Map {
    /// With nothing in it. The two tables may have any contents.
    pub fn new(kinds: &'static mut [Kind; PAGES], memory: &'static mut [*mut u8; PAGES]) -> Self {
        kinds.fill(Kind::Ask);
        Map {
            generation: 0,
            kinds,
            memory,
            vram: None,
        }
    }
}

/// What both sides have, for as long as the PowerPC is there.
pub struct Shared {
    map: UnsafeCell<Map>,
    marks: &'static Marks,
    /// The board's memory, which has no address for the guest yet.
    vram: Option<(NonNull<u8>, u32)>,
    shared: NonNull<u8>,
    rom: &'static [u8],
    pub clock: HostClock,
    /// What the PowerPC has done, for a report: see [`Report`].
    pc: AtomicU32,
    counts: [AtomicU64; 6],
}

// SAFETY: the pointers are to memory that is there for as long as the PowerPC runs (`Shared::new`'s caller sees to that), and is only reached
// by volatile and atomic accesses there (`docs/smp-plan.md` section 5.1). `map` is changed by the 68k's side while the PowerPC stands
// still, and read by the latter while it does not; the link orders the two.
unsafe impl Sync for Shared {}
unsafe impl Send for Shared {}

impl Shared {
    /// What the PowerPC needs of `bus`, which has its PowerPC's side, its display board and the host's clock by now. The map is empty: [`Self::set_map`].
    ///
    /// # Safety
    ///
    /// The machine's memory and the PowerPC's ROM are there, and where they are, until the PowerPC has ended.
    pub unsafe fn new(
        bus: &mut MachineBus,
        map: Map,
        marks: &'static Marks,
    ) -> Result<Self, &'static str> {
        let clock = (bus.host_clock()).ok_or("the machine's time is not the host's")?;
        let vram = (bus.rtgboard_mut()).map(|board| board.lend(marks));
        let side = bus.ppc().ok_or("there is no PowerPC")?;
        let (memory, rom) = side.memory();
        Ok(Shared {
            map: UnsafeCell::new(map),
            marks,
            vram: vram.map(|(memory, len)| (memory, len as u32)),
            shared: memory,
            // SAFETY: the caller's promise.
            rom: unsafe { core::slice::from_raw_parts(rom.as_ptr(), rom.len()) },
            clock,
            pc: AtomicU32::new(0),
            counts: [const { AtomicU64::new(0) }; 6],
        })
    }

    /// The map is another: `generation`, which no other has, with what `page` says of each, and the display board at `board`.
    ///
    /// # Safety
    ///
    /// The PowerPC stands still, or is not there yet. What `page` gives is there until the next call.
    pub unsafe fn set_map(
        &self,
        generation: u64,
        board: Option<u32>,
        page: impl Fn(usize) -> (Kind, *mut u8),
    ) {
        // SAFETY: the caller's promise: nobody else looks at it.
        let map = unsafe { &mut *self.map.get() };
        for (n, (kind, memory)) in map.kinds.iter_mut().zip(map.memory.iter_mut()).enumerate() {
            (*kind, *memory) = page(n);
        }
        map.generation = generation;
        map.vram = self.vram.zip(board).and_then(|((memory, len), base)| {
            Some(Vram {
                guest: base.checked_add(VRAM_BASE)?,
                memory,
                len,
            })
        });
    }

    /// Which map it has. For the 68k's side, which sets it.
    #[inline]
    pub fn generation(&self) -> u64 {
        // SAFETY: nobody writes it but who asks.
        unsafe { (*self.map.get()).generation }
    }

    /// What the PowerPC has done, as of a moment ago. The counts need not be of one moment.
    pub fn report(&self) -> Report {
        let counts = [0, 1, 2, 3, 4, 5].map(|i| self.counts[i].load(Ordering::Relaxed));
        Report {
            instructions: counts[0],
            rings: [counts[1], counts[2]],
            pc: self.pc.load(Ordering::Relaxed),
            jit: (counts[5] != 0).then(|| JitStats {
                instructions: counts[3],
                calls: counts[4],
                blocks: counts[5] - 1,
                ..Default::default()
            }),
        }
    }
}

/// What a PowerPC has done since the start.
#[derive(Clone, Copy, Debug)]
pub struct Report {
    pub instructions: u64,
    /// Interrupts from the 68k, and to it.
    pub rings: [u64; 2],
    pub pc: u32,
    /// `None` without native code.
    pub jit: Option<JitStats>,
}

impl core::fmt::Display for Report {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let [from, to] = self.rings;
        write!(
            f,
            "ppc: {} instructions, {from} interrupts from the 68k and {to} to it, PC {:#010x}",
            self.instructions, self.pc
        )?;
        match &self.jit {
            Some(jit) => write!(
                f,
                ", jit: {} blocks, {}% native code",
                jit.blocks,
                jit.instructions.saturating_sub(jit.calls) * 100 / self.instructions.max(1)
            ),
            None => write!(f, ", no native code"),
        }
    }
}

/// The machine as the PowerPC sees it.
struct View<H: Host + 'static> {
    shared: &'static Shared,
    second: Second<'static, H>,
    /// A request was not answered, for this reason. The instruction has failed, and the processor must not go on.
    leave: Option<Leave>,
}

/// Where an access goes, if the PowerPC can do it itself.
struct Place {
    memory: *mut u8,
    writable: bool,
    /// To be marked after a write: its offset in the board's memory.
    drawn: Option<usize>,
}

impl<H: Host> View<H> {
    #[inline(always)]
    fn map(&self) -> *const Map {
        self.shared.map.get()
    }

    /// RAM or ROM with all `len` bytes at `addr`, and whether it is RAM.
    #[inline(always)]
    fn plain(&self, addr: u32, len: u32) -> Option<(*mut u8, bool)> {
        let at = addr & ((1 << PAGE_BITS) - 1);
        if at > (1 << PAGE_BITS) - len {
            return None;
        }
        // SAFETY: this processor does not stand still now, so the map does not change. There is a type for each page.
        let map = unsafe { &*self.map() };
        let page = (addr >> PAGE_BITS) as usize;
        let kind = map.kinds[page];
        let writable = kind == Kind::Ram;
        // SAFETY: the page is there, all of it.
        (writable || kind == Kind::Rom)
            .then(|| (unsafe { map.memory[page].add(at as usize) }, writable))
    }

    /// Nothing is there, which the PowerPC need not ask for.
    fn is_open(&self, addr: u32, len: u32) -> bool {
        // SAFETY: as in `plain`.
        let kinds = unsafe { &*(*self.map()).kinds };
        [addr, addr.wrapping_add(len - 1)]
            .iter()
            .all(|at| kinds[(at >> PAGE_BITS) as usize] == Kind::Open)
    }

    /// As [`View::plain`], and what else the PowerPC has.
    #[inline(always)]
    fn place(&self, addr: u32, len: u32) -> Option<Place> {
        match self.plain(addr, len) {
            Some((memory, writable)) => Some(Place {
                memory,
                writable,
                drawn: None,
            }),
            None => self.other_place(addr, len),
        }
    }

    fn other_place(&self, addr: u32, len: u32) -> Option<Place> {
        let within = |base: u32, size: usize| {
            let at = addr.checked_sub(base)? as usize;
            (at + len as usize <= size).then_some(at)
        };
        if let Some(at) = within(SHARED_BASE, SHARED_BYTES) {
            // SAFETY: it is in there.
            let memory = unsafe { self.shared.shared.as_ptr().add(at) };
            return Some(Place {
                memory,
                writable: true,
                drawn: None,
            });
        }
        if let Some(at) = within(ROM_BASE, self.shared.rom.len()) {
            return Some(Place {
                memory: self.shared.rom[at..].as_ptr().cast_mut(),
                writable: false,
                drawn: None,
            });
        }
        // SAFETY: as in `plain`.
        let vram = unsafe { &*self.map() }.vram?;
        let at = within(vram.guest, vram.len as usize)?;
        Some(Place {
            // SAFETY: it is in there.
            memory: unsafe { vram.memory.as_ptr().add(at) },
            writable: true,
            drawn: Some(at),
        })
    }

    #[inline(always)]
    fn read<const N: usize>(&mut self, addr: u32) -> Option<[u8; N]> {
        let Some(place) = self.place(addr, N as u32) else {
            if self.is_open(addr, N as u32) {
                return Some([0xFF; N]);
            }
            let value = self.ask(addr, N as u32, None)?;
            return value.to_be_bytes().last_chunk().copied();
        };
        // SAFETY: `place` has found all of it. Volatile, as the 68k may write there.
        Some(unsafe { place.memory.cast::<[u8; N]>().read_volatile() })
    }

    #[inline(always)]
    fn write<const N: usize>(&mut self, addr: u32, bytes: [u8; N]) -> Option<()> {
        let Some(place) = self.place(addr, N as u32) else {
            if self.is_open(addr, N as u32) {
                return Some(());
            }
            let mut value = [0; 4];
            *value.last_chunk_mut()? = bytes;
            let value = u32::from_be_bytes(value);
            return self.ask(addr, N as u32, Some(value)).map(|_| ());
        };
        if place.writable {
            // SAFETY: as in `read`.
            unsafe { place.memory.cast::<[u8; N]>().write_volatile(bytes) };
            if let Some(at) = place.drawn {
                self.shared.marks.mark(at, N);
            }
        }
        Some(())
    }

    /// Whether the word at `addr` is another than `was`, if this processor can look.
    fn differs(&self, addr: u32, was: u32) -> bool {
        self.place(addr & !3, 4).is_some_and(|place| {
            // SAFETY: `place` has found all of it.
            let now = unsafe { place.memory.cast::<[u8; 4]>().read_volatile() };
            u32::from_be_bytes(now) != was
        })
    }

    /// Has the 68k's side do it. `None` if the PowerPC has to leave, which no program sees.
    #[cold]
    fn ask(&mut self, address: u32, size: u32, write: Option<u32>) -> Option<u32> {
        if self.leave.is_some() {
            return None;
        }
        let request = Request {
            address,
            size,
            write,
        };
        self.second
            .request(request)
            .map_err(|leave| self.leave = Some(leave))
            .ok()
    }
}

impl<H: Host> ppc_vp::Bus for View<H> {
    #[inline]
    fn fetch(&mut self, addr: u32) -> Option<u32> {
        self.read(addr).map(u32::from_be_bytes)
    }
    #[inline]
    fn read8(&mut self, addr: u32) -> Option<u8> {
        self.read(addr).map(u8::from_be_bytes)
    }
    #[inline]
    fn read16(&mut self, addr: u32) -> Option<u16> {
        self.read(addr).map(u16::from_be_bytes)
    }
    #[inline]
    fn read32(&mut self, addr: u32) -> Option<u32> {
        self.read(addr).map(u32::from_be_bytes)
    }
    #[inline]
    fn write8(&mut self, addr: u32, value: u8) -> Option<()> {
        self.write(addr, value.to_be_bytes())
    }
    #[inline]
    fn write16(&mut self, addr: u32, value: u16) -> Option<()> {
        self.write(addr, value.to_be_bytes())
    }
    #[inline]
    fn write32(&mut self, addr: u32, value: u32) -> Option<()> {
        self.write(addr, value.to_be_bytes())
    }

    fn store_conditional(&mut self, addr: u32, old: u32, new: u32) -> Option<bool> {
        let Some(place) = self.place(addr, 4) else {
            // A device's register. No lock is there, and the 68k may come between the two.
            let same = self.read32(addr)? == old;
            return if same {
                self.write32(addr, new).map(|()| true)
            } else {
                Some(false)
            };
        };
        if !place.writable {
            return Some(true); // as a store there, which does nothing
        }
        let word = place.memory.cast::<u32>();
        if !word.is_aligned() {
            return Some(false);
        }
        // SAFETY: `place` has found it, and it is aligned.
        let word = unsafe { AtomicU32::from_ptr(word) };
        let order = Ordering::SeqCst;
        let done = word.compare_exchange(old.to_be(), new.to_be(), order, order);
        if let (Ok(_), Some(at)) = (done, place.drawn) {
            self.shared.marks.mark(at, 4);
        }
        Some(done.is_ok())
    }

    fn time_base(&mut self) -> u64 {
        self.shared.clock.count()
    }

    /// Not the display board's: native code would not mark what it draws.
    fn lend_page(&mut self, addr: u32) -> Option<HostPage> {
        let page = ppc_vp::PAGE_SIZE as u32;
        let place = self.place(addr & !(page - 1), page)?;
        if place.drawn.is_some() {
            return None;
        }
        let memory = NonNull::new(place.memory)?;
        // SAFETY: `place` has found all of it, and the map only changes, with its generation, while this processor stands still.
        Some(unsafe { HostPage::new(memory, place.writable) })
    }

    #[inline]
    fn map_generation(&self) -> u64 {
        // SAFETY: as in `plain`.
        unsafe { (*self.map()).generation }
    }
}

/// How long the next sleep before a look at a word is, after one of `nanos`. `news`: there was something, and may soon be more.
fn next_look(nanos: u64, news: bool) -> u64 {
    if news {
        LOOKS[0]
    } else {
        (nanos * 2).min(LOOKS[1])
    }
}

/// The PowerPC.
pub struct Runner<H: Host + 'static> {
    view: View<H>,
    system: System<'static>,
    instructions: u64,
    /// The kernel has begun to start, and has until this many.
    starting: Option<u64>,
    /// How long the next wait for a word outside the shared RAM may be.
    look: u64,
    in_and_out: [u64; 2],
}

impl<H: Host> Runner<H> {
    /// `system` is as after power-on.
    pub fn new(
        shared: &'static Shared,
        second: Second<'static, H>,
        system: System<'static>,
    ) -> Self {
        Runner {
            view: View {
                shared,
                second,
                leave: None,
            },
            system,
            instructions: 0,
            starting: Some(START),
            look: LOOKS[0],
            in_and_out: [0; 2],
        }
    }

    /// The PowerPC's life, until the 68k's side ends it. Its processor, and how many instructions, interrupts from the 68k and to it there were.
    pub fn run(&mut self) -> (&System<'static>, u64, [u64; 2]) {
        while self.work() == Leave::Reset {
            self.system.reset(self.view.shared.clock.count());
            self.starting = Some(self.instructions + START);
            if self.view.second.reset().is_err() {
                break;
            }
        }
        self.tell();
        (&self.system, self.instructions, self.in_and_out)
    }

    /// For [`Shared::report`].
    fn tell(&self) {
        let jit = self.system.ppc.jit.as_ref().map(Jit::stats);
        let [blocks, native, calls] =
            jit.map_or([0; 3], |jit| [jit.blocks + 1, jit.instructions, jit.calls]);
        let [from, to] = self.in_and_out;
        let all = [self.instructions, from, to, native, calls, blocks];
        for (place, count) in self.view.shared.counts.iter().zip(all) {
            place.store(count, Ordering::Relaxed);
        }
        let pc = self.system.ppc.state.pc;
        self.view.shared.pc.store(pc, Ordering::Relaxed);
    }

    fn work(&mut self) -> Leave {
        loop {
            if let Err(leave) = self.step() {
                self.view.leave = None;
                return leave;
            }
        }
    }

    fn step(&mut self) -> Result<(), Leave> {
        self.view.second.boundary()?;
        if self.starting.is_some_and(|end| self.instructions >= end) {
            self.view.second.started();
            self.starting = None;
        }
        if self.view.second.take_ring() {
            self.system.external = true;
            self.in_and_out[0] += 1;
        }
        let (event, count) = self.system.run(&mut self.view, SLICE);
        self.instructions += count;
        self.tell();
        if let Some(leave) = self.view.leave {
            return Err(leave);
        }
        match event {
            Event::Limit | Event::Stub => {}
            Event::Doorbell => {
                self.in_and_out[1] += 1;
                self.view.second.ring();
            }
            Event::Wait { until, word } => return self.wait(until, word),
        }
        self.look = LOOKS[0];
        Ok(())
    }

    fn wait(&mut self, until: u64, word: Option<u32>) -> Result<(), Leave> {
        // Any wait ends a start, also one that does not get to sleep.
        self.starting = None;
        self.view.second.started();
        let clock = self.view.shared.clock;
        let until = clock.when(until);
        let soon = |nanos| Some(until.min(clock.now() + clock.counts(nanos)));
        let Some(word) = word else {
            return self.view.second.wait(Some(until)).map(|_| ());
        };
        let state = &self.system.ppc.state;
        let was = match state.reservation {
            Some(addr) if addr == word => state.reserved,
            _ => ppc_vp::system::BRANCH_TO_ITSELF,
        };
        if !is_shared(word) {
            // The 68k writes there without a word to anyone.
            let news = self.view.differs(word, was)
                || self.view.second.wait(soon(self.look))?
                || self.view.differs(word, was);
            self.look = next_look(self.look, news);
            return Ok(());
        }
        let at = (word - SHARED_BASE) as usize & !3;
        // SAFETY: it is in the shared RAM.
        let at = unsafe { self.view.shared.shared.add(at) }.cast::<[u8; 4]>();
        // SAFETY: the same.
        let changed = || u32::from_be_bytes(unsafe { at.read_volatile() }) != was;
        (self.view.second).watch(word, soon(LONGEST), changed)?;
        // Whether it has changed or not: the kernel looks itself, and may see that before the next watch.
        self.starting = Some(self.instructions + START);
        Ok(())
    }
}

/// Does what the PowerPC asks for, as the 68k would. `bus` is the machine, as the PowerPC would see it in turns with the 68k. What was read.
pub fn perform(request: Request, bus: &mut impl ppc_vp::Bus) -> u32 {
    let Request {
        address,
        size,
        write,
    } = request;
    let Some(value) = write else {
        return match size {
            1 => bus.read8(address).map(u32::from),
            2 => bus.read16(address).map(u32::from),
            _ => bus.read32(address),
        }
        .unwrap_or(u32::MAX);
    };
    let _ = match size {
        1 => bus.write8(address, value as u8),
        2 => bus.write16(address, value as u16),
        _ => bus.write32(address, value),
    };
    0
}

/// Looks for the one mistake that nobody would notice: both sleep, and one has been told something.
#[derive(Default)]
pub struct Watch {
    /// Since when the PowerPC has slept though it was rung for, and whether that was said.
    asleep: Option<(u64, bool)>,
}

impl Watch {
    /// To be called now and then, with the link's state. Where the PowerPC is, if it is time to say that.
    pub fn look(&mut self, state: u32, shared: &Shared) -> Option<u32> {
        use bits::{HOLD, RESET, STILL, TO_PPC};
        if state & (HOLD | RESET | STILL | TO_PPC) != STILL | TO_PPC {
            self.asleep = None;
            return None;
        }
        let now = shared.clock.now();
        let (since, said) = self.asleep.get_or_insert((now, false));
        if *said || now.saturating_sub(*since) < shared.clock.counts(STUCK) {
            return None;
        }
        *said = true;
        Some(shared.pc.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Looks get rare while nothing happens, and frequent at once when something does.
    #[test]
    fn news_makes_the_looks_frequent_again() {
        assert_eq!(next_look(LOOKS[0], false), 2 * LOOKS[0]);
        let idle = (0..10).fold(LOOKS[0], |nanos, _| next_look(nanos, false));
        assert_eq!(idle, LOOKS[1]);
        assert_eq!(next_look(idle, true), LOOKS[0]);
    }
}
