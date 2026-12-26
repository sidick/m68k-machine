m68k-machine -- USB stick image
===============================

A chipset-less Amiga that starts from a USB stick, without an operating
system below it. It starts AROS as it is, and AmigaOS with the image of
your own CD. The same stick is for all of these:

* PCs with a 64-bit Intel or AMD processor, with UEFI or only a BIOS
* 64-bit ARM machines with UEFI firmware. Few boards have that; one that
  starts from a boot loader of its own does not start this stick.

NOT FOR: Macs with Apple's own processors, PCs with a 32-bit processor.

It has only been run in virtual machines so far. Expect surprises on real
hardware, and please report them.

THE AMIGA CAN REACH THE COMPUTER'S OWN DISKS: see "Disks" below. The sure way
to protect them is to unplug them.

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
* Turn off Secure Boot in the computer's settings: these files are not signed.
* Choose the stick in the computer's boot menu (often F12, F11, F8 or Esc). If
  it is there twice, with and without UEFI, take the one with UEFI first.
* The screen fills with text, and then the Amiga starts. If it stops with
  text on the screen, a photo of that says why.
* Turn the computer off with its power button: wait a few seconds after the
  last file has been saved.

What the Amiga needs from the computer
--------------------------------------
In this file "only a BIOS" also means a 64-bit PC whose UEFI is a 32-bit one, as
some small tablets have: it starts in the same way.

Its own drivers run everything: SATA disks (AHCI), NVMe, USB 3 (xHCI). There is
none for IDE disks nor for USB 1 and 2 controllers. So have the stick, the keyboard and
the mouse on a computer with USB 3. A PS/2 keyboard and mouse work on a PC that starts from its BIOS.

With older USB controllers a computer with UEFI still starts from the stick and
has a keyboard, but maybe no mouse. A PC with only a BIOS then finds no disk.

Start AmigaOS from your own CD
------------------------------
AmigaOS and Kickstart are licensed (Hyperion, Cloanto) and are not on this
image. You need the image of an AmigaOS 3.2 or 3.3 CD (an ISO file):

1. Open the stick's first partition. It is an ordinary FAT one, which every
   system can open.
2. Copy the CD's image there, with the name AMIGA.ISO.

That is all. The Amiga then starts from the CD, before any hard disk, with the
Kickstart for the A1200 that is on the CD. All of the CD is read into memory
first, which can take a while on a slow stick.

When AmigaOS is installed, put "iso = no" into M68K.CFG. The Amiga then starts
from the hard disk, still with the Kickstart from AMIGA.ISO, so leave that there.

To have another Kickstart, copy it there as KICKSTART.ROM: that goes first. It
has to be one for an A1200, and one that goes with the CD. A computer with UEFI
makes this file by itself, from the CD, at the first start. AMIGA.ISO can be
deleted once it is there. DELETE KICKSTART.ROM IF YOU CHANGE TO ANOTHER CD, or
the old one stays in use.

A Kickstart does not start from the AROS disk in the second partition. It needs
the CD, or a disk with AmigaOS in the computer.

A STICK WITH YOUR CD, KICKSTART OR AMIGA DISK ON IT IS YOURS ONLY. DO NOT GIVE
IT TO ANYONE.

Floppy disks
------------
There is no floppy drive here, but AmigaOS 3.2 and later can use the image of a
floppy (an ADF file) as a disk by itself. With the file in reach of the Amiga,
in a Shell:   DAControl LOAD name.adf
A way to bring ADF files over is a second USB stick: AmigaOS 3.2 has a file
system for the FAT ones that PCs use. (Not tried on this machine yet.)

Disks
-----
THE AMIGA HAS ALL THE COMPUTER'S DISKS that there is a driver for, with AROS and with
AmigaOS. It starts from the Amiga partition with the highest boot priority, on
whichever disk, and writes to it. If the computer has an Amiga disk, that
comes before the AROS on the stick. It mounts only Amiga partitions by itself, but
a program such as HDToolBox can overwrite any disk that it is told to. In
AmigaOS, hold both mouse buttons at the start for the boot menu.

To keep it away from them on a computer with UEFI, take the lines usb = guest and
disk = guest out of M68K.CFG and add drivers = no. Taking out disk = guest
alone does not do it. The Amiga then has only the disk on the stick, no AmigaOS
CD, and maybe no mouse. On a PC with only a BIOS there is no such setting.
The sure way is to unplug the disks.

The other files
---------------
M68K.CFG has the settings, and says what they do. DRIVERS.ROM is the Amiga's
drivers. If it is not there, scripts/build-driver-rom.sh in the source makes
it. VERSION.TXT says which build this is: please name it when you report
something.

Source, licences
----------------
The machine: https://github.com/sidick/m68k-machine (MIT OR Apache-2.0).
LICENSES/DRIVERS.TXT, if it is there: the drivers' licences, and where their source is.
See LICENSES/NOTICE.TXT for AROS (APL 1.1) and the other components'
licences and source. PCs with only a BIOS are started by Limine (LICENSES/LIMINE.TXT).
