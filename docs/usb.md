# USB on the Amiga side

**Status:** tried 2026-12-26. rondoval's USB stack Neptune 6.5 (derived from Poseidon) and `xhci.device` 6.7
run over this project's `pcie.library` on the UEFI board in QEMU, on x86 and ARM. Not on real
hardware. The driver is **changed** in two places; Neptune is as released.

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
- If the hand-over fails, firmware gets the controller back, and the keyboard is the host's again.
  Tried with both kinds of failure forced.
- **A USB keyboard does nothing until the stack has started,** so not in the early boot menu.
  PS/2 and virtio keyboards are not affected. Neptune has a kit to put USB in a Kickstart ROM; starting it
  from `module =` (`docs/boot-modules.md`) is not tried.

On the Amiga: Neptune's own installer, `xhci.device` in `DEVS:USBHardware/`, and
`C:USBStart >NIL: xhci.device 1` in `S:User-Startup`, after `ENV:` is assigned. Unit 1 is the first PCI
controller; 0 is a Raspberry Pi's own port. Without MUI there are no settings windows.

`scripts/build-usb.sh` gets it all into `nondistribution/usb/`. `scripts/test-q35-usb.sh` is the test.

## 2. What the driver assumes, and what was changed

AmigaPorts' branch `integration/emu68-tools-pc` (`ea7ddee`, GPL) is for Emu68 on a PC. It finds the
controller through `bcmpcie.library`, which ours answers to as well, and takes it from the firmware.
What is left of the Raspberry Pi:

| It assumes | Here | Change |
|---|---|---|
| a microsecond counter at `$F2003004`, the Pi's system timer (`timing.h` of `emu68-common`) | nothing is there, so every wait would be endless | `m68k/usb/timing.h` in its place: the same four functions over `timer.device`'s E clock |
| `gic400.library`, or no unit opens | there is none | opened if it is there; only the Pi's own port needs it |

The script makes both changes to its own clone, and nothing of the driver is in this repository.
An alternative was to have the machine answer at the Pi's address. That is a fixed address in the
guest's map, which this project does not do (`docs/device-ledger.md`), and the driver would stay tied to it.

## 3. Results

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

No speeds were measured: the copy is over in about a second on x86, and faster on ARM.

## 4. Not tried

Real hardware; other USB classes than hub, HID and storage (sound, network, serial, printers); USB 2.0
controllers (EHCI, OHCI, UHCI), for which this driver is not; Neptune USB, its settings program; more than one
controller; starting USB before DOS, or booting the Amiga from it by the Amiga's own driver.
