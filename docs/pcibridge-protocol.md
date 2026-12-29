# `pcibridge` register and config-cycle contract

**Status:** host side implemented (`crates/machine-core/src/pcibridge.rs`
over `crates/machine-core/src/pci.rs`), wired into
`MachineBus::with_pcibridge` and `machine-hosted`'s `--pcibridge` flag.
Stage 1 was the Zorro III shim that exposes a PCI configuration/BAR space
to the guest, proven by host-side enumeration tests — before any 68k
code, any `pci.library`, or any virtio-net driver existed. **This
document now also covers stage 2's own host-side landing**: the `INTx`
registers (`INTX_STATUS`/`INTX_ENABLE`/`INTX_TEST`, §4/§8) and sized
(word/long) aperture accesses (§5), both of which `docs/pci-library.md`'s
stage-2 library programs. The register contract below is what that
library programs; treat changes to it as breaking a published driver ABI.

Since then `pcie.library` programs it too, as product 7 with a board ROM (§1, `docs/pcie-library.md`), and the UEFI
board and `board-pc` put it in front of the PC's real bus, with messages (§8a), port I/O (§5b) and
the PS/2 ports.

**Context:** `docs/adr-0005-networking-virtio-behind-pci-library.md` (the
decision and staging this executes — read it first);
`docs/m68k-machine-proposal.md` §10.1–10.2 (the Prometheus/OpenPCI
contract stage 2 must honour, which constrains what this shim may look
like); `docs/device-ledger.md` (this board's row: permanent — the bus
grows more load-bearing over time, like AUTOCONFIG); `docs/
hostblk-protocol.md`, `docs/rtgboard-protocol.md`, `docs/
input-protocol.md` (the sibling documents whose shape and section
numbering this one follows).

---

## 1. Identity

One Zorro III AUTOCONFIG board:

| Field | Value |
|---|---|
| `er_Manufacturer` | `0x07DB` (2011) — the same NDK 3.2 `libraries/configregs.h` reserved "hacker" ID every native card here uses (`hostblk.rs`'s module docs carry the story of why `0xFFFF` was tried and rejected by real Kickstart 3.2.2). Still a stand-in: a real registered number is needed before this ships on hardware. |
| `er_Product` | `6` (Prometheus personality, the default) or `7` (`pcie` personality, `--pcibridge=pcie`) — see "Personalities" below. Distinct from `mirage` (`0`), `hostblk` (`1`), `fastram` (`2`), `input` (`3`), `rtgboard` (`4`) and `pktport` (`5`). |
| `er_Type` | `ERT_ZORROIII` (extended-table code 0 → 16 MB window, same as every other Zorro III board here) |
| `er_Flags` | `ERFF_ZORRO_III \| ERFF_EXTENDED` |
| `er_InitDiagVec` | `0` — no DiagArea. Stage 2's `pci.library` is disk-loaded first; whether it ever moves into a board ROM is that increment's decision, not this one's. |
| Window size | 16 MB: the register file in the first `0x500` bytes (`0x00`–`0x28` the original registers, `0x28`–`0x80` the host-layout registers of §4a, then slices and messages), the board ROM (pcie personality) at `0x1000`, drivers for that ROM to start at `0x100000` (`docs/boot-modules.md`), the BAR aperture as the upper 8 MB (`0x800000`–`0xFFFFFF`), and everything between them unimplemented board space (reads `0`, writes discarded) — room for the register file to grow, the same posture `rtgboard`'s register/VRAM split documents. |

### Personalities

One implementation, two AUTOCONFIG identities (`docs/pcie-library.md`
§9): product `6` is read by `prometheus.library`, product `7` by
`pcie.library`. Everything else — register file, `VERSION` (still `2`),
window, backend — is identical, and only one personality is attached per
machine (`MachineBus::with_pcibridge_personality` panics on a second
attach: both would share `INTX_ENABLE`, BAR assignment and ownership,
and two libraries read-modify-writing `INTX_ENABLE` can silently deafen
each other). A library started against the other personality's board
does not find its product and fails closed.

The pcie personality exists in two forms (`--pcibridge=pcie` and
`--pcibridge=pcie-disk`, `Personality::{Pcie, PcieDisk}`). Both are
product `7`; only the first carries a **board ROM**: `ERTF_DIAGVALID`,
`er_InitDiagVec = 0x1000`, and the DiagArea ROM
(`assets/pcie-rom/pcie-diagrom.bin`) served read-only byte-for-byte from
`0x1000` in the otherwise unimplemented gap between the register file
(`0x00`–`0x500`) and the aperture (`0x800000`). Writes there are discarded
and the other personalities serve nothing at those offsets. See
`docs/pcie-library.md` §10 for what the ROM does.

## 2. What backs the shim — the load-bearing decision

The design question this increment existed to settle: **what stands on
the host side of this card, given that the hosts differ in kind.**

- `machine-hosted` (the std runner driving m68k-rs directly) has **no
  real PCI bus at all**. Its backing must be a host-side *virtual* PCI
  topology.
- The bare-metal board crates (`board-qemu-virt` aarch64,
  `board-qemu-q35` x86-64) have **real ECAM** — a genuine PCIe root
  complex whose config space is a memory region, and real BARs behind
  it.

The answer is the `PciBackend` trait (`crates/machine-core/src/pci.rs`):
four methods — config read/write and memory-space read/write, each with
an explicit access width (1/2/4 bytes) — carrying register **values**
(correctly decoded integers), never byte images. The card is written
against the trait and does not know which backing it has; the board
layer decides, the same borrowed-backing philosophy as `hostblk`'s
`BlockDevice`, `pktport`'s `PacketBackend` and `rtgboard`'s mode
catalog.

**machine-hosted's backing** is `pci::VirtualPciBus`: a caller-owned
slot list of virtual devices (no allocator — machine-core is
`no_std`). The topology `--pcibridge` attaches is a root that looks
like what the real boards' ECAM will show: a host bridge at `00:00.0`
wearing QEMU's own root-complex identity (`1b36:0008`), and at
`00:01.0` a **config-space-complete modern virtio-net device** —
vendor/device `1af4:1041`, revision 1 (the virtio 1.x floor for
non-transitional devices), class `020000`, a 16 KiB 32-bit
non-prefetchable BAR0 with genuine sizing semantics, and the four
hand-encoded `virtio_pci_cap` capability structures
(COMMON/NOTIFY/ISR/DEVICE, `notify_off_multiplier` = 4) a real
capability walk expects. Through stage 2 its *function* was
deliberately absent — BAR reads answered all-ones, because enumeration
had to see a real-shaped device before stage 3 owned the rings.
**Stage 3 has since landed that function** (`docs/virtionet.md`): the
BAR now carries real feature negotiation, two virtqueues, a fixed MAC,
and a SANA-II driver (`virtionet.device`) driving it end to end.

**The real-ECAM backing is built (2026-12-09, `board-qemu-q35`).**
`machine_core::pci_ecam::EcamBackend` implements it over an `Mmio` seam
(the board's volatile accesses), with the ECAM base found from ACPI `MCFG`
(`machine_core::acpi`) rather than assumed, and a deliberately narrow
aperture door; `docs/pcie-library.md` §14 has the design, the allow-list
and what milestone 1 proved against QEMU's AHCI controllers. The virt
(aarch64) board is not wired yet. The mapping it implements, also carried
by the trait's own doc comment: a config access is one volatile load/store
of the requested width at

```text
ecam_base + (bus << 20 | device << 15 | function << 12 | offset)
```

and on a little-endian host (every board target this project has) the
loaded integer *is* the value the trait traffics in — no byte swap
anywhere on that path. `mem_read`/`mem_write` are raw loads/stores at
whatever address the board's memory map gives PCI memory space
(`u64`, so a host aperture above 4 GB — proposal §10.1's "host
apertures above 4 GB remapped" case — stays representable). BAR sizing
probes are ordinary config writes and reads, so nothing stage 2 needs
is outside the trait; the seam is demonstrably ECAM-backable without
being changed.

## 3. Byte order: where the Prometheus contract does and does not live

Proposal §10.1 commits stage 2 to prometheus.library's *actual*
byte-swap semantics, and ADR 0005 names getting that quietly wrong as
the black-screen class of bug in network form. This shim takes a
deliberately clean position underneath that obligation:

- The `PciBackend` trait carries **values with explicit widths**. On
  the trait there is nothing to swap: PCI config space is defined
  little-endian, both host architectures are little-endian, and a
  same-width load already decodes it.
- The card's registers use the same big-endian byte-lane idiom as
  every sibling card (§4), so a 68k `move.l` from `CFG_DATA` yields
  the correctly decoded value directly. A config read of
  `00:01.0` offset `0` through this card gives `$10411AF4`
  (device `<<16 |` vendor) — a value, with no address-invariance
  puzzle in the middle.
- The **Prometheus presentation** — whatever mixture of swapped
  accessors, address-invariant BAR windows and era-faithful quirks the
  real library exhibits — is stage 2's contract with its drivers,
  implemented in the library's own accessor functions. A library
  handed values plus explicit widths can present *any* byte-order
  contract to its callers, including a warts-and-all one; what it
  cannot do is recover information a lossy contract discarded. That is
  why the shim traffics in values: it is the presentation-neutral form.

The one place address-invariance genuinely appears in this increment is
the BAR aperture (§5): byte `k` of the aperture is byte
`APERTURE_BASE + k` of PCI memory space, which is exactly the
address-invariant window a real Prometheus bridge gives onto a card's
memory — a big-endian CPU doing multi-byte loads through it sees
little-endian device registers byte-swapped, and it is the *driver's*
(stage 2/3's) job to swap, exactly as on the real bridge.

## 4. Register map

Same idiom `hostblk.rs`/`input.rs`/`rtgboard.rs` established: one hot
byte per 4-byte-aligned slot, `u32` registers as four big-endian byte
lanes, single-byte registers hot at `offset+3` from the 68k side.
Anything not listed reads `0` and discards writes.

| Offset | Register | Width | Access | Notes |
|---|---|---|---|---|
| `0x00` | `VERSION` | u32 | R | protocol version. `1` was stage 1 (no INTx, byte-granular aperture only). `2` is stage 2 (this document, current): a stage-2 guest library refuses any other value — a deliberate breaking bump (`docs/pci-library.md` §2) |
| `0x04` | `CFG_ADDR` | u32 | RW | ECAM-style target: bits 27–20 bus, 19–15 device, 14–12 function, 11–0 offset into the 4 KB config space. Bits 31–28 reserved, must be zero (checked at `CFG_OP` time — the register itself is plain scratch) |
| `0x08` | `CFG_WIDTH` | byte | RW | access size in bytes: `1`, `2` or `4` (validated at `CFG_OP` time) |
| `0x0C` | `CFG_DATA` | u32 | RW | staged write data / latched read result. Value semantics (§3); a 1- or 2-byte read latches into the low bits with the high bits zero |
| `0x10` | `CFG_OP` | byte | W | `0` = config read (result → `CFG_DATA`), `1` = config write (of `CFG_DATA`). Synchronous: the cycle completes within the write itself, like `rtgboard`'s `COMMIT` |
| `0x14` | `CFG_STATUS` | byte | RW | write-1-to-clear, ungated; bit 0 = `REJECTED`, bit 1 = `COMPLETED`, mutually exclusive per op |
| `0x18` | `APERTURE_BASE` | u32 | RW | PCI memory-space address the BAR aperture maps to. Plain scratch — takes effect on the next aperture access, no commit step |
| `0x1C` | `INTX_STATUS` | u32 | R | live `INTA`–`INTD` line levels (bits 0–3) ORed with `INTX_TEST`'s own bits, recomputed on every read — never stored, never latched (§8). Writes discarded |
| `0x20` | `INTX_ENABLE` | u32 | RW | mask of which `INTX_STATUS` bits assert `INT2`; only bits 0–3 are writable, the rest always read `0` and discard writes (§8) |
| `0x24` | `INTX_TEST` | u32 | RW | diagnostic line assertion ORed straight into `INTX_STATUS`, so the `INTx`-to-`INT2` routing is provable before any device has real function logic; only bits 0–3 are writable (§8) |
| `0x28` | `FEATURES` | u32 | R | what the host has decided about PCI memory and DMA — bit 0 `HOST_WINDOW`, bit 1 `BARS_PREASSIGNED`, bit 2 `DMA_MAP` (§4a); bit 3 `SLICES`, which this card always sets (§5a); bit 4 `MESSAGES` (§8a), bit 5 `PORTS` (§5b), bit 6 `CLAIMS` (§8b), bit 7 `DIRECT` (§5c). **Reads `0` on a card or host that does not implement it**, which is the legacy contract |
| `0x2C` | `WINDOW_BASE` | u32 | R | base of the PCI memory window the guest may use (valid with `HOST_WINDOW`) |
| `0x30` | `WINDOW_LEN` | u32 | R | its length, clipped so `base + len <= 2^32` |
| `0x34` | `DMA_COUNT` | u32 | R | number of valid `DMA_TABLE` entries (`0` unless `DMA_MAP`) |
| `0x40`–`0x7F` | `DMA_TABLE` | 4 × 16 B | R | per RAM region: `guest_base`, `len`, `bus_base_hi`, `bus_base_lo` (u32 each, big-endian lanes) |
| `0x80` | `SLICE_CONTROL` | byte | RW | bit 0: the aperture is sliced (§5a). `0` at reset — the banked aperture of §5. Other bits read `0` |
| `0x84` | `SLICE_COUNT` | u32 | R | number of slices, `128` (each `0x10000` bytes, 64 KB). `16` of 512 KB before 2026-12-25 |
| `0x90` | `MSG_FUNCTION` | u32 | RW | the function the next `MSG_OP` is about, folded like `CFG_ADDR` with offset 0 (§8a) |
| `0x94` | `MSG_COUNT` | u32 | RW | vectors to allocate: least in bits 31–16, most in bits 15–0 |
| `0x98` | `MSG_SLOTS` | u32 | RW | the slots an allocation gave, one bit each, or those to open or close |
| `0x9C` | `MSG_OP` | byte | W | does the operation, at once, like `CFG_OP`. Reads `0` |
| `0xA0` | `MSG_STATUS` | byte | R | how the last `MSG_OP` went; `0` if there was none |
| `0xA4` | `MSG_PENDING` | u32 | RW | slots whose message has come. Write 1 to clear |
| `0xA8` | `MSG_ENABLE` | u32 | RW | which `MSG_PENDING` bits assert `INT2` |
| `0xAC` | `MSG_TEST` | u32 | W | diagnostic: a 1 acts like a message for that slot, if a function holds it. Reads `0` |
| `0xB0` | `CLAIM_FUNCTION` | u32 | RW | the function the next `CLAIM_OP` is about, folded like `MSG_FUNCTION` (§8b) |
| `0xB4` | `CLAIM_OP` | byte | W | `1`: a driver takes the function, `2`: it gives it back. Reads `0` |
| `0xB8` | `CLAIM_STATUS` | byte | R | `1`: the host is not done yet, `2`: done, `3`: refused; `0` if nothing was asked |
| `0xC0` | `DIRECT_PCI_HIGH` | u32 | RW | the PCI address that the next `DIRECT_OP` is about, bits 63–32 (§5c) |
| `0xC4` | `DIRECT_PCI_LOW` | u32 | RW | its bits 31–0 |
| `0xC8` | `DIRECT_LEN` | u32 | RW | how many bytes |
| `0xCC` | `DIRECT_OP` | byte | W | `1`: map them, `2`: forget all that are mapped. Reads `0` |
| `0xD0` | `DIRECT_GUEST` | u32 | R | the 68k's address for what was mapped last, `0` if it was refused |
| `0x100`–`0x4FF` | `SLICE_TABLE` | 128 × 8 B | RW | per slice: `base_hi`, `base_lo` (u32 each, big-endian lanes), the 64-bit PCI address the slice starts at. Byte-writable; takes effect on the next aperture access |
| `0x400000`–`0x40FFFF` | port window | — | RW (byte, word, long) | PCI I/O space, with `PORTS` (§5b) |
| `0x800000`–`0xFFFFFF` | BAR aperture | — | RW (byte, word, long — §5) | 8 MB banked window into PCI memory space (§5) |

Driver-side (stage 2) config-cycle shape:

```
CFG_ADDR   = bus<<20 | dev<<15 | fn<<12 | offset;
CFG_WIDTH  = 4;
CFG_OP     = 0;                    /* read */
if (CFG_STATUS & STATUS_COMPLETED)
    value = CFG_DATA;              /* $FFFFFFFF == nothing answered (§6) */
CFG_STATUS = 0xFF;                 /* write-1-to-clear, ungated */
```

### 4a. Host layout and DMA map (M2)

Three questions a guest library cannot answer for itself on a *real* bus,
answered read-only by the host (`docs/pcie-library.md` §14). All of it
reads `0` on a host that says nothing, and `VERSION` stays `2`, so a library
that never looks is unaffected. Both of ours look (`prometheus.library` since 3.1).

- **`HOST_WINDOW`** — `WINDOW_BASE`/`WINDOW_LEN` name the PCI memory window
  BARs must live in. Without it the guest uses its own fixed region
  (`0x20000000`, 8 MB), which is only valid on a bus the host fully
  simulates: on q35 that address is RAM.
- **`BARS_PREASSIGNED`** — firmware has already placed every BAR inside the
  window and enabled decoding; the guest must keep those addresses (it may
  still size a BAR to learn its length, restoring it afterwards).
- **`DMA_MAP`** — a device's bus address for RAM is *not* the guest address.
  `DMA_TABLE` lists, per RAM region (chip RAM; fast RAM at wherever
  AUTOCONFIG placed it), `guest_base`, `len` and the 64-bit `bus_base`:
  address `a` in the region is at `bus_base + (a - guest_base)`. The guest
  translates through it before giving any RAM address to a bus master, and
  must refuse (not truncate) a bus address a device cannot express. The
  table is derived from the RAM the machine really has; which `bus_base` is
  right is the **backend's** knowledge (`PciBackend::dma_bus_base`): a
  real ECAM bus returns the buffer's host physical address, a virtual one
  whatever it simulates (`VirtualPciBus::with_dma_offset`).

With one bank (`APERTURE_BASE`, §5) every BAR the guest maps must sit in
one 8 MB stretch of 32-bit PCI space. A real bus does not oblige: firmware
spreads BARs over its window and puts 64-bit prefetchable BARs above
4 GiB (QEMU's virtio devices: their register BAR at `0x80_0000_0000` on
ARM, `0xC0_0000_0000` on q35). The slices of §5a answer that. BARs bigger
than a slice run, or bigger than the aperture (a 16 MB VGA BAR),
go outside the board (§5c).

## 5. The BAR aperture: banked, address-invariant, byte-granular

The upper 8 MB of the window is a movable pane onto PCI memory space:
an access at window offset `0x800000 + k` becomes a PCI memory-space
access at `APERTURE_BASE + k` (unsigned 64-bit arithmetic; two 32-bit
values, so the sum cannot overflow). Banking via `APERTURE_BASE` is the
same reason the real Prometheus banks a small Zorro window into 4 GB of
PCI space: the window is a scarce resource, the space behind it is not.

Two properties recorded now so stage 2/3 build on them knowingly:

- **Address-invariant** (§3): aperture byte `k` is PCI byte
  `APERTURE_BASE + k`. Multi-byte loads by the big-endian CPU see
  little-endian device registers swapped; the driver swaps, as on real
  Prometheus/AmigaPCI hardware.
- **Sized accesses landed (stage 2).** A byte access still reaches the
  backend as a single 1-byte access, unchanged from stage 1. A
  naturally-aligned word or long access lying entirely within the
  aperture now reaches the backend as a single access of that width
  instead — `PciBridge::read_aperture_sized`/`write_aperture_sized`,
  called from `MachineBus::read_word`/`read_long`/`write_word`/
  `write_long` ahead of the ordinary byte-decomposition fallback that
  still handles everything else (a misaligned aperture access, or any
  access to the register file). Byte lanes are preserved at every width:
  `PciBackend::mem_read`/`mem_write` traffic in little-endian-decoded
  values, so the card byte-lane-swaps in both directions to reconcile
  that with its own big-endian register presentation, and the result is
  address-invariant — a sized access sees byte-for-byte what the
  equivalent byte-by-byte accesses would have produced. Virtio's modern
  spec requires drivers to access fields with their natural width; this
  is what lets stage 3 do that once it drives real ring registers
  through this aperture.

Nothing in this increment allocates BAR addresses. Stage 2's library
owns BAR assignment (proposal §10.1: 32-bit BARs, host assigner
allocating below the Zorro III window); this increment only proves the
probe-and-size machinery it will use.

## 5a. Aperture slices

With bit 0 of `SLICE_CONTROL` set, the aperture is `SLICE_COUNT` equal
slices of `SLICE_BYTES = 0x10000` (64 KB) instead of one bank: aperture
offset `k` reaches PCI address `SLICE_TABLE[k / SLICE_BYTES] + k %
SLICE_BYTES`, where the table entry is the full 64-bit `base_hi:base_lo`.
`APERTURE_BASE` is ignored while slicing is on, and keeps its value for
when it goes off. The guest's `RESET` clears both, like every register here
(`warm-reset.md`), but a library can also be started twice without one, so one that
uses the bank on a card with `SLICES` writes `SLICE_CONTROL = 0` first, as
`pcie.library` does. The sum is checked: an access whose address would pass
`2^64 - 1` reaches nothing — reads return all-ones at the access width,
writes are discarded. Everything else in §5 holds per slice: address
invariance, byte lanes, natural-width sized accesses (a sized access lies
in one slice, since slices are a multiple of every access width).

What the guest does with it (`docs/pcie-library.md` §14.3): each BAR the
library maps gets a run of consecutive slices whose bases are consecutive
64 KB steps from the BAR's address rounded down, so a BAR anywhere in
64-bit space, and BARs scattered across firmware's window, are all
reachable at once. The CPU address of BAR byte `b` is then aperture base +
`slice * SLICE_BYTES + (bar_address % SLICE_BYTES) + b`.

The card advertises `SLICES` whatever the backend: slicing is the card's
own address decoding, not a statement about the bus behind it, and on a
backend whose memory space is all 32-bit it is merely a more flexible
bank. A library that never sets `SLICE_CONTROL` (`prometheus.library` on a simulated bus, or
`pcie.library` on a card without the bit) sees exactly §5.

**Count and size are the card's to say**: a library takes them from `SLICE_COUNT`, and
one that cannot track so many must not slice. They were 16 of 512 KB until 2026-12-25. Behind
bridges, whose windows begin at whole megabytes, every card needs a slice of its own for a few KB of
registers: in QEMU, with 16 more cards behind root ports, the network card got none and did not work.
`prometheus.library` before 3.4 stops at 16, says so, and has no BARs on such a card.

## 5b. The port window

With `FEATURES` bit 5 `PORTS`, byte `k` of the 64 KB at `0x400000` is port `k` of PCI I/O
space. It is not banked. Widths and byte order are the aperture's (§5): an aligned word or
long is one access of that width, and the driver swaps. Without the bit it reads `0` and
discards writes, as before.

**The guest reaches only the ports of its own functions' I/O BARs.** Any other port reads
all-ones and discards writes, and nothing reaches the hardware. On a PC the rest of that space
is the host's: interrupt controllers, power management, the reset port, a second way
into config space. The root bridge's range, which is the measure for memory (§5), would let
the guest at some of those. So the UEFI board sizes the I/O BARs once, after it has divided
the bus between host and guest (`EcamBackend::set_ports`), and:

- the two ports of the PC's PS/2 controller, `0x60` and `0x64`, are the exception, with `ps2 = guest` on
  the UEFI board (`docs/ps2.md`). `PORTS` does not tell of them; the device tree does. Bytes only. Its
  interrupt is on `INT2` with the others and has no bit in the registers here: the controller's own
  configuration byte turns it on, and its status port tells of it;
- a function the host keeps, a bridge, and anything off the guest's bus give no ports;
- no BAR below port `0x1000` counts, where a PC's own devices are;
- a guest that moves such a BAR loses the use of it, and gains no other port. The guest's
  `RESET` puts it back, and its decoding;
- there is room for 64 of them. The guest is not told of one too many, only the log, and
  its function has no I/O decoding after a `RESET`.

It says in the log which BARs those are. **On x86 only**: an ARM host maps I/O space into
memory, at an address that its firmware names. The backend asks the board for two functions,
a read and a write (`HostPorts`), so that is what ARM would add. The hosted runner's simulated bus
has no ports.

The register file now runs to `0x4FF`; everything up to the aperture at
`0x800000` that is not listed in §4 still reads `0` and discards writes.

## 5c. PCI memory outside the board

A graphics card can have 16 MB of registers and 256 MB of memory, and the aperture is 8 MB. With `DIRECT` in
`FEATURES` the guest can have such a range in its own address space, beside the board:

```
DIRECT_PCI_HIGH = 0x40; DIRECT_PCI_LOW = 0; DIRECT_LEN = 0x10000000;
DIRECT_OP = 1;
address = DIRECT_GUEST;                 /* 0: refused */
```

- **The card chooses the place**, above 2 GB, where neither Zorro III boards nor fast RAM go: at the range's PCI address
  if that is there and free, elsewhere otherwise. The guest takes what it is told.
- **Not as a larger board:** that would have to be as large as the largest card's memory, at a power of two, in the 1 GB that
  Kickstart has for all boards.
- Ranges are whole 64 KB, at most 32 of them, and end at or below `$FFEF0000`: what is above is for a PowerPC (`powerpc-library-notes.md` §3). A range within one that is there already gets no new one. `RESET` forgets them.
- Widths and byte order are the aperture's (§5), and what is not in the host's windows reads as all-ones there too.
- **A write there does not ask for interrupts at once,** as one to the aperture does: that can mean to read the config space of
  every function, and took 1.4 µs for each pixel. A card's interrupt is seen on the next raster line.
- **If a board is placed above 2 GB** after all, the board answers, the bit goes, and so do the ranges.

**The guest has to tell its system.** No board announces these addresses, and what sets up the MMU does not know them
(`pcie-library.md` §14.9).

## 6. Config cycles: what `CFG_OP` checks, in order

A write to `CFG_OP`'s hot byte validates and executes, or rejects, on
the **first** failure — never a partial effect, never a panic. On
rejection `CFG_DATA` is untouched (structurally: no code path writes it
before every check passes).

1. **Unknown op.** The value written must be `0` (read) or `1` (write).
2. **Reserved address bits.** `CFG_ADDR` bits 31–28 must be zero — a
   guest setting them is using addressing this version does not define.
3. **Unknown width.** `CFG_WIDTH` must be `1`, `2` or `4`.
4. **Misalignment.** The 12-bit offset must be width-aligned. (Within a
   4 KB space, alignment also guarantees the access cannot cross the
   config-space boundary, so there is no separate range check to get
   wrong.)

Everything that passes validation **completes**, including a cycle
addressed at nothing: an absent bus/device/function reads **all-ones**
(`$FFFFFFFF` for width 4) with `COMPLETED` set — real PCI master-abort
semantics, and deliberately *not* a `REJECTED`. All-ones **is** the
signal enumeration uses to discover absence; a shim that turned it into
an error would be inventing a distinction real hardware does not make,
and stage 2's library (which must behave like a real bridge's) could
not use it.

## 7. Hostile input, beyond `CFG_OP`

- Out-of-range `device` (≥ 32) or `function` (≥ 8) values are
  representable in `CFG_ADDR`'s bit fields by construction (5 and 3
  bits respectively) — there is no way to express an invalid one.
  A `Bdf` no device answers reads all-ones per §6.
- Aperture accesses are bounds-free by construction: any offset in the
  8 MB pane maps to a well-defined 64-bit PCI address, and an address
  nothing claims reads all-ones/discards through the backend's own
  contract. The card performs no address arithmetic that can wrap
  (`u64` sum of two zero-extended `u32`s).
- The virtual topology behind machine-hosted fails closed in the same
  way at its own layer: absent slots all-ones; config offsets
  `0x100..0x1000` present but empty (read `0`, the PCIe "no extended
  capabilities" answer `pcie.library` needs — `docs/pcie-library.md`
  §6.3; writes discarded); offsets past 4 KB, or an access straddling
  `0x100`/`0x1000`, all-ones. No device models extended capabilities
  yet. Containment math `checked_sub`-based so a hostile BAR
  window near `u64::MAX` cannot wrap into matching.
- Writes to read-only registers (`VERSION`), reserved slots, and the
  unimplemented gap are discarded; reads of write-only slots
  (`CFG_OP`) return `0`.

## 8. `INTx` onto `INT2` (stage 2)

Config cycles remain synchronous (§6, unchanged): the result is in
`CFG_STATUS`/`CFG_DATA` before the instruction after the `CFG_OP` write
executes, so there was never anything for INT2 to announce *there*. But
a PCI device's own `INTx` line is genuinely asynchronous — real hardware
raises it whenever a function's own logic decides to, with no CPU access
involved — and this card's stage-2 job is to make that visible to the
guest and route it onto Zorro's shared `INT2` pin, per proposal §10.1's
contract (INTA–D ORed onto INT2, level-triggered, shared-server
discipline, drivers poll their device).

**The backend side.** `PciBackend` gained a defaulted
`intx_levels(&mut self) -> u32` (bits 0–3 = live INTA–INTD levels,
default `0` so a real-ECAM implementation keeps compiling unchanged
until its own board crate wires up whatever hardware INTx-status
register its root complex exposes; the UEFI board's is
`docs/pcie-library.md` §14 and §14.7). `PciDevice` gained a defaulted
`intx_level(&self) -> bool` (default `false` — every function-less
device in this file, `HostBridge` and the virtio-net stub, keeps it).
`VirtualPciBus::intx_levels` combines the two: for every device
currently asserting, it reads that device's own `Interrupt Pin` config
byte (offset `0x3D`; `0` = "uses no legacy interrupt pin", so it never
contributes a bit regardless of assertion) and ORs a bit onto the line
that pin names.

**The card side.** `INTX_STATUS` is not stored state at all — every
read recomputes `backend.intx_levels() | INTX_TEST`, live, the instant
it is read. This is what "level-triggered" means concretely here: the
register tracks the line's *current* condition, with no write-1-to-clear
and no edge to lose, unlike `CFG_STATUS` just above it in the register
map. `INTX_ENABLE` is the mask a driver sets (`Prm_AddIntServer`,
`docs/pci-library.md` §5) to unmask the line(s) it services.
`PciBridge::irq_pending()` is `(INTX_STATUS & INTX_ENABLE) != 0`,
computed fresh on every call — `MachineBus` polls it after every
register write that could change the answer (`INTX_ENABLE`/`INTX_TEST`
writes, and, indirectly, a config-cycle write that changes a device's
own asserted state) and once per raster line besides (the same grain
`MachineBus::tick` runs MIRAGE's and `hostblk`'s engines at,
`docs/bus-fast-path-plan.md` step 4.1), because
`PciBackend::intx_levels()` can change with no register write at all --
**stage 3's virtio-net ISR now does exactly that**, raising/lowering it
from its own function logic (`docs/virtionet.md`). The chipset's own
shared `INT2` (`PORTS`) latch is unaffected by this liveness, though:
like every other card on this bus, it stays asserted until the driver
acknowledges it via `INTREQ`, even once the underlying condition has
already cleared.

**`INTX_TEST`'s role.** Through stage 2, with no device having real
function logic yet (the virtio-net stub answered all-ones behind every
BAR — §2), there was nothing else that could exercise the INTA–D-to-INT2
wiring end to end. `INTX_TEST` is a diagnostic assertion source ORed
into `INTX_STATUS` alongside whatever the backend itself reports,
indistinguishable to a driver from a real device's line — deliberately:
**stage 3's virtio-net ISR has since landed as a second, real source**
of asserted bits (`docs/virtionet.md`'s one-shot "device INTx via INT2"
marker) without changing anything else about the contract (`docs/
pci-library.md` §6's probe-tool step 4 still exercises `INTX_TEST`
itself, unaffected).

## 8a. Messages onto `INT2` (MSI and MSI-X)

A PCI function with MSI or MSI-X interrupts by writing a value to an address.
Here the **host** picks both and programs the function (`machine-core`'s
`msi.rs`); the guest only learns that a message came. The guest never sees the
address in a register of this card, and cannot aim a function's messages
through one.

**When.** `FEATURES` bit 4, `MESSAGES`, is set if the backend can take messages
(`PciBackend::message_target`). Without it every `MSG_OP` answers
`NOT_SUPPORTED` and the other registers do nothing. `VERSION` stays 2:
`prometheus.library` never looks here. The UEFI board takes
messages on x86 (`docs/pcie-library.md` §14.4), and the hosted runner's virtual
bus with `--pcibridge-msix`. The UEFI board on ARM does not yet.

**Slots.** There are 32, shared by all functions, each one bit in the registers
below. A function's vector *n* is its *n*-th lowest slot. A driver that asks for
many gets them while they last, and leaves fewer for the others.

**Operations** (`MSG_OP`):

| Value | Name | Does |
|---|---|---|
| 1 | `ALLOCATE_MSIX` | gives `MSG_FUNCTION` between least and most `MSG_COUNT` slots, programs its table, leaves all vectors masked and MSI-X off. `MSG_SLOTS` = the slots, or `0` on failure |
| 2 | `ALLOCATE_MSI` | the same with MSI: a power of two, in one aligned block |
| 3 | `OPEN` | lets the function send the messages in `MSG_SLOTS`, which it must hold. Turns its INTx off |
| 4 | `CLOSE` | masks them at the function, if it can (MSI often cannot; `MSG_ENABLE` always works) |
| 5 | `RELEASE` | turns the function's messages off, restores its INTx setting and frees the slots, with their pending and enable bits |
| 6 | `RELEASE_ALL` | releases every function; `MSG_FUNCTION` is not used. A library asks this when it starts, as a reset guest has forgotten what it held |

**Results** (`MSG_STATUS`): 1 `OK`, 2 `INVALID`, 3 `NOT_SUPPORTED`, 4
`NO_DEVICE`, 5 `NO_MEMORY` (not enough slots, or vectors in the function), 6
`BUSY` (it holds slots, or sends messages already), 7 `IO` (it did not take a
write, or cannot be read). Every write is read back. After an `IO` the function
may still hold its slots, and does until a `RELEASE` succeeds, which needs its
messages to be seen to be off.

**Serving.** A message is an edge, not a level, so it is latched in
`MSG_PENDING`. The server clears the bit **before** it calls the driver: a
message that comes while the driver runs sets the bit again, and `INT2` with it.
Clearing afterwards would lose it. A pending slot that `MSG_ENABLE` masks waits.
Several messages for a slot that is already pending are one. As with INTx, the
chipset's `PORTS` request stays set until the guest clears `INTREQ`; if a
message still waits then, it is set again at once.

**A warm reboot** releases every function and clears these registers, as it does
`INTX_ENABLE` (`warm-reset.md`). A library that starts still asks `RELEASE_ALL`: the
one before it may have gone without a `RESET`.

**What the guest may not write.** While `MESSAGES` is set, config writes to any
function's MSI or MSI-X capability are dropped. While a function holds MSI-X
slots, so are writes to its BARs and, through the aperture, to its vector table
and pending bits. The card counts what it dropped (`--inspect` shows it). This
stops a driver's mistakes. It does not contain a hostile driver: any function
that masters the bus can be told to write anywhere, as there is no IOMMU.

**Not checked here:** that the vector table ends within its BAR. The library has
the BAR sizes and checks it; to ask a live function, the host would have to move
its BARs.

**For another host:** a backend supplies `message_target`, an
address and 32 consecutive values, and `take_messages`, which slots were hit.
On x86 that is a local APIC and 32 vectors; an ARM GICv2m frame has the same
shape. Everything above is common.

## 8b. A function that the host uses until a driver claims it

With `CLAIMS` in `FEATURES` the host is drawing on one of the functions that the guest sees. A driver must not
touch that one before the host has let go, so the guest's library asks when a driver becomes the owner:

```
CLAIM_FUNCTION = bus<<20 | dev<<15 | fn<<12;
CLAIM_OP       = 1;                     /* 2 when the owner gives it up */
while (CLAIM_STATUS == 1)
    ;
owned = CLAIM_STATUS == 2;
```

The library asks for every function and need not know which one it is: for any other the answer is `2` at once.
Unlike the rest of this card the operation is not over within the write. The host's loop does it between two runs of the 68k
(`PciBridge::display_request`, `answer_display`), so the guest may wait with multitasking off.

After `RESET` the function is the host's again without being asked, and the host loop has it back when it next runs.
Until a claim, nothing the guest does to its config space stops the function, and nor does `RESET`: the host is using it
(`PciBackend::shield`). Of all writes only those to its command register arrive, and there not what would turn off memory, ports or bus mastering. Sizing
works all the same: when ones are written to a BAR, the host does it at once, and the register reads what came of it.

`prometheus.library` does not ask, so a host must not set `CLAIMS` with that personality.

## 9. Verification

*(Filled in as the increments land; see the test names for the actual
evidence.)*

Unit tests in `pci.rs` prove the backing layer: enumeration reads at
every width, absent-`Bdf` master-abort all-ones, the BAR sizing probe
exact (`0xFFFFC000` for 16 KiB), low BAR bits genuinely unwritable,
COMMAND writable-bits mask, the four-capability virtio chain walked the
way a real driver walks it, memory-space routing gated on COMMAND
memory-enable, containment math that cannot wrap at `u64::MAX`, and
(stage 2) `VirtualPciBus::intx_levels`'s pin routing:
`an_asserted_device_ors_its_line_onto_the_bit_its_pin_names`,
`pin_zero_never_asserts_regardless_of_intx_level`,
`multiple_devices_on_the_same_pin_or_onto_one_bit`,
`deasserting_every_device_on_a_line_clears_it`.

Unit tests in `pcibridge.rs` prove the guest-visible contract: full
config read/write cycles through the register file at all three widths,
BAR sizing through the card's own registers, every `CFG_OP` rejection
case with `CFG_DATA` untouched and recovery after a `W1C` clear,
absent-device cycles completing with all-ones, and the aperture
round-trip against a device with a programmed BAR. Stage 2 adds:
`version_reads_two`; `intx_enable_and_test_only_keep_their_low_nibble`;
`intx_registers_only_expose_their_low_order_lane`;
`intx_status_tracks_the_backend_live_with_no_latching` (assert, read,
deassert, read again — no write-1-to-clear needed);
`irq_pending_is_true_only_while_status_and_enable_are_both_nonzero`;
and the sized-aperture proof —
`a_sized_word_aperture_read_equals_the_byte_composed_read_as_one_backend_access`,
`a_sized_word_aperture_read_reaches_the_backend_as_one_width_2_access`,
`a_sized_long_aperture_read_reaches_the_backend_as_one_width_4_access`
(the instrumented `TestMemDevice::read_count` is the positive evidence
that exactly one sized backend access happened, not several byte-wide
ones), and `a_sized_aperture_write_round_trips_through_the_swap`.

Bus-level tests in `lib.rs` prove it on the real bus: enumeration
walked entirely through `read_byte`/`write_byte` against the card's
AUTOCONFIG-assigned placement, and coexistence — the full native chain
(`hostblk`, `input`, `rtgboard`, `fastram`, `pktport`) placed
byte-identically with and without this board attached last. Stage 2
adds `pcibridge_intx_test_is_observable_through_the_register_file_and_
raises_int2`: `INTX_TEST` asserted and deasserted purely through
`read_byte`/`write_byte`, `INTX_STATUS` tracking it live, `INTX_ENABLE`
gating `pending_irq_level` (reporting `2`, `PORTS`'s level), and the
chipset's own `INTREQ` acknowledgement behaving exactly as it does for
every other card sharing that line.

§8a adds tests in `msi.rs` (both kinds, counts, failed writes, overlaps, the
write guards), in `pci.rs` (the card's MSI-X, with pending bits while masked),
in `pcibridge.rs` (the registers) and in `lib.rs`
(`a_waiting_message_raises_int2_again_when_the_request_is_cleared`). Its
real-ROM proofs are in `docs/pcie-library.md` §8.5.

Real-ROM verification (2026-09-15):
`kickstart_3_2_2_a1200_configures_the_pcibridge_board`
(`crates/machine-hosted/tests/real_rom.rs`) boots the real Kickstart
3.2.2 A1200 ROM with `--pcibridge --inspect` and confirms
`expansion.library` itself configured the board — positive evidence,
not absence-of-complaint. Measured: AUTOCONFIG placed the board at
`$50000000` (last in the chain, after fast RAM's own Zorro III board,
per the deliberate attach-last ordering `run.rs` documents), and the
guest's own `ConfigDev` for it was found at chip RAM `$000018A0` with
`er_Type $80`, `cd_BoardAddr $50000000`, `cd_BoardSize $01000000` —
Kickstart's own record agreeing with our bus's, with the
healthy-`ExecBase` guard (`$4000089C`) intact. The cheap real-ROM
baselines (`kickstart_3_2_2_a1200`, the introspection test, the
boot-screen screenshot, the AROS boot screen) all re-ran green
alongside it.

**Stage 3 verification (2026-09-15)** lives with the virtio-net
function itself: `docs/virtionet.md` §9 carries the full list, in
particular `kickstart_3_2_2_a1200_pciprobe_proves_the_prometheus_
library_api` re-proven against a *live* device behind BAR0 (two
amended checks, `docs/pci-library.md` §6) and
`kickstart_3_2_2_a1200_virtionet_first_packet_round_trip`, the
first-packet proof: driver `DevInit` through `DRIVER_OK`, one
transmitted frame asserted byte for byte, the device's own `INTx`
observed through this exact INT2 path (the one-shot marker `INTX_TEST`
could never produce), and a completed `CMD_READ`.

## 10. What this increment does not include

- **No `pci.library`, no 68k code of any kind, from this document's own
  increment.** `docs/pci-library.md` is where the Prometheus-compatible
  library that programs this contract (including stage 2's own
  additions above) is specified; its conformance obligations (the
  *actual* byte-swap presentation, `GetDMAAddress()`, `CacheClearE()`
  mapping) are that document's, not this one's.
- **No BAR allocation.** The shim proves sizing works; the library owns
  assignment policy (32-bit, below the Zorro III window).
- **Interrupts landed (§8).** `INTx`-to-`INT2` is fully wired and
  provable end to end via `INTX_TEST` since stage 2; stage 3 added a
  second, real source (the virtio-net function's own ISR, §8's own
  amendment), still through the identical routing.
- **Sized aperture accesses landed (§5).** Word/long accesses lying
  entirely within the aperture and naturally aligned now reach the
  backend as a single sized access; everything else (misaligned, or the
  register file) is unchanged from stage 1's byte-granular path.
- **The virtio function landed in stage 3** (`docs/virtionet.md`): real
  feature negotiation, two virtqueues, a fixed MAC, and a SANA-II driver
  (`virtionet.device`) driving it end to end through
  `prometheus.library`'s public API alone. What stage 3 does *not*
  include is recorded there, not here: a real host tap/socket
  `NetBackend` is deliberately deferred.
- **No board-crate wiring (as of stage 1).** *Since landed for q35:*
  `board-qemu-q35` now has a real-ECAM `PciBackend`
  (`machine_core::pci_ecam`), with the ECAM base discovered from ACPI
  `MCFG` (UEFI's configuration table) instead of `devicetree.resource`;
  `board-qemu-virt` is still unwired. See `docs/pcie-library.md` §14.
