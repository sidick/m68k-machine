//! `pcibridge` — the Zorro III shim that exposes the harness's PCI
//! config/BAR space to the guest (ADR 0005 stage 1's guest-visible half).
//!
//! `pci.rs` (a sibling increment) is the host-side abstraction: a
//! [`crate::pci::PciBackend`] trait plus a virtual topology that backs it
//! on `machine-hosted`. This file is the other half of ADR 0005's stage
//! 1 sentence — "the Zorro III shim that exposes the harness's PCI
//! config/BAR space to the guest" — and knows nothing about how the
//! backend is implemented, only how to drive it through the trait.
//!
//! # Register interface: `hostblk`/`rtgboard`'s idiom, no doorbell
//!
//! One hot byte per 4-byte-aligned slot for every single-byte register,
//! u32 registers as four big-endian byte lanes — `rtgboard.rs`'s
//! convention, inherited from `mirage.rs`/`hostblk.rs`. Anything not
//! named in [`reg`] reads `0` and discards writes: unimplemented board
//! space, the same posture `rtgboard.rs` takes (not the wider bus's
//! open-bus `0xFF`, which is `MachineBus`'s answer only when no card is
//! attached at all).
//!
//! Config access here is **synchronous**, exactly like `rtgboard`'s
//! [`reg::COMMIT`]: [`PciBridge::write`]'s [`reg::CFG_OP`] arm validates
//! and performs the access inline, and the result is available the
//! instant the driver reads [`reg::CFG_STATUS`]/[`reg::CFG_DATA`] back.
//! There is no asynchronous boundary here for the same reason
//! `rtgboard.rs`'s module docs give: a config-space read/write against a
//! backend that is itself a plain function call (real ECAM: one volatile
//! load/store; the virtual topology: an array walk) has no latency that
//! would ever need deferring across a tick. And so, unlike `hostblk`'s
//! doorbell-plus-completion-queue shape, **this card raises no
//! interrupt at all** — not yet: see "Why no interrupt exists on this
//! card yet" below.
//!
//! # Register map (stage 2; see `reg`)
//!
//! | Offset | Register | Width | Access |
//! |---|---|---|---|
//! | `0x00` | [`reg::VERSION`] | u32 | R |
//! | `0x04` | [`reg::CFG_ADDR`] | u32 | RW |
//! | `0x08` | [`reg::CFG_WIDTH`] | byte | RW |
//! | `0x0C` | [`reg::CFG_DATA`] | u32 | RW |
//! | `0x10` | [`reg::CFG_OP`] | byte | W |
//! | `0x14` | [`reg::CFG_STATUS`] | byte | RW (write-1-to-clear) |
//! | `0x18` | [`reg::APERTURE_BASE`] | u32 | RW |
//! | `0x1C` | [`reg::INTX_STATUS`] | u32 | R |
//! | `0x20` | [`reg::INTX_ENABLE`] | u32 | RW (bits 0-3 only) |
//! | `0x24` | [`reg::INTX_TEST`] | u32 | RW (bits 0-3 only) |
//! | `0x28`..`0x80` | host layout and DMA map ([`reg::FEATURES`] on) | u32 | R |
//! | `0x80`..`0x88` | [`reg::SLICE_CONTROL`], [`reg::SLICE_COUNT`] | u32 | RW, R |
//! | `0x90`..`0xB0` | message interrupts ([`reg::MSG_FUNCTION`] on) | u32, byte | see below |
//! | `0x100`..`0x500` | [`reg::SLICE_TABLE`] | 128 × two u32 | RW |
//! | [`bootmod::BASE`]`..+`[`bootmod::BYTES`] | drivers that the ROM starts (`docs/boot-modules.md`) | any | R |
//! | [`PORT_WINDOW_OFFSET`]`..+`[`PORT_WINDOW_BYTES`] | I/O ports ([`features::PORTS`]) | byte, word, long | RW |
//! | [`APERTURE_BASE_OFFSET`]`..`[`super::pcibridge::WINDOW_BYTES`] | BAR aperture | byte, word, long | RW |
//!
//! [`reg::CFG_ADDR`] is ECAM-style: bits `[27:20]` are the target bus,
//! `[19:15]` the device, `[14:12]` the function, and `[11:0]` the offset
//! into that function's 4 KB config space — the same folding
//! [`crate::pci::PciBackend`]'s own doc comments describe for a
//! bare-metal ECAM implementation, just carried here as a guest-visible
//! scratch register instead of a hardware address. Bits `[31:28]` are
//! reserved and must be zero; [`reg::CFG_ADDR`] itself is plain
//! read/write scratch with no validation of its own (a driver may stage
//! nonsense into it freely), so those bits are checked only when
//! [`reg::CFG_OP`] actually tries to use the register — see "Hostile
//! input" below.
//!
//! [`reg::CFG_DATA`] carries the *decoded value*, not a byte image: a
//! `W8`/`W16` result lands in the low bits with the high bits forced to
//! zero, matching [`crate::pci::PciBackend`]'s own "values, not byte
//! images" contract that this card is built directly on top of.
//!
//! # Why the byte-order story is clean here
//!
//! [`reg::CFG_DATA`] is a ordinary big-endian register-lane register,
//! exactly like every other u32 register `rtgboard.rs`/`hostblk.rs`
//! expose: a 68k `move.l` from [`reg::CFG_DATA`] gets the correctly
//! decoded config-space value with no swap the driver needs to apply
//! itself, because this card's own register file already presents it
//! big-endian the way every other register on this bus does. This is
//! *not* where Prometheus/OpenPCI's address-invariant byte-swap fidelity
//! lives or is decided — that is stage 2's `pci.library` accessor
//! functions, which see a decoded value plus an explicit width from this
//! card (or from real ECAM) and are free to present *any* byte-order
//! contract to a driver above them, faithfully, because nothing at this
//! layer has thrown away the information (the value, the width) that
//! contract needs. Mixing that decision into this register file would
//! make the same byte-swap call twice, in two places that must never
//! disagree; keeping it out means stage 2 can be verified once, against
//! period driver behaviour, independently of this card.
//!
//! # Why the aperture is banked
//!
//! [`WINDOW_BYTES`] is 16 MB total, and [`APERTURE_BASE_OFFSET`] carves
//! 8 MB of that off as a single BAR aperture window onto PCI memory
//! space, which is up to 4 GB. [`reg::APERTURE_BASE`] slides that 8 MB
//! window to wherever in PCI memory space a driver currently needs to
//! reach — the same reason a real Prometheus system banks a small
//! window rather than mapping the whole of PCI memory space directly:
//! Zorro III's own address space is generous but still finite, and a
//! modern PCI device's BARs can be larger than any single window a
//! 68k expansion card can dedicate to them permanently.
//!
//! [`reg::APERTURE_BASE`] is plain scratch, like [`reg::CFG_ADDR`]: it
//! takes effect on the very next aperture access (no commit step,
//! unlike config cycles), because sliding a window has no invalid state
//! to guard against the way a config op's malformed address/width does.
//!
//! # Aperture slices (`docs/pcibridge-protocol.md` §5a)
//!
//! One bank cannot reach BARs that firmware spread out: on q35 a modern
//! virtio device's register BAR is 64-bit and above 4 GiB
//! (`0xC0_0000_0000`) while its other BARs sit near `0x8100_0000`. With
//! [`reg::SLICE_CONTROL`] bit 0 set, the aperture is instead
//! [`SLICE_COUNT`] slices of [`SLICE_BYTES`] each, slice `i` mapping
//! aperture offsets `[i * SLICE_BYTES, (i + 1) * SLICE_BYTES)` to the
//! 64-bit PCI address in [`reg::SLICE_TABLE`] entry `i`, any address at
//! all. A slice whose base plus offset would pass `u64::MAX` maps nothing:
//! reads all-ones, writes discarded, the backend never asked. A naturally
//! aligned access of at most 4 bytes cannot straddle two slices (slices
//! are 64 KB-aligned within the aperture), so the sized path needs no
//! split. Off (the reset state, and what a guest library with BARs of its own wants),
//! [`reg::APERTURE_BASE`] alone applies, unchanged. The slices are this
//! card's own machinery, not a host decision, so [`features::SLICES`] is
//! set whatever the backend.
//!
//! # `INTx` routing onto `INT2` (stage 2)
//!
//! Config cycles themselves are still synchronous (above, unchanged from
//! stage 1) — there is no completion to announce for those. But a PCI
//! *device*'s own `INTx` line is a genuinely asynchronous thing (real
//! hardware: the function raises it whenever its own logic decides to,
//! with no CPU access involved at all), and this card's job is to make
//! that line's live state visible to the guest and OR it onto Zorro's
//! shared `INT2` pin — `docs/pcibridge-protocol.md` §8 / `docs/
//! pci-library.md` §5's contract in full:
//!
//! - [`reg::INTX_STATUS`] is **not stored state**: every read recomputes
//!   `backend.intx_levels() | INTX_TEST`, live, the instant it is read
//!   ([`PciBridge::intx_status`]). Level-triggered means exactly this —
//!   the register tracks the line's *current* condition, with no
//!   write-1-to-clear and no edge to lose, unlike [`reg::CFG_STATUS`]
//!   just above it.
//! - [`reg::INTX_ENABLE`] is the mask a driver (`Prm_AddIntServer`,
//!   `docs/pci-library.md` §5) sets to unmask the line(s) it services.
//! - [`PciBridge::irq_pending`] is `(INTX_STATUS & INTX_ENABLE) != 0` —
//!   the same shared-line, poll-your-device discipline every other card
//!   on this bus uses, computed fresh on every call rather than cached,
//!   because [`crate::pci::PciBackend::intx_levels`] can change with no
//!   register write at all (stage 3's virtio-net ISR will raise/lower it
//!   from its own function logic).
//! - [`reg::INTX_TEST`] exists purely as a diagnostic assertion source:
//!   with no device having real function logic yet (this increment's
//!   virtio-net stub still answers all-ones behind every BAR — module
//!   docs on [`crate::pci::VirtioNetStub`]), there is nothing else that
//!   could exercise the INTA-INTD-to-INT2 wiring end to end before stage
//!   3 exists. It is ORed into [`reg::INTX_STATUS`] alongside whatever
//!   the backend itself reports, so the two sources are indistinguishable
//!   to a driver — deliberately: stage 3's virtio-net ISR replaces
//!   `INTX_TEST` as *a* source without changing anything else about the
//!   contract (`docs/pci-library.md` §6's probe-tool step 4).
//!
//! # Message interrupts
//!
//! A function that interrupts by message (MSI, MSI-X) shares no line. Where
//! the host takes messages ([`features::MESSAGES`]) the guest asks for vectors
//! with [`reg::MSG_OP`], which works at once like a config cycle, and
//! [`crate::msi`] programs the function. The guest never sees the address or
//! the value, and writes that would change them are dropped.
//!
//! A message is an edge, so it is latched, in [`reg::MSG_PENDING`]. The guest
//! clears the bit *before* it serves the vector: a message that comes meanwhile
//! sets it again. A bit that [`reg::MSG_ENABLE`] masks waits there.
//!
//! # Hostile input
//!
//! On any write to [`reg::CFG_OP`]'s hot byte, the checks below run in
//! order and the *first* failure sets [`status::REJECTED`] into
//! [`reg::CFG_STATUS`] and leaves [`reg::CFG_DATA`] completely untouched
//! — this is structural, not merely tested: no code path in
//! [`PciBridge::cfg_op`] ever writes [`reg::CFG_DATA`] until every check
//! below has passed, so "half a config op landed" is not a state this
//! card's own control flow can represent, the same discipline
//! `rtgboard.rs`'s `SET_*`/`CUR_*` staging split documents for its own
//! commit path.
//!
//! 1. The op value itself must be `0` (read) or `1` (write) — any other
//!    value is rejected outright.
//! 2. [`reg::CFG_ADDR`] bits `[31:28]` must be zero — these are reserved
//!    for an addressing extension this version does not define; a guest
//!    that sets them is relying on a contract that does not exist yet,
//!    so the honest answer is rejection, not a silent reinterpretation.
//! 3. [`reg::CFG_WIDTH`] must decode via
//!    [`crate::pci::AccessWidth::from_bytes`] (`1`, `2`, or `4`) — any
//!    other byte count is rejected.
//! 4. The 12-bit offset (bits `[11:0]` of [`reg::CFG_ADDR`]) must be
//!    aligned to the validated width (`offset & (width - 1) == 0`) —
//!    otherwise rejected. Alignment within a 4 KB config space also
//!    structurally guarantees `offset + width <= 4096`, so no separate
//!    bounds check is needed once this one passes: the largest aligned
//!    offset for width 4 is `0xFFC`, and `0xFFC + 4 == 0x1000`.
//!
//! Once every check passes, [`crate::pci::Bdf`] `{ bus: bits[27:20],
//! device: bits[19:15], function: bits[14:12] }` and the 12-bit offset
//! are decoded from [`reg::CFG_ADDR`], and the backend's
//! `config_read`/`config_write` is called. **An absent device is not a
//! rejection.** [`crate::pci::PciBackend`]'s own contract is that an
//! absent device's config space reads all-ones — real PCI master-abort
//! semantics — and that is exactly what a config read against one
//! returns here, with [`status::COMPLETED`] set precisely as it would be
//! for a present device: all-ones *is* the signal bus enumeration relies
//! on to learn a slot is empty, not an error condition this card treats
//! specially. [`status::REJECTED`] means "this card refused to even
//! attempt the access" (a malformed request); [`status::COMPLETED`]
//! means "the backend was asked, and answered" — including "answered
//! all-ones because nothing was there".
//!
//! [`reg::CFG_STATUS`] is write-1-to-clear and **ungated**, the same
//! shape `rtgboard::reg::STATUS` takes and for the identical reason:
//! there is no queue behind it that an early acknowledgement could
//! strand, so a driver may clear it the instant it has read the result.
//!
//! # The BAR aperture, and sized accesses (stage 2)
//!
//! An access at window offset [`APERTURE_BASE_OFFSET`]`+ k` reaches the
//! backend's PCI memory space at address `(APERTURE_BASE as u64) + (k as
//! u64)`. Both operands are zero-extended from a `u32` before the
//! addition, so the sum can never exceed `2 * u32::MAX`, which fits
//! comfortably below `u64::MAX` — this addition is therefore infallible
//! and needs no `checked_add`, unlike [`crate::pci::VirtualPciBus`]'s own
//! window-containment arithmetic (which subtracts instead, guarding a
//! *different* hostile input: an adversarial BAR base near `u64::MAX`,
//! not reachable from this card's own `u32` `APERTURE_BASE`).
//!
//! Byte accesses ([`PciBridge::read`]/[`PciBridge::write`]'s own aperture
//! arm) always reach the backend as a single `W8` access, unchanged from
//! stage 1. [`PciBridge::read_aperture_sized`]/[`PciBridge::
//! write_aperture_sized`] are stage 2's addition: `docs/
//! pcibridge-protocol.md` §5 recorded, from stage 1, that virtio's modern
//! spec requires a driver to access fields at their *natural* width, and
//! that decomposing every word/long access into bytes (as `MachineBus`'s
//! ordinary byte-decomposition path still does everywhere else on this
//! bus) cannot honour that. These two methods perform exactly **one**
//! backend access of the requested width — `MachineBus`'s own
//! `read_word`/`read_long`/`write_word`/`write_long` arms (`lib.rs`) call
//! them only for an access that lies entirely within the aperture and is
//! naturally aligned to its own width; everything else (the register
//! file, a misaligned aperture access) keeps decomposing to bytes exactly
//! as before, unchanged.
//!
//! **Byte-lane swap, and why it is needed even though [`crate::pci::
//! PciBackend`] is value-carrying (§3).** [`crate::pci::PciBackend::
//! mem_read`]/`mem_write` traffic in *decoded little-endian values* (a
//! same-width load on this trait's little-endian real-ECAM backing needs
//! no swap at all — trait docs). But address-invariance (§3, and `docs/
//! pci-library.md` §3) demands that aperture byte `k` be PCI byte
//! `APERTURE_BASE + k` at *every* width, the same guarantee stage 1's
//! byte-by-byte path already gave for free (one byte in, one byte out,
//! nothing to get backwards). A sized access has no such luxury: the
//! backend hands back (or expects) a little-endian-composed integer, and
//! this card's own registers present everything big-endian (module docs,
//! "Why the byte-order story is clean here") — so [`swap_lanes`] performs
//! exactly the byte-lane reversal within `width` that reconciles the two,
//! at read and write alike (writes: swap first, then hand the backend
//! its little-endian value; symmetric). The result: a driver doing a
//! sized word/long aperture access sees byte-for-byte what four/two byte
//! accesses at the same offset would have produced, which is exactly what
//! §5's tests assert.
//!
//! # No `DiagArea`, host side only, this increment
//!
//! Like `input.rs`'s and `rtgboard.rs`'s own first increments, this card
//! carries no boot ROM and no driver yet — [`PciBridge::board_spec`]'s
//! `init_diag_vec` is `0`. Stage 2 (`pci.library`) and stage 3 (the
//! virtio-net SANA-II driver) are later increments that build on top of
//! this guest-visible register file, not blocked on it changing shape.

use crate::autoconfig::{BoardSpec, ERTF_DIAGVALID, ERT_ZORROIII};
use crate::bootmod;
use crate::msi::{Error, Kind, Messages};
use crate::pci::{all_ones, AccessWidth, Bdf, HostLayout, PciBackend};
use crate::pcidirect::{self, DirectMap};

/// Reuses `hostblk`/`rtgboard`'s reserved manufacturer ID rather than
/// minting a new placeholder — the same NDK 3.2 `libraries/configregs.h`
/// "hacker" ID ($7DB, decimal 2011) reserved for test use (`hostblk.rs`'s
/// module docs carry the full story of why `0xFFFF` was tried and
/// rejected by real Kickstart 3.2.2). Still a stand-in: a real registered
/// number is needed before this ships on hardware.
pub const MANUFACTURER: u16 = crate::hostblk::MANUFACTURER;

/// This card's product number under [`MANUFACTURER`] — distinct from
/// `mirage` (`0`), `hostblk` (`1`), `fastram` (`2`), `input` (`3`),
/// `rtgboard` (`4`) and `pktport` (`5`).
pub const PRODUCT: u8 = 6;

/// The product number of the same card's `pcie.library` personality
/// (`docs/pcie-library.md` §9): identical register file and backend,
/// different AUTOCONFIG identity, so each guest library finds only the
/// card it was written for and a mismatch fails closed.
pub const PRODUCT_PCIE: u8 = 7;

/// Which guest library the card presents itself to. One implementation,
/// two AUTOCONFIG identities (three variants: the second identity comes
/// with or without its board ROM); a machine attaches at most one
/// (`docs/pcie-library.md` §9 — both would share `INTX_ENABLE`, BAR
/// assignment and ownership, and two libraries read-modify-writing the
/// one `INTX_ENABLE` can silently deafen each other).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Personality {
    /// `prometheus.library` ([`PRODUCT`] `6`) — the frozen original.
    #[default]
    Prometheus,
    /// `pcie.library` ([`PRODUCT_PCIE`] `7`), **resident from the board
    /// ROM**: the card carries a DiagArea ([`DIAG_ROM`]) whose loader puts
    /// `pcie.library`/`bcmpcie.library` in RAM before DOS, so an image
    /// needs no library files (`docs/pcie-library.md` §10).
    Pcie,
    /// The same product-`7` identity with **no** board ROM, for images that
    /// load `LIBS:pcie.library` from disk (the development form, and the
    /// way the disk-loadable build is exercised).
    PcieDisk,
}

impl Personality {
    /// The `er_Product` this personality registers under [`MANUFACTURER`].
    pub const fn product(self) -> u8 {
        match self {
            Personality::Prometheus => PRODUCT,
            Personality::Pcie | Personality::PcieDisk => PRODUCT_PCIE,
        }
    }

    /// Whether this personality's card carries the board ROM.
    pub const fn has_rom(self) -> bool {
        matches!(self, Personality::Pcie)
    }
}

/// The pcie personality's board ROM: a DiagArea, an in-place loader and
/// the relocatable `pcie.library` blob, built by `scripts/build-pcie-rom.sh`
/// from `m68k/pcie-library/` and committed, the same vendored-binary
/// pattern `hostblk`'s ROM uses. One source of truth for what the card
/// serves.
pub const DIAG_ROM: &[u8] = include_bytes!("../../../assets/pcie-rom/pcie-diagrom.bin");

/// Where [`DIAG_ROM`] sits within the board window — the value
/// `er_InitDiagVec` advertises. Past the register file (which ends with
/// [`reg::SLICE_TABLE`]), far below the BAR aperture at `0x800000`; kept in step with the
/// loader's own `PCIE_ROM_BASE` by `scripts/build-pcie-rom.sh`.
pub const ROM_BASE: u32 = 0x1000;
const _: () = assert!(reg::SLICE_TABLE + 8 * SLICE_COUNT as u32 <= ROM_BASE);

/// The Zorro III AUTOCONFIG window: 16 MB, extended-table code 0 — see
/// `hostblk.rs`/`rtgboard.rs`'s module docs for why a 16 MB Zorro III
/// board's `er_Type` carries no size bits of its own.
pub const WINDOW_BYTES: u32 = 0x0100_0000;

/// `er_Flags` bit 4: this is a genuine Zorro III board.
const ERFF_ZORRO_III: u8 = 1 << 4;
/// `er_Flags` bit 5: `er_Type`'s size bits index the 16 MB-1 GB extended
/// table rather than Zorro II's 64 KB-8 MB one.
const ERFF_EXTENDED: u8 = 1 << 5;

/// The value [`reg::VERSION`] reports. History: `1` was stage 1 (config
/// cycles and the byte-granular BAR aperture, no `INTx`). `2` is stage 2
/// (this increment): the `INTx` registers at `0x1C..0x28` and sized
/// aperture accesses are now part of the contract, so a stage-2 guest
/// library refuses any card that does not answer `2` here — a deliberate
/// breaking bump, not silently tolerated (`docs/pci-library.md` §2).
pub const PROTOCOL_VERSION: u32 = 2;

/// Where the BAR aperture starts within this board's 16 MB AUTOCONFIG
/// window — well clear of the register file (which now ends at `0x80`),
/// with room to spare before it for the register file to grow, the same
/// reasoning `rtgboard::VRAM_BASE`'s doc comment gives for its own
/// aperture placement.
pub const APERTURE_BASE_OFFSET: u32 = 0x0080_0000;

/// Where the card has PCI I/O space: byte `k` of this window is port `k`, with the
/// aperture's rules for widths and byte order. It works if [`features::PORTS`] is set,
/// and reads `0` otherwise, like everything here that is not there. Which ports
/// answer is the backend's to say.
pub const PORT_WINDOW_OFFSET: u32 = 0x0040_0000;

/// All of the I/O space that a PC has.
pub const PORT_WINDOW_BYTES: u32 = 0x1_0000;

/// Register offsets within this board's AUTOCONFIG window. See the
/// module docs for the reasoning behind each register.
pub mod reg {
    /// Protocol version; `1` for this increment. Read-only.
    pub const VERSION: u32 = 0x00;
    /// ECAM-style scratch address: bits `[27:20]` bus, `[19:15]` device,
    /// `[14:12]` function, `[11:0]` offset into that function's 4 KB
    /// config space; bits `[31:28]` reserved (checked only at
    /// [`CFG_OP`] time, module docs' "Hostile input"). Plain read/write
    /// scratch otherwise.
    pub const CFG_ADDR: u32 = 0x04;
    /// Access width in bytes for the next [`CFG_OP`]: `1`, `2`, or `4`
    /// (validated at [`CFG_OP`] time). Byte register, hot at offset+3.
    pub const CFG_WIDTH: u32 = 0x08;
    /// Staged write data (for a config write) / latched read result (for
    /// a config read) — the *decoded value*, not a byte image (module
    /// docs). Read/write.
    pub const CFG_DATA: u32 = 0x0C;
    /// Any write to this byte register's hot byte performs the config
    /// access [`CFG_ADDR`]/[`CFG_WIDTH`] describe: `0` = read (result
    /// latched into [`CFG_DATA`]), `1` = config write (of [`CFG_DATA`]).
    /// Write-only (reads `0`), synchronous like `rtgboard::reg::COMMIT`.
    pub const CFG_OP: u32 = 0x10;
    /// Write-1-to-clear result of the most recent [`CFG_OP`]:
    /// [`super::status::REJECTED`] or [`super::status::COMPLETED`],
    /// mutually exclusive per op. Ungated, like `rtgboard::reg::STATUS`
    /// (module docs).
    pub const CFG_STATUS: u32 = 0x14;
    /// The PCI memory-space address the BAR aperture window currently
    /// maps to, zero-extended to `u64` toward the backend. Plain
    /// scratch: takes effect on the very next aperture access, no commit
    /// step (module docs, "Why the aperture is banked").
    pub const APERTURE_BASE: u32 = 0x18;
    /// Live `INTA`-`INTD` line levels ORed with [`INTX_TEST`]'s own bits
    /// (module docs, "`INTx` routing onto `INT2`"), recomputed on every
    /// read — never stored, never latched. Bits 4-31 always read `0`.
    /// Read-only; writes discarded.
    pub const INTX_STATUS: u32 = 0x1C;
    /// Mask of which [`INTX_STATUS`] bits actually assert `INT2`
    /// (`docs/pci-library.md` §5/§6: `Prm_AddIntServer` unmasks a line
    /// here). Only bits 0-3 are writable; bits 4-31 always read `0` and
    /// discard writes.
    pub const INTX_ENABLE: u32 = 0x20;
    /// Diagnostic line assertion, ORed straight into [`INTX_STATUS`]:
    /// exists so the `INTA`-`INTD`-to-`INT2` routing is provable before
    /// any device has real function logic (module docs) -- stage 3's
    /// virtio-net ISR replaces this as *a* source of asserted bits, not
    /// as the mechanism. Only bits 0-3 are writable; bits 4-31 always
    /// read `0` and discard writes.
    pub const INTX_TEST: u32 = 0x24;
    /// What the host has decided about PCI memory and DMA ([`super::features`]
    /// bits). Read-only. **Reads `0` on every card that predates it** (an
    /// unimplemented register in the gap reads zero), which is exactly the
    /// legacy contract: the guest library owns BAR assignment from its own
    /// fixed region, and bus address == guest physical address. That is why
    /// adding these registers needs no `VERSION` bump and leaves
    /// a library that never reads them untouched.
    pub const FEATURES: u32 = 0x28;
    /// Base of the PCI memory window the guest may use, clipped to 32 bits.
    /// Valid when [`super::features::HOST_WINDOW`] is set. Read-only.
    pub const WINDOW_BASE: u32 = 0x2C;
    /// Length of that window in bytes (clipped so `base + len <= 2^32`).
    /// Read-only.
    pub const WINDOW_LEN: u32 = 0x30;
    /// Number of valid [`DMA_TABLE`] entries. Read-only; `0` unless
    /// [`super::features::DMA_MAP`] is set.
    pub const DMA_COUNT: u32 = 0x34;
    /// First of up to [`super::MAX_DMA_REGIONS`] sixteen-byte entries, each
    /// four big-endian-lane `u32`s: `guest_base`, `len`, `bus_base_hi`,
    /// `bus_base_lo`. A RAM address `a` with `guest_base <= a <
    /// guest_base + len` is at bus address `bus_base + (a - guest_base)`.
    /// Read-only.
    pub const DMA_TABLE: u32 = 0x40;
    /// Bit 0: the aperture is split into slices ([`SLICE_TABLE`]) instead
    /// of banked by [`APERTURE_BASE`]. Other bits read `0` and discard
    /// writes. `0` at reset (module docs, "Aperture slices").
    pub const SLICE_CONTROL: u32 = 0x80;
    /// How many slices there are ([`super::SLICE_COUNT`]). Read-only. The
    /// slice size is the aperture's 8 MB divided by this.
    pub const SLICE_COUNT: u32 = 0x84;
    /// The function a [`MSG_OP`] is about, folded as in [`CFG_ADDR`] with a zero
    /// offset. This register and the rest to [`MSG_TEST`] exist when
    /// [`super::features::MESSAGES`] is set, and read `0` otherwise (module
    /// docs, "Message interrupts").
    pub const MSG_FUNCTION: u32 = 0x90;
    /// How many vectors an allocation wants: the least in bits 31-16, the most
    /// in bits 15-0.
    pub const MSG_COUNT: u32 = 0x94;
    /// The slots an allocation gave, one bit each, or those to open or close.
    pub const MSG_SLOTS: u32 = 0x98;
    /// Hot byte: does a [`super::msg_op`]. Reads `0`.
    pub const MSG_OP: u32 = 0x9C;
    /// How the last [`MSG_OP`] went ([`super::msg_status`]). Read-only.
    pub const MSG_STATUS: u32 = 0xA0;
    /// Slots whose message has come. Write 1 to clear.
    pub const MSG_PENDING: u32 = 0xA4;
    /// Which [`MSG_PENDING`] bits assert `INT2`. The others wait.
    pub const MSG_ENABLE: u32 = 0xA8;
    /// Diagnostic, like [`INTX_TEST`]: a 1 has the effect of a message for that
    /// slot, if a function holds it. Reads `0`.
    pub const MSG_TEST: u32 = 0xAC;
    /// The function a [`CLAIM_OP`] is about, folded like [`MSG_FUNCTION`]. This register and
    /// the next two exist when [`super::features::CLAIMS`] is set.
    pub const CLAIM_FUNCTION: u32 = 0xB0;
    /// Hot byte: does a [`super::claim_op`]. Reads `0`.
    pub const CLAIM_OP: u32 = 0xB4;
    /// How the last [`CLAIM_OP`] is going ([`super::claim_status`]). Read-only.
    pub const CLAIM_STATUS: u32 = 0xB8;
    /// The PCI memory that the next [`DIRECT_OP`] is about, high then low, and its length.
    pub const DIRECT_PCI_HIGH: u32 = 0xC0;
    pub const DIRECT_PCI_LOW: u32 = 0xC4;
    pub const DIRECT_LEN: u32 = 0xC8;
    /// Write-only: one of [`super::direct_op`].
    pub const DIRECT_OP: u32 = 0xCC;
    /// Where the guest has it, or `0` if it was refused. Read-only.
    pub const DIRECT_GUEST: u32 = 0xD0;
    /// [`super::SLICE_COUNT`] eight-byte entries, each two big-endian-lane
    /// `u32`s: the PCI address slice `i` maps to, high then low. Plain
    /// scratch, like [`APERTURE_BASE`].
    pub const SLICE_TABLE: u32 = 0x100;
}

/// [`reg::FEATURES`] bits.
pub mod features {
    /// [`super::reg::WINDOW_BASE`]/[`super::reg::WINDOW_LEN`] describe the
    /// PCI memory window to use for BARs.
    pub const HOST_WINDOW: u32 = 1 << 0;
    /// Every BAR is already assigned inside that window and decoding is
    /// enabled: keep the addresses, do not reassign.
    pub const BARS_PREASSIGNED: u32 = 1 << 1;
    /// Bus addresses differ from guest physical addresses; translate RAM
    /// through [`super::reg::DMA_TABLE`] before giving it to a device.
    pub const DMA_MAP: u32 = 1 << 2;
    /// The aperture can be split into [`super::SLICE_COUNT`] independently
    /// based slices ([`super::reg::SLICE_CONTROL`]; module docs, "Aperture
    /// slices"). A property of this card, set on every backend.
    pub const SLICES: u32 = 1 << 3;
    /// The host takes message interrupts: the `MSG_*` registers work.
    pub const MESSAGES: u32 = 1 << 4;
    /// The guest's functions have I/O ports, at [`super::PORT_WINDOW_OFFSET`].
    pub const PORTS: u32 = 1 << 5;
    /// The host draws on one of the guest's functions until a driver claims it: the
    /// `CLAIM_*` registers work, and a driver is to have its function claimed first.
    pub const CLAIMS: u32 = 1 << 6;
    /// PCI memory can be had outside the board ([`super::reg::DIRECT_OP`]).
    pub const DIRECT: u32 = 1 << 7;
}

/// [`reg::DIRECT_OP`] values.
pub mod direct_op {
    /// Map a range ([`crate::pcidirect`]).
    pub const MAP: u8 = 1;
    /// Forget all ranges.
    pub const CLEAR: u8 = 2;
}

/// [`reg::CLAIM_OP`] values.
pub mod claim_op {
    /// A driver wants the function.
    pub const TAKE: u8 = 1;
    /// It is done with it.
    pub const RELEASE: u8 = 2;
}

/// [`reg::CLAIM_STATUS`] values. `0`: nothing was asked.
pub mod claim_status {
    /// The host has still to let go of the function, or to have it back. Read again.
    pub const WAITING: u8 = 1;
    pub const DONE: u8 = 2;
    /// The host keeps the function, or there is no such operation.
    pub const REFUSED: u8 = 3;
}

/// [`reg::MSG_OP`] values.
pub mod msg_op {
    /// Give the function MSI-X vectors, or MSI ones.
    pub const ALLOCATE_MSIX: u8 = 1;
    pub const ALLOCATE_MSI: u8 = 2;
    /// Let the function send for the slots in [`super::reg::MSG_SLOTS`].
    pub const OPEN: u8 = 3;
    /// Stop it from sending for them, where it can be told to.
    pub const CLOSE: u8 = 4;
    /// Turn the function's messages off and take its slots back.
    pub const RELEASE: u8 = 5;
    /// The same for every function.
    pub const RELEASE_ALL: u8 = 6;
}

/// [`reg::MSG_STATUS`] values besides those of [`crate::msi::Error`]. `0` is
/// neither: nothing was asked, or there is nobody to ask.
pub mod msg_status {
    pub const OK: u8 = 1;
}

/// Number of aperture slices ([`reg::SLICE_TABLE`]). Many small ones, as most cards need
/// one for a few KB of registers, and behind bridges they lie far apart.
pub const SLICE_COUNT: usize = 128;

/// Bytes each aperture slice covers: the 8 MB aperture split
/// [`SLICE_COUNT`] ways.
pub const SLICE_BYTES: u32 = (WINDOW_BYTES - APERTURE_BASE_OFFSET) / SLICE_COUNT as u32;

/// RAM regions the [`reg::DMA_TABLE`] can describe (chip RAM and fast RAM
/// today, with room for the machine to grow).
pub const MAX_DMA_REGIONS: usize = 4;

/// One guest RAM region as `MachineBus` knows it: where the guest sees it
/// and where the host actually keeps its backing store. The bridge hands
/// `host_addr` to the backend, which alone knows whether a device reaches
/// that memory at the same address (a real bus) or somewhere else.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RamRegion {
    pub guest_base: u32,
    pub len: u32,
    pub host_addr: u64,
}

/// [`reg::CFG_STATUS`] bit values.
pub mod status {
    /// The most recent [`reg::CFG_OP`] was refused before ever reaching
    /// the backend; [`reg::CFG_DATA`] is unchanged from whatever it was
    /// staged to before the write (module docs, "Hostile input").
    pub const REJECTED: u8 = 1 << 0;
    /// The most recent [`reg::CFG_OP`] reached the backend and it
    /// answered — including "answered all-ones because no device is
    /// there" (module docs: absent-device is not a rejection).
    pub const COMPLETED: u8 = 1 << 1;
}

/// `pcibridge`'s register file and BAR aperture, driving a caller-owned
/// [`PciBackend`]. See the module docs for the protocol this implements.
pub struct PciBridge<'a> {
    backend: &'a mut dyn PciBackend,
    personality: Personality,
    /// See [`Self::set_boot_modules`].
    boot_modules: &'a [u8],

    cfg_addr: u32,
    cfg_width: u8,
    cfg_data: u32,
    cfg_status: u8,
    aperture_base: u32,
    /// [`reg::INTX_ENABLE`]'s low nibble; bits 4-7 are always `0` (module
    /// docs, "`INTx` routing onto `INT2`") -- stored as a byte like
    /// [`Self::cfg_width`]/[`Self::cfg_status`] since only 4 bits are
    /// ever live, the same "hot byte, nibble-masked" idiom applied to a
    /// register the protocol still describes as a full `u32`.
    intx_enable: u8,
    /// [`reg::INTX_TEST`]'s low nibble, same storage shape as
    /// [`Self::intx_enable`].
    intx_test: u8,
    ram_regions: [RamRegion; MAX_DMA_REGIONS],
    ram_region_count: usize,
    /// [`reg::SLICE_CONTROL`] bit 0.
    slices_on: bool,
    /// [`reg::SLICE_TABLE`]: each slice's PCI base address.
    slice_base: [u64; SLICE_COUNT],
    messages: Messages,
    msg_function: u32,
    msg_count: u32,
    msg_slots: u32,
    msg_status: u8,
    /// [`reg::MSG_PENDING`]: only ever bits of slots that a function holds.
    msg_pending: u32,
    msg_enable: u32,
    /// Messages that came from functions, for `--inspect`.
    messages_seen: u32,
    /// The function that the host draws on, if the guest may have it.
    display: Option<Bdf>,
    /// Whether the guest wants it, and whether it has it.
    display_wanted: bool,
    display_given: bool,
    claim_function: u32,
    claim_status: u8,
    direct: DirectMap,
    /// Whether the address space above [`pcidirect::BASE`] is free for it.
    direct_offered: bool,
    direct_pci: u64,
    direct_len: u32,
    direct_guest: u32,
}

impl<'a> PciBridge<'a> {
    /// Build a bridge over a caller-owned backend (borrowed, like every
    /// other card's backing store on this bus — this crate has no
    /// allocator).
    pub fn new(backend: &'a mut dyn PciBackend) -> Self {
        Self::with_personality(backend, Personality::Prometheus)
    }

    /// [`Self::new`], presenting the given [`Personality`].
    pub fn with_personality(backend: &'a mut dyn PciBackend, personality: Personality) -> Self {
        Self {
            backend,
            personality,
            boot_modules: &[],
            cfg_addr: 0,
            cfg_width: 0,
            cfg_data: 0,
            cfg_status: 0,
            aperture_base: 0,
            intx_enable: 0,
            intx_test: 0,
            ram_regions: [RamRegion::default(); MAX_DMA_REGIONS],
            ram_region_count: 0,
            slices_on: false,
            slice_base: [0; SLICE_COUNT],
            messages: Messages::default(),
            msg_function: 0,
            msg_count: 0,
            msg_slots: 0,
            msg_status: 0,
            msg_pending: 0,
            msg_enable: 0,
            messages_seen: 0,
            display: None,
            display_wanted: false,
            display_given: false,
            claim_function: 0,
            claim_status: 0,
            direct: DirectMap::default(),
            direct_offered: false,
            direct_pci: 0,
            direct_len: 0,
            direct_guest: 0,
        }
    }

    /// `MachineBus` says whether the guest's address space above [`pcidirect::BASE`] is free.
    pub fn offer_direct(&mut self, free: bool) {
        self.direct_offered = free;
        if !free {
            self.direct = DirectMap::default();
        }
    }

    fn direct_op(&mut self, op: u8) {
        self.direct_guest = 0;
        match op {
            direct_op::MAP if self.direct_offered => {
                let guest = self.direct.map(self.direct_pci, self.direct_len);
                self.direct_guest = guest.unwrap_or(0);
            }
            direct_op::CLEAR => self.direct = DirectMap::default(),
            _ => {}
        }
    }

    /// Whether the guest has PCI memory at `address`, outside the board. Such an address goes to
    /// [`Self::read`] and the others as it is, in place of an offset.
    pub fn is_direct(&self, address: u32) -> bool {
        address >= pcidirect::BASE && self.direct.covers(address)
    }

    /// Let the guest claim the function that the host draws on
    /// (`docs/pcibridge-protocol.md` §8b). The host's loop then has to ask
    /// [`Self::display_request`] and act on it.
    pub fn share_display(&mut self, function: Bdf) {
        self.display = Some(function);
        self.backend.shield(self.display);
    }

    /// What the host has yet to do: `Some(true)` is to stop drawing and let go of the display,
    /// `Some(false)` to have it back. [`Self::answer_display`] when it is done.
    pub fn display_request(&self) -> Option<bool> {
        (self.display_wanted != self.display_given).then_some(self.display_wanted)
    }

    /// The host has done what [`Self::display_request`] asked, or with `false` it cannot, and
    /// the display stays with who has it.
    pub fn answer_display(&mut self, done: bool) {
        if done {
            self.display_given = self.display_wanted;
            self.claim_status = claim_status::DONE;
            self.backend
                .shield(self.display.filter(|_| !self.display_given));
        } else {
            self.display_wanted = self.display_given;
            self.claim_status = claim_status::REFUSED;
        }
    }

    fn claim_op(&mut self, op: u8) {
        let wanted = match op {
            claim_op::TAKE => true,
            claim_op::RELEASE => false,
            _ => {
                self.claim_status = claim_status::REFUSED;
                return;
            }
        };
        // The host does nothing with any other function.
        let mut waiting = false;
        if self.display == Some(Self::bdf(self.claim_function)) {
            self.display_wanted = wanted;
            waiting = wanted != self.display_given;
            // The driver may have left its messages on, and the host's own use of the function
            // shuts out what would turn them off.
            if waiting && !wanted {
                if let Ok(slots) =
                    (self.messages).release(self.backend, Self::bdf(self.claim_function))
                {
                    self.forget_messages(slots);
                }
            }
        }
        self.claim_status = if waiting {
            claim_status::WAITING
        } else {
            claim_status::DONE
        };
    }

    /// Show a store of drivers ([`bootmod::build`]), which the board's ROM starts
    /// before DOS. A personality without the ROM shows none.
    pub fn set_boot_modules(&mut self, store: &'a [u8]) {
        assert!(store.len() <= bootmod::BYTES as usize);
        self.boot_modules = store;
    }

    /// The reset line, which goes on to the PCI bus.
    pub fn reset(&mut self) {
        // While the functions still answer. One that refuses is silenced by the bus.
        let _ = self.messages.release_all(self.backend);
        // A display the guest has is the host's again, once the host sees to it. One the host
        // still draws on goes on running.
        self.display_wanted = false;
        self.claim_function = 0;
        self.claim_status = 0;
        self.backend.reset();
        // A message that was on its way is nobody's now.
        self.backend.take_messages();
        self.cfg_addr = 0;
        self.cfg_width = 0;
        self.cfg_data = 0;
        self.cfg_status = 0;
        self.aperture_base = 0;
        self.intx_enable = 0;
        self.intx_test = 0;
        self.slices_on = false;
        self.slice_base = [0; SLICE_COUNT];
        self.messages = Messages::default();
        self.msg_function = 0;
        self.msg_count = 0;
        self.msg_slots = 0;
        self.msg_status = 0;
        self.msg_pending = 0;
        self.msg_enable = 0;
        self.direct = DirectMap::default();
        self.direct_pci = 0;
        self.direct_len = 0;
        self.direct_guest = 0;
    }

    /// The `BoardSpec` this card registers on the AUTOCONFIG chain: one
    /// Zorro III board, no `DiagArea` (`ERTF_DIAGVALID` unset) — this
    /// increment carries no boot ROM and no driver (module docs, "No
    /// `DiagArea`, host side only, this increment").
    pub fn board_spec() -> BoardSpec {
        Self::board_spec_for(Personality::Prometheus)
    }

    /// [`Self::board_spec`] for a given [`Personality`]: only
    /// `er_Product` differs.
    pub fn board_spec_for(personality: Personality) -> BoardSpec {
        let rom = personality.has_rom();
        BoardSpec {
            // extended-table code 0 == 16 MB; ERTF_DIAGVALID iff the
            // personality carries the board ROM
            board_type: if rom {
                ERT_ZORROIII | ERTF_DIAGVALID
            } else {
                ERT_ZORROIII
            },
            product: personality.product(),
            flags: ERFF_ZORRO_III | ERFF_EXTENDED,
            manufacturer: MANUFACTURER,
            serial: 0,
            init_diag_vec: if rom { ROM_BASE as u16 } else { 0 },
            size_bytes: WINDOW_BYTES,
        }
    }

    /// Tell the bridge which RAM it fronts (`MachineBus` calls this whenever
    /// a placement changes). Extra regions beyond [`MAX_DMA_REGIONS`] are
    /// dropped; empty ones are skipped.
    pub fn set_ram_regions(&mut self, regions: &[RamRegion]) {
        self.ram_region_count = 0;
        for r in regions.iter().filter(|r| r.len != 0) {
            if self.ram_region_count < MAX_DMA_REGIONS {
                self.ram_regions[self.ram_region_count] = *r;
                self.ram_region_count += 1;
            }
        }
    }

    /// Whether the guest has the PC's PS/2 controller, by way of the port window.
    pub fn has_i8042(&self) -> bool {
        self.backend.has_i8042()
    }

    /// What this bridge publishes, as `devicetree.resource`'s `/pci` node
    /// states it (`docs/devicetree-resource.md` section 4): derived from the
    /// very same queries the registers answer from, so the tree and the
    /// registers cannot disagree.
    pub fn device_tree_desc(&mut self) -> crate::fdt::PciDesc {
        let layout = self.backend.host_layout();
        let mut d = crate::fdt::PciDesc {
            window: layout.and_then(Self::window32),
            bars_preassigned: layout.is_some_and(|l| l.bars_preassigned)
                && layout.and_then(Self::window32).is_some(),
            ..Default::default()
        };
        while d.dma_count < MAX_DMA_REGIONS {
            let Some((guest, len, bus)) = self.mapped_region(d.dma_count) else {
                break;
            };
            d.dma[d.dma_count] = (guest, len, bus);
            d.dma_count += 1;
        }
        d
    }

    /// The host's PCI memory window, clipped to what a 32-bit BAR can
    /// name: `(base, len)` with `base + len <= 2^32`, or `None` if the
    /// backend reports none (or only space above 4 GiB).
    fn window32(layout: HostLayout) -> Option<(u32, u32)> {
        let base = u32::try_from(layout.window_base).ok()?;
        let room = (u32::MAX as u64 + 1) - base as u64;
        // A window covering all of 32-bit space from 0 would need a length
        // of 2^32, which a u32 register cannot hold: give up the last byte.
        let len = layout.window_len.min(room).min(u32::MAX as u64);
        (len != 0).then_some((base, len as u32))
    }

    /// [`reg::FEATURES`], recomputed on every read from the backend.
    fn features_word(&mut self) -> u32 {
        let mut word = 0;
        // One query, both bits derived from it: two calls could disagree.
        if let Some(layout) = self.backend.host_layout() {
            if Self::window32(layout).is_some() {
                word |= features::HOST_WINDOW;
                if layout.bars_preassigned {
                    word |= features::BARS_PREASSIGNED;
                }
            }
        }
        if self.backend.dma_mapped() {
            word |= features::DMA_MAP;
        }
        if Messages::target(self.backend).is_some() {
            word |= features::MESSAGES;
        }
        if self.backend.has_ports() {
            word |= features::PORTS;
        }
        if self.display.is_some() {
            word |= features::CLAIMS;
        }
        if self.direct_offered {
            word |= features::DIRECT;
        }
        word | features::SLICES
    }

    /// The `index`-th RAM region the backend can map, with its bus base:
    /// `(guest_base, len, bus_base)`. The table is *compacted*: a region the
    /// backend cannot map is skipped, not left as a zero hole, so all
    /// `DMA_COUNT` entries are valid.
    fn mapped_region(&mut self, index: usize) -> Option<(u32, u32, u64)> {
        if !self.backend.dma_mapped() {
            return None;
        }
        let mut seen = 0;
        for i in 0..self.ram_region_count {
            let r = self.ram_regions[i];
            if let Some(bus) = self.backend.dma_bus_base(r.guest_base, r.len, r.host_addr) {
                if seen == index {
                    return Some((r.guest_base, r.len, bus));
                }
                seen += 1;
            }
        }
        None
    }

    /// How many regions [`Self::mapped_region`] yields.
    fn mapped_region_count(&mut self) -> u32 {
        let mut n = 0;
        while self.mapped_region(n as usize).is_some() {
            n += 1;
        }
        n
    }

    /// One `u32` field of a [`reg::DMA_TABLE`] entry (`field` 0..4:
    /// guest base, length, bus base high, bus base low). Zero past the end.
    fn dma_field(&mut self, index: usize, field: usize) -> u32 {
        let Some((guest, len, bus)) = self.mapped_region(index) else {
            return 0;
        };
        match field {
            0 => guest,
            1 => len,
            2 => (bus >> 32) as u32,
            _ => bus as u32,
        }
    }

    /// The personality this card was built with.
    pub fn personality(&self) -> Personality {
        self.personality
    }

    /// Validate and perform the config access [`reg::CFG_ADDR`]/
    /// [`reg::CFG_WIDTH`]/[`reg::CFG_OP`] currently describe. See the
    /// module docs' "Hostile input" for the exact check order; every
    /// check below is independent and the first failure wins,
    /// structurally never touching [`Self::cfg_data`] before all of them
    /// pass.
    fn cfg_op(&mut self, op: u8) {
        // Check 1: op must be 0 (read) or 1 (write).
        if op > 1 {
            self.cfg_status = status::REJECTED;
            return;
        }
        // Check 2: CFG_ADDR bits [31:28] reserved, must be zero.
        if self.cfg_addr & 0xF000_0000 != 0 {
            self.cfg_status = status::REJECTED;
            return;
        }
        // Check 3: CFG_WIDTH must decode to a real access width.
        let Some(width) = AccessWidth::from_bytes(self.cfg_width) else {
            self.cfg_status = status::REJECTED;
            return;
        };
        // Check 4: the 12-bit offset must be width-aligned. This also
        // guarantees offset + width <= 4096 (module docs): the largest
        // aligned offset for width 4 is 0xFFC, and 0xFFC + 4 == 0x1000.
        let offset = (self.cfg_addr & 0x0000_0FFF) as u16;
        if offset as u32 & (width.bytes() - 1) != 0 {
            self.cfg_status = status::REJECTED;
            return;
        }

        let bdf = Self::bdf(self.cfg_addr);

        if op == 0 {
            // Config read: an absent device answers all-ones (real
            // master-abort semantics) and this still COMPLETES (module
            // docs) -- never REJECTED.
            self.cfg_data = self.backend.config_read(bdf, offset, width);
        } else if !self
            .messages
            .refuses_config(self.backend, bdf, offset, width)
        {
            self.backend.config_write(bdf, offset, width, self.cfg_data);
        }
        self.cfg_status = status::COMPLETED;
    }

    /// The PCI memory-space address aperture offset `k` reaches, or `None`
    /// if it reaches nothing. Banked (slices off): `aperture_base + k`,
    /// infallible `u64` addition of two zero-extended `u32`s (module docs,
    /// "The BAR aperture"). Sliced: the base of slice `k / SLICE_BYTES`
    /// plus the offset within it, `None` if that passes `u64::MAX` (module
    /// docs, "Aperture slices").
    fn aperture_addr(&self, k: u32) -> Option<u64> {
        if !self.slices_on {
            return Some(self.aperture_base as u64 + k as u64);
        }
        let base = *self.slice_base.get((k / SLICE_BYTES) as usize)?;
        base.checked_add((k % SLICE_BYTES) as u64)
    }

    /// Read a byte of the BAR aperture at window offset
    /// [`APERTURE_BASE_OFFSET`]`+ k` ([`Self::aperture_addr`]).
    fn read_aperture(&mut self, k: u32) -> u8 {
        match self.aperture_addr(k) {
            Some(addr) => self.backend.mem_read(addr, AccessWidth::W8) as u8,
            None => 0xFF,
        }
    }

    /// Write a byte of the BAR aperture, same addressing as
    /// [`Self::read_aperture`].
    fn write_aperture(&mut self, k: u32, value: u8) {
        if let Some(addr) = self.aperture_addr(k) {
            if !self.messages.refuses_mem(addr, AccessWidth::W8) {
                self.backend.mem_write(addr, AccessWidth::W8, value as u32);
            }
        }
    }

    /// The port that window offset `offset` is, if it is one.
    fn port_at(&self, offset: u32) -> Option<u16> {
        let port = offset.checked_sub(PORT_WINDOW_OFFSET)?;
        let port = u16::try_from(port).ok()?;
        (self.backend.has_ports() || self.backend.has_i8042()).then_some(port)
    }

    /// Whether an aligned access at window offset `offset` is to reach PCI as one of
    /// its own width: in the BAR aperture and in the ports, not in the registers.
    pub fn takes_sized(&self, offset: u32) -> bool {
        offset >= APERTURE_BASE_OFFSET || self.port_at(offset).is_some()
    }

    /// One aligned access of `width`, where [`Self::takes_sized`] says so.
    pub fn read_sized(&mut self, offset: u32, width: AccessWidth) -> u32 {
        if offset >= pcidirect::BASE {
            let addr = self.direct.pci(offset);
            return self.read_pci(addr, width);
        }
        match self.port_at(offset) {
            Some(port) => swap_lanes(self.backend.port_read(port, width), width),
            None => self.read_aperture_sized(offset - APERTURE_BASE_OFFSET, width),
        }
    }

    /// As [`Self::read_sized`].
    pub fn write_sized(&mut self, offset: u32, width: AccessWidth, value: u32) {
        if offset >= pcidirect::BASE {
            let addr = self.direct.pci(offset);
            return self.write_pci(addr, width, value);
        }
        match self.port_at(offset) {
            Some(port) => self
                .backend
                .port_write(port, width, swap_lanes(value, width)),
            None => self.write_aperture_sized(offset - APERTURE_BASE_OFFSET, width, value),
        }
    }

    /// Perform ONE backend access of `width` into the BAR aperture at
    /// window offset [`APERTURE_BASE_OFFSET`]`+ k`, address-invariant at
    /// every width (module docs, "The BAR aperture, and sized accesses").
    /// `MachineBus`'s own `read_word`/`read_long` call this only for a
    /// naturally-aligned access lying entirely within the aperture; every
    /// other case keeps decomposing into [`Self::read_aperture`] byte
    /// calls unchanged.
    pub fn read_aperture_sized(&mut self, k: u32, width: AccessWidth) -> u32 {
        // An aligned access of at most 4 bytes never straddles two slices
        // (module docs, "Aperture slices"), so one address serves it all.
        let addr = self.aperture_addr(k);
        self.read_pci(addr, width)
    }

    /// One access of `width` to PCI memory, in the guest's byte order.
    fn read_pci(&mut self, addr: Option<u64>, width: AccessWidth) -> u32 {
        match addr {
            Some(addr) => swap_lanes(self.backend.mem_read(addr, width), width),
            None => all_ones(width),
        }
    }

    /// Write ONE backend access of `width` into the BAR aperture, same
    /// addressing and swap as [`Self::read_aperture_sized`] (symmetric:
    /// swap first, then hand the backend its little-endian value).
    pub fn write_aperture_sized(&mut self, k: u32, width: AccessWidth, value: u32) {
        let addr = self.aperture_addr(k);
        self.write_pci(addr, width, value);
    }

    fn write_pci(&mut self, addr: Option<u64>, width: AccessWidth, value: u32) {
        if let Some(addr) = addr {
            if !self.messages.refuses_mem(addr, width) {
                self.backend
                    .mem_write(addr, width, swap_lanes(value, width));
            }
        }
    }

    /// One `u32` half of a [`reg::SLICE_TABLE`] entry, as the register
    /// presents it: `rel` is the byte offset into the table.
    fn slice_half(&self, rel: u32) -> u32 {
        let base = self.slice_base[(rel / 8) as usize];
        if rel % 8 < 4 {
            (base >> 32) as u32
        } else {
            base as u32
        }
    }

    /// [`reg::INTX_STATUS`]'s live value: the backend's own asserted
    /// lines ORed with [`Self::intx_test`]'s diagnostic bits, masked to
    /// the four bits this register actually has (module docs, "`INTx`
    /// routing onto `INT2`"). Recomputed every call -- there is no stored
    /// status to go stale.
    fn intx_status(&mut self) -> u8 {
        ((self.backend.intx_levels() | self.intx_test as u32) & 0x0F) as u8
    }

    /// Do what a write to [`reg::MSG_OP`] asks, and set [`reg::MSG_STATUS`].
    fn msg_op(&mut self, op: u8) {
        self.msg_status = match self.try_msg_op(op) {
            Ok(()) => msg_status::OK,
            Err(error) => error as u8,
        };
    }

    fn try_msg_op(&mut self, op: u8) -> Result<(), Error> {
        if Messages::target(self.backend).is_none() {
            return Err(Error::NotSupported);
        }
        if op == msg_op::RELEASE_ALL {
            let result = self.messages.release_all(self.backend);
            self.forget_messages(!self.messages.held());
            return result;
        }
        // The same reserved bits as in CFG_ADDR, and there is no offset here.
        if self.msg_function & 0xF000_0FFF != 0 {
            return Err(Error::Invalid);
        }
        let bdf = Self::bdf(self.msg_function);
        let kind = match op {
            msg_op::ALLOCATE_MSIX => Kind::MsiX,
            msg_op::ALLOCATE_MSI => Kind::Msi,
            msg_op::OPEN => return self.messages.open(self.backend, bdf, self.msg_slots),
            msg_op::CLOSE => return self.messages.close(self.backend, bdf, self.msg_slots),
            msg_op::RELEASE => {
                let slots = self.messages.release(self.backend, bdf)?;
                self.forget_messages(slots);
                return Ok(());
            }
            _ => return Err(Error::Invalid),
        };
        let (min, max) = (self.msg_count >> 16, self.msg_count & 0xFFFF);
        self.msg_slots = 0;
        // Late messages of a slot's last holder are not the new one's.
        self.collect_messages();
        let slots = self.messages.allocate(self.backend, bdf, kind, min, max)?;
        self.forget_messages(slots);
        self.msg_slots = slots;
        Ok(())
    }

    fn forget_messages(&mut self, slots: u32) {
        self.msg_pending &= !slots;
        self.msg_enable &= !slots;
    }

    /// Latch what has come. A message for a slot that nobody holds is dropped.
    fn collect_messages(&mut self) {
        let new = self.backend.take_messages() & self.messages.held();
        self.messages_seen = self.messages_seen.wrapping_add(new.count_ones());
        self.msg_pending |= new;
    }

    /// Whether a message asserts `INT2`. Unlike [`Self::irq_pending`] it asks
    /// no device.
    pub fn message_irq_pending(&self) -> bool {
        self.msg_pending & self.msg_enable != 0
    }

    /// Messages that functions have sent, not counting [`reg::MSG_TEST`]'s.
    pub fn messages_seen(&self) -> u32 {
        self.messages_seen
    }

    /// [`PciBackend::line_interrupts`].
    pub fn line_interrupts(&self) -> u32 {
        self.backend.line_interrupts()
    }

    /// Guest writes dropped as they would change how a function sends its
    /// messages ([`crate::msi`]).
    pub fn refused_message_writes(&self) -> u32 {
        self.messages.refused()
    }

    /// The function a folded address names.
    fn bdf(addr: u32) -> Bdf {
        Bdf {
            bus: ((addr >> 20) & 0xFF) as u8,
            device: ((addr >> 15) & 0x1F) as u8,
            function: ((addr >> 12) & 0x7) as u8,
        }
    }

    /// Whether this card is currently holding `INT2` asserted:
    /// `(INTX_STATUS & INTX_ENABLE) != 0`, level-triggered (module docs),
    /// or a message that waits and is enabled
    /// -- `MachineBus` polls this after every register write that could
    /// change the answer, and once per raster line besides (backend state
    /// can change with no register write at all).
    pub fn irq_pending(&mut self) -> bool {
        self.collect_messages();
        // The PS/2 controller has its own switch, in its configuration byte.
        self.message_irq_pending()
            || (self.intx_status() & self.intx_enable) != 0
            || self.backend.i8042_interrupt()
    }

    /// Advance whatever engine the backend holds by one step -- ADR 0005
    /// stage 3's virtio-net ring processing, forwarded straight through
    /// (module docs on [`PciBackend::tick`]). `pcibridge` itself has no
    /// engine of its own (config cycles stay synchronous, module docs),
    /// so this is pure delegation; [`crate::MachineBus::tick`] drives it
    /// once per raster line crossed, the same grain as MIRAGE's and
    /// `hostblk`'s engines (`docs/bus-fast-path-plan.md` step 4.1).
    pub fn tick(&mut self, mem: &mut dyn crate::GuestMemory) {
        self.backend.tick(mem);
    }

    /// Host-side cross-check of a guest-assigned BAR (or any other config
    /// register): reads straight through the backend, bypassing every
    /// guest-visible register ([`reg::CFG_ADDR`]/[`reg::CFG_WIDTH`]/
    /// [`reg::CFG_OP`]/[`reg::CFG_DATA`]) entirely. **Never a path a
    /// guest driver can reach** -- this exists solely for `--inspect` to
    /// print what a device itself latched, so it can be compared against
    /// whatever the guest's own `pci.library`/`pciprobe` reported through
    /// the ordinary config-cycle registers (`docs/pci-library.md` §6,
    /// "BAR consistency is checked from both sides").
    pub fn config_read_for_inspection(
        &mut self,
        bus: u8,
        device: u8,
        function: u8,
        offset: u16,
        width: AccessWidth,
    ) -> u32 {
        self.backend.config_read(
            Bdf {
                bus,
                device,
                function,
            },
            offset,
            width,
        )
    }

    /// Read a byte of the register file, offset from this board's
    /// configured AUTOCONFIG base, or of the BAR aperture above
    /// [`APERTURE_BASE_OFFSET`]. `&mut self`: an aperture read reaches
    /// the backend, which may have its own state (`TestMemDevice`'s
    /// recorded last write, a real device's side effects). See [`reg`]
    /// for the register layout; anything unnamed reads `0` — `rtgboard.
    /// rs`'s posture, not the wider bus's open-bus `0xFF`.
    pub fn read(&mut self, offset: u32) -> u8 {
        match offset {
            o if in_slot(o, reg::VERSION) => byte_of(PROTOCOL_VERSION, o - reg::VERSION),
            o if in_slot(o, reg::CFG_ADDR) => byte_of(self.cfg_addr, o - reg::CFG_ADDR),
            o if in_slot(o, reg::CFG_WIDTH) => low_byte(o, reg::CFG_WIDTH, self.cfg_width),
            o if in_slot(o, reg::CFG_DATA) => byte_of(self.cfg_data, o - reg::CFG_DATA),
            o if in_slot(o, reg::CFG_OP) => 0, // write-only
            o if in_slot(o, reg::CFG_STATUS) => low_byte(o, reg::CFG_STATUS, self.cfg_status),
            o if in_slot(o, reg::APERTURE_BASE) => {
                byte_of(self.aperture_base, o - reg::APERTURE_BASE)
            }
            o if in_slot(o, reg::INTX_STATUS) => low_byte(o, reg::INTX_STATUS, self.intx_status()),
            o if in_slot(o, reg::INTX_ENABLE) => low_byte(o, reg::INTX_ENABLE, self.intx_enable),
            o if in_slot(o, reg::INTX_TEST) => low_byte(o, reg::INTX_TEST, self.intx_test),
            o if in_slot(o, reg::FEATURES) => byte_of(self.features_word(), o - reg::FEATURES),
            o if in_slot(o, reg::WINDOW_BASE) => {
                let v = self
                    .backend
                    .host_layout()
                    .and_then(Self::window32)
                    .map_or(0, |w| w.0);
                byte_of(v, o - reg::WINDOW_BASE)
            }
            o if in_slot(o, reg::WINDOW_LEN) => {
                let v = self
                    .backend
                    .host_layout()
                    .and_then(Self::window32)
                    .map_or(0, |w| w.1);
                byte_of(v, o - reg::WINDOW_LEN)
            }
            o if in_slot(o, reg::DMA_COUNT) => {
                let v = self.mapped_region_count();
                byte_of(v, o - reg::DMA_COUNT)
            }
            o if (reg::DMA_TABLE..reg::DMA_TABLE + 16 * MAX_DMA_REGIONS as u32).contains(&o) => {
                let rel = o - reg::DMA_TABLE;
                let v = self.dma_field((rel / 16) as usize, ((rel % 16) / 4) as usize);
                byte_of(v, rel % 4)
            }
            o if in_slot(o, reg::SLICE_CONTROL) => {
                low_byte(o, reg::SLICE_CONTROL, self.slices_on as u8)
            }
            o if in_slot(o, reg::SLICE_COUNT) => byte_of(SLICE_COUNT as u32, o - reg::SLICE_COUNT),
            o if in_slot(o, reg::MSG_FUNCTION) => byte_of(self.msg_function, o - reg::MSG_FUNCTION),
            o if in_slot(o, reg::MSG_COUNT) => byte_of(self.msg_count, o - reg::MSG_COUNT),
            o if in_slot(o, reg::MSG_SLOTS) => byte_of(self.msg_slots, o - reg::MSG_SLOTS),
            o if in_slot(o, reg::MSG_STATUS) => low_byte(o, reg::MSG_STATUS, self.msg_status),
            o if in_slot(o, reg::MSG_PENDING) => {
                // Once per long, so that its lanes agree.
                if o == reg::MSG_PENDING {
                    self.collect_messages();
                }
                byte_of(self.msg_pending, o - reg::MSG_PENDING)
            }
            o if in_slot(o, reg::MSG_ENABLE) => byte_of(self.msg_enable, o - reg::MSG_ENABLE),
            o if in_slot(o, reg::CLAIM_FUNCTION) => {
                byte_of(self.claim_function, o - reg::CLAIM_FUNCTION)
            }
            o if in_slot(o, reg::CLAIM_STATUS) => low_byte(o, reg::CLAIM_STATUS, self.claim_status),
            o if o >= pcidirect::BASE => self.read_sized(o, AccessWidth::W8) as u8,
            o if in_slot(o, reg::DIRECT_PCI_HIGH) => {
                byte_of((self.direct_pci >> 32) as u32, o - reg::DIRECT_PCI_HIGH)
            }
            o if in_slot(o, reg::DIRECT_PCI_LOW) => {
                byte_of(self.direct_pci as u32, o - reg::DIRECT_PCI_LOW)
            }
            o if in_slot(o, reg::DIRECT_LEN) => byte_of(self.direct_len, o - reg::DIRECT_LEN),
            o if in_slot(o, reg::DIRECT_GUEST) => byte_of(self.direct_guest, o - reg::DIRECT_GUEST),
            o if (reg::SLICE_TABLE..reg::SLICE_TABLE + 8 * SLICE_COUNT as u32).contains(&o) => {
                let rel = o - reg::SLICE_TABLE;
                byte_of(self.slice_half(rel), rel % 4)
            }
            o if self.personality.has_rom()
                && (ROM_BASE..ROM_BASE + DIAG_ROM.len() as u32).contains(&o) =>
            {
                DIAG_ROM[(o - ROM_BASE) as usize]
            }
            o if self.personality.has_rom()
                && (bootmod::BASE..bootmod::BASE + bootmod::BYTES).contains(&o) =>
            {
                let at = (o - bootmod::BASE) as usize;
                self.boot_modules.get(at).copied().unwrap_or(0)
            }
            o if (APERTURE_BASE_OFFSET..WINDOW_BYTES).contains(&o) => {
                self.read_aperture(o - APERTURE_BASE_OFFSET)
            }
            o => match self.port_at(o) {
                Some(port) => self.backend.port_read(port, AccessWidth::W8) as u8,
                None => 0,
            },
        }
    }

    /// Write a byte of the register file, or of the BAR aperture above
    /// [`APERTURE_BASE_OFFSET`]. See [`Self::read`] for the offset
    /// layout.
    pub fn write(&mut self, offset: u32, value: u8) {
        match offset {
            o if in_slot(o, reg::VERSION) => {} // read-only
            o if in_slot(o, reg::CFG_ADDR) => {
                set_byte_of(&mut self.cfg_addr, o - reg::CFG_ADDR, value)
            }
            o if in_slot(o, reg::CFG_WIDTH) && o - reg::CFG_WIDTH == 3 => {
                self.cfg_width = value;
            }
            o if in_slot(o, reg::CFG_WIDTH) => {}
            o if in_slot(o, reg::CFG_DATA) => {
                set_byte_of(&mut self.cfg_data, o - reg::CFG_DATA, value)
            }
            o if in_slot(o, reg::CFG_OP) && o - reg::CFG_OP == 3 => self.cfg_op(value),
            o if in_slot(o, reg::CFG_OP) => {}
            o if in_slot(o, reg::CFG_STATUS) && o - reg::CFG_STATUS == 3 => {
                // Write-1-to-clear, ungated (module docs: no queue behind
                // this to strand, unlike `input::reg::INT_STATUS`).
                self.cfg_status &= !value;
            }
            o if in_slot(o, reg::CFG_STATUS) => {}
            o if in_slot(o, reg::APERTURE_BASE) => {
                set_byte_of(&mut self.aperture_base, o - reg::APERTURE_BASE, value)
            }
            o if in_slot(o, reg::INTX_STATUS) => {} // read-only, discarded
            o if in_slot(o, reg::INTX_ENABLE) && o - reg::INTX_ENABLE == 3 => {
                // Only bits 0-3 are writable (module docs); the other
                // four bits of this byte are simply never stored, which
                // is what makes them permanently read `0` in `read`
                // above without a separate mask on every read.
                self.intx_enable = value & 0x0F;
            }
            o if in_slot(o, reg::INTX_ENABLE) => {} // the other three bytes: always 0, discarded
            o if in_slot(o, reg::INTX_TEST) && o - reg::INTX_TEST == 3 => {
                self.intx_test = value & 0x0F;
            }
            o if in_slot(o, reg::INTX_TEST) => {}
            o if in_slot(o, reg::SLICE_CONTROL) && o - reg::SLICE_CONTROL == 3 => {
                self.slices_on = value & 1 != 0;
            }
            o if in_slot(o, reg::SLICE_CONTROL) => {}
            o if in_slot(o, reg::MSG_FUNCTION) => {
                set_byte_of(&mut self.msg_function, o - reg::MSG_FUNCTION, value)
            }
            o if in_slot(o, reg::MSG_COUNT) => {
                set_byte_of(&mut self.msg_count, o - reg::MSG_COUNT, value)
            }
            o if in_slot(o, reg::MSG_SLOTS) => {
                set_byte_of(&mut self.msg_slots, o - reg::MSG_SLOTS, value)
            }
            o if in_slot(o, reg::MSG_OP) && o - reg::MSG_OP == 3 => self.msg_op(value),
            o if in_slot(o, reg::MSG_PENDING) => {
                let mut clear = 0;
                set_byte_of(&mut clear, o - reg::MSG_PENDING, value);
                self.msg_pending &= !clear;
            }
            o if in_slot(o, reg::MSG_ENABLE) => {
                set_byte_of(&mut self.msg_enable, o - reg::MSG_ENABLE, value)
            }
            o if in_slot(o, reg::CLAIM_FUNCTION) => {
                set_byte_of(&mut self.claim_function, o - reg::CLAIM_FUNCTION, value)
            }
            o if in_slot(o, reg::CLAIM_OP) && o - reg::CLAIM_OP == 3 => self.claim_op(value),
            o if o >= pcidirect::BASE => self.write_sized(o, AccessWidth::W8, value.into()),
            o if in_slot(o, reg::DIRECT_PCI_HIGH) => {
                let mut half = (self.direct_pci >> 32) as u32;
                set_byte_of(&mut half, o - reg::DIRECT_PCI_HIGH, value);
                self.direct_pci = u64::from(half) << 32 | self.direct_pci & 0xFFFF_FFFF;
            }
            o if in_slot(o, reg::DIRECT_PCI_LOW) => {
                let mut half = self.direct_pci as u32;
                set_byte_of(&mut half, o - reg::DIRECT_PCI_LOW, value);
                self.direct_pci = self.direct_pci >> 32 << 32 | u64::from(half);
            }
            o if in_slot(o, reg::DIRECT_LEN) => {
                set_byte_of(&mut self.direct_len, o - reg::DIRECT_LEN, value)
            }
            o if in_slot(o, reg::DIRECT_OP) && o - reg::DIRECT_OP == 3 => self.direct_op(value),
            o if in_slot(o, reg::MSG_TEST) => {
                let mut test = 0;
                set_byte_of(&mut test, o - reg::MSG_TEST, value);
                self.msg_pending |= test & self.messages.held();
            }
            o if (reg::SLICE_TABLE..reg::SLICE_TABLE + 8 * SLICE_COUNT as u32).contains(&o) => {
                let rel = o - reg::SLICE_TABLE;
                let mut half = self.slice_half(rel);
                set_byte_of(&mut half, rel % 4, value);
                let slot = &mut self.slice_base[(rel / 8) as usize];
                *slot = if rel % 8 < 4 {
                    (*slot & 0xFFFF_FFFF) | (half as u64) << 32
                } else {
                    (*slot & !0xFFFF_FFFF) | half as u64
                };
            }
            o if (APERTURE_BASE_OFFSET..WINDOW_BYTES).contains(&o) => {
                self.write_aperture(o - APERTURE_BASE_OFFSET, value)
            }
            o => {
                if let Some(port) = self.port_at(o) {
                    self.backend.port_write(port, AccessWidth::W8, value.into());
                }
            }
        }
    }
}

/// Byte-lane-reverse `value`'s low `width` bytes, the rest left `0` --
/// see [`PciBridge::read_aperture_sized`]'s doc comment for why this
/// reconciles [`crate::pci::PciBackend`]'s little-endian-decoded values
/// with this card's big-endian register presentation at every sized
/// width. `AccessWidth::W8` is a no-op: a single byte has no lanes to
/// reverse, matching [`PciBridge::read_aperture`]'s own untouched byte
/// path.
fn swap_lanes(value: u32, width: AccessWidth) -> u32 {
    match width {
        AccessWidth::W8 => value,
        AccessWidth::W16 => (value as u16).swap_bytes() as u32,
        AccessWidth::W32 => value.swap_bytes(),
    }
}

/// Whether `offset` falls in the 4-byte-aligned slot starting at `base`.
fn in_slot(offset: u32, base: u32) -> bool {
    (base..base + 4).contains(&offset)
}

/// A single-byte register's value at offset `base + 3` (the low-order
/// byte of the slot), `0` at the other three offsets in the slot --
/// `mirage.rs`/`hostblk.rs`/`rtgboard.rs`'s same convention.
fn low_byte(offset: u32, base: u32, value: u8) -> u8 {
    if offset - base == 3 {
        value
    } else {
        0
    }
}

/// Byte `lane` (0 = most significant) of a big-endian 32-bit register.
fn byte_of(value: u32, lane: u32) -> u8 {
    (value >> (8 * (3 - lane))) as u8
}

/// Replace byte `lane` of a big-endian 32-bit register, leaving the
/// other three bytes untouched.
fn set_byte_of(value: &mut u32, lane: u32, byte: u8) {
    let shift = 8 * (3 - lane);
    *value = (*value & !(0xFFu32 << shift)) | ((byte as u32) << shift);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pci::{
        HostBridge, IntxTestDevice, NullNetBackend, TestMemDevice, VirtioNetStub, VirtualPciBus,
        VirtualSlot,
    };

    fn read_u32(dev: &mut PciBridge, base: u32) -> u32 {
        u32::from_be_bytes([
            dev.read(base),
            dev.read(base + 1),
            dev.read(base + 2),
            dev.read(base + 3),
        ])
    }

    fn write_u32(dev: &mut PciBridge, base: u32, value: u32) {
        let b = value.to_be_bytes();
        dev.write(base, b[0]);
        dev.write(base + 1, b[1]);
        dev.write(base + 2, b[2]);
        dev.write(base + 3, b[3]);
    }

    /// Pack a config address the way a driver would: bus/device/function
    /// folded into the offsets [`super::PciBridge::cfg_op`] expects.
    fn pack_cfg_addr(bus: u8, device: u8, function: u8, offset: u16) -> u32 {
        (bus as u32) << 20 | (device as u32) << 15 | (function as u32) << 12 | offset as u32
    }

    fn stage_and_op(dev: &mut PciBridge, addr: u32, width: u8, op: u8) {
        write_u32(dev, reg::CFG_ADDR, addr);
        dev.write(reg::CFG_WIDTH + 3, width);
        dev.write(reg::CFG_OP + 3, op);
    }

    // ---- VERSION / board identity -----------------------------------------

    #[test]
    fn version_reads_two() {
        let mut bridge = HostBridge::new();
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 0,
                function: 0,
            },
            device: &mut bridge,
        }];
        let mut bus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut bus);
        assert_eq!(read_u32(&mut dev, reg::VERSION), 2);
        assert_eq!(PROTOCOL_VERSION, 2);
    }

    #[test]
    fn board_spec_carries_a_distinct_product_and_no_diagarea_yet() {
        let spec = PciBridge::board_spec();
        assert_eq!(spec.manufacturer, MANUFACTURER);
        assert_eq!(spec.product, PRODUCT);
        assert_ne!(spec.product, crate::mirage::PRODUCT);
        assert_ne!(spec.product, crate::hostblk::PRODUCT);
        assert_ne!(spec.product, crate::fastram::PRODUCT);
        assert_ne!(spec.product, crate::sysboard::PRODUCT);
        assert_ne!(spec.product, crate::rtgboard::PRODUCT);
        assert_ne!(spec.product, crate::pktport::PRODUCT);
        assert_eq!(spec.size_bytes, WINDOW_BYTES);
        assert_eq!(
            spec.init_diag_vec, 0,
            "no DiagArea yet -- host side only, this increment"
        );
    }

    // ---- config read cycle, every width ------------------------------------

    #[test]
    fn a_full_w32_config_read_cycle_reports_device_and_vendor_id() {
        let mut bridge = HostBridge::new();
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend);
        let mut slots = [
            VirtualSlot {
                bdf: Bdf {
                    bus: 0,
                    device: 0,
                    function: 0,
                },
                device: &mut bridge,
            },
            VirtualSlot {
                bdf: Bdf {
                    bus: 0,
                    device: 1,
                    function: 0,
                },
                device: &mut net,
            },
        ];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 0), 4, 0);

        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::COMPLETED);
        let expected = (VirtioNetStub::DEVICE_ID as u32) << 16 | VirtioNetStub::VENDOR_ID as u32;
        assert_eq!(read_u32(&mut dev, reg::CFG_DATA), expected);
        assert_eq!(expected, 0x1041_1AF4);
    }

    #[test]
    fn a_w16_read_at_offset_zero_reports_vendor_id_with_high_bits_zero() {
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend);
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 1,
                function: 0,
            },
            device: &mut net,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 0), 2, 0);
        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::COMPLETED);
        assert_eq!(read_u32(&mut dev, reg::CFG_DATA), 0x1AF4);
    }

    #[test]
    fn a_w8_read_at_offset_one_reports_the_vendor_ids_high_byte() {
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend);
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 1,
                function: 0,
            },
            device: &mut net,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 1), 1, 0);
        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::COMPLETED);
        // Config space is a little-endian byte stream (`pci.rs`'s own
        // module docs): offset 1 of vendor id 0x1AF4 is its *high* byte,
        // 0x1A -- the same relationship `pci.rs`'s own
        // `enumeration_reads_vendor_and_device_id_correctly_at_every_width`
        // test pins for `HostBridge`.
        assert_eq!(read_u32(&mut dev, reg::CFG_DATA), 0x1A);
    }

    // ---- absent device: COMPLETED, all-ones, not REJECTED ------------------

    #[test]
    fn an_absent_device_completes_with_all_ones_not_a_rejection() {
        let mut bridge = HostBridge::new();
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 0,
                function: 0,
            },
            device: &mut bridge,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        stage_and_op(&mut dev, pack_cfg_addr(0, 2, 0, 0), 4, 0);
        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::COMPLETED);
        assert_eq!(read_u32(&mut dev, reg::CFG_DATA), 0xFFFF_FFFF);
    }

    // ---- config write cycle -------------------------------------------------

    #[test]
    fn a_config_write_then_read_round_trips_the_command_register() {
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend);
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 1,
                function: 0,
            },
            device: &mut net,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        write_u32(&mut dev, reg::CFG_DATA, 0x0007);
        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 4), 2, 1);
        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::COMPLETED);
        dev.write(reg::CFG_STATUS + 3, 0xFF);

        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 4), 2, 0);
        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::COMPLETED);
        assert_eq!(read_u32(&mut dev, reg::CFG_DATA), 0x0007);
    }

    // ---- BAR sizing through the card ----------------------------------------

    #[test]
    fn bar_sizing_probe_through_the_card_reports_the_masked_size() {
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend);
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 1,
                function: 0,
            },
            device: &mut net,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        write_u32(&mut dev, reg::CFG_DATA, 0xFFFF_FFFF);
        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 0x10), 4, 1);
        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::COMPLETED);
        dev.write(reg::CFG_STATUS + 3, 0xFF);

        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 0x10), 4, 0);
        assert_eq!(read_u32(&mut dev, reg::CFG_DATA), 0xFFFF_C000);
        dev.write(reg::CFG_STATUS + 3, 0xFF);

        let base = 0x2000_0000u32;
        write_u32(&mut dev, reg::CFG_DATA, base);
        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 0x10), 4, 1);
        dev.write(reg::CFG_STATUS + 3, 0xFF);

        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 0x10), 4, 0);
        assert_eq!(
            read_u32(&mut dev, reg::CFG_DATA),
            base & !(VirtioNetStub::BAR0_SIZE - 1)
        );
    }

    // ---- hostile CFG_OP input ------------------------------------------------

    #[test]
    fn an_unknown_op_value_is_rejected_and_leaves_cfg_data_untouched() {
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend);
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 1,
                function: 0,
            },
            device: &mut net,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        write_u32(&mut dev, reg::CFG_DATA, 0xABCD_1234);
        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 0), 4, 2);
        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::REJECTED);
        assert_eq!(read_u32(&mut dev, reg::CFG_DATA), 0xABCD_1234);

        // Clear status and confirm a valid op still works afterwards.
        dev.write(reg::CFG_STATUS + 3, 0xFF);
        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 0), 2, 0);
        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::COMPLETED);
        assert_eq!(read_u32(&mut dev, reg::CFG_DATA), 0x1AF4);
    }

    #[test]
    fn a_reserved_high_bit_in_cfg_addr_is_rejected_and_leaves_cfg_data_untouched() {
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend);
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 1,
                function: 0,
            },
            device: &mut net,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        write_u32(&mut dev, reg::CFG_DATA, 0x5555_5555);
        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 0) | 0x8000_0000, 4, 0);
        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::REJECTED);
        assert_eq!(read_u32(&mut dev, reg::CFG_DATA), 0x5555_5555);

        dev.write(reg::CFG_STATUS + 3, 0xFF);
        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 0), 2, 0);
        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::COMPLETED);
    }

    #[test]
    fn an_invalid_width_is_rejected_and_leaves_cfg_data_untouched() {
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend);
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 1,
                function: 0,
            },
            device: &mut net,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        write_u32(&mut dev, reg::CFG_DATA, 0x1111_1111);
        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 0), 3, 0);
        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::REJECTED);
        assert_eq!(read_u32(&mut dev, reg::CFG_DATA), 0x1111_1111);

        dev.write(reg::CFG_STATUS + 3, 0xFF);
        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 0), 4, 0);
        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::COMPLETED);
    }

    #[test]
    fn a_misaligned_width_four_offset_is_rejected_and_leaves_cfg_data_untouched() {
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend);
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 1,
                function: 0,
            },
            device: &mut net,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        write_u32(&mut dev, reg::CFG_DATA, 0x2222_2222);
        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 2), 4, 0);
        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::REJECTED);
        assert_eq!(read_u32(&mut dev, reg::CFG_DATA), 0x2222_2222);

        dev.write(reg::CFG_STATUS + 3, 0xFF);
        stage_and_op(&mut dev, pack_cfg_addr(0, 1, 0, 0), 4, 0);
        assert_eq!(dev.read(reg::CFG_STATUS + 3), status::COMPLETED);
    }

    // ---- aperture ------------------------------------------------------------

    #[test]
    fn aperture_reads_and_writes_route_to_the_backend_bar() {
        let mut mem = TestMemDevice::new();
        let base = 0x1000_0000u32;
        {
            let mut slots = [VirtualSlot {
                bdf: Bdf {
                    bus: 0,
                    device: 3,
                    function: 0,
                },
                device: &mut mem,
            }];
            let mut vbus = VirtualPciBus::new(&mut slots);
            let mut dev = PciBridge::new(&mut vbus);

            // Enable memory space (COMMAND bit 1) and program BAR0's base
            // through the card's own registers -- full-stack, not by
            // poking the device directly.
            write_u32(&mut dev, reg::CFG_DATA, 0x0002);
            stage_and_op(&mut dev, pack_cfg_addr(0, 3, 0, 0x04), 2, 1);
            dev.write(reg::CFG_STATUS + 3, 0xFF);

            write_u32(&mut dev, reg::CFG_DATA, base);
            stage_and_op(&mut dev, pack_cfg_addr(0, 3, 0, 0x10), 4, 1);
            dev.write(reg::CFG_STATUS + 3, 0xFF);

            write_u32(&mut dev, reg::APERTURE_BASE, base);

            for k in [0u32, 1, 2, 100] {
                assert_eq!(
                    dev.read(APERTURE_BASE_OFFSET + k),
                    k as u8,
                    "pattern byte at k={k}"
                );
            }

            dev.write(APERTURE_BASE_OFFSET + 5, 0x77);
        }
        // Reach through to the raw device to inspect what actually
        // landed -- the card itself has no read-back of `last_write`.
        assert_eq!(
            mem.last_write(),
            Some((5, AccessWidth::W8, 0x77)),
            "aperture write recorded at the correct bar-relative offset"
        );
    }

    /// Enable memory space and program BAR0 to `base` through the card's
    /// own config-cycle registers, then bank the aperture at `base` --
    /// the common setup every sized-aperture test below shares with
    /// [`aperture_reads_and_writes_route_to_the_backend_bar`] above
    /// (full-stack, never poking the device directly).
    fn enable_and_map_bar0(dev: &mut PciBridge, base: u32) {
        write_u32(dev, reg::CFG_DATA, 0x0002);
        stage_and_op(dev, pack_cfg_addr(0, 3, 0, 0x04), 2, 1);
        dev.write(reg::CFG_STATUS + 3, 0xFF);

        write_u32(dev, reg::CFG_DATA, base);
        stage_and_op(dev, pack_cfg_addr(0, 3, 0, 0x10), 4, 1);
        dev.write(reg::CFG_STATUS + 3, 0xFF);

        write_u32(dev, reg::APERTURE_BASE, base);
    }

    #[test]
    fn a_sized_word_aperture_read_equals_the_byte_composed_read_as_one_backend_access() {
        let mut mem = TestMemDevice::new();
        let base = 0x1000_0000u32;
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 3,
                function: 0,
            },
            device: &mut mem,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);
        enable_and_map_bar0(&mut dev, base);

        let k = 0x10u32;
        // Byte-composed: two separate byte reads, big-endian composed,
        // exactly what the aperture's ordinary byte path already gives.
        let byte_composed = ((dev.read(APERTURE_BASE_OFFSET + k) as u16) << 8)
            | dev.read(APERTURE_BASE_OFFSET + k + 1) as u16;

        let sized = dev.read_aperture_sized(k, AccessWidth::W16) as u16;
        assert_eq!(
            sized, byte_composed,
            "a sized word read must see the same byte lanes byte-by-byte would"
        );
    }

    #[test]
    fn a_sized_word_aperture_read_reaches_the_backend_as_one_width_2_access() {
        let mut mem = TestMemDevice::new();
        let base = 0x1000_0000u32;
        {
            let mut slots = [VirtualSlot {
                bdf: Bdf {
                    bus: 0,
                    device: 3,
                    function: 0,
                },
                device: &mut mem,
            }];
            let mut vbus = VirtualPciBus::new(&mut slots);
            let mut dev = PciBridge::new(&mut vbus);
            enable_and_map_bar0(&mut dev, base);
            let _ = dev.read_aperture_sized(0x10, AccessWidth::W16);
        }

        assert_eq!(
            mem.read_count(AccessWidth::W16),
            1,
            "exactly one width-2 backend access, not two width-1s"
        );
        assert_eq!(mem.read_count(AccessWidth::W8), 0);
        assert_eq!(mem.read_count(AccessWidth::W32), 0);
    }

    #[test]
    fn a_sized_long_aperture_read_reaches_the_backend_as_one_width_4_access() {
        let mut mem = TestMemDevice::new();
        let base = 0x1000_0000u32;
        let byte_composed;
        {
            let mut slots = [VirtualSlot {
                bdf: Bdf {
                    bus: 0,
                    device: 3,
                    function: 0,
                },
                device: &mut mem,
            }];
            let mut vbus = VirtualPciBus::new(&mut slots);
            let mut dev = PciBridge::new(&mut vbus);
            enable_and_map_bar0(&mut dev, base);

            let k = 0x20u32;
            byte_composed = u32::from_be_bytes([
                dev.read(APERTURE_BASE_OFFSET + k),
                dev.read(APERTURE_BASE_OFFSET + k + 1),
                dev.read(APERTURE_BASE_OFFSET + k + 2),
                dev.read(APERTURE_BASE_OFFSET + k + 3),
            ]);
            let sized = dev.read_aperture_sized(k, AccessWidth::W32);
            assert_eq!(
                sized, byte_composed,
                "a sized long read must see the same byte lanes byte-by-byte would"
            );
        }

        assert_eq!(
            mem.read_count(AccessWidth::W32),
            1,
            "exactly one width-4 backend access, not four width-1s"
        );
        assert_eq!(
            mem.read_count(AccessWidth::W8),
            4,
            "the byte-composed check above"
        );
    }

    #[test]
    fn a_sized_aperture_write_round_trips_through_the_swap() {
        let mut mem = TestMemDevice::new();
        let base = 0x1000_0000u32;
        {
            let mut slots = [VirtualSlot {
                bdf: Bdf {
                    bus: 0,
                    device: 3,
                    function: 0,
                },
                device: &mut mem,
            }];
            let mut vbus = VirtualPciBus::new(&mut slots);
            let mut dev = PciBridge::new(&mut vbus);
            enable_and_map_bar0(&mut dev, base);
            dev.write_aperture_sized(0x30, AccessWidth::W32, 0x1122_3344);
        }

        // The backend saw the little-endian-decoded value the guest's
        // big-endian 0x1122_3344 swaps to.
        assert_eq!(
            mem.last_write(),
            Some((0x30, AccessWidth::W32, 0x4433_2211))
        );
    }

    #[test]
    fn aperture_base_near_u32_max_does_not_panic_and_unmapped_reads_are_ff() {
        let mut mem = TestMemDevice::new();
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 3,
                function: 0,
            },
            device: &mut mem,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        // Memory space never enabled, and APERTURE_BASE parked right at
        // the top of u32 range -- the u64 addition must not panic, and
        // an unmapped access must read all-ones (master abort).
        write_u32(&mut dev, reg::APERTURE_BASE, u32::MAX - 5);
        assert_eq!(dev.read(APERTURE_BASE_OFFSET + 10), 0xFF);
        dev.write(APERTURE_BASE_OFFSET + 10, 0x99); // must not panic
    }

    // ---- reserved offsets and the gap ----------------------------------------

    #[test]
    fn intx_registers_only_expose_their_low_order_lane() {
        // Stage 1's reserved `0x1C..0x28` range is now fully claimed by
        // the three INTx registers (module docs) -- this is the
        // replacement for the old "reserved range" coverage: each
        // register's top three byte lanes always read `0` and discard
        // writes, exactly like every other u32 register's non-hot lanes
        // on this card (`CFG_WIDTH`/`CFG_STATUS`'s own "hot at offset+3"
        // shape).
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend);
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 1,
                function: 0,
            },
            device: &mut net,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        for base in [reg::INTX_STATUS, reg::INTX_ENABLE, reg::INTX_TEST] {
            for lane in 0..3 {
                let offset = base + lane;
                assert_eq!(dev.read(offset), 0, "register {base:#x} lane {lane}");
                dev.write(offset, 0xFF);
                assert_eq!(
                    dev.read(offset),
                    0,
                    "register {base:#x} lane {lane} after write"
                );
            }
        }
    }

    #[test]
    fn the_gap_between_reserved_and_the_aperture_reads_zero_and_discards_writes() {
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend);
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 1,
                function: 0,
            },
            device: &mut net,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        let gap = 0x1000u32; // past every named register, well before the aperture
        assert!(gap < APERTURE_BASE_OFFSET);
        assert_eq!(dev.read(gap), 0);
        dev.write(gap, 0xFF);
        assert_eq!(dev.read(gap), 0);
    }

    // ---- INTx registers -------------------------------------------------------

    #[test]
    fn intx_enable_and_test_only_keep_their_low_nibble() {
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend);
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 1,
                function: 0,
            },
            device: &mut net,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        write_u32(&mut dev, reg::INTX_ENABLE, 0xFFFF_FFFF);
        assert_eq!(
            read_u32(&mut dev, reg::INTX_ENABLE),
            0x0F,
            "only bits 0-3 are writable"
        );

        write_u32(&mut dev, reg::INTX_TEST, 0xFFFF_FFFF);
        assert_eq!(read_u32(&mut dev, reg::INTX_TEST), 0x0F);
    }

    #[test]
    fn intx_status_tracks_the_backend_live_with_no_latching() {
        let mut dev = IntxTestDevice::new(1); // INTA -> bit 0

        // Before asserting: INTX_STATUS reads 0.
        {
            let mut slots = [VirtualSlot {
                bdf: Bdf {
                    bus: 0,
                    device: 0,
                    function: 0,
                },
                device: &mut dev,
            }];
            let mut vbus = VirtualPciBus::new(&mut slots);
            let mut bridge = PciBridge::new(&mut vbus);
            assert_eq!(read_u32(&mut bridge, reg::INTX_STATUS), 0);
        }

        // Assert the device's line directly, with no register write in
        // sight -- exactly the case module docs call out: stage 3's
        // virtio-net ISR will change `INTX_STATUS`'s answer with no
        // `CFG_OP`/`INTX_ENABLE`/`INTX_TEST` write at all, and this
        // register must track it live, not go stale until poked.
        dev.set_asserted(true);
        {
            let mut slots = [VirtualSlot {
                bdf: Bdf {
                    bus: 0,
                    device: 0,
                    function: 0,
                },
                device: &mut dev,
            }];
            let mut vbus = VirtualPciBus::new(&mut slots);
            let mut bridge = PciBridge::new(&mut vbus);
            assert_eq!(read_u32(&mut bridge, reg::INTX_STATUS), 0b0001);
        }

        // Deassert: the bit clears, with nothing to write-1-to-clear --
        // level-triggered, no latch (module docs).
        dev.set_asserted(false);
        {
            let mut slots = [VirtualSlot {
                bdf: Bdf {
                    bus: 0,
                    device: 0,
                    function: 0,
                },
                device: &mut dev,
            }];
            let mut vbus = VirtualPciBus::new(&mut slots);
            let mut bridge = PciBridge::new(&mut vbus);
            assert_eq!(read_u32(&mut bridge, reg::INTX_STATUS), 0);
        }
    }

    #[test]
    fn irq_pending_is_true_only_while_status_and_enable_are_both_nonzero() {
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend);
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 1,
                function: 0,
            },
            device: &mut net,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        // Nothing enabled, nothing asserted.
        assert!(!dev.irq_pending());

        // INTX_TEST asserts a line, but INTX_ENABLE still masks it.
        write_u32(&mut dev, reg::INTX_TEST, 0x1);
        assert_eq!(read_u32(&mut dev, reg::INTX_STATUS), 0x1);
        assert!(
            !dev.irq_pending(),
            "asserted but not enabled must not raise INT2"
        );

        // Enable that line: now it is pending.
        write_u32(&mut dev, reg::INTX_ENABLE, 0x1);
        assert!(dev.irq_pending());

        // Deassert INTX_TEST: pending clears even though ENABLE is
        // untouched -- the condition, not a latch, is what gates it.
        write_u32(&mut dev, reg::INTX_TEST, 0x0);
        assert!(!dev.irq_pending());
    }

    #[test]
    fn register_file_and_aperture_do_not_alias() {
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend);
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 1,
                function: 0,
            },
            device: &mut net,
        }];
        let mut vbus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::new(&mut vbus);

        write_u32(&mut dev, reg::CFG_ADDR, 0x1122_3344);
        // A register write must not be visible through the aperture path
        // (which routes to the backend's BAR, not this card's own
        // fields) -- reading the aperture at a low offset must not
        // somehow echo CFG_ADDR back.
        assert_ne!(dev.read(APERTURE_BASE_OFFSET), 0x11);
    }

    #[test]
    fn pcie_personality_differs_from_prometheus_only_in_product() {
        let p = PciBridge::board_spec_for(Personality::Prometheus);
        let q = PciBridge::board_spec_for(Personality::PcieDisk);
        assert_eq!(p.product, PRODUCT);
        assert_eq!(q.product, PRODUCT_PCIE);
        assert_eq!(q.product, 7);
        assert_eq!(p.manufacturer, q.manufacturer);
        assert_eq!(p.board_type, q.board_type);
        assert_eq!(p.flags, q.flags);
        assert_eq!(p.size_bytes, q.size_bytes);
        assert_eq!(p.init_diag_vec, q.init_diag_vec);
        // The default (and `board_spec()`) stay the frozen Prometheus card.
        assert_eq!(Personality::default(), Personality::Prometheus);
        assert_eq!(PciBridge::board_spec().product, PRODUCT);
        // Product 7 is distinct from every other native card.
        for other in [
            crate::mirage::PRODUCT,
            crate::hostblk::PRODUCT,
            crate::fastram::PRODUCT,
            crate::sysboard::PRODUCT,
            crate::rtgboard::PRODUCT,
            crate::pktport::PRODUCT,
            PRODUCT,
        ] {
            assert_ne!(q.product, other);
        }
    }

    /// The library blob inside [`DIAG_ROM`]: the loader's own `cmp.l
    /// #'PCRB'` immediate contains the magic too, so take the 4-aligned
    /// candidate that ends where the next blob (`m68k/boot-modules`) starts.
    fn rom_blob() -> &'static [u8] {
        let be = |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());
        (126..DIAG_ROM.len().saturating_sub(16))
            .filter(|n| n % 4 == 0 && &DIAG_ROM[*n..*n + 4] == b"PCRB")
            .find_map(|n| {
                let size = 16 + be(DIAG_ROM, n + 4) as usize + 4 * be(DIAG_ROM, n + 8) as usize;
                let next = DIAG_ROM.get(n + size..n + size + 4)?;
                (next == b"PCRB").then(|| &DIAG_ROM[n..n + size])
            })
            .expect("the library blob, with another behind it")
    }

    /// A bridge over an empty virtual bus, presenting `personality`.
    fn with_bridge<R>(personality: Personality, f: impl FnOnce(&mut PciBridge) -> R) -> R {
        let mut slots: [VirtualSlot; 0] = [];
        let mut bus = VirtualPciBus::new(&mut slots);
        let mut dev = PciBridge::with_personality(&mut bus, personality);
        f(&mut dev)
    }

    #[test]
    fn only_the_rom_personality_advertises_a_diagarea() {
        use crate::autoconfig::ERTF_DIAGVALID;
        let pcie = PciBridge::board_spec_for(Personality::Pcie);
        assert_eq!(pcie.product, PRODUCT_PCIE);
        assert_ne!(pcie.board_type & ERTF_DIAGVALID, 0);
        assert_eq!(pcie.init_diag_vec as u32, ROM_BASE);
        for p in [Personality::Prometheus, Personality::PcieDisk] {
            let spec = PciBridge::board_spec_for(p);
            assert_eq!(spec.board_type & ERTF_DIAGVALID, 0, "{p:?}");
            assert_eq!(spec.init_diag_vec, 0, "{p:?}");
        }
        // The two product-7 variants differ in nothing else.
        let disk = PciBridge::board_spec_for(Personality::PcieDisk);
        assert_eq!(disk.product, pcie.product);
        assert_eq!(disk.manufacturer, pcie.manufacturer);
        assert_eq!(disk.size_bytes, pcie.size_bytes);
    }

    #[test]
    fn rom_is_served_byte_for_byte_at_rom_base_by_the_rom_personality_only() {
        with_bridge(Personality::Pcie, |dev| {
            for (i, want) in DIAG_ROM.iter().enumerate() {
                assert_eq!(dev.read(ROM_BASE + i as u32), *want, "byte {i}");
            }
            // One past the ROM and one before it read 0 (the
            // unimplemented gap); the register file below is untouched.
            assert_eq!(dev.read(ROM_BASE + DIAG_ROM.len() as u32), 0);
            assert_eq!(dev.read(ROM_BASE - 1), 0);
            assert_eq!(dev.read(bootmod::BASE), 0);
            dev.set_boot_modules(b"BMOD");
            let shown = [0, 3, 4].map(|i| dev.read(bootmod::BASE + i));
            assert_eq!(shown, [b'B', b'D', 0]);
        });
        for p in [Personality::Prometheus, Personality::PcieDisk] {
            with_bridge(p, |dev| {
                for i in 0..DIAG_ROM.len() as u32 {
                    assert_eq!(dev.read(ROM_BASE + i), 0, "{p:?} must serve no ROM");
                }
            });
        }
    }

    #[test]
    fn rom_is_a_well_formed_diagarea_that_fits_below_the_aperture() {
        let rom = DIAG_ROM;
        // da_Config = word-wide + config-time, da_Flags = 0.
        assert_eq!(rom[0], 0x90);
        assert_eq!(rom[1], 0);
        let da_size = u16::from_be_bytes([rom[2], rom[3]]) as usize;
        let diag = u16::from_be_bytes([rom[4], rom[5]]) as usize;
        let boot = u16::from_be_bytes([rom[6], rom[7]]) as usize;
        assert!(da_size > 14 && da_size < rom.len());
        assert!(diag >= 14 && diag < da_size && boot >= 14 && boot < da_size);
        assert_eq!(
            &rom[8..14],
            &[0; 6],
            "da_Name and the reserved words are zero"
        );
        // The blob is "PCRB"-tagged and long-aligned inside the ROM, after
        // the copied DiagArea region.
        let blob = rom_blob();
        let at = rom.len() - blob.len();
        assert_eq!(at % 4, 0);
        assert!(at >= da_size);
        assert!(ROM_BASE as usize + rom.len() < APERTURE_BASE_OFFSET as usize);
    }

    /// The ROM embeds a copy of `m68k/pcie-library/pcie.library`; a library
    /// rebuilt without rebuilding the ROM would leave the board shipping
    /// stale code. `scripts/build-pcie-rom.sh --check` catches that but
    /// needs vasm; this test needs nothing, so plain `cargo test` (and CI)
    /// does. It parses the committed hunk file and requires the ROM's blob
    /// image and relocation table to be exactly its CODE hunk and RELOC32
    /// offsets.
    #[test]
    fn rom_blob_is_the_committed_library_not_a_stale_copy() {
        const LIB: &[u8] = include_bytes!("../../../m68k/pcie-library/pcie.library");
        let be = |b: &[u8], at: usize| u32::from_be_bytes(b[at..at + 4].try_into().unwrap());

        // -- the library hunk file: one CODE hunk, its RELOC32 offsets
        assert_eq!(be(LIB, 0), 0x3F3, "hunk header");
        let mut i = 4;
        while be(LIB, i) != 0 {
            i += 4 + 4 * be(LIB, i) as usize;
        }
        i += 4;
        let (first, last) = (be(LIB, i + 4), be(LIB, i + 8));
        assert_eq!((first, last), (0, 0), "exactly one hunk");
        i += 12;
        assert_eq!(be(LIB, i) & 0xC000_0000, 0, "no explicit memory attributes");
        i += 4;
        assert_eq!(be(LIB, i), 0x3E9, "CODE hunk");
        let longs = (be(LIB, i + 4) & 0x3FFF_FFFF) as usize;
        let code = &LIB[i + 8..i + 8 + 4 * longs];
        i += 8 + 4 * longs;
        let mut relocs = std::vec::Vec::new();
        while i < LIB.len() {
            match be(LIB, i) {
                0x3EC => {
                    i += 4;
                    while be(LIB, i) != 0 {
                        let n = be(LIB, i) as usize;
                        assert_eq!(be(LIB, i + 4), 0, "relocations target the one hunk");
                        for k in 0..n {
                            relocs.push(be(LIB, i + 8 + 4 * k));
                        }
                        i += 8 + 4 * n;
                    }
                    i += 4;
                }
                0x3F2 => i += 4, // END
                0x3F0 => {
                    // SYMBOL: (name length in longwords, name, value)*, 0
                    i += 4;
                    while be(LIB, i) != 0 {
                        i += 4 + 4 * (be(LIB, i) & 0x00FF_FFFF) as usize + 4;
                    }
                    i += 4;
                }
                0x3F1 => i += 8 + 4 * be(LIB, i + 4) as usize, // DEBUG
                other => panic!("unexpected hunk type {other:#x}"),
            }
        }
        relocs.sort_unstable();

        // -- the ROM's blob
        let blob = rom_blob();
        let size = be(blob, 4) as usize;
        let count = be(blob, 8) as usize;
        assert_eq!(
            &blob[16..16 + size],
            code,
            "ROM image != committed pcie.library"
        );
        let rom_relocs: std::vec::Vec<u32> =
            (0..count).map(|k| be(blob, 16 + size + 4 * k)).collect();
        assert_eq!(
            rom_relocs, relocs,
            "ROM relocation table != committed pcie.library"
        );
        // and its Resident really is inside the image, self-referencing
        let r = be(blob, 12) as usize;
        assert_eq!(&code[r..r + 2], &[0x4A, 0xFC]);
        assert_eq!(be(code, r + 2) as usize, r);
    }

    /// A backend with a configurable layout and DMA policy, for the edge
    /// cases of the host-layout registers.
    struct Policy {
        layout: Option<HostLayout>,
        map_only_nonzero_bases: bool,
    }

    impl PciBackend for Policy {
        fn config_read(&mut self, _: Bdf, _: u16, _: AccessWidth) -> u32 {
            u32::MAX
        }
        fn config_write(&mut self, _: Bdf, _: u16, _: AccessWidth, _: u32) {}
        fn reset(&mut self) {}
        fn mem_read(&mut self, _: u64, _: AccessWidth) -> u32 {
            u32::MAX
        }
        fn mem_write(&mut self, _: u64, _: AccessWidth, _: u32) {}
        fn host_layout(&mut self) -> Option<HostLayout> {
            self.layout
        }
        fn dma_mapped(&self) -> bool {
            true
        }
        fn dma_bus_base(&mut self, guest_base: u32, _len: u32, _host: u64) -> Option<u64> {
            (!self.map_only_nonzero_bases || guest_base != 0)
                .then_some(0x1_0000_0000 + guest_base as u64)
        }
    }

    /// A backend that records every memory access and answers a read
    /// with the low bits of the address it was asked for, so a test can
    /// see exactly which PCI address an aperture access reached.
    #[derive(Default)]
    struct Recorder {
        reads: std::vec::Vec<(u64, AccessWidth)>,
        writes: std::vec::Vec<(u64, AccessWidth, u32)>,
        ports: bool,
        port_reads: std::vec::Vec<(u16, AccessWidth)>,
        port_writes: std::vec::Vec<(u16, AccessWidth, u32)>,
    }

    impl PciBackend for Recorder {
        fn config_read(&mut self, _: Bdf, _: u16, _: AccessWidth) -> u32 {
            u32::MAX
        }
        fn config_write(&mut self, _: Bdf, _: u16, _: AccessWidth, _: u32) {}
        fn reset(&mut self) {}
        fn mem_read(&mut self, addr: u64, width: AccessWidth) -> u32 {
            self.reads.push((addr, width));
            addr as u32
        }
        fn mem_write(&mut self, addr: u64, width: AccessWidth, value: u32) {
            self.writes.push((addr, width, value));
        }
        fn has_ports(&self) -> bool {
            self.ports
        }
        fn port_read(&mut self, port: u16, width: AccessWidth) -> u32 {
            self.port_reads.push((port, width));
            0x1122_3344 & all_ones(width)
        }
        fn port_write(&mut self, port: u16, width: AccessWidth, value: u32) {
            self.port_writes.push((port, width, value));
        }
    }

    #[test]
    fn the_port_window_reaches_each_port_at_its_own_width() {
        use AccessWidth::{W16, W32, W8};
        const AT: u32 = PORT_WINDOW_OFFSET;
        let mut backend = Recorder {
            ports: true,
            ..Default::default()
        };
        let mut dev = PciBridge::new(&mut backend);
        assert_ne!(rd32(&mut dev, reg::FEATURES) & features::PORTS, 0);
        // Outside it on both sides: nothing, as before.
        for beside in [AT - 4, AT + PORT_WINDOW_BYTES] {
            assert!(!dev.takes_sized(beside));
            assert_eq!(dev.read(beside), 0);
            dev.write(beside, 1);
        }
        assert!(dev.takes_sized(AT) && dev.takes_sized(AT + PORT_WINDOW_BYTES - 4));
        // Byte k is port k, so the big-endian CPU sees a little-endian register swapped.
        assert_eq!(dev.read(AT), 0x44);
        assert_eq!(dev.read_sized(AT + 0x6002, W16), 0x4433);
        assert_eq!(dev.read_sized(AT + 0xFFFC, W32), 0x4433_2211);
        dev.write(AT + 0xFFFF, 0x5A);
        dev.write_sized(AT + 0x6002, W16, 0x1234);
        dev.write_sized(AT + 0x6004, W32, 0x1234_5678);
        assert_eq!(backend.port_reads, [(0, W8), (0x6002, W16), (0xFFFC, W32)]);
        assert_eq!(
            backend.port_writes,
            [
                (0xFFFF, W8, 0x5A),
                (0x6002, W16, 0x3412),
                (0x6004, W32, 0x7856_3412)
            ]
        );
        assert!(backend.reads.is_empty() && backend.writes.is_empty());
    }

    #[test]
    fn a_bus_without_ports_has_no_port_window() {
        let mut backend = Recorder::default();
        let mut dev = PciBridge::new(&mut backend);
        assert_eq!(rd32(&mut dev, reg::FEATURES) & features::PORTS, 0);
        assert!(!dev.takes_sized(PORT_WINDOW_OFFSET));
        assert_eq!(dev.read(PORT_WINDOW_OFFSET + 0x60), 0);
        dev.write(PORT_WINDOW_OFFSET + 0x60, 1);
        assert!(backend.port_reads.is_empty() && backend.port_writes.is_empty());
    }

    fn set_slice(dev: &mut PciBridge, i: u32, base: u64) {
        write_u32(dev, reg::SLICE_TABLE + 8 * i, (base >> 32) as u32);
        write_u32(dev, reg::SLICE_TABLE + 8 * i + 4, base as u32);
    }

    #[test]
    fn the_card_offers_128_slices_of_64_kb_whatever_the_backend() {
        let mut r = Recorder::default();
        let mut dev = PciBridge::new(&mut r);
        assert_eq!(SLICE_BYTES, 0x1_0000);
        assert_eq!(
            SLICE_BYTES * SLICE_COUNT as u32,
            WINDOW_BYTES - APERTURE_BASE_OFFSET
        );
        assert_eq!(rd32(&mut dev, reg::FEATURES), features::SLICES);
        assert_eq!(rd32(&mut dev, reg::SLICE_COUNT), SLICE_COUNT as u32);
        write_u32(&mut dev, reg::SLICE_COUNT, 3); // read-only
        assert_eq!(rd32(&mut dev, reg::SLICE_COUNT), SLICE_COUNT as u32);
        assert_eq!(rd32(&mut dev, reg::SLICE_CONTROL), 0, "off at reset");
        write_u32(&mut dev, reg::SLICE_CONTROL, 0xFFFF_FFFF);
        assert_eq!(rd32(&mut dev, reg::SLICE_CONTROL), 1, "only bit 0 exists");
    }

    #[test]
    fn slice_table_entries_read_back_as_written_byte_by_byte() {
        let mut r = Recorder::default();
        let mut dev = PciBridge::new(&mut r);
        set_slice(&mut dev, 0, 0x0000_00C0_0000_0000);
        set_slice(&mut dev, 127, 0x1234_5678_9ABC_DEF0);
        dev.write(reg::SLICE_TABLE + 8 * 127 + 7, 0x01); // one byte of the low half
        assert_eq!(rd32(&mut dev, reg::SLICE_TABLE), 0xC0);
        assert_eq!(rd32(&mut dev, reg::SLICE_TABLE + 4), 0);
        assert_eq!(rd32(&mut dev, reg::SLICE_TABLE + 8 * 127), 0x1234_5678);
        assert_eq!(rd32(&mut dev, reg::SLICE_TABLE + 8 * 127 + 4), 0x9ABC_DE01);
        assert_eq!(rd32(&mut dev, reg::SLICE_TABLE + 8), 0, "untouched entry");
    }

    #[test]
    fn with_slices_on_each_slice_reaches_its_own_64_bit_base() {
        let mut r = Recorder::default();
        {
            let mut dev = PciBridge::new(&mut r);
            write_u32(&mut dev, reg::APERTURE_BASE, 0x8000_0000);
            set_slice(&mut dev, 0, 0x8101_0000);
            set_slice(&mut dev, 3, 0xC0_0000_0000);
            dev.write(reg::SLICE_CONTROL + 3, 1);

            dev.read(APERTURE_BASE_OFFSET + 0x10); // slice 0
            dev.write(APERTURE_BASE_OFFSET + 3 * SLICE_BYTES + 0x14, 0x5A); // slice 3
            dev.read_aperture_sized(3 * SLICE_BYTES + 0x4000, AccessWidth::W32);
            dev.write_aperture_sized(SLICE_BYTES - 2, AccessWidth::W16, 0x1234); // end of slice 0

            // Off again: the one bank is back, untouched by the slices.
            dev.write(reg::SLICE_CONTROL + 3, 0);
            dev.read(APERTURE_BASE_OFFSET + 3 * SLICE_BYTES);
        }
        assert_eq!(
            r.reads,
            [
                (0x8101_0010, AccessWidth::W8),
                (0xC0_0000_4000, AccessWidth::W32),
                (0x8000_0000 + 3 * SLICE_BYTES as u64, AccessWidth::W8),
            ]
        );
        assert_eq!(
            r.writes,
            [
                (0xC0_0000_0014, AccessWidth::W8, 0x5A),
                (
                    0x8101_0000 + SLICE_BYTES as u64 - 2,
                    AccessWidth::W16,
                    0x3412
                ),
            ]
        );
    }

    #[test]
    fn a_slice_that_would_pass_the_top_of_64_bit_space_reaches_nothing() {
        let mut r = Recorder::default();
        {
            let mut dev = PciBridge::new(&mut r);
            set_slice(&mut dev, 1, u64::MAX - 0xF);
            dev.write(reg::SLICE_CONTROL + 3, 1);
            let k = SLICE_BYTES + 0x10; // base + 0x10 overflows
            assert_eq!(dev.read(APERTURE_BASE_OFFSET + k), 0xFF);
            assert_eq!(dev.read_aperture_sized(k, AccessWidth::W16), 0xFFFF);
            assert_eq!(dev.read_aperture_sized(k, AccessWidth::W32), 0xFFFF_FFFF);
            dev.write(APERTURE_BASE_OFFSET + k, 1);
            dev.write_aperture_sized(k, AccessWidth::W32, 1);
            // The last addressable byte of that slice still works.
            dev.read(APERTURE_BASE_OFFSET + SLICE_BYTES + 0xF);
        }
        assert_eq!(r.reads, [(u64::MAX, AccessWidth::W8)]);
        assert!(r.writes.is_empty(), "the backend never asked");
    }

    fn rd32(dev: &mut PciBridge, off: u32) -> u32 {
        u32::from_be_bytes([
            dev.read(off),
            dev.read(off + 1),
            dev.read(off + 2),
            dev.read(off + 3),
        ])
    }

    #[test]
    fn a_window_from_zero_over_all_of_32_bit_space_is_clipped_not_truncated_to_zero() {
        let mut p = Policy {
            layout: Some(HostLayout {
                window_base: 0,
                window_len: 1 << 32,
                bars_preassigned: false,
            }),
            map_only_nonzero_bases: false,
        };
        let mut dev = PciBridge::new(&mut p);
        assert_eq!(rd32(&mut dev, reg::FEATURES) & features::HOST_WINDOW, 1);
        assert_eq!(rd32(&mut dev, reg::WINDOW_BASE), 0);
        assert_eq!(
            rd32(&mut dev, reg::WINDOW_LEN),
            u32::MAX,
            "never a zero-length window"
        );
    }

    #[test]
    fn a_window_above_4_gib_or_empty_is_no_window_at_all() {
        for (base, len) in [(1u64 << 32, 0x1000u64), (0x8000_0000, 0)] {
            let mut p = Policy {
                layout: Some(HostLayout {
                    window_base: base,
                    window_len: len,
                    bars_preassigned: true,
                }),
                map_only_nonzero_bases: false,
            };
            let mut dev = PciBridge::new(&mut p);
            assert_eq!(rd32(&mut dev, reg::FEATURES) & 3, 0, "{base:#x}+{len:#x}");
            assert_eq!(rd32(&mut dev, reg::WINDOW_LEN), 0);
        }
    }

    #[test]
    fn the_dma_table_is_compacted_so_every_counted_entry_is_valid() {
        let mut p = Policy {
            layout: None,
            map_only_nonzero_bases: true, // chip RAM (guest 0) is not visible to devices
        };
        let mut dev = PciBridge::new(&mut p);
        dev.set_ram_regions(&[
            RamRegion {
                guest_base: 0,
                len: 0x20_0000,
                host_addr: 0x1000,
            },
            RamRegion {
                guest_base: 0x5000_0000,
                len: 0x10_0000,
                host_addr: 0x2000,
            },
        ]);
        assert_eq!(
            rd32(&mut dev, reg::DMA_COUNT),
            1,
            "only the mapped region counts"
        );
        // entry 0 is the FAST ram region, not a zero hole for chip RAM
        let at = reg::DMA_TABLE;
        assert_eq!(rd32(&mut dev, at), 0x5000_0000);
        assert_eq!(rd32(&mut dev, at + 4), 0x10_0000);
        assert_eq!(rd32(&mut dev, at + 8), 1, "bus base high");
        assert_eq!(rd32(&mut dev, at + 12), 0x5000_0000, "bus base low");
        assert_eq!(rd32(&mut dev, at + 16), 0, "past the end reads zero");
    }

    // ---- the shared display ------------------------------------------------

    #[test]
    fn a_driver_waits_for_the_display_until_the_host_has_let_go() {
        const GPU: u32 = 2 << 15; // 00:02.0
        let mut p = Policy {
            layout: None,
            map_only_nonzero_bases: false,
        };
        let mut dev = PciBridge::new(&mut p);
        let claim = |dev: &mut PciBridge, function: u32, op: u8| {
            write_u32(dev, reg::CLAIM_FUNCTION, function);
            dev.write(reg::CLAIM_OP + 3, op);
            dev.read(reg::CLAIM_STATUS + 3)
        };
        assert_eq!(rd32(&mut dev, reg::FEATURES) & features::CLAIMS, 0);
        assert_eq!(claim(&mut dev, GPU, claim_op::TAKE), claim_status::DONE);
        assert_eq!(dev.display_request(), None);

        dev.share_display(PciBridge::bdf(GPU));
        assert_ne!(rd32(&mut dev, reg::FEATURES) & features::CLAIMS, 0);
        // Any other function is nothing to the host.
        assert_eq!(claim(&mut dev, NET, claim_op::TAKE), claim_status::DONE);
        assert_eq!(claim(&mut dev, GPU, 9), claim_status::REFUSED);
        assert_eq!(dev.display_request(), None);

        assert_eq!(claim(&mut dev, GPU, claim_op::TAKE), claim_status::WAITING);
        assert_eq!(dev.display_request(), Some(true));
        dev.answer_display(false);
        assert_eq!(dev.read(reg::CLAIM_STATUS + 3), claim_status::REFUSED);
        assert_eq!(dev.display_request(), None, "it stays the host's");

        claim(&mut dev, GPU, claim_op::TAKE);
        dev.answer_display(true);
        assert_eq!(dev.read(reg::CLAIM_STATUS + 3), claim_status::DONE);
        assert_eq!(dev.display_request(), None);
        assert_eq!(claim(&mut dev, GPU, claim_op::TAKE), claim_status::DONE);

        assert_eq!(
            claim(&mut dev, GPU, claim_op::RELEASE),
            claim_status::WAITING
        );
        assert_eq!(dev.display_request(), Some(false));
        dev.answer_display(true);

        // A reset takes it back too, and forgets a claim the host had not seen yet.
        claim(&mut dev, GPU, claim_op::TAKE);
        dev.answer_display(true);
        dev.reset();
        assert_eq!(dev.display_request(), Some(false));
        dev.answer_display(true);
        claim(&mut dev, GPU, claim_op::TAKE);
        dev.reset();
        assert_eq!(dev.display_request(), None);
    }

    #[test]
    fn pci_memory_can_be_had_outside_the_board() {
        let mut policy = Recorder::default();
        let mut dev = PciBridge::new(&mut policy);
        let dev = &mut dev;
        let map = |dev: &mut PciBridge, pci: u64, len: u32| {
            write_u32(dev, reg::DIRECT_PCI_HIGH, (pci >> 32) as u32);
            write_u32(dev, reg::DIRECT_PCI_LOW, pci as u32);
            write_u32(dev, reg::DIRECT_LEN, len);
            dev.write(reg::DIRECT_OP + 3, direct_op::MAP);
            read_u32(dev, reg::DIRECT_GUEST)
        };
        const HIGH: u64 = 0x40_0000_0000;
        assert_eq!(read_u32(dev, reg::FEATURES) & features::DIRECT, 0);
        assert_eq!(map(dev, HIGH, 0x1000_0000), 0, "not offered");

        dev.offer_direct(true);
        assert_ne!(read_u32(dev, reg::FEATURES) & features::DIRECT, 0);
        let guest = map(dev, HIGH, 0x1000_0000);
        assert_ne!(guest, 0);
        assert_eq!(read_u32(dev, reg::DIRECT_PCI_HIGH), 0x40);
        assert_eq!(read_u32(dev, reg::DIRECT_LEN), 0x1000_0000);
        assert!(dev.is_direct(guest) && dev.is_direct(guest + 0x0FFF_FFFF));
        assert!(!dev.is_direct(guest + 0x1000_0000) && !dev.is_direct(0));
        assert!(dev.takes_sized(guest));

        dev.write_sized(guest + 0x0FFF_FFFC, AccessWidth::W32, 0x1122_3344);
        dev.write(guest + 1, 0x55);
        let _ = dev.read_sized(guest + 2, AccessWidth::W16);
        // Nowhere, so nothing reaches the backend.
        assert_eq!(dev.read(guest + 0x1000_0000), 0xFF);
        dev.write(guest + 0x1000_0000, 1);

        dev.reset();
        assert!(!dev.is_direct(guest));
        assert_eq!(read_u32(dev, reg::DIRECT_GUEST), 0);
        assert_eq!(
            map(dev, HIGH, 0x1000_0000),
            guest,
            "a reset does not end the offer"
        );
        dev.write(reg::DIRECT_OP + 3, direct_op::CLEAR);
        assert!(!dev.is_direct(guest));
        assert_eq!(map(dev, HIGH, 0x1000_0000), guest);
        dev.offer_direct(false);
        assert!(!dev.is_direct(guest));
        assert_eq!(map(dev, HIGH, 0x1000_0000), 0);

        assert_eq!(policy.reads, [(HIGH + 2, AccessWidth::W16)]);
        let written = [
            (HIGH + 0x0FFF_FFFC, AccessWidth::W32, 0x4433_2211),
            (HIGH + 1, AccessWidth::W8, 0x55),
        ];
        assert_eq!(policy.writes, written);
    }

    #[test]
    fn a_driver_that_gives_the_display_back_leaves_no_messages() {
        with_msix_net(true, |dev| {
            dev.share_display(PciBridge::bdf(NET));
            write_u32(dev, reg::CLAIM_FUNCTION, NET);
            dev.write(reg::CLAIM_OP + 3, claim_op::TAKE);
            dev.answer_display(true);
            let ask = |dev: &mut PciBridge| msg(dev, msg_op::ALLOCATE_MSIX, 1 << 16 | 2, 0);
            assert_eq!(ask(dev), msg_status::OK);
            assert_eq!(msg(dev, msg_op::OPEN, 0, 0b11), msg_status::OK);
            dev.write(reg::CLAIM_OP + 3, claim_op::RELEASE);
            write_u32(dev, reg::MSG_TEST, 0b11);
            assert_eq!(read_u32(dev, reg::MSG_PENDING), 0, "nobody holds them");
            dev.answer_display(true);
            dev.write(reg::CLAIM_OP + 3, claim_op::TAKE);
            dev.answer_display(true);
            assert_eq!(ask(dev), msg_status::OK, "for the next driver");
        });
    }

    // ---- message interrupts ------------------------------------------------

    const NET: u32 = 1 << 15; // 00:01.0

    /// A bridge over the virtual bus with an MSI-X virtio-net, placed.
    fn with_msix_net(messages: bool, test: impl FnOnce(&mut PciBridge)) {
        let mut net_backend = NullNetBackend;
        let mut net = VirtioNetStub::new(&mut net_backend).with_msix();
        let mut slots = [VirtualSlot {
            bdf: Bdf {
                bus: 0,
                device: 1,
                function: 0,
            },
            device: &mut net,
        }];
        let mut bus = VirtualPciBus::new(&mut slots);
        if messages {
            bus = bus.with_messages();
        }
        assert!(bus.firmware_assign(0x2000_0000, 0x10_0000));
        test(&mut PciBridge::with_personality(
            &mut bus,
            Personality::PcieDisk,
        ));
    }

    fn msg(dev: &mut PciBridge, op: u8, count: u32, slots: u32) -> u8 {
        write_u32(dev, reg::MSG_FUNCTION, NET);
        write_u32(dev, reg::MSG_COUNT, count);
        write_u32(dev, reg::MSG_SLOTS, slots);
        dev.write(reg::MSG_OP + 3, op);
        dev.read(reg::MSG_STATUS + 3)
    }

    #[test]
    fn a_message_is_latched_masked_and_cleared_by_slot() {
        with_msix_net(true, |dev| {
            assert_ne!(read_u32(dev, reg::FEATURES) & features::MESSAGES, 0);
            assert_eq!(dev.read(reg::MSG_STATUS + 3), 0, "nothing asked yet");
            assert_eq!(
                msg(dev, msg_op::ALLOCATE_MSIX, 1 << 16 | 2, 0),
                msg_status::OK
            );
            assert_eq!(read_u32(dev, reg::MSG_SLOTS), 0b11);
            assert_eq!(msg(dev, msg_op::OPEN, 0, 0b11), msg_status::OK);

            // Slot 2 belongs to nobody.
            write_u32(dev, reg::MSG_TEST, 0b111);
            assert_eq!(read_u32(dev, reg::MSG_PENDING), 0b11);
            assert!(!dev.irq_pending(), "not enabled");
            write_u32(dev, reg::MSG_ENABLE, 0b10);
            assert!(dev.irq_pending());
            // Served, and again while it is served.
            write_u32(dev, reg::MSG_PENDING, 0b10);
            assert!(!dev.irq_pending());
            write_u32(dev, reg::MSG_TEST, 0b10);
            assert!(dev.irq_pending());

            // What is pending goes with the slots, and so does the mask.
            assert_eq!(msg(dev, msg_op::RELEASE, 0, 0), msg_status::OK);
            assert_eq!(read_u32(dev, reg::MSG_PENDING), 0);
            assert_eq!(read_u32(dev, reg::MSG_ENABLE), 0);
            assert!(!dev.irq_pending());
        });
    }

    #[test]
    fn reset_takes_the_messages_from_their_functions() {
        with_msix_net(true, |dev| {
            assert_eq!(
                msg(dev, msg_op::ALLOCATE_MSIX, 1 << 16 | 2, 0),
                msg_status::OK
            );
            assert_eq!(msg(dev, msg_op::OPEN, 0, 0b11), msg_status::OK);
            write_u32(dev, reg::MSG_ENABLE, 0b11);
            write_u32(dev, reg::MSG_TEST, 0b11);
            assert!(dev.irq_pending());

            dev.reset();
            assert!(!dev.irq_pending());
            for at in [reg::MSG_PENDING, reg::MSG_ENABLE, reg::MSG_SLOTS] {
                assert_eq!(read_u32(dev, at), 0);
            }
            write_u32(dev, reg::MSG_TEST, 0b11);
            assert_eq!(read_u32(dev, reg::MSG_PENDING), 0, "nobody holds them");
            // And they are there for the guest that starts next.
            assert_eq!(
                msg(dev, msg_op::ALLOCATE_MSIX, 1 << 16 | 2, 0),
                msg_status::OK
            );
            assert_eq!(read_u32(dev, reg::MSG_SLOTS), 0b11);
        });
    }

    #[test]
    fn the_guest_cannot_reach_the_msix_table_or_capability() {
        with_msix_net(true, |dev| {
            assert_eq!(
                msg(dev, msg_op::ALLOCATE_MSIX, 1 << 16 | 1, 0),
                msg_status::OK
            );
            let write = |dev: &mut PciBridge, offset: u16, value| {
                write_u32(dev, reg::CFG_DATA, value);
                stage_and_op(dev, pack_cfg_addr(0, 1, 0, offset), 4, 1);
            };
            let read = |dev: &mut PciBridge, offset: u16| {
                stage_and_op(dev, pack_cfg_addr(0, 1, 0, offset), 4, 0);
                read_u32(dev, reg::CFG_DATA)
            };
            let bar1 = read(dev, 0x14);
            write(dev, 0x14, 0x2008_0000);
            assert_eq!(read(dev, 0x14), bar1);
            let cap = read(dev, 0x84);
            assert_eq!(cap & 0xFF, 0x11);
            write(dev, 0x84, 0x8000_0000);
            assert_eq!(read(dev, 0x84), cap);

            write_u32(dev, reg::APERTURE_BASE, bar1);
            assert_eq!(
                dev.read_aperture_sized(0, AccessWidth::W32),
                0xFEE0_0000u32.swap_bytes()
            );
            dev.write_aperture_sized(0, AccessWidth::W32, 0);
            dev.write(APERTURE_BASE_OFFSET, 0);
            assert_eq!(
                dev.read_aperture_sized(0, AccessWidth::W32),
                0xFEE0_0000u32.swap_bytes()
            );
            assert_eq!(dev.refused_message_writes(), 4);
        });
    }

    #[test]
    fn requests_that_make_no_sense_say_so() {
        with_msix_net(true, |dev| {
            let invalid = Error::Invalid as u8;
            assert_eq!(msg(dev, 0, 1 << 16 | 1, 1), invalid);
            assert_eq!(msg(dev, 7, 1 << 16 | 1, 1), invalid);
            assert_eq!(msg(dev, msg_op::OPEN, 0, 1), invalid);
            assert_eq!(msg(dev, msg_op::ALLOCATE_MSIX, 0, 0), invalid);
            for function in [NET | 4, NET | 1 << 28] {
                write_u32(dev, reg::MSG_FUNCTION, function);
                write_u32(dev, reg::MSG_COUNT, 1 << 16 | 1);
                dev.write(reg::MSG_OP + 3, msg_op::ALLOCATE_MSIX);
                assert_eq!(dev.read(reg::MSG_STATUS + 3), invalid);
            }
            let no_msi = msg(dev, msg_op::ALLOCATE_MSI, 1 << 16 | 1, 0xFF);
            assert_eq!(no_msi, Error::NotSupported as u8);
            assert_eq!(read_u32(dev, reg::MSG_SLOTS), 0, "a failure gives none");
        });
    }

    /// `prometheus.library`, and any host that takes no messages.
    #[test]
    fn without_messages_nothing_changes() {
        with_msix_net(false, |dev| {
            assert_eq!(read_u32(dev, reg::FEATURES) & features::MESSAGES, 0);
            let status = msg(dev, msg_op::ALLOCATE_MSIX, 1 << 16 | 1, 0);
            assert_eq!(status, Error::NotSupported as u8);
            write_u32(dev, reg::MSG_ENABLE, u32::MAX);
            write_u32(dev, reg::MSG_TEST, u32::MAX);
            assert!(!dev.irq_pending());
        });
    }
}
