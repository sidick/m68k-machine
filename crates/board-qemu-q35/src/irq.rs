//! Taking message interrupts (MSI and MSI-X) from PCI functions, on x86.
//!
//! A function sends one by writing a vector number to the local APIC, which
//! interrupts the processor. No interrupt controller has to be set up for it and no
//! table says where it goes, so this is the same on a PC, under KVM and in QEMU.
//!
//! Firmware owns the interrupt table. The PI specification's CPU Architectural
//! Protocol lets others add handlers to it, and UEFI firmware built on EDK2 has it.
//! [`Messages::new`] takes 32 vectors that way.
//!
//! The handler only notes which vector it was, in [`COME`], and tells the APIC that it
//! is done. It must do no more: the main loop holds the machine, and firmware may
//! not be called from there. The bridge collects what has come
//! ([`machine_core::pci::PciBackend::take_messages`]), once a raster line at the least.
//!
//! Nothing is offered to the guest that has not been seen to work: the processor first
//! sends itself every vector. Without a good result the guest's drivers get INTx,
//! as on a host that has none of this. What this cannot see is a chipset that
//! drops or redirects what functions send, as one with interrupt remapping left on
//! would.
//!
//! ARM's interrupt controllers take messages too, but have to be set up for it
//! (`docs/combined-roadmap.md`, Phase 4), so there the answer is no for now.

use machine_core::msi::MessageTarget;

/// Where functions send their messages, and what tells which have come.
pub struct Messages {
    pub target: MessageTarget,
    pub take: fn() -> u32,
}

impl Messages {
    /// The error says why the guest has to do without.
    #[cfg(not(target_arch = "x86_64"))]
    pub fn new() -> Result<Self, &'static str> {
        Err("this board cannot take them on ARM yet")
    }

    #[cfg(target_arch = "x86_64")]
    pub fn new() -> Result<Self, &'static str> {
        x86::messages()
    }
}

#[cfg(target_arch = "x86_64")]
pub use x86::ring;

#[cfg(target_arch = "x86_64")]
mod x86 {
    use core::ffi::c_void;
    use core::ptr::NonNull;
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use core::time::Duration;

    use board_cpu::apic::Apic;
    use board_cpu::second;
    use machine_core::msi::{MessageTarget, SLOTS};
    use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams};
    use uefi::Status;

    /// `EFI_CPU_INTERRUPT_HANDLER`: the vector, and the registers.
    type Handler = unsafe extern "efiapi" fn(isize, *mut c_void);

    /// `EFI_CPU_ARCH_PROTOCOL` (PI specification, volume 2), as far as it is used here.
    #[repr(C)]
    #[uefi::proto::unsafe_protocol("26baccb1-6f42-11d4-bce7-0080c73c8881")]
    struct CpuArch {
        flush_data_cache: *const c_void,
        enable_interrupt: *const c_void,
        disable_interrupt: *const c_void,
        get_interrupt_state: *const c_void,
        init: *const c_void,
        register_interrupt_handler:
            unsafe extern "efiapi" fn(*mut CpuArch, isize, Option<Handler>) -> Status,
    }

    /// First vectors to try, in this order. Firmware's own are lower: its timers', and
    /// those of the old PC interrupt controller at `0x68`. The highest are left
    /// alone, where the APIC's spurious vector often is.
    const BASES: [u32; 5] = [0xA0, 0xC0, 0x80, 0x40, 0x20];

    /// The same for [`ring`], outside of all those.
    const RINGS: core::ops::Range<u32> = 0xE0..0xF0;

    /// Vectors that have come since the last [`take`], one bit each.
    static COME: AtomicU32 = AtomicU32::new(0);
    /// The first vector.
    static BASE: AtomicU32 = AtomicU32::new(0);
    /// This processor's [`Apic`].
    static REGISTERS: AtomicU64 = AtomicU64::new(0);

    /// How long the self-test waits for a vector: 10 ms, in steps of 10 us.
    const TRIES: u32 = 1000;
    const STEP: Duration = Duration::from_micros(10);

    fn apic() -> Apic {
        // SAFETY: `messages` has put it there, of this processor, which stays in its mode.
        unsafe { Apic::from_raw(REGISTERS.load(Ordering::Relaxed)) }
    }

    /// Firmware calls this with interrupts off, having saved all registers.
    unsafe extern "efiapi" fn handler(vector: isize, _registers: *mut c_void) {
        let slot = (vector as u32).wrapping_sub(BASE.load(Ordering::Relaxed));
        if slot < SLOTS as u32 {
            COME.fetch_or(1 << slot, Ordering::Relaxed);
        }
        apic().done();
    }

    /// The same for the second processor's interrupt.
    unsafe extern "efiapi" fn ring_handler(_vector: isize, _registers: *mut c_void) {
        second::rung();
        apic().done();
    }

    /// The vector by which the second processor may interrupt this one. Not one of the 32 above, and none that firmware has.
    pub fn ring() -> Result<u8, &'static str> {
        // SAFETY: as in `messages`.
        let apic = unsafe { Apic::find() }.ok_or("the local APIC is off")?;
        REGISTERS.store(apic.raw(), Ordering::Relaxed);
        let spurious = (apic.spurious()).ok_or("firmware does not use the local APIC")?;
        let cpu = find().ok_or("firmware lets nobody handle interrupts")?;
        (RINGS.into_iter())
            .find(|&vector| vector != spurious && register(cpu, vector, Some(ring_handler)))
            .map(|vector| vector as u8)
            .ok_or("firmware has no vector free")
    }

    fn take() -> u32 {
        // Asked often, and hardly ever anything there.
        match COME.load(Ordering::Relaxed) {
            0 => 0,
            _ => COME.swap(0, Ordering::Relaxed),
        }
    }

    fn find() -> Option<NonNull<CpuArch>> {
        let handle = boot::get_handle_for_protocol::<CpuArch>().ok()?;
        let params = OpenProtocolParams {
            handle,
            agent: boot::image_handle(),
            controller: None,
        };
        // SAFETY: `GetProtocol` only looks it up. Exclusive access would take it
        // from firmware.
        let mut cpu = unsafe {
            boot::open_protocol::<CpuArch>(params, OpenProtocolAttributes::GetProtocol).ok()?
        };
        cpu.get_mut().map(NonNull::from)
    }

    fn register(cpu: NonNull<CpuArch>, vector: u32, handler: Option<Handler>) -> bool {
        // SAFETY: a live protocol instance, which firmware never takes away. The handler
        // is part of this image, which never exits.
        let status = unsafe {
            (cpu.as_ref().register_interrupt_handler)(cpu.as_ptr(), vector as isize, handler)
        };
        !status.is_error()
    }

    /// Take the vectors from `base` on: all of them or none. Firmware refuses those that
    /// have a handler.
    fn take_vectors(cpu: NonNull<CpuArch>, base: u32) -> bool {
        for n in 0..SLOTS as u32 {
            if !register(cpu, base + n, Some(handler)) {
                for taken in 0..n {
                    register(cpu, base + taken, None);
                }
                return false;
            }
        }
        true
    }

    /// Send every vector to this processor. From the lowest up and back down, as one that
    /// was not acknowledged would hold up those below it.
    fn self_test(base: u32) -> bool {
        let up = 0..SLOTS as u32;
        take();
        up.clone().chain(up.rev()).all(|n| {
            apic().send_to_itself((base + n) as u8);
            let mut come = 0;
            for _ in 0..TRIES {
                come |= take();
                if come != 0 {
                    break;
                }
                boot::stall(STEP);
            }
            come == 1 << n
        })
    }

    pub fn messages() -> Result<super::Messages, &'static str> {
        // SAFETY: a UEFI application is in ring 0, with all memory at its own address.
        let apic = unsafe { Apic::find() }.ok_or("the local APIC is off")?;
        REGISTERS.store(apic.raw(), Ordering::Relaxed);
        let spurious = (apic.spurious()).ok_or("firmware does not use the local APIC")?;
        // Another command may be on its way only if firmware is at it, which it is not.
        if apic.is_sending() {
            return Err("the local APIC is busy");
        }
        let id = apic.id();
        // A message has room for eight bits, and 255 is every processor.
        if id >= 0xFF {
            return Err("this processor's number does not fit a message");
        }

        let cpu = find().ok_or("firmware lets nobody handle interrupts")?;
        let free = |base: &u32| {
            !(*base..*base + SLOTS as u32).contains(&spurious) && {
                // Before the first can come.
                BASE.store(*base, Ordering::Relaxed);
                take_vectors(cpu, *base)
            }
        };
        let base = BASES
            .into_iter()
            .find(free)
            .ok_or("firmware has no 32 vectors free")?;
        if !self_test(base) {
            // The handler stays. The one that did not come may do so yet, and firmware
            // stops the machine at a vector that nobody handles.
            return Err("an interrupt that the processor sent itself did not come");
        }
        Ok(super::Messages {
            target: MessageTarget {
                address: 0xFEE0_0000 | u64::from(id) << 12,
                data: base,
                count: SLOTS as u32,
            },
            take,
        })
    }
}
