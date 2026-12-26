# The nightly stick image

**Status:** built 2026-12-26; one image instead of two since the same day. It starts in QEMU; it has not been on a real machine.

`.github/workflows/nightly.yml` makes `m68k-machine-usb.img` (`docs/usb-image.md`) from `main` each night on which it has changed, starts
it in QEMU, and puts it into the pre-release `nightly`, in place of the last one. Nothing licensed is on it: it starts
AROS, and AmigaOS once the user has copied the image of its CD to the first partition as `AMIGA.ISO`.

## What CI cannot make

The drivers need a compiler that CI does not have, and the AROS nightly that works here
(2026-09-30) is no longer on AROS's site. `scripts/build-nightly-parts.sh TAG` makes both on a developer's machine, for a release
of this repository called TAG:

| File | |
|---|---|
| `DRIVERS.ROM` | `scripts/build-driver-rom.sh`. Drivers and file systems with a release of their authors' are that release |
| `DRIVERS-LICENSES.TXT` | What is in it, from where, and the licences. It is on the image too |
| `drivers-source.tar` | The source of each driver, with our changes to `xhci.device`, and the build scripts. GPL, LGPL, MPL and APL ask for it |
| `aros-disk.hdf.xz` | The AROS system disk (APL 1.1) |

`vm/nightly-parts.txt` names that release and has the sums. `scripts/fetch-nightly-parts.sh` takes nothing else.

To change a part: build with the next TAG, publish it, and then commit the new `vm/nightly-parts.txt`:

```sh
scripts/build-nightly-parts.sh image-parts-2
gh release create image-parts-2 target/parts/{DRIVERS.ROM,DRIVERS-LICENSES.TXT,drivers-source.tar,aros-disk.hdf.xz,SHA256SUMS} \
    --latest=false --title "Parts for the stick images (2)" --notes "Drivers and the AROS disk: docs/nightly-images.md"
```

A release that is in use stays as it is: its images point to it for the source.

**Later:** once every driver has a release of its own, CI can pack `DRIVERS.ROM` itself. Missing on 2026-12-26: `virtioblk.device`,
`virtionet.device`, `realteknet.device`, `intelgigabit.device`, `ps2.resource`, and `xhci.device`, which first needs its pull request 1.

## Tests

- `scripts/test-public-images.sh`, in CI before anything is published: the image as a USB stick has to reach
  AROS's desktop on x86-64 from UEFI and from a BIOS, and on ARM64, judged by the picture (`tools/is-aros-desktop.py`). From a 32-bit UEFI by hand (`uefi-ia32`), as Ubuntu has no such firmware. It also refuses an image with a Kickstart or an ISO on it.
- `IMAGE=FILE scripts/test-iso.sh`, by hand, as it needs licensed files: a Kickstart and the AmigaOS 3.2 CD copied to a
  finished image, nothing else changed. The CD starts, and copies a file to a hard disk that the Amiga's own driver runs. Passed on 2026-12-26
  for the PC image from BIOS, and the UEFI one on x86-64 and ARM64.

A change to how the image is made builds and tests it in its pull request, without publishing.
