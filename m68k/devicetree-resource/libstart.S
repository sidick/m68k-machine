| devicetree.resource -- run guard. Sits at offset 0 so that if the library file
| is ever executed as a program it returns failure instead of crashing.
| The real entry point is the Resident (ROMTag), which exec locates by
| scanning the hunk. Same guard as m68k/prometheus-library/libstart.S.
	.text
	.globl	_start
_start:
	moveq	#-1,d0
	rts
