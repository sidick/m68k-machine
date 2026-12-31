# Setting up a disk by hand, and beside another system

**Status:** the Linux commands run as they are here, in QEMU, 2026-12-31. The steps for Windows are not tried, and nothing yet on a real computer.

The installer on the live Workbench (`install-to-disk.md`) takes only empty disks and gives them an MBR. This is the same by hand, with the
tools of a PC: for a disk with a GPT, which AmiPart cannot make, for a computer that keeps its other system, or to see each step.

**Have a backup.** These commands write to the disk that they are told to, and ask nothing.

## What the computer needs

Two partitions, on a disk with a GPT or an MBR, in any place on it:

| | Boot partition | The Amiga's drive |
|---|---|---|
| Format | FAT32 | none: the Amiga sees a whole disk in it, and partitions that (`virtual-drives.md`) |
| Size | 300 MB; more by the size of a CD's image, if one is to stay there | as you like, at most 2 TB with an MBR |
| GPT type | `EF00` (EFI System), or `0700` (Basic data) beside another system | `3F82EEBC-87C9-4097-8165-89D6540557C0` |
| MBR type | `0C`, active | `76`, a primary partition |

Everything on the stick's first partition goes to the boot partition. The board looks for `KICKSTART.ROM`, `DRIVERS.ROM` and `M68K.CFG` at the
top of the partition that it was started from, so with one of its own nothing is changed in the other system's.

**Secure Boot has to be off**, as the files are not signed. Look first whether the other system minds: with Windows and BitLocker have
the recovery key at hand, as Windows may ask for it after such a change.

## From Linux

As it is on the computer, or from a live system on a stick of its own. It needs `sgdisk` (package `gdisk` or `gptfdisk`), `mkfs.fat` (`dosfstools`),
and `efibootmgr` for the menu. Find the names of the disks:

```sh
lsblk -o NAME,SIZE,TYPE,FSTYPE,PARTLABEL,LABEL,MODEL
```

The commands below use these. **Look twice at `DISK`.** The partitions of `/dev/sda` are `/dev/sda1` and so on, those of `/dev/nvme0n1` are
`/dev/nvme0n1p1`.

```sh
DISK=/dev/nvme0n1       # the disk to put it on
STICK=/dev/sdb1         # the first partition of the m68k-machine stick
```

### 1a. Partitions beside another system, in a GPT

There has to be free space that is in no partition. Windows makes some in Disk Management ("Shrink Volume"), Linux with GParted, for one. This adds two partitions in the biggest
free space and leaves the others as they are. The first line saves the table, to be brought back with `sgdisk --load-backup=`. Keep that file on another disk.

<!-- test: gpt-beside -->
```sh
sudo sgdisk --backup=gpt-before.bin $DISK
sudo sgdisk -n 0:0:+300M -t 0:0700 -c 0:M68KHD $DISK
sudo sgdisk -n 0:0:+8G -t 0:3F82EEBC-87C9-4097-8165-89D6540557C0 -c 0:Amiga $DISK
```

`+8G` is the size of the Amiga's drive. `0` in place of `+8G` takes all of that free space.

### 1b. A disk of its own, with a GPT

**All that is on the disk is lost.** The first partition is only for a PC without UEFI, and does no harm elsewhere.

<!-- test: gpt-whole -->
```sh
sudo sgdisk --zap-all $DISK
sudo sgdisk -n 1:0:+1M -t 1:EF02 -c 1:BIOS $DISK
sudo sgdisk -n 2:0:+300M -t 2:EF00 -c 2:M68KHD $DISK
sudo sgdisk -n 3:0:0 -t 3:3F82EEBC-87C9-4097-8165-89D6540557C0 -c 3:Amiga $DISK
```

### 1c. A disk of its own, with an MBR

What the installer makes, for a disk of up to 2 TB. **All that is on the disk is lost.**

<!-- test: mbr-whole -->
```sh
sudo wipefs -a $DISK
printf 'label: dos\nstart=2048, size=300M, type=c, bootable\ntype=76\n' | sudo sfdisk $DISK
```

### 2. The files

Look with `lsblk` again which partitions are the new ones, by size and name:

```sh
BOOT=/dev/nvme0n1p5     # the new one of 300 MB
AMIGA=/dev/nvme0n1p6    # the new one behind it
```

<!-- test: files -->
```sh
sudo mkfs.fat -F 32 -n M68KHD $BOOT
sudo dd if=/dev/zero of=$AMIGA bs=1M count=16 conv=fsync
sudo mkdir -p /mnt/stick /mnt/m68khd
sudo mount -o ro $STICK /mnt/stick
sudo mount $BOOT /mnt/m68khd
sudo cp -r /mnt/stick/. /mnt/m68khd/
sudo umount /mnt/m68khd /mnt/stick
```

The line with `dd` makes sure that no Amiga disk that was in that place before comes back. If `AMIGA.ISO` on the stick is too big for the partition, leave it out: once there
is a `KICKSTART.ROM`, only a start from the CD needs it.

### 3a. A line in the computer's boot menu (UEFI)

A disk of its own may need none: most firmware offers a disk that has `EFI/BOOT/BOOTX64.EFI` by itself. Beside another system:

```sh
PART=5                  # the number of the boot partition: 5 of /dev/nvme0n1p5
```

<!-- test: menu -->
```sh
ORDER=$(efibootmgr | sed -n 's/^BootOrder: //p')
sudo efibootmgr --create-only --disk $DISK --part $PART --label "m68k Machine" --loader '\EFI\BOOT\BOOTX64.EFI'
NEW=$(efibootmgr | sed -n 's/^Boot\([0-9A-F]*\).*m68k Machine.*/\1/p')
sudo efibootmgr --bootorder $ORDER,$NEW
```

It is the last in the order, so the computer starts what it did before, and the Amiga when it is chosen in the firmware's boot menu (often F12, F11, F8 or
Esc). `sudo efibootmgr --bootnext $NEW` does it for the next start only. On ARM the file is `BOOTAA64.EFI`.

### 3b. Or a line in GRUB's menu

For a Linux that starts with GRUB, from UEFI. At the end of `/etc/grub.d/40_custom`, and then `sudo update-grub`, or `sudo grub2-mkconfig -o /boot/grub2/grub.cfg`:

<!-- test: grub -->
```
menuentry "m68k Machine" {
    insmod part_gpt
    insmod fat
    insmod chain
    search --no-floppy --label M68KHD --set=root
    chainloader /EFI/BOOT/BOOTX64.EFI
}
```

Many distributions show the menu only while Shift or Esc is held.

### 3c. A PC with only a BIOS

For a disk of its own, from 1b or 1c. Limine starts it, whose program for this has to be of the same version as the files on the stick, 12.12.0: get
[limine-binary.tar.xz](https://github.com/Limine-Bootloader/Limine/releases/download/v12.12.0/limine-binary.tar.xz), unpack it, type `make` there, and

<!-- test: bios -->
```sh
sudo ./limine bios-install $DISK
```

**Not beside another system on the same disk:** this replaces what starts that one from a BIOS. Use a second disk there, and the BIOS's boot menu.

## From Windows

**Not tried.** Make free space in Disk Management, and then in a Terminal as administrator, `diskpart`. `list disk` shows the numbers. For a disk with a GPT:

```
select disk N
create partition primary size=300
format fs=fat32 label=M68KHD quick
assign letter=M
create partition primary size=8192 id=3F82EEBC-87C9-4097-8165-89D6540557C0
```

On an MBR it is `id=76` in the last line. Do not let Windows format the Amiga's partition if it offers to. Copy everything from the stick's drive `M68K` to `M:`. For a line in the firmware's menu,
in a Command Prompt as administrator, with the identifier in braces that the first command answers:

```
bcdedit /copy {bootmgr} /d "m68k Machine"
bcdedit /set {IDENTIFIER} device partition=M:
bcdedit /set {IDENTIFIER} path \EFI\BOOT\BOOTX64.EFI
```

## The Amiga's drive

Start the computer from the new partition, with the stick still in it: the Amiga's drive is empty, so the live Workbench or the CD
comes from the stick. The drive is then `nvmevd.device` 0, `usbscsivd.device` 0, or with SATA the unit after its disk's; the table is in `virtual-drives.md`. Partition it there with HDToolBox
or AmiPart, and install AmigaOS from its CD (`usb-image.md`), or copy the live Workbench: `Copy SYS: Workbench: ALL CLONE`. From then on it starts without the stick.

**Beside another system, take care in HDToolBox and AmiPart:**

- `nvme.device`, `usbscsi.device` and the first of the two units with SATA are the **whole disk**. An RDB saved there destroys the table with the other system's partitions, and nothing prevents that.
  The size tells them apart.
- The Amiga can write to all disks of the computer. FAT partitions on NVMe and USB have icons on the Workbench. With `nvme.device` those of type `EF00` had none, so the other
  system's EFI partition was not in reach there, nor is the Amiga's own from 1b. With type `0700` or in an MBR it is there, as `M68KHD`.
- `internal_disks = no` in `M68K.CFG` hides the computer's own disks from the Amiga. It is for the stick: with this setting it would not see its own drive on them either.
- Do not let the other system hibernate, nor Windows its "Fast Startup", if you change files on a FAT partition that both use.

## Taking it away again

**The Amiga's files are lost.** `efibootmgr` shows the line's number, and `PART` is the boot partition as in 3a, with the Amiga's right behind it. Look with `lsblk` that they are still those.

```sh
NUMBER=0007             # of the line "m68k Machine"
```

<!-- test: away -->
```sh
sudo efibootmgr --delete-bootnum --bootnum $NUMBER
sudo sgdisk -d $PART -d $((PART + 1)) $DISK
```

Take the lines out of GRUB's menu too, if they are there.

## Evidence

`scripts/test-install-by-hand.sh` takes the commands with a mark from this document and runs them in a small Linux on a virtual PC. Then the Amiga starts from what they made, with the stick:
its drive is there and empty, the test partitions it and copies Workbench there; and then it starts without the stick. Passed 2026-12-31:

| | UEFI | BIOS |
|---|---|---|
| Beside a Linux with GRUB, GPT | NVMe, SATA | |
| A disk of its own, GPT | NVMe | NVMe, SATA |
| A disk of its own, MBR | NVMe | SATA |

Beside Linux it starts from the firmware's menu and from GRUB's. The Linux starts by itself as before, also after the Amiga has written to the disk; its file systems and the partition table have no errors, and its
files are the same by checksum. At the end the last section takes it all away.

In that test `sudo` does nothing, being root already; `limine` ran on the disk's image; and GRUB's lines go into its `grub.cfg` directly. Not tried: Windows, `update-grub`, Limine's `make`, USB disks, ARM,
and more than one other system.
