# The timer: a clock for drivers

**Status:** built 2026-12-27: `crates/machine-core/src/timer.rs`. It has no ROM and no driver.

Drivers wait for microseconds and have timeouts, also in interrupts and before `timer.device` is open to them. Those of the
Emu68 family read a counter in the hardware for that. Up to `emu68-common` 2 it was the Raspberry Pi's, at an address
written into the code. From version 3 on (its branch `dev-pi5`, not released yet) they look for a clock in the device tree: a Pi's system
timer, or the HPET that PCs have. This is the second for them.

## 1. In the device tree

```
/emu68               guest-ranges=<1>
/timer@<base>        compatible="m68k-machine,timer","intel,ce4100-hpet"  reg=<base 0x400>
```

Both are there whenever the system board has its place. `intel,ce4100-hpet` is the name that Linux has for an HPET.
`guest-ranges` says that the addresses at the root of the tree are the 68k's. Without it those drivers take them for addresses of the host,
as older versions of Emu68 had them there, and use none. Nothing else is in `/emu68`: this is not Emu68, and the node says nothing that is not so. The one exception is `version`, for Emu68's `powerpc.library`, only with a PowerPC (`powerpc-library-notes.md` §3).

## 2. The registers

At `0x40000` of the system board (`system-board.md`), there with the device tree. They are where an HPET has them, and **little-endian**, as on
a PC and unlike the rest of the board.

| Offset | | |
|---|---|---|
| `0x00` | Capabilities | `0x00002001`: revision 1, and the counter has 64 bits |
| `0x04` | Period | How long a count is, in femtoseconds: 70484184 |
| `0x10` | Configuration | 1: it runs |
| `0xF0` | Count, low longword | |
| `0xF4` | Count, high longword | |

Anything else reads as 0, and nothing can be written. A read of the first byte of a longword of the count takes it, and the other three then
belong to it. For all 64 bits read high, low, high, until both high ones are the same.

There is no interrupt, and the one comparator that an HPET must have does nothing. `timer.device` does that.

## 3. What it counts

14.19 MHz, 20 for one of the E clock.

- **Where device time follows the host's clock** (`--cpu-speed max`, and the boards but for their CI boot; `pace.rs`, ADR 0006) it is that clock, converted
  (`MachineBus::time_by_host`). So it has the time that really went by. `timer.device` counts device time, which the
  host may be late with and then catches up, or gives up on after 100 ms: a wait for hardware by that could end too soon.
- **Elsewhere** it is the clocks that the devices are given, by instructions. So a run is the same each time.

It does not go back, and goes on over a reset from where it was.

It could also have been device time everywhere, with a read taking the devices to the present first, as one of a CIA does. But then
each access of the CPU to memory has to be compared with the timer's address, which AUTOCONFIG chooses. That was tried on 2026-12-27, on the UEFI board
on ARM: `CPUBench`'s `mem_copy` lost 26 % of its speed. Now it loses nothing.

## 4. Why not the PC's own HPET

An ARM computer has none, nor has the hosted runner, and some PCs' firmware leaves it out or off. It would also be the
firmware's to set up. On a PC it could still be handed to the Amiga later:
drivers would see another address in the tree, and nothing else.

## 5. Evidence

- `DTProbe` finds the timer as those drivers do, and compares a second of it with the E clock, in the real-ROM test
  `kickstart_3_2_2_a1200_dtprobe_proves_devicetree_resource`; by hand also in the modes `max` and `fixed`, with both CPU cores.
- 3 million reads in a row, in each of four modes, by hand: none was less than the one before.
- `nvme.device` 1.11 from its author's branch `dev-pi5` (`1499ff7`, with `emu68-common` `181ec33`), its sources unchanged: AmigaOS 3.2 boots
  from an NVMe disk with it, twice in a row, on x86 and ARM (`NAME=nvme.device DRIVER=... scripts/test-q35-boot-module.sh`). The times in its log make sense.
- The same driver under AROS finds the clock, and then crashes for another reason, the stack of its tasks (`docs/usb.md` §3). With
  that one line changed the public image reaches AROS's desktop with it from x86 UEFI, ARM and BIOS
  (`scripts/test-public-images.sh`).
