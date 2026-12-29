# Provokes each exception in many ways, and logs what its handler finds:
# tests/system.rs runs this and compares the log with that of QEMU's 750, which
# tools/ppc-system-qemu.py makes. Loaded at 0.
#
# The log, from 0x10000, has eight words for each: the vector, SRR0, SRR1, MSR in the
# handler, DAR, DSISR, FPSCR and r3. A case that brings no exception logs vector
# 0. The word at 0xFFFC is not 0 when it is done.
#
# r20-r31 are the log's: r31 where to go on, r30 the MSR to do that with, r29
# the end of the log, r28 and r27 for the handler.

        .set    LOG, 0x10000
        .set    DONE, 0xFFFC
        .set    ZERO, 0x20000           # nothing is there but zeros: the hash table
        .set    NOWHERE, 0x40000000

        .set    EE, 0x8000
        .set    PR, 0x4000
        .set    FP, 0x2000
        .set    ME, 0x1000
        .set    FE0, 0x0800
        .set    SE, 0x0400
        .set    BE, 0x0200
        .set    FE1, 0x0100
        .set    IR, 0x0020
        .set    DR, 0x0010
        .set    RI, 0x0002

        .macro  vector at
        .org    \at
        li      28, \at
        b       handler
        .endm

        b       start
        vector  0x200
        vector  0x300
        vector  0x400
        vector  0x500
        vector  0x600
        vector  0x700
        vector  0x800
        vector  0x900
        vector  0xc00
        vector  0xd00

        .org    0x3000
handler:
        stw     28, 0(29)
        mfsrr0  27
        stw     27, 4(29)
        mfsrr1  27
        stw     27, 8(29)
        mfmsr   27
        stw     27, 12(29)
        mfdar   27
        stw     27, 16(29)
        mfdsisr 27
        stw     27, 20(29)
        mfmsr   27                      # FPSCR needs the FPRs
        ori     27, 27, FP
        mtmsr   27
        isync
        stfd    31, 0x3f00(0)
        mffs    31
        stfd    31, 0x3f08(0)
        lfd     31, 0x3f00(0)
        lwz     27, 0x3f0c(0)
        stw     27, 24(29)
        stw     3, 28(29)
        addi    29, 29, 32
        mtsrr0  31
        mtsrr1  30
        rfi

# A case: with the MSR's bits \bits set, the instruction or instructions \first
# and so on. r4 is NOWHERE, r5 0x2000, r6 0, f1 1, f2 0, f3 3.
        .macro  case bits, first, second=nop, third=nop
        bl      prepare
        lis     31, 9f@h
        ori     31, 31, 9f@l
        ori     26, 30, \bits
        mtsrr1  26
        lis     26, 8f@h
        ori     26, 26, 8f@l
        mtsrr0  26
        rfi
8:      \first
        \second
        \third
        nop
        # Back into supervisor mode, which only an exception does; if it is not
        # user mode, by hand.
        .if     (\bits) & PR
        sc
        .else
        mtmsr   30
        isync
        li      28, 0
        stw     28, 0(29)
        stw     3, 28(29)
        addi    29, 29, 32
        .endif
9:
        .endm

        .org    0x3800
prepare:
        mtmsr   30
        isync
        ori     26, 30, FP
        mtmsr   26
        isync
        lis     4, NOWHERE@h
        li      5, 0x2000
        li      6, 0
        li      3, 0x33
        lis     7, 0x3ff0
        stw     7, 0(5)
        stw     6, 4(5)
        lfd     1, 0(5)
        stw     6, 0(5)
        lfd     2, 0(5)
        lis     7, 0x4008
        stw     7, 0(5)
        lfd     3, 0(5)
        mtfsf   0xff, 2                 # FPSCR 0
        mtmsr   30
        isync
        mtspr   18, 6                   # DSISR
        mtspr   19, 6                   # DAR
        mtsrr0  6
        mtsrr1  6
        blr

        .org    0x4000
start:
        lis     29, LOG@h
        li      0, 0
        # Low memory for the MMU as it is; everything else misses in a hash table
        # of zeros. Here none of it does anything.
        li      3, 0x1fff               # 256 MB from 0, for all
        mtspr   536, 3
        mtspr   528, 3
        li      3, 0x12                 # read and write
        mtspr   537, 3
        mtspr   529, 3
        lis     3, ZERO@h
        mtsdr1  3
        isync
        li      30, ME|IR|DR|RI
        mtmsr   30
        isync

        # Memory.
        case    0, "lwz 3, 8(4)"
        case    0, "lbz 3, 1(4)"
        case    PR, "lhzu 3, 2(4)"
        case    0, "stw 3, 12(4)"
        case    PR, "stbx 3, 4, 5"
        case    0, "stwu 3, 4(4)"
        case    FP, "lfd 1, 16(4)"
        case    FP, "stfs 1, 16(4)"
        case    0, "dcbz 0, 4"
        case    0, "lwz 3, 0(5)"
        case    PR, "nop"
        # Code.
        case    0, "mtctr 4", "bctr"
        case    PR, "mtlr 4", "blr"
        # Alignment.
        case    0, "addi 7, 5, 2", "lwarx 3, 0, 7"
        case    PR, "addi 7, 5, 1", "stwcx. 3, 0, 7"
        # Not instructions, or not such ones.
        case    0, ".long 0"
        case    PR, ".long 0"
        case    0, "mfspr 3, 1023"
        case    0, "mtspr 1000, 3"
        case    PR, "mfspr 3, 1023"
        case    PR, "mfspr 3, 1000"
        # A supervisor's.
        case    PR, "mfmsr 3"
        case    PR, "mtmsr 3"
        case    PR, "rfi"
        case    PR, "mfsrr0 3"
        case    PR, "mtsrr1 3"
        case    PR, "mtsprg 2, 3"
        case    PR, "mfpvr 3"
        case    PR, "mfspr 3, 1008"
        case    PR, "mfdec 3"
        case    PR, "mfsr 3, 1"
        case    PR, "tlbie 3"
        case    PR, "dcbi 0, 5"
        # Traps and calls.
        case    0, "twi 31, 0, 0"
        case    PR, "tweq 3, 3"
        case    0, "tweq 3, 4"
        case    PR, "twlgti 4, 1"
        case    0, "sc"
        case    PR, "sc"
        case    EE|FP|FE1, "sc"
        # The FPRs, not to be used.
        case    0, "fadd 1, 1, 2"
        case    PR, "nop", "fmr 1, 2"
        case    0, "lfd 1, 0(5)"
        case    0, "stfs 1, 0(4)"
        case    PR, "lfdx 1, 0, 5"
        case    PR, "stfiwx 1, 0, 5"
        case    0, "mffs 1"
        case    FE0, "mtfsb1 30"
        # Floating-point exceptions: enabled in FPSCR and not in MSR, both, only
        # in MSR.
        case    FP, "mtfsb1 27", "fdiv 1, 1, 2"
        case    FP|FE0|FE1, "mtfsb1 27", "fdiv 1, 1, 2"
        case    FP|FE0, "fdiv 1, 1, 2"
        case    FP|FE0, "mtfsb1 27", "fdivs 1, 1, 2"
        case    PR|FP|FE1, "mtfsb1 24", "fdiv 1, 2, 2"
        case    PR|FP|FE0|FE1, "mtfsb1 24", "fsub 1, 1, 2", "fmul 1, 1, 3"
        case    FP|FE0|FE1, "mtfsb1 28", "fdiv 1, 1, 3"
        case    FP|FE0|FE1, "mtfsb1 27", "fdiv 1, 1, 3"
        # One that is enabled after it was there, beside another that was.
        # (FX by hand: on QEMU `mtfsb1` of an exception does not set it.)
        case    FP, "mtfsb1 27; mtfsb1 5; mtfsb1 7; mtfsb1 0", "ori 7, 30, FP|FE0; mtmsr 7; isync", "mtfsb1 24"
        # What an MSR keeps, and SRR1 of one.
        case    0, "li 7, 0x3032", "mtmsr 7", "mfmsr 3"
        case    0, "li 7, 0x3932", "mtmsr 7", "sc"
        case    0, "mtsrr1 3", "mfsrr1 3"
        case    0, "mtsprg 1, 4", "mfsprg 3, 1"
        # Tracing.
        case    SE, "nop"
        case    SE|PR, "addi 3, 3, 1"
        case    SE, "lwz 3, 0(4)"
        case    SE, "mfmsr 3"
        case    BE, "nop", "addi 3, 3, 1", "b .+4; addi 3, 3, 2"
        case    BE|PR, "cmpwi 3, 0", "beq .+4; addi 3, 3, 2"
        case    BE, "nop"
        # The decrementer: it counts below 0 while interrupts are off, by itself
        # or because it is written.
        case    0, "li 7, -1", "mtdec 5", "mtdec 7; ori 7, 30, EE; mtmsr 7; isync"
        case    EE, "li 7, 100", "mtdec 7", "b ."

        lis     3, DONE@ha
        li      7, 1
        stw     7, DONE@l(3)
        b       .
