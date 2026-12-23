# m68k-rs issues found while building `m68k-vp`

Found 2026-12-23 by comparing the two cores (`docs/cpu-core-c2.md`). The
session working on m68k-rs reproduced 1-6 on upstream master (`c5f6709`),
checked them against the manual, and filed them the same day with the user's
approval at <https://github.com/benletchford/m68k-rs>. Links are below.

Issues 8-12 came later that day and are not filed. Issues 1-7 were each reproduced on our pin (`db9cde9`, 0.18.4 plus
`no_std`) and on the published 0.19.0. The reproductions are the tests in
`mod known_bugs`, `crates/m68k-vp/src/fuzz.rs`:

```sh
cargo test --release -p m68k-vp known_bugs
```

Each test pins what m68k-rs does today, so it fails when a new pin fixes
the bug. Then update this file. All are for the 68040; none has been seen to
affect a Kickstart boot. "Correct" is our reading of the MC68040 User's
Manual, not a measurement on hardware.

## 1. One instruction with several absorbed writes never finishes

Filed as [#329](https://github.com/benletchford/m68k-rs/issues/329).

`several_absorbed_writes_in_one_instruction`

An access error handler may clear WB3S.V to say it has dealt with a refused
write. `mmu_write_suppress` remembers one address and is cleared when that
write is skipped. `MOVEP.L D0,(0,A0)` to a page that refuses writes: the
first is refused and absorbed, the second is refused, and on that restart
only the second is skipped, so the first is refused again, for ever.

MOVEM does the same, but is a poor example: the manual gives it a
continuation bit (SSW.CM) under which RTE repeats the earlier writes too.

Suggested fix: keep every absorbed address until the instruction completes.

## 2. A read-modify-write reads back the handler's own store

Filed as [#329](https://github.com/benletchford/m68k-rs/issues/329).

`read_modify_write_after_the_handler_wrote`

`SUBQ.L #1,(A0)` on a write-protected 2. The handler stores WB3D (1) itself
and clears WB3S.V. The restart suppresses the write but reads the operand
again, now 1, and sets Z. Memory is right, the condition codes are not.

`overlapping_move_after_the_handler_wrote` is the same thing without a
read-modify-write: `MOVE.L (A0),(2,A0)`. Not mentioned in #329.

Suggested fix: on that restart, read what was read the first time.

## 3. Half of a split write is stored before the other half is refused

Filed as [#329](https://github.com/benletchford/m68k-rs/issues/329).

`half_a_split_write_stored_before_the_refusal`

`ADDQ.L #1` on `$0000FFFF` two bytes before a page end, with the second page
write-protected. `write_32` stores the first word, then the second faults.
Registers are rolled back, memory is not. Once the handler allows the page,
the restart reads `$0001FFFF` and stores `$00020000`, not `$00010000`.

The manual supports that final value, but says the access to the first page
happens twice. So storing early is not itself wrong; reading it back is.

One fix: translate every part for writing before storing any.

## 4. The address error frame is not translated

Filed as [#330](https://github.com/benletchford/m68k-rs/issues/330).

`an_address_error_frame_goes_through_the_mmu`

`exception_address_error` stacks the 68040 frame with `push_32_raw` and
`push_16_raw`, which use A7 as a physical address. If the supervisor stack is
not mapped to itself the frame lands in some other page, and the handler
reads rubbish. The page's M bit is not set either.

Suggested fix: `push_32` and `push_16`, as the other exceptions use.

## 5. T0 does not trace a taken DBcc

Fixed by [PR #333](https://github.com/benletchford/m68k-rs/pull/333), which was open on 2026-12-23.

`a_taken_dbcc_is_a_change_of_flow`

The DBcc arm in `decode.rs` never sets `change_of_flow`, though Bcc, JMP and
the rest do. The manual's table (8.2.6) lists "DBcc (Taken)".

## 6. A trace frame that cannot be stacked undoes a finished instruction

Filed as [#331](https://github.com/benletchford/m68k-rs/issues/331).

`a_refused_trace_frame_undoes_a_finished_instruction`

`LEA $5800.W,A7` under T1, with that page invalid. Stacking the trace frame
faults, and the fault rolls the registers back to before the LEA, although it
had completed. The access error then succeeds on the old stack. A 68040
would find no stack for either frame: a double bus fault.

## 7. T0 does not trace RTE

`rte_is_a_change_of_flow`

The RTE arm never sets `change_of_flow` either, though RTE is in the
manual's table (8.2.6). The m68k-rs session reproduced it on `c5f6709` for the
68020, 68030 and 68040. The fix is going into
[PR #333](https://github.com/benletchford/m68k-rs/pull/333).

## Floating point (8-12)

Found while building the native FPU, on our pin (`db9cde9`). Not yet tried on
upstream master, and not filed. All with the default
`emulate_unimplemented_040`.

**8. The command word is read as data.**
`a_float_command_word_is_read_as_data`. The second word of an FPU instruction
goes through the data side of the MMU (DTT registers), not the
instruction side. Where the two map a page differently, another instruction
runs.

**9. A refused access leaves FPU state changed.**
`a_refused_float_access_changes_registers`. `FMUL.L (A0),FP0` from an invalid
page multiplies FP0 by the zero the refused read returned. The integer
registers are put back, FP0 is not, so the restart after the handler's RTE
gives 0. FRESTORE takes a refused read of the frame header as a null frame and
resets the FPU.

**10. Equal infinities compare unequal.** `equal_infinities_compare_different`.
FCMP looks at the integer bit of an extended infinity, which means nothing
there.

**11. FPIAR and an address register.** `fpiar_moves_to_an_address_register`.
`FMOVE.L An,FPIAR` and `FMOVE.L FPIAR,An` are valid, but taken as Line-F.

**12. FMOVEM modes that do not exist.** `fmovem_takes_modes_it_does_not_have`.
Loads from -(An), stores to (An)+ and stores to PC-relative
addresses run instead of taking Line-F. Undefined opmodes also change An or
FPIAR before their Line-F.

## Not certain, or minor

- **Reset does not touch the FPU registers**
  (`reset_leaves_the_float_registers`). The manual has reset load FP0-FP7 with
  NaNs; `CpuCore::reset` leaves them, and they start as zeros.

- **Frame for a split access** (part of #329). The manual (8.4.6.4) wants the address and
  size of the whole operand. m68k-rs reports the refused part: `$6000`, word,
  for a long at `$5FFE`. `m68k-vp` does the same as m68k-rs.
- **T0 and CINV, CPUSH, STOP, FSAVE, FRESTORE, FMOVEM, and an FDBcc that does
  not branch.** The same table lists them as traced. m68k-rs traces none of
  them (the m68k-rs session ran one form of each). `m68k-vp` traces all but the
  first three. The comment on m68k-rs's list
  says it follows WinUAE, so this may be deliberate. Filed as
  [#334](https://github.com/benletchford/m68k-rs/issues/334).
- **A traced branch to an odd address.** Both cores take the trace first, then
  the address error. The manual is unclear: Table 8-4 ranks the address error
  higher, 8.2.2 defers it when the instruction raises another exception.
- **An odd vector 2 or 3** makes m68k-rs raise address errors without end,
  each stacking a frame, until the stack has run over memory. The manual
  (8.2.2) makes it a double bus fault. The m68k-rs session reproduced it on
  `c5f6709`. Not filed yet.
- **PMOVE with a refused operand** (68030 form) stores zero in the register
  and does not restore it. The m68k-rs session reproduced it on `c5f6709` for
  TC, SRP, CRP, TT0, TT1 and MMUSR. Not filed yet.
- **M in user state.** `set_sr` clears M whenever S is clear. We believe a
  68040 keeps it and uses the master stack for the next exception. `m68k-vp`
  does the same as m68k-rs. Check on hardware before reporting.
- **PC in an address error frame** is the odd target. The comment beside it
  says it should be the instruction that caused the error. `m68k-vp` does the
  same as m68k-rs.
- **Undefined `$F5xx` encodings in user state** take a privilege violation
  before being recognized as undefined; Line-F would be expected.
- **Some malformed encodings** take the illegal instruction exception inside
  `step()` and return `Ok`, where others return `IllegalInstruction`.
- **LINK.L** fetches its displacement after its push was refused. Harmless.
- **`has_pmmu = false`** also makes 68030-form PTEST/PFLUSH probes trap as
  Line-F on a 68040. There is no way to turn off translation alone.

## Found earlier, in `run_batch`

Details in `docs/bus-fast-path-plan.md`, step 7.2.

- **A stopped CPU never wakes**
  ([#332](https://github.com/benletchford/m68k-rs/issues/332); reproduced on
  `c5f6709`). `run_batch_inner` returns `Stopped` as soon
  as `stopped` is set, without calling `check_and_service_interrupts` first
  as `execute` and `run_for_cycles` do. So `set_irq` and another `run_batch`
  never leaves STOP. We work round it with a tiny `run_for_cycles` call.
- **No way to ask for a return at the next boundary**, which costs interrupt
  latency.
