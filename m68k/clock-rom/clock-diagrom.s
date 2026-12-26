*-----------------------------------------------------------------------------
* clock-diagrom.s -- the clock board's ROM: a battclock.resource that reads the
* host's clock (docs/clock-protocol.md).
*
* MIT License. Copyright (c) 2026 the m68k Machine project. See ../LICENSE.
*
* DiagStart..EndCopy is copied to RAM by expansion.library. The rest runs in
* place, from the board. m68k/hostblk-rom/hostblk-diagrom.s explains the two in
* full. Sources: libraries/configregs.h, exec/resident.h, exec/libraries.h,
* exec/nodes.h, Autodocs/exec.doc, Autodocs/battclock.doc and
* SFD/battclock_lib.sfd of the NDK 3.2.
*-----------------------------------------------------------------------------

CLK_MAGIC       equ     $00
CLK_VERSION     equ     $04
CLK_TIME        equ     $08             ; seconds since 1978, 0 = not known
MAGIC           equ     $434c4f4b
CLK_ROM_BASE    equ     $1000           ; clock.rs: ROM_BASE

LN_TYPE         equ     8
LN_NAME         equ     10
LIB_FLAGS       equ     14
LIB_VERSION     equ     20
LIB_REVISION    equ     22
LIB_IDSTRING    equ     24
LIB_SIZE        equ     34
BASE_BOARD      equ     LIB_SIZE        ; ours: the board's address
BASE_SIZE       equ     LIB_SIZE+4
LIBF_CHANGED    equ     2
LIBF_SUMUSED    equ     4
NT_RESOURCE     equ     8

RTC_MATCHWORD   equ     $4afc
RTF_COLDSTART   equ     1
DAC_WORDWIDE    equ     $80
DAC_CONFIGTIME  equ     $10

_LVOMakeLibrary equ     -84
_LVOForbid      equ     -132
_LVOPermit      equ     -138
_LVORemove      equ     -252
_LVOAddResource equ     -486
_LVOOpenResource equ    -498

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
        add.l   #CLK_ROM_BASE,d0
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
        dc.b    47                      ; rt_Version
        dc.b    NT_RESOURCE
        dc.b    0
RtName:
        dc.l    ResName-DiagStart
RtIdString:
        dc.l    IdString-DiagStart
RtInitField:
        dc.l    RtInit-DiagStart

ResName:
        dc.b    "battclock.resource",0
        even
IdString:
        dc.b    "battclock 47.100 (26.12.2026) m68k-machine",13,10,0
        even
EndCopy:

* A6 = exec. Without a time of the host's Kickstart's resource stays, if it has one.
RtInit:
        movem.l d2/a2-a5,-(sp)
        lea     DiagStart(pc),a5
        suba.l  #CLK_ROM_BASE,a5        ; the board
        moveq   #0,d2
        cmp.l   #MAGIC,CLK_MAGIC(a5)
        bne.s   .done
        moveq   #1,d0
        cmp.l   CLK_VERSION(a5),d0
        bne.s   .done
        tst.l   CLK_TIME(a5)
        beq.s   .done

        lea     Functions(pc),a0
        suba.l  a1,a1
        suba.l  a2,a2
        moveq   #BASE_SIZE,d0
        moveq   #0,d1
        jsr     _LVOMakeLibrary(a6)
        move.l  d0,d2
        beq.s   .done
        move.l  d0,a3
        move.b  #NT_RESOURCE,LN_TYPE(a3)
        lea     ResName(pc),a0
        move.l  a0,LN_NAME(a3)
        move.b  #LIBF_CHANGED+LIBF_SUMUSED,LIB_FLAGS(a3)
        move.w  #47,LIB_VERSION(a3)
        move.w  #100,LIB_REVISION(a3)
        lea     IdString(pc),a0
        move.l  a0,LIB_IDSTRING(a3)
        move.l  a5,BASE_BOARD(a3)

        jsr     _LVOForbid(a6)
        lea     ResName(pc),a1
        jsr     _LVOOpenResource(a6)
        tst.l   d0
        beq.s   .add
        move.l  d0,a1                   ; out of the list, but still there for
        jsr     _LVORemove(a6)          ; whoever has it open already
.add:
        move.l  a3,a1
        jsr     _LVOAddResource(a6)
        jsr     _LVOPermit(a6)
.done:
        move.l  d2,d0
        movem.l (sp)+,d2/a2-a5
        rts

* exec.doc, MakeFunctions: a table that starts with -1 has offsets from itself.
Functions:
        dc.w    -1
        dc.w    ResetBattClock-Functions
        dc.w    ReadBattClock-Functions
        dc.w    WriteBattClock-Functions
        dc.w    ReadBattClockMem-Functions
        dc.w    WriteBattClockMem-Functions
        dc.w    -1

* A6 = the resource, in all of them.
ReadBattClock:
        move.l  BASE_BOARD(a6),a0
        move.l  CLK_TIME(a0),d0
        rts

WriteBattClock:
        move.l  BASE_BOARD(a6),a0
        move.l  d0,CLK_TIME(a0)
        rts

* To set the computer's clock to 1978 would help nobody, and it needs no repair.
* The chip's spare memory (private) is not there.
ResetBattClock:
ReadBattClockMem:
WriteBattClockMem:
        moveq   #0,d0
        rts
