m68k-machine -- USB stick image
===============================

A chipset-less Amiga that starts from a USB stick, without an operating
system below it. It boots into AROS. One stick is for both of these:

* PCs with a 64-bit Intel or AMD processor and UEFI firmware
* 64-bit ARM machines with UEFI firmware. Few boards have that; one that
  starts from a boot loader of its own does not start this stick.

NOT FOR: PCs that only have a BIOS or "legacy" boot, UEFI that is 32-bit
(some small tablets), Macs with Apple's own processors.

It has only been run in virtual machines so far. Expect surprises on real
hardware, and please report them.

Write it to a stick
-------------------
EVERYTHING ON THE STICK IS LOST. Look twice that it is the stick you name.

Linux:   sudo dd if=m68k-machine-usb.img of=/dev/sdX bs=4M conv=fsync
macOS:   diskutil list
         diskutil unmountDisk /dev/diskN
         sudo dd if=m68k-machine-usb.img of=/dev/rdiskN bs=4m
Windows: a program that writes disk images, such as Rufus ("DD image" mode)

Start it
--------
* Turn off Secure Boot in the firmware's settings: these files are not signed.
* Choose the stick in the firmware's boot menu (often F12, F11, F8 or Esc).
* Turn the machine off with its power button: wait a few seconds after the
  last file has been saved.

THE MOUSE MAY NOT WORK. AROS gets keyboard and mouse from the computer's
firmware here, and not every firmware has a driver for a mouse; the one in QEMU
has none. Without a mouse there is little to do in AROS but look: firmware does
not pass on the Windows keys either, which would be the Amiga keys. With a
Kickstart, DRIVERS.ROM and an AmigaOS disk the Amiga drives USB itself, and the
mouse works, if the computer has USB 3 (xHCI). On older USB controllers the
firmware stays in charge.

Bring your own Kickstart and AmigaOS
------------------------------------
Kickstart and AmigaOS are licensed (Cloanto, Hyperion) and are not on this
image. The stick's first partition is an ordinary FAT one, which every
system can open:

* KICKSTART.ROM there is started instead of AROS's own ROM.
* DRIVERS.ROM there is a set of 68k drivers for it. If it is not on this
  image, scripts/build-driver-rom.sh in the source makes it.
* M68K.CFG is the configuration. These two lines let the Amiga drive
  USB and the disks itself, with DRIVERS.ROM and a Kickstart. An image that
  comes with DRIVERS.ROM has them:
      usb = guest
      disk = guest

KICKSTART.ROM ALONE IS NOT ENOUGH: it does not start from the AROS disk in
the second partition. It needs an AmigaOS disk (one with an RDB), or the
AmigaOS CD (below). Have the disk on the stick, by building the image with it
(scripts/build-usb-image.sh). Or use one in the same computer, WHICH IS THEN
WRITTEN TO. With disk = guest the Amiga finds it by itself; without that line,
set disk_from = any in M68K.CFG.

With disk = guest, disk_from does not count, and it is Kickstart that chooses, from all the disks it has drivers
for: the partition with the highest boot priority wins. Hold both mouse buttons
at the start for the boot menu.

Install AmigaOS from its CD
---------------------------
Copy the CD's image (an ISO file) to the first partition, next to KICKSTART.ROM
and DRIVERS.ROM, with the name AMIGA.ISO. The Amiga then starts from it, before
any hard disk.
All of it is read into memory first, which can take a while on a slow stick.
When AmigaOS is installed, delete the file, or put "iso = no" into M68K.CFG.
It needs "interactive = yes" there, as it comes. The Kickstart has to be one that
goes with the CD, for an A1200.

Disks
-----
As it comes, with AROS, the stick uses no disk but itself. WITH A KICKSTART AND
DRIVERS.ROM THE AMIGA HAS ALL THE COMPUTER'S DISKS that there is a driver for. If one of them has AmigaOS, the Amiga may start from that and write to it.
It mounts only Amiga partitions by itself, but a program such as HDToolBox can
overwrite any disk that it is told to.
To keep it away from them, take the lines disk = guest and usb = guest out of
M68K.CFG and add drivers = no. Taking out disk = guest alone does not do it. The
Amiga then has only the disk on the stick, no AmigaOS CD, and maybe no mouse. The
sure way is to unplug the disks.

Source, licences
----------------
VERSION.TXT says which build this is. Please name it when you report something.
LICENSES/DRIVERS.TXT, if it is there: the drivers' licences, and where their source is.
The machine: https://github.com/sidick/m68k-machine (MIT OR Apache-2.0).
See LICENSES/NOTICE.TXT for AROS (APL 1.1) and the other components'
licences and source.
