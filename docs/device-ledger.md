# Device ledger — what is permanent and what is scaffolding

**Status:** living document. Every device this machine presents to the
guest has a row here, and any new one must gain a row in the same change
that introduces it.

**Context:** proposal §5, §8, §10.3; `adr-0001-bare-metal-vs-linux-host.md`;
`adr-0002-rtg-on-generic-display-hardware.md`.

---

## Why this file exists

This project keeps meeting the same fork: a device can be *emulated*,
so unmodified AmigaOS drives it with no software of ours, or it can be
*native*, so the guest talks to something designed for this machine and
we supply the driver. Emulation always wins on immediate progress. It is
how a real Workbench desktop appeared on RTG without a line of 68k code
of our own.

Taken one at a time, each of those choices was right. Taken together
they drift toward writing an Amiga emulator, which is not what this
project is for. When this was written (September 2026), `machine-core` was around 13,450 lines, of which roughly
10,400 were device emulation — about 7,700 emulating Amiga silicon and
about 2,700 emulating a 1990s PC graphics chip.

The problem was never that we built them. It is that nothing recorded
which ones were meant to be temporary. Gayle IDE was introduced as a
bring-up device with MIRAGE intended to replace it; that intent lived in
a commit message and in one conversation. Nothing in the repository said
Gayle was provisional, what would retire it, or who decides. This file
is that record, so "we will move off it later" is reviewable rather than
remembered.

## What "chipset-less" actually claims

Worth stating plainly, because the name promises more than is
achievable and the gap is where confusion breeds.

Kickstart 3.2 is unmodified ROM. From reset it pokes CIA registers and
the custom register file long before it reaches DOS, and it will not
boot without them. Those are a **floor**, not drift, and no amount of
native hardware retires them while the goal is running stock Kickstart.

What "chipset-less" claims is that the **display, storage and I/O paths**
need not run through Agnus, Denise and Paula: the display comes from an
RTG board, storage from a native block device, and I/O from real modern
hardware. The chipset survives as a compatibility surface for software
that insists on it, not as the machine's own way of working.

Measured against that, a full planar renderer with copper walking,
sprites and bitplane DMA, plus a blitter verified to 1,245 cases, is
further than the claim requires. It was authorised deliberately — §8.1
was expanded to cover everything needed to run — and it worked. It is
also the clearest example of why this ledger needs to exist.

## What the DraCo actually did, and why we differ

Proposal §3 cites the DraCo as this machine's precedent, so it is worth
recording what it really provided — because its answers differ from ours
in two places, and one of them corrects a claim above.

Its boot ROM replaced or added, per the module list in EAB thread
116582: `draco.resource` (memory), `dracommu.library` (MMU),
`dracospecial` (the alert/guru handler), `dracosyscheck`,
`retina.library` and `dracographics.library` (a patch over
`graphics.library` to draw through Retina), `dracobootmenu`,
`dracobootpic.resource`, `dracoscsi.device`, `dracobattclock.resource`
and `battclock.resource`, `dracokeyboard.resource` (an AT PC keyboard),
`dracomouse.resource` (a serial two-button mouse), `dracofdc.resource`
and `dracodisk.device` (floppy through a SuperIO chip), `dracofinal`,
and — the interesting pair — **its own `cia.resource` and
`timer.device`**, documented there as "DraCos do not require cia chips
to work. They are optional".

**That corrects the floor claimed above.** The CIAs are not a floor
because AmigaOS needs them; they are a floor because *we* insist on
running an unmodified Kickstart. DraCo's boot ROM copies the ROM into
RAM and patches it — `Enable()`/`Disable()` are patched to drive its own
interrupt controller rather than Paula's `INTENA` — and having done
that, it can supply its own `cia.resource` and `timer.device` and have
no CIAs at all. Softkicking is the price. The floor above is real for
this project, but it is a consequence of a choice, not a property of the
operating system, and it should not be quoted as though it were the
latter.

**The second difference is the more instructive.** DraCo did not
emulate the chipset it lacked. Its boot ROM installs an MMU-based trap
on the custom register space and *alerts* rather than servicing it —
`$7f030001` is "access to blitter", `$7f030002` "access to Amiga audio
hardware", `$7f03000x` custom registers generally. Software that reaches
for the chipset gets a guru, by design.

This project does the opposite: it models the blitter to 1,245
differential cases so that software reaching for it simply works. That
is a deliberate difference of goal rather than a mistake in either
direction — DraCo was a video workstation whose software was written for
it, and this machine wants unmodified AmigaOS and its existing software
to run. But it does mean **the DraCo is not the precedent for the
emulation this ledger tracks**; it is the precedent for the *native
devices* it lists, and for the idea that the display, storage and I/O
paths need not run through Agnus, Denise and Paula at all.

Worth noting the same thread shows an unpatched Kickstart spinning on
`$dff006` (`VHPOSR`) waiting for the beam to move — so even the
replace-everything approach cannot escape a free-running beam counter,
which is exactly the "floor" argument above, correctly scoped.

## The rule for new devices

**Native-first.** A new device is emulated only when bootstrapping
genuinely forces it — that is, when unmodified Kickstart touches it
before any driver of ours could be loaded. "It is quicker" and "P96
already has a driver for it" are reasons to reach for emulation, and
they are exactly the reasons that produced the drift above. They are not
sufficient on their own.

Where emulation is chosen anyway, it lands in the table below as
**bring-up**, with a named successor and a retirement criterion, in the
same change that introduces it.

## The rule for drivers shared with x86sume

*Set by the project owner, 2026-12-10.* x86sume (Emu68's x86 port,
`~/src/external/emu68_86`) runs the same 68k OS over real PC hardware,
reached only through 68k drivers on `pcie.library` and
`devicetree.resource`. Both libraries are ABIs we implement too, and
Emu68's `virtionet.device` and `sata.device` already run here unmodified
(`docs/pcie-library.md` §12a). We differ on purpose: **host-side
(native) code is welcome wherever it makes the machine faster**, so a
native device (`rtgboard`, `hostblk`, `pktport`) stays the preferred
path on this machine. Not every driver has to work on both machines.

But when a 68k driver is written for *real or virtual PC hardware*
(a PCI GPU, NIC, storage or audio controller) rather than for one of our
native devices, write it so that it runs on both systems:
- it talks to the device only through `pcie.library` (and
  `devicetree.resource` for firmware-described hardware);
- it maps BARs through the library rather than casting them to pointers;
- it translates DMA addresses through the library;
- it does no port I/O.

Prefer devices QEMU models, so it can be tested on the UEFI board
(and its x86sume counterpart) without the real card. Their driver sources
are MPL-2.0: interface facts may be recorded, nothing copied (`CLAUDE.md`).

## The rule for addresses

**Do not assume or hardcode memory locations.** AUTOCONFIG exists to
allocate ranges dynamically, and nothing downstream of it should encode
a guess about where a board landed. Fixed addresses are legitimate only
where the real hardware fixes them — Gayle's register window, the custom
chip registers, the ROM overlay — and those are the permanent rows
below, not new work.

The failure mode is subtle enough to be worth naming, because the
project walked into it once. `hostblk` validated guest addresses against
`0..CHIP_RAM_SIZE`, which was true when chip RAM was the only RAM. When
fast RAM arrived, the tempting fix was to add the second range to the
check — which would have hardcoded *two* assumptions instead of one, and
broken again on the third region, or as soon as an AUTOCONFIG-assigned
base moved.

The right shape is to **ask whatever owns the memory map** rather than
compare against constants. `MachineBus` is the only thing that
legitimately knows the layout, so a device that needs to validate a
guest address asks it. If you find yourself writing an address constant
or a range comparison for something AUTOCONFIG placed, that is the
signal to route the question back rather than to widen the constant.

That seam exists: `lib.rs` defines a `GuestMemory` trait
(`ram_slice`/`ram_slice_mut`, validated `[addr, addr+len)` views) and
implements it on `MachineBus`, checking chip RAM's fixed range and fast
RAM's AUTOCONFIG-placed one (`self.autoconfig.placement`, never a
hardcoded base) without either range living anywhere but that one
implementation. `hostblk.rs`'s own `0..CHIP_RAM_SIZE` check has since
been migrated onto it (landed alongside Gayle's retirement): `tick`/
`execute`/`read_descriptor`/`transfer` take `&(mut) dyn GuestMemory`
rather than `ram: &mut [u8]`, and `MachineBus::tick`'s call site uses
the `Option::take` dance (`let Some(mut h) = self.hostblk.take() {
h.tick(self); ... self.hostblk = Some(h); }`) to hand `hostblk` a `&mut
dyn GuestMemory` view of `self` while `self.hostblk` itself is also
borrowed — two disjoint borrows of `self`'s fields, not a conflict, but
only once `hostblk` no longer occupies one of them for the duration.

## Reset

The 68k's `RESET` instruction puts every device below back to its state after
power-on (`warm-reset.md`, 2026-12-24). A new device needs its own `reset`, called
from `MachineBus::reset_devices`.

## The ledger

| Device | Status | Successor | Retires when |
|---|---|---|---|
| CIA 8520 A/B | permanent | — | never; Kickstart drives them from reset |
| Custom registers + interrupts | permanent | — | never; same |
| ROM overlay / mirroring | permanent | — | never; part of the machine |
| Zorro AUTOCONFIG | permanent | — | never; this is how native boards attach |
| Fast RAM (`fastram`) | permanent | — | never; it is memory, not an emulation of a product |
| Floppy "no drive attached" | permanent | — | never; models absence, not a drive |
| Planar renderer | capped | RTG | never fully; stops growing (below) |
| Blitter | capped | RTG | never fully; stops growing (below) |
| `hostblk` doorbell card | permanent | — | never; the machine's own storage. Also the image of a CD (`docs/hostblk-protocol.md` §4a). Loads file systems from a disk's RDB, such as PFS3 (§4b) |
| MIRAGE block plane | **dormant** — kept in the tree, attached by nothing | `hostblk` (already the storage path) | not scheduled; MIRAGE was dropped from the plan 2026-12-10 and the code is kept just in case |
| Cirrus CL-GD542x | **bring-up** | generic virtual board (ADR 0002) | demoted to compatibility tier, not removed |
| Graffity Z2/Z3 | **bring-up** | as Cirrus | as Cirrus |
| System board (`docs/system-board.md`) | permanent | — | never; one board for `input`, `dtboard`, `clock`, `timer` and small functions to come |
| `input` native input card | permanent | — | never; the machine's own keyboard/mouse path |
| `rtgboard` native RTG display board | permanent | — | never; ADR 0002's generic-board tier. Has its P96 `.card` driver, which PrismRTG can use too (protocol document, section 9a). In the hosted runner, on the UEFI board in interactive mode, and on `board-pc` |
| `pcibridge` PCI/ECAM shim | permanent | — | never; ADR 0005 — the machine's real bus surface, growing more load-bearing over time like AUTOCONFIG itself. With `display = guest` it also passes on a driver's claim to the display (`pcibridge-protocol.md` §8b) |
| `dtboard` device-tree card + `devicetree.resource` | permanent | — | never; the machine describing itself to the guest (issue #19). Generated from the live map, so it cannot drift from it |
| `clock` + `battclock.resource` | permanent | — | on PCs a 68k driver for the CMOS clock could take its place (`docs/clock-protocol.md` section 4); ARM and the hosted runner need it |
| `timer` (`docs/timer.md`) | permanent | — | on a PC its own HPET could take its place. It has an HPET's registers because drivers know those; no chip is emulated beyond a count that can be read |
| PowerPC side (`ppc.rs`: ROM, shared RAM, doorbells) | **trial**, hosted runner and the PC's boards, off by default | — | it is what Emu68's `powerpc.library` expects, at the addresses that this library fixes: the one exception to AUTOCONFIG placement (`docs/powerpc-library-notes.md` §3) |
| virtio-net function + `virtionet.device` | permanent, QEMU/KVM tier | — | never on that tier; ADR 0005 — under KVM this is the production NIC, not a stand-in. On a real PC the Amiga drives the network card itself (`docs/realtek-network.md`, `docs/intel-network.md`) |
| virtio-blk function (`--virtio-disk`) | permanent, hosted test device | — | never needed on a real PCI bus. Lets `virtioblk.device` and drivers like it run without QEMU (`docs/virtio-disk.md`). `hostblk` stays the default disk |

**What the Amiga drives itself has no row.** With `disk = guest`, `usb = guest` and `ps2 = guest` on the UEFI board, and always
on `board-pc`, the PC's own hardware is behind `pcibridge`, with 68k drivers from the board ROM
(`docs/boot-modules.md`). No device of ours is between them. The owner's direction is to lean that way,
and to keep `hostblk` and `input` as options.

### Permanent

**CIA 8520 A/B, custom registers, interrupts, ROM overlay.** The floor
described above. The ROM overlay in particular is not optional: the
reset vector fetch at `$000000` depends on it.

**Zorro AUTOCONFIG** is in this table but is not emulation of anything
legacy in spirit — it is the standard mechanism by which a board
announces itself, and it is how *native* boards will attach too. It gets
more load-bearing as the machine becomes less emulated, not less.

**Fast RAM** — `fastram.rs`. A Zorro III AUTOCONFIG memory board
(`ERTF_MEMLIST` set) over caller-owned storage, exactly like chip RAM and
VRAM: this crate has no allocator, so it borrows rather than owns. It is
listed as permanent rather than bring-up because it is not standing in
for a piece of silicon this machine lacks — it is memory, the same way
chip RAM is, just reachable a different way. `hostblk` is the immediate
reason it exists (its transfer buffers were confined to the 2 MB chip
window purely because that was all there was), but any `MEMF_FAST`
allocation benefits.

Confirmed adopted by real Kickstart 3.2.2 (`nondistribution/
A1200.47.115.rom`), not merely accepted by this bus: `--inspect`'s
`MemList` walk shows a second `MemHeader` (`FAST|PUBLIC`, matching the
requested size) alongside chip RAM's own entry, and cross-checked byte
-for-byte against Copperline (this project's oracle) booting the same
ROM with its own Zorro III fast RAM — both place `ExecBase` itself at
the identical address once fast RAM is available (`$4000089c` for a
16 MB board), which is a real AmigaOS behaviour (Kickstart relocates
`ExecBase` into fast memory once it exists), not an artefact of either
emulator. See `fastram.rs`'s module docs for the full reasoning trail
(why AUTOCONFIG rather than a fixed accelerator-style address, and the
Zorro III extended-size table), and this file's "rule for addresses"
above for the `hostblk`-facing seam ([`GuestMemory`], implemented on
`MachineBus` in `lib.rs`) this board's arrival made necessary.

**It need not be a board** (since 2026-12-25): the UEFI board puts it at the address it has in
the PC, for PCI drivers that do not translate, and `devicetree.resource` tells exec
(`docs/pcie-library.md` §15; hosted: `--fast-ram-at`). The rule for addresses holds: ask the bus
where it is. The hosted runner's default is still the Zorro board.

On by default at 256 MB (`machine-hosted --fast-ram-mb N`, `N=0` to
disable), inside proposal §13's intended 256-384 MB guest footprint.
This defaulted off originally, on the theory that registering an extra
AUTOCONFIG board changes the chain, and where fast RAM sits in it
relative to a Zorro III Graffity card (`--graphics-bus 3`) could move
that card's assigned base address and, with it, the RTG screenshot
baseline. `machine-hosted` registers fast RAM *after* `--graphics`
specifically so Graffity is always offered to the chain first regardless
of whether `--fast-ram-mb` is set — confirmed empirically that both the
planar and both RTG (Zorro II and Zorro III) baselines stay
byte-identical with the flag on, at 16 MB through 1 GB. That confirmation
is what let the default flip: the risk the off-by-default posture was
guarding against didn't materialise, and `docs/hostblk-soak.md` records
a case where the *absence* of fast RAM changed the outcome instead
(devsoak's concurrent transfer buffers don't fit in 2 MB of chip RAM
alongside a booted Workbench) — so leaving it off by default was no
longer the conservative choice for this machine's own storage path.

**Floppy "no drive attached"** models the absence of hardware rather
than the presence of it. It exists because Kickstart hangs on a black
screen without an answer, and matches a real A1200 with no drive fitted.
There is nothing to retire.

**`hostblk` doorbell card.** The machine's own storage, and what Gayle
retires into. A doorbell-plus-descriptor Zorro III card whose transfer
engine runs on the host, moving data directly to and from guest RAM
against the same `BlockDevice` trait Gayle and MIRAGE use, with
asynchronous completion over INT2 via a bounded completion queue — see
ADR 0003 for why the boot path is not PIO, and `docs/hostblk-protocol.md`
for the register/wire-format contract.

*Built:* the register interface (`hostblk.rs`), the transfer engine,
per-unit discovery (attached/size/write-protect/change-counter — the
gap the MIRAGE review found missing), the submission and completion
queues and their overflow/backpressure rules, the `machine-hosted
--hostblk` CLI flag, and the m68k half: the DiagArea boot ROM, exec
device and RDB mounter (`m68k/hostblk-rom/`) that boot AmigaOS 3.2.2
and AROS unassisted. devsoak passes against it (`docs/hostblk-soak.md`).

**Packet-transport card + host-side filesystems** — ADR 0004, built:
`pktport` (`docs/pktport-protocol.md`), in the hosted runner only, and measured at 2 to 7 times the speed of
FFS on the guest (`docs/pktport-measurement.md`). The layer above `hostblk`: a doorbell card carrying DosPackets,
so the *filesystem* runs as host code while the guest runs only a thin
handler stub. Exists because the Copperline measurements showed the
remaining 4x between a host-speed block device and a host-speed volume
is FFS itself executing as emulated 68k. Backends are interchangeable
behind the one transport: host-implemented FFS against ordinary images
first (`amiga-ffs` crate, one filesystem family per crate), live host
directory passthrough later. Complements `hostblk`, does not replace
it — one is "a disk", this is "a volume".

**MIRAGE block plane** — `mirage.rs`. Native rather than bring-up: a
board designed for this machine and driven by our own m68k code, not a
stand-in for silicon the ROM already knows. It was Gayle's named
successor until ADR 0003 moved the boot path to `hostblk`, on the
grounds that MIRAGE's shape is dictated by a Zorro II bus and an SD
backend that this machine does not have.

It is kept deliberately, off the boot path, because it is MIRAGE's
**reference implementation** — no other exists — and because keeping it
makes ADR 0003 cheap to reverse if a real MIRAGE board is ever built.
Its register model still runs in CI. What is deferred is driver-level
conformance, not the interface.

*Status change, 2026-12-10:* the owner has decided this project skips
MIRAGE — no management plane, no cached mode, no further spec work
here. That removes both reasons above for keeping `mirage.rs`: nothing
in this project will consume a reference implementation, and ADR 0003
is not going to be reversed. Should in-guest management of disk images
ever be wanted, the stated fallback is emulating a ZuluSCSI, whose
vendor extensions manage its SD card's contents — a bring-up-style
emulation of existing hardware, justified because the guest-side tools
already exist. The owner's call on the code is to **keep it, disabled,
just in case**. It already is: the card exists only if a board layer
calls `MachineBus::with_mirage`, and nothing does — not the hosted
runner (there is no command-line flag for it), not either board crate.
Without that call there is no AUTOCONFIG board and no register window,
so no guest can see it. Only `machine-core`'s own unit tests construct
it, which is what keeps it compiling and working rather than rotting.
Do not add a caller without reopening this decision.
*Cost of keeping:* ~1,100 lines including tests, carried without being
on any critical path. It also carries a live cost the RFC still needs to
close: §4.1's register sketch is under-specified for a real hardware
target — no unit discovery, no agreed command/status bit encoding, and
an unreviewed choice between a destructive FIFO and a re-readable buffer
behind `DATA`. See `mirage.rs`'s module docs for the full list, which
matters more than usual because this implementation *is* the spec's
reference, not a second opinion on an existing one.

**`input` native input card** — `input.rs`. Legacy input via the CIA-A
serial handshake and `JOY0DAT` quadrature counters is roughly half-built
already (`chipset::mouse_delta`, `mouse_button`, and a verified CIA
keyboard encoding), and finishing it would be cheap.

It was deliberately not finished first. Input is the first device with
**no bootstrap dependency at all** — nothing in early Kickstart boot
needs a mouse or a keyboard, and this machine already reaches Workbench
with neither. It is therefore the first place where native-first costs
nothing, and choosing legacy because it is cheap and half-built is
precisely the reasoning this ledger exists to interrupt.

The native card (on the system board since 2026-12-26) carries its driver in its own ROM via
DiagArea injection, so unlike the RTG case it needs nothing installed on
the guest — the "needs a file on disk" objection does not apply here.

*Built, both halves:* host side, a Zorro III AUTOCONFIG board, a
bounded host-to-guest event queue (key down/up, button down/up,
absolute pointer motion, character events), the register interface
(`docs/input-protocol.md`; pointer motion also carries a display
fraction the driver scales to an RTG screen, §16), an overflow policy that coalesces pointer
motion so it can never crowd out a key/button event (a stuck-down key
from a dropped key-up is far worse than a dropped keystroke), and the
`machine-hosted --input-script` CLI flag for driving it
deterministically in CI. Guest side, the m68k driver and DiagArea ROM
(`m68k/input-rom/input-diagrom.s`): an INT2 interrupt server draining
the card's queue into a software ring, a hand-built driver task doing
the `IND_WRITEEVENT` injection the interrupt context cannot (the
task/interrupt split, verified rather than assumed), and keymap-aware
character typing via `MapANSI()`. Keypresses reach Intuition and the
pointer visibly moves on a live Workbench screen —
`docs/input-protocol.md` §13 is the driver retrospective recording
where the contract held and where it needed correcting. (This
paragraph previously described the driver as not yet built long after
it existed — the second time this file went stale the same way; when a
device's "not yet built" claim matters to a decision, check the
`m68k/` directory before trusting it.)

**Proven (2026-09-15):** the input driver against an RTG screen driven by
`rtgboard.card` — `docs/rtgboard-protocol.md` §9's combination (P96
soft-renders the pointer into rtgboard VRAM; Intuition routes clicks by
pointer position) — is now verified end to end against real Kickstart
3.2.2, pinned by `crates/machine-hosted/tests/real_rom.rs`'s
`scripted_pointer_and_double_click_work_on_the_rtgboard_rtg_screen`: the
pointer soft-renders into rtgboard VRAM and moves with scripted `MOVE`s
to the exact commanded coordinate, and a scripted double-click at the
SYS icon opens the SYS drawer window on the RTG screen (white pixels
9,093 → 13,181, black 6,599 → 11,221). Neither driver needed
modification — see `docs/rtgboard-protocol.md` §10 for the full
measurements.

The design brief this card was built against initially described
`IECLASS_POINTERPOS` as the class an external driver injects for absolute
pointer positioning. Checked against the NDK headers and against
`~/src/amipilot`'s own working `input.device` injection code
(`server/src/action.c`, BSD 2-Clause) before any driver was written here:
that description was wrong. `IECLASS_RAWMOUSE` motion is relative-delta
only, and absolute positioning is actually `IECLASS_NEWPOINTERPOS` with
`IESUBCLASS_PIXEL`, which needs a `struct Screen *` the driver must
resolve, not a bare coordinate pair. `docs/input-protocol.md` §6-§7
records the correction and two further hard-won injection details
(`IEQUALIFIER_RELATIVEMOUSE` on synthetic button events; `ie_Qualifier`
needing the full held-modifier/held-button state, not just the current
transition) so the driver increment doesn't rediscover them at the cost
`action.c`'s own comments record paying.

Legacy input stays available as a fallback tier, in the way the planar
path is for display, and may still be built if this driver-carrying
board proves fragile: a board that misbehaves leaves the machine
unusable rather than merely less comfortable. But it is no longer the
default answer.

**`rtgboard` native RTG display board** — `rtgboard.rs`. ADR 0002's
generic-board tier, built: an AUTOCONFIG identity distinct from every
other board here (manufacturer `$07DB`, product `4`), a linear VRAM
aperture the guest CPU writes pixels into directly (no accelerator —
ADR 0002's verified fact that a P96 driver overriding no render vector
still draws a full desktop through the core's own `*Default` CPU
renderers), a synchronous mode-programming register interface
(`docs/rtgboard-protocol.md`) with a caller-supplied mode catalog rather
than an internal one — a rich list for a host with real modesetting, a
single entry for a fixed-mode board, so the interface can express
"exactly these modes and no others" without lying when that is the
honest answer (a UEFI GOP framebuffer fixed at `ExitBootServices`) — and
the `machine-hosted --rtgboard WIDTHxHEIGHT` flag to attach it. Since
2026-12-28 both PC boards attach it at their display's size, and draw it or
the chipset's picture as the driver switches (`docs/rtgboard-protocol.md`
§6a and §6b). **The P96
`.card` driver now exists** (`m68k/rtgboard-card/`), disk-loaded and
AUTOINIT'd rather than found through a DiagArea boot ROM (still not
built — the same scope line as before). `scripts/patch-rtgboard-hdf.sh`
delivers it onto a bootable image: installs
`Libs/Picasso96/rtgboard.card`, removes `Devs/Picasso96Settings` (the modes are the driver's own since 0.4), clones
the P96 monitor stub as `Devs/Monitors/rtgboard`, and writes
`Prefs/Env-Archive/Sys/ScreenMode.prefs` to steer Workbench at a mode the
driver actually proposes. First light is verified end to end
(2026-09-15): the driver's own serial narration
(`FindCard`/`InitCard`/`SetGC ... committed: APPLIED`/`SetPanning ...
committed: APPLIED`) followed by a real 640x480 grey Workbench desktop
captured in a screenshot, with `crates/machine-hosted/tests/real_rom.rs`
pinning both as a regression test. See `docs/rtgboard-protocol.md` for
the register contract and the driver-side facts worth knowing (its
format/DisplayID coupling, in particular).

**`pcibridge` PCI/ECAM shim** — `pcibridge.rs` over `pci.rs`. ADR 0005
stage 1: the Zorro III card exposing a PCI configuration/BAR space to
the guest, backed through the `PciBackend` trait — a host-side virtual
topology on `machine-hosted` (which has no real PCI bus), and, since
2026-12-09, real ECAM on `board-qemu-q35` (`pci_ecam::EcamBackend`, ECAM
base from ACPI `MCFG`; milestone 1 proven against QEMU's own AHCI
controllers, `docs/pcie-library.md` §14). `board-qemu-virt` is not wired
yet.
Permanent under the ledger's own definitions because PCI *is* how this
machine's real hardware attaches — QEMU today, KVM in Phase 4, VFIO or
bare-metal PCIe in Phase 5 — so like AUTOCONFIG it grows more
load-bearing as the machine becomes less emulated, not less. The
virtual topology's virtio-net device is config-space-complete and
function-less by design: enumeration must see a real-shaped device
(`1af4:1041`, capability chain, genuine BAR sizing), and the rings are
stage 3's. See `docs/pcibridge-protocol.md` for the register contract
(now at protocol VERSION 2), and §2 there for the backing decision in
full.

**Host layout and DMA map (2026-12-09, M2).** `pcibridge` also publishes,
read-only in the register gap `0x28`–`0x80`, what a real host has decided that
a guest library cannot know: the PCI memory window, whether firmware already
assigned the BARs, and a per-RAM-region DMA table (bus address of each RAM
region). All zero on a host that says nothing, so `VERSION` stays 2.
`pcie.library` follows it, and `prometheus.library` since 3.1 (2026-12-25), which on the
UEFI board takes `pci = prometheus` in `M68K.CFG` (`docs/pci-library.md` §2a); see `docs/pcibridge-protocol.md` §4a and
`docs/pcie-library.md` §14.

**Aperture slices (2026-12-13).** `FEATURES` bit 3 `SLICES`: with
`SLICE_CONTROL` set, the 8 MB aperture becomes 128 slices of 64 KB (16 of 512 KB until 2026-12-25), each
mapping to its own 64-bit PCI address (`SLICE_TABLE` at `0x100`), so a
guest library keeps every firmware-placed BAR, including 64-bit BARs above
4 GiB. Off at reset; the card advertises it whatever the backend.
`pcie.library` uses it, and `prometheus.library` on a real host. See
`docs/pcibridge-protocol.md` §5a. In interactive mode the UEFI board hides
the functions it uses from the guest (`EcamBackend::hide`,
`docs/pcie-library.md` §14.3).

**PCI memory outside the board (2026-12-27).** `FEATURES` bit 7 `DIRECT`: a BAR too large for the aperture gets a place above
2 GB that the card chooses, up to 32 of them (`docs/pcibridge-protocol.md` §5c). `pcie.library` uses it from 1 MB on, and
announces each as a `ConfigDev` of product `11`, which no board has, as `68040.library` would not map it otherwise
(`docs/pcie-library.md` §14.9).

**Message interrupts (2026-12-24).** `FEATURES` bit 4 `MESSAGES`: MSI and
MSI-X, 32 slots at `0x90`–`0xAF`, onto the same `INT2`. The host programs the
function (`msi.rs`) and refuses the guest's own writes to it. Offered by the UEFI
board on x86, as real interrupts from real functions (`irq.rs`,
`docs/pcie-library.md` §14.4), and by the hosted virtual bus with
`--pcibridge-msix`; not on ARM yet.
`pcie.library` 3.1 uses it; `prometheus.library` never does.
See `docs/pcibridge-protocol.md` §8a and `docs/pcie-library.md` §8.5.

**Port I/O (2026-12-25).** `FEATURES` bit 5 `PORTS`: PCI I/O space in 64 KB at
`0x400000`, for the ports of the guest's own functions' I/O BARs and no others. The UEFI
board has it on x86, not on ARM yet; the hosted virtual bus has none. `prometheus.library`
3.3 uses it, `pcie.library` does not. With it a driver from the Prometheus' own time runs
as released, `openpci_8139.device` of 2005 (`docs/pci-library.md` §2b). New shared drivers
still do no port I/O (the rule above): ARM does not have it. See `docs/pcibridge-protocol.md` §5b.

**The PC's PS/2 controller (2026-12-26).** With `ps2 = guest` the UEFI board on x86 takes it from
firmware and opens its two ports in the port window, for `ps2.resource`, a 68k driver that is shared with
Emu68 for PCs. No device of ours: the hardware as it is. The default stays `ps2 = host`, where
firmware's driver feeds the `input` card. See `docs/ps2.md`.

**Buses behind bridges (2026-12-25).** No register changed: `CFG_ADDR` always had the bus.
The UEFI board gives the guest every bus behind bus 0, and turns the bridges to them on;
`pcie.library` 3.2 and `prometheus.library` 3.4 enumerate them (`docs/pcie-library.md`
§14.3). The simulated bus stays flat.

**Cards older than PCI 2.3 (2026-12-25).** No register changed. On x86 the UEFI
board also reports the lines of functions that cannot tell in config space
that they interrupt (`pic.rs`, `docs/pcie-library.md` §14.7). Proven in QEMU with
newer cards taken for old ones; not on ARM yet.

**Second personality (2026-12-09, host half of `docs/pcie-library.md`
step 2).** The same card can present as AUTOCONFIG product `7`
(`--pcibridge=pcie`) for `pcie.library`; product `6`
(`prometheus.library`) stays the hosted runner's default. One
personality per machine. PCIe extended config space (`0x100..0x1000`) now
reads as present-but-empty. The guest library (`pcie.library`: issue #18), step 3, landed the same day:
`m68k/pcie-library/` (`pcie.library` + `bcmpcie.library`, ROM-safe, built
with the AmigaDev 16.2 GCC) and `PCIEProbe`; proven by
`kickstart_3_2_2_a1200_configures_the_pcie_personality_as_product_7`
(Kickstart's own `expansion.library` adopts the product-7 board) and
`kickstart_3_2_2_a1200_pcieprobe_proves_the_pcie_library_api`
(`PCIEPROBE result: ALL PASS`). Step 6 landed too: Emu68's own, unmodified `virtionet.device` runs
against it (`kickstart_3_2_2_a1200_emu68_virtionet_device_runs_on_our_pcie_library`,
full SANA-II round trip; `docs/pcie-library.md` §12a). Step 5 landed as well: with `--pcibridge=pcie` the card carries a board
ROM (`assets/pcie-rom/`, DiagArea + in-place loader + relocatable
blob) that makes `pcie.library`/`bcmpcie.library` resident before DOS on
an image with no library files; `--pcibridge=pcie-disk` is the same
product without it. `sata.device` followed on the UEFI board (`docs/pcie-library.md` §14.1), and since
2026-12-25 the board ROM can start it before DOS, so that Kickstart boots with no
`hostblk` drive (`docs/boot-modules.md`, proof of concept; `hostblk` stays the default).

**`dtboard` device-tree card** — `dtboard.rs` + `fdt.rs`, issue #19,
`docs/devicetree-resource.md`. A part of the system board that serves the
guest the machine's description as a flattened device tree and carries
`devicetree.resource` in its own board ROM (`assets/dt-rom/`, generated from
the one loader source `pcie-diagrom.s` shares). The tree is generated when
the guest rings the doorbell, from the live map: chip RAM from the real
backing store, fast RAM at the base AUTOCONFIG gave it, the `/pci` node from
exactly what `pcibridge` publishes — never a constant (rule 2). It describes
the machine; it does **not** add RAM or replace AUTOCONFIG. Proven on real
Kickstart by `DTProbe` against facts the guest learns separately (exec's
`MaxLocMem`, the fast-RAM ConfigDev, `AttnFlags`, the bridge's raw
registers), and its C parser is held to the host's Rust reader on 42 hostile
trees. Emu68's unmodified `ListDeviceTree` also walks it on real Kickstart.
That tool reads the resource's public structures rather than calling it, so
this pins the structure layout too (revision 1, 2026-12-15). Attached by
`machine-hosted --dtboard` (`--dtboard-blob` serves a file verbatim,
`--dtboard-dump` writes out the tree served), by `board-pc`, and by `board-qemu-q35` for
Kickstart boots and, since 2026-12-26, for AROS with drivers. `board-qemu-virt` does not attach it, because it has no
consumer there.

**Stage 2 landed (2026-09-15), both halves.** Host side: the INTx→INT2
routing (`INTX_STATUS`/`INTX_ENABLE`/`INTX_TEST`, level-triggered,
shared, live rather than latched) and sized aperture accesses (a
naturally-aligned word/long reaches the backend as one access of that
width, byte lanes preserved — the prerequisite stage 3's virtio rings
were waiting on). Guest side — recorded here with its card, the same
way `input`'s driver ROM is: **`LIBS:prometheus.library` v3**
(`m68k/prometheus-library/`), the Prometheus v2/v3 API implemented
natively per proposal §10.1, API definition pinned to the Matay
Prometheus SDK 3.0 with provenance and the licensing firewall recorded
in `docs/pci-library.md` §1. The library finds its board through
`FindConfigDev` (never a hardcoded address), refuses any protocol
version but 2, enumerates through real config cycles, assigns 32-bit
memory BARs below the Zorro III window, and reads config space at PCI's own
offsets, as the SDK's library does (until 3.2, 2026-12-25, by the SDK's autodoc,
which is wrong: `docs/pci-library.md` §3). Proven end to end by `C:PCIProbe`
(`m68k/pciprobe/`) on real Kickstart 3.2.2:
`kickstart_3_2_2_a1200_pciprobe_proves_the_prometheus_library_api`
pins the serial evidence — all byte-order assertions, BAR0 at
`$20000000` agreeing between guest report and host introspection, DMA
identity, and an INTA level observed through a real INT2 dispatch
(`docs/pci-library.md` §6 records what the diagnostic-register harness
does and does not exercise until stage 3 supplies a real device
source). Delivery is post-generation HDF patching
(`scripts/patch-pciprobe-hdf.sh`), not an amibake change.

**Stage 3 landed (2026-09-15), the virtio-net function and its SANA-II
driver.** Host side: `VirtioNetStub` (`crates/machine-core/src/pci.rs`)
gives the stub real logic behind BAR0 — feature negotiation
(`VIRTIO_F_VERSION_1`/`VIRTIO_NET_F_MAC` only), two bounded, hostile-
input-hardened split virtqueues, a fixed MAC, and the `NetBackend` seam
a host network path attaches through. `machine-hosted` wires
`HarnessNetBackend` (`crates/machine-hosted/src/netharness.rs`) behind
it unconditionally with `--pcibridge`: records every transmitted frame
for `--inspect`, and makes a small, bounded number of *spaced* attempts
to deliver one fixed echo-reply frame — not a single delayed delivery,
not a continuous offer, both tried and both confirmed wrong by direct
measurement (`docs/virtionet.md` §6 has the full story). A real host
tap/socket backend is deliberately deferred; this is proof-of-chain, not
a network path. Guest side: `virtionet.device`
(`m68k/virtionet-device/`), a SANA-II driver against
`prometheus.library`'s public API alone, and `C:VNetTest`
(`m68k/vnettest/`), its test tool. Proven end to end by
`kickstart_3_2_2_a1200_virtionet_first_packet_round_trip`: the driver's
full `DevInit` chain, one transmitted frame asserted byte for byte
through the harness's own report, the device's own `INTx` observed
through INT2 (the positive evidence `docs/pci-library.md` §6 said was
missing until this stage), and a completed `CMD_READ` carrying the
harness's reply. The stage-2 probe test was re-proven too, amended for a
BAR0 that now has a live device behind it (`docs/pci-library.md` §6).
Since 2026-12-25 the driver also runs on QEMU's own virtio-net card on the UEFI board,
with a TCP/IP stack on top (`docs/virtionet.md` §7).
Delivery is post-generation HDF patching (`scripts/patch-virtionet-hdf.
sh`), the same pattern as stage 2. See `docs/virtionet.md` for the BAR0
map, the driver's own scope-downs, and the full verification list.

### Capped

**Planar renderer and blitter.** These can never be fully retired: the
boot screen, ROMWack, and any software that drives the chipset directly
all need them, and they run before RTG could possibly be initialised. But
they should stop *growing*. New display work belongs in the RTG path.

Concretely: no cycle-accurate DMA scheduling, no copper fidelity beyond
what booting needs, and no new blitter surface unless real software is
demonstrably broken without it. The 1,245-case differential stays —
it is regression protection for what exists, and it is what caught the
21-bit pointer-register truncation that eight years of correct rendering
would never have surfaced.

*Recorded intent (2026-09-15, so it is reviewable rather than
remembered):* the eventual direction is **P96 FakeNativeModes on the
`rtgboard` card in place of the emulated native display path** — native
screenmodes redirected onto RTG the way P96 forces on a DraCo, shrinking
the planar renderer's role to the pre-RTG window (boot screens, ROMWack)
that runs before any driver could load. **Built 2026-12-27** in the hosted runner: the board has an
8-bit palette format, the driver offers it, and `FakeNativeModes` works with it
(`docs/native-screens.md`). The
protocol `VERSION` stayed, as the catalog says whether there is a palette.
**No longer the default since 2026-12-28:** the driver gives the display to the
chipset's picture for a native screen. That needs no setting and helps programs that use the
chips themselves too, so the planar path stays in use beside RTG.

### Bring-up

**Cirrus CL-GD542x and the Graffity boards** — `cirrus.rs`,
`graffity.rs`. Emulating specific 1990s silicon purely so that P96's
shipped `Graffity.card` drives it. This bought a real Workbench desktop
on RTG with nothing installed on the guest.

*Successor:* the generic virtual board in ADR 0002, with our own
`.card`.
*Retires when:* it does not, quite. ADR 0002 keeps it deliberately as
the zero-install compatibility tier — the only path that works against a
completely untouched install. The change is **demotion**: the generic
board becomes the machine's own display path, and Cirrus stops being
where new display work happens.
*Cost of keeping:* ~2,700 lines, including a BitBLT engine, a RAMDAC,
and quirks like SR12's cursor-palette redirect that exist only because
one specific driver uses them.

## Sequencing

MIRAGE comes before the input board, for a reason beyond storage. A
native device needs AUTOCONFIG, DiagArea injection, and our own 68k
driver in board ROM — machinery this project has never built. MIRAGE is
already specified, it replaces the most emulated part of the storage
path, and once that machinery exists the input board is largely a reuse
of it. Doing input first would build the same machinery for a smaller
payoff and leave the bring-up storage device in place longer than
necessary. (Storage's actual path ended up being `hostblk`, ADR 0003's
successor to this MIRAGE plan; see the Retired section below for how
that played out.)

## Retired

**Gayle IDE** — was `gayle.rs`, removed 2026-09-05. Introduced as a
bring-up device to get a real disk under the machine so Workbench could
boot at all, using the A1200 ROM's own `scsi.device` and no 68k code of
ours (proposal §9, §11.1). It worked: it booted AmigaOS 3.2.2 from an
HDF, all the way to a real Workbench desktop, with only a two-register
ID gate and an IDE task-file model standing in for a real controller.

*Successor:* `hostblk` (ADR 0003) — a doorbell-plus-descriptor Zorro III
block card with a host-side data path, our own m68k driver, and an
RDB-mounting boot ROM. This was MIRAGE until ADR 0003 moved the boot
path off PIO.

*Retirement criterion and how it was met:* per this file's own
retirement procedure, `hostblk` had to boot the same image with no
Gayle attached, verified end to end rather than by unit tests alone,
and the two paths had to run side by side long enough to trust the new
one. Both happened: `--hostblk` alone reached a full Workbench desktop
byte-identical to the Gayle boot, with `SYS`, the system assigns and RAM
Disk all served through `hostblk.device`; and `hostblk`'s driver was
soaked against devsoak (`docs/hostblk-soak.md`) — `RESULT PASS`, 0
errors, clean audits over 16,384 sectors, all three dialects, `quirks: 0
applied` — which is exactly the concurrent load a single boot never
stresses. Every rendering baseline (planar and RTG, both Zorro bus
generations) was re-verified through `hostblk` before Gayle was removed.

*What removing it actually touched:* `gayle.rs` itself; `MachineBus`'s
`gayle`/`hd` fields, `with_hd`, and both bus-routing arms (`lib.rs`);
the `--hd`/`--hd-writable` CLI flags (`machine-hosted`); and every test
that exercised Gayle specifically. `BlockDevice` and `SECTOR_BYTES`
outlived it — they moved to a new `machine-core::block` module first,
as their own step, since `hostblk` and `mirage` both already depended on
them. The two real-ROM tests that used `--hd` only to get *a* disk
attached (not to exercise Gayle's register interface itself) switched to
`--hostblk` rather than being deleted, per this procedure's own
distinction between a device's tests and tests that merely used it as a
means to an end.

*What retiring it changed elsewhere, found while re-verifying:* with the
Gayle ID register gone, Kickstart no longer finds *any* IDE-like
interface on a machine with no `--hostblk` device attached, so the
~30 second/~1500-frame timeout Gayle's presence used to force is gone
too — the no-disk boot screen reappears at essentially the frame it did
before Gayle ever existed (confirmed: distinct content on screen by
frame 200, matching the pre-Gayle baseline this file's own history
recorded). The real-ROM test for that screen keeps its frame 2500
capture point regardless (the picture briefly cycles between two close
variants in the first few hundred frames before settling), but needed a
higher `--max-instructions` budget: this machine's post-boot idle loop
costs roughly 91,000 instructions/frame with Gayle gone, versus roughly
34,000/frame with it present — apparently the IDE probe's own busy-wait
was, incidentally, spending cycles the idle loop no longer spends
elsewhere. Nothing about this suggested a design that still needs Gayle;
it was a test-budget knob, not a behavioural gap.

*Cost while it was kept:* ~1,000 lines, plus an IDE task-file model and
its interrupt semantics that had to stay correct — the per-sector
INTRQ-on-read bug documented in this file's history was exactly the kind
of cost a device like this keeps producing the longer it stays.

## How a device gets retired

1. Its successor boots the same image, verified end to end, not by unit
   tests alone — this project has repeatedly found that self-consistent
   unit tests pass over real bugs.
2. Both paths run side by side for long enough to trust the new one,
   with the old one selectable.
3. The old device's row moves to a "retired" section here, with the
   commit that removed it, rather than being deleted — the record of
   what was scaffolding is worth more than a tidy table.
4. Its tests are removed only with it. Deleting tests ahead of the
   device is how a blitter once vanished from a commit while the
   aggregate test count still looked healthy.
