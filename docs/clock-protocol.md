# The clock board and its `battclock.resource`

**Status:** built 2026-12-26: `crates/machine-core/src/clock.rs`, `m68k/clock-rom/clock-diagrom.s`
(`scripts/build-clock-rom.sh`). Before it the Amiga believed at each start that it was 1 January 1978.

AmigaOS asks `battclock.resource` for the date when it starts (`SetClock LOAD`), and sets the clock with it
(`SetClock SAVE`). Kickstart's own drives the clock chips of old Amigas at `$DC0000`. This machine has none, and then
Kickstart has no such resource at all. This board's ROM has one that asks the host.

## 1. The board

Zorro III, manufacturer `0x07DB`, **product 9**, 16 MB, a DiagArea at `0x1000`. It has no interrupt. Attached after all other
boards, which so keep their addresses.

| Offset | Register | Access | |
|---|---|---|---|
| `0x00` | `MAGIC` | R | `0x434C4F4B` ("CLOK") |
| `0x04` | `VERSION` | R | 1 |
| `0x08` | `TIME` | RW | Seconds since 1 January 1978, 00:00:00. Reads as 0 if the host does not know |

All are big-endian longwords. A read of the first byte of `TIME` takes the time, and the other three then belong to it.
A write sets the host's clock with its last byte. Anything else reads as 0, and writes to it do nothing.

There are no time zones: the time is what a clock on the wall shows, as on every Amiga. 32 bits last until February 2114.

## 2. The resource

`battclock.resource` 47.100, with the vectors of the NDK 3.2 (`battclock_lib.sfd`):

| LVO | Function | |
|---|---|---|
| -6 | `ResetBattClock()` | Does nothing. On an Amiga it repairs a chip that holds nonsense, by setting it to 1978, which no computer's owner wants |
| -12 | `ReadBattClock()` | `TIME` in D0 |
| -18 | `WriteBattClock(d0)` | Writes `TIME` |
| -24, -30 | private | Return 0: the spare memory of an old chip is not there |

The ROM starts it with the other board ROMs, so before DOS. If there is a `battclock.resource` already, it is taken out of
the list. If `TIME` reads as 0 the board's own is not added, and all is as without the board.

## 3. Where the time comes from

| Host | Read | Set by the Amiga |
|---|---|---|
| UEFI board, interactive mode | `GetTime` | `SetTime`: the computer's clock |
| `board-pc` | The PC's CMOS clock (ports `0x70`, `0x71`) | The same |
| Hosted runner, `--clock` | The computer's local time | For this run only |
| Hosted runner, `--clock=SECONDS` | That, standing still, for runs that have to be the same (`--record`, `--replay`) | For this run only |
| `board-qemu-virt`, the CI boot of the UEFI board | No board | |

- The computer's clock is set only to a date from 2000 to 2077. Otherwise the log says `NOT set`.
- **A clock that is set to UTC,** as Linux does it and Windows does not, shows UTC on the Amiga. The firmware rarely knows
  its time zone, and the Amiga has no way to be told. Setting the clock from the Amiga then changes it for that Linux too.
- A CMOS clock has two digits for the year: 78 to 99 are taken as 1978 to 1999 (many PCs start at 1980 when the battery is
  empty), the others as 2000 to 2077. Where a PC keeps the century differs, and only ACPI knows.

## 4. What others do, and why this is a board

Looked at on 2026-12-26, for facts only (their licences are not ours):

- **PiStorm's own software** (Musashi) answers at `$DC0000` as the old chip, with Linux's local time. That needs no 68k
  code, but is emulated silicon that nothing here forces on us (`device-ledger.md`), and has two digits for the year.
- **PiStorm with Emu68** has the Amiga's own clock, if it has one, and `SetClockI2C`, a command that reads a clock chip on the
  Raspberry Pi's I2C bus.
- **x86ume** has a 68k driver for the PC's CMOS clock: AmigaPorts'
  [`battclock.resource`](https://github.com/AmigaPorts/battclock.resource) (MPL-2.0). It finds the clock's ports, the ACPI
  table with the century register, and the HPET timer in `devicetree.resource`.

The last is the native way, and would fit here for PCs. It needs those three in our device tree, and the HPET within the guest's
reach, which are not there. ARM computers have no CMOS clock, and the hosted runner has none either, so this
board would have to stay for them. It also steps back if there is a `battclock.resource` already; ours, which replaces what it
finds, would have to do the same then.

## 5. Evidence

- `scripts/test-clock.sh`: with QEMU's clock at 6 May 2031, `Date` on AmigaOS 3.2 says so. After `SetClock SAVE` of another date
  `SetClock LOAD` reads that back from the computer's clock. Passed on
  `board-pc` from BIOS and UEFI, and on the UEFI board on x86-64 and ARM64
- `kickstart_3_2_2_a1200_takes_the_date_from_the_clock_board` (`tests/real_rom.rs`): the same in the hosted runner, and that
  without the board it is 1978.
- AROS in the hosted runner, by hand: the same, with its own `SetClock`.
- Unit tests in `clock.rs`: all days to 2114, and a PC's clock in each of its four modes.
- Not tried: a real computer.
