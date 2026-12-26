//! `clock` -- the host's clock for the guest, as a Zorro III board (`docs/clock-protocol.md`).
//!
//! Kickstart's own `battclock.resource` drives the clock chips of old Amigas, and this machine has
//! none. The board's ROM (`m68k/clock-rom/`) has a `battclock.resource` that reads this
//! board, and takes the place of Kickstart's.
//!
//! Also here, for the hosts: Amiga time from and to a date, and a PC's battery clock.

use crate::autoconfig::{BoardSpec, ERTF_DIAGVALID, ERT_ZORROIII};

pub const MANUFACTURER: u16 = 0x07DB;
pub const PRODUCT: u8 = 9;
pub const MAGIC: u32 = 0x434C_4F4B; // "CLOK"
pub const PROTOCOL_VERSION: u32 = 1;
pub const ROM_BASE: u32 = 0x1000;
pub const WINDOW_BYTES: u32 = 0x0100_0000;

pub const DIAG_ROM: &[u8] = include_bytes!("../../../assets/clock-rom/clock-diagrom.bin");

const ERFF_ZORRO_III: u8 = 1 << 4;
const ERFF_EXTENDED: u8 = 1 << 5;

pub mod reg {
    pub const MAGIC: u32 = 0x00;
    pub const VERSION: u32 = 0x04;
    pub const TIME: u32 = 0x08;
}

/// What the host's clock shows, in seconds since 1 January 1978, in the time zone it is set to.
pub trait TimeSource {
    /// `None` if there is no telling.
    fn now(&mut self) -> Option<u32>;
    /// The guest sets the clock.
    fn set(&mut self, time: u32);
}

pub struct ClockBoard<'a> {
    source: &'a mut dyn TimeSource,
    /// The time as of the last read of its first byte, so that the four belong together.
    read: [u8; 4],
    written: [u8; 4],
}

impl<'a> ClockBoard<'a> {
    pub fn new(source: &'a mut dyn TimeSource) -> Self {
        ClockBoard {
            source,
            read: [0; 4],
            written: [0; 4],
        }
    }

    /// The host's clock runs on.
    pub fn reset(&mut self) {
        self.read = [0; 4];
        self.written = [0; 4];
    }

    pub fn board_spec() -> BoardSpec {
        BoardSpec {
            // extended-table code 0 == 16 MB, with a board ROM
            board_type: ERT_ZORROIII | ERTF_DIAGVALID,
            product: PRODUCT,
            flags: ERFF_ZORRO_III | ERFF_EXTENDED,
            manufacturer: MANUFACTURER,
            serial: 0,
            init_diag_vec: ROM_BASE as u16,
            size_bytes: WINDOW_BYTES,
        }
    }

    pub fn read(&mut self, offset: u32) -> u8 {
        let lane = (offset & 3) as usize;
        match offset & !3 {
            reg::MAGIC => MAGIC.to_be_bytes()[lane],
            reg::VERSION => PROTOCOL_VERSION.to_be_bytes()[lane],
            reg::TIME => {
                if lane == 0 {
                    self.read = self.source.now().unwrap_or(0).to_be_bytes();
                }
                self.read[lane]
            }
            _ => offset
                .checked_sub(ROM_BASE)
                .and_then(|at| DIAG_ROM.get(at as usize))
                .copied()
                .unwrap_or(0),
        }
    }

    pub fn write(&mut self, offset: u32, value: u8) {
        if offset & !3 == reg::TIME {
            let lane = (offset & 3) as usize;
            self.written[lane] = value;
            if lane == 3 {
                self.source.set(u32::from_be_bytes(self.written));
            }
        }
    }
}

/// A date and time of day, as a clock shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Date {
    pub year: u16,
    /// From 1.
    pub month: u8,
    /// From 1.
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

fn is_leap(year: u16) -> bool {
    year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
}

fn days_in(year: u16, month: u8) -> u32 {
    match month {
        2 => 28 + u32::from(is_leap(year)),
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

impl Date {
    /// `None` for what is no date, or one that Amiga time cannot tell: it goes from 1978 to 2114.
    pub fn to_amiga(self) -> Option<u32> {
        let valid = (1978..=2114).contains(&self.year)
            && (1..=12).contains(&self.month)
            && self.day >= 1
            && u32::from(self.day) <= days_in(self.year, self.month)
            && self.hour < 24
            && self.minute < 60
            && self.second < 60;
        if !valid {
            return None;
        }
        let years: u32 = (1978..self.year).map(|y| 365 + u32::from(is_leap(y))).sum();
        let months: u32 = (1..self.month).map(|m| days_in(self.year, m)).sum();
        let days = u64::from(years + months + u32::from(self.day) - 1);
        let clock = u64::from(self.hour) * 3600 + u64::from(self.minute) * 60;
        u32::try_from(days * 86_400 + clock + u64::from(self.second)).ok()
    }

    pub fn from_amiga(time: u32) -> Self {
        let mut days = time / 86_400;
        let mut year = 1978;
        while days >= 365 + u32::from(is_leap(year)) {
            days -= 365 + u32::from(is_leap(year));
            year += 1;
        }
        let mut month = 1;
        while days >= days_in(year, month) {
            days -= days_in(year, month);
            month += 1;
        }
        let clock = time % 86_400;
        Date {
            year,
            month,
            day: days as u8 + 1,
            hour: (clock / 3600) as u8,
            minute: (clock / 60 % 60) as u8,
            second: (clock % 60) as u8,
        }
    }

    /// The date that the guest sets a computer's clock to: `None` before 2000, which is an Amiga
    /// that does not know the time, and after 2077, which a PC's two digits cannot tell.
    pub fn for_a_computer(time: u32) -> Option<Self> {
        Some(Self::from_amiga(time)).filter(|d| (2000..2078).contains(&d.year))
    }
}

/// The battery clock that every PC has: 14 registers, which `read` and `write` get at.
pub mod pc {
    use super::Date;

    const UPDATING: u8 = 0x80; // in register A
    const SET: u8 = 0x80; // in register B
    const BINARY: u8 = 4;
    const HOURS_24: u8 = 2;
    const PM: u8 = 0x80;
    const A: u8 = 0x0A;
    const B: u8 = 0x0B;
    /// Second, minute, hour, day, month, year.
    const DATE: [u8; 6] = [0, 2, 4, 7, 8, 9];

    /// `None` if the clock stands still, or shows no date.
    pub fn now(mut read: impl FnMut(u8) -> u8) -> Option<Date> {
        let mut last = None;
        // While it updates itself, for 2 ms, the registers may read as anything. Two reads that
        // agree are good.
        for _ in 0..100_000 {
            if read(A) & UPDATING != 0 {
                continue;
            }
            let raw = DATE.map(&mut read);
            if last == Some(raw) {
                return decode(raw, read(B));
            }
            last = Some(raw);
        }
        None
    }

    fn decode(raw: [u8; 6], mode: u8) -> Option<Date> {
        let number = |v: u8| match mode & BINARY != 0 {
            true => Some(v),
            false => (v & 15 < 10 && v >> 4 < 10).then(|| (v >> 4) * 10 + (v & 15)),
        };
        let [second, minute, hour, day, month, year] = raw;
        let hour = if mode & HOURS_24 != 0 {
            number(hour)?
        } else {
            let h = number(hour & !PM)?;
            if !(1..=12).contains(&h) {
                return None;
            }
            h % 12 + if hour & PM != 0 { 12 } else { 0 }
        };
        Some(Date {
            // Where the century is differs from PC to PC, if it is anywhere. With an empty
            // battery many PCs start at 1980.
            year: match u16::from(number(year)?) {
                y @ 78..=99 => 1900 + y,
                y => 2000 + y,
            },
            month: number(month)?,
            day: number(day)?,
            hour,
            minute: number(minute)?,
            second: number(second)?,
        })
    }

    /// `date` is one that two digits can tell ([`Date::for_a_computer`]).
    pub fn set(date: Date, read: impl FnOnce(u8) -> u8, mut write: impl FnMut(u8, u8)) {
        let mode = read(B);
        let number = |v: u8| match mode & BINARY != 0 {
            true => v,
            false => v / 10 * 16 + v % 10,
        };
        let hour = if mode & HOURS_24 != 0 {
            number(date.hour)
        } else {
            let h = number((date.hour + 11) % 12 + 1);
            h | if date.hour >= 12 { PM } else { 0 }
        };
        let raw = [
            number(date.second),
            number(date.minute),
            hour,
            number(date.day),
            number(date.month),
            number((date.year % 100) as u8),
        ];
        write(B, mode | SET);
        for (register, value) in DATE.into_iter().zip(raw) {
            write(register, value);
        }
        write(B, mode & !SET);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVENING: Date = Date {
        year: 2026,
        month: 12,
        day: 26,
        hour: 22,
        minute: 7,
        second: 9,
    };
    /// 1978-01-01 in Unix time, and EVENING by `date -u`.
    const EVENING_AMIGA: u32 = 1_798_322_829 - 252_460_800;

    #[test]
    fn dates_are_the_same_both_ways() {
        assert_eq!(EVENING.to_amiga(), Some(EVENING_AMIGA));
        for day in 0..=u32::MAX / 86_400 {
            let time = day * 86_400 + day % 86_400 % 20_000;
            assert_eq!(Date::from_amiga(time).to_amiga(), Some(time));
        }
        assert_eq!(Date::from_amiga(u32::MAX).to_amiga(), Some(u32::MAX));
        let no = |d: Date| assert_eq!(d.to_amiga(), None, "{d:?}");
        no(Date {
            month: 0,
            ..EVENING
        });
        no(Date {
            month: 13,
            ..EVENING
        });
        no(Date { day: 0, ..EVENING });
        no(Date {
            month: 2,
            day: 29,
            ..EVENING
        });
        no(Date {
            hour: 24,
            ..EVENING
        });
        no(Date {
            year: 1977,
            ..EVENING
        });
        no(Date {
            year: 2114,
            ..EVENING
        });
        assert_eq!(Date::for_a_computer(EVENING_AMIGA), Some(EVENING));
        assert_eq!(Date::for_a_computer(60), None);
        assert_eq!(Date::for_a_computer(u32::MAX), None);
    }

    #[test]
    fn a_pc_clock_in_each_of_its_modes() {
        for mode in [0, 2, 4, 6] {
            for hour in 0..24 {
                let date = Date { hour, ..EVENING };
                let mut chip = [0u8; 14];
                chip[0x0B] = mode;
                let before = chip;
                pc::set(date, |r| before[r as usize], |r, v| chip[r as usize] = v);
                assert_eq!(chip[0x0B], mode, "it runs again");
                assert_eq!(pc::now(|r| chip[r as usize]), Some(date), "mode {mode}");
            }
        }
        // BCD, 12 hours: 10 in the evening.
        let chip = [0x09, 0, 0x07, 0, 0x90, 0, 0, 0x26, 0x12, 0x26, 0, 0, 0, 0];
        assert_eq!(pc::now(|r| chip[r as usize]), Some(EVENING));
        let empty = [0, 0, 0, 0, 0, 0, 0, 1, 1, 0x80, 0, 2, 0, 0];
        assert_eq!(pc::now(|r| empty[r as usize]).unwrap().year, 1980);
        assert_eq!(pc::now(|_| 0xFF), None, "no clock there");
        let garbage = [0x7F, 0, 0x7F, 0, 0x7F, 0, 0, 0x7F, 0x7F, 0x7F, 0, 2, 0, 0];
        assert_eq!(pc::now(|r| garbage[r as usize]), None);
    }

    struct Fake(Option<u32>, Option<u32>);
    impl TimeSource for Fake {
        fn now(&mut self) -> Option<u32> {
            self.0 = self.0.map(|t| t + 1);
            self.0
        }
        fn set(&mut self, time: u32) {
            self.1 = Some(time);
        }
    }

    #[test]
    fn four_bytes_are_of_one_moment_and_are_written_as_one() {
        let mut source = Fake(Some(0x00FF_FFFF), None);
        let mut board = ClockBoard::new(&mut source);
        let time: [u8; 4] = core::array::from_fn(|i| board.read(reg::TIME + i as u32));
        assert_eq!(u32::from_be_bytes(time), 0x0100_0000);
        for (i, b) in [1, 2, 3].into_iter().enumerate() {
            board.write(reg::TIME + i as u32, b);
        }
        assert_eq!(board.read(ROM_BASE), DIAG_ROM[0]);
        assert_eq!(board.read(ROM_BASE + DIAG_ROM.len() as u32), 0);
        assert_eq!(board.read(u32::MAX), 0);
        board.write(reg::TIME + 3, 4);
        assert_eq!(source.1, Some(0x0102_0304));
        let mut none = Fake(None, None);
        assert_eq!(ClockBoard::new(&mut none).read(reg::TIME), 0);
    }
}
