# powerpc.library notes (idea, not scheduled)

Status: exploratory notes from 2026-12-14. Nothing is built and nothing
is on the roadmap. This records what was found and the direction the
owner wants, for when PPC support is picked up.

## Goal

Run classic Amiga PowerPC software (PowerUP `powerpc.library` titles,
and maybe WarpOS `ppc.library` titles later) on this machine.

**Compatibility target: the PiStorm implementation, once it arrives.**
The ideal is that software and any PPC-side interfaces behave the same
here as under PiStorm's PPC support, so titles and drivers that work
there work here. Its design and licence are unknown as of this note.
When it appears, read its documentation first. If it is GPL, MPL or a
similar licence, it is a read-never-copy oracle under the CLAUDE.md
firewall: record the ABI facts in our own docs, then implement from
those docs.

**Not a goal (for now): OS4 Classic compatibility.** The owner doubts
it is worth trying. OS4 Classic needs a full PPC system with an MMU,
exceptions and a real PPC kernel, the opposite of the high-level shape
below.

## Existing engines (surveyed 2026-12-14)

No published Rust crate executes PowerPC code.

| Candidate | What it is | Usable? |
| --- | --- | --- |
| [`ppc750cl`](https://crates.io/crates/ppc750cl) / [`ppc750cl-asm`](https://crates.io/crates/ppc750cl-asm) ([repo](https://github.com/riptl/ppc750cl)) | Table-driven 750-family disassembler and assembler, MIT/Apache-2.0 | Yes, as the decode base for our own interpreter. The 750's user-level ISA is close to the 603e/604e that Amiga PPC cards used. Ignore Gekko's paired singles. |
| [`powerpc-asm`](https://lib.rs/crates/powerpc-asm) | Assembler and disassembler | Decode or test help only |
| [FtCube](https://github.com/azziz1601/FtCube) | Partial Gekko interpreter inside a GameCube project, which depends on a GPL-3.0 core | Not a library; read-only at most |
| [RustCube](https://github.com/mobdon/RustCube) | Static recompiler from Gekko to Rust | Wrong shape: Amiga PPC code is loaded at run time |
| QEMU, unicorn-engine (a QEMU fork; the Rust bindings link its GPLv2 C core), PearPC | Full PPC emulators | GPL, so excluded. QEMU may be *run* as a differential oracle. |

## Direction (native-first, per `device-ledger.md`)

WinUAE emulates a CyberStorm PPC or BlizzardPPC card and runs phase5's
real PPC kernel from the card's flash. That means emulated silicon, so
it is the wrong model here. Instead:

1. **A user-mode PPC interpreter on the host.** It runs user code only:
   no MMU, no BATs, no supervisor exceptions. Decode comes from
   `ppc750cl`'s tables. Differential tests run against QEMU user-mode
   as an oracle, run but never copied.
2. **The library interface implemented natively.** A 68k-side
   `powerpc.library` (and later perhaps `ppc.library`) whose calls,
   such as `RunPPC`, hand off to the host through a doorbell device,
   the same way `hostblk` and `pktport` do.
3. **Our own bridge back from PPC code to 68k code.** It covers PPC
   code calling 68k libraries and shared memory between the two.
   LVOs, calling conventions and structure layouts are written into
   our own protocol doc before any code.

Scale guess (not scoped): a few weeks for an interpreter good enough
to run real PowerUP titles. The software base is small: WarpOS/PowerUP
games and demos, plus some codecs. A future JIT for the 68k
(`cpu-core-proposal.md`) could feed a PPC JIT too.
