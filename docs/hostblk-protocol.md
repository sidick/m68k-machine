# `hostblk` register and wire-format contract

**Status:** built, and the machine's default disk: the host side
(`crates/machine-core/src/hostblk.rs`) and the m68k driver in the card's boot ROM
(`m68k/hostblk-rom/`), which mounts an RDB with the file systems in it (§4b), or a CD (§4a), and boots Kickstart 3.2 and
AROS from it. Soaked with devsoak (`docs/hostblk-soak.md`). Sections
carrying "driver feedback" record where this contract turned out to be
wrong or underspecified once real 68k code used it.

**Context:** `docs/adr-0003-native-block-storage-doorbell-not-pio.md`
(the decision this implements); `docs/m68k-machine-proposal.md` §9 (the
doorbell-plus-descriptor pattern this extends); `docs/device-ledger.md`
(where this device sits); `~/src/project-ideas/active/copperhf-device-design-note.md`
§2 (the closest existing sketch of this mechanism — a design note for a
different, also-unbuilt device, not a spec this implements).

---

## 1. Identity

One Zorro III AUTOCONFIG board:

| Field | Value |
|---|---|
| `er_Manufacturer` | `0x07DB` (2011) — the **reserved "hacker" ID** NDK 3.2 `libraries/configregs.h` sets aside for test use. Was `0xFFFF` until the fast RAM work found real Kickstart 3.2.2 *silently rejects* that value for a board it is asked to add to the memory list, with the base-address write never landing and no error anywhere. This card is not a memory board so it never hit that, but carrying an ID the ROM is known to reject is a trap for whoever next sets `ERTF_MEMLIST`. Still a stand-in: a real registered number is needed before this ships on hardware or as a Copperline plugin (ADR 0003 requires MIT licensing for exactly that reuse). |
| `er_Product` | `1` — distinct from `mirage`'s `0`, so the two boards remain distinguishable if both are attached at once. |
| `er_Type` | `ERT_ZORROIII` (extended-table code 0 → 16 MB window; no size bits of its own) |
| `er_Flags` | `ERFF_ZORRO_III \| ERFF_EXTENDED` |
| Window size | 16 MB, of which only the first `0x38` bytes carry registers; the rest is unimplemented board space (reads `0`, writes discarded). |

## 2. The core design choice: a descriptor pointer, not a raw `IORequest` pointer

The doorbell carries the address of a small, fixed 20-byte **descriptor**
that the driver's `BeginIO` builds from the real `IORequest`, not the
`IORequest` address itself.

**What this costs:** one extra translation step per request — the
driver copies `io_Command`/`io_Offset`/`io_Length`/`io_Data` into the
descriptor's layout. A handful of 68k instructions, immaterial next to
a host file I/O round trip.

**What it buys:**

- A clean 64-bit offset field with no `io_Actual`-doubles-as-high-32-bits
  contortion (the shape `copperhf`'s sketch resorts to for TD64/NSD).
  PFS3-DS and SFS address beyond 4 GB through TD64/NSD/direct-SCSI, so
  this is not optional (ADR 0003, `copperhf` §3).
- A host-side parser that never depends on which `exec.library`/
  `dos.library` version is running, or on `IORequest` struct-layout
  history.
- A protocol `machine-core` could unit-test completely before a single
  line of 68k driver code exists — exactly this increment's situation.

The descriptor is **read-only from the host's perspective**: results
never get written back into it. See §5.

## 3. The descriptor

20 bytes, big-endian, no assumed padding (the host reads it byte by
byte, never transmutes):

| Offset | Size | Field | Notes |
|---|---|---|---|
| `0x00` | 1 | `command` | `READ` = 1, `WRITE` = 2, `FLUSH` = 3 |
| `0x01` | 1 | `unit` | 0-7 |
| `0x02` | 2 | reserved | must be zero; ignored by this implementation |
| `0x04` | 4 | `length` | bytes; nonzero multiple of 512; ignored for `FLUSH` |
| `0x08` | 8 | `offset` | byte offset into the unit; multiple of 512; ignored for `FLUSH` |
| `0x10` | 4 | `buffer` | guest RAM address of the transfer buffer; ignored for `FLUSH` |

The driver allocates this in guest RAM, chip or fast (§12), fills it in, and writes its address to `DOORBELL`.

## 4. Register map

Every single-byte register lives in the low-order byte of its
4-byte-aligned slot (the other three lanes are reserved), the same
"one hot byte per slot" convention `mirage.rs` uses. Anything not
listed below reads `0` and discards writes.

| Offset | Register | Width | Access | Notes |
|---|---|---|---|---|
| `0x00` | `UNIT_SELECT` | byte | W | selects the unit the discovery registers below describe; does not affect an in-flight transfer, which carries its own unit in the descriptor |
| `0x04` | `UNIT_PRESENT` | byte | R | `1` if the selected unit is attached |
| `0x08` | `UNIT_WRITE_PROTECT` | byte | R | `1` if write-protected; `0` for an absent unit |
| `0x0C` | `UNIT_CHANGE_COUNT` | u32 | R | media-change counter; `0` for an absent unit |
| `0x10` | `UNIT_SECTORS_HI` | u32 | R | high 32 bits of `sector_count()` |
| `0x14` | `UNIT_SECTORS_LO` | u32 | R | low 32 bits of `sector_count()` |
| `0x18` | `DOORBELL` | u32 | W | address of a descriptor (§3); submits on the write that completes the low-order byte |
| `0x1C` | `SUBMIT_OVERFLOW` | u32 | R | free-running count of doorbell writes dropped because the submission ring was full |
| `0x20` | `COMPLETION_PTR` | u32 | R | head-of-queue descriptor address, or `0` if empty |
| `0x24` | `COMPLETION_ERROR` | byte | R | head entry's error code (§6) |
| `0x28` | `COMPLETION_ACTUAL` | u32 | R | head entry's residue (bytes actually transferred) |
| `0x2C` | `COMPLETION_ADVANCE` | byte | W | any write pops the head entry, revealing the next one |
| `0x30` | `COMPLETION_COUNT` | u32 | R | entries currently queued (convenience; polling `COMPLETION_PTR != 0` is sufficient) |
| `0x34` | `INT_ENABLE` | byte | RW | `1` raises INT2 while the completion queue is non-empty; `0` (reset value) masks it |
| `0x38` | `SUBMIT_CAPACITY` | u32 | R | depth of the submission ring, in descriptors — **read this, do not hardcode it** (§5) |
| `0x3C` | `VERSION` | u32 | R | protocol version; `1` for this document. A driver should refuse a version it does not know |
| `0x40` | `UNIT_BLOCK_BYTES` | u32 | R | block size to tell the OS: `512`, or `2048` for a CD (§4a). `0` for an absent unit, and from a host older than 2026-12-26: take it for 512. `UNIT_SECTORS_*` and §3 are in 512 bytes for a CD too |

Discovery registers (`UNIT_SELECT` through `UNIT_SECTORS_LO`) are
synchronous, `UNIT_BLOCK_BYTES` too — no doorbell round trip, since they only read host-side
struct fields. A boot ROM's RDB mounter can walk all 8 units this way
before issuing a single `READ`.

## 4a. CDs

A unit can be the image of a CD (`MachineBus::with_hostblk_cd`, `--iso FILE`): write-protected, with
`UNIT_BLOCK_BYTES` 2048. `TD_GETGEOMETRY` then reports blocks of that size and a CD-ROM. The ISO is served as it is.

A CD has no RDB. The boot ROM makes one volume of it, `CD0:` (then `CD1:`), with DOS type `CD01` and boot priority
2: before a hard disk's usual 0, as somebody who puts an installation CD in wants it, and after a floppy's 5.
Only one whose System ID (ISO 9660, block 16, byte 8) is `CDTV` or `AMIGA BOOT` is bootable, the rule that the boot ROMs of `lide.device` and
the A4091 have. The ISOs of 3.2 and 3.3 have `CDTV`. Any other is just mounted: DOS does not go on to the hard disk when what was
booted has no system.

**One `UNIT_SELECT` for all tasks:** a driver has to write it and read the register after it under `Disable()`.

**The file system** is not in an A1200's Kickstart. The boot ROM looks for one in `FileSystem.resource`, and applies what
its `fse_PatchFlags` ask for. `DRIVERS.ROM` starts with one, [ODFileSystem](https://github.com/reinauer/ODFileSystem)
(BSD-2-Clause), as released. It takes 2048-byte blocks only from a device that says it has them, hence the register.

- **Order matters.** Kickstart starts its own modules by priority, `FileSystem.resource` well before any disk driver. Boards' ROMs
  come later, at `romboot` (-40), one board after the other, and `rt_Pri` counts for nothing (traced, 3.2). So with a CD
  the bridge's board, which starts `DRIVERS.ROM`, has to be on the chain before this one. `--iso` and both PC boards see to that.
- **Without a file system there is no `CD0:`**, and the boot ROM says so on the serial port. DOS would take its own for the node, which crashed when tried.

**Evidence:** `kickstart_3_2_2_a1200_boots_from_an_iso`, also with a CD that is not bootable: from the CD with a hard disk there, and a file of 880 KB copied to it is
the same. By hand: the ISOs of AmigaOS 3.2 and 3.3, each with the A1200 Kickstart on it, come to "Welcome to the
Amiga Preinstallation Environment". Not tried: installing from it to the end.

**On the PC boards** (`board-qemu-q35` in interactive mode, `board-pc`; with a Kickstart, which can be the CD's own: `docs/usb-image.md`) the CD is `AMIGA.ISO` beside `M68K.CFG`,
or what `iso = NAME` there says; `iso = no` leaves it alone, as after the installation. All of it is read into memory before the guest
starts (`block::MemoryCd`), as the stick may be the guest's then: some 78 MB for those of AmigaOS, from anywhere in RAM. It is unit 1,
also with `disk = guest`, where it is the card's only one. The image only has to be marked as ISO 9660: which release it is, or a
checksum, is never looked at. One that is shorter than its volume is reported (a copy that did not fit). The stick images have a first
partition of 256 MB, so that one can be added. `scripts/test-iso.sh` boots from one and copies a file to a hard disk: 3.2 from BIOS on `board-pc` and on the
UEFI board (x86-64 and ARM), 3.3 (before its release) from UEFI on `board-pc`, all in QEMU.

## 4b. File systems from the RDB

A disk can bring file systems in its RDB, such as PFS3 or SFS, for partitions of a type that Kickstart does not know. Before it
makes the nodes for a disk's partitions, the boot ROM goes through that list (`FSHD` blocks), loads each (an executable in `LSEG`
blocks) and enters it in `FileSystem.resource`, as the drivers of other controllers do. Then each partition gets what the newest entry for
its type says (`fse_PatchFlags`).

- **Only what is newer than what is there.** Kickstart enters its own FFS versions for `DOS\1` and up (seen in 3.1, 3.2 and OpenKick
  1.0.2), so an old FFS in an RDB changes nothing, and a newer one replaces them, as on an Amiga.
- **DOS is not there yet,** so its `LoadSeg()` is not either: the ROM has a loader of its own. It knows all that a compiler's
  output has (code, data, BSS, `RELOC32`, `RELOC32SHORT` by both its numbers, symbols, debug), but no overlays.
- **A damaged disk must not stop the start.** Blocks need the right kind and sum, chains that go in a circle end, and every size, hunk number and
  offset is checked. What cannot be loaded is left out, and the ROM says so on the serial port. So it does for a partition whose type has no file
  system at all, which then is there as "Not a DOS disk". Damage that leaves a good sum and a valid file is not noticed.

**Evidence:** `scripts/test-hostblk-filesystems.sh`, in the hosted runner: what is in memory is the same as what a second loader, in Python, makes of the same
file, for PFS3 and for an executable with every kind of hunk; files on a PFS3 partition come back the same; Kickstart 3.2 starts from PFS3;
and 40 damaged disks start from their FFS partition. `BOARD=q35` starts from PFS3 on the UEFI board in QEMU, x86-64 and ARM. By hand: 3.1 and OpenKick 1.0.2 start
from PFS3 too, and pfs3aio 26.0 works like 3.1 (19.2). With `SFS=DIR` the script does the same with SFS 1.279, which passes as well, on both boards.

## 5. Result delivery: the completion queue is the only source of truth

Unlike `copperhf`'s sketch (`io_Actual`/`io_Error` written back into the
guest's own `IORequest`), results here **never touch guest memory**.
They ride the completion queue as a `(pointer, error, actual)` triple
the driver reads through registers.

Why: writing into the guest's descriptor would mean writing to an
address this module has not necessarily validated — a bad descriptor
pointer must never become a write target — and would give the driver
two disagreeing sources of truth (registers and guest memory) for the
same result. One source is simpler to reason about and to test.

Driver-side interrupt server shape:

```
while (COMPLETION_PTR != 0) {
    struct IORequest *req = (struct IORequest *)COMPLETION_PTR;
    req->io_Error  = COMPLETION_ERROR;
    req->io_Actual = COMPLETION_ACTUAL;
    write(COMPLETION_ADVANCE, 0);   // pop, reveal next
    ReplyMsg(&req->io_Message);
}
```

`0` is never a legitimate descriptor address in practice (`AllocMem`
never returns it), so it doubles as this device's own "queue empty"
sentinel — `COMPLETION_COUNT` exists only for convenience/diagnostics.

**Driver feedback (m68k/hostblk-rom/hostblk-diagrom.s, first real driver
against this contract):** the pseudocode above casting `COMPLETION_PTR`
straight to `struct IORequest *` is misleading as written — it is the
*descriptor's* address (§3), and a real driver's descriptor is a
20-byte value type with no room for a back-pointer to the `IORequest`
that produced it. A real driver needs its own indirection: this one
keeps the descriptor pool as fixed-size "slots" (descriptor + an extra
4-byte owner field), submits `&slot.descriptor` as the doorbell value,
and on completion recovers the real `IORequest` from
`slot.owner` — i.e. `COMPLETION_PTR` identifies *which slot* completed,
not the request directly. Worth showing that shape (or at least naming
the assumption) here rather than the direct-cast pseudocode, which only
works if a driver's descriptor and its `IORequest` happen to be the same
allocation.

## 6. Error codes and residue

`COMPLETION_ERROR`, one byte:

| Value | Name | Meaning |
|---|---|---|
| 0 | `OK` | success |
| 1 | `BAD_UNIT` | unit out of range or not attached |
| 2 | `WRITE_PROTECTED` | `WRITE` against a write-protected unit |
| 3 | `INVALID_COMMAND` | not `READ`/`WRITE`/`FLUSH` |
| 4 | `INVALID_LENGTH` | zero, or not a multiple of 512 |
| 5 | `MISALIGNED` | `offset` not a multiple of 512 |
| 6 | `OUT_OF_RANGE` | transfer would run past the unit's `sector_count()` |
| 7 | `BAD_ADDRESS` | the descriptor pointer, or the buffer it names, does not lie entirely inside guest RAM, or the descriptor pointer is misaligned |
| 8 | `IO_ERROR` | the backing store failed partway through |

`COMPLETION_ACTUAL` is the residue: whole sectors that landed before
any failure (`0` for every rejection above `OK` except `IO_ERROR`,
which reports real partial progress). A driver can set `io_Actual`
honestly rather than guessing — the gap the MIRAGE design review found
missing from that card's spec.

Every rejection above still produces a completion on a later tick,
carrying an error code — never a hang, never a panic, and the
descriptor pointer, buffer address, and unit number are all treated as
hostile guest input (bounds/alignment checked with `checked_add` before
any device I/O or memory access).

## 7. Deferred completion: the doorbell write does no I/O

Accepting a doorbell write must not complete the request in the same
bus access, per ADR 0003: a slow host disk must not stall the machine,
and a future browser-hosted (OPFS) backend cannot satisfy a read
synchronously at all. `DOORBELL`'s write handler only pushes a raw
pointer onto an in-host submission ring — it does not even read the
descriptor yet. All real work (reading the descriptor, validating it,
moving data, calling the `BlockDevice`) happens in `Hostblk::tick`,
which `MachineBus::tick` calls once per raster line crossed (the same
grain as MIRAGE's engine; ~100 instructions at this machine's
timebase), and which executes **at most one** submission per call.
With `N` requests queued, the `N`th completes on the `N`th line at the
earliest.

**Driver feedback: a request must be marked in flight before the
doorbell.** exec's `WaitIO`/`CheckIO`/`DoIO` treat `ln_Type ==
NT_REPLYMSG` as "finished", and `ReplyMsg` leaves that value on the
node afterwards. A driver's `BeginIO` must therefore set `ln_Type =
NT_MESSAGE` on every request it will complete asynchronously, before
it writes `DOORBELL`. Kickstart's ROM FFS reuses one IORequest for
every `DoIO`, so without that assignment each resubmission already
looks complete. The first `hostblk.device` omitted it. That went
unnoticed while `MachineBus::tick` ran this engine after every
instruction, because the completion interrupt always arrived before
`DoIO` looked. At one line of latency the boot wedged after four FFS
reads (`m68k/hostblk-rom/hostblk-diagrom.s`, `dev_beginio`, has the
trace).

INT2 is checked on both the read and the write path in `lib.rs`'s
routing (mirroring `gayle.rs`'s hard-won lesson: a device whose state
can change without a preceding write must still be checked on reads, or
an interrupt can be silently missed and a multi-request pipeline stalls
until an unrelated interrupt rescues it).

## 8. Queue depths and overflow

Two independent fixed-size rings (no allocator in `machine-core`):

- **Submission ring**, depth reported by `SUBMIT_CAPACITY` (8 in this
  implementation). A doorbell write when full is **dropped**: not
  queued, never executed, no completion produced for it. The driver
  observes this via `SUBMIT_OVERFLOW` incrementing with no matching
  completion, and must not exceed the depth — the same discipline a
  real hardware submission ring demands (the same shape virtio's
  ring-full behaviour takes). Recovery: the driver still holds the
  `IORequest` it never handed off, and can retry the doorbell write once
  earlier requests free a slot.

  **Read `SUBMIT_CAPACITY`; do not hardcode 8.** Because an overrun is
  dropped silently rather than rejected, tracking outstanding requests
  against this depth is the *only* thing standing between a driver and
  lost I/O — which makes the number load-bearing, not informational. A
  bare-metal board with memory to spare may offer a deeper ring, and a
  driver that baked in today's value would under-use it; against a
  shallower one it would lose requests. A unit test asserts the
  advertised depth is exactly where the ring really starts dropping,
  checking the two against each other rather than both against the same
  constant.

- **Completion ring**, 8 entries (`COMPLETION_QUEUE_CAPACITY`).
  **Nothing is ever dropped here.** `tick()` checks the completion
  queue has room *before* popping the next submission; if it doesn't,
  nothing advances that tick. A stalled driver (one that stops draining
  completions) stalls the whole engine after 8 unread completions,
  rather than silently losing one. This is deliberate: a hung pipeline
  is a bug that shows up (no forward progress, easy to reproduce); a
  leaked completion is a bug that doesn't (a task blocked forever on a
  `ReplyMsg` that never comes).

A driver should size its own bookkeeping (how many `IORequest`s it
allows outstanding at once) to stay within `SUBMIT_QUEUE_CAPACITY`,
and drain completions promptly rather than relying on the backpressure
above as a scheduling strategy.

## 9. The transfer engine: whole descriptor per tick

`mirage.rs` advances one sector per tick because its `DATA` register is
a real per-byte FIFO the driver drains by hand. There is no such
register here — the guest never touches a data port at all, which is
the entire point of this card — so `Hostblk::tick` performs one whole
descriptor's transfer, however many sectors long, in a single call.
The guest cannot observe how many ticks a transfer took, only that it
was never zero, so nothing is gained by spreading it across more.

**Not literally zero-copy at the byte level.** `BlockDevice::read_sector`/
`write_sector` take a `&mut [u8; 512]`/`&[u8; 512]` — a fixed-size
array, not an arbitrary slice — because `hostblk` reuses that trait
unchanged (so `machine-hosted`'s `FileBlockDevice` needs no
modification). A guest RAM slice at an arbitrary byte offset cannot be
reborrowed as a fixed-size array in safe Rust, so each sector passes
through one 512-byte stack buffer between the `BlockDevice` call and
guest RAM. This is "direct to guest memory" in the sense ADR 0003
cares about — no CPU-visible register, no per-byte guest bus access,
the guest's own code never moves a byte of payload — not in the sense
of a single memcpy with no intermediate buffer anywhere in the host's
call stack.

**A store can take the whole transfer in one call** (since 2026-12-25):
`BlockDevice::read_sectors`/`write_sectors` get the guest's buffer itself.
They may decline, as the default does, and then the sectors go one by one.
So they do when a transfer fails, which is how `COMPLETION_ACTUAL` still
counts the sectors before the bad one. **What lies past `COMPLETION_ACTUAL` after an `IO_ERROR`
is undefined**, as with any controller that does DMA: a read may have changed the rest of the
buffer, and a write some of the later sectors.

### 9a. Speed on the UEFI board

The UEFI board's store does take it whole. A call of firmware's costs about the
same for one block as for hundreds, and the machine stands still for as long. One
call for each sector took so long that the pacer gave up time, and the
Amiga's clock lost 10 to 20 % during disk work. It still goes sector by sector
if the buffer is not aligned as the media asks, or the transfer is not made of whole
native blocks.

`scripts/bench-q35-disk.sh`, DiskSpeed through FFS, on an Apple silicon Mac in QEMU with HVF
(ARM), medians of three runs, set right for lost time. `sata.device` is the guest's own driver
(`boot-modules.md`); on ARM firmware has the disk on NVMe and the guest on SATA:

| | sector by sector | whole transfers | `sata.device` |
|---|---|---|---|
| Files created | 1890/s | 2110/s | 700/s |
| Read, 512 bytes | 3.2 MB/s | 6.4 MB/s | 1.1 MB/s |
| Read, 4 KB | 13.5 MB/s | 46 MB/s | 8.9 MB/s |
| Read, 32 KB | 21 MB/s | 195 MB/s | 39 MB/s |
| Write, 32 KB | 21 MB/s | 189 MB/s | 41 MB/s |
| Read, 256 KB | 22 MB/s | over 380 MB/s | 114 MB/s |

DiskSpeed counts bytes in 32 bits, which wrap at about 537 MB/s, so the last row's middle figure is
not exact. Runs on a busier computer read 32 KB blocks at 110 to 120 MB/s. With the PC emulated as well (x86, one run), 32 KB reads went at 18 MB/s and 256 KB
ones at 56, against about 4 and 8 for `sata.device`; small transfers still lose some time there.
None of this is a real PC.

## 10. Write completion is not durability

`FLUSH` is a real doorbell-to-completion round trip, but `BlockDevice`
has no flush method to call underneath it (same gap `mirage.rs`
documents), so there is nothing yet to actually order or durably
commit. A host-side write cache would need a real flush added to the
trait; not built speculatively here.

## 11. Removable media

Attach/detach and hot media-change are host-side operations in this
increment, not guest-visible commands. `Hostblk::notify_media_change`
is the hook a board layer calls in place of a guest-triggered eject; it
bumps the unit's change counter, which `UNIT_CHANGE_COUNT` exposes for
`TD_CHANGENUM`-style polling. There is no `TD_ADDCHANGEINT` mechanism
yet — that is driver/interrupt-server work for when the driver exists.

## 12. What it does not include

- No `TD_ADDCHANGEINT`/change-interrupt delivery to the guest — the
  change counter exists, nothing wakes a waiting task on it yet.
- No write caching, hence no real flush underneath `FLUSH` (§10).

Descriptor and buffer addresses are **no longer restricted to chip
RAM**: the card asks `MachineBus` through `GuestMemory::read_ram`, and `ram_slice`/
`ram_slice_mut` for a transfer's data, which resolves chip RAM and any attached fast RAM
without either range being hardcoded here. A driver may allocate its
buffers `MEMF_FAST`. A span straddling two regions is refused rather
than silently stitched together.

**Driver feedback:** "may allocate `MEMF_FAST`" reads as an invitation
to *prefer* it, and the first driver did exactly that for its
descriptor/slot pool — which made `AllocMem` return `NULL` and the
whole device silently fail to construct on any machine with no fast RAM
attached at all (this project's own default test configuration has
none). This is exactly the "silent failure is the norm" trap ADR 0003's
device-ledger context already flags elsewhere (`0xFFFF` manufacturer,
`$DE1000` open-bus, `DAC_NEVER`) — worth calling out explicitly here
too: a driver's own allocations should default to `MEMF_PUBLIC`
(satisfied by whatever memory actually exists) and treat `MEMF_FAST`
as an optimization to request only when the caller's own buffer
(`IORequest`'s `io_Data`) already happens to be fast RAM, not as the
pool's own default.

## 13. Acceptance testing the driver

When the driver exists it is tested with **devsoak** (`~/src/devsoak`),
a destructive correctness and soak tester for trackdisk-style AmigaOS
block devices. It runs against known-good drivers — `scsi.device`,
`trackdisk.device`, `lide.device`, `uaehf.device` — so our results are
comparable rather than self-referential, the same discipline the
Copperline blitter differential uses.

Two things it exercises bear directly on the design above.

**Concurrency against the submission ring.** devsoak drives overlapping
reads, writes and housekeeping from several tasks with multiple requests
in flight, for hours. That is precisely what overruns §5's submission
ring, whose depth is `SUBMIT_CAPACITY` and whose overflow behaviour is
to *drop* the doorbell write with no completion ever produced.

This gives a sharp pass criterion. devsoak's quirks database has a
`maxinflight N` action for drivers that cannot cope with unbounded
concurrency. **Our driver should not need one.** If it does, that is not
a devsoak quirk to record — it means the driver is failing to
self-limit against `SUBMIT_CAPACITY`, and the bug is ours.

**The 64-bit dialects.** devsoak follows devtest's convention of the
offset high word in `io_Actual` for TD64/NSD, and tests stale change
counts and unsupported commands. The descriptor deliberately avoids
that overloading on the wire (§2), but the driver still has to *accept*
it from an `IORequest` and translate — so the convention has to be
handled at the boundary rather than designed away.

**Getting it.** A built binary is on Aminet at
`dev/misc/devsoak`, so running it needs no 68k toolchain — only building
it from source does, and that wants bebbo's amiga-gcc, which this
project already uses for the boot ROM. It is BSD 2-Clause, so unlike the
Kickstart ROM and the Workbench image it can simply be installed into
the test HDF (`tools/amibake/m68k-machine.toml`) rather than kept in
`nondistribution/`.

That makes the acceptance run self-contained: boot this machine with
`--hostblk` attached and run devsoak against the driver in-guest, with
no host-side orchestration and nothing to fetch at test time.

## Code in DMA buffers

A device write does not discard code the CPU has already translated or
cached. If a buffer may hold code, whoever makes it executable must flush
the instruction cache after the transfer and before running it
(`CacheClearE()`, `CacheClearU()` or `CachePostDMA()`), as on a real 68040.
The driver does not flush. Today that is left to the loader: dos.library's
`LoadSeg()` flushes after relocating.
(`cpu-core-proposal.md` §4.7.)
