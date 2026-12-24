# m68k-rs issues found while building `m68k-vp`

Found 2026-12-23 by comparing the two cores (`docs/cpu-core-c2.md`). The
session working on m68k-rs reproduced 1-6 on upstream master (`c5f6709`),
checked them against the manual, and filed them the same day with the user's
approval at <https://github.com/benletchford/m68k-rs>. Links are below.

All of them are fixed in our pin since 2026-12-24: upstream `435a93d` (0.19.0
and 23 commits) plus `no_std`, revision `9e93a1c` of the fork. Before that it
was `2de671b` (from 2026-12-23) and `db9cde9` (0.18.4), on which 1-16 were
found.

| Issue | Upstream |
|---|---|
| 1, 2, 3 | #329, PR #343 |
| 4 | #330 |
| 5, 7 | PR #333 |
| 6 | #331 |
| 8, 9, 10, 11, 13, 14 | #344-#348, #350 |
| 12 | #348, and #365 for stores to PC-relative addresses |
| 15, and FATAN and FSINH of 16 | #358 |
| 16, FLOG2 and FLOG10 | #359 |
| 17 | #364, PR #367; #365, PR #366 |

The descriptions below are of m68k-rs before its fixes. Each names a test in
`crates/m68k-vp/src/fuzz.rs`, which now has both cores agree (`agreed()`).
For a new mistake of m68k-rs, add a test that pins what it does, so that it
fails when a new pin has the fix. All are for the 68040; none has been seen to
affect a Kickstart boot. "Correct" is our reading of the MC68040 User's
Manual, not a measurement on hardware.

Comparing in the other direction, the new pins showed seven things that
`m68k-vp` had wrong (`docs/cpu-core-c2.md`, "Found on the way").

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

`half_a_split_write_is_stored_before_the_refusal`

`ADDQ.L #1` on `$0000FFFF` two bytes before a page end, with the second page
write-protected. `write_32` stores the first word, then the second faults.
Registers are rolled back, memory is not. Once the handler allows the page,
the restart reads `$0001FFFF` and stores `$00020000`, not `$00010000`.

The manual supports that final value, but says the access to the first page
happens twice. So storing early is not itself wrong; reading it back is.

One fix: translate every part for writing before storing any. `m68k-vp` does
that. m68k-rs still stores the first part, and has the restart skip it, so
until the handler returns the two differ in memory.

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

`t0_traces_a_taken_dbcc`

The DBcc arm in `decode.rs` never sets `change_of_flow`, though Bcc, JMP and
the rest do. The manual's table (8.2.6) lists "DBcc (Taken)".

## 6. A trace frame that cannot be stacked undoes a finished instruction

Filed as [#331](https://github.com/benletchford/m68k-rs/issues/331).

`a_refused_trace_frame_is_a_double_fault`

`LEA $5800.W,A7` under T1, with that page invalid. Stacking the trace frame
faults, and the fault rolls the registers back to before the LEA, although it
had completed. The access error then succeeds on the old stack. A 68040
would find no stack for either frame: a double bus fault.

## 7. T0 does not trace RTE

`t0_traces_rte`

The RTE arm never sets `change_of_flow` either, though RTE is in the
manual's table (8.2.6). The m68k-rs session reproduced it on `c5f6709` for the
68020, 68030 and 68040. The fix is going into
[PR #333](https://github.com/benletchford/m68k-rs/pull/333).

## Floating point (8-17)

Found while building the native FPU, on our pin (`db9cde9`). The m68k-rs session
reproduced them on upstream master (`5f4899d`) the same day. All with the default
`emulate_unimplemented_040`.

**8. The command word is read as data.**
`a_float_command_word_is_an_instruction_fetch`. The second word of an FPU instruction
goes through the data side of the MMU (DTT registers), not the
instruction side. Where the two map a page differently, another instruction
runs.

**9. A refused access leaves FPU state changed.**
`a_refused_float_access_changes_nothing`. `FMUL.L (A0),FP0` from an invalid
page multiplies FP0 by the zero the refused read returned. The integer
registers are put back, FP0 is not, so the restart after the handler's RTE
gives 0. FRESTORE takes a refused read of the frame header as a null frame and
resets the FPU.

**10. Equal infinities compare unequal.** `equal_infinities_compare_equal`.
FCMP looks at the integer bit of an extended infinity, which means nothing
there.

**11. FPIAR and an address register.** `fpiar_moves_to_an_address_register`.
`FMOVE.L An,FPIAR` and `FMOVE.L FPIAR,An` are valid (M68000PRM
1992, page 5-81), but taken as Line-F.

**12. FMOVEM modes that do not exist.** `fmovem_refuses_modes_it_does_not_have`.
Loads from -(An), stores to (An)+ and stores to PC-relative
addresses run instead of taking Line-F (M68000PRM page 5-87; FMOVEM.L of the
control registers does have the first two, pages 5-92 and 5-93). Undefined opmodes also change An or
FPIAR before their Line-F.

**13. A NaN stored as an integer has the wrong value.**
`a_nan_as_an_integer_is_its_significand`. FMOVE to byte, word or long should
store the top 8, 16 or 32 bits of the significand, with a signaling NaN's quiet bit
set (M68040UM 9.7.2.2, 9.7.3.2). m68k-rs stores the most negative integer.
`m68k-vp` did the same, so the fuzz could not see it.

**14. Single and double results have no range of their own.**
`a_single_result_has_single_range`. With single or double rounding, from
FPCR or as in FSMUL and FDADD, an overflow or underflow should be judged by that
precision's largest and smallest exponent (FSGLMUL and FSGLDIV excepted).
m68k-rs rounds the significand and keeps the extended range:
1E30 squared by FSMUL is 1E60, not infinity with OVFL. Its source lists this
as not modelled, so it is known. `m68k-vp` did the same until review. Its range now
matches the host's FPU and the manual (M68040UM 9.7.4 and 9.7.5; M68000PRM
5-112 and 5-115 for the two exceptions, as the m68k-rs session read them).

**15. FETOXM1 of a large number.** `etoxm1_of_a_large_number`

Above about 11,334, where the result should soon overflow, `expm1` gives a NaN and
no OVFL. Far below zero (seen at -20,000) it gives exactly -1 without INEX2, in every
rounding mode, though e^x - 1 is never exactly -1. `exp`, `sinh` and `cosh` in
`transcendental.rs` check `EXP_RANGE_LIMIT` first; `expm1` does not, so the 2^k
of `exp_dd` overflows (in `dd::split`) or vanishes. `m68k-vp`'s copy of
the file has the missing checks. Related and minor: `tanh` above 32 returns 1
in every rounding mode, where rounding toward zero should give the number
below. `m68k-vp` did that too, until 2026-12-24.

**16. FATAN, FSINH and FLOG2 at their limits.** `kernels_at_their_limits`

Three more in `transcendental.rs`, found by review of our copy:

- FATAN of a number from about 2^16352 on gives a NaN instead of pi/2.
  `atan_df` takes its reciprocal, and `dd::split` overflows as in issue 15.
- FSINH below -11000 computes e^|x|/2 in the caller's rounding mode and then
  negates, so rounding down and up are swapped.
- FLOG2 of a power of two is not exact: it often sets INEX2, and rounding
  down or to zero can give the number just below. log2(8) rounds to 2.99..., and an FINTRZ
  after it gives 2.
- FLOG10 of a power of ten likewise, as the m68k-rs session found:
  `log10_of_a_thousand_is_three`. `m68k-vp` had this too.

**17. Left over from the fixes for 12 and 14.** Found with the new pin. The
m68k-rs session reproduced both on upstream master (`581092e`) and filed them
on 2026-12-24, as
[#364](https://github.com/benletchford/m68k-rs/issues/364) and
[#365](https://github.com/benletchford/m68k-rs/issues/365).

- `a_tiny_operand_can_underflow`. `tiny_operand` in `transcendental.rs`
  clears UNFL unless the operand is denormalized. Since issue 14 was fixed the
  result can be below single or double range, which is an underflow: FTAN of
  2^-140 in single precision sets INEX2 only. The value is right. The m68k-rs
  session found the same in FSIN, FATAN, FASIN, FSINH, FTANH, FATANH, FETOXM1
  and FLOGNP1, and in double precision.
- `a_store_refuses_a_pc_relative_address`. FMOVE of a data register, in
  any format, and stores of the control registers to `(d16,PC)` or
  `(d8,PC,Xn)` still ran instead of taking Line-F. The new check of addressing
  modes covered FMOVEM.X only, and on the 68030 and 68060 not even that, as the
  m68k-rs session found. `m68k-vp` takes Line-F for all of them.

## Not certain, or minor

- **A signaling NaN in the state frame.** From a single or double operand, ETEMP
  shows it with the quiet bit set, though the comment in `Latched::source`
  says it stays signaling. The manual's text (9.7.2.2) wants the bit set, so
  the comment is probably the wrong part. An extended or register operand
  stays signaling, which that text may not want. Needs hardware.
- **Reset does not touch the FPU registers**
  (`reset_makes_the_float_registers_nans`). The manual has reset load FP0-FP7 with
  NaNs (9.2.1) and clear FPCR (9.2.2); `CpuCore::reset` did neither. Filed as
  #349, fixed.

- **FETOXM1 above 11,000**, since the fix for 15. Rounded down, 11,145 gives a
  last digit one too high: exactly, the significand is `$E4875026884CF94D`.81,
  and m68k-rs gives `...4E`. `exp_scaled` is less exact than `expm1_df`, which would
  do up to about 11,333. Not filed.
- **Frame for a split access** (part of #329). The manual (8.4.6.4) wants the address and
  size of the whole operand. Both cores reported the refused part, `$6000`, word,
  for a long at `$5FFE`, and both follow the manual since 2026-12-24.
- **T0 and CINV, CPUSH, STOP, FSAVE, FRESTORE, FMOVEM, and an FDBcc that does
  not branch.** The same table lists them as traced. m68k-rs traces none of
  them (the m68k-rs session ran one form of each). `m68k-vp` traced all but the
  first three until 2026-12-23. The comment on m68k-rs's list
  says it follows WinUAE. Filed as
  [#334](https://github.com/benletchford/m68k-rs/issues/334), fixed in
  `103439d`.
- **A traced branch to an odd address.** Both cores take the trace first, then
  the address error. The manual is unclear: Table 8-4 ranks the address error
  higher, 8.2.2 defers it when the instruction raises another exception.
- **An odd vector 2 or 3** makes m68k-rs raise address errors without end,
  each stacking a frame, until the stack has run over memory. The manual
  (8.2.2) makes it a double bus fault. The m68k-rs session reproduced it on
  `c5f6709` and filed it as #339, fixed in `5b9d1f0`.
- **PMOVE with a refused operand** (68030 form) stores zero in the register
  and does not restore it. The m68k-rs session reproduced it on `c5f6709` for
  TC, SRP, CRP, TT0, TT1 and MMUSR. Fixed by PR #342.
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
