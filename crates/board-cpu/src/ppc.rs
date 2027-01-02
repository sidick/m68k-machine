//! A PowerPC beside the 68k, for Emu68's `powerpc.library` (`docs/powerpc-library-notes.md`): `ppc-vp`, over the same memory.
//!
//! The two take turns on the one processor that a board uses. [`crate::paced::step`] gives the PowerPC one after each chunk of the 68k's,
//! which ends at once when the 68k rings, and [`crate::paced::wait`] all the time in which the 68k sleeps. Its own ends when it
//! rings back. So no access of one falls into the middle of one of the other's.
//!
//! Or the PowerPC has a processor of its own, where the board has found a second one that may be used (`beside`, `docs/smp-plan.md`).
//! [`Runs`] is either.

use core::mem::{size_of, MaybeUninit};

use machine_core::ppc::{Begin, PpcSide, SHARED_BASE};
use machine_core::rom::{identify, RomKind};
use machine_core::timer;
use ppc_vp::jit::{Jit, JitTables};
use ppc_vp::{BlockCache, BlockSlot, Event, HostPage, IrInstr, System};
use vp_jit::CodeMemory;

use crate::{fill, Bus};

pub use ppc_beside::Report;

/// As large as the 68k's.
const SLOTS: usize = 8 * 1024;
const OPS: usize = 256 * 1024;

/// What `mfpvr` reads: Emu68's own, no real chip's.
const VERSION: u32 = 0xEE68_0000;

/// How long a turn is while the 68k has work too, by [`machine_core::MachineBus::time`]: 20 µs, a third of a raster line, so that
/// device time keeps up.
const TURN: u64 = timer::HZ / 50_000;
/// Instructions between two looks at the clock.
const SLICE: u64 = 2048;

/// The PowerPC's decoded code, and what its native code needs: some MB, which a board only has for a PowerPC that is there.
pub struct Storage {
    slots: [MaybeUninit<BlockSlot>; SLOTS],
    ops: [MaybeUninit<IrInstr>; OPS],
    tables: MaybeUninit<JitTables>,
}

impl Storage {
    pub const BYTES: usize = size_of::<Storage>();

    /// In memory of at least [`Self::BYTES`], on a page's boundary.
    pub fn place(memory: &mut [u8]) -> Option<&mut Storage> {
        let at = memory.as_mut_ptr().cast::<Storage>();
        let fits = memory.len() >= Self::BYTES && at.is_aligned();
        // SAFETY: it has room there and is aligned, every part of it may be uninitialised, and the memory is lent for as long.
        fits.then(|| unsafe { &mut *at })
    }
}

/// Why there is none if [`machine_core::bootmod::size`] says so.
pub const TOO_BIG: &str = "its library is too big for the store together with the drivers";

/// Why there can be none beside this ROM, or beside AROS if there is none of the user's. AROS ends with an alert where the library starts.
pub fn refused(kickstart: Option<&[u8]>) -> Option<&'static str> {
    let aros = kickstart.is_none_or(|rom| identify(rom).is_some_and(|i| i.kind == RomKind::Aros));
    aros.then_some("its library does not run on AROS: it needs a Kickstart")
}

/// The machine's side of it, with a ROM that was read from a disk, and memory for what the library says.
pub fn side<'a>(
    shared: &'a mut [u8],
    rom: &'a [u8],
    log: &'a mut [u8],
) -> Result<PpcSide<'a>, &'static str> {
    // Emu68's is one of these. A copy that was cut off would only show by a 68k that waits for good.
    const UNIT: usize = 0x1_0000;
    Some(rom)
        .filter(|rom| rom.len().is_multiple_of(UNIT))
        .and_then(|rom| PpcSide::new(shared, rom, log))
        .ok_or("PPC.ROM has not the size of a ROM for it")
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
pub struct Ppc<'a> {
    system: System<'a>,
    /// Until there is a JIT.
    tables: Option<&'a mut MaybeUninit<JitTables>>,
    instructions: u64,
    /// Interrupts from the 68k, and to it.
    rings: [u64; 2],
}

/// The machine, as the PowerPC sees it: as the 68k does. What is not there reads as ones, and is no exception, or a program would be told more
/// here than about the 68k's accesses.
pub(crate) struct View<'b, 'a>(pub &'b mut Bus<'a>);

impl<'a> View<'_, 'a> {
    /// The library's kernel has its ROM and its first stack up here, and the machine's bus looks here last.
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
        Some(self.0.read(addr, |bus| bus.read_byte(addr)))
    }
    #[inline]
    fn read16(&mut self, addr: u32) -> Option<u16> {
        Some(self.0.read(addr, |bus| bus.read_word(addr)))
    }
    #[inline]
    fn read32(&mut self, addr: u32) -> Option<u32> {
        if let Some(value) = self.own(addr).and_then(|side| side.read_long(addr)) {
            return Some(value);
        }
        Some(self.0.read(addr, |bus| bus.read_long(addr)))
    }
    #[inline]
    fn write8(&mut self, addr: u32, value: u8) -> Option<()> {
        self.0.write(addr, |bus| bus.write_byte(addr, value));
        Some(())
    }
    #[inline]
    fn write16(&mut self, addr: u32, value: u16) -> Option<()> {
        self.0.write(addr, |bus| bus.write_word(addr, value));
        Some(())
    }
    #[inline]
    fn write32(&mut self, addr: u32, value: u32) -> Option<()> {
        if !(self.own(addr)).is_some_and(|side| side.write_long(addr, value)) {
            self.0.write(addr, |bus| bus.write_long(addr, value));
        }
        Some(())
    }
    fn lend_page(&mut self, addr: u32) -> Option<HostPage> {
        let page = match self.own(addr) {
            Some(side) => side.page(addr)?,
            None => self.0 .0.lend_page(addr)?,
        };
        // SAFETY: as in `vp.rs`, where the 68k gets the same. What is only here is there for as long as the machine. The two processors
        // take turns.
        Some(unsafe { HostPage::new(page.memory, page.writable) })
    }
    #[inline]
    fn map_generation(&self) -> u64 {
        self.0 .0.map_generation()
    }
    fn time_base(&mut self) -> u64 {
        self.0 .0.time()
    }
}

impl<'a> Ppc<'a> {
    /// As it is after power-on. The machine needs [`machine_core::MachineBus::with_ppc`].
    pub fn new(storage: &'a mut Storage) -> Self {
        let slots = fill(&mut storage.slots, BlockSlot::EMPTY);
        let ops = fill(&mut storage.ops, IrInstr::EMPTY);
        let mut system = System::new(BlockCache::new(slots, ops), 0);
        system.ppc.state.pvr = VERSION;
        system.frequency = timer::HZ as u32;
        // What is at the low ones is the 68k's memory.
        system.high_vectors = true;
        Ppc {
            system,
            tables: Some(&mut storage.tables),
            instructions: 0,
            rings: [0; 2],
        }
    }

    /// Run hot code as native code in `memory` from here on (docs/jit-plan.md). On x86-64 the board has turned SSE2 on.
    pub fn start_jit(&mut self, memory: &'a mut dyn CodeMemory) -> Result<(), &'static str> {
        let tables = self.tables.take().ok_or("it runs already")?;
        let jit = Jit::new(memory, JitTables::new(tables))
            .ok_or("there is too little memory, or the processor lacks an instruction (LAHF)")?;
        self.system.ppc.jit = Some(jit);
        Ok(())
    }

    /// A turn of at most [`TURN`].
    pub fn turn(&mut self, bus: &mut Bus) -> Turn {
        let end = bus.0.time() + TURN;
        loop {
            match self.run(bus, SLICE) {
                Turn::Busy if bus.0.time() < end => {}
                turn => return turn,
            }
        }
    }

    /// A turn of at most so many instructions.
    pub(crate) fn run(&mut self, bus: &mut Bus, instructions: u64) -> Turn {
        let now = bus.0.time();
        if let Some(side) = bus.0.ppc() {
            let Begin { restart, interrupt } = side.begin_turn(self.instructions);
            if restart {
                self.system.reset(now);
            }
            if interrupt {
                self.system.external = true;
                self.rings[0] += 1;
            }
        }
        let (event, count) = self.system.run(&mut View(bus), instructions);
        self.instructions += count;
        let wait = match event {
            Event::Wait { word, .. } => Some(word),
            _ => None,
        };
        let side = bus.0.ppc();
        if side.is_some_and(|side| side.end_turn(self.instructions, wait)) {
            return Turn::Busy;
        }
        match event {
            Event::Limit | Event::Stub => Turn::Busy,
            Event::Wait { until, .. } => Turn::Asleep(until),
            Event::Doorbell => {
                self.rings[1] += 1;
                bus.0.ppc_rings();
                Turn::Rang
            }
        }
    }

    /// For a processor of its own.
    #[cfg(target_arch = "x86_64")]
    pub(crate) fn into_system(self) -> System<'a> {
        self.system
    }

    pub fn report(&self) -> Report {
        Report {
            instructions: self.instructions,
            rings: self.rings,
            pc: self.system.ppc.state.pc,
            jit: self.system.ppc.jit.as_ref().map(Jit::stats),
        }
    }
}

/// How the PowerPC runs.
#[allow(clippy::large_enum_variant)]
pub enum Runs<'a> {
    InTurns(Ppc<'a>),
    /// On a processor of its own.
    #[cfg(target_arch = "x86_64")]
    Beside(crate::beside::Beside),
}

impl Runs<'_> {
    /// A turn, or what the PowerPC wants of this processor, which is no more than a moment.
    pub fn turn(&mut self, bus: &mut Bus) -> Turn {
        match self {
            Runs::InTurns(ppc) => ppc.turn(bus),
            #[cfg(target_arch = "x86_64")]
            Runs::Beside(beside) => match beside.attend(bus) {
                true => Turn::Rang,
                false => Turn::Asleep(u64::MAX),
            },
        }
    }

    /// The host has waited: a PowerPC that runs by itself may have ended that.
    pub fn look(&mut self, bus: &mut Bus) {
        match self {
            Runs::InTurns(_) => {
                let _ = bus;
            }
            #[cfg(target_arch = "x86_64")]
            Runs::Beside(beside) => {
                beside.attend(bus);
            }
        }
    }

    /// Where the PowerPC sleeps though the 68k has rung for it, which is a mistake of ours. Said once each time.
    pub fn stuck(&mut self) -> Option<u32> {
        match self {
            Runs::InTurns(_) => None,
            #[cfg(target_arch = "x86_64")]
            Runs::Beside(beside) => beside.stuck(),
        }
    }

    pub fn report(&self) -> Report {
        match self {
            Runs::InTurns(ppc) => ppc.report(),
            #[cfg(target_arch = "x86_64")]
            Runs::Beside(beside) => beside.report(),
        }
    }
}
