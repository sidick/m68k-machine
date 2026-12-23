//! 68040 instruction decoder: guest code to IR, one basic block at a time.
//!
//! Total over all 65,536 opcode words: anything unrecognised is
//! `Op::Illegal`, never a panic. `fuzz.rs` checks that verdict against
//! m68k-rs for every opcode.

use crate::bus::VpBus;
use crate::fpu;
use crate::ir::*;
use crate::passes;

/// Addressing-mode classes, as bits over the twelve modes in
/// [`mode_bit`]'s order.
mod class {
    pub const DN: u16 = 1 << 0;
    pub const AN: u16 = 1 << 1;
    pub const IND: u16 = 1 << 2;
    pub const POST: u16 = 1 << 3;
    pub const PRE: u16 = 1 << 4;
    pub const DISP: u16 = 1 << 5;
    pub const IDX: u16 = 1 << 6;
    pub const ABS: u16 = 3 << 7;
    pub const PCREL: u16 = 3 << 9;
    pub const IMM: u16 = 1 << 11;

    pub const CTRL_ALT: u16 = IND | DISP | IDX | ABS;
    pub const CTRL: u16 = CTRL_ALT | PCREL;
    pub const MEM_ALT: u16 = CTRL_ALT | POST | PRE;
    pub const DATA_ALT: u16 = MEM_ALT | DN;
    pub const DATA: u16 = DATA_ALT | PCREL | IMM;
    pub const ALL: u16 = DATA | AN;
}

fn mode_bit(mode: u16, reg: u16) -> u16 {
    match mode {
        0..=6 => 1 << mode,
        _ if reg <= 4 => 1 << (7 + reg),
        _ => 0,
    }
}

struct Dec<'b, B: VpBus> {
    bus: &'b mut B,
    pc: u32,
    cur: u32,
    ops: [Op; MAX_EXPANSION],
    n: usize,
}

/// Decoding stops with an illegal instruction.
struct Bad;
type Res<T> = Result<T, Bad>;

fn size2(op: u16) -> Res<Size> {
    match (op >> 6) & 3 {
        0 => Ok(Size::B),
        1 => Ok(Size::W),
        2 => Ok(Size::L),
        _ => Err(Bad),
    }
}

impl<B: VpBus> Dec<'_, B> {
    fn w(&mut self) -> u16 {
        let v = self.bus.fetch16(self.cur);
        self.cur = self.cur.wrapping_add(2);
        v
    }
    fn l(&mut self) -> u32 {
        let hi = self.w() as u32;
        hi << 16 | self.w() as u32
    }
    fn imm(&mut self, size: Size) -> u32 {
        match size {
            Size::B => self.w() as u32 & 0xFF,
            Size::W => self.w() as u32,
            Size::L => self.l(),
        }
    }
    fn emit(&mut self, op: Op) {
        self.ops[self.n] = op;
        self.n += 1;
    }
    /// Emit a privileged op. If forming its operand's address reads memory,
    /// the privilege check has to come before that.
    fn emit_privileged(&mut self, op: Op) {
        if self.n > 0 {
            self.ops.copy_within(0..self.n, 1);
            self.ops[0] = Op::Privileged;
            self.n += 1;
        }
        self.emit(op);
    }

    /// Decode an effective address, consuming its extension words. Memory
    /// indirection emits an [`Op::EaMem`] into temporary `tmp`.
    fn ea_tmp(&mut self, op: u16, size: Size, allowed: u16, tmp: Reg) -> Res<Ea> {
        let (mode, reg) = ((op >> 3) & 7, op & 7);
        if mode_bit(mode, reg) & allowed == 0 {
            return Err(Bad);
        }
        let an = 8 + reg as u8;
        let step = if size == Size::B && reg == 7 {
            2
        } else {
            size.bytes() as u8
        };
        Ok(match (mode, reg) {
            (0, _) => Ea::Reg(reg as u8),
            (1, _) => Ea::Reg(an),
            (2, _) => Ea::Ind(an),
            (3, _) => Ea::Post(an, step),
            (4, _) => Ea::Pre(an, step),
            (5, _) => Ea::Disp(an, self.w() as i16),
            (6, _) => self.indexed(an, 0, tmp)?,
            (7, 0) => Ea::Abs(self.w() as i16 as u32),
            (7, 1) => Ea::Abs(self.l()),
            (7, 2) => {
                let base = self.cur;
                Ea::Abs(base.wrapping_add(self.w() as i16 as u32))
            }
            (7, 3) => {
                let base = self.cur;
                self.indexed(R_ZERO, base, tmp)?
            }
            _ => Ea::Imm(self.imm(size)),
        })
    }

    fn ea(&mut self, op: u16, size: Size, allowed: u16) -> Res<Ea> {
        self.ea_tmp(op, size, allowed, R_TMP_ADDR)
    }

    /// Brief and full extension-word formats. `pc_base` is folded into
    /// the displacement for the PC-relative forms (`base == R_ZERO`).
    fn indexed(&mut self, base: Reg, pc_base: u32, tmp: Reg) -> Res<Ea> {
        let ext = self.w();
        let idx = (ext >> 12) as u8;
        let sc = (ext >> 9 & 3) as u8 | (ext >> 9 & 4) as u8;
        if ext & 0x100 == 0 {
            return Ok(Ea::Idx {
                base,
                idx,
                sc,
                disp: pc_base.wrapping_add(ext as i8 as u32) as i32,
            });
        }
        let (base, pc_base) = if ext & 0x80 != 0 {
            (R_ZERO, 0)
        } else {
            (base, pc_base)
        };
        let no_index = ext & 0x40 != 0;
        let (idx, sc) = if no_index { (R_ZERO, 4) } else { (idx, sc) };
        let bd = match ext >> 4 & 3 {
            2 => self.w() as i16 as u32,
            3 => self.l(),
            _ => 0,
        };
        let bd = pc_base.wrapping_add(bd) as i32;
        let iis = ext & 7;
        if iis == 0 {
            return Ok(Ea::Idx {
                base,
                idx,
                sc,
                disp: bd,
            });
        }
        let od = match iis & 3 {
            2 => self.w() as i16 as i32,
            3 => self.l() as i32,
            _ => 0,
        };
        self.emit(Op::EaMem {
            dst: tmp,
            base,
            idx,
            sc,
            post: iis & 4 != 0,
            bd,
            od,
        });
        Ok(Ea::Ind(tmp))
    }

    fn mov(&mut self, op: u16, size: Size) -> Res<()> {
        let src = self.ea(op, size, class::ALL)?;
        if size == Size::B && matches!(src, Ea::Reg(8..=15)) {
            return Err(Bad);
        }
        let dst_field = (op >> 3 & 0x38) | (op >> 9 & 7);
        let dst_mode = op >> 6 & 7;
        if dst_mode == 1 {
            if size == Size::B {
                return Err(Bad);
            }
            let dst = 8 + (op >> 9 & 7) as u8;
            self.emit(Op::MoveA { dst, src, size });
            return Ok(());
        }
        // Decode the destination first to learn whether it is indirect,
        // then put the source load ahead of its address calculation.
        let mark = self.n;
        let dst = self.ea_tmp(dst_field, size, class::DATA_ALT, R_TMP_ADDR2)?;
        let mut src = src;
        if self.n > mark && !matches!(src, Ea::Reg(_) | Ea::Imm(_)) {
            let calc = self.ops[mark];
            self.ops[mark] = Op::LoadTmp { src, size };
            self.emit(calc);
            src = Ea::Reg(R_TMP_VAL);
        }
        let fl = F_NZVC;
        self.emit(match (src, dst) {
            (Ea::Imm(imm), Ea::Reg(dst)) if size == Size::L => Op::MovImm { dst, imm, fl },
            (Ea::Reg(src), Ea::Reg(dst)) => Op::MovRR { dst, src, size, fl },
            (src, Ea::Reg(dst)) => Op::Load { dst, src, size, fl },
            (Ea::Reg(src), dst) => Op::Store { src, dst, size, fl },
            (src, dst) => Op::MovMM { src, dst, size, fl },
        });
        Ok(())
    }

    /// `<ea> op Dn -> Dn`, picking the cheapest op shape.
    fn alu_to_reg(&mut self, op: AluOp, src: Ea, dst: Reg, size: Size) {
        let fl = if matches!(op, AluOp::Add | AluOp::Sub) {
            F_ALL
        } else {
            F_NZVC
        };
        self.emit(match src {
            Ea::Reg(src) => Op::AluRR {
                op,
                dst,
                src,
                size,
                fl,
            },
            Ea::Imm(imm) => Op::AluRI {
                op,
                dst,
                imm,
                size,
                fl,
            },
            src => Op::AluRM {
                op,
                dst,
                src,
                size,
                fl,
            },
        });
    }

    /// `src op <ea> -> <ea>` for a register or immediate source.
    fn alu_to_ea(&mut self, op: AluOp, src: Ea, dst: Ea, size: Size) {
        if let Ea::Reg(d) = dst {
            return self.alu_to_reg(op, src, d, size);
        }
        let fl = if matches!(op, AluOp::Add | AluOp::Sub) {
            F_ALL
        } else {
            F_NZVC
        };
        self.emit(Op::AluM {
            op,
            src,
            dst,
            size,
            fl,
        });
    }

    fn line0(&mut self, op: u16) -> Res<()> {
        let reg = (op >> 9 & 7) as u8;
        if op & 0x0100 != 0 {
            if op >> 3 & 7 == 1 {
                let disp = self.w() as i16;
                self.emit(Op::Movep {
                    reg,
                    an: 8 + (op & 7) as u8,
                    disp,
                    size: if op & 0x40 != 0 { Size::L } else { Size::W },
                    to_mem: op & 0x80 != 0,
                });
                return Ok(());
            }
            return self.bitop(op, Ea::Reg(reg));
        }
        if reg == 4 {
            let num = Ea::Imm(self.w() as u32);
            return self.bitop(op, num);
        }
        if op & 0xC0 == 0xC0 {
            return self.line0_misc(op);
        }
        if reg == 7 {
            let size = size2(op)?;
            let ext = self.w();
            let ea = self.ea(op, size, class::MEM_ALT)?;
            self.emit_privileged(Op::Moves {
                size,
                ea,
                reg: (ext >> 12) as u8,
                store: ext & 0x0800 != 0,
            });
            return Ok(());
        }
        let alu = match reg {
            0 => AluOp::Or,
            1 => AluOp::And,
            2 => AluOp::Sub,
            3 => AluOp::Add,
            5 => AluOp::Eor,
            _ => AluOp::Cmp,
        };
        let size = size2(op)?;
        if op & 0x3F == 0x3C && matches!(alu, AluOp::Or | AluOp::And | AluOp::Eor) {
            match size {
                Size::B => {
                    let imm = self.w() as u8;
                    self.emit(Op::LogicCcr { op: alu, imm });
                }
                Size::W => {
                    let imm = self.w();
                    self.emit(Op::LogicSr { op: alu, imm });
                }
                Size::L => return Err(Bad),
            }
            return Ok(());
        }
        let allowed = if alu == AluOp::Cmp {
            class::DATA & !class::IMM
        } else {
            class::DATA_ALT
        };
        if mode_bit(op >> 3 & 7, op & 7) & allowed == 0 {
            return Err(Bad);
        }
        let imm = Ea::Imm(self.imm(size));
        let dst = self.ea(op, size, allowed)?;
        self.alu_to_ea(alu, imm, dst, size);
        Ok(())
    }

    /// CMP2/CHK2, CAS and CAS2: the size-field-3 corner of line 0.
    fn line0_misc(&mut self, op: u16) -> Res<()> {
        let sel = op >> 9 & 3;
        if op & 0x0800 == 0 {
            // 0000 0ss0 11: CMP2/CHK2
            let size = match sel {
                0 => Size::B,
                1 => Size::W,
                2 => Size::L,
                _ => return Err(Bad),
            };
            if mode_bit(op >> 3 & 7, op & 7) & class::CTRL == 0 {
                return Err(Bad);
            }
            let ext = self.w();
            let ea = self.ea(op, size, class::CTRL)?;
            self.emit(Op::Cmp2 {
                size,
                ea,
                reg: (ext >> 12) as u8,
                trap: ext & 0x0800 != 0,
                fl: F_Z | F_C,
            });
            return Ok(());
        }
        let size = match sel {
            1 => Size::B,
            2 => Size::W,
            3 => Size::L,
            _ => return Err(Bad),
        };
        if op & 0x3F == 0x3C && size != Size::B {
            let ext = [self.w(), self.w()];
            self.emit(Op::Cas2 {
                size,
                an: ext.map(|w| (w >> 12) as u8),
                dc: ext.map(|w| (w & 7) as u8),
                du: ext.map(|w| (w >> 6 & 7) as u8),
                fl: F_NZVC,
            });
            return Ok(());
        }
        if mode_bit(op >> 3 & 7, op & 7) & class::MEM_ALT == 0 {
            return Err(Bad);
        }
        let ext = self.w();
        let ea = self.ea(op, size, class::MEM_ALT)?;
        self.emit(Op::Cas {
            size,
            ea,
            dc: (ext & 7) as u8,
            du: (ext >> 6 & 7) as u8,
            fl: F_NZVC,
        });
        Ok(())
    }

    fn bitop(&mut self, op: u16, num: Ea) -> Res<()> {
        let bit = match op >> 6 & 3 {
            0 => BitOp::Tst,
            1 => BitOp::Chg,
            2 => BitOp::Clr,
            _ => BitOp::Set,
        };
        let allowed = match (bit, num) {
            (BitOp::Tst, Ea::Reg(_)) => class::DATA,
            (BitOp::Tst, _) => class::DATA & !class::IMM,
            _ => class::DATA_ALT,
        };
        let dst = self.ea(op, Size::B, allowed)?;
        self.emit(Op::Bit {
            op: bit,
            dst,
            num,
            fl: F_Z,
        });
        Ok(())
    }

    fn line4(&mut self, op: u16) -> Res<()> {
        let reg = (op >> 9 & 7) as u8;
        let (mode, low) = (op >> 3 & 7, (op & 7) as u8);
        if op & 0x01C0 == 0x01C0 {
            if op & 0xFFF8 == 0x49C0 {
                self.emit(Op::Ext {
                    dst: low,
                    from: Size::B,
                    to: Size::L,
                    fl: F_NZVC,
                });
                return Ok(());
            }
            let ea = self.ea(op, Size::L, class::CTRL)?;
            self.emit(Op::Lea { dst: 8 + reg, ea });
            return Ok(());
        }
        if op & 0x0100 != 0 {
            let size = if op & 0x80 != 0 { Size::W } else { Size::L };
            if op & 0x40 != 0 {
                return Err(Bad);
            }
            let src = self.ea(op, size, class::DATA)?;
            self.emit(Op::Chk { size, src, reg });
            return Ok(());
        }
        let un = |op, dst, size, fl| Op::Un { op, dst, size, fl };
        match op >> 6 & 0x3F {
            0x03 => {
                let dst = self.ea(op, Size::W, class::DATA_ALT)?;
                self.emit_privileged(Op::MoveFromSr { dst });
            }
            0x0B => {
                let dst = self.ea(op, Size::W, class::DATA_ALT)?;
                self.emit(Op::MoveFromCcr { dst });
            }
            0x13 => {
                let src = self.ea(op, Size::W, class::DATA)?;
                self.emit(Op::MoveToCcr { src });
            }
            0x1B => {
                let src = self.ea(op, Size::W, class::DATA)?;
                self.emit_privileged(Op::MoveToSr { src });
            }
            s @ (0x00..=0x02 | 0x08..=0x0A | 0x10..=0x12 | 0x18..=0x1A) => {
                let size = size2(op)?;
                let dst = self.ea(op, size, class::DATA_ALT)?;
                let (o, fl) = match s >> 3 {
                    0 => (UnOp::NegX, F_ALL),
                    1 => (UnOp::Clr, F_NZVC),
                    2 => (UnOp::Neg, F_ALL),
                    _ => (UnOp::Not, F_NZVC),
                };
                self.emit(un(o, dst, size, fl));
            }
            0x20 if mode == 1 => {
                let disp = self.l() as i32;
                self.emit(Op::Link { reg: 8 + low, disp });
            }
            0x20 => {
                let dst = self.ea(op, Size::B, class::DATA_ALT)?;
                self.emit(un(UnOp::Nbcd, dst, Size::B, F_ALL));
            }
            0x21 if mode == 0 => self.emit(Op::Swap {
                dst: low,
                fl: F_NZVC,
            }),
            0x21 if mode == 1 => self.emit(Op::Bkpt { n: low }),
            0x21 => {
                let ea = self.ea(op, Size::L, class::CTRL)?;
                self.emit(Op::Pea { ea });
            }
            0x22 if mode == 0 => {
                self.emit(Op::Ext {
                    dst: low,
                    from: Size::B,
                    to: Size::W,
                    fl: F_NZVC,
                });
            }
            0x23 if mode == 0 => {
                self.emit(Op::Ext {
                    dst: low,
                    from: Size::W,
                    to: Size::L,
                    fl: F_NZVC,
                });
            }
            s @ (0x22 | 0x23 | 0x32 | 0x33) => {
                let load = s >= 0x32;
                let size = if s & 1 != 0 { Size::L } else { Size::W };
                let allowed = if load {
                    class::CTRL | class::POST
                } else {
                    class::CTRL_ALT | class::PRE
                };
                if mode_bit(mode, op & 7) & allowed == 0 {
                    return Err(Bad);
                }
                let mask = self.w();
                let ea = self.ea(op, size, allowed)?;
                self.emit(if load {
                    Op::MovemLoad { mask, size, ea }
                } else {
                    Op::MovemStore { mask, size, ea }
                });
            }
            0x28..=0x2A => {
                let size = size2(op)?;
                let allowed = if size == Size::B {
                    class::DATA
                } else {
                    class::ALL
                };
                let dst = self.ea(op, size, allowed)?;
                self.emit(un(UnOp::Tst, dst, size, F_NZVC));
            }
            0x2B => {
                let dst = self.ea(op, Size::B, class::DATA_ALT)?;
                self.emit(un(UnOp::Tas, dst, Size::B, F_NZVC));
            }
            s @ (0x30 | 0x31) => {
                if mode_bit(mode, op & 7) & class::DATA == 0 {
                    return Err(Bad);
                }
                let ext = self.w();
                let src = self.ea(op, Size::L, class::DATA)?;
                self.emit(if s == 0x30 {
                    Op::MulL {
                        src,
                        ext,
                        fl: F_NZVC,
                    }
                } else {
                    Op::DivL {
                        src,
                        ext,
                        fl: F_NZVC,
                    }
                });
            }
            0x3A => {
                let ea = self.ea(op, Size::L, class::CTRL)?;
                self.emit(Op::Jsr { ea });
            }
            0x3B => {
                let ea = self.ea(op, Size::L, class::CTRL)?;
                self.emit(Op::Jmp { ea });
            }
            0x39 => return self.line4_control(op),
            _ => return Err(Bad),
        }
        Ok(())
    }

    /// $4E40-$4E7F.
    fn line4_control(&mut self, op: u16) -> Res<()> {
        let low = (op & 7) as u8;
        let o = match op & 0x3F {
            0x00..=0x0F => Op::Trap { n: (op & 15) as u8 },
            0x10..=0x17 => Op::Link {
                reg: 8 + low,
                disp: self.w() as i16 as i32,
            },
            0x18..=0x1F => Op::Unlk { reg: 8 + low },
            0x20..=0x2F => Op::MoveUsp {
                an: 8 + low,
                to_usp: op & 8 == 0,
            },
            0x30 => Op::Reset,
            0x31 => Op::Nop,
            0x32 => Op::Stop { sr: self.w() },
            0x33 => Op::Rte,
            0x34 => Op::Rtd {
                disp: self.w() as i16,
            },
            0x35 => Op::Rts,
            0x36 => Op::Trapcc { cond: 9 },
            0x37 => Op::Rtr,
            0x3A | 0x3B => Op::Movec {
                ext: self.w(),
                to_ctl: op & 1 != 0,
            },
            _ => return Err(Bad),
        };
        self.emit(o);
        Ok(())
    }

    fn line5(&mut self, op: u16) -> Res<()> {
        let cond = (op >> 8 & 15) as u8;
        if op & 0xC0 == 0xC0 {
            match op & 0x3F {
                0x08..=0x0F => {
                    let base = self.cur;
                    let target = base.wrapping_add(self.w() as i16 as u32);
                    self.emit(Op::Dbcc {
                        cond,
                        reg: (op & 7) as u8,
                        target,
                    });
                }
                0x3A => {
                    self.w();
                    self.emit(Op::Trapcc { cond });
                }
                0x3B => {
                    self.l();
                    self.emit(Op::Trapcc { cond });
                }
                0x3C => self.emit(Op::Trapcc { cond }),
                _ => {
                    let dst = self.ea(op, Size::B, class::DATA_ALT)?;
                    self.emit(Op::Scc { cond, dst });
                }
            }
            return Ok(());
        }
        let size = size2(op)?;
        let imm = match op >> 9 & 7 {
            0 => 8,
            n => n as u32,
        };
        let alu = if op & 0x100 != 0 {
            AluOp::Sub
        } else {
            AluOp::Add
        };
        let dst = self.ea(op, size, class::DATA_ALT | class::AN)?;
        if let Ea::Reg(dst @ 8..=15) = dst {
            if size == Size::B {
                return Err(Bad);
            }
            self.emit(Op::AluA {
                op: alu,
                dst,
                src: Ea::Imm(imm),
                size: Size::L,
                fl: 0,
            });
        } else {
            self.alu_to_ea(alu, Ea::Imm(imm), dst, size);
        }
        Ok(())
    }

    fn line6(&mut self, op: u16) {
        let base = self.cur;
        let disp = match op as u8 {
            0 => self.w() as i16 as u32,
            0xFF => self.l(),
            d => d as i8 as u32,
        };
        let target = base.wrapping_add(disp);
        self.emit(match (op >> 8 & 15) as u8 {
            0 => Op::Bra { target },
            1 => Op::Bsr { target },
            cond => Op::Bcc { cond, target },
        });
    }

    /// Lines 8, 9, B, C and D share their opmode layout.
    fn line_alu(&mut self, op: u16) -> Res<()> {
        let line = op >> 12;
        let reg = (op >> 9 & 7) as u8;
        let low = (op & 7) as u8;
        let mode = op >> 3 & 7;
        let opmode = op >> 6 & 7;
        if opmode & 3 == 3 {
            return self.line_alu_wide(op);
        }
        let size = size2(op)?;
        let alu = match line {
            0x8 => AluOp::Or,
            0x9 => AluOp::Sub,
            0xB => AluOp::Cmp,
            0xC => AluOp::And,
            _ => AluOp::Add,
        };
        if opmode < 3 {
            let allowed = if matches!(line, 0x8 | 0xC) || size == Size::B {
                class::DATA
            } else {
                class::ALL
            };
            let src = self.ea(op, size, allowed)?;
            self.alu_to_reg(alu, src, reg, size);
            return Ok(());
        }
        let step = if size == Size::B {
            1
        } else {
            size.bytes() as u8
        };
        let step_of = |r: u8| if size == Size::B && r == 7 { 2 } else { step };
        let post = |r: u8| Ea::Post(8 + r, step_of(r));
        let pair = |r: u8| {
            if mode == 0 {
                Ea::Reg(r)
            } else {
                Ea::Pre(8 + r, step_of(r))
            }
        };
        if line == 0xB {
            if mode == 1 {
                self.emit(Op::CmpM {
                    ay: post(low),
                    ax: post(reg),
                    size,
                    fl: F_NZVC,
                });
            } else {
                let dst = self.ea(op, size, class::DATA_ALT)?;
                self.alu_to_ea(AluOp::Eor, Ea::Reg(reg), dst, size);
            }
            return Ok(());
        }
        if mode <= 1 {
            match (line, opmode) {
                (0x9 | 0xD, _) => {
                    let x = if line == 0x9 { XOp::SubX } else { XOp::AddX };
                    self.emit(Op::X {
                        op: x,
                        src: pair(low),
                        dst: pair(reg),
                        size,
                        fl: F_ALL,
                    });
                }
                (_, 4) => {
                    let x = if line == 0x8 { XOp::Sbcd } else { XOp::Abcd };
                    self.emit(Op::X {
                        op: x,
                        src: pair(low),
                        dst: pair(reg),
                        size,
                        fl: F_ALL,
                    });
                }
                (0xC, 5) => {
                    let bank = if mode == 1 { 8 } else { 0 };
                    self.emit(Op::Exg {
                        a: bank + reg,
                        b: bank + low,
                    });
                }
                (0xC, _) if mode == 1 => self.emit(Op::Exg { a: reg, b: 8 + low }),
                (0x8, 5) => {
                    let adj = self.w();
                    // The source is one word, the destination one byte.
                    let (src, dst) = if mode == 0 {
                        (Ea::Reg(low), Ea::Reg(reg))
                    } else {
                        (
                            Ea::Pre(8 + low, 2),
                            Ea::Pre(8 + reg, if reg == 7 { 2 } else { 1 }),
                        )
                    };
                    self.emit(Op::Pack { src, dst, adj });
                }
                (0x8, _) => {
                    let adj = self.w();
                    let (src, dst) = if mode == 0 {
                        (Ea::Reg(low), Ea::Reg(reg))
                    } else {
                        (
                            Ea::Pre(8 + low, if low == 7 { 2 } else { 1 }),
                            Ea::Pre(8 + reg, 2),
                        )
                    };
                    self.emit(Op::Unpk { src, dst, adj });
                }
                _ => return Err(Bad),
            }
            return Ok(());
        }
        let dst = self.ea(op, size, class::MEM_ALT)?;
        self.alu_to_ea(alu, Ea::Reg(reg), dst, size);
        Ok(())
    }

    /// Opmodes 3 and 7: address-register arithmetic, or word MUL/DIV.
    fn line_alu_wide(&mut self, op: u16) -> Res<()> {
        let reg = (op >> 9 & 7) as u8;
        let signed = op & 0x100 != 0;
        let size = if signed { Size::L } else { Size::W };
        match op >> 12 {
            0x8 => {
                let src = self.ea(op, Size::W, class::DATA)?;
                self.emit(Op::DivW {
                    signed,
                    dst: reg,
                    src,
                    fl: F_NZVC,
                });
            }
            0xC => {
                let src = self.ea(op, Size::W, class::DATA)?;
                self.emit(Op::MulW {
                    signed,
                    dst: reg,
                    src,
                    fl: F_NZVC,
                });
            }
            line => {
                let src = self.ea(op, size, class::ALL)?;
                let (alu, fl) = match line {
                    0x9 => (AluOp::Sub, 0),
                    0xB => (AluOp::Cmp, F_NZVC),
                    _ => (AluOp::Add, 0),
                };
                self.emit(Op::AluA {
                    op: alu,
                    dst: 8 + reg,
                    src,
                    size,
                    fl,
                });
            }
        }
        Ok(())
    }

    fn line_e(&mut self, op: u16) -> Res<()> {
        let kind = |k: u16| match k & 3 {
            0 => ShKind::Arith,
            1 => ShKind::Logic,
            2 => ShKind::RotX,
            _ => ShKind::Rot,
        };
        let shift_flags = |k: ShKind| if k == ShKind::Rot { F_NZVC } else { F_ALL };
        let left = op & 0x100 != 0;
        if op & 0xC0 != 0xC0 {
            let kind = kind(op >> 3);
            let (dst, size, fl) = ((op & 7) as u8, size2(op)?, shift_flags(kind));
            let n = (op >> 9 & 7) as u8;
            self.emit(if op & 0x20 != 0 {
                Op::ShiftR {
                    kind,
                    left,
                    dst,
                    count: n,
                    size,
                    fl,
                }
            } else {
                Op::ShiftI {
                    kind,
                    left,
                    dst,
                    count: if n == 0 { 8 } else { n },
                    size,
                    fl,
                }
            });
            return Ok(());
        }
        if op & 0x0800 == 0 {
            let kind = kind(op >> 9);
            let dst = self.ea(op, Size::W, class::MEM_ALT)?;
            self.emit(Op::ShiftM {
                kind,
                left,
                dst,
                fl: shift_flags(kind),
            });
            return Ok(());
        }
        let bf = match op >> 8 & 7 {
            0 => BfOp::Tst,
            1 => BfOp::ExtU,
            2 => BfOp::Chg,
            3 => BfOp::ExtS,
            4 => BfOp::Clr,
            5 => BfOp::Ffo,
            6 => BfOp::Set,
            _ => BfOp::Ins,
        };
        let allowed = class::DN
            | if matches!(bf, BfOp::Tst | BfOp::ExtU | BfOp::ExtS | BfOp::Ffo) {
                class::CTRL
            } else {
                class::CTRL_ALT
            };
        if mode_bit(op >> 3 & 7, op & 7) & allowed == 0 {
            return Err(Bad);
        }
        let ext = self.w();
        let ea = self.ea(op, Size::B, allowed)?;
        self.emit(Op::Bf {
            op: bf,
            ea,
            ext,
            fl: F_NZVC,
        });
        Ok(())
    }

    fn line_f(&mut self, op: u16) -> Res<()> {
        let an = 8 + (op & 7) as u8;
        let o = match op {
            // CINV/CPUSH; scope 0 is not an instruction.
            0xF400..=0xF4FF if op & 0x18 != 0 => Op::CacheOp {
                code: op & 0x80 != 0,
            },
            0xF500..=0xF51F => Op::Pflush,
            0xF548..=0xF54F | 0xF568..=0xF56F => Op::Ptest {
                an,
                write: op & 0x20 == 0,
            },
            0xF600..=0xF607 => Op::Move16 {
                src: Ea::Post(an, 16),
                dst: Ea::Abs(self.l()),
            },
            0xF608..=0xF60F => Op::Move16 {
                src: Ea::Abs(self.l()),
                dst: Ea::Post(an, 16),
            },
            0xF610..=0xF617 => Op::Move16 {
                src: Ea::Ind(an),
                dst: Ea::Abs(self.l()),
            },
            0xF618..=0xF61F => Op::Move16 {
                src: Ea::Abs(self.l()),
                dst: Ea::Ind(an),
            },
            0xF620..=0xF627 => {
                let ext = self.w();
                Op::Move16 {
                    src: Ea::Post(an, 16),
                    dst: Ea::Post(8 + (ext >> 12 & 7) as u8, 16),
                }
            }
            0xF200..=0xF3FF => {
                self.line_fpu(op);
                return Ok(());
            }
            // 030-form PMMU probes. The real part takes Line-F, but
            // 68040.library issues some, so the host chooses.
            0xF000..=0xF1FF => Op::Callout,
            _ => Op::Fline,
        };
        self.emit(o);
        Ok(())
    }

    /// An undefined floating-point encoding is a Line-F, not illegal.
    fn line_fpu(&mut self, op: u16) {
        if self.fpu(op).is_err() {
            self.n = 0;
            self.emit(Op::Fline);
        }
    }

    fn fpu(&mut self, op: u16) -> Res<()> {
        let mode = mode_bit(op >> 3 & 7, op & 7);
        let o = match op >> 6 & 7 {
            0 => return self.fpu_general(op, mode),
            1 if op & 0x3F >= 0x3A => {
                let cond = self.w() as u8 & 0x3F;
                match op & 7 {
                    2 => _ = self.w(),
                    3 => _ = self.l(),
                    4 => {}
                    _ => return Err(Bad),
                }
                FpOp::Trapcc { cond }
            }
            1 => {
                let cond = self.w() as u8 & 0x3F;
                if mode == class::AN {
                    let base = self.cur;
                    FpOp::Dbcc {
                        cond,
                        reg: (op & 7) as u8,
                        target: base.wrapping_add(self.w() as i16 as u32),
                    }
                } else {
                    let dst = self.ea(op, Size::B, class::DATA_ALT)?;
                    FpOp::Scc { cond, dst }
                }
            }
            2 | 3 => {
                let base = self.cur;
                let disp = if op & 0x40 == 0 {
                    self.w() as i16 as u32
                } else {
                    self.l()
                };
                FpOp::Bcc {
                    cond: op as u8 & 0x3F,
                    target: base.wrapping_add(disp),
                }
            }
            4 => {
                let ea = self.ea(op, Size::L, class::CTRL_ALT | class::PRE)?;
                self.emit_privileged(Op::Fp(FpOp::Save { ea }));
                return Ok(());
            }
            5 => {
                let ea = self.ea(op, Size::L, class::CTRL | class::POST)?;
                self.emit_privileged(Op::Fp(FpOp::Restore { ea }));
                return Ok(());
            }
            _ => return Err(Bad),
        };
        self.emit(Op::Fp(o));
        Ok(())
    }

    /// The instructions with a command word.
    fn fpu_general(&mut self, op: u16, mode: u16) -> Res<()> {
        let cmd = self.w();
        let format = cmd >> 10 & 7;
        let opmode = cmd & 0x7F;
        let kind = fpu::hardware(opmode);
        // Operands of up to four bytes may be in a data register.
        let class = |all: u16| {
            if matches!(format, FMT_L | FMT_S | FMT_W | FMT_B) {
                all
            } else {
                all & !class::DN
            }
        };
        let o = match (cmd >> 13, kind) {
            (0, Some(kind)) => FpOp::Reg { kind, cmd },
            (0, None) if opmode == fpu::MOVECR => FpOp::Constant {
                cmd,
                offset: format,
            },
            (0, None) if fpu::software(opmode) => FpOp::SoftReg { cmd },
            (2, _) if format == 7 => FpOp::Constant {
                cmd,
                offset: opmode,
            },
            (2, _) if mode & class(class::DATA) == 0 => return Err(Bad),
            (2, Some(kind)) if format != FMT_P => FpOp::Load {
                kind,
                cmd,
                src: self.fpu_ea(op, format)?,
            },
            (2, _) if kind.is_some() || fpu::software(opmode) => FpOp::SoftLoad {
                cmd,
                src: self.fpu_ea(op, format)?,
            },
            (3, _) if mode & class(class::DATA_ALT) == 0 => return Err(Bad),
            (3, _) if matches!(format, FMT_P | 7) => FpOp::StorePacked {
                cmd,
                dst: self.fpu_ea(op, format)?,
            },
            (3, _) => FpOp::Store {
                cmd,
                dst: self.fpu_ea(op, format)?,
            },
            (4 | 5, _) => FpOp::Ctl {
                cmd,
                ea: self.fpu_control_ea(op, cmd, mode)?,
            },
            (6, _) => FpOp::Movem {
                cmd,
                ea: self.ea(op, Size::L, class::CTRL | class::POST)?,
            },
            (7, _) => FpOp::Movem {
                cmd,
                ea: self.ea(op, Size::L, class::CTRL_ALT | class::PRE)?,
            },
            _ => return Err(Bad),
        };
        self.emit(Op::Fp(o));
        Ok(())
    }

    /// An operand in a memory format, of a mode already checked.
    fn fpu_ea(&mut self, op: u16, format: u16) -> Res<Ea> {
        let size = match format {
            FMT_L | FMT_S => Size::L,
            FMT_W => Size::W,
            FMT_B => Size::B,
            _ => return self.long_ea(op, if format == FMT_D { 2 } else { 3 }),
        };
        self.ea(op, size, class::DATA)
    }

    /// An operand of several longs.
    fn long_ea(&mut self, op: u16, longs: u8) -> Res<Ea> {
        if op & 0x3F == 0x3C {
            for n in 0..longs {
                let imm = self.l();
                self.emit(Op::MovImm {
                    dst: R_TMP_ADDR + n,
                    imm,
                    fl: 0,
                });
            }
            return Ok(Ea::Reg(R_TMP_ADDR));
        }
        Ok(match self.ea(op, Size::L, class::DATA)? {
            Ea::Post(an, _) => Ea::Post(an, 4 * longs),
            Ea::Pre(an, _) => Ea::Pre(an, 4 * longs),
            ea => ea,
        })
    }

    fn fpu_control_ea(&mut self, op: u16, cmd: u16, mode: u16) -> Res<Ea> {
        let count = (cmd >> 10 & 7).count_ones() as u8;
        let mut allowed = if cmd & 0x2000 != 0 {
            class::DATA_ALT
        } else {
            class::DATA
        };
        if count != 1 {
            allowed &= !class::DN;
        }
        // An address register can only hold FPIAR.
        if mode == class::AN && cmd >> 10 & 7 == 1 {
            return Ok(Ea::Reg(8 + (op & 7) as u8));
        }
        if mode & allowed == 0 {
            return Err(Bad);
        }
        if count == 1 {
            self.ea(op, Size::L, allowed)
        } else {
            self.long_ea(op, count)
        }
    }

    fn one(&mut self) -> Res<()> {
        let op = self.w();
        match op >> 12 {
            0x0 => self.line0(op),
            0x1 => self.mov(op, Size::B),
            0x2 => self.mov(op, Size::L),
            0x3 => self.mov(op, Size::W),
            0x4 => self.line4(op),
            0x5 => self.line5(op),
            0x6 => {
                self.line6(op);
                Ok(())
            }
            0x7 if op & 0x100 != 0 => Err(Bad),
            0x7 => {
                self.emit(Op::MovImm {
                    dst: (op >> 9 & 7) as u8,
                    imm: op as i8 as u32,
                    fl: F_NZVC,
                });
                Ok(())
            }
            0xA => {
                self.emit(Op::Aline);
                Ok(())
            }
            0xE => self.line_e(op),
            0xF => self.line_f(op),
            _ => self.line_alu(op),
        }
    }
}

/// Decode the instruction at `pc` into `out`, returning how many ops it
/// took. The caller guarantees [`MAX_EXPANSION`] slots.
fn decode_one<B: VpBus>(bus: &mut B, pc: u32, out: &mut [IrInstr]) -> usize {
    let mut d = Dec {
        bus,
        pc,
        cur: pc,
        ops: [Op::Nop; MAX_EXPANSION],
        n: 0,
    };
    if d.one().is_err() {
        d.ops[0] = Op::Illegal;
        d.n = 1;
        d.cur = pc.wrapping_add(2);
    }
    let len = d.cur.wrapping_sub(d.pc) as u8;
    for (i, slot) in out[..d.n].iter_mut().enumerate() {
        *slot = IrInstr {
            op: d.ops[i],
            pc,
            len,
            retire: i + 1 == d.n,
        };
    }
    d.n
}

/// Decode the block at `pc` into `out` and return its op count. Stops at a
/// control transfer or when another instruction might not fit. With
/// `liveness` off every op computes all its flags, which is what a caller
/// observing the CCR between instructions needs. Zero ops means the first
/// instruction could not be fetched, which only happens behind an MMU.
pub fn decode_block<B: VpBus>(bus: &mut B, pc: u32, out: &mut [IrInstr], liveness: bool) -> usize {
    let mut n = 0;
    let mut pc = pc;
    while n + MAX_EXPANSION <= out.len() {
        if !bus.fetch_begin(pc, n == 0) {
            break;
        }
        let ops = decode_one(bus, pc, &mut out[n..]);
        if !bus.fetch_ok() {
            break;
        }
        n += ops;
        let last = &out[n - 1];
        if last.op.ends_block() {
            break;
        }
        pc = last.next_pc();
    }
    if liveness {
        passes::flag_liveness(&mut out[..n]);
    }
    n
}
