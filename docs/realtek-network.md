# Realtek network cards

**Status:** tried 2026-12-26. AmigaPorts' `realteknet.device` (`c49e1e6`, MPL-2.0) runs unmodified over
this project's `pcie.library` on QEMU's `rtl8139`, on x86 and ARM. **That is the only Realtek chip QEMU
has.** The gigabit chips (8168, 8111, 8169) use other code in the driver that has never run
anywhere, and the normal build leaves them alone. So this says nothing about a LattePanda Alpha's
RTL8111.

## 1. Running it

- `scripts/build-amigaports-drivers.sh realteknet.device` builds the driver, `RealtekNetInfo` and
  `SanaStress-realteknet`.
- `scripts/test-q35-sana.sh`: the driver alone. It pings, restarts the Amiga with the card
  receiving, and then twice sends 600 pings of 1 to 1472 bytes, offline and online again after
  every 150, with the driver unloaded in between. Then sana2loop's SanaConform. Takes other
  drivers and cards as arguments.
- `CARD=rtl8139 scripts/test-q35-prismnet.sh`: with TCP/IP. DHCP, ping, downloads with a checksum, upload.
- The driver treats QEMU's card as an 8139C+. For its other mode, that of the original 8139:

```sh
OUT_DIR=$PWD/nondistribution/emu68/rtl8139 DEFINES=-DRTL_TEST_FORCE_8139 \
    scripts/build-amigaports-drivers.sh realteknet.device
scripts/test-q35-sana.sh nondistribution/emu68/rtl8139/realteknet.device
```

## 2. Results

| | 8139C+ | original 8139 mode |
|---|---|---|
| `test-q35-sana.sh`, x86 and ARM | passes | passes |
| PrismNet, ARM | passes | passes |
| PrismNet, x86: as it is, `CARDS=old`, `BEHIND=bridge` | passes | not run |

The card has no message interrupts, only INTx.

| PrismNet | download | upload | connections |
|---|---|---|---|
| x86, emulated on a Mac | 990 to 1020 KB/s | 550 to 590 KB/s | 61 to 74/s |
| ARM, native | 1600 KB/s | 1010 KB/s | **2/s** |
| ARM, native, QEMU kept awake | 11260 KB/s | 9280 KB/s | 696/s |
| for comparison, `virtionet.device`, ARM, native | 9860 KB/s | 8880 KB/s | 1355/s |

**The slow ARM figures are QEMU's.** In a capture of the traffic, the Amiga's request for a
connection leaves at once, and the answer of QEMU's user network comes 0.5 s later. It is gone
when something else wakes QEMU's main loop all the time (here: a query on its control socket
every 0.5 ms). So QEMU does not notice by itself that this card has given its network
something to wait for. Measure a driver's speed with that in mind.

## 3. Not tried

Real hardware of any kind; the original mode with TCP/IP on x86; `openpci_8139.device` against it
on ARM, which does not work there because the board has no port I/O on ARM.
