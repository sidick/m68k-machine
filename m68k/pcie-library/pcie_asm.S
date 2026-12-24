| pcie_asm.S -- the three register-convention stubs pcie.library needs
| that C cannot express. All of them are position-independent code with
| no data, so the library stays ROM-safe (docs/pcie-library.md section 2).

	.text

| ---- _pcie_putch: RawDoFmt PutChProc (D0 = char) -> exec RawPutChar.
| Same sink debug.lib's KPrintF uses; written here so the library links
| no debug.lib/amiga.lib code (no writable statics, no SysBase global).
| RawPutChar ignores a NUL, so RawDoFmt's terminator is harmless.
	.globl	_pcie_putch
_pcie_putch:
	move.l	a6,-(sp)
	move.l	4.w,a6
	jsr	-516(a6)		| RawPutChar(d0)
	move.l	(sp)+,a6
	rts

| ---- _pcie_int_server: the library's single INTB_PORTS server entry.
| Exec calls it with A1 = is_Data (the shared state). Preserves every
| register except D0/D1/A0/A1 (exec's server convention), calls the C
| dispatcher with the state as its one stack argument, and always returns
| Z SET: INTB_PORTS is a shared chain and this server can never know it is
| the only member, so it never claims exclusivity (the same reasoning
| m68k/hostblk-rom/hostblk-diagrom.s and pciprobe_int.S record).
	.globl	_pcie_int_server
_pcie_int_server:
	movem.l	d2-d7/a2-a6,-(sp)
	move.l	a1,-(sp)
	jsr	_pcie_isr
	addq.l	#4,sp
	movem.l	(sp)+,d2-d7/a2-a6
	moveq	#0,d0
	rts

| ---- ULONG _pcie_call_server(APTR code, APTR data, ULONG vector): call a client's
| struct Interrupt server the way exec would: A0 = custom chip base,
| A1 = is_Data, A5 = is_Code, A6 = SysBase, D1 = INTF_PORTS (the
| INTENA bit), D0 = the vector number. Returns 1 if the client claimed the interrupt,
| else 0. "Claimed" is judged by D0 != 0, NOT by the Z flag: a C handler
| (the style the Emu68 drivers use, `ULONG isr(D0, A1, A6)`) leaves the
| flags arbitrary, while an assembly server that ends in `moveq #1,d0` /
| `moveq #0,d0` agrees with D0 too. Preserves D2-D7/A2-A6 for the C
| caller.
	.globl	_pcie_call_server
_pcie_call_server:
	movem.l	d2-d7/a2-a6,-(sp)
	move.l	48(sp),a5		| code (44 saved + 4 return address)
	move.l	52(sp),a1		| data
	move.l	4.w,a6
	lea	0xdff000,a0
	move.l	56(sp),d0		| vector
	move.w	#0x0008,d1
	jsr	(a5)
	tst.l	d0
	sne	d0
	andi.l	#1,d0
	movem.l	(sp)+,d2-d7/a2-a6
	rts
