//! How fast compiled programs run, here and on `volamos-ppc`:
//!
//! ```sh
//! cargo run --release -p ppc-vp --example bench
//! ```
//!
//! The programs are `bench/bench.bin`, from `scripts/build-ppc-bench.sh`. Both
//! have to give the same result after the same number of instructions.

use std::time::Instant;

use ppc_vp::cache::MAX_OPS;
use ppc_vp::{BlockCache, BlockSlot, IrInstr, Ppc};
use volamos_ppc as reference;

const IMAGE: &[u8] = include_bytes!("../bench/bench.bin");
const LOAD: usize = 0x1_0000;
const MEMORY: usize = 0x10_0000;
/// Where a program returns to.
const BACK: u32 = 0x100;

/// Each with the rounds that take about a second.
const PROGRAMS: [(&str, u32); 5] = [
    ("CoreMark", 1500),
    ("sort", 500),
    ("matrix, double", 2000),
    ("mandelbrot, double", 100),
    ("vertices, single", 30000),
];

struct Memory(Box<[u8]>);

impl Memory {
    fn new() -> Self {
        let mut memory = vec![0; MEMORY];
        memory[LOAD..LOAD + IMAGE.len()].copy_from_slice(IMAGE);
        Memory(memory.into())
    }
    #[inline(always)]
    fn read<const N: usize>(&self, addr: u32) -> Option<[u8; N]> {
        let at = addr as usize;
        self.0.get(at..at + N)?.try_into().ok()
    }
    #[inline(always)]
    fn write<const N: usize>(&mut self, addr: u32, bytes: [u8; N]) -> Option<()> {
        let at = addr as usize;
        self.0.get_mut(at..at + N)?.copy_from_slice(&bytes);
        Some(())
    }
}

macro_rules! bus {
    ($of:path $(, $more:item)*) => {
        impl $of for Memory {
            #[inline(always)]
            fn fetch(&mut self, addr: u32) -> Option<u32> {
                self.read(addr).map(u32::from_be_bytes)
            }
            #[inline(always)]
            fn read8(&mut self, addr: u32) -> Option<u8> {
                self.read(addr).map(u8::from_be_bytes)
            }
            #[inline(always)]
            fn read16(&mut self, addr: u32) -> Option<u16> {
                self.read(addr).map(u16::from_be_bytes)
            }
            #[inline(always)]
            fn read32(&mut self, addr: u32) -> Option<u32> {
                self.read(addr).map(u32::from_be_bytes)
            }
            #[inline(always)]
            fn write8(&mut self, addr: u32, value: u8) -> Option<()> {
                self.write(addr, value.to_be_bytes())
            }
            #[inline(always)]
            fn write16(&mut self, addr: u32, value: u16) -> Option<()> {
                self.write(addr, value.to_be_bytes())
            }
            #[inline(always)]
            fn write32(&mut self, addr: u32, value: u32) -> Option<()> {
                self.write(addr, value.to_be_bytes())
            }
            fn time_base(&mut self) -> u64 {
                0
            }
            $($more)*
        }
    };
}
bus!(
    ppc_vp::Bus,
    #[inline(always)]
    fn read64(&mut self, addr: u32) -> Option<u64> {
        self.read(addr).map(u64::from_be_bytes)
    },
    #[inline(always)]
    fn write64(&mut self, addr: u32, value: u64) -> Option<()> {
        self.write(addr, value.to_be_bytes())
    }
);
bus!(reference::Bus);

/// What a program returned, its instructions, and how long it took.
struct Outcome {
    result: u32,
    instructions: u64,
    seconds: f64,
}

/// Sets the registers of either processor for program `number`.
macro_rules! start {
    ($state:expr, $number:expr, $rounds:expr) => {
        $state.pc = (LOAD + 4 * $number) as u32;
        $state.lr = BACK;
        $state.gpr[1] = MEMORY as u32 - 64;
        $state.gpr[3] = $rounds;
    };
}

fn ours(number: usize, rounds: u32) -> Outcome {
    let mut memory = Memory::new();
    let (mut slots, mut ops) = (
        vec![BlockSlot::EMPTY; 4096],
        vec![IrInstr::EMPTY; 256 * MAX_OPS],
    );
    let mut ppc = Ppc::new(BlockCache::new(&mut slots, &mut ops));
    ppc.set_stubs(BACK..BACK + 4);
    start!(ppc.state, number, rounds);
    let start = Instant::now();
    let (stop, instructions) = ppc.run(&mut memory, u64::MAX);
    let seconds = start.elapsed().as_secs_f64();
    assert_eq!(stop, ppc_vp::Stop::Stub, "at {:x}", ppc.state.pc);
    Outcome {
        result: ppc.state.gpr[3],
        instructions,
        seconds,
    }
}

fn theirs(number: usize, rounds: u32) -> Outcome {
    let mut memory = Memory::new();
    let mut ppc = reference::Ppc::default();
    ppc.set_stubs(BACK..BACK + 4);
    start!(ppc.state, number, rounds);
    let start = Instant::now();
    let (stop, instructions) = ppc.run(&mut memory, u64::MAX);
    let seconds = start.elapsed().as_secs_f64();
    assert_eq!(stop, reference::Stop::Stub, "at {:x}", ppc.state.pc);
    Outcome {
        result: ppc.state.gpr[3],
        instructions,
        seconds,
    }
}

fn median(mut run: impl FnMut() -> Outcome) -> Outcome {
    let mut outcomes = [run(), run(), run()];
    outcomes.sort_by(|a, b| a.seconds.total_cmp(&b.seconds));
    let [_, middle, _] = outcomes;
    middle
}

fn main() {
    println!("M instructions/s, median of three runs\n");
    println!("{:<20} {:>11} {:>8}", "", "volamos-ppc", "ppc-vp");
    for (number, (name, rounds)) in PROGRAMS.into_iter().enumerate() {
        let new = median(|| ours(number, rounds));
        let old = median(|| theirs(number, rounds));
        assert_eq!(
            (new.result, new.instructions),
            (old.result, old.instructions),
            "{name}"
        );
        let speed = |outcome: &Outcome| outcome.instructions as f64 / outcome.seconds / 1e6;
        print!(
            "{name:<20} {:>11.0} {:>8.0} {:>6.1}x",
            speed(&old),
            speed(&new),
            old.seconds / new.seconds
        );
        if number == 0 {
            assert_eq!(new.result, 1, "CoreMark's own check failed");
            print!(
                "   {:.0} and {:.0} iterations/s",
                f64::from(rounds) / old.seconds,
                f64::from(rounds) / new.seconds
            );
        }
        println!();
    }
}
