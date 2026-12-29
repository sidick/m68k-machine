//! Runs `tests/vectors/*.txt`: one instruction a line, what goes in and what
//! must have changed. They are volamos', whose `tools/compare_ppc_qemu.py` runs
//! the same files on QEMU.

use std::fmt::Write;
use std::path::Path;

use ppc_vp::cache::MAX_OPS;
use ppc_vp::{BlockCache, BlockSlot, Bus, IrInstr, Ppc, PpcState, Stop};

/// Where the instruction is: `BLOCK` in volamos' `tools/compare_ppc_qemu.py`, 8 words in.
const PC: u32 = 0x4020;
/// And where there is memory to load and store: 256 bytes, each its own offset.
const DATA: u32 = 0x5000;

struct Memory {
    insn: u32,
    data: Vec<u8>,
}

impl Memory {
    fn read<const N: usize>(&self, addr: u32) -> Option<[u8; N]> {
        let at = addr.checked_sub(DATA)? as usize;
        self.data.get(at..at + N)?.try_into().ok()
    }

    fn write<const N: usize>(&mut self, addr: u32, bytes: [u8; N]) -> Option<()> {
        let at = addr.checked_sub(DATA)? as usize;
        self.data.get_mut(at..at + N)?.copy_from_slice(&bytes);
        Some(())
    }
}

impl Bus for Memory {
    fn fetch(&mut self, addr: u32) -> Option<u32> {
        (addr == PC).then_some(self.insn)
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
        0
    }
}

/// How `stop=...` says the instruction stopped.
fn stop_name(stop: Stop) -> &'static str {
    match stop {
        Stop::Limit => "",
        Stop::Alignment { .. } => "align",
        Stop::Trap(_) | Stop::Illegal(_) => "program",
        Stop::SystemCall => "sc",
        _ => "other",
    }
}

/// Applies `r3=ff cr=1 m5004=1234 ...`, in hex: registers, and as many bytes
/// of memory as there are digits for. Returns what it says of a stop.
fn assign<'a>(state: &mut PpcState, memory: &mut Memory, assignments: &'a str) -> &'a str {
    let mut stop = "";
    for assignment in assignments.split_whitespace() {
        let (name, value) = assignment.split_once('=').expect(assignment);
        if name == "stop" {
            stop = value;
            state.pc = PC;
            continue;
        }
        if let Some(addr) = name.strip_prefix('m') {
            let addr = u32::from_str_radix(addr, 16).expect(assignment);
            for (i, at) in (0..value.len()).step_by(2).enumerate() {
                let byte = u8::from_str_radix(&value[at..at + 2], 16).expect(assignment);
                memory.write(addr + i as u32, [byte]).expect(assignment);
            }
            continue;
        }
        if let Some(Ok(n)) = name.strip_prefix('f').map(str::parse::<usize>) {
            state.fpr[n] = u64::from_str_radix(value, 16).expect(assignment);
            continue;
        }
        let value = u32::from_str_radix(value, 16).expect(assignment);
        if name == "reserved" {
            state.reservation = (value != 0).then_some(value);
            continue;
        }
        let register = match name {
            "cr" => &mut state.cr,
            "fpscr" => &mut state.fpscr,
            "xer" => &mut state.xer,
            "lr" => &mut state.lr,
            "ctr" => &mut state.ctr,
            "pc" => &mut state.pc,
            _ => &mut state.gpr[name[1..].parse::<usize>().expect(assignment)],
        };
        *register = value;
    }
    stop
}

/// Runs a file, and returns how many cases it had and what was wrong.
fn run_file(text: &str) -> (usize, String) {
    let mut wrong = String::new();
    let mut count = 0;
    for line in text.lines() {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        count += 1;
        let [insn, word, before, after] = line.split(';').collect::<Vec<_>>()[..] else {
            panic!("not four parts: {line}");
        };
        let word = u32::from_str_radix(word.trim(), 16).expect(line);

        let (mut slots, mut ops) = ([BlockSlot::EMPTY; 1], [IrInstr::EMPTY; MAX_OPS]);
        let mut ppc = Ppc::new(BlockCache::new(&mut slots, &mut ops));
        // Something of its own in each register, to show a wrong one.
        for (n, gpr) in ppc.state.gpr.iter_mut().enumerate() {
            *gpr = 0x0101_0101 * n as u32;
        }
        for (n, fpr) in ppc.state.fpr.iter_mut().enumerate() {
            *fpr = (2.0 + n as f64 / 128.0).to_bits();
        }
        let mut memory = Memory {
            insn: word,
            data: (0..=255).collect(),
        };
        assign(&mut ppc.state, &mut memory, before);
        let mut expected = ppc.state.clone();
        let mut expected_memory = Memory {
            insn: word,
            data: memory.data.clone(),
        };
        expected.pc = PC + 4;
        let expected_stop = assign(&mut expected, &mut expected_memory, after);
        if insn.starts_with("lwarx") && expected.reservation.is_some() {
            expected.reserved = expected.gpr[3]; // which the files do not say
        }

        ppc.state.pc = PC;
        let (stop, _) = ppc.run(&mut memory, 1);
        if memory.data != expected_memory.data {
            let _ = writeln!(wrong, "{insn}({before}): memory\n  {:x?}", memory.data);
        }
        if stop_name(stop) != expected_stop || ppc.state != expected {
            let _ = writeln!(
                wrong,
                "{insn}({before}): {stop:x?}\n  {:x?}\nnot\n  {expected:x?}",
                ppc.state
            );
        }
    }
    (count, wrong)
}

#[test]
fn every_vector_gives_what_the_manual_says() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/vectors");
    let mut total = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let (count, wrong) = run_file(&std::fs::read_to_string(&path).unwrap());
        assert!(wrong.is_empty(), "{}:\n{wrong}", path.display());
        total += count;
    }
    assert!(total > 100, "only {total} vectors found");
}
