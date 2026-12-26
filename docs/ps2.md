# PS/2 keyboard and mouse on the Amiga side

**Status:** works in QEMU, 2026-12-26: x86 UEFI board, Kickstart 3.2. Not on a real PC. The same driver
file also runs on Emu68 for PCs (x86ume), in QEMU.

## 1. Using it

In `M68K.CFG`:

```
interactive = yes
pci = pcie
ps2 = guest
module = \ps2.resource
```

Or without the `module` line, with a `\DRIVERS.ROM` that has the driver (`docs/boot-modules.md` section 3).

- **`ps2 = guest`** takes the controller from firmware and gives it to the Amiga. The default is `ps2 = host`:
  firmware's driver has the keyboard, and it is the `input` card's. The driver then finds nothing and does nothing.
- **Without the driver there is no keyboard,** as the host has given it away. Other keyboards (virtio, USB
  with `usb = host`) stay the `input` card's. The two at the same time have not been tried.
- x86 only. On ARM, without PCI for the guest, or if no controller answers, the log says
  `ps2 = guest: NOT done` and why, and the keyboard stays the host's.
- It works from the boot menu on: hold both mouse buttons at start. Ctrl with both Amiga keys restarts.
- A laptop's own keyboard is mostly PS/2 inside. Its touchpad may be, or may be on I2C, which this is not.

## 2. The driver

[`ps2.resource`](https://github.com/AmigaPorts/ps2.resource), MPL-2.0, was written for this project and x86ume and
is at AmigaPorts. Nothing of it is in this repository. `scripts/build-amigaports-drivers.sh ps2.resource` builds
it, and it is in the set of `scripts/build-driver-rom.sh`.

It has no addresses and no code for one system. It finds the ports and the interrupt in the device tree
(`docs/devicetree-resource.md` section 4), and goes by `m68k,int2` here and by `interrupts-extended` with
`interrupt.library` on x86ume.

**Mouse buttons and the wheel** follow what Amiga software already knows:

| | Sent as |
|---|---|
| left, right, middle | `IECLASS_RAWMOUSE`, `0x68`, `0x69`, `0x6A` |
| wheel up, down | raw key `0x7A`, `0x7B`, one for each notch, then a release, so that nothing repeats |
| fourth button | raw key `0x7E` |
| fifth button | nothing: there is no code for it |

The last two kinds are the "NewMouse" standard of 1999. Each goes out twice, as `IECLASS_RAWKEY` and as class `0x16`,
as programs wait for one or the other. The NDK for AmigaOS 3.2 has the wheel's codes in `libraries/keymap.h`, and
its Intuition scrolls with them. The `input` card has three buttons and no wheel (`docs/input-protocol.md`).

`IND_ADDEVENT` is used where `input.device` has it (asked with `NSCMD_DEVICEQUERY`): it makes the boot menu see the
held buttons, and has `input.device` repeat keys at the rate of the user's settings.

## 3. The host's half

`crates/machine-core/src/i8042.rs`. The Amiga gets ports `0x60` and `0x64`, as they are, in the bridge's port
window (`docs/pcibridge-protocol.md` section 5b).

- **Interrupts.** The controller's are inputs 1 and 12 of the PC's interrupt controller, where this project takes
  none. The host reads the status port instead, and a waiting byte asserts `INT2` if the guest has turned that
  device's interrupt on in the configuration byte. It learns of that byte from the guest's writes.
- **Restart.** The host turns both interrupts off, so that none comes before there is a driver.
- **The controller can reset the PC** (command `0xFE`), and the Amiga can send it that. This is on purpose: the
  Amiga side is the operating system.

## 4. Known limits

- **On real PCs firmware may pretend to be this controller** for a USB keyboard ("legacy support"). Reading the
  status is then slow, as each read enters the firmware. Not measured. The pretence ends when a USB driver takes
  the USB controller.
- **The host has to recognise firmware's driver to stop it,** by the ACPI names in its device path. The log says how
  many devices it took. With `NO firmware driver was found`, firmware either had not started one, which is
  harmless, or it has one that still reads the same port: then keys and movements go missing.
- **A USB driver that takes over from such a pretence** (`usb = guest`, with the set: `ps2.resource` starts first and
  `xhci.device` asks firmware for the controller) should go smoothly, but QEMU has no such firmware, so it is
  not tried. A key held at that moment would stay down, and repeat, until it is pressed again.
- A mouse that is plugged in after the start is not found.

## 5. Evidence

- `scripts/test-q35-ps2.sh`: the boot menu with both buttons held and answered with a key; a command typed in the
  shell; then a program on the Amiga that writes down each input event: qualifiers, keypad, Caps Lock, Pause, key
  repeat, movement, five buttons and the wheel. Twice, with a restart by Ctrl-Amiga-Amiga. `CASE=lines` without
  message interrupts, `CASE=set` with the driver from `DRIVERS.ROM`, `CASE=host` for the default.
- On x86ume (`99e7b0f`, built here with GCC 16.2, QEMU q35): the driver started from the disk with the
  same keys and the same check. By hand, with no script here. The debug build stops there, as
  `RawPutChar()` waits for ever on that system.
- Unit tests in `i8042.rs`, `pci_ecam.rs` and `fdt.rs`; the driver's own test of its decoding.
