//! Command-line surface. Kept in its own module so `main.rs` stays the
//! run loop, not argument plumbing.

use std::path::PathBuf;

use clap::Parser;

/// Hosted runner for the m68k Machine (Phase 1: blind ROM boot).
///
/// Loads a single Kickstart ROM, or a Kickstart-format main ROM plus an
/// AROS extended ROM pair, onto [`machine_core::MachineBus`] and runs it
/// through an `m68k-rs` `CpuCore`. See `docs/adr-0001-bare-metal-vs-linux-host.md`
/// for why this runner is a hosted `std` binary rather than bare metal.
#[derive(Parser, Debug)]
#[command(name = "machine-hosted", version, about)]
pub struct Args {
    /// Path to the main ROM image (Kickstart, or the AROS main ROM when
    /// paired with `--ext-rom`).
    #[arg(long)]
    pub rom: PathBuf,

    /// Path to an AROS extended ROM image, mapped at $E00000. Omit when
    /// booting a single Kickstart image.
    #[arg(long)]
    pub ext_rom: Option<PathBuf>,

    /// Path to a Cloanto/Amiga Forever `rom.key` file, used to decode a
    /// Cloanto-encoded (`AMIROMTYPE1`-framed) ROM image passed via `--rom`
    /// or `--ext-rom` (`crate::rom_image`, over `amiga_rom::Loader`).
    /// Amiga Forever ships this file alongside its own ROM images; it is
    /// a small XOR key, not itself Cloanto-encoded, and safe to keep
    /// alongside those ROMs rather than in this repository.
    ///
    /// Without this flag, a Cloanto-encoded image is refused with an
    /// explanation naming this flag -- never booted as the raw XOR'd
    /// bytes it would otherwise be, which is not a ROM at all, just noise
    /// that happens to be the right length. Ignored (not read) when
    /// neither `--rom` nor `--ext-rom` turns out to be Cloanto-encoded --
    /// an ordinary raw Kickstart dump never touches this key.
    #[arg(long)]
    pub rom_key: Option<PathBuf>,

    /// CPU model to present to the guest. Only `68040` is implemented
    /// today (proposal §6.2); the flag exists so the choice is explicit
    /// and future models are a non-breaking addition.
    #[arg(long, default_value = "68040")]
    pub cpu: CpuModel,

    /// Stop after this many chipset frames (VERTB boundaries) even if
    /// nothing else ended the run. Guarantees termination for CI.
    ///
    /// `0` means unlimited: the frame count is never checked, and the run
    /// continues until some other outcome (clean halt, wedge, or
    /// `--max-instructions`) ends it. This exists for `--serial-tcp`
    /// interactive sessions, which have no natural frame count to bound
    /// them by; every other caller (CI included) keeps getting a genuine
    /// bound because `0` is never the default.
    #[arg(long, default_value_t = 6_000)]
    pub max_frames: u64,

    /// Stop after this many retired instructions even if nothing else
    /// ended the run. Guarantees termination for CI independent of
    /// whether the guest ever reaches a frame boundary.
    ///
    /// `0` means unlimited, for the same reason and the same
    /// `--serial-tcp` use case as `--max-frames`'s `0`. Pass both as `0`
    /// for a genuinely unbounded interactive session -- terminate it from
    /// the outside (Ctrl-C, killing the process) instead.
    ///
    /// The default is 200,000,000, or unlimited with `--cpu-speed max`: the
    /// CPU can do that many in two seconds there, and `--max-frames` ends
    /// the run in any case.
    #[arg(long)]
    pub max_instructions: Option<u64>,

    /// Log every retired instruction: PC, opcode, and a best-effort
    /// disassembly from `m68k::dasm`.
    #[arg(long, default_value_t = false)]
    pub trace: bool,

    /// Timing model: `cycle` (default) budgets the CPU against the beam
    /// at 14.19 MHz-equivalent clocks, deterministic and reproducible --
    /// every test, real-ROM gate and screenshot baseline runs here.
    /// `max` runs the CPU unbudgeted and paces device time to the wall
    /// clock instead (WinUAE's "fastest possible"): the guest gets as
    /// many instructions as the host can deliver between device events.
    /// See `docs/adr-0006-cycle-budgeted-and-wall-clock-paced-timing.md`
    /// for the timing model `max` implements and what it gives up
    /// (cycle fidelity, CPU-speed-tuned delay loops, reproducibility).
    /// Incompatible with `--trace` and any other per-instruction
    /// diagnostic (refused at startup): `max` moves the per-instruction
    /// hook's duties to chunk boundaries, so there is no per-instruction
    /// point left to hang a trace off.
    ///
    /// `fixed` is `docs/cpu-core-proposal.md` §5.2's deterministic mode
    /// without cycle tables: the run loop retires exactly
    /// `--instructions-per-line` instructions, then advances the beam,
    /// both CIAs and the per-line device engines by one raster line's
    /// worth of clocks, and repeats -- never consulting any per-
    /// instruction cycle cost. While the CPU is stopped, lines advance
    /// with no instructions retired, exactly as `cycle` mode's own STOP
    /// resync already does. Reproducible on any [`crate::cpu::GuestCpu`]
    /// implementation, including one with no cycle accounting at all --
    /// see `docs/deterministic-mode.md` for the measured default and
    /// what a cycle-table-free core must provide. `--trace` works under
    /// `fixed` the same way it does under `cycle` (both drive a real
    /// per-instruction hook); only `max` forecloses it.
    ///
    /// `max` is the default; `cycle` needs the `m68k-rs` core.
    #[arg(long, default_value = "max")]
    pub cpu_speed: CpuSpeed,

    /// `--cpu-speed fixed`'s instructions-per-raster-line count (`N` in
    /// `docs/cpu-core-proposal.md` §5.2). Ignored under `cycle`/`max`.
    /// Default is the measured average number of instructions `cycle`
    /// mode retires per raster line while the CPU is not stopped --
    /// see `docs/deterministic-mode.md` for the measurement method and
    /// why that choice, rather than a round number, is what lets
    /// existing frame-count budgets carry over with the least
    /// re-baselining.
    #[arg(long, default_value_t = crate::run::DEFAULT_INSTRUCTIONS_PER_LINE)]
    pub instructions_per_line: u32,

    /// Which 68040 executes the guest: `vp`, the project's own core
    /// (`docs/cpu-core-c2.md`), or `m68k-rs`. The default is `vp`, except
    /// with `--cpu-speed cycle` or `--cpu-backend batch`, which only
    /// `m68k-rs` can do. Either replays a log that the other recorded.
    #[arg(long)]
    pub cpu_core: Option<CpuCoreKind>,

    /// Run hot code of the guest as native code (`docs/jit-plan.md`): only
    /// for `--cpu-core vp` at `--cpu-speed max` or with `--replay`, on an aarch64
    /// or x86-64 host. `auto` does so at `max` if `--direct-map` is on,
    /// which it is by default in a release build; `on` refuses to run where it cannot.
    /// `check` is `on`, and runs each block both ways on memory of its own before it is used.
    #[arg(long, default_value = "auto")]
    pub jit: JitSwitch,

    /// With a JIT (`--jit`), print what blocks become when they are translated: each 68k instruction as the core's
    /// intermediate code and as native code. `all`, or the hexadecimal address of one block.
    /// `tools/jit-listing.py` disassembles both.
    #[arg(long, value_name = "ADDRESS", value_parser = parse_shown)]
    pub show_native: Option<ShowNative>,

    /// Leave 68040 address translation out: TC and the root pointers still
    /// read back as written, but every address is physical and no
    /// descriptor's U or M bit is set. 68030-form MMU instructions, which
    /// `m68k-rs` otherwise accepts, trap as Line-F. For measuring what translation
    /// costs. A log replays only under the setting it was recorded with.
    #[arg(long)]
    pub no_mmu: bool,

    /// `--cpu-speed max`'s CPU back end (plan step 7.2): `interp` (the
    /// default) runs `m68k::CpuCore::run_for_cycles`, exactly as before
    /// this flag existed. `batch` runs `CpuCore::run_batch` instead --
    /// instruction-budgeted, no per-access bus call inside a `FastMem`
    /// window over fast RAM when one is available (refused whenever
    /// `SERIAL_REG_TRACE` or `--blitter-trace` is active, or fast RAM
    /// isn't attached/placed -- `bus.rs`'s `fast_mem` falls back to the
    /// bus chain outside the window either way, so `batch` is always
    /// correct, just not always faster). Refused together with
    /// `--cpu-speed cycle`: cycle mode's reproducibility and per-
    /// instruction cycle accounting need `run_for_cycles_with_hook`,
    /// which `run_batch` does not provide (it does not maintain cycle
    /// accounting at all -- `m68k`'s own doc comment on `run_batch`).
    #[arg(long, default_value = "interp")]
    pub cpu_backend: CpuBackend,

    /// Tee the serial console (guest output plus runner diagnostics) to
    /// this file in addition to stdout.
    #[arg(long)]
    pub serial_log: Option<PathBuf>,

    /// After the run ends (for any reason -- limit reached, wedge, clean
    /// halt), print a report on Exec's guest-memory state: whether
    /// `ExecBase` is well-formed, which resident modules initialised,
    /// whether Kickstart guru'd, and the task-ready/task-wait picture.
    /// The only way to tell "healthy and idle" from "stuck" apart for a
    /// stock Kickstart, which (unlike AROS) never narrates over serial
    /// (see `crates/machine-hosted/src/introspect.rs`).
    #[arg(long, default_value_t = false)]
    pub inspect: bool,

    /// Path to a `serial_script`-language file of host→guest serial
    /// input to drive during the run (`SEND`/`WAIT`/`SLEEP`
    /// directives -- see `crate::serial_script`'s doc comment). This is
    /// the machine's only way to hand the guest received bytes at all;
    /// see `Chipset::push_serial_in_byte`.
    #[arg(long)]
    pub serial_script: Option<PathBuf>,

    /// Path to an `input_script`-language file of host→guest input-card
    /// events to drive during the run (`KEYDOWN`/`KEYUP`/`MOVE`/
    /// `BUTTONDOWN`/`BUTTONUP`/`SLEEP` directives -- see
    /// `crate::input_script`'s doc comment). Attaches the native input
    /// card (`machine_core::input`) the same way `--hostblk` attaches
    /// `hostblk`: omit this flag and neither the card's AUTOCONFIG board
    /// nor its bus routing exist at all. The card carries a DiagArea boot
    /// ROM (`m68k/input-rom/`) whose driver turns queued events into real
    /// `IND_WRITEEVENT` calls, so events reach Intuition: a scripted
    /// `MOVE` moves the pointer, confirmed both by `--inspect`'s
    /// `IntuitionBase` `MouseX`/`MouseY` report and by the pointer sprite
    /// appearing in a screenshot. See `docs/input-protocol.md`.
    #[arg(long)]
    pub input_script: Option<PathBuf>,

    /// Bind this address (e.g. `127.0.0.1:1234`) and bridge it
    /// bidirectionally onto the guest's serial port: bytes the guest
    /// writes to `SERDAT` go to the connected client, and bytes the
    /// client sends arrive at the guest's `SERDATR` the same way
    /// `--serial-script`'s `SEND` does
    /// (`Chipset::push_serial_in_byte`). See `crate::serial_tcp`'s doc
    /// comment for the full rationale, the client-lifecycle contract (no
    /// client yet / connects mid-run / disconnects and reconnects), and
    /// why TCP was chosen over, say, a PTY.
    ///
    /// A byte stream is all this carries -- nothing here is specific to
    /// any one client. AmiPilot's `WireClient.connect(host, port)` is one
    /// consumer (its own wire protocol is transport-agnostic; a socket is
    /// just one carrier it already supports, on equal footing with a real
    /// serial port), but a plain `nc`, a terminal, or a future debugger
    /// work identically, since only the guest's serial port is being
    /// spoken to.
    ///
    /// Refused together with `--serial-script`: both compete to be the
    /// one source of host->guest bytes, and silently picking a priority
    /// between "a live human/client at a socket" and "a fixed scripted
    /// sequence" would be a worse answer than making the caller choose.
    /// `--serial-log` composes fine with this flag (it tees independently
    /// of where guest output also goes), and guest output still reaches
    /// stdout as always.
    ///
    /// An interactive session run this way has no natural frame or
    /// instruction count to end it at -- pair this with `--max-frames 0
    /// --max-instructions 0` (see their docs) and end the run from
    /// outside (Ctrl-C) when done, or pass real bounds if a timeout is
    /// wanted instead.
    #[arg(long)]
    pub serial_tcp: Option<String>,

    /// Force a genuine 68k illegal-instruction exception into the guest
    /// this many chipset frames after the ROM overlay first clears
    /// (`MachineBus::overlay`), by calling `CpuCore::take_illegal_exception`
    /// directly from the host rather than waiting for the guest to fetch
    /// a real illegal opcode. This is a deliberate host-driven crash
    /// trigger, not a fault injection bug: it exists to reach Kickstart's
    /// alert/LED-blink loop (and, from there, attempt the documented
    /// serial break-in into ROMWack -- AHRM alert chapter) at a point
    /// where the ROM would otherwise stay healthy and idle. Omit for a
    /// normal boot run.
    #[arg(long)]
    pub trigger_illegal_after_frames: Option<u64>,

    /// Capture a rendered frame (Phase 2's stop-gap planar renderer,
    /// proposal §8.1: copper-walked `BPL`/`DIW`/`DDF`/`COLOR` state, not
    /// P96) to this PNG file once the guest reaches `--screenshot-frame`.
    /// With `--screenshot-every` also set, this becomes the base name for
    /// a numbered sequence instead of a single file. Omit for a normal
    /// run: the renderer is never driven unless a screenshot is asked
    /// for, so a plain boot run pays nothing for it.
    #[arg(long)]
    pub screenshot: Option<PathBuf>,

    /// Which chipset frame (VERTB boundary, `Chipset::frames`) to capture
    /// for `--screenshot`. Default is comfortably inside the default
    /// `--max-frames` while still late enough for Kickstart/AROS to have
    /// had time to program something (or conclusively not have).
    #[arg(long, default_value_t = 300)]
    pub screenshot_frame: u64,

    /// With `--screenshot` set, additionally capture every this many
    /// frames from `--screenshot-frame` onward (through `--max-frames`),
    /// each to its own numbered file (`name-000300.png`,
    /// `name-000350.png`, ...) instead of a single capture -- useful for
    /// watching boot progress frame by frame.
    #[arg(long)]
    pub screenshot_every: Option<u64>,

    /// Path to a disk image to attach to `hostblk` unit 0 (ADR 0003,
    /// `machine_core::hostblk`) -- this machine's own doorbell block
    /// card, and the boot path Gayle IDE retired into
    /// (`docs/device-ledger.md`). Raw sequential sectors -- an `.hdf`
    /// file (a bare RDB-partitioned image with no ADF/DMS-style wrapper)
    /// is exactly this shape; `machine-hosted`'s `FileBlockDevice` works
    /// unchanged against it (that's the point of `hostblk` reusing
    /// `machine_core::block::BlockDevice`). Omit for no `hostblk` card at
    /// all. This board carries a DiagArea boot ROM (`m68k/hostblk-rom/`)
    /// with its own wire-protocol driver and RDB mounter, soaked against
    /// devsoak (`docs/hostblk-soak.md`) -- see `--inspect`'s `hostblk
    /// state:` section for a host-side view of it.
    #[arg(long)]
    pub hostblk: Option<PathBuf>,

    /// Open `--hostblk` for writing rather than the default read-only.
    /// Off by default on purpose: a disk image worth attaching is
    /// typically a licensed-media conversion (`docs/storage.md`) that
    /// took real effort to build and cannot simply be re-downloaded if a
    /// bug corrupts it. A full boot to Workbench never needs to write a
    /// sector; pass this flag once write access is actually wanted (e.g.
    /// testing Kickstart's write path, or letting Workbench persist
    /// state back to the image).
    #[arg(long, default_value_t = false)]
    pub hostblk_writable: bool,

    /// The image of a CD (ISO 9660), such as AmigaOS 3.2's: a write-protected `hostblk` unit
    /// that Kickstart can start from. Needs a file system for it, which `DRIVERS.ROM` has
    /// (`--pcibridge=pcie --boot-module DRIVERS.ROM`). `hostblk`'s board then comes
    /// after the bridge's (docs/hostblk-protocol.md section 4a).
    #[arg(long, value_name = "FILE", requires = "boot_module")]
    pub iso: Option<PathBuf>,

    /// Path to an `.hdf` image to serve behind the `pktport` card
    /// (`docs/pktport-protocol.md`, ADR 0004): a DosPacket transport, the
    /// FFS/OFS filesystem semantics answered host-side by `pktvol.rs`
    /// (`amiga-rdb` + `amiga-ffs`) rather than by guest-side sector I/O
    /// the way `--hostblk` works. Same image shape as `--hostblk` -- an
    /// RDB-partitioned `.hdf`, or a bare RDB-less FFS/OFS volume from
    /// block 0 (`pktvol::PktVolume::open`'s fallback) -- but a different
    /// card and a different boot path: this one hands the guest whole
    /// files and directory entries, never raw sectors. Omit for no
    /// `pktport` card at all.
    #[arg(long)]
    pub pktvol: Option<PathBuf>,

    /// Open `--pktvol` for writing rather than the default read-only.
    /// Same reasoning as `--hostblk-writable`: off by default because a
    /// disk image worth attaching took real effort to build and is not
    /// casually replaceable if a bug corrupts it through the write path
    /// this flag opens up.
    #[arg(long, default_value_t = false)]
    pub pktvol_writable: bool,

    /// Attach the Graffity graphics card (`machine_core::graffity`) over
    /// heap-allocated VRAM and register its AUTOCONFIG board(s) on the
    /// chain. Without this flag nothing about the boot path changes --
    /// the chain and every address the card would occupy stay exactly as
    /// they are today (`MachineBus::with_graphics`'s own doc comment).
    /// With it, `--screenshot`'s capture path prefers the card's own
    /// `decoded_mode()` framebuffer over the stop-gap planar renderer
    /// once a driver has programmed one (`crate::screenshot`'s RTG
    /// present path). `--graphics-bus` chooses which variant; the
    /// default (`2`) is exactly this flag's original meaning.
    #[arg(long, default_value_t = false)]
    pub graphics: bool,

    /// Which Zorro bus generation `--graphics`'s Graffity card presents:
    /// `2` (default) is the original two-board Zorro II shape (VRAM,
    /// then registers); `3` is the single 16 MB Zorro III window
    /// (`machine_core::graffity` module docs). Ignored without
    /// `--graphics`.
    #[arg(long, default_value_t = 2, value_parser = clap::value_parser!(u8).range(2..=3))]
    pub graphics_bus: u8,

    /// VRAM size, in megabytes, for `--graphics`'s card. 2 MB matches the
    /// Copperline oracle's `graffityz2`/`graffityz3` configurations this
    /// project checks against. Ignored without `--graphics`.
    #[arg(long, default_value_t = 2)]
    pub graphics_vram_mb: u32,

    /// Floppy drive configuration this machine presents on CIA-A PRA /
    /// CIA-B PRB (proposal §7.2; see `machine_core::cia::FloppyDrive`).
    /// `none` (the default) is this machine's honest hardware story --
    /// storage is MIRAGE over Zorro III (proposal §10.3), never a
    /// floppy connector -- and is confirmed against real hardware and
    /// Amiberry (both with zero drives attached) to still reach
    /// Kickstart's no-boot-media screen. `empty` (a drive present with
    /// no disk in it) is kept only as a diagnostic/compatibility mode,
    /// not a normal configuration for this machine.
    #[arg(long, default_value = "none")]
    pub floppy: FloppyArg,

    /// Record every distinct blitter register combination the guest arms
    /// (proposal §12's "recorded Workbench traces" half of the blitter
    /// differential, `crate::blitter_trace`) to this file, deduplicated
    /// on the fly. Absolute pointers are dropped; what's kept is exactly
    /// what `crates/machine-hosted/tests/blitter_differential.rs` needs
    /// to replay each combination against Copperline with randomised
    /// memory. Omit for a normal run: without this flag nothing about the
    /// boot path changes -- every write still reaches `MachineBus`
    /// unmodified, and the one extra check per register write costs
    /// nothing observable (`blitter_trace.rs`'s module doc comment).
    #[arg(long)]
    pub blitter_trace: Option<PathBuf>,

    /// The direct address-space mapping (`docs/cpu-core-proposal.md` §4.6,
    /// `crate::directmap`, `docs/direct-mapping.md`). `auto` (the default)
    /// enables it in release builds and disables it in debug builds:
    /// measured on the reference boot, the map is a ~12% busy-MIPS win in
    /// release but a pure pessimization at opt-level 0 (its per-access
    /// dispatch never inlines there), enough to stretch guest execution
    /// latency and push `max_cpu_speed_boots_to_workbench_and_keeps_real_
    /// time_across_wait_5`'s Wait-5 wall-clock bound past its +/-0.5s
    /// margin in the debug-profile `--ignored` suite -- see
    /// `docs/direct-mapping.md`'s "Default policy" section for the
    /// numbers. The profile split is deliberately loud, not silent:
    /// `run.rs` prints a `direct-map:` diag line stating on/off and why
    /// on every run. `off` routes every bus access through `MachineBus`
    /// unconditionally, exactly as this binary did before the direct map
    /// existed (the A/B path, and the escape hatch for any host where the
    /// POSIX `shm_open`/`mmap` reservation misbehaves -- construction
    /// failure also falls back to off on its own). `on` forces it in any
    /// profile -- the debug-suite direct-map gate uses this so the map
    /// keeps real-ROM end-to-end coverage under `cargo test` despite the
    /// `auto` default. Regardless of this flag, the map is forced off
    /// whenever `SERIAL_REG_TRACE`, `--blitter-trace`, `BUS_COVERAGE`, or
    /// `--cpu-backend batch` is active -- see `directmap.rs`'s module
    /// docs for why those and the direct map are mutually exclusive
    /// (`on` does not override them; the diag line says so when it
    /// happens).
    #[arg(long, value_enum, default_value_t = DirectMapMode::Auto)]
    pub direct_map: DirectMapMode,

    /// Attach fast RAM (`machine_core::fastram`) over heap-allocated
    /// storage, sized in megabytes, and register its single Zorro III
    /// AUTOCONFIG board (`ERTF_MEMLIST` set, so `expansion.library` links
    /// it into the system free-memory list with no driver of ours).
    ///
    /// Defaults to 256 MB, inside proposal §13's intended 256-384 MB
    /// guest footprint: this was previously off by default on the theory
    /// that an extra AUTOCONFIG board could move the base address a
    /// `--graphics-bus 3` Graffity card is assigned (the two share the
    /// Zorro III address pool). That risk was tested rather than assumed
    /// -- with both flags set, Zorro III Graffity still lands at the
    /// same base address and its screenshot baseline stays
    /// byte-identical, because `machine-hosted` always registers
    /// Graffity first (see the registration order comment at this
    /// flag's call site) -- so it no longer justifies defaulting off.
    /// `docs/hostblk-soak.md` records the other half of the reasoning:
    /// `hostblk`'s devsoak run genuinely needs fast RAM to have room for
    /// its concurrent transfer buffers, so leaving this off by default
    /// was actively the wrong default for the machine's own storage
    /// path, not merely a conservative one.
    ///
    /// Pass `0` to disable fast RAM entirely -- e.g. to reproduce a
    /// baseline that predates it, or to isolate a test that specifically
    /// wants to prove behaviour without it. Verify adoption with
    /// `--inspect`'s `MemList` walk, which is the only real evidence the
    /// guest adopted the memory rather than this bus merely answering
    /// for it (`docs/device-ledger.md`'s fast RAM row).
    #[arg(long, default_value_t = 256)]
    pub fast_ram_mb: u32,

    /// With `--dtboard`: put fast RAM at this address (hexadecimal) with no Zorro board,
    /// for `devicetree.resource` to add to exec's memory. It is what the UEFI board does so
    /// that the RAM has the same address for PCI cards (`docs/pcie-library.md` §15).
    #[arg(long, value_name = "ADDRESS", requires = "dtboard", conflicts_with = "dtboard_blob",
          value_parser = parse_hex32)]
    pub fast_ram_at: Option<u32>,

    /// Attach the native RTG display board (`machine_core::rtgboard`,
    /// ADR 0002) over heap-allocated VRAM, with a **single** advertised
    /// size: `WIDTHxHEIGHT`, e.g. `640x480`, in `--rtgboard-format` and
    /// with a palette of 256 colours. Without this flag nothing
    /// about the boot path changes -- the chain and every address this
    /// board would occupy stay untouched
    /// (`MachineBus::with_rtgboard`'s own doc comment).
    ///
    /// One size, not a menu, is the deliberate choice: it
    /// is the honest shape of what a real Phase 5 board (a UEFI GOP
    /// framebuffer fixed at `ExitBootServices`) can actually offer --
    /// `machine_core::rtgboard`'s module docs, "Mode advertisement".
    #[arg(long)]
    pub rtgboard: Option<String>,

    /// Pixel format of `--rtgboard`'s mode without a palette --
    /// `rgb565`, `rgbx8888` (default) or `bgrx8888`. Or `all`: the modes that the
    /// boards for a PC offer on a display of that size
    /// (`machine_core::rtgboard::format`). Ignored without `--rtgboard`.
    #[arg(long, default_value = "rgbx8888")]
    pub rtgboard_format: RtgFormatArg,

    /// VRAM size, in megabytes, for `--rtgboard`'s board. Must be large
    /// enough to hold one frame of the requested mode at the requested
    /// format (width * height * bytes-per-pixel); `run.rs` refuses to
    /// start rather than silently truncating a framebuffer that would
    /// not fit. Ignored without `--rtgboard`.
    #[arg(long, default_value_t = 8)]
    pub rtgboard_vram_mb: u32,

    /// Attach the `pcibridge` Zorro III PCI shim (ADR 0005 stage 1,
    /// `machine_core::pcibridge`), backed by the host-side virtual PCI
    /// topology (`machine_core::pci`): a QEMU-root-shaped host bridge at
    /// 00:00.0 and a modern virtio-net function (1af4:1041) at 00:01.0.
    /// See `docs/pcibridge-protocol.md`. Stage 3 (`docs/virtionet.md`)
    /// landed the virtio-net function's own logic and a SANA-II driver
    /// (`Devs:virtionet.device`) to drive it; attaching this flag with no
    /// guest driver installed is still inert but harmless, the same
    /// posture every card's first increment took.
    ///
    /// `--pcibridge` alone (or `=prometheus`) presents the card to
    /// `prometheus.library` (AUTOCONFIG product 6, the
    /// default); `--pcibridge=pcie` presents the same card as product 7
    /// carrying the pcie.library board ROM, so the library is resident
    /// with no files installed; `--pcibridge=pcie-disk` is product 7
    /// without the ROM, for images that load `LIBS:pcie.library`
    /// (`docs/pcie-library.md` §9/§10). Only one personality per run.
    #[arg(
        long,
        value_enum,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "prometheus"
    )]
    pub pcibridge: Option<PcibridgeArg>,

    /// Attach the `dtboard` card (on the system board): the machine's description as a
    /// flattened device tree, served with its own board ROM so
    /// `devicetree.resource` is resident with no files installed
    /// (`docs/devicetree-resource.md`, issue #19). The tree is generated
    /// from the live memory map when the guest asks for it. Independent of
    /// `--pcibridge`; with one attached, the tree also carries its `/pci`
    /// node.
    #[arg(long)]
    pub dtboard: bool,

    /// Attach the clock, whose ROM has a `battclock.resource`, so that AmigaOS
    /// knows the date (`docs/clock-protocol.md`). `host`, the default, is this computer's
    /// time; the guest can set its own but not the computer's. A number is seconds since
    /// 1 January 1978, and that clock stands still, so each run is the same: `--record`
    /// and `--replay` need that.
    #[arg(long, value_name = "host|SECONDS", num_args = 0..=1, require_equals = true,
          default_missing_value = "host")]
    pub clock: Option<crate::clock::ClockArg>,

    /// With `--dtboard`: serve the device tree in this `.dtb` file verbatim
    /// instead of generating the machine's. The guest validates it like any
    /// other and refuses to register `devicetree.resource` if it is
    /// malformed (up to 32 KiB).
    #[arg(long, value_name = "PATH", requires = "dtboard")]
    pub dtboard_blob: Option<std::path::PathBuf>,

    /// With `--dtboard`: when the run ends, write the device tree the
    /// guest was served (the blob as of its last latch) to this file, so a
    /// test can compare what a guest tool printed against the exact tree.
    /// Nothing is written if the guest never asked for one.
    #[arg(long, value_name = "PATH", requires = "dtboard")]
    pub dtboard_dump: Option<std::path::PathBuf>,

    /// How the virtual PCI bus presents itself to the guest. `legacy` (the
    /// default) is the contract every existing image knows: the guest
    /// library assigns BARs from its own fixed region and bus addresses are
    /// guest addresses. `host` makes the bus behave like a real host, the
    /// way `board-qemu-q35` does under QEMU: firmware has already assigned
    /// every BAR inside a PCI memory window, and devices see RAM at a bus
    /// address that is *not* the guest's (`docs/pcie-library.md` §14). It
    /// is how the real-Kickstart tests prove `pcie.library` and
    /// `prometheus.library` against a non-identity host.
    #[arg(
        long,
        value_enum,
        default_value_t = PcibridgeLayoutArg::Legacy,
        requires = "pcibridge"
    )]
    pub pcibridge_layout: PcibridgeLayoutArg,

    /// Give the virtual network card and disks MSI-X, and a host that takes message
    /// interrupts. Without it they interrupt by INTx, as every existing
    /// image expects. Only for the pcie personalities: `prometheus.library`
    /// knows no message interrupts.
    #[arg(long, requires = "pcibridge")]
    pub pcibridge_msix: bool,

    /// Put a virtio disk (`docs/virtio-disk.md`) with this image on the PCI bus, for a 68k
    /// driver such as AmigaPorts' `virtioblk.device`. Repeat it for more; the driver's units
    /// are in this order. Read-only unless `--virtio-disk-writable`.
    #[arg(long, value_name = "FILE", requires = "pcibridge")]
    pub virtio_disk: Vec<PathBuf>,

    /// Open every `--virtio-disk` for writing. Off by default for the reason
    /// `--hostblk-writable` gives.
    #[arg(long, requires = "virtio_disk")]
    pub virtio_disk_writable: bool,

    /// Put a 68k driver on the PCI bridge's board, whose ROM starts it before DOS
    /// (`docs/boot-modules.md`): a file as it would be in `DEVS:`, or a set of them
    /// that `scripts/build-driver-rom.sh` made. Repeat it for more; they start in this order. Needs `--pcibridge=pcie`.
    #[arg(long, value_name = "FILE", requires = "pcibridge")]
    pub boot_module: Vec<PathBuf>,

    /// Put a PowerPC beside the 68k, with this file as its ROM: the PowerPC's half of Emu68's
    /// `powerpc.library`, for WarpOS programs (`docs/powerpc-library-notes.md`). The 68k's half
    /// is a `--boot-module`, and has to be of the same build: `scripts/fetch-powerpc-library.sh`
    /// gets both. They take turns on one thread, or see `--ppc-thread`. Not with `--cpu-speed cycle` or `m68k-rs`,
    /// nor recorded.
    #[arg(long, value_name = "FILE", requires = "dtboard", conflicts_with_all = ["record", "replay", "dtboard_blob"])]
    pub ppc_rom: Option<PathBuf>,

    /// Run the PowerPC's hot code as native code (`docs/jit-plan.md` section 7, step 6), on an aarch64 or x86-64 host.
    /// `auto` does so at any `--cpu-speed` if `--direct-map` is on, which it is by default in a release build;
    /// `on` refuses to run where it cannot.
    #[arg(long, default_value = "auto", requires = "ppc_rom")]
    pub ppc_jit: PpcJitSwitch,

    /// Run the PowerPC on a thread of its own, at the same time as the 68k, and not in turns with it (`docs/smp-plan.md` section 7.3).
    /// That needs `--cpu-speed max` and the direct map. `auto` does it where both are there and the host has two processors; `on` refuses
    /// to run without the first two.
    #[arg(
        long,
        value_name = "auto|on|off",
        default_value = "auto",
        requires = "ppc_rom"
    )]
    pub ppc_thread: PpcThreadSwitch,

    /// With the PowerPC on a thread of its own, delay one in four of what the two processors tell each other by up to 200 microseconds, at random from this seed.
    /// For tests. No run repeats, as the host decides too.
    #[arg(long, value_name = "SEED", requires = "ppc_rom")]
    pub ppc_jitter: Option<u64>,

    /// Give the PowerPC turns of random length, 1 to 4096 instructions, from this seed, where it has as many as the 68k otherwise. Only at
    /// `--cpu-speed fixed`, so a seed repeats. It finds what depends on where one processor is when the other goes on.
    #[arg(long, value_name = "SEED", requires = "ppc_rom")]
    pub ppc_turns: Option<u64>,

    /// Record a `docs/cpu-core-proposal.md` §5.3 replay log of this run to
    /// `PATH` (`docs/replay-log.md`). Requires `--cpu-speed fixed` (the
    /// only mode fixed enough to apply a logged IPL/classification event
    /// at an exact retired-instruction index, and the only one that ticks
    /// devices once per instruction, which is what makes the device-
    /// write-span drain exact -- see that doc for both reasons in full).
    /// Refused together with `--replay` (recording and replaying are
    /// mutually exclusive for one run), `--cpu-backend batch`,
    /// `--blitter-trace`, `SERIAL_REG_TRACE`, or `BUS_COVERAGE` -- all of
    /// those intercept or bypass the same bus accesses the recorder needs
    /// to classify and log, the same posture the direct map's own
    /// interceptor vetoes already take (`--direct-map`'s own doc
    /// comment). Vetoes the direct map outright, for the same reason: the
    /// recorder must see every access at its own classification
    /// granularity, which the direct map's `PROT_NONE` fast path bypasses
    /// for `Ram`/`Rom`/`OpenBus` pages. `run.rs` prints a `record:` diag
    /// line stating this on every recording run.
    #[arg(long)]
    pub record: Option<PathBuf>,

    /// Replay a log previously captured with `--record` instead of
    /// running a live machine: no chipset devices are serviced, no
    /// serial/input scripts run, and no screenshots are taken (see
    /// `docs/replay-log.md`'s "how replay works"). Same `--cpu-speed
    /// fixed`-only requirement, mutual exclusions, and direct-map veto as
    /// `--record` -- see that flag's own doc comment. `--rom`/`--hostblk`/
    /// `--fast-ram-mb` etc. must still describe the same machine shape the
    /// recording used (ROM identity and RAM sizes are validated against
    /// the log's header; a mismatch is a setup error, not a silent
    /// replay). On a clean replay, prints a success line with the total
    /// ordinals/instructions compared and event counts by kind; on any
    /// divergence, exits nonzero with a report of the first mismatch
    /// (ordinal, kind, expected/actual, PC).
    #[arg(long)]
    pub replay: Option<PathBuf>,
}

/// `--pcibridge-layout`: see [`Args::pcibridge_layout`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum PcibridgeLayoutArg {
    Legacy,
    Host,
}

/// The PCI memory window `--pcibridge-layout=host` has its firmware assign
/// BARs in, and the offset between guest and bus addresses it simulates.
/// Arbitrary host-side choices (not guest-visible conventions: the guest
/// reads them from the bridge's registers), picked to be unlike the legacy
/// region (`0x20000000`) and unlike the identity.
pub const HOST_LAYOUT_WINDOW_BASE: u64 = 0x8000_0000;
pub const HOST_LAYOUT_WINDOW_LEN: u64 = 0x0100_0000;
pub const HOST_LAYOUT_DMA_OFFSET: u32 = 0x1000_0000;

/// CLI surface for [`machine_core::pcibridge::Personality`] (same shape
/// as [`RtgFormatArg`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum PcibridgeArg {
    Prometheus,
    /// Product 7 with the pcie.library board ROM (resident, no files).
    Pcie,
    /// Product 7 without the board ROM (`LIBS:pcie.library` from disk).
    PcieDisk,
}

impl PcibridgeArg {
    pub fn to_personality(self) -> machine_core::pcibridge::Personality {
        match self {
            PcibridgeArg::Prometheus => machine_core::pcibridge::Personality::Prometheus,
            PcibridgeArg::Pcie => machine_core::pcibridge::Personality::Pcie,
            PcibridgeArg::PcieDisk => machine_core::pcibridge::Personality::PcieDisk,
        }
    }
}

/// CLI surface for [`machine_core::rtgboard::format`] -- kept as a
/// separate type so `clap`'s `ValueEnum` derive doesn't need to live on
/// the foreign `machine-core` constants (same shape as [`FloppyArg`]/
/// [`CpuTypeArg`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum RtgFormatArg {
    Rgb565,
    Rgbx8888,
    Bgrx8888,
    All,
}

impl RtgFormatArg {
    /// `None` for `all`.
    pub fn to_format_byte(self) -> Option<u8> {
        match self {
            RtgFormatArg::Rgb565 => Some(machine_core::rtgboard::format::RGB_565),
            RtgFormatArg::Rgbx8888 => Some(machine_core::rtgboard::format::RGBX_8888),
            RtgFormatArg::Bgrx8888 => Some(machine_core::rtgboard::format::BGRX_8888),
            RtgFormatArg::All => None,
        }
    }
}

fn parse_hex32(text: &str) -> Result<u32, String> {
    let digits = text.strip_prefix("0x").unwrap_or(text);
    u32::from_str_radix(digits, 16).map_err(|e| format!("not a hexadecimal address: {e}"))
}

/// Parse `--rtgboard`'s `WIDTHxHEIGHT` value. A parse failure here is a
/// CLI usage error (`run.rs` exits with a message), not a guest-visible
/// condition -- this never reaches `rtgboard::RtgBoard`, which only ever
/// sees the resulting, already-valid [`machine_core::rtgboard::
/// ModeDescriptor`].
pub fn parse_rtgboard_geometry(spec: &str) -> Result<(u32, u32), String> {
    let (w, h) = spec
        .split_once('x')
        .ok_or_else(|| format!("--rtgboard expects WIDTHxHEIGHT, got {spec:?}"))?;
    let width: u32 = w
        .parse()
        .map_err(|_| format!("--rtgboard: invalid width {w:?}"))?;
    let height: u32 = h
        .parse()
        .map_err(|_| format!("--rtgboard: invalid height {h:?}"))?;
    if width == 0 || height == 0 {
        return Err("--rtgboard: width and height must both be nonzero".to_string());
    }
    Ok((width, height))
}

#[cfg(test)]
mod rtgboard_cli_tests {
    use super::*;

    #[test]
    fn the_core_follows_the_mode_unless_named() {
        use clap::Parser;
        use CpuCoreKind::{M68kRs, Vp};
        for (extra, core) in [
            (&[][..], Vp),
            (&["--cpu-speed", "fixed"], Vp),
            (&["--cpu-speed", "cycle"], M68kRs),
            (&["--cpu-backend", "batch"], M68kRs),
            (&["--cpu-core", "m68k-rs"], M68kRs),
            // Refused by `run`, not silently changed.
            (&["--cpu-speed", "cycle", "--cpu-core", "vp"], Vp),
        ] {
            let args = ["machine-hosted", "--rom", "x"].iter().chain(extra);
            assert_eq!(Args::parse_from(args).core(), core, "{extra:?}");
        }
    }

    #[test]
    fn only_max_speed_has_no_instruction_limit_of_its_own() {
        use clap::Parser;
        for (extra, limit) in [
            (&[][..], 0),
            (&["--cpu-speed", "fixed"], 200_000_000),
            (&["--cpu-speed", "cycle"], 200_000_000),
            (&["--max-instructions", "7"], 7),
        ] {
            let args = ["machine-hosted", "--rom", "x"].iter().chain(extra);
            assert_eq!(Args::parse_from(args).instruction_limit(), limit);
        }
    }

    #[test]
    fn parses_a_well_formed_geometry() {
        assert_eq!(parse_rtgboard_geometry("640x480"), Ok((640, 480)));
    }

    #[test]
    fn rejects_missing_separator() {
        assert!(parse_rtgboard_geometry("640480").is_err());
    }

    #[test]
    fn rejects_zero_dimensions() {
        assert!(parse_rtgboard_geometry("0x480").is_err());
        assert!(parse_rtgboard_geometry("640x0").is_err());
    }

    #[test]
    fn rejects_non_numeric_fields() {
        assert!(parse_rtgboard_geometry("wideXhigh").is_err());
    }
}

/// CLI surface for [`machine_core::cia::FloppyPresence`] -- kept as a
/// separate type so `clap`'s `ValueEnum` derive doesn't need to live on
/// the foreign `machine-core` type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum FloppyArg {
    /// No physical drive at all -- the default; see the `--floppy` help.
    None,
    /// A drive present with no disk in it -- diagnostic/compatibility
    /// mode only.
    Empty,
}

impl From<FloppyArg> for machine_core::cia::FloppyPresence {
    fn from(arg: FloppyArg) -> Self {
        match arg {
            FloppyArg::None => machine_core::cia::FloppyPresence::None,
            FloppyArg::Empty => machine_core::cia::FloppyPresence::Empty,
        }
    }
}

/// `--cpu-speed`'s two timing models -- see that flag's own doc comment
/// and `docs/adr-0006-cycle-budgeted-and-wall-clock-paced-timing.md`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum CpuSpeed {
    /// Cycle-budgeted, deterministic. Needs the `m68k-rs` core.
    Cycle,
    /// Wall-clock-paced, unbudgeted CPU, "fastest possible" -- the default.
    Max,
    /// Fixed instructions retired per raster line, deterministic without
    /// any per-instruction cycle accounting (`docs/cpu-core-proposal.md`
    /// §5.2, `docs/deterministic-mode.md`).
    Fixed,
}

/// `--cpu-backend`'s two `--cpu-speed max` back ends -- see that flag's
/// own doc comment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum CpuBackend {
    /// `m68k::CpuCore::run_for_cycles`, the default, unchanged since
    /// before this flag existed.
    Interp,
    /// `m68k::CpuCore::run_batch`, with a `FastMem` window over fast RAM
    /// when one is available.
    Batch,
}

impl Args {
    /// `--max-instructions`, or its default for the mode. 0 is unlimited.
    pub fn instruction_limit(&self) -> u64 {
        self.max_instructions
            .unwrap_or(if self.cpu_speed == CpuSpeed::Max {
                0
            } else {
                200_000_000
            })
    }

    /// The core to run: the one asked for, or the one the mode needs.
    pub fn core(&self) -> CpuCoreKind {
        self.cpu_core.unwrap_or(
            if self.cpu_speed == CpuSpeed::Cycle || self.cpu_backend == CpuBackend::Batch {
                CpuCoreKind::M68kRs
            } else {
                CpuCoreKind::Vp
            },
        )
    }
}

/// `--show-native`: which blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShowNative {
    All,
    At(u32),
}

fn parse_shown(s: &str) -> Result<ShowNative, String> {
    if s == "all" {
        return Ok(ShowNative::All);
    }
    let digits = s.trim_start_matches("0x").trim_start_matches('$');
    u32::from_str_radix(digits, 16)
        .map(ShowNative::At)
        .map_err(|e| format!("{s}: not `all` or a hexadecimal address: {e}"))
}

/// `--jit`.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitSwitch {
    Auto,
    On,
    Off,
    Check,
}

/// `--ppc-jit`.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum PpcJitSwitch {
    Auto,
    On,
    Off,
}

/// `--ppc-thread`.
#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum PpcThreadSwitch {
    Auto,
    On,
    Off,
}

/// `--cpu-core`'s choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum CpuCoreKind {
    #[value(name = "m68k-rs")]
    M68kRs,
    Vp,
}

/// The CPU models this runner knows how to select. A thin wrapper around
/// [`m68k::CpuType`] rather than that type directly, so `clap`'s
/// `ValueEnum` derive doesn't need to live on a foreign type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum CpuModel {
    #[value(name = "68040")]
    M68040,
}

impl CpuModel {
    /// The model number as the device tree names it (`motorola,mc<this>`).
    pub fn dt_name(self) -> &'static str {
        match self {
            CpuModel::M68040 => "68040",
        }
    }
}

impl From<CpuModel> for m68k::CpuType {
    fn from(model: CpuModel) -> Self {
        match model {
            CpuModel::M68040 => m68k::CpuType::M68040,
        }
    }
}

/// `--direct-map`'s three modes -- see that flag's own doc comment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum DirectMapMode {
    /// On in release builds, off in debug builds (the measured
    /// win-vs-pessimization split the flag's doc comment records).
    Auto,
    /// Forced on in any profile (still yields to the interceptor
    /// diagnostics and `--cpu-backend batch`).
    On,
    /// Forced off: every access through `MachineBus`, the pre-direct-map
    /// path.
    Off,
}

#[cfg(test)]
mod pcibridge_cli_tests {
    use super::*;

    fn parse(extra: &[&str]) -> Result<Args, clap::Error> {
        let mut argv = vec!["machine-hosted", "--rom", "k.rom"];
        argv.extend_from_slice(extra);
        Args::try_parse_from(argv)
    }

    #[test]
    fn pcibridge_is_off_by_default_and_bare_means_prometheus() {
        assert_eq!(parse(&[]).unwrap().pcibridge, None);
        assert_eq!(
            parse(&["--pcibridge"]).unwrap().pcibridge,
            Some(PcibridgeArg::Prometheus)
        );
    }

    #[test]
    fn pcibridge_personality_is_chosen_with_equals() {
        assert_eq!(
            parse(&["--pcibridge=pcie"]).unwrap().pcibridge,
            Some(PcibridgeArg::Pcie)
        );
        assert_eq!(
            parse(&["--pcibridge=prometheus"]).unwrap().pcibridge,
            Some(PcibridgeArg::Prometheus)
        );
        assert_eq!(
            parse(&["--pcibridge=pcie-disk"]).unwrap().pcibridge,
            Some(PcibridgeArg::PcieDisk)
        );
        assert!(parse(&["--pcibridge=bogus"]).is_err());
    }

    #[test]
    fn pcibridge_maps_to_the_core_personality() {
        use machine_core::pcibridge::Personality;
        assert_eq!(PcibridgeArg::Pcie.to_personality(), Personality::Pcie);
        assert_eq!(
            PcibridgeArg::PcieDisk.to_personality(),
            Personality::PcieDisk
        );
        assert_eq!(
            PcibridgeArg::Prometheus.to_personality(),
            Personality::Prometheus
        );
    }
}
