//! `m68k-vp`, the project's own core.

use core::mem::MaybeUninit;

use m68k_vp::cpu::{VEC_ALINE, VEC_FLINE, VEC_ILLEGAL, VEC_TRAP};
use m68k_vp::jit::{Checker, Jit, JitTables};
use m68k_vp::{BlockCache, BlockSlot, HostPage, IrInstr, VpBus, VpCore, VpCpu, VpExit};

use machine_core::MachineBus;
use vp_jit::CodeMemory;

use crate::{Bus, Exit, JitReport, Ran, Retired, Trap};

impl VpBus for Bus<'_> {
    #[inline]
    fn read8(&mut self, addr: u32) -> u8 {
        self.read(addr, |bus| bus.read_byte(addr))
    }
    #[inline]
    fn read16(&mut self, addr: u32) -> u16 {
        self.read(addr, |bus| bus.read_word(addr))
    }
    #[inline]
    fn read32(&mut self, addr: u32) -> u32 {
        self.read(addr, |bus| bus.read_long(addr))
    }
    #[inline]
    fn write8(&mut self, addr: u32, value: u8) {
        self.write(addr, |bus| bus.write_byte(addr, value));
    }
    #[inline]
    fn write16(&mut self, addr: u32, value: u16) {
        self.write(addr, |bus| bus.write_word(addr, value));
    }
    #[inline]
    fn write32(&mut self, addr: u32, value: u32) {
        self.write(addr, |bus| bus.write_long(addr, value));
    }
    fn reset_devices(&mut self) {
        self.reset(MachineBus::reset_devices);
    }
    fn lend_page(&mut self, addr: u32) -> Option<HostPage> {
        let page = self.0.lend_page(addr)?;
        // SAFETY: `MachineBus` lends whole pages of what it borrows for longer than it lives, says so with a number
        // that is never used again, and has no reference to them while the CPU runs. (A PC's disk or
        // network card may write there meanwhile, as it does on any computer: a driver waits for it to say
        // that it is done.)
        Some(unsafe { HostPage::new(page.memory, page.writable) })
    }
    #[inline(always)]
    fn map_generation(&self) -> u64 {
        self.0.map_generation()
    }
    #[inline]
    fn take_boundary_request(&mut self) -> bool {
        self.boundary_request()
    }
}

/// The core has no cycle model, so the machine's clocks come from a fixed
/// rate: `machine-hosted --cpu-speed fixed`'s, which is what m68k-rs's cycle
/// counts average over a Kickstart boot (`docs/deterministic-mode.md`).
const INSTRUCTIONS_PER_LINE: u32 = 424;
const CLOCKS_PER_LINE: u32 =
    machine_core::chipset::PAL_COLOUR_CLOCKS_PER_LINE * machine_core::CPU_CLOCKS_PER_COLOUR_CLOCK;

/// Translation storage, as large as `machine-hosted`'s.
const SLOTS: usize = 8 * 1024;
const OPS: usize = 256 * 1024;

/// Too large for a stack, the CPU's own state included: make it a `static`. Uninitialised, so that costs
/// the image nothing.
pub struct Storage {
    cpu: MaybeUninit<VpCpu>,
    slots: [MaybeUninit<BlockSlot>; SLOTS],
    ops: [MaybeUninit<IrInstr>; OPS],
    jit: JitStorage,
}

/// Untouched without a JIT.
struct JitStorage {
    tables: MaybeUninit<JitTables>,
    checker: MaybeUninit<Checker>,
}

impl Storage {
    #[allow(clippy::new_without_default)]
    pub const fn new() -> Self {
        Storage {
            cpu: MaybeUninit::uninit(),
            slots: [const { MaybeUninit::uninit() }; SLOTS],
            ops: [const { MaybeUninit::uninit() }; OPS],
            jit: JitStorage {
                tables: MaybeUninit::uninit(),
                checker: MaybeUninit::uninit(),
            },
        }
    }
}

fn fill<T: Copy>(storage: &mut [MaybeUninit<T>], value: T) -> &mut [T] {
    for slot in storage.iter_mut() {
        slot.write(value);
    }
    // SAFETY: every element was just written, and `MaybeUninit<T>` has the
    // layout of `T`.
    unsafe { &mut *(storage as *mut [MaybeUninit<T>] as *mut [T]) }
}

/// Copied from the image, and never on the stack: a debug build of the UEFI board has a few KB of that left here.
fn start(cpu: &mut MaybeUninit<VpCpu>) -> &mut VpCpu {
    const NEW: &VpCpu = &VpCpu::new();
    // SAFETY: `cpu` has room for one, and `VpCpu` owns nothing, so a copy of its bytes is a second one.
    unsafe {
        cpu.as_mut_ptr().copy_from_nonoverlapping(NEW, 1);
        cpu.assume_init_mut()
    }
}

pub struct Cpu<'a> {
    core: VpCore<'a>,
    /// Clocks owed to the machine, in units of 1/INSTRUCTIONS_PER_LINE.
    owed: u32,
    /// Until there is a JIT.
    room: Option<&'a mut JitStorage>,
    /// Instructions run since there is one.
    instructions: u64,
    /// Where the last piece of `run_natively` ended.
    piece_end: Option<u32>,
}

/// With a JIT, how much of its budget the CPU may use before the machine moves on: half a raster line's instructions.
const NATIVE_CHUNK: u32 = INSTRUCTIONS_PER_LINE / 2;

impl<'a> Cpu<'a> {
    pub const NAME: &'static str = "m68k-vp";

    pub fn new(storage: &'a mut Storage) -> Self {
        let slots = fill(&mut storage.slots, BlockSlot::EMPTY);
        let ops = fill(&mut storage.ops, IrInstr::EMPTY);
        let core = VpCore::new(start(&mut storage.cpu), BlockCache::new(slots, ops));
        core.cpu.set_mmu_present(true);
        Cpu {
            core,
            owed: 0,
            room: Some(&mut storage.jit),
            instructions: 0,
            piece_end: None,
        }
    }

    /// Run hot code as native code in `memory` from here on (docs/jit-plan.md). With `check` each block is first tried out against
    /// the interpreter, on memory of its own.
    pub fn start_jit(
        &mut self,
        memory: &'a mut dyn CodeMemory,
        check: bool,
    ) -> Result<(), &'static str> {
        let room = self.room.take().ok_or("it runs already")?;
        let mut jit = Jit::new(memory, JitTables::new(&mut room.tables))
            .ok_or("there is too little memory, or the processor lacks an instruction (LAHF)")?;
        if check {
            jit.checker = Some(Checker::new(&mut room.checker));
        }
        self.core.jit = Some(jit);
        Ok(())
    }

    /// `None` without a JIT.
    pub fn jit_report(&self) -> Option<JitReport> {
        let stats = self.core.jit.as_ref()?.stats();
        Some(JitReport {
            blocks: stats.blocks,
            instructions: self.instructions,
            native: stats.instructions,
            checks: stats.checks,
            wrong: stats.wrong,
            first_wrong: stats.first_wrong,
        })
    }

    pub fn reset(&mut self, bus: &mut Bus) {
        self.core.cpu.reset(bus);
    }

    pub fn pc(&self) -> u32 {
        self.core.cpu.pc
    }

    /// Where the instruction last run, or the one that trapped, was.
    pub fn ppc(&self) -> u32 {
        self.core.cpu.ppc
    }

    pub fn sp(&self) -> u32 {
        self.core.cpu.r[15]
    }

    pub fn d(&self, n: usize) -> u32 {
        self.core.cpu.r[n & 7]
    }

    /// Whether SR masks every interrupt level but 7.
    pub fn all_masked(&self) -> bool {
        self.core.cpu.sys & 0x0700 == 0x0700
    }

    pub fn set_irq(&mut self, level: u8) {
        self.core.cpu.irq_level = level & 7;
    }

    /// Run for about `clocks`, calling `hook` after each instruction, which
    /// advances the machine and returns whether to go on. The interrupt
    /// level is taken from the bus after it.
    ///
    /// With a JIT it is called after some hundred instructions at most, and once for all of them.
    pub fn run(
        &mut self,
        bus: &mut Bus,
        clocks: u32,
        mut hook: impl FnMut(&mut Bus, Retired) -> bool,
    ) -> Exit {
        let budget = u64::from(clocks) * u64::from(INSTRUCTIONS_PER_LINE);
        let budget = budget.div_ceil(u64::from(CLOCKS_PER_LINE)) as u32;
        if self.core.jit.is_some() {
            return self.run_natively(bus, budget, hook);
        }
        let owed = &mut self.owed;
        let r = self.core.run_hooked(bus, budget, |cpu, bus| {
            let clocks = clocks_of(1, owed);
            let go_on = hook(
                bus,
                Retired {
                    ppc: cpu.ppc,
                    pc: cpu.pc,
                    clocks,
                    instructions: 1,
                },
            );
            cpu.irq_level = bus.0.pending_irq_level() & 7;
            go_on
        });
        exit(r.exit)
    }

    fn run_natively(
        &mut self,
        bus: &mut Bus,
        budget: u32,
        mut hook: impl FnMut(&mut Bus, Retired) -> bool,
    ) -> Exit {
        let mut left = budget;
        while left != 0 {
            let mut ran = self.run_free(bus, left.min(NATIVE_CHUNK));
            // Native code does not say where its last instruction was. If two pieces end at one place, the interpreter
            // does the next, and `Retired` says truly whether that goes to itself.
            if ran.exit == Exit::Continue && self.piece_end == Some(self.pc()) {
                let r = self.core.run_hooked(bus, 1, |_, _| false);
                self.instructions += u64::from(r.instructions);
                ran.instructions += r.instructions;
                ran.exit = exit(r.exit);
            }
            self.piece_end = Some(self.pc());
            left = left.saturating_sub(ran.instructions);
            let mut go_on = true;
            if ran.instructions != 0 {
                let retired = Retired {
                    ppc: self.ppc(),
                    pc: self.pc(),
                    clocks: clocks_of(ran.instructions, &mut self.owed),
                    instructions: ran.instructions,
                };
                go_on = hook(bus, retired);
            }
            self.set_irq(bus.0.pending_irq_level());
            if ran.exit != Exit::Continue || !go_on {
                return ran.exit;
            }
        }
        Exit::Continue
    }

    /// Run without a hook until about `budget` instructions have retired, or a
    /// device access has changed the interrupt level. The caller sets that
    /// level and advances the machine.
    pub fn run_free(&mut self, bus: &mut Bus, budget: u32) -> Ran {
        let r = self.core.run(bus, budget, &[]);
        self.instructions += u64::from(r.instructions);
        Ran {
            instructions: r.instructions,
            units: self.core.cost(r.instructions),
            exit: exit(r.exit),
        }
    }

    /// Enter the guest's handler for a trap that `run` returned.
    pub fn take(&mut self, bus: &mut Bus, trap: Trap) {
        let cpu = &mut self.core.cpu;
        let (vector, pc) = match trap {
            Trap::Aline => (VEC_ALINE, cpu.ppc),
            Trap::Fline => (VEC_FLINE, cpu.ppc),
            Trap::Trap(n) => (VEC_TRAP + (n & 15), cpu.pc),
            Trap::Breakpoint | Trap::Illegal => (VEC_ILLEGAL, cpu.ppc),
        };
        cpu.exception(bus, vector, pc, None);
    }
}

/// The guest clocks that `instructions` take. What is left over is owed.
#[inline(always)]
fn clocks_of(instructions: u32, owed: &mut u32) -> u32 {
    *owed += instructions * CLOCKS_PER_LINE;
    let clocks = *owed / INSTRUCTIONS_PER_LINE;
    *owed %= INSTRUCTIONS_PER_LINE;
    clocks
}

fn exit(exit: VpExit) -> Exit {
    match exit {
        VpExit::BudgetExhausted | VpExit::BoundaryRequested => Exit::Continue,
        VpExit::Stopped => Exit::Stopped,
        VpExit::Aline => Exit::Trap(Trap::Aline),
        VpExit::Fline => Exit::Trap(Trap::Fline),
        VpExit::Trap(n) => Exit::Trap(Trap::Trap(n)),
        VpExit::Breakpoint(_) => Exit::Trap(Trap::Breakpoint),
        VpExit::Illegal => Exit::Trap(Trap::Illegal),
        VpExit::WatchedPc(_) => unreachable!("no watch list is given"),
    }
}
