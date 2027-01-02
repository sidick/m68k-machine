//! A machine that keeps real time, for the boards: the run loop's half of
//! [`machine_core::pace`], as `machine-hosted --cpu-speed max` has its own.
//!
//! What a board has to supply is [`Host`]: a counter, and a way to wait. A
//! wait may end early for any reason, so a board that takes interrupts can wake
//! the machine from its handler, and one that takes none can poll. Neither
//! this module nor a board's run loop has to know which, or on which
//! architecture it is.

use machine_core::{pace::Pace, timer, MachineBus};

use crate::ppc::{Runs, Turn};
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
    /// The PowerPC has run for so long in [`wait`], in which the host was not idle.
    fn ran(&mut self, time: u64) {
        let _ = time;
    }
}

/// What [`step`] did.
pub struct Step {
    /// Instructions retired.
    pub instructions: u32,
    pub exit: Exit,
}

/// From now on `bus` keeps real time. Device time and the host's clock start level.
pub fn start<H: Host>(bus: &mut Bus, host: &H) {
    bus.1 = Some(Pace::new(H::now, host.hz()));
    bus.0.time_by_host(H::now, host.hz());
}

fn parts<'b, 'a>(bus: &'b mut Bus<'a>) -> (&'b mut MachineBus<'a>, &'b mut Pace) {
    let Bus(machine, Some(pace), _) = bus else {
        panic!("`paced::start` comes first")
    };
    (machine, pace)
}

/// Run the CPU for a moment, then let the next device event happen if it is due. Then the PowerPC has its turn, if there is one.
///
/// On [`Exit::Stopped`] the caller either gives up, if nothing can wake the CPU,
/// or calls [`wait`]. A trap has to be passed to `Cpu::take`.
pub fn step(cpu: &mut Cpu, bus: &mut Bus, ppc: Option<&mut Runs>) -> Step {
    let (machine, pace) = parts(bus);
    cpu.set_irq(machine.pending_irq_level());
    let budget = pace.budget(machine);
    let ran = cpu.run_free(bus, budget);
    // In STOP events are for `wait` to handle: it would otherwise wait for the
    // one after the one that wakes the CPU.
    if !matches!(ran.exit, Exit::Stopped) {
        let (machine, pace) = parts(bus);
        pace.ran(machine, ran.instructions, ran.units);
        if let Some(ppc) = ppc {
            ppc.turn(bus);
        }
    }
    Step {
        instructions: ran.instructions,
        exit: ran.exit,
    }
}

/// The CPU is in STOP: wait for the next device event and let it happen, or return
/// sooner if the host has something to look at. The PowerPC has all that time, until it rings, and one turn in any case.
pub fn wait<H: Host>(bus: &mut Bus, host: &mut H, mut ppc: Option<&mut Runs>) {
    loop {
        let turn = ppc.as_deref_mut().map(|ppc| {
            let start = H::now();
            let turn = ppc.turn(bus);
            host.ran(H::now().saturating_sub(start));
            turn
        });
        let (machine, pace) = parts(bus);
        let Some(mut due) = pace
            .wait_until(machine)
            .filter(|_| turn != Some(Turn::Rang))
        else {
            break;
        };
        match turn {
            Some(Turn::Busy) => continue,
            Some(Turn::Asleep(until)) => {
                // More than a second is long enough.
                let left = until.saturating_sub(machine.time()).min(timer::HZ);
                due = due.min(H::now() + left * host.hz() / timer::HZ);
            }
            _ => {}
        }
        host.wait_until(due);
        if let Some(ppc) = ppc {
            ppc.look(bus);
        }
        break;
    }
    let (machine, pace) = parts(bus);
    pace.waited(machine);
}
