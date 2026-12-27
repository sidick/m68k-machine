# Native screens beside a graphics card's

**Status:** research of 2026-12-27; nothing built. What is from reading only is marked so.

## The problem

With `display = guest` (`docs/pcie-library.md` §14.8) a Picasso96 driver owns the only display. The board then no
longer draws what the emulated chipset shows, so a PAL or NTSC screen that comes to the front, by left Amiga-M or because an old program opens
one, is not seen. What is seen instead depends on the driver. The boot, and an alert that is shown after the restart, are not affected:
the board has the display then.

## What each driver does when Picasso96 switches to a native screen

Read in the drivers' sources, not tried:

| Driver | On `SetSwitch(FALSE)` | Can the board draw? |
|---|---|---|
| `intelgfx.card` | goes back to firmware's picture, whose memory it leaves alone | yes, there |
| `virtiogfx.card` | turns the picture off | no |
| `matrox.card` | turns the sync signals off | no |
| `nvidia.card` | turns the output off | no |

These drivers stay as their authors made them.

## The ways

| | Covers | Does not |
|---|---|---|
| **The board draws again** while a native screen is in front | all that the chipset renderer can draw | only `intelgfx.card` leaves it a picture to draw on |
| **`FakeNativeModes`** of Picasso96: native modes become modes of the card | programs that use the system's calls | programs that use the chips themselves. The modes have a palette: `intelgfx.card` and `virtiogfx.card` have no 8-bit mode, and on `rtgboard`, which has none either, it went wrong (`rtgboard-protocol.md` §10) |
| **A mode promoter** such as ModePro | the same programs, one by one or all | the same. Tools of 1995 to 2001, not tried on 3.2. ModePro may be passed on only as its whole archive |
| **No native modes to choose**: no such monitor drivers, Workbench's mode set | choosing one by mistake | PAL and NTSC are in the ROM and stay |

## Recommended

1. Images with an RTG driver have its mode set for Workbench and no native monitor drivers, as `patch-virtiogfx-hdf.sh` does.
2. For `intelgfx.card` the board draws again while a native screen is in front. How it learns of that: Picasso96's public
   `P96BD_MonitorSwitch`, which a small program of ours would pass on. It has to know where firmware's picture is from before the claim.
3. For the others, `FakeNativeModes` where the card has a palette mode (`matrox.card`, `nvidia.card` in part), or a promoter.

## To try first

In this order, all but the last in QEMU with `virtiogfx.card`:

1. Open a PAL screen from RTG: is it black, and what does `P96BD_MonitorSwitch` say?
2. `FakeNativeModes=Yes` on a card without a palette mode, with the present Picasso96.
3. ModePro, sending PAL screens to the 32-bit mode.
4. A PC with an Intel UHD 620: the board draws in firmware's picture after the switch.
