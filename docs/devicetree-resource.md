# devicetree.resource — the machine's description, for guests that ask

**Status:** implemented in the hosted runner (2026-12-09, issue #19), and on the UEFI board and `board-pc` for a Kickstart; see §7
for what is proven and what is not. Written *before* the implementation, as
the licensing firewall requires: Emu68's `devicetree.resource` is MPL-2.0, so
the ABI facts below were recorded here in our own words and the code is
written from this document, not from their source.

## 1. Is it worth doing? (issue #19, plan step 1)

Surveyed 2026-12-09 against `Emu68-tools`. Who opens `devicetree.resource`:

| Consumer | What it reads | Verdict |
|---|---|---|
| `ListDeviceTree` | everything (generic walker) | **useful oracle**: run unmodified, it prints whatever we emit |
| `Emu68Info`, `Emu68Version`, `Emu68EDID` | `/emu68`, mailbox/EDID nodes | Pi/Emu68-specific; need nodes we will never emit, or properties of `/emu68` that ours has not |
| `i2c.library` | nothing (the call is commented out) | no |
| Emu68's `pcie.library` | `ranges`, `dma-ranges`, `bus-range`, `interrupt-map`, `iommus`… | **out of scope** (see below) |
| `sata.device`, `virtionet.device`, `bcm5720`, … | nothing | no |

So no driver we ran then needed it. (Since 2026-12-27 one is on its way: `emu68-common` 3 finds the clock of
`nvme.device` 1.11 there, `docs/timer.md`.) Its value is (a) our own guests can ask
the machine what it is without a bespoke register per question, (b) the
bare-metal boards can pass their firmware's description through, and (c) it is
the prerequisite for ever running Emu68's real `pcie.library`, which would
also need an interrupt controller library (`interrupt.library`), explicitly
out of scope. This is therefore scoped as **the resource and an honest tree**.
That does include its ABI, the structure layout of §2a among it, so that
any Emu68 tool that reads only generic nodes runs unmodified. It does not
include the Pi- or Emu68-specific nodes those tools look for, but for one property that says whose the addresses are.

## 2. The ABI (facts, recorded for implementation)

* A **resource** named `devicetree.resource`, version 1, `NT_RESOURCE`,
  found with `OpenResource`. Eleven read-only calls, SFD bias 6:

  | LVO | Call | Registers |
  |---|---|---|
  | −6 | `DT_OpenKey(name)` | A0 |
  | −12 | `DT_CloseKey(key)` | A0 |
  | −18 | `DT_GetChild(key, prev)` | A0, A1 |
  | −24 | `DT_FindProperty(key, name)` | A0, A1 |
  | −30 | `DT_GetProperty(key, prev)` | A0, A1 |
  | −36 | `DT_GetPropLen(prop)` | A0 |
  | −42 | `DT_GetPropName(prop)` | A0 |
  | −48 | `DT_GetPropValue(prop)` | A0 |
  | −54 | `DT_GetParent(key)` | A0 |
  | −60 | `DT_GetKeyName(key)` | A0 |
  | −66 | `DT_FindPropertyRecursive(key, name)` | A0, A1 |

  Library base in A6; results in D0. Keys and properties are handles the
  functions treat as opaque. They are pointers, as in Emu68's, and the
  structures they point to are themselves ABI (§2a): clients do walk
  them.
* **Semantics clients rely on:**
  * `DT_OpenKey` takes only **absolute** paths. `"/"` is the root. Each
    component matches a node name exactly, **except** that a node named
    `name@unit` also matches the bare `name` (so `"/memory"` finds
    `memory@0`). Anything not found, or a relative path: NULL.
  * Empty path components are skipped (`"/cpus/"` is `"/cpus"`); the
    contract above does not depend on it.
  * `DT_GetChild(key, NULL)` is the first child; `DT_GetChild(key, prev)` is
    the sibling after `prev` (so `key` is ignored when `prev` is given).
    A NULL `key` means the root. NULL at the end.
  * `DT_GetProperty` likewise enumerates properties.
  * `DT_GetParent(NULL)` returns the root; the root's parent is NULL.
  * `DT_FindProperty(NULL, …)` is NULL. `DT_FindPropertyRecursive` tries the
    node, then each ancestor to the root.
  * `DT_GetPropLen(NULL)` is 0; `DT_GetPropValue` of a NULL or zero-length
    property is NULL; `DT_GetPropName`/`DT_GetKeyName` of NULL return the
    constant string `"(null)"` (never NULL).
  * Values are **big-endian cells exactly as in the blob** (FDT is
    big-endian; so is the 68k, so no swapping), and the value pointer is
    valid for the life of the resource. `DT_CloseKey` is a no-op.
  * Enumeration order is not part of the contract. Ours is **document order**.
* The resource is RTF_COLDSTART. Emu68's finds its blob at the end of its own
  ROM image and also adds `/memory` ranges as system RAM. **Ours gets the
  blob from the card (§3), and adds only RAM that the tree marks** as
  announced by no board (§4a). Chip RAM and a fast RAM board exec has
  already; adding those would count them twice.

### 2a. The public structures (also ABI)

The handles are opaque to callers of the eleven functions, but **the
structures behind them are not private in practice.** Emu68's own
`ListDeviceTree` uses no function at all. It reads the root from the
resource base and walks the nodes and properties through their fields.
Found 2026-12-15, when an earlier version of ours, with its own layout,
would have handed it the blob pointer as the root. These are the
layouts a client may rely on, as offsets from the base or the handle.
All fields are 32-bit pointers or ULONGs:

| Structure | Offset | Field |
|---|---|---|
| resource base | 0 | `struct Library` (34 bytes) |
| | 34 | exec base |
| | 38 | the root node |
| | 42 | the constant string `"(null)"` that the name calls return |
| | 46 | the blob's structure block (in Emu68's, a cursor left wherever the parse stopped; not something to read) |
| | 50 | the blob's strings block |
| node | 0 | next sibling (NULL at the end) |
| | 4 | parent (NULL for the root) |
| | 8 | name, including any `@unit` (the root's is `""`) |
| | 12 | first child (NULL if none) |
| | 16 | first property (NULL if none) |
| property | 0 | next property (NULL at the end) |
| | 4 | name (pointing into the strings block) |
| | 8 | value length in bytes |
| | 12 | value (NULL when the length is 0) |

Ours keeps its private fields *after* these (node: build-time append
points; base: the owned blob and arena), so the shared prefix is exact.
Values are big-endian cells exactly as in the blob. Revision 1 of ours
(2026-12-15) is the first to honour this layout.

## 3. Delivery: the `dtboard` card

Since 2026-12-26 at `0x10000` of the system board (`docs/system-board.md`); offsets below count from there. Before, a
Zorro III board of its own (manufacturer `0x07DB`, product 8),
the same shape as `pcibridge`'s ROM-carrying personality and for the same
reason: the guest code travels with the device, nothing is installed on a
disk, and the board ROM is the one place a ROM-resident resource can come from
without touching Kickstart.

* 64 KiB window. `0x0000..0x00FF` registers (read-only except `LATCH`),
  `0x1000` the DiagArea + resource ROM (the `pcie.rom` loader pattern, §10 of
  `pcie-library.md`), `0x8000..0xFFFF` the **blob window** (up to 32 KiB).
* Registers (one hot byte per 4-byte slot, u32 as four big-endian lanes —
  the project's idiom): `MAGIC` ("DTRE"), `VERSION`, `FDT_LEN`, `FDT_OFFSET`
  (always `0x8000`, so a future host may move it), `LATCH` (write).
* **Why a LATCH doorbell:** the tree must describe the *final* memory map, and
  the guest only knows it is final once expansion has finished. The resource
  rings `LATCH` from its init (which runs after every board is configured),
  the bus generates the FDT **from the live map** into the card's buffer, and
  the resource then reads `FDT_LEN` and copies the blob out. Nothing in the
  tree is a constant: addresses come from `MachineBus`/`GuestMemory`/the
  AUTOCONFIG chain, never from a literal (device-ledger rule 2).
* The resource copies the blob into its own `AllocMem` memory and parses it
  there: it never depends on the card's window staying put, and the parse is
  over memory it owns.

* **Length vs `totalsize`:** `FDT_LEN` is the byte count the card serves; the
  tree's own `totalsize` may be smaller (bytes after it are ignored) but
  never larger. A host-supplied tree of odd length is served as given; the
  guest copies whole longwords and the pad reads as zero.

## 4. What the tree says

Generated, never hand-written addresses. A conservative, honest subset:

```
/                      #address-cells=1 #size-cells=1
                       compatible="m68k-machine,amiga" model="m68k-machine"
  cpus/cpu@0           device_type="cpu" compatible="motorola,mc680<NN>"
  memory@<chip base>   device_type="memory" reg=<base size>      (chip RAM)
  memory@<fast base>   device_type="memory" reg=<base size>      (when attached; order: §4a)
                       m68k,add-memory                           (no board announces it)
  chosen               (empty; reserved for later)
  emu68                guest-ranges=<1>: the addresses here are the 68k's (docs/timer.md)
                       version=<26 0 0>: only with a PowerPC (docs/powerpc-library-notes.md)
  ppc-shared@ffef0000  the same; compatible="m68k-machine,ppc-shared" reg=<base 0x10000>
                       m68k,announce                             (no board announces it: §4b)
  timer@<base>         compatible="m68k-machine,timer","intel,ce4100-hpet"   (docs/timer.md)
                       reg=<base 0x400>
  pci                  only when a pcibridge is attached:
                       compatible="m68k-machine,pcibridge" device_type="pci"
                       #address-cells=3 #size-cells=2
                       ranges=<…> dma-ranges=<…>   (m68k,bars-preassigned flag)
  keyboard@<port 60>   only with the PC's PS/2 controller (docs/ps2.md):
                       compatible="acpi,device" acpi,hid="PNP0303" m68k,int2
                       reg=<port 60, 1, port 64, 1>
  mouse                the same controller's: acpi,hid="PNP0F13" m68k,int2
```

The last two are named as Emu68 for PCs names what ACPI describes, so that one driver finds them on
both. There `interrupts-extended` says which interrupt it is. Here `m68k,int2` says that it is the
Amiga's `INT2`, shared, for `AddIntServer()`.

The node deliberately claims **no** ECAM `reg`, `bus-range` or
`pci-host-ecam-generic` compatible: the guest reaches PCI config space
through the bridge's registers, never through memory-mapped ECAM, so a
generic-ECAM driver pointed at this node would be misled. (Running Emu68's
real `pcie.library` would need an ECAM window the guest can actually touch
plus an interrupt controller library — the out-of-scope item of §1.)

`ranges`/`dma-ranges` use the Linux/OpenFirmware PCI encodings
(child address 3 cells, parent address 1 cell, size 2 cells). They come from
what the bridge actually published (`host_layout()`, the DMA map), so the tree
and the `pcibridge` registers cannot disagree — and the test asserts they
don't.

### 4a. Fast RAM without a board, and which memory comes first

Since 2026-12-25 (revision 2 of the resource). Fast RAM can be at an address of the host's
choice, with no AUTOCONFIG board (`MachineBus::with_fast_ram_at`; `docs/pcie-library.md` §15 has
the reason). Its node has the empty property `m68k,add-memory`. For each such node the resource
calls `AddMemList` with `MEMF_FAST | MEMF_PUBLIC`, after it has registered itself, if the
range is

* one `reg` of 8 bytes, whole 4 KB pages, from 16 MB on and ending at or below 2 GB,
* not memory that exec has, and
* really RAM: the first and the last longword keep what is written.

Anything else is refused with a line on the serial port, and the resource stays. A guest without
the `dtboard` never learns of such RAM.

**AROS** (since 2026-12-26) runs with the 68040's MMU on, over the memory it knew at the start, and any other address is a bus
error: the resource's first look at such RAM ended in an alert. So before that look it asks AROS to map the range. The facts, from AROS's
`kernel.conf` and `aros/kernel.h`:

* `kernel.resource` exists on AROS only. Kickstart has none, and nothing is called there.
* `int KrnMapGlobal(virt A0, phys A1, length D0, flags D1)` is its vector 16, at -96, with the base in A6. 0 is a failure.
* Flags: readable `0x100`, writable `0x200`, executable `0x400`; `0x001` would keep caches off.

**The first memory node is chip RAM, unless a PCI device reaches fast RAM at the guest's own
address for it; then it is fast RAM.** Drivers of the Emu68 family open the bare `/memory`, which
finds the first, and take it for memory they can hand to a device without translation.

The card stands before `pcibridge` in the AUTOCONFIG chain. Kickstart starts board ROMs in the order
of the boards, whatever priority they have, and drivers that the bridge's ROM starts
look for the resource and for memory.

### 4b. What is no memory for exec, and that the MMU has to map

Since 2026-12-29 (revision 4). `68040.library` maps exec's memory and what is in `expansion.library`'s list, and all other addresses to one
page of RAM. So for each node of the root with the empty property `m68k,announce` the resource adds a `ConfigDev`: manufacturer `$07DB`,
product `12`, which no board has. It comes from a board's ROM, so that is before `SetPatch`. The node has one `reg` of 8 bytes, whole 4 KB
pages from 2 GB up; for anything else there is a line on the serial port, and no `ConfigDev`. `pcie.library` does the same for
its own ranges (`pcie-library.md` §14.9).

## 5. Hostile input

The guest parser takes a blob from a device register window, so it is
**bounds-checked everywhere**: header magic/version, `totalsize` ≤ the length
the card reported ≤ the window, every offset and length checked with checked
arithmetic against the blob, every string required to terminate inside the
strings block, a recursion depth cap (nodes nest ≤ 16), a node/property count
cap, `FDT_END` required. Anything wrong: the resource **does not register**
(fails closed, serial line explaining which check failed) rather than serving
a partial tree. The host-side writer is the only producer we ship, but the
parser is tested against truncated, cyclic-offset, oversized-length and
unterminated inputs regardless.

## 6. Provenance

* ABI facts above: derived from `devicetree_lib.sfd` and from reading
  Emu68's implementation on 2026-12-09 for semantics only; recorded here,
  then implemented from this document. No code or header is copied. The
  §2a structure layouts were recorded the same way on 2026-12-15, from
  their public structure definitions and from what `ListDeviceTree` reads.
* FDT format: the public Devicetree Specification (v0.4), clean implementation.
* Their `ListDeviceTree` is *run* as an oracle: their own v1.1 release
  build, fetched and hash-pinned by `scripts/fetch-emu68-listdevicetree.sh`
  (a separate MPL work, git-ignored, never linked). It's the same
  arrangement as `virtionet.device` and `sata.device`, except that nothing
  is compiled here.

## 7. What is proven (2026-12-09, extended 2026-12-15)

* **Host:** `fdt.rs` writer + validating reader (16 tests incl. truncation at
  every length, header lies, oversized lengths, unterminated names, runaway
  nesting, a single-byte-flip sweep that must never panic); `dtboard.rs` (10
  tests incl. latch semantics, fail-closed generation, and a guard that the
  ROM embeds the *committed* resource — negative-controlled: a rebuilt
  resource with a stale ROM fails both it and `build-dt-rom.sh --check`).
* **Real Kickstart 3.2.2:** `kickstart_3_2_2_a1200_dtprobe_proves_devicetree_resource`
  boots three machines (no bridge, bridge on the legacy layout, bridge on the
  host layout) and `DTProbe` reports `ALL PASS`: the resource arrives from the
  board ROM with no files on the image; chip RAM equals exec's `MaxLocMem`,
  fast RAM sits at its ConfigDev base with its `cd_BoardSize`, the CPU matches
  `AttnFlags`, and `/pci` `ranges`/`dma-ranges` equal the bridge's raw
  registers (including the non-identity bus addresses). Negative control: a
  tree 4 KiB too large in the host generator fails exactly the two size
  checks. `…without_a_dtboard_there_is_no_devicetree_resource` is the
  positive control for every "present" claim.
* **Hostile trees:** `…devicetree_resource_fails_closed_on_hostile_trees`
  serves 42 crafted/corrupted trees through `--dtboard-blob` and requires the
  guest's C parser to reach the same accept/refuse verdict as the host's Rust
  reader on every one, with exactly one loader outcome and no registration of
  a refused tree.

* **q35 board, real ECAM (2026-12-10):** `scripts/test-q35-dt.sh` boots
  Kickstart under QEMU/OVMF with the generated tree; `DTProbe` reports
  `ALL PASS`, including `/pci` `ranges`/`dma-ranges` equal to the bridge's raw
  registers (non-identity bus addresses) beside the real ECAM backend.
  `test-q35-sata.sh` still passes with the extra card on the chain.

**Firmware trees are deliberately not passed through.** The firmware's
description (ACPI on q35, the real FDT on `virt`) describes the *host*; the
guest sees the machine the bus builds, whose RAM, bridge window and DMA map
the tree already generates from live state. Re-exporting host nodes would
describe hardware the guest cannot touch. So the bare-metal boards attach the
same generated tree: q35 does so for Kickstart boots and for AROS with drivers (like the bridge it
describes), `board-pc` always; `virt` runs AROS only and has no bridge yet, so it has no consumer.

* **Emu68's own `ListDeviceTree` (2026-12-15):**
  `kickstart_3_2_2_a1200_emu68_listdevicetree_walks_the_served_tree` runs
  their unmodified release build on two machines (no bridge, and a bridge
  on the host layout). Every line it prints is checked, in order, against
  the exact blob the host served (`machine-hosted --dtboard-dump`): key
  path, name, length and value, and it must print every property. It
  calls none of the eleven functions, so this proves the §2a layout from
  an independent implementation. Running it found that revision 0 of ours
  did not honour that layout: with the old ROM it reads the blob pointer
  as the root and prints a 16 MB "property" of ROM code (the negative
  control). DTProbe now checks the same layout by raw offset against the
  calls on every node and property. Swapping two property fields makes it
  report 26 disagreements and fail.
