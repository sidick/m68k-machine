# `m68k-vp` as a working core: C2 status

**Status:** Decoder, IR, interpreter and hosted integration built, 2026-12-23.
Boots Kickstart 3.2 to Workbench in lockstep with m68k-rs. Opt-in with
`--cpu-core vp`; m68k-rs is still the default everywhere, and the board
crates do not use this core. `docs/cpu-core-proposal.md` is still a draft:
this work does not accept it, and none of its §12 ADR changes is made.

## What exists

- `crates/m68k-vp`: `no_std`, allocator-free. The decoder is total over all
  65,536 opcodes. The block cache's storage is borrowed from the caller.
- `crates/machine-hosted/src/cpu_vp.rs`: the `GuestCpu` adapter.
- Two run paths. `run` retires whole blocks and checks interrupts between
  them (max mode). `run_hooked` stops after every instruction with exact
  flags (fixed mode, replay).
- No cycle model, so `--cpu-core vp` is refused in cycle mode, and with
  `--cpu-backend batch`.

## Not implemented

| Missing | What happens instead |
|---|---|
| FPU, 030-form PMMU probes, PTEST, MOVES, CAS2 | the adapter runs that one instruction on an m68k-rs core and counts it by opcode family (end-of-run `cpu-core vp:` line) |
| Address translation | every address is physical; see below |
| Code changed without a cache flush | the old translation keeps running. Only CINV/CPUSH naming the instruction cache, or MOVEC to CACR, discards code. The proposal's §4.7 source check is not built |
| Bus errors | none are raised; absent memory is open bus |

The callout means the core cannot yet run without m68k-rs, so it cannot
yet replace the fork on bare metal. A 4,400-frame boot makes 9,857
callouts in 41.9 million instructions, nearly all `$F300`/`$F340`
(FSAVE/FRESTORE).

## The MMU is in use

The proposal's §3 says "MMU. Neither OS needs it". That is not true of our
own reference image. Its `mmulibs` 68040.library builds page tables and
sets TC to `$8000`. At frame 4400 under m68k-rs:

- everything that exists maps to itself: chip RAM, CIAs and custom chips,
  the board windows at `$40000000`, fast RAM at `$50000000`;
- the ROM (`$F80000`) also maps to itself, write-protected;
- all other space maps to one dummy page (`$50070000`).

So a core with no MMU runs the same code at the same addresses, and
differs in three visible ways: U and M bits are never set in the
descriptors (the guest reads them; this is where lockstep first
diverged), a write to ROM is ignored rather than faulting, and absent
memory reads as open bus rather than as the dummy page. Enforcer-style
tools would not work.

`--no-mmu` turns translation off in m68k-rs too, and lockstep recordings
use it. With it the final TC is 0. **Open decision:** leave the MMU out
and correct the proposal's reason, or put it in scope.

## Evidence

All on 2026-12-23, Apple M3 Pro, release builds, Kickstart 47.115.

**Lockstep** (`docs/replay-log.md`): m68k-rs records in fixed mode with
`--no-mmu`, `vp` replays. Every device access must match in order, address,
width and value; registers and SR are compared at checkpoints; RAM digests
at the end.

| Image | Frames | Instructions | Checkpoints | Divergences |
|---|---|---|---|---|
| m68k-machine | 500 | 38,208,761 | 382,741 (every 100) | 0 |
| m68k-machine | 4400 | 41,900,784 | 43 | 0 |
| cpubench | 3000 | 195,924,436 | 196 | 0 |
| devtest | 3000 | 38,726,917 | 39 | 0 |
| soak | 3000 | 42,866,882 | 43 | 0 |

No masking of undefined flags was needed. Permanent test:
`vp_core_replays_an_m68k_rs_boot` in `tests/real_rom.rs`.

**Live boots**, 4400 frames: the final screenshot is byte-identical to
m68k-rs's in fixed mode and in max mode.

**Fuzzing** (`crates/m68k-vp/src/fuzz.rs`), against m68k-rs: every opcode
with random operands, and random straight-line blocks with flag liveness
on. No published 68020+ single-step suite was found, so this stands in
for the proposal's §5.1 layer 1. Seeds 77-80 together: 5.1 million
instructions and 7.6 million blocks, no failures. Three bugs seeded on
purpose were each caught. `VP_FUZZ_ROUNDS`, `VP_FUZZ_BLOCKS` and
`VP_FUZZ_SEED` set the size and seed.

m68k-rs is the only oracle here. A mistake both cores share is invisible.

## Speed

**Whole machine**, fixed mode, 3000 frames, user time, three runs each:

| Image | m68k-rs | m68k-rs `--no-mmu` | vp | vp vs `--no-mmu` |
|---|---|---|---|---|
| m68k-machine | 1.57-1.59 s | 1.45-1.52 s | 0.63-0.65 s | 2.3x |
| cpubench | 6.70-6.91 s | 6.59-6.74 s | 2.51-2.55 s | 2.6x |

The `--no-mmu` column retires exactly the same instructions as `vp`.
Do not use max mode's `busy_mips` (176 against 34) as a speedup: both
cores were busy for about 3 s, and `vp` spent it on five times as many
instructions, so the two figures are not for the same work.

**Kernels** (`cargo run --release -p cpu-bench`), M instructions/s:

| Kernel | m68k-rs interp | m68k-rs batch | vp | vp cold | vp / interp |
|---|---|---|---|---|---|
| reg_addq_bra | 97.4 | 177.7 | 458.9 | 148.0 | 4.7x |
| reg_tst_bne | 59.8 | 196.9 | 606.5 | 178.3 | 10.1x |
| reg_mix | 84.7 | 194.5 | 446.9 | 147.0 | 5.3x |
| mem_copy | 46.9 | 96.5 | 259.7 | 109.3 | 5.5x |
| mem_fill | 43.9 | 129.1 | 388.4 | 115.4 | 8.8x |
| struct_walk | 44.3 | 107.2 | 345.1 | 123.8 | 7.8x |
| movem_saverestore | 35.7 | 87.8 | 143.9 | 84.6 | 4.0x |
| jsr_rts_chain | 84.3 | 141.1 | 182.1 | 117.8 | 2.2x |
| muldiv_mix | 83.4 | 116.6 | 474.2 | 161.6 | 5.7x |
| bitfield_ops | 64.9 | 64.6 | 241.3 | 107.2 | 3.7x |
| cmp_branchy | 73.9 | 191.3 | 408.7 | 156.2 | 5.5x |

One run. The kernels use flat memory, not the machine's bus.

## Found on the way

- The prototype never set the condition codes for several instruction
  classes, and dropped flags that were live across a block's end. Its gate
  did not compare SR, so it could not see either.
- STOP must not stop when its new mask admits an interrupt already pending.
- The replay log recorded instruction fetches from boards' boot ROMs as
  device reads, which only a core with m68k-rs's exact fetch pattern could
  replay. Log version 3 leaves fetches out.
