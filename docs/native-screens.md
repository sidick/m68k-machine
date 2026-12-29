# Native screens beside a graphics card's

**Status:** research and experiments of 2026-12-27; built since: the palette of `rtgboard`, and its switch to the chipset's picture (at the end). What is from reading only is marked so.

## The problem

With `display = guest` (`docs/pcie-library.md` §14.8) a Picasso96 driver owns the only display. The board then no
longer draws what the emulated chipset shows, so a PAL or NTSC screen that comes to the front, by left Amiga-M or because an old program opens
one, is not seen. What is seen instead depends on the driver. The boot, and an alert that is shown after the restart, are not affected:
the board has the display then.

## What each driver does when Picasso96 switches to a native screen

Read in the drivers' sources; only `virtiogfx.card` has been tried (below):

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
| **`FakeNativeModes`** of Picasso96: native modes become modes of the card | programs that use the system's calls | programs that use the chips themselves. The modes have a palette: `intelgfx.card` and `virtiogfx.card` have no 8-bit mode, and on `rtgboard`, which had none either, it went wrong until it got one |
| **A mode promoter** such as ModePro | the same programs, one by one or all | the same. Tools of 1995 to 2001; ModePro 4.67 works on 3.2 (below). ModePro may be passed on only as its whole archive |
| **No native modes to choose**: no such monitor drivers, Workbench's mode set | choosing one by mistake | PAL and NTSC are in the ROM and stay |

## What the experiments showed

A small program opened four screens over an RTG Workbench: PAL low, high and laced high resolution by mode, and one with no mode given. It drew
colour bars and asked Picasso96 for `P96BD_MonitorSwitch`; the pictures are QEMU's or the hosted runner's. Kickstart 3.2, Picasso96API 2.490.

| Card and setting | What was seen |
|---|---|
| `virtiogfx.card` | nothing: the display is off. Workbench comes back when the screen closes |
| the same, `FakeNativeModes=Yes` | the same: no native mode is replaced, at 1280x800 or at 640x480. The driver sets `BIF_INTERNALMODESONLY`, and with that `rtgboard.card` lost them too (2026-12-28) |
| the same, ModePro 4.67 | **the screen, in the right colours**, on the card's 32-bit mode |
| `rtgboard`, `FakeNativeModes=Yes` | the screen, in false greens and doubled: the board had no palette and showed pen numbers as RGB565 |
| emulated Graffity, `FakeNativeModes=Yes` | **the screen, in the right colours**, on the 8-bit mode |

- `P96BD_MonitorSwitch` was right each time: 0 with a native screen in front, 1 before and after. With modes replaced or promoted it stays 1.
- Neither way scales: a 320x256 screen is in the top left corner at its own size.
- **Colours changed after drawing** (fades, colour cycling) show on Graffity's palette mode. On the 32-bit mode with ModePro they do not: what is
  drawn keeps its colour.
- One ModePro rule for all screens (`#?`) works, and leaves Workbench alone. Its settings are `ENV:ModePro.pref`; the rule has to name the
  card's mode, `$50001303` for `virtiogfx.card`.
- Not tried: programs that use the chips or the bitplanes themselves (neither way can help those), real old programs, a real card.

## Recommended

1. Images with an RTG driver have its mode set for Workbench and no native monitor drivers, as `patch-virtiogfx-hdf.sh` does.
2. With a driver that has no palette mode, ModePro with a rule for all screens. It is the user's to install: it may be passed on only whole.
3. On `rtgboard` nothing: the display changes over to the chipset's picture by itself (below).
4. For `intelgfx.card` the board draws again while a native screen is in front, which alone covers programs that use the chips. A small program of
   ours would pass `P96BD_MonitorSwitch` on. The board has to know where firmware's picture is from before the claim. This waits for a real card.
5. For `matrox.card` and `nvidia.card`, `FakeNativeModes` where they have a palette mode (from reading, not tried).

## `rtgboard`'s palette

Built 2026-12-27 (`docs/rtgboard-protocol.md` §6 and §10): the board takes pen numbers and 256 colours, and the host applies the colours when it
draws. With `FakeNativeModes` (`FAKE_NATIVE=1 scripts/patch-rtgboard-hdf.sh`) native screens open on that mode.
`FAKE_NATIVE=1 scripts/test-rtgboard-native-screens.sh` opens the same four screens, all of
which are seen in the right colours, changes after drawing included; the interlaced one, higher than the display, scrolls.

- Still not scaled: a 320x256 screen has the top left corner of 640x480. Since 2026-12-29 the PCs' boards have a mode of 320x256, and
  scale it; `FakeNativeModes` with that is not tried.
- Programs that use the chips or the bitplanes themselves are not helped.
- Not tried: real old programs, the mouse pointer on such a screen, dragging it, and HAM or half-brite colours.

## `rtgboard`'s switch

Built 2026-12-28 (`docs/rtgboard-protocol.md` §6a), and what images and users get: the first way of the table. The board draws the display itself, so it
can show either picture. When a native screen comes to the front, Picasso96 calls the driver's `SetSwitch(FALSE)`, and the display has the
chipset's picture until an RTG screen is in front again. That covers all that the chipset renderer can draw, at its own scale in the middle of
the display, with programs that use the chips or the bitplanes, and the pointer.

- `scripts/test-rtgboard-native-screens.sh`: the four screens, in the hosted runner. `scripts/test-q35-rtgboard.sh`: on the UEFI board and `board-pc`.
- Screens of the two kinds cannot be seen at the same time, by dragging one down, as with any real card.
- `FakeNativeModes` still has a use: it keeps the display's size.
- Not tried: real old programs.
