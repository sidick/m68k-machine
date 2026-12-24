//! A machine that keeps real time: ADR 0006's wall-clock-paced model for the
//! boards, as `machine-hosted --cpu-speed max` has it.
//!
//! Device time follows the host's clock, one event at a time, and the CPU
//! runs as fast as the host can between events. In STOP the host waits for
//! the next event instead.
//!
//! What a board has to supply is [`Host`]: a counter, and a way to wait. A
//! wait may end early for any reason, so a board that takes interrupts can wake
//! the machine from its handler, and one that takes none can poll. Neither
//! this module nor a board's run loop has to know which, or on which
//! architecture it is.

use machine_core::{cia::E_CLOCK_HZ, MachineBus, CPU_CLOCKS_PER_ECLOCK};

use crate::{Bus, Cpu, Exit};

/// The board's clock.
pub trait Host {
    /// A free-running counter that never goes back.
    fn now() -> u64;
    /// Its rate.
    fn hz(&self) -> u64;
    /// Wait until `now` is `deadline`, or something happens that the guest may
    /// have to be interrupted for. Returning early is always allowed.
    fn wait_until(&mut self, deadline: u64);
}

/// The rate of the clocks [`MachineBus::tick`] counts.
const GUEST_HZ: u64 = E_CLOCK_HZ as u64 * CPU_CLOCKS_PER_ECLOCK as u64;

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

/// How far device time may fall behind, in guest clocks: 100 ms. More than
/// that is dropped, as a burst of old interrupts helps nobody.
const LARGEST_BACKLOG: u64 = GUEST_HZ / 10;

/// Device time against the host's clock. It is part of the [`Bus`], so that a
/// guest looking at the beam or a timer, or starting one, finds the time it is
/// and not the time it was when the CPU was last let go.
pub(crate) struct Time {
    now: fn() -> u64,
    hz: u64,
    /// When the host's clock was last read, and the part of a guest clock left
    /// over from converting it, in 1/`hz`.
    seen: u64,
    left_over: u64,
    /// Guest clocks that have gone by and that the devices have yet to see.
    owed: u64,
    /// The guest has brought the next event forward.
    pub(crate) sooner: bool,
}

impl Time {
    fn read(&mut self) -> u64 {
        let now = (self.now)();
        // A second is far beyond the backlog, and cannot overflow.
        let gone = now.saturating_sub(self.seen).min(self.hz);
        let exact = gone * GUEST_HZ + self.left_over;
        self.seen = now;
        self.left_over = exact % self.hz;
        self.owed = (self.owed + exact / self.hz).min(LARGEST_BACKLOG);
        now
    }

    fn pay(&mut self, bus: &mut MachineBus, clocks: u64) {
        self.owed -= clocks;
        // Never more than the distance to the next event, which is a u32.
        bus.tick(clocks as u32);
    }

    /// Take the devices to the present, but not to their next event: that is
    /// for [`Pace`] to let happen, between instructions.
    pub(crate) fn catch_up(&mut self, bus: &mut MachineBus) {
        self.read();
        let short_of_event = u64::from(bus.next_event_deadline_clocks()) - 1;
        self.pay(bus, self.owed.min(short_of_event));
    }

    /// When the next event is due, by the host's clock as last read.
    fn due(&self, bus: &MachineBus) -> u64 {
        let clocks = u64::from(bus.next_event_deadline_clocks()).saturating_sub(self.owed);
        let exact = (clocks * self.hz).saturating_sub(self.left_over);
        self.seen + exact.div_ceil(GUEST_HZ)
    }
}

/// Keeps a machine's device time and the host's clock together.
pub struct Pace {
    /// Measured speed of the CPU: units of budget per 2^16 ticks.
    rate: u64,
    /// Instructions the CPU still has to get before the next event.
    share: u32,
    /// Tests lower this: to a simulated clock the CPU is infinitely fast.
    pub(crate) largest_budget: u64,
}

/// What [`Pace::step`] did.
pub struct Step {
    /// Instructions retired.
    pub instructions: u32,
    pub exit: Exit,
}

impl Pace {
    /// Start with device time and the host's clock level.
    pub fn new<H: Host>(host: &H, bus: &mut Bus) -> Self {
        let hz = host.hz().max(1);
        bus.1 = Some(Time {
            now: H::now,
            hz,
            seen: H::now(),
            left_over: 0,
            owed: 0,
            sooner: false,
        });
        Pace {
            // One unit per microsecond: too slow a guess only makes the
            // first chunk short.
            rate: (1_000_000 << 16) / hz,
            share: 0,
            largest_budget: LARGEST_BUDGET,
        }
    }

    /// Run the CPU for a moment, then let the next device event happen if it
    /// is due.
    ///
    /// On [`Exit::Stopped`] the caller either gives up, if nothing can wake the
    /// CPU, or calls [`Self::wait`]. A trap has to be passed to `Cpu::take`.
    pub fn step(&mut self, cpu: &mut Cpu, bus: &mut Bus) -> Step {
        let Bus(machine, Some(time)) = bus else {
            unreachable!("`new` gave the bus its clock")
        };
        let start = time.read();
        let longest = time.hz * LONGEST_CHUNK_US / 1_000_000;
        let until = (time.due(machine) - time.seen).min(longest);
        let budget = (until.saturating_mul(self.rate) >> 16)
            .max(u64::from(self.share))
            .clamp(SMALLEST_BUDGET, self.largest_budget);

        cpu.set_irq(machine.pending_irq_level());
        let ran = cpu.run_free(bus, budget as u32);
        let Bus(machine, Some(time)) = bus else {
            unreachable!("`new` gave the bus its clock")
        };
        let took = time.read() - start;
        // A chunk cut short says little about the speed.
        if u64::from(ran.units) >= budget / 2 && took > 0 {
            self.rate = ((u64::from(ran.units) << 16) / took).max(1);
        }
        if let Exit::Stopped = ran.exit {
            // Events are `wait`'s to handle now: it would otherwise wait for
            // the one after the one that wakes the CPU.
            self.share = 0;
        } else {
            self.share = self.share.saturating_sub(ran.instructions.max(1));
            self.advance(machine, time);
        }
        Step {
            instructions: ran.instructions,
            exit: ran.exit,
        }
    }

    /// The CPU is in STOP: wait for the next device event and let it happen, or
    /// return sooner if the host has something to look at.
    pub fn wait(&mut self, bus: &mut Bus, host: &mut impl Host) {
        let Bus(machine, Some(time)) = bus else {
            unreachable!("`new` gave the bus its clock")
        };
        let now = time.read();
        let due = time.due(machine);
        if now < due {
            host.wait_until(due);
            time.read();
        }
        self.advance(machine, time);
    }

    /// Let the next event happen if it is due and the CPU has had its share since
    /// the last. Never more than one, so that the guest gets to see each.
    fn advance(&mut self, bus: &mut MachineBus, time: &mut Time) {
        let event = u64::from(bus.next_event_deadline_clocks());
        if self.share > 0 || time.owed < event {
            return;
        }
        time.pay(bus, event);
        self.share = if bus.pending_irq_level() != 0 {
            INTERRUPTED_SHARE
        } else {
            SHARE
        };
    }
}
