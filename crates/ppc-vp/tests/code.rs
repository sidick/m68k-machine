//! Code that changes, and where code is decoded to.

use ppc_vp::cache::MAX_OPS;
use ppc_vp::{BlockCache, BlockSlot, Bus, IrInstr, Ppc, Stop};

/// Its address is 0. There is no other memory.
struct Memory(Vec<u32>);

impl Bus for Memory {
    fn fetch(&mut self, addr: u32) -> Option<u32> {
        self.0.get(addr as usize / 4).copied()
    }
    fn read8(&mut self, _: u32) -> Option<u8> {
        None
    }
    fn read16(&mut self, _: u32) -> Option<u16> {
        None
    }
    fn read32(&mut self, addr: u32) -> Option<u32> {
        self.fetch(addr)
    }
    fn write8(&mut self, _: u32, _: u8) -> Option<()> {
        None
    }
    fn write16(&mut self, _: u32, _: u16) -> Option<()> {
        None
    }
    fn write32(&mut self, addr: u32, value: u32) -> Option<()> {
        *self.0.get_mut(addr as usize / 4)? = value;
        Some(())
    }
    fn time_base(&mut self) -> u64 {
        0
    }
}

mod native;
use native::Native;

const NOP: u32 = 0x6000_0000;
const BLR: u32 = 0x4E80_0020;
const ICBI_0_R4: u32 = 0x7C00_27AC;
const ISYNC: u32 = 0x4C00_012C;
const STW_R5_0_R4: u32 = 0x90A4_0000;

fn li_r3(value: u32) -> u32 {
    0x3860_0000 | value
}

fn b(from: u32, to: u32) -> u32 {
    0x4800_0000 | to.wrapping_sub(from) & 0x03FF_FFFC
}

/// `BACK` is a function of the caller's, where the code returns to.
const BACK: u32 = 0x1000;

/// The test, without native code and with it for all blocks.
fn with_ppc(slots: usize, ops: usize, test: impl Fn(&mut Ppc)) {
    let mut native = Native::new();
    for with_native in [false, true] {
        let (mut slots, mut ops) = (vec![BlockSlot::EMPTY; slots], vec![IrInstr::EMPTY; ops]);
        let mut ppc = Ppc::new(BlockCache::new(&mut slots, &mut ops));
        if with_native {
            native.give(&mut ppc, 0);
        }
        ppc.set_stubs(BACK..BACK + 4);
        test(&mut ppc);
        assert!(!with_native || Native::ran(&ppc) > 0);
    }
}

/// Calls the function at 0. Returns its result.
fn call(ppc: &mut Ppc, memory: &mut Memory) -> u32 {
    ppc.state.pc = 0;
    ppc.state.lr = BACK;
    assert_eq!(ppc.run(memory, 1000).0, Stop::Stub);
    ppc.state.gpr[3]
}

#[test]
fn code_that_a_program_changes_and_says_so_is_new_at_once() {
    with_ppc(64, 4 * MAX_OPS, |ppc| {
        // Runs the function at 0x40, then writes another first instruction.
        let mut memory = Memory(vec![NOP; 0x20]);
        memory.0[..4].copy_from_slice(&[STW_R5_0_R4, ICBI_0_R4, ISYNC, b(12, 0x40)]);
        memory.0[0x10] = li_r3(1);
        memory.0[0x11] = BLR;
        ppc.state.gpr[4] = 0x40;
        for value in 1..5 {
            ppc.state.gpr[5] = li_r3(value);
            assert_eq!(call(ppc, &mut memory), value);
        }
        assert_eq!(ppc.cache.stale, 0);
        assert!(ppc.cache.flushes >= 4);
    });
}

#[test]
fn a_change_without_a_word_is_found_in_the_next_epoch() {
    with_ppc(64, 4 * MAX_OPS, |ppc| {
        let mut memory = Memory(vec![li_r3(1), BLR]);
        assert_eq!(call(ppc, &mut memory), 1);
        memory.0[0] = li_r3(2);
        // As on a processor whose cache still has it.
        assert_eq!(call(ppc, &mut memory), 1);
        for _ in 0..Native::epoch(ppc) / 2 {
            call(ppc, &mut memory);
        }
        assert_eq!(call(ppc, &mut memory), 2);
        assert_eq!(Native::stale(ppc), 1);
        assert_eq!(ppc.cache.decodes, 2);

        memory.0[0] = li_r3(3);
        ppc.flush_cache();
        assert_eq!(call(ppc, &mut memory), 3);
    });
}

#[test]
fn more_code_than_the_arena_has_room_for_runs() {
    with_ppc(1024, MAX_OPS, |ppc| {
        // 40 blocks of an addition with `Rc`, which takes two places, and a branch.
        let mut memory = Memory(Vec::new());
        for block in 0..40 {
            memory.0.push(0x3463_0001); // addic. r3,r3,1
            memory.0.push(b(8 * block + 4, 8 * block + 8));
        }
        memory.0.push(BLR);
        assert_eq!(call(ppc, &mut memory), 40);
        ppc.state.gpr[3] = 0;
        assert_eq!(call(ppc, &mut memory), 40);
        assert!(ppc.cache.flushes > 0);
    });
}

#[test]
fn a_limit_is_kept_to_the_instruction() {
    with_ppc(64, 4 * MAX_OPS, |ppc| {
        let mut memory = Memory(vec![0x3863_0001; 100]); // addi r3,r3,1
        for limit in [0, 1, 5, 31, 32, 31] {
            let before = ppc.state.gpr[3];
            assert_eq!(ppc.run(&mut memory, limit), (Stop::Limit, limit));
            assert_eq!(u64::from(ppc.state.gpr[3] - before), limit);
        }
        assert_eq!(ppc.run(&mut memory, 1), (Stop::NoMemory, 0));
        assert_eq!(ppc.state.pc, 400);
    });
}

#[test]
fn without_a_limit_a_change_is_found_too() {
    with_ppc(64, 4 * MAX_OPS, |ppc| {
        // Stores the `blr` over the branch back, and goes on without a word for as long as the old one is there.
        let mut memory = Memory(vec![NOP, STW_R5_0_R4, b(8, 0)]);
        (ppc.state.pc, ppc.state.lr) = (0, BACK);
        (ppc.state.gpr[4], ppc.state.gpr[5]) = (8, BLR);
        let (stop, count) = ppc.run(&mut memory, u64::MAX);
        assert_eq!(stop, Stop::Stub);
        assert!(count <= 2 * u64::from(Native::epoch(ppc)));
    });
}
