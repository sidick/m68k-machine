//! `jit = check`: each block that is translated runs both ways at once, by native code and by the interpreter, on the computer that
//! made the code. A board has no other oracle there (docs/jit-plan.md section 6).
//!
//! It runs on a CPU and memory of its own, which every address of the guest's is somewhere in. So no device is touched, and the
//! guest's own memory is as it was. The registers are the guest's the first time, and mostly made up after that.

use core::mem::MaybeUninit;
use core::ptr::addr_of_mut;

use super::Jit;
use crate::bus::VpBus;
use crate::cpu::{CpuState, VpCpu};
use crate::interp::{exec, settle_exit, Flow};
use crate::ir::IrInstr;
use crate::mem::VpMemory;

/// A power of two, and at least two pages: an access over the end of one is the interpreter's.
const MEMORY: usize = 1 << 14;
/// How often a block is run.
const TIMES: u32 = 16;

struct Side {
    cpu: VpCpu,
    memory: [u8; MEMORY],
}

/// What it needs. Too large for a stack, as [`super::JitTables`] is.
pub struct Checker {
    native: Side,
    plain: Side,
    random: u32,
}

impl Checker {
    /// In place.
    pub fn new(place: &mut MaybeUninit<Checker>) -> &mut Checker {
        const NEW: &VpCpu = &VpCpu::new();
        let p = place.as_mut_ptr();
        // SAFETY: every field is written: the CPUs as copies of one that owns nothing, and the rest is integers.
        let c = unsafe {
            p.write_bytes(0, 1);
            addr_of_mut!((*p).native.cpu).copy_from_nonoverlapping(NEW, 1);
            addr_of_mut!((*p).plain.cpu).copy_from_nonoverlapping(NEW, 1);
            place.assume_init_mut()
        };
        c.random = 0x02F6_E2B1;
        for i in 0..MEMORY {
            c.plain.memory[i] = (random(&mut c.random) >> 24) as u8;
        }
        c.native.memory.copy_from_slice(&c.plain.memory);
        c
    }
}

fn random(state: &mut u32) -> u32 {
    *state ^= *state << 13;
    *state ^= *state >> 17;
    *state ^= *state << 5;
    state.wrapping_mul(0x9E37_79B1)
}

/// The guest's state, or one with other registers and flags.
fn start(cpu: &CpuState, pc: u32, vary: bool, seed: &mut u32) -> CpuState {
    let mut s = cpu.clone();
    s.pc = pc;
    s.irq_level = 0;
    if vary {
        for i in 0..16 {
            let n = random(seed);
            // Conditions differ where two are the same, which they never are by chance.
            let other = s.r[n as usize & 15];
            let r = &mut s.r[i];
            match n >> 29 {
                0 => {}
                1 | 5 => *r = other,
                2 => *r = n & 0x3F,
                3 => *r = [0, u32::MAX, 0x7FFF_FFFF, 0x8000_0000][n as usize & 3],
                4 => *r = (n as i16) as u32,
                _ => *r = random(seed),
            }
        }
        s.ccr = random(seed) as u8 & 0x1F;
    }
    s
}

impl Jit<'_> {
    /// Whether the block at `head`, of `count` instructions, does what `ir` does. It has no way yet to go on to another.
    #[cold]
    #[inline(never)]
    pub(super) fn same(&mut self, cpu: &CpuState, ir: &[IrInstr], head: usize, count: u32) -> bool {
        let Some(c) = self.checker.take() else {
            return true;
        };
        let helped = (self.t.context.calls, self.t.context.misses);
        let pc = ir[0].pc;
        let mut same = true;
        {
            let (mut ours, mut theirs) = (
                VpMemory::new(&mut c.native.memory),
                VpMemory::new(&mut c.plain.memory),
            );
            c.native.cpu.mmu.see_map(ours.map_generation());
            for time in 0..TIMES {
                let state = start(cpu, pc, time != 0, &mut c.random);
                c.plain.cpu.state = state.clone();
                c.native.cpu.state = state;
                let VpCpu { state: a, mmu } = &mut c.native.cpu;
                let code = self.address(head);
                let run = self.enter(&mut ours, a, mmu, code, count as i32, 0);
                let b = &mut c.plain.cpu.state;
                let (n, exit) = interpret(b, &mut theirs, ir, run.instructions, run.exit.is_some());
                // Of use to a host only, and native code leaves them alone.
                (a.ppc, a.took_exception) = (b.ppc, b.took_exception);
                self.stats.checks += 1;
                same &= run.instructions + u32::from(run.exit.is_some()) != 0
                    && (run.instructions, run.exit) == (n, exit)
                    && a == b
                    && ours.as_slice() == theirs.as_slice();
                if !same {
                    break;
                }
            }
        }
        if !same {
            c.native.memory.copy_from_slice(&c.plain.memory);
            if self.stats.wrong == 0 {
                self.stats.first_wrong = pc;
            }
            self.stats.wrong += 1;
        }
        (self.t.context.calls, self.t.context.misses) = helped;
        self.checker = Some(c);
        same
    }
}

/// `n` instructions of `ir`, and one more if that one `exits`.
fn interpret(
    cpu: &mut CpuState,
    bus: &mut VpMemory,
    ir: &[IrInstr],
    n: u32,
    exits: bool,
) -> (u32, Option<crate::VpExit>) {
    let mut done = 0;
    for i in ir {
        if done == n && !exits {
            break;
        }
        match exec(cpu, bus, i) {
            Flow::Next if i.retire => {
                done += 1;
                cpu.pc = i.next_pc();
            }
            Flow::Next => {}
            Flow::Jump(pc) => {
                cpu.pc = pc;
                return (done + 1, None);
            }
            Flow::Exit(e) => return (done + settle_exit(cpu, i, e), Some(e)),
        }
    }
    (done, None)
}
