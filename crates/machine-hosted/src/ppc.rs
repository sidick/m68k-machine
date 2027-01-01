//! `--ppc-rom`: a PowerPC beside the 68k, for Emu68's `powerpc.library`
//! (`docs/powerpc-library-notes.md`). `ppc-vp` runs it, over the same memory.
//!
//! The two take turns on one thread. The PowerPC gets one after each chunk of the 68k's, at once
//! when the 68k rings for it, and all the time there is while the 68k sleeps. Its own ends
//! when it rings back. (Or it has a thread of its own: `ppc_thread.rs`.) So no access of one falls into the middle of one of the other's, and
//! neither the RAM nor the reservations of `lwarx` need more than one processor does.

use std::time::{Duration, Instant};

use m68k::AddressBus;
use machine_core::ppc::{PpcSide, ROM_MAX, SHARED_BASE, SHARED_BYTES};
use ppc_vp::{BlockCache, BlockSlot, Event, IrInstr, System};

use crate::bus::Bus;
use crate::console::Console;

/// As large as the 68k's (`cpu_vp.rs`).
const SLOTS: usize = 8 * 1024;
const OPS: usize = 256 * 1024;
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
const CODE_BYTES: usize = 16 * 1024 * 1024;

/// What `mfpvr` reads: Emu68's own, no real chip's.
const VERSION: u32 = 0xEE68_0000;

/// How long a turn is while the 68k has work too: a third of a raster line, so that device
/// time keeps up.
const TURN: Duration = Duration::from_micros(20);
/// Room for what the library says in one turn of either processor.
const LOG: usize = 4096;
/// Instructions between two looks at the clock.
pub const SLICE: u64 = 2048;
/// When the PowerPC goes on after a wait for a word of the shared RAM, or a reset, the 68k's rings are kept back until it waits again, or for so many
/// instructions. In `powerpc.library` such a word is the start of the PowerPC's kernel, which takes some 7,500 up to its first wait. The 68k
/// rings some microseconds after it has written it, and a ring in the middle of the start gets the PowerPC out of it, for good. That the word
/// has changed is not what decides: the kernel looks itself, and may see it first.
/// (`machine_core::link` has the same rule for a PowerPC on a thread of its own.)
pub const START: u64 = 100_000;
/// The most instructions of a turn whose length is random, a power of two.
const LONGEST: u32 = 12;

/// The RAM and the ROM, for as long as the machine is there.
pub fn load<'a>(path: &std::path::Path) -> Result<PpcSide<'a>, String> {
    let rom = std::fs::read(path).map_err(|e| format!("--ppc-rom {}: {e}", path.display()))?;
    let size = rom.len();
    let (shared, log) = (vec![0; SHARED_BYTES].leak(), vec![0; LOG].leak());
    PpcSide::new(shared, rom.leak(), log)
        .ok_or_else(|| format!("--ppc-rom: {size} bytes, not 1 to {ROM_MAX}"))
}

/// How a turn ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
    /// It has more to do.
    Busy,
    /// It rang for the 68k.
    Rang,
    /// It waits for the 68k, or until this [`machine_core::MachineBus::time`].
    Asleep(u64),
}

/// What either half of the library has said, and the line is not complete.
#[derive(Default)]
pub struct Said(Vec<u8>);

impl Said {
    /// Shows the lines that are.
    pub fn show(&mut self, bus: &mut Bus, console: &mut Console) {
        let Some(side) = bus.0.ppc() else { return };
        let line = &mut self.0;
        side.take_log(|text, lost| {
            line.extend_from_slice(text);
            if lost {
                line.extend_from_slice(b"[some is lost]\n");
            }
        });
        while let Some(end) = line.iter().position(|&b| b == b'\n') {
            let text: Vec<u8> = line.drain(..=end).collect();
            console.diag(&format!("ppc: {}", text[..end].escape_ascii()));
        }
    }
}

/// The processor as it is after power-on, with its storage.
pub fn new_system() -> System<'static> {
    let cache = BlockCache::new(
        vec![BlockSlot::EMPTY; SLOTS].leak(),
        vec![IrInstr::EMPTY; OPS].leak(),
    );
    let mut system = System::new(cache, 0);
    system.ppc.state.pvr = VERSION;
    system.frequency = machine_core::timer::HZ as u32;
    // What is at the low ones is the 68k's memory.
    system.high_vectors = true;
    system
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
pub fn start_jit(_: &mut System<'static>) -> Result<(), &'static str> {
    Err("it needs an aarch64 or x86-64 host")
}

/// Native code from here on, on the thread that this is called on.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub fn start_jit(system: &mut System<'static>) -> Result<(), &'static str> {
    use ppc_vp::jit::{Jit, JitTables};
    // Leaked like the rest of its storage.
    let memory = vp_jit::hosted::HostedCode::new(CODE_BYTES)
        .ok_or("this system gives no memory to run code from")?;
    let tables = JitTables::new(Box::leak(Box::new_uninit()));
    let jit = Jit::new(Box::leak(Box::new(memory)), tables)
        .ok_or("too little memory to run code from")?;
    system.ppc.jit = Some(jit);
    Ok(())
}

pub fn report(system: &System, instructions: u64, in_and_out: [u64; 2]) -> String {
    let cache = &system.ppc.cache;
    let line = format!(
        "ppc: {} instructions, {} blocks decoded, {} cache flushes, {} changed without one, \
         {} interrupts from the 68k and {} to it, PC={:#010x}",
        instructions,
        cache.decodes,
        cache.flushes,
        cache.stale,
        in_and_out[0],
        in_and_out[1],
        system.ppc.state.pc,
    );
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    if let Some(jit) = &system.ppc.jit {
        return format!("{line}\nppc jit: {:?}", jit.stats());
    }
    line
}

/// Whether the 68k starts the PowerPC's kernel by a word like this.
pub fn is_shared(word: u32) -> bool {
    word.wrapping_sub(SHARED_BASE) < SHARED_BYTES as u32
}

/// The PowerPC.
pub struct PpcCpu {
    system: System<'static>,
    instructions: u64,
    /// Its kernel may be starting, until it has run so many.
    starting: u64,
    /// The last turn ended in a wait for a word of the shared RAM.
    waited: bool,
    /// For turns of random length: what the next one comes from.
    random: Option<u64>,
    /// Interrupts from the 68k, and to it.
    in_and_out: [u64; 2],
    said: Said,
}

/// The machine, as the PowerPC sees it: as the 68k does. What is not there reads as ones, and is no
/// exception, or a program would be told more here than about the 68k's accesses.
struct View<'b, 'a>(&'b mut Bus<'a>);

impl<'a> View<'_, 'a> {
    /// The library's kernel has its ROM and its first stack up here, and the machine's bus looks
    /// here last.
    #[inline]
    fn own(&mut self, addr: u32) -> Option<&mut PpcSide<'a>> {
        // Not a borrow for each access elsewhere.
        if addr < SHARED_BASE {
            return None;
        }
        self.0 .0.ppc()
    }
}

impl ppc_vp::Bus for View<'_, '_> {
    #[inline]
    fn fetch(&mut self, addr: u32) -> Option<u32> {
        self.read32(addr)
    }
    #[inline]
    fn read8(&mut self, addr: u32) -> Option<u8> {
        Some(self.0.read_byte(addr))
    }
    #[inline]
    fn read16(&mut self, addr: u32) -> Option<u16> {
        Some(self.0.read_word(addr))
    }
    #[inline]
    fn read32(&mut self, addr: u32) -> Option<u32> {
        if let Some(value) = self.own(addr).and_then(|side| side.read_long(addr)) {
            return Some(value);
        }
        Some(self.0.read_long(addr))
    }
    #[inline]
    fn write8(&mut self, addr: u32, value: u8) -> Option<()> {
        self.0.write_byte(addr, value);
        Some(())
    }
    #[inline]
    fn write16(&mut self, addr: u32, value: u16) -> Option<()> {
        self.0.write_word(addr, value);
        Some(())
    }
    #[inline]
    fn write32(&mut self, addr: u32, value: u32) -> Option<()> {
        if !(self.own(addr)).is_some_and(|side| side.write_long(addr, value)) {
            self.0.write_long(addr, value);
        }
        Some(())
    }
    /// The 68k's direct map, if it has one, and what is only here: see [`View::own`].
    fn lend_page(&mut self, addr: u32) -> Option<ppc_vp::HostPage> {
        self.0 .5.as_ref()?;
        let page = match self.own(addr) {
            Some(side) => side.page(addr)?,
            None => self.0 .5.as_ref()?.lend_page(addr)?,
        };
        // SAFETY: as in `cpu_vp.rs`: the page is there until the map is dropped or its generation, which is never used again,
        // changes. The two processors take turns on this thread, and nothing else writes there while this one runs.
        Some(unsafe { ppc_vp::HostPage::new(page.memory, page.writable) })
    }
    #[inline]
    fn map_generation(&self) -> u64 {
        self.0 .5.as_ref().map_or(0, |map| map.generation())
    }
    fn time_base(&mut self) -> u64 {
        self.0 .0.time()
    }
}

impl PpcCpu {
    /// `turns`: see `--ppc-turns`.
    pub fn new(turns: Option<u64>) -> Self {
        PpcCpu {
            system: new_system(),
            instructions: 0,
            starting: START,
            waited: false,
            random: turns,
            in_and_out: [0; 2],
            said: Said::default(),
        }
    }

    /// Native code from here on.
    pub fn start_jit(&mut self) -> Result<(), &'static str> {
        start_jit(&mut self.system)
    }

    /// A turn of at most [`TURN`].
    pub fn turn(&mut self, bus: &mut Bus, console: &mut Console) -> Turn {
        let start = Instant::now();
        let mut rang = false;
        loop {
            let turn = self.run(bus, console, SLICE);
            rang |= turn == Turn::Rang;
            let over = match turn {
                Turn::Asleep(_) => true,
                Turn::Rang => true,
                Turn::Busy => start.elapsed() >= TURN,
            };
            if over {
                return if rang { Turn::Rang } else { turn };
            }
        }
    }

    /// A turn at a fixed speed: of `instructions`, or a random number of them.
    pub fn line(&mut self, bus: &mut Bus, console: &mut Console, instructions: u64) {
        let n = match &mut self.random {
            None => instructions,
            Some(x) => {
                // SplitMix64. As many turns below 8 as above 512: what matters is where a turn ends.
                *x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
                let mut r = (*x ^ *x >> 30).wrapping_mul(0xBF58_476D_1CE4_E5B9);
                r = (r ^ r >> 27).wrapping_mul(0x94D0_49BB_1331_11EB);
                r ^= r >> 31;
                1 + (r >> 32) % (1 << (r as u32 % (LONGEST + 1)))
            }
        };
        self.run(bus, console, n);
    }

    /// A turn of at most so many instructions.
    fn run(&mut self, bus: &mut Bus, console: &mut Console, instructions: u64) -> Turn {
        let now = bus.0.time();
        if let Some(side) = bus.0.ppc() {
            if side.take_restart() {
                self.system.reset(now);
                self.starting = self.instructions + START;
                self.waited = false;
            }
            let written = side.take_written();
            // A ring without a write was before the start.
            if !written && self.instructions >= self.starting && side.take_interrupt() {
                self.system.external = true;
                self.in_and_out[0] += 1;
            }
            if written || core::mem::take(&mut self.waited) {
                self.starting = self.instructions + START;
            }
        }
        let (event, count) = self.system.run(&mut View(bus), instructions);
        self.instructions += count;
        self.said.show(bus, console);
        if let Some(side) = bus.0.ppc() {
            let word = match event {
                Event::Wait { word, .. } => word,
                _ => None,
            };
            side.watch(word);
            if matches!(event, Event::Wait { .. }) {
                let kept = self.instructions < self.starting && side.interrupt_waits();
                self.starting = 0;
                self.waited = word.is_some_and(is_shared);
                if kept {
                    return Turn::Busy;
                }
            }
        }
        match event {
            Event::Limit | Event::Stub => Turn::Busy,
            Event::Wait { until, .. } => Turn::Asleep(until),
            Event::Doorbell => {
                self.in_and_out[1] += 1;
                bus.0.ppc_rings();
                Turn::Rang
            }
        }
    }

    pub fn report(&self) -> String {
        report(&self.system, self.instructions, self.in_and_out)
    }
}
