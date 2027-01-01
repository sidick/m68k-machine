//! Adapts [`machine_core::MachineBus`] to `m68k`'s [`AddressBus`] trait.
//!
//! Lives here for the same orphan-rule reason `tests/hello_guest.rs`
//! documents in `machine-core`: both `MachineBus` and `AddressBus` are
//! foreign to this crate, so neither side can carry a blanket `impl`.

use std::sync::atomic::{AtomicU32, Ordering};

use m68k::{AddressBus, FastMem};
use machine_core::pace::{tells_time, Pace};
use machine_core::MachineBus;

use crate::blitter_trace::BlitterTrace;
use crate::directmap::{DirectMap, PageType, ReadOutcome, WriteOutcome};
use crate::ppc_thread::Shared;
use crate::replay::{Player, Recorder};

/// Bus-access region, for the `BUS_COVERAGE` diagnostic (plan step 7.2):
/// which memory region a CPU access lands in, split from whether it is
/// an instruction fetch or a data access at the call site. Order matches
/// [`Coverage`]'s arrays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Region {
    /// Fast RAM's AUTOCONFIG-placed window ([`MachineBus::fast_ram_window`]
    /// -- asked, never a constant, per `docs/device-ledger.md`).
    Fast = 0,
    /// Chip RAM (`machine_core::CHIP_RAM_BASE..CHIP_RAM_END`) -- a fixed
    /// architectural range, not AUTOCONFIG-placed, so a constant is the
    /// right source here (same posture `machine-core`'s own `fast_region`
    /// takes).
    Chip = 1,
    /// The ROM window (`machine_core::ROM_BASE..ROM_END`) -- likewise
    /// fixed, not AUTOCONFIG-placed.
    Rom = 2,
    /// Anything else: custom chips, CIAs, AUTOCONFIG space, and every
    /// AUTOCONFIG-placed device board (hostblk, pktport, rtgboard, input,
    /// pcibridge, graphics) not lumped in above.
    Other = 3,
}

/// Bus-access counters for the `BUS_COVERAGE` diagnostic
/// (`docs/bus-fast-path-plan.md` step 7.2): instruction fetches
/// (`read_immediate_word`/`read_immediate_long`) and data accesses (every
/// other read/write), by [`Region`]. `None` unless `BUS_COVERAGE` is set
/// at [`Bus`] construction -- a plain run pays nothing for this, the same
/// "diagnostic gated at construction, not re-checked per access" posture
/// `docs/bus-fast-path-plan.md` §3.5 established for `SERIAL_REG_TRACE`.
#[derive(Default)]
pub struct Coverage {
    pub fetch: [u64; 4],
    pub data: [u64; 4],
}

impl Coverage {
    fn record(&mut self, region: Region, is_fetch: bool) {
        let slot = if is_fetch {
            &mut self.fetch
        } else {
            &mut self.data
        };
        slot[region as usize] += 1;
    }

    /// Render the percentages `run.rs` prints at the end of a
    /// `BUS_COVERAGE`-enabled run.
    pub fn format(&self) -> String {
        let names = ["fast RAM", "chip RAM", "ROM", "other"];
        let fetch_total: u64 = self.fetch.iter().sum();
        let data_total: u64 = self.data.iter().sum();
        let mut out = String::new();
        out.push_str("bus coverage (instruction fetches):\n");
        for (i, name) in names.iter().enumerate() {
            let pct = if fetch_total > 0 {
                100.0 * self.fetch[i] as f64 / fetch_total as f64
            } else {
                0.0
            };
            out.push_str(&format!("  {name:8}: {:>12} ({pct:5.1}%)\n", self.fetch[i]));
        }
        out.push_str("bus coverage (data accesses):\n");
        for (i, name) in names.iter().enumerate() {
            let pct = if data_total > 0 {
                100.0 * self.data[i] as f64 / data_total as f64
            } else {
                0.0
            };
            out.push_str(&format!("  {name:8}: {:>12} ({pct:5.1}%)\n", self.data[i]));
        }
        out
    }
}

/// PC of the instruction currently executing, stored by `run_guest`'s
/// per-instruction hook so the serial register trace below can attribute
/// accesses. Diagnostic only.
pub static LAST_PC: AtomicU32 = AtomicU32::new(0);

const CUSTOM_BASE: u32 = 0x00DF_F000;
const CUSTOM_END: u32 = 0x00E0_0000;

/// Diagnostic trace of every serial-related custom register access
/// (SERDATR/SERDAT/SERPER, plus INTENA/INTREQ writes touching the RBF or
/// TBE bits), gated on the `SERIAL_REG_TRACE` env var -- read once at
/// [`Bus`] construction into [`Bus`]'s own `.2` field rather than through
/// a `OnceLock` re-checked on every single access
/// (`docs/bus-fast-path-plan.md` §3.5: this ran once per byte/word/long
/// access on every guest instruction that touched the bus, whether or
/// not the trace was ever enabled). `enabled` is that cached bool, so
/// this is `#[inline]`: the common case (tracing off) is one branch and
/// nothing else.
#[inline]
fn trace_serial(enabled: bool, kind: &str, address: u32, value: u16) {
    if !enabled || !(CUSTOM_BASE..CUSTOM_END).contains(&address) {
        return;
    }
    let offset = (address - CUSTOM_BASE) as u16 & 0x1FE;
    let name = match offset {
        0x018 => "SERDATR",
        0x030 => "SERDAT",
        0x032 => "SERPER",
        0x09A if value & 0x0801 != 0 => "INTENA",
        0x09C if value & 0x0801 != 0 => "INTREQ",
        _ => return,
    };
    let pc = LAST_PC.load(Ordering::Relaxed);
    eprintln!("SERTRACE {kind} {name} val={value:#06x} pc={pc:#010x}");
}

/// `.1` is `--blitter-trace`'s recorder, `None` on a plain run (the
/// default) -- every write path below pays exactly one `if let Some`
/// check in that case and nothing else (`blitter_trace.rs`'s module doc
/// comment on gating). `.2` is whether `SERIAL_REG_TRACE` was set at
/// construction time (`docs/bus-fast-path-plan.md` §3.5) -- `trace_serial`
/// takes it as its first, cheapest-to-check argument rather than looking
/// it up itself. `.3` is `--cpu-speed max`'s clock
/// (`machine_core::pace`, ADR 0006), `None` in the other modes: device time
/// is then what the run loop ticks, and [`AddressBus::take_boundary_request`] is
/// always `false`. It sees only what falls through the direct map, which is all
/// that can tell the time.
/// `.5` is the direct address-space mapping (`docs/cpu-core-proposal.md`
/// §4.6, `crate::directmap`), `None` when it is disabled -- either by
/// `--no-direct-map`, by construction failure (`run.rs` falls back with
/// an `eprintln!`, never a panic), or automatically whenever any of the
/// three interceptors above (`.1`/`.2`/`.4`) is active, the same posture
/// `fast_mem()` below already takes for `.1`/`.2`: a diagnostic that
/// watches specific bus accesses cannot coexist with a path that serves
/// most accesses without ever calling into `self.0`. See `directmap.rs`'s
/// module docs for the full design and the RAM-aliasing safety argument.
/// `.6` is the record/replay recorder (`docs/cpu-core-proposal.md` §5.3,
/// `crate::replay`, `docs/replay-log.md`), `.7` its player -- `--record`/
/// `--replay`, `None`/`None` on a plain run (every existing baseline).
/// Constructed exactly like `.5`: after `machine_bus` is fully wired, and
/// mutually vetoing the direct map the same way the three pre-existing
/// interceptors do (`run.rs`'s own diag line says so) -- a recorder or
/// player needs to see every access at the classification granularity
/// its own table decides, which the direct map's `PROT_NONE` fast path
/// would bypass entirely for `Ram`/`Rom`/`OpenBus` pages. At most one of
/// `.6`/`.7` is ever `Some` at once (`run.rs` refuses `--record` and
/// `--replay` together); both fields exist rather than one `enum` so
/// `bus.rs`'s access-rule code below reads the same way `.1`/`.2`/`.4`/`.5`
/// already do (one `if let Some` per concern, not a match over a
/// three-state enum every call site would otherwise need).
/// `.8` is what the PowerPC's own thread has of the machine, with `--ppc-thread on` (`crate::ppc_thread`).
pub struct Bus<'a>(
    pub MachineBus<'a>,
    pub Option<BlitterTrace>,
    pub bool,
    pub Option<Pace>,
    pub Option<Coverage>,
    pub Option<DirectMap>,
    pub Option<Recorder>,
    pub Option<Player>,
    pub Option<&'static Shared>,
);

impl<'a> Bus<'a> {
    /// Before a read: in max mode the devices show the time it is.
    #[inline]
    fn look_at_clock(&mut self, address: u32) {
        if let Some(pace) = &mut self.3 {
            if tells_time(address) {
                pace.read(&mut self.0);
            }
        }
    }

    /// The RESET instruction, as either method of [`MachineBus`] does it. A replay has no
    /// devices to reset, but its RAM has to go where the log says.
    pub fn reset(&mut self, reset: impl FnOnce(&mut MachineBus<'a>)) {
        match &mut self.3 {
            Some(pace) => pace.write(&mut self.0, reset),
            None => reset(&mut self.0),
        }
        self.sync_map();
        if let Some(rec) = &mut self.6 {
            let _ = rec.transition_after_reset(&self.0);
        }
        if let Some(player) = &mut self.7 {
            player.moved();
        }
    }

    /// The guest has written there, and that may have moved a board or changed the overlay. Not in the display board's window, where
    /// a program draws pixel by pixel.
    #[inline]
    fn wrote_at(&mut self, address: u32) {
        if !self.0.in_rtgboard(address) {
            self.sync_map();
        }
    }

    /// The direct map follows the machine's. To be called after everything that may change that.
    #[inline]
    fn sync_map(&mut self) {
        let Some(map) = &mut self.5 else { return };
        match self.8 {
            None => map.sync(&self.0),
            Some(shared) if map.is_stale(&self.0) => {
                // The PowerPC's thread must not be in memory that goes away.
                hold(&mut self.0, true);
                map.sync(&self.0);
                // SAFETY: it stands still.
                unsafe { shared.set_map(map, self.0.rtgboard_base()) };
                hold(&mut self.0, false);
            }
            Some(_) => {}
        }
    }

    /// A PowerPC on a thread of its own stands still from `true` until `false`.
    pub fn hold_ppc(&mut self, on: bool) {
        if self.8.is_some() {
            hold(&mut self.0, on);
        }
    }

    #[inline]
    fn write_through(&mut self, address: u32, write: impl FnOnce(&mut MachineBus<'a>)) {
        match &mut self.3 {
            Some(pace) if tells_time(address) => pace.write(&mut self.0, write),
            _ => write(&mut self.0),
        }
    }

    /// Whether `SERIAL_REG_TRACE` was set at construction (`.2`, read
    /// once in `run.rs` rather than on every call) -- exposed as a
    /// method so `run_guest`'s hook can skip storing
    /// [`LAST_PC`] on every retired instruction when nothing is tracing
    /// (`LAST_PC` exists purely to attribute [`trace_serial`]'s output,
    /// so a plain run with no trace enabled has no use for it at all).
    #[inline]
    pub fn serial_trace_on(&self) -> bool {
        self.2
    }

    /// Classify `address` into a [`Region`] for the `BUS_COVERAGE`
    /// diagnostic. Fast RAM is asked of `MachineBus` (its window is
    /// AUTOCONFIG-placed and can move); chip RAM and ROM are fixed
    /// architectural ranges, so the same constants `machine-core`'s own
    /// `fast_region` uses are the right source for those.
    fn classify(&self, address: u32) -> Region {
        if (machine_core::CHIP_RAM_BASE..machine_core::CHIP_RAM_END).contains(&address) {
            return Region::Chip;
        }
        if (machine_core::ROM_BASE..machine_core::ROM_END).contains(&address) {
            return Region::Rom;
        }
        if let Some((base, len)) = self.0.fast_ram_window() {
            if address >= base && address - base < len {
                return Region::Fast;
            }
        }
        Region::Other
    }

    #[inline]
    fn record(&mut self, address: u32, is_fetch: bool) {
        if self.4.is_some() {
            // Classify before taking the mutable borrow below: `classify`
            // reads `self.0`, and `self.4`'s `&mut` would otherwise
            // conflict with `self`'s own `&self` borrow for that call.
            let region = self.classify(address);
            if let Some(coverage) = &mut self.4 {
                coverage.record(region, is_fetch);
            }
        }
    }

    /// Take the accumulated [`Coverage`] counters, if `BUS_COVERAGE` was
    /// set, for `run.rs` to report once the guest stops.
    pub fn take_coverage(&mut self) -> Option<Coverage> {
        self.4.take()
    }
}

#[cold]
fn hold(bus: &mut MachineBus, on: bool) {
    let other = bus.ppc().and_then(|side| side.other());
    match (other, on) {
        (Some(other), true) => other.hold(),
        (Some(other), false) => other.go_on(),
        (None, _) => {}
    }
}

/// Serve one read through an active [`Player`]: classify with the
/// player's own table (never `MachineBus`'s, which the player treats as
/// stale for anything but a pure `Rom` read), and dispatch per
/// `docs/replay-log.md`'s access rules. `width` is `1`/`2`/`4`; the
/// returned value is widened into the low bits of a `u32` the same way
/// every read path in this file already does. On any divergence, the
/// mismatch is recorded on `player` (never panics or aborts here --
/// `AddressBus`'s signature has nowhere to return a `Result`) and a
/// best-effort `0` is returned so execution can continue long enough for
/// `run.rs`'s outer loop to notice and report it, per the milestone
/// brief's "reported immediately" (checked right after the retiring
/// instruction's hook call, the earliest point outside this trait
/// implementation that can act on it).
fn replay_read(player: &mut Player, bus: &mut MachineBus, address: u32, width: u8) -> u32 {
    let pc = LAST_PC.load(Ordering::Relaxed);
    match player.classify(address) {
        PageType::Rom => crate::replay::read_rom_value(bus, address, width),
        PageType::OpenBus => crate::replay::open_bus_read(width),
        PageType::Ram => {
            let ordinal = player.ordinal();
            match player.read_ram(bus, address, width, ordinal, pc) {
                Ok(v) => v,
                Err(e) => {
                    player.record_divergence(*e);
                    0
                }
            }
        }
        PageType::Io => match player.expect_io_read(address, width, pc) {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => {
                player.record_divergence(*e);
                0
            }
            Err(io_err) => {
                player.record_divergence(crate::replay::Divergence::LogIoError(io_err.to_string()));
                0
            }
        },
    }
}

/// Instruction-stream counterpart of [`replay_read`]. A fetch from an
/// `Io` page is code running out of a board's own boot ROM (DiagArea),
/// not device I/O: how often it is fetched depends on how the core
/// decodes, so the recorder does not log it and it is served here from the
/// player's own `MachineBus`, which holds the same static ROM at the
/// placement the replayed AUTOCONFIG writes gave it.
fn replay_fetch(player: &mut Player, bus: &mut MachineBus, address: u32, width: u8) -> u32 {
    if player.classify(address) == PageType::Io {
        crate::replay::read_rom_value(bus, address, width)
    } else {
        replay_read(player, bus, address, width)
    }
}

/// Whether an `Io`-classified write must still be applied to the
/// player's own (otherwise-dead) `MachineBus`, rather than discarded --
/// found and fixed against a real boot recording (`docs/replay-log.md`'s
/// "A real bug, found and fixed" section), not part of the original
/// design. Two ranges qualify, both "administrative" in the sense that
/// applying them is pure bookkeeping this crate's own address-decode
/// logic needs to stay correct, not "servicing a live device" the way a
/// CIA timer, a custom-chip register, or a hostblk/pktport/pcibridge
/// doorbell would be:
///
/// - **Chip RAM while the overlay is mapped.** `classify` types this `Io`
///   (not `Ram`) because *reads* there are redirected to ROM's shadow
///   while the overlay is active -- but *writes* always land on the real
///   chip-RAM cells underneath regardless of overlay
///   (`machine_core::MachineBus`'s own module docs: "the low `OVERLAY_END`
///   bytes read ROM and write chip RAM"). A discarded write here would
///   leave those cells zero forever, even though a later
///   `ClassificationTransition` (once overlay clears) retypes the exact
///   same addresses `Ram` and serves them straight from `GuestMemory` --
///   silently wrong data the first time anything reads back what an
///   overlay-era write stored (early boot's own stack and locals, in
///   practice).
/// - **The AUTOCONFIG config window.** `MachineBus`'s own AUTOCONFIG
///   state machine (board placement, `fast_ram_window`) is exactly what
///   [`Player::classify`]'s `Ram` case for fast RAM needs `GuestMemory`
///   to resolve correctly on this side too -- discarding these writes
///   would leave the player's own bus never learning where fast RAM
///   lives, so a `Ram`-classified fast-RAM access would find no backing
///   region and report a spurious divergence. Replaying the exact same,
///   already-log-validated configuration sequence is safe: it is pure
///   address-decode bookkeeping, not a side effect only a live device
///   could reproduce.
///
/// Every other `Io` address (custom chips, CIA registers proper, every
/// AUTOCONFIG-placed board's own register/doorbell window) keeps the
/// original "compare against the log, then discard" rule: there is no
/// live device on this side to apply those to, and applying them could
/// re-trigger work (a blit, a DMA doorbell) a dead device model cannot
/// perform correctly.
fn replay_write_must_apply(address: u32) -> bool {
    (machine_core::CHIP_RAM_BASE..machine_core::CHIP_RAM_END).contains(&address)
        || (machine_core::autoconfig::AUTOCONFIG_BASE..machine_core::autoconfig::AUTOCONFIG_END)
            .contains(&address)
}

/// Write counterpart of [`replay_read`]. `Ram` writes are the CPU's own
/// instruction stream re-executing (not device DMA, which arrives via
/// `DeviceWrite` events instead) -- applied directly to the player's
/// `GuestMemory`, bypassing `MachineBus`'s possibly-stale overlay state.
/// `Io` writes are compared against the log and, except for
/// [`replay_write_must_apply`]'s two administrative ranges, always
/// discarded -- there is no live device on this side to apply them to.
fn replay_write(player: &mut Player, bus: &mut MachineBus, address: u32, width: u8, value: u32) {
    let pc = LAST_PC.load(Ordering::Relaxed);
    match player.classify(address) {
        PageType::Rom | PageType::OpenBus => {}
        PageType::Ram => {
            let ordinal = player.ordinal();
            if let Err(e) = player.write_ram(bus, address, width, value, ordinal, pc) {
                player.record_divergence(*e);
            }
        }
        PageType::Io => {
            match player.expect_io_write(address, width, value, pc) {
                Ok(Ok(())) => {}
                Ok(Err(e)) => player.record_divergence(*e),
                Err(io_err) => player
                    .record_divergence(crate::replay::Divergence::LogIoError(io_err.to_string())),
            }
            if replay_write_must_apply(address) {
                let before = bus.map_generation();
                match width {
                    1 => bus.write_byte(address, value as u8),
                    2 => bus.write_word(address, value as u16),
                    4 => bus.write_long(address, value),
                    _ => unreachable!("width is always 1, 2 or 4"),
                }
                if bus.map_generation() != before {
                    player.moved();
                }
            }
        }
    }
}

impl AddressBus for Bus<'_> {
    fn reset_devices(&mut self) {
        self.reset(MachineBus::reset_devices_after_prefetch);
    }

    fn take_boundary_request(&mut self) -> bool {
        let Some(pace) = &mut self.3 else {
            return false;
        };
        let called = self.8.is_some_and(|shared| shared.called());
        self.0.take_boundary_request() | pace.take_boundary_request() | called
    }

    fn read_byte(&mut self, address: u32) -> u8 {
        if let Some(player) = &mut self.7 {
            return replay_read(player, &mut self.0, address, 1) as u8;
        }
        if let Some(dm) = &self.5 {
            match dm.read_byte(address) {
                ReadOutcome::Ram(v) | ReadOutcome::OpenBus(v) => return v,
                ReadOutcome::Fallthrough => {}
            }
        }
        self.record(address, false);
        self.look_at_clock(address);
        let value = self.0.read_byte(address);
        trace_serial(self.2, "Rb", address, value as u16);
        if let Some(rec) = &mut self.6 {
            if rec.classify(address) == PageType::Io {
                let _ = rec.log_io_read(address, 1, value as u32);
            }
        }
        value
    }

    fn read_word(&mut self, address: u32) -> u16 {
        if let Some(player) = &mut self.7 {
            return replay_read(player, &mut self.0, address, 2) as u16;
        }
        if let Some(dm) = &self.5 {
            match dm.read_word(address) {
                ReadOutcome::Ram(v) | ReadOutcome::OpenBus(v) => return v,
                ReadOutcome::Fallthrough => {}
            }
        }
        self.record(address, false);
        self.look_at_clock(address);
        let value = self.0.read_word(address);
        trace_serial(self.2, "R", address, value);
        if let Some(rec) = &mut self.6 {
            if rec.classify(address) == PageType::Io {
                let _ = rec.log_io_read(address, 2, value as u32);
            }
        }
        value
    }

    fn read_long(&mut self, address: u32) -> u32 {
        if let Some(player) = &mut self.7 {
            return replay_read(player, &mut self.0, address, 4);
        }
        if let Some(dm) = &self.5 {
            match dm.read_long(address) {
                ReadOutcome::Ram(v) | ReadOutcome::OpenBus(v) => return v,
                ReadOutcome::Fallthrough => {}
            }
        }
        self.record(address, false);
        self.look_at_clock(address);
        let value = self.0.read_long(address);
        if let Some(rec) = &mut self.6 {
            if rec.classify(address) == PageType::Io {
                let _ = rec.log_io_read(address, 4, value);
            }
        }
        value
    }

    fn write_byte(&mut self, address: u32, value: u8) {
        if let Some(player) = &mut self.7 {
            replay_write(player, &mut self.0, address, 1, value as u32);
            return;
        }
        if let Some(dm) = &mut self.5 {
            match dm.write_byte(address, value) {
                WriteOutcome::Ram | WriteOutcome::OpenBus => return,
                WriteOutcome::Fallthrough => {}
            }
        }
        self.record(address, false);
        if let Some(rec) = &mut self.6 {
            if rec.classify(address) == PageType::Io {
                let _ = rec.log_io_write(address, 1, value as u32);
            }
        }
        trace_serial(self.2, "Wb", address, value as u16);
        self.write_through(address, |bus| bus.write_byte(address, value));
        self.wrote_at(address);
        if let Some(rec) = &mut self.6 {
            let _ = rec.maybe_transition(&self.0);
        }
    }

    fn write_word(&mut self, address: u32, value: u16) {
        if let Some(player) = &mut self.7 {
            replay_write(player, &mut self.0, address, 2, value as u32);
            return;
        }
        if let Some(dm) = &mut self.5 {
            match dm.write_word(address, value) {
                WriteOutcome::Ram | WriteOutcome::OpenBus => return,
                WriteOutcome::Fallthrough => {}
            }
        }
        self.record(address, false);
        if let Some(trace) = &mut self.1 {
            trace.observe_word(address, value);
        }
        if let Some(rec) = &mut self.6 {
            if rec.classify(address) == PageType::Io {
                let _ = rec.log_io_write(address, 2, value as u32);
            }
        }
        trace_serial(self.2, "W", address, value);
        self.write_through(address, |bus| bus.write_word(address, value));
        self.wrote_at(address);
        if let Some(rec) = &mut self.6 {
            let _ = rec.maybe_transition(&self.0);
        }
    }

    fn write_long(&mut self, address: u32, value: u32) {
        if let Some(player) = &mut self.7 {
            replay_write(player, &mut self.0, address, 4, value);
            return;
        }
        if let Some(dm) = &mut self.5 {
            match dm.write_long(address, value) {
                WriteOutcome::Ram | WriteOutcome::OpenBus => return,
                WriteOutcome::Fallthrough => {}
            }
        }
        // Observed as the two word writes `MachineBus::write_long` itself
        // decomposes a long write into -- graphics.library commonly pokes
        // register pairs like `BLTCON0`/`BLTCON1` with one `MOVE.L`, so a
        // recorder that only watched `write_word` would miss those.
        self.record(address, false);
        if let Some(trace) = &mut self.1 {
            trace.observe_word(address, (value >> 16) as u16);
            trace.observe_word(address.wrapping_add(2), value as u16);
        }
        if let Some(rec) = &mut self.6 {
            if rec.classify(address) == PageType::Io {
                let _ = rec.log_io_write(address, 4, value);
            }
        }
        trace_serial(self.2, "W", address, (value >> 16) as u16);
        trace_serial(self.2, "W", address.wrapping_add(2), value as u16);
        self.write_through(address, |bus| bus.write_long(address, value));
        self.wrote_at(address);
        if let Some(rec) = &mut self.6 {
            let _ = rec.maybe_transition(&self.0);
        }
    }

    fn read_immediate_word(&mut self, address: u32) -> u16 {
        if let Some(word) = self.0.prefetched_word(address) {
            return word;
        }
        if let Some(player) = &mut self.7 {
            return replay_fetch(player, &mut self.0, address, 2) as u16;
        }
        if let Some(dm) = &self.5 {
            match dm.read_word(address) {
                ReadOutcome::Ram(v) | ReadOutcome::OpenBus(v) => return v,
                ReadOutcome::Fallthrough => {}
            }
        }
        self.record(address, true);
        self.look_at_clock(address);
        let value = self.0.read_word(address);
        trace_serial(self.2, "R", address, value);
        value
    }

    fn read_immediate_long(&mut self, address: u32) -> u32 {
        if let Some(player) = &mut self.7 {
            return replay_fetch(player, &mut self.0, address, 4);
        }
        if let Some(dm) = &self.5 {
            match dm.read_long(address) {
                ReadOutcome::Ram(v) | ReadOutcome::OpenBus(v) => return v,
                ReadOutcome::Fallthrough => {}
            }
        }
        self.record(address, true);
        self.0.read_long(address)
    }

    /// Direct window into fast RAM's placed AUTOCONFIG window, for
    /// `m68k::CpuCore::run_batch` (`--cpu-backend batch`,
    /// `docs/bus-fast-path-plan.md` step 7.2). Refused whenever anything
    /// intercepts bus accesses -- the register trace and the blitter
    /// trace both watch specific register ranges today, never fast RAM,
    /// but `FastMem`'s contract (`m68k`'s own doc comment) is "no
    /// interception while the window is active" and a future intercepted
    /// range could move, so both are checked unconditionally rather than
    /// reasoned about address-range by address-range here.
    fn fast_mem(&mut self) -> Option<FastMem> {
        if self.2 || self.1.is_some() || self.6.is_some() || self.7.is_some() {
            return None;
        }
        // The window has to hold for the whole batch.
        if self.0.fast_ram_may_go() {
            return None;
        }
        let (base, mem) = self.0.fast_ram_window_mut()?;
        if mem.len() < 4 {
            return None;
        }
        Some(FastMem {
            // SAFETY: `mem` borrows fast RAM's actual backing buffer
            // (caller-owned, `MachineBus::with_fast_ram`'s `&'a mut`),
            // clamped to the shorter of the AUTOCONFIG window and that
            // buffer (`fast_ram_window_mut`'s own doc comment) -- so
            // every address in `[base, base + len)` is backed by real
            // storage that does not move or resize for as long as `self.0`
            // lives, which trivially outlives one `run_batch` call. No
            // side effects: fast RAM is plain memory, never MMIO.
            ptr: mem.as_mut_ptr(),
            base,
            len: mem.len() as u32,
        })
    }
}

#[cfg(test)]
mod direct_map_differential {
    //! Differential oracle (`docs/cpu-core-proposal.md` §4.6's C1 slice):
    //! two otherwise-identical machines, one `Bus` with the direct map
    //! on and one with it off, driven through the exact same sequence of
    //! `AddressBus` calls, must produce byte-identical results at every
    //! step. `crate::directmap`'s own unit tests check the page-type
    //! table in isolation; this checks the two *paths* agree on actual
    //! guest-visible behaviour, which is the property that matters.

    use machine_core::{
        autoconfig::{ec, AUTOCONFIG_BASE},
        CHIP_RAM_END, CHIP_RAM_SIZE, CIA_BASE, CUSTOM_BASE, OVERLAY_END, ROM_BASE, ROM_WINDOW_SIZE,
    };

    use super::*;
    use crate::directmap::{DirectMap, ShmRegion};

    const FAST_LEN: usize = 256 * 1024;
    const FAST_BASE: u32 = 0x4000_0000;

    fn synthetic_rom() -> Vec<u8> {
        let mut rom = vec![0u8; ROM_WINDOW_SIZE];
        for (i, b) in rom.iter_mut().enumerate() {
            *b = (i % 251) as u8 ^ 0xA5;
        }
        rom
    }

    /// Build a plain (non-direct-map) `Bus` over its own chip RAM, ROM
    /// and fast RAM, all owned by the caller's frame.
    fn plain_bus<'a>(
        chip: &'a mut Box<[u8; CHIP_RAM_SIZE]>,
        rom: &'a [u8],
        fast: &'a mut [u8],
    ) -> Bus<'a> {
        let mb = MachineBus::new(chip, rom).with_fast_ram(fast);
        Bus(mb, None, false, None, None, None, None, None, None)
    }

    /// Build a direct-map `Bus` over its own shm-backed chip RAM, ROM
    /// and fast RAM.
    fn direct_bus<'a>(chip: &'a mut ShmRegion, rom: &'a [u8], fast: &'a mut ShmRegion) -> Bus<'a> {
        let chip_fd = chip.fd();
        let fast_fd = fast.fd();
        // SAFETY: test-only, single-threaded; `chip`/`fast` outlive the
        // returned `Bus` (both are borrowed from the caller's frame,
        // which also owns the `DirectMap` built from the same fds).
        let chip_slice: &mut [u8; CHIP_RAM_SIZE] =
            unsafe { chip.as_mut_slice() }.try_into().unwrap();
        let fast_slice: &mut [u8] = unsafe { fast.as_mut_slice() };
        let mb = MachineBus::new(chip_slice, rom).with_fast_ram(fast_slice);
        let dm = DirectMap::new(chip_fd, Some(fast_fd), rom, &mb)
            .expect("direct map construction must succeed in this test environment");
        Bus(mb, None, false, None, None, Some(dm), None, None, None)
    }

    /// Configure fast RAM at [`FAST_BASE`] and clear the ROM overlay on
    /// `bus`, via real guest-visible writes (`AddressBus::write_byte`),
    /// exactly the way the guest's own AUTOCONFIG ROM and CIA-A PRA
    /// write would -- never by poking a private field, per this
    /// project's standing rule.
    fn configure(bus: &mut Bus) {
        AddressBus::write_byte(
            bus,
            AUTOCONFIG_BASE + ec::Z3_BASEADDRESS,
            (FAST_BASE >> 24) as u8,
        );
        AddressBus::write_byte(
            bus,
            AUTOCONFIG_BASE + ec::Z3_BASEADDRESS + 1,
            (FAST_BASE >> 16) as u8,
        );
        AddressBus::write_byte(bus, 0x00BF_E001, 0x00); // OVL clear
    }

    /// Every address this differential sweeps, covering every region
    /// and edge case §4.6 and this milestone's brief call out: chip
    /// start/end, both sides of the overlay boundary, the fast RAM
    /// base/end/clamp edge, ROM, the custom-chip page, a CIA register,
    /// the AUTOCONFIG window, and deep open bus.
    fn sweep_addresses() -> Vec<u32> {
        vec![
            0x0000_0000,                           // chip start (overlay boundary too)
            OVERLAY_END - 2,                       // straddles the overlay boundary
            OVERLAY_END,                           // first non-overlay chip page
            CHIP_RAM_END - 4,                      // chip end
            ROM_BASE,                              // ROM start
            ROM_BASE + ROM_WINDOW_SIZE as u32 - 4, // ROM end
            CIA_BASE,                              // CIA register space
            CUSTOM_BASE,                           // custom chip page
            AUTOCONFIG_BASE,                       // AUTOCONFIG config window
            FAST_BASE,                             // fast RAM start
            FAST_BASE + FAST_LEN as u32 - 4,       // fast RAM end (still backed)
            FAST_BASE + FAST_LEN as u32,           // just past the clamp -- declared but unbacked
            0x0050_0000,                           // deep open bus
        ]
    }

    #[test]
    fn direct_map_matches_machine_bus_byte_for_byte() {
        let rom = synthetic_rom();

        let mut plain_chip: Box<[u8; CHIP_RAM_SIZE]> = vec![0u8; CHIP_RAM_SIZE]
            .into_boxed_slice()
            .try_into()
            .unwrap();
        let mut plain_fast = vec![0u8; FAST_LEN];
        let mut plain = plain_bus(&mut plain_chip, &rom, &mut plain_fast[..]);

        let mut direct_chip = ShmRegion::create(CHIP_RAM_SIZE).unwrap();
        let mut direct_fast = ShmRegion::create(FAST_LEN).unwrap();
        let mut direct = direct_bus(&mut direct_chip, &rom, &mut direct_fast);

        // Overlay ON (both `Bus`es start this way, `MachineBus::new`'s
        // own contract): sweep the low chip-RAM range, which must read
        // ROM's shadow through both paths, *before* it's ever cleared --
        // this is the one state transition `configure` below leaves
        // this test blind to if skipped, since `configure` always
        // clears the overlay as one of its first acts.
        assert!(plain.0.overlay());
        assert!(direct.0.overlay());
        for addr in [0x0000_0000u32, OVERLAY_END - 2, OVERLAY_END - 4] {
            for width in [1u32, 2, 4] {
                let (pb, db) = read_width(&mut plain, &mut direct, addr, width);
                assert_eq!(
                    pb, db,
                    "overlay-on read mismatch at {addr:#010x} width {width}"
                );
            }
        }

        configure(&mut plain);
        configure(&mut direct);
        assert_eq!(plain.0.overlay(), direct.0.overlay());
        assert!(!plain.0.overlay());
        assert_eq!(plain.0.fast_ram_window(), direct.0.fast_ram_window());

        // Overlay OFF now: the same low chip-RAM addresses must agree
        // again, this time reading real (still-zeroed) chip RAM rather
        // than ROM's shadow -- the other half of the on/off transition.
        for addr in [0x0000_0000u32, OVERLAY_END - 2, OVERLAY_END - 4] {
            for width in [1u32, 2, 4] {
                let (pb, db) = read_width(&mut plain, &mut direct, addr, width);
                assert_eq!(
                    pb, db,
                    "overlay-off read mismatch at {addr:#010x} width {width}"
                );
            }
        }

        for &addr in &sweep_addresses() {
            for width in [1u32, 2, 4] {
                // Read-before-write, both paths, must already agree
                // (covers ROM and open bus, which are never written).
                let (pb, db) = read_width(&mut plain, &mut direct, addr, width);
                assert_eq!(
                    pb, db,
                    "pre-write read mismatch at {addr:#010x} width {width}"
                );

                // Write a value derived from the address/width (so
                // different sweep entries don't coincidentally share a
                // value), then read back through both paths again.
                let value = addr.wrapping_mul(2654435761).wrapping_add(width);
                write_width(&mut plain, &mut direct, addr, width, value);
                let (pb2, db2) = read_width(&mut plain, &mut direct, addr, width);
                assert_eq!(
                    pb2, db2,
                    "post-write readback mismatch at {addr:#010x} width {width}"
                );
            }
        }

        // Wraparound: the last byte of a multi-byte access at the very
        // top of the address space overflows `u32` and must fall
        // through on the direct-map side, landing on whatever
        // `MachineBus` itself does with it (both paths must still
        // agree).
        for width in [2u32, 4] {
            let addr = 0xFFFF_FFFF - (width - 2);
            let (pb, db) = read_width(&mut plain, &mut direct, addr, width);
            assert_eq!(pb, db, "wraparound read mismatch width {width}");
        }
    }

    /// PCI memory outside the `pcibridge` board has no placement for the page table to go by.
    #[test]
    fn pci_memory_outside_the_board_is_not_open_bus_with_the_direct_map() {
        use machine_core::pci::{AccessWidth, Bdf, PciBackend};
        use machine_core::pcibridge::{direct_op, reg};

        /// One long of memory, at every address.
        struct Memory(u32);
        impl PciBackend for Memory {
            fn config_read(&mut self, _: Bdf, _: u16, _: AccessWidth) -> u32 {
                u32::MAX
            }
            fn config_write(&mut self, _: Bdf, _: u16, _: AccessWidth, _: u32) {}
            fn reset(&mut self) {}
            fn mem_read(&mut self, _: u64, _: AccessWidth) -> u32 {
                self.0
            }
            fn mem_write(&mut self, _: u64, _: AccessWidth, value: u32) {
                self.0 = value;
            }
        }
        let rom = synthetic_rom();
        let mut memory = Memory(0);
        let mut chip = ShmRegion::create(CHIP_RAM_SIZE).unwrap();
        let mut fast = ShmRegion::create(FAST_LEN).unwrap();
        let Bus(machine, ..) = direct_bus(&mut chip, &rom, &mut fast);
        let machine = machine.with_pcibridge(&mut memory);
        let map = ShmRegion::create(CHIP_RAM_SIZE).unwrap();
        let map = DirectMap::new(map.fd(), None, &rom, &machine).unwrap();
        let mut bus = Bus(
            machine,
            None,
            false,
            None,
            None,
            Some(map),
            None,
            None,
            None,
        );
        configure(&mut bus);
        let board = 0x5000_0000;
        AddressBus::write_byte(&mut bus, AUTOCONFIG_BASE + ec::Z3_BASEADDRESS, 0x50);
        AddressBus::write_byte(&mut bus, AUTOCONFIG_BASE + ec::Z3_BASEADDRESS + 1, 0);

        AddressBus::write_long(&mut bus, board + reg::DIRECT_PCI_HIGH, 1);
        AddressBus::write_long(&mut bus, board + reg::DIRECT_LEN, 0x100_0000);
        AddressBus::write_byte(&mut bus, board + reg::DIRECT_OP + 3, direct_op::MAP);
        let at = AddressBus::read_long(&mut bus, board + reg::DIRECT_GUEST);
        assert_ne!(at, 0);
        AddressBus::write_long(&mut bus, at + 0xFF_FFFC, 0x1234_5678);
        assert_eq!(AddressBus::read_long(&mut bus, at), 0x1234_5678);
    }

    fn read_width(plain: &mut Bus, direct: &mut Bus, addr: u32, width: u32) -> (u32, u32) {
        match width {
            1 => (
                AddressBus::read_byte(plain, addr) as u32,
                AddressBus::read_byte(direct, addr) as u32,
            ),
            2 => (
                AddressBus::read_word(plain, addr) as u32,
                AddressBus::read_word(direct, addr) as u32,
            ),
            4 => (
                AddressBus::read_long(plain, addr),
                AddressBus::read_long(direct, addr),
            ),
            _ => unreachable!(),
        }
    }

    fn write_width(plain: &mut Bus, direct: &mut Bus, addr: u32, width: u32, value: u32) {
        match width {
            1 => {
                AddressBus::write_byte(plain, addr, value as u8);
                AddressBus::write_byte(direct, addr, value as u8);
            }
            2 => {
                AddressBus::write_word(plain, addr, value as u16);
                AddressBus::write_word(direct, addr, value as u16);
            }
            4 => {
                AddressBus::write_long(plain, addr, value);
                AddressBus::write_long(direct, addr, value);
            }
            _ => unreachable!(),
        }
    }
}
