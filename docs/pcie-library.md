# `pcie.library` — the OpenPCI v3 / bcmpcie-compatible bus library

**Status:** specification, written 2026-12-09 as step 1 of GitHub issue
#18; built since (`m68k/pcie-library/`) and proven against unmodified
Emu68 and AmigaPorts drivers (§12a, §14.1, §14.3). Per the licensing firewall
(`CLAUDE.md`) this document is the thing the implementation is written
*from*: every ABI fact it needs is recorded here in this project's own
words, and the m68k code must be written against this file, not against
any third-party source.

**Context:** `docs/pci-library.md` (the sibling `prometheus.library`,
whose structure this follows); `docs/pcibridge-protocol.md` (the card
this library programs); `docs/adr-0005-networking-virtio-behind-pci-library.md`;
`docs/device-ledger.md` (the address rule); `docs/virtionet.md`.

**Purpose:** m68k PCI drivers from the Emu68 ecosystem (`sata.device`,
`bcm5720.device`, `nvidia.card`, `matrox.card`, `vesa-graphics.card`,
`virtionet.device`) open `pcie.library` (or its older name
`bcmpcie.library`). Providing that API over our `pcibridge` lets those
unmodified binaries run here, next to the Prometheus-API stack.

---

## 1. Provenance — where this contract comes from

The API is the "bcmpcie.library / OpenPCI v3" interface. Three kinds of
source were used, and they are kept apart:

1. **The published interface description** — Emu68-tools'
   `pcie.library/sfd/pcie.sfd` (the function list, registers and bias)
   and its public headers (`struct pci_dev`, `PRM_*` tag values,
   `PCIE_ERR_*` codes, `PCI_IRQ_*` flags, `MEM_*` flags). These are
   pure interface identifiers: names, numbers, layouts.
2. **Observed behaviour of the existing implementation**, read (never
   copied, never paraphrased line by line) to learn what callers can
   observe: which tag matches how, what `ObtainPCIRegion` takes and
   returns, what the interrupt calls return in which situation.
   Sections 4–8 record only such observable facts, restated in this
   project's own terms.
3. **This project's own design decisions** (flat bus, one INTx source,
   the `pcibridge` backing, ROM residency). These are marked
   *Design* and are ours to change.

Licensing: Emu68-tools' `pcie.library` is **MPL-2.0** (file-level
copyleft). Nothing from its files enters this repository; the
`m68k/pcie-library/` headers and code are written fresh, and the
interface *numbers* in §3–§7 are facts about an ABI, not expression.
Its built binary is a separate work and may be run as-is, but is not
what this project ships (§2). The upstream API lineage is rondoval's
`bcmpcie.library` (GPL) and the OpenPCI v3 interface; neither source
is used.

The MSI/MSI-X behaviour in §8.5.1 adds a second MPL-2.0 source under rule
2: x86sume's `interrupt.library` (the message-interrupt provider its
`pcie.library` calls), read alongside `pcie.library` itself at
Emu68-tools revisions `pcie.library` 011ac10 (v2.0) and
`interrupt.library` e1e742d (v1.13), 2026-12-10. Re-check against later
revisions before relying on a detail that matters.

## 2. What the library is, on this machine

*Design.* A clean-room, gcc-built Amiga library, **not** a port of the
Emu68 one. That one finds its host bridge through `devicetree.resource`,
needs a message-capable `interrupt.library`, and expects memory-mapped
ECAM; this machine has none of the three (our bridge is the
`CFG_ADDR`/`CFG_DATA` register file of `pcibridge`). It would also be
MPL code inside the MIT `m68k/` tree. So we implement the *API* over our
*card*.

- Shipped names: `pcie.library` (primary) and `bcmpcie.library` (alias,
  same state, the way the original ships both). **Version 3 revision 0**
  — at least `MIN_OPENPCI_VERSION`, so an `OpenLibrary` asking for the
  interface version succeeds. One resident creates *two* library bases
  over one shared state block (`MakeLibrary` twice, not AUTOINIT), so
  either name sees the same devices, ownership and interrupt state. On
  disk the alias needs its own file name (ramlib finds libraries by file
  name): the patch script installs the same file as both
  `Libs/pcie.library` and `Libs/bcmpcie.library`; whichever loads first
  creates both bases and the second load finds them.
- **ROM-safe from the start:** no writable statics anywhere; all state
  lives in the library base / an `AllocMem` block made at init. This is
  what lets the same code live in a Zorro board ROM (§10) and on disk.
- Finds its board only via `FindConfigDev()` for manufacturer `0x07DB`,
  product **7** (§9), claiming `CDF_CONFIGME`. Never a hardcoded
  address (`docs/device-ledger.md`). If the card is product 6 (the
  Prometheus personality) the library refuses to start: fail closed.
- Requires `pcibridge` `VERSION` ≥ 2. (No bump is needed for this
  library: the register file is unchanged. Extended config space, §6.3,
  is a *backend* capability, and a backend without it answers all-ones,
  which the library treats as "absent".)

## 3. The ABI

### 3.1 Library vector table (SFD bias 30)

Library base in A6. Standard LVOs −6…−24 (Open/Close/Expunge/Reserved),
then, one 6-byte slot each:

| LVO | Name | Args (register) | Returns |
|---:|---|---|---|
| −30 | `pci_bus` | – | `UWORD` bus-type id (§3.5) |
| −36 | `pci_inb` | `APTR` a0 | `UBYTE` |
| −42 | `pci_outb` | `UBYTE` d0, `APTR` a0 | – |
| −48 | `pci_inw` | a0 | `UWORD` (LE-corrected) |
| −54 | `pci_outw` | d0, a0 | – |
| −60 | `pci_inl` | a0 | `ULONG` (LE-corrected) |
| −66 | `pci_outl` | d0, a0 | – |
| −72 | `pci_to_hostcpy` | src a0, dst a1, size d0 | – |
| −78 | `host_to_pcicpy` | src a0, dst a1, size d0 | – |
| −84 | `pci_to_pcicpy` | src a0, dst a1, size d0 | – |
| −90 | `pci_find_device` | vendor d0, device d1, prev a0 | `struct pci_dev *` |
| −96 | `pci_find_class` | class d0, prev a0 | `struct pci_dev *` |
| −102 | `pci_find_slot` | bus d0, devfn d1 | `struct pci_dev *` |
| −108 | `pci_read_config_byte` | reg d0, dev a0 | `UBYTE` |
| −114 | `pci_read_config_word` | reg d0, dev a0 | `UWORD` |
| −120 | `pci_read_config_long` | reg d0, dev a0 | `ULONG` |
| −126 | `pci_write_config_byte` | reg d0, val d1, dev a0 | – |
| −132 | `pci_write_config_word` | " | – |
| −138 | `pci_write_config_long` | " | – |
| −144 | `pci_set_master` | dev a0 | `BOOL` |
| −150 | `pci_add_intserver` | intr a0, dev a1 | `BOOL` |
| −156 | `pci_rem_intserver` | intr a0, dev a1 | – |
| −162 | `pci_allocdma_mem` | size d0, flags d1 | `APTR` |
| −168 | `pci_freedma_mem` | buf a0, size d0 | – |
| −174 | `pci_logic_to_physic_addr` | addr a0, dev a1 | `APTR` (NULL = not mapped) |
| −180 | `pci_physic_to_logic_addr` | addr a0, dev a1 | `APTR` (NULL = not mapped) |
| −186 | `pci_obtain_card` | dev a0 | `BOOL` |
| −192 | `pci_release_card` | dev a0 | – |
| −198 | *(private slot)* | – | returns 0 |
| −204 | `FindBoardA` | prev a0, tags a1 | `struct pci_dev *` |
| −210 | `GetBoardAttrsA` | dev a0, tags a1 | `ULONG` count answered |
| −216 | `SetBoardAttrsA` | dev a0, tags a1 | `BOOL` |
| −222 | `AllocateDMAMemoryForBoard` | dev a0, size d0, flags d1 | `APTR` |
| −228 | `ReleaseDMAMemoryForBoard` | dev a0, mem a1, size d0 | – |
| −234 | `AddMemoryHandlerForBoard` | dev a0, hook a1, pri d0 | `BOOL` |
| −240 | `RemMemoryHandlerForBoard` | dev a0, hook a1 | `BOOL` |
| −246 | `ObtainPCIRegion` | dev a0, region a1, size d0 | `APTR` |
| −252 | `ReleasePCIRegion` | dev a0, addr a1 | – |
| −258 | `FindCapability` | dev a0, cap d0 (byte) | `ULONG` offset, 0 = none |
| −264 | `FindExtCapability` | dev a0, cap d0 (word) | `ULONG` offset, 0 = none |
| −270 | `EnableMSI` | dev a0 | `LONG` |
| −276 | `DisableMSI` | dev a0 | – |
| −282 | `FLR` | dev a0 | `LONG` |
| −288 | `ReadExtConfigByte` | reg d0 (`ULONG`), dev a0 | `UBYTE` |
| −294 | `ReadExtConfigWord` | " | `UWORD` |
| −300 | `ReadExtConfigLong` | " | `ULONG` |
| −306 | `WriteExtConfigByte` | reg d0, val d1, dev a0 | – |
| −312 | `WriteExtConfigWord` | " | – |
| −318 | `WriteExtConfigLong` | " | – |
| −324 | `MaskMSI` | dev a0 | – |
| −330 | `UnmaskMSI` | dev a0 | – |
| −336 | `CheckSetINTxMask` | dev a0, mask d0 | `BOOL` |
| −342 | `AllocIntVectors` | dev a0, min d0, max d1, flags d2 | `LONG` count or `PCIE_ERR_*` |
| −348 | `FreeIntVectors` | dev a0 | – |
| −354 | `AddIntVectorServer` | dev a0, vec d0, intr a1 | `LONG` `PCIE_OK`/error |
| −360 | `RemIntVectorServer` | dev a0, vec d0, intr a1 | – |
| −366 | `MaskIntVector` | dev a0, vec d0 | `BOOL` |
| −372 | `UnmaskIntVector` | dev a0, vec d0 | `BOOL` |
| −378 | `GetIntVectorType` | dev a0 | `ULONG` (`PCI_IRQ_*`, 0 = none) |

The `…TagList`/varargs forms (`FindBoard`, `GetBoardAttrs`,
`SetBoardAttrs`) are link-time stubs over the `…A` vectors; they
occupy no slot. Calls are on D0/D1/A0/A1 scratch; all other registers
preserved. `EnableMSI`, `DisableMSI`, `MaskMSI`, `UnmaskMSI`, `FLR` and
the memory-handler pair have fixed, minimal behaviour in this version
(§6.6, §7.3, §8.5).

The vector-table slot count is **59 public slots after the four
standard ones**, ending at −378 — a build-time assertion (as the
reference does) and a probe check (§11) both guard the table length,
because a misplaced slot is a silent wrong-function call.

### 3.2 `struct pci_dev` (2-byte packing, 68k)

Callers read this structure directly, so the layout is ABI. `#pragma
pack(2)`; offsets in bytes:

| Off | Size | Field | Meaning |
|---:|---:|---|---|
| 0 | 4 | `bus` | opaque (library private) |
| 4 | 4 | `next` | private; callers must not walk it |
| 8 | 4 | `pred` | private |
| 12 | 1 | `devfn` | `(device << 3) \| function` |
| 13 | 1 | `kludgefill` | padding |
| 14 | 2 | `vendor` | vendor id |
| 16 | 2 | `device` | device id |
| 18 | 4 | `devclass` | 24-bit class code `(base<<16)\|(sub<<8)\|interface` |
| 22 | 4 | `hdr_type` | header type |
| 26 | 2 | `master` | mirrors the config COMMAND register |
| 28 | 4 | `irq` | nonzero iff the function has an interrupt |
| 32 | 24 | `base_address[6]` | BAR shadows, §5.2 |
| 56 | 24 | `base_size[6]` | BAR size-probe shadows, §5.2 |
| 80 | 4 | `rom_address` | expansion ROM address |
| 84 | 4 | `rom_size` | expansion ROM size |
| 88 | 4 | `reserved` | – |
| 92 | 4 | `legacy_io` | legacy I/O window (0: none) |
| 96 | 4 | `owner` | `struct Node *` owner, or NULL |

The library of the board's ROM never expunges: nothing would start it again before the next reset. Until 3.3 it did, and
no copy could start after it. One from a disk does, and gives the board back. A `struct pci_dev` handed out is valid until the library expunges;
the library never frees one earlier. Enumeration is done once, at init
(§4). Passing a pointer the library did not hand out to any call is
answered as "no such device" (all-ones / NULL / `FALSE`), never
dereferenced.

### 3.3 Error codes (`PCIE_ERR_*`)

`PCIE_OK 0`, `INVAL −1`, `BUSY −2`, `NODEV −3`, `NOTSUPP −4`,
`NOMEM −5`, `IO −6`.

### 3.4 Flags

- `PCI_IRQ_INTX 1`, `PCI_IRQ_MSI 2`, `PCI_IRQ_MSIX 4`
  (`PCI_IRQ_ALL_TYPES` = 7).
- DMA flags (`pci_allocdma_mem` etc.): `MEM_PCI 1`,
  `MEM_NONCACHEABLE 2`, `MEM_24BITDMA 4`. *Design:* accepted and
  ignored — this machine's DMA memory is ordinary coherent RAM and
  addressable by any device (§7). They must not be rejected.
- `MIN_OPENPCI_VERSION 3`.

### 3.5 `pci_bus()`

Returns the constant `0x80`, the bus-type identifier clients already
compare against (an identifier, not a probe result). Same constant here
even though the bridge is not a BCM2711.

## 4. Enumeration and the device catalog

*Design.* At library init (after finding the card, §2):

1. Enumerate bus 0 by config cycles, devices 0–31, functions 1–7 only
   where header-type bit 7 says multifunction; vendor `0xFFFF` is
   absent. Since 3.2, then the buses behind the bridges found, in the order of the
   bridges, if the host says that firmware placed the BARs: it has then numbered
   the buses too, and the library programs no bridge. On the simulated
   bus it is bus 0 only. A bridge's own BARs are left out on such a host, which refuses writes to
   bridges. Up to 64 functions, bridges among them. Order is by bus, then ascending (device,
   function); `FindBoard`'s "previous" continuation depends on a
   stable order.
2. Place BARs under the **host's policy**, read once from the bridge
   (`docs/pcibridge-protocol.md` §4a, `docs/pcie-library.md` §14):
   - *Legacy host* (all the new registers read 0): exactly as
     `prometheus.library` does (`docs/pci-library.md` §2.3: size-probe,
     ascending, size-aligned from the fixed 8 MB region at `0x20000000`,
     below the Zorro III window), `APERTURE_BASE` written once.
   - *Host window, library allocates* (`HOST_WINDOW`): the same
     allocation, but inside the host's window (the first 8 MB of it, the
     part the aperture reaches).
   - *BARs preassigned* (`HOST_WINDOW|BARS_PREASSIGNED`): **keep what
     firmware assigned.** Each memory BAR is sized (decode off, original
     restored) and recorded where it already is; one outside the window
     or unassigned is left alone and narrated. On a card with `SLICES`
     (§14.3) every kept BAR gets its own run of aperture slices, wherever
     it is; a 64-bit BAR above 4 GiB is kept only then. Without slices the
     aperture bank is the lowest BAR the 8 MB aperture can hold, and any
     BAR that does not fit it (or is larger, like a 16 MB VGA BAR) is left
     unmapped and narrated, never truncated.
   - *64-bit memory BARs* (type `10b`) are sized across both halves (a BAR
     of 4 GiB or more is skipped and narrated) and occupy two BAR slots.
     The library assigning them places them below 4 GiB and writes the
     upper half `0`. `base_address[]` is always the CPU (aperture) address;
     the PCI address a 64-bit BAR really has need not fit a `ULONG`, so the
     32-bit translation calls (§7.2) and `ObtainPCIRegion` decline BARs
     above 4 GiB rather than truncate.
3. Enable memory decode after assignment, preserving every other COMMAND
   bit. Bus mastering stays as it was found: a driver turns it on with
   `pci_set_master` (§6.5), after it has reset its function. After a warm
   reboot (`warm-reset.md`) it is off, and a card still set up by the last
   boot must not get it back before that. (Until 2026-12-24 the library
   turned it on for every function. The Emu68 and AmigaPorts drivers used
   here all call `pci_set_master`.) Only a type-0 header is probed for six
   BARs; a type-1 (bridge) header for two, a type-2 header for none —
   the offsets after the BARs are bus-number and window registers.
   On a real host, a function that was found with decode off and has a BAR
   at address 0, never placed, keeps decode off, and none of its BARs is
   mapped: decode is one switch for all of them.
4. Fill each `struct pci_dev`.

State is built once; there is no hot-plug. A function whose BARs do not
fit is left with `base_address[i] = 0`, narrated on serial, never
truncated.

*As built:* the catalog is **immutable after init**. The only mutable
fields (board owner, per-function interrupt state) are guarded by
`Forbid`/`Disable`, and there is no semaphore at all — which is what
makes `MaskIntVector`, `UnmaskIntVector`, `GetIntVectorType` and
`CheckSetINTxMask` safe to call from interrupt context (§8.2): nothing
they touch can be held by a task that is waiting on them.

## 5. Boards, tags and attributes

### 5.1 Finding boards — `FindBoardA`

`prev` = NULL starts at the first function; otherwise the walk resumes
after `prev`. If `prev` is not a board the library issued, return NULL
(never dereference it). A board matches if **every** tag in the list
matches; an unrecognised tag matches (it is ignored, forward
compatibility). `TAG_DONE` ends the list.

Matching widths are part of the ABI (a client may pass a longword with
junk in the high half):

| Tag | Compared against | Mask on both sides |
|---|---|---|
| `PRM_Vendor`, `PRM_Device` | `vendor`, `device` | `0xFFFF` |
| `PRM_SubsysVendor`, `PRM_SubsysID` | subsystem ids | `0xFFFF` |
| `PRM_Class` | base class byte (class bits 23–16) | `0xFF` |
| `PRM_SubClass` | bits 15–8 | `0xFF` |
| `PRM_Interface` | bits 7–0 | `0xFF` |
| `PRM_Revision` | revision | `0xFF` |
| `PRM_BusNumber`, `PRM_SlotNumber`, `PRM_FunctionNumber` | full longword | none |
| `PRM_MemRangeLower`, `PRM_MemRangeUpper` | **never match** | – |

(The last row is an observable quirk of the reference: a search that
names either memory-range filter always finds nothing. We reproduce it
so a client that depends on that sees the same result.)

`pci_find_device(vendor, device, prev)`: `0xFFFF` in either argument is
a wildcard. `pci_find_class(class, prev)` compares **all 24 bits**
against `devclass`. `pci_find_slot(bus, devfn)` has no continuation
(prev = NULL always) and matches bus and `devfn`.

### 5.2 `GetBoardAttrsA`

Walks the list, and for each tag whose `ti_Data` is non-NULL stores the
value through `ti_Data` as a `ULONG`; returns how many tags it
answered. `TAG_IGNORE` and a NULL pointer are skipped; an unknown tag
is skipped (not counted).

| Tag | Value |
|---|---|
| `PRM_Vendor`, `PRM_Device` | the ids |
| `PRM_Revision` | revision |
| `PRM_Class`, `PRM_SubClass`, `PRM_Interface` | the three class bytes |
| `PRM_HeaderType` | header type (bits 6–0; multifunction bit as stored) |
| `PRM_SubsysVendor`, `PRM_SubsysID` | subsystem ids |
| `PRM_BusNumber`, `PRM_SlotNumber`, `PRM_FunctionNumber` | location |
| `PRM_InterruptPin` | config INTERRUPT_PIN (0 = none, 1 = INTA…) |
| `PRM_InterruptLine` | the function's `irq` value |
| `PRM_BoardOwner` | `owner` |
| `PRM_LegacyIOSpace` | `legacy_io` (0 here) |
| `PRM_PCIToHostOffset` | **0** |
| `PRM_MemoryAddr0…5` | `base_address[n]` — see below |
| `PRM_MemorySize0…5` | decoded BAR size in bytes |
| `PRM_MemoryFlags0…5` | the four low BAR flag bits |
| `PRM_ROM_Address`, `PRM_ROM_Size`, `PRM_ROM_Flags` | ROM address, size, enable bit; 0 here |
| `PRM_PCIMemWindowLow`/`High` | bounds of the PCI memory window in effect: the host's, or the legacy fixed region |
| `PRM_ConfigArea` | **not answered** on this machine (no memory-mapped config area; the reference answers it from its ECAM mapping) |

**Observable shadows.** `base_size[n]` holds the BAR's *probe
read-back* (the value read after writing all-ones), not a size.
`PRM_MemorySizeN` is derived: for a memory BAR,
`0 − (probe & 0xFFFFFFF0)`; for an I/O BAR (bit 0 set of the address
shadow), `0 − (probe & 0xFFFFFFFC)`; 0 if the BAR is unimplemented.
`PRM_MemoryFlagsN` is `probe & 0xF`. Clients rely on the probe form
(OpenPCI v3 convention), so the structure is populated that way.

**`PRM_MemoryAddrN` and logical addresses.** Following the same choice
as `prometheus.library` (`docs/pci-library.md` §2.4), the value
returned is the **CPU-visible aperture address** — the *logical*
address a driver pokes — so `base_address[n]` = board base + aperture
offset + (BAR's PCI address − policy base). The PCI *bus* address of
the BAR is what the library wrote to config space; translating between
the two is §7's job.

### 5.3 `SetBoardAttrsA`

Only `PRM_BoardOwner` is settable. A tag list is processed in order,
`TAG_IGNORE` skipped; any other tag makes the overall result `FALSE`
(the remaining tags are still processed). Setting a **non-NULL** owner
succeeds only if the board is currently unowned; setting **NULL**
always succeeds and clears the owner. An unknown `dev` or a NULL tag
list returns `FALSE`.

### 5.4 Ownership

- `pci_obtain_card(dev)` → `FALSE` if unowned-check fails (already
  owned) or `dev` unknown; else sets `owner = FindTask(NULL)` and
  returns `TRUE`.
- `pci_release_card(dev)` clears `owner` only if the caller's task is
  the current owner (silent no-op otherwise).
- Owner is advisory: it does not stop config or region calls. It is a
  cooperation lock between drivers, as on real Prometheus.
- With `CLAIMS` in the bridge's `FEATURES`, a new owner is told to the host first
  (`docs/pcibridge-protocol.md` §8b), and so is the end of one. If the host refuses, `SetBoardAttrsA`
  and `pci_obtain_card` return `FALSE`, as with a card that has an owner.

## 6. Config space and port I/O

### 6.1 Value contract — the *opposite* of the Prometheus byte-order quirk

This library presents **real PCI values**, little-endian-corrected for
the big-endian CPU:

```
pci_read_config_long(dev, 0) == (device << 16) | vendor
pci_read_config_word(dev, 0) == vendor
pci_read_config_word(dev, 2) == device
pci_read_config_byte(dev, 0) == vendor & 0xFF   /* low byte first, as PCI */
```

For the virtio-net stub (`1af4:1041`): long@0 = `$10411AF4`, word@0 =
`$1AF4`, word@2 = `$1041`, byte@0 = `$F4`, byte@3 = `$10`. This is
exactly what `pcibridge`'s `CFG_DATA` already carries (value-carrying
shim, `docs/pcibridge-protocol.md` §3), so the library does **no offset
swapping**, and nor does `prometheus.library` since 3.2 (`docs/pci-library.md`
§3). An implementation that swaps fails one of these with a different concrete
value, and the probe asserts all four (§11).

Offsets: a read/write at an offset not aligned to its width is **not
defined** by the ABI (caller error); the library aligns down. `reg`
for the classic calls is a `UBYTE` (0–255). The `…ExtConfig…` calls
take a `ULONG` up to `0xFFF` (§6.3); beyond that the read returns
all-ones and a write is dropped.

A call on an unknown `dev` returns all-ones of the call's width and
drops writes.

### 6.2 Port and memory-window I/O

`pci_inb/inw/inl`, `pci_outb/outw/outl` take a *logical* address (a
BAR aperture address) and are **LE-corrected**: the 16/32-bit forms
byte-swap between the CPU and the little-endian PCI side. `pci_in*` of
a NULL address returns all-ones; `pci_out*` of NULL is dropped.
Because our aperture is *address-invariant* (`docs/pcibridge-protocol.md`
§5) — byte k of the aperture is byte k of PCI memory — a straight
big-endian load followed by a swap yields the device's LE value, which
is the model this contract assumes. `pci_to_hostcpy`, `host_to_pcicpy`
and `pci_to_pcicpy` are plain `CopyMem` over the aperture (byte order
is *not* adjusted: the data is a byte stream).

### 6.3 Extended config space (the one backend gap)

`FindExtCapability` and `ReadExtConfig*`/`WriteExtConfig*` address the
4 KB space. `pcibridge`'s `CFG_ADDR` already carries a 12-bit offset, so
**no guest-visible change** is needed; the gap is host-side:
`VirtualPciBus` currently answers all-ones for offsets ≥ 256. Step 2 of
the plan (§12) gives it a real 4 KB per-function space (zero beyond the
legacy header and capability chain, bounds-checked). Until then the ext
calls answer "none/all-ones", which is also the correct fail-closed
reading for a function without extended capabilities.

### 6.4 Capabilities

`FindCapability(dev, id)`: returns the config offset of the first
capability with that id, 0 if none, the function has no capability list
(status bit 4 clear), or the chain is malformed. The chain walk is
bounded (a revisit, a pointer below the legal first offset `0x40`, or
an id byte of `0xFF` ends it with "none" — the cycle/garbage case the
hostile-input rules require). The list pointer is at `0x34`.
`FindExtCapability(dev, id)`: walks the 4 KB chain from `0x100`; header
longword bits 15–0 = id, bits 31–20 = next offset; ends on zero, all
zeros/ones, a misaligned or out-of-range pointer, or a revisit.

### 6.5 `pci_set_master`

Sets `COMMAND.bus-master` (bit 2) read-modify-write and updates
`master`; returns `TRUE` on success, `FALSE` for an unknown `dev`.

### 6.6 FLR

*Design:* returns `PCIE_ERR_NOTSUPP` this version. (A PCIe function-level
reset needs the device's own FLR capability bit and a defined wait; no
device on this machine has one yet.)

## 7. Memory, regions and DMA

### 7.1 `ObtainPCIRegion(dev, region, size)`

`region` is a **PCI bus address** inside one of the board's memory
BARs (the value drivers read from config / that the library assigned);
`size` is how much the caller intends to use. Returns the **logical**
(CPU-visible aperture) address for `region`, or NULL if `region` is 0,
the board has no assigned BARs, the BAR is an I/O BAR, or
`region + size` runs past the BAR. A request is checked against *each*
of the board's BARs. Overflow-safe arithmetic throughout (the guest
controls both values). `ReleasePCIRegion` is a no-op: mappings last for
the library's life.

### 7.2 Translation

- `pci_logic_to_physic_addr(addr, dev)`: *logical → bus*. If `addr`
  falls inside one of `dev`'s BARs' logical ranges, returns the PCI bus
  address; otherwise, if it is RAM, returns the bus address a device
  uses for it: through the host's **DMA table** when the host publishes
  one (`DMA_MAP`; a bus address that is not the guest's — a real bus
  addresses the 68k's RAM by its host physical address, the hosted runner
  can simulate an offset), and **the identity** on a legacy host
  (`docs/pci-library.md` §4: bus address = guest physical address).
  NULL if it is neither a BAR nor mapped RAM, and — never truncated —
  NULL if the bus address does not fit the 32 bits a driver can express.
  A BAR above 4 GiB (§14.3) is never matched: its bus address is not a
  32-bit value. The UEFI board therefore moves such BARs (§14.5).
- `pci_physic_to_logic_addr(addr, dev)`: the inverse. BAR bus address →
  aperture logical; a bus address inside a mapped RAM region → guest
  address (so on a mapped host the *guest* address is not a RAM bus
  address, which the probe asserts); identity on a legacy host.

**Translation is per address, not per buffer** (the OpenPCI calls carry no
length): on a host whose RAM regions are not contiguous in bus space, a
buffer that starts in one region and runs into the next is only addressable
if the caller checks contiguity — which is exactly what the real drivers do
(Emu68's `virtionet.device` and `sata.device` translate both ends of a DMA
block and refuse it unless the difference matches). The library
cannot enforce it; `AllocateDMAMemoryForBoard` returns single `AllocMem`
blocks, which lie in one region. Bus address 0 and guest address 0 are
refused in both directions, since the API's failure value is NULL.

This is the contract bounce-buffer drivers (and `virtionet.device`)
use. As with Prometheus, it is deliberately *more permissive* than real
bridges that cannot bus-master into host RAM.

### 7.3 DMA memory

`pci_allocdma_mem(size, flags)` / `AllocateDMAMemoryForBoard`: allocate
host RAM (`AllocMem(MEMF_PUBLIC)`, longword-rounded) addressable by
devices at its guest physical address; the `dev` argument and `flags`
are ignored (§3.4). `pci_freedma_mem(buf, size)` /
`ReleaseDMAMemoryForBoard` free it; unknown addresses are a no-op, not
a fault. Cache: no API, per `docs/pci-library.md` §4 (`CacheClearE()`
is the drivers' tool and a no-op here).

`AddMemoryHandlerForBoard`/`RemMemoryHandlerForBoard` accept and return
`TRUE`, retaining and calling nothing (the reference does the same;
clients register low-memory hooks defensively).

## 8. Interrupts

### 8.1 The model clients use

Modern drivers do:

```
n = AllocIntVectors(dev, 1, 1, PCI_IRQ_MSI | PCI_IRQ_INTX);  /* ≥1 on success */
AddIntVectorServer(dev, 0, &intr);                            /* PCIE_OK */
...
RemIntVectorServer(dev, 0, &intr);
FreeIntVectors(dev);
```

and use `GetIntVectorType` afterwards to see which kind they got.
Older drivers call `pci_add_intserver`/`pci_rem_intserver` instead.

### 8.2 `AllocIntVectors(dev, min, max, flags)`

*A function has one INTx vector, or several MSI or MSI-X ones where the
host takes messages (§8.5).* The
count return, `BUSY` on a second allocation and the idempotent
re-add below are ABI behaviour clients can observe; the other error
mappings are this project's choice (*Design*).

- `dev` unknown, `min > max`, or `flags & ~PCI_IRQ_ALL_TYPES`
  → `PCIE_ERR_INVAL`. `min == 0` means 1, as on x86sume.
- A function that already holds an allocation → `PCIE_ERR_BUSY`.
- MSI-X, then MSI, if `flags`, the function and the host allow: §8.5.1.
  Neither possible and no `PCI_IRQ_INTX` → `PCIE_ERR_NOTSUPP`.
- INTx last: `min > 1` → the error of the step before, or
  `PCIE_ERR_NOTSUPP`; function with INTERRUPT_PIN = 0 → `PCIE_ERR_NODEV`.
- Success with INTx: allocate one vector, mask the function's `INTx` line
  at the card (`INTX_ENABLE` bit), type `PCI_IRQ_INTX`, **return 1**.
- `AddIntVectorServer(dev, 0, intr)`: `intr->is_Code` must be non-NULL;
  vector out of range / no allocation → `PCIE_ERR_INVAL`; a second
  server for the same vector → `PCIE_ERR_BUSY`, **except** that the
  same `intr` added again is `PCIE_OK` (idempotent). On success the
  function's line is unmasked.
- `RemIntVectorServer`: only the registered `intr` may remove its
  server (`INVAL` otherwise); removing masks the line again.
- `FreeIntVectors`: masks, detaches any server, releases the
  allocation; calling it with nothing allocated is a no-op.
- `MaskIntVector`/`UnmaskIntVector(dev, 0)`: `TRUE` on success, `FALSE`
  if no server is registered. **Callable from interrupt context** — no
  semaphores, no `Wait`.
- `GetIntVectorType`: `PCI_IRQ_INTX`, `PCI_IRQ_MSI` or `PCI_IRQ_MSIX` once
  vectors are allocated and ready; else 0.
- `CheckSetINTxMask(dev, mask)`: sets or clears the function's INTx
  mask; returns `TRUE` iff an INTx source is currently asserted for the
  function (the PCI 2.3 `INTx Disable` pattern for shared lines).
  `FALSE`, and nothing changes, for a function that holds MSI or MSI-X.
  Interrupt-callable.

Calling convention of the *client's* handler: exec's server convention —
`A0 = $DFF000, A1 = is_Data, A5 = is_Code, A6 = SysBase, D1 = INTF_PORTS,
D0` = the vector index (0 for INTx). The client's **D0 return value** says
whether it claimed the interrupt: nonzero = handled, 0 = not mine, keep
walking. (Not the Z flag: real clients are C functions
`ULONG isr(D0 irq, A1 data, A6 SysBase)` that leave the flags arbitrary —
found by running Emu68's `virtionet.device`, step 6 — and an assembly
server ending `moveq #1,d0`/`moveq #0,d0` agrees with D0 too.) The library calls each
registered, unmasked client whose line is asserted, in device order, and
stops at the first that claims it. (A message has one server, so what that
one returns changes nothing.) Its own `INTB_PORTS` server always
returns `Z` set (the shared-chain rule: it can never know it is alone).

### 8.3 Hardware routing (*Design*)

The card's INTx plumbing is `INTX_STATUS`/`INTX_ENABLE`/`INTX_TEST`
(`docs/pcibridge-protocol.md` §8): level-triggered, shared, onto
`INT2`. The library installs **one** `INTB_PORTS` server, added when the
first client registers and removed when the last leaves, which
dispatches to the clients above. Instead of reference counts, the
`INTX_ENABLE` register is *recomputed from the device table* on every
add, remove, mask and unmask: a line's bit is set iff some registered,
**unmasked** client sits on it. That makes "removing or masking one
client deafens another" impossible by construction, and it is also how
`MaskIntVector` works with a shared level-triggered line: masking
drops the bridge-side enable, so an asserted line cannot storm.
`CheckSetINTxMask` masks at both places: the PCI 2.3 `INTx Disable`
bit in the function's own COMMAND register (what real hardware needs;
our virtual devices ignore it) **and** the bridge-side enable, so it
cannot storm on a virtual device either; a registered client's mask is
the same flag `MaskIntVector` sets, and `UnmaskIntVector` undoes both.
A mask belongs to whoever holds the vector: set between allocation and
`AddIntVectorServer`, it holds for that server; a new allocation starts
without one. Adding a server that is not masked clears `INTx Disable`,
which the host sets when the guest is reset (`warm-reset.md`).

**Exclusivity hazard (design rule):** `INTX_ENABLE` is one register
for the whole card. If `prometheus.library` *and* `pcie.library` were
both live over the same card, each's read-modify-write of that register
could clear the other's bits and silently deafen a driver. Hence §9:
one personality per boot, enforced.

### 8.4 Legacy calls

`pci_add_intserver(intr, dev)` ≡ `AllocIntVectors(dev,1,1,INTX)` then
`AddIntVectorServer(dev,0,intr)`; `TRUE` only if both succeed (and
the allocation is undone on failure); requires `dev->irq != 0`.
`pci_rem_intserver` ≡ `RemIntVectorServer` + `FreeIntVectors`.

### 8.5 MSI / MSI-X

Built 2026-12-24 (library 3.1) for hosts whose bridge offers `MESSAGES`
(`docs/pcibridge-protocol.md` §8a). The host programs the function; the
library asks, keeps the servers and dispatches. Those hosts are the UEFI board
on x86 (§14.4) and the hosted runner with `--pcibridge-msix`. Elsewhere a driver
gets INTx or `PCIE_ERR_NOTSUPP`, as before.

- **Adding a server** opens its vector at the function, then enables it at the
  bridge. Removing one disables it at the bridge first.
- **`MaskIntVector`/`UnmaskIntVector`** work at the bridge only, so they are
  quick, interrupt-callable, and the same for functions that cannot mask. A
  message that comes meanwhile waits, and is served after the unmask.
- **The dispatcher** clears a message's pending bit before it calls the server,
  so one that comes while the server runs is served too.
- **32 vectors for the whole machine.** A driver that asks for up to 32 can get
  them all; the next one then falls back to MSI, INTx or `PCIE_ERR_NOMEM`.
- **After `PCIE_ERR_IO`** from an allocation, or a release the function did not
  obey, the function stays allocated (`PCIE_ERR_BUSY`); `FreeIntVectors` tries
  again to turn it off.
- **Expunging the library** releases every vector a driver forgot.
- **`EnableMSI`** still returns `PCIE_ERR_NOTSUPP`, and `DisableMSI`,
  `MaskMSI`, `UnmaskMSI` do nothing. No driver we know uses them, and we have
  nothing to compare their behaviour with. `pci_add_intserver` is INTx only.
- A driver cannot write a message capability itself: the bridge drops it.

Proven on real Kickstart 3.2.2: `PCIEProbe` checks allocation, several vectors,
masking, a message during its own server, and release, from disk
(`kickstart_3_2_2_a1200_pcieprobe_proves_msix`) and from the board ROM on a host
that placed the BARs
(`kickstart_3_2_2_a1200_pcie_board_rom_proves_msix_on_a_host_layout`). Emu68's
unmodified `virtionet.device` then gets MSI-X by itself, with its full round
trip on two messages
(`kickstart_3_2_2_a1200_emu68_virtionet_device_uses_msix`); without the option
the same binary uses INTx. MSI proper is proven on the UEFI board only (§14.4): no
virtual card has it.

#### 8.5.1 The behaviour this matches

Observed in x86sume's `pcie.library` and `interrupt.library` (revisions
pinned in §1), read under §1's rule 2: these are facts a driver can
observe, restated in our terms, so that a driver written on x86sume
behaves the same here. How they are achieved there is not a model for
us (below).

**Selection.** `AllocIntVectors(dev, min, max, flags)` tries, in order:

1. MSI-X, if the flags allow it and the function has the capability;
2. MSI, likewise;
3. INTx, only if the flags allow it **and `min` is 1**.

Before any step, the function's live state is read: if its MSI or MSI-X
is already enabled (by anyone), the call is `PCIE_ERR_BUSY` — even for
an INTx-only request — and an unreadable capability is `PCIE_ERR_IO`.

A step that fails with `PCIE_ERR_NOMEM`, `PCIE_ERR_NOTSUPP` or
`PCIE_ERR_NODEV` falls through to the next; any other error
(`INVAL`, `BUSY`, `IO`) ends the call with that error. When no step
grants anything, the call returns the last step's error, or
`PCIE_ERR_NOTSUPP` if no step applied. So a driver asking for
`MSIX | MSI` with `min` 4 on a function whose MSI-X table has 2 entries
falls through to MSI and may be granted 4 there. MSI-X is also skipped
(silently, as "not applicable") when the function's BARs have not been
mapped yet, since its table lives in one.

So a driver passing `MSIX | INTX` gets MSI-X wherever it can be
delivered, and INTx elsewhere. Whichever type is granted, `GetIntVectorType`
reports it.

`min == 0` is treated as 1.

**Counts.**

- MSI-X: up to 2048 vectors (the capability's table size), allocated one
  at a time up to `min(max, table size)`. The call succeeds with however
  many it got, provided that is at least `min`; otherwise everything is
  released and it fails.
- MSI: a power-of-two block, at most 32 and at most what the capability
  advertises. It starts at the largest power of two not above
  `min(max, capability)` and halves on shortage, stopping before it
  would go below `min`. So the grant is always a power of two ≥ `min`;
  if no such block fits (for example `min` 3 with `max` 3, whose
  largest candidate is 2), the result is `PCIE_ERR_NOMEM`. The message
  data of a block is aligned to its size, as the PCI MSI rules require.
- Success returns the count granted (≥ 1), as for INTx.
- With no interrupt provider able to deliver messages (on x86sume,
  `interrupt.library` older than 1.13), message types are
  `PCIE_ERR_NOTSUPP` and the INTx step still applies.

**Per-vector lifecycle.** Visible through `AddIntVectorServer`/
`RemIntVectorServer`:

- Allocation programs every message but leaves each vector **masked**;
  unallocated MSI-X table entries stay masked too, because unmasking
  the function as a whole would otherwise expose them.
- Adding a server to a vector enables the capability and then unmasks
  that vector. "Enables" is idempotent only for the library's own
  allocation (a later vector of the same allocation finds it already
  on); a function someone else had sending messages was refused at
  allocation time, above, so it can never reach this step. A second, different server on the same
  vector is `PCIE_ERR_BUSY`; the same server again is `PCIE_OK`, as for
  INTx.
- Removing a server masks its vector **before** detaching the handler.
- Masking applies where the hardware can: always for MSI-X (the entry's
  mask bit), and for MSI only when the capability has per-vector
  masking. *Design, for us:* that leaves MSI without per-vector masking
  unable to keep the "mask before detaching" promise at the device. Here
  the host must therefore also mask per vector **at the bridge** —
  holding a vector's pending bit rather than forwarding it, as
  `INTX_ENABLE` does for INTx — so the guest's INT2 server never sees a
  vector with no handler, whatever the device supports.

**Fail-closed rules.**

- Every write to the capability or the MSI-X table is read back; a
  mismatch is a failure (`PCIE_ERR_IO`).
- MSI stays disabled while its address and data are only partly
  written.
- A function already sending messages (MSI or MSI-X enabled by someone
  else) is not taken over, not even to give it INTx.
- After a failed write the vectors stay allocated rather than being
  released: a failed readback does not prove the device ignored the
  write. Release requires the device's message mode to be verifiably
  off.
- An MSI-X BAR indicator that points at the upper half of a 64-bit BAR
  is rejected, as are table and pending-bit arrays that overlap or fall
  outside their BAR.

**Delivery there, and why we differ.** On x86sume the 68k side owns
the interrupt controller: `interrupt.library` maps the real local APIC
and I/O APIC into 68k address space, allocates APIC vectors, and
writes standard xAPIC messages into the device (address `0xFEE00000`
with the target CPU's APIC ID, data = vector, edge-triggered, fixed
delivery, physical destination). The emulator only forwards the
hardware interrupt to the 68k as an ordinary external interrupt
(`INTB_EXTER`, level 6) on CPU 0; a 68k server reads the APIC's
in-service bits, runs each vector's handlers in priority order and
writes the end-of-interrupt itself.

This machine does not do that, by design: our guest runs behind the
`pcibridge` and must not be able to aim device writes at the host's
memory or program its interrupt controller. Here the **host** (the
UEFI board) does what `interrupt.library` does there — owns the APIC,
programs the device's MSI capability and table on the library's
request, takes the interrupt, writes the end-of-interrupt — and the
bridge carries per-vector pending bits to the guest's INT2 server.
The library's visible behaviour above stays the same either way.

That split put three requirements on the bridge protocol, met by its §8a:

- **Status back to the library.** The host does the writes and the
  read-backs, so the protocol needs a per-request result the library
  can turn into `PCIE_ERR_IO` (and the "keep the vectors, refuse
  release until verifiably off" rule). A request that returns nothing
  would be exactly the silent failure this project's rules forbid.
- **The guest's own paths closed.** The host-programs-it rule is only
  real if the guest cannot write the same registers another way: guest
  config writes that touch a function's MSI or MSI-X capability
  (address, data, control, mask) and guest writes into the MSI-X table
  and pending-bit array through the mapped BAR must both be refused or
  shadowed by the bridge, the way it already refuses writes to bridges
  and absent functions.
- **Per-vector masking at the bridge**, as in the lifecycle rules
  above.

This confirms what §2 and `devicetree-resource.md` §1 already say about
running x86sume's own `pcie.library` here instead of ours: it needs a
message-capable `interrupt.library`, and on PC hardware that library
owns a real APIC described in the device tree — which this machine
deliberately does not give the guest.

## 9. Two personalities of one card

*Design — decided with the repo owner, recorded in issue #18.*

`pcibridge` stays a single host implementation. It presents **one of
two AUTOCONFIG identities**, chosen by a host option (e.g.
`--pcibridge=prometheus|pcie|pcie-disk`, default `prometheus`, so every
existing test and image is unchanged; `pcie` carries the board ROM of §10,
`pcie-disk` is the same product-7 card without it):

| Personality | `er_Product` | Library | Status |
|---|---:|---|---|
| Prometheus | 6 | `prometheus.library` v3 | on real buses too since 3.1 (`docs/pci-library.md` §2a) |
| pcie | **7** | `pcie.library` | this document |

- Both libraries find the card by product id, so a wrong-library /
  wrong-card pairing fails closed (not found → init fails with a
  serial marker), never silently misbehaves.
- Constructing **both** personalities over the same backend is a
  host-side **error** (§8.3's `INTX_ENABLE` hazard; also shared BAR
  assignment and ownership). One of the two, per boot.
- Layering `prometheus.library` over `pcie.library` (so one library
  serves both APIs in one boot) is possible later and is out of scope
  here: it would keep only the Prometheus offset-swap (§6.1 contrast),
  tag mapping and lazy `AllocIntVectors`, and needs `AddIntVectorServer`
  to chain several servers on one vector. Parked.

Ledger/protocol-doc changes are made in the commit that adds the
product-7 personality (docs move with code), not here.

## 10. Packaging

1. **Disk-loadable first** *(built)*: `LIBS:pcie.library` and
   `LIBS:bcmpcie.library` (the same file under both names), via a
   non-AUTOINIT `Resident` whose init creates both bases (flags 0, no
   `RTF_COLDSTART`: ramlib starts it from disk, and the board-ROM loader
   hands this very Resident to `InitResident` itself, so neither relies on
   exec's cold-start scan). Built by
   `scripts/build-pcie-library.sh`, which — beyond the Prometheus
   script's hunk-magic/ROMTag/marker checks — **verifies ROM safety
   mechanically**: no `.data`/`.bss` in any library object, and a single
   CODE hunk in the final file.
2. **Zorro board ROM** *(built, step 5)*: the pcie personality's card
   carries a DiagArea ROM (`assets/pcie-rom/pcie-diagrom.bin`, built by
   `scripts/build-pcie-rom.sh` from `m68k/pcie-library/pcie-diagrom.s`,
   committed like hostblk's), served from `ROM_BASE` (`0x1000`) in the
   window's unused gap — far below the aperture at `0x800000`. It follows
   `m68k/hostblk-rom/hostblk-diagrom.s`'s two addressing regimes:
   - the **copied** part (`da_Size`, 158 bytes) is only `DiagEntry` and a
     small `RTF_COLDSTART` Resident, `pcie.rom` (pri 30, before hostblk's
     20, so the libraries exist before anything that opens them); and
   - the **in-place** loader `RtInit` (its `rt_Init`, patched with board
     base + `ROM_BASE`) runs straight off the board window. It
     `AllocMem`s the image, copies it, **adds the load address to each of
     the library's 77 recorded absolute words**, `CacheClearU`s, prints a
     marker, and hands the library's own Resident to `InitResident`.
   The library cannot run in place: it is linked to be relocated and
   AUTOCONFIG places the board at a boot-time address (no hardcoded
   addresses). `m68k/pcie-library/hunk2blob.py` turns the hunk executable
   into the flat blob (`"PCRB"`, size, reloc count, Resident offset,
   image, reloc offsets) and refuses anything it does not understand — no
   DATA/BSS, one CODE hunk, relocations only against it, exactly one
   self-referencing Resident. The loader is plain 68000 and the build
   script asserts the 16-bit `dbra` bounds (image < 256 KB, < 64 K relocs).
   The loader reports every outcome on serial: a wrong blob magic, an
   allocation failure, `library copied to RAM and relocated`, then exactly
   one of three results: `library started`; `library declined to start;
   image freed` (the library returned NULL, which by contract means it
   registered nothing that references the image); or `a pcie.library is
   already resident; image freed` (the library's init returns the base of an
   already-resident one so a second load shares it, and the loader's own
   image would then be referenced by nothing). "Started" means the returned
   base's `lib_IdString` points inside the loader's own image; anything else
   is not ours. The already-resident branch is not reachable by any real
   boot (the ROM library always initialises first) and has not been
   exercised by a run. Every marker string the tests look for is asserted to
   exist in the embedded ROM, so rewording a message in `pcie-diagrom.s`
   fails the test instead of silently weakening it. Staleness is guarded two ways: `scripts/build-pcie-rom.sh
   --check` (needs vasm; also re-verifies `ROM_BASE` agreement) and a plain
   `cargo test` that parses the committed `pcie.library` and requires the
   ROM's embedded image and relocation table to match it.
   Host side: `Personality::Pcie` has the ROM (`ERTF_DIAGVALID`,
   `er_InitDiagVec = 0x1000`); `Personality::PcieDisk`
   (`--pcibridge=pcie-disk`) is the same product-7 identity **without**
   it, for images that load `LIBS:pcie.library`. **Which copy wins:** a
   library already in memory (the ROM one) is what `OpenLibrary` finds, so
   a `LIBS:` copy does *not* override it — an earlier draft of this
   document claimed it would; it cannot without removing the resident
   copy. Use `pcie-disk` to exercise the disk build.
   Since 2026-12-25 the ROM has a second blob, `boot.modules`, which starts drivers that
   the host puts on the board (`docs/boot-modules.md`), and a `da_BootPoint` that starts
   DOS for them.
3. ROM safety is a hard constraint on the code: **no writable
   statics**, state in the base/`AllocMem` block. Start-up ordering is the
   *board ROM's* resident (`pcie.rom`, `RTF_COLDSTART`), which Kickstart starts
   with the other boards' ROMs at `romboot` (-40), whatever its own priority says
   (`docs/boot-modules.md` section 1); the library's own Resident is not scanned.

## 11. Verification plan (positive evidence)

The platform norm is silent failure; each claim needs serial-marker or
real-ROM evidence, not absence of complaint.

- **Probe tool** `m68k/pcie-library/PCIEProbe` (`pcieprobe.c`), public
  API only, narrating `PCIEPROBE…` lines. Asserts: vector-table length and
  a spot-check of selected LVOs; the four §6.1 LE values on the
  virtio-net stub; BAR address/size/flags attrs and their round-trip
  through `ObtainPCIRegion`/`pci_logic_to_physic_addr`; aperture
  master-abort all-ones; DMA identity; `FindBoard` tag widths and the
  memory-range "never match" quirk; ownership obtain/release/second
  obtain failing; `AllocIntVectors` return values for each flag
  combination, the server being called through a real `INTX_TEST`
  `INT2` dispatch, and mask/unmask; hostile calls (bogus `pci_dev *`,
  NULL addresses, over-long regions) failing closed.
- **Real-ROM test** `…_pcie_probe_proves_the_pcie_library_api`:
  Kickstart 3.2.2, pcie personality, patched HDF; `PCIEPROBE result:
  ALL PASS`, no ` FAIL` line, **no Prometheus code in the boot**; BAR
  PCI address cross-checked against `--inspect`'s host-side read, as for
  Prometheus.
- **Default mode unchanged:** the existing
  `…_pciprobe_proves_the_prometheus_library_api` and the full real-ROM
  baseline still green.
- **First real driver:** Emu68 `virtionet.device` against
  `VirtioNetStub` (the Emu68-tools `virtionet.device` submodule is empty in the local
  checkout — pull it first), then `sata.device` against a
  virtual AHCI function. Running the *built binary* is allowed by the
  firewall.
- Host unit tests for the extended-config bounds, personality
  selection, and the exclusivity error.

## 12. Plan (maps to issue #18)

1. **This document** and `pcibridge-protocol.md`'s personality
   section. *(done)*
2. Host: product-7 personality + option + exclusivity check; 4 KB
   per-function config; unit tests. *(done 2026-12-09:
   `Personality`, `with_pcibridge_personality`, `--pcibridge=pcie`,
   extended config answers `0`; real-ROM
   `…_configures_the_pcie_personality_as_product_7`. Note the
   exclusivity check is a construction-time panic, since the CLI
   builds exactly one bridge.)*
3. `m68k/pcie-library/` (gcc, disk-loadable) + probe + build and
   HDF-patch scripts. *(done 2026-12-09, built with the AmigaDev 16.2
   rc27 GCC: `scripts/build-pcie-library.sh`,
   `scripts/patch-pcieprobe-hdf.sh`.)*
4. Real-ROM test as above. *(done:
   `kickstart_3_2_2_a1200_pcieprobe_proves_the_pcie_library_api` —
   `PCIEPROBE result: ALL PASS`, no ` FAIL`, no Prometheus code in the
   boot; wrong-personality boot fails closed.)*
5. ROM packaging (§10.2) with serial markers from each library's own
   init before DOS. *(done 2026-12-09:
   `kickstart_3_2_2_a1200_pcie_board_rom_makes_the_library_resident_with_no_files`
   and `…_emu68_virtionet_device_runs_on_the_board_rom_library` boot
   images carrying **no library files**; the loader's own serial marker
   proves the ROM path, and the disk form's tests assert it is absent.)*
6. First real-driver proof (§11). *(Emu68's `virtionet.device` done
   2026-12-09, see §12a; `sata.device` runs since then against QEMU's AHCI
   controllers on the UEFI board, §14.)*
7. Docs in the same commits: `docs/device-ledger.md` row for product 7,
   ADR 0005 / `pci-library.md` status lines, `docs/combined-roadmap.md`.

## 12a. Step 6 result: Emu68's `virtionet.device` runs unmodified

Emu68's own `virtionet.device`, built from their unmodified source by
`scripts/build-amigaports-drivers.sh` (their CI keeps artifacts for only two
days and publishes no release, so there is no binary to download), runs on
real Kickstart 3.2.2 against this library with `--pcibridge=pcie-disk`
(library from `LIBS:`; the same run from the board ROM is
`…_emu68_virtionet_device_runs_on_the_board_rom_library`):
`kickstart_3_2_2_a1200_emu68_virtionet_device_runs_on_our_pcie_library`.
`VNetTest` (our SANA-II tool) opens it, reads the station address, goes
online, transmits a frame the host records byte-for-byte, and receives the
harness's reply — a full virtio-net round trip, with no Prometheus code and
none of our own driver on the image.

What the real binary exercises that our probe did not, and what it taught:

- **The handler's return value is D0, not the Z flag.** Their handler is
  `ULONG isr(D0 irq, A1 data, A6 SysBase)` returning 1/0, flags arbitrary.
  Our first dispatcher read the Z flag after the call, which would have
  been wrong for exactly this client (§8.2 corrected; the library now
  tests D0).
- **BAR mapping goes logical → bus → logical**: `GetBoardAttrs`
  (`PRM_MemoryAddrN`, `PRM_MemorySizeN`, `PRM_MemoryFlagsN`; it insists on
  exactly three answers) → `pci_logic_to_physic_addr` →
  `ObtainPCIRegion(bus, size)`. Our §5/§7 contract matched.
- **DMA:** `AllocateDMAMemoryForBoard` with `MEM_NONCACHEABLE`, then the
  driver demands the block be *bus-contiguous* (translates both ends) —
  satisfied by identity translation of RAM.
- **Vectors:** `AllocIntVectors(1,1,MSIX|INTX)` returns 1,
  `GetIntVectorType` is `INTX` (`MSIX` where the host takes messages, §8.5), `AddIntVectorServer(…, 0, …)`.
- The failure that first looked like a library problem was **our test
  tool**: `VNetTest` posted its `CMD_READ` with packet type `0`, a
  wildcard that exists only in our own driver. SANA-II has none, and
  Emu68's driver rightly classed the reply as unclaimed (it received it:
  length 36, type `$88B5`, IRQ claimed). `VNetTest` now reads with the
  explicit type; our own driver and `SanaConform` still pass.

## 13. Open points

- `pci_find_slot`'s `devfn` is a `ULONG`: callers pass a byte, but we
  mask to a byte rather than reject larger values. Reconfirm with a
  driver that uses it.
- Whether `AddIntVectorServer` should *chain* several servers on one
  vector (matters only for layering, §9). Single-owner for now.
- `PRM_ConfigArea` is unanswered (§5.2). If a driver that needs it
  turns up, the answer would have to be a real mapped config window.
- A registered AUTOCONFIG manufacturer id is still needed before
  hardware (same stand-in caveat as the other cards).

## 14. Real PCIe on the QEMU/KVM boards (Phase 4)

Everything above runs against the hosted runner's *virtual* bus. The
roadmap's Phase 4 path for real devices is different and cheaper than
modelling them: give the boards a real-ECAM `PciBackend` so whatever the
host provides — QEMU's AHCI and NICs, a VFIO-passed-through card, a real
root complex — appears on the guest's bus through the unchanged `pcibridge`.
That is how a virtual SATA controller reaches `sata.device` without us
writing an AHCI model.

**Milestone 1 (done, `board-qemu-q35`)**: the backend and the path, proved
from Rust with no 68k guest.

- `machine_core::acpi` finds the ECAM window (RSDP → XSDT/RSDT → `MCFG`),
  bounds-checked against hostile tables. On q35 under OVMF it is
  `0xE0000000`, buses 0–255 — not the `0xB0000000` of the textbook, which
  is why it is discovered, never assumed.
- `machine_core::pci_ecam::EcamBackend` implements `PciBackend` over an
  `Mmio` seam (the board supplies the volatile accesses; the backend is
  safe code and unit-tested). Config cycles are bus/device/function/offset
  checked before they touch hardware. **The aperture is a narrow door:**
  memory accesses reach hardware only inside an allow-list of windows —
  here the root bridge's firmware-assigned MMIO ranges, from
  `EFI_PCI_ROOT_BRIDGE_IO_PROTOCOL.Configuration()` (`0x80000000`–
  `0x81100000` on q35) — otherwise the guest-writable `APERTURE_BASE` would
  be a window onto host RAM, the APIC and flash. **INTx needs no interrupt
  controller:** each function with an interrupt pin is polled for config
  STATUS bit 3 (masked by COMMAND bit 10) and ORed onto INTA–D, cached and
  refreshed every 32 `intx_levels` calls because config reads on a real bus
  are slow. Cards from before PCI 2.3 have neither bit: §14.7.
- `board-qemu-q35/src/pci.rs` is the only `unsafe` (physical-memory reads
  and volatile MMIO) and the self-check. It attaches `pcibridge`
  (`Personality::PcieDisk`), places it with the AUTOCONFIG base writes,
  enumerates bus 0 **through the bridge's registers**, and reads each AHCI
  controller (class `010601`) through the aperture: `VS 0x00010000`
  (AHCI 1.0, inside `sata.device`'s accepted range), `CAP 0xc0141f05`,
  `PI 0x3f`, with word and long accesses agreeing and addresses outside the
  windows reading all-ones. CI asserts `PHASE4 BOARD-QEMU-Q35: PCI CHECKS
  PASSED` and both controllers (`scripts/run-qemu-q35.sh` adds a second
  `ich9-ahci`, with a null-backed disk, beside the built-in one UEFI uses).

**What a guest may write.** Config writes are refused (and counted; the
board check fails on any) for bridges — recognised by base class `06` or a
type-1/2 header, read live on every write — and for functions that do not
answer (vendor `FFFF`), because rewriting a bridge could move the ECAM
window or the decode ranges and walk round the aperture allow-list.
Everything else, BARs and COMMAND included, is writable, as a driver and the
BAR assigner need. **Not confined:** a bus-master-enabled device DMAs
wherever its guest-written descriptors say; on real hardware that is the
IOMMU's job (VFIO), and there is none under UEFI on q35 — the board check's
aperture test is named for CPU accesses only.

**Milestone 2 (done: a, b and c).** The
three gaps below are closed in the
protocol first (`docs/pcibridge-protocol.md` §4a: `FEATURES`, `WINDOW_*`,
`DMA_TABLE`; version unchanged, all zero on a host that says nothing),
then in the library, then proven on the q35 board. Part (a), the host side
and core, is in `machine-core`: `PciBackend::{host_layout, dma_mapped,
dma_bus_base}`, `VirtualPciBus::{firmware_assign, with_dma_offset}`,
`EcamBackend` reporting its lowest 32-bit window as the layout with
firmware-assigned BARs and host-physical DMA. Part (b), the library
(§4 item 2, §7.2): it reads the policy once at init, keeps firmware's BARs,
picks the aperture bank, and translates through the DMA table. The hosted
runner can now present a real-host-shaped bus (`--pcibridge-layout=host`:
BARs preassigned in `0x80000000`–`0x81000000`, RAM at bus address = guest +
`0x10000000`), and the real-Kickstart tests run the probe and Emu68's
unmodified `virtionet.device` against it, in both the disk and ROM forms.
**Negative control, run:** the same library told to ignore the DMA map
fails Emu68's driver in that layout (`io_Error 10`), so the translation is
what carries the round trip. Part (c), `board-qemu-q35`: with QEMU's real
AHCI controllers behind the real ECAM backend, a Rust-side driver on the
board reads the bridge's registers and checks them against the facts, then
runs `sata.device`'s own sequence (engine stop, command list / FIS / table,
IDENTIFY, 512-byte PRD) against the extra `ich9-ahci` — with every DMA
address taken from the bridge's DMA table. On q35 the table maps chip RAM
(guest `0`) to the buffer's real host address (`0x1d8fd020`-ish, below 4 GiB);
the model `QEMU HARDDISK` and 32768 sectors arrive in guest RAM, `PRDBC`
is written back into the command header, and the completion interrupt
appears in `INTX_STATUS` and falls on acknowledge. Findings worth keeping:
the chip-RAM buffer is not 1 KiB-aligned, so the command list address must be
nudged until its **bus** address is (exactly what `sata.device` computes from
`pci_logic_to_physic_addr()`), and a freshly reset `MachineBus` has the 512 KB
ROM overlay at address 0, so guest reads below it see the ROM.

The library fails closed where the host's description is bad: a host that
advertises `DMA_MAP` but publishes no usable region makes translation
**fail** rather than fall back to the identity; a malformed window places no
BARs rather than rewriting firmware's; a BAR the library refuses to place
does not get memory decode enabled; the aperture bank is chosen to cover the
most BARs; and a bus address of 0 (indistinguishable from NULL) is refused.
These edge branches are covered by reasoning, not by a host that produces
them; the layouts exercised end to end are the legacy and the host one.

What milestone 1 deliberately does **not** do, and what it showed M2 must
solve (none of it is a surprise; the real bus just makes it concrete):

- **BAR policy.** The library assigns BARs into `0x20000000..` (a PCI-space
  constant). On q35 that range is RAM, and firmware has already assigned
  every BAR inside the root bridge's window (the AHCI ABARs are at
  `0x81010000`/`0x81011000`). The library must take its window from the
  host (or keep firmware's assignments) — a `pcibridge` protocol addition.
- **DMA addresses.** The library treats bus address = guest physical
  address, true only in the hosted runner. Here the 68k's RAM is a host
  buffer, so a bus-mastering device needs host addresses: the bridge must
  publish a per-region translation and `pci_logic_to_physic_addr` must use it.
- **Interrupt delivery** is polled status only; fine for a shared level
  line, but its latency and storm behaviour are untested with a live device.
- ARM: see §14.2 (the UEFI board retargeted to QEMU `virt`).

### 14.1 M3: the real sata.device on the real AHCI controller

The question M2c left open: M2c proved the *Rust* side could drive QEMU's
AHCI controller through `EcamBackend` and the host layout; M3 asks whether a
**guest** can, with a driver nobody on this project wrote.

`board-qemu-q35` now boots **Kickstart from the ESP** when `\KICKSTART.ROM`
is there (staged by `KICKSTART_ROM=… scripts/run-qemu-q35.sh`), and only
then attaches the `pcibridge` (pcie personality, board ROM) to the real ECAM
bus it built for the M1/M2 checks. Without that file it boots its embedded
AROS exactly as before and no bridge is attached — what public CI asserts is
unchanged. (Since 2026-12-26 AROS gets the bridge too in the interactive mode, if there are drivers to start: `docs/usb-image.md`.) Kickstart runs with larger limits (6000 frames, 4G instructions);
it is a much longer boot.

`scripts/test-q35-sata.sh` (by hand: it needs licensed media) then:

1. builds the **unmodified** AmigaPorts `sata.device` (MPL-2.0, from their
   source, `scripts/build-amigaports-drivers.sh`; same firewall arrangement as the
   virtionet build — fetched to a scratch dir, built to the git-ignored
   `nondistribution/emu68/`, only run; `SATA_DEBUG` on so it narrates);
2. patches `Devs/sata.device` and `C/SataProbe` into a copy of the boot
   image, asserting the image has **no** `pcie.library` (it must come from
   the board ROM);
3. gives QEMU a raw 16 MiB image on a second `ich9-ahci` whose sectors hold
   a known pattern (`scripts/make-sata-test-img.py`);
4. boots, and `SataProbe` — a plain CLI program using only the public exec
   device interface — finds the test disk **by a signature in sector 0**
   (never by unit number: the driver also finds q35's own AHCI), checks the
   geometry, reads seven scattered sectors and an 8-sector run against the
   host's pattern, writes 8 sectors, flushes, and reads them back;
5. **after QEMU exits, the host verifies the image file**: the guest's 8
   sectors are there and the other 32760 are untouched.

Result: it works first time, in the order the tests are run. The driver's
own narration shows it finding both AHCI controllers through `pcie.library`
(`00:02.0` and `00:1F.2`), reads match byte for byte, and the write is in
the file. Nothing in the library or the driver was changed to make this so.

What this does and does not prove: the driver issued real AHCI commands
(PRDT, command list, FIS) whose addresses `pcie.library` translated through
the host's DMA map, on a real controller, and completed through the INTx path
M2 built. It is *one* drive on *one* controller type under QEMU's TCG, and
the disk behind it is a plain file. It says nothing about ARM SoC
controllers, DMA coherence, or an IOMMU (section 14, last list).

### 14.2 The same board on ARM (QEMU `virt`, EDK2)

ADR 0001's claim that SystemReady ARM is a retarget held for PCIe too: the
unchanged `board-qemu-q35` crate, built for `aarch64-unknown-uefi` and run as
`ARCH=aarch64 scripts/run-qemu-q35.sh` under QEMU `virt` + EDK2, needed **no
source change** for ECAM. ACPI MCFG gives the window (`0x4010000000`, 256 MiB
here), firmware assigns the BARs, the root bridge's windows come from
`PciRootBridgeIo`. Proven on 2026-12-10:

- the whole M1/M2 suite passes (enumeration, AHCI registers through the
  aperture, host layout, DMA map, a real IDENTIFY with the completion interrupt
  reaching `INTX_STATUS`);
- `ARCH=aarch64 scripts/test-q35-sata.sh`: the unmodified `sata.device` on
  Kickstart reads and writes the real AHCI disk, host-verified;
- `ARCH=aarch64 scripts/test-q35-dt.sh`: `DTProbe` `ALL PASS` (tree matches
  the bridge registers).

`ACCEL=hvf ARCH=aarch64` runs the same board natively under Apple's
Hypervisor framework (`-cpu host`): identical results and instruction counts
(200 frames, 10,016,090 instructions), and the host-verified SATA test drops
from 13.1 s to 9.0 s. Under hvf the guest is a real ARM CPU running the
firmware's own mappings, so it is a slightly stronger check of the MMIO
attributes than TCG is.

What this does **not** prove, and why it is still true of real ARM hardware:
QEMU's PCI is cache-coherent and has no IOMMU, so the DMA map is an identity
of host physical addresses and no cache maintenance is exercised. On a real
SoC the bus-master path needs cache clean/invalidate around DMA (or
non-cacheable buffers), a translation through the IOMMU where one is in the
way, and the MMIO accessors may need explicit barriers where UEFI's mapping
is not Device-nGnRnE. EDK2 mapped the windows suitably here; that is firmware
behaviour, not something this code guarantees. Link training and BAR
assignment remain the firmware's.

The bare-metal `board-qemu-virt` (no firmware, `-kernel`) is **not** given
PCI: nothing there assigns BARs, and the UEFI route above is the supported one.

### 14.3 Every BAR reachable, and the bus shared in interactive mode

**Proven 2026-12-13:** AmigaPorts' unmodified `virtiogfx.card` (MPL-2.0,
built by `scripts/build-virtiogfx-card.sh`, installed by
`scripts/patch-virtiogfx-hdf.sh`) drives QEMU's `virtio-gpu-pci` through this
library on the UEFI board: Kickstart 3.2 cold-boots straight into a
1280×800×32 Workbench on the GPU's head, on ARM (`ACCEL=hvf`) and on q35
(TCG), interactive mode, no host change beyond what is below. It was the
first client that needed all three of these.

**64-bit BARs above 4 GiB, through aperture slices.** Firmware puts virtio's
64-bit prefetchable register BAR at `0x80_0000_8000` (ARM) or
`0xC0_0000_8000` (q35), far from its 32-bit BARs at `0x1000_2000` /
`0x8101_2000`. One 8 MB bank cannot hold both, and a 32-bit `APERTURE_BASE`
cannot reach the first at all. The card now offers 128 slices of 64 KB (16 of 512 KB at first), each
with its own 64-bit base (`docs/pcibridge-protocol.md` §5a). With slices
the library keeps every firmware BAR: each gets a run of consecutive slices
starting at its address rounded down to 64 KB (BARs sharing a run reuse
it), and `base_address[]` is the aperture address of its first byte. The
smallest BARs go first (since 2026-12-25), so that a big card's frame buffer
does not take the slices another card's registers need. The price: a BAR of
8 MB, the whole aperture, is mapped only if it is the only one. Before, it was
mapped only if it came first, and then no other card had an address. Serial
narrates the table: `aperture slice 1 to 1 -> PCI $00000080:00000000`, a line for each run. A BAR that
finds no free run, or is larger than the aperture, is unmapped and narrated. Since 2026-12-27 a BAR of
1 MB or more goes outside the aperture first (§14.9).
Without `SLICES` the library falls back to the single bank, exactly as
before.

**RAM must be DMA-reachable.** The card allocates one
`width*height*8` block of DMA memory and hands the GPU its 32-bit bus
address. The DMA table already maps fast RAM (`MachineBus::dma_regions`),
but its bus address is the host physical address of the board's buffer,
which UEFI is free to place above 4 GiB. `board-qemu-q35/src/fast_ram.rs`
now tries every size below 4 GiB (`AllocateType::MaxAddress`) before any
size anywhere, since smaller reachable RAM beats larger RAM no driver can
use, and says on serial which it got: `fast RAM ... at 0x4be42000 (below
4 GiB: DMA-reachable)`. Chip RAM, also in the table, comes from the same
below-4-GiB pages. Above 4 GiB, translation refuses rather than truncates
and the driver declines, as it should.

**Interactive mode shares the bus.** Before this, interactive mode (the
try-it VM, `\M68K.CFG` `interactive`) gave the guest no PCI, because the
host itself drives some functions there: the disk `hostblk` serves through
firmware's Block I/O, the ESP, the GOP display it presents on, the
virtio input devices it reads. `pci::hand_over` now splits the bus:

- The guest has bus 0 and, since 2026-12-25, every bus behind it
  (`EcamBackend::confine_guest_below`), as firmware numbered them. In a real PC most
  cards are behind a bridge. The rules below hold on all of them, so a disk behind a root port that
  the host does not use is the guest's now, and firmware's driver lets go of it. The buses
  of another root bridge stay the host's. Behind a PCIe port only device 0 is shown: there is a link to
  one device, and some may answer under the other numbers too.
  Without interactive mode nothing is divided, and the guest still sees bus 0 only.
- **The bridges between them are turned on** (`EcamBackend::open_bridges`): memory, ports
  and bus mastering. Firmware need not have done it for a card it has no driver for, and the guest
  cannot, as it does not write to bridges. A window that nobody set would be at address 0, over
  the PC's own ports, so it is shut first. A BAR of the bridge's own that is at 0 would answer there
  as well: that half, memory or ports, then stays off, and the log says so. OVMF leaves them on; with them turned off by hand
  the card behind them was dead without this, and ran with it.

- The PCI function behind each handle the board uses (found through its
  device path and `EFI_PCI_IO_PROTOCOL.GetLocation`): the disk, the ESP,
  the GOP it presents on, and every console-input, pointer and serial
  handle (UEFI input is interactive mode's fallback, e.g. a USB keyboard
  behind an xHCI; not with `usb = guest`, `docs/usb.md`); and every virtio input device (`1af4:1052`). These are
  **hidden** with
  `EcamBackend::hide`: its config space reads all-ones to the guest, its
  config writes are dropped and counted, it is not polled for INTx. The
  host's own config accesses (`host_config_read`) are unaffected. The only function of a
  device is hidden under all eight function numbers, since it may answer to them.
- A device whose function 0 ends up hidden, because it is kept or because
  its firmware driver will not let go, has all its functions hidden (any
  bridge among them aside), with none disconnected: a guest scan that finds function 0 absent never looks at
  functions 1–7. Function 0 is disconnected first so that this can be
  decided before the siblings are touched. The guest does not find a bridge among them
  either, so the buses behind that one stay the host's.
- **What the host keeps is what it uses, and no more** (owner's direction, 2026-12-25): the guest
  is this machine's operating system, so it is not kept from hardware for the PC's
  safety. The SMBus controller is the guest's, for one.
- Bridges are never kept or hidden. They stay visible and read-only, as
  always: an ISA serial port's or PS/2 keyboard's handle leads to q35's LPC
  bridge at `00:1f.0`, and keeping it whole would take the AHCI controller
  and SMBus beside it away from the guest.
- Every other function is the guest's, and **firmware's driver is
  disconnected from it first** (`DisconnectController`): QEMU's trace shows
  `VirtioGpuDxe` resetting the GPU (`set_scanout res 0`, `res_unref`)
  before the guest library ever touches it, so firmware and the guest never
  drive one device. A function whose driver will not let go is hidden
  instead.
- Everything the host keeps is hidden before any driver is disconnected. If
  one cannot be hidden (the list is capped at 64), the guest gets no PCI at
  all, and no firmware driver has been touched. A full list met later, at a
  refusing driver, also ends with no PCI, and stops before any further
  disconnect. The serial log lists every function and its fate.

**Not confined by hiding:** a hidden function's BARs are still inside the
aperture allow-list, so a guest that already knew their addresses could
reach them through a slice. Nothing on the guest side learns them (config
space reads all-ones), so this guards against accidents, not a hostile
guest. The DMA caveat of §14 stands.

**Known limits, for the next step:** the board still presents on firmware's
GOP (QEMU's `ramfb` on ARM, the VGA on q35), so the RTG screen is on the
GPU's own QEMU console (`screendump device=gpu0`, or a second QEMU display
head), not in the board's window. (Absolute pointer positions were scaled
to the chipset canvas at first, which left the pointer in the RTG screen's
top-left corner. Fixed the same day: `docs/input-protocol.md` §16.) Which display the board presents on is firmware's first GOP handle:
in both runs it was not on PCI (ARM's `ramfb`, or firmware's console
splitter), or the VGA on q35, so the GPU went to the guest. A firmware that
listed the GPU first would make the board keep it, and say so in the log. Since 2026-12-25, when
the first is the console splitter, the host keeps every function with a GOP: the splitter
shows on all of them, and in a real PC the one with the screen is usually behind a root port,
which is the guest's now. So a guest's GPU needs another display beside it that firmware
lists as a device, as ARM's `ramfb` is. With `display = guest` it can be the only one (§14.8).

### 14.4 Real message interrupts on x86

**Built 2026-12-24** (`board-qemu-q35/src/irq.rs`). A function's MSI or MSI-X now
interrupts the host's processor on the x86 UEFI board, and the bridge hands it to
the guest as `docs/pcibridge-protocol.md` §8a says. Nothing above the backend
differs from the hosted runner.

- **Vectors.** The board takes 32 of the processor's from firmware, through the PI
  specification's CPU Architectural Protocol, and points messages at its own
  local APIC, in xAPIC or x2APIC mode. Firmware keeps its interrupt table and
  its timer.
- **The handler** sets the vector's bit in a static and acknowledges the APIC,
  no more. The bridge collects the bits when it is next asked, at least once a
  raster line (64 µs), so that is about how late the guest may learn of one. An
  interrupt also ends the halt of an idle board.
- **Self-test first.** The processor sends itself all 32 vectors, up and back
  down, so one that is not acknowledged is noticed too. The log then says `IRQ
  SELFTEST PASSED`. If anything is missing, it says why, `MESSAGES` stays off
  and drivers get INTx.
- **ARM** has none of this yet and stays on polled INTx. A GICv2m frame would fit
  the same seam (`EcamBackend::set_messages`).

The board's own check, in CI, uses two QEMU devices that interrupt when told to.
`edu` first proves INTx on both architectures. On x86 it then sends real MSI:
nothing before the vector is open, one message each time after, to `INT2` and
not to `INTX_STATUS`, nothing once released. `e1000e` sends MSI-X on three
vectors, each arriving on its own slot.

With an Amiga driver: AmigaPorts' unmodified `sata.device` asks for MSI before INTx,
and gets it on QEMU's AHCI controllers. `scripts/test-q35-sata.sh` (real Kickstart,
by hand) now also requires that they interrupted by MSI: 48 times for its reads and
writes, which the host verifies in the disk image as before. Emu68's
`virtionet.device` gets MSI-X on QEMU's virtio-net card (§14.5).

Not proven:

- **A real PC, KVM or VFIO.** Only QEMU's emulated processor has run it, in xAPIC
  mode; x2APIC is untested.
- **Interrupt remapping.** Firmware that leaves it on would swallow or redirect
  messages. The self-test cannot see that, as the processor's message to itself
  does not go that way.

### 14.5 BARs within a driver's reach, and the first network card

**Built 2026-12-24.** §14.3 made BARs above 4 GiB reachable for the CPU. A driver
that turns its BAR's address into a PCI address and back still failed, as those
calls carry 32 bits (§7.2); Emu68's `virtionet.device` does so, and could not
open its card.

So in interactive mode the board now moves the guest's 64-bit BARs from above
4 GiB to free room in the window the bridge tells the guest of (`WINDOW_BASE`), if
that is the one of bus 0's root bridge, after firmware's drivers
have let go and before the guest sees the bus (`pci::lower_bars`,
`EcamBackend::move_bar`). Behind a bridge the room is what that bridge passes on, within the
same window. What is free it learns from firmware
(`EFI_PCI_IO_PROTOCOL.GetBarAttributes`, which has every BAR's size) and from the
bridges' ranges, so no function that is in use is touched. It moves nothing
if a BAR in the window is not among those firmware reports, or an expansion ROM
is switched on. A BAR that finds no room stays, and slices reach it as before.
The log says which it was.

**When firmware tells of no window below 4 GiB** (2026-12-31). A root bridge's `Configuration()` lists
only what firmware has given to cards. On QEMU's ARM machine with nothing but 64-bit BARs, it put
all of them above 4 GiB, so there was no window at all: the library took its fixed region for one, where
nothing answers, and Kickstart found no disk. Now the board looks for the unused range itself (`pci_room.rs`),
only on ARM, and only if there is one root bridge and all that it tells of is above 4 GiB. Two sources have to agree: the ranges that
ACPI's `DSDT` says a bridge passes on (`machine_core::acpi::find_bridge_memory`, which looks for the descriptors and does
not run the table's code), and firmware's map of the address space (`GetMemorySpaceMap` of the DXE Services), where the
range has to be memory-mapped I/O, uncached and nobody's. All config space that `MCFG` names is cut out. If they do not agree, all stays as it was.
Not on a PC: there the chipset's own registers can be within the bridge's ranges without firmware saying so, and some card is
always below 4 GiB.
`ARCH=aarch64 scripts/test-install.sh` runs on such a machine.

`scripts/test-q35-virtionet.sh` (real Kickstart, by hand; both architectures) runs
that unmodified driver on QEMU's virtio-net card: `VNetTest` sends a frame out of
the virtual machine, `scripts/net-reply-peer.py` answers it, and on x86 the card
must have interrupted by MSI-X. This is the first network traffic from the guest
that leaves the machine. A TCP/IP stack runs over it too (§14.6).

### 14.6 TCP/IP: PrismNet

**Proven 2026-12-24.** [PrismNet](https://github.com/lainejones/PrismNet) 1.0.23 and 1.0.24, a
TCP/IP stack for AmigaOS with its own `bsdsocket.library`, runs on this board over
Emu68's `virtionet.device`, under a real Kickstart. It is GPL-3.0-only: we run its
released binaries unmodified, and copy nothing from it. Nothing in the machine had
to change for it.

`scripts/test-q35-prismnet.sh` (by hand, as it needs a Kickstart ROM) boots with QEMU's
user network. The guest gets its address by DHCP, pings, downloads 1.5 MB whose MD5
must be right, and uploads 512 KB to a sink that counts; on x86 the card must have
interrupted by MSI-X. By hand, on ARM: a name looked up by DNS and a page fetched from
the internet, and PrismNet's monitor on the Workbench of a virtio-gpu, so that two
drivers share `pcie.library`. `scripts/patch-prismnet-hdf.sh` makes such a disk.

On an Apple silicon Mac, from the `httpbench` of PrismNet 1.0.24 (three downloads of 1.5 MB a
run; two runs, but one for the emulated ARM):

| QEMU | ping | download | with 1.0.23 | upload | connections |
|---|---|---|---|---|---|
| x86, emulated (MSI-X) | 7 ms | 974 KB/s | 706 KB/s | 560 KB/s | 96/s |
| ARM, emulated (INTx) | 3.6 ms | 1684 KB/s | 967 KB/s | 979 KB/s | 157/s |
| ARM, HVF (INTx) | 0.6 ms | 10805 KB/s | 1894 KB/s | 9721 KB/s | 1391/s |

**Use 1.0.24 or later.** Before it, downloads started slowly on QEMU's user network: a packet
capture showed three waits, about 0.7 s in all. PrismNet acknowledges
every 8 full segments, or at once when the sender sets PSH
(its `docs/PERFORMANCE.md`). QEMU's user network rarely does (4 of 4168 data segments in the capture), so
while it sent fewer than 8 segments at a time it waited for PrismNet's 250 ms timer. 1.0.24
acknowledges as well when the sender has paused for 20 ms (its release notes).

### 14.7 Cards older than PCI 2.3, on x86

**Built 2026-12-25** (now `board-cpu/src/pic.rs`, `EcamBackend::set_lines`). The bits that
§14 polls for INTx came with PCI 2.3. An older card pulls its line and says nothing
in config space, so its interrupts were lost without a word. That is most cards from the
Amiga's own time.

- **Finding them.** Software can set `INTx Disable` (COMMAND bit 10) on the newer functions
  only. The board tries it on each function the guest gets, once firmware's driver has let
  go of it, and puts COMMAND back.
- **Seeing the line.** A PC also brings its PCI lines to the old pair of 8259 interrupt
  controllers. Firmware chooses the input and writes it to the function's `Interrupt Line`
  register, and the 8259 tells whether an input is up even while it is masked. So the
  board masks everything, handles nothing and reads the levels, every fifth
  `intx_levels` call (about 0.3 ms), and every call while one is up. Only functions that need it are watched this way. The I/O
  APIC would need ACPI's `_PRT`, which is a program to be interpreted.
- **Setting up.** The inputs must be level-triggered. OVMF leaves the 8259 unused and
  edge-triggered, with an old interrupt still caught in it, so the board sets it up afresh
  (only if every input is masked) and then sets the inputs that functions are on.
- **`INTx Disable`** of an older card is kept by the board, as the card has none: reads
  of COMMAND show it and the line is not listened to while it is set, which it is until the card's driver
  adds its server, and after a reboot again. So `pcie.library` masks an older card like any
  other, and so does `prometheus.library` since 3.1.
- **The log** names each older card and its line, or says that its interrupts are `LOST`,
  and why. The progress lines count the interrupts.
- **ARM** has no such line yet. `HostLines` asks the board which line a function is on, so
  the interrupt controller's pending bits can take the same place.

**Proven in QEMU only, with newer cards taken for old ones**, as QEMU has none so old. In CI,
`edu` has to raise and drop its line on the 8259, twice. By hand, `interrupts = lines` in
`M68K.CFG` takes every card for an old one and offers no messages: `CARDS=old
scripts/test-q35-virtionet.sh` and `test-q35-prismnet.sh` pass that way, with Emu68's
unmodified `virtionet.device`. The download runs at about 1000 KB/s, with some 1280 interrupts. A reboot in the
middle of a download leaves the next one intact.

Not proven, or not there:

- **A real old card, a real PC, KVM or VFIO.** Firmware on a newer PC may not route its lines to
  the 8259, or not say where; the log would then say `LOST`. Under VFIO, QEMU may wait for an
  acknowledgement at the interrupt controller that this board never sends. QEMU's
  `x-no-kvm-intx=on` should avoid that.
- **A line shared with a function that nobody drives,** or that the host keeps. If that one holds
  the line up, the guest is interrupted over and over for nothing while a driver listens
  to another on it.
- **What the 8259 caught earlier, in an emulated PC.** A real one's inputs follow their lines once
  level-triggered; QEMU's change only when the line does. So under QEMU a line that is up
  when the board sets up is not seen until it rises again. And had firmware used the 8259 itself,
  which OVMF does not, an input that caught something would look up until
  the card's first interrupt.
- **Cards behind a bridge, on real hardware.** `BEHIND=bridge scripts/test-q35-prismnet.sh` has the
  network card behind a PCI bridge behind a root port, and the boot disk behind another
  root port, in QEMU, by hand: both libraries, all kinds of interrupts, on x86 and (this library) ARM. Not
  tried: a real bridge, and one whose window has no room for what is moved.
- **The period drivers.** Their library, `prometheus.library`, runs on the real bus
  (`docs/pci-library.md` §2a). One has been tried and runs in QEMU, for the RTL8139 (§2b there).
- **Port I/O by this library.** The bridge has a port window on x86 since 2026-12-25
  (`docs/pcibridge-protocol.md` §5b), and `prometheus.library` uses it. This library
  still leaves I/O BARs alone, and `legacy_io` is 0: no driver for it has needed them.

### 14.8 The display's card, for a driver of the guest's

**Works in QEMU, 2026-12-27; no real card tried.** With `display = guest` in `M68K.CFG` on the UEFI board the guest sees
the card that the board draws on. The board goes on drawing until a driver claims the card, and has it back after a
restart. So the boot menu and what comes before Picasso96 are seen as before, on the only screen there is.

```sh
scripts/build-virtiogfx-card.sh; scripts/patch-virtiogfx-hdf.sh
scripts/test-q35-display.sh                       # also ARCH=aarch64 ACCEL=hvf, GPU=virtio-vga
CASE=vga scripts/test-q35-display.sh              # a card whose firmware driver is left alone
```

- **The claim is the `PRM_BoardOwner` that every such driver sets** before it uses its card: `virtiogfx.card`, `intelgfx.card`,
  `nvidia.card` and `matrox.card` all do. Nothing in them has to change.
- **Firmware's driver stays loaded, and is not called any more.** To disconnect it could turn the screen off, and
  `intelgfx.card` goes on with the mode that firmware has set. Firmware's text console is silent too, as it draws. On ARM the board's log comes
  by that console, so there it stops until the display is back.
- **virtio is the exception:** firmware's driver for it waits for answers in rings that are gone once another driver
  has reset the device. So that one is disconnected at the claim, and connected again afterwards.
- **To have the card back**, the board enables on the function what firmware had enabled and has firmware set the
  mode again. In QEMU that repairs a VGA left in 320x200. Whether a real card's firmware driver
  sets a mode it believes to be set is not known. A virtio device is reset first: `virtio-vga` otherwise shows the guest's last picture.
- **The library sizes the card's BARs at every start**, while the board draws there. With decoding really off in between,
  a virtio driver of firmware's would wait for ever. So the bridge's host side does that part at once
  (`docs/pcibridge-protocol.md` §8b).
- **One card with a display only.** With several, or another display that is not on PCI, nothing says which one the user looks at, and it is as without the setting.
- BARs of this card stay where they are, also above 4 GiB (§14.5), as firmware is using them.

**Not there yet:**

- **A real card.** There is room for its memory since the same day (§14.9).
- **Native screens** after the claim: `docs/native-screens.md`. Without the setting `rtgboard` has them (`docs/rtgboard-protocol.md` §6b); with it that board is not attached.
- **`board-pc`**, where firmware is gone already. It would only have to stop drawing, but has nobody to set the mode again.

### 14.9 BARs too large for the aperture

**Works in QEMU, 2026-12-27.** `intelgfx.card` and `nvidia.card` have 16 MB of registers, `matrox.card` 16 MB of video
memory, `nvidia.card` up to 256 MB, and the aperture is 8 MB. So since 3.3 the library asks the bridge for a place outside the
board for every BAR of 1 MB or more (`docs/pcibridge-protocol.md` §5c), the largest first. Smaller ones go through slices as before, and so
does what the bridge refuses. A driver sees no difference: `PRM_MemoryAddrN` is the 68k's address, `ObtainPCIRegion` and the
translations know it.

**The MMU must know these addresses.** The first version read back everything that it wrote, and nothing of it arrived.
`68040.library` maps exec's memory and the boards in `expansion.library`'s list. All other addresses had one 4 KB page of RAM
in common. So the library adds a `ConfigDev` for each range (manufacturer `0x07DB`, product 11, which no board has). That is in time if
the library comes from the board's ROM, before `SetPatch`. Loaded from disk after `68040.library` it would be too late, so
then it does not ask for such places: BARs of up to 8 MB go through slices, larger ones have no address, and it says so.

```sh
scripts/test-q35-big-bars.sh                      # also ARCH=aarch64 ACCEL=hvf
```

It has a VGA with 256 MB below 4 GiB and an NVMe controller with 1 GB above. `PCIEProbe MEMORY` writes to both ends of each prefetchable BAR of 16 MB or more, and
QEMU's monitor has to find the same bytes at the PCI address. That is what counts, as the paragraph above shows.

**Speed:** 4 MB in longs to the VGA's memory take 0.04 s on ARM with hvf, about 100 MB/s, and 0.9 s with QEMU's emulated x86.
On a PC it is not known. How firmware has the memory cached decides there.

`prometheus.library` does not use this, so a card for the period's drivers still has to fit the aperture.

## 15. Fast RAM at the address it has in the PC

**Built 2026-12-25.** §7.2 has a guest address and a bus address for the same memory, and calls
that turn one into the other. AmigaPorts' drivers make those calls. The two of rondoval's
`emu68-driver-stack`, `nvme.device` and `xhci.device`, do not: on Emu68 the Amiga's address of
fast RAM is the Raspberry Pi's too, and they give the card the pointer as it is. Here that sent
an NVMe controller to memory of the host's.

So the UEFI board makes the addresses the same, for a Kickstart:

- **Where.** `fast_ram.rs` looks in firmware's memory map for up to 256 MB (at least 64) between
  16 MB and 2 GB: above the Amiga's 24-bit map, and below where those drivers stop looking. It
  prefers what is below 1 GB, as Kickstart places Zorro III boards from there up, and leaves
  them 128 MB.
- **How the guest knows.** No board announces the RAM. The device tree marks it, and
  `devicetree.resource` adds it to exec's memory (`docs/devicetree-resource.md` §4a). That is
  after the board ROMs before it have run and before any driver of `boot.modules` does. ExecBase
  is then in chip RAM.
- **If a board is placed over it,** the RAM is gone from the map before anyone has used it. The
  guest goes on with chip RAM only, and the progress lines say `NO FAST RAM`.
- **If there is no such memory** (an ARM machine whose RAM starts at 2 GB), or with `fast_ram =
  board` in `M68K.CFG`, fast RAM is a Zorro III board as before, and drivers have to translate.

**Drivers that do not translate must not run then.** Those two take their memory from what the
bare path `/memory` finds in the tree, if exec has it as fast RAM, and copy buffers that are
elsewhere. So fast RAM is the first memory node only if the bridge's DMA table has it at the
guest's own address. Otherwise chip RAM is, and they find no memory to use. This works for
drivers that look there; one that just takes any pointer cannot be stopped.

**Chip RAM** stays at 0 for the guest and elsewhere for the PC. On a PiStorm it is not the Pi's
memory at all, so drivers for Emu68 copy from it or do not use it.

**An IOMMU** could put any memory at any address for a card, chip RAM too, and would keep
cards off the host's memory. It would take a driver each for Intel's, AMD's and ARM's, and has
to share them with firmware. Not built. If the PC's is on already, no DMA of the guest's may work;
the log warns of that (Intel and AMD).

**Evidence:** `NAME=nvme.device scripts/test-q35-boot-module.sh` (by hand, real Kickstart, QEMU):
the unmodified `nvme.device` 1.10 boots from an NVMe disk, twice, on x86 and ARM.
`WRONG=otheraddress` has the RAM as a board, and the controller never gets an address from the
driver. `kickstart_3_2_2_a1200_is_told_of_fast_ram_without_a_board` (hosted, `--fast-ram-at`).
Not tried: a real PC, `xhci.device`, and an IOMMU that is on.
