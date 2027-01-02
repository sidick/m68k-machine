//! Letting the host's processor rest while the guest is in STOP.
//!
//! The board needs an interrupt at about the guest's next event. Firmware still owns
//! the interrupt table and has a timer tick of its own, usually every 10 ms. So the
//! board makes that tick a fast one while the guest is idle, and halts until the next.
//! That is what the timer driver's `SetTimerPeriod` is for: it is part of the PI
//! specification's Timer Architectural Protocol, which UEFI firmware built on EDK2 has
//! on every architecture.
//!
//! Firmware's own timers, which poll USB keyboards among other things, count these ticks.
//! Setting the period starts a tick afresh, and the part of one that had gone by is
//! lost to them. So the board does not set it for each sleep, which slowed firmware's clock
//! down several times over, but stays with the fast tick until the guest has mostly been
//! busy for a while.
//!
//! It is not part of the UEFI specification itself, and nothing says how short a
//! period a timer can do. So [`Sleeper::new`] tries it first, and without a good
//! result the board spins as it did before.
//!
//! Any other interrupt ends the halt as well. [`Sleeper::sleep`] may then return
//! early, which is what a PCI function's interrupt will need.

use core::arch::asm;
use core::ptr::NonNull;
use core::time::Duration;

#[cfg(target_arch = "x86_64")]
pub use board_cpu::second::Nap;
use uefi::boot::{self, EventType, OpenProtocolAttributes, OpenProtocolParams, TimerTrigger, Tpl};
use uefi::Status;

/// The board has no second processor there.
#[cfg(not(target_arch = "x86_64"))]
pub enum Nap {}
#[cfg(not(target_arch = "x86_64"))]
impl Nap {
    pub fn take(&self) -> bool {
        match *self {}
    }
}

/// `EFI_TIMER_ARCH_PROTOCOL` (PI specification, volume 2). Periods are in units of 100 ns.
#[repr(C)]
#[uefi::proto::unsafe_protocol("26baccb3-6f42-11d4-bce7-0080c73c8881")]
struct TimerArch {
    register_handler: unsafe extern "efiapi" fn(*mut TimerArch, *const ()) -> Status,
    set_timer_period: unsafe extern "efiapi" fn(*mut TimerArch, u64) -> Status,
    get_timer_period: unsafe extern "efiapi" fn(*mut TimerArch, *mut u64) -> Status,
    generate_soft_interrupt: unsafe extern "efiapi" fn(*mut TimerArch) -> Status,
}

const UNITS_PER_SECOND: u64 = 10_000_000;
/// The tick while the guest is idle: 64 µs, a raster line, as the next event is never
/// further away.
const IDLE: u64 = 640;
/// The tick while it is busy, unless firmware's own is shorter: 1 ms, so that little is
/// lost when it goes idle again.
const BUSY: u64 = 10_000;
/// The guest is busy once it has run for this much longer than it slept: 10 ms. It is
/// idle again once it has slept as much longer than it ran.
const BUSY_AFTER: u64 = 100_000;
/// Not worth a halt: 10 µs.
const SHORTEST: u64 = 100;

/// [`Sleeper::new`] waits this long for a tick before it dares to halt: 20 ms.
const NO_TICK: u64 = 200_000;
/// It then takes this many sleeps of a raster line, of which the median may end this much
/// late: 200 µs. No event is lost by that, and three lines are little to a frame of 312.
/// QEMU emulating a PC is 80 µs late on Linux and 1500 µs on macOS.
const TRIES: usize = 15;
const LATEST: u64 = 2000;
/// And it counts what the processor gets done in this long, 2 ms, with either tick in turn,
/// this many times, and compares the medians: other work makes a count too low, and ticks
/// held up make it too high. A change of tick gets 1 ms to settle first.
const COUNTED: u64 = 20_000;
const COUNTS: usize = 15;
const SETTLED: u64 = 10_000;
/// The fast tick may cost this much, in percent: a guest that sleeps now and then pays it
/// too. Under HVF it is 0 to 9, and with QEMU emulating a PC 23 to 30.
const DEAREST: u64 = 15;

pub struct Sleeper {
    timer: NonNull<TimerArch>,
    now: fn() -> u64,
    hz: u64,
    /// Firmware's own tick, and the one while the guest is busy.
    period: u64,
    busy: u64,
    /// The tick is [`IDLE`].
    fast: bool,
    /// How much longer the guest ran than it slept lately, from 0 to [`BUSY_AFTER`]. What
    /// the board does besides is neither.
    ran: u64,
}

/// How it went, for the log.
pub struct Trial {
    /// Firmware's own tick, in µs.
    pub tick_us: u64,
    /// How late the median sleep ended, in µs.
    pub late_us: u64,
    /// What the fast tick takes of the processor, in percent.
    pub cost: u64,
}

impl Sleeper {
    /// `now` is a counter running at `hz`. The error says why the board has to spin.
    pub fn new(now: fn() -> u64, hz: u64) -> Result<(Self, Trial), &'static str> {
        let timer = Self::find().ok_or("firmware has no timer protocol")?;
        let mut period = 0;
        // SAFETY: a live protocol instance, which firmware never takes away.
        let status = unsafe { (timer.as_ref().get_timer_period)(timer.as_ptr(), &mut period) };
        if status.is_error() || period == 0 {
            return Err("firmware's timer is off");
        }
        // From here on dropping it gives firmware its tick back.
        let mut sleeper = Sleeper {
            timer,
            now,
            hz,
            period,
            busy: period.min(BUSY),
            fast: false,
            ran: 0,
        };
        if !sleeper.set_fast(true) {
            return Err("firmware's timer refuses a short period");
        }
        if !sleeper.ticks() {
            return Err("firmware's timer stops at a short period");
        }
        let mut late = [0; TRIES];
        for late in &mut late {
            let deadline = now() + sleeper.count(IDLE);
            while now() < deadline {
                sleeper.sleep(deadline, None);
            }
            *late = (now() - deadline) * UNITS_PER_SECOND / hz;
        }
        late.sort_unstable();
        let late = late[TRIES / 2];
        if late > LATEST {
            return Err("firmware's timer is not exact enough");
        }
        let (mut with, mut without) = ([0; COUNTS], [0; COUNTS]);
        for n in 0..COUNTS {
            for (fast, counts) in [(true, &mut with), (false, &mut without)] {
                if !sleeper.set_fast(fast) {
                    return Err("firmware's timer refuses to change its period");
                }
                counts[n] = sleeper.work();
            }
        }
        with.sort_unstable();
        without.sort_unstable();
        let (with, without) = (with[COUNTS / 2], without[COUNTS / 2].max(1));
        let cost = 100 - (with * 100 / without).min(100);
        if cost > DEAREST {
            return Err("firmware's timer takes too much of the processor");
        }
        let trial = Trial {
            tick_us: period / 10,
            late_us: late / 10,
            cost,
        };
        Ok((sleeper, trial))
    }

    /// Whether ticks come at all. A halt would not end without them.
    fn ticks(&self) -> bool {
        // SAFETY: no callback.
        let Ok(event) =
            (unsafe { boot::create_event(EventType::TIMER, Tpl::APPLICATION, None, None) })
        else {
            return false;
        };
        let come = (0..TRIES).all(|_| {
            let until = (self.now)() + self.count(NO_TICK);
            // The shortest there is. Firmware's clock moves only at a tick, so that is when
            // it comes due. With none at all it would come at once, tick or no tick.
            boot::set_timer(&event, TimerTrigger::Relative(Duration::from_nanos(100))).is_ok()
                && loop {
                    match boot::check_event(&event) {
                        Ok(true) => break true,
                        Ok(false) if (self.now)() < until => core::hint::spin_loop(),
                        _ => break false,
                    }
                }
        });
        let _ = boot::close_event(event);
        come
    }

    /// How often the clock can be read in [`COUNTED`].
    fn work(&self) -> u64 {
        let settled = (self.now)() + self.count(SETTLED);
        while (self.now)() < settled {}
        let until = (self.now)() + self.count(COUNTED);
        let mut n = 0;
        while (self.now)() < until {
            n += 1;
        }
        n
    }

    /// Units of 100 ns in terms of the clock.
    fn count(&self, units: u64) -> u64 {
        units * self.hz / UNITS_PER_SECOND
    }

    fn find() -> Option<NonNull<TimerArch>> {
        let handle = boot::get_handle_for_protocol::<TimerArch>().ok()?;
        let params = OpenProtocolParams {
            handle,
            agent: boot::image_handle(),
            controller: None,
        };
        // SAFETY: `GetProtocol` only looks it up. Exclusive access would take it
        // from firmware.
        let mut timer = unsafe {
            boot::open_protocol::<TimerArch>(params, OpenProtocolAttributes::GetProtocol).ok()?
        };
        timer.get_mut().map(NonNull::from)
    }

    fn set(&mut self, period: u64) -> bool {
        // SAFETY: as in `new`. Firmware allows this call at any time.
        let status = unsafe { (self.timer.as_ref().set_timer_period)(self.timer.as_ptr(), period) };
        !status.is_error()
    }

    fn set_fast(&mut self, fast: bool) -> bool {
        let done = self.set(if fast { IDLE } else { self.busy });
        if done {
            self.fast = fast;
        }
        done
    }

    /// The guest sleeps: halt until the next tick or any other interrupt, unless `deadline`
    /// is upon us. So it may end early, or up to a tick late. While the guest is
    /// mostly busy this spins instead.
    ///
    /// `other` ends it too: the second processor, if it has something to say. That may have been before this.
    pub fn sleep(&mut self, deadline: u64, other: Option<&Nap>) {
        let called = || other.is_some_and(Nap::take);
        if !self.fast && self.ran == 0 {
            self.set_fast(true);
        }
        let start = (self.now)();
        if self.fast && deadline.saturating_sub(start) > self.count(SHORTEST) {
            match other {
                // SAFETY: interrupts are allowed, and there is a tick.
                #[cfg(target_arch = "x86_64")]
                Some(other) => unsafe { other.halt() },
                _ => halt(),
            }
            called();
        } else {
            while (self.now)() < deadline && !called() {
                core::hint::spin_loop();
            }
        }
        self.ran = self.ran.saturating_sub((self.now)().saturating_sub(start));
    }

    /// The guest has run for `time`.
    pub fn ran(&mut self, time: u64) {
        let most = self.count(BUSY_AFTER);
        self.ran = self.ran.saturating_add(time).min(most);
        if self.fast && self.ran == most {
            self.set_fast(false);
        }
    }
}

impl Drop for Sleeper {
    fn drop(&mut self) {
        self.set(self.period);
    }
}

/// Firmware calls an application with interrupts allowed. One that comes just before
/// the halt does not end it, but then the next tick does. This does not claim to leave
/// memory alone, as firmware's handlers run in it.
fn halt() {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: interrupts are allowed, and there is a tick.
    unsafe {
        asm!("hlt")
    };
    #[cfg(target_arch = "aarch64")]
    // SAFETY: as above.
    unsafe {
        asm!("dsb sy", "wfi")
    };
}
