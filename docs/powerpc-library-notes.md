# PowerPC support: notes

Status: research, 2026-12-14, rewritten 2026-12-27 after volamos got a PowerPC interpreter and Emu68's
`powerpc.library` became public. Since 2026-12-29 there is a processor, `crates/ppc-vp` (`ppc-vp.md`), and **the hosted runner runs Emu68's `powerpc.library`
with it, as released, under Kickstart 3.2** (section 5). It is off by default. Since 2027-01-02 the PC's boards have it too, with `ppc = yes` (section 5a). The first version
planned a library of our own, called through the host; section 3 says why that is no longer the plan.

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

What it asks of the machine is little, so the machine provides that and uses the built library, unmodified. That
gives the same behaviour as on PiStorm without writing a kernel.

Facts, read at `powerpc.library` `ad05f6f` and Emu68 `3428f78`, which are those of release 26.0:

| Needed | Detail |
|---|---|
| 68k doorbell | `MOVEC` register `$1E0`. Write bit 31: interrupt the PowerPC. Bit 30: read, an interrupt from the PowerPC is pending; write 1, acknowledge it. Bit 29 is the same for Emu68's own ARM interrupt |
| 68k interrupt | Arrives as `PORTS`, and is held back while that is disabled |
| PowerPC doorbell | SPR 921, write bit 31: interrupt the 68k. That bit reads as 0; the others are kept |
| PowerPC kernel's base | SPR 944, a word of storage for supervisor mode, 0 after reset. Read on every exception |
| PowerPC counter frequency | SPR 904, read only: what the time base and the decrementer count at, in Hz. Read when the kernel starts |
| PowerPC waiting | `$7C20007C` (`waitrsv`): sleep until the reservation is lost. The boot wait uses it after an `lwarx`, so a plain store by the 68k has to end it. `$7C00007C` (`wait`): sleep until an interrupt. The idle task uses it. Neither is an instruction of a real G3 |
| PowerPC interrupt | External interrupt, vector `$500`. Delivery clears it |
| PowerPC vectors | Always those at `$FFF00000`. The library starts its tasks with `MSR[IP]` clear, and their first act is a system call, which on a 750 would go to `$C00`. On Emu68 `sc` does not look at the bit, and `mtmsr` sets it. So `ppc-vp` has a setting that keeps it set (`System::high_vectors`) |
| PowerPC ROM | At `$FFF00000`, 64 KB; starts at the reset vector, `$FFF00100`. An Amiga reset starts the PowerPC there again |
| Text for the log | A longword written to `$BFFF04`, by either processor: the address of text up to a 0, to be read at once. On an Amiga neither CIA is selected there (`A12` and `A13` are both 1) |
| Shared area | The 64 KB below the ROM. `$FFEFFF80`: the PowerPC waits there for the address of a start-up record from the 68k. `$FFEFFFFC`: the library's base. The boot stack is at `$FFEFFF00`, going down |
| Processor | Supervisor mode, exceptions, the decrementer, the time base, floating point. No AltiVec, and it is built without BATs and segments, so no MMU |
| Device tree | `devicetree.resource`, and `/emu68` with a `version` of three cells |
| 68k's MMU | Off, or with the shared area mapped to itself. Emu68 has no such translation; here `68040.library` has it on (section 5) |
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

Three things to know:

- The two halves have to be from the same build. The 68k's passes the hash of its source at the start, and the PowerPC's goes on
  waiting, without a word, if it is not its own.
- Those addresses are fixed by the library, not placed by AUTOCONFIG. That is the one exception to the rule that no address
  is a constant. They answer after all boards, and
  the PCI memory of `pcibridge-protocol.md` §5c ends below them, with a PowerPC or without.
- `version` tells every driver of the Emu68 family that this is an Emu68 of that version. So it is there only with a
  PowerPC. On 2026-12-29 no other looked at it: not rondoval's `emu68-common`, `68040.library`, or AmigaPorts' `apic.intc` and `timer.device`.

If this fails, or the library goes a way we cannot follow, the fallback is a library of our own, written from
Haage & Partner's documentation (Aminet `misc/os/WarpUP_V51Upd`).

## 4. Two processors at once

What it gains: a plain `RunPPC` makes the calling program wait, so one program gains little. The rest of
the system goes on running meanwhile, and asynchronous calls and PowerPC tasks of their own do overlap. AmigaOS itself
does not become a multiprocessor system.

The plan for it is `smp-plan.md` (proposed 2027-01-01), which has measured much of what follows and corrects some of it.

| Part | Work |
|---|---|
| Supervisor mode in the interpreter | Done |
| Doorbells, ROM, shared area | Done in the hosted runner |
| A second thread in the hosted runner | Moderate: the PowerPC's interpreter reaches RAM through the 68k's bus |
| A second processor on the boards | Moderate. None starts one today. UEFI has MP Services, but EDK2's on ARM refuses what is needed; Limine has a request for it; on ARM, PSCI is the other way |
| RAM shared by two processors | **The hard part** |
| Devices and graphics memory for the PowerPC | Moderate |

**RAM.** Everything assumes one thread. `MachineBus` borrows RAM as `&mut [u8]`, and the safety argument of the hosted direct map
(`crates/machine-hosted/src/directmap.rs`) says so outright. With two processors:

- RAM has to be reached by raw or atomic accesses, from both processors and from devices, without slowing the 68k. One
  more comparison per access has cost 26% on copies before.
- Hosts reorder memory accesses, ARM far more than x86, so the fences in section 3 have to be real on both.
- `TAS`, `CAS` and `CAS2`, and `lwarx`/`stwcx.`, have to be atomic on the host. (They are since 2027-01-01: `smp-plan.md` sections 7.1 and 7.3.)
- Code that one processor writes for the other has to reach the other's cache of decoded blocks. The library's cache
  functions are the place where programs say so.

**Devices.** Graphics memory should be mapped for both. Other device accesses from the PowerPC can be passed to the
68k's thread, which stays the only one to touch `MachineBus`.

**Sleep.** An idle 68k puts the host's processor to sleep. A doorbell has to wake it, and the PowerPC's has to sleep too.

## 5. In the hosted runner

```sh
scripts/fetch-powerpc-library.sh      # both halves, from Emu68's release, to nondistribution/ppc
machine-hosted --rom A1200.rom --hostblk workbench.hdf --fast-ram-mb 128 --dtboard --pcibridge=pcie \
    --boot-module nondistribution/ppc/powerpc.library --ppc-rom nondistribution/ppc/ppc.rom
```

- **The 68k's half** is a resident, and starts from the bridge's ROM like the drivers (`boot-modules.md`). It waits for DOS, wakes the
  PowerPC and patches `LoadSeg`. Nothing is installed on the disk.
- **`machine-core`'s `ppc.rs`** has the ROM, the shared area, the doorbells and the log. No access of the 68k's to RAM or a board got any slower.
- **The core** asks the machine about a `MOVEC` register that a 68040 does not have (`VpBus::read_control`). Only `m68k-vp` does, so there is no
  PowerPC with `m68k-rs`, `--cpu-speed cycle`, or in a recording.
- **Turns, on one thread** (`machine-hosted`'s `ppc.rs`). The PowerPC has one of up to 20 µs after each chunk of the 68k's, at
  once if the 68k rings, and all the time in which the 68k sleeps. Its own ends when it rings. With
  `--cpu-speed fixed` it runs as many instructions in a raster line as the 68k, by device time, and each run is the same. `--ppc-turns SEED` gives it a random number there, the same ones for the same seed.
- **Or at the same time**, which is the default at `--cpu-speed max` on a host with two processors: the PowerPC has a thread of its own. `--ppc-thread off` for turns. What that took, and what it gains, is in `smp-plan.md` sections 7.3 and 7.4.
- **A ring waits for the start.** After the 68k's half has given the PowerPC its start-up record, a helper task of its ends, and that rings
  the PowerPC. If the ring comes before the PowerPC has begun, it is taken in the few instructions between the PowerPC's allowing interrupts and
  its reply, the reply is never sent, and the 68k's half waits for it for good (`RunPPC` mostly works all the same, but bzip2 hangs). Processors that run together are
  hardly ever that far apart, but native 68k code (`--jit on`) got there in one turn. So a write by the 68k to the word that the PowerPC
  waits for ends the 68k's turn, and whenever the PowerPC goes on after such a wait, or a reset, rings are kept back until it waits again, or has run 100,000 instructions.
  Only a ring that comes with the end of a 68k task does the harm: the handler then turns to that task's memory (`smp-plan.md` section 7.4).
- **Time base and decrementer** count as the machine's timer does (`timer.md`), 14.19 MHz.
- What either half says goes to the runner's output, after `ppc:`. That includes the library's report of a crash.

**The MMU, again.** `68040.library` maps exec's memory and the boards of `expansion.library`'s list, and all other addresses to one page of
RAM. The library's process starts after that, so its first message went there and the PowerPC never saw it, without a
word from anyone. The shared area is now a node of the device tree with `m68k,announce`, and `devicetree.resource` adds a
`ConfigDev` for it (`devicetree-resource.md` §4b). The PowerPC has no MMU: it sees physical addresses. As `68040.library` maps RAM to
itself, that is the same, but a tool that moves pages, such as `MuFastZero`, makes the two differ.

**Checked, 2026-12-29:**

- `PPCProbe` (`m68k/ppcprobe`, `scripts/patch-ppcprobe-hdf.sh`): registers and floating point through `RunPPC`, 256 KB
  read and written by both, 1,000 calls of `Run68K`, and an asynchronous call in which each processor waits for the other. All
  pass, and the output is volamos' (`--cpu 68040 --ppc=emu68`), line for line. `real_rom.rs` has it as a test, for `max` and `fixed`.
- volamos' `switchprobe`, all of it: 860,000 interrupts each way, no error. Times in µs, best of five:

| | here | volamos |
|---|---|---|
| `RunPPC` of an empty function | 36 | 1.1 |
| `Run68K` of one | 33 | 0.6 |
| 68k writes to 32 KB | 32 | 190 |
| PowerPC writes to 512 KB | 114 | 453 |

A switch is slower here because the real library does it: about 4,900 PowerPC instructions of its kernel and 900 of the 68k's for a
`RunPPC`. volamos has a function on the host instead. There is no figure of a PiStorm or a card to compare with yet
([volamos issue 742](https://github.com/sidick/volamos/issues/742) collects them).

**WarpOS programs of others, 2026-12-29.** All run, and each file they write is the one they write under volamos, in `max` and in `fixed`:

- bzip2 0.9.5d (built with vbcc) and 1.0.0 (gcc); the JPEG group's `cjpeg`, `djpeg` and `jpegtran` (StormC), with integers and floating point.
- vbcc 0.9h's own WarpOS build: the compilers for PowerPC and 68k, the assemblers, the linker, and the program they make here.
- gcc-built programs from [volamos issue 739](https://github.com/sidick/volamos/issues/739): C++ exceptions, mutexes, condition variables, threads.
- Four at once, three of them started with `Run`.

`scripts/warpos-programs.sh` fetches them and makes the images, and `real_rom.rs` runs them in `fixed`. Seconds in `max`, one run each:

| | here, both interpreted | volamos | volamos `--jit` |
|---|---|---|---|
| bzip2 0.9.5d, 1.5 MB of text | 2.7 | 9.9 | 10.1 |
| the same program for the 68k | 6.0 | 31.8 | 2.7 |
| bzip2 1.0.0, the same text | 1.5 | 5.5 | |
| `cjpeg`, 640x480, floating point | 0.5 | 2.0 | |

`--jit` is m68k-rs' translator, and for 68k code only. Both of our cores have one now, on by default: `--jit`, and `--ppc-jit` for the PowerPC.
`jit-plan.md` has what that gains, step 6: bzip2 0.9.5d in 0.8 to 1.0 s, 1.0.0 in 0.46. The programs' files, pictures and counts of instructions are the interpreter's.

They found no fault in the PowerPC, but one in `pktport`'s handler (`pktport-protocol.md`, "Handler faults").

**WarpOS programs that draw, 2026-12-29**, on `rtgboard` with Picasso96 and its `cybergraphics.library`:

- PPCjpeg 1.22: a picture in a window on a 16-bit Workbench.
- AThrust, a game, with keyboard and `rtgmaster.library`: title, demo and play, on an 8-bit screen. The PowerPC writes to the board's memory itself.
  The title is the 68k build's, but for one step in four colours. That is `(int)(255 * pow(x, 1))` in two C libraries: the 68k's
  computes in 80 bits and returns a double, for which exact arithmetic gives the same values as our FPU.
- `mandelppc` from rtgmaster's archive.

AThrust asks for 320 by 200 to 256 and no more, which our board did not offer. It does now (`rtgboard-protocol.md`).
`scripts/warpos-graphics.sh` makes the images, and `real_rom.rs` looks at the pictures. Minislug 1.01 starts and stops again, as its archive lacks the levels.

**Not tried:** Warp3D and MiniGL, for which there is no driver here; AHI sound from the PowerPC; a datatype. A real PC.

## 5a. On a PC's board

`ppc = yes` in `M68K.CFG` adds the PowerPC on `board-qemu-q35` (x86-64 and ARM) and `board-pc`. It needs two files beside the board's own, which
`scripts/fetch-powerpc-library.sh` fetches and `PPC=nondistribution/ppc scripts/build-usb-image.sh` puts on a stick of your own:

| On the stick | What |
|---|---|
| `PPC.ROM` | `ppc.rom`, the PowerPC's half |
| `POWERPC.LIBRARY` | `powerpc.library`, the 68k's. The board adds it to its boot modules, so it is in no set and not in `LIBS:` |

- **Both or neither.** If a file is missing, the ROM has the wrong size, AROS starts, or the Amiga gets no PCI (the modules start from that board's ROM), the log says
  `ppc = yes: NOT done, as …`, and the machine starts without a PowerPC. The same with `m68k-rs`, which does not know the register of the doorbell.
- **It needs a Kickstart.** On AROS the library ends with an alert (80000002) as soon as it is started, in the hosted runner too. Not looked into.
- **The two must be of the same release** of Emu68. Nothing checks that.
- **The public image has neither file**, and `ppc` is off without the line.
- **At the same time as the 68k** if an x86-64 computer's UEFI starts the board and the computer has a second core (`smp-plan.md` section 7.6). Otherwise, as on ARM and with `board-pc`, they take turns, and a program for both is not faster
  than on one. The log says which: `ppc: on a processor of its own, …` or `ppc: in turns with the 68k, as …`. `ppc_thread = no` in `M68K.CFG` has them take turns everywhere, if something goes wrong.
- What the library says is in the log after `PPC |`, and a line that starts with `ppc:` now and then counts instructions and interrupts.
- **Test:** `scripts/test-q35-ppc.sh`, with a Kickstart, and `scripts/test-proxmox-ppc.sh` on a real x86-64 processor.

## 6. Order of work

1. ~~Wait for a release of Emu68's library~~: Emu68 26.0.
2. ~~A processor that is `no_std`~~: done, `ppc-vp`, made from `volamos-ppc`. Its supervisor mode too: exceptions, the
   decrementer, the registers of section 3.
3. ~~Start Emu68's library in the hosted runner with both processors **taking turns on one thread**~~: done (section 5). That is repeatable,
   so it is where bugs are found, and it stays as the mode for tests.
4. ~~Show with a small stress test that the design for shared RAM holds, on x86 and ARM. Then give the PowerPC its
   own thread~~: done in the hosted runner, and its default. `smp-plan.md` has the steps that follow.
5. Start the second processor on the boards. ~~From UEFI on x86-64~~: done (section 5a). `board-pc` and ARM have the PowerPC in turns.
6. ~~Speed: decoded blocks~~: done with step 2. A JIT: done, hosted and on by default (`jit-plan.md` step 6).

Step 4 has the most risk: its bugs would be rare and depend on timing.

## 7. Other engines

Surveyed 2026-12-14, when no published Rust crate ran PowerPC code. None is needed now.

- [`ppc750cl`](https://github.com/riptl/ppc750cl): disassembler and assembler, MIT/Apache-2.0. Possible help for tests.
- QEMU, Unicorn and PearPC: GPL. QEMU is run for comparison.
- WinUAE emulates a phase5 card and runs its real kernel from the card's flash. That is emulated silicon, the wrong model
  here (`device-ledger.md`).
