*-----------------------------------------------------------------------------
* pcie-diagrom.s -- the pcibridge card's board ROM in its pcie personality
* (docs/pcie-library.md section 10): a DiagArea plus a loader that puts
* pcie.library / bcmpcie.library into RAM at boot, before DOS, so the
* libraries are resident on any image with no files installed.
*
* MIT License. Copyright (c) 2026 the m68k Machine project. See ../LICENSE.
*
* Same shape as m68k/hostblk-rom/hostblk-diagrom.s (read its header for the
* two addressing regimes; it is not repeated here):
*
*   - DiagStart..EndCopy is COPIED to RAM by expansion.library. It holds
*     only DiagEntry (which patches the copy's own Resident with its new
*     address) and the Resident ("pcie.rom", RTF_COLDSTART) -- small and
*     self-contained.
*   - Everything after EndCopy executes IN PLACE straight off this board's
*     AUTOCONFIG window (RtInit, the loader) or is plain data served from
*     it (Blob). The Resident's rt_Init points at RtInit, patched with the
*     board base + ROM_BASE at DiagEntry time.
*
* The library itself cannot run in place: it is linked to be relocated, and
* AUTOCONFIG places this board at a boot-time address (no hardcoded
* addresses, docs/device-ledger.md). So RtInit copies the blob's image to
* RAM, adds the load address to each of the library's recorded absolute
* words (hunk2blob.py made that table), flushes the caches, and hands the
* library's own Resident to exec's InitResident -- which is exactly what
* the library's init_resident was written for.
*
* Blob layout (hunk2blob.py): "PCRB", image size, reloc count, Resident
* offset, image, reloc offsets.
*
* Written for 68000: no instruction here needs more, because this runs
* under whatever CPU model the guest was configured with.
*-----------------------------------------------------------------------------

PCIE_ROM_BASE   equ     $1000           ; where the ROM sits in the window
                                        ; (pcibridge.rs ROM_BASE -- keep in step)

RTC_MATCHWORD   equ     $4afc
RTF_COLDSTART   equ     $01
NT_UNKNOWN      equ     0
MEMF_PUBLIC     equ     $0001

_LVOFindResident equ    -96
_LVOInitResident equ    -102
_LVOAllocMem    equ     -198
_LVOFreeMem     equ     -210
_LVOCacheClearU equ     -636
_LVORawPutChar  equ     -516

DAC_WORDWIDE    equ     $80
DAC_CONFIGTIME  equ     $10

BLOB_MAGIC      equ     $50435242       ; "PCRB"

DiagStart:
        dc.b    DAC_WORDWIDE+DAC_CONFIGTIME     ; da_Config
        dc.b    0                               ; da_Flags
        dc.w    EndCopy-DiagStart               ; da_Size: bytes copied to RAM
        dc.w    DiagEntry-DiagStart             ; da_DiagPoint
        dc.w    BootEntry-DiagStart             ; da_BootPoint
        dc.w    0                               ; da_Name
        dc.w    0                               ; da_Reserved01
        dc.w    0                               ; da_Reserved02

*-----------------------------------------------------------------------------
* DiagEntry -- A0 = board base, A2 = RAM copy base. Patch the Resident's
* self-pointers with the copy's address and rt_Init with the in-place
* loader's address, keep the copy (D0 != 0).
*-----------------------------------------------------------------------------
DiagEntry:
        move.l  a2,d0
        add.l   d0,(RtMatchTag-DiagStart)(a2)
        add.l   d0,(RtEndSkip-DiagStart)(a2)
        add.l   d0,(RtName-DiagStart)(a2)
        add.l   d0,(RtIdString-DiagStart)(a2)
        move.l  a0,d0
        add.l   #PCIE_ROM_BASE,d0
        add.l   d0,(RtInitField-DiagStart)(a2)
        moveq   #1,d0
        rts

* BootEntry -- A6 = ExecBase. Strap calls it to boot from a BootNode of this board's,
* which a driver that m68k/boot-modules started may have added. DOS takes over from
* here; if it comes back, strap tries the next one (as in hostblk-diagrom.s).
BootEntry:
        lea     DosName(pc),a1
        jsr     _LVOFindResident(a6)
        tst.l   d0
        beq.s   .no_dos
        move.l  d0,a1
        moveq   #0,d1
        jsr     _LVOInitResident(a6)
.no_dos:
        rts

Romtag:
        dc.w    RTC_MATCHWORD
RtMatchTag:
        dc.l    Romtag-DiagStart                ; patched: + copy base
RtEndSkip:
        dc.l    EndCopy-DiagStart               ; patched: + copy base
        dc.b    RTF_COLDSTART                   ; rt_Flags
        dc.b    1                               ; rt_Version
        dc.b    NT_UNKNOWN                      ; rt_Type
        dc.b    30                              ; rt_Pri: no effect, Kickstart
                                                ;   starts board ROMs at romboot (-40)
                                                ;   (docs/boot-modules.md section 1)
RtName:
        dc.l    RomNameString-DiagStart         ; patched: + copy base
RtIdString:
        dc.l    RomIdString-DiagStart           ; patched: + copy base
RtInitField:
        dc.l    RtInit-DiagStart                ; patched: + board base + ROM_BASE

DosName:
        dc.b    "dos.library",0
        even
RomNameString:
        dc.b    "pcie.rom",0
        even
RomIdString:
        dc.b    "pcie.rom 1.0 (2026) pcibridge board ROM",0
        even
EndCopy:

*-----------------------------------------------------------------------------
* RtInit -- the Resident's rt_Init, run by exec's InitResident at cold start:
* D0 = 0, A0 = segList (0, ROM module), A6 = ExecBase. Executes in place off
* the board window, so every reference below is PC-relative.
*
* Returns D0 = the library base InitResident's init returned (0 if the
* library declined to start -- e.g. no unclaimed product-7 board).
*-----------------------------------------------------------------------------
RtInit:
        movem.l d2-d7/a2-a5,-(sp)
        lea     Blob(pc),a3
        bsr.w   LoadBlob
        tst.l   d0
        beq.w   .fail

        * Serial evidence that THIS path (the board ROM, not a disk file)
        * ran: the library's own init markers are identical either way.
        lea     LoadedMsg(pc),a0
        bsr.w   Print

        move.l  a4,a1
        add.l   12(a3),a1               ; the library's struct Resident
        moveq   #0,d1                   ; segList NULL: it lives in a ROM-style
        jsr     _LVOInitResident(a6)    ;   allocation we never free
        move.l  d0,d5                   ; the library base, or 0 if it declined
        beq.s   .declined
        * Non-NULL is not enough: the library's init also returns the base
        * of a pcie.library that was ALREADY resident (so a second load
        * shares it). That one lives in someone else's image, not ours, and
        * ours would sit in RAM referenced by nothing. A base we created has
        * lib_IdString (offset 24, a string inside the library image) within
        * [a4, a4+size); anything else means we did not start it.
        move.l  d5,a0
        move.l  24(a0),d0               ; lib_IdString
        cmp.l   a4,d0
        blo.s   .not_ours
        move.l  a4,d1
        add.l   d2,d1
        cmp.l   d1,d0
        bhs.s   .not_ours
        lea     StartedMsg(pc),a0
        bsr.w   Print
.library_there:
        ifd     MODULES
        * The drivers on this board (docs/boot-modules.md). The program that starts
        * them is another blob. It is done when it returns.
        lea     ModulesBlob(pc),a3
        bsr.w   LoadBlob
        tst.l   d0
        beq.s   .no_modules
        move.l  a4,a1
        add.l   12(a3),a1
        moveq   #0,d1
        jsr     _LVOInitResident(a6)
        move.l  a4,a1
        move.l  d2,d0
        jsr     _LVOFreeMem(a6)
.no_modules:
        endc
        move.l  d5,d0
        bra.s   .done
.not_ours:
        lea     SharedMsg(pc),a0
        bsr.w   Print
        move.l  a4,a1
        move.l  d2,d0
        jsr     _LVOFreeMem(a6)
        bra.s   .library_there          ; it is still the answer, and as good
.declined:
        * The library returned NULL (no unclaimed product-7 board, version
        * mismatch, ...): it registered nothing and released what it took,
        * so the image we put in RAM is dead weight. Give it back, and say
        * so, so "copied" is never mistaken for "running".
        lea     DeclinedMsg(pc),a0
        bsr.w   Print
        move.l  a4,a1
        move.l  d2,d0
        jsr     _LVOFreeMem(a6)
        ifd     MODULES
        lea     NoModulesMsg(pc),a0
        bsr.w   Print
        endc
.fail:
        moveq   #0,d0
.done:
        movem.l (sp)+,d2-d7/a2-a5
        rts

*-----------------------------------------------------------------------------
* LoadBlob -- A3 = blob, A6 = ExecBase. Copies its image to RAM and relocates it.
* Returns A4 = D0 = the image (D0 = 0: failed, and said so), D2 = its size.
* Clobbers D1/D3/D4/A0/A1/A5.
*-----------------------------------------------------------------------------
LoadBlob:
        cmp.l   #BLOB_MAGIC,(a3)
        beq.s   .magic_ok
        lea     BadMagicMsg(pc),a0
        bsr.w   Print
        bra.s   .fail                   ; not a blob we understand: do nothing
.magic_ok:

        move.l  4(a3),d2                ; image size, bytes (multiple of 4)
        move.l  d2,d0
        moveq   #MEMF_PUBLIC,d1
        jsr     _LVOAllocMem(a6)
        tst.l   d0
        bne.s   .have_ram
        lea     NoRamMsg(pc),a0
        bsr.w   Print
        bra.s   .fail
.have_ram:
        move.l  d0,a4                   ; a4 = the library's load address

        * copy the image: blob+16 -> a4, d2 bytes. dbra counts 16 bits, so
        * the image must be under 256 KB (build-pcie-rom.sh asserts it).
        lea     16(a3),a0
        move.l  a4,a1
        move.l  d2,d0
        lsr.l   #2,d0
        subq.w  #1,d0
.copy:  move.l  (a0)+,(a1)+
        dbra    d0,.copy

        * relocate: the table follows the image; each entry is the byte
        * offset of a longword that holds an image-relative address
        move.l  8(a3),d4                ; relocation count (< 64K, asserted)
        move.l  a4,d3                   ; load address
        lea     16(a3),a5
        add.l   d2,a5
        subq.w  #1,d4
        bmi.s   .relocated              ; none
.rel:   move.l  (a5)+,d0
        lea     0(a4,d0.l),a0
        add.l   d3,(a0)
        dbra    d4,.rel
.relocated:

        jsr     _LVOCacheClearU(a6)     ; code was just written as data
        move.l  a4,d0
        rts
.fail:
        moveq   #0,d0
        rts

*-----------------------------------------------------------------------------
* Print -- A0 = NUL-terminated string, A6 = ExecBase. Writes it with exec's
* RawPutChar (a library call: preserves everything but D0/D1/A0/A1, which
* is why the pointer is kept in A2, saved here). Clobbers D0.
*-----------------------------------------------------------------------------
Print:
        move.l  a2,-(sp)
        move.l  a0,a2
.next:  move.b  (a2)+,d0
        beq.s   .end
        jsr     _LVORawPutChar(a6)
        bra.s   .next
.end:   move.l  (sp)+,a2
        rts

LoadedMsg:
        dc.b    "pcie.rom: board ROM loader: library copied to RAM and relocated",10,0
StartedMsg:
        dc.b    "pcie.rom: board ROM loader: library started",10,0
SharedMsg:
        dc.b    "pcie.rom: board ROM loader: a pcie.library is already resident; image freed",10,0
DeclinedMsg:
        dc.b    "pcie.rom: board ROM loader: library declined to start; image freed",10,0
        ifd     MODULES
NoModulesMsg:
        dc.b    "pcie.rom: board ROM loader: so no drivers are started from this board",10,0
        endc
BadMagicMsg:
        dc.b    "pcie.rom: board ROM loader: blob magic wrong, not loading",10,0
NoRamMsg:
        dc.b    "pcie.rom: board ROM loader: out of memory, not loading",10,0
        cnop    0,4
Blob:
        incbin  "pcie.blob"
        ifd     MODULES
        cnop    0,4
ModulesBlob:
        incbin  "modules.blob"
        endc
