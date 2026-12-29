# PowerPC support: notes (not scheduled)

Status: research, 2026-12-14, rewritten 2026-12-27 after volamos got a PowerPC interpreter and Emu68's
`powerpc.library` became public. Since 2026-12-29 there is a processor, `crates/ppc-vp` (`ppc-vp.md`), with its supervisor mode, and nothing else: the machine does not use it. The first version planned a
library of our own, called through the host; section 3 says why that is no longer the plan.

## 1. Goal

Run classic Amiga PowerPC software, with the PowerPC as a **second processor that runs at the same time as the
68k**, as on the real cards.

There are two systems for it, and their names are easily swapped:

| System | Library | Programs |
|---|---|---|
| WarpOS (Haage & Partner) | `powerpc.library` | Ordinary hunk files |
| PowerUP (phase5) | `ppc.library` | ELF objects |

- **WarpOS first**, because it is what PiStorm's Emu68 implements, and software that works there should work here.
- **PowerUP is open.** `ppclibemu` (Aminet `util/libs/ppclibemu`) puts `ppc.library` on top of WarpOS, but its author does not
  allow it to be used in projects that use AI, such as this one. So it is not an option.
- **OS4 Classic is not a goal.** It needs an MMU and the hardware of a real card.

## 2. What exists

### volamos: the processor

`crates/volamos-ppc` in [volamos](https://github.com/sidick/volamos) (the owner's, MIT/Apache-2.0) is an interpreter for the
whole 32-bit user-mode instruction set, floating point included. Memory is a trait the caller brings. It has no
dependencies, and all it takes from `std` is also in `core`. Its results are compared with QEMU's.

- **Missing for us:** supervisor mode. Those instructions decode, and stop the run. A reservation (`lwarx`) is only an address
  kept in the registers, which is enough for one processor and not for two.
- **Speed**, from one run of two small loops on the owner's Mac, 2026-12-27: about 200 million integer and 77 million
  floating-point instructions a second. It decodes each instruction every time. `ppc-vp`, which is made from it, is 2 to 7
  times as fast (`ppc-vp.md`).

How volamos *runs* PowerPC code does not carry over. A 68k task and its PowerPC half are one entry in its scheduler
and take turns, and the library's functions are Rust on the host. Here there is a real Kickstart, so the library
has to be a real one in the guest. The design and its research are in
[volamos issue 709](https://github.com/sidick/volamos/issues/709).

### Emu68: the system software

Emu68 translates PowerPC code on an ARM core of its own when `enable-ppc` is set.
[`powerpc.library`](https://github.com/michalsc/powerpc.library) is in two halves: a resident for the 68k, and a ROM for the
PowerPC with a small kernel in it (tasks, semaphores, exceptions). They exchange messages through rings in shared
memory and interrupt each other. It is MPL-2.0, with parts by Dennis van der Boon under MIT: read, never copied, and
its built binaries may be run as they are.

Emu68 26.0 of 2026-12-27, the release after 1.0.7, has both halves in it, as they are, from the same source (`ad05f6f`): in
`Emu68-pistorm.gz` of `Emu68-pistorm.zip`. The one for a bare Raspberry Pi has the PowerPC's half only.

## 3. Direction: run Emu68's library as it is

What it asks of the machine is little, so the plan is to provide that and use the built library, unmodified. That
gives the same behaviour as on PiStorm without writing a kernel. It has **not been tried**.

Facts, read at `powerpc.library` `f65d062` and Emu68 `0136c8b` (both 2026-12-27). Check them again before building on them. Those of the
PowerPC's side were on 2026-12-29, at `798fa6a` and `3428f78`, and `ppc-vp` is built on them:

| Needed | Detail |
|---|---|
| 68k doorbell | `MOVEC` register `$1E0`. Write bit 31: interrupt the PowerPC. Bit 30: read, an interrupt from the PowerPC is pending; write 1, acknowledge it. Bit 29 is the same for Emu68's own ARM interrupt |
| 68k interrupt | Arrives as `PORTS`, and is held back while that is disabled |
| PowerPC doorbell | SPR 921, write bit 31: interrupt the 68k. That bit reads as 0; the others are kept |
| PowerPC kernel's base | SPR 944, a word of storage for supervisor mode, 0 after reset. Read on every exception |
| PowerPC counter frequency | SPR 904, read only: what the time base and the decrementer count at, in Hz. Read when the kernel starts |
| PowerPC waiting | `$7C20007C` (`waitrsv`): sleep until the reservation is lost. The boot wait uses it after an `lwarx`, so a plain store by the 68k has to end it. `$7C00007C` (`wait`): sleep until an interrupt. The idle task uses it. Neither is an instruction of a real G3 |
| PowerPC interrupt | External interrupt, vector `$500`. Delivery clears it |
| PowerPC ROM | At `$FFF00000`; starts at the reset vector, `$FFF00100` |
| Shared area | Below the ROM. `$FFEFFF80`: the PowerPC waits there for the address of a start-up record from the 68k. `$FFEFFFFC`: the library's base. The boot stack is at `$FFEFFF00`, going down |
| Processor | Supervisor mode, exceptions, the decrementer, the time base, floating point. No AltiVec, and it is built without BATs and segments, so no MMU |
| Device tree | `devicetree.resource`, and `/emu68` with a `version` of three cells. We have the node, without `version` |
| Fences | On the 68k, `NOP` is a full memory barrier. On the PowerPC, `sync` and `lwsync` |

**Which processor.** Amiga cards had a 603e or 604e. Emu68 presents a later one, a G3 (750), and so should we:

- For ordinary programs the instructions are essentially the same. Emu68 also runs `fsqrt`, which none of the three has. AltiVec
  came with the G4. `volamos-ppc` is compared with QEMU's 750 already.
- `GetCPU` returns the G3's bit and one of Emu68's own (`$10200000`), where WarpOS's documentation promises exactly one bit.
  The version register (`mfpvr`) reads `$EE68` in its upper half, which is no real chip's.
- So a program that looks for exactly a 603e or 604e may refuse to run, or take a slower path. It would do the same on
  a PiStorm. Presenting a 604e could be an option later, if a program needs it; volamos can do either.

Emu68 describes its PowerPC registers in its `docs/internals/PowerPCControlRegisters.md`, with more than the library uses. One it does not
know raises a program exception, as on a 750.

Three things to look at when it comes to it:

- The two halves have to be from the same build. The 68k's passes the hash of its source at the start, and the PowerPC's goes on
  waiting, without a word, if it is not its own.
- Those addresses are fixed by the library, not placed by AUTOCONFIG. The machine has to keep boards and PCI
  windows away from them.
- `version` tells every driver of the Emu68 family that this is an Emu68 of that version, not only this library. Check
  what the others do with it first.

If this fails, or the library goes a way we cannot follow, the fallback is a library of our own, written from
Haage & Partner's documentation (Aminet `misc/os/WarpUP_V51Upd`).

## 4. Two processors at once

What it gains: a plain `RunPPC` makes the calling program wait, so one program gains little. The rest of
the system goes on running meanwhile, and asynchronous calls and PowerPC tasks of their own do overlap. AmigaOS itself
does not become a multiprocessor system.

| Part | Work |
|---|---|
| Supervisor mode in the interpreter | Done |
| Doorbells, ROM, shared area | Small |
| A second thread in the hosted runner | Small |
| A second processor on the boards | Moderate. None starts one today. UEFI has MP Services, Limine a request for it; on ARM, PSCI is the other way |
| RAM shared by two processors | **The hard part** |
| Devices and graphics memory for the PowerPC | Moderate |

**RAM.** Everything assumes one thread. `MachineBus` borrows RAM as `&mut [u8]`, and the safety argument of the hosted direct map
(`crates/machine-hosted/src/directmap.rs`) says so outright. With two processors:

- RAM has to be reached by raw or atomic accesses, from both processors and from devices, without slowing the 68k. One
  more comparison per access has cost 26% on copies before.
- ARM hosts reorder memory accesses, so the fences in section 3 have to be real there.
- `TAS`, `CAS` and `CAS2`, and `lwarx`/`stwcx.`, have to be atomic on the host.
- Code that one processor writes for the other has to reach the other's cache of decoded blocks. The library's cache
  functions are the place where programs say so.

**Devices.** Graphics memory should be mapped for both. Other device accesses from the PowerPC can be passed to the
68k's thread, which stays the only one to touch `MachineBus`.

**Sleep.** An idle 68k puts the host's processor to sleep. A doorbell has to wake it, and the PowerPC's has to sleep too.

## 5. Order of work

1. ~~Wait for a release of Emu68's library~~: Emu68 26.0.
2. ~~A processor that is `no_std`~~: done, `ppc-vp`, made from `volamos-ppc`. Its supervisor mode too: exceptions, the
   decrementer, the registers of section 3.
3. Start Emu68's library in the hosted runner with both processors **taking turns on one thread**. That is repeatable,
   so it is where bugs are found, and it stays as the mode for tests.
4. Show with a small stress test that the design for shared RAM holds, on x86 and ARM. Then give the PowerPC its
   own thread.
5. Start the second processor on the boards.
6. ~~Speed: decoded blocks~~: done with step 2. Then perhaps a JIT.

Step 4 has the most risk: its bugs would be rare and depend on timing.

## 6. Other engines

Surveyed 2026-12-14, when no published Rust crate ran PowerPC code. None is needed now.

- [`ppc750cl`](https://github.com/riptl/ppc750cl): disassembler and assembler, MIT/Apache-2.0. Possible help for tests.
- QEMU, Unicorn and PearPC: GPL. QEMU is run for comparison.
- WinUAE emulates a phase5 card and runs its real kernel from the card's flash. That is emulated silicon, the wrong model
  here (`device-ledger.md`).
