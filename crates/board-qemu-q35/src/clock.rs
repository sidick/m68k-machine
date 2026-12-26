//! The date and time for the guest's clock board, from the firmware's clock
//! (`docs/clock-protocol.md`).

use crate::print_line;
use alloc::format;
use machine_core::clock::{Date, TimeSource};
use uefi::runtime::{self, Time, TimeParams};

pub struct FirmwareClock;

impl TimeSource for FirmwareClock {
    fn now(&mut self) -> Option<u32> {
        let time = runtime::get_time().ok()?;
        Date {
            year: time.year(),
            month: time.month(),
            day: time.day(),
            hour: time.hour(),
            minute: time.minute(),
            second: time.second(),
        }
        .to_amiga()
    }

    fn set(&mut self, time: u32) {
        let Some(date) = Date::for_a_computer(time) else {
            print_line("clock: NOT set, as the Amiga's date is not from 2000 to 2077");
            return;
        };
        // What it says about its time zone stays.
        let old = runtime::get_time().ok();
        let new = Time::new(TimeParams {
            year: date.year,
            month: date.month,
            day: date.day,
            hour: date.hour,
            minute: date.minute,
            second: date.second,
            nanosecond: 0,
            time_zone: old.and_then(|t| t.time_zone()),
            daylight: old.map_or(Default::default(), |t| t.daylight()),
        });
        // SAFETY: one processor runs, and nothing else here uses the clock.
        let done = new.is_ok_and(|new| unsafe { runtime::set_time(&new) }.is_ok());
        print_line(&format!(
            "clock: {} by the Amiga to {}-{:02}-{:02} {:02}:{:02}:{:02}",
            if done { "set" } else { "NOT set" },
            date.year,
            date.month,
            date.day,
            date.hour,
            date.minute,
            date.second
        ));
    }
}
