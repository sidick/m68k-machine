//! The pinned `m68k-rs` fork.

use m68k::{AddressBus, CpuCore, CpuType, CycleBatchControl, CycleBatchExit};

use machine_core::MachineBus;

use crate::{Bus, Exit, JitReport, Ran, Retired, Trap};

impl AddressBus for Bus<'_> {
    fn read_byte(&mut self, address: u32) -> u8 {
        self.read(address, |bus| bus.read_byte(address))
    }
    fn read_word(&mut self, address: u32) -> u16 {
        self.read(address, |bus| bus.read_word(address))
    }
    fn read_long(&mut self, address: u32) -> u32 {
        self.read(address, |bus| bus.read_long(address))
    }
    fn write_byte(&mut self, address: u32, value: u8) {
        self.write(address, |bus| bus.write_byte(address, value));
    }
    fn write_word(&mut self, address: u32, value: u16) {
        self.write(address, |bus| bus.write_word(address, value));
    }
    fn write_long(&mut self, address: u32, value: u32) {
        self.write(address, |bus| bus.write_long(address, value));
    }
    fn reset_devices(&mut self) {
        self.reset(MachineBus::reset_devices_after_prefetch);
    }
    fn read_immediate_word(&mut self, address: u32) -> u16 {
        match self.0.prefetched_word(address) {
            Some(word) => word,
            None => self.read_word(address),
        }
    }
    fn take_boundary_request(&mut self) -> bool {
        self.boundary_request()
    }
}

/// This core needs none of the caller's memory (but does need an allocator).
pub struct Storage;

impl Storage {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        Storage
    }
}

pub struct Cpu(CpuCore);

impl Cpu {
    pub const NAME: &'static str = "m68k-rs";

    pub fn new(_: &mut Storage) -> Self {
        let mut cpu = CpuCore::new();
        cpu.set_cpu_type(CpuType::M68040);
        Cpu(cpu)
    }

    /// As the other core's, but there is none here.
    pub fn start_jit(
        &mut self,
        _: &mut dyn vp_jit::CodeMemory,
        _check: bool,
    ) -> Result<(), &'static str> {
        Err("this CPU core has no JIT")
    }

    pub fn jit_report(&self) -> Option<JitReport> {
        None
    }

    pub fn reset(&mut self, bus: &mut Bus) {
        self.0.reset(bus);
    }

    pub fn pc(&self) -> u32 {
        self.0.pc
    }

    /// Where the instruction last run, or the one that trapped, was.
    pub fn ppc(&self) -> u32 {
        self.0.ppc
    }

    pub fn sp(&self) -> u32 {
        self.0.sp()
    }

    pub fn d(&self, n: usize) -> u32 {
        self.0.d(n)
    }

    /// Whether SR masks every interrupt level but 7.
    pub fn all_masked(&self) -> bool {
        self.0.int_mask & 0x0700 == 0x0700
    }

    pub fn set_irq(&mut self, level: u8) {
        self.0.set_irq(level);
    }

    /// Run for about `clocks`, calling `hook` after each instruction, which
    /// advances the machine and returns whether to go on. The interrupt
    /// level is taken from the bus after it.
    pub fn run(
        &mut self,
        bus: &mut Bus,
        clocks: u32,
        mut hook: impl FnMut(&mut Bus, Retired) -> bool,
    ) -> Exit {
        let budget = clocks.min(i32::MAX as u32) as i32;
        let r = self.0.run_for_cycles_with_hook(bus, budget, |cpu, bus, c| {
            let go_on = hook(
                bus,
                Retired {
                    ppc: cpu.ppc,
                    pc: cpu.pc,
                    clocks: c.max(0) as u32,
                    instructions: 1,
                },
            );
            cpu.set_irq(bus.0.pending_irq_level());
            if go_on {
                CycleBatchControl::Continue
            } else {
                CycleBatchControl::Return
            }
        });
        exit(r.exit)
    }

    /// Run without a hook for about `budget` cycles, or until a device access
    /// has changed the interrupt level. The caller sets that level and
    /// advances the machine.
    pub fn run_free(&mut self, bus: &mut Bus, budget: u32) -> Ran {
        let r = self
            .0
            .run_for_cycles(bus, budget.min(i32::MAX as u32) as i32);
        Ran {
            instructions: r.instructions,
            units: r.cycles.max(0) as u32,
            exit: exit(r.exit),
        }
    }

    /// Enter the guest's handler for a trap that `run` returned.
    pub fn take(&mut self, bus: &mut Bus, trap: Trap) {
        match trap {
            Trap::Aline => self.0.take_aline_exception(bus),
            Trap::Fline => self.0.take_fline_exception(bus),
            Trap::Trap(n) => self.0.take_trap_exception(bus, n),
            Trap::Breakpoint => self.0.take_bkpt_exception(bus),
            Trap::Illegal => self.0.take_illegal_exception(bus),
        };
    }
}

fn exit(exit: CycleBatchExit) -> Exit {
    match exit {
        CycleBatchExit::BudgetExhausted | CycleBatchExit::BoundaryRequested => Exit::Continue,
        CycleBatchExit::Stopped => Exit::Stopped,
        CycleBatchExit::AlineTrap { .. } => Exit::Trap(Trap::Aline),
        CycleBatchExit::FlineTrap { .. } => Exit::Trap(Trap::Fline),
        CycleBatchExit::TrapInstruction { trap_num } => Exit::Trap(Trap::Trap(trap_num)),
        CycleBatchExit::Breakpoint { .. } => Exit::Trap(Trap::Breakpoint),
        CycleBatchExit::IllegalInstruction { .. } => Exit::Trap(Trap::Illegal),
    }
}
