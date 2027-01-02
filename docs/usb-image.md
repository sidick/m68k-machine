# The USB stick image

**Status:** starts in QEMU as a USB stick, 2026-12-26, the same file on x86-64 from a BIOS and from UEFI, and on ARM64.
On a real x86-64 processor in a VM, 2026-12-30: as a SATA disk (`scripts/test-proxmox.sh`), and as a USB stick that is chosen in the firmware's boot menu, from UEFI and from a BIOS, with a USB or a PS/2 keyboard and mouse, all of them the Amiga's own (`scripts/test-proxmox-usb.sh`). Not on a real machine yet.

```sh
PARTS=target/nightly-parts scripts/build-usb-image.sh   # for everybody, after scripts/fetch-nightly-parts.sh
KICKSTART=… HDF=… DRIVERS=nondistribution/DRIVERS.ROM scripts/build-usb-image.sh   # your own; not to be given away
```

The result is `target/usb/m68k-machine-usb.img`, or `…-usb-private.img` with files of your own. `vm/README-USB.TXT` is for
the user: how to write it to a stick, how to start it, what it does not run on.

## One image for all

The owner's wish (2026-12-26): one image, and the same thing to see and do on every computer. It starts AROS as it is, and AmigaOS once
the image of its CD has been copied to the first partition as `AMIGA.ISO`.

| Computer | Starts | Which is |
|---|---|---|
| 64-bit PC with UEFI | `EFI/BOOT/BOOTX64.EFI` | `board-qemu-q35` |
| 64-bit ARM with UEFI | `EFI/BOOT/BOOTAA64.EFI` | `board-qemu-q35` |
| 64-bit PC with only a BIOS | Limine, from the MBR and `limine-bios.sys` | `BOARD-PC`: `board-pc` (`docs/boot-without-uefi.md`) |
| 64-bit PC whose UEFI is a 32-bit one | `EFI/BOOT/BOOTIA32.EFI`: Limine | `BOARD-PC` |

Everything else is shared: `DRIVERS.ROM`, `M68K.CFG`, the Amiga disk, a Kickstart. The Amiga side is the same 68k code.

With `DRIVERS.ROM` the Amiga drives USB and the disks itself on all of them, with AROS as with Kickstart. So the stick has to be on
an xHCI controller. On an older one the UEFI board keeps the stick and firmware's keyboard, and there may be no mouse
(`docs/usb.md`); `board-pc` cannot do that, and the Amiga finds no disk.

Not covered, by choice (owner, 2026-12-26): ARM boards without UEFI. Secure Boot is not covered either.

## The partitions

An MBR: old BIOSes know nothing else, and UEFI takes it. The first partition is FAT32, marked active, which every system
opens, so the user can add files. It has room for a CD's image. The second has type `0x76`, by which the Amiga's drivers find an RDB
disk in it (`docs/boot-modules.md` section 3). The UEFI board finds it by its `RDSK`.

## The Kickstart

A `KICKSTART.ROM` on the first partition goes first. Without one both boards take it from `AMIGA.ISO`, also with `iso = no`, which is only
about starting from the CD. `machine_core::iso` finds it by what it is: a file of 512 KB in a directory `ROM` or `ROMS`,
with "A1200" in its name, a Kickstart's header and a sum that is right; the newest, if there are more. No checksum of a CD and no
list of versions, as users' CDs differ (owner, 2026-12-26). On the CD of 3.2 that is `ROM/kicka1200.rom` (47.96), on
the 3.3 one here `ROMs/A1200.48.43.rom`. If there is none, the board says so and starts AROS. The image can have another name (`iso = NAME`), which an `iso = no` below it does not change.

The UEFI board writes it to the stick as `KICKSTART.ROM`, the header last, reads it again, and removes it if that is not the same. A file
without a ROM's header, as one that a reset has cut off, is not used if the CD has a Kickstart. It never writes over a
file that is there. `board-pc` has no file system to write with, and takes it from the CD each time, so there `AMIGA.ISO` has
to stay. If the CD has another version than the file, the log says so and the file is used.

**OpenKick** (https://github.com/lainejones/OpenKick, a free replacement for 3.1, not on the image) goes there as `KICKSTART.ROM` too.
Tried 2027-01-01 in QEMU: the public image with the A1200 ROM of 1.0.3 as released, and Workbench 3.1 on another disk, which it
started and wrote to: x86-64 from UEFI and from a BIOS (SATA), and ARM (NVMe; not SATA, `boot-modules.md`). Without that disk it
starts the AROS partition, which only gives a bare Shell. Done by hand, no script repeats it.

## The disks of the computer

The Amiga has all the disks its drivers find, and starts from the partition with the
highest boot priority, on whichever disk. The AROS partition has -5, so a disk with AmigaOS, which has 0 as a rule, goes first.
That holds for AROS's ROM too: in a computer with an Amiga disk, AROS starts from that one. With Kickstart, the boot menu (both
mouse buttons held) chooses another.

`disk_from = own` in `M68K.CFG` is for a disk that the host serves: only the one on the stick itself. `KICKSTART.ROM` is then looked
for only on the stick as well. `disk_from = any` takes a whole Amiga disk in the computer first. In that file the last line
for `disk` counts, so `disk = guest` has to come after `disk = writable`.

**To keep the Amiga away from them:** `internal_disks = no` in `M68K.CFG`, on both boards. The guest does not see any PCI
function that is a controller for disks inside the computer: class 01 (SATA, NVMe, RAID, IDE, SCSI) and SD card readers
(`EcamBackend::is_disk_controller`). It keeps USB, with the stick, keyboard and mouse, so disks on USB are not protected. The host
then opens no disk but the one it was started from, whatever `disk_from` says; if that one is itself inside the computer, the
host serves it. A slip in writing it does not undo it (`board_cpu::config::internal_disks`): a line that
looks like it is a `no`, unless it is exactly `internal_disks` with a yes, and so is a file that is no plain text. The log has a line with `internal_disks = no` and the controllers. A function of
the same device as a hidden function 0 is hidden with it, on both boards, so a USB controller there would be lost to the guest. Tried 2026-12-28 in
QEMU, with an NVMe and a SATA disk that AmigaOS starts from and then writes to: no
write reached either, on x86 and ARM from UEFI and on x86 from a BIOS; without the setting, disks were written to. Looked at on x86 from UEFI: the
mouse moves, AROS and AmigaOS from `AMIGA.ISO` start, and AmigaOS started from a CD in a drive on USB.

`usb = guest` and `disk = guest` turned off and `drivers = no` does it as well, on a computer with UEFI: the Amiga has no driver for any
disk, and firmware drives the stick and the keyboard. The mouse did not work in QEMU, whose firmware has no driver for one, and an AmigaOS CD does not
start. That was the only way until 2026-12-28.

Kickstart does not start from the AROS disk: the screen stays dark. It needs the CD, or an AmigaOS disk.

## The display

The Amiga has the graphics board `rtgboard` at the display's own size on all of them (`docs/rtgboard-protocol.md` §6b), unless `rtgboard = no`.
Its driver and icon are in the drawer `RTGBOARD`, for a Picasso96 that the user has: that cannot be on the image. AROS has no driver for
it. `rotate = 90`, `180` or `270` turns the picture clockwise, for a panel that is mounted on its side.

## Native code

The Amiga's hot code is turned into the computer's own (`docs/jit-plan.md`), on both boards, by default since 2026-12-30. A real x86-64 processor has run it, in a VM, and no real PC yet: if
something goes wrong, `jit = off` in `M68K.CFG` leaves all to the interpreter. `jit = check` also tries each block out against the interpreter first, and leaves one that differs to the interpreter: for the first start on a new
computer. The serial log gets a line now and then, with `NONE WRONG` or with how many were and where the first is. If the computer does not let such code run, there is a line that
says why, and the Amiga runs without. With the backup core (`m68k-rs`) there is none.

## A PowerPC

`ppc = yes` in `M68K.CFG` gives the Amiga a PowerPC, for WarpOS programs, on both boards. Its two files are Emu68's and not on the image: `powerpc-library-notes.md` section 5a.
If the stick starts from UEFI, and the computer has two cores, it runs at the same time as the 68k, on the second. Otherwise they take turns, as `ppc_thread = no` makes them always.
`jit = off` turns its native code off as well. `jit = check` checks only the 68k's.

## Starting without the stick

`Prepare-disk` in the stick's drawer `INSTALL` prepares an empty disk of the computer, from AROS or AmigaOS: `install-to-disk.md`.
By hand, from a PC's Linux, it works with any stick, and beside another system too: `install-by-hand.md`.

## Installing AmigaOS from the CD

Done once from end to end (2026-12-26): the public image, the AmigaOS 3.2 CD as `AMIGA.ISO`, a blank 4 GB NVMe
disk, UEFI on ARM64 in QEMU, with mouse and keyboard only. The result starts from the hard disk with
`AMIGA.ISO` deleted. `vm/README-USB.TXT` has the steps. What a user cannot guess:

- **HDToolBox looks for `scsi.device`** and shows an empty list, with no message. `HDToolBox nvme.device` in a
  Shell is enough. It writes its drive definitions to the current directory, so `CD RAM:` comes first: from the
  CD it fails with "write protected".
- **HDToolBox does not restart the machine** after saving. The CD's `Reboot` command does.
- **Without a `68040.library` AmigaOS 3.2 stops at each start** and then offers only its failsafe mode. The
  installer does not install one: that is its fourth choice, "Install CPU Support Libraries". Started from the CD
  it does not find the installation (it names the partition `""`), and "No" leads to the choice. Tried after a
  restart from the CD, not in the same session as the installation.
- The clock said 1 January 1978, and all installed files got that date. Since then the Amiga has the computer's
  date (`clock-protocol.md`).
- FAT partitions were not shown, though AmigaOS 3.2 has `L:CrossDOSFileSystem`: that needs a mount entry. Since then
  `DRIVERS.ROM` has `fat95`, and this stick's FAT partition is there at the start, as is that of a stick that is plugged in later
  (`boot-modules.md` §3). An ADF file from there opens with `DAControl`.

Not tried: SATA (HDToolBox with `sata.device`), x86, a start from a BIOS, the 3.3 CD.

## Evidence

- `scripts/test-public-images.sh`: the public image reaches AROS's desktop from each of the four, with the Amiga's own USB
  driver, and `hostblk` has no drive. By hand, from BIOS and from UEFI on x86 and ARM: a USB mouse opens the RAM disk's window.
- `scripts/test-usb-image.sh`: a private image is the only disk to boot from, on USB, on a stick bigger than the image.
  Kickstart starts on x86 and then on ARM from the same file, starts the drivers, and writes to the stick with its own USB driver.
  `CASE=other`: with an Amiga disk of the computer's own and no drivers, the stick's is used and the other has not changed by a byte. With
  `disk_from = any` instead the case fails, as it should. `CASE=ehci`: from a USB 2.0 controller the host serves the disk.
  `CASE=keep`: `internal_disks = no`, by QEMU's own count of writes to the computer's disks and byte by byte. `CASE=nodrivers`:
  the same with no drivers. `CASE=reach` is their counter-test.
- `scripts/test-pc.sh`: the same from a BIOS, `CASE=keep` too, and more (`docs/boot-without-uefi.md`).
- `IMAGE=FILE scripts/test-iso.sh`: a Kickstart and the AmigaOS CD copied to the public image. With `KICKSTART_ROM=cd` only the CD.
- CI builds the public one each night: `docs/nightly-images.md`.
