//! What the 68k's side of the machine and a PowerPC on a host processor of its own say to each other
//! (`docs/smp-plan.md` sections 5.5, 5.6 and 7.2). Where they take turns on one thread it is not used.
//!
//! The 68k's thread has the machine, [`crate::MachineBus`] and all. The PowerPC has the RAM and its own ROM, and asks for
//! the rest. So there are two ends, [`Main`] and [`Second`], and they are not alike: only the first may have the other stand still.
//!
//! All that both can change is in **one word**, so there is one order of events, and nobody finds two flags of which one
//! is old. A processor that waits counts as standing still, and leaves its wait in one step that fails while it is held. What a wait
//! looks at is in that word too, or is looked at after the wait: RAM is not touched by one that stands still, as its
//! pages may be on their way out.
//!
//! How to sleep and wake is the host's ([`Host`]), and so are the atomics, for a model checker to put in its own:
//! `machine-hosted`'s `tests/link_model.rs` goes through every order of events.

use core::sync::atomic::{fence, AtomicU32, Ordering};

/// The bits of the shared word. For whoever looks on; only this module changes them.
pub mod bits {
    /// The 68k has rung. Taken by the PowerPC.
    pub const TO_PPC: u32 = 1 << 0;
    /// The PowerPC has rung. A level: it stays until the 68k says that it has seen it.
    pub const TO_68K: u32 = 1 << 1;
    /// The PowerPC has a request in the slot.
    pub const ASKED: u32 = 1 << 2;
    /// The answer is in the slot.
    pub const ANSWERED: u32 = 1 << 3;
    /// The PowerPC stands still: it waits for something.
    pub const STILL: u32 = 1 << 4;
    /// It has to stand still, and may not leave a wait.
    pub const HOLD: u32 = 1 << 5;
    /// It waits for a word of the shared RAM to change, whose address is beside this.
    pub const WATCHING: u32 = 1 << 6;
    /// It has to start again.
    pub const RESET: u32 = 1 << 7;
    /// It has seen that, is as after a reset, and waits to be let go.
    pub const RESET_SEEN: u32 = 1 << 8;
    /// It cannot go on until it is reset.
    pub const ENDED: u32 = 1 << 9;
    /// It will never say anything again.
    pub const DEAD: u32 = 1 << 10;
    /// It has to go away.
    pub const SHUT: u32 = 1 << 11;
}
use bits::*;

/// An atomic `u32`.
pub trait Word {
    fn new(value: u32) -> Self;
    /// With acquire order.
    fn load(&self) -> u32;
    /// With release order.
    fn store(&self, value: u32);
    /// Puts `new` there if `old` is, in one step, with acquire and release order. Otherwise what is there, with acquire order.
    fn exchange(&self, old: u32, new: u32) -> Result<(), u32>;
}

impl Word for AtomicU32 {
    fn new(value: u32) -> Self {
        AtomicU32::new(value)
    }
    #[inline]
    fn load(&self) -> u32 {
        AtomicU32::load(self, Ordering::Acquire)
    }
    #[inline]
    fn store(&self, value: u32) {
        AtomicU32::store(self, value, Ordering::Release);
    }
    #[inline]
    fn exchange(&self, old: u32, new: u32) -> Result<(), u32> {
        self.compare_exchange(old, new, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
    }
}

/// How one processor sleeps and another wakes it.
pub trait Sleep {
    /// Until somebody calls [`Sleep::wake`], or has done so since the last sleep ended, which then sees all
    /// that was written before that call. It may also end for no reason. Whether it is `until` or later, in the host's time.
    fn sleep(&self, until: Option<u64>) -> bool;
    /// Called by the other processor. For the 68k's, which may be running, it is also the wish that it comes to a boundary soon.
    fn wake(&self);
}

/// What the link is made of.
pub trait Host {
    type Word: Word;
    type Sleep: Sleep;
    /// A barrier for every kind of access.
    fn fence() {
        fence(Ordering::SeqCst);
    }
}

/// An access that the PowerPC cannot do itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Request {
    pub address: u32,
    /// In bytes: 1, 2 or 4.
    pub size: u32,
    /// What to write, or `None` to read.
    pub write: Option<u32>,
}

const WRITE: u32 = 1 << 8;

/// Why the PowerPC has to leave what it does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leave {
    /// To [`Second::reset`] itself.
    Reset,
    /// For good.
    Shut,
}

/// How [`Second::watch`] ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Watched {
    /// The word is another.
    Changed,
    /// The 68k has rung, and the word was the same after that.
    Rung,
    /// The time is over.
    Late,
}

/// See the module's documentation.
pub struct Link<H: Host> {
    state: H::Word,
    watched: H::Word,
    /// Address, size and [`WRITE`], value. The PowerPC's until it sets `ASKED`, the 68k's until it sets `ANSWERED`.
    request: [H::Word; 3],
    main: H::Sleep,
    second: H::Sleep,
}

impl<H: Host> Link<H> {
    pub fn new(main: H::Sleep, second: H::Sleep) -> Self {
        Link {
            state: H::Word::new(0),
            watched: H::Word::new(0),
            request: [0; 3].map(H::Word::new),
            main,
            second,
        }
    }

    /// The two ends. There is one of each, which is why this needs the link for itself.
    pub fn ends(&mut self) -> (Main<'_, H>, Second<'_, H>) {
        let link = &*self;
        let second = Second {
            link,
            rings: Rings::Kept,
        };
        (Main { link, holds: 0 }, second)
    }

    /// The PowerPC has to go away, as when [`Main`] is dropped, for who runs its thread and is to wait for that to end.
    pub fn shut(&self) {
        self.tell_second(HOLD | ASKED | ANSWERED | RESET, SHUT);
    }

    /// What [`bits`] are set, for a report.
    pub fn state(&self) -> u32 {
        self.state.load()
    }

    /// Changes the word to what `f` makes of it, in one step. What it was before, or `Err` with what it is if `f` gives `None`.
    fn update(&self, f: impl Fn(u32) -> Option<u32>) -> Result<u32, u32> {
        let mut now = self.state.load();
        loop {
            let new = f(now).ok_or(now)?;
            match self.state.exchange(now, new) {
                Ok(()) => return Ok(now),
                Err(other) => now = other,
            }
        }
    }

    /// Clears and sets bits. What the word was before.
    fn change(&self, clear: u32, set: u32) -> u32 {
        let (Ok(old) | Err(old)) = self.update(|s| Some(s & !clear | set));
        old
    }

    /// The same, and wakes the PowerPC if it waits. If it does not, it will find the change when it begins to.
    fn tell_second(&self, clear: u32, set: u32) -> u32 {
        let old = self.change(clear, set);
        if old & STILL != 0 {
            self.second.wake();
        }
        old
    }
}

/// The end of the 68k's thread. When it is dropped the PowerPC has to go away, whatever it waits for, also if that is
/// because the 68k's thread panics. Whoever runs the PowerPC then waits for its thread to end.
pub struct Main<'l, H: Host> {
    link: &'l Link<H>,
    /// How many [`Main::hold`] are without their [`Main::go_on`].
    holds: u32,
}

impl<H: Host> Drop for Main<'_, H> {
    fn drop(&mut self) {
        self.link.shut();
    }
}

impl<'l, H: Host> Main<'l, H> {
    /// For [`Link::shut`] and [`Link::state`], once this end is the machine's.
    pub fn link(&self) -> &'l Link<H> {
        self.link
    }

    /// Interrupts the PowerPC.
    pub fn ring(&mut self) {
        H::fence();
        self.link.tell_second(0, TO_PPC);
        H::fence();
    }

    /// Whether the PowerPC's ring is there.
    pub fn rung(&self) -> bool {
        let rung = self.link.state.load() & TO_68K != 0;
        H::fence();
        rung
    }

    /// The 68k has seen the ring.
    pub fn ring_seen(&mut self) {
        self.link.change(TO_68K, 0);
    }

    /// The 68k has written `len` bytes at `address` in the shared RAM, which the PowerPC may wait for.
    pub fn wrote(&mut self, address: u32, len: u32) {
        // Either this sees that the PowerPC watches, or the PowerPC, which looks after it has said so, sees the write.
        H::fence();
        if self.link.state.load() & WATCHING == 0 {
            return;
        }
        let word = self.link.watched.load();
        if address & !3 <= word && word <= address + (len - 1) {
            self.link.second.wake();
        }
    }

    /// What the PowerPC asks for, if it does. It waits for [`Main::answer`].
    pub fn asked(&self) -> Option<Request> {
        if self.link.state.load() & ASKED == 0 {
            return None;
        }
        let [address, size, value] = &self.link.request;
        let (size, value) = (size.load(), value.load());
        Some(Request {
            address: address.load(),
            size: size & !WRITE,
            write: (size & WRITE != 0).then_some(value),
        })
    }

    /// What [`Main::asked`] gave is done, and this is what was read.
    pub fn answer(&mut self, value: u32) {
        self.link.request[2].store(value);
        self.link.tell_second(ASKED, ANSWERED);
    }

    /// Both, with `f` between them. Whether there was something.
    pub fn serve(&mut self, f: impl FnOnce(Request) -> u32) -> bool {
        let asked = self.asked();
        if let Some(request) = asked {
            self.answer(f(request));
        }
        asked.is_some()
    }

    fn wait(&mut self, until: Option<u64>, done: impl Fn(u32) -> bool) {
        let mut late = false;
        while !late && !done(self.link.state.load()) {
            late = self.link.main.sleep(until);
        }
    }

    /// Sleeps until `until`, or the PowerPC asks for something, or dies, or has rung, if `ring` is wanted. The 68k may have
    /// its interrupts off, and then a ring would end this at once each time.
    pub fn sleep(&mut self, until: Option<u64>, ring: bool) {
        let wanted = ASKED | DEAD | if ring { TO_68K } else { 0 };
        self.wait(until, |s| s & wanted != 0);
    }

    /// Returns when the PowerPC stands still, which it does until [`Main::go_on`]. It may have a request: that can wait, or be served meanwhile.
    /// Calls may be nested.
    pub fn hold(&mut self) {
        self.holds += 1;
        self.link.change(0, HOLD);
        self.wait(None, |s| s & (STILL | DEAD) != 0);
    }

    pub fn go_on(&mut self) {
        self.holds = self.holds.saturating_sub(1);
        if self.holds == 0 {
            self.link.tell_second(HOLD, 0);
        }
    }

    /// Returns when the PowerPC is as after a reset, and waits. A request that it had is forgotten, and so are all rings.
    pub fn reset(&mut self) {
        self.holds = 0;
        self.link
            .tell_second(HOLD | ASKED | ANSWERED | RESET_SEEN, RESET);
        self.wait(None, |s| s & (RESET_SEEN | DEAD) != 0);
        self.link.change(TO_PPC | TO_68K, 0);
    }

    /// The machine is as after a reset too, so the PowerPC may start.
    pub fn let_go(&mut self) {
        self.link.tell_second(RESET | RESET_SEEN, 0);
    }

    /// Whether the PowerPC is gone. It has not been told to, or this end would not be there.
    pub fn is_dead(&self) -> bool {
        self.link.state.load() & DEAD != 0
    }
}

/// [`Main`] of any [`Host`], for the machine, which does not know how its host sleeps. It says what each of these does.
pub trait Other {
    fn ring(&mut self);
    fn rung(&self) -> bool;
    fn ring_seen(&mut self);
    fn wrote(&mut self, address: u32, len: u32);
    fn asked(&self) -> Option<Request>;
    fn answer(&mut self, value: u32);
    fn sleep(&mut self, until: Option<u64>, ring: bool);
    fn hold(&mut self);
    fn go_on(&mut self);
    fn reset(&mut self);
    fn let_go(&mut self);
}

macro_rules! other {
    ($($name:ident(&$($m:ident)?$(, $arg:ident: $t:ty)*) $(-> $r:ty)?;)*) => {
        impl<H: Host> Other for Main<'_, H> {
            $(fn $name(&$($m)? self $(, $arg: $t)*) $(-> $r)? {
                Main::$name(self $(, $arg)*)
            })*
        }
    };
}
other! {
    ring(&mut);
    rung(&) -> bool;
    ring_seen(&mut);
    wrote(&mut, address: u32, len: u32);
    asked(&) -> Option<Request>;
    answer(&mut, value: u32);
    sleep(&mut, until: Option<u64>, ring: bool);
    hold(&mut);
    go_on(&mut);
    reset(&mut);
    let_go(&mut);
}

/// Whether the PowerPC takes the 68k's rings. Not while its kernel starts: a ring would get it out of that, for good. What starts it is a word of
/// the shared RAM, and the kernel itself looks at that too, before it waits and after each wait. So it may start whenever it does not wait for
/// such a word, and nobody else has to have seen why.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rings {
    Taken,
    /// The one that is there, as that was before the word changed.
    One,
    Kept,
}

/// The PowerPC's end. When it is dropped the other one knows, so a thread that panics does not leave the 68k's waiting.
pub struct Second<'l, H: Host> {
    link: &'l Link<H>,
    rings: Rings,
}

impl<H: Host> Drop for Second<'_, H> {
    fn drop(&mut self) {
        self.link.change(0, DEAD | STILL);
        self.link.main.wake();
    }
}

impl<H: Host> Second<'_, H> {
    /// Between two pieces of its work: stands still if it has to. Often called, so it is one load if there is nothing.
    #[inline]
    pub fn boundary(&mut self) -> Result<(), Leave> {
        if self.link.state.load() & (HOLD | RESET | SHUT) == 0 {
            return Ok(());
        }
        self.stand(None, 0, 0, |_| true).map(|_| ())
    }

    /// Sets `set` and stands still until `done`, or `until`. Clears both `set` and `clear` as it goes on, as a reset that began before this
    /// has cleared them too early. Whether `done` ended it.
    fn stand(
        &mut self,
        until: Option<u64>,
        set: u32,
        clear: u32,
        done: impl Fn(u32) -> bool,
    ) -> Result<bool, Leave> {
        let link = self.link;
        let old = link.change(0, set | STILL);
        if old & HOLD != 0 || set != 0 {
            link.main.wake();
        }
        let mut late = false;
        loop {
            // Held, it waits on, whatever it waited for has come or not.
            let left = link.update(|s| {
                let go = s & (RESET | SHUT) != 0 || s & HOLD == 0 && (late || done(s));
                go.then_some(s & !(set | clear | STILL))
            });
            match left {
                Ok(s) if s & SHUT != 0 => return Err(Leave::Shut),
                Ok(s) if s & RESET != 0 => return Err(Leave::Reset),
                Ok(s) => return Ok(done(s)),
                // The limit is over, or does not count: nothing but being let go ends this.
                Err(s) if s & HOLD != 0 => {
                    link.second.sleep(None);
                }
                Err(_) => late = link.second.sleep(until),
            }
        }
    }

    /// Interrupts the 68k.
    pub fn ring(&mut self) {
        H::fence();
        self.link.change(0, TO_68K);
        self.link.main.wake();
        H::fence();
    }

    /// Whether the 68k has rung since this was last asked. Not while the kernel may be starting, which is from the beginning, a reset or the end
    /// of a [`Second::watch`] until [`Second::started`]. It is kept until then.
    pub fn take_ring(&mut self) -> bool {
        if self.rings == Rings::Kept || self.link.state.load() & TO_PPC == 0 {
            return false;
        }
        if self.rings == Rings::One {
            self.rings = Rings::Kept;
        }
        self.link.change(TO_PPC, 0);
        H::fence();
        true
    }

    /// The kernel waits again, for anything, or has run for so long that this was no start.
    pub fn started(&mut self) {
        self.rings = Rings::Taken;
    }

    /// Waits for a ring, or until `until`. Whether there is a ring, which [`Second::take_ring`] then takes. This also ends a start.
    pub fn wait(&mut self, until: Option<u64>) -> Result<bool, Leave> {
        self.started();
        self.stand(until, 0, 0, |s| s & TO_PPC != 0)
    }

    /// Waits until the word at `address` in the shared RAM is another, which `changed` finds out, or for a ring. From
    /// then on rings wait, but for the one that has ended this.
    pub fn watch(
        &mut self,
        address: u32,
        until: Option<u64>,
        mut changed: impl FnMut() -> bool,
    ) -> Result<Watched, Leave> {
        let link = self.link;
        self.started();
        link.watched.store(address & !3);
        link.change(0, WATCHING);
        let mut ended = Ok(None);
        let result = loop {
            // The ring first: who rings has written before. And the word here, not in the wait: it may not touch RAM.
            let rung = link.state.load() & TO_PPC != 0;
            H::fence();
            self.rings = Rings::Kept;
            if changed() {
                break Ok(Watched::Changed);
            }
            match ended {
                Err(leave) => break Err(leave),
                _ if rung => {
                    self.rings = Rings::One;
                    break Ok(Watched::Rung);
                }
                Ok(Some(false)) => break Ok(Watched::Late),
                Ok(_) => {}
            }
            ended = self.doze(until).map(Some);
        };
        link.change(WATCHING, 0);
        result
    }

    /// Stands still for one sleep, or until `until`. `false`: it is that late.
    fn doze(&mut self, until: Option<u64>) -> Result<bool, Leave> {
        let link = self.link;
        if link.change(0, STILL) & HOLD != 0 {
            link.main.wake();
        }
        let late =
            link.state.load() & (TO_PPC | HOLD | RESET | SHUT) == 0 && link.second.sleep(until);
        self.stand(None, 0, 0, |_| true).map(|_| !late)
    }

    /// Has the 68k's side do an access, and waits for it. What was read.
    pub fn request(&mut self, request: Request) -> Result<u32, Leave> {
        let size = request.size | if request.write.is_some() { WRITE } else { 0 };
        let values = [request.address, size, request.write.unwrap_or(0)];
        for (word, value) in self.link.request.iter().zip(values) {
            word.store(value);
        }
        self.stand(None, ASKED, ANSWERED, |s| s & ANSWERED != 0)?;
        Ok(self.link.request[2].load())
    }

    /// The processor cannot go on. Returns when it has to do something after all.
    pub fn ended(&mut self) -> Leave {
        match self.stand(None, ENDED, ENDED, |_| false) {
            Err(leave) => leave,
            Ok(_) => Leave::Shut,
        }
    }

    /// After [`Leave::Reset`], when the processor is as after a reset: waits to be let go.
    pub fn reset(&mut self) -> Result<(), Leave> {
        let link = self.link;
        self.rings = Rings::Kept;
        loop {
            // It may be told again before it has gone on.
            let told = link.update(|s| (s & RESET != 0).then_some(s | RESET_SEEN | STILL));
            if told.is_ok() {
                link.main.wake();
            }
            let free =
                link.update(|s| (s & SHUT != 0 || s & (RESET | HOLD) == 0).then_some(s & !STILL));
            match free {
                Ok(s) if s & SHUT != 0 => return Err(Leave::Shut),
                Ok(_) => return Ok(()),
                Err(_) => {
                    link.second.sleep(None);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicBool;
    use std::thread;
    use std::time::Duration;

    /// Sleeps by yielding, which a model checker's scheduler likes too (Miri). Counts who wakes it.
    #[derive(Default)]
    struct Nap {
        woken: AtomicBool,
        wakes: AtomicU32,
    }

    impl Sleep for Nap {
        fn sleep(&self, until: Option<u64>) -> bool {
            while until.is_none() && !self.woken.swap(false, Ordering::AcqRel) {
                thread::yield_now();
            }
            until.is_some()
        }
        fn wake(&self) {
            self.wakes.fetch_add(1, Ordering::Relaxed);
            self.woken.store(true, Ordering::Release);
        }
    }

    struct Test;
    impl Host for Test {
        type Word = AtomicU32;
        type Sleep = Nap;
    }

    fn link() -> Link<Test> {
        Link::new(Nap::default(), Nap::default())
    }

    /// Any access that touches the word that is watched wakes the PowerPC, and no other does.
    #[test]
    fn only_a_write_to_the_word_that_is_watched_wakes_the_powerpc() {
        let mut link = link();
        let (mut main, second) = link.ends();
        Word::store(&second.link.watched, 0xFFEF_FF80);
        let wakes = || second.link.second.wakes.load(Ordering::Relaxed);
        main.wrote(0xFFEF_FF80, 4);
        assert_eq!(wakes(), 0, "nobody watches");
        second.link.change(0, WATCHING);
        for (address, len, hit) in [
            (0xFFEF_FF80, 4, true),
            (0xFFEF_FF83, 1, true),
            (0xFFEF_FF82, 2, true),
            (0xFFEF_FF7E, 4, true),
            (0xFFEF_FF7D, 4, true),
            (0xFFEF_FF7C, 4, false),
            (0xFFEF_FF7E, 2, false),
            (0xFFEF_FF84, 4, false),
            (0xFFFF_FFFC, 4, false),
        ] {
            let before = wakes();
            main.wrote(address, len);
            assert_eq!(wakes() != before, hit, "{address:#x}, {len}");
        }
    }

    /// While the kernel starts a ring is kept, and not lost.
    #[test]
    fn a_ring_waits_for_the_start() {
        let mut link = link();
        let (mut main, mut second) = link.ends();
        main.ring();
        assert!(!second.take_ring(), "before the first wait");
        let watched = second.watch(0, Some(0), || true);
        assert_eq!(watched, Ok(Watched::Changed));
        assert!(!second.take_ring() && !second.take_ring());
        assert_eq!(second.wait(Some(0)), Ok(true));
        assert!(second.take_ring() && !second.take_ring());
        assert_eq!(second.wait(Some(0)), Ok(false));
        assert_eq!(second.watch(0, Some(0), || false), Ok(Watched::Late));
        main.ring();
        assert!(!second.take_ring(), "it may have seen the word itself");
        assert_eq!(second.watch(0, Some(0), || false), Ok(Watched::Rung));
        assert!(second.take_ring());
        main.ring();
        assert!(!second.take_ring(), "the next one may be for the start");
        second.started();
        assert!(second.take_ring());
        drop(main);
        assert_eq!(second.wait(None), Err(Leave::Shut));
    }

    /// With a thread for each: all three kinds of request, standing still, a reset, and an end by dropping.
    #[test]
    fn two_threads() {
        let mut link = link();
        let (mut main, mut second) = link.ends();
        thread::scope(|scope| {
            let other = scope.spawn(move || {
                let mut n = 0;
                loop {
                    let request = Request {
                        address: 4 * n,
                        size: 1 << (n % 3),
                        write: (n % 2 == 0).then_some(!n),
                    };
                    match second.request(request) {
                        Ok(answer) => {
                            assert_eq!(answer, 5 * n);
                            n += 1;
                        }
                        Err(Leave::Shut) => return n,
                        Err(Leave::Reset) if second.reset().is_err() => return n,
                        Err(Leave::Reset) => n = 0,
                    }
                }
            });
            for round in 0..3 {
                for n in 0..10 {
                    if n == 5 {
                        main.hold();
                        thread::sleep(Duration::from_micros(10));
                        assert_ne!(main.link.state() & STILL, 0);
                        main.go_on();
                    }
                    main.sleep(None, false);
                    assert!(main.serve(|r| {
                        assert_eq!((r.address, r.size), (4 * n, 1 << (n % 3)));
                        assert_eq!(r.write, (n % 2 == 0).then_some(!n));
                        5 * n
                    }));
                }
                if round < 2 {
                    main.reset();
                    assert!(!main.rung() && !main.is_dead());
                    main.let_go();
                }
            }
            drop(main);
            assert!((9..=10).contains(&other.join().unwrap()));
        });
    }
}
