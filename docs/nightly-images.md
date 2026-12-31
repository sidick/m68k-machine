# The nightly stick image

**Status:** built 2026-12-26; one image instead of two since the same day. It starts in QEMU; it has not been on a real machine.

`.github/workflows/nightly.yml` makes `m68k-machine-usb.img` (`docs/usb-image.md`) from `main` each night on which it has changed, starts
it in QEMU, and puts it into the pre-release `nightly`, in place of the last one. Nothing licensed is on it: it starts
AROS, and AmigaOS once the user has copied the image of its CD to the first partition as `AMIGA.ISO`.

## What CI cannot make

The drivers need a compiler that CI does not have, and AROS's site keeps a nightly for only some days.
The disk is of the same one as the ROM (`assets/aros/PROVENANCE.md`): 2026-12-26. `scripts/build-nightly-parts.sh TAG` makes both on a developer's machine, for a release
of this repository called TAG:

| File | |
|---|---|
| `DRIVERS.ROM` | `scripts/build-driver-rom.sh`. Drivers and file systems with a release of their authors' are that release |
| `DRIVERS-LICENSES.TXT` | What is in it, from where, and the licences. It is on the image too |
| `drivers-source.tar` | The source of each driver, with our changes to `xhci.device` and `nvme.device`, and the build scripts. GPL, LGPL, MPL and APL ask for it |
| `aros-disk.hdf.xz` | The AROS system disk (APL 1.1) |
| `AmiPart`, `AmiPart.info`, `AMIPART-LICENSES.TXT` | John Hertell's partition program (MIT), for `Prepare-disk` (`install-to-disk.md`). 1.1 is a beta at an address whose file its author replaces, so CI cannot fetch it by checksum there. From `image-parts-4` on |

`vm/nightly-parts.txt` names that release and has the sums. `scripts/fetch-nightly-parts.sh` takes nothing else.

AmiPart is taken from `nondistribution/amipart`, by checksum: the copy that `scripts/test-install.sh` was run with.

To change a part: build with the next TAG, publish it, and then commit the new `vm/nightly-parts.txt`:

```sh
scripts/build-nightly-parts.sh image-parts-5
gh release create image-parts-5 target/parts/{DRIVERS.ROM,DRIVERS-LICENSES.TXT,drivers-source.tar,aros-disk.hdf.xz,AmiPart,AmiPart.info,AMIPART-LICENSES.TXT,SHA256SUMS} \
    --latest=false --title "Parts for the stick images (5)" --notes "Drivers, the AROS disk and AmiPart: docs/nightly-images.md"
```

A release that is in use stays as it is: its images point to it for the source.

**Later:** once every driver has a release of its own, CI can pack `DRIVERS.ROM` itself. Missing on 2026-12-26: `virtioblk.device`,
`virtionet.device`, `realteknet.device`, `intelgigabit.device`, `ps2.resource`, and `xhci.device`, which first needs its pull request 1, and an `nvme.device` that runs on a PC. The next one
of its author finds a clock in our device tree (`docs/timer.md`), but still needs the changes to its tasks' stack and its DMA memory for AROS (`docs/usb.md` §3).

## Tests

- `scripts/test-public-images.sh`, in CI before anything is published: the image as a USB stick has to reach
  AROS's desktop on x86-64 from UEFI and from a BIOS, and on ARM64, judged by the picture (`tools/is-aros-desktop.py`). From a 32-bit UEFI by hand (`uefi-ia32`), as Ubuntu has no such firmware. It also refuses an image with a Kickstart or an ISO on it.
  Each computer has an NVMe disk too. A `BAD handler port` in the log is a failure even when the desktop is there (below).
- `IMAGE=FILE scripts/test-iso.sh`, by hand, as it needs licensed files: a Kickstart and the AmigaOS 3.2 CD copied to a
  finished image, nothing else changed. The CD starts, and copies a file to a hard disk that the Amiga's own driver runs. Passed on 2026-12-26
  for the PC image from BIOS, and the UEFI one on x86-64 and ARM64.

A change to how the image is made builds and tests it in its pull request, without publishing.

## AROS crashed now and then (found 2026-12-27)

One build of a dozen failed (none of 98 starts by hand did): AROS's `DH0` died with "Hardware bus fault" while the disk was being read. Up to `image-parts-2` the ROM was the
nightly of 2026-09-04, whose library loader used a directory lock after its owner had freed it (fixed in AROS on 2026-11-04). Each start did
so 18 times and mostly got away with it. The log said it each time: `[DoPkt] ... BAD handler port`.

The newer AROS brought out two faults in the drivers, which `scripts/build-usb.sh` now repairs in both `xhci.device` and `nvme.device`
(`docs/usb.md` §3): the place of a new task's arguments, and the Raspberry Pi's timer. The second had been there all along: **with an
NVMe disk in the computer, the images up to then crashed at every start of AROS.** AmigaOS was not affected.

A third came to light with the installer (2026-12-31): AROS's list of free memory broke now and then when the NVMe driver took more DMA memory, seen after a restart and under load. It is repaired from `image-parts-4` on (the same section).
