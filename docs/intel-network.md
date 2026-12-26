# Intel network cards

**Status:** tried 2026-12-26. AmigaPorts' `intelgigabit.device` (`6629239`, MPL-2.0) runs unmodified over
this project's `pcie.library` on the three Intel gigabit cards that QEMU has, on x86 and ARM. Not
tried here on a real one. Its own README reports an I219 in a laptop, under Emu68.

## 1. Running it

- `scripts/build-amigaports-drivers.sh intelgigabit.device` builds the driver, `IntelGigabitInfo` and
  `SanaStress-intelgigabit`.
- `scripts/test-q35-sana.sh nondistribution/emu68/intelgigabit.device CARD nondistribution/emu68/IntelGigabitInfo`,
  and `CARD=CARD scripts/test-q35-prismnet.sh` with TCP/IP. `CARD` is `e1000`, `e1000e` or `igb`.
  `docs/realtek-network.md` section 1 says what the two do.
- **The driver takes every Intel card it knows, in bus order.** `scripts/run-qemu-q35.sh` has an `e1000e`
  for the board's own interrupt checks, which would be unit 0. The tests leave it out, with
  `E1000E=no`; do the same when trying the driver by hand.

## 2. Results

Every run passed.

| QEMU's card | | interrupts, x86 | `test-q35-sana.sh` | PrismNet |
|---|---|---|---|---|
| `e1000` (`8086:100e`) | PCI, 8254x | INTx | x86, ARM | x86, ARM |
| `e1000e` (`8086:10d3`) | PCI Express, 82574L | message | x86, ARM | x86, ARM, x86 behind a PCI bridge |
| `igb` (`8086:10c9`) | PCI Express, 82576 | message | x86, ARM | x86, ARM, x86 with `CARDS=old` |

On ARM all of them have INTx.

| PrismNet | download | upload | connections |
|---|---|---|---|
| x86, emulated on a Mac, all three | 970 to 1000 KB/s | 560 to 580 KB/s | 53 to 99/s |
| ARM, native, `e1000` | 9520 KB/s | 10240 KB/s | 360/s |
| ARM, native, `e1000e` | 5860 KB/s | 10090 KB/s | 1679/s |
| ARM, native, `igb` | 3490 KB/s | 9810 KB/s | **5/s** |
| ARM, native, QEMU kept awake, `e1000e` and `igb` | 10190 to 10500 KB/s | 9640 to 9670 KB/s | 715 to 722/s |

The slow figures for `igb` are QEMU's, as with the RTL8139 (`docs/realtek-network.md` section 2).

## 3. Not tried

Real hardware; the chips QEMU does not have, which are most of those the driver knows (chipset
network from the 82566 to the I219, the I210 and I211); two cards at once.
