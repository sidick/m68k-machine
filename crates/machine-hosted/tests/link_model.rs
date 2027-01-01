//! Every order of events in what the two processors say to each other, `machine_core::link`, by loom
//! (`docs/smp-plan.md` section 7.2). It is the code that the machine runs, over loom's atomics.
//!
//! A sleep has no limit here unless a test gives it one, so a wake-up that is lost is a standstill, which loom reports.
//! [`Ram::page`] stands for the pages that the PowerPC uses without asking: touched by both at once is an error too. Each of the rules has a test
//! with a mistake put in, which has to be found, or the model would prove nothing.

use loom::cell::UnsafeCell;
use loom::sync::atomic::{fence, AtomicU32, Ordering::*};
use loom::sync::Notify;
use loom::thread;
use machine_core::link::{bits, Host, Leave, Link, Main, Request, Second, Sleep, Watched, Word};
use std::cell::Cell;

/// What is wrong on purpose.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Mistake {
    None,
    /// The shared word orders nothing else, and there are no barriers, either of which is enough.
    Relaxed,
    /// No barriers.
    NoFence,
    /// A wake-up before the other sleeps is lost.
    NoToken,
    /// These bits are not seen by who reads.
    Blind(u32),
}

// loom's threads are all on the one that the test has.
thread_local!(static MISTAKE: Cell<Mistake> = const { Cell::new(Mistake::None) });

fn hidden() -> u32 {
    match MISTAKE.get() {
        Mistake::Blind(bits) => bits,
        _ => 0,
    }
}

/// Something has been found, and loom takes the threads down. It allows no more of its atomics then.
fn over() -> bool {
    std::thread::panicking()
}

struct Atomic(AtomicU32);

impl Word for Atomic {
    fn new(value: u32) -> Self {
        Atomic(AtomicU32::new(value))
    }
    fn load(&self) -> u32 {
        if over() {
            return 0;
        }
        let order = if MISTAKE.get() == Mistake::Relaxed {
            Relaxed
        } else {
            Acquire
        };
        self.0.load(order) & !hidden()
    }
    fn store(&self, value: u32) {
        let order = if MISTAKE.get() == Mistake::Relaxed {
            Relaxed
        } else {
            Release
        };
        self.0.store(value, order);
    }
    fn exchange(&self, old: u32, new: u32) -> Result<(), u32> {
        if over() {
            return Ok(());
        }
        let (yes, no) = match MISTAKE.get() {
            Mistake::Relaxed => (Relaxed, Relaxed),
            _ => (AcqRel, Acquire),
        };
        let unseen = if hidden() == 0 {
            0
        } else {
            self.0.load(Acquire) & hidden()
        };
        match self.0.compare_exchange(old | unseen, new | unseen, yes, no) {
            Ok(_) => Ok(()),
            Err(now) => Err(now & !hidden()),
        }
    }
}

#[derive(Clone)]
struct Nap(loom::sync::Arc<Inner>);

struct Inner {
    wake: Notify,
    sleeps: AtomicU32,
    /// The time of every limit has come.
    late: AtomicU32,
}

impl Nap {
    fn new() -> Self {
        Nap(loom::sync::Arc::new(Inner {
            wake: Notify::new(),
            sleeps: AtomicU32::new(0),
            late: AtomicU32::new(0),
        }))
    }
    fn time_is_up(&self) {
        self.0.late.store(1, Release);
        self.0.wake.notify();
    }
}

impl Sleep for Nap {
    fn sleep(&self, until: Option<u64>) -> bool {
        let late = || until.is_some() && self.0.late.load(Acquire) != 0;
        if !late() {
            self.0.sleeps.store(1, SeqCst);
            self.0.wake.wait();
            self.0.sleeps.store(0, SeqCst);
        }
        late()
    }
    fn wake(&self) {
        if over() {
            return;
        }
        if MISTAKE.get() != Mistake::NoToken || self.0.sleeps.load(SeqCst) != 0 {
            self.0.wake.notify();
        }
    }
}

struct Loom;
impl Host for Loom {
    type Word = Atomic;
    type Sleep = Nap;
    fn fence() {
        if !matches!(MISTAKE.get(), Mistake::NoFence | Mistake::Relaxed) {
            fence(SeqCst);
        }
    }
}

/// What both can reach: two words of RAM, and a page.
struct Ram {
    words: [AtomicU32; 2],
    page: UnsafeCell<u32>,
}

// SAFETY: loom itself looks for accesses to `page` at the same time.
unsafe impl Sync for Ram {}

impl Ram {
    fn touch(&self) {
        // SAFETY: as above.
        self.page.with_mut(|p| unsafe { *p += 1 });
    }
}

/// Runs the two ends in every order, and a clock, if the sleeps have limits.
fn model(
    limits: bool,
    main: impl Fn(&mut Main<Loom>, &Ram) + Sync + Send + Copy + 'static,
    second: impl Fn(&mut Second<Loom>, &Ram) + Sync + Send + Copy + 'static,
) {
    let mut builder = loom::model::Builder::new();
    // How often a thread may be stopped where it could go on. With a clock there are three.
    let depth = if limits { 2 } else { 3 };
    builder.preemption_bound = Some(std::env::var("DEPTH").map_or(depth, |d| d.parse().unwrap()));
    builder.check(move || {
        let clock = Nap::new();
        let link = Link::<Loom>::new(Nap::new(), clock.clone());
        // Given back below.
        let link = Box::into_raw(Box::new(link));
        let ram: &'static Ram = Box::leak(Box::new(Ram {
            words: [AtomicU32::new(0), AtomicU32::new(0)],
            page: UnsafeCell::new(0),
        }));
        // SAFETY: it is there until both ends are gone.
        let (mut m, mut s) = unsafe { &mut *link }.ends();
        let other = thread::spawn(move || {
            second(&mut s, ram);
            drop(s);
        });
        let ticks = limits.then(|| thread::spawn(move || clock.time_is_up()));
        main(&mut m, ram);
        drop(m);
        other.join().unwrap();
        if let Some(ticks) = ticks {
            ticks.join().unwrap();
        }
        // SAFETY: both threads are over, and `m` is not used again. loom wants its `Arc`s back.
        drop(unsafe { Box::from_raw(link) });
    });
}

/// `f` has to fail with `mistake`, and not without.
fn finds(mistake: Mistake, f: fn()) {
    MISTAKE.set(mistake);
    let found = std::panic::catch_unwind(f).err();
    MISTAKE.set(Mistake::None);
    let why = found.unwrap_or_else(|| panic!("{mistake:?} went unseen"));
    let why = (why.downcast_ref::<String>().cloned())
        .or_else(|| why.downcast_ref::<&str>().map(|s| s.to_string()));
    let why = why.unwrap_or_default();
    eprintln!("FOUND {mistake:?}: {}", why.lines().next().unwrap_or("?"));
    // loom gives up on a loop that is too long, which says nothing.
    assert!(!why.contains("exceeded"), "{mistake:?}: {why}");
}

/// The numbers in it, and in the answers where a mistake hides a bit, are none of the bits that can be hidden.
fn read_at(address: u32) -> Request {
    Request {
        address,
        size: 1,
        write: None,
    }
}

/// What is written before a ring is there after it, both ways, and a second ring is not swallowed.
fn rings() {
    model(
        false,
        |m, ram| {
            ram.words[0].store(1, Relaxed);
            m.ring();
            m.sleep(None, true);
            assert!(m.rung());
            m.ring_seen();
            assert_eq!(ram.words[1].load(Relaxed), 1);
        },
        |s, ram| {
            while s.wait(None).expect("nobody is to leave yet") {
                if s.take_ring() {
                    break;
                }
            }
            assert_eq!(ram.words[0].load(Relaxed), 1);
            ram.words[1].store(1, Relaxed);
            s.ring();
        },
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "needs --release: loom's stacks are small")]
fn a_ring_brings_what_was_written_before() {
    rings();
    finds(Mistake::Relaxed, rings);
    finds(Mistake::NoToken, rings);
}

/// The 68k is in STOP, and then wants the machine for itself, while the PowerPC asks for something.
fn requests() {
    model(
        false,
        |m, ram| {
            m.hold();
            ram.touch();
            m.go_on();
            m.sleep(None, false);
            assert!(m.serve(|r| 2 * r.address));
        },
        |s, ram| {
            if s.boundary().is_err() {
                return;
            }
            ram.touch();
            // The end may come before it has seen the answer.
            let answer = s.request(read_at(0x1000));
            assert!(
                matches!(answer, Ok(0x2000) | Err(Leave::Shut)),
                "{answer:?}"
            );
            ram.touch();
        },
    );
}

/// The answer comes while the 68k has the machine, which ends the PowerPC's wait, but not its standing still.
fn answered_while_held() {
    model(
        false,
        |m, ram| {
            m.hold();
            let served = m.serve(|r| 2 * r.address);
            ram.touch();
            m.go_on();
            if !served {
                m.sleep(None, false);
                assert!(m.serve(|r| 2 * r.address));
            }
        },
        |s, ram| {
            if s.request(read_at(0x1000)).is_ok() {
                ram.touch();
            }
        },
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "needs --release: loom's stacks are small")]
fn a_request_is_answered_and_two_that_wait_do_not_wait_for_each_other() {
    requests();
    finds(Mistake::Blind(bits::ASKED), requests);
    finds(Mistake::Blind(bits::STILL), requests);
    finds(Mistake::NoToken, requests);
    answered_while_held();
    finds(Mistake::Blind(bits::HOLD), answered_while_held);
}

/// A wait that ends by itself does not end the standing still.
fn held_in_a_wait() {
    model(
        true,
        |m, ram| {
            m.hold();
            ram.touch();
            m.go_on();
            m.hold();
            ram.touch();
            m.go_on();
        },
        |s, ram| {
            ram.touch();
            if s.wait(Some(1)).is_ok() {
                ram.touch();
            }
        },
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "needs --release: loom's stacks are small")]
fn a_wait_that_is_over_goes_on_while_the_other_has_the_machine() {
    held_in_a_wait();
    finds(Mistake::Blind(bits::HOLD), held_in_a_wait);
}

/// The 68k writes the word that the PowerPC waits for, and rings at once. The kernel starts, and gets the ring when it is ready.
fn start() {
    model(
        false,
        |m, ram| {
            ram.words[0].store(1, Relaxed);
            m.wrote(0xFFEF_0102, 2);
            m.ring();
            m.sleep(None, true);
        },
        |s, ram| {
            let changed = || ram.words[0].load(Relaxed) != 0;
            assert_eq!(s.watch(0xFFEF_0100, None, changed), Ok(Watched::Changed));
            assert!(!s.take_ring(), "a ring in the middle of the start");
            assert_eq!(s.wait(None), Ok(true));
            assert!(s.take_ring());
            s.ring();
        },
    );
}

/// The same without a ring: only the write can wake it.
fn write_alone() {
    model(
        false,
        |m, ram| {
            ram.words[0].store(1, Relaxed);
            m.wrote(0xFFEF_0100, 4);
            m.sleep(None, true);
        },
        |s, ram| {
            let changed = || ram.words[0].load(Relaxed) != 0;
            assert_eq!(s.watch(0xFFEF_0100, None, changed), Ok(Watched::Changed));
            s.ring();
        },
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "needs --release: loom's stacks are small")]
fn the_kernel_starts_when_the_word_is_written_and_before_it_is_rung() {
    start();
    write_alone();
    finds(Mistake::NoFence, write_alone);
    finds(Mistake::NoToken, write_alone);
    finds(Mistake::Blind(bits::WATCHING), write_alone);
    // Who takes the ring without waiting for the start.
    finds(Mistake::None, || {
        model(
            false,
            |m, ram| {
                ram.words[0].store(1, Relaxed);
                m.wrote(0xFFEF_0100, 4);
                m.ring();
            },
            |s, ram| {
                let changed = || ram.words[0].load(Relaxed) != 0;
                if s.watch(0xFFEF_0100, None, changed) == Ok(Watched::Changed) {
                    s.started();
                    assert!(!s.take_ring());
                }
            },
        )
    });
}

/// The kernel as it is: it looks at the word itself, each time before it waits, and its waits have a limit. So nobody else may see that it starts.
/// `wrong`: who has the PowerPC run takes the next ring if the word had not changed when the wait was over.
fn starts_by_itself(wrong: bool) {
    model(
        true,
        |m, ram| {
            ram.words[0].store(1, Relaxed);
            m.wrote(0xFFEF_0100, 4);
            m.ring();
        },
        move |s, ram| {
            let changed = || ram.words[0].load(Relaxed) != 0;
            let mut waits = 0;
            while !changed() {
                waits += 1;
                // Enough of the limits that end by themselves.
                let until = (waits <= 2).then_some(1);
                match s.watch(0xFFEF_0100, until, changed) {
                    Ok(Watched::Changed) => {}
                    Ok(Watched::Late) if wrong => s.started(),
                    Ok(Watched::Late) => assert!(!s.take_ring(), "before the start"),
                    Ok(Watched::Rung) => panic!("rung before the word has changed"),
                    Err(_) => return,
                }
            }
            assert!(!s.take_ring(), "a ring in the middle of the start");
        },
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "needs --release: loom's stacks are small")]
fn no_ring_comes_into_a_start_that_only_the_kernel_has_seen() {
    starts_by_itself(false);
    finds(Mistake::None, || starts_by_itself(true));
}

/// It may be held while it watches, and the word is not looked at then.
fn held_while_it_watches() {
    model(
        true,
        |m, ram| {
            m.hold();
            ram.touch();
            m.go_on();
        },
        |s, ram| {
            let look = || {
                ram.touch();
                false
            };
            let ended = s.watch(0xFFEF_0100, Some(1), look);
            assert!(matches!(ended, Ok(Watched::Late) | Err(Leave::Shut)));
        },
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "needs --release: loom's stacks are small")]
fn a_word_that_is_watched_is_not_read_while_the_other_has_the_machine() {
    held_while_it_watches();
    finds(Mistake::Blind(bits::HOLD), held_while_it_watches);
}

/// The PowerPC as the machine will run it: what it does, until it is told to go.
fn until_shut(s: &mut Second<Loom>, ram: &Ram, work: impl Fn(&mut Second<Loom>) -> Leave) {
    while work(s) == Leave::Reset {
        // Its registers, as after a reset.
        ram.touch();
        if s.reset().is_err() {
            break;
        }
    }
}

fn reset(work: impl Fn(&mut Second<Loom>) -> Leave + Sync + Send + Copy + 'static) {
    model(
        false,
        |m, ram| {
            m.reset();
            ram.touch();
            assert!(!m.rung());
            m.let_go();
        },
        move |s, ram| until_shut(s, ram, work),
    );
}

fn reset_in_a_request() {
    reset(|s| s.request(read_at(0)).expect_err("nobody serves"));
}

#[test]
#[cfg_attr(debug_assertions, ignore = "needs --release: loom's stacks are small")]
fn a_reset_and_the_end_get_it_out_of_every_wait() {
    reset_in_a_request();
    reset(|s| loop {
        if let Err(leave) = s.wait(None) {
            return leave;
        }
    });
    reset(|s| {
        s.watch(0xFFEF_0100, None, || false)
            .expect_err("never written")
    });
    reset(|s| s.ended());
    reset(|s| {
        s.ring();
        loop {
            if let Err(leave) = s.boundary() {
                return leave;
            }
            thread::yield_now();
        }
    });
    finds(Mistake::Blind(bits::RESET), reset_in_a_request);
    finds(Mistake::Blind(bits::SHUT), reset_in_a_request);
    finds(Mistake::Blind(bits::RESET_SEEN), reset_in_a_request);
}

/// A reset in the middle of a request, and then another request: it gets its own answer, and nothing is left of the first.
#[test]
#[cfg_attr(debug_assertions, ignore = "needs --release: loom's stacks are small")]
fn a_request_from_before_a_reset_is_forgotten() {
    model(
        false,
        |m, _| {
            m.reset();
            m.let_go();
            m.sleep(None, false);
            assert!(m.serve(|r| r.address + 1));
            m.sleep(None, true);
            assert!(!m.serve(|_| 0), "asked only once");
        },
        |s, _| {
            let first = s.request(read_at(10));
            assert!(first.is_err() || first == Ok(11));
            if first != Err(Leave::Reset) || s.reset().is_err() {
                return;
            }
            let second = s.request(read_at(20));
            assert!(matches!(second, Ok(21) | Err(Leave::Shut)), "{second:?}");
            s.ring();
        },
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "needs --release: loom's stacks are small")]
fn two_resets_one_after_the_other() {
    model(
        false,
        |m, ram| {
            for _ in 0..2 {
                m.reset();
                ram.touch();
                m.let_go();
            }
            m.hold();
            ram.touch();
            m.go_on();
        },
        |s, ram| {
            until_shut(s, ram, |s| loop {
                if let Err(leave) = s.wait(None) {
                    return leave;
                }
            })
        },
    );
}

/// The PowerPC's thread is gone, at any moment of what the 68k does.
fn dies() {
    model(
        false,
        |m, _| {
            m.hold();
            m.go_on();
            m.sleep(None, false);
            assert!(m.is_dead());
            m.reset();
            m.let_go();
        },
        |_, _| {},
    );
}

#[test]
#[cfg_attr(debug_assertions, ignore = "needs --release: loom's stacks are small")]
fn nobody_waits_for_one_that_is_gone() {
    dies();
    finds(Mistake::Blind(bits::DEAD), dies);
}
