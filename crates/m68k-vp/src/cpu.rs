//! Architectural state, status register and exception entry.

use crate::bus::VpBus;
use crate::ir::REGS;

pub const VEC_ILLEGAL: u8 = 4;
pub const VEC_ZERO_DIVIDE: u8 = 5;
pub const VEC_CHK: u8 = 6;
pub const VEC_TRAPV: u8 = 7;
pub const VEC_PRIVILEGE: u8 = 8;
pub const VEC_TRACE: u8 = 9;
pub const VEC_ALINE: u8 = 10;
pub const VEC_FLINE: u8 = 11;
pub const VEC_FORMAT: u8 = 14;
pub const VEC_AUTOVECTOR: u8 = 24;
pub const VEC_TRAP: u8 = 32;

pub const SR_T1: u16 = 0x8000;
pub const SR_T0: u16 = 0x4000;
pub const SR_S: u16 = 0x2000;
pub const SR_M: u16 = 0x1000;
/// Bits the 68040 implements.
pub const SR_MASK: u16 = 0xF71F;

#[derive(Clone, Debug)]
pub struct VpCpu {
    /// Register slots as `ir.rs` numbers them. A7 is the active stack
    /// pointer; the inactive ones are banked below.
    pub r: [u32; REGS],
    pub pc: u32,
    /// Address of the instruction that last retired or trapped.
    pub ppc: u32,
    /// X N Z V C in their SR positions.
    pub ccr: u8,
    /// The SR's upper byte, in place (low byte always zero).
    pub sys: u16,
    pub usp: u32,
    pub isp: u32,
    pub msp: u32,
    pub vbr: u32,
    pub sfc: u32,
    pub dfc: u32,
    pub cacr: u32,
    pub tc: u32,
    /// ITT0, ITT1, DTT0, DTT1.
    pub ttr: [u32; 4],
    pub mmusr: u32,
    pub urp: u32,
    pub srp: u32,
    pub irq_level: u8,
    pub stopped: bool,
    /// Set by cache-control instructions; the run loop drops every
    /// translated block and clears it.
    pub flush_pending: bool,
    /// An exception was taken by the current instruction, which cancels
    /// its trace on the 68040.
    pub(crate) took_exception: bool,
}

impl Default for VpCpu {
    fn default() -> Self {
        Self::new()
    }
}

impl VpCpu {
    pub const fn new() -> Self {
        VpCpu {
            r: [0; REGS],
            pc: 0,
            ppc: 0,
            ccr: 0,
            sys: SR_S | 0x0700,
            usp: 0,
            isp: 0,
            msp: 0,
            vbr: 0,
            sfc: 0,
            dfc: 0,
            cacr: 0,
            tc: 0,
            ttr: [0; 4],
            mmusr: 0,
            urp: 0,
            srp: 0,
            irq_level: 0,
            stopped: false,
            flush_pending: false,
            took_exception: false,
        }
    }

    /// 68k RESET: registers survive, control state does not, and SSP/PC
    /// come from the vectors at address zero.
    pub fn reset<B: VpBus>(&mut self, bus: &mut B) {
        self.vbr = 0;
        self.cacr = 0;
        self.tc = 0;
        self.ttr = [0; 4];
        self.stopped = false;
        self.irq_level = 0;
        self.flush_pending = true;
        self.ccr = crate::ir::F_Z;
        self.bank_out();
        self.sys = SR_S | 0x0700;
        let ssp = bus.read32(0);
        self.isp = ssp;
        self.msp = ssp;
        self.r[15] = ssp;
        self.pc = bus.read32(4);
    }

    #[inline(always)]
    pub fn sr(&self) -> u16 {
        self.sys | self.ccr as u16
    }

    #[inline(always)]
    pub fn supervisor(&self) -> bool {
        self.sys & SR_S != 0
    }

    #[inline(always)]
    pub fn int_mask(&self) -> u8 {
        (self.sys >> 8) as u8 & 7
    }

    fn bank_out(&mut self) {
        let sp = self.r[15];
        match self.sys & (SR_S | SR_M) {
            s if s & SR_S == 0 => self.usp = sp,
            s if s & SR_M != 0 => self.msp = sp,
            _ => self.isp = sp,
        }
    }

    /// Replace the SR's system byte, switching stack pointers with it.
    fn set_sys(&mut self, mut sys: u16) {
        if sys & SR_S == 0 {
            sys &= !SR_M;
        }
        if (sys ^ self.sys) & (SR_S | SR_M) != 0 {
            self.bank_out();
            self.r[15] = match sys & (SR_S | SR_M) {
                s if s & SR_S == 0 => self.usp,
                s if s & SR_M != 0 => self.msp,
                _ => self.isp,
            };
        }
        self.sys = sys;
    }

    pub fn set_sr(&mut self, sr: u16) {
        let sr = sr & SR_MASK;
        self.ccr = sr as u8;
        self.set_sys(sr & 0xFF00);
    }

    pub fn get_usp(&self) -> u32 {
        if self.supervisor() {
            self.usp
        } else {
            self.r[15]
        }
    }

    #[inline]
    pub(crate) fn push16<B: VpBus>(&mut self, bus: &mut B, v: u16) {
        self.r[15] = self.r[15].wrapping_sub(2);
        bus.write16(self.r[15], v);
    }

    #[inline]
    pub(crate) fn push32<B: VpBus>(&mut self, bus: &mut B, v: u32) {
        self.r[15] = self.r[15].wrapping_sub(4);
        bus.write32(self.r[15], v);
    }

    #[inline]
    pub(crate) fn pull32<B: VpBus>(&mut self, bus: &mut B) -> u32 {
        let v = bus.read32(self.r[15]);
        self.r[15] = self.r[15].wrapping_add(4);
        v
    }

    /// Exception entry. `stacked_pc` is what the frame returns to;
    /// `instr` present selects the six-word format $2 frame carrying the
    /// address of the instruction that trapped.
    pub fn exception<B: VpBus>(
        &mut self,
        bus: &mut B,
        vector: u8,
        stacked_pc: u32,
        instr: Option<u32>,
    ) {
        let old_sr = self.sr();
        self.took_exception = true;
        self.set_sys((self.sys | SR_S) & !(SR_T1 | SR_T0));
        let offset = (vector as u16) << 2;
        if let Some(addr) = instr {
            self.push32(bus, addr);
            self.push16(bus, 0x2000 | offset);
        } else {
            self.push16(bus, offset);
        }
        self.push32(bus, stacked_pc);
        self.push16(bus, old_sr);
        self.pc = bus.read32(self.vbr.wrapping_add(offset as u32));
    }

    /// Whether the presented interrupt level beats the mask.
    #[inline(always)]
    pub fn irq_serviceable(&self) -> bool {
        self.irq_level != 0 && (self.irq_level == 7 || self.irq_level > self.int_mask())
    }

    /// Take the presented interrupt. The level is consumed; the host
    /// presents it again while the device still asserts it.
    pub fn service_irq<B: VpBus>(&mut self, bus: &mut B) {
        let level = self.irq_level;
        let old_sr = self.sr();
        let pc = self.pc;
        self.set_sys((self.sys | SR_S) & !(SR_T1 | SR_T0 | 0x0700) | (level as u16) << 8);
        let vector = bus
            .interrupt_acknowledge(level)
            .unwrap_or(VEC_AUTOVECTOR + level);
        let offset = (vector as u16) << 2;
        self.push16(bus, offset);
        self.push32(bus, pc);
        self.push16(bus, old_sr);
        if self.sys & SR_M != 0 {
            // Master state: a throwaway frame goes on the interrupt stack.
            self.set_sys(self.sys & !SR_M);
            self.push16(bus, 0x1000 | offset);
            self.push32(bus, pc);
            self.push16(bus, old_sr | SR_S);
        }
        self.pc = bus.read32(self.vbr.wrapping_add(offset as u32));
        self.stopped = false;
        self.irq_level = 0;
    }

    /// MOVEC source; `None` for a register the 68040 does not have.
    pub(crate) fn read_control(&self, reg: u16) -> Option<u32> {
        let active = self.sys & (SR_S | SR_M);
        Some(match reg {
            0x000 => self.sfc,
            0x001 => self.dfc,
            0x002 => self.cacr,
            0x003 => self.tc,
            0x004..=0x007 => self.ttr[reg as usize & 3],
            0x800 => self.get_usp(),
            0x801 => self.vbr,
            0x803 if active == SR_S | SR_M => self.r[15],
            0x803 => self.msp,
            0x804 if active == SR_S => self.r[15],
            0x804 => self.isp,
            0x805 => self.mmusr,
            0x806 => self.urp,
            0x807 => self.srp,
            _ => return None,
        })
    }

    pub(crate) fn write_control(&mut self, reg: u16, v: u32) {
        let active = self.sys & (SR_S | SR_M);
        match reg {
            0x000 => self.sfc = v & 7,
            0x001 => self.dfc = v & 7,
            0x002 => self.cacr = v & 0x8000_8000,
            0x003 => self.tc = v & 0xC000,
            0x004..=0x007 => self.ttr[reg as usize & 3] = v & 0xFFFF_E364,
            0x800 if active & SR_S == 0 => self.r[15] = v,
            0x800 => self.usp = v,
            0x801 => self.vbr = v,
            0x803 if active == SR_S | SR_M => self.r[15] = v,
            0x803 => self.msp = v,
            0x804 if active == SR_S => self.r[15] = v,
            0x804 => self.isp = v,
            0x805 => self.mmusr = v,
            0x806 => self.urp = v,
            0x807 => self.srp = v,
            _ => {}
        }
    }
}
