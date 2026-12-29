/* SPDX-License-Identifier: MIT
 *
 * PPCProbe -- whether the PowerPC beside the 68k does what it should, for any powerpc.library
 * whose processors see the same memory (docs/powerpc-library-notes.md section 5).
 *
 * Each line that is not PASS says what came instead. The PowerPC code is instruction words, so no
 * PowerPC compiler is needed. How the library is called, and the one PowerPC function that calls
 * back, are from volamos' extras/switchprobe (MIT or Apache-2.0, the same owner). */
#include <exec/memory.h>
#include <proto/dos.h>
#include <proto/exec.h>

static const char version[] __attribute__((used)) = "$VER: PPCProbe 1.0 (29.12.2026)";

static struct Library *PowerPCBase;
static LONG failures;

struct Args { /* struct PPCArgs */
    APTR code;
    LONG offset;
    ULONG flags;
    APTR stack;
    ULONG stack_size;
    ULONG regs[15]; /* [0] r3 or d0, [1] r4 or d1, [8] r5 or a0, [9] r6 or a1, [2] r22 or d2 */
    double fregs[8]; /* f1 and on */
};
#define PPF_ASYNC 1

static LONG call_args(struct Args *args, int wait)
{
    register LONG d0 __asm("d0");
    register struct Args *a0 __asm("a0") = args;
    register struct Library *a6 __asm("a6") = PowerPCBase;

    if (wait)
        __asm volatile("jsr a6@(-36:W)" /* WaitForPPC() */
                       : "=r"(d0), "+r"(a0) : "r"(a6) : "d1", "a1", "cc", "memory");
    else
        __asm volatile("jsr a6@(-30:W)" /* RunPPC() */
                       : "=r"(d0), "+r"(a0) : "r"(a6) : "d1", "a1", "cc", "memory");
    return d0;
}

static void check(const char *what, ULONG got, ULONG expected)
{
    if (got == expected) {
        Printf("PPCPROBE %s: PASS\n", (LONG)what);
    } else {
        failures++;
        Printf("PPCPROBE %s: FAIL: $%08lx and not $%08lx\n", (LONG)what, got, expected);
    }
}

/* In the code hunk, as it is `const`, where the 68k's compiler aligns to 2 bytes only. */
#define PPC_CODE static const ULONG __attribute__((aligned(4)))

/* r3 * r4 + r5 - r6 */
PPC_CODE ppc_arithmetic[] = {
    0x7C6321D6, /* mullw r3,r3,r4 */
    0x7C632A14, /* add   r3,r3,r5 */
    0x7C661850, /* subf  r3,r6,r3 */
    0x4E800020, /* blr            */
};

/* f1 * f2 */
PPC_CODE ppc_float[] = {
    0xFC2100B2, /* fmul  f1,f1,f2 */
    0x4E800020, /* blr            */
};

/* Copies r5 longwords from r3 to r4, each inverted. Their sum. */
PPC_CODE ppc_copy[] = {
    0x7CA903A6, /*       mtctr r5       */
    0x38C00000, /*       li    r6,0     */
    0x80E30000, /* loop: lwz   r7,0(r3) */
    0x38630004, /*       addi  r3,r3,4  */
    0x7CC63A14, /*       add   r6,r6,r7 */
    0x7CE738F8, /*       not   r7,r7    */
    0x90E40000, /*       stw   r7,0(r4) */
    0x38840004, /*       addi  r4,r4,4  */
    0x4200FFE8, /*       bdnz  loop     */
    0x7CC33378, /*       mr    r3,r6    */
    0x4E800020, /*       blr            */
};

/* Sets 4(r3), then waits for 0(r3) to be set, but looks no more than r4 times. What was there. */
PPC_CODE ppc_wait[] = {
    0x38C00001, /*       li    r6,1     */
    0x90C30004, /*       stw   r6,4(r3) */
    0x7C8903A6, /*       mtctr r4       */
    0x80A30000, /* loop: lwz   r5,0(r3) */
    0x2C050000, /*       cmpwi r5,0     */
    0x4082000C, /*       bne   out      */
    0x4200FFF4, /*       bdnz  loop     */
    0x38A00000, /*       li    r5,0     */
    0x7CA32B78, /* out:  mr    r3,r5    */
    0x4E800020, /*       blr            */
};

/* r3 = times, r4 = struct Args of the 68k function, r5 = powerpc.library: calls Run68K that many
 * times. The statuses, or'ed. r22 is 0. */
PPC_CODE ppc_run68k[] = {
    0x7C0802A6, /*       mflr   r0         */
    0x90010008, /*       stw    r0,8(r1)   */
    0x9421FFA0, /*       stwu   r1,-96(r1) */
    0xBEC10038, /*       stmw   r22,56(r1) */
    0x7C7F1B78, /*       mr     r31,r3     */
    0x7C9E2378, /*       mr     r30,r4     */
    0x7CBD2B78, /*       mr     r29,r5     */
    0x3B400000, /*       li     r26,0      */
    0x7FA3EB78, /* loop: mr     r3,r29     */
    0x7FC4F378, /*       mr     r4,r30     */
    0x801DFED6, /*       lwz    r0,-298(r29) */
    0x7C0803A6, /*       mtlr   r0         */
    0x4E800021, /*       blrl              */
    0x7F5A1B78, /*       or     r26,r26,r3 */
    0x37FFFFFF, /*       addic. r31,r31,-1 */
    0x4082FFE4, /*       bne    loop       */
    0x7F43D378, /*       mr     r3,r26     */
    0xBAC10038, /*       lmw    r22,56(r1) */
    0x38210060, /*       addi   r1,r1,96   */
    0x80010008, /*       lwz    r0,8(r1)   */
    0x7C0803A6, /*       mtlr   r0         */
    0x4E800020, /*       blr               */
};

/* What Run68K calls. Its result is the next call's argument, as both are in the same Args. */
static volatile ULONG called;
static ULONG triple(ULONG value __asm("d0"))
{
    called++;
    return value * 3;
}

#define LONGS 65536
#define CALLS 1000

static void clear(struct Args *args, const APTR code)
{
    UBYTE *at = (UBYTE *)args;
    ULONG i;

    for (i = 0; i < sizeof(*args); i++)
        at[i] = 0;
    args->code = code;
}

static void probe(struct Args *args, struct Args *back, ULONG *from, ULONG *to,
                  volatile ULONG *flags)
{
    ULONG i, sum = 0, wrong = 0, expected = 1;

    clear(args, (APTR)ppc_arithmetic);
    args->regs[0] = 1234;
    args->regs[1] = 5678;
    args->regs[8] = 90;
    args->regs[9] = 1000000;
    check("RunPPC", (ULONG)call_args(args, 0), 0);
    check("numbers there and back", args->regs[0], 1234 * 5678 + 90 - 1000000);

    clear(args, (APTR)ppc_float);
    args->fregs[0] = 1.5;
    args->fregs[1] = -2.25;
    check("RunPPC with floating point", (ULONG)call_args(args, 0), 0);
    check("its product", args->fregs[0] == -3.375, 1);

    for (i = 0; i < LONGS; i++) {
        from[i] = i * 0x9E3779B9UL;
        sum += from[i];
    }
    clear(args, (APTR)ppc_copy);
    args->regs[0] = (ULONG)from;
    args->regs[1] = (ULONG)to;
    args->regs[8] = LONGS;
    check("RunPPC on 256 KB", (ULONG)call_args(args, 0), 0);
    check("what the PowerPC read", args->regs[0], sum);
    for (i = 0; i < LONGS; i++)
        if (to[i] != ~from[i])
            wrong++;
    check("what the 68k reads of it, wrong", wrong, 0);

    clear(back, (APTR)triple);
    back->regs[0] = 1;
    clear(args, (APTR)ppc_run68k);
    args->regs[0] = CALLS;
    args->regs[1] = (ULONG)back;
    args->regs[8] = (ULONG)PowerPCBase;
    check("RunPPC that calls Run68K", (ULONG)call_args(args, 0), 0);
    check("Run68K's statuses", args->regs[0], 0);
    check("calls of the 68k function", called, CALLS);
    for (i = 0; i < CALLS; i++)
        expected *= 3;
    check("what went back and forth", back->regs[0], expected);

    /* Both at once: neither gets on without the other. */
    flags[0] = flags[1] = 0;
    clear(args, (APTR)ppc_wait);
    args->flags = PPF_ASYNC;
    args->regs[0] = (ULONG)flags;
    args->regs[1] = 2000000000;
    check("RunPPC, asynchronous", (ULONG)call_args(args, 0), 0);
    for (i = 0; i < 100 && !flags[1]; i++)
        Delay(1);
    check("it runs beside the 68k", flags[1], 1);
    flags[0] = 0x5A;
    check("WaitForPPC", (ULONG)call_args(args, 1), 0);
    check("it saw what the 68k wrote", args->regs[0], 0x5A);
}

int main(void)
{
    struct Args *args, *back;
    ULONG *from, *to, *flags;

    if (!(PowerPCBase = OpenLibrary((CONST_STRPTR)"powerpc.library", 15))) {
        Printf("PPCPROBE result: NO powerpc.library 15\n");
        return 20;
    }
    args = AllocVec(sizeof(*args), MEMF_PUBLIC);
    back = AllocVec(sizeof(*back), MEMF_PUBLIC);
    from = AllocVec(LONGS * 4, MEMF_PUBLIC);
    to = AllocVec(LONGS * 4, MEMF_PUBLIC);
    flags = AllocVec(8, MEMF_PUBLIC);
    if (args && back && from && to && flags) {
        probe(args, back, from, to, flags);
    } else {
        Printf("PPCPROBE: out of memory\n");
        failures++;
    }
    FreeVec(flags);
    FreeVec(to);
    FreeVec(from);
    FreeVec(back);
    FreeVec(args);
    CloseLibrary(PowerPCBase);
    if (failures)
        Printf("PPCPROBE result: %ld FAILED\n", failures);
    else
        Printf("PPCPROBE result: ALL PASS\n");
    return failures ? 10 : 0;
}
