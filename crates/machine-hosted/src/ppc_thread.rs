//! `--ppc-thread on`: the PowerPC on a thread of its own, at the same time as the 68k (`docs/smp-plan.md` section 7.3).
//!
//! What that thread does is `ppc-beside`'s, which the boards have too. Here is how the two threads sleep and wake each other, and the
//! 68k's side.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, OnceLock};
use std::thread::{JoinHandle, Thread};
use std::time::{Duration, Instant};

use machine_core::link::{bits, Host, Link, Sleep};
use ppc_beside::{perform, Kind, Map, Runner, Watch, PAGES, PAGE_BITS};

use crate::bus::Bus;
use crate::console::Console;
use crate::directmap::{DirectMap, PageType};
use crate::ppc::{new_system, report, start_jit, Said, View};
use crate::run::host_nanos;

/// Who waits looks for so long before it sleeps: to wake a thread takes some microseconds.
const SPIN: Duration = Duration::from_micros(20);
/// The most that `--ppc-jitter` delays something, in nanoseconds.
const JITTER: u64 = 200_000;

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

/// What both threads have.
pub struct Shared {
    /// The 68k's sleep.
    main: &'static Nap,
    beside: ppc_beside::Shared,
}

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
        let (types, base) = (direct.page_types(), direct.base());
        let page = |n: usize| {
            let kind = match types[n] {
                PageType::Ram => Kind::Ram,
                PageType::Rom => Kind::Rom,
                PageType::Io => Kind::Ask,
                PageType::OpenBus => Kind::Open,
            };
            // SAFETY: a part of the reservation.
            (kind, unsafe { base.add(n << PAGE_BITS) })
        };
        // SAFETY: the caller's promise. The direct map has a page for as long as it says so, and is there until the thread has
        // ended ([`Beside`]'s `drop`).
        unsafe { self.beside.set_map(direct.generation(), board, page) };
    }
}

/// The 68k's thread's side of it all. The PowerPC's thread ends with this, which has to be before the machine's memory goes.
pub struct Beside {
    shared: &'static Shared,
    link: &'static Link<Hosted>,
    thread: Option<JoinHandle<String>>,
    said: Said,
    watch: Watch,
}

impl Beside {
    /// Starts the thread, with native code if `native`. `bus` has its direct map, its PowerPC's side and the host's clock by now. Also why there is
    /// no native code, if there is none. `jitter` is 0 for none.
    pub fn start(
        bus: &mut Bus,
        native: bool,
        jitter: u64,
    ) -> Result<(Self, Option<&'static str>), String> {
        let board = bus.0.rtgboard_base();
        let direct = bus.5.as_ref().ok_or("it needs the direct map")?;
        // All of this is leaked, as the rest of the PowerPC's storage is: one machine, one process.
        fn table<T: Copy>(value: T) -> &'static mut [T; PAGES] {
            let table = vec![value; PAGES].leak();
            table.try_into().expect("the same size")
        }
        let map = Map::new(table(Kind::Ask), table(std::ptr::null_mut()));
        // Two that do not delay the same things.
        let naps = [jitter, jitter.wrapping_mul(0x9E37_79B9_7F4A_7C15)];
        let [main, second] = naps.map(|jitter| &*Box::leak(Box::new(Nap::new(jitter))));
        main.mine();
        // SAFETY: `crate::ppc::load` has leaked the ROM and the shared area, and the rest is there until [`Beside`]'s `drop`.
        let beside =
            unsafe { ppc_beside::Shared::new(&mut bus.0, map, Box::leak(Box::default())) }?;
        let shared: &'static Shared = Box::leak(Box::new(Shared { main, beside }));
        // SAFETY: the thread is not there yet.
        unsafe { shared.set_map(direct, board) };
        let (main, end) = Box::leak(Box::new(Link::<Hosted>::new(main, second))).ends();
        let link = main.link();
        let side = bus.0.ppc().ok_or("there is no PowerPC")?;
        side.runs_by_itself(Box::leak(Box::new(main)));
        bus.8 = Some(shared);
        let (tell, told) = mpsc::channel();
        let run = move || {
            second.mine();
            let mut system = new_system();
            // Here, as macOS lets each thread say for itself whether it writes to code or runs it.
            let without = native.then(|| start_jit(&mut system).err()).flatten();
            let _ = tell.send(without);
            let mut runner = Runner::new(&shared.beside, end, system);
            let (system, instructions, in_and_out) = runner.run();
            report(system, instructions, in_and_out)
        };
        let thread = (std::thread::Builder::new().name("ppc".into()))
            .spawn(run)
            .map_err(|e| format!("no thread for it: {e}"))?;
        let beside = Beside {
            shared,
            link,
            thread: Some(thread),
            said: Said::default(),
            watch: Watch::default(),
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

    /// Looks for a PowerPC that sleeps though it was told something. The 68k's `pc` is for the report.
    pub fn watch(&mut self, console: &mut Console, pc: u32) {
        let state = self.link.state();
        if let Some(ppc) = self.watch.look(state, &self.shared.beside) {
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
    let Some(request) = other(bus).and_then(|other| other.asked()) else {
        return false;
    };
    let value = perform(request, &mut View(bus));
    if let Some(other) = other(bus) {
        other.answer(value);
    }
    true
}
