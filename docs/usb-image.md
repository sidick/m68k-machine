# The USB stick image

**Status:** starts in QEMU as a USB stick, 2026-12-26, the same file on x86-64 and on ARM64. Not on a real
machine yet.

```sh
scripts/build-usb-image.sh     # -> target/usb/m68k-machine-usb.img, and README.TXT
```

It is the try-it VM image (`docs/vm-image.md`) as a raw disk: AROS, about 580 MB, 35 MB with gzip. `vm/README-USB.TXT`
is for the user: how to write it to a stick, how to start it, what it does not run on.

## One image for both

UEFI firmware starts `EFI/BOOT/BOOTX64.EFI` on 64-bit PCs and `EFI/BOOT/BOOTAA64.EFI` on 64-bit ARM. Both are on the
stick, and share everything else: the Amiga side is the same 68k code.

Not covered, by choice (owner, 2026-12-26): ARM boards without UEFI. Not covered yet: PCs with only a BIOS, which may
have an image of their own: there is a trial, `docs/boot-without-uefi.md`. 32-bit UEFI and Secure Boot are not covered either.

## The first partition's type

It is "basic data", and not "EFI system" as on the VM image. macOS does not mount an EFI partition by itself, so the
user could not get at `M68K.CFG` or add a Kickstart. Firmware is to look for a FAT file system on a removable disk, whatever its type
says; QEMU's EDK2 does, on both architectures. If a real machine does not start from the stick, this is
the first thing to try: leave `--visible` out of `scripts/build-usb-image.sh`.

The backup GPT is where the image ends, and not at the end of a bigger stick. EDK2 does not mind.

## The disks of the computer

`ISO=FILE` puts the image of an AmigaOS CD on it, to start from (`docs/hostblk-protocol.md` §4a). The stick's `M68K.CFG` has `disk_from = own`: the host serves only the Amiga disk on the stick itself. Without it a whole Amiga
disk in the computer would be taken first, as is meant for the VM image, and written to. `disk_from = any` allows that.
With `own`, `KICKSTART.ROM` is looked for only on the stick as well, and not on other FAT volumes.

With `disk = guest` the Amiga has all the disks its drivers find, and Kickstart starts from the partition with the
highest boot priority, on whichever disk; the boot menu (both mouse buttons held) chooses another.

## The mouse on the AROS stick

AROS has the keyboard and mouse from firmware (`interactive.rs`). QEMU's EDK2 has no driver for a USB mouse, so there **only
the keyboard works**, and without the Amiga keys, which firmware's text input does not report: the pointer cannot be
moved at all. Firmware of real PCs may have one; not tried. AROS on this machine has no PCI
bridge, so it cannot use the drivers for Kickstart.

## With your own Kickstart and AmigaOS

```sh
KICKSTART=… HDF=… DRIVERS=nondistribution/DRIVERS.ROM scripts/build-usb-image.sh
```

makes `m68k-machine-usb-private.img`, which has licensed files and is for its owner only. With both a Kickstart and
the drivers its `M68K.CFG` has `usb = guest` and `disk = guest`, so the Amiga drives the stick, the keyboard and the mouse
itself (`docs/usb.md` section 2). On a USB controller older than xHCI, for which there is no driver, the host keeps
the stick and firmware's keyboard (`docs/usb.md`), and there may be no mouse. Both settings are needed: the stick is on the USB controller, which the host would otherwise keep.
`CONFIG=` is for another choice.

Kickstart and `DRIVERS.ROM` can also be copied to the first partition of a finished stick. Kickstart does not start from the
AROS disk, though: the screen stays dark. It needs an AmigaOS disk: on the stick, or in the computer
with `disk_from = any`.

## Evidence

- `scripts/test-usb-image.sh`: a private image is the only disk to boot from, on USB, on a stick bigger than the image.
  Kickstart starts on x86 and then on ARM from the same file, starts the drivers, and writes to the stick with its own USB driver.
- `CASE=other`: with an Amiga disk of the computer's own, the stick's is used and the other has not changed by a byte. With
  `disk_from = any` instead the case fails, as it should. `CASE=ehci`: from a USB 2.0 controller the host serves the disk.
  Both on x86 and ARM.
- The AROS image: seen on Wanderer's desktop on both (`SHOT=`, see the script).
- A finished image, opened on macOS: it is mounted by itself, and the board takes a Kickstart and
  `DRIVERS.ROM` that were copied there.
- CI builds the public one each night: `docs/nightly-images.md`.
