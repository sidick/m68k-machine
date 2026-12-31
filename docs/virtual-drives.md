# Amiga disks in the partitions of a PC's disk

An Amiga disk can share a disk with a PC's systems: one partition of the PC's table holds a whole Amiga disk, with its RDB and
its own Amiga partitions. PiStorm users know them from the SD card of Emu68, whose convention this is. Here they are called
**virtual drives**. Each is a unit of its own for HDToolBox, and AmigaOS mounts and boots from its partitions as
from any disk.

The drivers that find them are their authors', and used as they are (owner's decision, 2026-12-27): what they protect and
how they number is theirs to say, and which disk to write to is the user's.

## Which partitions

| Table | Type |
|---|---|
| MBR | `0x76` |
| GPT | `3F82EEBC-87C9-4097-8165-89D6540557C0` |

A disk can have several. In an MBR use a primary partition: `nvme.device` and Neptune take logical ones too by their documentation,
`sata.device` and `virtioblk.device` do not. The GPT type is in its usual byte order, as `sgdisk` writes it.

## Making one

On an empty disk from the Amiga, with the installer of `install-to-disk.md`. With the boot files as well, so that the computer starts from it, also beside another system: `install-by-hand.md`. Otherwise on the PC, in free space. Shrinking a partition to get some is for the PC's own tools.
AmiPart 1.1, a beta in 2026-12, makes one in an MBR too: `AmiPart DEV=nvme.device:0 ADDMBR MBRTYPE=EMU68 STARTCYL=... ENDCYL=END`.

- Linux, GPT: `sudo sgdisk -n 0:0:+8G -t 0:3F82EEBC-87C9-4097-8165-89D6540557C0 /dev/sdX`
- Linux, MBR: `echo ",8G,76" | sudo sfdisk --append /dev/sdX`
- Windows, in `diskpart` after `select disk N`: `create partition primary size=8192 id=76` with an MBR, with a GPT
  `id=3F82EEBC-87C9-4097-8165-89D6540557C0` instead. **Not tried here.**

The two for Linux were run on disk images, and wrote the type that the drivers look for. Then start the Amiga, partition the virtual drive with
HDToolBox, restart, and format the new partitions.

## Which device and unit

HDToolBox takes the device's name: `HDToolBox nvmevd.device` in a Shell (after `CD RAM:` when started from the CD, `docs/usb-image.md`).

| Disk on | Whole disk | Virtual drives |
|---|---|---|
| NVMe | `nvme.device` 0, 1, ... | `nvmevd.device`: disk × 10 + 0 to 9 |
| USB (Neptune) | `usbscsi.device` 0, 1, ... | `usbscsivd.device`: disk × 10 + 0 to 9 |
| SATA | `sata.device` | `sata.device`: the units after their disk's |
| Virtio | `virtioblk.device` | `virtioblk.device`: the units after their disk's |

With SATA and virtio all are counted in one row: a disk with two virtual drives is unit 0, they are 1 and 2, and the next disk is 3. So **a new
virtual drive moves the numbers of the disks after it**. Look at the size in HDToolBox before saving. Volumes are not affected, as
the drivers mount them anew at each start.

## What can go wrong

**HDToolBox on the whole disk's unit overwrites the PC's partition table, and with it the way to all its partitions.** No driver prevents that:

| Through the whole disk's unit | the virtual drives | the partition table | the rest |
|---|---|---|---|
| `nvme.device` 1.10, Neptune 6.5 | write protected | writable | writable |
| `sata.device` 1.0.0, `virtioblk.device` `057c14c` | writable | writable | writable |

That is also what lets an old PC disk be made an Amiga one. With `sgdisk --backup=FILE /dev/sdX` or `sfdisk --dump /dev/sdX >FILE` on
the PC first, the table can be brought back. A virtual drive's own unit cannot reach past its partition.

## When the host serves the disk

With `disk = writable` the `hostblk` card has one disk: a whole Amiga disk if there is one, else the first partition with an RDB,
of any type, for the board looks for the RDB (`docs/storage.md`). It gives the Amiga that partition only, so the rest of the disk is out of reach.

## Evidence

`scripts/test-q35-virtual-drives.sh`, 2026-12-27, passed on x86 (all four drivers) and ARM (all but `sata.device`, which finds no disk there,
`docs/boot-modules.md` section 5): each driver with an MBR and a GPT disk, a PC partition and two virtual drives on each. All 16 volumes
mount by themselves, a file is copied on each and is the same on the host, no unit writes past its partition, and the tables above are what
was seen, in the drivers' answers and in the images.

Not tried: a real disk, HDToolBox itself on a virtual drive, logical partitions, more than two on a disk, and booting from one with
each driver. The try-it VM image boots from one (`docs/vm-image.md`), and the USB stick has one (`docs/usb-image.md`).
