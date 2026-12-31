//! The core's one conduit to guest memory and devices.
//!
//! Infallible by design: the machine this core serves has open bus, not
//! bus errors, at unmapped addresses (docs/cpu-core-proposal.md §4.6).
//! The MMU does refuse accesses, but records that on the side (`mmu.rs`)
//! rather than threading a result through every one of them.

use core::ptr::NonNull;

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
    /// runs no reference to the memory is live, and nothing else in the program writes to it.
    pub unsafe fn new(memory: NonNull<u8>, writable: bool) -> Self {
        HostPage {
            read: memory,
            write: writable.then_some(memory),
        }
    }

    /// The word at `at` in it, which is even.
    #[cfg(all(feature = "jit", any(target_arch = "aarch64", target_arch = "x86_64")))]
    pub(crate) fn word(&self, at: usize) -> u16 {
        assert!(at < PAGE_SIZE - 1);
        // SAFETY: both bytes are the page's, which is there as `new`'s caller has said.
        u16::from_be_bytes(unsafe { self.read.add(at).cast().read_unaligned() })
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
