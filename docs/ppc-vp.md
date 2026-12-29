# `ppc-vp`: a fast PowerPC

**Status:** user mode and supervisor mode, 2026-12-29. The hosted runner uses it for Emu68's `powerpc.library` (`--ppc-rom`); the boards do not. `powerpc-library-notes.md` has what it is for, and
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
| `host.rs` | The host's fused multiply-add, which `core` does not have. The only `unsafe` |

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
all: that is `x86_64-unknown-none`, which `board-pc` is built for.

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
  waits. That is right for two processors that take turns. **It is not enough for two at once**: `stwcx.` would have to be an atomic operation.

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

A system call and back, with a handler of five instructions, takes 72 ns.

Keeping decoded instructions gains nothing if they are then run by volamos-ppc's `execute`; taking their fields apart is what does it. Not measured: an x86-64 host.

## Evidence

- `tests/fuzz.rs`: random programs of all instructions on this and on volamos-ppc, a dev-dependency. Registers, memory, stop and count have to be the
  same after each run. More than a billion instructions on ARM and 90 million on x86-64 (under Rosetta, which has no fused
  multiply-add). `PPC_FUZZ` and `PPC_SEED` run more. Also with `FLOAT` off, and without the fused multiply-add.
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
