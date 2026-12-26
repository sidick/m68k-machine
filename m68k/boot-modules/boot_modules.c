/*
 * boot_modules.c -- starts the 68k drivers that the host put on the pcibridge
 * board, before DOS (docs/boot-modules.md).
 *
 * The board ROM (m68k/pcie-library/pcie-diagrom.s) runs this once, after
 * pcie.library has started, and frees it when it returns. The drivers are ordinary
 * files, as they would be in DEVS:. DOS, and so LoadSeg(), is not there yet.
 *
 * Written from the hunk format as Commodore documented it. ROM-safe: no writable
 * statics.
 */

#include <exec/types.h>
#include <exec/execbase.h>
#include <exec/memory.h>
#include <exec/resident.h>
#include <dos/doshunks.h>
#include <libraries/configvars.h>
#include <proto/exec.h>
#include <proto/expansion.h>
#include <stdarg.h>

#include "pcie_card.h"
#include "boot_modules.h"

#undef SysBase
#define SysBase (*(struct ExecBase **)4UL)

#define MAX_HUNKS 32
#define SIZE_MASK 0x3FFFFFFFUL /* the two bits above say which memory */

static const char mod_name[] = "boot.modules";
static const char mod_id[] = "boot.modules 1.0 (25.12.2026) m68k-machine\r\n";

extern void mod_putch(void);
static APTR mod_init(void);

const struct Resident mod_resident = {
    RTC_MATCHWORD, (struct Resident *)&mod_resident, (APTR)(&mod_resident + 1),
    RTF_COLDSTART, 1, NT_UNKNOWN, 0, (char *)mod_name, (char *)mod_id, (APTR)mod_init
};

static void say(const char *fmt, ...)
{
    va_list ap;

    va_start(ap, fmt);
    RawDoFmt((CONST_STRPTR)fmt, (APTR)ap, (void (*)())mod_putch, NULL);
    va_end(ap);
}

/* A file on the board. Reading past the end gives 0 and marks it bad. */
struct File {
    const UBYTE *data;
    ULONG size, at;
    BOOL bad;
};

static ULONG get(struct File *f, ULONG bytes)
{
    ULONG v = 0;

    if (f->bad || bytes > f->size - f->at) {
        f->bad = TRUE;
        return 0;
    }
    while (bytes--)
        v = v << 8 | f->data[f->at++];
    return v;
}

static void skip_longs(struct File *f, ULONG longs)
{
    if (f->bad || longs > (f->size - f->at) / 4)
        f->bad = TRUE;
    else
        f->at += longs * 4;
}

/* All of a file's hunks, one after the other in one piece of memory. */
struct Image {
    UBYTE *mem;
    ULONG size, hunks;
    ULONG start[MAX_HUNKS + 1]; /* of each, and the end of the last */
};

/* Apply one table: groups of count, target hunk, offsets; a count of 0 ends it.
 * `relative`: the longword is to be the distance from itself. */
static BOOL relocate(struct File *f, const struct Image *im, ULONG hunk, ULONG width,
                     BOOL relative)
{
    ULONG begin = f->at, size = im->start[hunk + 1] - im->start[hunk];

    for (;;) {
        ULONG count = get(f, width), target;

        if (!count)
            break;
        target = get(f, width);
        if (f->bad || target >= im->hunks)
            return FALSE;
        while (count--) {
            ULONG at = get(f, width), *where;

            if (f->bad || (at & 1) || size < 4 || at > size - 4)
                return FALSE;
            where = (ULONG *)(im->mem + im->start[hunk] + at);
            *where += (ULONG)im->mem + im->start[target] - (relative ? (ULONG)where : 0);
        }
    }
    if ((f->at - begin) & 2)
        get(f, 2); /* the short form is padded to a longword */
    return !f->bad;
}

/* Load a file. Returns what is wrong with it, or NULL. Memory is the caller's to free. */
static const char *load(struct File *f, struct Image *im)
{
    ULONG i, first, last, hunk = 0;
    BOOL filled = FALSE;

    im->mem = NULL;
    im->size = 0;
    if (get(f, 4) != HUNK_HEADER)
        return "not a program file";
    if (get(f, 4))
        return "it wants resident libraries";
    im->hunks = get(f, 4);
    first = get(f, 4);
    last = get(f, 4);
    if (f->bad || first || !im->hunks || last != im->hunks - 1)
        return "its header is wrong, or it has overlays";
    if (im->hunks > MAX_HUNKS)
        return "too many hunks";
    for (i = 0; i < im->hunks; i++) {
        ULONG size = get(f, 4);

        if ((size & ~SIZE_MASK) == HUNKF_CHIP || (size & ~SIZE_MASK) == ~SIZE_MASK)
            return "it wants a special kind of memory";
        size &= SIZE_MASK;
        if (f->bad || size > BOOTMOD_MAX_IMAGE / 4 || im->size + size * 4 > BOOTMOD_MAX_IMAGE)
            return "its header is wrong, or it is too big";
        im->start[i] = im->size;
        im->size += size * 4;
    }
    im->start[i] = im->size;
    if (!im->size)
        return "it is empty";
    im->mem = AllocMem(im->size, MEMF_PUBLIC | MEMF_CLEAR);
    if (!im->mem)
        return "out of memory";

    while (hunk < im->hunks) {
        ULONG type = get(f, 4) & SIZE_MASK, longs;

        if (f->bad)
            return "it ends too early";
        switch (type) {
        case HUNK_CODE:
        case HUNK_DATA:
        case HUNK_BSS:
            longs = get(f, 4) & SIZE_MASK;
            if (f->bad || filled || longs > (im->start[hunk + 1] - im->start[hunk]) / 4)
                return "a hunk is bigger than its header says";
            filled = TRUE;
            if (type != HUNK_BSS) {
                const UBYTE *from = f->data + f->at;

                skip_longs(f, longs);
                if (f->bad)
                    return "it ends too early";
                CopyMem((APTR)from, im->mem + im->start[hunk], longs * 4);
            }
            break;
        case HUNK_RELOC32:
            if (!filled || !relocate(f, im, hunk, 4, FALSE))
                return "a relocation is wrong";
            break;
        case HUNK_RELOC32SHORT:
        case HUNK_DREL32: /* the same, as V37's linkers wrote it */
        case HUNK_RELRELOC32: /* documented as 32 bits wide; LoadSeg() reads 16 */
            if (!filled || !relocate(f, im, hunk, 2, type == HUNK_RELRELOC32))
                return "a relocation is wrong";
            break;
        case HUNK_SYMBOL:
            while ((longs = get(f, 4)) != 0)
                skip_longs(f, (longs & 0xFFFFFF) + 1);
            break;
        case HUNK_NAME:
        case HUNK_DEBUG:
            skip_longs(f, get(f, 4));
            break;
        case HUNK_END:
            if (!filled)
                return "a hunk is missing";
            hunk++;
            filled = FALSE;
            break;
        default:
            if (!(type & HUNKF_ADVISORY))
                return "it has a hunk of an unknown type";
            skip_longs(f, get(f, 4)); /* which says that this is all right */
        }
    }
    return NULL;
}

static struct Resident *find_resident(const struct Image *im)
{
    ULONG at;

    if (im->size < sizeof(struct Resident))
        return NULL;
    for (at = 0; at <= im->size - sizeof(struct Resident); at += 2) {
        struct Resident *r = (struct Resident *)(im->mem + at);

        if (r->rt_MatchWord == RTC_MATCHWORD && r->rt_MatchTag == r)
            return r;
    }
    return NULL;
}

static void start(struct Library *ExpansionBase, const struct ConfigDev *board,
                  struct File *f, const char *name)
{
    struct Image im;
    const char *wrong = load(f, &im);
    struct Resident *resident = NULL;
    struct ConfigDev *cd = NULL;

    if (!wrong && !(resident = find_resident(&im)))
        wrong = "it has no Resident";
    if (!wrong && (resident->rt_Flags & RTF_AFTERDOS))
        wrong = "it is for after DOS has started";
    if (!wrong && !(cd = AllocMem(sizeof(*cd), MEMF_PUBLIC | MEMF_CLEAR)))
        wrong = "out of memory";
    if (!wrong) {
        struct CurrentBinding old, binding = {0};
        APTR base;

        /* A driver in a ROM finds the board that it is on, by its own address, and
         * gives that to AddBootNode(). Strap boots only through a board's DiagArea.
         * So the driver gets this board, but with itself for the memory. The system's
         * list of boards does not have it. */
        CopyMem((APTR)board, cd, sizeof(*cd));
        cd->cd_Node.ln_Succ = cd->cd_Node.ln_Pred = NULL;
        cd->cd_Flags = 0;
        cd->cd_BoardAddr = im.mem;
        cd->cd_BoardSize = im.size;
        cd->cd_Driver = NULL;
        cd->cd_NextCD = NULL;
        CacheClearU();
        say("boot.modules: %s: %ld bytes at $%08lx, starting\n", name, im.size, (ULONG)im.mem);
        GetCurrentBinding(&old, sizeof(old));
        binding.cb_ConfigDev = cd;
        SetCurrentBinding(&binding, sizeof(binding));
        base = InitResident(resident, 0);
        SetCurrentBinding(&old, sizeof(old));
        if (base) {
            say("boot.modules: %s: started\n", name);
            return; /* it stays, and so does its board */
        }
        /* An init of its own that returns 0 may still have left something behind that
         * is in use, such as an interrupt server. With RTF_AUTOINIT exec has made nothing. */
        if (!(resident->rt_Flags & RTF_AUTOINIT)) {
            say("boot.modules: %s: its init returned 0, so it may not have started\n", name);
            return;
        }
        wrong = "it declined to start";
    }
    say("boot.modules: %s: NOT started: %s\n", name, wrong);
    if (cd)
        FreeMem(cd, sizeof(*cd));
    if (im.mem)
        FreeMem(im.mem, im.size);
}

static APTR mod_init(void)
{
    struct Library *ExpansionBase = OpenLibrary((CONST_STRPTR)"expansion.library", 36);
    struct ConfigDev *board;
    const UBYTE *store;
    ULONG i, count;

    if (!ExpansionBase)
        return NULL;
    board = FindConfigDev(NULL, PCIBRIDGE_MANUFACTURER, PCIE_PRODUCT);
    if (board) {
        store = (const UBYTE *)board->cd_BoardAddr + BOOTMOD_STORE;
        count = ((const ULONG *)store)[0] == BOOTMOD_MAGIC ? ((const ULONG *)store)[1] : 0;
        if (count > (BOOTMOD_STORE_BYTES - 8) / sizeof(struct BootModEntry)) {
            say("boot.modules: NONE started: the host's table is wrong\n");
            count = 0;
        }
        for (i = 0; i < count; i++) {
            const struct BootModEntry *e = (const struct BootModEntry *)(store + 8) + i;
            struct File f = {0};
            char name[BOOTMOD_NAME];

            CopyMem((APTR)e->name, name, sizeof(name));
            name[sizeof(name) - 1] = 0;
            if (e->offset > BOOTMOD_STORE_BYTES || e->size > BOOTMOD_STORE_BYTES - e->offset) {
                say("boot.modules: %s: NOT started: the host's table is wrong\n", name);
                continue;
            }
            f.data = store + e->offset;
            f.size = e->size;
            start(ExpansionBase, board, &f, name);
        }
    }
    CloseLibrary(ExpansionBase);
    return NULL; /* done: the caller frees this code */
}
