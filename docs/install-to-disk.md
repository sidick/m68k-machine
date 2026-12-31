# Preparing a disk of the computer from the live Workbench

**Status:** works in QEMU, 2026-12-30, and on a real x86-64 processor in a VM, 2026-12-31. Not on a real computer yet.

For a disk with a GPT, a computer that keeps its other system, or without an installer: `install-by-hand.md`.

The stick starts the computer and has a Workbench on it (`usb-image.md`). `Install-to-disk`, in the drawer `Install` of that Workbench, makes
the computer start without the stick. It does two things, on a disk with nothing on it:

1. A FAT32 partition of 255 MB with a copy of the stick's boot files: for UEFI, for a BIOS, the Kickstart, `DRIVERS.ROM` and `M68K.CFG`.
2. Behind it a virtual drive for the Amiga (`virtual-drives.md`), **empty**. Its size is the user's choice: the rest of the disk, or so many
   gigabytes. What is left over stays free.

It ends there, by the owner's decision (2026-12-30): how the Amiga's drive is partitioned, and what goes on it, is the user's. After a restart it is
the unit that the installer names at the end, `nvmevd.device` 0 for instance. AmiPart is in the same drawer for it. AmigaOS then
comes from its CD, or by copying the live Workbench: `Copy SYS: Workbench: ALL CLONE`.

The layout is the stick's own (`usb-image.md`), so what starts from one starts from the other.

## Making such a stick

```sh
scripts/fetch-amipart.sh
scripts/patch-install-hdf.sh            # nondistribution/m68k-machine-install.hdf
KICKSTART=… HDF=nondistribution/m68k-machine-install.hdf DRIVERS=nondistribution/DRIVERS.ROM scripts/build-usb-image.sh
```

It has AmigaOS and a Kickstart on it, so it is the user's own and not to be given away. The public image has AROS and no installer:
these scripts need Commodore's Installer and ARexx, and have not been tried with AROS.

## Which disks it takes

**Only empty ones, and there is no way to override that** (owner's decision, 2026-12-30). A disk with an MBR, a GPT, an RDB or a FAT file system
is not offered. AmiPart's `INFO` has to give the answer for an empty disk and nothing else: an error, or a line that is not known, counts as
"not empty". AmiPart gives that same answer for a disk that it cannot read, with a GPT in sectors of 4096 bytes for instance, so `DiskCheck` looks
too: the disk has to have sectors of 512 bytes, be readable, and have no table in its first 64 sectors. Both are done again right before the first write. Whoever wants to use such a disk erases it first, with AmiPart for one.

- **A disk that is used whole, without any table,** by Linux with ext4 or LUKS for instance, looks empty to AmiPart. The help text says so, and
  the last question names the disk.
- `sata.device` and `virtioblk.device` show a virtual drive as one more disk, after its own and with the same model name. An empty one
  is not offered: a unit with the name of the disk before it, which has partitions, and smaller than it. A real second disk of the same
  model that is smaller would be left out as well; with virtio all have the same name.
- Sectors of 512 bytes, as `BOOT.IMG` and AmiPart need them. Most NVMe disks can be set to either size, by tools on a PC.
- At least 768 MB, and at most 8 are offered. `internal_disks = no` hides the computer's disks from the Amiga, and so from this.

## How it works

- `m68k/installer/Install-to-disk` is the Installer script: the questions. `DiskWork.rexx` beside it does the work, and answers with variables in
  `ENV:` (`M68KI_…`). `SYS:Install/Log` has each command and its answer.
- `DiskCheck` (`diskcheck.c`, `scripts/build-diskcheck.sh`) is a small program of our own for what AmiPart does not tell.
- AmiPart (John Hertell, MIT) does all that touches the tables. It has to be 1.1, for the partition type `0x76`: a beta for now, fetched as its
  author built it, by checksum.
- `INSTALL/BOOT.IMG` on the stick's FAT partition is the first 2 MB of a prepared disk: the MBR, Limine's boot code for a BIOS, and an
  empty FAT32. `scripts/build-usb-image.sh` makes it, and `AmiPart IMAGEIN` writes it. The rest of a disk does not matter, so it is the same for all sizes.
- `DiskCheck CLEAR` writes 9 MB of zeros where the Amiga's drive will start, which is the next cylinder: up to 8 MB further on. Erasing a disk's MBR leaves the RDB of an earlier Amiga drive in that place, and it
  would come back with the partition.
- `AmiPart ADDMBR` adds the partition for the Amiga. It counts in cylinders, whose size depends on the driver (4 MB, 504 KB), so the first one is read from `INFO`.
- The new FAT partition is mounted from the whole disk with a mount entry of its own, as only `nvme.device` and Neptune show FAT by themselves. Its name there is `M68K_`
  with the driver's first letter and the unit. It stays until the restart, and until then the same disk is not prepared again, nor another one of `sata.device` or
  `virtioblk.device`: the new drive changes the numbers of the units behind it. All files but
  `*.ISO` are copied, and then compared by name and size.

A combined table, with the RDB in block 1 beside the MBR, would do without a partition for the Amiga. It is where Limine's boot code is.

## Known limits

- **All disks prepared from one stick have the same disk signature** in their MBR, and the same FAT serial number. Windows takes a second disk
  with a signature that it knows offline.
- An MBR reaches 2 TB, and `nvme.device` shows no more of a bigger disk: with 4 TB, "the rest" ended there. Not tried with the other drivers.
- `KICKSTART.ROM` has to be on the stick's first partition. A computer with UEFI puts it there by itself when it starts from `AMIGA.ISO`; one with a BIOS does not.
- `M68K.CFG` is copied as it is. If it has an `iso` line for a CD that is only on the stick, change it on the disk.
- With both the stick and the prepared disk in the computer, the firmware chooses which one starts, and Kickstart takes the Amiga partition with
  the highest boot priority, wherever it is. So take the stick out once AmigaOS is on the disk.

## Evidence

- `scripts/test-install.sh`: from a USB stick, a blank 6 GB disk is prepared, and after the restart its drive is there, empty, and not offered as a disk. The
  test partitions it, copies Workbench there, takes the stick out, and AmigaOS starts from the disk. The partition table is read by something else, and the boot files are
  the same byte for byte. passed with NVMe, SATA, virtio and USB disks, started at the end from UEFI (all four) and a BIOS (NVMe, SATA).
  `CASE=refuse`: disks with an MBR, a GPT, an RDB, FAT, and a GPT in sectors of 4096 bytes are refused, and have not changed by a byte. The blank disk has an old
  RDB where the new drive starts, which has to be gone.
- By hand, with mouse: the Installer from its icon, two empty disks offered and the stick not, 19 of 20 GB chosen on the second, that size found in the partition table,
  and the restart. A second disk on another driver after the first, without one. With "Pretend to Install", which the icon turns off, nothing is written.
- `scripts/test-proxmox-install.sh`: `DiskWork.rexx`, without the questions, on a real x86-64 processor in a VM, 2026-12-31. From a USB stick, started from UEFI and from a BIOS, a blank SATA disk is prepared, and
  the VM then starts from it without the stick, from UEFI and from a BIOS. The disk is made for the test and deleted.
- `ARCH=aarch64 scripts/test-install.sh`: the same on an ARM machine in QEMU, 2026-12-31, with NVMe (also with a size chosen), virtio and USB disks, and `CASE=refuse`. Not SATA: `sata.device` finds
  no disk there (`docs/boot-modules.md` section 5). It first needed a fix in the board (`docs/pcie-library.md` §14.5): without any 32-bit PCI card, the Amiga reached no card and so no disk.
- Not tried: a real computer, more than one stick.
