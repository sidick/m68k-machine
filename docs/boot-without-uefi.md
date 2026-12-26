# Starting a PC without UEFI's services

**Status:** a trial that works in QEMU, 2026-12-26. One image starts Kickstart 3.2 from a plain BIOS and from UEFI,
from a SATA disk and from a USB stick, to a shell on the Amiga's own disk, with a PS/2 or a USB keyboard. Not on a
real PC. `board-qemu-q35`, the UEFI application, is untouched and stays the board to use.

```sh
scripts/build-driver-rom.sh    # nondistribution/DRIVERS.ROM, if it is not there
scripts/build-pc-image.sh      # target/pc/m68k-machine-pc-private.img: has your Kickstart, not to be given away
FIRMWARE=bios CASE=usb scripts/test-pc.sh
```

## 1. Why

The UEFI board lets firmware run until the end and borrows its drivers. That was meant to do until there are native
ones (`docs/combined-roadmap.md`, Phase 5). With 68k drivers for disks, USB and PS/2 in `DRIVERS.ROM`, what is
left to ask of firmware is little, and a boot loader can answer it. PCs with only a BIOS come with that.

## 2. The loader

[Limine](https://github.com/Limine-Bootloader/Limine) 12.12.0, BSD-2-Clause, with parts under other permissive
licences: `3RDPARTY.md` has to go with its binaries, and is on the image. It starts from BIOS and from UEFI, reads FAT,
and hands a 64-bit program the same things in both cases by its own protocol (0BSD): a framebuffer, the memory map,
ACPI's tables, and files. `scripts/build-pc-image.sh` fetches the authors' build and checks it against a pinned hash.
`crates/board-pc/src/limine.rs` is written from the protocol's specification.

It ends UEFI's boot services before it starts us. So no firmware driver has to be talked into letting go of a card,
which is much of what the UEFI board's `pci.rs` does.

## 3. The board

`crates/board-pc`, for `x86_64-unknown-none`, about 1200 lines. The machine, the CPU, the PCI bridge and the pacing are the same
code as on the other boards. Its own:

| | |
|---|---|
| Memory (`memory.rs`) | The loader maps RAM and the screen only. The first 4 GiB are added at their own addresses, uncached where there is no RAM. Chip RAM is below 4 GiB, fast RAM at the address the guest has it at too (`docs/pcie-library.md` §15): 256, 128 or 64 MB |
| Time (`pc.rs`) | The processor's counter, measured against the PC's timer chip, or against its battery clock where that chip is off |
| Screen (`screen.rs`) | Straight to the framebuffer, 32 bits per pixel |
| PCI (`pci.rs`) | All cards are the guest's but the one with the screen. PS/2 too |

**Where cards may be** is known to UEFI, and to ACPI only as a program. Here it is worked out: the gaps of the memory
map between the end of the low RAM and `0xFEC00000`, without the config space. The guest's library can use one range, so
it gets the gap that most cards are in, and the log names every card outside it. Memory of a card that firmware
put above 4 GiB (QEMU's UEFI does that to the USB controller) is moved down, among the others. Only on bus 0, and not the screen's.

## 4. What it does not do

- **Older PCs** get their cards, but may lack a driver. Config space is by the ports `0xCF8` and `0xCFC` where there is
  none in memory below 4 GiB, which is how PCs had it before PCI Express (about 2004). `DRIVERS.ROM` has drivers for SATA in AHCI mode,
  NVMe, virtio and xHCI: an old PC's IDE disks and its USB 1 and 2 ports have none, so it needs a card
  with one of those. The processor has to be a 64-bit one.
- **It says what goes wrong only on the serial port**, which few PCs have today. On a real PC a failure is a
  black screen. This comes first, before a trial on hardware.
- **No interrupts at all.** Cards are polled, by their own status registers. Cards older than PCI 2.3, which have no
  such register and are what an old PC is likely to have, lose their interrupts (the UEFI board reads the PC's
  interrupt lines for them, `pic.rs`, which could be shared), and message interrupts are not offered. With nothing to wake it, the processor spins when the Amiga
  is idle: a laptop would run hot. Both need an interrupt table of our own, for which the UEFI board used firmware's.
- **A processor exception restarts the PC**, for the same reason.
- `M68K.CFG` is not read. Disks, USB and PS/2 are always the Amiga's. There is no `hostblk` and no AROS.
- ARM64: Limine starts there too, from UEFI only. Port I/O, the PC's timer and the page tables are x86's here.
- The target has no floating-point registers enabled. `m68k-vp` computes in software anyway. Speed was not measured.

## 5. Whether to go on

It could replace the UEFI application on PCs one day: one image for old and new PCs, nothing left running underneath, and
interrupts of our own. What speaks against it for now is section 4, and that the UEFI board can also serve
the disk itself (`hostblk`), which is the way in when a driver of the Amiga's does not know the PC's controller.

## 6. Checked

`scripts/test-pc.sh`, in QEMU 1 GB: Kickstart 47.115 starts from the Amiga's disk, a typed command makes a directory
on it, Ctrl-Amiga-Amiga restarts, and another command does the same. By hand, SATA from BIOS: Workbench comes with 192 MB
and with 6 GB of RAM; with 96 MB the board stops and says that there is no room.

| | SATA disks, PS/2 | USB stick, USB disk, USB keyboard | before PCI Express, with a SATA card | no PCI at all |
|---|---|---|---|---|
| BIOS (SeaBIOS) | yes | yes | yes | says why there are no cards |
| UEFI (EDK2) | yes | yes | | |

Also by hand: a PC with its timer chip off, one with 300 MB, and one whose screen and USB controller are both above 4 GiB,
with an empty PCI Express port.
