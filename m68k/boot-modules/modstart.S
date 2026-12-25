| boot.modules -- run guard at offset 0 (as m68k/pcie-library/libstart.S), and the
| character output for RawDoFmt. The entry point is the Resident.
	.text
	.globl	_start
_start:
	moveq	#-1,d0
	rts

| RawDoFmt's putChProc: D0 = character, 0 at the end. exec's RawPutChar.
	.globl	_mod_putch
_mod_putch:
	tst.b	d0
	beq.s	1f
	move.l	a6,-(sp)
	move.l	4.w,a6
	jsr	-516(a6)
	move.l	(sp)+,a6
1:	rts
