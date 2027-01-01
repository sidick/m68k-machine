# Non-distributable media

Files the test suite needs but that this repository may not carry: Kickstart
ROMs, which are Cloanto's, and AmigaOS hard disk images, which contain
licensed Workbench media. Everything in this directory except this README is
ignored by git, so nothing here can reach a commit by accident.

Nothing here is required to build, and no test *fails* when it is missing —
the tests that use these files skip cleanly instead, so a fresh clone with no
media still goes green. What they need is a path that survives between runs,
which is the point of this directory: it previously lived in a session-scoped
temporary directory, and when that directory vanished the tests silently
skipped forever while still reporting success.

## What goes here

| File | What it is | Where it comes from |
|---|---|---|
| `m68k-machine.hdf` | Bootable AmigaOS 3.2.2 image: RDB, one `DH0` FFS partition, Picasso96 installed against the Graffity card | `tools/amibake/m68k-machine.toml`, built with [amibake](https://github.com/sidick/amibake) from licensed floppies, then `scripts/name-hdf.sh` — see `docs/storage.md` |
| `A1200.47.115.rom` | Kickstart 3.2.2 for the A1200 | Cloanto Amiga Forever, or an image dumped from hardware you own |
| `kickstart-3.1.rom` | Any Kickstart 3.1 image — 40.63 and 40.68 both shipped as 3.1, and the test asserts the major version rather than either one | as above |
| `kickstart-3.2.rom` | Any Kickstart 3.2 image; 3.2, 3.2.1 and 3.2.2 all report version 47 | as above |
| `kickstart-34.5.rom` | Kickstart 1.3, in its doubled 512 KB layout — exercises both the doubling detection and the "too old for Zorro III" path | as above, or `tools/amibake` |
| `kickstart-46.143.rom` | A byte-swapped image, which is why it is here: it is the fixture for the transparent byte-swap path | as above |
| `kickstart-47.7.rom` | Kickstart 3.2's first release | as above |
| `emu68/sata.device`, `emu68/virtionet.device`, `emu68/virtioblk.device` | AmigaPorts' unmodified drivers (MPL-2.0), run against this project's `pcie.library` | `scripts/build-amigaports-drivers.sh` (fetches and builds their source; also writes a `-PROVENANCE.txt` for each). Not licensed media, but kept out of the tree: it is their work, run as-is, never part of this repository |
| `emu68/intelhd.audio`, `emu68/INTELHD`, `emu68/IntelHdTone`, `emu68/IntelHdInfo` | AmigaPorts' AHI driver for Intel HDA sound, its mode file and test programs (MPL-2.0) | `scripts/build-amigaports-drivers.sh intelhd.audio`. In QEMU it needs two fixes: `intelhd.audio@8f77bf2` (`docs/sound.md`) |
| `ahi/ahi.device` | AHI 4.18's `User/Devs/ahi.device` | [Aminet](https://aminet.net/package/driver/audio/ahiusr_4.18) |
| `prismnet/PrismNet/` | A release of [PrismNet](https://github.com/lainejones/PrismNet), unpacked (GPL-3.0-only; run, never copied from) | Its `.lha`, unpacked here with `lha` |
| `m68k-machine-prismnet.hdf` | A disk with PrismNet over Emu68's `virtionet.device`, for the UEFI board | `scripts/patch-prismnet-hdf.sh nondistribution/prismnet/PrismNet` |
| `m68k-machine-emu68-virtionet.hdf` | The image that driver is tested from | `scripts/patch-emu68-virtionet-hdf.sh` |
| `amigaports/virtiogfx.card` | AmigaPorts' unmodified Picasso96 driver for QEMU's virtio-gpu (MPL-2.0), run against this project's `pcie.library` | `scripts/build-virtiogfx-card.sh` (builds their source in their CI's docker image; also writes `amigaports/virtiogfx-PROVENANCE.txt` and their licence). Their work, run as-is, never part of this repository |
| `openpci/` | Benjamin Vernoux' `openpci.library` 2.1 and `openpci_8139.device` 1.2 of 2005, 68k: the first period driver tried on `prometheus.library` (`docs/pci-library.md` §2b) | http://bvernoux.free.fr/DevPCI.php, unpacked by hand. Their work, run as-is, never part of this repository |
| `m68k-machine-virtiogfx.hdf` | `m68k-machine.hdf` with that card, a `VirtioGFX` monitor and a screen mode that opens Workbench on the GPU | `scripts/patch-virtiogfx-hdf.sh` |
| `AmigaOS3.2CD.iso` | The CD of AmigaOS 3.2, booted as it is by `--iso` | Hyperion Entertainment's, bought. A link to it will do (`M68K_TEST_ISO`) |
| `DRIVERS.ROM` | The 68k drivers that start before DOS, in one file (GPL, MPL-2.0 and BSD-2-Clause; `DRIVERS-PROVENANCE.txt`) | `scripts/build-driver-rom.sh` (`docs/boot-modules.md` section 3) |
| `emu68-stack/nvme.device` | The unmodified `nvme.device` 1.10 (GPL-2.0), for `NAME=nvme.device scripts/test-q35-boot-module.sh` | By hand, from release 2.4.2 of https://github.com/rondoval/emu68-driver-stack. Their work, run as-is, never part of this repository |
| `amipart/AmiPart`, `amipart/pfs3aio` | The partitioning tool and the PFS3 file system that `scripts/test-q35-blank-disk.sh` and the installer run on the Amiga | `scripts/fetch-amipart.sh` (1.1 Beta1, checks the SHA-256); `pfs3aio` 19.2 by hand. Run as-is |
| `m68k-machine-install.hdf` | `m68k-machine.hdf` with AmiPart and the installer that prepares a disk (`docs/install-to-disk.md`) | `scripts/patch-install-hdf.sh` |
| `emu68/ListDeviceTree` | Emu68-tools' own, unmodified release build of `ListDeviceTree` (MPL-2.0), the independent oracle for this project's `devicetree.resource` | `scripts/fetch-emu68-listdevicetree.sh` (downloads their v1.1 release, checks both SHA-256s, writes `emu68/listdevicetree-PROVENANCE.txt`). Their work, run as-is, never part of this repository |
| `emu68/realteknet.device`, `emu68/RealtekNetInfo`, `emu68/SanaStress-realteknet` | AmigaPorts' driver for Realtek network cards and its programs (MPL-2.0) | `scripts/build-amigaports-drivers.sh realteknet.device` (`docs/realtek-network.md`) |
| `emu68/intelgigabit.device`, `emu68/IntelGigabitInfo`, `emu68/SanaStress-intelgigabit` | AmigaPorts' driver for Intel network cards and its program (MPL-2.0) | `scripts/build-amigaports-drivers.sh intelgigabit.device` (`docs/intel-network.md`) |
| `ppc/powerpc.library`, `ppc/ppc.rom` | Both halves of Emu68's `powerpc.library` (MPL-2.0 and MIT), from its release 26.0 | `scripts/fetch-powerpc-library.sh` (checks the SHA-256s). Their work, run as-is, never part of this repository (`docs/powerpc-library-notes.md`) |
| `m68k-machine-ppcprobe.hdf` | `m68k-machine.hdf` running `PPCProbe` at boot | `scripts/patch-ppcprobe-hdf.sh` |
| `m68k-machine-warpos.hdf`, `warpos-work.hdf` | WarpOS programs from Aminet and volamos' issue 739, on a volume for `--pktvol`, and `m68k-machine.hdf` running them at boot | `scripts/warpos-programs.sh` (checks the SHA-256s). Their authors' work, run as-is, never part of this repository |
| `m68k-machine-warpos-graphics.hdf`, `warpos-graphics-work.hdf` | The same for WarpOS programs that draw, with `rtgmaster.library`, and Picasso96's `cybergraphics.library` from your own archive | `scripts/warpos-graphics.sh` (checks the downloads' SHA-256s) |
| `ppc-soak/` | Everything that the soak of both processors at once needs (`docs/smp-plan.md` section 7.4): your Kickstart and AmigaOS, the WarpOS programs, and volamos' switchprobe | `scripts/ppc-soak-images.sh`, after `warpos-programs.sh` |
| `usb/` | `xhci.device` (GPL, built with two changes), rondoval's USB stack Neptune as released, the files of both that start before DOS in `boot/`, and our `UsbTest` | `scripts/build-usb.sh` (`docs/usb.md`) |
| `m68k-machine-listdt.hdf` | `m68k-machine.hdf` running that tool once at boot into `SYS:listdt.log` | `scripts/patch-listdt-hdf.sh` |

Each is overridable by environment variable — `M68K_TEST_HDF`,
`M68K_TEST_KICKSTART`, and `M68K_TEST_KICKSTART_3_1` / `_3_2` / `_34_5` /
`_46_143` / `_47_7` — so an existing copy elsewhere on disk can be pointed at
without being duplicated in here.

The Kickstart images beyond the first exist because `machine-core`'s
`rom.rs` checks `identify()` against *real* ROMs rather than synthetic
headers: doubled layouts, byte-swapped images, and version floors are all
things it is easy to get subtly right on a hand-made fixture and wrong on a
real one. Those tests used to read them from absolute paths inside other
checkouts on one developer's machine, which broke the moment those checkouts
moved — hence copies here, under a path this project owns.

AROS needs none of this. It is freely redistributable and so is vendored
directly at `assets/aros/`, which is why the AROS tests run unconditionally
while these skip.
