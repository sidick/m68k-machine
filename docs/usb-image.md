# The USB stick image

**Status:** starts in QEMU as a USB stick, 2026-12-26, the same file on x86-64 from a BIOS and from UEFI, and on ARM64.
Not on a real machine yet.

```sh
PARTS=target/nightly-parts scripts/build-usb-image.sh   # for everybody, after scripts/fetch-nightly-parts.sh
KICKSTART=… HDF=… DRIVERS=nondistribution/DRIVERS.ROM scripts/build-usb-image.sh   # your own; not to be given away
```

The result is `target/usb/m68k-machine-usb.img`, or `…-usb-private.img` with files of your own. `vm/README-USB.TXT` is for
the user: how to write it to a stick, how to start it, what it does not run on.

## One image for all

The owner's wish (2026-12-26): one image, and the same thing to see and do on every computer. It starts AROS as it is, and AmigaOS once
`KICKSTART.ROM` and `AMIGA.ISO` have been copied to the first partition.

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

## The disks of the computer

The Amiga has all the disks its drivers find, and starts from the partition with the
highest boot priority, on whichever disk. The AROS partition has -5, so a disk with AmigaOS, which has 0 as a rule, goes first.
That holds for AROS's ROM too: in a computer with an Amiga disk, AROS starts from that one. With Kickstart, the boot menu (both
mouse buttons held) chooses another.

`disk_from = own` in `M68K.CFG` is for a disk that the host serves: only the one on the stick itself. `KICKSTART.ROM` is then looked
for only on the stick as well. `disk_from = any` takes a whole Amiga disk in the computer first. In that file the last line
for `disk` counts, so `disk = guest` has to come after `disk = writable`.

Kickstart does not start from the AROS disk: the screen stays dark. It needs the CD, or an AmigaOS disk.

## Evidence

- `scripts/test-public-images.sh`: the public image reaches AROS's desktop from each of the four, with the Amiga's own USB
  driver, and `hostblk` has no drive. By hand, from BIOS and from UEFI on x86 and ARM: a USB mouse opens the RAM disk's window.
- `scripts/test-usb-image.sh`: a private image is the only disk to boot from, on USB, on a stick bigger than the image.
  Kickstart starts on x86 and then on ARM from the same file, starts the drivers, and writes to the stick with its own USB driver.
  `CASE=other`: with an Amiga disk of the computer's own and no drivers, the stick's is used and the other has not changed by a byte. With
  `disk_from = any` instead the case fails, as it should. `CASE=ehci`: from a USB 2.0 controller the host serves the disk.
- `scripts/test-pc.sh`: the same from a BIOS, and more (`docs/boot-without-uefi.md`).
- `IMAGE=FILE scripts/test-iso.sh`: a Kickstart and the AmigaOS CD copied to the public image.
- CI builds the public one each night: `docs/nightly-images.md`.
