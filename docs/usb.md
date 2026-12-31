# USB on the Amiga side

**Status:** tried 2026-12-26. It can also start from the board ROM: then a USB keyboard and mouse work in
Kickstart's boot menu, and the Amiga can boot from a USB stick with its own driver. rondoval's USB stack Neptune 6.5 (derived from Poseidon) and `xhci.device` 6.7
run over this project's `pcie.library` on the UEFI board in QEMU, on x86 and ARM. Not on real
hardware. The driver is **changed** in three places; Neptune is as released.

## 1. Using it

In `M68K.CFG`:

```
interactive = yes
usb = guest
```

- **`usb = guest`** gives the guest a USB controller that the host uses only for keyboards and
  pointers. The default is `usb = host`: the host keeps such a controller, as firmware's keyboard is then
  the `input` card's, which works from the first boot screen on.
- One that the host needs for more, such as the disk it serves with `hostblk`, or a serial port, stays the
  host's either way, and the log says so. Tried with the Amiga's disk on a USB stick.
- Only an xHCI (USB 3) controller goes to the guest from its keyboard or pointer: `xhci.device` drives no other. An older one
  (EHCI, OHCI, UHCI) stays the host's, and the host serves a disk on it even with `disk = guest`; the other
  controllers are still the guest's. The log says so. Tried with
  `usb-ehci` (`CASE=ehci scripts/test-usb-image.sh`).
- If the hand-over fails, firmware gets the controller back, and the keyboard is the host's again.
  Tried with both kinds of failure forced.
- **A USB keyboard does nothing until the stack has started.** PS/2 and virtio keyboards are not
  affected. Section 2 starts the stack before the boot menu.

On the Amiga: Neptune's own installer, `xhci.device` in `DEVS:USBHardware/`, and
`C:USBStart >NIL: xhci.device 1` in `S:User-Startup`, after `ENV:` is assigned. Unit 1 is the first PCI
controller; 0 is a Raspberry Pi's own port. Without MUI there are no settings windows.

`scripts/build-usb.sh` gets it all into `nondistribution/usb/`. `scripts/test-q35-usb.sh` is the test.

## 2. From the board ROM

Neptune has a kit to put USB into a Kickstart ROM (`ROM/ROM-ReadMe.md` in its archive). The same files
work as modules on the PCI bridge's board (`docs/boot-modules.md`), with Kickstart as it is. In `M68K.CFG`, in this order:

```
interactive = yes
usb = guest
module = \neptune.library
module = \hub.usbclass
module = \hubss.usbclass
module = \massstorage.usbclass
module = \bootmouse.usbclass
module = \bootkeyboard.usbclass
module = \xhci.device
module = \usbromstart
```

`scripts/build-usb.sh` puts the files into `nondistribution/usb/boot/`; copy them to the EFI partition. Or have
them all in one file, with no `module` lines, and `fat95` with them, so that FAT sticks are shown too: `DRIVERS.ROM` (`docs/boot-modules.md` section 3).

- **Keyboard and mouse work from the boot menu on,** with nothing installed on the Amiga's disk. Hold both
  mouse buttons at start for the menu. When it is left, Kickstart restarts by itself, once.
- **`disk = guest` as well: the Amiga boots from a USB stick,** or from a disk on SATA or NVMe with that driver
  as one more module (not tried together). The stick needs an RDB, or a partition with one, as in
  `docs/boot-modules.md` section 3. The EFI partition can be on the same stick: the PC starts from it, and
  then the Amiga does.
- **It takes about 2 seconds of each start:** `usbromstart` waits until the devices are there. The most
  is 8 seconds, by its source, or 20 with a slow medium.
- `C:USBStart` later adds the classes on the disk, and `hid.usbclass` takes over from the two boot classes.
  Neptune itself and `xhci.device` stay those from the ROM, whatever is on the disk.
- The log says of `usbromstart` that its init returned 0. That is as it should be: it has nothing to return.

## 3. What the driver assumes, and what was changed

AmigaPorts' branch `integration/emu68-tools-pc` (`ea7ddee`, GPL) is for Emu68 on a PC. It finds the
controller through `bcmpcie.library`, which ours answers to as well, and takes it from the firmware.
What is left of the Raspberry Pi:

| It assumes | Here | Change |
|---|---|---|
| a microsecond counter at `$F2003004`, the Pi's system timer (`timing.h` of `emu68-common`) | nothing is there, so every wait would be endless; under AROS, which uses the MMU, the read is a crash | `m68k/usb/timing.h` in its place: the same four functions over `timer.device`'s E clock |
| `gic400.library`, or no unit opens | there is none | opened if it is there; only the Pi's own port needs it |
| a new task finds its two arguments where the driver put them, on a stack whose size is not a multiple of 8 (`driver_task.c` of `emu68-common`) | AmigaOS does as asked. AROS since 2026-09-09 rounds the stack pointer down to 8 bytes, so the task reads others and crashes | the arguments end on an address that is a multiple of 8, which suits both |
| `Allocate()` on one of exec's own memory headers, under `Forbid()`, is a way to take memory (`dma_mem.c` of `emu68-common`, 128 KB at a time) | right for AmigaOS. AROS remembers places in its list of free memory to search from, and `Allocate()` passes that by. If the block taken is such a place, the next `AllocMem()` follows what the driver has written there as a link: "Sanity check on memory list failed", now and then | the block is found in the header's list as before, then taken with `AllocAbs()` and given back with `FreeMem()`, which suits both |

**The first will not be needed** once these drivers are released on `emu68-common` 3: they then take the clock from the device
tree, where ours is (`docs/timer.md`). `nvme.device` 1.11 of its author's branch `dev-pi5` boots AmigaOS that way, unchanged. **The last two are still
needed for AROS:** that branch puts the arguments where it did, and has not been looked at for the memory.

The script makes these changes to its own clone, and nothing of the driver is in this repository. The first and the last two go into `nvme.device` too.
An alternative was to have the machine answer at the Pi's address. That is a fixed address in the
guest's map, which this project does not do (`docs/device-ledger.md`), and the driver would stay tied to it.

## 4. Results

`scripts/test-q35-usb.sh` passed on each of these:

| | x86 | ARM |
|---|---|---|
| `qemu-xhci` | message interrupts; also `CARDS=old` | INTx |
| `USB=nec-usb-xhci` | message interrupts | INTx |
| `HUB=1`, keyboard and mouse behind a USB 1.1 hub | with UAS | yes |
| `UAS=1`, the stick over UAS with bulk streams | with the hub | yes |

Each run: the Amiga restarts while a file is copied from the stick, and USB starts again. A
file of 6 MB goes from the stick to RAM and back, and is the same. Keys, buttons and movement arrive in a window, with the
host's own input silent. A second stick is plugged in, mounted, read and pulled out.

`scripts/test-q35-usb-boot.sh` is the test for section 2, with the Amiga's disk on the stick and the host's
disk and input silent. The USB mouse opens the boot menu, the USB keyboard chooses there and types in the shell. The Amiga
restarts and boots from the stick, and input arrives in a window before and after `USBStart`. Passed:

| | x86 | ARM |
|---|---|---|
| `qemu-xhci` | yes, also `CARDS=old` | yes |
| `USB=nec-usb-xhci` | not run | yes |
| `HUB=1 UAS=1` | yes | yes |
| `DISK=one`, the PC starts from the same stick | yes | yes |

No speeds were measured: the copy is over in about a second on x86, and faster on ARM.

**On a real x86-64 processor** (2026-12-30): `scripts/test-proxmox-usb.sh` starts a VM on a Proxmox server from a stick, on `qemu-xhci`, from UEFI and
from a BIOS. The Amiga boots from it, writes to it, and gets every key, button and movement as it was sent.

**What the keyboard and mouse drivers for the ROM do not do** (`bootkeyboard.usbclass` and `bootmouse.usbclass` of Neptune 6.5, as released):

- Letting go of Shift or Ctrl (the two that were tried) arrives with the code for pressing it (`0x60` and not `0xE0`). The qualifiers with the event are right, so typing is, but a program that
  follows the raw codes, as some games do, sees the key held. The same with QEMU's own USB keyboard. Not reported to its author yet. `ps2.resource` has the right codes.
- The mouse's wheel does nothing: the boot protocol of USB has none.

Whether `hid.usbclass`, which `USBStart` puts in their place, does better was not looked at.

## 5. Not tried

Real hardware; other USB classes than hub, HID and storage (sound, network, serial, printers); USB 2.0
controllers (EHCI, OHCI, UHCI), for which this driver is not; Neptune USB, its settings program; more than one
controller; a stick that is slow to start.
