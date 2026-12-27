# 68k drivers from the board ROM

**Status:** proof of concept, 2026-12-25. Kickstart 3.2 boots from a SATA disk with
AmigaPorts' unmodified `sata.device`, started from the PCI bridge's board ROM. The host has
no part in the disk after start-up. x86 UEFI board in QEMU; no real PC yet.

**Why.** The owner's direction (2026-12-25): devices that the host now handles in a special
way should in time be passed through, with 68k drivers for them from a boot ROM. Options
stay available, and lean to native Amiga code. So nothing here replaces `hostblk`, which
stays the default.

## 1. How it works

1. The host shows driver files, as they are, on the `pcibridge` board (section 2).
2. The board's ROM starts `pcie.library` (`docs/pcie-library.md` section 10), and then
   `boot.modules` (`m68k/boot-modules/`), from the same ROM.
3. `boot.modules` loads each file, in the host's order: it reads the hunk format, relocates,
   finds the `Resident` and calls `InitResident()`. DOS, and so `LoadSeg()`, is not there yet.
4. A disk driver mounts its partitions with `AddBootNode()`. Strap boots from the best.

The host does not look into the files. Every step that knows about Amiga programs is 68k
code, and could run from a real card's ROM.

**The board that a driver is on.** Strap boots from a node only through its `ConfigDev`: it
must have a DiagArea, whose `da_BootPoint` strap calls (`m68k/hostblk-rom/hostblk-diagrom.s`,
at `BootEntry`, has the evidence). A driver in a ROM finds its `ConfigDev` with
`GetCurrentBinding()`, or by looking for the board that its own address is in, and here that is
RAM. So `boot.modules` gives each driver a copy of the bridge's `ConfigDev` with the driver's
own memory as the board, as the current binding during `InitResident()`. It is not in
expansion's list of boards. `da_BootPoint` of `pcie-diagrom.s` starts DOS.

**All of them start when Kickstart starts its boards' ROMs,** one after the other: at `romboot`,
priority -40, before the boot menu (-50) and strap (-60). Neither a driver's `rt_Pri` nor that of the board's own
`Resident` has an effect. So `timer.device`, `input.device`, `trackdisk.device` and `intuition.library` are there
(checked with a module that looks for them, 2026-12-26), and `dos.library` is not. This document said priority 30
before, which was wrong.

**What is refused**, with a line on serial saying why, and its memory freed: a file that
is damaged or no program, one with overlays or chip RAM hunks, one with no `Resident`,
one with `RTF_AFTERDOS`, and one with `RTF_AUTOINIT` that exec could not start. The others
start all the same. One with an init of its own that returns 0 is reported, and keeps its
memory: it may have declined, or it may have no base to return.

## 2. The store

At `0x100000` in the bridge's window, up to `0x400000`, read-only, big-endian. Only in the
`pcie` personality with its ROM; reads 0 with nothing to show.

| Offset | Contents |
|---|---|
| 0 | `"BMOD"` |
| 4 | number of files; only the size of the store limits it |
| 8 + 40 × n | offset of file n from the store's start (u32), size (u32), name (32 bytes, ends with 0) |

The same format is that of a file with a set of drivers (section 3).

`crates/machine-core/src/bootmod.rs` makes it, `m68k/boot-modules/boot_modules.h` has the
guest's half, and a unit test compares the numbers.

## 3. Using it

**All drivers in one file.** `scripts/build-driver-rom.sh` builds `nondistribution/DRIVERS.ROM` from the
drivers that are known to start from here: ODFileSystem for CDs, first, so that a disk driver after it
can mount one (`docs/hostblk-protocol.md` §4a), `fat95` for FAT, `sata`, `virtioblk` and `nvme.device`, `virtionet`, `realteknet`
and `intelgigabit.device`, and Neptune with `xhci.device` (`docs/usb.md`). It is about 750 KB.

- As `\DRIVERS.ROM` on the EFI partition, the UEFI board takes it by itself in interactive mode, with a
  Kickstart and `pci = pcie`. `drivers = no` in `M68K.CFG` leaves it alone.
- ODFileSystem and `usbromstart` return 0 from their init, so the log says that they "may not have started". They have.
- **`fat95` makes PC disks appear by themselves.** It enters itself in `FileSystem.resource` as `FAT\1`, for which Neptune and
  `nvme.device` look before `L:fat95`. So with an unchanged AmigaOS each FAT12, FAT16 and FAT32 volume on USB and NVMe is there at
  the start, and that of a stick when it is plugged in: in an MBR partition, in a GPT one of the type "basic data", or on the
  whole stick. The volumes have low names such as `UMSD0:` and `NVME0:`, can be written to, and are never booted from. An EFI system partition on a GPT disk is left alone;
  in an MBR it is a partition like any other. `sata.device` and `virtioblk.device` show Amiga partitions only.
- It is 5.2 of the [maintained fork](https://github.com/pulchart/fat95), for the 68020 and up, and not Aminet's `disk/misc/fat95` 3.18 of 2013: the
  fork's notes say that 3.18 damages the file system on `MakeDir name/`. Its `ptable.library` is not needed, as both drivers read the partition
  table themselves.
- **It gives nothing away.** What the guest gets is still for `disk = guest` and `usb = guest` to say; a driver
  whose hardware is not there finds none.
- A `module` line adds to it. One with the name of a driver in the set takes its place, such as a newer version.
  A `module` can also be another set.
- A network driver is then there to be opened by its name, without a file on the disk. Tried with SanaStress, not with
  a TCP/IP stack.
- `virtiogfx.card` and `intelhd.audio` are not in it: Picasso96 and AHI load theirs from the disk.
- **`sata.device` costs 5 seconds of each start for every SATA controller** that the guest gets with five empty ports, as
  QEMU's have: it waits a second for each, one after the other. The rest of the set costs nothing that can be
  seen, but for the 2 seconds of USB when there is a controller.
- The files are not ours, and under licences of their own (GPL, LGPL, MPL, APL, BSD). `DRIVERS-PROVENANCE.txt` beside the file says what is
  from where. The file is built, and not in this repository or a release of it.

**UEFI board**, in `M68K.CFG`, with the files on the EFI partition:

```
interactive = yes
module = \sata.device
disk = guest
```

- `module` can be there more than once, as often as the store has room for (3 MB). `sata.device` is not ours (MPL-2.0) and not in
  this repository: `scripts/build-amigaports-drivers.sh` builds it, and `virtioblk.device`.
- `disk = guest`: the host serves no disk. It also gives away the
  controller that it started from, as the board, the ROM and the drivers are in memory by then.
  So a PC with one disk works. If the board can tell that no driver will start (no
  Kickstart, no PCI, `pci = prometheus`, no module, or one that could not be read), or that
  the guest did not get the controller that the Amiga disk is on, it serves the disk after
  all and says so. A disk on a USB controller older than xHCI it serves as well, and the guest has the others. **When the driver file is damaged, or is not for that controller, nothing
  boots:** `sata.device` with a disk on NVMe or USB, say. The log has where the disk is.
- `module` without `disk = guest` starts drivers for what the host does not use.
- A disk must have an RDB, or a partition with one: MBR type `0x76`, or GPT type
  `3F82EEBC-87C9-4097-8165-89D6540557C0`. The try-it VM image has the latter. `docs/virtual-drives.md` has how to make one,
  its device and unit for HDToolBox, and what the drivers protect.

**Hosted runner:** `--pcibridge=pcie --boot-module FILE`, also with a set. It has no SATA controller, but it has virtio
disks: `--virtio-disk FILE`, for `virtioblk.device` (`docs/virtio-disk.md`).

## 4. Evidence

- `scripts/test-q35-boot-module.sh`: no `hostblk` drive, no `sata.device` on the disk. The
  startup-sequence writes to the disk, resets the machine, and writes again. `DISK=one` has
  the EFI partition on the same disk. `WRONG=nomodule` has the host serve the disk instead.
- `NAME=nvme.device` with that script: the same from an NVMe disk, on x86 and ARM, with the
  unmodified driver (GPL-2.0; only run, never copied, and not in this repository). Use 1.10 or later:
  its release notes tell of a bug before it that damages files.
- `NAME=virtioblk.device` with that script: the same from a virtio-blk disk, on x86 (MSI-X and
  INTx) and ARM (INTx). [The driver](https://github.com/AmigaPorts/virtioblk.device) was written for
  this and is at AmigaPorts, under MPL-2.0: its disk half is from their `sata.device`, its virtio half
  from their `virtionet.device`. Nothing of it is in this repository.
- `scripts/test-q35-driver-rom.sh`: the whole set at once, x86 and ARM. Disks on virtio (booted from), SATA (not
  on ARM), NVMe and USB each copy a file; pings go through a virtio, a Realtek and an Intel network card; no
  driver is on the Amiga's disk, and all of it works again after a restart. `CASE=plain` has none of that hardware,
  `CASE=off` is `drivers = no`, and with `CASE=damaged` and `CASE=empty` the host serves the disk instead.
- `scripts/test-q35-fat.sh`: `fat95` with an AmigaOS that has none in `L:`. Two USB sticks (FAT32 in an MBR partition, FAT16 on the whole
  stick), a GPT disk on NVMe, and a stick that is plugged in later: a file is copied from and to each, into a new drawer. The
  copies are the same on the host, `fsck_msdos` finds nothing wrong, and the EFI system partition is not shown. Passed 2026-12-26 on x86 and ARM; without `fat95` in the set it fails.
  By hand, with the stick image: the Workbench of an unchanged AmigaOS 3.2 has an icon for the stick's own FAT partition, and one more
  when a stick is plugged in; AROS has the first one too.
- `scripts/test-q35-usb-boot.sh`: eight modules, Neptune and `xhci.device`, and the Amiga boots from a USB
  stick (`docs/usb.md` section 2).
- `scripts/test-q35-blank-disk.sh`: a second SATA disk with nothing on it. AmiPart, run on the
  Amiga, gives it partitions; FFS and PFS3 ones mount by themselves after a reset and keep
  files. `NAME=virtioblk.device`: the same on virtio disks.
- `kickstart_3_2_2_a1200_board_rom_starts_drivers_before_dos` (hosted, real ROM): two real
  drivers start, and damaged files are refused.
- `kickstart_3_2_2_a1200_boots_from_a_virtio_disk` (hosted, real ROM): boots from a virtio disk of the
  hosted runner, with `virtioblk.device` from the ROM.
- CI has none of this, for want of the Kickstart ROM, but for the store's unit tests.

## 5. Known limits

- **QEMU's ARM board: `sata.device` finds no disk.** It reads a port's signature
  before it lets the port receive anything, and QEMU sets the signature only then. On x86
  firmware had started the port before. A scratch build that enables reception first
  boots on ARM too. The driver also does not wait for the signature, so a disk that is slow
  to answer may be missed on real hardware, if firmware has not started it.
  Reported with a fix: AmigaPorts/sata.device pull request 2.
- **`disk = guest` shows the guest every disk it gets a driver for,** the one the PC boots from
  included. HDToolBox and AmiPart can then overwrite it, the partition table of a PC's disk too (`docs/virtual-drives.md`).
- **Two disks with the same volume name and creation date,** as copies of one image have, stop
  AmigaDOS at start-up. Rename one of them.
- Only the `pcie` personality. `prometheus.library` has no ROM to start it from.
- A driver that keeps the address of its board's registers from the binding would be
  misled. PCI drivers have no use for that.

## 6. Where it could go

Nothing here is decided.

| Device | Today | A 68k driver | What stands in the way |
|---|---|---|---|
| SATA | `hostblk` over UEFI | `sata.device`, this document | slower than `hostblk` for small transfers; the ARM limit above |
| NVMe | `hostblk` over UEFI | `nvme.device` 1.10 of rondoval's `emu68-driver-stack` boots in QEMU, x86 and ARM | real hardware not tried; it needs fast RAM at its own address (`pcie-library.md` §15) |
| Virtio disk | `hostblk` over UEFI | `virtioblk.device` boots in QEMU, x86 and ARM | file reads 2 to 3 times slower than with `hostblk` (`scripts/bench-q35-disk.sh`, ARM), writes from level to 3 times slower; virtual machines only |
| Network | already the guest's | `virtionet.device`, `realteknet.device`, `intelgigabit.device`, from here too | nothing |
| Keyboard, mouse (PS/2) | `input` card, from UEFI | `ps2.resource`, `ps2 = guest` (`docs/ps2.md`): from here only, x86 in QEMU | real hardware not tried |
| Keyboard, mouse (USB) | `input` card, from UEFI or virtio-input | Neptune with `xhci.device`, `usb = guest` (`docs/usb.md`): runs in QEMU, x86 and ARM, also from here: boot menu, and booting from a USB stick | real hardware not tried |
| Display | `rtgboard` and the chipset display on UEFI's GOP | `virtiogfx.card` in QEMU | the chipset display of early boot has no card of its own to go to |

Choosing drivers by PCI id, and not starting the others, would save the memory (about 700 KB). A driver that fails leaves no way back but the
other `M68K.CFG`; a fall-back to `hostblk` cannot be automatic, once the disk is given away.

## 7. Drivers tried

All but `intelhd.audio`, `xhci.device` and `nvme.device` unmodified, over this project's `pcie.library`, on the UEFI board in QEMU. None on a real
PC yet. "Boots": from the board ROM, with Kickstart on the driver's disk.

| Driver | Licence | Version | x86 | ARM |
|---|---|---|---|---|
| `sata.device` (AmigaPorts) | MPL-2.0 | release 1.0.0 (and `cf04345`, the same but for a type cast) | boots | runs from `DEVS:`; from the ROM it finds no disk (section 5) |
| `virtioblk.device` (AmigaPorts) | MPL-2.0 | `057c14c` | boots | boots |
| `nvme.device` (rondoval) | GPL-2.0 | 1.10, changed as `xhci.device` is (`docs/usb.md` §3): as released it crashes under AROS, though not under AmigaOS | boots | boots |
| `virtionet.device` (AmigaPorts) | MPL-2.0 | `e9acaeb` | runs | runs |
| `virtiogfx.card` (AmigaPorts) | MPL-2.0 | `506cd5c` | runs | runs |
| `intelhd.audio` (AmigaPorts) | MPL-2.0 | `589dc59` | plays with two fixes (`docs/sound.md`) | the same |
| `realteknet.device` (AmigaPorts) | MPL-2.0 | `c49e1e6` | runs, on an RTL8139 (`docs/realtek-network.md`) | the same |
| `intelgigabit.device` (AmigaPorts) | MPL-2.0 | `6629239` | runs, on `e1000`, `e1000e` and `igb` (`docs/intel-network.md`) | the same |
| `xhci.device` (AmigaPorts, rondoval), with Neptune 6.5 | GPL | `ea7ddee`, changed | boots, on `qemu-xhci`; runs on `nec-usb-xhci` too (`docs/usb.md`) | boots, on both |
| `ps2.resource` (AmigaPorts) | MPL-2.0 | `f7fa34b` | runs (`docs/ps2.md`) | no such controller |

`scripts/build-amigaports-drivers.sh` and `build-virtiogfx-card.sh` build AmigaPorts' ones at these
commits, `build-usb.sh` the USB one. Drivers for `prometheus.library` are in `docs/pci-library.md`.

**Where to look for more:** the submodules of
[x86ume-tools](https://github.com/AmigaPorts/x86ume-tools), the tools of Emu68's PC version. It
pins a commit of each driver next to the `pcie.library` that it goes with. It is no list of what
works here, though: it calls itself work in progress, much of it is for the PiStorm alone, and
its drivers have been tested on Emu68. For real hardware only, so not tried here: `intelgfx.card`, `nvidia.card`,
`matrox.card`, `bcm5720.device`, `hdaudio.audio`.
