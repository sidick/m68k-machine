*-----------------------------------------------------------------------------
* system-diagrom.s -- the system board's ROM (docs/system-board.md). It starts the
* ROMs of the functions on the board, each as Kickstart starts a board's.
*
* MIT License. Copyright (c) 2026 the m68k Machine project. See ../LICENSE.
*
* DiagStart..EndCopy is copied to RAM by expansion.library. The rest runs in
* place, from the board. m68k/hostblk-rom/hostblk-diagrom.s explains the two in
* full. Sources: libraries/configregs.h, exec/resident.h, Autodocs/exec.doc.
*-----------------------------------------------------------------------------

SYS_MAGIC       equ     $00
SYS_VERSION     equ     $04
SYS_FUNCTIONS   equ     $08             ; bit n: there is one at (n+1)*64 KB
MAGIC           equ     $53595354
ROM_BASE        equ     $1000           ; the board's ROM and each function's
FUNCTION_BYTES  equ     $10000

RTC_MATCHWORD   equ     $4afc
RTF_COLDSTART   equ     1
RT_MATCHTAG     equ     2
DAC_WORDWIDE    equ     $80
DAC_CONFIGTIME  equ     $10
DA_SIZE         equ     2
DA_DIAGPOINT    equ     4
MEMF_PUBLIC     equ     1

_LVOInitResident equ    -102
_LVOAllocMem    equ     -198
_LVOFreeMem     equ     -210
_LVOCopyMem     equ     -624
_LVOCacheClearU equ     -636

DiagStart:
        dc.b    DAC_WORDWIDE+DAC_CONFIGTIME
        dc.b    0
        dc.w    EndCopy-DiagStart
        dc.w    DiagEntry-DiagStart
        dc.w    BootStub-DiagStart
        dc.w    0
        dc.w    0,0

BootStub:                               ; has to be there for the copy to be made
        moveq   #1,d0
        rts

* A0 = the board, A2 = the copy.
DiagEntry:
        move.l  a2,d0
        add.l   d0,(RtMatchTag-DiagStart)(a2)
        add.l   d0,(RtEndSkip-DiagStart)(a2)
        add.l   d0,(RtName-DiagStart)(a2)
        add.l   d0,(RtIdString-DiagStart)(a2)
        move.l  a0,d0
        add.l   #ROM_BASE,d0
        add.l   d0,(RtInitField-DiagStart)(a2)
        moveq   #1,d0
        rts

Romtag:
        dc.w    RTC_MATCHWORD
RtMatchTag:
        dc.l    Romtag-DiagStart
RtEndSkip:
        dc.l    EndCopy-DiagStart
        dc.b    RTF_COLDSTART
        dc.b    1                       ; rt_Version
        dc.b    0                       ; NT_UNKNOWN
        dc.b    0
RtName:
        dc.l    Name-DiagStart
RtIdString:
        dc.l    IdString-DiagStart
RtInitField:
        dc.l    RtInit-DiagStart

Name:
        dc.b    "system.rom",0
        even
IdString:
        dc.b    "system.rom 1.1 (27.12.2026) m68k-machine",13,10,0
        even
EndCopy:

* A6 = exec.
RtInit:
        movem.l d2-d4/a2-a5,-(sp)
        lea     DiagStart(pc),a3
        suba.l  #ROM_BASE,a3            ; the board
        cmp.l   #MAGIC,SYS_MAGIC(a3)
        bne.s   .done
        moveq   #1,d0
        cmp.l   SYS_VERSION(a3),d0
        bne.s   .done
        move.l  SYS_FUNCTIONS(a3),d2
.next:
        beq.s   .done                   ; no more bits
        adda.l  #FUNCTION_BYTES,a3
        lsr.l   #1,d2
        bcc.s   .none
        bsr.s   Start
.none:
        tst.l   d2
        bra.s   .next
.done:
        moveq   #0,d0
        movem.l (sp)+,d2-d4/a2-a5
        rts

* A3 = the function, with its ROM at ROM_BASE. Its DiagPoint gets A0 = the
* function, A2 = the copy, A6 = exec, and nothing else of what Kickstart gives.
* The copy stays if the function wants it, as Kickstart's does.
* Changes D0/D1/D3/D4/A0-A2/A4/A5.
Start:
        lea     ROM_BASE(a3),a4
        moveq   #0,d3
        move.w  DA_SIZE(a4),d3
        beq.s   .out                    ; the timer has no ROM
        move.l  d3,d0
        moveq   #MEMF_PUBLIC,d1
        jsr     _LVOAllocMem(a6)
        move.l  d0,d4
        beq.s   .out
        move.l  a4,a0
        move.l  d4,a1
        move.l  d3,d0
        jsr     _LVOCopyMem(a6)
        jsr     _LVOCacheClearU(a6)     ; DiagPoint is code in the copy
        move.l  a3,a0
        move.l  d4,a2
        move.w  DA_DIAGPOINT(a2),d0
        jsr     0(a2,d0.w)
        tst.l   d0
        beq.s   .free
        move.l  d4,a1
        move.l  d4,a5
        adda.l  d3,a5
        subq.l  #6,a5                   ; the last place for a Resident's start
.look:
        cmp.w   #RTC_MATCHWORD,(a1)
        bne.s   .no
        cmp.l   RT_MATCHTAG(a1),a1
        beq.s   .found
.no:
        addq.l  #2,a1
        cmpa.l  a5,a1
        bls.s   .look
.free:
        move.l  d4,a1
        move.l  d3,d0
        jmp     _LVOFreeMem(a6)
.found:
        moveq   #0,d1
        jmp     _LVOInitResident(a6)
.out:
        rts
