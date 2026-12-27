# The try-it VM image

**Status:** built and proven on QEMU (2026-12-10). In use since as the base of the USB stick. The roadmap's Phase 4
intermediate deliverable, taken in the UEFI-first shape the project owner
chose: no Linux inside. The disk boots the UEFI board (`board-qemu-q35`,
built for both `x86_64-unknown-uefi` and `aarch64-unknown-uefi`) in its
**interactive mode**, and the 68k guest boots AROS from the same disk. A
Linux-host image running `machine-hosted` stays a later follow-up: it needs a
live display/input frontend `machine-hosted` does not have.  For a USB stick: `docs/usb-image.md`.

## Build

```sh
scripts/build-vm-image.sh            # -> target/vm/
```

`target/vm/` then holds `m68k-machine.qcow2` (~36 MiB compressed, ~580 MiB
virtual), `run-x86_64.sh`, `run-aarch64.sh`, `README.TXT` (the user-facing
instructions, `vm/README.TXT`) and `LICENSES/`. Inputs: the AROS userland
tree (`tools/amibake/aros.toml`'s `dir` output, default
`nondistribution/aros-20261226/aros`), amibake's venv (amitools), mtools, qemu-img.

## Layout

One GPT disk, written by `scripts/build-vm-image.py` (pure Python, no root):

| Partition | Contents |
|---|---|
| 1, EFI System (FAT32, 64 MiB) | `EFI/BOOT/BOOTX64.EFI`, `EFI/BOOT/BOOTAA64.EFI`, `M68K.CFG` (`interactive = yes`, `disk = writable`), `README.TXT`, `LICENSES/` |
| 2, Emu68's type GUID for these (`3F82EEBC-…`) | an Amiga RDB disk (512 MiB, one `DOS\3` partition, `SYS`): the AROS system, from `scripts/make-aros-image.py` |

The board finds partition 2 by its `RDSK` signature, not its GPT type.

## What the board does differently in interactive mode

`crates/board-qemu-q35/src/interactive.rs` (module docs have the detail):
unbounded run; device time follows the real clock while the CPU runs as fast as
the host can (`machine_core::pace`, ADR 0006); the chipset display rendered
to GOP every frame; input from **virtio-input** (`virtio_input.rs`), because
QEMU's EDK2 builds publish no USB pointer (only the console splitter's empty
aggregate, even after connecting every controller -- verified on OVMF and
ArmVirtQemu); UEFI console keys as a fallback. The PCI self-check is skipped
(it reprograms an AHCI controller, which on a user's VM may hold their disk).
Instead the bus is **shared** (`pci::hand_over`, `docs/pcie-library.md`
§14.3): the functions behind the board's own disk, ESP and display, and the
virtio input devices, are hidden from the guest; every other function has
firmware's driver disconnected and is the guest's. So a device added to the
VM, such as `-device virtio-gpu-pci`, reaches Kickstart's `pcie.library`
drivers. The serial log lists each function and its fate.

Storage (`storage.rs`): every Block I/O handle is opened **shared** -- an
exclusive open of a whole disk makes firmware disconnect its partition
driver and destroys the partition handles still to be scanned -- and an RDB
on a **whole disk wins over one in a partition**, so a user's own disk image
replaces the built-in AROS system with no configuration. `disk_from = own` in `M68K.CFG` is the opposite, for
a USB stick: only partitions of the disk the board was started from count.

`\KICKSTART.ROM` is looked for on the board's ESP, then on any other FAT
volume: the run scripts attach `./dropin/` as a read-only QEMU virtual FAT
disk when it holds one.

## Proven (2026-12-10)

* ARM64 (`run-aarch64.sh`, HVF): boots to Wanderer at 50 Hz from partition
  2, writable; tablet clicks select icons, the right-button menu opens, the
  keyboard opens a drawer.
* Drop-in: Kickstart 3.2.2 in `dropin/` plus the AmigaOS 3.2.2 image as
  `AMIGA_HDF` boots to Workbench; the whole disk was chosen over the AROS
  partition automatically.
* x86-64 (`run-x86_64.sh`, TCG on an ARM Mac, so ~12 frames/s): the same
  partition and virtio devices found, boots to Wanderer.
* The default CI boot (no `M68K.CFG`) is unchanged: every asserted marker.

## Speed (2026-12-24)

Until this date the CPU ran a frame's worth of instructions, 424 per raster
line, and then waited for the frame to end: at most 6.6 million instructions a
second on any host. Under HVF on an Apple M3 Pro, `m68k-vp`, the guest
benchmark image:

| | before | after |
|---|---|---|
| CoreMark (iterations/s) | 21.7 | 748 |
| Simple loops (million instructions/s) | 6.6 | 95 to 395 |

While the guest is idle the board halts the processor between ticks of firmware's
timer (`sleep.rs`). On ARM64 under HVF an idle Workbench then takes 12% of a host
core, where it used to take all of it.

The board tries the timer at the start, and spins as before if it is late or takes
more than 15% of the processor. The serial log says which (`interactive: idle
...`). It spins on x86-64 under TCG: on macOS QEMU wakes up 1.5 ms late, and on
Linux the ticks cost about a quarter of the emulated processor. KVM and real PCs
have not been measured. The choice is made once: started on a busy host, it may spin
until the next start.

## Watching and driving it over VNC

`VNC=:N` on `vm/run-*.sh` (and on `scripts/run-qemu-q35.sh`, with
`M68K_CFG=vm/M68K.CFG`) replaces the window with QEMU's VNC server on port
5900+N. QEMU's VNC server takes several clients on the same session, so a
person can watch in a VNC viewer while a script drives the guest with
`tools/rfb_client.py` (copied from the owner's BSD-2 amirfb):
`screenshot`, `click [--double]`, `menu` (right-button gesture through
waypoints), `type`, `key`, each with `--to host:port`. Proven 2026-12-10 on
ARM64/HVF: double-clicking a drive opened its drawer, a menu gesture opened
a Shell, and `echo vnc-typed` typed into it echoed back. VNC pointer events
arrive as absolute positions through the virtio tablet, and keys reach the
virtio keyboard as scancodes; the board's virtio-input path is the same as
for a local window. This replaces QMP `screendump`/`input-send-event` for
interactive work; CI stays headless.

The server always has a password, because macOS Screen Sharing won't
connect to one without (VNC Authentication, so at most 8 bytes).
`vm/vnc.sh`, sourced by all three run scripts, makes a random one each run
(or takes `VNC_PASSWORD`; set but empty turns authentication off), hands it
to QEMU as a `secret` object read from `vnc-N.pw` in a private per-user
directory (`$XDG_RUNTIME_DIR/m68k-machine`, else `~/.cache/m68k-machine`,
mode 700 -- never a shared `/tmp`, where another user could plant the file
or a FIFO first), and prints it with a ready
`open 'vnc://:PASSWORD@localhost:590N'` line. `tools/rfb_client.py` answers the challenge itself (a small DES in
the file, checked against the FIPS test vectors) and finds the password via
`--password`, `$VNC_PASSWORD`, or that file, so scripts need no setup.
Verified 2026-12-10 on ARM64/HVF: QEMU offers only VNC Authentication; the
client connects with the file's password and is refused with a wrong one;
Screen Sharing connected through the printed URL and stayed connected while
the client took a screenshot of Wanderer on the same shared session.

## Known limits

* **AROS's Wanderer crashes opening a drawer on an 8 KiB stack** -- the
  detached Wanderer process overflows it into free memory ("Corrupt memory
  list"). An AROS bug, reproduced on Copperline and Amiberry; not ours. AROS
  facts (read, not copied): its detach code creates the process with no
  stack size, and `CreateNewProc` then uses the calling CLI's default stack
  if that is larger than its own 8 KiB floor. So the image's Startup-Sequence
  gets `Stack 65536` before `WANDERER:Wanderer`
  (`make-aros-image.py --wanderer-stack`). Verified: the task's stack goes
  from 8 KiB to 64 KiB, and double-clicking both drive icons in the VM opens
  both drawers with no failure, where the unpatched image crashed. Worth
  reporting upstream (Wanderer should declare its stack).
* The display is the stop-gap chipset renderer: lores-equivalent canvas,
  hires decimated. RTG under AROS needs a driver this image does not have.
  Under Kickstart 3.2, `virtiogfx.card` gives a real RTG Workbench on a
  `virtio-gpu-pci` (`scripts/patch-virtiogfx-hdf.sh`), but on the GPU's
  own QEMU console, not in this window (`docs/pcie-library.md` §14.3). With that GPU as the VM's
  only display and `display = guest` in `M68K.CFG` it is in this window (§14.8 there).
* No sound, network or floppy with AROS. Kickstart with `DRIVERS.ROM` has drivers for more (`docs/boot-modules.md`). The AROS nightly the userland comes from
  (2026-12-26, as the ROM) stays on SourceForge for only some days, so a rebuild needs the
  local tree.
* Real hardware: virtio-input and the DMA assumptions are QEMU's
  (`docs/pcie-library.md` §14.2).
