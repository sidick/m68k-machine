//! The core's one conduit to guest memory and devices.
//!
//! Infallible by design: the machine this core serves has open bus, not
//! bus errors, at unmapped addresses (docs/cpu-core-proposal.md §4.6).
//! The MMU does refuse accesses, but records that on the side (`mmu.rs`)
//! rather than threading a result through every one of them.

use core::ptr::NonNull;
use core::sync::atomic::{fence, AtomicU16, AtomicU32, AtomicU8, Ordering::SeqCst};

/// What [`VpBus::lend_page`] lends at a time.
pub const PAGE_SIZE: usize = 4096;

/// A page of guest memory that the core may use without asking the bus.
#[derive(Clone, Copy, Debug)]
pub struct HostPage {
    pub(crate) read: NonNull<u8>,
    pub(crate) write: Option<NonNull<u8>>,
}

impl HostPage {
    /// # Safety
    ///
    /// `memory` has [`PAGE_SIZE`] bytes that may be read, and written if `writable`. That holds, and what is there
    /// is what the bus would find at the page's address, until [`VpBus::map_generation`] gives another
    /// number. No bus that a core is ever run with may give the same number for another map. While the core
    /// runs no reference to the memory is live. What else writes to it then does so with volatile or atomic accesses,
    /// or is not of this program.
    pub unsafe fn new(memory: NonNull<u8>, writable: bool) -> Self {
        HostPage {
            read: memory,
            write: writable.then_some(memory),
        }
    }

    /// `TAS` of the byte at `at` in it: what was there, and the top bit is set. One operation of the host's, as another
    /// processor may have the same lock.
    fn tas(&self, at: usize) -> Option<u8> {
        assert!(at < PAGE_SIZE);
        // SAFETY: the byte is the page's, which is there as `new`'s caller has said.
        let old =
            unsafe { AtomicU8::from_ptr(self.write?.add(at).as_ptr()) }.fetch_or(0x80, SeqCst);
        // On aarch64 a plain load after it could still come before the store.
        fence(SeqCst);
        Some(old)
    }

    /// `CAS` of `size` bytes at `at` in it: what was there. `None` if the host has no such operation for that address.
    fn cas(&self, at: usize, size: u32, want: u32, new: u32) -> Option<u32> {
        assert!(at + size as usize <= PAGE_SIZE);
        // SAFETY: as above.
        let p = unsafe { self.write?.add(at) };
        // Two that are equal are so in either order of bytes.
        macro_rules! exchange {
            ($int:ty, $atomic:ty) => {{
                let p = p.cast::<$int>();
                if !p.is_aligned() {
                    return None;
                }
                let (want, new) = ((want as $int).to_be(), (new as $int).to_be());
                // SAFETY: as above, and it is aligned.
                let at = unsafe { <$atomic>::from_ptr(p.as_ptr()) };
                let (Ok(old) | Err(old)) = at.compare_exchange(want, new, SeqCst, SeqCst);
                <$int>::from_be(old) as u32
            }};
        }
        let old = match size {
            1 => exchange!(u8, AtomicU8),
            2 => exchange!(u16, AtomicU16),
            _ => exchange!(u32, AtomicU32),
        };
        fence(SeqCst);
        Some(old)
    }

    /// The word at `at` in it, which is even.
    #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
    pub(crate) fn word(&self, at: usize) -> u16 {
        assert!(at < PAGE_SIZE - 1);
        // SAFETY: both bytes are the page's, which is there as `new`'s caller has said.
        u16::from_be_bytes(unsafe { self.read.add(at).cast().read_volatile() })
    }
}

/// Guest address space as the core sees it. All values are big-endian at
/// the guest level and native in the arguments; addresses may be unaligned.
pub trait VpBus {
    fn read8(&mut self, addr: u32) -> u8;
    fn read16(&mut self, addr: u32) -> u16;
    fn read32(&mut self, addr: u32) -> u32;
    fn write8(&mut self, addr: u32, value: u8);
    fn write16(&mut self, addr: u32, value: u16);
    fn write32(&mut self, addr: u32, value: u32);

    /// Instruction-stream read. Only the decoder calls this, once per
    /// block decode rather than once per execution.
    fn fetch16(&mut self, addr: u32) -> u16 {
        self.read16(addr)
    }

    /// Interrupt acknowledge: the vector number to take, or `None` for
    /// the autovector of `level`.
    fn interrupt_acknowledge(&mut self, level: u8) -> Option<u8> {
        let _ = level;
        None
    }

    /// MOVEC from a control register that the 68040 does not have, but the
    /// machine around it. `None`: neither has it.
    fn read_control(&mut self, reg: u16) -> Option<u32> {
        let _ = reg;
        None
    }

    /// MOVEC to such a register, one that can be read.
    fn write_control(&mut self, reg: u16, value: u32) {
        let _ = (reg, value);
    }

    /// The RESET instruction's external reset line.
    fn reset_devices(&mut self) {}

    /// The processor has halted on a double bus fault. True: the machine resets it, instead of leaving
    /// it so.
    fn resets_when_halted(&mut self) -> bool {
        false
    }

    /// The page with `addr` in it, if it is plain memory: no device sees what is read or written there. The core
    /// takes it for accesses, not for the instruction stream, and only with translation on.
    fn lend_page(&mut self, addr: u32) -> Option<HostPage> {
        let _ = addr;
        None
    }

    /// Whether another processor has the same memory. `NOP` then puts this one's accesses in order, as far as it can see them
    /// (`docs/smp-plan.md` section 5.2). It is always the same answer.
    fn beside_another(&self) -> bool {
        false
    }

    /// A page that `TAS` and `CAS` may use in the same way: also one where the machine sees accesses, if it is memory all
    /// the same and the machine has taken note of this one.
    fn lock_page(&mut self, addr: u32) -> Option<HostPage> {
        self.lend_page(addr)
    }

    /// `TAS` in one operation, which another processor cannot come between: what was there. `None` if that is not
    /// possible and nothing was done. Then the core reads and writes, as it does with a device.
    fn tas(&mut self, addr: u32) -> Option<u8> {
        self.lock_page(addr)?.tas(addr as usize % PAGE_SIZE)
    }

    /// `CAS` in one operation: `new` is stored in the `size` bytes at `addr`, if they are `want`. What was
    /// there, or `None`, as for [`VpBus::tas`]. Only asked if `addr` is a multiple of `size`.
    fn cas(&mut self, addr: u32, size: u32, want: u32, new: u32) -> Option<u32> {
        let page = self.lock_page(addr)?;
        page.cas(addr as usize % PAGE_SIZE, size, want, new)
    }

    /// The core does a locked operation by reading and then writing, as the host has none for it: `CAS2`, one that is not aligned, or one in
    /// a device. Another processor has to stand still from `true` until `false`.
    fn stand_alone(&mut self, begin: bool) {
        let _ = begin;
    }

    /// Which memory map this is. A change takes back every page lent. The top bit is for [`crate::VpMemory`].
    fn map_generation(&self) -> u64 {
        0
    }

    /// Polled at block boundaries: the host wants control back.
    fn take_boundary_request(&mut self) -> bool {
        false
    }

    // The rest is between the core and its MMU, which is a `VpBus` in
    // front of the host's. A host leaves these alone.

    /// Decoding starts at `pc`; false ends the block before it.
    #[doc(hidden)]
    fn fetch_begin(&mut self, _pc: u32, _first: bool) -> bool {
        true
    }
    /// Whether every word of the instruction just decoded was available.
    #[doc(hidden)]
    fn fetch_ok(&mut self) -> bool {
        true
    }
    #[doc(hidden)]
    fn set_supervisor(&mut self, _on: bool) {}
    /// From here a fault is a double fault.
    #[doc(hidden)]
    fn begin_exception(&mut self) {}
    /// The rest of this instruction is a locked read-modify-write.
    #[doc(hidden)]
    fn lock(&mut self) {}
    /// MOVES: use this function code instead of the CPU state's.
    #[doc(hidden)]
    fn set_space(&mut self, _fc: Option<u8>) {}
    /// The instruction read `value` from the `size` bytes at `addr` and is
    /// about to write there, or over part of it.
    #[doc(hidden)]
    fn note_operand(&mut self, _addr: u32, _size: u32, _value: u64) {}
    /// Store the low `size` bytes (3 or 5) of `value`: all but the last
    /// byte in one access, then that.
    #[doc(hidden)]
    fn write_odd(&mut self, addr: u32, size: u32, value: u64) {
        if size == 3 {
            self.write16(addr, (value >> 8) as u16);
        } else {
            self.write32(addr, (value >> 8) as u32);
        }
        self.write8(addr.wrapping_add(size - 1), value as u8);
    }
    /// An access of the current instruction was refused, so everything it
    /// has read since is meaningless.
    #[doc(hidden)]
    fn faulted(&self) -> bool {
        false
    }
    /// RTE to `pc` with the stack at `sp`, from an access error if `fault`.
    /// `absorbed` is the address of a write that its handler disposed of.
    #[doc(hidden)]
    fn restart(&mut self, _sup: bool, _pc: u32, _sp: u32, _fault: bool, _absorbed: Option<u32>) {}
    /// PTEST, as the MMUSR value. Without translation an address is its
    /// own resident page.
    #[doc(hidden)]
    fn ptest(&mut self, addr: u32, _fc: u8, _write: bool) -> u32 {
        addr & !0xFFF | 1
    }
}
