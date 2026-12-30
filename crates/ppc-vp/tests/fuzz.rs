//! Random programs, on this crate and on `volamos-ppc`, which it is from: all
//! registers, all memory, why a run stopped and after how many instructions
//! have to be the same.
//!
//! `PPC_FUZZ=n` runs `n` times as many, `PPC_SEED=n` other ones.

use std::collections::BTreeMap;

use ppc_vp::cache::MAX_OPS;
use ppc_vp::{decode, BlockCache, BlockSlot, Insn, IrInstr, Op, Ppc, PpcState, Stop};
use volamos_ppc as reference;

mod native;
use native::Native;

const CODE: u32 = 0x1_0000;
const CODE_WORDS: usize = 96;
const DATA_SIZE: usize = 0x1000;
/// Addresses whose top half is this have no memory. All others are the data,
/// again and again, except where the code is, which can only be fetched.
const NOWHERE: u32 = 0xDEAD;

#[derive(Clone, PartialEq)]
struct Memory {
    code: Vec<u32>,
    data: Vec<u8>,
    time: u64,
}

impl Memory {
    fn fetch(&mut self, addr: u32) -> Option<u32> {
        let at = addr.checked_sub(CODE)? as usize / 4;
        self.code.get(at).copied()
    }
    fn read<const N: usize>(&mut self, addr: u32) -> Option<[u8; N]> {
        // By the address of each byte, as an access can go over an edge.
        let mut bytes = [0; N];
        for (i, byte) in bytes.iter_mut().enumerate() {
            let addr = addr.wrapping_add(i as u32);
            if addr >> 16 == NOWHERE {
                return None;
            }
            *byte = self.data[addr as usize % DATA_SIZE];
        }
        Some(bytes)
    }
    fn write<const N: usize>(&mut self, addr: u32, bytes: [u8; N]) -> Option<()> {
        self.read::<N>(addr)?;
        for (i, byte) in bytes.into_iter().enumerate() {
            self.data[addr.wrapping_add(i as u32) as usize % DATA_SIZE] = byte;
        }
        Some(())
    }
    fn time_base(&mut self) -> u64 {
        self.time = self.time.wrapping_mul(5).wrapping_add(0x1_2345_6789);
        self.time
    }
}

macro_rules! bus {
    ($of:path $(, $more:item)*) => {
        impl $of for Memory {
            fn fetch(&mut self, addr: u32) -> Option<u32> {
                self.fetch(addr)
            }
            fn read8(&mut self, addr: u32) -> Option<u8> {
                self.read(addr).map(u8::from_be_bytes)
            }
            fn read16(&mut self, addr: u32) -> Option<u16> {
                self.read(addr).map(u16::from_be_bytes)
            }
            fn read32(&mut self, addr: u32) -> Option<u32> {
                self.read(addr).map(u32::from_be_bytes)
            }
            fn write8(&mut self, addr: u32, value: u8) -> Option<()> {
                self.write(addr, value.to_be_bytes())
            }
            fn write16(&mut self, addr: u32, value: u16) -> Option<()> {
                self.write(addr, value.to_be_bytes())
            }
            fn write32(&mut self, addr: u32, value: u32) -> Option<()> {
                self.write(addr, value.to_be_bytes())
            }
            fn time_base(&mut self) -> u64 {
                self.time_base()
            }
            $($more)*
        }
    };
}
bus!(
    ppc_vp::Bus,
    /// Not all of the pages, and some only to read, so that native code has to ask here too.
    fn lend_page(&mut self, addr: u32) -> Option<ppc_vp::HostPage> {
        let there = addr >> 16 != NOWHERE && addr >> 12 & 7 != 3;
        let data = std::ptr::NonNull::new(self.data.as_mut_ptr())?;
        // SAFETY: a page of data, which stays where it is for as long as the memory does.
        there.then(|| unsafe { ppc_vp::HostPage::new(data, addr >> 12 & 7 != 5) })
    }
);
bus!(reference::Bus);

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (((self.next() >> 32) * n as u64) >> 32) as usize
    }
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
    fn word(&mut self) -> u32 {
        match self.below(6) {
            0 => self.below(40) as u32,
            1 => (self.below(40) as u32).wrapping_neg(),
            2 => 1 << self.below(32),
            3 => 0x7FFF_FFFE + self.below(4) as u32,
            4 if self.one_in(8) => NOWHERE << 16 | self.below(0x1_0000) as u32,
            _ => self.next() as u32,
        }
    }
    fn double(&mut self) -> u64 {
        let sign = self.next() << 63;
        match self.below(14) {
            0 => sign,
            // Where a word ends, and where normalized singles do.
            12 => {
                let near = [-1.5, -1.0, -0.5, 0.0, 0.5, 1.0][self.below(6)];
                (2_147_483_648.0f64 + near).to_bits() | sign
            }
            13 => {
                let power = [2.0f32.powi(-63), f32::MIN_POSITIVE, 1.0][self.below(3)];
                let near = power.to_bits() + self.below(4) as u32 - 1;
                f64::from(f32::from_bits(near)).to_bits() | sign
            }
            1 => (self.below(200) as f64).to_bits() | sign,
            2 => (self.below(200) as f64 / 8.0).to_bits() | sign,
            // Single-precision numbers of all sizes, then the others.
            3 | 4 => f64::from(f32::from_bits(self.next() as u32)).to_bits(),
            5 | 6 => f64::from(self.next() as i32 as f32 / 1024.0).to_bits(),
            7 => self.next(),
            8 => {
                [
                    0x7FF0 << 48,
                    0x7FF8 << 48,
                    0x7FF0_0000_0000_0001,
                    1,
                    1 << 52,
                ][self.below(5)]
                    | sign
            }
            // About as large as each other, so that sums cancel and round.
            _ => (1023 - self.below(3) as u64) << 52 | self.next() >> 12 | sign,
        }
    }
}

/// Each instruction there is, once.
fn instructions() -> Vec<(Op, u32)> {
    let mut found = BTreeMap::new();
    for primary in 0..64u32 {
        for extended in 0..1024u32 {
            let word = primary << 26 | extended << 1;
            if let Some(op) = decode(Insn(word)) {
                found.entry(op.name()).or_insert((op, word));
            }
        }
    }
    found.into_values().collect()
}

/// What programs are made of.
struct Programs {
    all: Vec<(Op, u32)>,
    float: Vec<(Op, u32)>,
}

impl Programs {
    fn new() -> Self {
        let all = instructions();
        let is_float = |&(_, word): &(Op, u32)| matches!(word >> 26, 59 | 63 | 48..=55);
        let float = all.iter().copied().filter(is_float).collect();
        Programs { all, float }
    }

    /// An instruction with random operands, to be at `at` in the code.
    fn instruction(&self, random: &mut Random, at: usize, mostly_float: bool) -> u32 {
        loop {
            let from = if mostly_float && !random.one_in(4) {
                &self.float
            } else {
                &self.all
            };
            let (op, mut word) = from[random.below(from.len())];
            // Those that end a run for sure, or nearly.
            let rare = matches!(
                op,
                Op::Sc
                    | Op::Rfi
                    | Op::Mfmsr
                    | Op::Mtmsr
                    | Op::Dcbi
                    | Op::Eciwx
                    | Op::Ecowx
                    | Op::Tw
                    | Op::Twi
                    | Op::Lwarx
                    | Op::Stwcx
                    | Op::Lswx
                    | Op::Stswx
            );
            if rare && !random.one_in(30) {
                continue;
            }
            let primary = word >> 26;
            let bits = random.next() as u32;
            // Few registers, so that instructions have to do with each other.
            let few = if random.one_in(4) { 31 } else { 7 };
            word |= bits & few << 21 | (bits >> 3) & few << 16 | (bits >> 9) & few << 11;
            match primary {
                16 | 18 => {
                    let to = random.below(CODE_WORDS) as i32 - at as i32;
                    let field = if primary == 16 { 0xFFFC } else { 0x03FF_FFFC };
                    word = primary << 26 | (to * 4) as u32 & field | u32::from(random.one_in(5));
                    if primary == 16 {
                        word |= (random.next() as u32 & 0x3FF) << 16;
                    }
                }
                59 | 63 => {
                    // frC, if it is one of those that have it.
                    if word & 0x7C0 == 0 && decode(Insn(word | 1 << 6)) == Some(op) {
                        word |= (random.next() as u32 & few) << 6;
                    }
                    word |= u32::from(random.one_in(6));
                }
                0..=15 | 20..=58 if primary != 31 => {
                    word = word & !0xFFFF | random.word() & 0xFFFF;
                }
                _ => {
                    word |= u32::from(random.one_in(4)) | u32::from(random.one_in(8)) << 10;
                }
            }
            if matches!(op, Op::Mfspr | Op::Mtspr | Op::Mftb) && !random.one_in(20) {
                let spr = match op {
                    Op::Mftb => [268, 269][random.below(2)],
                    _ => [1, 8, 9][random.below(3)],
                };
                word = word & !0x1F_F800 | (spr & 31) << 16 | spr >> 5 << 11;
            }
            // Some of those bits make another instruction of it.
            if decode(Insn(word)) == Some(op) || random.one_in(200) {
                return word;
            }
        }
    }
}

/// A new start: from most places a program soon stops for good.
fn randomize(random: &mut Random, state: &mut PpcState) {
    state.pc = CODE + 4 * random.below(CODE_WORDS) as u32;
    state.lr = CODE + 4 * random.below(CODE_WORDS) as u32;
    state.ctr = match random.one_in(2) {
        true => random.below(20) as u32,
        false => CODE + 4 * random.below(CODE_WORDS) as u32,
    };
    state.cr = random.next() as u32;
    for gpr in &mut state.gpr {
        *gpr = random.word();
    }
    for fpr in &mut state.fpr {
        *fpr = random.double();
    }
    // Bits a program can set, the two that sum up the others left out,
    // and mostly those that most programs have.
    state.fpscr = match random.below(4) {
        0 => 0,
        1 | 2 => 0x8200_0000,
        _ => {
            let bits = random.next() as u32 & 0x9FF7_F0FF;
            bits & !0x01F8_0700 & !(bits << 22 & 0x1E00_0000) // none enabled is set
        }
    };
}

impl Programs {
    /// A program.
    fn code(&self, random: &mut Random) -> Vec<u32> {
        let mostly_float = random.one_in(2);
        let mut code: Vec<u32> = (0..CODE_WORDS)
            .map(|at| self.instruction(random, at, mostly_float))
            .collect();
        // Comparisons with a branch after them, mostly one that depends on them.
        for at in (0..CODE_WORDS - 1)
            .filter(|_| random.one_in(6))
            .collect::<Vec<_>>()
        {
            let compare = [Op::Cmpi, Op::Cmpli, Op::Cmp, Op::Cmpl, Op::AndiDot, Op::Add];
            let compare = compare[random.below(compare.len())];
            let (_, word) = self.all.iter().find(|(op, _)| *op == compare).unwrap();
            let field = random.below(8) as u32;
            code[at] = match compare {
                Op::AndiDot | Op::Add => word | random.next() as u32 & 0x00E7_3800 | 1,
                _ => word | field << 23 | random.next() as u32 & 0x0007_3807,
            };
            let field = match compare {
                _ if random.one_in(8) => random.below(8) as u32,
                Op::AndiDot | Op::Add => 0,
                _ => field,
            };
            let (bo, bit) = ([4, 12][random.below(2)], 4 * field + random.below(4) as u32);
            let to = (random.below(CODE_WORDS) as i32 - at as i32 - 1) * 4;
            code[at + 1] = 16 << 26 | bo << 21 | bit << 16 | to as u32 & 0xFFFC;
        }
        code
    }
}

/// The registers of `ours` in the reference's type.
fn converted(ours: &PpcState) -> reference::PpcState {
    reference::PpcState {
        gpr: ours.gpr,
        fpr: ours.fpr,
        fpscr: ours.fpscr,
        cr: ours.cr,
        xer: ours.xer,
        lr: ours.lr,
        ctr: ours.ctr,
        pc: ours.pc,
        reservation: ours.reservation,
        pvr: ours.pvr,
        supervisor: ours.supervisor,
    }
}

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name).map_or(default, |value| value.parse().expect(name))
}

#[test]
fn random_programs_run_as_on_volamos_ppc() {
    let programs = Programs::new();
    assert!(programs.all.len() > 170, "{}", programs.all.len());
    let mut random = Random(0x9E37_79B9_7F4A_7C15 ^ setting("PPC_SEED", 0) << 1);
    let (mut slots, mut ops) = (
        vec![BlockSlot::EMPTY; 64],
        vec![IrInstr::EMPTY; 8 * MAX_OPS],
    );
    let mut executed = 0;
    let (mut native, mut natively) = (Native::new(), 0);
    let mut stops = BTreeMap::new();
    for number in 0..3000 * setting("PPC_FUZZ", 1) {
        let code = programs.code(&mut random);
        let mut memory = Memory {
            code,
            data: (0..DATA_SIZE).map(|_| random.next() as u8).collect(),
            time: random.next(),
        };
        let mut memory_there = memory.clone();
        let mut ours = Ppc::new(BlockCache::new(&mut slots, &mut ops));
        native.give(&mut ours, random.below(3) as u8);
        let mut theirs = reference::Ppc::default();
        // Functions of the caller's, somewhere among the code.
        if random.one_in(4) {
            let stub = CODE + 4 * random.below(CODE_WORDS) as u32;
            ours.set_stubs(stub..stub + 8);
            theirs.set_stubs(stub..stub + 8);
        }
        for _ in 0..30 {
            randomize(&mut random, &mut ours.state);
            let state = &mut ours.state;
            let before = state.clone();
            theirs.state = converted(state);
            for _ in 0..1 + random.below(3) {
                let limit = random.below(300) as u64;
                let (stop, count) = ours.run(&mut memory, limit);
                let (stop_there, count_there) = theirs.run(&mut memory_there, limit);
                let stop = format!("{stop:x?}");
                let same = converted(&ours.state) == theirs.state
                    && memory == memory_there
                    && (&stop, count) == (&format!("{stop_there:x?}"), count_there);
                assert!(
                    same,
                    "program {number}, up to {limit} instructions\n{stop} {count}, not \
                     {stop_there:x?} {count_there}\nbefore {before:x?}\nis     {:x?}\n\
                     should {:x?}\n{}",
                    ours.state,
                    theirs.state,
                    listing(&memory.code)
                );
                executed += count;
                let kind = stop.split(['(', ' ']).next().unwrap().to_owned();
                *stops.entry(kind).or_insert(0) += 1;
            }
        }
        natively += Native::ran(&ours);
    }
    println!("{executed} instructions, {natively} by native code, {stops:?}");
    assert!(natively > executed / 4);
    // Or it has shown little.
    assert!(executed > 1_000_000, "{executed}");
    for stop in [
        "Limit",
        "Stub",
        "NoMemory",
        "BadAccess",
        "Trap",
        "Illegal",
        "Alignment",
    ] {
        assert!(stops.contains_key(stop), "no {stop} in {stops:?}");
    }
}

fn listing(code: &[u32]) -> String {
    let line = |(i, &word): (usize, &u32)| {
        let name = decode(Insn(word)).map_or("?", Op::name);
        format!("{:x}: {word:08x} {name}\n", CODE as usize + 4 * i)
    };
    code.iter().enumerate().map(line).collect()
}

/// With what a kernel can ask for: no FPRs, or that enabled exceptions stop the
/// program. The reference has neither, so blocks are compared with one
/// instruction at a time, which goes through the exact code only.
#[test]
fn blocks_stop_where_single_steps_do() {
    let programs = Programs::new();
    let mut random = Random(0xD1B5_4A32_D192_ED03 ^ setting("PPC_SEED", 0) << 1);
    let mut stops = BTreeMap::new();
    let mut executed = 0;
    let (mut native, mut natively) = (Native::new(), 0);
    for number in 0..1000 * setting("PPC_FUZZ", 1) {
        let mut memory = Memory {
            code: programs.code(&mut random),
            data: (0..DATA_SIZE).map(|_| random.next() as u8).collect(),
            time: random.next(),
        };
        let mut memory_there = memory.clone();
        let mut storage = [(); 2].map(|()| {
            (
                vec![BlockSlot::EMPTY; 64],
                vec![IrInstr::EMPTY; 8 * MAX_OPS],
            )
        });
        let [mut blocks, mut steps] = storage
            .each_mut()
            .map(|(slots, ops)| Ppc::new(BlockCache::new(slots, ops)));
        native.give(&mut blocks, random.below(3) as u8);
        for _ in 0..30 {
            randomize(&mut random, &mut blocks.state);
            steps.state = blocks.state.clone();
            let (float, traps) = (!random.one_in(4), !random.one_in(4));
            for ppc in [&mut blocks, &mut steps] {
                ppc.set_float(float);
                ppc.float_traps = traps;
            }
            let limit = random.below(300) as u64;
            let (stop, count) = blocks.run(&mut memory, limit);
            let mut there = 0;
            let stop_there = loop {
                if there == limit {
                    break Stop::Limit;
                }
                match steps.run(&mut memory_there, 1) {
                    (Stop::Limit, 1) => there += 1,
                    (stop, _) => break stop,
                }
            };
            assert!(
                blocks.state == steps.state
                    && memory == memory_there
                    && (stop, count) == (stop_there, there),
                "program {number}, float {float}, traps {traps}\n{stop:x?} {count}, not \
                 {stop_there:x?} {there}\nis     {:x?}\nshould {:x?}\n{}",
                blocks.state,
                steps.state,
                listing(&memory.code)
            );
            executed += count;
            let kind = format!("{stop:?}");
            let kind = kind.split(['(', ' ']).next().unwrap().to_owned();
            *stops.entry(kind).or_insert(0) += 1;
        }
        natively += Native::ran(&blocks);
    }
    println!("{executed} instructions, {natively} by native code, {stops:?}");
    assert!(natively > executed / 4);
    for stop in ["Limit", "NoFloat", "FloatException"] {
        assert!(stops.contains_key(stop), "no {stop} in {stops:?}");
    }
}
