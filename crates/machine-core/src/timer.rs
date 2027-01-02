//! `timer` -- a clock for drivers' delays and timeouts, on the system board (`docs/timer.md`).
//!
//! It has the registers of a PC's HPET as far as a reader of the time needs them, because that is
//! what the drivers of the Emu68 family look for in the device tree. It counts the clocks that
//! [`crate::MachineBus::tick`] is given, and so is the same in every run. Where device time follows
//! the host's clock, this reads that clock itself, at the same rate: a wait for hardware is then
//! as long as it should be, also while the devices catch up. It has no interrupt: `timer.device` is
//! there for that.

use crate::cia::E_CLOCK_HZ;
use crate::CPU_CLOCKS_PER_ECLOCK;

/// How often it counts.
pub const HZ: u64 = E_CLOCK_HZ as u64 * CPU_CLOCKS_PER_ECLOCK as u64;
/// How long a count is, in femtoseconds. The HPET's specification allows at most 100 ns.
pub const PERIOD_FS: u32 = ((1_000_000_000_000_000 + HZ / 2) / HZ) as u32;

pub mod reg {
    /// Revision 1, one comparator, and a counter of 64 bits.
    pub const CAPABILITIES: u32 = 0x00;
    pub const PERIOD: u32 = 0x04;
    /// Bit 0: it runs, always.
    pub const CONFIGURATION: u32 = 0x10;
    pub const COUNT_LOW: u32 = 0xF0;
    pub const COUNT_HIGH: u32 = 0xF4;
}

const REVISION: u32 = 1;
const COUNTER_IS_64_BIT: u32 = 1 << 13;
const RUNS: u32 = 1;

/// What the machine has beside the count itself.
#[derive(Default)]
pub struct Timer {
    /// A longword of the count as of the read of its first byte, so that the four belong together.
    read: [u8; 4],
    host: Option<HostClock>,
}

/// The host's clock: when it was `start`, the count was `count`.
#[derive(Clone, Copy)]
pub struct HostClock {
    now: fn() -> u64,
    hz: u64,
    start: u64,
    count: u64,
}

impl HostClock {
    /// What the host's clock says.
    pub fn now(&self) -> u64 {
        (self.now)()
    }

    /// So many nanoseconds of it.
    pub fn counts(&self, nanos: u64) -> u64 {
        const SECOND: u64 = 1_000_000_000;
        nanos / SECOND * self.hz + nanos % SECOND * self.hz / SECOND
    }

    /// As [`Timer::count`].
    pub fn count(&self) -> u64 {
        let gone = (self.now)().saturating_sub(self.start);
        // In two parts, as the product of all of it would overflow within minutes.
        self.count + gone / self.hz * HZ + gone % self.hz * HZ / self.hz
    }

    /// What the host's clock says when the count gets to `count`, or a little later.
    pub fn when(&self, count: u64) -> u64 {
        let wait = count.saturating_sub(self.count);
        let whole = (wait / HZ).saturating_mul(self.hz);
        let part = (wait % HZ * self.hz).div_ceil(HZ);
        self.start.saturating_add(whole).saturating_add(part)
    }
}

impl Timer {
    /// `now` reads a counter that never goes back, and `hz` is its rate, as for
    /// [`crate::pace::Pace::new`]. The count goes on from `count`.
    pub fn by_host(&mut self, now: fn() -> u64, hz: u64, count: u64) {
        self.host = Some(HostClock {
            now,
            hz: hz.max(1),
            start: now(),
            count,
        });
    }

    pub fn host_clock(&self) -> Option<HostClock> {
        self.host
    }

    /// The count, which is `clocks` if it is not the host's.
    pub fn count(&self, clocks: u64) -> u64 {
        self.host.as_ref().map_or(clocks, HostClock::count)
    }

    /// All registers are little-endian, as on a PC. `clocks` is the count if it is not the host's.
    pub fn read(&mut self, offset: u32, clocks: u64) -> u8 {
        let lane = (offset & 3) as usize;
        let now = match (&self.host, lane) {
            (Some(host), 0) => host.count(),
            _ => clocks,
        };
        let count = match offset & !3 {
            reg::CAPABILITIES => return (REVISION | COUNTER_IS_64_BIT).to_le_bytes()[lane],
            reg::PERIOD => return PERIOD_FS.to_le_bytes()[lane],
            reg::CONFIGURATION => return RUNS.to_le_bytes()[lane],
            reg::COUNT_LOW => now as u32,
            reg::COUNT_HIGH => (now >> 32) as u32,
            _ => return 0,
        };
        if lane == 0 {
            self.read = count.to_le_bytes();
        }
        self.read[lane]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long(t: &mut Timer, offset: u32, mut now: impl FnMut() -> u64) -> u32 {
        u32::from_le_bytes([0, 1, 2, 3].map(|i| t.read(offset + i, now())))
    }

    #[test]
    fn it_is_what_a_reader_of_an_hpet_accepts() {
        let mut t = Timer::default();
        assert_ne!(long(&mut t, reg::CAPABILITIES, || 0) & 1 << 13, 0);
        assert_eq!(long(&mut t, reg::CONFIGURATION, || 0), 1);
        let period = long(&mut t, reg::PERIOD, || 0);
        assert!((1..=100_000_000).contains(&period));
        // A second of counts is a second, to a part in a million.
        let second = u128::from(period) * u128::from(HZ);
        assert!(second.abs_diff(1_000_000_000_000_000) < 1_000_000_000);
    }

    #[test]
    fn by_the_hosts_clock_it_goes_on_and_keeps_its_rate() {
        use core::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static NOW: AtomicU64 = AtomicU64::new(0);
        const FAST: u64 = 5_000_000_000; // as a PC's TSC
        NOW.store(u64::MAX / 4, Relaxed);
        let mut t = Timer::default();
        t.by_host(|| NOW.load(Relaxed), FAST, 1000);
        let clock = t.host_clock().unwrap();
        let mut count = || {
            let low = long(&mut t, reg::COUNT_LOW, || 0);
            u64::from(long(&mut t, reg::COUNT_HIGH, || 0)) << 32 | u64::from(low)
        };
        assert_eq!(count(), 1000);
        NOW.fetch_add(FAST / 2, Relaxed);
        assert_eq!(count(), 1000 + HZ / 2);
        // A year on, where one product would have overflowed.
        let year = 365 * 86_400;
        NOW.fetch_add(FAST * year, Relaxed);
        assert_eq!(count(), 1000 + HZ / 2 + HZ * year);
        // When a count will be, and not too early.
        for ahead in [0, 1, 7, HZ - 1, HZ, 3 * HZ + 5] {
            let at = clock.count() + ahead;
            let when = clock.when(at);
            let now = NOW.swap(when, Relaxed);
            assert!((at..=at + 1).contains(&clock.count()), "{ahead}");
            NOW.store(now, Relaxed);
        }
        // A clock that did go back stops this one at the start, and no more.
        NOW.store(0, Relaxed);
        assert_eq!(count(), 1000);
    }

    #[test]
    fn four_bytes_of_the_count_are_of_one_moment() {
        let mut t = Timer::default();
        let mut now = 0x5_FFFF_FFFE;
        let mut next = || {
            now += 1;
            now
        };
        assert_eq!(long(&mut t, reg::COUNT_LOW, &mut next), 0xFFFF_FFFF);
        assert_eq!(long(&mut t, reg::COUNT_HIGH, &mut next), 6);
        for offset in [0x08, 0x100, 0x1000, u32::MAX] {
            assert_eq!(t.read(offset, u64::MAX), 0);
        }
    }
}
