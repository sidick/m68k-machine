| dt_asm.S -- the RawDoFmt PutChProc devicetree.resource needs (C cannot
| express it): D0 = char -> exec RawPutChar, position independent, no data,
| so the resource stays ROM-safe. Same sink as pcie.library's.
	.text
	.globl	_dt_putch
_dt_putch:
	move.l	a6,-(sp)
	move.l	4.w,a6
	jsr	-516(a6)		| RawPutChar(d0)
	move.l	(sp)+,a6
	rts
