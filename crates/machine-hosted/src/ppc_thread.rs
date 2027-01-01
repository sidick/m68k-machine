//! `--ppc-thread on`: the PowerPC on a thread of its own, at the same time as the 68k (`docs/smp-plan.md` section 7.3).
//!
//! The 68k's thread has the machine. This one has a [`View`] of it: RAM, ROM, its own ROM, what both halves of the
//! library share, and the display board's memory. For any other address it asks the 68k's, by [`machine_core::link`], and waits.
//!
//! The view is changed by the 68k's thread, and only while this one stands still ([`Beside::publish`]).

use std::cell::UnsafeCell;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, OnceLock};
use std::thread::{JoinHandle, Thread};
use std::time::{Duration, Instant};

use m68k::AddressBus;
use machine_core::link::{bits, Host, Leave, Link, Request, Second, Sleep, Watched};
use machine_core::ppc::{ROM_BASE, SHARED_BASE, SHARED_BYTES};
use machine_core::rtgboard::{Marks, VRAM_BASE};
use machine_core::timer::HostClock;
use ppc_vp::{Event, HostPage, System};

use crate::bus::Bus;
use crate::console::Console;
use crate::directmap::{DirectMap, PageType, PAGE_BITS, PAGE_COUNT};
use crate::ppc::{new_system, report, start_jit, Said, SLICE, START};
use crate::run::host_nanos;

/// Who waits looks for so long before it sleeps: to wake a thread takes some microseconds.
const SPIN: Duration = Duration::from_micros(20);
/// A word that the PowerPC waits for outside the shared RAM is looked at this often, as nobody says that it was written: at first, and at last.
const LOOKS: [u64; 2] = [20_000, 1_000_000];
/// No wait for the word of the kernel's start is longer, in nanoseconds: a `TAS` there says that it writes before it does.
const LONGEST: u64 = 10_000_000;
/// The most that `--ppc-jitter` delays something, in nanoseconds.
const JITTER: u64 = 200_000;
/// That the PowerPC sleeps for so long though it was rung for is a mistake of ours.
const STUCK: Duration = Duration::from_secs(1);

/// One side's sleep.
struct Nap {
    woken: AtomicBool,
    thread: OnceLock<Thread>,
    /// Whether it is worth [`SPIN`] now.
    spin: AtomicBool,
    /// `--ppc-jitter`: what the next delay comes from, or 0 for none.
    jitter: AtomicU64,
}

impl Nap {
    fn new(jitter: u64) -> Self {
        Nap {
            woken: AtomicBool::new(false),
            thread: OnceLock::new(),
            spin: AtomicBool::new(true),
            jitter: AtomicU64::new(jitter),
        }
    }

    /// Called by the thread that sleeps here, before it does.
    fn mine(&self) {
        let _ = self.thread.set(std::thread::current());
    }

    /// One time in four, somewhere up to [`JITTER`].
    #[inline]
    fn delay(&self) {
        if self.jitter.load(Ordering::Relaxed) != 0 {
            self.delay_now();
        }
    }

    #[cold]
    fn delay_now(&self) {
        // Both threads may be here, and it does not matter.
        let mut x = self.jitter.load(Ordering::Relaxed);
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.jitter.store(x, Ordering::Relaxed);
        if x.is_multiple_of(4) {
            let end = host_nanos() + (x >> 8) % JITTER;
            while host_nanos() < end {
                std::hint::spin_loop();
            }
        }
    }
}

impl Sleep for &Nap {
    fn sleep(&self, until: Option<u64>) -> bool {
        self.delay();
        let late = || until.is_some_and(|until| host_nanos() >= until);
        let begun = Instant::now();
        while self.spin.load(Ordering::Relaxed) && begun.elapsed() < SPIN {
            if self.woken.swap(false, Ordering::SeqCst) || late() {
                return late();
            }
            std::hint::spin_loop();
        }
        while !self.woken.swap(false, Ordering::SeqCst) {
            match until {
                None => std::thread::park(),
                Some(_) if late() => return true,
                Some(until) => {
                    std::thread::park_timeout(Duration::from_nanos(until - host_nanos().min(until)))
                }
            }
        }
        self.delay();
        late()
    }

    fn wake(&self) {
        self.delay();
        self.woken.store(true, Ordering::SeqCst);
        // Before it has said which thread it is, it has not slept, and looks at `woken` first.
        if let Some(thread) = self.thread.get() {
            thread.unpark();
        }
    }
}

struct Hosted;
impl Host for Hosted {
    type Word = AtomicU32;
    type Sleep = &'static Nap;
}

/// The display board's memory: where the guest has it, where it is here, and how much.
#[derive(Clone, Copy)]
struct Vram {
    guest: u32,
    memory: NonNull<u8>,
    len: u32,
}

/// What the PowerPC can reach by itself.
struct Map {
    generation: u64,
    /// The direct map's reservation, where guest address 0 is.
    base: *mut u8,
    types: Box<[PageType; PAGE_COUNT]>,
    vram: Option<Vram>,
}

/// What both threads have.
pub struct Shared {
    /// The 68k's sleep.
    main: &'static Nap,
    map: UnsafeCell<Map>,
    marks: &'static Marks,
    /// The board's memory, which has no address for the guest yet.
    vram: Option<(NonNull<u8>, u32)>,
    shared: NonNull<u8>,
    rom: &'static [u8],
    clock: HostClock,
    /// Where the PowerPC was when it last waited, for a report.
    pc: AtomicU32,
}

// SAFETY: the pointers are to memory that is there until the PowerPC's thread has ended ([`Beside`]'s `drop`), and is only reached by volatile
// and atomic accesses there (`docs/smp-plan.md` section 5.1). `map` is changed by the 68k's thread while the PowerPC's stands
// still, and read by the latter while it does not; the link orders the two.
unsafe impl Sync for Shared {}
unsafe impl Send for Shared {}

impl Shared {
    /// The PowerPC wants the 68k's thread to come to a boundary. This is said once: what it wants is in the link.
    #[inline]
    pub fn called(&self) -> bool {
        let woken = &self.main.woken;
        woken.load(Ordering::Relaxed) && woken.swap(false, Ordering::SeqCst)
    }

    /// The map is another.
    ///
    /// # Safety
    ///
    /// The PowerPC stands still, or its thread is not there yet.
    pub unsafe fn set_map(&self, direct: &DirectMap, board: Option<u32>) {
        // SAFETY: the caller's promise: nobody else looks at it.
        let map = unsafe { &mut *self.map.get() };
        map.types.copy_from_slice(direct.page_types());
        map.base = direct.base();
        map.generation = direct.generation();
        map.vram = self.vram.zip(board).and_then(|((memory, len), base)| {
            Some(Vram {
                guest: base.checked_add(VRAM_BASE)?,
                memory,
                len,
            })
        });
    }
}

/// The machine as the PowerPC's thread sees it.
struct View {
    shared: &'static Shared,
    second: Second<'static, Hosted>,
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

impl View {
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
        // SAFETY: this thread does not stand still now, so the map does not change. There is a type for each page.
        let map = unsafe { &*self.map() };
        let kind = map.types[(addr >> PAGE_BITS) as usize];
        let writable = kind == PageType::Ram;
        // SAFETY: the page is part of the reservation.
        (writable || kind == PageType::Rom)
            .then(|| (unsafe { map.base.add(addr as usize) }, writable))
    }

    /// Nothing is there, which the PowerPC need not ask for.
    fn is_open(&self, addr: u32, len: u32) -> bool {
        // SAFETY: as in `plain`.
        let types = unsafe { &(*self.map()).types };
        [addr, addr.wrapping_add(len - 1)]
            .iter()
            .all(|at| types[(at >> PAGE_BITS) as usize] == PageType::OpenBus)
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

    /// Has the 68k's thread do it. `None` if the PowerPC has to leave, which no program sees.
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

impl ppc_vp::Bus for View {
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
        // SAFETY: `place` has found all of it, and the map only changes, with its generation, while this thread stands still.
        Some(unsafe { HostPage::new(memory, place.writable) })
    }

    #[inline]
    fn map_generation(&self) -> u64 {
        // SAFETY: as in `plain`.
        unsafe { (*self.map()).generation }
    }
}

/// How long to sleep before the next look at a word that nobody tells of, and for which wait that was.
#[derive(Default)]
struct Look {
    nanos: u64,
    /// Program counter, word, and its value.
    wait: (u32, u32, u32),
    instructions: u64,
}

impl Look {
    /// One that looked and found nothing has run so many instructions at most.
    const POLL: u64 = 32;

    /// Longer each time the same wait goes on. If the PowerPC has had something to do since, it may soon have more.
    fn next(&mut self, wait: (u32, u32, u32), instructions: u64) -> u64 {
        let on =
            self.nanos != 0 && wait == self.wait && instructions - self.instructions <= Self::POLL;
        self.nanos = if on {
            (self.nanos * 2).min(LOOKS[1])
        } else {
            LOOKS[0]
        };
        (self.wait, self.instructions) = (wait, instructions);
        self.nanos
    }
}

/// The PowerPC on its thread.
struct Runner {
    view: View,
    system: System<'static>,
    instructions: u64,
    /// The kernel has begun to start, and has until this many.
    starting: Option<u64>,
    look: Look,
    in_and_out: [u64; 2],
}

impl Runner {
    fn run(mut self) -> String {
        while self.work() == Leave::Reset {
            self.system.reset(self.view.shared.clock.count());
            self.starting = None;
            if self.view.second.reset().is_err() {
                break;
            }
        }
        report(&self.system, self.instructions, self.in_and_out)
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
        Ok(())
    }

    fn wait(&mut self, until: u64, word: Option<u32>) -> Result<(), Leave> {
        self.starting = None;
        let pc = self.system.ppc.state.pc;
        self.view.shared.pc.store(pc, Ordering::Relaxed);
        let until = self.view.shared.clock.when(until);
        let soon = |nanos| Some(until.min(host_nanos() + nanos));
        let Some(word) = word else {
            return self.view.second.wait(Some(until)).map(|_| ());
        };
        if word.wrapping_sub(SHARED_BASE) >= SHARED_BYTES as u32 {
            // The 68k writes there without a word to anyone.
            let value = self.system.ppc.state.reserved;
            let nanos = self.look.next((pc, word, value), self.instructions);
            return self.view.second.wait(soon(nanos)).map(|_| ());
        }
        let state = &self.system.ppc.state;
        let was = match state.reservation {
            Some(addr) if addr == word => state.reserved,
            _ => ppc_vp::system::BRANCH_TO_ITSELF,
        };
        let at = (word - SHARED_BASE) as usize & !3;
        // SAFETY: it is in the shared RAM.
        let at = unsafe { self.view.shared.shared.add(at) }.cast::<[u8; 4]>();
        // SAFETY: the same.
        let changed = || u32::from_be_bytes(unsafe { at.read_volatile() }) != was;
        let watched = (self.view.second).watch(word, soon(LONGEST), changed)?;
        if watched == Watched::Changed {
            self.starting = Some(self.instructions + START);
        }
        Ok(())
    }
}

/// The 68k's thread's side of it all. The PowerPC's thread ends with this, which has to be before the machine's memory goes.
pub struct Beside {
    shared: &'static Shared,
    link: &'static Link<Hosted>,
    thread: Option<JoinHandle<String>>,
    said: Said,
    /// Since when the PowerPC has slept though it was rung for, and whether that was said.
    asleep: Option<(Instant, bool)>,
}

impl Beside {
    /// Starts the thread, with native code if `native`. `bus` has its direct map, its PowerPC's side and the host's clock by now. Also why there is
    /// no native code, if there is none. `jitter` is 0 for none.
    pub fn start(
        bus: &mut Bus,
        native: bool,
        jitter: u64,
    ) -> Result<(Self, Option<&'static str>), String> {
        let clock = (bus.0.host_clock()).ok_or("the machine's time is not the host's")?;
        let board = bus.0.rtgboard_base();
        // All of this is leaked, as the rest of the PowerPC's storage is: one machine, one process.
        let marks: &'static Marks = Box::leak(Box::default());
        let vram = (bus.0.rtgboard_mut()).map(|board| board.lend(marks));
        let direct = bus.5.as_ref().ok_or("it needs the direct map")?;
        let side = bus.0.ppc().ok_or("there is no PowerPC")?;
        let (memory, rom) = side.memory();
        // Two that do not delay the same things.
        let naps = [jitter, jitter.wrapping_mul(0x9E37_79B9_7F4A_7C15)];
        let [main, second] = naps.map(|jitter| &*Box::leak(Box::new(Nap::new(jitter))));
        main.mine();
        let shared: &'static Shared = Box::leak(Box::new(Shared {
            main,
            map: UnsafeCell::new(Map {
                generation: 0,
                base: std::ptr::null_mut(),
                types: Box::new([PageType::Io; PAGE_COUNT]),
                vram: None,
            }),
            marks,
            vram: vram.map(|(memory, len)| (memory, len as u32)),
            shared: memory,
            // SAFETY: `crate::ppc::load` has leaked it.
            rom: unsafe { std::slice::from_raw_parts(rom.as_ptr(), rom.len()) },
            clock,
            pc: AtomicU32::new(0),
        }));
        // SAFETY: the thread is not there yet.
        unsafe { shared.set_map(direct, board) };
        let (main, view) = Box::leak(Box::new(Link::<Hosted>::new(main, second))).ends();
        let link = main.link();
        side.runs_by_itself(Box::leak(Box::new(main)));
        bus.8 = Some(shared);
        let (tell, told) = mpsc::channel();
        let run = move || {
            second.mine();
            let mut system = new_system();
            // Here, as macOS lets each thread say for itself whether it writes to code or runs it.
            let without = native.then(|| start_jit(&mut system).err()).flatten();
            let _ = tell.send(without);
            let view = View {
                shared,
                second: view,
                leave: None,
            };
            let runner = Runner {
                view,
                system,
                instructions: 0,
                starting: None,
                look: Look::default(),
                in_and_out: [0; 2],
            };
            runner.run()
        };
        let thread = (std::thread::Builder::new().name("ppc".into()))
            .spawn(run)
            .map_err(|e| format!("no thread for it: {e}"))?;
        let beside = Beside {
            shared,
            link,
            thread: Some(thread),
            said: Said::default(),
            asleep: None,
        };
        let without = told.recv().map_err(|_| "its thread has ended at once")?;
        Ok((beside, without))
    }

    /// Does what the PowerPC wants of the 68k's thread. Whether the 68k may have something to do by that.
    pub fn attend(&mut self, bus: &mut Bus, console: &mut Console) -> bool {
        let state = self.link.state();
        let asked = state & bits::ASKED != 0 && serve(bus);
        self.said.show(bus, console);
        bus.0.look_for_ring() | asked
    }

    /// Sleeps until `until`, in the host's time, or the PowerPC wants something.
    pub fn sleep(&mut self, bus: &mut Bus, until: u64) {
        // A ring of the PowerPC's may come soon if it runs.
        let runs = self.link.state() & bits::STILL == 0;
        self.shared.main.spin.store(runs, Ordering::Relaxed);
        // If the interrupt is pending already the 68k does not take it now, and another ring changes nothing.
        let ring = !bus.0.ports_pending();
        if let Some(other) = bus.0.ppc().and_then(|side| side.other()) {
            other.sleep(Some(until), ring);
        }
        self.shared.main.spin.store(true, Ordering::Relaxed);
    }

    /// The PowerPC's thread has ended, which it should not have.
    pub fn is_dead(&self) -> bool {
        self.link.state() & bits::DEAD != 0
    }

    /// Looks for the one mistake that nobody would notice: both sleep, and one has been told something. The 68k's `pc` is for the report.
    pub fn watch(&mut self, console: &mut Console, pc: u32) {
        use bits::{HOLD, RESET, STILL, TO_PPC};
        let state = self.link.state();
        if state & (HOLD | RESET | STILL | TO_PPC) != STILL | TO_PPC {
            self.asleep = None;
            return;
        }
        let (since, said) = self.asleep.get_or_insert((Instant::now(), false));
        if !*said && since.elapsed() >= STUCK {
            *said = true;
            let ppc = self.shared.pc.load(Ordering::Relaxed);
            console.diag(&format!(
                "ppc: STUCK: it sleeps at {ppc:#010x} though the 68k, at {pc:#010x}, has rung; link {state:#x}"
            ));
        }
    }

    /// The machine has ended, and the PowerPC does. What there is to say about it.
    pub fn end(mut self) -> String {
        self.join()
            .unwrap_or_else(|| "ppc: its thread has failed".into())
    }

    fn join(&mut self) -> Option<String> {
        self.link.shut();
        self.thread.take()?.join().ok()
    }
}

impl Drop for Beside {
    fn drop(&mut self) {
        self.join();
    }
}

/// An access for the PowerPC, as the 68k would do it.
fn serve(bus: &mut Bus) -> bool {
    fn other<'b>(bus: &'b mut Bus) -> Option<&'b mut dyn machine_core::link::Other> {
        bus.0.ppc()?.other().map(|other| other as _)
    }
    let Some(Request {
        address,
        size,
        write,
    }) = other(bus).and_then(|other| other.asked())
    else {
        return false;
    };
    let value = match (size, write) {
        (1, None) => bus.read_byte(address).into(),
        (2, None) => bus.read_word(address).into(),
        (_, None) => bus.read_long(address),
        (1, Some(value)) => {
            bus.write_byte(address, value as u8);
            0
        }
        (2, Some(value)) => {
            bus.write_word(address, value as u16);
            0
        }
        (_, Some(value)) => {
            bus.write_long(address, value);
            0
        }
    };
    if let Some(other) = other(bus) {
        other.answer(value);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wait that goes on is looked at less often, and the next one after some work at once again.
    #[test]
    fn work_between_two_waits_makes_the_looks_frequent_again() {
        let (mut look, wait) = (Look::default(), (0x1000, 0x4000_0000, 0));
        let mut instructions = 100;
        let mut idle = |look: &mut Look, after| {
            instructions += after;
            look.next(wait, instructions)
        };
        assert_eq!(idle(&mut look, 5), LOOKS[0]);
        assert_eq!(idle(&mut look, 5), 2 * LOOKS[0]);
        for _ in 0..10 {
            idle(&mut look, 5);
        }
        assert_eq!(idle(&mut look, 5), LOOKS[1]);
        // Less than a slice of work, and the same wait again.
        assert_eq!(idle(&mut look, 300), LOOKS[0]);
        idle(&mut look, 5);
        let other = (0x1000, 0x4000_0000, 1);
        assert_eq!(look.next(other, look.instructions + 5), LOOKS[0]);
    }
}
