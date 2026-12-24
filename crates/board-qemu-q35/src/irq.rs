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
mod x86 {
    use core::arch::asm;
    use core::ffi::c_void;
    use core::ptr::{read_volatile, write_volatile, NonNull};
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};
    use core::time::Duration;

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

    /// Vectors that have come since the last [`take`], one bit each.
    static COME: AtomicU32 = AtomicU32::new(0);
    /// The first vector.
    static BASE: AtomicU32 = AtomicU32::new(0);
    /// Where the APIC's registers are, or 0 if they are MSRs (x2APIC).
    static REGISTERS: AtomicU64 = AtomicU64::new(0);

    const MSR_APIC_BASE: u32 = 0x1B;
    const APIC_BASE_X2: u64 = 1 << 10;
    const APIC_BASE_ON: u64 = 1 << 11;
    const APIC_BASE_ADDRESS: u64 = 0x000F_FFFF_FFFF_F000;
    /// Register `r` is MSR `MSR_X2APIC + r / 16`.
    const MSR_X2APIC: u32 = 0x800;

    const APIC_ID: u32 = 0x20;
    const APIC_EOI: u32 = 0xB0;
    const APIC_SPURIOUS: u32 = 0xF0;
    const APIC_SPURIOUS_ON: u32 = 1 << 8;
    const APIC_COMMAND: u32 = 0x300;
    const APIC_COMMAND_BUSY: u32 = 1 << 12;
    /// Fixed delivery, asserted, to this processor itself.
    const APIC_COMMAND_SELF: u32 = 1 << 18 | 1 << 14;

    /// How long the self-test waits for a vector: 10 ms, in steps of 10 us.
    const TRIES: u32 = 1000;
    const STEP: Duration = Duration::from_micros(10);

    fn read_msr(msr: u32) -> u64 {
        let (low, high): (u32, u32);
        // SAFETY: only for the MSRs above, which every x86-64 processor has (those of the
        // x2APIC once it is on).
        unsafe {
            asm!("rdmsr", in("ecx") msr, out("eax") low, out("edx") high,
                options(nomem, nostack, preserves_flags));
        }
        u64::from(high) << 32 | u64::from(low)
    }

    fn write_msr(msr: u32, value: u32) {
        // SAFETY: as in `read_msr`. Not `nomem`: what was stored before must stay before.
        unsafe {
            asm!("wrmsr", in("ecx") msr, in("eax") value, in("edx") 0,
                options(nostack, preserves_flags));
        }
    }

    fn read_apic(register: u32) -> u32 {
        match REGISTERS.load(Ordering::Relaxed) {
            0 => read_msr(MSR_X2APIC + register / 16) as u32,
            // SAFETY: the APIC's own registers, at the address it gives, which UEFI maps
            // to itself.
            base => unsafe { read_volatile((base + u64::from(register)) as *const u32) },
        }
    }

    fn write_apic(register: u32, value: u32) {
        match REGISTERS.load(Ordering::Relaxed) {
            0 => write_msr(MSR_X2APIC + register / 16, value),
            // SAFETY: as in `read_apic`.
            base => unsafe { write_volatile((base + u64::from(register)) as *mut u32, value) },
        }
    }

    /// Firmware calls this with interrupts off, having saved all registers.
    unsafe extern "efiapi" fn handler(vector: isize, _registers: *mut c_void) {
        let slot = (vector as u32).wrapping_sub(BASE.load(Ordering::Relaxed));
        if slot < SLOTS as u32 {
            COME.fetch_or(1 << slot, Ordering::Relaxed);
        }
        write_apic(APIC_EOI, 0);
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
            write_apic(APIC_COMMAND, APIC_COMMAND_SELF | (base + n));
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
        let apic = read_msr(MSR_APIC_BASE);
        if apic & APIC_BASE_ON == 0 {
            return Err("the local APIC is off");
        }
        let x2 = apic & APIC_BASE_X2 != 0;
        let registers = if x2 { 0 } else { apic & APIC_BASE_ADDRESS };
        REGISTERS.store(registers, Ordering::Relaxed);
        let spurious = read_apic(APIC_SPURIOUS);
        if spurious & APIC_SPURIOUS_ON == 0 {
            return Err("firmware does not use the local APIC");
        }
        // Another command may be on its way only if firmware is at it, which it is not.
        if !x2 && read_apic(APIC_COMMAND) & APIC_COMMAND_BUSY != 0 {
            return Err("the local APIC is busy");
        }
        let id = if x2 {
            read_apic(APIC_ID)
        } else {
            read_apic(APIC_ID) >> 24
        };
        // A message has room for eight bits, and 255 is every processor.
        if id >= 0xFF {
            return Err("this processor's number does not fit a message");
        }

        let cpu = find().ok_or("firmware lets nobody handle interrupts")?;
        let free = |base: &u32| {
            !(*base..*base + SLOTS as u32).contains(&(spurious & 0xFF)) && {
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
