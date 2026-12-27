/* SPDX-License-Identifier: MIT
 *
 * dtprobe.c -- DTProbe: walks devicetree.resource on real Kickstart and
 * checks it against facts the guest learns by OTHER means (GitHub issue
 * #19, docs/devicetree-resource.md section 4):
 *
 *   - chip RAM from exec's own MaxLocMem, fast RAM from its AUTOCONFIG
 *     ConfigDev -- so a tree that merely agrees with itself cannot pass;
 *   - the CPU from exec's AttnFlags;
 *   - the pcibridge node from the bridge's raw registers (window, DMA map);
 *   - the timer (docs/timer.md) against the E clock of timer.device.
 *
 * It also pins the ABI semantics clients rely on (absolute paths only,
 * name@unit matching, NULL-argument behaviour, parent chain), and the
 * public structure layout (section 2a) that clients such as Emu68's
 * ListDeviceTree walk without calling anything. Every line
 * starts "DTPROBE "; one verdict at the end. Printed through KPrintF.
 */

#include <exec/types.h>
#include <exec/execbase.h>
#include <exec/memory.h>
#include <libraries/configvars.h>
#include <devices/timer.h>
#include <dos/dos.h>
#include <proto/dos.h>
#include <proto/exec.h>
#include <proto/expansion.h>
#include <proto/timer.h>
#include <clib/debug_protos.h>

#include "dt_card.h"
#include "pcibridge_card.h"
#include "inline/devicetree.h"

struct ExpansionBase *ExpansionBase;
struct Device *TimerBase;
APTR DeviceTreeBase;

static LONG g_all_pass = 1;

static void check(CONST_STRPTR name, ULONG expected, ULONG got)
{
    BOOL pass = (expected == got);

    if (!pass)
        g_all_pass = 0;
    KPrintF((CONST_STRPTR)"DTPROBE %s: expected $%08lx got $%08lx %s\n", name,
            expected, got, pass ? (CONST_STRPTR)"PASS" : (CONST_STRPTR)"FAIL");
}

static BOOL streq(const char *a, const char *b)
{
    while (*a && *a == *b) {
        a++;
        b++;
    }
    return *a == 0 && *b == 0;
}

static ULONG cell(APTR prop, ULONG i)
{
    const ULONG *v = (const ULONG *)DT_GetPropValue(prop);

    return v ? v[i] : 0xDEADDEADUL;
}

static ULONG cells_of(APTR prop)
{
    return DT_GetPropLen(prop) / 4;
}

static void print_tree(APTR key, int depth)
{
    APTR p, c;

    KPrintF((CONST_STRPTR)"DTPROBE tree %ld %s\n", (LONG)depth,
            (CONST_STRPTR)DT_GetKeyName(key));
    for (p = DT_GetProperty(key, NULL); p; p = DT_GetProperty(key, p))
        KPrintF((CONST_STRPTR)"DTPROBE tree %ld   .%s (%ld bytes)\n",
                (LONG)depth, (CONST_STRPTR)DT_GetPropName(p),
                (LONG)DT_GetPropLen(p));
    for (c = DT_GetChild(key, NULL); c; c = DT_GetChild(key, c))
        print_tree(c, depth + 1);
}

/* The section 2a layout, read by raw offset (not through any structure
 * of the resource's own), against what the calls say, for this node, its
 * properties and everything below it. Returns the number of disagreements
 * and counts what it visited. */
#define FIELD(p, off) (*(APTR *)((UBYTE *)(p) + (off)))

static ULONG layout_mismatches(APTR node, APTR parent, ULONG *nodes, ULONG *props)
{
    ULONG bad = 0;
    APTR p, c;

    (*nodes)++;
    bad += FIELD(node, DT_NODE_NEXT) != (parent ? DT_GetChild(parent, node) : NULL);
    bad += FIELD(node, DT_NODE_PARENT) != DT_GetParent(node);
    bad += FIELD(node, DT_NODE_NAME) != (APTR)DT_GetKeyName(node);
    bad += FIELD(node, DT_NODE_CHILD) != DT_GetChild(node, NULL);
    bad += FIELD(node, DT_NODE_PROPS) != DT_GetProperty(node, NULL);
    for (p = DT_GetProperty(node, NULL); p; p = DT_GetProperty(node, p)) {
        (*props)++;
        bad += FIELD(p, DT_PROP_NEXT) != DT_GetProperty(node, p);
        bad += FIELD(p, DT_PROP_NAME) != (APTR)DT_GetPropName(p);
        bad += (ULONG)FIELD(p, DT_PROP_LEN) != DT_GetPropLen(p);
        bad += FIELD(p, DT_PROP_VALUE) != (APTR)DT_GetPropValue(p);
    }
    for (c = DT_GetChild(node, NULL); c; c = DT_GetChild(node, c))
        bad += layout_mismatches(c, node, nodes, props);
    return bad;
}

static ULONG count_children(APTR key)
{
    ULONG n = 0;
    APTR c;

    for (c = DT_GetChild(key, NULL); c; c = DT_GetChild(key, c))
        n++;
    return n;
}

/* Whether a compatible property, a list of strings, has the name. */
static BOOL is_compatible(APTR prop, const char *name)
{
    const char *at = (const char *)DT_GetPropValue(prop);
    const char *end = at + DT_GetPropLen(prop);

    for (; at && at < end; at++) {
        if (streq(at, name))
            return TRUE;
        while (at < end && *at)
            at++;
    }
    return FALSE;
}

/* The timer's registers are little-endian. */
static ULONG le32(const volatile UBYTE *at)
{
    ULONG v = *(const volatile ULONG *)at;

    return v << 24 | (v & 0xFF00) << 8 | (v >> 8 & 0xFF00) | v >> 24;
}

/* As a driver of the Emu68 family finds it, then a second of it against the E clock. */
static void check_timer(void)
{
    APTR emu68 = DT_OpenKey("/emu68"), timer = DT_OpenKey("/timer");
    APTR guest = emu68 ? DT_FindProperty(emu68, "guest-ranges") : NULL;
    APTR compatible = timer ? DT_FindProperty(timer, "compatible") : NULL;
    APTR reg = timer ? DT_FindProperty(timer, "reg") : NULL;
    const volatile UBYTE *at = reg ? (const volatile UBYTE *)cell(reg, 0) : NULL;
    static struct timerequest request;
    struct EClockVal from, to;
    ULONG count, period, rate, clocks, expected, off;

    check((CONST_STRPTR)"/emu68 says that addresses are the guest's", 1,
          guest && cell(guest, 0) == 1);
    check((CONST_STRPTR)"the timer is found as an HPET", 1,
          compatible && is_compatible(compatible, "intel,ce4100-hpet"));
    if (!at)
        return;
    period = le32(at + 4);
    check((CONST_STRPTR)"it counts in 64 bits, and runs", 1,
          (le32(at) & 1UL << 13) && (le32(at + 0x10) & 1));
    check((CONST_STRPTR)"its period is one an HPET may have", 1,
          period != 0 && period <= 100000000UL);
    if (OpenDevice((CONST_STRPTR)TIMERNAME, UNIT_ECLOCK, (struct IORequest *)&request, 0)) {
        check((CONST_STRPTR)"timer.device opens", 1, 0);
        return;
    }
    TimerBase = request.tr_node.io_Device;
    Forbid();
    rate = ReadEClock(&from);
    count = le32(at + 0xF0);
    Permit();
    Delay(50);
    Forbid();
    ReadEClock(&to);
    count = le32(at + 0xF0) - count;
    Permit();
    CloseDevice((struct IORequest *)&request);

    /* Counts per E clock, from the two rates; then both in counts. */
    clocks = to.ev_lo - from.ev_lo;
    expected = clocks * ((1000000000UL / (period / 1000) * 1000 + rate / 2) / rate);
    off = count > expected ? count - expected : expected - count;
    KPrintF((CONST_STRPTR)"DTPROBE timer at $%08lx: %ld counts of %ld fs in %ld E clocks\n",
            (ULONG)at, count, period, clocks);
    check((CONST_STRPTR)"the timer goes as fast as the E clock", 1,
          clocks > rate / 2 && off < expected / 1000);
}

int main(void)
{
    struct ExecBase *sys = *(struct ExecBase **)4UL;
    struct ConfigDev *cd;
    struct Library *res;
    APTR root, cpus, cpu, mem0, chosen, p;
    ULONG expect_cpu;
    const char *want_cpu;

    KPrintF((CONST_STRPTR)"DTPROBE start\n");

    res = (struct Library *)OpenResource((CONST_STRPTR)"devicetree.resource");
    if (!res) {
        KPrintF((CONST_STRPTR)"DTPROBE openresource: FAIL devicetree.resource "
                "is not present\nDTPROBE result: FAIL\n");
        return RETURN_FAIL;
    }
    DeviceTreeBase = res;
    check((CONST_STRPTR)"resource node type (NT_RESOURCE=8)", 8,
          res->lib_Node.ln_Type);
    check((CONST_STRPTR)"resource version", 1, res->lib_Version);
    /* 11 vectors of 6 bytes; exec rounds the area up to a longword. */
    check((CONST_STRPTR)"vector table length (NegSize 66..68)", 1,
          res->lib_NegSize >= 66 && res->lib_NegSize <= 68);

    root = DT_OpenKey("/");
    check((CONST_STRPTR)"root opens", 1, root != NULL);
    check((CONST_STRPTR)"root has no parent", 1, DT_GetParent(root) == NULL);
    check((CONST_STRPTR)"GetParent(NULL) is the root", 1,
          DT_GetParent(NULL) == root);
    check((CONST_STRPTR)"GetKeyName(NULL) is \"(null)\"", 1,
          streq((const char *)DT_GetKeyName(NULL), "(null)"));
    check((CONST_STRPTR)"GetPropLen(NULL) is 0", 0, DT_GetPropLen(NULL));
    check((CONST_STRPTR)"GetPropValue(NULL) is NULL", 1,
          DT_GetPropValue(NULL) == NULL);
    check((CONST_STRPTR)"FindProperty(NULL,..) is NULL", 1,
          DT_FindProperty(NULL, "model") == NULL);
    check((CONST_STRPTR)"GetPropName(NULL) is \"(null)\"", 1,
          streq((const char *)DT_GetPropName(NULL), "(null)"));

    /* ---- path rules --------------------------------------------------- */
    check((CONST_STRPTR)"relative path is refused", 1,
          DT_OpenKey("memory") == NULL);
    check((CONST_STRPTR)"unknown node is NULL", 1,
          DT_OpenKey("/nonesuch") == NULL);
    check((CONST_STRPTR)"unknown deep node is NULL", 1,
          DT_OpenKey("/cpus/nonesuch/x") == NULL);

    /* ---- root properties --------------------------------------------- */
    p = DT_FindProperty(root, "model");
    check((CONST_STRPTR)"/model", 1,
          p && streq((const char *)DT_GetPropValue(p), "m68k-machine"));
    p = DT_FindProperty(root, "compatible");
    check((CONST_STRPTR)"/compatible", 1,
          p && streq((const char *)DT_GetPropValue(p), "m68k-machine,amiga"));
    p = DT_FindProperty(root, "#address-cells");
    check((CONST_STRPTR)"/#address-cells", 1, p && cells_of(p) == 1 && cell(p, 0) == 1);
    check((CONST_STRPTR)"no such property is NULL", 1,
          DT_FindProperty(root, "nonesuch") == NULL);

    /* ---- cpu: from exec's AttnFlags ------------------------------------ */
    cpus = DT_OpenKey("/cpus");
    cpu = DT_OpenKey("/cpus/cpu");
    check((CONST_STRPTR)"/cpus opens", 1, cpus != NULL);
    check((CONST_STRPTR)"/cpus/cpu opens by its bare name (cpu@0)", 1,
          cpu != NULL);
    check((CONST_STRPTR)"/cpus/cpu@0 opens by its full name", 1,
          DT_OpenKey("/cpus/cpu@0") == cpu);
    check((CONST_STRPTR)"cpu's parent is /cpus", 1, DT_GetParent(cpu) == cpus);
    want_cpu = (sys->AttnFlags & AFF_68060) ? "motorola,mc68060"
             : (sys->AttnFlags & AFF_68040) ? "motorola,mc68040"
             : (sys->AttnFlags & AFF_68030) ? "motorola,mc68030"
             : (sys->AttnFlags & AFF_68020) ? "motorola,mc68020"
             : "motorola,mc68000";
    p = DT_FindProperty(cpu, "compatible");
    check((CONST_STRPTR)"cpu compatible matches exec's AttnFlags", 1,
          p && streq((const char *)DT_GetPropValue(p), want_cpu));
    p = DT_FindProperty(cpu, "device_type");
    check((CONST_STRPTR)"cpu device_type", 1,
          p && streq((const char *)DT_GetPropValue(p), "cpu"));
    /* inherited from /cpus via the parent chain */
    p = DT_FindPropertyRecursive(cpu, "#address-cells");
    check((CONST_STRPTR)"FindPropertyRecursive finds /cpus' #address-cells",
          1, p && cell(p, 0) == 1);
    p = DT_FindPropertyRecursive(cpu, "model");
    check((CONST_STRPTR)"FindPropertyRecursive reaches the root's model", 1,
          p && streq((const char *)DT_GetPropValue(p), "m68k-machine"));
    check((CONST_STRPTR)"FindProperty (non-recursive) does not", 1,
          DT_FindProperty(cpu, "model") == NULL);

    /* ---- memory: chip from MaxLocMem, fast from its ConfigDev ----------- */
    mem0 = DT_OpenKey("/memory@0");
    check((CONST_STRPTR)"/memory@0 (chip RAM) opens", 1, mem0 != NULL);
    p = DT_FindProperty(mem0, "reg");
    check((CONST_STRPTR)"chip RAM base", 0, p ? cell(p, 0) : 0xBAD);
    check((CONST_STRPTR)"chip RAM size == exec's MaxLocMem",
          (ULONG)sys->MaxLocMem, p ? cell(p, 1) : 0xBAD);
    p = DT_FindProperty(mem0, "device_type");
    check((CONST_STRPTR)"memory device_type", 1,
          p && streq((const char *)DT_GetPropValue(p), "memory"));

    ExpansionBase = (struct ExpansionBase *)OpenLibrary((CONST_STRPTR)"expansion.library", 36);
    cd = ExpansionBase
         ? FindConfigDev(NULL, 0x07DB, 2 /* fastram product */) : NULL;
    if (cd) {
        APTR fast = NULL, c;

        for (c = DT_GetChild(root, NULL); c; c = DT_GetChild(root, c)) {
            APTR r = DT_FindProperty(c, "reg");
            APTR dt = DT_FindProperty(c, "device_type");

            if (r && dt && streq((const char *)DT_GetPropValue(dt), "memory") &&
                cell(r, 0) == (ULONG)cd->cd_BoardAddr)
                fast = c;
        }
        check((CONST_STRPTR)"a memory node sits at the fast-RAM board's AUTOCONFIG base",
              1, fast != NULL);
        if (fast) {
            p = DT_FindProperty(fast, "reg");
            check((CONST_STRPTR)"fast RAM size == its ConfigDev cd_BoardSize",
                  (ULONG)cd->cd_BoardSize, p ? cell(p, 1) : 0xBAD);
        }
    } else {
        KPrintF((CONST_STRPTR)"DTPROBE fast RAM: none attached; skipped\n");
    }

    chosen = DT_OpenKey("/chosen");
    check((CONST_STRPTR)"/chosen exists and is empty", 1,
          chosen && DT_GetProperty(chosen, NULL) == NULL &&
          DT_GetChild(chosen, NULL) == NULL);

    /* ---- the pcibridge node: from the bridge's own raw registers ------- */
    {
        struct ConfigDev *br = NULL;
        APTR pci = DT_OpenKey("/pci");
        UWORD prod;

        for (prod = 6; prod <= 7 && !br; prod++)
            if (ExpansionBase)
                br = FindConfigDev(NULL, 0x07DB, prod);
        check((CONST_STRPTR)"/pci present iff a pcibridge is attached",
              br != NULL, pci != NULL);
        if (br && pci) {
            volatile UBYTE *regs = (volatile UBYTE *)br->cd_BoardAddr;
            ULONG features = *(volatile ULONG *)(regs + PCIB_FEATURES);
            ULONG n = *(volatile ULONG *)(regs + PCIB_DMA_COUNT);
            APTR ranges = DT_FindProperty(pci, "ranges");
            APTR dma = DT_FindProperty(pci, "dma-ranges");

            KPrintF((CONST_STRPTR)"DTPROBE bridge: features $%02lx, %ld DMA region(s)\n",
                    features, (LONG)n);
            if (features & PCIB_FEAT_HOST_WINDOW) {
                check((CONST_STRPTR)"/pci ranges window base == WINDOW_BASE",
                      *(volatile ULONG *)(regs + PCIB_WINDOW_BASE),
                      ranges ? cell(ranges, 2) : 0xBAD);
                check((CONST_STRPTR)"/pci ranges parent base == child base",
                      ranges ? cell(ranges, 2) : 0xBAD,
                      ranges ? cell(ranges, 3) : 0xBAD2);
                check((CONST_STRPTR)"/pci ranges length == WINDOW_LEN",
                      *(volatile ULONG *)(regs + PCIB_WINDOW_LEN),
                      ranges ? cell(ranges, 5) : 0xBAD);
            } else {
                check((CONST_STRPTR)"/pci has no ranges when the host has no window",
                      1, ranges == NULL);
            }
            check((CONST_STRPTR)"/pci dma-ranges entries == DMA_COUNT", n,
                  dma ? cells_of(dma) / 6 : 0);
            {
                ULONG i;
                for (i = 0; dma && i < n; i++) {
                    volatile ULONG *e = (volatile ULONG *)(regs + PCIB_DMA_TABLE + i * 16);

                    check((CONST_STRPTR)"dma-ranges guest base", e[0], cell(dma, i * 6 + 3));
                    check((CONST_STRPTR)"dma-ranges length", e[1], cell(dma, i * 6 + 5));
                    check((CONST_STRPTR)"dma-ranges bus address (high)", e[2], cell(dma, i * 6 + 1));
                    check((CONST_STRPTR)"dma-ranges bus address (low)", e[3], cell(dma, i * 6 + 2));
                }
            }
        }
    }

    check_timer();

    /* ---- enumeration agrees with itself, and shows the whole tree ------ */
    expect_cpu = 0;
    {
        APTR c;
        for (c = DT_GetChild(root, NULL); c; c = DT_GetChild(root, c))
            if (DT_GetParent(c) == root)
                expect_cpu++;
    }
    check((CONST_STRPTR)"every child of the root reports the root as parent",
          count_children(root), expect_cpu);
    print_tree(root, 0);

    /* ---- the public structures (section 2a) ---------------------------- */
    {
        ULONG nodes = 0, props = 0, bad;
        APTR first_prop = DT_GetProperty(root, NULL);

        const ULONG *tok = (const ULONG *)FIELD(res, DT_BASE_STRUCTS);

        check((CONST_STRPTR)"base +34 is exec's base", 1,
              FIELD(res, DT_BASE_EXEC) == (APTR)sys);
        check((CONST_STRPTR)"base +38 is the root", 1, FIELD(res, DT_BASE_ROOT) == root);
        check((CONST_STRPTR)"base +42 is the \"(null)\" the name calls return", 1,
              FIELD(res, DT_BASE_NULL_NAME) == (APTR)DT_GetKeyName(NULL));
        check((CONST_STRPTR)"the root's name is empty", 1,
              ((const char *)FIELD(root, DT_NODE_NAME))[0] == 0);
        /* The structure block, read raw: NOPs may come first, then the
         * root's BEGIN_NODE, its name (empty, so one padded longword),
         * more NOPs, and its first PROP token, length and name offset.
         * The name offset must land exactly on the first property's name
         * in the strings block, which pins +50. +46 is then pinned by the
         * distance between the two blocks, which must equal the offsets
         * in the header of the blob the card served. Each NOP run is
         * bounded, so a wrong +46 fails a check instead of walking off
         * into memory. */
        {
            struct ConfigDev *dt =
                ExpansionBase ? FindConfigDev(NULL, DTBOARD_MANUFACTURER, DTBOARD_PRODUCT) : NULL;
            const UBYTE *regs = dt ? (const UBYTE *)dt->cd_BoardAddr + DTBOARD_AT : NULL;
            const ULONG *hdr = regs ? (const ULONG *)(regs + *(const ULONG *)(regs + DTB_FDT_OFFSET))
                                    : NULL;
            const UBYTE *structs = (const UBYTE *)FIELD(res, DT_BASE_STRUCTS);
            const UBYTE *strings = (const UBYTE *)FIELD(res, DT_BASE_STRINGS);
            ULONG n = 0;
            BOOL root_ok;

            while (n < 16 && tok[n] == DT_TOK_NOP)
                n++;
            root_ok = tok[n] == DT_TOK_BEGIN_NODE && FIELD(root, DT_NODE_NAME) == (APTR)&tok[n + 1];
            check((CONST_STRPTR)"the structure block holds the root's BEGIN_NODE, then its name", 1,
                  root_ok);
            if (root_ok) {
                n += 2;
                while (n < 32 && tok[n] == DT_TOK_NOP)
                    n++;
                check((CONST_STRPTR)"base +50 is the strings block (the root's first property name offset)",
                      1, first_prop && tok[n] == DT_TOK_PROP &&
                             (const char *)DT_GetPropName(first_prop) ==
                                 (const char *)strings + tok[n + 2]);
            }
            check((CONST_STRPTR)"base +46 is the structure block (blocks as far apart as the served header says)",
                  1, hdr && (LONG)(structs - strings) == (LONG)hdr[2] - (LONG)hdr[3]);
        }
        bad = layout_mismatches(root, NULL, &nodes, &props);
        check((CONST_STRPTR)"node/property fields disagreeing with the calls", 0, bad);
        KPrintF((CONST_STRPTR)"DTPROBE layout walked %ld node(s), %ld propert%s\n",
                (LONG)nodes, (LONG)props, props == 1 ? (CONST_STRPTR)"y" : (CONST_STRPTR)"ies");
    }

    if (ExpansionBase)
        CloseLibrary((struct Library *)ExpansionBase);
    if (g_all_pass) {
        KPrintF((CONST_STRPTR)"DTPROBE result: ALL PASS\n");
        return RETURN_OK;
    }
    KPrintF((CONST_STRPTR)"DTPROBE result: FAIL\n");
    return RETURN_FAIL;
}
