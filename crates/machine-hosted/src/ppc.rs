//! `--ppc-rom`: a PowerPC beside the 68k, for Emu68's `powerpc.library`
//! (`docs/powerpc-library-notes.md`). `ppc-vp` runs it, over the same memory.
//!
//! The two take turns on one thread. The PowerPC gets one after each chunk of the 68k's, at once
//! when the 68k rings for it, and all the time there is while the 68k sleeps. Its own ends
//! when it rings back. So no access of one falls into the middle of one of the other's, and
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

/// What `mfpvr` reads: Emu68's own, no real chip's.
const VERSION: u32 = 0xEE68_0000;

/// How long a turn is while the 68k has work too: a third of a raster line, so that device
/// time keeps up.
const TURN: Duration = Duration::from_micros(20);
/// Room for what the library says in one turn of either processor.
const LOG: usize = 4096;
/// Instructions between two looks at the clock.
const SLICE: u64 = 2048;
/// How long a turn may be that begins with the change of a word that the PowerPC has waited for. Only the kernel's start
/// does that. It takes some 7,500 instructions up to the first wait for an interrupt, and is to be over before the
/// 68k goes on.
const START: Duration = Duration::from_millis(2);
/// See [`PpcCpu::patience`]: a microsecond or two.
const WATCHED: u32 = 500;

/// The RAM and the ROM, for as long as the machine is there.
pub fn load(path: &std::path::Path) -> Result<PpcSide<'static>, String> {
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

/// The PowerPC.
pub struct PpcCpu {
    system: System<'static>,
    instructions: u64,
    /// Interrupts from the 68k, and to it.
    in_and_out: [u64; 2],
    /// It waits for a word of memory to change.
    watches: bool,
    line: Vec<u8>,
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
    fn time_base(&mut self) -> u64 {
        self.0 .0.time()
    }
}

impl PpcCpu {
    pub fn new() -> Self {
        let cache = BlockCache::new(
            vec![BlockSlot::EMPTY; SLOTS].leak(),
            vec![IrInstr::EMPTY; OPS].leak(),
        );
        let mut system = System::new(cache, 0);
        system.ppc.state.pvr = VERSION;
        system.frequency = machine_core::timer::HZ as u32;
        // What is at the low ones is the 68k's memory.
        system.high_vectors = true;
        PpcCpu {
            system,
            instructions: 0,
            in_and_out: [0; 2],
            watches: false,
            line: Vec::new(),
        }
    }

    /// The most of its budget that the 68k should use before the next turn, if that matters. A PowerPC that waits for a
    /// word of memory to change sees it at once where both run together, and what the 68k does next may count on that:
    /// `powerpc.library` rings some microseconds after it has told the PowerPC to start, and a ring
    /// that comes before the PowerPC has started gets it out of that, for good. See [`START`] too.
    pub fn patience(&self) -> Option<u32> {
        self.watches.then_some(WATCHED)
    }

    /// A turn of at most [`TURN`].
    pub fn turn(&mut self, bus: &mut Bus, console: &mut Console) -> Turn {
        let start = Instant::now();
        let watched = self.watches;
        let mut rang = false;
        loop {
            let turn = self.run(bus, console, SLICE);
            rang |= turn == Turn::Rang;
            let starting = watched && !self.watches && start.elapsed() < START;
            let over = match turn {
                Turn::Busy => start.elapsed() >= TURN,
                Turn::Rang => true,
                Turn::Asleep(_) => return if rang { Turn::Rang } else { turn },
            };
            if over && !starting {
                return if rang { Turn::Rang } else { turn };
            }
        }
    }

    /// A turn of at most so many instructions.
    pub fn run(&mut self, bus: &mut Bus, console: &mut Console, instructions: u64) -> Turn {
        let now = bus.0.time();
        if let Some(side) = bus.0.ppc() {
            if side.take_restart() {
                self.system.reset(now);
            }
            if side.take_interrupt() {
                self.system.external = true;
                self.in_and_out[0] += 1;
            }
        }
        let (event, count) = self.system.run(&mut View(bus), instructions);
        self.instructions += count;
        self.log(bus, console);
        self.watches = matches!(event, Event::Wait { word: Some(_), .. });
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

    /// Shows what either half of the library has said.
    fn log(&mut self, bus: &mut Bus, console: &mut Console) {
        let Some(side) = bus.0.ppc() else { return };
        let line = &mut self.line;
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

    pub fn report(&self) -> String {
        let cache = &self.system.ppc.cache;
        format!(
            "ppc: {} instructions, {} blocks decoded, {} cache flushes, {} changed without one, \
             {} interrupts from the 68k and {} to it, PC={:#010x}",
            self.instructions,
            cache.decodes,
            cache.flushes,
            cache.stale,
            self.in_and_out[0],
            self.in_and_out[1],
            self.system.ppc.state.pc,
        )
    }
}
