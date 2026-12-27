# The system board

**Status:** built 2026-12-26: `crates/machine-core/src/sysboard.rs`, `m68k/system-rom/system-diagrom.s`
(`scripts/build-system-rom.sh`).

The machine's own small functions share one Zorro III board: the device tree, the keyboard and mouse card, the
clock, and a timer. Each of the first three was a board of 16 MB before, for a few registers and a small ROM. What belongs here is a
function of this machine that is not PCI hardware and needs neither a big window nor to be started from by Kickstart.
So the disk cards, the PCI bridge, fast RAM and the graphics boards stay on their own.

## 1. The board

Manufacturer `0x07DB`, **product 10**, 16 MB, a DiagArea at `0x1000`. It is there as soon as one of its functions is attached,
at the place in the chain of the first that was.

| Offset | | |
|---|---|---|
| `0x00` | `MAGIC` | `0x53595354` ("SYST") |
| `0x04` | `VERSION` | 1 |
| `0x08` | `FUNCTIONS` | Bit *n* is set if there is a function at `(n + 1) * 0x10000` |
| `0x1000` | The board's ROM | |

The registers are big-endian longwords, and cannot be written. Then each function has 64 KB:

| Offset | Function | Registers |
|---|---|---|
| `0x10000` | Device tree | `docs/devicetree-resource.md` §3 |
| `0x20000` | Input | `docs/input-protocol.md` §5 |
| `0x30000` | Clock | `docs/clock-protocol.md` §1 |
| `0x40000` | Timer, there with the device tree | `docs/timer.md` §2 |

One that is not attached reads as 0. Products 3, 8 and 9, which these had as boards, are not to be used again.

## 2. The ROM

Each function but the timer has its own ROM at `0x1000` of its part, in the form that a board has it (`struct DiagArea`). The board's ROM starts
them in the order of the table, when Kickstart starts the board's: it copies the DiagArea to RAM, calls its
DiagPoint with A0 = the function, A2 = the copy and A6 = exec, and gives the `Resident` in the copy to
`InitResident`. One whose DiagArea has the size 0 has no ROM and is passed over. A3 and A5, which Kickstart also fills, hold nothing of use. The BootPoint is not called.

So a function's ROM does not know that it is not on a board of its own, as long as it finds its registers from A0 or from its own
address. Those of the clock and the input card did not change. `devicetree.resource` looks for the board with
`FindConfigDev`, and adds `0x10000`.

The device tree comes first, and its board before the PCI bridge, as the drivers on that look for `devicetree.resource`.

**To add a function:** the next number in `sysboard::Function`, its reads and writes in `MachineBus::read_system` and
`write_system`, its place in `system_functions` and `reset_devices`, and a row above.

## 3. How many boards there can be

12 (`autoconfig::MAX_BOARDS`; 8 until 2026-12-26). AUTOCONFIG has no such limit: it is the size of a list, as `machine-core`
allocates nothing. The hosted runner can attach 8, the UEFI board and `board-pc` 4. Those two leave 128 MB for boards when they
choose where the guest's fast RAM goes (`autoconfig::ROOM_FOR_BOARDS`), which did not grow with the limit.
