//! `m68k-vp` behind the [`GuestCpu`] seam (`--cpu-core vp`,
//! `docs/cpu-core-c2.md`).

use m68k::AddressBus;
use m68k_vp::cpu::{VEC_ALINE, VEC_FLINE, VEC_ILLEGAL, VEC_TRAP};
use m68k_vp::{
    BlockCache, BlockSlot, HostPage, IrInstr, VpBus, VpCore, VpCpu, VpExit, VpRunResult,
};

use crate::bus::Bus;
use crate::cli::CpuModel;
use crate::cpu::{GuestBatchResult, GuestCpu, GuestExit, HookControl, HookCpu};

/// Translation storage: 8,192 lookup slots over 256 Ki ops.
const SLOTS: usize = 8 * 1024;
const OPS: usize = 256 * 1024;
/// Native code: 16 MB.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
const CODE_BYTES: usize = 16 * 1024 * 1024;

impl VpBus for Bus<'_> {
    #[inline]
    fn read8(&mut self, addr: u32) -> u8 {
        self.read_byte(addr)
    }
    #[inline]
    fn read16(&mut self, addr: u32) -> u16 {
        self.read_word(addr)
    }
    #[inline]
    fn read32(&mut self, addr: u32) -> u32 {
        self.read_long(addr)
    }
    #[inline]
    fn write8(&mut self, addr: u32, value: u8) {
        self.write_byte(addr, value);
    }
    #[inline]
    fn write16(&mut self, addr: u32, value: u16) {
        self.write_word(addr, value);
    }
    #[inline]
    fn write32(&mut self, addr: u32, value: u32) {
        self.write_long(addr, value);
    }
    fn fetch16(&mut self, addr: u32) -> u16 {
        self.read_immediate_word(addr)
    }
    fn interrupt_acknowledge(&mut self, level: u8) -> Option<u8> {
        match AddressBus::interrupt_acknowledge(self, level) {
            u32::MAX => None,
            vector => Some(vector as u8),
        }
    }
    fn read_control(&mut self, reg: u16) -> Option<u32> {
        self.0.read_control(reg)
    }
    fn write_control(&mut self, reg: u16, value: u32) {
        self.0.write_control(reg, value);
    }
    fn reset_devices(&mut self) {
        self.reset(machine_core::MachineBus::reset_devices);
    }
    fn resets_when_halted(&mut self) -> bool {
        self.0.resets_when_halted()
    }
    /// Through the direct map, so not when that is off: something wants to see each access then. A replay has no such map, and
    /// is only told of accesses to devices.
    fn lend_page(&mut self, addr: u32) -> Option<HostPage> {
        let page = match &self.7 {
            Some(player) => player.lend_page(&mut self.0, addr)?,
            None => self.5.as_ref()?.lend_page(addr)?,
        };
        // SAFETY: the pages of the reservation, or the player's memory, are there until the map is dropped or its
        // generation, which is never used again, changes. Only this thread writes to them, and not while the CPU runs, or the PowerPC's own,
        // by volatile and atomic accesses as the CPU's are (`docs/smp-plan.md` section 5.1).
        Some(unsafe { HostPage::new(page.memory, page.writable) })
    }
    fn lock_page(&mut self, addr: u32) -> Option<HostPage> {
        if let Some(page) = self.lend_page(addr) {
            return Some(page);
        }
        if self.7.is_some() || self.5.is_none() {
            return None;
        }
        let page = self.0.lock_page(addr)?;
        // SAFETY: the machine's own memory, which outlives the one access that this is for.
        Some(unsafe { HostPage::new(page.memory, page.writable) })
    }
    fn stand_alone(&mut self, begin: bool) {
        self.hold_ppc(begin);
    }
    fn beside_another(&self) -> bool {
        self.0.has_ppc()
    }
    #[inline(always)]
    fn map_generation(&self) -> u64 {
        if let Some(player) = &self.7 {
            return player.generation();
        }
        self.5.as_ref().map_or(0, |map| map.generation())
    }
    #[inline]
    fn take_boundary_request(&mut self) -> bool {
        AddressBus::take_boundary_request(self)
    }
}

impl HookCpu for VpCpu {
    fn pc(&self) -> u32 {
        self.pc
    }
    fn ppc(&self) -> u32 {
        self.ppc
    }
    fn dar(&self, index: usize) -> u32 {
        self.r[index]
    }
    fn int_mask(&self) -> u32 {
        u32::from(self.sys & 0x0700)
    }
    fn set_irq(&mut self, level: u8) {
        self.irq_level = level & 7;
    }
    fn sr(&self) -> u16 {
        self.state().sr()
    }
    fn take_aline_exception(&mut self, bus: &mut Bus) -> i32 {
        self.exception(bus, VEC_ALINE, self.ppc, None);
        0
    }
    fn take_fline_exception(&mut self, bus: &mut Bus) -> i32 {
        self.exception(bus, VEC_FLINE, self.ppc, None);
        0
    }
    fn take_trap_exception(&mut self, bus: &mut Bus, trap_num: u8) -> i32 {
        self.exception(bus, VEC_TRAP + (trap_num & 15), self.pc, None);
        0
    }
    fn take_bkpt_exception(&mut self, bus: &mut Bus) -> i32 {
        self.exception(bus, VEC_ILLEGAL, self.ppc, None);
        0
    }
    fn take_illegal_exception(&mut self, bus: &mut Bus) -> i32 {
        self.exception(bus, VEC_ILLEGAL, self.ppc, None);
        0
    }
}

pub struct VpGuest {
    core: VpCore<'static>,
    retired: u64,
    pending_ipl: Option<(u64, u8)>,
}

/// The one block that `--show-native` is about, or all.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
static SHOWN: std::sync::OnceLock<crate::cli::ShowNative> = std::sync::OnceLock::new();

/// Print a block for `tools/jit-listing.py`.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn show_native(block: &m68k_vp::jit::Shown) {
    if let Some(crate::cli::ShowNative::At(pc)) = SHOWN.get() {
        if *pc != block.pc {
            return;
        }
    }
    let words = |code: &[vp_jit::Unit]| {
        for unit in code {
            // 8 digits for an instruction of aarch64, and 2 for a byte.
            print!(" {unit:0n$x}", n = 2 * size_of_val(unit));
        }
        println!();
    };
    println!("NATIVE block {:08x}, physical {:08x}", block.pc, block.phys);
    print!("NATIVE begin");
    words(&block.native[..block.starts[0] as usize]);
    for (ir, native) in block.instructions() {
        print!("NATIVE 68k {:08x}", ir[0].pc);
        let at = (ir[0].pc.wrapping_sub(block.pc) / 2) as usize;
        for word in &block.source[at..][..usize::from(ir[0].len) / 2] {
            print!(" {word:04x}");
        }
        println!();
        for i in ir {
            println!("NATIVE ir {:?}", i.op);
        }
        print!("NATIVE code");
        words(native);
    }
    print!("NATIVE end");
    words(&block.native[block.starts[block.starts.len() - 1] as usize..]);
}

impl VpGuest {
    /// `units` is what the run took of its budget.
    fn batch_result(&mut self, r: VpRunResult, units: u32, bus: &mut Bus) -> GuestBatchResult {
        GuestBatchResult {
            cycles: units.min(i32::MAX as u32) as i32,
            instructions: r.instructions,
            exit: self.map_exit(r.exit, bus),
        }
    }

    fn map_exit(&mut self, exit: VpExit, bus: &mut Bus) -> GuestExit {
        let mut opcode = || self.core.cpu.last_opcode(bus);
        match exit {
            VpExit::BudgetExhausted => GuestExit::BudgetExhausted,
            VpExit::BoundaryRequested => GuestExit::BoundaryRequested,
            VpExit::Stopped => GuestExit::Stopped,
            VpExit::Aline => GuestExit::AlineTrap { opcode: opcode() },
            VpExit::Fline => GuestExit::FlineTrap { opcode: opcode() },
            VpExit::Illegal => GuestExit::IllegalInstruction { opcode: opcode() },
            VpExit::Trap(trap_num) => GuestExit::TrapInstruction { trap_num },
            VpExit::Breakpoint(bp_num) => GuestExit::Breakpoint { bp_num },
            VpExit::WatchedPc(_) => unreachable!("no watch list is passed"),
        }
    }
}

impl HookCpu for VpGuest {
    fn pc(&self) -> u32 {
        self.core.cpu.pc
    }
    fn ppc(&self) -> u32 {
        self.core.cpu.ppc
    }
    fn dar(&self, index: usize) -> u32 {
        self.core.cpu.r[index]
    }
    fn int_mask(&self) -> u32 {
        HookCpu::int_mask(self.core.cpu)
    }
    fn set_irq(&mut self, level: u8) {
        self.core.cpu.set_irq(level);
    }
    fn sr(&self) -> u16 {
        self.core.cpu.sr()
    }
    fn take_aline_exception(&mut self, bus: &mut Bus) -> i32 {
        self.core.cpu.take_aline_exception(bus)
    }
    fn take_fline_exception(&mut self, bus: &mut Bus) -> i32 {
        self.core.cpu.take_fline_exception(bus)
    }
    fn take_trap_exception(&mut self, bus: &mut Bus, trap_num: u8) -> i32 {
        self.core.cpu.take_trap_exception(bus, trap_num)
    }
    fn take_bkpt_exception(&mut self, bus: &mut Bus) -> i32 {
        self.core.cpu.take_bkpt_exception(bus)
    }
    fn take_illegal_exception(&mut self, bus: &mut Bus) -> i32 {
        self.core.cpu.take_illegal_exception(bus)
    }
}

impl GuestCpu for VpGuest {
    type Hook = VpCpu;

    fn new() -> Self {
        // One core per process, alive until exit: leaking the borrowed
        // storage is what gives the `no_std` core its `'static` lifetime.
        let cache = BlockCache::new(
            vec![BlockSlot::EMPTY; SLOTS].leak(),
            vec![IrInstr::EMPTY; OPS].leak(),
        );
        VpGuest {
            core: VpCore::new(Box::leak(Box::new(VpCpu::new())), cache),
            retired: 0,
            pending_ipl: None,
        }
    }

    /// Always a 68040, the only model there is to choose.
    fn set_cpu_model(&mut self, _: CpuModel) {}

    fn set_mmu(&mut self, on: bool) {
        self.core.cpu.set_mmu_present(on);
    }

    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    fn start_jit(
        &mut self,
        _: Option<crate::cli::ShowNative>,
        _: bool,
    ) -> Result<(), &'static str> {
        Err("--jit on needs an aarch64 or x86-64 host")
    }

    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    fn start_jit(
        &mut self,
        show: Option<crate::cli::ShowNative>,
        check: bool,
    ) -> Result<(), &'static str> {
        use m68k_vp::jit::{Checker, Jit, JitTables};
        // Leaked like the rest of the core's storage.
        let memory = vp_jit::hosted::HostedCode::new(CODE_BYTES)
            .ok_or("--jit on: this system gives no memory to run code from")?;
        let tables = JitTables::new(Box::leak(Box::new_uninit()));
        let mut jit = Jit::new(Box::leak(Box::new(memory)), tables)
            .ok_or("--jit on: too little memory to run code from, or a processor without LAHF")?;
        if let Some(only) = show {
            SHOWN.get_or_init(|| only);
            jit.show = Some(show_native);
        }
        if check {
            jit.checker = Some(Checker::new(Box::leak(Box::new_uninit())));
        }
        self.core.jit = Some(jit);
        Ok(())
    }

    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    fn run_native_exactly(&mut self, bus: &mut Bus, most: u32) -> Option<GuestBatchResult> {
        self.core.jit.as_ref()?;
        let r = self.core.run_native_exactly(bus, most);
        self.retired += u64::from(r.instructions);
        Some(self.batch_result(r, r.instructions, bus))
    }

    fn reset(&mut self, bus: &mut Bus) {
        self.core.cpu.reset(bus);
        self.retired = 0;
        self.pending_ipl = None;
    }

    fn sp(&self) -> u32 {
        self.core.cpu.r[15]
    }

    fn retired_instructions(&self) -> u64 {
        self.retired
    }

    fn queue_ipl_injection(&mut self, at_index: u64, level: u8) {
        self.pending_ipl = Some((at_index, level));
    }

    /// `cycle_budget` counts instructions: this core has no cycle model,
    /// and the CLI refuses it in cycle mode.
    fn run_for_cycles_with_hook<F>(
        &mut self,
        bus: &mut Bus,
        cycle_budget: i32,
        mut hook: F,
    ) -> GuestBatchResult
    where
        F: FnMut(&mut VpCpu, &mut Bus, i32) -> HookControl,
    {
        let budget = cycle_budget.max(0) as u32;
        let (retired, pending) = (&mut self.retired, &mut self.pending_ipl);
        let r = self.core.run_hooked(bus, budget, |cpu, bus| {
            *retired += 1;
            if let Some((_, level)) = pending.take_if(|(at, _)| *retired >= *at) {
                cpu.set_irq(level);
            }
            hook(cpu, bus, 1) == HookControl::Continue
        });
        self.batch_result(r, r.instructions, bus)
    }

    fn run_for_cycles(&mut self, bus: &mut Bus, cycle_budget: i32) -> GuestBatchResult {
        let r = self.core.run(bus, cycle_budget.max(0) as u32, &[]);
        self.retired += u64::from(r.instructions);
        self.batch_result(r, self.core.cost(r.instructions), bus)
    }

    fn report(&self) -> Option<String> {
        let line = format!(
            "cpu-core vp: {} blocks decoded, {} cache flushes, {} changed without one, TC={:#06x}",
            self.core.cache.decodes,
            self.core.cache.flushes,
            self.core.cache.stale,
            self.core.cpu.tc,
        );
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        if let Some(jit) = &self.core.jit {
            return Some(format!("{line}\njit: {:?}", jit.stats()));
        }
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use machine_core::{MachineBus, CHIP_RAM_SIZE, ROM_BASE, ROM_WINDOW_SIZE};

    const CODE: usize = 0x400;
    const HANDLER: usize = 0x600;

    /// Run at least `steps` instructions of `code`, with every exception vector up to
    /// 63 leading to `handler`, on a CPU that `set_up` has prepared.
    fn run(code: &[u16], handler: &[u16], steps: i32, set_up: impl FnOnce(&mut VpCpu)) -> VpGuest {
        let (guest, exit) = run_to_exit(code, handler, steps, set_up);
        assert!(matches!(exit, GuestExit::BudgetExhausted));
        guest
    }

    fn run_to_exit(
        code: &[u16],
        handler: &[u16],
        steps: i32,
        set_up: impl FnOnce(&mut VpCpu),
    ) -> (VpGuest, GuestExit) {
        let mut rom = vec![0u8; ROM_WINDOW_SIZE];
        for vector in 2..64 {
            rom[vector * 4..][..4].copy_from_slice(&(ROM_BASE + HANDLER as u32).to_be_bytes());
        }
        rom[..4].copy_from_slice(&0x0018_0000u32.to_be_bytes());
        rom[4..8].copy_from_slice(&(ROM_BASE + CODE as u32).to_be_bytes());
        for (at, words) in [(CODE, code), (HANDLER, handler)] {
            for (n, w) in words.iter().enumerate() {
                rom[at + 2 * n..][..2].copy_from_slice(&w.to_be_bytes());
            }
        }
        let mut chip: Box<[u8; CHIP_RAM_SIZE]> = vec![0u8; CHIP_RAM_SIZE]
            .into_boxed_slice()
            .try_into()
            .expect("the size matches");
        chip[0x11_0000..0x11_0008].copy_from_slice(&0x7FFF_0002_0012_0000u64.to_be_bytes());
        let machine = MachineBus::new(&mut chip, &rom);
        let mut bus = Bus(machine, None, false, None, None, None, None, None, None);
        let mut guest = VpGuest::new();
        guest.set_cpu_model(CpuModel::M68040);
        guest.set_mmu(true);
        guest.reset(&mut bus);
        set_up(guest.core.cpu);
        let r = guest.run_for_cycles(&mut bus, steps);
        (guest, r.exit)
    }

    /// A 68030's MMU instruction is a Line-F here, and touches nothing.
    #[test]
    fn a_pmove_takes_the_line_f_trap() {
        let mut guest = None;
        for sys in [0x2700, 0] {
            let (g, exit) = run_to_exit(&[0xF010, 0x4800], &[], 1, |cpu| {
                cpu.r[8] = 0x11_0000;
                cpu.srp = 0x10_0000;
                cpu.isp = cpu.r[15];
                cpu.sys = sys;
            });
            assert!(matches!(exit, GuestExit::FlineTrap { opcode: 0xF010 }));
            let cpu = &g.core.cpu;
            assert_eq!((cpu.srp, cpu.tc), (0x10_0000, 0));
            assert_eq!(cpu.ppc, ROM_BASE + CODE as u32);
            guest = Some(g);
        }
        assert_eq!(guest.map(|g| g.retired), Some(0));
    }

    /// What a 68040 leaves to software runs here too, and leaves its
    /// exception for the next floating-point instruction.
    #[test]
    fn fsin_holds_its_exception() {
        let code = [
            0xF23C, 0x4000, 0x0000, 0x0001, // FMOVE.L #1,FP0
            0xF23C, 0x9000, 0x0000, 0x0200, // FMOVE.L #$200,FPCR: INEX2
            0xF200, 0x008E, // FSIN.X FP0,FP1
            0x7E01, // MOVEQ #1,D7
            0xF201, 0x6480, // FMOVE.S FP1,D1, which is interrupted
            0x7E02, // MOVEQ #2,D7
        ];
        let handler = [
            0xF327, // FSAVE -(A7)
            0x2017, // MOVE.L (A7),D0
            0xF23C, 0x9000, 0x0000, 0x0000, // FMOVE.L #0,FPCR
            0xF201, 0x6480, // FMOVE.S FP1,D1
            0x60FE, // BRA.S *
        ];
        let guest = run(&code, &handler, 9, |_| {});
        let cpu = &guest.core.cpu;
        assert_eq!((cpu.r[7], cpu.r[0]), (1, 0x4160_0000));
        assert_eq!(cpu.r[1], 1f32.sin().to_bits());
        assert_eq!(cpu.fpu.fpiar, ROM_BASE + HANDLER as u32 + 12);
    }
}
