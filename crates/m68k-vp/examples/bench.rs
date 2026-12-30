//! How fast compiled programs run, by the interpreter and as native code (docs/jit-plan.md):
//!
//! ```sh
//! cargo run --release -p m68k-vp --features jit --example bench
//! ```
//!
//! The programs are `bench/bench.bin`, from `scripts/build-m68k-bench.sh`, and need nothing of an Amiga. Both ways have to give
//! the same result after the same number of instructions. CoreMark's score is its rounds in a second.

use std::time::Instant;

use m68k_vp::{BlockCache, BlockSlot, IrInstr, VpCore, VpCpu, VpExit, VpMemory};

const IMAGE: &[u8] = include_bytes!("../bench/bench.bin");
const LOAD: usize = 0x1_0000;
const MEMORY: usize = 0x10_0000;
/// Where a program returns to, which is a STOP.
const BACK: usize = 0x100;

/// Each with the rounds that take the interpreter about a second.
const PROGRAMS: [(&str, u32); 3] = [("CoreMark", 1200), ("sort", 400), ("matrix, double", 1000)];

/// What a program returned, its instructions, and the best time of three.
#[derive(Clone, Copy)]
struct Outcome {
    result: u32,
    instructions: u64,
    seconds: f64,
}

fn run(number: usize, rounds: u32, native: bool) -> Option<Outcome> {
    let mut best: Option<Outcome> = None;
    for _ in 0..3 {
        let once = once(number, rounds, native)?;
        if best.is_none_or(|b| once.seconds < b.seconds) {
            best = Some(once);
        }
    }
    best
}

fn once(number: usize, rounds: u32, native: bool) -> Option<Outcome> {
    let mut buf = vec![0; MEMORY];
    buf[LOAD..LOAD + IMAGE.len()].copy_from_slice(IMAGE);
    buf[BACK..BACK + 4].copy_from_slice(&[0x4E, 0x72, 0x27, 0x00]);
    let sp = MEMORY - 64;
    for (i, v) in [BACK as u32, number as u32, rounds].into_iter().enumerate() {
        buf[sp + 4 * i..][..4].copy_from_slice(&v.to_be_bytes());
    }
    let mut memory = VpMemory::new(&mut buf);
    let (mut slots, mut ops) = (vec![BlockSlot::EMPTY; 4096], vec![IrInstr::EMPTY; 65536]);
    let mut cpu = VpCpu::new();
    let mut core = VpCore::new(&mut cpu, BlockCache::new(&mut slots, &mut ops));

    #[cfg(all(
        feature = "jit",
        any(target_arch = "aarch64", target_arch = "x86_64"),
        any(target_os = "macos", target_os = "linux")
    ))]
    let (mut code, mut tables) = (vp_jit::hosted::HostedCode::new(1 << 22)?, Box::new_uninit());
    if native {
        #[cfg(all(
            feature = "jit",
            any(target_arch = "aarch64", target_arch = "x86_64"),
            any(target_os = "macos", target_os = "linux")
        ))]
        {
            use m68k_vp::jit::{Jit, JitTables};
            core.jit = Jit::new(&mut code, JitTables::new(&mut tables));
        }
        #[cfg(not(all(
            feature = "jit",
            any(target_arch = "aarch64", target_arch = "x86_64"),
            any(target_os = "macos", target_os = "linux")
        )))]
        return None;
    }
    core.cpu.sys = 0x2700;
    core.cpu.cacr = 0x8000; // instruction cache on
    core.cpu.flush_pending = true;
    core.cpu.pc = LOAD as u32;
    core.cpu.r[15] = sp as u32;

    let mut instructions = 0;
    let start = Instant::now();
    loop {
        let r = core.run(&mut memory, 1 << 20, &[]);
        instructions += u64::from(r.instructions);
        match r.exit {
            VpExit::BudgetExhausted => {}
            VpExit::Stopped => break,
            exit => panic!("{exit:?} at {:#x}", core.cpu.pc),
        }
    }
    Some(Outcome {
        result: core.cpu.r[0],
        instructions,
        seconds: start.elapsed().as_secs_f64(),
    })
}

fn main() {
    let millions = |o: &Outcome| o.instructions as f64 / o.seconds / 1e6;
    println!(
        "{:<16}{:>16}{:>16}{:>10}   (millions of instructions a second)",
        "", "interpreter", "native code", "ratio"
    );
    for (number, (name, rounds)) in PROGRAMS.into_iter().enumerate() {
        let plain = run(number, rounds, false).unwrap();
        let Some(native) = run(number, rounds, true) else {
            println!("{name:<16}{:>16.0}{:>16}", millions(&plain), "none here");
            continue;
        };
        assert_eq!(
            (native.result, native.instructions),
            (plain.result, plain.instructions),
            "{name}"
        );
        println!(
            "{name:<16}{:>16.0}{:>16.0}{:>10.2}",
            millions(&plain),
            millions(&native),
            plain.seconds / native.seconds
        );
        if number == 0 {
            println!(
                "{:<16}{:>16.0}{:>16.0}",
                "  its score",
                f64::from(rounds) / plain.seconds,
                f64::from(rounds) / native.seconds
            );
        }
    }
}
