# Warm reset

**Status:** built 2026-12-24. The 68k's `RESET` instruction puts every device of the machine
back to its state after power-on, as the reset line of a real Amiga does. Before that it
reached nothing: after `C:Reboot` the AUTOCONFIG boards still counted as configured, so
Kickstart started again with 2 MB of chip RAM and no disk.

`MachineBus::reset_devices` does it. Both CPU cores call it, in the hosted runner and on the
boards. Only the devices are reset. The CPU goes on, and it is the guest's own reboot code
that then jumps to the ROM.

## What goes and what stays

| | After `RESET` |
|---|---|
| AUTOCONFIG | every board unconfigured, and offered again from the first |
| Fast RAM | contents kept. A board has no address until it is configured again; RAM without one (`pcie-library.md` §15) stays where it is |
| Chip RAM | contents kept; the ROM overlay is mapped over reads of low memory |
| Custom chips, CIAs, blitter, floppy | registers as after power-on. The beam, the frame count, serial text on its way, and the mouse's counters go on |
| `hostblk`, MIRAGE | requests not yet carried out are dropped; the disks stay attached |
| `pktport` | the waiting request is dropped. The host closes every lock and file the guest had, and mounts again a volume that was inhibited |
| `input` | waiting events are dropped |
| `rtgboard`, Cirrus/Graffity | no mode set, so the chipset's picture is shown; VRAM kept |
| `dtboard` | no tree until one is asked for |
| `clock` | goes on: it is the host's |
| `pcibridge` | registers cleared, every message interrupt released, then the PCI bus is reset (below) |

The frame count stays because the host's run loops wait for frames by number. RAM stays
because exec looks for what survived (`ColdCapture`, resident tags, `RAD:`).

A device added to `MachineBus` has to be added to `reset_devices` too. The PCI and
`pktport` traits have a `reset` without a default, so a backend cannot forget it.

## PCI

On the virtual bus each function goes back to its state after power-on. With a host layout
(`pcie-library.md` §14) the BARs return to where the "firmware" had put them.

On real ECAM, bus mastering and INTx are taken from every function the guest was given (Command
bits 2 and 10). From then on none of them writes to memory or interrupts. Without that, a
network card would go on writing received frames to RAM that the next boot has given to something
else, and an interrupt nobody serves would hold a shared line. Bridges and the
functions the host keeps for itself are not touched. Nor is the display's, unless a driver has claimed it; then the board has it back (`pcie-library.md` §14.8).

The UEFI board splits the bus like that only in interactive mode. In the other one, which is for
tests, firmware can be driving any function, the one behind the guest's `hostblk` included. So
`RESET` leaves them all alone there, and a card the guest had running goes on running.

The functions themselves are not reset. A function-level reset loses the BARs firmware
assigned, and not every function has one. So a driver finds its device as the last boot left
it, apart from those two bits, and has to reset it itself, as drivers do. Only then may bus
mastering come back, so `pcie.library` no longer turns it on when it scans the bus: the driver
does, with `pci_set_master`. The library turns INTx on when a driver adds its server.
A card older than PCI 2.3 has no INTx bit, and can still hold its line.

## The instruction after `RESET`

The usual way to reboot is `RESET` and `JMP (A0)` in one longword. The 68k has fetched the
`JMP` before `RESET` runs, and it has to have: the code may be in memory that is gone afterwards.
Kickstart 3.2's own `ColdReboot` is in ROM, but SetPatch replaces it with one in fast RAM.

- **`m68k-vp`** decodes the instruction after `RESET` together with it, also with the
  instruction cache off, and does not end a run between the two. `RESET` starts a block of
  its own, so there is always room for both. The exception is a `RESET` in the last word
  of a page with the MMU on: the next page is not looked at ahead. Code that has the two in one
  longword, as it should, cannot meet it, and SetPatch turns the MMU off first.
- **m68k-rs** fetches each instruction when it runs it. `reset_devices_after_prefetch`
  remembers where memory was, and `prefetched_word` serves one instruction word from there.
  That is enough for `JMP (A0)`, but not for an instruction with extension words. With
  `--cpu-backend batch` it reads fast RAM directly until the batch ends, `RESET` or not. The
  word is then used for the jump's target instead: no matter for a target in the ROM, but
  one in low memory would be read from RAM, not from the overlay.

## A CPU that halts right after `RESET`

AROS restarts with `RESET` and `JMP (A0)` too, but with the MMU still on (AROS of 2026-12-26, seen 2026-12-31), and `RESET` takes away the memory
that its translation tables are in: low chip RAM is behind the ROM overlay, and a Zorro III board has no address. So the jump to address 2 is
translated by whatever is read there instead. It faults, or runs something that is no code; the way to the handler is no better, and the 68040 halts on a double fault.
Until then every restart of AROS ended with a dead screen, on the public stick images as well.

A CPU that has halted does nothing more until something resets it. So `m68k-vp` asks the machine
(`MachineBus::resets_when_halted`), and that resets it if a `RESET` instruction has mapped the overlay and nothing has cleared it since. The CPU
then starts at the ROM's vectors, as after power-on, with the MMU off. Once until the ROM has cleared the overlay, so a ROM that halts again stays halted, even one with a `RESET` of its own, and so does
any other program that halts. Only the CPU is reset then, not the devices once more: `RESET` has done that just before. If what ran in between had written to one, to
AUTOCONFIG for instance, the ROM would find it so. That has not been seen. The m68k-rs backup does not do it: AROS does not restart there.

## Recording and replay

A recording has the new memory map from the instruction after `RESET` on
(`Recorder::transition_after_reset`). A write that changes the map is in the log
itself and holds the player back until it has run; `RESET` is not. In a replay
`RESET` also resets the player's own bus, or fast RAM would not go where the log puts it.
That bus does not see the ROM clear the overlay. The log's map says so (`MachineBus::rom_has_started`), or a CPU that halts later would be reset.
With the MMU on, `m68k-vp` forgets its translations for data at `RESET`, in every mode. Before that it depended on the mode, and AROS halts on a fault that depends on them.
Those for code stay, as in a 68040, which `RESET` does not change: a restart may reach the ROM only by them. Which of them there are can depend on whether native code ran, so a replay with
`--jit on` of a restart with the MMU on could end differently from its recording. AROS's does not.

## Tests

- `machine-core`: every board is offered again and RAM keeps its contents; the ECAM bus stops
  the guest's functions and no others; the virtual bus keeps firmware's BARs; messages are released.
- `m68k-vp`: `the_instruction_after_reset_is_fetched_before_it`.
- `m68k-vp`, `a_machine_can_reset_a_halted_processor`, and `machine-core`, `a_halted_cpu_is_reset_once_and_only_after_its_reset_instruction`.
  `m68k-vp`, `a_reset_instruction_forgets_where_data_was_but_not_code`.
  By hand, AROS from its disk image with `C:Reboot` in its user startup: in the hosted runner, with and without native code, and on
  the UEFI board under QEMU, x86 and ARM, from a USB stick.
- `real_rom.rs`, `a_warm_reboot_*`: Kickstart 3.2 boots to Workbench, runs `C:Reboot`, and
  the second boot writes a file to the disk. At `fixed` and `max` speed, on m68k-rs, and
  recorded and replayed on both cores. In the recorded one a program halts the CPU after the restart, and it has to stay halted in the replays.
- By hand on the UEFI board under QEMU, x86 and ARM: a reboot in the middle of a download with PrismNet,
  after which the network starts again and the same download arrives whole.
