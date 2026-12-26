m68k-machine -- stick for PCs, BIOS and UEFI (a trial)
======================================================

A chipset-less Amiga that starts from a USB stick, with nothing below it. For
PCs with a 64-bit Intel or AMD processor, with UEFI or only a BIOS.

It needs a KICKSTART.ROM, which is licensed (Cloanto, Hyperion) and not on the image that is
for download: copy yours, for an A1200, to the stick's first partition. That is an ordinary
FAT one. The names count, and have to be as they are written here.

A STICK WITH YOUR KICKSTART OR YOUR AMIGA DISK ON IT IS YOURS ONLY. DO NOT GIVE IT TO ANYONE.

It has only been run in virtual machines so far.

Write it to a stick (EVERYTHING ON THAT IS LOST)
------------------------------------------------
Linux:   sudo dd if=m68k-machine-pc.img of=/dev/sdX bs=4M conv=fsync
macOS:   diskutil list
         diskutil unmountDisk /dev/diskN
         sudo dd if=m68k-machine-pc.img of=/dev/rdiskN bs=4m
Windows: a program that writes disk images, such as Rufus ("DD image" mode)

Start it
--------
* Turn off Secure Boot in the PC's settings: these files are not signed.
* Choose the stick in the PC's boot menu (often F12, F11, F8 or Esc).
* The PC writes what it finds on the screen, and then the Amiga starts. If it
  stops with text on the screen, a photo of that says why.

What the Amiga needs from the PC
--------------------------------
Its own drivers run everything: SATA disks (AHCI), NVMe, USB 3 (xHCI), PS/2.
There is none for IDE disks nor for USB 1 and 2 controllers. The stick has to be
on a USB 3 (xHCI) controller for the Amiga to find its disk on it.

THE AMIGA CAN REACH THE PC'S OWN DISKS. It starts from the Amiga partition with
the highest boot priority, on whichever disk; hold both mouse buttons at the
start for the boot menu. It mounts only Amiga partitions by itself, but a
program such as HDToolBox can overwrite any disk that it is told to.

Install AmigaOS from its CD
---------------------------
Copy the CD's image (an ISO file) to the first partition, next to KICKSTART.ROM,
with the name AMIGA.ISO. The Amiga then starts from it, before any hard disk.
All of it is read into memory first, which can take a while on a slow stick.
When AmigaOS is installed, delete the file, or put "iso = no" into M68K.CFG.
The Kickstart has to be one that goes with the CD, for an A1200.

The files
---------
The first partition is an ordinary FAT one. KICKSTART.ROM, DRIVERS.ROM and
M68K.CFG (the settings) there can be replaced.

VERSION.TXT says which build this is. Please name it when you report something.

https://github.com/sidick/m68k-machine (MIT OR Apache-2.0). The boot loader is
Limine, and the drivers in DRIVERS.ROM are others' work: LICENSES has their licences and
says where the source is.
