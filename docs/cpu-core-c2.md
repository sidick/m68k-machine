# `m68k-vp` as a working core: C2 status

**Status:** Decoder, IR, interpreter, MMU, FPU and hosted integration built,
2026-12-23. Boots Kickstart 3.2 to Workbench in lockstep with m68k-rs, with
address translation on, and AROS, hosted and on the QEMU boards. The default
core since 2026-12-23, hosted and on the boards.
`docs/cpu-core-proposal.md` is accepted. m68k-rs stays as the
backup: `--cpu-core m68k-rs`, or the boards' `m68k-rs` feature.

## What exists

- `crates/m68k-vp`: `no_std`, allocator-free. The decoder is total over all
  65,536 opcodes. The block cache's storage is borrowed from the caller.
- `crates/machine-hosted/src/cpu_vp.rs`: the `GuestCpu` adapter.
- `crates/board-cpu`: what the bare-metal boards drive, either core behind the
  same methods, chosen at build time (`--features m68k-rs`, or `CPU_CORE=m68k-rs` for
  `scripts/run-qemu-q35.sh`). The boards' CI boots tick devices after every
  instruction; under this core at a fixed 424 instructions a raster line, as
  in hosted fixed mode. The UEFI board's interactive mode keeps real time and
  runs whole blocks, as in hosted max mode (`machine_core::pace`).
- Two run paths. `run` retires whole blocks and checks interrupts between
  them (max mode). `run_hooked` stops after every instruction with exact
  flags (fixed mode, replay).
- No cycle model and no batch back end, so `--cpu-speed cycle` and
  `--cpu-backend batch` select m68k-rs, and refuse `--cpu-core vp`.

## Not implemented

| Missing | What happens instead |
|---|---|
| Bus errors | only the MMU raises them; absent memory is open bus |

## Code changed without a flush

CINV and CPUSH naming the instruction cache, and MOVEC to CACR, discard all
decoded code. A guest that changes code without one of them is wrong, but often
gets away with it on a 68040, whose 4 KB cache soon forgets the old code. Decoded
blocks used to stay until the next flush, however long that was.

So each block's source is compared, by a hash, the first time it is used in each
epoch of 2^14 instructions, and decoded again if it has changed. Old code can
still run for the rest of an epoch, as it can on a real one. Epochs are counted
in instructions, not time, and do not depend on how a host splits them into runs,
which differs between a recording and its replay. One difference remains, and is older:
a run that stops inside a block is followed by one that decodes afresh from there,
where an unsplit run goes on with what it had. If that code was changed without a
flush, a replay can report a divergence that is not a fault of the core.
`BlockCache::check_every` sets its length; 0 turns the check off. The runner's
`cpu-core vp:` line counts the blocks found changed:
none in any replay or live boot of our Kickstart and AROS images, so what this
protects is software not tried yet.

It costs 5% of CoreMark in the guest: 862 before and 819 after (means of three
runs each, in turn). The check itself is 1-3% of that; with `check_every` 0 the rest
stays. The guest table below is from before this change.

With the guest's instruction cache off (CACR bit 15), as after reset, nothing is kept: every
instruction is decoded when it runs. AROS depends on that. It patches
`CacheClearU`'s jump and calls it before it has turned the cache on. Until
2026-12-23 this core ran the old jump, and AROS died. A page marked
cache-inhibited is still cached.

Nothing is handed to m68k-rs any more, and the adapter no longer contains one.
(Before the FPU was built a boot handed over 9,813 instructions, nearly all FSAVE and
FRESTORE.)

`RESET` is decoded together with the instruction after it, whether the cache is on or
off, and a run does not end between them: the code may be in memory that `RESET`
takes away (`warm-reset.md`).

## The FPU

`crates/m68k-vp/src/fpu/`. Everything the 68040 has in hardware and everything
it leaves to software, with 80-bit extended precision computed on integers:

- `x80.rs`: the arithmetic, on integers, with one place that rounds. Written
  for this core, not taken from m68k-rs, so that comparing the two means
  something.
- `mod.rs`: registers, condition codes, exceptions and the state frames of
  FSAVE and FRESTORE, including a frame that asks for its instruction to be
  run again.
- `exec.rs`: the instructions. None changes floating-point state before its
  last memory access is known to have worked, so an access error needs
  nothing undone.

- `soft/`: the transcendentals, FMOVECR's constants, FMOD, FREM and packed
  decimal, copied from m68k-rs (MIT, with its notice in
  `soft/LICENSE-m68k-rs`; the owner's decision, 2026-12-23) and changed to run on
  `x80.rs` and without an allocator. FINT, FINTRZ, FSCALE, FGETEXP and
  FGETMAN are our own, in `x80.rs`.

A 68040 would trap for the software part, and 68040.library would do the
work. Like m68k-rs as we configure it, this core never takes those traps:
denormals just compute, and overflow and underflow trap only if enabled.

The transcendentals are within one unit in the last place, not bit for bit what
Motorola's package or a 68882 gives.

Limits: FMOVE to memory never raises an exception, as in m68k-rs. A single or
double denormal result is stored normalized; what a 68040 leaves in the
register has the same value but may look different.

## The MMU

The proposal's draft left it out because "neither OS needs it". That is not
true of our own reference image: its `mmulibs` 68040.library builds page
tables and sets TC to `$8000`. At frame 4400:

- everything that exists maps to itself: chip RAM, CIAs and custom chips,
  the board windows at `$40000000`, fast RAM at `$50000000`;
- the ROM (`$F80000`) also maps to itself, write-protected;
- all other space maps to one dummy page (`$50070000`).

What is built (`crates/m68k-vp/src/mmu.rs`): three-level table search with
4 KB and 8 KB pages, indirect descriptors, U and M history bits,
supervisor-only and write-protected pages, separate user and supervisor
roots, transparent translation, PTEST, PFLUSH, MOVES through SFC/DFC, locked
cycles, operands and instructions that cross pages, and the access error
with its format 7 frame.

How it works:

- `MmuBus` wraps the machine's bus and takes logical addresses, so the same
  instruction code runs with translation on or off. A software TLB makes the
  usual access one compare.
- A refused access is noted and the rest of the instruction does nothing.
  Then its registers are put back and the access error is taken, so the
  guest's handler can fix the page and RTE restarts the instruction.
- A block of code never crosses a page, unless it is one instruction that
  does. Its physical address is checked each time it is entered.
- A fault while entering an exception is a double bus fault, and halts the
  CPU until reset.

Limits:

- Every PFLUSH form flushes everything, as in m68k-rs. Allowed by the
  architecture; only slower.
- In max mode, the CCR in an access error's frame can hold old values for
  flags that no later instruction in the block reads. A handler that
  restarts the instruction cannot tell. One that skips it could.
- A handler may clear WB3S.V to say it has done the refused write itself.
  The instruction is restarted without that write, and reads there what it
  read the first time. What to skip is kept per interrupted instruction
  (PC, stack pointer, root pointer and privilege), so tasks sharing code and
  handlers that fault do not mix. It covers eight at once. Only
  the instruction right after an RTE to that place continues one. No interrupt
  is taken in between, so the task cannot be removed there.
  If a trace comes in between, the RTE from that continues it. Two cases are
  still wrong. If the trace handler never returns, an interrupt at the same
  place, with the same stack, can later revive the restart and lose a write.
  And a handler that has had one write skipped, then returns from the next
  fault through a frame other than format 7, loses the record of the first.
  Exception: a
  write over the instruction's own pointer (memory indirect) or over the source of an
  ADDX, ABCD or the like is not undone for the restart.
- An odd vector for an address or access error halts the CPU, as a double
  bus fault. m68k-rs goes on stacking frames.
- For an access split by a page end, the frame gives the address, size and data
  of the whole operand (M68040UM 8.4.6.2, 8.4.6.4); MA says that the second page
  was the one refused. A handler that clears WB3S.V takes over all of it. The part
  on the first page is stored when the instruction restarts, whatever the handler
  did; the manual has it stored before the fault, and then again.
- The 68030's MMU instructions (`$F0xx`: PMOVE, and its PFLUSH and PTEST) take
  Line-F, as on a real 68040; Emu68 does the same. The owner's decision,
  2026-12-23. m68k-rs accepts them in supervisor state, so a guest that uses
  one behaves differently on the two cores. None of our images does.
- The M bit is dropped in user state, as in m68k-rs. A 68040 is believed to
  keep it, and use the master stack for the next exception. Neither exec nor
  AROS runs that way.

`--no-mmu` turns translation off in either core. On m68k-rs it also makes the
68030-form MMU probes trap instead of being ignored. A log replays only under
the setting it was recorded with.

## Evidence

All on 2026-12-23, Apple M3 Pro, release builds, Kickstart 47.115.

**Lockstep** (`docs/replay-log.md`): m68k-rs records in fixed mode, `vp`
replays, both with the MMU on (final TC `$8000`). Every device access must
match in order, address, width and value; registers and SR are compared at
checkpoints; RAM digests, page tables included, at the end.

| Image | Frames | Instructions | Checkpoints | Divergences |
|---|---|---|---|---|
| m68k-machine | 500 | 38,178,510 | 382,439 (every 100) | 0 |
| m68k-machine | 4400 | 41,871,237 | 43 | 0 |
| cpubench | 3000 | 195,908,507 | 196 | 0 |
| devtest | 3000 | 37,954,496 | 38 | 0 |
| soak | 3000 | 42,859,568 | 43 | 0 |
| AROS, no disk | 200 | 9,809,014 | 9 | 0 |

The software floating point is checked in three ways. The third fuzz now includes
all of it, with packed operands and k-factors: 20.9 million instructions, 2.8 million
exceptions and 1.1 million frames matched over four seeds. That tests what
surrounds the copied code and the arithmetic below it, not the copied
code itself, which is the same on both sides. For that, every function is
compared with the host's mathematics library over every exponent of a double
(4,000 values each, all within 7e-16), and the copied tests bring reference
values computed at high precision. It found one bug in the copied code by its
NaN's sign: FETOXM1 of a large number (issue 15 in `m68k-rs-issues.md`),
corrected here. Review found three more that no comparison could show (issue 16), and an
underflow this core lost for single and double results. Tests now also run
the functions over every extended exponent, which the host's doubles do not reach. Seven bugs seeded in the surrounding code were each caught.

cpubench used to stop at instruction 159,348,861, where m68k-rs stored a NaN as
the wrong integer (issue 13 in `m68k-rs-issues.md`). Recorded again with the new
pin it is clean to the end. All of the above were, with recordings from that pin.

The same five were clean with `--no-mmu` before the MMU was added.

No masking of undefined flags was needed. Permanent test:
`vp_core_replays_an_m68k_rs_boot` in `tests/real_rom.rs`, and
`vp_core_replays_an_m68k_rs_aros_boot`, which needs no licensed files.

**Live boots**, 4400 frames: the final screenshot is byte-identical to
m68k-rs's in fixed mode and in max mode.

**Boards**, under QEMU: AROS boots on `board-qemu-virt` and on
`board-qemu-q35` for x86-64 and ARM, with the same guest serial output as on
m68k-rs, in about half the time (12 s against 22 s, debug builds). CI runs
both cores on all three. Kickstart 3.2 boots to Workbench on the ARM UEFI
board with HVF, its MMU on, to the same picture as on m68k-rs.

**As the default core**: all 62 real-ROM tests pass, those that name no core
on this one. `max` mode used to lose serial output that the guest wrote faster
than the host took it, 8% of AROS's boot text on m68k-rs and 63% on this
core. The bus now asks for a boundary when the buffer is half full.

**Fuzzing** (`crates/m68k-vp/src/fuzz.rs`), against m68k-rs: every opcode
with random operands, and random straight-line blocks with flag liveness
on. Both run without translation and again under random page tables, which
contain invalid, protected, supervisor-only and indirect entries. No
published 68020+ single-step suite was found, so this stands in for the
proposal's §5.1 layer 1. Seeds 101-103 together, no failures:

| | Instructions | Blocks | Blocks ending in the same fault |
|---|---|---|---|
| MMU off | 3.8 million | 5.7 million | - |
| MMU on | 3.7 million | 2.1 million | 3.7 million |

Ten bugs seeded on purpose, seven of them in the MMU, were each caught.

The FPU has a third fuzz: sequences of six floating-point instructions with
random registers, FPCR and state frames, and a handler that saves and restores
the state. With seed 9, 18.8 million instructions, 2.5 million exceptions and 1.0
million frames matched. It first passed for a bad reason: its frames were
laid out four bytes off, so FRESTORE never restarted anything. A seeded bug
that went uncaught showed that, and the fixed test found a real one (BSUN from a
restored frame did not reach the accrued byte). Five bugs seeded in the FPU are
now each caught. Apart from m68k-rs, `x80.rs` is checked against the host's own
FPU in single and double precision (5 million pairs, and 200,000 over
every exponent, for overflow and denormals), and against 64-bit integer arithmetic.
Three mistakes no comparison with m68k-rs could show, because it shares them
or is not involved, were found by review and by reading the manual: NaNs stored as
integers, the range of single and double results, and a restart record one
write too short for a busy FSAVE.

Directed tests cover what random cases do not reach: a handler that
supplies the page and restarts, one that takes over the write, and a page
of data and code remapped with only a PFLUSHA.
CAS and CAS2 have a test of their own, as random compare registers never match
(20,000 cases, 8,000 swaps, five seeded bugs caught). That a failed compare
still writes the old value back is checked on a bus that records writes.
`VP_FUZZ_ROUNDS`, `VP_FUZZ_BLOCKS` and `VP_FUZZ_SEED` set the size and seed.

Under translation these differences from m68k-rs are allowed, not matched:

- the size field for a refused instruction fetch, and for a refused bit
  field access, whose address, half and data fields are not compared either;
- which fault wins when an instruction near a page end has more than one,
  and how much of an illegal or privileged one is fetched there;
- LINK.L after a refused push: m68k-rs goes on fetching;
- split writes: m68k-rs stores the part that was allowed before the refusal;
- how far an undefined FPU encoding gets before it is recognized, and when an
  FScc raises BSUN;
- FETOXM1 of a number above 11,000: m68k-rs can be one off in the last place;
- blocks that end in a fault: registers and PC are compared, not the frame.

m68k-rs is the only oracle here. A mistake both cores share is invisible
to it. Review found several of those; `docs/m68k-rs-issues.md` lists the
ones to take upstream, with reproductions.

## Speed

**Whole machine**, fixed mode, 3000 frames, user time, three runs each:

| Image | m68k-rs | m68k-rs `--no-mmu` | vp | vp `--no-mmu` | vp speedup |
|---|---|---|---|---|---|
| m68k-machine | 1.47-1.48 s | 1.37-1.39 s | 0.73-0.75 s | 0.72-0.73 s | 2.0x |
| cpubench | 6.21-6.49 s | 6.18-6.28 s | 2.80-2.88 s | 2.79-2.89 s | 2.2x |

The FPU changed little of this: cpubench took 2.94-3.00 s with it and
2.91-2.94 s without, eight runs each: 1%.

With the same MMU setting both cores retire exactly the same instructions.
Turning translation on costs `vp` 2% or less. Having it in the
code made fixed mode 10-15% slower than the build before it, translation on
or off (2.46-2.50 s for cpubench, measured the same day).

Do not use max mode's `busy_mips` (113 against 25) as a speedup: `vp` ran
three times as many instructions in that time, so the two figures are not
for the same work.

**Kernels** (`cargo run --release -p cpu-bench`), M instructions/s, median
of three runs, no translation:

| Kernel | m68k-rs interp | m68k-rs batch | vp | vp cold | vp / interp |
|---|---|---|---|---|---|
| reg_addq_bra | 104.1 | 176.4 | 447.3 | 143.6 | 4.3x |
| reg_tst_bne | 63.4 | 203.2 | 408.4 | 151.8 | 6.4x |
| reg_mix | 83.4 | 191.2 | 368.2 | 153.2 | 4.4x |
| mem_copy | 48.9 | 97.3 | 253.7 | 113.0 | 5.2x |
| mem_fill | 46.2 | 127.9 | 345.0 | 110.9 | 7.5x |
| struct_walk | 44.9 | 103.1 | 287.4 | 115.2 | 6.4x |
| movem_saverestore | 36.6 | 87.3 | 126.7 | 75.8 | 3.5x |
| jsr_rts_chain | 85.7 | 145.3 | 193.9 | 127.8 | 2.3x |
| muldiv_mix | 87.3 | 117.2 | 391.0 | 147.9 | 4.5x |
| bitfield_ops | 67.3 | 64.2 | 214.3 | 100.2 | 3.2x |
| cmp_branchy | 74.8 | 189.5 | 329.1 | 143.1 | 4.4x |

The kernels use flat memory, not the machine's bus.

**In the guest**: `CPUBench` under Kickstart 3.2.2, `--cpu-speed max`, on the
development Mac, 2026-12-23. Mean of two runs of each core, taken in turn. M
instructions/s unless stated.

| kernel | `m68k-vp` | m68k-rs | ratio |
|---|---|---|---|
| reg_addq_bra | 386.0 | 62.5 | 6.2x |
| reg_tst_bne | 387.0 | 45.5 | 8.5x |
| reg_mix | 348.8 | 49.8 | 7.0x |
| cmp_branchy | 337.3 | 53.1 | 6.4x |
| mem_fill | 256.7 | 34.7 | 7.4x |
| struct_walk | 232.8 | 32.8 | 7.1x |
| bitfield_ops | 152.8 | 41.8 | 3.7x |
| jsr_rts_chain | 204.5 | 54.4 | 3.8x |
| mem_copy | 179.6 | 37.1 | 4.8x |
| movem_saverestore | 95.4 | 27.7 | 3.4x |
| muldiv_mix | 383.5 | 52.9 | 7.3x |
| **CoreMark (iterations/s)** | **829** | **138** | **6.0x** |

That is 11 times the CoreMark of the 68060 at 50 MHz measured in Copperline
(74.4, `docs/bus-fast-path-plan.md`), which ran without its branch cache or
superscalar dispatch. A real one at that speed, in an Atari Hades, is listed
at [121.8](https://github.com/czietz/coremark/wiki/Results), from a different
build of CoreMark: about 7 times. Either way it is past the floor of twice a
68060.

## Found on the way

- The prototype never set the condition codes for several instruction
  classes, and dropped flags that were live across a block's end. Its gate
  did not compare SR, so it could not see either.
- Jumping to an odd address, and tracing STOP, were both missing until
  review; T0 also wrongly traced branches that were not taken.
- STOP must not stop when its new mask admits an interrupt already pending.
- The replay log recorded instruction fetches from boards' boot ROMs as
  device reads, which only a core with m68k-rs's exact fetch pattern could
  replay. Log version 3 leaves fetches out.
- An oracle that improves finds more. The m68k-rs pin of 2026-12-23 (`2de671b`)
  had fixed what we reported, and showed four mistakes here, two of them once
  shared by both cores: T0 did not trace CINV, CPUSH, STOP or moves of the FPU
  control registers (M68040UM 8.2.6); a signaling NaN stored as an integer
  raised OPERR, not SNAN (table 9-11); the undefined FPU opmode `$17` ran as
  FMOVECR; and a busy frame saved for an overflow lacked the bit in NMCEXC that
  frames from a real A4000 have (m68k-rs PR #328).
- The pin of 2026-12-24 (`435a93d`) showed three more. FTANH above 32 gave
  exactly 1 when rounding toward zero or down. A busy frame saved for an overflow
  always had a clear sticky bit, which a real A4000 sets for an inexact extended result
  (m68k-rs issue 326). What it does with the bits that single or double precision
  drops is not known; both cores leave them out. And the frame for a split access described only
  the refused part, as said above. m68k-rs had done the same in all three.
- The ROMWack break-in tests passed by luck of timing. They failed with the new
  pin's instruction timings, and with some numbers of DELs on either core
  (`docs/serial-debugging.md`).
