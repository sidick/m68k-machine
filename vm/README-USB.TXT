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

THE AMIGA CAN REACH THE COMPUTER'S OWN DISKS. See "Keep it away from them" below
before the first start. The sure way to protect them is to unplug them.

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

When AmigaOS is installed (next section), put "iso = no" into M68K.CFG. The
Amiga then starts from the hard disk, still with the Kickstart from AMIGA.ISO,
so leave that there.

To have another Kickstart, copy it there as KICKSTART.ROM: that goes first. It
has to be one for an A1200, and one that goes with the CD. A computer with UEFI
makes this file by itself, from the CD, at the first start. AMIGA.ISO can be
deleted once it is there. DELETE KICKSTART.ROM IF YOU CHANGE TO ANOTHER CD, or
the old one stays in use.

A Kickstart does not start from the AROS disk in the second partition. It needs
the CD, or a disk with AmigaOS in the computer.

A STICK WITH YOUR CD, KICKSTART OR AMIGA DISK ON IT IS YOURS ONLY. DO NOT GIVE
IT TO ANYONE.

Workbench 3.1 with OpenKick, a free Kickstart
---------------------------------------------
OpenKick takes the place of Kickstart 3.1. It is somebody else's project, and not
on this stick: https://github.com/lainejones/OpenKick

It is only the Kickstart. You also need YOUR OWN WORKBENCH 3.1, ready to start
on a disk in the computer or on USB, with an Amiga partition table (RDB): made on
an Amiga or in an emulator, for instance. It cannot be installed from here,
as 3.1 comes on floppies. AmigaOS 3.2 and 3.3 do not run on OpenKick.

1. From OpenKick's releases page get the zip file, and out of it
   OpenKick-a1200.rom. Take 1.0.3 or later.
2. Copy it to the stick's first partition, with the name KICKSTART.ROM. If there
   is one already, keep that somewhere else.
3. If AMIGA.ISO is there, put "iso = no" into M68K.CFG, or the Amiga starts
   from that CD.

The Amiga then starts Workbench 3.1 from that disk. If it finds none, there is only an
empty window with "1>", from the AROS disk on this stick: OpenKick cannot start AROS's
desktop.

To have AROS again, delete KICKSTART.ROM (and AMIGA.ISO, if it is there), and unplug
the Workbench disk: AROS would start from that one too. For a disk inside the
computer "internal_disks = no" does it as well, see "Keep it away from them".

Tried in virtual machines with 1.0.3: PCs with UEFI and with only a BIOS, and ARM.

Install AmigaOS 3.2 on a hard disk
----------------------------------
EVERYTHING ON THAT DISK IS LOST. Unplug the disks that you want to keep.

Partition it. The CD's HDToolBox looks for scsi.device, which is not here, and
then shows an empty list. It has to be told the name of the disk's driver:

    nvme.device        NVMe
    sata.device        SATA
    virtioblk.device   the virtio disk of a virtual machine
    usbscsi.device     USB. This stick is one of those: take care.

1. Open the CD, then its Install drawer. Double-click CopyToRAMandRun_HDToolBox.
   Its list is empty: click Exit. The program is in the RAM disk now.
2. Double-click Shell, and type, with your driver's name:
       CD RAM:
       HDToolBox nvme.device
   Without the first line it cannot save the drive's definition.
3. Click the disk, then Change Drive Type, Define New, Read Configuration,
   Continue, Ok, and Ok again.
4. Click Partition Drive. It proposes two partitions, the first one to start
   from. Change them if you like, and click Ok.
5. Click Save Changes to Drive, then Exit. Type   Reboot   in the Shell.
6. The new partitions have icons now. Click the first one, and choose Format
   disk in the Icons menu (right mouse button). Name it, and click Quick Format.

Install:

7. Open the CD's Install drawer again and double-click StartHere. Then open the
   Install3.2 disk, its Install drawer, and your language.
8. Choose Install Release 3.2, and the partition that you have formatted. AROS
   in that list is the one on this stick.
9. NOT YET DONE: start the installer once more and choose Install CPU Support
   Libraries. It asks if AmigaOS is in the partition "": click No, and choose
   yours. The CPU card is Other. Without this AmigaOS stops at each start with
   a message about a missing CPU library.
10. Turn the computer off, and put "iso = no" into M68K.CFG.

Start without this stick
------------------------
Prepare-disk makes an EMPTY disk of the computer start the Amiga by itself. It
takes no disk that has partitions or an Amiga drive on it. A disk that another
system uses as a whole, without partitions, can look empty: read the disk's name
before you answer. Nothing but virtual machines has been tried so far.

1. Open the icon M68K, its drawer INSTALL, and Prepare-disk. It lists the empty
   disks, and asks how large the Amiga's drive is to be, or for all the rest.
   It makes a boot partition with a copy of this stick's files, and an empty
   drive for the Amiga. At the end it names that drive: note it down, for
   instance   nvmevd.device unit 0
2. Restart the Amiga, with the stick still in.
3. Partition the new drive with AmiPart, which is in INSTALL too. LOOK TWICE that
   it is the drive with the name you have noted, and its size.

To have AROS on it: choose Quick Setup in AmiPart. That makes one partition of the
whole drive, DH1, ready for use. COPY AROS BEFORE YOU RESTART, as the Amiga
would start from the empty DH1 instead of the stick. Open a Shell (right
Amiga key and W) and type:
    Copy SYS: DH1: ALL CLONE
It takes some minutes. Wait 15 seconds after it, turn the computer off, and take
the stick out.

To have AmigaOS on it: install it as above, on that drive. KICKSTART.ROM has to be
on this stick before Prepare-disk copies it (a computer with UEFI makes it from
AMIGA.ISO by itself). The CD's image is not copied to the disk.

A larger desktop
----------------
AmigaOS starts with the picture of an Amiga's own chips, in the middle of the
screen. The machine has a graphics board too, for the display's full size and up to
16 million colours. AmigaOS needs Picasso96 for it, which is not on this
stick. The free 2.1b from Aminet and the newer 3.6.2 both work. With Picasso96
installed (for any card, as this one is not in its list):

1. Copy rtgboard.card from this stick's RTGBOARD drawer to LIBS:Picasso96.
2. In DEVS:Monitors, copy the monitor that Picasso96 has installed, as rtgboard.
   In a Shell, if yours is named PicassoIV:
       Copy DEVS:Monitors/PicassoIV DEVS:Monitors/rtgboard
3. Copy rtgboard.info from RTGBOARD to DEVS:Monitors, and restart.
4. Choose one of the rtgboard modes in the ScreenMode preferences.

Programs that open a screen of the old chips' still show it: the display changes
over and back by itself.

If the picture lies on its side, as on some small laptops, see "rotate" in M68K.CFG.

Floppy disks
------------
There is no floppy drive here, but AmigaOS 3.2 and later can use the image of a
floppy (an ADF file) as a disk by itself. With the file in reach of the Amiga,
in a Shell:   DAControl LOAD name.adf

To bring files over, use the FAT partition of this stick, where AMIGA.ISO is, or
another USB stick. Both have icons on the Workbench: this one is M68K, and others
appear when they are plugged in. Wait a few seconds after writing, before
you pull one out or turn the computer off.

Disks
-----
THE AMIGA HAS ALL THE COMPUTER'S DISKS that there is a driver for, with AROS and
with AmigaOS. It starts from the Amiga partition with the highest boot priority, on
whichever disk, and writes to it. If the computer has an Amiga disk, that
comes before the AROS on the stick. A program such as HDToolBox can overwrite any
disk that it is told to. In AmigaOS, hold both mouse buttons at the start for
the boot menu.

By itself it mounts Amiga partitions and, on USB and NVMe disks, FAT ones: a
PC's data partition with FAT has an icon, and what you delete there is gone.
NTFS, Linux and macOS partitions are not mounted.

An Amiga disk can also be in a partition beside a PC's systems. Make the
partition on the PC, in free space: in an MBR of type 76 (hexadecimal), in a
GPT of type 3F82EEBC-87C9-4097-8165-89D6540557C0. Then partition it with
HDToolBox as above, but with these names:
    nvmevd.device      NVMe
    usbscsivd.device   USB
    sata.device        SATA: not the whole disk, but the one after it
Look at the size first. SAVING TO THE WHOLE DISK DESTROYS THE PC'S PARTITION
TABLE, and nothing stops HDToolBox from doing that.

To start the Amiga from the computer's disk without this stick, also beside
another system: docs/install-by-hand.md in the source (address below).

Keep it away from them
----------------------
For a first try on a computer whose disks matter. On the stick, change one line of
M68K.CFG before you start it: take away the # at the start of

    internal_disks = no

The Amiga then does not find the controllers of the disks inside the computer:
SATA, NVMe and others, and SD card readers. It has the stick, keyboard, mouse and
everything else as before. It cannot start from those disks, nor install to them.

DISKS ON USB ARE NOT PROTECTED, so unplug those that matter.

Among the text at the start is then a line with "internal_disks = no". On a computer
with UEFI it says how many controllers were found; with only a BIOS there is
one line for each. If there is none, turn the computer off and look at M68K.CFG.
Tried in virtual machines with an NVMe and a SATA disk that the Amiga would
otherwise start from: nothing was written to them. Not on a real computer yet.
The sure way is to unplug the disks. Have a backup.

The clock
---------
The Amiga has the computer's date and time. If it is some hours off, the computer's
clock is set to UTC, as Linux does it. SetClock SAVE and the Time preferences set
the computer's clock.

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
