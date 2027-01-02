//! A second processor for the PowerPC (`docs/smp-plan.md` section 7.7), from the boot loader.
//!
//! The loader starts all of the PC's processors, as `limine.rs` asks it to, and has them wait for an address to go to. One on another core than this one
//! goes to `board_cpu::second`, if it is wanted. The others halt for good: where the loader has them they may spin.

use alloc::format;
use alloc::string::String;

use board_cpu::second;

use crate::irq;
use crate::limine::{self, Processor};
use crate::memory::Ram;

/// As much as the board's own: the PowerPC's native code is made there, which takes 38 KB.
const STACK: usize = 1 << 20;

/// Starts one if `wanted`, and tries it out. What there is to say about it, or why there is none, or none that may be used. The rest of them halt.
/// Once, and after `irq::messages`. `hz` is the rate of the processor's counter.
pub fn start(ram: &mut Ram, hz: u64, wanted: bool) -> Result<String, String> {
    let (own, all) = limine::processors();
    let chosen = if wanted {
        prepare(ram, hz, own, all)
    } else {
        Err("ppc_thread = no says")
    };
    // SAFETY: none of them has anything else to do, and this is the only one that runs.
    unsafe { second::make_table() };
    let chosen_id = chosen.ok().map(|(_, p)| p.id);
    for p in all
        .iter()
        .filter(|p| p.id != own && Some(p.id) != chosen_id)
    {
        p.go(second::rest as *const ());
    }
    let (number, processor) = chosen?;
    processor.go(second::enter as *const ());
    let trial = second::self_test()?;
    Ok(format!("number {number} of {}: {trial}", all.len()))
}

/// Which one, and all that it needs there.
fn prepare(
    ram: &mut Ram,
    hz: u64,
    own: u32,
    all: &'static [&'static Processor],
) -> Result<(usize, &'static Processor), &'static str> {
    // Two threads of one core share it, and then the 68k would be slower for it.
    let bits = second::thread_bits();
    let other = |p: &Processor| p.id >> bits != own >> bits;
    let found = all.iter().copied().enumerate().find(|(_, p)| other(p));
    let Some(found) = found else {
        return Err(if all.len() > 1 {
            "the computer has one core"
        } else {
            "the computer has one processor"
        });
    };
    // It halts too, and nothing would say that it had not woken, or that its clock had stopped.
    if !irq::goes_on_in_a_halt() {
        return Err("a processor's timer or counter may stop in a halt here");
    }
    let ring = irq::ring().ok_or("there are no interrupts")?;
    let stack = ram
        .anywhere(STACK)
        .ok_or("there is no memory for its stack")?;
    // SAFETY: ring 0. The low 4 GiB are mapped at their own addresses, in the page tables that the loader has given them all. The stack is nobody else's.
    unsafe { second::prepare(hz, stack, ring) }?;
    Ok(found)
}
