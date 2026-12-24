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

use machine_core::{cia::E_CLOCK_HZ, CPU_CLOCKS_PER_ECLOCK};

use crate::{Bus, Cpu, Exit};

/// The board's clock.
pub trait Host {
    /// A free-running counter that never goes back.
    fn now(&mut self) -> u64;
    /// Its rate.
    fn hz(&self) -> u64;
    /// Wait until `now` is `deadline`, or something happens that the guest may
    /// have to be interrupted for. Returning early is always allowed.
    fn wait_until(&mut self, deadline: u64);
}

/// The rate of the clocks [`machine_core::MachineBus::tick`] counts.
const GUEST_HZ: u64 = E_CLOCK_HZ as u64 * CPU_CLOCKS_PER_ECLOCK as u64;

/// The CPU runs this long at most before the host's clock and the interrupt
/// level are looked at again. A raster line is 64 µs.
const LONGEST_CHUNK_US: u64 = 50;
/// And this long at least, however late the next event is. So a host that
/// cannot keep up still runs the guest between interrupts.
const SHORTEST_CHUNK_US: u64 = 25;
/// Bounds for one chunk, in the core's units, should the measured rate be off.
const SMALLEST_BUDGET: u64 = 64;
const LARGEST_BUDGET: u64 = 100_000;

/// How far device time may fall behind. More than that is dropped: a burst
/// of old interrupts helps nobody.
const LONGEST_BACKLOG_MS: u64 = 100;

/// Keeps a machine's device time and the host's clock together.
pub struct Pace {
    hz: u64,
    /// The host time that device time has reached, and what is left over of
    /// the last conversion, in units of 1/`GUEST_HZ` ticks.
    reached: u64,
    left_over: u64,
    /// Measured speed of the CPU: units of budget per 2^16 ticks.
    rate: u64,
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
    pub fn new(host: &mut impl Host) -> Self {
        let hz = host.hz().max(1);
        Pace {
            hz,
            reached: host.now(),
            left_over: 0,
            // One unit per microsecond: too slow a guess only makes the
            // first chunk short.
            rate: (1_000_000 << 16) / hz,
            largest_budget: LARGEST_BUDGET,
        }
    }

    fn ticks(&self, us: u64) -> u64 {
        self.hz * us / 1_000_000
    }

    /// Host time of the next device event, with its left-over.
    fn next_event(&self, clocks: u32) -> (u64, u64) {
        let exact = u64::from(clocks) * self.hz + self.left_over;
        (self.reached + exact / GUEST_HZ, exact % GUEST_HZ)
    }

    /// Run the CPU for a moment, then let the next device event happen if it
    /// is due.
    ///
    /// On [`Exit::Stopped`] the caller either gives up, if nothing can wake the
    /// CPU, or calls [`Self::wait`]. A trap has to be passed to `Cpu::take`.
    pub fn step(&mut self, cpu: &mut Cpu, bus: &mut Bus, host: &mut impl Host) -> Step {
        let start = host.now();
        let (due, _) = self.next_event(bus.0.next_event_deadline_clocks());
        let time = due.saturating_sub(start).clamp(
            self.ticks(SHORTEST_CHUNK_US),
            self.ticks(LONGEST_CHUNK_US).max(1),
        );
        let budget =
            (time.saturating_mul(self.rate) >> 16).clamp(SMALLEST_BUDGET, self.largest_budget);

        cpu.set_irq(bus.0.pending_irq_level());
        let ran = cpu.run_free(bus, budget as u32);
        let now = host.now();
        // A chunk cut short says little about the speed.
        if u64::from(ran.units) >= budget / 2 && now > start {
            self.rate = ((u64::from(ran.units) << 16) / (now - start)).max(1);
        }
        // In STOP that is `wait`'s to do: it would otherwise wait for the event
        // after the one that wakes the CPU.
        if !matches!(ran.exit, Exit::Stopped) {
            self.advance(bus, now);
        }
        Step {
            instructions: ran.instructions,
            exit: ran.exit,
        }
    }

    /// The CPU is in STOP: wait for the next device event and let it happen, or
    /// return sooner if the host has something to look at.
    pub fn wait(&mut self, bus: &mut Bus, host: &mut impl Host) {
        let (due, _) = self.next_event(bus.0.next_event_deadline_clocks());
        if host.now() < due {
            host.wait_until(due);
        }
        let now = host.now();
        self.advance(bus, now);
    }

    /// Let one device event happen if it is due. Never more, so that the
    /// guest gets to see each.
    fn advance(&mut self, bus: &mut Bus, now: u64) {
        let clocks = bus.0.next_event_deadline_clocks();
        let (due, left_over) = self.next_event(clocks);
        if now < due {
            return;
        }
        bus.0.tick(clocks);
        self.left_over = left_over;
        self.reached = due.max(now.saturating_sub(self.ticks(LONGEST_BACKLOG_MS * 1000)));
    }
}
