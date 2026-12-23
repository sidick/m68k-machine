//! The core's one conduit to guest memory and devices.
//!
//! Infallible by design: the machine this core serves has open bus, not
//! bus errors, at unmapped addresses (docs/cpu-core-proposal.md §4.6), so
//! there is no fault path to thread through every access.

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

    /// The RESET instruction's external reset line.
    fn reset_devices(&mut self) {}

    /// Polled at block boundaries: the host wants control back.
    fn take_boundary_request(&mut self) -> bool {
        false
    }
}
