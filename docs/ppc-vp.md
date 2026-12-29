# `ppc-vp`: a fast PowerPC

**Status:** user mode, 2026-12-29. Nothing in the machine uses it yet. `powerpc-library-notes.md` has what it is for and
what is missing before an Amiga program can run on it.

`crates/ppc-vp` is a 32-bit PowerPC without supervisor mode, `no_std` and without an allocator. It is `volamos-ppc` from
[volamos](https://github.com/sidick/volamos) (the owner's, MIT/Apache-2.0) at `3bd684c`, made faster in the way of `m68k-vp`.
To its caller it is the same: the same `Bus` and `Stop`, and a `run` that stops at the same instruction with the same registers. Not taken
over is volamos' count of a G3's cycles.

## How it works

| File | What |
|---|---|
| `decode.rs`, `exec.rs`, `fpu.rs` | volamos-ppc's, nearly unchanged: all instructions, exact, one at a time, floating point in integers |
| `cache.rs`, `ir.rs` | Code is decoded once, in blocks of up to 32 instructions, into a form with all fields taken apart |
| `run.rs` | Runs that form. About 110 kinds of step; the rest go to `exec.rs` |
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

Keeping decoded instructions gains nothing if they are then run by volamos-ppc's `execute`; taking their fields apart is what does it. Not measured: an x86-64 host.

## Evidence

- `tests/fuzz.rs`: random programs of all instructions on this and on volamos-ppc, a dev-dependency. Registers, memory, stop and count have to be the
  same after each run. More than a billion instructions on ARM and 90 million on x86-64 (under Rosetta, which has no fused
  multiply-add). `PPC_FUZZ` and `PPC_SEED` run more. Also with `FLOAT` off, and without the fused multiply-add.
- Of 31 bugs put in on purpose, the tests found 30. The other one only made it check code more often. Two were found after the
  random numbers were given more values at the edges.
- `tests/vectors/`: volamos' cases, which it compares with QEMU's 750.
- The programs of the benchmark give the same results on both, and CoreMark checks its own.

`tests/fpu.rs` failed in a release build, in volamos too, for a reason that is not ours: the compiler makes ARM's `FNMADD` of `-(a.mul_add(b, c))`, which gives a zero
the other sign. The test keeps the two steps apart now. `run.rs` does not use the host's value for a zero there.

`scripts/build-ppc-bench.sh` builds the benchmark's programs, with Homebrew's `llvm`. The result is committed.
