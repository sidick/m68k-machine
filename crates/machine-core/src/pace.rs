//! Real time: ADR 0006's wall-clock-paced model, for whoever runs a machine.
//!
//! Device time follows the host's clock, one event at a time, and the CPU
//! runs as fast as the host can between events. [`Pace`] says how long the CPU may
//! run and when events happen. It knows nothing of the CPU or of how a host
//! waits: `machine-hosted` and `board-cpu` each put a run loop around it.
//!
//! It belongs in the run loop's bus, because a guest that looks at the beam or a
//! timer, or starts one, has to find the time it is and not the time it was
//! when the CPU was last let go. So accesses that [`tells_time`] picks out go
//! through [`Pace::read`] and [`Pace::write`].

use crate::{MachineBus, CIA_BASE, CUSTOM_END};

/// The rate of the clocks [`MachineBus::tick`] counts.
const GUEST_HZ: u64 = crate::timer::HZ;

/// The CPU runs this long at most before the host's clock and the interrupt
/// level are looked at again. A raster line is 64 µs.
const LONGEST_CHUNK_US: u64 = 50;
/// The CPU gets this many instructions after an event before the next, however
/// late that is: so the guest sees every raster line, and gets on with its work
/// on a host that cannot keep up. Far less than a microsecond on a fast one.
const SHARE: u32 = 100;
/// And this many if the event left an interrupt pending, so that interrupt
/// handlers do not take all the time there is.
const INTERRUPTED_SHARE: u32 = 1000;
/// Bounds for one chunk, in the core's units, should the measured rate be off.
const SMALLEST_BUDGET: u64 = 64;
const LARGEST_BUDGET: u64 = 100_000;

/// A host is slow, and not just late, once more events than this in a row have been
/// overdue: 6 ms of raster lines. Until then a timer that is started should lose no
/// more than the host is late by.
const LATE_EVENTS: u32 = 100;

/// The most units of budget that one instruction is taken to cost.
const LARGEST_PRICE: u32 = 64;

/// How far device time may fall behind, in guest clocks: 100 ms. More than
/// that is dropped, as a burst of old interrupts helps nobody.
const LARGEST_BACKLOG: u64 = GUEST_HZ / 10;

/// Whether the guest can tell the time from what is at `address`, or set a timer
/// there: the CIAs and the custom chips, whose places the Amiga fixes, and
/// what is between them. Not [`crate::timer`], which asks the host's clock itself: its place is
/// AUTOCONFIG's to choose, and one more comparison here is a quarter off the speed of `CopyMem`.
#[inline(always)]
pub fn tells_time(address: u32) -> bool {
    (CIA_BASE..CUSTOM_END).contains(&address)
}

/// Keeps a machine's device time and the host's clock together.
pub struct Pace {
    now: fn() -> u64,
    hz: u64,
    /// When the host's clock was last read, and the part of a guest clock left
    /// over from converting it, in 1/`hz`.
    seen: u64,
    left_over: u64,
    /// Guest clocks that have gone by and that the devices have yet to see.
    owed: u64,
    /// The part of `owed` that has gone by since the devices last moved.
    recent: u64,
    /// How many events in a row have left another one overdue.
    overdue: u32,
    /// How much of what is left of a line the last look could take while behind:
    /// the root of the share, in 1/2^32.
    reach: u32,
    /// The guest has brought the next event forward.
    sooner: bool,
    /// When the CPU was let go, and for how much.
    started: u64,
    budget: u64,
    /// Measured speed of the CPU: units of budget per 2^16 ticks.
    rate: u64,
    /// Instructions the CPU still has to get before the next event.
    share: u32,
    /// Units of budget that an instruction took in the last run. It is 1 for an interpreter that counts instructions,
    /// but not for cycles, or with a JIT, where the interpreter's count for several.
    price: u32,
    largest_budget: u64,
}

impl Pace {
    /// Start with device time and the host's clock level. `now` reads a
    /// free-running counter that never goes back, and `hz` is its rate.
    pub fn new(now: fn() -> u64, hz: u64) -> Self {
        let hz = hz.max(1);
        let seen = now();
        Pace {
            now,
            hz,
            seen,
            left_over: 0,
            owed: 0,
            recent: 0,
            overdue: 0,
            reach: 0,
            sooner: false,
            started: seen,
            budget: 0,
            // One unit per microsecond: too slow a guess only makes the
            // first chunk short.
            rate: (1_000_000 << 16) / hz,
            share: 0,
            price: 1,
            largest_budget: LARGEST_BUDGET,
        }
    }

    /// For tests: to a simulated clock the CPU is infinitely fast, so chunks have to
    /// be kept short some other way.
    pub fn limit_budget(&mut self, largest: u32) {
        self.largest_budget = u64::from(largest).max(SMALLEST_BUDGET);
    }

    fn look(&mut self) -> u64 {
        let now = (self.now)();
        // A second is far beyond the backlog, and cannot overflow.
        let gone = now.saturating_sub(self.seen).min(self.hz);
        let exact = gone * GUEST_HZ + self.left_over;
        self.seen = now;
        self.left_over = exact % self.hz;
        self.owed = (self.owed + exact / self.hz).min(LARGEST_BACKLOG);
        self.recent = (self.recent + exact / self.hz).min(LARGEST_BACKLOG);
        now
    }

    fn pay(&mut self, bus: &mut MachineBus, clocks: u64) {
        self.owed -= clocks;
        self.recent = 0;
        // Never more than the distance to the next event, which is a u32.
        bus.tick(clocks as u32);
    }

    /// Before the guest reads where [`tells_time`]: take the devices to the
    /// present, but not to their next event. That is for the run loop to let
    /// happen, between instructions.
    ///
    /// If that event is overdue, the present is out of reach, and this goes as near
    /// to it as it can. But when every event is overdue, that would show the guest
    /// the last clock before one every time, and a wait for any other part of a
    /// raster line would never end. So after [`LATE_EVENTS`] of them, time goes by from the last
    /// event as it does for the host, and no look takes more than a share of what is
    /// left of the line. The shares are of all sizes, so each part of the line is
    /// seen sooner or later, however slow the host is and whatever else the guest's
    /// loop looks at. [`Self::event`] catches up.
    // Out of line: nearly every access is to memory, and pays for what is
    // inlined around it.
    #[cold]
    #[inline(never)]
    pub fn read(&mut self, bus: &mut MachineBus) {
        self.look();
        let short_of_event = u64::from(bus.next_event_deadline_clocks()) - 1;
        let clocks = if self.owed <= short_of_event {
            self.overdue = 0;
            self.owed
        } else if self.overdue > LATE_EVENTS {
            // Pseudo-random, so that no loop keeps in step with it. Squared, as a
            // loop with several looks needs all of them short to see the start.
            self.reach = self
                .reach
                .wrapping_mul(1_664_525)
                .wrapping_add(1_013_904_223);
            let share = (u64::from(self.reach) * u64::from(self.reach)) >> 32;
            self.recent.min((short_of_event * share) >> 32)
        } else {
            short_of_event
        };
        self.pay(bus, clocks);
    }

    /// Do the guest's write where [`tells_time`].
    #[cold]
    #[inline(never)]
    pub fn write<'a>(&mut self, bus: &mut MachineBus<'a>, write: impl FnOnce(&mut MachineBus<'a>)) {
        self.read(bus);
        let before = bus.next_event_deadline_clocks();
        write(bus);
        self.sooner |= bus.next_event_deadline_clocks() < before;
    }

    /// Whether the next event has become sooner since this was last asked. The CPU
    /// has to stop for a moment then, as for [`MachineBus::take_boundary_request`].
    #[inline(always)]
    pub fn take_boundary_request(&mut self) -> bool {
        core::mem::take(&mut self.sooner)
    }

    /// The CPU is about to run: for how much? In whatever unit [`Self::ran`] is told of,
    /// be it instructions or cycles.
    pub fn budget(&mut self, bus: &MachineBus) -> u32 {
        self.started = self.look();
        let until = (self.due(bus) - self.seen).min(self.hz * LONGEST_CHUNK_US / 1_000_000);
        self.budget = (until.saturating_mul(self.rate) >> 16)
            .max(u64::from(self.share) * u64::from(self.price))
            .clamp(SMALLEST_BUDGET, self.largest_budget);
        self.budget as u32
    }

    /// The CPU has run, and is not in STOP. Lets the next event happen if it is
    /// due.
    pub fn ran(&mut self, bus: &mut MachineBus, instructions: u32, units: u32) {
        let took = self.look() - self.started;
        // A chunk cut short says little about the speed.
        if u64::from(units) >= self.budget / 2 && took > 0 {
            self.rate = ((u64::from(units) << 16) / took).max(1);
        }
        self.share = self.share.saturating_sub(instructions.max(1));
        self.price = units.div_ceil(instructions.max(1)).clamp(1, LARGEST_PRICE);
        // Never more than one event, so that the guest gets to see each.
        if self.share == 0 {
            self.event(bus);
        }
    }

    /// The CPU is in STOP: when is the next event, by the host's clock? `None` if it
    /// is due already. The host may wait until then, or for less.
    pub fn wait_until(&mut self, bus: &MachineBus) -> Option<u64> {
        let now = self.look();
        Some(self.due(bus)).filter(|due| *due > now)
    }

    /// The host has waited, for however long. Lets the events happen that are due, up
    /// to one that leaves an interrupt pending: in STOP the guest sees nothing
    /// of the others.
    pub fn waited(&mut self, bus: &mut MachineBus) {
        self.look();
        self.share = 0;
        while self.event(bus) && bus.pending_irq_level() == 0 {}
    }

    /// When the next event is due, by the host's clock as last read.
    fn due(&self, bus: &MachineBus) -> u64 {
        let clocks = u64::from(bus.next_event_deadline_clocks()).saturating_sub(self.owed);
        let exact = (clocks * self.hz).saturating_sub(self.left_over);
        self.seen + exact.div_ceil(GUEST_HZ)
    }

    /// Let the next event happen, if it is due.
    fn event(&mut self, bus: &mut MachineBus) -> bool {
        let clocks = u64::from(bus.next_event_deadline_clocks());
        if self.owed < clocks {
            return false;
        }
        self.pay(bus, clocks);
        self.overdue = if self.owed < u64::from(bus.next_event_deadline_clocks()) {
            0
        } else {
            self.overdue.saturating_add(1)
        };
        self.share = if bus.pending_irq_level() != 0 {
            INTERRUPTED_SHARE
        } else {
            SHARE
        };
        true
    }
}
