# `ppc-vp`: a fast PowerPC

**Status:** user mode and supervisor mode, 2026-12-29. The hosted runner uses it for Emu68's `powerpc.library` (`--ppc-rom`), and the PC's boards with `ppc = yes`. Since 2026-12-30 it runs hot code as native code (feature `jit`), by default where the direct map is (`--ppc-jit off` for none). `powerpc-library-notes.md` has what it is for, and
what came of it.

`crates/ppc-vp` is a 32-bit PowerPC, `no_std` and without an allocator. It is `volamos-ppc` from
[volamos](https://github.com/sidick/volamos) (the owner's, MIT/Apache-2.0) at `3bd684c`, made faster in the way of `m68k-vp`.
`Ppc` runs programs in user mode, and to its caller it is the same: the same `Bus` and `Stop`, and a `run` that stops at the same instruction with the same registers. Not taken
over is volamos' count of a G3's cycles.

## How it works

| File | What |
|---|---|
| `decode.rs`, `exec.rs`, `fpu.rs` | volamos-ppc's, nearly unchanged: all instructions, exact, one at a time, floating point in integers |
| `cache.rs`, `ir.rs` | Code is decoded once, in blocks of up to 32 instructions, into a form with all fields taken apart |
| `run.rs` | Runs that form. About 110 kinds of step; the rest go to `exec.rs` |
| `system.rs` | Supervisor mode, on top of all that: `System` |
| `host.rs` | The host's fused multiply-add, which `core` does not have. The only `unsafe` but for `jit/` |
| `jit/` | Native code for aarch64 and x86-64, from the same decoded form: see below |

- **Whatever does not go smoothly is done again by `exec.rs`:** no memory at an address, a result with an exception. The fast way has changed
  no register by then. So there is one place that knows what a stop looks like.
- **Blocks go on after a conditional branch** that is not taken. A comparison and the branch that depends on it are one step.
- **Changed code** is seen after `icbi`, as on a real processor. Without it a block is compared with memory the first time it runs in each epoch of
  2^14 instructions, as in `m68k-vp`. volamos-ppc, which keeps nothing, sees every change at once.

**Floating point.** A PowerPC's doubles are the host's, and IEEE 754 defines add, subtract, multiply, divide and the fused multiply-add to the
last bit. The host's result is used if it rounds to nearest, is a normal number (or a zero that has to be one), and brings no exception
that FPSCR does not have already. All other cases go to `fpu.rs`. "Inexact" is the usual exception: once a program has seen it, it stays set; until then
it is worked out whether the result was exact. Two bits of FPSCR, FR and FI, say how the last result was rounded. They are worked out when
something looks, and always before `run` returns.

A host without fused multiply-add (checked when it starts, on x86-64) uses `fpu.rs` for those instructions. One without floating point uses it for
all: that is `x86_64-unknown-none`, which `board-pc` is built for. Its native code still uses SSE2, which every x86-64 processor has: `board-pc` turns that on,
and nothing else there uses those registers. It has no fused multiply-add, so those go to `fpu.rs`.

## Native code

With the feature `jit`, and a `Jit` in `Ppc::jit`, a block that has been interpreted 16 times becomes native code. `jit-plan.md` has the frame, which is
`m68k-vp`'s: blocks go to each other directly, memory is found through a table of pages that the bus lends (`Bus::lend_page`), and an instruction that does not go smoothly is given to
`exec.rs`, with nothing changed yet. What is the PowerPC's own:

- **Registers.** On aarch64 all GPRs that programs use much have a register for good (r0, r1, r3 to r14, r27 to r31), and so do CR, CTR and all FPRs but f14 to f17. On x86-64 that is nine GPRs and CR.
  The choice is by counts over the programs of the benchmark and WarpOS'.
- **CR** is always complete, but for a field that the same block writes again before anything can look. A comparison and its branch use the host's flags, and what goes into CR is
  written after the branch, on either side.
- **Floating point** is the interpreter's rule: the host's result if it is a normal number, or a zero that has to be one. A block with arithmetic looks at FPSCR once, at its start: rounding to nearest,
  no exception enabled, and "inexact" already there. **Until a program has had its first inexact result, its blocks with arithmetic are interpreted.** FR and FI are worked out when something looks, as in `run.rs`.
- **The limit** of `run` is kept to the instruction: a block is only begun if all of it fits, and the interpreter does what is left.
- **Changed code** without `icbi` is looked for every 2^18 instructions.

## Supervisor mode

`System` is a processor with exceptions, for the kernel of Emu68's `powerpc.library`. It is a layer above `Ppc`: a supervisor's instruction, or anything
that raises an exception, stops `Ppc::run`, and `System` does what the processor does then. So a program runs at the same speed with it, and
its code is the same that is compared with volamos-ppc.

`System::run` returns one of these:

| Event | What the caller does |
|---|---|
| `Limit` | Runs it again |
| `Doorbell` | Interrupts the 68k |
| `Wait` | Runs it again after an interrupt, at the time given (the decrementer), or when the word given has changed (it may be the instruction, `b .`) |
| `Stub` | Only if it has set stubs |

To interrupt the PowerPC, the caller sets `external`. It is taken when `MSR[EE]` allows it, and that clears it.

**What is there**

- Exceptions: reset, data and instruction access, external, alignment, program, floating point not available, decrementer, system call, trace.
  Vectors at 0 or, after a reset, at `$FFF00000`. With `System::high_vectors` always there, as `powerpc.library` needs it.
- `MSR`: EE, PR, FP, ME, FE0, SE, BE, FE1, IP, IR, DR, RI. The others read as 0.
- `wait`, `waitrsv`, and `b .`, which sleeps too.
- Emu68's special registers: 900-906, 916-921 and 944. Emu68 describes them in its `docs/internals/PowerPCControlRegisters.md`; read at `3428f78`. The
  count of the host's cycles is one of instructions here, and the JIT's sizes are 0.

**Where it is not a 750**

- **No MMU.** IR and DR are kept and do nothing. The BATs, SDR1 and the other registers of a 750 that Emu68 does not implement either read as 0 and
  forget what is written. `mtsr`, `tlbie` and their like are illegal instructions, as on Emu68.
- **Where there is no memory**, there is a data or instruction access exception, "no translation found", whatever IR and DR say. There are no machine checks.
- **The time base cannot be set.** It is the 68k's too.
- An exception loses the reservation, which the architecture allows at any time, and Emu68 does.
- Only `lwarx` and `stwcx.` bring an alignment exception. Every other instruction works at any address.
- A floating-point exception that was already there when a program sets FE0 or FE1 is not raised then, only by the next instruction that has one.
- The caller's memory has to be the only thing that another processor changes: `run` compares the reserved word with memory when it begins and while it
  waits. That is right for two processors that take turns. For two at once the bus does the store, by compare-and-exchange (`Bus::store_conditional`).

What Emu68 does not have and this has: tracing (SE, BE) and floating-point exceptions (FE0, FE1), which the library's `SetHardware` asks for.

## Speed

`cargo run --release -p ppc-vp --example bench`, on the development Mac, 2026-12-29. Compiled C, median of three runs, M instructions/s, flat
memory and not the machine's bus:

| Program | volamos-ppc | `ppc-vp` | |
|---|---|---|---|
| CoreMark | 209 | 555 | 2.7x |
| Heap sort | 206 | 480 | 2.3x |
| Matrix, double | 112 | 458 | 4.1x |
| Mandelbrot, double | 66 | 398 | 6.0x |
| 3D vertices, single | 63 | 434 | 6.9x |

CoreMark is about 1,970 iterations a second, and 740 on volamos-ppc. It is not to be compared with the 68k's 829 (`cpu-core-c2.md`), which
was measured inside the guest. With `FLOAT` off in `host.rs` the last three are no faster than on volamos-ppc.

With native code (`--features jit`), 2026-12-30, the same Mac but slower that day, as the interpreter's numbers show:

| Program | interpreted | native | |
|---|---|---|---|
| CoreMark | 499 | 4,210 | 8.4x |
| Heap sort | 420 | 3,319 | 7.9x |
| Matrix, double | 412 | 2,573 | 6.2x |
| Mandelbrot, double | 367 | 2,326 | 6.3x |
| 3D vertices, single | 419 | 2,034 | 4.8x |

CoreMark is about 15,000 iterations a second then.

A system call and back, with a handler of five instructions, takes 72 ns.

Keeping decoded instructions gains nothing if they are then run by volamos-ppc's `execute`; taking their fields apart is what does it. Not measured: an x86-64 host.

## Evidence

- `tests/fuzz.rs`: random programs of all instructions on this and on volamos-ppc, a dev-dependency. Registers, memory, stop and count have to be the
  same after each run. More than a billion instructions on ARM and 90 million on x86-64 (under Rosetta, which has no fused
  multiply-add). `PPC_FUZZ` and `PPC_SEED` run more. Also with `FLOAT` off, and without the fused multiply-add.
- Native code: `cargo test --release -p ppc-vp --features jit` runs the fuzz above and the tests of supervisor mode and changed code with it, all blocks being translated at their first to third run, and with pages
  that the bus does not lend or lends only for reading. 480 million instructions on ARM, two fifths of them native, and 100 million under Rosetta. Of 20 bugs planted there, 18 were found. One, `lmw` over its own base register, gives the same result.
  The last needs a fused multiply-add on x86-64, which Rosetta does not have: only CI's machines run that code, if they have it (the log says).
- Bugs put in on purpose: 31 in user mode, of which the tests found 30 (the other one only made it check code more often), and 31 for supervisor
  mode, all found, eight of them only after tests were added for them.
- `tests/system.rs`, supervisor mode: a program of 70 cases provokes the exceptions and logs what its handlers find (`SRR0`, `SRR1`, `MSR`, `DAR`, `DSISR`, FPSCR). The log
  is the same as on QEMU's 750, but for four cases and two fields that the test names. `tools/ppc-system-qemu.py` makes that log. The rest is tests of our own:
  waiting, the doorbell, the external interrupt, Emu68's registers.
- `tests/fuzz.rs` again, without the FPRs or with floating-point exceptions on: blocks against one instruction at a time, as volamos-ppc has neither.
- `tests/vectors/`: volamos' cases, which it compares with QEMU's 750.
- The programs of the benchmark give the same results on both, and CoreMark checks its own.

`tests/fpu.rs` failed in a release build, in volamos too, for a reason that is not ours: the compiler makes ARM's `FNMADD` of `-(a.mul_add(b, c))`, which gives a zero
the other sign. The test keeps the two steps apart now. `run.rs` does not use the host's value for a zero there.

`scripts/build-ppc-bench.sh` builds the benchmark's programs, with Homebrew's `llvm`. The result is committed.
