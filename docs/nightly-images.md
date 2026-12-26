# Nightly stick images

**Status:** built 2026-12-26. The images start in QEMU; none has been on a real machine.

`.github/workflows/nightly.yml` makes two images from `main` each night on which it has changed, starts them in QEMU, and
puts them into the pre-release `nightly`, in place of the last ones. Nothing licensed is on them.

| Image | Starts on | As it is | With files of the user's on the first partition |
|---|---|---|---|
| `m68k-machine-usb.img` (`docs/usb-image.md`) | UEFI, x86-64 and ARM64 | AROS | `KICKSTART.ROM` and `AMIGA.ISO`: the AmigaOS CD |
| `m68k-machine-pc.img` (`docs/boot-without-uefi.md`) | 64-bit PCs, BIOS and UEFI | says that it wants a Kickstart | the same |

Both have `DRIVERS.ROM`. On the UEFI one `usb = guest` and `disk = guest` are set, which the board ignores without a
Kickstart. The AROS partition has boot priority -5, so a disk with AmigaOS, which has 0 as a rule, goes first.

## What CI cannot make

The drivers need a compiler that CI does not have, and the AROS nightly that works here
(2026-09-30) is no longer on AROS's site. `scripts/build-nightly-parts.sh TAG` makes both on a developer's machine, for a release
of this repository called TAG:

| File | |
|---|---|
| `DRIVERS.ROM` | `scripts/build-driver-rom.sh`. Drivers with a release of their authors' are that release |
| `DRIVERS-LICENSES.TXT` | What is in it, from where, and the licences. It is on the images too |
| `drivers-source.tar` | The source of each driver, with our changes to `xhci.device`, and the build scripts. GPL, MPL and APL ask for it |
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

- `scripts/test-public-images.sh`, in CI before anything is published: each image as a USB stick. The UEFI one has to reach
  AROS's desktop on x86-64 and ARM64, judged by the picture (`tools/is-aros-desktop.py`); the PC one has to start from BIOS and
  from UEFI and ask for a Kickstart. It also refuses an image with a Kickstart or an ISO on it.
- `IMAGE=FILE scripts/test-iso.sh`, by hand, as it needs licensed files: a Kickstart and the AmigaOS 3.2 CD copied to a
  finished image, nothing else changed. The CD starts, and copies a file to a hard disk that the Amiga's own driver runs. Passed on 2026-12-26
  for the PC image from BIOS, and the UEFI one on x86-64 and ARM64.

A change to how the images are made builds and tests them in its pull request, without publishing.
