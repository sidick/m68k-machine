//! The PowerPC on the computer's second processor ([`crate::second`]), at the same time as the 68k: the 68k's side of it
//! (`docs/smp-plan.md` section 7.6). What the other processor does is `ppc-beside`'s, which `machine-hosted` has on a thread.

use core::mem::{size_of, MaybeUninit};
use core::ptr::{drop_in_place, null_mut};
use core::sync::atomic::AtomicU32;

use machine_core::link::{bits, Host, Link, Main, Other};
use machine_core::ram::PAGE_SIZE;
use machine_core::rtgboard::Marks;
use machine_core::MachineBus;
use ppc_beside::{perform, Kind, Map, Runner, Shared, Watch, PAGES, PAGE_BITS};

use crate::ppc::{Ppc, View};
use crate::second::{self, Nap, FIRST, SECOND};
use crate::Bus;

struct Board;
impl Host for Board {
    type Word = AtomicU32;
    type Sleep = &'static Nap;
}

/// What both processors have, a good half MB.
pub struct Storage {
    kinds: MaybeUninit<[Kind; PAGES]>,
    memory: MaybeUninit<[*mut u8; PAGES]>,
    marks: Marks,
    shared: MaybeUninit<Shared>,
    link: MaybeUninit<Link<Board>>,
    main: MaybeUninit<Main<'static, Board>>,
    runner: MaybeUninit<Runner<Board>>,
}

impl Storage {
    pub const BYTES: usize = size_of::<Storage>();

    /// In memory of at least [`Self::BYTES`], on a page's boundary.
    pub fn place(memory: &mut [u8]) -> Option<&mut Storage> {
        let at = memory.as_mut_ptr().cast::<Storage>();
        if memory.len() < Self::BYTES || !at.is_aligned() {
            return None;
        }
        // SAFETY: it has room there and is aligned, and the memory is lent for as long. Every part of it but the marks may be uninitialised.
        unsafe {
            (&raw mut (*at).marks).write(Marks::new());
            Some(&mut *at)
        }
    }
}

/// The 68k's side. The PowerPC ends with it, which has to be before the machine's memory goes.
pub struct Beside {
    shared: &'static Shared,
    link: &'static Link<Board>,
    watch: Watch,
    stuck: Option<u32>,
}

/// What the second processor does for the rest of its life.
unsafe extern "C" fn run(runner: *mut ()) {
    let runner = runner.cast::<Runner<Board>>();
    (*runner).run();
    // Says that it is gone.
    drop_in_place(runner);
}

impl Beside {
    /// Has `ppc`, which has not run yet, go on there. [`second::self_test`] has passed, and `bus` has its PowerPC's side and keeps real time
    /// ([`crate::paced::start`]).
    ///
    /// # Safety
    ///
    /// The machine's memory and the PowerPC's ROM are there until this is dropped.
    pub unsafe fn start(storage: &'static mut Storage, ppc: Ppc<'static>, bus: &mut Bus) -> Self {
        let Storage {
            kinds,
            memory,
            marks,
            shared,
            link,
            main,
            runner,
        } = storage;
        let map = Map::new(
            kinds.write([Kind::Ask; PAGES]),
            memory.write([null_mut(); PAGES]),
        );
        let made = Shared::new(&mut bus.0, map, marks);
        let shared: &'static Shared = shared.write(made.expect("a machine with a PowerPC"));
        follow(shared, &bus.0);
        let (first, other) = link.write(Link::new(&FIRST, &SECOND)).ends();
        let link = first.link();
        let side = bus.0.ppc().expect("a machine with a PowerPC");
        side.runs_by_itself(main.write(first));
        bus.2 = Some(shared);
        let runner: *mut Runner<Board> =
            runner.write(Runner::new(shared, other, ppc.into_system()));
        second::give(run, runner.cast());
        Beside {
            shared,
            link,
            watch: Watch::default(),
            stuck: None,
        }
    }

    /// Does what the PowerPC wants of the 68k's processor. Whether the 68k may have something to do by that.
    pub fn attend(&mut self, bus: &mut Bus) -> bool {
        second::check();
        let state = self.link.state();
        let asked = state & bits::ASKED != 0 && serve(bus);
        self.stuck = self.watch.look(state, self.shared).or(self.stuck);
        bus.0.look_for_ring() | asked
    }

    /// Where the PowerPC sleeps though the 68k has rung for it, which is a mistake of ours. Said once each time.
    pub fn stuck(&mut self) -> Option<u32> {
        self.stuck.take()
    }

    pub fn report(&self) -> ppc_beside::Report {
        self.shared.report()
    }
}

impl Drop for Beside {
    fn drop(&mut self) {
        self.link.shut();
        while self.link.state() & bits::DEAD == 0 && second::failed().is_none() {
            core::hint::spin_loop();
        }
    }
}

/// An access for the PowerPC, as the 68k would do it.
fn serve(bus: &mut Bus) -> bool {
    fn other<'b>(bus: &'b mut Bus) -> Option<&'b mut dyn Other> {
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

/// The PowerPC's map becomes the machine's. It stands still, or is not there yet.
unsafe fn follow(shared: &Shared, machine: &MachineBus) {
    let page = |n: usize| {
        let at = (n as u32) << PAGE_BITS;
        // All of it, in one piece here too: what the machine lends is whole pieces of RAM or ROM, and only its end may be missing.
        const LAST: usize = (1 << PAGE_BITS) - PAGE_SIZE;
        let lent = machine.lend_page(at).filter(|page| {
            machine.lend_page(at + LAST as u32).is_some_and(|last| {
                last.writable == page.writable
                    && last.memory.as_ptr() == page.memory.as_ptr().wrapping_add(LAST)
            })
        });
        match lent {
            Some(page) if page.writable => (Kind::Ram, page.memory.as_ptr()),
            Some(page) => (Kind::Rom, page.memory.as_ptr()),
            None => (Kind::Ask, null_mut()),
        }
    };
    shared.set_map(machine.map_generation(), machine.rtgboard_base(), page);
}

/// To be called after everything that may change the machine's map.
#[inline]
pub(crate) fn sync_map(shared: &Shared, machine: &mut MachineBus) {
    if shared.generation() != machine.map_generation() {
        hold(machine, true);
        // SAFETY: it stands still.
        unsafe { follow(shared, machine) };
        hold(machine, false);
    }
}

/// The PowerPC stands still from `true` until `false`.
#[cold]
pub(crate) fn hold(machine: &mut MachineBus, on: bool) {
    match (machine.ppc().and_then(|side| side.other()), on) {
        (Some(other), true) => other.hold(),
        (Some(other), false) => other.go_on(),
        (None, _) => {}
    }
}
