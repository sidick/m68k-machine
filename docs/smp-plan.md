# Two processors at once: plan

**Status:** steps 1 to 7 are built, 2027-01-02 (sections 7.1 to 7.7): `machine-hosted` has both processors at once by default, at `max` on a host with two processors (`--ppc-thread`). At `fixed` they take turns. The PC's boards have a PowerPC if asked for (`ppc = yes`). On an x86-64 computer it has a processor of its own, if there is a second core; on ARM the two take turns. Steps 8 and 9 are not built. A prototype ran the real cores on two threads over one RAM to
get the numbers in section 3; it is not in the repository, and step 2 brings a test like it. What sections 2 and 5 say of "now" is from before step 1.
**Relates to:** `powerpc-library-notes.md` (section 4 is the problem, section 6 items 4 and 5 are this), `ppc-vp.md`,
`jit-plan.md`, `deterministic-mode.md`, ADR 0006.

Marked throughout: **measured** (here, today, Apple M3 Pro, release builds with the repository's profile; the Mac was
busy with others' work, load average 4 to 18, so every number has its spread), **read** (code or a document, with its
place), **reasoned**.

## 1. Recommendation

1. **Scope: one PowerPC on a host processor of its own, beside the 68k.** Nothing else gets a core (section 6).
   AmigaOS does not become a multiprocessor system.
2. **RAM is memory that Rust does not own, reached without references.** Interpreters read and write it with one
   volatile access of `[u8; N]`, native code as it does now, devices by copying in and out. No `&[u8]` or `&mut [u8]`
   to guest RAM exists while two processors run. That is not "sound" by the letter, and cannot be: section 5.1 has the
   argument that is left.
3. **Atomic instructions are the host's atomic operations**: `TAS` a `fetch_or` of a byte, `CAS` and `stwcx.` a
   compare-and-exchange. What the host cannot do in one operation (`CAS2`, a `CAS` that is not aligned) is done while
   the other processor stands still.
4. **Order of memory accesses: what Emu68 gives on a PiStorm, no more.** Plain accesses get nothing. The 68k's `NOP`,
   the PowerPC's `sync`, `lwsync` and `eieio`, every atomic instruction and every doorbell are full barriers. On
   x86-64 that is the 68040's own order, free. On aarch64 it is weaker than a 68040, as on the PiStorm (section 5.2).
5. **`MachineBus` stays the 68k's thread's alone.** The PowerPC reaches RAM, its ROM, the shared area and graphics
   memory itself, and asks the 68k's thread for everything else.
6. **Turns stay**, unchanged and repeatable: always with `--cpu-speed fixed`, and wherever there is one processor.
7. **Stop early if it does not pay.** Step 1 must leave 68k-only speed where it is. Step 3 must run two equally
   busy processors in at most 0.7 of the time that turns take, or the work ends with the harmless seams merged.

**Expected gain.** Reasoned, from `TURN` (20 µs, `machine-hosted/src/ppc.rs:29`) and the longest chunk (50 µs,
`machine-core/src/pace.rs:20`): with both busy the PowerPC has 2/7 of a host processor now and the 68k 5/7. In
parallel each has one, so up to 3.5 times for the PowerPC and 1.4 for the 68k. **For everything else: nothing.**

## 2. What limits it

- **A plain `RunPPC` gains nothing, and may lose.** The caller waits, so only one processor has work. Turns already
  give the PowerPC its turn at once when the 68k rings, and all of the time in which the 68k sleeps
  (`machine-hosted/src/ppc.rs:4-7`). Measured: a thread that the operating system has parked runs 6.6 µs after it is
  rung (median of 2,000; 7.9 at the 99th of 100; 23.5 the worst of three sets). One that spins runs after 0.1 µs. A
  `RunPPC` and back is 36 µs now (`powerpc-library-notes.md` section 5), so two parked wake-ups would add a third.
  Waiters must spin a little before they sleep.
- **The gain is for work on both sides at once**: a PowerPC task that computes while the 68k draws, reads a disk or
  runs other programs, asynchronous calls, and several programs. How much of real WarpOS software is that was not
  measured. The programs of `scripts/warpos-programs.sh` are nearly all the first kind.
- **The library was written for one machine**, a PiStorm with Emu68, where both processors are translated at about
  the same speed and wake in well under a microsecond. Its start-up already has a race that only our timing hits
  (`powerpc-library-notes.md` section 5, "The start is one turn"). Threads of an operating system wake late and
  unevenly. That, and not the RAM, is where this plan expects its rare bugs.
- **Firmware.** After its "ready to boot" event UEFI need not start a processor that runs beside the caller, and
  EDK2's ARM driver refuses (section 5.7). So the boards may have to start processors themselves.
- **aarch64 hosts are weaker than a 68040.** Measured below: 68k and PowerPC code that gives a lock back with a plain
  store loses updates there. On x86-64, which PCs are, it does not.

## 3. The prototype

`smp-proto`, about 900 lines, with copies of `m68k-vp`, `ppc-vp` and `vp-jit` that have four switches added: `TAS` as
an atomic operation, `stwcx.` as a compare-and-exchange, barriers or `ldar`/`stlr` in the 68k's native code, and
volatile accesses in the 68k's interpreter. One RAM, allocated once, never behind a reference; each processor on a
thread of its own with its own block cache and its own memory for native code. Sources and outputs are kept in the
development checkout, in `nondistribution/smp-proto`.

**x86-64 is by Rosetta** (`x86_64-apple-darwin`): the same ARM chip with its total-store-order mode on. It shows that
the x86 build and both x86 JITs are right with two threads, and what total store order does to the tests. It does
not show an Intel or AMD processor: not their speed, not what `LOCK` or `MFENCE` cost, not a split lock, and not how
often a rare order of events comes up there. CI's x86-64 runners can (section 5.8).

### 3.1 Litmus tests by the host's own code

Two threads, volatile accesses to the shared RAM, 2,000,000 rounds a run. The number is how often the result came
that no order of the accesses allows. Each cell is one run.

| | aarch64 | x86-64 (Rosetta) |
|---|---|---|
| Store buffering: each writes a word and reads the other's; both read 0 | 101,427; 661,424; 558,964; 518,556; 580,091 | 24,691; 1,297; 25,848; 20,837 |
| The same with a full barrier between write and read | 0 in all five | 0 in all four |
| Message passing: data, then flag; the reader has the flag and not the data | 66,709; 102,244; 99,233; 104,317; 115,548 | 0 in all five |
| The same with a barrier on either side | 0 in all five | 0 in all five |

- **Store buffering fails on both**, so the full barriers of recommendation 4 have to be real on x86-64 too.
  `powerpc-library-notes.md` section 4 says ARM only.
- **Message passing fails on aarch64 only**, one round in twenty. So a doorbell must be a barrier there, on both
  sides, and data that is polled without one can be seen half done.
- The first version of the test showed no store buffering under Rosetta at all; the delay between the two threads was
  wrong for a translated program. A litmus test that shows nothing proves nothing: each one here is kept only with a
  variant that fails.

Torn words, 40 million reads while the other thread writes all zeros and all ones in turn:

| A longword written | aarch64 | x86-64 (Rosetta) |
|---|---|---|
| aligned, in one store | 0 | 0 |
| aligned, a byte at a time | 28 to 29 million | 30 million |
| over a cache line's end, one store | 12 to 18 million | 19 million |
| over a page's end, one store | 28 to 30 million | 276; 2,757 |

So an aligned access must be one access of the host, never a loop over bytes. `VpMemory` writes by bytes
(`m68k-vp/src/mem.rs:96-113`, flat memory for tests and benchmarks), and `MachineBus` copies slices, which the compiler may do either way. A longword over
a line's end tears; on a 68040 it is two bus cycles and tears as well.

### 3.2 Guest code on both real cores

A lock and a counter. The 68k takes the lock with `TAS`, adds one to a longword, and gives the lock back with
`CLR.B`. The PowerPC does the same with `lwarx`/`stwcx.` on the word whose first byte the `TAS` sets, and `stb`.
2,000,000 times each; the number is increments lost of 4,000,000. Three runs a cell, some cells twice.

| | aarch64 | x86-64 (Rosetta) |
|---|---|---|
| Interpreters, the cores as they are | stuck, all six | stuck, all six |
| Interpreters, `TAS` and `stwcx.` atomic | 31, 24, 15, 33, 18, 20 | 0, all six |
| The same, and a full barrier after each store | 0, 0, 0 | |
| Native code, the cores as they are | stuck three times; 989,188; 1,011,528; 1,012,407 | stuck, all six |
| Native code, `TAS` and `stwcx.` atomic | 5,210; 5,120; 5,088; 72,367; 54,963; 30,699 | 0, all six |
| The same, and `dmb ish` after each store | 0, 0, 0 | |

- **"Stuck"**: `TAS` is a read and then a write now (`m68k-vp/src/interp.rs:1661-1675`). It reads the lock as taken,
  the PowerPC gives it back, and the write sets it again for nobody. Both wait for good, within some hundred rounds.
  `stwcx.` stores whenever the address is the reserved one (`ppc-vp/src/exec.rs:602-607`).
- **With atomic operations x86-64 loses nothing. aarch64 still does**: the store to the counter and the store that
  gives the lock back become visible in either order. A barrier after each store cures it. That is the 68040's
  order missing, in a test that is as unkind as it can be: the two stores are next to each other.
- **Both JITs run at once without a word from macOS**: each thread switches its own right to write code
  (`pthread_jit_write_protect_np`, `vp-jit/src/hosted.rs:14`) while the other runs its own.

### 3.3 What the rules cost the 68k

`bench.bin` of `m68k-vp` (CoreMark and a sort, gcc for the 68040), millions of instructions a second, five runs:
lowest, median, highest. "Beside": the PowerPC's CoreMark runs as native code on another thread in the same RAM.

| aarch64 | alone | PowerPC beside it |
|---|---|---|
| CoreMark, interpreter | 259, 261, 264 | 252, 254, 255 |
| CoreMark, native code | 2,993, 3,021, 3,028 | 2,954, 2,964, 2,971 |
| Sort, interpreter | 271, 271, 273 | 264, 268, 268 |
| Sort, native code | 2,625, 2,640, 2,648 | 2,566, 2,570, 2,599 |
| The PowerPC's CoreMark, native code | 4,361, 4,371, 4,375 | 4,271 to 4,299 |

Two processors in one RAM cost each other 1 to 3%. Under Rosetta the same: CoreMark 1,127 alone and 1,112 beside,
interpreted 129 and 125 (three runs).

**Volatile accesses in the interpreter cost nothing that can be seen.** Two builds taken in turn, six times, three
runs each, medians: CoreMark 257 to 262 plain and 258 to 260 volatile (one set of 245 while the Mac was busy); sort
268 to 274 and 266 to 274. Native code has no Rust in its accesses, so the question does not arise there.

**A stronger order on aarch64**, in the 68k's native code, median alone against 3,021 and 2,640:

| After or for each access | CoreMark | Sort |
|---|---|---|
| `dmb ish` after a store | 2,887 (-4%) | 2,667 |
| `dmb ishld` after a load, `dmb ishst` after a store | 3,002 | 2,662 |
| `ldar` and `stlr`, the plain access where sixteen bytes end | 2,640 (-13%) | 2,082 (-21%) |

That looks cheap for barriers, and is not. A loop that copies longwords, nanoseconds each, five runs:

| | 2 KB, in the nearest cache | 128 KB |
|---|---|---|
| `ldr`, `str` | 0.28 to 0.29 | 0.27 |
| the same and `dmb ish` or `dmb ishst` | 0.54 | 42 to 51 |
| `dmb ishld` and `dmb ishst` | 0.94 | 41 to 51 |
| `ldr`, `stlr` | 0.28 to 0.29 | 0.27 to 0.28 |
| `ldar`, `stlr` | 0.32 | 0.33 |

A barrier waits until the store has reached the cache, which is nothing for CoreMark's few hot lines and **170 times**
for a copy. `ldar` and `stlr` cost a fifth at most on this chip, but take no index register, and **fault when the
access lies over the end of sixteen bytes** (measured: the process ends with a bus error; at 2 past a multiple of 16 it
does not). 68k longwords lie so one time in eight when they are not aligned to 4. The three instructions that look
for it, and the address worked out apart, are the 13 to 21% above; better code could halve it. Not measured: any of
this on another ARM chip, and barriers or `LOCK` on a real x86.

## 4. Options considered

- **RAM as `&[AtomicU8]`** (or `AtomicU32` where aligned). Sound by the letter. An access that is not aligned becomes
  four byte accesses, which the compiler may not join, and tears where one store would not (3.1). An alignment test
  before every access is the extra comparison that cost 26% once. Rejected for the hot paths; it is what the atomic
  instructions use.
- **Every access in `asm!`.** As defined as native code is. No constant folding, no choice of registers by the
  compiler, and a third assembler to keep. Kept in reserve if a compiler ever miscompiles the volatile way.
- **One lock around `MachineBus` for both processors.** The 68k would take it for every device access, some two
  million times in a session of Workbench (`jit-plan.md` step 3). Rejected for a request to the 68k's thread, which
  costs the 68k nothing until the PowerPC asks.
- **The 68040's order on aarch64 by default.** Barriers ruin copies; `ldar`/`stlr` cost the 68k 13 to 21% whenever a
  PowerPC is there, and need a second path for one access in eight. Emu68 does neither. Kept as a later switch
  (step 9), if a program is found that needs it.
- **The chip's own total-store-order mode** on Apple hardware, which Rosetta uses. Whether a program of ours may turn
  it on was not looked up; no other ARM chip we would run on has one.
- **`lwarx` and `stwcx.` on the host's exclusive pair**, as Emu68 does (`ldxr` and `stlxr`, read:
  `src/PPC_LoadStore.cpp:548`, `:1256` of the fork named in section 9). Our interpreter runs hundreds of host
  instructions between the two, and ARM lets any of them end the reservation. Rejected for a compare-and-exchange by
  value, which is what QEMU does ([its notes](https://www.qemu.org/docs/master/devel/multi-thread-tcg.html), which
  also name the weakness: a word changed and changed back is not noticed).
- **The PowerPC as a thread that is only ever run while the 68k waits.** That is turns with more to go wrong.
- **ThreadSanitizer as the test.** It would report every guest access, as it should. Section 5.8 has what is used.

## 5. Design

### 5.1 Shared RAM

**What touches RAM now** (read):

| Who | How | Where |
|---|---|---|
| The 68k's interpreter | raw pointer into a lent page, `read_unaligned` | `m68k-vp/src/mmu.rs:905-950` |
| The 68k's native code | host loads and stores through its TLB | `m68k-vp/src/jit/on_a64.rs:120-133`, `on_x64.rs` |
| The PowerPC's interpreter | **every access is a call to the 68k's `Bus`** | `machine-hosted/src/ppc.rs:85-121`; only native code borrows pages, `ppc-vp/src/lib.rs:89-94` |
| The PowerPC's native code | as the 68k's | `ppc-vp/src/jit/on_a64.rs:331`, `:346` |
| `MachineBus`, the slow way and the fast | `Ram` makes a `&[u8]` or `&mut [u8]` for each access | `machine-core/src/ram.rs:50-64`, `lib.rs:1992-2030` |
| Devices that move data: `hostblk`, `pktport`, `pci` and the virtio models | `GuestMemory::ram_slice` and `ram_slice_mut`: 35 uses | `machine-core/src/lib.rs:365-398` |
| The blitter and the planar renderer | a slice of all of chip RAM, for a blit or a picture | `lib.rs:2461`, `:1935` |
| The hosted runner: `pktvol`, replay, screenshot, inspect | the same two functions, 23 uses | `machine-hosted/src/` |
| `rtgboard`'s memory | a slice of its own, and a bit for each block that changed | `machine-core/src/rtgboard.rs:574-585` |
| The PowerPC's shared area | a `&mut [u8]` inside `MachineBus` | `machine-core/src/ppc.rs:39` |
| PCI cards on a board | the card writes by itself, as on any computer | said at `board-cpu/src/vp.rs:47-50` |

Three places say outright that there is one thread: `ram.rs:15-16`, `directmap.rs` ("Single-threaded", condition 1),
`machine-hosted/src/ppc.rs:4-7`; and `HostPage::new` promises that "nothing else in the program writes"
(`m68k-vp/src/bus.rs:21-26`).

**What replaces it.**

- **`Ram` keeps the address and gives no reference.** It gets `read::<N>`, `write::<N>`, `copy_out`, `copy_in`,
  `fill`, and the atomic operations of 5.3. `Deref` goes. `GuestMemory` becomes `read_ram(addr, &mut [u8])` and
  `write_ram(addr, &[u8])`: the 58 uses are nearly all a copy already. This is the invasive part, and it is
  mechanical.
- **The blitter and the renderer keep their slice**, under the rule that nothing else writes chip RAM meanwhile. That
  holds with one processor. With a PowerPC it is untrue on paper; they read pixels and index with masks, so what can
  go wrong is a wrong pixel. They are capped devices (question 4).
- **The interpreters' accesses become volatile** (six lines in `mmu.rs`; the PowerPC gets a view of its own, 5.5).
  Native code does not change.
- **The shared area is lent in pages to the PowerPC only.** For the 68k it stays what it is, a call to the bus (`Io` in
  `directmap.rs:484`), because the rule for the start (5.5) and the end of a `waitrsv` need to see its writes. That call splits a longword into four
  bytes now, to write (`lib.rs:2742-2785`) and to read (`read_long`, `:2511-2532`), and either side would see a part of it. So the bus gets paths for
  bytes, words and longwords there that make one volatile access each, and the area counts as RAM for `TAS` and `CAS`. A test of its own goes through
  `MachineBus` while another thread uses the lent page, with a variant by bytes that must fail. `PpcSide`'s flags become atomics in a small
  `no_std` structure that both sides hold (called the link below).
- **Real DMA is what it was**: a card writes where a driver told it to, and the driver waits for the card. The
  PowerPC is one more such writer.

**The argument that is left.** Rust has no way to say "another agent changes this memory"; a read that races a write
is undefined whatever the instruction. [`read_volatile`'s documentation](https://doc.rust-lang.org/std/ptr/fn.read_volatile.html)
says so, and says what volatile is for: memory outside every Rust allocation, whose accesses the compiler must neither
drop nor repeat. Guest RAM is that: mapped from the operating system in the hosted runner (`directmap.rs`), pages from
firmware or the loader on the boards. So: no reference, no Rust allocation, every access of Rust's volatile or atomic,
the rest native code. What the hardware then does with two writers is defined (3.1). What could still go wrong is a
compiler that treats a volatile read of RAM as it may treat a plain one, or that splits `[u8; 4]` into bytes, which no
document forbids. rustc 1.100.1 makes one host access of it, for 2, 4 and 8 bytes, with and without optimising, on aarch64 and
x86-64 with macOS and on x86-64 UEFI (read in its assembly; the other targets were not looked at). The test for torn words (3.1)
belongs in step 2, as the alarm for a compiler that changes this. And a `TAS` of a byte meets a `stwcx.` of the word
around it: atomics of two sizes on one place, which Rust does not define either and the hardware does. Rust's own virtual machine
monitors share guest RAM with their processors' threads in this way (recalled, not looked up). Miri will call it a
race, rightly by its rules, so Miri runs the tests with one thread only.

**At no cost to the 68k**: measured for the interpreter and native code in flat memory (3.3). Not measured: the
machine's bus, `mem_copy` in the guest, a boot. Step 1 has that as its gate.

### 5.2 Order of accesses

| | Gives |
|---|---|
| 68040 | One processor with a write buffer: a store may be overtaken by later loads, nothing else. As x86 |
| PowerPC | Weak: any two accesses to different places may change order. `sync` orders all; `lwsync` all but a store before a load; `eieio` stores among themselves |
| x86-64 host | As the 68040. Only a store before a load of another place can be overtaken (3.1) |
| aarch64 host | Weak, as the PowerPC (3.1) |

**What software relies on.** 68k programs were written for one processor and rely on nothing between two. What
shares memory with a PowerPC is `powerpc.library` itself and programs that use it. The library runs on Emu68 and
nowhere else, and Emu68 translates plain 68k accesses to plain ARM ones (read, the fork of section 9): `NOP` is
`dsb sy` (`src/M68k_LINE4.c:1655`), `CAS` ends in `dmb ish` (`M68k_LINE0.c:2696`, `:2826`), `TAS` is an exclusive
pair (`M68k_LINE4.c:1097-1099`), `sync` and `eieio` are `dmb sy` and `lwsync` is `dmb ish`
(`PPC_SystemInstructions.cpp:678`, `:767-770`), and a doorbell is a byte stored and `sev` (`M68k_LINE4.c:2239-2242`).
So the library carries its own fences, and `powerpc-library-notes.md` section 3 lists them.

**The rule.** The same, for both cores, interpreted and native, only when a PowerPC is attached (a constant when a
block is translated, a flag where `NOP` is interpreted):

| | x86-64 | aarch64 |
|---|---|---|
| Plain loads and stores | nothing | nothing |
| 68k `NOP`; PowerPC `sync` | `mfence` or a locked instruction | `dmb ish` |
| PowerPC `lwsync`, `eieio` | as `sync`. A PowerPC does not promise a store before a later load here, but Emu68 gives it, and the library has run on nothing else | `dmb ish` |
| `TAS`, `CAS`, `stwcx.` | the `LOCK` prefix is a barrier | sequentially consistent atomics, and `dmb ish` |
| A doorbell, either way, both sides | a locked instruction | `dmb ish` before the flag and after it is seen |

Today all of them do nothing (`m68k-vp/src/interp.rs:1497`, `ppc-vp/src/exec.rs:621`, `ppc-vp/src/jit/lower.rs:975`),
which is right for one thread.

**So the answer for 68k code on aarch64** is: barriers only at `NOP`, atomic instructions and doorbells. That is
enough for the library, by its author's own test bed, and not enough for a program that shares a lock or a queue with
its PowerPC half through plain stores (3.2). On a real card such a program also had two processors' caches between
its halves (recalled from WarpOS' documentation, not looked up). Whether any exists is not known. It would misbehave
on a PiStorm in the same way, and it would do so silently, which is why question 2 is the owner's.

### 5.3 Atomic instructions

| | Now | Then |
|---|---|---|
| `TAS` | read, write (`interp.rs:1661`) | `fetch_or(0x80)` on the byte. A byte is always aligned |
| `CAS`, aligned | read, compare, write (`interp.rs:1829-1846`) | compare-and-exchange of the host on 1, 2 or 4 bytes. Equal is equal in either byte order, so both values are turned over first |
| `CAS`, not aligned; `CAS2` | as above | **the other processor stops** (5.5), then as now. On x86-64 a `LOCK CMPXCHG` within a cache line could do the first; not planned |
| `lwarx` | the address and the word are kept (`exec.rs:595-598`) | the same, the word read in one access |
| `stwcx.` | stores if the address is the reserved one (`exec.rs:602-607`); `System::run` compares the word when a run begins (`system.rs:268`) | with its own thread, compare-and-exchange of the word that `lwarx` read against the new one; in turns as now |
| Other read-modify-writes (`ADDQ` to memory, `BSET`) | read, write | the same. A 68040 does not lock them either |

- **In native code** none of them is translated: both JITs give them to the interpreter (`jit-plan.md`, "Still the
  interpreter's"; no `lwarx` in `ppc-vp/src/jit/`). So there is one place for each.
- **They go through the bus**, as a call with the physical address, after the MMU has allowed the write:
  `VpBus::tas`, `VpBus::cas`, `ppc_vp::Bus::store_conditional`. The machine does them on its RAM; a device's address
  gets the old read and write. The prototype has the first and the third.
- **Not aligned** is always an exception for `lwarx` and `stwcx.` (`exec.rs:592`), so they need no second way.
- **A plain store by the 68k** to a reserved word makes `stwcx.` fail if it changed the word, and not if it wrote
  what was there. A real processor fails in both cases; nothing can be built on the difference.
- **The PowerPC's own plain store** to the word it has reserved makes its `stwcx.` fail then, and a loop around that would never
  end. On a real processor, and here in turns, it succeeds. QEMU's comparison has the same fault. No sense in such code is known, and looking for it would
  cost every store, so it stays, as a known difference with a test that says so. Turns keep today's rule, so `ppc-vp`'s fuzz against `volamos-ppc`
  and `fixed` see no change.
- **A word changed and changed back** between `lwarx` and `stwcx.` is not noticed. A real processor notices. It
  matters to lock-free lists, and not to locks and counters. Whether the library's kernel has such a list that the
  68k also writes was not read. QEMU has lived with it for years.
- **`waitrsv`** waits for the reserved word to change. The prototype did not try it. Plan: the PowerPC spins on the
  word for some microseconds, then sleeps with a short limit and looks again; a 68k write to the shared area, which
  is where the library's boot wait is, rings it as now (`machine-core/src/ppc.rs:92-101`).

### 5.4 Code that one writes and the other runs

- **Each processor's decoded blocks, native code and tables belong to its thread.** The other never touches them; it
  can only ask, through a counter in the link that the owner looks at when a run begins. Nothing in either JIT
  becomes shared, and no code is ever written by one thread and run by another.
- **The 68k loads PowerPC code** (`LoadSeg` of a WarpOS program) and calls it. The PowerPC sees new code after
  `icbi`, or when a block's source is compared again, each 2^14 instructions interpreted and 2^18 native
  (`ppc-vp.md`, `ppc-vp/src/cache.rs:186`). That is as today and worked for every program tried. What the library's
  cache functions (`SetCache`, `SetCache68K`) do on Emu68 was not read; they run on the processor whose cache they
  mean, so they need nothing new.
- **A block decoded while the other still writes it** is a wrong block with the hash of what was read. It is found at
  the next comparison, as a block is today whose program did not flush. A doorbell is a barrier, so code loaded before
  a call is whole when the call arrives.
- **Writing code on macOS** is a right of each thread, not of the process: measured, both JITs at once (3.2). On Linux
  the memory is writable and runnable at once. ARM's cache maintenance is for all processors by the architecture
  (reasoned; the boards' `vp_jit::bare` does it).
- **A memory map that changes** (AUTOCONFIG, the overlay, a reset) takes back every lent page. The PowerPC holds
  pages too, so the 68k's thread stops it first (5.5), and `map_generation` becomes an atomic that the PowerPC
  compares as the 68k's core does.

### 5.5 Devices, and who may touch `MachineBus`

**Only the 68k's thread.** The PowerPC gets a view of its own:

| Address | The PowerPC |
|---|---|
| Chip RAM, fast RAM, ROM | itself, by pages it has asked for once; the interpreter too, which today calls the bus for each access |
| Its ROM and the shared area | itself |
| `rtgboard`'s memory | itself. A write there also sets a bit for the block (`rtgboard.rs:582-585`), so those bits become atomics. The writer stores the pixel first, and then sets the bit with a `fetch_or`, always: to look first whether it is set loses pixels. That is a release, and who shows the picture takes the bits with a `swap`, an acquire, before it reads the pixels: without that order aarch64 loses pixels too, and the stress test has the pair, with a variant that must fail (relaxed on aarch64; on x86-64, where that cannot fail, the bit before the pixel). All this only when a PowerPC has its own thread, and once when both ends of a write are in one block, so that the 68k's drawing is not slower without one; today the bits are cleared after (`board-cpu/src/picture.rs:335-354`), and a pixel written in between would never be shown. Native code of either processor does not get these pages, as now, or has to set the bit. AThrust writes there from the PowerPC now |
| The log at `$BFFF04`, every other device, open bus | **asks the 68k's thread**, and waits |
| Its doorbell (SPR 921), the time base | the link; its own reading of the clock |

- **A request** is a slot in the link: address, size, value, read or write. The PowerPC fills it, asks the 68k for a
  boundary, wakes it if it sleeps, and waits. The 68k's thread serves it between two chunks, so within 50 µs, or at
  once when it is in `STOP`. Slow, and rare: what WarpOS programs touch besides RAM and a graphics board is little.
  If a program proves otherwise, native 68k code can test a byte at each block's head, which was free in
  `jit-plan.md` section 3 and has to be measured again.
- **Standing still.** The 68k's thread asks the PowerPC to stop, for `CAS2`, a changed map, a reset, a screenshot or
  `--inspect`. The PowerPC stops at its next boundary and says so. **The PowerPC never asks**: all those are the 68k's affairs, and what it
  cannot do itself is a request. **A PowerPC that waits for anything counts as stopped**: for a request, for a doorbell, for the word of its start. So the two cannot
  wait for each other. **And it stays stopped**: a wait can end by itself, by its time limit or the decrementer. So it
  leaves a wait by one atomic step that takes back its "still" and fails while the 68k has the machine to itself, and waits on then. It reads no RAM
  while it is stopped, also not the word that it watches. The PowerPC looks every 2,048 instructions (`SLICE`, `machine-hosted/src/ppc.rs`).
- **The start-up race** of `powerpc-library-notes.md` section 5 is sharper with threads. The 68k writes the word that
  the PowerPC waits for and rings some microseconds later; a ring before the PowerPC's kernel has started is taken in
  the wrong place, and the library's 68k half waits for good. A parked thread needs 6.6 µs to run at all. So **the PowerPC keeps the ring back**: from when it
  sees that the word has changed until it waits again, for anything, or for 100,000 of its instructions (`START`, `ppc.rs`), it does not take
  one. It looks for a ring before it looks at the word, as who rings has written first, and then at the word before it acts on the ring. So the 68k waits for nothing
  here. (The first version of this text had the 68k wait, serve requests meanwhile, and look again before it rang.)
- **The watched word.** The PowerPC says that it watches, and then looks; the 68k writes, and then looks whether somebody watches. With a full barrier
  between the two on either side, at least one sees the other.
- **These rules are checked** by step 2's model, which goes through every order of events in the code that the machine will run (7.2). Where it
  and this text differed, the text has changed.

### 5.6 Doorbells, sleep, time, reset

| | Hosted | UEFI, x86-64 | `board-pc` | UEFI, aarch64 |
|---|---|---|---|---|
| 68k rings | flag, `unpark` | flag, interrupt to the second processor | the same | flag, `sev` |
| PowerPC rings | flag, `unpark`, boundary | flag, interrupt to the first, which ends its `hlt` (`sleep.rs:269`) | the same (`irq.rs`) | flag, `sev`; the first waits with `wfe`, not `wfi`, while a PowerPC is awake |
| A waiter | spins 20 µs, then `park_timeout` | spins, then `hlt` with an interrupt table of its own: a vector for the ring, the APIC's timer for the decrementer | the same; the board has the code (`board-pc/src/irq.rs`) | spins, then `wfe`; the first processor rings when the decrementer is due |
| Time base | the host's clock, as the machine's timer at `max` (`lib.rs:1146-1155`) | the same counter the board paces by | the same | the same |

- **The 68k's interrupt** from the PowerPC is `PORTS`, a level (`machine-core/src/lib.rs:1172-1177`, `:1850`). `to_68k` becomes
  an atomic that the machine reads where it does now; the ring also ends the 68k's chunk or sleep. Today's sleep in `STOP` is
  `thread::sleep` of up to 1 ms (`run.rs:2443`) and becomes `park_timeout`.
- **The first processor's message interrupts** already come this way on x86 (`board-qemu-q35/src/irq.rs`: a handler
  that notes a vector and nothing else). One more vector is the ring. On ARM that board takes no interrupts yet
  (`irq.rs:35-38`), hence `wfe`.
- **Reset and warm boot.** `PpcSide::reset` (`ppc.rs:76`) becomes: the 68k's thread says "reset" in the link, cancels a request that waits, and wakes the PowerPC: every kind of wait looks at that flag. The
  PowerPC's own thread leaves `System::run`, as at any boundary, and a cancelled request makes its instruction fail, so that ends at once too. It resets its `System`
  itself, says so and waits. Only then does the 68k clear both flags, reset the machine and let it go. That it was waiting
  is not enough here: an instruction half done would go on into RAM that Kickstart is setting up. The PowerPC's thread or processor stays for the life of the machine.
- **A program that crashes** is the library's affair, as now. **A stop that the core cannot go on from** ends its run, with a line
  in the log. The thread stays and says "ended" in the link, which counts as stopped for `CAS2` and a changed map. A reset starts it again, as now; the 68k goes on, and the library's calls time out or hang as on a card whose
  processor has died.
- **A panic in our code** on the second processor: hosted, a guard on that thread says "dead" in the link and wakes the 68k's, whatever it waits for. Every
  wait for the PowerPC looks at that, and the run ends with the panic's text. `join` alone would come too late: the 68k would wait for an answer for good.
  A panic on the 68k's thread ends in the same order as a shutdown (below), by a guard that is dropped before the direct map. On a
  board the panic handler may not call firmware from there. It writes its text to the link, sets a flag and halts; the
  first processor prints it and stops as it does for its own.
- **Shutdown**, hosted: a flag that every kind of wait looks at, as for a reset; a waiting request is cancelled, and a PowerPC that stands still is let go; `unpark`, `join`, and only then is the direct map taken away, as the PowerPC has
  pointers into it.

### 5.7 Boards

Both PC boards run a PowerPC in turns since step 5 (7.5). That is what one processor falls back to. What is below is built for x86-64: from UEFI (7.6), and by Limine (7.7).

- **UEFI.** The board never calls `ExitBootServices` (read: no call in `crates/board-qemu-q35/src`; `jit-plan.md` 5.8
  says the same), so firmware's `EFI_MP_SERVICES_PROTOCOL` is there and the other processors are firmware's, idle. Had
  it been called, firmware would have parked them for an operating system to start
  (`UefiCpuPkg/Library/MpInitLib/DxeMpLib.c`, the callback at line 488) and the protocol would be gone.
- **`StartupThisAP`** runs a function on one of them. With an event it returns at once and the function runs beside
  the caller, which is what is wanted. But read, `MdePkg/Include/Protocol/MpService.h` of EDK2: "If a non-blocking
  mode is requested after the UEFI Event EFI_EVENT_GROUP_READY_TO_BOOT is signaled, then EFI_UNSUPPORTED must be
  returned", and a program started by the boot manager runs after that event.
  - **x86-64:** EDK2's library does not look at that event (read: no mention in `DxeMpLib.c` or `MpLib.c`). So the
    board asks, and takes "unsupported" for an answer. The function never returns; firmware only polls a flag for
    it. If firmware wants all processors for work of its own meanwhile it finds one busy; that was not traced.
  - **aarch64:** EDK2's driver does refuse (`ArmPkg/Drivers/ArmPsciMpServicesDxe/ArmPsciMpServicesDxe.c:527`,
    `:724`, `:1401`). It keeps idle processors switched off, so the board calls PSCI's `CPU_ON` itself, by the
    conduit that the device tree or ACPI names, and sets the processor up from the first one's registers
    (translation tables, `TCR`, `MAIR`, `SCTLR`, floating point on), as that driver does (`MpFuncs.S`).
  - If a real PC's firmware refuses too, the board can start the processor as an operating system does (INIT and
    SIPI, a few bytes of real-mode code below 1 MB). Not planned until one does.
- **Limine** (`board-pc`): the MP request ([protocol](https://github.com/limine-bootloader/limine-protocol/blob/trunk/PROTOCOL.md),
  "MP (Multiprocessor) Feature"). The loader starts and parks every processor. An atomic store to `goto_address`
  makes one jump there, with its `limine_mp_info` in `RDI`, in the state the first was started in, on a stack of the
  size of the stack request (`board-pc/src/limine.rs:76`), with MTRRs as the first's. The board's mapping of the low
  4 GiB is added to the loader's own top table (`memory.rs:163-169`), so it is there for the second (7.7).
- **Stack.** Firmware's for a second processor is 32 KB on x86 (`PcdCpuApStackSize`, `UefiCpuPkg/UefiCpuPkg.dec`),
  and single functions of the JIT took 20 to 66 KB in a debug build (`jit-plan.md` step 5). The function's first act
  is to move to a stack that the first processor allocated.
- **Page tables and caching.** x86 UEFI: firmware gives the second processor the first's `CR3` (`MpLib.c:1110`) and
  its MTRRs. So the RAM, the JIT's code pages (`code.rs`) and the framebuffer are there as for the first. The
  PowerPC's own code memory is allocated by the first processor before the second starts.
- **Floating point.** x86 UEFI: firmware initialises it (`MpLib.c:1121`). `board-pc` is built without, and `ppc-vp`
  computes in integers there (`ppc-vp.md`). ARM: ours to turn on.
- **Which processor.** One on another core, not the first's other thread: `GetProcessorInfo` gives package, core and
  thread. With only a sibling thread free: turns, unless measured better.
- **One processor, no protocol, a refusal, `ppc_thread = off`: turns**, with a line that says which.
- **`board-qemu-virt`** has no firmware: PSCI by `hvc`, which QEMU answers itself, `-smp 2` in its script, and its one
  translation table (`mmu.rs`) serves both. It runs only AROS, on which `powerpc.library` was never tried. Nothing
  is planned for it but the self-test of step 6, which needs no Amiga.
- `scripts/run-qemu-*.sh` give QEMU one processor today.

### 5.8 Testing

1. **`fixed` stays turns** (`run.rs:2836`, `:2882`): the 16 WarpOS programs write the same files and run the same
   599,100,571 PowerPC instructions (`jit-plan.md` step 6). Step 1 changes how atomics and RAM are reached, and that
   number must not move.
2. **Turns with a seed**, new: `--ppc-turns SEED` makes every turn a random number of instructions, 1 to some
   thousands. It is repeatable, and finds what depends on *where* the other processor is between two instructions,
   such as the start-up race. It cannot find a `TAS` that is not atomic: in turns every instruction is.
3. **The stress test**, the prototype grown up and in the repository: guest programs on the real cores on two
   threads, with nothing of an Amiga, so CI runs it. Locks and counters, a queue with doorbells, store buffering
   with `NOP` and `sync`, `CAS` aligned and not, `waitrsv`. CI's x86-64 and aarch64 runners have several real
   processors each. Every test has its failing variant (3.1), and planted bugs must be caught as for the JITs.
4. **loom** for the link alone: doorbells, requests, standing still, sleep and wake, with RAM left out. A lost
   wake-up, a request while the 68k waits (5.5) or two processors waiting for each other is a small state machine's bug, which a model checker finds and
   a stress test may not. It only sees atomics of its own. So the link is generic over its atomic types and over how it sleeps and wakes: `core`'s atomics and the board's or the system's way in the machine,
   loom's in a test, where a sleep has no time limit, so that a lost wake-up shows as a standstill. A second model lets a wait end by itself at any moment, which is what standing still has to survive (5.5). That is a test of the hosted runner, which has it as a dev-dependency. `machine-core` stays free of dependencies, and what is checked is the
   code that runs, not a copy.
5. **Differential.** The WarpOS programs, PPCProbe and the graphics tests in parallel must write what they write in
   `fixed`. Their output does not depend on timing; a difference is a bug.
6. **Soak, with delays put in.** `--ppc-jitter SEED` delays rings, wake-ups and answers at random, by 0 to 200 µs.
   switchprobe's 860,000 interrupts each way and the programs, a hundred times, on the Mac and on a Linux PC. That
   is how a rare order of events is made common.
7. **A watch for the silent hang**: both processors asleep while a ring or a request is pending is reported, with
   both program counters, as a wedge is now (`wedge-detection.md`).
8. **Miri** for `Ram` and the link with one thread. **ThreadSanitizer** is not used (section 4).
9. **Boards:** QEMU with two processors and with one; the Proxmox VM for a real x86-64 processor
   (`scripts/test-proxmox.sh`). CI gets the self-test of step 6.

**What CI cannot run**: anything with Kickstart or the library's files. Items 1, 5 and 6 are local, as the real-ROM
tests are.

## 6. What else could have a core

| | Worth it? |
|---|---|
| Several guest PowerPCs | No. WarpOS and the library know one |
| A second 68k | No. Nothing could use it |
| Translating on another core | No. It is not where time goes: a boot translates 12,000 blocks, and the hot count is flat from 2 to 32 (`jit-plan.md` step 3). It would share the JIT's tables between threads for nothing |
| Interrupts found by another core, as Emu68 does | No. Here that is a flag read between chunks (`emu68-writeups-notes.md` section 3) |
| **Presenting the display on the boards** | **Perhaps.** The board copies and converts the guest's picture to the firmware's framebuffer on the 68k's processor (`board-cpu/src/picture.rs`). For a large screen, or one turned with `rotate`, that is time the 68k does not get. How much was not measured. It would use what step 6 builds, and the atomic change bits of 5.5 |
| The hosted runner's file and disk service | Not looked at. That would be a question of waiting, not of processors |

**Recommendation:** the PowerPC only. Measure presentation on a board with a large screen before thinking further.

## 7. Steps

Each is a pull request that can be reviewed and reverted alone. Hosted first.

| | What | Alone it is | Test | Gate |
|---|---|---|---|---|
| 1 | Seams, no thread: `Ram` without references and `GuestMemory` by copies; volatile accesses; `TAS` and `CAS` through the bus as host atomics; `stwcx.` as a call to the bus too, with today's rule for turns and the comparison for a thread, which only step 2's test uses yet; the barriers of 5.2 when a PowerPC is attached; the link, with `PpcSide`'s state in atomics; the shared area lent to the PowerPC, and reached in one access by the 68k | harmless | every test as before; `fixed` runs the same 599,100,571 instructions; Miri on `Ram` | **68k-only speed**: CoreMark in the guest, bzip2 of 1.5 MB, CPUBench's `mem_copy`, a boot, each within 2% of before, old and new taken in turn five times. Otherwise stop and rethink 5.1 |
| 2 | The link's own rules, not used by the machine yet: requests, standing still, sleep and wake, the start, reset, a dead processor. The stress test over them and the loom model, in CI on both architectures; `--ppc-turns SEED` | tests only | ten planted bugs, each caught: `TAS` by read and write, `stwcx.` without the comparison, no barrier at `NOP`, a doorbell without one, a word written by bytes, a lost wake-up, two that wait for each other, a ring before the start | no failure in 100 runs on each runner. A failure that is not understood stops the work |
| 3 | The PowerPC on a thread in the hosted runner at `max`: its view, the link of step 2 in use, `rtgboard`'s change bits, the time base, the log. `--ppc-thread on` | opt-in | PPCProbe; switchprobe; the 16 programs and the graphics tests against `fixed`; jitter | **the gain**: the 68k's bzip2 and the PowerPC's at once, with texts chosen so that each alone takes the same time: in at most 0.7 of the time turns take, where 0.5 is the best there can be. The 68k's fill and copy in `rtgboard`'s memory within 2% without the thread, and its cost with it reported. And a plain `RunPPC` no slower than 1.5 times today's 36 µs. Otherwise stop: steps 1 and 2 stay |
| 4 | Soak, then `auto`: on at `max` where the host has two processors | the default | a hundred soaks without a hang or a difference, on the Mac and on a Linux PC | the owner's word |
| 5 | The PowerPC on the boards, in turns: ROM and library from the stick, `ppc =` in `M68K.CFG`, `board-cpu`, its JIT | opt-in | PPCProbe by serial on each board under QEMU | it works. Needs a Kickstart, so local |
| 6 | A second processor on UEFI x86-64: MP Services, its own stack, interrupt table and timer; the self-test (the lock and the counter, before any ROM) | `ppc_thread =` | QEMU with two processors and with one; the Proxmox VM; switchprobe | the self-test in CI. If OVMF refuses the start: stop here and decide about INIT and SIPI |
| 7 | The same on `board-pc`, by Limine's request | | as 6, from BIOS and from UEFI | as 6 |
| 8 | The same on UEFI aarch64, by PSCI | | QEMU, emulated and on the Mac's own processor | as 6. QEMU only: no ARM board is planned (`jit-plan.md` question 9) |
| 9 | If wanted: the 68040's order on aarch64 (`ldar`, `stlr`); a stop byte at native blocks' heads; presentation on another processor | | each by its own measurement | |

Steps 1 and 2 are worth having even if 3 fails: atomic instructions that are atomic, and a machine whose RAM has no
false promise in it.

### 7.1 Step 1, as built

- **RAM** (`machine-core/src/ram.rs`). `Ram` has no `Deref`. The bus reads and writes it through `Region`, one volatile access for each of the guest's.
  The blitter, the renderer and m68k-rs' `FastMem` still get a slice of it (question 4).
- **`GuestMemory` has both.** `read_ram` and `write_ram` copy, and are for what a processor may look at meanwhile: descriptors, rings, results.
  `ram_slice` and `ram_slice_mut` **stay for the data of a transfer**, which is not what 5.1 says. A file system or a disk driver hands over a
  buffer and does not touch it until the request is done, as with a real card's DMA, and firmware reads a whole transfer straight into it; copies in pieces would
  make many requests of one. What is left is a promise to Rust that a guest's program can break, for the time of a request, by
  writing to its own buffer: it gets wrong data then, as on any Amiga.
- **`TAS` and `CAS`** ask the bus for the page (`VpBus::lock_page`) and do one operation of the host's there, with a full barrier after it. Without such a page (a device, a replay, a
  recording, an address that is not aligned) they read and write as before. `CAS2` too, until the other processor can be made to stand still.
- **`stwcx.`** is `ppc_vp::Bus::store_conditional`. Its default is today's rule. The comparison comes with its first user, in step 2.
- **Barriers:** `NOP` where `VpBus::beside_another` says so, which is when a PowerPC is attached; `sync`, `lwsync`, `eieio` always. `isync` too, which 5.2 leaves out:
  after a load and a branch it keeps later loads from coming first, and compilers use it so to take a lock.
- **The shared area** is lent to the PowerPC, and its ROM. The 68k gets there through the bus, in one access for a byte, a word or a longword.
- **Left for step 2:** the link, and `PpcSide`'s flags as atomics. On one thread there is nothing to try them with, and the model is to decide their rules.

**The gate** (Apple M3 Pro, `max` but for the boot, old and new taken in turn): passed. The Mac was busy, and the same program's times differed by a third from
run to run, so fixed work was counted in the processor's own cycles, five runs each, and CPUBench, which goes by the clock, by the best of eight.

| | new against old |
|---|---|
| bzip2 of 1.5 MB, first and second time, median of cycles | the same; 1.1% faster |
| Boot, 1,500 frames in `fixed`, by the interpreter, median of cycles | 0.9% slower |
| CoreMark in the guest, best score | 0.7% slower (9,016 and 9,082) |
| CPUBench's `mem_copy`, best score | 0.5% slower |

The medians of CPUBench's scores say nothing here: they went from 34% slower to 21% faster, with CoreMark 3.3% slower and `mem_copy` 11.7% faster.

### 7.2 Step 2, as built

- **The link** is `machine-core/src/link.rs`, 400 lines without a dependency. Everything that both sides change is in one atomic word, so there is one order
  of events. It has two ends that are not alike, the 68k's (`Main`) and the PowerPC's (`Second`), one of each. Dropping either tells the other, so a
  thread that panics leaves nobody waiting. How to sleep and wake is the host's.
- **The model** (`machine-hosted/tests/link_model.rs`): [loom](https://crates.io/crates/loom) runs that same code over its own atomics, in every order with up to three
  preemptions, or two where a third thread is the clock; each once more by hand with four. A sleep has no time limit unless the clock gives it one, so a
  lost wake-up is a standstill. Release builds only, as loom's stacks are small; a debug build lists the tests as ignored.
- **The stress test** (`machine-hosted/tests/two_processors.rs`): both real cores on two threads over one RAM, interpreted and native: a lock with
  `TAS` and `lwarx`/`stwcx.`, a word that both add to (`CAS`), store before load with `NOP` and `sync`, a longword in one piece, and the link with rings, requests, stops and
  resets at random. Both are in CI on ARM and x86-64. Unaligned `CAS`, and `CAS2`, came with step 3.
- **Miri** passes the link's own unit tests, one of them with two threads.
- **It found two mistakes in the link** that reading had not. A request that the PowerPC made just after a reset had begun was still there after the reset, and the next one got its
  answer: found by the stress test, then put into the model, which had no such test and finds it now. And a 68k's thread that panicked left the
  PowerPC's waiting for good.
- **Each mistake put in is found**, and for its own reason, which the tests print:

| Mistake | Shown by |
|---|---|
| `TAS`, `CAS` by a read and a write | counts that are missing, or a lock that nobody gets |
| `stwcx.` without the comparison | counts that are missing |
| `NOP` without a barrier | neither sees the other's write |
| A longword by bytes | half of one and half of another |
| A doorbell without order | what was written before it is not there |
| No barrier between writing the word and looking who watches | standstill |
| A wake-up that is lost when the other does not sleep yet | standstill |
| One that waits and does not count as stopped | the two wait for each other |
| A wait that ends while the other has the machine | both in one page |
| A ring that is taken before the start | the ring in the middle of the start |
| A dead PowerPC, a reset or an end that a wait does not look at | standstill |

- **In the machine, the rule for the start is new for turns too.** It was "one long turn", and at `fixed` nothing; now rings are kept back, as in the link. It matters: without it
  15 of 24 starts of PPCProbe at `max` lost the library's reply, as `powerpc-library-notes.md` section 5 describes, and with it none of 274.
- **`--ppc-turns SEED`** gives the PowerPC turns of 1 to 4,096 instructions at `fixed`, short ones as often as long ones.
  PPCProbe passed with 300 seeds, and the 16 WarpOS programs wrote the same files with three as without one (599,100,571 PowerPC instructions there, as before).
- **The gate:** 100 runs of the stress test without a failure on an Apple M3 Pro, and 100 of the x86-64 build there, by Rosetta; and 100 on each of CI's two runners (ARM and x86-64, pull request 117).
  In all of CI's 200 every mistake was found. The missing barrier at `NOP` takes the longest on x86-64, up to some dozens of tries.

### 7.3 Step 3, as built

`--ppc-thread on`, with `--cpu-speed max` and the direct map; refused otherwise. Step 4 made `auto` the default.

- **The PowerPC's thread** (`machine-hosted/src/ppc_thread.rs`) has a `View` with its own copy of the direct map's page types. It reaches RAM, ROM, its own ROM, the shared area and
  `rtgboard`'s memory itself, and open bus, where there is nothing to ask for. All else is a request, which the 68k's thread serves between two chunks.
- **The map.** The 68k's thread has the PowerPC stand still, changes the direct map, copies the new table, and lets it go (`Bus::sync_map`). The
  PowerPC's pages go back with the generation, as the 68k's do.
- **`PpcSide`** has either the flags for turns or `link::Other`, which is `Main` without its host's types, as `machine-core` does not know how a host sleeps.
- **Standing still for a locked operation** is `VpBus::stand_alone`, which `m68k-vp` calls around a `TAS`, `CAS` or `CAS2` that it has to do by reading and writing. The stress test has
  `CAS2` and an unaligned `CAS` now, each with the mistake of not standing still.
- **The display's change bits**: the 68k's stay as they were, and the PowerPC has its own (`rtgboard::Marks`), atomic, which `changes_seen` adds for the next look. So the 68k's drawing
  pays nothing. The stress test has the pair, with the bit before the pixel as the mistake, on both kinds of host. The relaxed variant for aarch64 is not in it. The hosted runner looks at the picture only for a
  screenshot, while the PowerPC stands still; the boards will look while it draws.
- **A wake-up for the 68k while it runs** is the flag that ends its chunk. It is taken there and not kept: what the PowerPC wants is in the link, which is looked at after every chunk.
- **In `STOP`** the 68k sleeps in the link, still for 1 ms at most. It spins first only if the PowerPC runs. If the interrupt is pending already and the 68k does not take it, a ring does not end the sleep.
- **Words outside the shared area** that the PowerPC waits for are looked at after 20 µs, then less often, down to once in 1 ms, as nobody says that they were written; if the word is another then, or either has rung, at 20 µs again. And a `TAS` by the 68k on the watched word says so before it writes:
  no wait for that word is longer than 10 ms.
- **A watch for the silent hang**: `ppc: STUCK` with both program counters, if the PowerPC has slept for a second though it was rung for. If its thread dies, the run ends and says so. Both were
  tried with a fault put in. A stop that the core cannot go on from does not exist: `System::run` has no such event.
- **`--ppc-jitter SEED`** delays one in four of the wake-ups and sleeps of either side by up to 200 µs.

**What ran** (Apple M3 Pro):

| | |
|---|---|
| PPCProbe | 45 runs, and 60 with jitter, seeds 0 to 59: all pass |
| The 16 WarpOS programs | 14 runs, 9 of them with jitter and native code, 2 with jitter and the interpreter: the same 28 files as at `fixed` |
| AThrust's title, which the PowerPC draws into `rtgboard`'s memory | the same picture as at `fixed` |
| switchprobe | to its end, 2.4 million interrupts each way, none lost; with jitter too |
| Restarts of the Amiga with PPCProbe in each | 89 and, with jitter, 84: all pass |
| `fixed`, where nothing should change | 599,100,571 PowerPC instructions, as before |

**The gate**, each limit as in the table above:

| | Turns | Thread | |
|---|---|---|---|
| `RunPPC` that does nothing, best | 20.0 µs | 16.5 µs | passed (54 µs) |
| `Run68K` that does nothing, best | 19.5 µs | 20.1 µs | |
| bzip2 of 9.9 MB by the 68k alone, best | 2.05 s | 2.03 s | |
| bzip2 of 7.2 MB by the PowerPC alone, best | 2.22 s | 2.04 s | |
| Both at once, the PowerPC program's 68k half at priority 1, median of 14 and 17 | 4.46 s | 2.22 s | **0.50**: passed (0.7) |
| Both at once, all at priority 0, best of 3 | 4.38 s | 3.38 s | **0.77** |
| The 68k's fill of `rtgboard`'s memory, without the thread, cycles | | | 34% fewer than before |
| Its copy there | | | 25% fewer |

- **0.77 is AmigaOS's time slices, not the host.** The 68k's program is as fast as alone there (2.10 s), and the PowerPC's is slower, as each of its reads and writes of a file is a call of the 68k's half of the program, and
  that waits until exec takes the processor from the 68k's bzip2. Nothing but the priority is different in the two rows. The same has to happen on a PiStorm (reasoned).
- **The 68k's drawing got faster** for a reason that has nothing to do with the thread. After each write that is not to RAM the runner compared where all boards are, to see whether the direct map has to
  change. It does not do so for `rtgboard`'s window any more. Before that, this step cost the fill 3.4% and the copy 5.7%.

### 7.4 Step 4, as built

**The soak** is `crates/machine-hosted/examples/ppc-soak.rs`, with images by `scripts/ppc-soak-images.sh`. A round is four boots: the 16 WarpOS programs, whose files have to be those of `fixed`; the 68k's bzip2 and
the PowerPC's at once, with the files of turns; switchprobe; and PPCProbe eight times with a restart of the Amiga after each. Three rounds in four have `--ppc-jitter`, and one in five the PowerPC's interpreter.
`scripts/ppc-soak-proxmox.sh` has the same on Linux in a VM on a real x86-64 processor, an Intel N150, after the stress test of section 5.8, item 3.

**It found a mistake in step 3**, in about 1 boot in 200 on the busy Mac: a program hung, and no processor was at fault.

- The rule for the start (5.6) began when the PowerPC's *wait* saw that the start word had changed. But the kernel looks at that word itself, before each wait, and a wait ends every 10 ms. If the word changed
  between two waits nobody else knew of the start, and the 68k's ring went into it.
- Not every such ring does harm. The kernel's interrupt handler returns to the start, unless a 68k task has ended meanwhile: then it turns to freeing that one's memory, and the start is never gone on with. So a boot needs both accidents, as when the host
  takes the thread off its processor there for some milliseconds.
- **PPCProbe passes without that start**, as do most programs. So step 3's restarts and runs could not show it, and the test now asks for the library's answer itself.
- **The rule is now:** rings are kept back from a reset, and from the end of each wait for a word of the shared RAM, until the next wait, or for 100,000 instructions. A ring that has ended the wait is the exception, as it was before the word changed.
  Turns have the same. Step 2's model has a kernel that looks by itself now, and finds the old rule's mistake.
- With the gap made 5 ms wide, the old rule lost 3 of 16 starts, and bzip2 hung after each of them. The new one lost none of 16, and of 342 others none.

**`--ppc-thread auto`** is the default: a thread of its own at `max`, with the direct map, on a host with two processors or more. Otherwise turns, and the log says which it is. A host where the direct map cannot be made, as a Linux without `/dev/shm`, has turns too; `on` refuses there.

**What drawing costs with the thread on**, which step 3 left out: the 68k's fill and copy in `rtgboard`'s memory take 0.3% longer than without a PowerPC, and 0.3% with turns (least of 10 to 15).

**What ran**, with the rule as it is now:

| | Mac, Apple M3 Pro | Linux in a VM, Intel N150, 2 processors |
|---|---|---|
| The soak, 100 rounds | 400 boots, none bad, three at a time, 64 minutes | 400 boots, none bad, one at a time, 4 h 39 min |
| The stress test over the real cores | passes, all its planted mistakes found | the same |
| bzip2 on both processors at once, the PowerPC's at priority 1 | 5.22 s in turns, 2.49 s with the thread: 0.48 | 16.97 s, 9.38 s: 0.55 |
| The same, all at priority 0 | 5.14 s, 4.00 s: 0.78 | 15.98 s, 13.13 s: 0.82 |

The least of several runs each. The Mac's times are from before the change to the rule.

### 7.5 Step 5, as built

- **`ppc = yes`** on `board-qemu-q35` and `board-pc`; `powerpc-library-notes.md` section 5a has the files and what the log says. `board-qemu-virt` has no settings and no PCI for the guest, so none.
- **The turns** are `board-cpu`'s `ppc.rs`: after each run of the 68k's, 20 µs of the PowerPC's while both have work. If the 68k waits for an interrupt, the PowerPC runs until something is there for the 68k, and the processor halts only if
  neither has work. The rule for the start (7.4) is now in `machine-core` (`PpcSide::begin_turn`), for the boards and the runner's turns alike.
- **Native code:** as `jit =` says for the 68k, in memory of its own of the same size. `jit = check` is only for the 68k's: the PowerPC's has no checker.
- **`board-pc` is built without floating point.** Its interpreter calculates with integers, and its native code uses SSE2, which the board turns on. No other code there touches those registers, interrupt handlers included, so nothing has to save them. The fuzz against
  `volamos-ppc` passes with this pair too, which was a change to one line for the time of the test.
- **Firmware's stack was too small.** The ARM board ended at its guard page: `main` takes 72 KB of the 128, and the translator for the PowerPC 38, with what it is called by. The 68k's takes 34, so that had fitted by luck. The UEFI board now runs on 1 MB of its
  own (`stack.rs`).
- **Each refusal is tested:** a file that is missing, a ROM of the wrong size, AROS.

**What ran**, 2027-01-02:

| | QEMU, UEFI x86-64 | QEMU, UEFI ARM | QEMU, `board-pc` from a BIOS | VM on an Intel N150 |
|---|---|---|---|---|
| PPCProbe, default and `jit = off` | passes | passes (`off` not run) | passes | passes (default only) |
| The same with `jit = check` | passes | not run | passes | not run |
| A debug build | passes | passes | not run | not run |
| PPCProbe with a restart of the Amiga after each, 5 starts (`BOOTS=5`) | passes | passes | passes | not run |
| switchprobe | not run | passes | passes | passes: UEFI, and `board-pc` from UEFI and from a BIOS |
| CjpegPPC and djpegPPC with `-dct float`, bzip2 | files as hosted | files as hosted | files as hosted | not run |

ARM is the Mac's own processor; PPCProbe passes on one that QEMU emulates too. `scripts/test-q35-ppc.sh` and `scripts/test-proxmox-ppc.sh` are the tests; the disk for the last line was made by hand. In `fixed` the hosted runner still takes 599,100,571 instructions of the PowerPC's
for the 16 programs. **Not done:** a real PC, WarpOS programs that draw there, and how fast any of it is.

### 7.6 Step 6, as built

OVMF starts the second processor, in QEMU and on Proxmox, so the gate is passed.

- **Starting it** is `board-qemu-q35`'s `second.rs`: `StartupThisAP` with an event, for a function that does not come back. It takes a processor that is on, healthy and **on another core**. Two threads of one core would slow the 68k down. If there is none, or
  firmware has no such protocol or refuses, or the test fails, the two take turns as in step 5, and the log says why: `ppc: in turns with the 68k, as …`. `ppc_thread = no` in `M68K.CFG` asks for that.
- **Its life** is `board-cpu`'s `second.rs`, which knows nothing of firmware, for step 7 to use too: a stack of 1 MB, the first's `CR0`, `CR4` and `XCR0`, as native code is made for what the first one has, and an interrupt table of its own.
  **Interrupts are off there except in a halt**, and their handler does nothing. So nothing can interrupt native code there.
- **Sleep and wake:** who waits looks for 20 µs, then halts. The other sends an interrupt only if it has to, by the local APIC (`apic.rs`). The second's own APIC timer ends a halt in time for the decrementer. The first halts as before, for any of its interrupts, and looks for a wake-up
  with interrupts off right before it, so that none can be missed.
- **The self-test** runs before anything else does: the two clocks within 1 µs of each other, 1000 times; 20,000 counts by each under one lock; an interrupt each way, 100 times to the second; its timer. A boot without `interactive` says `second processor: PASS, …` or `NONE, as …`, and CI asks for
  both, with two processors and with one.
- **If something goes wrong there**, a panic or an exception, it must not call firmware. It writes down what it was and halts, and the first, which looks for that, stops with `the second processor: …`. The board has a panic handler of its own for it.
- **What the PowerPC does there** is the hosted runner's, moved to the crate `ppc-beside`: its slices, requests, map and the watch for a silent hang. The map is now a table with an entry for each 64 KB.
  The runner's gain is as at step 4, 0.48 and 0.78, and `fixed` still takes 599,100,571 instructions.
  A board follows the machine's map after each write that could change it, with the PowerPC standing still.

**What ran**, 2027-01-02:

| | QEMU, two processors | VM on an Intel N150, two processors |
|---|---|---|
| PPCProbe: default, `jit = off`, `jit = check`, a debug build | passes | passes (default only) |
| PPCProbe with a restart of the Amiga after each, 5 starts | passes | not run |
| switchprobe | passes | passes, 887,000 interrupts each way |
| The 16 WarpOS programs | the files are those of the hosted runner | the same return codes; the files cannot be read there |
| One processor; one core with two threads; `ppc_thread = no`; ARM; `board-pc` | takes turns | `ppc_thread = no`: takes turns |

**The gain** on the N150, in seconds by the Amiga's clock, which the disk of `scripts/ppc-board-image.sh` prints to a whole second, one run each:

| bzip2 | Turns | A processor of its own | |
|---|---|---|---|
| By the 68k alone | 10 | 10 | |
| By the PowerPC alone | 12 | 8 | |
| Both at once, the PowerPC's at priority 1 | 25 | 13 | 0.52 |
| The same, all at priority 0 | 24 | 17 | 0.71 |

**Mistakes planted for the time of a test.** The self-test finds each and names it: no lock, a clock that is 1 ms off, no interrupt to the first, none to the second, no timer, a panic, a fault. The fourth got by at first, as the timer ends such a halt a second later and covers for it; a wake-up that takes half a second fails now.
A panic, a fault and an illegal instruction there while the PowerPC runs stop the board, with that text.

One older check got more patience: `e1000e` holds back a message for 128 µs, and under load QEMU delivered it more than 2 ms later in 3 of 120 boots with four processors. On `main` that was none of 105, which does not tell whether the started processor makes it more likely. It now waits 20 ms.

**Not done:** a real PC, and the soak of step 4 on a board.

### 7.7 Step 7, as built

Limine starts the second processor, from a BIOS and from UEFI, in QEMU and on Proxmox. What runs there is step 6's, unchanged; what is new is `board-pc`'s `second.rs`, and a request in `limine.rs`.

- **The loader starts every processor**, whether the settings ask for a PowerPC or not: it looks for the request in the program, before anything of ours runs. Each waits for an address, by `MWAIT`, or spinning where there is none, as in most VMs (read: `smp_trampoline.asm_x86` of Limine 12.12.0,
  BSD-2-Clause, nothing copied). So the board sends **all that it does not use to a halt** (`board_cpu::second::rest`). Three that are left there cost three whole processors of the host's, measured with four in QEMU; halted they cost nothing that can be seen.
- **The APICs stay in the mode they had.** The request can ask for x2APIC, and does not: without it, the loader does what it did before, and turns x2APIC off. If a processor does not allow that, the loader stops, where without the request it went on. Those are Intel's newest, which have no BIOS to start from; with UEFI the stick starts the
  other board. Only `LIMINE=yes` images, for tests, could meet one.
- **Which one:** the first on another core. The loader gives the APICs' numbers, and CPUID how many of their bits are for threads (`thread_bits`, with a unit test for the older ways to say so). Two cores of an AMD "Bulldozer" that share a compute unit count as one.
- **Not on a processor that may stop its timer or its counter in a halt**, by the rule that the board has for its own idle (`boot-without-uefi.md` section 6): turns.
- The page tables are the same for both, with the board's low 4 GiB in them.
- With `ppc = yes` and no PowerPC after all, as with AROS, the log still says how the test went: `second processor: PASS, …`. CI asks for that from a BIOS.

**What ran**, 2027-01-02:

| | QEMU | VM on an Intel N150 |
|---|---|---|
| PPCProbe from a BIOS: default, `jit = check` | passes | passes |
| The same with `jit = off`; with two cores of two threads, where it takes the third processor | passes | not run |
| PPCProbe from UEFI by Limine | passes | passes |
| PPCProbe with a restart of the Amiga after each, 5 starts, four processors, from UEFI | passes | not run |
| switchprobe | passes | passes: from a BIOS and from UEFI, and as `kvm64` |
| The 16 WarpOS programs, from a BIOS | the files are those of the hosted runner | the same return codes |
| One processor; one core with two threads | takes turns | not run |
| `ppc_thread = no` | takes turns | takes turns |

Of the mistakes planted for the time of a test, two that the self-test has to find, no start and no interrupt to the first, make the two take turns and say why. A panic and a fault on the second stop the board.

**The gain** from a BIOS, as in 7.6, the median of three runs each, in turn:

| bzip2, s | Turns | A processor of its own | |
|---|---|---|---|
| By the 68k alone | 14 | 13 | |
| By the PowerPC alone | 15 | 10 | |
| Both at once, the PowerPC's at priority 1 | 31 | 19 | 0.61 |
| The same, all at priority 0 | 30 | 20 | 0.67 |

The server was busier than for 7.6, whose board was no faster now: 19 and 20 s for the third line in two runs, and this one 20 and 28 in two between them.

**CPU types.** The VM can report another processor than it has. On steps 5 and 6, and the same N150 under all of them: `kvm64`, `qemu64`, `x86-64-v2-AES`, `x86-64-v3`, `Nehalem` and `Skylake-Client-noTSX-IBRS` pass from UEFI, and the first, third and fourth from a BIOS.
With `EPYC` the VM did not start. This tries what the board makes of what it is told, and not another processor.

**Not done:** a real PC, as for step 6.

## 8. Risks

- **The library's timing.** Its author's machine wakes in nanoseconds and runs both sides alike. Ours wakes late,
  and one side may be interpreted while the other is native. More races like the start-up's may be waiting. Seeded
  turns and jitter are there to find them; each one found is a rule like 5.5's, and too many rules are a reason to stop.
- **Lost updates on aarch64, silently** (3.2), in software nobody has tried. The Mac is where development happens,
  so it is also where such a bug would be chased by mistake. Question 2.
- **A synchronous call gets slower** if waiters sleep too soon, and the host's fan runs if they spin too long.
  20 µs is a guess.
- **Firmware** that refuses a second processor, or wants it back. Step 6's gate.
- **A host with two threads of one core**, or a loaded one: parallel could be slower than turns. Measured at step 3
  on the Mac only.
- **The 68k gets slower after all**, in the bus and not the core. Step 1's gate.
- **The tests for `fixed` do not run the parallel paths.** They are the project's strongest evidence, and here they
  prove only that turns still work.
- **A hostile guest** gains one thing: it can make the 68k's thread serve requests without end. It cannot reach
  outside lent pages by it. Requests are served one at a time between chunks, so the 68k still runs.
- **Rust** changes what it says about volatile and races. Then every access moves to `asm!` (section 4).

## 9. Questions for the owner

Answered on 2027-01-01: **1, yes** ("nothing in the amiga world could use any extra cores or cpus"), and **2, yes** ("pistorm like behaviour is fine"). Step 1
follows the recommendations for 3, 4 and 5.

| | Question | Recommendation |
|---|---|---|
| 1 | Scope: one PowerPC beside the 68k, and nothing else on a core | yes |
| 2 | On aarch64, the order of a PiStorm (weak), though 68k code that shares a lock by plain stores can lose updates there | yes. It is what the library was tested on, costs nothing, and PCs do not have the problem. The stronger order is step 9, if a program needs it |
| 3 | Guest RAM by volatile accesses, with the argument of 5.1 and not a proof | yes |
| 4 | The blitter and the planar renderer keep a slice of chip RAM | yes. They are capped, and the worst is a wrong pixel |
| 5 | `lwarx` and `stwcx.` by comparing the word, which misses a change there and back | yes, as QEMU |
| 6 | The gates: 2% for the 68k at step 1; 0.7 of the time, and 1.5 times a `RunPPC`, at step 3 | as written; between the numbers your call |
| 7 | The PowerPC on the boards in turns (step 5) before any second processor | yes: it is the fallback, and useful by itself |
| 8 | Starting a PC's second processor ourselves if firmware refuses | only when a real PC does |
| 9 | aarch64 UEFI (step 8) | last, and only to keep that board level with the others |
| 10 | The default once step 4 passes | parallel at `max` with two processors; `fixed` always turns |

## 10. Not checked

- Any x86-64 processor but an Intel N150, in a VM (7.4, 7.6, 7.7). No firmware of a real PC was asked for a second processor, nor Limine on one, only OVMF: QEMU's and Proxmox's.
- The rules in the machine: the prototype has flat memory, no MMU, no devices, no interrupts, no library. No WarpOS
  program ran in parallel. `waitrsv`, `CAS`, `CAS2`, requests, standing still and sleep were not prototyped.
- Emu68 was read in MBeijer's fork (`~/src/external/emu68_86/Emu68`, `a226064` of 2026-12-04), not at `3428f78`, and
  by search in the files named; MPL-2.0, nothing copied. How it starts its second core was seen only as far as
  `src/aarch64/start.c:330-347`, `:1221`. `powerpc.library`'s own source was not read for this: not its use of
  `lwarx`, its cache functions, or whether its kernel assumes one PowerPC.
- EDK2 was read in the five files named, at its `master` of today (BSD-2-Clause-Patent), nothing copied. Its
  `ArmVirtQemu.dsc` has the ARM driver (line 377); which EDK2 the firmware that QEMU ships was built from was not
  looked up. No board code was run.
- The PI specification itself would not load; the header quotes it.
- QEMU's notes on its threads were read in summary. Rust VMMs' handling of guest memory is recalled.
- WarpOS on real cards (caches between the processors) is recalled.
- The Apple chip's total-store-order mode for our own process; any ARM chip but the M3 Pro.
- How much time a board spends presenting the display.
- The Proxmox machine was not used for the plan, as asked. Step 4 did.

