# Starting a PC without UEFI's services

**Status:** works in QEMU, 2026-12-26. It starts Kickstart 3.2 from a plain BIOS and from UEFI,
from a SATA disk and from a USB stick, to a shell on the Amiga's own disk, with a PS/2 or a USB keyboard; without a Kickstart
it starts AROS. Not on a real PC. On the stick image (`docs/usb-image.md`) it is what PCs with only a BIOS start, and those with a 32-bit UEFI; with a
64-bit UEFI the board is `board-qemu-q35`.

```sh
scripts/build-driver-rom.sh    # nondistribution/DRIVERS.ROM, if it is not there
FIRMWARE=bios CASE=stick scripts/test-pc.sh
```

## 1. Why

The UEFI board lets firmware run until the end and borrows its drivers. That was meant to do until there are native
ones (`docs/combined-roadmap.md`, Phase 5). With 68k drivers for disks, USB and PS/2 in `DRIVERS.ROM`, what is
left to ask of firmware is little, and a boot loader can answer it. PCs with only a BIOS come with that.

## 2. The loader

[Limine](https://github.com/Limine-Bootloader/Limine) 12.12.0, BSD-2-Clause, with parts under other permissive
licences: `3RDPARTY.md` has to go with its binaries, and is on the image. It starts from BIOS and from UEFI, reads FAT,
and hands a 64-bit program the same things in both cases by its own protocol (0BSD): a framebuffer, the memory map,
ACPI's tables, and files. `scripts/build-usb-image.sh` fetches the authors' build and checks it against a pinned hash.
`crates/board-pc/src/limine.rs` is written from the protocol's specification.

It ends UEFI's boot services before it starts us. So no firmware driver has to be talked into letting go of a card,
which is much of what the UEFI board's `pci.rs` does.

## 3. The board

`crates/board-pc`, for `x86_64-unknown-none`, about 2000 lines. The machine, the CPU, the PCI bridge and the pacing are the same
code as on the other boards. Its own:

| | |
|---|---|
| Memory (`memory.rs`) | The loader maps RAM and the screen only. The first 4 GiB are added at their own addresses, uncached where there is no RAM. Chip RAM is below 4 GiB, fast RAM at the address the guest has it at too (`docs/pcie-library.md` §15): 256, 128 or 64 MB. If no such address is free, it is a Zorro board, from anywhere below 4 GiB |
| Time (`pc.rs`) | The processor's counter, measured against the PC's timer chip, or against its battery clock where that chip is off. The Amiga's date comes from that clock (`clock-protocol.md`) |
| Screen (`screen.rs`) | Straight to the framebuffer, 32 bits per pixel |
| Log (`console.rs`) | On the serial port and, until the Amiga has the screen, there too. What the guest will have to do without stays for 10 seconds. If the board stops, for whatever reason, the last lines come back with the reason |
| Interrupts (`irq.rs`) | A table of our own. A processor exception is reported and stops the board. MSI and MSI-X from cards, 32 vectors. The local APIC's timer ends a halt, so the processor rests while the Amiga does |
| Other processors (`second.rs`) | The loader starts them all, as its protocol has it, since there may be a PowerPC for one of them. The others halt: where the loader has them they spin on a processor, or in a VM, without `MWAIT`. What the PowerPC's does is `board-cpu`'s (`docs/smp-plan.md` section 7.7) |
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
- Nothing is said on the screen if there is no framebuffer of 32 bits per pixel, or before the loader starts the board.
- An exception that comes from a full stack restarts the PC, as there is no second stack to report it on.
- Disks, USB and PS/2 are always the Amiga's. There is `hostblk` only for a CD (`docs/hostblk-protocol.md` §4a). `M68K.CFG` (section 5) cannot change that.
- ARM64: Limine starts there too, from UEFI only. Port I/O, the PC's timer and the page tables are x86's here.
- The target has no floating-point registers enabled. `m68k-vp` computes in software anyway. Speed was not measured.

## 5. The stick and its settings

`docs/usb-image.md` has the stick. It has to be on an xHCI controller. `LIMINE=yes scripts/build-usb-image.sh` makes one that starts
this board from a 64-bit UEFI too, for tests.

`M68K.CFG` is written as for the UEFI board, and read by the same code (`board_cpu::config`):

| Setting | |
|---|---|
| `drivers = no` | `DRIVERS.ROM` is left alone |
| `module = NAME` | One more driver or set, or another in place of one with that name. `limine.conf` needs a `module_path` line for it: the loader reads the files, and the board has no file system |
| `iso = NAME`, `iso = no` | The image of a CD. Without the line it is `AMIGA.ISO`, if that is there, with no `module_path`; another name needs one. `ISO=FILE scripts/build-usb-image.sh` puts one on the stick. Without a `KICKSTART.ROM` the Kickstart comes from it, also with `no` (`docs/usb-image.md`) |
| `internal_disks = no` | The Amiga does not see the controllers of the disks inside the PC (`docs/usb-image.md`) |
| `rotate = 90`, `180`, `270` | The picture is turned clockwise (`docs/rtgboard-protocol.md` §6b) |
| `rtgboard = no` | The Amiga does not get the graphics board, which it otherwise has at the display's size |
| `ppc = yes` | A PowerPC beside the 68k. It needs `PPC.ROM` and `POWERPC.LIBRARY` on the stick, with no `module_path` (`docs/powerpc-library-notes.md` section 5a). If the PC has a second core it runs there, at the same time as the 68k. `ppc_thread = no` has the two take turns |
| `jit = off`, `jit = check` | Hot code of the Amiga does not run as native code, or each block is tried out first (`docs/usb-image.md`, "Native code") |
| `interrupts = lines` | Every card is taken for one older than PCI 2.3 |
| `fast_ram = board` | A Zorro board. `xhci.device` and `nvme.device` do not work with that (`docs/pcie-library.md` §15), so not from the stick |

`interactive = yes`, `disk = guest`, `usb = guest`, `ps2 = guest` and `pci = pcie` are how it always is. `disk_from` is for the UEFI board, which reads the same file, and is only noted. `display = guest` is not there yet. The last line for `disk` counts, as there: if that is not `guest`, or there is none, a warning says that the Amiga has all disks. Anything else is named
on the screen as not done, which holds the start for 10 seconds.

## 6. Interrupts

As on the UEFI board, nothing is used that was not first seen to work: the processor sends itself every message vector,
and the timer has to end sleeps of a raster line no more than 200 µs late. Otherwise the log says why cards get no messages, or
why the board spins. It also spins on a processor that does not promise (CPUID) that its timer and its counter go on in
a halt, as older ones may not: that cannot be tried, only believed. QEMU emulating a PC on macOS is too late, by its own timers; on Linux it is 48 µs late, and takes about 60%
of a processor with the Amiga idle, instead of all of it.

Cards older than PCI 2.3 show an interrupt only on the PC's lines. `board_cpu::pic` reads those for both boards now (it was
`board-qemu-q35`'s `pic.rs`). `interrupts = lines` takes every card for such a one, and
`SETTINGS='interrupts = lines' scripts/test-pc.sh` wants the interrupts to have come that way.

## 7. Whether to go on

It could replace the UEFI application on PCs one day, with nothing left
running underneath. What speaks against it for now is section 4, and that the UEFI board can also serve
the disk itself (`hostblk`), which is the way in when a driver of the Amiga's does not know the PC's controller.

## 8. Checked

`BOARD=pc scripts/test-q35-rtgboard.sh`: Workbench on the graphics board, and screens of the chipset's.

`scripts/test-pc.sh`, in QEMU 1 GB, from one USB stick (`CASE=stick`) and with the Amiga disk elsewhere: Kickstart 47.115 starts from the Amiga's disk, a typed command makes a directory
on it, Ctrl-Amiga-Amiga restarts, and another command does the same. By hand, SATA from BIOS: Workbench comes with 192 MB
and with 6 GB of RAM; with 96 MB it starts after 10 seconds without fast RAM, having said so. A fault put into the
board for a test was reported on the screen.

| | SATA disks, PS/2 | USB stick, USB disk, USB keyboard | before PCI Express, with a SATA card | no PCI at all |
|---|---|---|---|---|
| BIOS (SeaBIOS) | yes | yes | yes | says why there are no cards |
| UEFI (EDK2) | yes | yes | | |

Also by hand: a PC with its timer chip off, one with 300 MB, and one whose screen and USB controller are both above 4 GiB,
with an empty PCI Express port.
