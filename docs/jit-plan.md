# A JIT for `m68k-vp` and `ppc-vp`: plan

**Status:** accepted 2026-12-29 with the defaults of section 10. Steps 1 to 3 are built: the hosted runner runs native code by default at `max` speed (section 7; `--jit off` for none). So do x86-64 (step 4) and the boards (step 5; `jit = off` in `M68K.CFG` for none) since 2026-12-30, when the owner took the numbers from a VM on a real x86-64 processor for the second gate. No real PC has run it yet. Step 6, the PowerPC, is built for the hosted runner and on there by default since the same day, on the owner's word (`--ppc-jit off` for none). A throwaway emitter was run against the real interpreter to get the
numbers in section 3; it is not in the repository.
**Relates to:** `cpu-core-proposal.md` §4.5-§4.8 (the earlier sketch, checked in section 9), `cpu-core-c2.md`,
`ppc-vp.md`, `direct-mapping.md`, ADR 0006.

Marked throughout: **measured** (here, today, Apple M3 Pro, release builds, load average about 2, so ±5%), **read**
(from code or a document, with its place), **guess**.

## 1. Recommendation

1. **A template JIT for each block of the IR we have, with blocks chained to each other, and the interpreter kept for
   everything else.** Not traces, not straight from 68k.
2. **The 68k first, on aarch64 in the hosted runner, up to a gate; then x86-64 before any polish; then the boards; the
   PowerPC last**, on the same back end. One at a time is not just easier: the two IRs cannot share a lowering (section 5.2).
3. **Memory through a software TLB checked inline, never through host faults.** Native code touches RAM only. A device,
   a page not in the TLB, an MMU fault or an exception leaves native code at an instruction boundary and the
   interpreter does it, as it does today.
4. **Stop early if it does not pay:** the second step must run CoreMark in the guest at three times today's 786, or
   the work ends there with only the harmless first step merged.

**Expected gain.** For CPU-bound 68k code on aarch64: **4 to 8 times** the interpreter. The basis is measured: the
prototype runs compiled C at 8.5 to 8.9 times the interpreter with the TLB check on every access (11 to 12.8 times
without), bit for bit the same results, in flat memory. The discount is a guess, for what the prototype lacks: the
machine's bus, call-outs for what is not translated, code checks. On x86-64: **not known**; a guess is 3 to 6 times,
and step 4 measures it on a real PC. 68k floating point: little, as it stays exact in software. Boot and an idle
Workbench: nothing, they sleep. The PowerPC: not measured.

## 2. What limits real use

- **CPU-bound work is limited by the core, and by nothing else.** Measured: `bzip2_68k -c text` (Aminet's build, the
  267,641 bytes of `scripts/warpos-programs.sh`) in the hosted runner, `max`, MMU on, takes **0.945 s, all of it host
  CPU time** (three runs within 5 ms). volamos counts 187.6 million instructions for it (`--profile`), so the machine
  runs it at **198 M instructions/s**. A sample of that second: 83% in `VpCore::run_mapped_block` with `exec` inlined,
  10% in the bus's read and write functions, which are calls, not inlined; no device or pacing code to speak of.
- **m68k-rs' JIT is about three times our interpreter on the same program, once warm.** Measured, volamos `--jit` against the
  hosted runner: 0.50 s against 0.945 for that text, and 1.93 against 5.73 for 1.5 MB (volamos without its JIT: 26.9), with the same output from volamos both ways.
  So 3.3 times for each further megabyte, after some 0.2 s of start-up and translating. `powerpc-library-notes.md` section 5 has 2.7, 6.0 and 31.8 s for another text of 1.5 MB.
- **The 68040's MMU costs nothing in `max`.** Measured: CoreMark in the guest 786 with translation on, 781 with
  `--no-mmu`. (`cpu-core-c2.md` has 2% for `fixed`.)
- **Boot and idle are sleep.** Measured: the CPUBench image, 6000 frames: 119.8 s on the clock, 102.0 s asleep. Read:
  `cpu-core-c0-profile.md` found the same.
- **Real code is short blocks.** Measured, CoreMark built with gcc -O2 for the 68040, 89 million instructions:
  **4.36 instructions a block**, 19% of executed ops are `Bcc`, 28.7% compute a flag, and 70 shapes of op (kind,
  addressing mode, size, flags or not) make 97.7%. The interpreter looks a block up, and checks for interrupts and a
  boundary request, every 4.4 instructions. That is what a JIT removes.

## 3. The prototype

About 480 lines: an aarch64 emitter over `m68k-vp`'s decoder and IR as they are (`decoder::decode_block`, liveness on),
with `VpCore::run` as the fallback, on macOS with `MAP_JIT`. Guest registers in `w0`-`w15`; flags taken from the host's
NZCV into a register when liveness wants them; a compare and its branch use the host's flags directly; blocks patched
to jump to each other; an instruction budget counted down at every block's head; indirect jumps through a table of
4,096 entries. Its "verify" mode ran both tiers block by block and compared registers, CCR and memory: no difference,
and CoreMark's own check passes.

Compiled C in flat memory (`crates/ppc-vp/bench/bench.c` built for the 68040), M instructions/s, best of three:

| | interpreter | JIT | JIT, TLB check on every access | JIT, no chaining |
|---|---|---|---|---|
| CoreMark, 893 M instructions | 277-292 | 3128 (11x) | 2401 (8.5x) | 291 (1.0x) |
| Heap sort, 578 M | 290 | 3703 (12.8x) | 2589 (8.9x) | 418 (1.4x) |

What it settled:

- **Chaining is the whole gain.** Returning to a dispatcher after each block gains nothing.
- **A fallback that leaves native code is dear.** With bitfield and 64-bit multiply untranslated, 6.9% of CoreMark's
  instructions went back to the interpreter, 8.9 million times, and the gain fell from 11 to **3.9**. Two more
  templates restored it. So an untranslated op must be a call from native code, not a way out of it.
- **The TLB check costs a quarter to a third**, not a multiple.
- **A validity check at every block's head is free**: one byte loaded and tested, 3126 against 3150.
- **Pinning registers matters.** On `cpu-bench`'s kernels the same emitter with every guest register in memory ran
  at 648 to 4,403 M/s where pinned it ran at 1,692 to 22,404: 1.2 to 8.8 times slower, kernel by kernel. That is
  the pessimistic picture of x86-64.
- Code size: 49 KB for 9.7 KB of 68k, 88 KB with the TLB checks.
- **Making code writable, runnable and visible has to be cheap.** The prototype does it for every block and invalidates its whole
  1 MB of instruction cache each time: 0.1 ms a call, about 45 ms for CoreMark's 423 blocks, so a run of 12 million instructions gains
  nothing. The table is of long runs, where that disappears. The real one invalidates only what it wrote, and step 2 reports the time spent translating.

What it did not have: the machine's bus, translation on, faults, devices, changed code, interrupts other than the
budget, x86-64.

The kernels are no guide. With m68k-rs' `jit` feature `cpu-bench` gives 4,300 to 8,500 M/s on the register kernels
(Cranelift folds sixteen `addq` into one), 1,000 to 1,700 on memory, and 115 and 58 on `muldiv_mix` and
`bitfield_ops`, which it does not translate: slower than our interpreter's 319 and 215.

## 4. The three

**m68k-rs** (read: `src/core/trace_jit.rs`, 29,685 lines, and its directory; skimmed, not read through). Records a
trace of its decoded "simple ops" once a head has been hit 128 times, and compiles it with Cranelift, on a worker
thread; a portable executor runs the same traces elsewhere. Traces guard their branches and leave through the
interpreter. Code is compared with its source on entry, or the bus promises an epoch that changes when a marked code
page is written; compiled stores consult a per-page filter. Memory is a checked window over RAM. **Taken:** the store
filter as the later answer to changed code (section 5.4), and its measurement that a short trace behind an indirect call does not pay.
**Not taken:** Cranelift, which needs `std` and an allocator, so it reaches no board; traces, whose machinery is most
of those lines. Nothing is copied.

**Amiberry** (read: `src/jit/arm/compemu_support_arm.cpp`, `x86/exception_handler.cpp`, by search; GPL, nothing
copied). Compiles straight from 68k, a block at a time, from handlers generated per opcode and per host. A block is
interpreted a number of times first, and that run notes which instructions touched memory that is not plain RAM;
those are compiled as calls. Guest memory is at a fixed host offset, and a fault handler decodes the faulting host
instruction and does the access. Blocks carry a checksum; a guest flush only marks them to be checked when next run.
Blocks jump to each other and count a budget down. A liveness pass decides which flags to keep. On macOS it uses
`MAP_JIT` and the per-thread write switch. Its FPU uses host doubles unless told to be strict. **Taken:** check on reuse instead of discarding; learn in the interpreter which sites do I/O.
**Not taken:** the fault handler; a translator per host (103,762 generated lines for x86, 54,551 for ARM).

**Emu68** (read: `docs/internals/*.md`, `include/config.h`, comments of `src/ExecutionLoop.c` at `3428f78`; MPL-2.0,
nothing copied; also `emu68-writeups-notes.md`). Straight from 68k to AArch64, every 68k register in a host register,
floating point in host doubles. A unit is up to 256 instructions and follows branches. Three loops: chained units when
the guest's instruction cache is on; with it off, every unit is checked against its source before it runs and nothing
is chained; an interpreter for trace mode. A flush is a new epoch, and old units come back if their source is
unchanged. Its PowerPC translator pins GPR0-13, LR and CTR and allocates the rest. It does not model the 68040's
MMU. `~/src/external/emu68_86` is MBeijer's fork with an x86-64 port in progress: it has its own copy of every
translator file (about 9,000 lines for the 68k, 3,800 for the PowerPC), its own register allocators, execution loop
and exits. With the Cortex-A9 port in the proposal's §4.5 that is two cases of "a new host is a new translator".
**Taken:** the three loops, which are ours already (cache off keeps nothing, trace goes to `run_hooked`); epoch and
check on reuse. **Not taken:** doubles for the 68k's FPU; translation without an IR.

## 5. Design

### 5.1 Kind of JIT

- **A block of the existing IR at a time**, the same blocks the interpreter runs, so the two tiers stop at the same
  places and can be compared there. Rejected: traces and regions, for their size and because the per-block design
  already reaches 8 to 11 times; straight from 68k, because every host then repeats the 68k's semantics.
- **Registers pinned for good, not allocated.** aarch64: all sixteen, with flags, X, the budget, the CPU state, the
  TLB and the jump table in others (`x18` is the platform's). x86-64 has ten to give: pin the busiest (a histogram of
  real code decides which; A7 for certain) and use memory operands for the rest. Rejected: allocating per block, which
  buys little in blocks of 4.4 instructions.
- **Flags: the host's, captured.** An op whose flags liveness wants is followed by a read of the host's flags into a
  register, in the host's layout; X is kept apart. A branch right after its compare uses the live host flags.
  Conversion to the 68k's CCR happens only where the interpreter is entered. Rejected: keeping operands to compute
  flags later; liveness already leaves only 28.7% of ops with any flag to compute.
- **Hot** is a count in the block's slot, default 16 runs, to be tuned. Nothing is translated while the guest's
  instruction cache is off, with trace bits set, or in `run_hooked`.
- **The interpreter does the rest, at two distances.** A call from native code to `exec` for one instruction (registers
  stored and loaded around it); a block never translated. (Until step 3 there was a side exit between them.)
- **Lowering is written once**, against a small macro assembler (add, subtract and logic with or without flags, loads
  and stores of big-endian data, branch on a condition, call, exit), which each host implements. The proposal's "one
  emitter per host" holds at that level, not at the level of IR ops.

### 5.2 One back end, two front ends

| | `m68k-vp` | `ppc-vp` |
|---|---|---|
| An op is | one 68k instruction with its operands as `Ea` (`ir.rs:3`, `:68`) | one instruction with fields taken apart, about 110 kinds (`ir.rs:13`, `:146`) |
| Conditions | a wanted-flags mask per op (`passes.rs`) | CR fields; compare and branch already fused |
| Blocks | end at every branch, 64 ops (`ir.rs:677`) | go on past a branch not taken, 32 instructions (`cache.rs:12`) |
| Bus | cannot fail; the MMU notes a refusal on the side (`bus.rs:3`) | every access returns `Option` (`lib.rs:62`) |
| When it goes wrong | registers put back by `Undo` (`interp.rs:749`) | nothing was changed yet; `exec.rs` does it again |
| Registers | 16 of 32 bits | 32, and 32 doubles |

They share no op, no operand form and no fault rule, so they are not merged. **Shared**, in a new `crates/vp-jit`: the
macro assembler and its two hosts, executable memory, the block and jump tables, chaining and its undoing, the entry
and exit stubs, the TLB entry's layout. **Separate**: each core's lowering, beside its IR.

68k first: it runs on every board, every program uses it, and it is the slower one in real code (198 M/s on bzip2 here; `ppc-vp`
runs compiled C at 400 to 555, `ppc-vp.md`, though in flat memory). The PowerPC is in the hosted runner only.
aarch64 first because the gate is cheapest to reach on the development Mac; x86-64 straight after, as PCs are the
real target and x86-64 is where the gain is in doubt.

### 5.3 Memory

- **A TLB entry holds a host address** for a guest page that is plain RAM or ROM and that the MMU, if on, allows.
  Native code computes the address, compares the tag of its first and last byte, and reads or writes. `mmu.rs`'s table
  is nearly that already (`mmu.rs:44`, `:720`): it gains the host address, and a tag that never matches where there
  is none. With translation off the same table is filled with identity entries. So there is one path, and
  `68040.library` turning translation on changes nothing for the JIT.
- **A miss calls for help**: first for the page, with the table search and its U and M bits, and the access is tried again. If there is
  none to be had (a device, open bus, an access error, an access over a page's end) the interpreter does that one instruction,
  and native code goes on after it. So native code never sees a device, never raises a bus error, and never needs
  the pacing check (`board-cpu/src/lib.rs:38`). The write tag stays empty until M is set, as now. (The plan was to leave the block there, and to
  translate it again with a call once a site had left often. The call is behind every access instead, out of its way.)
- **So that the interpreter can do an instruction over, a template changes no guest register before its last access has hit**, or it
  proves all its hits first (`MOVEM`), or it is a call to `exec`. `(An)+` is committed after the access.
- **Big-endian** is a byte swap after a load and before a store (`rev`, `rev16`; `bswap`, or `movbe` where CPUID has
  it), left out when a value is only copied and its flags are dead.
- **No guest address is in the code.** The bus says where a page is; when the map changes (AUTOCONFIG, the overlay,
  RESET) the TLB is emptied, and the validity bytes and the jump table are cleared (section 5.4). Rejected: the proposal's classification of absolute addresses at
  translation time and its fault-patched sites, which tie code to the map; and host faults for I/O (1.8 µs each on
  macOS, `direct-mapping.md`; no signal handler on a board; no way to express the 68040's MMU). On a board that owns
  its page tables the check's quarter could later be had back from the host's MMU.

### 5.4 Changed code

- Today: CINV, CPUSH and CACR discard everything; a block's source is hashed again the first time it is used in each
  epoch of 2^14 instructions (`interp.rs:51`, `:183`).
- **Every native block has a validity byte, tested at its head.** A guest flush, and the end of an epoch, clear all
  bytes and discard nothing. A block found invalid leaves, is hashed against its source, and is revived or translated
  again. That is Emu68's and Amiberry's check on reuse, and it answers the proposal's three open items: chained blocks
  are checked (item 1), a flush costs a hash for each block used again and not a translation (item 2; measured: 626
  flushes in 5.6 s of boot and bzip2), and code that changes the block it is in is still missed, correctly (item 3).
- **A jump to another page is looked up, not patched.** The interpreter compares a block's physical page each time it enters one
  with translation on (`interp.rs:210`), and a patched jump would skip that. So blocks are patched to each other only within one
  guest page; any other jump, and every entry from the run loop, goes through the jump table, whose entries carry the
  page's mapping and S as they were checked. PFLUSH, and a change of TC, a root pointer or a transparent
  translation register, empty that table. A block in two pages is never patched to. Then a block that is running is always one
  whose page was allowed and where it was. What the lookups cost is not measured; the prototype patched across pages.
- The epoch for native blocks must be longer, or hashing eats the gain: default **2^18** instructions. Old code can
  then run that much longer than now.
- DMA into code is caught by the same hash within an epoch. Drivers should still flush.
- Later, if a program needs it: m68k-rs' store filter. Pages with translated code get no write entry in the TLB, so a
  store there leaves and the interpreter's write invalidates exactly. Not first, because Amiga programs keep data
  beside code, and every such store would leave.
- The code buffer is filled from one end; when it or the block table is full, everything goes.

### 5.5 Interrupts, STOP, timing

- **Nothing asynchronous is needed.** The level changes between runs (`board-cpu/src/paced.rs:51`) or by a device
  access, which sets a boundary request (`machine-core/src/lib.rs:1612`). A device access is never native, so the
  request is tested where native code is re-entered. Otherwise a run ends by its budget, a register counted down at
  each block's head, as `run` does between blocks now.
- **`max`**: chunks are at most 50 µs (`pace.rs:20`), so a run is entered some 20,000 times a second, and entry costs
  about 40 loads and stores. `Pace` learns a rate from the units a run reports (`pace.rs:197`); native code is ten times
  the interpreter, so the JIT reports interpreted instructions as several units each.
- **Counts are exact.** A block's instructions are taken off at its head, and each exit knows how many of them did not
  run. With an exact budget, native blocks run while a whole block still fits and the interpreter steps the rest.
- **`fixed` and record stay on the interpreter:** they move device time on after every single instruction, which leaves native code no room, and
  a raster line at a time would be another machine. **Replay has a JIT**: the player says how many instructions have nothing in the log,
  native code runs up to that number exactly, and the interpreter does the instruction with the event.
- **An op that can change SR, CACR or the MMU goes back to the run loop**, and never on to the next native block: STOP, RTE,
  MOVE, ANDI, ORI and EORI to SR, MOVEC, CINV, CPUSH, PFLUSH, and any op whose call ended in an exception. An RTE that lowers the mask lets an interrupt in that
  is already waiting, and nothing else would say so. `boundary` (`interp.rs:718`) and the test for trace bits then run as they do now.

### 5.6 Exceptions and state inside a block

- Every exception is raised by interpreter code: from a call to `exec`. Native code raises none.
- At every instruction boundary the pinned registers are the guest's and the PC is a constant of the exit. Flags that
  liveness found dead are not computed, exactly the limit `cpu-core-c2.md` records for an access error's frame.
- Trace bits send `run` to `run_hooked` (`interp.rs:368`); that stays. Privileged instructions end
  their blocks and go back to the run loop (section 5.5). RESET alone does not end its block: a block with one is never translated,
  so the interpreter runs it and the instruction after it together (`cpu-core-c2.md`), as a reboot needs. Blocks do not depend on S; the TLB's tags do, as now.

### 5.7 Floating point

- **68k:** calls to `fpu::exec`. The 80-bit results stay exact; the decision of 2026-12-23 stands. Amiberry and Emu68
  use doubles and are not exact. A loop of floating point gains only its integer part: a guess is 1.2 to 2 times.
- **PowerPC:** the host's doubles inline, with the guard `run.rs` has now (nearest, normal, no new exception), and
  `fpu.rs` for the rest. FR and FI stay lazy. On `x86_64-unknown-none`, which has no floating point, calls.

### 5.8 Memory to run code from

The core takes a region and an object that can open it for writing and close it again over a range. Both come from the
caller, like the block cache's storage. There is no allocator.

**Where it is.** Out of the guest's reach: the region is in no page that the bus lends, so no 68k instruction can read or write it.
Emu68 has its own above what the Amiga can address, which guards against one thing more: a card that the Amiga side's drivers
give an address to, as there is no IOMMU between. So a board takes the region above 4 GB where the computer has memory there, which a 32-bit card
cannot reach and the Amiga does not miss, and anywhere else where it has not. A card that takes 64-bit addresses can still reach it, as it can all
of the host.
Calls from native code to the host's go through a register, as the two may be more than 2 GB apart. In the hosted runner the operating system decides, and no card is involved.

| Host | How | Checked |
|---|---|---|
| macOS arm64 | `mmap` with `MAP_JIT`, `pthread_jit_write_protect_np` around writes, `sys_icache_invalidate` | measured: the prototype, in cargo's ad-hoc signed binary, no entitlement |
| the same, hardened runtime | needs `com.apple.security.cs.allow-jit` | not checked; we do not ship one |
| Linux | read, write and execute at once; two mappings of one memfd where a policy forbids that; on aarch64 the cache instructions, which EL0 may use | not checked |
| UEFI, x86-64 and aarch64 | pages of type `LOADER_CODE`, above 4 GB where there are some; boot services are still running (the board never leaves them). Whether they may be written and run is read from the page tables. If not, the memory attribute protocol is asked for it, and if that fails there is no JIT and a line that says so (`board-qemu-q35/src/code.rs`) | QEMU's firmware lets them run as they are, and has no such protocol. A page made no-execute by hand was refused, on both processors. On ARM at EL1 and at EL2. Asking the protocol has run nowhere |
| `board-pc` | Limine's direct map, read back from the page tables like the above | QEMU, BIOS and UEFI |
| `board-qemu-virt` | without the MMU an aarch64 CPU treats data as device memory, where a misaligned load or store faults, and 68k longs are often misaligned. So the board turns it on (`mmu.rs`), at EL1 only; started at EL2 it has no JIT and says so | QEMU, emulated and on the Mac's own processor |
| any ARM | after writing or patching: clean the data cache and invalidate the instruction cache over the range, then synchronize | the hosted call, and `vp_jit::bare` on the Mac's own processor under both ARM boards. Without it the board crashes there, and QEMU's emulated processor does not notice |

### 5.9 `unsafe`, crates, the switch, a hostile guest

- `crates/vp-jit`, `no_std`: the only place that writes and enters native code. The assemblers are safe code that
  fills a byte slice. `m68k-vp` and `ppc-vp` each gain one module behind a `jit` feature, with the lowering (safe)
  and the thunks that native code calls (unsafe: they turn a pointer back into the CPU state and the bus). Without
  the feature both crates are as they are: the only `unsafe` in `m68k-vp` is about lent pages (`mmu.rs`, `bus.rs`, and `mem.rs` for tests), and in `ppc-vp` `host.rs`.
- `exec` is private and generic over the bus. The thunk is a generic `extern "C"` function, so each bus type gets its own.
- **RAM behind a raw pointer** (built, step 1). RAM was a `&mut [u8]` inside `MachineBus`, and native code writing the same bytes through a raw
  pointer would have been undefined behaviour however well it is ordered. `machine-core`'s `ram.rs` keeps the address, and reads and writes with
  volatile accesses (`docs/smp-plan.md` section 7.1). `MachineBus::lend_page` lends 4 KB of RAM or ROM; the hosted runner lends its direct map's.
- **The switch:** `--jit auto|on|off|check` in the hosted runner, `jit =` in `M68K.CFG`, the same words. `auto` is the default, and on where
  the host has an emitter and memory to run code from; not with the backup core. In the hosted runner it also needs the direct map, without which
  each access would be a call. The `jit:` line reports blocks translated, calls and revalidations.
- **A hostile guest** chooses 68k code, so it chooses which templates run and with which constants. It cannot choose
  a host jump target: indirect jumps go through a table only the translator writes. It cannot reach outside the pages
  the bus lent: both ends of every access are compared. The code region is not in the guest's map. It can make the
  translator work (bounded by the buffer and the hot count) and it can change code (section 5.4). A block that cannot
  be translated stays interpreted; nothing panics.

## 6. Testing

1. **Fuzz against the interpreter**, in `m68k-vp`'s `fuzz.rs`: the random blocks it has, through both tiers, with and
   without random page tables; registers, live CCR, memory, count and exit compared. Ten bugs put in on purpose must
   each be caught, as for C2. m68k-rs stays the third party in the same test.
2. **Block lockstep**: two machines' worth of state, one per tier, compared after every block. The prototype's
   verify mode; it is also how a failure is found.
3. **Real-ROM tests**: all of them with the JIT in `max`, and native replays of what m68k-rs recorded.
4. **Boards**: `jit = check` runs both tiers over each block at translation on the target itself, where no other
   oracle exists (`jit/check.rs`: 16 times, on a CPU and memory of its own, with the guest's registers and then with others; a block that differs stays
   the interpreter's, and the `jit:` line counts it); QEMU smoke with serial markers for each board and architecture; fuzz on an x86-64 Linux runner
   (and under Rosetta here, for correctness only).
5. A dump of 68k, IR and native code side by side for any block, from the first PR (proposal §6).

## 7. Steps

Sizes are against past work: the MMU (`mmu.rs`, 1,057 lines), the direct map (1,120), `ppc-vp` step 1 (#86), C2 (the
whole core).

| | What | Alone it is | Exit | Size |
|---|---|---|---|---|
| 1 | **Built 2026-12-29.** Seams, no native code: RAM behind a raw pointer, pages lent by the bus, and their host addresses in the TLB, which the interpreter uses | harmless, and a little faster | every test and lockstep as before; CoreMark in the guest not below 786 by more than 2% | less than the direct map |
| 2 | `vp-jit` with aarch64; `exec` callable through a thunk, hot counts, validity bytes with the longer epoch; lowering of the 70 shapes; chaining, side exits, calls; hosted macOS; `--jit on` | opt-in | **the gate**: CoreMark in the guest at 2,400 or more, and bzip2 of 1.5 MB in 1.9 s or less (5.7 now; what m68k-rs' JIT needs); fuzz and lockstep clean with ten seeded bugs caught, among them a remapped code page and an RTE with an interrupt waiting; real-ROM tests pass with it on. Under twice: stop | `ppc-vp` steps 1 and 2 together |
| 3 | **Built 2026-12-30.** Coverage by a histogram of Kickstart and Workbench; device sites as calls; replay (not `fixed`: section 5.5); tuning | `auto` becomes the hosted default on aarch64 | all three test layers; no side exit among the ten most frequent in a Workbench session | the MMU |
| 4 | **Built 2026-12-30**, measured on servers, one of them the owner's, and not on a PC of our own. x86-64: its assembler, register choice, flags; Linux hosted | opt-in on x86-64, `auto` since the gate | **second gate**, on a real PC: 2.5 times the interpreter there, or stop and keep ARM. **Met** by the VM's 10 times, as the owner decided 2026-12-30 | step 2 or more |
| 5 | **Built 2026-12-30**, run in QEMU and in a VM on a real processor. Boards: executable memory for UEFI, `board-pc`, `board-qemu-virt`; `jit = check`; smoke tests | `jit =` in `M68K.CFG`, `auto` since the gate | Kickstart to Workbench on each under QEMU with it on, the same picture; one real PC | the UEFI board's interrupts |
| 6 | **Built 2026-12-30.** PowerPC lowering on the same back end, hosted | **on** (`auto`), was opt-in | `tests/fuzz.rs` through both tiers; the WarpOS programs' files unchanged; bzip2 for the PowerPC measured | step 2 |
| 7 | If wanted: the store filter, blocks that go on past a branch, flags dead across blocks, the host's MMU on boards | | each by its own measurement | |

**Step 1, measured** (development Mac, `max`, runs of the old and the new taken in turn): bzip2 of 1.5 MB is 3 to 5% faster (5.74 s and 5.53 with the Mac
idle; 6.16 and 5.84 with a load average of 5 to 8, for the code as merged), `mem_copy` 7 to 9%, and CoreMark is the same within its noise (802 and 809 idle).
It was smaller than planned: the thunk, the hot counts and the validity bytes would have had no
user yet, so they come with step 2, and exact budgets with step 3's `fixed`. One thing was not planned: the TLB's host addresses made the
CPU's state 6 KB larger, and a debug build of the ARM UEFI board ran out of the firmware's 128 KB of stack. So `VpCore` borrows that
state now, as it does the block cache, and it stays at one address, which native code wants anyway.
**Step 2, measured** (2026-12-29 and 30, the same Mac, `max`, `--jit off` and `on` in turn, load average 5 to 8). Both of the gate's numbers are met, 2,400 and 1.9 s:

| | Interpreter | Native | |
|---|---|---|---|
| CoreMark in the guest | 746 | 8,650 to 9,290, and 4,051 in the first run | 12 times (first run 5) |
| bzip2 of 1.5 MB, by the host's clock | 5.7 s | 0.44 s | 13 times |

The files that bzip2 wrote are the host's bzip2's, byte for byte, CoreMark's checksums are right, and the picture of a booted Workbench is the interpreter's.
CoreMark is only 100 iterations here, 11 ms, which is short for a measurement; why its first run was slower is not known. CPUBench's other numbers mean nothing at this speed: it counts instructions in 32 bits, and they overflow.
What was built differs from section 5 in this: a page that is not in the TLB is looked up by a call and the access tried again, and only what is no plain memory leaves
native code; the TLB of native code is a table of its own, one for user and one for supervisor, of 1,024 pages each; the jump table is by S too;
and the lowering is written against an aarch64 assembler, not yet against the common layer that section 5.1 wants, which is for step 4.
**Checked.** Every opcode and random blocks through native code and the interpreter, with and without page tables; the 83 real-ROM tests with the JIT on wherever a test runs in
`max`, as well as without. Of 14 bugs planted in the translator and around it, the tests found 13: a code page mapped elsewhere, an RTE with an interrupt waiting,
a write to SR that goes on natively, changed source, a register changed before its access was certain, a write by the read tag, an access over a page's end,
a MOVEM that proves too little, DBcc in 32 bits, CLR's N and Z, a shift's C and X, and MOVEA.W's sign. The other, a flush by the guest that left native code valid, has a test now.

Two things were wrong between blocks where the fuzz does not look, and one in the hosted runner. An interpreted instruction has to cost more of a run's budget, or interrupts
come late. And a 68k this fast was done with `powerpc.library`'s start-up before the PowerPC had a turn (`powerpc-library-notes.md` section 5).

**Still the interpreter's:** the FPU, decimal arithmetic, ADDX and SUBX but for longwords in registers, 64-bit division, ROXL and ROXR, bit fields that are written or whose place is in a register,
CAS, TAS, MOVES, memory-indirect addresses and everything privileged. A boot of Workbench gains little (0.30 s of the CPU, not 0.47), as it is mostly accesses to devices and code that runs once.

`--show-native ADDRESS` or `all` prints each block as it is translated, and `tools/jit-listing.py` makes a listing of that: 68k, intermediate and native code.
Section 5.5's units are one number, `SLOW` (12): that many for an instruction by the interpreter, for a call from native code and for entering it, and one for a native instruction.

**Step 3, measured** (2026-12-30, the same Mac, idle). A session of Workbench with work in it, 26 s: `List ALL` of the disk, `Sort`, `Search`, `Copy`,
`MD5Sum`, two MultiViews, Clock, and text in a shell window. It takes 1.47 s of the CPU's time with the interpreter and 0.43 to 0.44 s with native code.
A boot alone is no measure: most of it is waiting for timers.

- **Every exit was for a device** (CIA timers and custom registers), but for one loop that looks through empty address space. Now there are none
  (section 5.3). Of 150 million instructions the interpreter still does some 0.3 million for want of a template, 0.2%: ADDX.W, a double indirection, and what
  saves and restores the FPU. There are 2 million accesses to devices, most of them loops that wait for a timer.
- **Looking whether code has changed** was a third of what the guest's own code took. It reads the page itself now and not word by word through the bus, and a
  block that has no native code is not decoded again at each epoch. That is a fifth of the time.
- **Page 0 and the first page of fast RAM** had one place in the TLB: 1.2 million misses, as every program fetches ExecBase from address 4. Addresses that are
  constants have 16 places of their own, found at translation. Mixing the upper bits into the place cured it as well, and made CPUBench's
  `mem_copy` and bzip2 slower by a quarter and a tenth.
- **The hot count** is flat from 2 to 32 runs (0.43 to 0.44 s), and 64 is slower. It stays at 16.
- **`fixed` has no JIT** (section 5.5), so there are no screenshots to compare. Replays are the stronger test: m68k-rs records a boot, and native code has to
  make the same accesses at the same instructions with the same registers at each checkpoint, and leave the same RAM.
  Kickstart to Workbench, AROS and a warm reboot are clean.
- **Nine more bugs planted**, in what is new: seven found, one more by a test written for it (a constant address whose page is mapped elsewhere). The last, a change of
  the replay's memory map that the player does not pass on, changes nothing in these recordings.
  A bit field that reaches into the page after its constant address was a real one, found by reading; the fuzz did not find it, and has a test beside it now.
  The fuzz also refuses to lend pages at random now, so that every template goes through the way for devices.

**Step 4, measured** (2026-12-30). `cargo run --release -p m68k-vp --features jit --example bench` runs CoreMark and a sort, compiled by gcc for the 68040, in flat memory:

| | interpreter | native code | |
|---|---|---|---|
| AMD EPYC 9V74 (GitHub's runner, Linux): CoreMark | 638 | 5,575 | 8.7 times |
| the same: sort, millions of instructions a second | 198 | 1,680 | 8.5 times |
| AMD EPYC 7763, the same runner another time: CoreMark | 493 | 3,883 | 7.9 times |
| the development Mac, aarch64: CoreMark | 865 | 9,705 | 11.2 times |
| GitHub's aarch64 runner, Linux: CoreMark | 826 | 7,909 | 9.6 times |

- **The gate asks for 2.5 times on a real PC.** This is a real processor, but a large and shared one, and flat memory has no devices. So this did not decide it; the VM below did. A program that is all 68k floating point is slower than with the interpreter, by 18 to 22% on x86-64 and 3 to 8% on aarch64: each such
  instruction is a call.
- **The port** is an assembler (`vp-jit/src/x64.rs`) and `on_x64.rs`, which finds pages, does arithmetic with flags and goes from block to block. What an op means stayed in
  `lower.rs`, for both hosts. aarch64's code did not change: 10,274 blocks of a session, before and after, but for the numbers of blocks and ops.
- **Registers:** nine are the guest's, D0, D1, A0 to A3 and A5 to A7, by a count over the blocks of a Workbench session, where they are 82% of the uses. The rest, the flags, X,
  the budget and half of the temporaries are in memory, at one register's short distances.
- **Flags:** LAHF and SETO after an op, ADD and SAHF to put them back. x86's carry after a subtraction is the 68k's, so nothing is turned over. More of its instructions change
  flags than aarch64's do, so the assembler notes when one has, and a branch then takes the flags from memory. A processor without LAHF, as the first few with 64 bits were, gets no JIT.
- **Not done:** `movbe` and BMI (question 6), which nothing here needs yet.
- **Checked.** The assembler against LLVM's bytes (121 forms). Every opcode and random blocks against the interpreter, 890,000 cases, on x86-64 Linux and under Rosetta. Under
  Rosetta also Kickstart to Workbench, and the replays of Kickstart, AROS and a warm reboot that m68k-rs recorded. Eleven bugs planted in the new parts were all found, two of them by a crash and a hang.

**A real x86-64 processor, though in a VM** (2026-12-30): the USB image in a VM on the owner's Proxmox server (KVM, CPU type `host`; which processor it is was not looked up), as a SATA disk that the Amiga's own driver runs.
`scripts/test-proxmox.sh` does it. CoreMark inside the guest, which chooses its number of iterations itself, from 10 to 10,000:

| | `jit = off` | `on` | `check` |
|---|---|---|---|
| UEFI board | 186, 194 (100 each) | **2,082, 1,829 (10,000 each)**, 2,441 (10), 2,464 | 2,496 (100), 725 (10), 1,435 (10) |
| `board-pc`, from a BIOS | 155 (100) | 1,738 (100), 1,699, 1,762 | 1,653 (1,000), 1,914 (10) |
| `board-pc`, from UEFI | 205 | 1,931 (10) | |

- **About 10 times the interpreter**, by the two runs that are long enough to be good, 5 seconds each. The others with native code last 4 to 600 ms and are rough. The gate of step 4 asks for 2.5 on a real PC. This is a real processor
  without a real PC's firmware and cards. The owner took it for the gate (2026-12-30), and `auto` is on since.
- **`check` found none of 11,900 blocks wrong** in 190,000 tries, and Workbench's picture is the same, every pixel, in all the ways to start.
- With `check` CoreMark can come out low: its blocks are tried while it runs, and 10 iterations are some milliseconds.

**Step 5, measured** (2026-12-30, QEMU). Kickstart 3.2 to Workbench, a native screen and back, with `jit = off`, `on` and `check`:

| | blocks | native | pictures |
|---|---|---|---|
| UEFI board, x86-64 | 12,294 | 96.7% of the instructions | the same, every pixel |
| UEFI board, aarch64 (`check` only) | 12,228 | 96.3% | the same |
| `board-pc`, from a BIOS | 15,349 | 96.6% | the same |

- **None of the blocks was wrong** in any of these, nor in AROS on all three boards. `board-qemu-virt` runs only AROS: 2,372 blocks, 68%.
- **CoreMark in the guest** on the UEFI board, aarch64 on the Mac's own processor: 704 with the interpreter and 7,534 with native code, 10.7 times. One run each. On x86-64 QEMU emulates
  the processor here, so there is no speed to give.
- **The instructions between two looks at the clock** are half a raster line's with native code: the board's hook runs once for that many and not after each. So a bounded boot does not name a guest that hangs at one instruction as a wedge
  with native code: it ends at its limit of instructions, with the PC.
- **Firmware's stack is 128 KB** on ARM (the board has one of its own since 2027-01-02, `stack.rs`), and a debug build of the JIT overflowed it: single functions took 20 to 66 KB. `m68k-vp` and `board-cpu` are optimised in debug builds now, and tables are
  filled in place. In a release build the largest of the JIT's was 8 KB.
- **Bugs planted:** NEG that does not negate and a wrong branch condition, each reported by `check` (NEG's on both architectures; the wrong branch still broke the boot, as `check` does not see all of
  what a block can do); calls by the host's convention and not System V's, a crash; no cache maintenance, a crash on a real ARM processor.
- **Not done:** a real PC. `auto` is on without it since 2026-12-30. With no `jit` line in any of them, 16 runs of the scripts for QEMU's
  PCs passed that day: disks on SATA, NVMe and USB, network, sound, PS/2, the clock, a CD, the image on a stick from UEFI and BIOS. So did the 83 real-ROM tests as an x86-64 program (Rosetta).

**Step 6, measured** (2026-12-30, the development Mac). `ppc-vp.md` has how it works and the speed in flat memory: 4.8 to 8.4 times the interpreter. WarpOS programs in the hosted runner at
`max`, in seconds by the host's clock, `--ppc-jit off` and `on` in turn, twice:

| | interpreter | native code |
|---|---|---|
| bzip2 0.9.5d (vbcc), 1.5 MB of text | 2.84, 2.92 | 0.77, 0.97 |
| bzip2 1.0.0 (gcc), the same text | 1.56, 1.60 | 0.46, 0.46 |
| `cjpeg`, 320x240, floating point | 0.11, 0.11 | 0.03, 0.03 |
| vbcc compiles a small program | 0.15, 0.15 | 0.05, 0.05 |

- **The volume that the programs write to is the same**, byte for byte, in all four runs. In `fixed` the 16 WarpOS programs of `real_rom.rs` write the same files, and the two processors run the same 599,100,571
  instructions of the PowerPC's with it as without, 96% of them native. The pictures of PPCjpeg and AThrust are the same too.
- **What is shared** with the 68k is `vp-jit`: both assemblers, which got floating point for this, and the memory for code. The lowering is of its own, as section 5.2 says. So are the tables of blocks and links, some 200 lines
  that are much like `m68k-vp`'s and could move to `vp-jit`.
- **On by default** (`--ppc-jit auto`) where the direct map is, which is any release build, at `max` and `fixed` alike. The 16 programs of `real_rom.rs` in `fixed`, boot and all, 599,100,571 PowerPC instructions each time,
  in seconds of the host's processor, twice:

  | | interpreter | native code |
  |---|---|---|
  | with the direct map | 3.10, 3.11 | 1.90 to 1.96 |
  | without it | 3.78, 3.95 | 4.87, 4.89 |

  So without the map native code is slower, and `auto` leaves it off. `on` has it anyway.
- **Boards:** since 2027-01-02, with `ppc = yes` (`smp-plan.md` section 7.5). **Not done:** measured on a PC.

How a lent page is taken back: each memory map has a number (`map_generation`) that no other has or had, on any machine. The core compares it whenever it comes
back from the bus, and at the start of a run, and forgets its pages when it is another. Tests cover a map that changes between two
instructions, a second bus, and ROM; they fail without the comparison, and Miri finds nothing in them.

## 8. Risks

- **x86-64 gains less.** Few registers; unpinned ran 1.2 to 8.8 times slower here. Measured at step 4, with a stop.
- **The machine is not flat memory.** The prototype's 8.5 times has no bus, no faults and no checks behind it. The
  gate at step 2 is in the guest for that reason.
- **Short programs.** An Amiga user runs many. Translating must cost less than it saves: the hot count, and the report line above.
- **Jumps between pages.** Library calls are nearly all such jumps, and CoreMark has few. The gate's bzip2 and step 3's Workbench session measure it.
- **Side exits in real software**: programs that poll a device in a loop, or write beside their code once the store
  filter exists. Counted in the report line from step 2.
- **A bug that only the JIT has, in software nobody tried.** Both tiers come from one IR, so a decoder bug is
  invisible to the fuzz; m68k-rs stays in it for that.
- **Firmware that will not run code from allocated memory.** Checked at the start (section 5.8); no such firmware was at hand. The interpreter remains.
- **`Pace`'s rate** when speed varies tenfold between native and interpreted code: device time could run late within
  a chunk. Units per tier are the planned answer; not tried.
- **Port cost.** Two ports of Emu68 rewrote the translator. Ours rewrote a macro assembler and one file of 400 lines (step 4).

## 9. The earlier sketch, checked

- §4.2 describes an IR of small ops over temporaries. What was built is one op per instruction with `Ea` operands
  (`ir.rs:3`). So "a table from IR op to a fixed sequence" (§4.5) is not what an emitter is here; section 5.1's macro
  assembler replaces it. The liveness pass and its measured worth hold.
- §4.5's table: aarch64 holds as written. "About 12" pinned on x86-64 is too many. Flags in the host's, X apart: holds.
  Interrupt checks at block ends: holds, and no other kind is needed.
- §4.6: the direct map exists and serves the hosted interpreter. Fault-patched I/O sites and translation-time
  classification are dropped (section 5.3). The MMU, which the draft left out, is why.
- §4.7: bump allocation and whole flush hold. The three open items are answered in section 5.4.
- §4.8, §4.9: hold. §5.1 layer 3, the interpreter as the oracle on the target: holds, and is cheap.
- §8: C3 is steps 1 to 3 here; C4 (RK3588) and C7 (RISC-V) are not planned; C5 is steps 4 and 5.

## 10. Questions for the owner

| | Question | Default |
|---|---|---|
| 1 | The gate at step 2 | three times CoreMark in the guest to go on, under twice to stop, between them your call |
| 2 | Unflushed code changes may go unseen for 2^18 instructions instead of 2^14 | yes |
| 3 | A faster, inexact 68k FPU as an option | no |
| 4 | Raw pointers to guest RAM in `machine-core` | yes, in one small module |
| 5 | Which x86-64 PC measures step 4 | Linux hosted on whichever is at hand; the LattePanda (m3-7Y30) is the weakest and so the honest one |
| 6 | x86-64 instructions beyond the baseline (`movbe`, BMI) | used when CPUID has them, never required |
| 7 | `auto` as the default once gates pass | yes: hosted on aarch64 after step 3, x86-64 and the boards after step 5 (done) |
| 8 | The PowerPC after the 68k is on both hosts, hosted only | yes; it could also wait for step 4 of `powerpc-library-notes.md` |
| 9 | An ARM board | waits; aarch64 UEFI under QEMU keeps the path alive |

## 11. Not checked

Speed on an x86-64 PC of our own. The boards on a real computer, and any firmware but QEMU's. A signed macOS build. The prototype with translation on, with
devices, or with changed code. Anything of a
PowerPC JIT. Amiberry and Emu68 were read in the parts named, not whole (whether Amiberry's JIT runs with
its MMU emulation was not looked up; Emu68 ignores PTEST and PFLUSH, `M68k_LINEF.c` in the fork); m68k-rs' trace JIT was skimmed.
