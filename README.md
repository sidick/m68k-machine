# m68k Machine (working title)

An Amiga without its custom chips, on modern hardware. It runs the unmodified
**Kickstart 3.2** and AmigaOS, or AROS 68k, on a 68040 that is emulated on 64-bit PCs
and ARM machines, with no operating system below it. Only what the OS itself needs of
the chipset is there. The rest is modern: disks, USB, network cards and sound
are driven by 68k drivers on the Amiga side, on the machine's real PCI bus.

It is for system-friendly programs, like the DraCo and Amithlon were. Games and demos
that use the custom chips are not a goal. Kickstart is not patched.

**So far it has only run in virtual machines (QEMU) and in the hosted runner, never on a
real PC or board.** You need your own Kickstart and AmigaOS: they are licensed, and not here.

## What works

| | In QEMU, on 64-bit PCs and ARM |
|---|---|
| Start | From UEFI on x86-64 and ARM64. PCs also from a plain BIOS (a trial: `docs/boot-without-uefi.md`) |
| System | Kickstart 3.2 to Workbench, AROS to its desktop. An AmigaOS 3.2 or 3.3 CD starts from its ISO file (`docs/hostblk-protocol.md` section 4a). AmigaOS 3.2 installs from it (`docs/usb-image.md`) |
| CPU | The project's own 68040 with MMU and FPU: CoreMark 829 on an Apple silicon Mac in the hosted runner (`docs/cpu-core-c2.md`) |
| Disks | SATA (AHCI, on PCs), NVMe, USB and virtio by Amiga drivers (`docs/boot-modules.md`), also in a partition of a PC's disk (`docs/virtual-drives.md`), or by the host through the `hostblk` card (`docs/storage.md`) |
| USB | The Neptune stack over `xhci.device`: keyboard and mouse, also in Kickstart's boot menu, and sticks (`docs/usb.md`) |
| PS/2 | `ps2.resource`: keyboard and mouse, on PCs (`docs/ps2.md`) |
| Network | virtio, Realtek and Intel cards through SANA-II (`docs/realtek-network.md`, `docs/intel-network.md`), and the internet with the PrismNet TCP/IP stack on virtio (`docs/pcie-library.md` section 14.6) |
| Sound | AHI on Intel HDA, with two fixes to the driver that are not in its release yet (`docs/sound.md`) |
| Date | The computer's, which the Amiga can set too (`docs/clock-protocol.md`) |
| Screen | The Amiga's native screen modes, drawn by the host. Picasso96 works with QEMU's virtio-gpu |

Many of these drivers are the work of others, [AmigaPorts](https://github.com/AmigaPorts) and
rondoval above all. They run on this project's `pcie.library`, most of them unmodified, and start
from ROM before DOS, so that Kickstart can boot from any of those disks.

**Missing:** any run on real hardware; Picasso96 on a real graphics card; drivers for IDE disks and
for USB 1 and 2 controllers; Secure Boot; ARM boards without UEFI firmware.

## Try it

**A USB stick** that starts on 64-bit PCs, with UEFI or only a BIOS, and on ARM machines with UEFI is built each night: the
[pre-release `nightly`](https://github.com/sidick/m68k-machine/releases/tag/nightly). It starts AROS as it is, and AmigaOS with
the image of your own CD. Read its README first: the Amiga can reach the computer's own disks.

**OpenKick**, a free replacement for Kickstart 3.1, works on that stick too: copy `OpenKick-a1200.rom` from
[its releases](https://github.com/lainejones/OpenKick/releases) (1.0.3 or later) to the first partition as `KICKSTART.ROM`. It is only the
ROM: you need your own Workbench 3.1 on a disk, and AmigaOS 3.2 does not run on it. The stick's README has the steps.

For building you need Rust (`rust-toolchain.toml` has the
version and the targets). QEMU runs the results.

**AROS in the hosted runner**, on macOS or Linux, with nothing but this repository. It
writes a picture of AROS's boot screen:

```sh
cargo run --release -p machine-hosted --bin machine-hosted -- \
    --rom assets/aros/aros-amiga-m68k-rom.bin --ext-rom assets/aros/aros-amiga-m68k-ext.bin \
    --max-frames 1500 --screenshot aros.png --screenshot-frame 1400
```

The runner has no window. It is the tool for development and tests: `--hostblk`, `--iso`, `--input-script`
and more are in its `--help`, and `docs/screenshots.md` and `docs/serial-debugging.md` tell how to look inside.

**Images for a virtual machine or a USB stick** are made from files you supply:

| Script | Makes |
|---|---|
| `scripts/build-vm-image.sh` | A disk for QEMU that starts AROS, or your Kickstart from its `dropin` folder with your Amiga disk (`AMIGA_HDF=`, `docs/vm-image.md`) |
| `scripts/build-usb-image.sh` | That stick, or one with your Kickstart and Amiga disk (`docs/usb-image.md`, `docs/nightly-images.md`) |
| `scripts/build-driver-rom.sh` | `DRIVERS.ROM`, the set of Amiga drivers and file systems (CD, FAT) that goes on such a stick |

The documents say what each of them needs. `nondistribution/README.md` lists the licensed
files, and where the project's tests look for them. **The Amiga has the PC's own disks within
reach** once it has drivers for them: a partitioning tool can overwrite any of them.

## How it is made

One `no_std` machine core has the memory map and all the devices that the guest sees. Around it is a thin layer
for each place it runs:

| Path | What |
|---|---|
| `crates/machine-core` | The machine: bus, the little of the chipset that is needed, Zorro III boards, the PCI bridge. No allocator, no dependencies |
| `crates/m68k-vp` | The project's own 68040. The [`m68k`](https://crates.io/crates/m68k) crate, in a fork, is the backup (`--cpu-core m68k-rs`) |
| `crates/ppc-vp` | A PowerPC (`docs/ppc-vp.md`). In the hosted runner it can run beside the 68k, for WarpOS programs (`docs/powerpc-library-notes.md`) |
| `crates/board-qemu-q35` | The UEFI board, for x86-64 and ARM64. The name is from its beginnings |
| `crates/board-pc` | The board for PCs with only a BIOS, started by the Limine boot loader, with nothing of the firmware left running |
| `crates/board-qemu-virt` | An early board for bare ARM64, kept as a test |
| `crates/board-cpu` | What the boards share: the CPU cores behind one interface, settings, interrupts |
| `crates/machine-hosted` | The runner for macOS and Linux, and the tests with real ROMs |
| `m68k/` | What runs on the Amiga side: boot ROMs, `pcie.library`, `prometheus.library`, `devicetree.resource`, drivers |
| `docs/` | Protocols of the devices, decisions, measurements |

Where to read on:

- `docs/device-ledger.md`: every device that the guest sees, and the rules for new ones
- `docs/combined-roadmap.md`: the plan, what is done and what comes next
- `docs/m68k-machine-proposal.md`: the original design; the `docs/adr-*.md` files have the decisions since
- `CLAUDE.md`: commands and rules for working on the code

```sh
cargo test -p machine-core
cargo test -p machine-hosted      # tests that need licensed files are skipped without them
```

Do not use `--workspace`: the boards only build for their own targets.

## Licence

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), as you like. `m68k/` is under
[MIT](m68k/LICENSE). AROS's ROMs in `assets/aros/` have their own licence, which is beside them. The Amiga drivers
of others are not part of this repository: the scripts fetch them, and an image with them on it
carries their licences too (GPL, MPL-2.0, BSD).
