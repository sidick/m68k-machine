//! The date and time for the guest's clock board (`--clock`, `docs/clock-protocol.md`).

use machine_core::clock::{Date, TimeSource};
use std::str::FromStr;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClockArg {
    Host,
    /// Seconds since 1978.
    Fixed(u32),
}

impl FromStr for ClockArg {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        if s == "host" {
            return Ok(ClockArg::Host);
        }
        match s.parse() {
            Ok(0) | Err(_) => Err("it is host, or seconds since 1978 (1 to 4294967295)".into()),
            Ok(time) => Ok(ClockArg::Fixed(time)),
        }
    }
}

pub struct HostedClock {
    from: ClockArg,
    /// How far the guest has set its clock from the source's.
    ahead: u32,
}

impl HostedClock {
    pub fn new(from: ClockArg) -> Self {
        HostedClock { from, ahead: 0 }
    }

    fn source(&self) -> Option<u32> {
        match self.from {
            ClockArg::Host => local_time(),
            ClockArg::Fixed(time) => Some(time),
        }
    }
}

impl TimeSource for HostedClock {
    fn now(&mut self) -> Option<u32> {
        Some(self.source()?.wrapping_add(self.ahead))
    }

    /// For this run only: the computer's own clock is not the guest's to set.
    fn set(&mut self, time: u32) {
        if let Some(source) = self.source() {
            self.ahead = time.wrapping_sub(source);
        }
    }
}

/// What a clock on the wall shows, as the Amiga knows no time zones.
fn local_time() -> Option<u32> {
    // SAFETY: both calls only write to what they are given, and `tm` is plain data.
    let tm = unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return None;
        }
        tm
    };
    Date {
        year: u16::try_from(tm.tm_year + 1900).ok()?,
        month: tm.tm_mon as u8 + 1,
        day: tm.tm_mday as u8,
        hour: tm.tm_hour as u8,
        minute: tm.tm_min as u8,
        second: tm.tm_sec.min(59) as u8, // 60 in a leap second
    }
    .to_amiga()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guest_sets_its_own_clock_only() {
        let mut clock = HostedClock::new("1000".parse().unwrap());
        assert_eq!(clock.now(), Some(1000));
        clock.set(5);
        assert_eq!(clock.now(), Some(5));
        assert!("0".parse::<ClockArg>().is_err() && "now".parse::<ClockArg>().is_err());

        let mut clock = HostedClock::new(ClockArg::Host);
        let unix = std::time::SystemTime::UNIX_EPOCH.elapsed().unwrap();
        let utc = unix.as_secs() as i64 - 252_460_800;
        let off = i64::from(clock.now().unwrap()) - utc;
        assert!(off.abs() <= 15 * 3600, "a time zone at most: {off}");
    }
}
