//! `m68k-vp` behind the [`GuestCpu`] seam (`--cpu-core vp`,
//! `docs/cpu-core-c2.md`).
//!
//! The core surfaces an instruction it does not implement (what a 68040
//! leaves to its floating-point software package, CAS2, 030-form PMMU
//! probes) with its state untouched. This adapter lends that state to an
//! m68k-rs core that otherwise sits idle, runs the one instruction there, and
//! counts it by opcode family, so what is still missing is measured rather
//! than guessed.

use std::collections::BTreeMap;

use m68k::core::memory::LinearMemoryBus;
use m68k::core::types::StepResult;
use m68k::AddressBus;
use m68k_vp::cpu::{SR_S, VEC_ALINE, VEC_FLINE, VEC_ILLEGAL, VEC_TRAP};
use m68k_vp::fpu::{Fpu, X80};
use m68k_vp::{BlockCache, BlockSlot, IrInstr, VpBus, VpCore, VpCpu, VpExit};

use crate::bus::Bus;
use crate::cli::CpuModel;
use crate::cpu::{GuestBatchResult, GuestCpu, GuestExit, HookControl, HookCpu};

/// Translation storage: 8,192 lookup slots over 256 Ki ops.
const SLOTS: usize = 8 * 1024;
const OPS: usize = 256 * 1024;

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
    fn reset_devices(&mut self) {
        AddressBus::reset_devices(self);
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
    /// Executes what `core` surfaces as unimplemented.
    aux: Box<m68k::CpuCore>,
    called_out: BTreeMap<u16, u64>,
    retired: u64,
    pending_ipl: Option<(u64, u8)>,
}

fn lend_fpu(fpu: &Fpu, aux: &mut m68k::CpuCore) {
    for (to, from) in aux.fpr.iter_mut().zip(&fpu.fp) {
        (to.sign_exp, to.mantissa) = (from.se, from.mant);
    }
    (aux.fpcr, aux.fpsr, aux.fpiar) = (fpu.fpcr, fpu.fpsr, fpu.fpiar);
    aux.fpu_just_reset = fpu.null;
    // The core has already dealt with an exception held from before.
    aux.fpu_040 = Default::default();
}

/// Take the registers back, and the frame of an exception the instruction
/// left to be taken by the next. m68k-rs only shows that to FSAVE, so
/// run one on a memory of its own.
fn return_fpu(aux: &mut m68k::CpuCore, fpu: &mut Fpu) {
    for (to, from) in fpu.fp.iter_mut().zip(&aux.fpr) {
        *to = X80 {
            se: from.sign_exp,
            mant: from.mantissa,
        };
    }
    (fpu.fpcr, fpu.fpsr, fpu.fpiar) = (aux.fpcr, aux.fpsr, aux.fpiar);
    fpu.null = aux.fpu_just_reset;
    if aux.fpu_040.is_idle() || aux.is_halted() {
        return;
    }
    const AT: usize = 0x10;
    let mut scratch = vec![0u8; 0x100];
    scratch[..2].copy_from_slice(&[0xF3, 0x10]); // FSAVE (A0)
    let mut scratch = LinearMemoryBus::from_vec(scratch);
    aux.set_sr_noint_nosp(SR_S | 0x0700);
    aux.dar[8] = AT as u32;
    aux.pc = 0;
    aux.pmmu_enabled = false;
    aux.step(&mut scratch);
    let long = |n: usize| {
        let at = AT + 4 * n;
        u32::from_be_bytes(
            scratch.as_slice()[at..at + 4]
                .try_into()
                .expect("four bytes"),
        )
    };
    let size = Fpu::frame_size(long(0)).expect("m68k-rs writes a 68040's frames");
    let state: Vec<u32> = (1..=size).map(long).collect();
    fpu.restore_frame(long(0), &state);
}

impl VpGuest {
    /// Run the instruction at PC on the m68k-rs core. `None` when it
    /// completed (possibly by taking an exception), else the exit it
    /// surfaced.
    fn call_out(&mut self, bus: &mut Bus) -> Option<GuestExit> {
        let (cpu, aux) = (&mut self.core.cpu, &mut *self.aux);
        aux.set_sr_noint_nosp(cpu.sr());
        aux.dar.copy_from_slice(&cpu.r[..16]);
        aux.sp[0] = cpu.usp;
        aux.sp[4] = cpu.isp;
        aux.sp[6] = cpu.msp;
        aux.pc = cpu.pc;
        aux.vbr = cpu.vbr;
        aux.sfc = cpu.sfc;
        aux.dfc = cpu.dfc;
        aux.cacr = cpu.cacr;
        aux.mmu_sr = cpu.mmusr;
        // It translates for itself, from the same registers and tables.
        aux.mmu_tc = cpu.tc;
        aux.pmmu_enabled = cpu.tc & 0x8000 != 0;
        [aux.itt0, aux.itt1, aux.dtt0, aux.dtt1] = cpu.ttr;
        aux.mmu_srp_aptr = cpu.srp;
        aux.mmu_crp_aptr = cpu.urp;
        aux.atc.flush_all();
        aux.int_level = 0;
        lend_fpu(&cpu.fpu, aux);

        let supervisor_sp = if cpu.supervisor() { cpu.r[15] } else { cpu.isp };
        let result = aux.step(bus);
        *self.called_out.entry(aux.ir as u16 & 0xFFC0).or_default() += 1;

        cpu.r[..16].copy_from_slice(&aux.dar);
        // The banks are set directly: `dar` already holds the active A7.
        cpu.sys = aux.get_sr() & 0xFF00;
        cpu.ccr = aux.get_sr() as u8;
        cpu.usp = aux.sp[0];
        cpu.isp = aux.sp[4];
        cpu.msp = aux.sp[6];
        let mmu = (aux.mmu_tc, aux.mmu_srp_aptr, aux.mmu_crp_aptr);
        // A refused access leaves its frame on the supervisor stack, 60 bytes long. The
        // instruction then never happened, though m68k-rs has already stored
        // what it read, zero, in the register.
        let refused = aux.is_supervisor() && aux.dar[15] == supervisor_sp.wrapping_sub(60);
        if !refused {
            cpu.mmusr = aux.mmu_sr;
        }
        if mmu != (cpu.tc, cpu.srp, cpu.urp) && !refused {
            // A 68030's PMOVE to one of them, which m68k-rs accepts.
            (cpu.tc, cpu.srp, cpu.urp) = mmu;
            cpu.mmu_changed();
        }
        let halted = aux.is_halted();
        let (ppc, pc) = (aux.ppc, aux.pc);
        if !refused {
            return_fpu(aux, &mut cpu.fpu);
        }
        if halted {
            (cpu.halted, cpu.stopped) = (true, true);
        }
        (cpu.ppc, cpu.pc) = (ppc, pc);
        match result {
            StepResult::Ok { .. } => None,
            StepResult::Stopped => Some(GuestExit::Stopped),
            StepResult::AlineTrap { opcode } => Some(GuestExit::AlineTrap { opcode }),
            StepResult::FlineTrap { opcode } => Some(GuestExit::FlineTrap { opcode }),
            StepResult::TrapInstruction { trap_num } => {
                Some(GuestExit::TrapInstruction { trap_num })
            }
            StepResult::Breakpoint { bp_num } => Some(GuestExit::Breakpoint { bp_num }),
            StepResult::IllegalInstruction { opcode } => {
                Some(GuestExit::IllegalInstruction { opcode })
            }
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
            VpExit::WatchedPc(_) | VpExit::Unimplemented => {
                unreachable!("no watch list is passed, and callouts are handled before mapping")
            }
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
        HookCpu::int_mask(&self.core.cpu)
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
            core: VpCore::new(cache),
            aux: Box::new(m68k::CpuCore::new()),
            called_out: BTreeMap::new(),
            retired: 0,
            pending_ipl: None,
        }
    }

    fn set_cpu_model(&mut self, model: CpuModel) {
        self.aux.set_cpu_type(model.into());
    }

    fn set_mmu(&mut self, on: bool) {
        self.core.cpu.set_mmu_present(on);
        self.aux.has_pmmu &= on;
    }

    fn reset(&mut self, bus: &mut Bus) {
        self.core.cpu.reset(bus);
        self.aux.reset_soft();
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
        let mut n = 0u32;
        let exit = loop {
            let (retired, pending) = (&mut self.retired, &mut self.pending_ipl);
            let mut hooked = |cpu: &mut VpCpu, bus: &mut Bus| {
                *retired += 1;
                if let Some((_, level)) = pending.take_if(|(at, _)| *retired >= *at) {
                    cpu.set_irq(level);
                }
                hook(cpu, bus, 1) == HookControl::Continue
            };
            let r = self.core.run_hooked(bus, budget - n, &mut hooked);
            n += r.instructions;
            if r.exit != VpExit::Unimplemented {
                break self.map_exit(r.exit, bus);
            }
            if let Some(exit) = self.call_out(bus) {
                break exit;
            }
            n += 1;
            let (retired, pending) = (&mut self.retired, &mut self.pending_ipl);
            *retired += 1;
            if let Some((_, level)) = pending.take_if(|(at, _)| *retired >= *at) {
                self.core.cpu.set_irq(level);
            }
            if hook(&mut self.core.cpu, bus, 1) == HookControl::Return {
                break GuestExit::BoundaryRequested;
            }
            if n >= budget {
                break GuestExit::BudgetExhausted;
            }
        };
        GuestBatchResult {
            cycles: n as i32,
            instructions: n,
            exit,
        }
    }

    fn run_for_cycles(&mut self, bus: &mut Bus, cycle_budget: i32) -> GuestBatchResult {
        let budget = cycle_budget.max(0) as u32;
        let mut n = 0u32;
        let exit = loop {
            let r = self.core.run(bus, budget.saturating_sub(n), &[]);
            n += r.instructions;
            if r.exit != VpExit::Unimplemented {
                break self.map_exit(r.exit, bus);
            }
            if let Some(exit) = self.call_out(bus) {
                break exit;
            }
            n += 1;
        };
        self.retired += u64::from(n);
        GuestBatchResult {
            cycles: n as i32,
            instructions: n,
            exit,
        }
    }

    fn report(&self) -> Option<String> {
        let total: u64 = self.called_out.values().sum();
        let mut families: Vec<_> = self.called_out.iter().collect();
        families.sort_by_key(|(_, n)| std::cmp::Reverse(**n));
        let list: Vec<String> = families
            .iter()
            .take(12)
            .map(|(op, n)| format!("{op:04x}:{n}"))
            .collect();
        Some(format!(
            "cpu-core vp: {} blocks decoded, {} cache flushes, {total} instructions called out \
             to m68k-rs [{}], TC={:#06x}",
            self.core.cache.decodes,
            self.core.cache.flushes,
            list.join(" "),
            self.core.cpu.tc,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use machine_core::{MachineBus, CHIP_RAM_SIZE, ROM_BASE, ROM_WINDOW_SIZE};

    /// Extension words of PMOVE to these registers.
    const SRP: u16 = 0x4800;
    const MMUSR: u16 = 0x6000;

    const CODE: usize = 0x400;
    const HANDLER: usize = 0x600;

    /// Run at least `steps` instructions of `code`, with every exception vector up to
    /// 63 leading to `handler`, on a CPU that `set_up` has prepared.
    fn run(code: &[u16], handler: &[u16], steps: i32, set_up: impl FnOnce(&mut VpCpu)) -> VpGuest {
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
        let mut bus = Bus(machine, None, false, false, None, None, None, None);
        let mut guest = VpGuest::new();
        guest.set_cpu_model(CpuModel::M68040);
        guest.set_mmu(true);
        guest.reset(&mut bus);
        set_up(&mut guest.core.cpu);
        let r = guest.run_for_cycles(&mut bus, steps);
        assert!(r.instructions >= steps as u32);
        guest
    }

    /// Run a PMOVE from (A0), as `ext` says, with translation on. Only the
    /// low 16 MB is mapped, by the transparent translation registers.
    fn pmove(ext: u16, a0: u32) -> VpGuest {
        let guest = run(&[0xF010, ext], &[], 1, |cpu| {
            cpu.r[8] = a0;
            cpu.ttr = [0xC000; 4];
            cpu.srp = 0x10_0000; // no valid descriptor
            cpu.tc = 0x8000;
            cpu.mmusr = 0x1234;
            cpu.mmu_changed();
        });
        assert_eq!(guest.called_out.len(), 1);
        guest
    }

    #[test]
    fn a_called_out_pmove_sets_the_root_pointer() {
        let guest = pmove(SRP, 0x11_0000);
        assert_eq!(guest.core.cpu.srp, 0x12_0000);
        assert_eq!(guest.core.cpu.pc, ROM_BASE + 0x404);
    }

    #[test]
    fn a_refused_pmove_changes_no_register() {
        for ext in [SRP, MMUSR] {
            let guest = pmove(ext, 0x0100_0000);
            let cpu = &guest.core.cpu;
            assert_eq!((cpu.srp, cpu.tc, cpu.mmusr), (0x10_0000, 0x8000, 0x1234));
            assert_eq!((cpu.pc, cpu.r[15]), (ROM_BASE + 0x600, 0x18_0000 - 60));
            assert!(!cpu.halted);
        }
    }

    /// A user's FMOD.X (A0),FP0, refused: m68k-rs has already computed with
    /// the zero it read, which the restart must not find.
    #[test]
    fn a_refused_fmod_changes_no_register() {
        let guest = run(&[0xF210, 0x4821], &[0x60FE], 1, |cpu| {
            cpu.r[8] = 0x0200_0000;
            cpu.fpu.fp[0] = X80::from_i32(3);
            cpu.isp = cpu.r[15];
            cpu.sys = 0;
            cpu.ttr = [0xC000; 4];
            cpu.srp = 0x10_0000; // no valid descriptor
            cpu.urp = 0x10_0000;
            cpu.tc = 0x8000;
            cpu.mmu_changed();
        });
        let cpu = &guest.core.cpu;
        assert_eq!(guest.called_out.len(), 1);
        assert_eq!(cpu.r[15], 0x0018_0000 - 60);
        assert_eq!(cpu.fpu.fp[0], X80::from_i32(3));
        assert_eq!((cpu.fpu.fpsr, cpu.fpu.fpiar), (0, 0));
    }

    /// A called-out instruction works on this core's registers, and leaves
    /// its exception for this core's next floating-point instruction.
    #[test]
    fn a_called_out_fsin_holds_its_exception() {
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
        let total: u64 = guest.called_out.values().sum();
        assert_eq!(total, 1, "only FSIN");
    }
}
