# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## What this is

A chipset-less Amiga on modern hardware: one Rust host with a `no_std`
machine core and its own 68040 core (`m68k-vp`; the `m68k` crate, a pinned
personal fork — by `rev`, never `branch` — is the backup), booting unmodified Kickstart
3.2 and AROS 68k. Native devices designed for this machine replace
emulated silicon wherever bootstrapping allows. Read
`docs/device-ledger.md` before adding or extending any guest-visible
device — it carries the standing rules (native-first; never hardcode
AUTOCONFIG-placed addresses — ask `MachineBus`/`GuestMemory`, never
compare against constants; 68k drivers for PC/virtual hardware are
written to run on x86sume too, through `pcie.library`/`devicetree.resource`
only) and the permanent/capped/bring-up status of
every device. `docs/combined-roadmap.md` has the phase plan;
`docs/adr-000*.md` record the load-bearing decisions.

## Commands

```sh
cargo test -p machine-core                # unit suite (no fixtures needed)
cargo test -p machine-hosted             # includes real-ROM tests; skip cleanly without fixtures
cargo test -p machine-hosted --test real_rom -- <test_name> --nocapture   # one real-ROM test
cargo fmt --all -- --check               # CI gate
cargo clippy -p machine-core --all-targets -- -D warnings                 # CI gate (also machine-hosted)
cargo clippy -p board-qemu-virt --target aarch64-unknown-none -- -D warnings
cargo clippy -p board-qemu-q35 --target x86_64-unknown-uefi -- -D warnings
cargo clippy -p board-pc --target x86_64-unknown-none -- -D warnings
```

- **Never `cargo build/test --workspace`**: the board crates are
  bare-metal-only and need explicit `--target` (see the comment in the
  workspace `Cargo.toml`). Build them with `-p <crate> --target <triple>`.
- **Run fmt + clippy before every commit** — CI enforces both and has
  caught missed fmt before.
- Board smoke tests under QEMU: `scripts/run-qemu-virt.sh` /
  `run-qemu-q35.sh`, asserted via `scripts/check-serial-markers.sh`.
  Re-run these after touching `machine-core`; `cargo test` does not
  cover the boards, and they have silently broken before.
- m68k guest code (`m68k/*/`): built by the matching
  `scripts/build-*.sh` (amiga-gcc + vasm at `/opt/amiga/bin`, vasm no newer than 2.0f: `scripts/lib/vasm.sh`; NDK 3.2
  headers at `~/src/amiga-gcc/projects/NDK3.2/Include_H`). Built
  binaries are committed (see each script's verification steps).
- Test boot images: built by amibake
  (`~/src/amibake/.venv/bin/amibake build tools/amibake/m68k-machine.toml`)
  and then `scripts/name-hdf.sh` (names the volume LiveWorkbench)
  into `nondistribution/` (licensed media, git-ignored; real-ROM tests
  skip cleanly when absent — see `nondistribution/README.md`). Extra
  files for specific test images are added **post-generation** via
  `scripts/patch-*-hdf.sh` (xdftool), not by modifying amibake.

## Architecture

- `crates/machine-core` — `#![no_std]`, dependency-free, allocator-free
  (borrows all backing storage from the caller). `MachineBus` owns the
  guest memory map; devices are structs it ticks. Guest-visible devices:
  chipset/CIAs/planar renderer/blitter (capped — new display work goes
  to RTG, not here), Zorro III AUTOCONFIG (`autoconfig.rs`), fast RAM,
  `hostblk` (block storage, doorbell + INT2), `pktport` (DosPacket
  transport to host filesystems), `rtgboard` (RTG display), `input`,
  `sysboard.rs` (one board for `input`, `dtboard`, `clock` and `timer`: `docs/system-board.md`),
  `dtboard` + `fdt.rs` (the machine's own device tree, generated from the
  live map: `docs/devicetree-resource.md`), `clock` (the host's date, `docs/clock-protocol.md`), `timer` (the counter that drivers of the Emu68 family look for, `docs/timer.md`), `pcibridge` + `pci.rs` (`PciBackend` seam; `VirtioNetStub` and
  `VirtioBlk` are real virtio device models, `docs/virtio-disk.md`). `pace.rs` keeps device time on the host's clock,
  for the hosted `max` mode and the UEFI board alike. Register-file idiom: one hot byte per
  4-byte-aligned slot, u32s as four big-endian byte lanes; checked
  arithmetic on every guest-controlled value; hostile input fails
  closed, never panics.
- `crates/m68k-vp` — `#![no_std]`: the project's own 68040 core (decoder,
  IR, interpreter, MMU, FPU), the default since 2026-12-23
  (`docs/cpu-core-c2.md`). m68k-rs is the backup: `--cpu-core m68k-rs`, the
  boards' `m68k-rs` feature, and whatever needs cycle counts (`--cpu-speed cycle`). `src/fpu/soft/` is adapted from m68k-rs (MIT). `fuzz.rs` checks it against m68k-rs.
- `crates/vp-jit` — `#![no_std]`: an assembler for aarch64 and one for x86-64 that take the same orders, and memory to run code from, for the JIT (`docs/jit-plan.md`). What an IR op becomes
  is in `m68k-vp`'s `src/jit/` (feature `jit`): `lower.rs` for every host, and `on_a64.rs` and `on_x64.rs` for what each does its own way. `machine-hosted` uses it by default at `max` (`--jit off`), and `--replay --jit on` checks a whole boot of it against a log. `--show-native all` with
  `tools/jit-listing.py` shows what it makes of the guest's code. Its fuzz against the interpreter: `cargo test --release -p m68k-vp --features jit` (on an ARM Mac also `--target x86_64-apple-darwin`); its speed: `cargo run --release -p m68k-vp --features jit --example bench`.
  The boards have it by default too: `jit = off` in `M68K.CFG` (`JIT=off scripts/run-qemu-virt.sh`) for none. `jit = check` tries each block against the interpreter on the target
  itself: `JIT=check scripts/test-q35-rtgboard.sh` boots Workbench so (`ARCH=aarch64` or `BOARD=pc` too).
- `crates/ppc-vp` — `#![no_std]`: a fast PowerPC (`Ppc` user mode, `System` with supervisor mode) made from volamos' `volamos-ppc`, which its fuzz compares it with
  (`docs/ppc-vp.md`), and `tools/ppc-system-qemu.py` its exceptions with QEMU's 750. `machine-hosted --ppc-rom` runs it beside the 68k for Emu68's `powerpc.library` (`machine-core`'s `ppc.rs`, `docs/powerpc-library-notes.md` section 5). The PC's boards have it with `ppc = yes`: on a second processor after a start from UEFI on x86-64 (`board-cpu`'s `second.rs`, `beside.rs`, `apic.rs`), otherwise in turns with the 68k (`ppc.rs`); `scripts/test-q35-ppc.sh` (`SMP=1` for turns), `scripts/test-proxmox-ppc.sh`, and a disk with WarpOS programs for both by `scripts/ppc-board-image.sh`. Hosted, the two run at once at `max` (`ppc_thread.rs`; `--ppc-jitter SEED` delays what they say to each other; its soak: `scripts/ppc-soak-images.sh`), and take turns at `fixed` or with `--ppc-thread off` (`--ppc-turns SEED`: of random length); that they say through `machine-core`'s `link.rs`, whose order of events `machine-hosted`'s `tests/link_model.rs` goes through (`--release`), with `tests/two_processors.rs` for the real cores (`docs/smp-plan.md`). Feature `jit` (`src/jit/`, on by default where the direct map is; `--ppc-jit off`): native code, as for the 68k; its fuzz is
  `cargo test --release -p ppc-vp --features jit`, its speed `--example bench` with the same feature.
- `crates/ppc-beside` — `#![no_std]`: what runs the PowerPC at the same time as the 68k, wherever it does: `machine-hosted`'s thread and a board's second processor.
- `crates/board-cpu` — `#![no_std]`: either CPU core behind one interface
  for the board crates, chosen at build time.
- `crates/machine-hosted` — std runner: boots real ROMs, hosts the
  filesystem service (`pktvol.rs`, over the published `amiga-rdb`/
  `amiga-ffs` crates), net/serial/input backends, `--screenshot`/
  `--inspect` diagnostics. Its `tests/real_rom.rs` is where end-to-end
  proofs live.
- `crates/board-qemu-virt` / `board-qemu-q35` — bare-metal board layers
  (aarch64 / x86-64 UEFI) over the same core. `board-qemu-q35` also builds for
  `aarch64-unknown-uefi` (`ARCH=aarch64 scripts/run-qemu-q35.sh`) and has an
  interactive mode (`\M68K.CFG` on the ESP) used by the try-it VM image
  (`scripts/build-vm-image.sh`, `docs/vm-image.md`). `VNC=:1` on the run
  scripts serves the display over VNC (password printed at start, for
  macOS Screen Sharing; `vm/vnc.sh`); `tools/rfb_client.py` drives it
  (screenshot/click/menu/type) while you watch in a viewer.
  `scripts/test-proxmox.sh` boots the USB image, with either PC board, on a real x86-64 processor: a VM that `tools/proxmox.py` runs, by a token outside the repository. `scripts/test-proxmox-usb.sh` starts it from a USB stick, with keyboard and mouse: `tools/proxmox_usb.py` is all three. `scripts/test-proxmox-install.sh` runs the installer there, on a disk of its own.
- `crates/board-pc` — trial: a PC started by the Limine boot loader from BIOS or UEFI, with no
  firmware service left running (`docs/boot-without-uefi.md`).
- `m68k/` — the guest-side stack (MIT, own LICENSE): DiagArea boot ROMs
  in vasm (`hostblk-rom`, `input-rom`, `pktport-rom`, `clock-rom`, `system-rom` — read
  `hostblk-diagrom.s`'s header for the two addressing regimes and the
  vasm `dc.w` no-spaces trap), and gcc-built drivers/libraries
  (`rtgboard-card`, `prometheus-library`, `pcie-library`, `virtionet-device`,
  `devicetree-resource`), `installer` (`Prepare-disk` on the stick: an Installer script and the program `DiskWork`, which prepare an empty disk, `docs/install-to-disk.md`; by hand from Linux, `docs/install-by-hand.md`, whose commands `scripts/test-install-by-hand.sh` runs), and `boot-modules`, which starts drivers from the pcibridge
  board's ROM before DOS (`docs/boot-modules.md`;
  `pcie-library`, `boot-modules` and `devicetree-resource` are built with the AmigaDev 16.2 GCC under
  `/opt/m68k-amigaos-gcc-16.2`, a symlink to the current release candidate,
  the rest still with `/opt/amiga/bin`). Different release candidates emit
  different bytes, so a rebuild after a toolchain update changes committed
  binaries with no source change. Each
  device has a `docs/*-protocol.md` contract document — the register
  map is specified there, not discovered from code.

## Hard-won project rules

- **Silent failure is this platform's norm.** Verify positively; never
  read absence of a complaint as success. Self-consistent unit tests
  have repeatedly passed over real bugs — end-to-end evidence (serial
  markers, screenshot baselines, real-ROM boots) is the standard for
  "done", and oracles (Copperline — GPL, run but never copy; devsoak/
  devtest; differential tests) are reached for early.
- **Licensing firewall.** GPL/APL/LGPL/MPL-2.0 sources (Copperline,
  WinUAE, AROS, openpci, Emu68 and Emu68-tools incl. pcie.library) are
  read-never-copy oracles. MPL-2.0 is file-level copyleft: a copied or
  closely paraphrased MPL file would have to stay MPL inside our MIT
  `m68k/` tree. Record the ABI facts needed (LVOs, registers, tags,
  error codes, semantics) in our own docs first, then implement from
  those docs, never from the source; write our own headers rather than
  copying theirs. Their built driver binaries are separate works and
  may be run as-is. The owner's own BSD-2
  projects are freely copyable and are the preferred references:
  `~/src/amirfb` (working P96 card driver), `~/src/sana2loop` (SANA-II
  device + `docs/sana2-notes.md` + SanaConform), `~/src/amipilot`
  (input injection, object-level GUI automation over `--serial-tcp`).
  Record provenance in docs.
- **Docs move with code.** Ledger rows, protocol docs, and ADR status
  lines are updated in the same commit that makes them true or stale.
  The ledger has twice described finished work as pending — when a
  "not yet built" claim matters, check `m68k/` and the code before
  trusting it.
- Commit style: short narrative subject in the repo's voice (see
  `git log`), body explaining the why.
