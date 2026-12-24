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
//! down several times over, but stays with the fast tick until the guest has been busy
//! for a while.
//!
//! It is not part of the UEFI specification itself, and nothing says how short a
//! period a timer can do. So [`Sleeper::new`] tries it first, and without a good
//! result the board spins as it did before.
//!
//! Any other interrupt ends the halt as well. [`Sleeper::sleep`] may then return
//! early, which is what a PCI function's interrupt will need.

use core::arch::asm;
use core::ptr::NonNull;

use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams};
use uefi::Status;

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
/// The guest is busy when it has not slept for this long: 10 ms.
const BUSY_AFTER: u64 = 100_000;
/// Not worth a halt: 10 µs.
const SHORTEST: u64 = 100;

/// How [`Sleeper::new`] tries it: this many sleeps of a raster line, of which the
/// median may end this much late: 200 µs. No event is lost by that, and three lines are
/// little to a frame of 312. QEMU emulating a PC is 80 µs late on Linux and 1500 µs on
/// macOS.
const TRIES: usize = 15;
const LATEST: u64 = 2000;

pub struct Sleeper {
    timer: NonNull<TimerArch>,
    now: fn() -> u64,
    hz: u64,
    /// The tick while the guest is busy.
    busy: u64,
    /// The tick is [`IDLE`].
    fast: bool,
    slept: u64,
}

/// How it went, for the log.
pub struct Trial {
    /// Firmware's own tick, in µs.
    pub tick_us: u64,
    /// How late the median sleep ended, in µs.
    pub late_us: u64,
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
        let mut sleeper = Sleeper {
            timer,
            now,
            hz,
            busy: period.min(BUSY),
            fast: false,
            slept: now(),
        };
        let mut late = [0; TRIES];
        for late in &mut late {
            let deadline = now() + IDLE * hz / UNITS_PER_SECOND;
            // It may end early for an interrupt of firmware's.
            while now() < deadline {
                if !sleeper.sleep(deadline) {
                    sleeper.set(period);
                    return Err("firmware's timer refuses a short period");
                }
            }
            *late = (now() - deadline) * UNITS_PER_SECOND / hz;
        }
        late.sort_unstable();
        let median = late[TRIES / 2];
        if median > LATEST {
            sleeper.set(period);
            return Err("firmware's timer is not exact enough");
        }
        let trial = Trial {
            tick_us: period / 10,
            late_us: median / 10,
        };
        Ok((sleeper, trial))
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

    /// Halt until the next tick or any other interrupt, unless `deadline` is upon us.
    /// So it may end early, or up to a tick late. `false` if the timer would not have it.
    pub fn sleep(&mut self, deadline: u64) -> bool {
        if !self.fast {
            if !self.set(IDLE) {
                return false;
            }
            self.fast = true;
        }
        if deadline.saturating_sub((self.now)()) > SHORTEST * self.hz / UNITS_PER_SECOND {
            halt();
        } else {
            while (self.now)() < deadline {
                core::hint::spin_loop();
            }
        }
        self.slept = (self.now)();
        true
    }

    /// The guest runs. After a while of that it need not be interrupted so often.
    pub fn awake(&mut self) {
        if self.fast && (self.now)() - self.slept > BUSY_AFTER * self.hz / UNITS_PER_SECOND {
            self.fast = !self.set(self.busy);
        }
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
