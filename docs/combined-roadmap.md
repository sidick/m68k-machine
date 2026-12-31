# Roadmap — m68k Machine (working title)

*Sequencing the unified machine (one Rust host, ARM + x86 board layers) to "basically usable". Companion to `m68k-machine-proposal.md` (v2, which supersedes the separate ARM/x86 proposals).*

*Revised 2026-12-10 against what has actually been built, and its status on 2026-12-26. The phases are the original plan's and each exit line is quoted as originally written; each now carries its status, and where the work went a different way from the plan the difference is recorded rather than smoothed over ("What changed from the plan", below). Git history has the original text.*

**Definition of "basically usable"** (per platform): boots unattended from a maintained image to Workbench on RTG, with keyboard, mouse, storage and network, on (a) QEMU/KVM on commodity hardware and (b) at least one bare-metal target — Kickstart 3.2 first, AROS 68k gating from Phase 4. (Storage was "MIRAGE storage" when this was written; the machine's storage is `hostblk`, ADR 0003.)

**AROS is handy, not a gate (owner, 2026-12-13).** "AROS 68k gating from Phase 4" above and "AROS gate" in Phase 4's title are kept as written, but superseded: AROS is useful (freely redistributable, so it carries CI and the try-it image), and nothing waits on it. Kickstart 3.2 is the target; an AROS-only gap or bug is recorded and worked around where cheap, never a reason to hold back a step. The AROS ROM smoke test stays in CI as a cheap regression check on the core.

**Standing note:** there is one host, so "ARM vs x86" is a board-layer question, not a fork. Since 2026-12-10 it is barely even that: the UEFI board (`board-qemu-q35`) is one crate built for both `x86_64-unknown-uefi` and `aarch64-unknown-uefi`.

---

## Where things stand (2026-12-26)

| Phase | Status |
|---|---|
| 0 — Foundations | **Done**, except the Rock 5B week-one checks, which were never run (`rock5b-week-one.md` is still a blank form) |
| 1 — Blind boot | **Done** |
| 2 — Visible Workbench | **Done** |
| 3 — The m68k stack under emulation | **Exit met 2026-09-15**, in the hosted runner |
| (unplanned) Speed work, own CPU core | **Done:** `m68k-vp` is the default core everywhere since 2026-12-23 (`cpu-core-c2.md`). A JIT for it is the default in the hosted runner and on all boards since 2026-12-30 (`jit-plan.md`, steps 1 to 5), measured on x86-64 in a VM; a PC of our own is next. The PowerPC has one too, hosted, on by default (step 6) |
| 4 — Real hardware via KVM + AROS gate | **Under way.** All that QEMU can show is built: real PCIe, interrupts, and 68k drivers for disks, USB, network, sound and PS/2. What needs physical machines (KVM on Linux, VFIO, the period-card rig, Rock 5B numbers) has not started |
| 5 — Standalone machine | **Prepared, in QEMU:** one USB stick image for PCs with UEFI or only a BIOS and for ARM64 with UEFI (`usb-image.md`), which starts AROS, or AmigaOS with the user's files. It has not been on a real machine |
| 6 — Comfort and depth | Some items done early (host-side filesystems, sound by a driver of AmigaPorts'), the rest untouched |

Against the definition of "basically usable", per place the machine runs:

| | Hosted runner (`machine-hosted`) | UEFI board under QEMU, x86-64 and ARM64 | `board-pc` under QEMU (trial, BIOS and UEFI) |
|---|---|---|---|
| Unattended boot to a desktop | Yes: Kickstart 3.2.2 to Workbench (the Phase 3 gate) | Yes: AROS to Wanderer from the images; Kickstart 3.2.2 to Workbench; the AmigaOS 3.2 CD from its ISO | Kickstart 3.2.2 to a shell from the Amiga's disk, the AmigaOS 3.2 CD to its desktop, and AROS to Wanderer |
| RTG | Yes (`rtgboard` + our P96 `.card`) | `virtiogfx.card` on QEMU's virtio-gpu, on that card's own screen, or as the only one. `rtgboard` at the display's size since 2026-12-28 (`rtgboard-protocol.md` §6b), which a real PC would have too: not tried there | Yes, `rtgboard` |
| Keyboard and mouse | Yes (native `input` card) | Yes: the `input` card from virtio-input or firmware, or the Amiga's own USB (`usb.md`) and PS/2 (`ps2.md`, x86) drivers. Firmware has never delivered a pointer event in QEMU, and gives press-only keys | Yes, by the Amiga's own drivers |
| Storage | Yes (`hostblk`, plus host-side filesystems over `pktport`) | Yes: `hostblk` over UEFI Block I/O, or booting with the Amiga's own drivers from SATA (x86), NVMe, USB and virtio (`boot-modules.md`) | Yes, by the Amiga's own drivers |
| Network | **Proof of chain only:** there is no backend to a real network (tap/socket `NetBackend` deferred) | Yes: TCP/IP with PrismNet over virtio-net; Realtek and Intel cards pass SANA-II tests | Not tried; the same bus and drivers |
| Hardware virtualisation | n/a | Hypervisor.framework on Apple silicon; **KVM not yet run** | Not yet run |

Nothing has run on real hardware. So the gaps between today and "basically usable (a)" are RTG on a screen that every PC has,
and one run under real KVM. Everything else left is hardware reach.

## What changed from the plan

- **Storage is `hostblk`, not MIRAGE** (ADR 0003), **and MIRAGE is now dropped from this project altogether** (owner's decision, 2026-12-10): no MIRAGE management plane, cached mode or spec-hardening is planned here. If managing disk images from inside the running Amiga is ever wanted, the fallback is to emulate a ZuluSCSI, whose vendor extensions already manage the contents of its SD card and have existing Amiga-side tools — an existing interface rather than one of ours to design. `mirage.rs` (the block plane) stays in the tree, dormant, just in case: nothing attaches it, so no guest can see it, and only its unit tests exercise it.
- **Filesystems moved to the host** (ADR 0004: `pktport` + `pktvol`, over the published `amiga-rdb`/`amiga-ffs` crates), measured 2–7× faster than guest FFS. This was Phase 6's "host-fs bridge", pulled forward because it was the storage bottleneck. Hosted runner only so far.
- **Display and input are native devices, not virtio ones.** The plan had virtio-gpu and virtio-input behind `pci.library`; what was built is `rtgboard` with our own P96 `.card` (ADR 0002) and the `input` card with a DiagArea driver. The native-first rule this follows is in `device-ledger.md`.
- **There are two PCI libraries.** `prometheus.library` (the Prometheus v2/v3 API the plan named) and `pcie.library` (the OpenPCI v3 ABI Emu68's drivers use). The second was not in the plan and has turned out to be the more useful: Emu68's built `virtionet.device` and `sata.device` run unmodified on it, the latter against a real AHCI controller.
- **Drivers are now written to be shared with x86sume** (Emu68's x86 port), which did not exist when the plan was written: a 68k driver for PC or virtual hardware uses only `pcie.library`/`devicetree.resource`, so it runs on both systems. Native host-side paths stay preferred here where they are faster. The rule is in `device-ledger.md`.
- **The speed question did not wait for Phase 4.** The plan deferred all performance measurement to the Rock 5B. Instead a week of speed work in September gave the hosted runner a wall-clock-paced mode (ADR 0006) that boots in about four seconds, and measured the CPU core as the remaining cost. See "Speed work" below.
- **The UEFI board became the board.** ADR 0001's observation that the q35 board is really "the UEFI board" was acted on: the same crate runs on ARM `virt` under EDK2 with real ECAM, in CI. `board-qemu-virt` (freestanding aarch64, its own ramfb driver, no devices) has not grown since Phase 2.
- **The try-it image is UEFI-first, not Linux-plus-hosted-runner**, and covers ARM64 as well as x86-64.
- **MPL-2.0 joined the licensing firewall** (Emu68 is MPL, not MIT).

---

## Phase 0 — Foundations (small) — done

- Repo layout: one Cargo workspace (machine core + board layers), with the m68k stack in `m68k/` in the same repo rather than a separate one. Licences decided.
- m68k-rs `no_std`: the published crate does not build `no_std`; the project carries a rev-pinned fork that does (`phase0-findings.md`, ADR 0001's update). Skeleton bus + hello-world guest instruction ran under both QEMU harnesses.
- CI skeleton: amiga-gcc toolchain container; both QEMU harnesses.
- **Not done:** the week-one Rock 5B checks (proposal §15): SPL/EL2/KVM in dmesg, VFIO/IOMMU probe, serial console, fixed 12 V supply. They gate nothing until Phase 4's ARM half, and ADR 0001's later finding (EDK2 firmware exists for the Rock 5B) may make some of them moot.

## Phase 1 — Blind boot (medium) — done

- Chip RAM, open-bus rule, chipset registers, both CIAs, frame clock/VERTB, ROM loading (single ROM + AROS pair), serial console per board layer.
- **AROS smoke test enters CI here**: done (`ci.md`, `aros-smoke`), with the freely redistributable ROM pair vendored in-repo; Kickstart 3.2 stays the local acceptance target because it is licensed media.
- Early risks: Gayle/PCMCIA probes against open bus are asserted by both boards' smoke checks (which later caught a Gayle bring-up device claiming the probe address). m68k-rs interrupt delivery and reset semantics were never written up as a separate check; they are exercised by every real-ROM boot since, and `phase0-findings.md` records the one reset-vector detail found.
- **Exit:** Kickstart 3.2 reaches the strap and idles in the boot menu on both harnesses, observed via serial; AROS smoke test green in CI.
  - **Met in substance, not as worded.** A healthy retail Kickstart writes nothing to the serial port (`serial-debugging.md`, "The Phase 1 exit criterion"), so "observed via serial" could never be satisfied by the undisturbed boot; Kickstart reaching the strap is observed through `--inspect` and screenshots in the hosted runner instead. What runs on both bare-metal harnesses and is observed via serial, in CI, is the AROS ROM pair. Kickstart on a board layer arrived later, on the UEFI board only.

## Phase 2 — Visible Workbench (medium) — done

- Software blitter, differential against Copperline (1,245 cases today). The stop-gap planar renderer presents on both boards (GOP on UEFI, ramfb on bare `virt`).
- **Exit met.** Both renderer and blitter are now **capped** (`device-ledger.md`): new display work goes to RTG.

## Phase 3 — The m68k stack: usable under emulation (large — the heart of the project) — exit met 2026-09-15

Written once, byte-identical on both platforms:

- Zorro III AUTOCONFIG + DiagArea injection (manufacturer `$07DB`); `devicetree.resource` (issue #19: `dtboard`, a tree generated from the live map, 2026-12-09; the q35 Kickstart guest gets it too). The plan's "ACPI→FDT synthesis" and firmware-FDT pass-through were decided against: the machine describes *itself*, not its host (`devicetree-resource.md`).
- Block storage: `hostblk` card, m68k driver, RDB-mounting boot ROM; devsoak and devtest clean.
- PCI: `pcibridge` + `prometheus.library`, then `pcie.library`; `virtionet.device` SANA-II; `rtgboard` + P96 `.card`; native `input`.
- amibake-built boot HD (3.2 + P96 + screenmode prefs); the unattended-boot gate.
- **Exit:** both platforms boot unattended to Workbench on RTG with input, storage, network under QEMU. *"Basically usable (emulated)" — everything after is hardware reach.*
  - **Met 2026-09-15 in the hosted runner, with the scope said plainly rather than reinterpreted.** The exit exists as one composed real-ROM gate — a single unattended boot of a single image proving Workbench on the rtgboard RTG screen, scripted pointer/click input, the virtio-net first-packet round trip, and a guest storage write read back out of the booted image (`kickstart_3_2_2_a1200_boots_unattended_to_rtg_workbench_with_input_storage_network` in `crates/machine-hosted/tests/real_rom.rs`; `scripts/phase3-gate.sh` is the one command; `docs/ci.md` records what runs where and why the gate is local-only — Kickstart is licensed media). Two words of the exit line were not met as written, and still are not. **"Both platforms":** the gate proves the shared `machine-core`, which both board layers embed, not those board layers booting to Workbench themselves. **"Under QEMU":** the gate runs the core in `machine-hosted` as a host process. Both were sent explicitly to Phase 4 rather than passed quietly.
  - **Update 2026-12-10:** most of that has since landed on the UEFI board, on both architectures and under QEMU: storage, input, the device tree and real PCIe, booting to a desktop. Still open from this exit's literal reading: RTG and network on the board. `board-qemu-virt` has none of it.

## Speed work (unplanned; 2026-09-26 to 09-30) — done, with one decision parked

Not a phase in the original plan, which put all performance questions at Phase 4. Recorded here because it changed the machine's defaults and answered part of Phase 4's question early.

- Bus fast path, lazy CIA/beam ticking, per-line device batching, fat LTO (`bus-fast-path-plan.md`).
- **ADR 0006:** three timing modes. Wall-clock-paced `--cpu-speed max` is the one meant for users (hosted runner only so far); `fixed` is the reproducible one, with record/replay (`replay-log.md`) and a wedge detector (`wedge-detection.md`); `cycle` needs m68k-rs. `max` is the CLI default since 2026-12-23; the QEMU boards tick after every instruction, as `fixed` and `cycle` do. In `max`, boot to Workbench is about four seconds and frame-paced, not CPU-bound.
- Direct guest-memory mapping (`direct-mapping.md`), about +12% busy throughput.
- **The CPU core is where the remaining time goes** (C0: m68k-rs is 66–81% of CPU-busy host time). The purpose-built core (`m68k-vp`) measures 2.3–7.5× the fork's interpreter on kernels with correct flags (`cpu-core-c2.md`; the prototype's earlier 3–7× was taken with wrong ones). The fork's own batch and JIT backends were measured too and are not the route to the 150–200 M instr/s floor the experience goal wants.
- **C2 built 2026-12-23** (`cpu-core-c2.md`): `--cpu-core vp` boots Kickstart 3.2 to Workbench in lockstep with m68k-rs, 2.0–2.2× faster for the whole machine at equal work. The default core, hosted and on the boards; AROS and Kickstart also boot on it on the QEMU boards; the 68040 MMU and FPU are included, and it needs nothing from m68k-rs any more. `cpu-core-proposal.md` was accepted the same day; m68k-rs stays selectable as the backup, and may be dropped later. One measurement is still owed either way: the Linux fault cost for direct mapping (needs a Linux host).

## Phase 4 — Real hardware via KVM + AROS gate (medium) — under way

Built (all under QEMU; 2026-12-09/10 where no other date is given):

- **Real PCIe behind the unchanged `pcibridge`:** an ECAM `PciBackend` on q35, then on ARM `virt` (`pcie-library.md` §14); the host's BAR window and a DMA map published to the guest; Emu68's unmodified `sata.device` reading and writing a real AHCI disk. This is the path a VFIO-passed-through card would appear on.
- **The UEFI board has devices and an interactive mode:** `hostblk` over UEFI Block I/O, the `input` card fed from virtio-input or firmware protocols, live display, `\M68K.CFG` on the ESP.
- **The try-it VM image** (`scripts/build-vm-image.sh`, `vm-image.md`): one qcow2, UEFI-first, booting on x86-64 or ARM64 QEMU straight into AROS's Wanderer, with a drop-in for the user's own Kickstart ROM and AmigaOS disk. Kickstart 3.2.2 + AmigaOS 3.2.2 boots to Workbench through it. Display and input also over QEMU's VNC server, with `tools/rfb_client.py` to drive it from scripts.
- **AROS boots to a desktop** from its own userland, on both architectures. The AROS ROM pair has been a CI gate since Phase 1.
- **A warm reboot works** (2026-12-24, `warm-reset.md`): `RESET` reaches every device, hosted and on the boards. Until then `C:Reboot` came back without fast RAM or a disk.

Not yet done:

- **Any run under Linux KVM.** The image has run hardware-virtualised only under Hypervisor.framework on an Apple-silicon Mac (and TCG for x86). The run scripts select KVM when `/dev/kvm` is there; nobody has watched that happen. Cheap, and it is half of this phase's exit.
- **RTG on the UEFI board.** Two tracks, both run under QEMU; open is a real display:
  - **Native — runs (2026-12-28):** `rtgboard` at the display's size, presented through GOP, with native screens and `rotate` (`rtgboard-protocol.md` §6b). The only one that needs no driver for the PC's graphics chip.
  - **A shared driver for a QEMU-modelled PCI display — runs (2026-12-13).** AmigaPorts' unmodified [`virtiogfx.card`](https://github.com/AmigaPorts/virtiogfx.card) (MPL-2.0; owner's pointer; built from source by `scripts/build-virtiogfx-card.sh`, installed by `scripts/patch-virtiogfx-hdf.sh`) on our `pcie.library`: Kickstart 3.2 cold-boots straight into a 1280×800×32 Workbench on `virtio-gpu-pci`, on ARM (hvf) and q35 (TCG). It took three things (`pcie-library.md` §14.3): fast RAM allocated below 4 GiB so its DMA-table bus address fits 32 bits; **aperture slices** (16 × 512 KB, each with a 64-bit base, `pcibridge-protocol.md` §5a) so the library keeps every firmware BAR, including virtio's 64-bit BAR above 4 GiB; and **interactive mode sharing the bus**: the host's own functions hidden, firmware drivers disconnected from the rest. The pointer follows absolute input across the RTG screen (`input-protocol.md` §16). Still open: the RTG screen is on the GPU's own QEMU console rather than in the board's window.
  - AROS: whether it can drive either (the plan's "resolve P96-vs-HIDD") is unanswered and, per the note at the top, not a gate.
- **USB on the Amiga side — runs under QEMU (2026-12-26).** `usb = guest` gives the guest the xHCI controller, for the Neptune stack with a slightly changed `xhci.device`: storage, keyboard, mouse, hub and hot-plug, on x86 and ARM (`docs/usb.md`). From the board ROM too: USB keyboard and mouse in the boot menu, and the Amiga boots from a USB stick with its own driver. Open: real hardware.
- **Network on the UEFI board — runs under QEMU (2026-12-24..26):** virtio-net with PrismNet's TCP/IP, and Realtek and Intel cards with SanaStress. Open: real cards. **The drivers (owner's pointer, 2026-12-10):** three SANA-II drivers from AmigaPorts, all written against `pcie.library` and tested on Emu68 x86 under QEMU with sana2loop's tools and Roadshow, so they are exactly the shared-driver case:
  - [`virtionet.device`](https://github.com/AmigaPorts/virtionet.device) — virtio-net-pci (`1af4:1041`/`1000`), modern interface only.
  - [`intelgigabit.device`](https://github.com/AmigaPorts/intelgigabit.device) — the Intel gigabit family; QEMU's `e1000`, `e1000e` and `igb`, and one real I219 laptop. Passes our tests on QEMU's three, on x86 and ARM (`docs/intel-network.md`).
  - [`realteknet.device`](https://github.com/AmigaPorts/realteknet.device) — Realtek 8139/8169 family; early, QEMU's `rtl8139` only. Passes our tests there on x86 and ARM (`docs/realtek-network.md`); its code for the gigabit chips has never run.

  All three are MPL-2.0, so the firewall applies: run their built binaries as-is, read never copy. Their READMEs name the two things most likely to bite here: they use MSI-X by default with INTx as the alternative, and virtio-net's 64-bit BAR has to land where the host can map it (the UEFI board moves it there, `pcie-library.md` §14.5). The Intel and Realtek drivers are also the natural first cards for the VFIO step below, on real silicon.
- **Rock 5B (ARM):** same image under KVM, storage backed by host NVMe; **first interpreter performance measurements on target silicon** — the data for the Emu68-variant question (proposal §5.3) and ADR 0001. The September measurements were on the development Mac and do not substitute for this.
- **Any x86 desktop with an IOMMU:** VFIO passthrough, then the **PCIe-to-PCI bridge + period cards rig** (Voodoo3/RTL8139/SB128, a PCI USB (OHCI/UHCI) controller card, vs shipped P96 `.card`s and era drivers) = Prometheus API conformance for `prometheus.library`. The USB card doubles as a real-hardware precursor to Phase 6's xHCI HID work. **`prometheus.library`, which the period drivers need, runs on real ECAM since 2026-12-25** (`pci-library.md` §2a): in QEMU, with our own `virtionet.device` and PrismNet over it. The first period driver runs there as well: `openpci_8139.device` of 2005 on QEMU's RTL8139 (`pci-library.md` §2b), which took port I/O through the bridge (`pcibridge-protocol.md` §5b, x86 only). Cards behind a PCIe-to-PCI bridge are the guest's too since the same day (`pcie-library.md` §14.3), in QEMU on both libraries.

  **MSI and MSI-X come with this step** (recorded 2026-12-10). **The guest side is built (2026-12-24)** and proven in the hosted runner (`pcie-library.md` §8.5); the x86 UEFI board delivers them (§14.4), the ARM one does not yet, so there MSI-only requests get `PCIE_ERR_NOTSUPP`, and drivers that also accept INTx — Emu68's and AmigaPorts' — fall back to it. That is enough for everything on emulated devices, so nothing earlier needs MSI. Under VFIO it stops being enough: INTx there is the slow path (an explicit unmask per interrupt), and some modern devices (NVMe, newer NICs) want MSI-X. The work, in order:
  - **Guest side (done):** `AllocIntVectors` hands out MSI/MSI-X vectors (several per function) when both the device and the host can deliver them, INTx otherwise; mask/unmask are real, `EnableMSI` stays unsupported; a `pcibridge` feature bit and per-vector pending bits (`pcibridge-protocol.md` §8a). The host programs the MSI capability and table, not the guest, so a guest cannot aim device writes at arbitrary memory. No driver changes: the ABI already has every call.
  - **A test without hardware (done, `--pcibridge-msix`):** an MSI-X capability on the virtual bus's virtio-net model, so the hosted runner proves the guest side end to end.
  - **Host delivery on the x86 UEFI board: real interrupts (done in QEMU, 2026-12-24; not yet run under KVM or on a PC).** A handler registered through UEFI's CPU protocol, MSIs aimed at the local APIC. This is the only form that works under KVM and VFIO.
  - **Not the cheap form alone.** Pointing MSIs at a RAM mailbox the board polls is about a day's work and should work under TCG/HVF and on bare metal with firmware defaults, but under x86 KVM an MSI becomes a CPU interrupt whatever its address (unverified here, from how KVM routes MSI), so the write never lands. If it is ever added as a speed-up under QEMU, "when available" must mean a boot-time self-test — fire a vector, check it landed, else stay on INTx — never an assumption.
  - **Lines of cards older than PCI 2.3 on the x86 UEFI board (done in QEMU, 2026-12-25).** The period cards have no MSI, and nothing in their config space tells that they interrupt; the board reads the PC's old interrupt controller instead (`pcie-library.md` §14.7). No real card has used it yet.
  - **ARM stays on INTx** until ARM hardware needs MSI: delivery there means the GIC: a v2m frame is about as small as the x86 way, a v3 ITS (RK3588) is substantial.

  **The mechanism, spelled out because it is easy to underestimate how cheap this is:** VFIO passthrough is transparent to the guest — a physical card bound to the host's `vfio-pci` driver and attached via `qemu ... -enable-kvm -device vfio-pci,host=<BDF>` just appears in the guest's normal ECAM config space and BAR windows; the host IOMMU handles isolation and DMA remapping underneath, and no VFIO-aware code is needed on the guest side, only an ordinary working PCI driver. The UEFI board already finds that ECAM window and those BARs. That makes the whole period-card rig — and real driver development against physical PCIe silicon generally — reachable from an ordinary x86 dev box with an IOMMU, before any real-hardware boot of our own.
- **AROS joins the gate properly** (superseded 2026-12-13: AROS is not a gate, see the note at the top; kept as a nice-to-have): today's CI asserts the AROS ROM boot; "reaches Wanderer from the image" is proven by hand and by VNC, not gated. Known AROS-side issues to carry: Wanderer's 8 KiB stack (worked around in the image; worth reporting upstream), and the 2026-12-09 nightly's Wanderer crashing at start here (uninvestigated; the image pins the 2026-09-30 userland).
- **A USB stick image — built (2026-12-26),** `scripts/build-usb-image.sh`, `docs/usb-image.md`: one image starts on x86-64 and ARM64 machines with UEFI, and on PCs with only a BIOS (`boot-without-uefi.md`). In QEMU so far; item 3 of "What to do next" is trying it on a PC.
- **A stick that starts the PC but boots the Amiga from the local drive** (owner's idea, 2026-12-26; later, not started). The native way is the boot priority that each partition has in its RDB: with `disk = guest` Kickstart sees the stick and the local drive with its own drivers and starts from the highest. A stick whose partition has a low priority is then only the fallback, HDToolBox changes the order, and the boot menu overrides it once. To be tried: that order with two disks, and a drive that is slow to appear. With the host serving the disk (`hostblk`, one disk) only `disk_from = any` or `own` chooses; following priorities there would need it to offer several.
- **Amiga disks in partitions of a PC's disk** (owner's idea, 2026-12-26): looked at and written down 2026-12-27, `virtual-drives.md`. All four
  drivers show them, several on one disk, by Emu68's convention. The drivers stay as their authors made them (owner's decision), so no write
  protection of ours. Not started: making one from the Amiga side.
- **From the stick onto a disk of the computer** (owner's idea, 2026-12-29): runs in QEMU since 2026-12-30, `install-to-disk.md`; by hand, with a GPT or beside another system, `install-by-hand.md`. An
  empty disk gets the boot files and an empty virtual drive for the Amiga, by `Prepare-disk` on the stick, from AmigaOS or AROS, on the public image too (2026-12-31); the user does the
  rest (owner's decision). Open: a real computer.
- **An easier installation of AmigaOS** (from the first full one, 2026-12-26, `usb-image.md`). ~~The date~~: done
  2026-12-26, `clock-protocol.md`. ~~FAT sticks just appear~~: done 2026-12-26, `fat95` in `DRIVERS.ROM` (`boot-modules.md` §3). Not to
  be done: a `68040.library` of our own. AmigaOS's stays, as on every Amiga with a 68040 (owner's decision, 2026-12-26).
- **A Linux-host variant of the try-it image** (minimal Linux + `machine-hosted`): waits on `machine-hosted` growing a live frontend. It is also what option B of ADR 0001 would look like, so it is worth more than its size.
- **Exit:** both platforms usable as KVM guests on real hardware; `pci.library` validated against physical devices; AROS boots.
  - "`pci.library`" now names two libraries. Read it as: `pcie.library` driving at least one physical device through VFIO with an unmodified driver, *and* `prometheus.library` passing the period-card rig. "AROS boots" is already true, and since 2026-12-13 nothing further is owed on it (AROS is not a gate).

## Phase 5 — Standalone machine (large) — prepared in QEMU

**Decided 2026-12-23: bare metal, no host OS** (`adr-0001-bare-metal-vs-linux-host.md`), as part of accepting the CPU core proposal. A UEFI application using the firmware's drivers counts. Which board is first, and which drivers it needs beyond the firmware's, still waits on the Phase 4 evidence.

What has shifted since this phase was written:

- **Install AmigaOS from an ISO on the boot partition** (owner's idea, 2026-12-26; works in QEMU, with the Kickstart from the CD: the ISO is all the user has to supply. An installation to the end has not been tried). The user copies the AmigaOS 3.2 or 3.3 ISO to the EFI partition next to the Kickstart, and the Amiga can boot from it, to make an installation easier. A further step: at the first start the board takes the Kickstart image out of the ISO itself and writes it to the partition, so that the ISO is all the user has to supply. The board would read ISO 9660 for that, and show the ISO to the Amiga as a read-only CD drive. Of the Kickstarts on a CD it is to be the A1200 one (owner, 2026-12-26: it configures Zorro III boards, and it is the one this project runs and tests with). The media are licensed: we supply none of it.
  - **File system:** [ODFileSystem](https://github.com/reinauer/ODFileSystem) (owner's suggestion; BSD-2-Clause, so it may be shipped) reads ISO 9660 with Rock Ridge, and its releases have a small build for a ROM (31 KB in v1.0.0-rc2). It takes blocks from any Exec device that has 2048-byte ones.
  - **How the image gets to a device without QEMU:** the board reads the whole ISO into memory with firmware's file system before it hands anything over, and shows it as one more, write-protected `hostblk` unit. This is the only way that does not depend on what the guest takes later: with `disk = guest` or `usb = guest` firmware can no longer read the stick. It costs memory of the ISO's size and the time to read it, only at a start with an ISO there. Reading it piece by piece instead saves the memory but works only while the host has the disk. The all-native way is later: the ISO's blocks in a partition of their own, which the Amiga's own driver and ODFileSystem read, but then copying a file onto the stick is not enough.
  - **Done 2026-12-26, hosted runner (`--iso`):** `hostblk` units of 2048-byte blocks, and ODFileSystem in `DRIVERS.ROM`; the untouched ISOs of 3.2 and 3.3 boot (`docs/hostblk-protocol.md` §4a). Both have a Kickstart for the A1200 on them (`ROM/kicka1200.rom`, `ROMs/A1200.48.43.rom`). **PC boards (2026-12-26):** both read `AMIGA.ISO` from their FAT partition into memory. **The Kickstart out of the ISO (2026-12-26):** `docs/usb-image.md`. It is found by what it is (path, and the ROM's own header) and never by a checksum: users' ISOs need not be the same byte for byte, and the 3.3 one here is from before the release (owner).
- **One source for the virtio code of the drivers** (owner's question, 2026-12-26; not started). `virtionet.device`, `virtioblk.device` and `virtiogfx.card` each have their own copy of the virtio transport and queues. A run-time library would be one more thing to load before the disk works, so rather one source repository that each links in. Worth doing when there is a fourth virtio driver, or when a fault has to be fixed in all three.
- **Firmware's drivers are a stopgap (owner, 2026-12-26):** they were meant to do until there are native ones. USB input and storage have them now, and PS/2 (`docs/ps2.md`), all in QEMU so far. With those, a PC that has only a BIOS is no port of its own: the board needs a boot loader that starts from BIOS and UEFI alike and hands over a framebuffer, the memory map, the ACPI tables and the files. Limine does that, and the trial works in QEMU from both (2026-12-26, `docs/boot-without-uefi.md`, with what is missing). What the board still takes from UEFI besides: PCI access and taking cards from firmware's drivers, the timer, sleep. Older PCs may have an image of their own (owner). Proposed order: the USB image as it is, a PS/2 driver, then a trial without UEFI's services.
- **There is a third position, and the project is standing on it:** a UEFI application that stays in boot services and borrows the *firmware's* drivers — GOP and Block I/O today, with console and pointer protocols as an input fallback. That is what the try-it image is, except for input, which under QEMU is our own virtio-input driver. It is neither a host OS nor hand-written board drivers, it already works on both architectures under QEMU, and ADR 0001 records EDK2 firmware for the Rock 5B that would give it the same surface there.
- So step 1 below starts as a **test** rather than a build: write the image to a USB stick and boot a real PC. Display and storage should simply work. Input was the known risk, as firmware has never produced a pointer event here and cannot report key releases; since 2026-12-26 the Amiga has its own USB and PS/2 drivers. What the test exposes now: those drivers on real controllers, IOMMUs (`pcie-library.md` §15), Block I/O speed where the host serves the disk, and the DMA/identity-mapping assumptions that are QEMU's today (`pcie-library.md` §14.2).
- A netboot loop for real-hardware iteration (UEFI PXE/HTTP, after x86sume's) is noted and parked until this phase. The USB stick work is a start for it (owner, 2026-12-26; later): the same two programs serve x86-64 and ARM64. What is missing: `M68K.CFG`, `KICKSTART.ROM` and `DRIVERS.ROM` are read from the FAT volume the board was started from, which there is none of with PXE, so they have to come over the network too. `disk_from = own` means no disk there; the Amiga's would be a local one (`any`, or `disk = guest`).

If bare metal, in order of effort and reuse (original list, annotated):

1. **x86 UEFI payload** — smallest step; proves the whole stack on metal; the target most people can try. *Built for QEMU; untested on real hardware.* Leaving boot services is what `board-pc` does (trial, 2026-12-26), with the Amiga's drivers for NVMe and xHCI.
2. **RK3588 (the Rock 5B)** — originally U-Boot-derived UART/MMC/GIC/PCIe-RC bring-up. *Now try the same UEFI image on edk2-rk3588 first;* a native RK3588 layer is only worth weighing if that fails.
3. **Pi 5** — the community target. Unchanged, and further off: no SystemReady-class firmware assumption has been checked for it.

`board-qemu-virt`, the freestanding aarch64 board, belongs to the pre-UEFI reading of this phase. It still earns its CI job as proof the core runs with no firmware and no allocator; whether it ever grows devices is a question for this phase's entry, not before.

## Phase 6 — Comfort and depth (ongoing, by appetite)

- ~~Host-fs bridge~~ — **done early** (ADR 0004), hosted runner only; bringing it to the UEFI board is open.
- Cached backing mode (read cache → bounded write-back) and a RAM drive instance, if wanted, on `hostblk`. ~~MIRAGE management-plane UX~~ — dropped with MIRAGE (2026-12-10); a ZuluSCSI emulation is the fallback if in-guest image management is ever needed.
- AHI, ~~RTC~~ (done 2026-12-26, `clock-protocol.md`) doorbell cards (AHI low priority — audio is not a personal need). On PC hardware AHI
  plays through AmigaPorts' `intelhd.audio` (`docs/sound.md`).
- **CPU speed:** the plan said "Cranelift trace JIT". The September work replaced that with a measured question — the fork's JIT backend exists behind `machine-hosted`'s `jit` feature and is not enough; the answer is the purpose-built core in `cpu-core-proposal.md`, accepted 2026-12-23; its C3 template JIT replaces this item if the interpreter falls short (see "Speed work").
- **P96 FakeNativeModes on `rtgboard`:** done 2026-12-27 in the hosted runner (`native-screens.md`). On the PC boards since 2026-12-28, where the display changes over to the chipset's picture instead.
- PCI GPU stage 2 (m68k modesetting on Radeon/Voodoo), now under the x86sume-shared rule; further boards by demand. USB HID is the Amiga's own now (`usb.md`).
- Recorded deferrals from Phase 3: a tap/socket `NetBackend` for the hosted runner (without it the hosted runner has no real network), SANA-II multicast.
- Docs + first public release: README (rewritten 2026-12-26 for what there is) answering "why not WinUAE" (instant boot, no host OS, real-hardware drivers, open stack, no games by design), supported-hardware list, image downloads. The try-it image and the AROS USB stick are the first artefacts of this; the stick is built each night for the pre-release `nightly` (`docs/nightly-images.md`).
- **An SMBus interface for the Amiga side** (owner's idea, 2026-12-25; unscheduled): temperatures, fans, memory-module details. The PC's own controller is the guest's, with its ports, on the x86 UEFI board (`pcibridge-protocol.md` §5b), so a 68k driver can use it as it is.
- **68k drivers from a boot ROM for what the host keeps now** (owner's direction, 2026-12-25; built for disks, USB, PS/2 and network on 2026-12-26, `boot-modules.md`, as an option on the UEFI board and the only way on `board-pc`; the display is left): the UEFI board hides the disk, display and input devices that it drives itself (`pcie-library.md` §14.3). Eventually they are to need no special handling: passed through like any other card, with 68k drivers that a board ROM brings, as `pcibridge`'s brings `pcie.library`. To settle then: which drivers have to be there before DOS (the boot disk, a display, a keyboard), what the board itself still needs from firmware's drivers, and where a host-side device (`device-ledger.md`) stays, as an option. The owner's rule for the choice: have both where it is worth it, and lean to native Amiga code as far as is reasonable.

---

## What to do next

In the order that closes the most for the least, with the owner's open decisions kept separate:

1. **Run the try-it image under KVM on a Linux x86 box** (and an ARM one if there is one). Hours, not days; turns "should work" into a proven half of Phase 4's exit, and the same box gives the owed Linux fault-cost number.
2. **RTG on the UEFI board.** The QEMU route runs (`virtiogfx.card`, above). The GPU can be the only display since 2026-12-27 (`display = guest`, `pcie-library.md` §14.8). Large BARs have room since the same day (§14.9 there). The native track runs since 2026-12-28 (`rtgboard-protocol.md` §6b), with native screens beside RTG. Left: a real display and a real card, and native screens with a driver of the card's own (`native-screens.md`).
3. **Boot the image on a real PC from USB.** Phase 5's first step as a test; what breaks sets Phase 5's real scope. The one stick has both programs: a PC that can start from UEFI and from its BIOS tries both.
4. **VFIO and the period-card rig** on an IOMMU-capable x86 box. What had to come first is there: `prometheus.library` on real ECAM, and interrupts on the x86 UEFI board, MSI/MSI-X and the lines of older cards.
5. **Rock 5B:** the week-one checks, the image under KVM, the image on edk2-rk3588, and the interpreter numbers.

Decisions that are the owner's and are waiting, none of them blocking 1–3:

- Whether to drop m68k-rs, now that `m68k-vp` is the default core (2026-12-23). It is the only core with cycle counts, and the oracle for the other's tests.
- Which board Phase 5 targets first, and whether it needs drivers beyond the firmware's. ADR 0001 settled bare metal over a Linux host on 2026-12-23; items 3 and 5 are the evidence for the rest.
- The fate of `board-qemu-virt`.

## Why this order

- One host means Phases 1–3 were ~100 % shared minus two thin harness layers; that held, and the UEFI retarget extended it to the board layer itself.
- Hardware risk is front-loaded where cheap (Phase 4 KVM, VFIO into a guest) and deferred where expensive (real-hardware boot last, after every driver already works under QEMU/KVM) — late enough that Phase 5 can still choose not to own the board drivers at all. Staying in UEFI boot services has made "not owning them" available without a host OS.
- The performance question is answered with measurements, not assumptions. The development-machine half is in (`cpu-core-c0-profile.md`); the target-silicon half still waits on Phase 4.
- The Prometheus conformance rig lands on x86/KVM before any bare metal, so real-Amiga-usable PCI drivers don't wait on either port.
- Every phase exit is a CI-checkable state where licensing allows, and a one-command local gate where it does not; Copperline (chipset/blitter) and Emu68-based systems (independent CPU, and now a second home for our drivers) remain the oracles.
