//! A second processor for the PowerPC (`docs/smp-plan.md` section 5.7), from firmware.
//!
//! This board never calls `ExitBootServices`, so the computer's other processors are firmware's, which has them wait for work:
//! `EFI_MP_SERVICES_PROTOCOL` of the PI specification, which UEFI firmware built on EDK2 has. It runs a function on one of them, beside the
//! caller. Ours does not come back. What it does there is `board_cpu::second`'s.

use alloc::format;
use alloc::string::String;

use board_cpu::ppc::{Ppc, Runs};
use board_cpu::Bus;
#[cfg(target_arch = "x86_64")]
use board_cpu::{beside, paced::Host};

use crate::interactive::Clock;

#[cfg(not(target_arch = "x86_64"))]
pub unsafe fn move_there(
    ppc: Ppc<'static>,
    _: &mut Bus,
    _: &mut Clock,
    _: bool,
) -> (Runs<'static>, String) {
    let why = start(0).err().unwrap_or_default();
    (
        Runs::InTurns(ppc),
        format!("ppc: in turns with the 68k, as {why}"),
    )
}

/// Has the PowerPC, which has not run yet, go on on a second processor. If that cannot be it takes turns with the 68k, as on any other computer. Either way, what
/// there is to say about it.
///
/// # Safety
///
/// The machine's memory and the PowerPC's ROM are there for as long as what this gives.
#[cfg(target_arch = "x86_64")]
pub unsafe fn move_there(
    ppc: Ppc<'static>,
    bus: &mut Bus,
    clock: &mut Clock,
    allowed: bool,
) -> (Runs<'static>, String) {
    let found = if allowed {
        start(clock.hz()).and_then(|how| {
            let storage = crate::fast_ram::pages(beside::Storage::BYTES, false)
                .and_then(beside::Storage::place);
            Ok((how, storage.ok_or("there is no memory for it")?))
        })
    } else {
        Err(String::from("ppc_thread = no says"))
    };
    match found {
        Ok((how, storage)) => {
            clock.listen(&board_cpu::second::FIRST);
            let beside = beside::Beside::start(storage, ppc, bus);
            let text = format!("ppc: on a processor of its own, {how}");
            (Runs::Beside(beside), text)
        }
        Err(why) => (
            Runs::InTurns(ppc),
            format!("ppc: in turns with the 68k, as {why}"),
        ),
    }
}

/// Starts one, and tries it out. What there is to say about it, or why there is none, or none that may be used.
#[cfg(not(target_arch = "x86_64"))]
pub fn start(_hz: u64) -> Result<String, String> {
    Err(String::from("this board cannot start one on ARM yet"))
}

#[cfg(target_arch = "x86_64")]
pub fn start(hz: u64) -> Result<String, String> {
    use board_cpu::second;

    extern "efiapi" fn run(_: *mut core::ffi::c_void) {
        // SAFETY: `prepare` was called, and this is the other processor, once.
        unsafe { second::enter() }
    }
    use uefi::boot::{self, EventType, OpenProtocolAttributes, OpenProtocolParams, Tpl};
    use uefi::proto::pi::mp::MpServices;
    use uefi::Status;

    /// As much as the board's own: the PowerPC's native code is made there, which takes 38 KB.
    const STACK: usize = 1 << 20;

    let params = OpenProtocolParams {
        handle: boot::get_handle_for_protocol::<MpServices>()
            .map_err(|_| "firmware has no protocol for it")?,
        agent: boot::image_handle(),
        controller: None,
    };
    // SAFETY: `GetProtocol` only looks it up. Exclusive access would take it from firmware.
    let mp =
        unsafe { boot::open_protocol::<MpServices>(params, OpenProtocolAttributes::GetProtocol) }
            .map_err(|e| format!("firmware does not give its protocol for it ({e:?})"))?;
    let all = mp
        .get_number_of_processors()
        .map_err(|e| format!("firmware does not say how many there are ({e:?})"))?;
    let of = |n| mp.get_processor_info(n).ok();
    let core = |n| of(n).map(|i| (i.location.package, i.location.core));
    let own = mp.who_am_i().ok().and_then(core);
    let mut others = (0..all.total)
        .filter(|&n| of(n).is_some_and(|i| !i.is_bsp() && i.is_enabled() && i.is_healthy()));
    // Two threads of one core share it, and then the 68k would be slower for it.
    let Some(number) = others.clone().find(|&n| core(n) != own) else {
        return Err(String::from(if others.next().is_some() {
            "the computer has one core"
        } else {
            "the computer has one processor"
        }));
    };
    let ring = crate::irq::ring()?;
    let stack = crate::fast_ram::pages(STACK, false).ok_or("there is no memory for its stack")?;
    // SAFETY: a UEFI application is in ring 0, with all memory at its own address, and firmware starts the others like that. The stack is nobody else's.
    unsafe { second::prepare(hz, stack, ring) }?;
    // With an event this does not wait for the function's end.
    // SAFETY: no callback.
    let event = unsafe { boot::create_event(EventType::empty(), Tpl::APPLICATION, None, None) }
        .map_err(|e| format!("firmware has no event for it ({e:?})"))?;
    match mp.startup_this_ap(number, run, core::ptr::null_mut(), Some(event), None) {
        Ok(()) => {}
        Err(e) if e.status() == Status::UNSUPPORTED => {
            return Err(String::from("firmware starts none beside this one"));
        }
        Err(e) => return Err(format!("firmware does not start it ({e:?})")),
    }
    let trial = second::self_test()?;
    Ok(format!("number {number} of {}: {trial}", all.total))
}
