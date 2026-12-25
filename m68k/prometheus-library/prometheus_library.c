/*
 * prometheus_library.c -- prometheus.library: the guest-side
 * Prometheus-compatible PCI bus library for the `pcibridge` Zorro III
 * shim (docs/pcibridge-protocol.md), implementing the Matay Prometheus
 * SDK 3.0 API (docs/pci-library.md; provenance and licensing firewall
 * there in section 1).
 *
 * A standard Exec AUTOINIT disk library (LIBS:prometheus.library),
 * disk-loaded the same way any application's OpenLibary("prometheus.
 * library", ...) call triggers -- unlike m68k/rtgboard-card's .card
 * form (loaded by rtg.library's own two-phase FindCard/InitCard
 * protocol), a disk library's ROMTag init function (LibInit, below) is
 * the ONLY init hook exec calls: there is no separate "FindCard" phase
 * to defer discovery into, so every step docs/pci-library.md section 2
 * describes -- FindConfigDev, protocol-version check, bus enumeration,
 * BAR assignment, aperture programming -- happens inline inside
 * LibInit here. Everything else (the AUTOINIT/Open-Close-Expunge
 * boilerplate, the SysBase-must-be-defined-not-just-declared reasoning,
 * the CardBase-style "SegList is APTR, not BPTR" note, the FindConfigDev
 * claim-by-clearing-CDF_CONFIGME loop) is translated from
 * m68k/rtgboard-card/rtgboard_card.c, which itself translates it from
 * amirfb.card (~/src/amirfb/src/card/amirfb_card.c, BSD 2-Clause, same
 * owner).
 *
 * Register access idiom (docs/pcibridge-protocol.md section 4,
 * pcibridge_card.h's own file-top comment): u32 registers are four
 * big-endian byte lanes, so a plain 68k move.l at a u32 register's base
 * offset is already correct; byte-wide registers respond only at the
 * LOW byte of their 4-byte slot (offset+3).
 */

#include <exec/types.h>
#include <exec/resident.h>
#include <exec/libraries.h>
#include <exec/execbase.h>
#include <exec/memory.h>
#include <exec/interrupts.h>
#include <hardware/intbits.h>
#include <proto/exec.h>
#include <proto/expansion.h>
#include <libraries/configvars.h>
#include <clib/debug_protos.h>
#include <utility/tagitem.h>
#include <clib/utility_protos.h>

#include <libraries/prometheus.h>

#include "pcibridge_card.h"
#include "prometheus_library.h"

/* SysBase/ExpansionBase: <proto/exec.h>/<proto/expansion.h>'s inline
 * call macros only extern-declare these globals, expecting ixemul/
 * libnix startup code to define and set them -- there is none here
 * (-nostdlib, no startup code), so WE must provide the definitions.
 * SysBase is set in LibInit (identical pattern to rtgboard_card.c);
 * ExpansionBase is opened/closed entirely within the FindConfigDev step
 * below (nothing else in this library needs expansion.library). */
struct ExecBase *SysBase;
struct ExpansionBase *ExpansionBase;

/* utility.library: amiga.lib's own NextTagItem (the library-independent
 * "local copy" form used by proto/utility.h and every other library
 * here) turns out, on this toolchain, to still reference UtilityBase
 * (confirmed by the link failure without it) -- so it must be opened
 * and kept open for the library's lifetime, not just borrowed and
 * closed the way expansion.library is in LibInit. Closed in
 * LibExpungeInternal. */
struct Library *UtilityBase;

/* ---- identity ------------------------------------------------------- */

const char LibName[] = "prometheus.library";

/* Contract question decided, not guessed silently: the task brief gave
 * the id-string CONTENT ("prometheus.library 3.4 (25.12.2026)
 * m68k-machine\r\n") without the "$VER: " lead-in, but every sibling
 * library/card in this project (rtgboard_card.c's own LibIdString) and
 * the AmigaOS version-string convention itself (the string `version`
 * greps for) carry that prefix. Added it here rather than deviating
 * from every other id string in the tree. */
static const char LibIdString[] =
    "$VER: prometheus.library 3.4 (25.12.2026) m68k-machine\r\n";

#define LIBVERSION  3
#define LIBREVISION 4   /* written by LibInit; the Resident has no field for it */

/* ---- PCI config-space layout constants used only during LibInit's own
 * enumeration/BAR-assignment walk (not part of the public API, so not
 * in prometheus_library.h) -------------------------------------------- */

#define PCICFG_VENDOR_DEVICE 0x00 /* u32: device<<16 | vendor */
#define PCICFG_COMMAND       0x04 /* u16 */
#define PCICFG_REVISION      0x08 /* u8 */
#define PCICFG_SUBCLASS      0x0A /* u8 */
#define PCICFG_CLASS         0x0B /* u8 */
#define PCICFG_HEADER_TYPE   0x0E /* u8 */
#define PCICFG_SECONDARY_BUS 0x19 /* u8, of a bridge */
#define PCICFG_BAR0          0x10 /* u32, BAR indices 0-5 at +4 each */
#define PCICFG_INT_PIN       0x3D /* u8 */

#define PCI_CMD_IO      0x0001U
#define PCI_CMD_MEMORY  0x0002U
#define PCI_CMD_MASTER  0x0004U
#define PCI_CMD_INTX_DISABLE 0x0400U /* PCI 2.3 */

#define PCI_HEADER_MULTIFUNCTION 0x80U
#define PCI_CLASS_BRIDGE 0x06U

#define PCI_BAR_IO_SPACE     0x1U  /* bit 0 */
#define PCI_BAR_TYPE_SHIFT   1
#define PCI_BAR_TYPE_MASK    0x3U  /* bits 2:1 */
#define PCI_BAR_TYPE_64BIT   0x2U  /* bits 2:1 == 0b10 */

/* ---- the config-cycle helper (docs/pcibridge-protocol.md section 4,
 * the heart of this library) -------------------------------------------
 *
 * One helper doing the exact register sequence the protocol document
 * specifies, wrapped in Disable()/Enable() because the register file
 * (CFG_ADDR/CFG_WIDTH/CFG_OP/CFG_STATUS/CFG_DATA) is shared state: any
 * other task (or this task, reentered) touching the same registers
 * mid-cycle would corrupt both cycles.
 *
 * Returns the decoded VALUE (protocol section 3: "carrying register
 * values... never byte images") -- this is the presentation-neutral
 * form used by every internal caller (enumeration, BAR sizing, COMMAND
 * programming); the Prometheus byte-order presentation the public
 * Prm_ReadConfigX/Prm_WriteConfigX functions expose (docs/pci-
 * library.md section 3) is applied entirely by transforming the OFFSET
 * before it ever reaches here -- this function does not know about it
 * and must not be "tidied" to apply any swap. */
static ULONG cfg_cycle(struct PrometheusBase *base,
                       UBYTE bus, UBYTE dev, UBYTE fn,
                       UWORD offset, UBYTE width, UBYTE op, ULONG wdata)
{
    UBYTE *regs = base->RegisterBase;
    ULONG addr = ((ULONG)bus << 20) | ((ULONG)dev << 15) |
                 ((ULONG)fn << 12) | ((ULONG)offset & 0x0FFFUL);
    UBYTE status;
    ULONG result = 0xFFFFFFFFUL;

    Disable();

    if (op == PCIB_OP_WRITE)
        *(volatile ULONG *)(regs + PCIB_CFG_DATA) = wdata;

    *(volatile ULONG *)(regs + PCIB_CFG_ADDR) = addr;
    *(volatile UBYTE *)(regs + PCIB_CFG_WIDTH + 3) = width;
    *(volatile UBYTE *)(regs + PCIB_CFG_OP + 3) = op;

    status = *(volatile UBYTE *)(regs + PCIB_CFG_STATUS + 3);

    if (status & PCIB_STATUS_REJECTED) {
        /* Should be impossible with valid parameters (docs/pci-
         * library.md section 4) -- every internal call site below
         * constructs bus/dev/fn/offset/width from values this
         * library's own enumeration already validated, and REJECTED
         * only fires for reserved-bit/unknown-op/unknown-width/
         * misalignment mistakes a correct driver never makes. Narrate
         * loudly rather than silently returning a plausible-looking
         * value. */
        KPrintF((CONST_STRPTR)"prometheus.library: CFG_OP REJECTED for "
                "%02lx:%02lx.%lx offset $%03lx width %ld op %ld -- "
                "should be impossible with valid parameters\n",
                (ULONG)bus, (ULONG)dev, (ULONG)fn, (ULONG)offset,
                (ULONG)width, (ULONG)op);
        result = 0xFFFFFFFFUL;
    } else if (op == PCIB_OP_READ) {
        result = *(volatile ULONG *)(regs + PCIB_CFG_DATA);
    }

    /* W1C, ungated (docs/pcibridge-protocol.md section 4). */
    *(volatile UBYTE *)(regs + PCIB_CFG_STATUS + 3) = 0xFF;

    Enable();

    return result;
}

/* ---- LibInit's enumeration + BAR assignment helpers ------------------ */

static ULONG rd_reg(struct PrometheusBase *base, ULONG off)
{
    return *(volatile ULONG *)(base->RegisterBase + off);
}

static void wr_reg(struct PrometheusBase *base, ULONG off, ULONG v)
{
    *(volatile ULONG *)(base->RegisterBase + off) = v;
}

static ULONG fn_cfg(struct PrometheusBase *base, const struct PciFunction *f,
                    UWORD offset, UBYTE width)
{
    return cfg_cycle(base, f->Bus, f->Dev, f->Fn, offset, width,
                     PCIB_OP_READ, 0);
}

static void fn_cfg_w(struct PrometheusBase *base, const struct PciFunction *f,
                     UWORD offset, UBYTE width, ULONG v)
{
    cfg_cycle(base, f->Bus, f->Dev, f->Fn, offset, width, PCIB_OP_WRITE, v);
}

/* What the host has decided about BARs and DMA (docs/pci-library.md section
 * 2a). Every register reads 0 on a bus the host only simulates, and then the
 * library does as it always has. */
static void read_host_layout(struct PrometheusBase *base)
{
    ULONG features = rd_reg(base, PCIB_FEATURES);
    ULONG i, n;

    if (features & PCIB_FEAT_PORTS)
        base->PortCpuBase = (APTR)(base->RegisterBase + PCIB_PORT_OFFSET);

    if (features & (PCIB_FEAT_HOST_WINDOW | PCIB_FEAT_DMA_MAP)) {
        ULONG start = rd_reg(base, PCIB_WINDOW_BASE);
        ULONG len = rd_reg(base, PCIB_WINDOW_LEN);
        ULONG last = start + (len - 1UL);

        /* A real host. Its firmware places BARs; the library would not know
         * what else is at the addresses it chose. */
        if ((features & PCIB_FEAT_HOST_WINDOW) &&
            (features & PCIB_FEAT_BARS_PREASSIGNED) && len != 0 &&
            last >= start) {
            base->WindowBase = start;
            base->WindowLast = last;
            base->HostLayout = TRUE;
        } else {
            KPrintF((CONST_STRPTR)"prometheus.library: a real host that does "
                    "not say where its BARs are (features $%lx, window "
                    "$%08lx+$%08lx) -- none is touched, none can be used\n",
                    features, start, len);
            base->NoPlacement = TRUE;
        }
    }

    if (base->HostLayout) {
        n = (features & PCIB_FEAT_SLICES) ? rd_reg(base, PCIB_SLICE_COUNT) : 0;
        if (n != 0 && n <= PCIB_SLICES_MAX && (n & (n - 1UL)) == 0) {
            base->SliceCount = n;
            base->SliceBytes = PCIB_APERTURE_BYTES / n;
        } else {
            KPrintF((CONST_STRPTR)"prometheus.library: the host placed the "
                    "BARs, but the bridge has no aperture slices to reach "
                    "them by (%ld) -- none can be used\n", (LONG)n);
        }
    }

    base->DmaMapped = (features & PCIB_FEAT_DMA_MAP) != 0;
    if (base->DmaMapped) {
        n = rd_reg(base, PCIB_DMA_COUNT);
        if (n > PCIB_DMA_REGIONS_MAX)
            n = PCIB_DMA_REGIONS_MAX;
        for (i = 0; i < n; i++) {
            ULONG at = PCIB_DMA_TABLE + i * PCIB_DMA_ENTRY_BYTES;
            struct DmaRegion *r = &base->Dma[base->DmaCount];

            r->Guest = rd_reg(base, at);
            r->Len = rd_reg(base, at + 4);
            r->BusHi = rd_reg(base, at + 8);
            r->BusLo = rd_reg(base, at + 12);
            if (r->Len == 0)
                continue;
            base->DmaCount++;
            KPrintF((CONST_STRPTR)"prometheus.library: RAM $%08lx+$%08lx is "
                    "at bus $%08lx:%08lx\n", r->Guest, r->Len, r->BusHi,
                    r->BusLo);
        }
        if (base->DmaCount == 0)
            KPrintF((CONST_STRPTR)"prometheus.library: the host maps DMA but "
                    "names no RAM -- no address will translate\n");
    }

    if (base->HostLayout)
        KPrintF((CONST_STRPTR)"prometheus.library: a real host: BARs stay "
                "where it put them, window $%08lx-$%08lx, %ld aperture "
                "slices\n", base->WindowBase, base->WindowLast,
                (LONG)base->SliceCount);
}

/* Gives a BAR an address in the sliced aperture: in a run of slices that
 * already covers it, or in a new one. FALSE if there is no room. */
static BOOL slice_bar(struct PrometheusBase *base, struct PciFunction *f,
                      int bar)
{
    ULONG lo = f->BarPci[bar], hi = f->BarHi[bar], len = f->BarSize[bar];
    ULONG sb = base->SliceBytes;
    ULONG start, need, s, m;

    if (base->SliceCount == 0 || len > PCIB_APERTURE_BYTES)
        return FALSE;

    for (s = 0; s < base->SliceCount; s++) {
        ULONG room, into;

        if (!base->SliceEnd[s] || base->SliceHi[s] != hi ||
            lo < base->SliceLo[s])
            continue;
        room = (base->SliceEnd[s] - s) * sb;
        into = lo - base->SliceLo[s];
        if (len <= room && into <= room - len) {
            f->BarCpu[bar] = (ULONG)base->ApertureCpuBase + s * sb + into;
            return TRUE;
        }
    }

    start = lo & ~(sb - 1UL);
    need = ((lo - start) + len + (sb - 1UL)) / sb;
    for (s = 0; s + need <= base->SliceCount; s++) {
        for (m = 0; m < need && !base->SliceEnd[s + m]; m++)
            ;
        if (m < need)
            continue;
        for (m = 0; m < need; m++) {
            ULONG at = start + m * sb;

            base->SliceLo[s + m] = at;
            base->SliceHi[s + m] = hi + (at < start ? 1UL : 0UL);
            base->SliceEnd[s + m] = s + need;
            wr_reg(base, PCIB_SLICE_TABLE + (s + m) * PCIB_SLICE_ENTRY_BYTES,
                   base->SliceHi[s + m]);
            wr_reg(base,
                   PCIB_SLICE_TABLE + (s + m) * PCIB_SLICE_ENTRY_BYTES + 4,
                   at);
        }
        f->BarCpu[bar] = (ULONG)base->ApertureCpuBase + s * sb + (lo - start);
        return TRUE;
    }
    return FALSE;
}

/* The I/O BARs of a function, where firmware put them. A driver gets an address for them
 * like for any other: its ports are in the bridge's port window. Memory decoding
 * is not touched. Decoding goes for all I/O BARs of a function at once, so if it was
 * off and one is where the PC's own ports are, all stay off. */
static void keep_ports(struct PrometheusBase *base, struct PciFunction *f,
                       int nbars)
{
    ULONG cmd = fn_cfg(base, f, PCICFG_COMMAND, 2);
    BOOL some = FALSE, unplaced = FALSE;
    int i;

    if (!base->PortCpuBase)
        return;

    fn_cfg_w(base, f, PCICFG_COMMAND, 2, cmd & ~(ULONG)PCI_CMD_IO);
    for (i = 0; i < nbars; i++) {
        UWORD off = (UWORD)(PCICFG_BAR0 + i * 4);
        ULONG lo = fn_cfg(base, f, off, 4), port = lo & ~3UL, mask, size;

        if (!(lo & PCI_BAR_IO_SPACE)) {
            /* A 64-bit BAR's upper half can look like one. */
            if (((lo >> PCI_BAR_TYPE_SHIFT) & PCI_BAR_TYPE_MASK) ==
                PCI_BAR_TYPE_64BIT)
                i++;
            continue;
        }
        fn_cfg_w(base, f, off, 4, 0xFFFFFFFFUL);
        mask = fn_cfg(base, f, off, 4) & ~3UL;
        fn_cfg_w(base, f, off, 4, lo);
        if (mask == 0)
            continue; /* unimplemented */

        /* The upper half of the register may be missing. */
        size = ~(mask | 0xFFFF0000UL) + 1UL;
        if (port < PCIB_PORT_LOWEST || port >= PCIB_PORT_BYTES ||
            size > PCIB_PORT_BYTES - port) {
            unplaced = TRUE;
            KPrintF((CONST_STRPTR)"prometheus.library: %02lx:%02lx.%lx "
                    "BAR%ld has its I/O ports at $%lx, where the host lets "
                    "nobody -- drivers cannot use it\n", (ULONG)f->Bus,
                    (ULONG)f->Dev, (ULONG)f->Fn, (LONG)i, port);
            continue;
        }
        some = TRUE;
        f->BarIo[i] = TRUE;
        f->BarPci[i] = port;
        f->BarSize[i] = size;
        f->BarCpu[i] = (ULONG)base->PortCpuBase + port;
    }

    if (unplaced && !(cmd & PCI_CMD_IO)) {
        for (i = 0; i < nbars; i++)
            if (f->BarIo[i])
                f->BarSize[i] = f->BarCpu[i] = 0;
        some = FALSE;
    }
    fn_cfg_w(base, f, PCICFG_COMMAND, 2, some ? cmd | PCI_CMD_IO : cmd);

    for (i = 0; i < nbars; i++)
        if (f->BarIo[i] && f->BarSize[i])
            KPrintF((CONST_STRPTR)"prometheus.library: %02lx:%02lx.%lx "
                    "BAR%ld: I/O ports $%04lx size $%lx, CPU $%08lx\n",
                    (ULONG)f->Bus, (ULONG)f->Dev, (ULONG)f->Fn, (LONG)i,
                    f->BarPci[i], f->BarSize[i], f->BarCpu[i]);
}

/* A real host's firmware has placed the BARs: learn their sizes, leave them
 * where they are. map_kept_bars gives them their places in the aperture, once
 * all are known, and turns memory decoding on for those. Bus mastering stays
 * as it was found, unlike in assign_bars: after a warm reboot it is off, and
 * a card can still have the last boot's buffers until its driver resets it.
 * Prm_AddIntServer turns it on (docs/pci-library.md section 2a). */
static void keep_bars(struct PrometheusBase *base, struct PciFunction *f)
{
    UBYTE header = (UBYTE)(fn_cfg(base, f, PCICFG_HEADER_TYPE, 1) & 0x7F);
    int nbars = 6;
    ULONG cmd;
    BOOL unplaced = FALSE;
    int i;

    /* Where a bridge has its routing registers. And it refuses what is written to
     * it, so its own BARs cannot be sized. */
    if (header != 0)
        return;

    /* A host bridge's are the host's, as is its COMMAND. */
    if (f->Class != PCI_CLASS_BRIDGE)
        keep_ports(base, f, nbars);

    cmd = fn_cfg(base, f, PCICFG_COMMAND, 2);
    fn_cfg_w(base, f, PCICFG_COMMAND, 2, cmd & ~(ULONG)PCI_CMD_MEMORY);

    for (i = 0; i < nbars; i++) {
        UWORD off = (UWORD)(PCICFG_BAR0 + i * 4);
        ULONG lo, hi = 0, mask, himask = 0xFFFFFFFFUL, size;
        BOOL is64;
        int bar = i;
        const char *why = NULL;

        lo = fn_cfg(base, f, off, 4);
        if (lo & PCI_BAR_IO_SPACE)
            continue; /* keep_ports' */
        is64 = ((lo >> PCI_BAR_TYPE_SHIFT) & PCI_BAR_TYPE_MASK) ==
               PCI_BAR_TYPE_64BIT;
        if (is64 && i + 1 >= nbars)
            break; /* 64 bits, and no register for the upper half */

        fn_cfg_w(base, f, off, 4, 0xFFFFFFFFUL);
        mask = fn_cfg(base, f, off, 4) & ~0xFUL;
        fn_cfg_w(base, f, off, 4, lo);
        if (is64) {
            hi = fn_cfg(base, f, (UWORD)(off + 4), 4);
            fn_cfg_w(base, f, (UWORD)(off + 4), 4, 0xFFFFFFFFUL);
            himask = fn_cfg(base, f, (UWORD)(off + 4), 4);
            fn_cfg_w(base, f, (UWORD)(off + 4), 4, hi);
            i++;
        }
        if (mask == 0 && (!is64 || himask == 0))
            continue; /* unimplemented */

        lo &= ~0xFUL;
        size = ~mask + 1UL;
        if (mask == 0 || himask != 0xFFFFFFFFUL) {
            why = "is 4 GiB or bigger";
        } else if (hi == 0 && (lo < base->WindowBase ||
                               lo > base->WindowLast ||
                               size - 1UL > base->WindowLast - lo)) {
            why = "is not in the host's window";
        } else if (hi == 0xFFFFFFFFUL && size - 1UL > ~lo) {
            why = "runs past the end of PCI memory";
        } else {
            f->BarPci[bar] = lo;
            f->BarHi[bar] = hi;
            f->BarSize[bar] = size;
        }
        if (why) {
            /* Any other address can be right: the host names one window, and
             * can have more. */
            if (lo == 0 && hi == 0)
                unplaced = TRUE;
            KPrintF((CONST_STRPTR)"prometheus.library: %02lx:%02lx.%lx "
                    "BAR%ld at PCI $%08lx:%08lx size $%06lx %s -- drivers "
                    "cannot use it\n", (ULONG)f->Bus, (ULONG)f->Dev,
                    (ULONG)f->Fn, (LONG)bar, hi, lo, size, (CONST_STRPTR)why);
        }
    }

    /* Decoding goes for all BARs of a function at once. If its firmware left it
     * off, a BAR at address 0 was never placed, and would answer there. */
    if (unplaced && !(cmd & PCI_CMD_MEMORY)) {
        KPrintF((CONST_STRPTR)"prometheus.library: %02lx:%02lx.%lx was left "
                "off by firmware, and stays off: drivers can use none of its "
                "BARs\n", (ULONG)f->Bus, (ULONG)f->Dev, (ULONG)f->Fn);
        for (i = 0; i < 6; i++)
            if (!f->BarIo[i])
                f->BarSize[i] = 0;
    }
    fn_cfg_w(base, f, PCICFG_COMMAND, 2, cmd);
}

/* The smallest BAR first: the aperture is 8 MB, and one graphics card's frame
 * buffer must not leave the registers of every other card without a place. */
static void map_kept_bars(struct PrometheusBase *base)
{
    for (;;) {
        struct PciFunction *f = NULL;
        ULONG i, cmd;
        int bar = 0, b;

        for (i = 0; i < base->BoardCount; i++) {
            struct PciFunction *c = &base->Boards[i];

            for (b = 0; b < 6; b++)
                if (c->BarSize[b] && !c->BarCpu[b] &&
                    (!f || c->BarSize[b] < f->BarSize[bar])) {
                    f = c;
                    bar = b;
                }
        }
        if (!f)
            return;

        if (!slice_bar(base, f, bar)) {
            KPrintF((CONST_STRPTR)"prometheus.library: %02lx:%02lx.%lx "
                    "BAR%ld at PCI $%08lx:%08lx size $%06lx finds no room in "
                    "the aperture -- drivers cannot use it\n", (ULONG)f->Bus,
                    (ULONG)f->Dev, (ULONG)f->Fn, (LONG)bar, f->BarHi[bar],
                    f->BarPci[bar], f->BarSize[bar]);
            f->BarSize[bar] = 0;
            continue;
        }
        cmd = fn_cfg(base, f, PCICFG_COMMAND, 2);
        fn_cfg_w(base, f, PCICFG_COMMAND, 2, cmd | PCI_CMD_MEMORY);
        KPrintF((CONST_STRPTR)"prometheus.library: %02lx:%02lx.%lx BAR%ld "
                "kept at PCI $%08lx:%08lx size $%06lx, CPU $%08lx\n",
                (ULONG)f->Bus, (ULONG)f->Dev, (ULONG)f->Fn, (LONG)bar,
                f->BarHi[bar], f->BarPci[bar], f->BarSize[bar],
                f->BarCpu[bar]);
    }
}

/* Sizes and assigns every 32-bit memory BAR of one function, ascending
 * from *next_free (shared across the whole bus scan -- docs/pci-
 * library.md section 2: "allocated ascending... from the PCI memory
 * region"). Returns nothing; records results directly into f->BarPci/
 * BarSize (both left 0 -- the AllocMem'd array starts zeroed -- for
 * every BAR this function leaves unassigned). */
static void assign_bars(struct PrometheusBase *base, struct PciFunction *f,
                        ULONG *next_free)
{
    UWORD cmd;
    int i;

    /* Clear COMMAND memory-decode during sizing (docs/pci-library.md
     * section 2): a live memory-mapped BAR responding to bus traffic
     * mid-sizing-probe would be reading real device state instead of
     * plain address-mask bits back. */
    cmd = (UWORD)cfg_cycle(base, f->Bus, f->Dev, f->Fn,
                           PCICFG_COMMAND, 2, PCIB_OP_READ, 0);
    cfg_cycle(base, f->Bus, f->Dev, f->Fn, PCICFG_COMMAND, 2,
              PCIB_OP_WRITE, (ULONG)(cmd & ~(UWORD)PCI_CMD_MEMORY));

    for (i = 0; i < 6; i++) {
        UWORD off = (UWORD)(PCICFG_BAR0 + i * 4);
        ULONG orig, probed, mask, size, aligned;

        orig = cfg_cycle(base, f->Bus, f->Dev, f->Fn, off, 4,
                         PCIB_OP_READ, 0);

        if (orig & PCI_BAR_IO_SPACE) {
            /* I/O BAR: never assigned, as no simulated bus has port I/O
             * (docs/pci-library.md section 2). */
            continue;
        }

        if (((orig >> PCI_BAR_TYPE_SHIFT) & PCI_BAR_TYPE_MASK) ==
            PCI_BAR_TYPE_64BIT) {
            KPrintF((CONST_STRPTR)"prometheus.library: %02lx:%02lx.%lx "
                    "BAR%ld is 64-bit -- unassignable, left "
                    "unassigned\n",
                    (ULONG)f->Bus, (ULONG)f->Dev, (ULONG)f->Fn, (LONG)i);
            i++; /* skip the upper-half index too */
            continue;
        }

        cfg_cycle(base, f->Bus, f->Dev, f->Fn, off, 4,
                  PCIB_OP_WRITE, 0xFFFFFFFFUL);
        probed = cfg_cycle(base, f->Bus, f->Dev, f->Fn, off, 4,
                           PCIB_OP_READ, 0);
        cfg_cycle(base, f->Bus, f->Dev, f->Fn, off, 4, PCIB_OP_WRITE, orig);

        mask = probed & ~0xFUL;
        if (mask == 0)
            continue; /* unimplemented */

        size = (~mask) + 1UL; /* 32-bit arithmetic, per docs/pci-library.md */

        aligned = (*next_free + (size - 1UL)) & ~(size - 1UL);

        if (aligned < *next_free ||
            aligned > PCIB_PCI_MEM_BASE + PCIB_PCI_MEM_BYTES - 1UL ||
            size > PCIB_PCI_MEM_BASE + PCIB_PCI_MEM_BYTES - aligned) {
            KPrintF((CONST_STRPTR)"prometheus.library: %02lx:%02lx.%lx "
                    "BAR%ld (size $%06lx) would exceed the PCI memory "
                    "region -- left unassigned, never truncated\n",
                    (ULONG)f->Bus, (ULONG)f->Dev, (ULONG)f->Fn, (LONG)i,
                    (ULONG)size);
            continue;
        }

        f->BarPci[i] = aligned;
        f->BarSize[i] = size;
        f->BarCpu[i] = (ULONG)base->ApertureCpuBase +
                       (aligned - PCIB_PCI_MEM_BASE);
        *next_free = aligned + size;

        cfg_cycle(base, f->Bus, f->Dev, f->Fn, off, 4, PCIB_OP_WRITE, aligned);

        KPrintF((CONST_STRPTR)"prometheus.library: %02lx:%02lx.%lx BAR%ld "
                "-> PCI $%08lx size $%06lx\n",
                (ULONG)f->Bus, (ULONG)f->Dev, (ULONG)f->Fn, (LONG)i,
                (ULONG)aligned, (ULONG)size);
    }

    /* After a function's BARs: COMMAND = memory-decode | bus-master
     * (docs/pci-library.md section 2, taken as the literal final value
     * -- this policy assigns no I/O BARs and this library defines no
     * other COMMAND bit any driver here depends on, so there is
     * nothing worth preserving from the original read). */
    cfg_cycle(base, f->Bus, f->Dev, f->Fn, PCICFG_COMMAND, 2, PCIB_OP_WRITE,
              (ULONG)(PCI_CMD_MEMORY | PCI_CMD_MASTER));
}

/* Records one live function (vendor != 0xFFFF already confirmed by the
 * caller) and immediately assigns its BARs, ascending *next_free
 * across the whole bus scan. Returns FALSE only if the board cap was
 * already reached (enumeration stops, narrated once by the caller). */
static BOOL record_function(struct PrometheusBase *base, UBYTE bus,
                            UBYTE dev, UBYTE fn, ULONG *next_free)
{
    struct PciFunction *f;
    ULONG vendev;

    if (base->BoardCount >= PRM_MAX_BOARDS)
        return FALSE;

    f = &base->Boards[base->BoardCount++];
    f->Bus = bus;
    f->Dev = dev;
    f->Fn = fn;

    vendev = cfg_cycle(base, bus, dev, fn, PCICFG_VENDOR_DEVICE, 4,
                       PCIB_OP_READ, 0);
    f->Vendor = (UWORD)(vendev & 0xFFFFUL);
    f->Device = (UWORD)((vendev >> 16) & 0xFFFFUL);
    f->Revision = (UBYTE)cfg_cycle(base, bus, dev, fn, PCICFG_REVISION, 1,
                                   PCIB_OP_READ, 0);
    f->Class = (UBYTE)cfg_cycle(base, bus, dev, fn, PCICFG_CLASS, 1,
                                PCIB_OP_READ, 0);
    f->SubClass = (UBYTE)cfg_cycle(base, bus, dev, fn, PCICFG_SUBCLASS, 1,
                                   PCIB_OP_READ, 0);
    f->IntPin = (UBYTE)cfg_cycle(base, bus, dev, fn, PCICFG_INT_PIN, 1,
                                 PCIB_OP_READ, 0);
    f->Owner = NULL;

    KPrintF((CONST_STRPTR)"prometheus.library: found %04lx:%04lx at "
            "%02lx:%02lx.%lx\n",
            (ULONG)f->Vendor, (ULONG)f->Device,
            (ULONG)bus, (ULONG)dev, (ULONG)fn);

    if (base->HostLayout)
        keep_bars(base, f);
    else if (!base->NoPlacement)
        assign_bars(base, f, next_free);

    return TRUE;
}

/* One bus (docs/pci-library.md section 2 point 2): devices 0-31, function 0
 * always probed, functions 1-7 only when the header-type multifunction bit says
 * so. FALSE: the board cap was reached. */
static BOOL scan_bus(struct PrometheusBase *base, UBYTE bus, ULONG *next_free)
{
    UWORD dev;

    for (dev = 0; dev < 32; dev++) {
        UBYTE fn, fns = 1;

        for (fn = 0; fn < fns; fn++) {
            ULONG vendev = cfg_cycle(base, bus, (UBYTE)dev, fn,
                                     PCICFG_VENDOR_DEVICE, 4, PCIB_OP_READ, 0);

            if ((UWORD)(vendev & 0xFFFFUL) == 0xFFFF)
                continue; /* absent: without function 0, no others */
            if (!record_function(base, bus, (UBYTE)dev, fn, next_free)) {
                KPrintF((CONST_STRPTR)"prometheus.library: board cap (%ld) "
                        "reached -- further functions are not recorded\n",
                        (LONG)PRM_MAX_BOARDS);
                return FALSE;
            }
            if (fn == 0 &&
                (cfg_cycle(base, bus, (UBYTE)dev, 0, PCICFG_HEADER_TYPE, 1,
                           PCIB_OP_READ, 0) & PCI_HEADER_MULTIFUNCTION))
                fns = 8;
        }
    }
    return TRUE;
}

/* The bus behind a bridge, or 0. Only on a host whose firmware has numbered the
 * buses and placed what is on them: this library programs no bridge. A bus is
 * always numbered higher than the one its bridge is on, and has one bridge. */
static UBYTE bus_behind(struct PrometheusBase *base, struct PciFunction *f)
{
    UBYTE behind;
    ULONG i;

    if (!base->HostLayout ||
        (fn_cfg(base, f, PCICFG_HEADER_TYPE, 1) & 0x7F) != 1)
        return 0;
    behind = (UBYTE)fn_cfg(base, f, PCICFG_SECONDARY_BUS, 1);
    if (behind <= f->Bus)
        return 0;
    for (i = 0; i < base->BoardCount; i++) {
        if (base->Boards[i].Bus == behind)
            return 0;
    }
    return behind;
}

/* Bus 0, and those behind the bridges found so far, theirs after them. */
static void enumerate(struct PrometheusBase *base)
{
    ULONG i, next_free = PCIB_PCI_MEM_BASE;
    BOOL room = scan_bus(base, 0, &next_free);

    for (i = 0; room && i < base->BoardCount; i++) {
        UBYTE behind = bus_behind(base, &base->Boards[i]);

        if (behind)
            room = scan_bus(base, behind, &next_free);
    }
}

/* ---- public API: Prm_FindBoardTagList / Prm_GetBoardAttrsTagList /
 * Prm_SetBoardAttrsTagList (docs/pci-library.md, the FD's a0/a1
 * register convention throughout) -------------------------------------- */

/* The API has no tag for the bus, so the slot has to tell boards on different
 * buses apart: a driver may look for its own again by slot and function. On bus
 * 0 it is the device number, behind bridges it goes on from there. */
static ULONG slot_number(const struct PciFunction *f)
{
    return ((ULONG)f->Bus << 5) | f->Dev;
}

static PCIBoard *Prm_FindBoardTagList(PCIBoard *previous __asm("a0"),
                                      struct TagItem *taglist __asm("a1"),
                                      struct PrometheusBase *base __asm("a6"))
{
    struct PciFunction *prev = (struct PciFunction *)previous;
    ULONG start, i;

    start = prev ? (ULONG)((prev - base->Boards) + 1) : 0;

    for (i = start; i < base->BoardCount; i++) {
        struct PciFunction *cand = &base->Boards[i];
        struct TagItem *tags = taglist;
        struct TagItem *tag;
        BOOL match = TRUE;

        /* NULL or empty taglist matches everything: NextTagItem
         * returns NULL immediately for both, so the loop body never
         * runs and match stays TRUE. */
        while (tags != NULL && (tag = NextTagItem(&tags)) != NULL) {
            ULONG want = tag->ti_Data;

            switch (tag->ti_Tag) {
            case PRM_Vendor:
                if (cand->Vendor != (UWORD)want) match = FALSE;
                break;
            case PRM_Device:
                if (cand->Device != (UWORD)want) match = FALSE;
                break;
            case PRM_Revision:
                if (cand->Revision != (UBYTE)want) match = FALSE;
                break;
            case PRM_Class:
                if (cand->Class != (UBYTE)want) match = FALSE;
                break;
            case PRM_SubClass:
                if (cand->SubClass != (UBYTE)want) match = FALSE;
                break;
            case PRM_SlotNumber:
                if (slot_number(cand) != want) match = FALSE;
                break;
            case PRM_FunctionNumber:
                if (cand->Fn != (UBYTE)want) match = FALSE;
                break;
            case PRM_BoardOwner:
                if (cand->Owner != (APTR)want) match = FALSE;
                break;
            default:
                break; /* unrecognised tags are ignored */
            }

            if (!match)
                break;
        }

        if (match)
            return (PCIBoard *)cand;
    }

    return NULL;
}

static ULONG Prm_GetBoardAttrsTagList(PCIBoard *board __asm("a0"),
                                      struct TagItem *taglist __asm("a1"),
                                      struct PrometheusBase *base __asm("a6"))
{
    struct PciFunction *f = (struct PciFunction *)board;
    struct TagItem *tags = taglist;
    struct TagItem *tag;
    ULONG count = 0;

    (void)base;

    if (!f || !taglist)
        return 0;

    while ((tag = NextTagItem(&tags)) != NULL) {
        ULONG *dest = (ULONG *)tag->ti_Data;
        ULONG value;
        BOOL recognised = TRUE;

        if (!dest)
            continue; /* NULL ti_Data -> skip entirely */

        switch (tag->ti_Tag) {
        case PRM_Vendor:         value = f->Vendor;   break;
        case PRM_Device:         value = f->Device;   break;
        case PRM_Revision:       value = f->Revision; break;
        case PRM_Class:          value = f->Class;    break;
        case PRM_SubClass:       value = f->SubClass; break;

        case PRM_MemoryAddr0: case PRM_MemoryAddr1: case PRM_MemoryAddr2:
        case PRM_MemoryAddr3: case PRM_MemoryAddr4: case PRM_MemoryAddr5: {
            ULONG idx = tag->ti_Tag - PRM_MemoryAddr0;
            value = f->BarCpu[idx];
            break;
        }
        case PRM_MemorySize0: case PRM_MemorySize1: case PRM_MemorySize2:
        case PRM_MemorySize3: case PRM_MemorySize4: case PRM_MemorySize5: {
            ULONG idx = tag->ti_Tag - PRM_MemorySize0;
            value = f->BarSize[idx];
            break;
        }

        case PRM_ROM_Address:    value = 0; break;
        case PRM_ROM_Size:       value = 0; break;
        case PRM_SlotNumber:     value = slot_number(f); break;
        case PRM_FunctionNumber: value = f->Fn; break;
        case PRM_BoardOwner:     value = (ULONG)f->Owner; break;

        default:
            recognised = FALSE;
            value = 0;
            break;
        }

        *dest = value;
        if (recognised)
            count++;
    }

    return count;
}

static ULONG Prm_SetBoardAttrsTagList(PCIBoard *board __asm("a0"),
                                      struct TagItem *taglist __asm("a1"),
                                      struct PrometheusBase *base __asm("a6"))
{
    struct PciFunction *f = (struct PciFunction *)board;
    struct TagItem *tags = taglist;
    struct TagItem *tag;
    ULONG count = 0;

    (void)base;

    if (!f || !taglist)
        return 0;

    while ((tag = NextTagItem(&tags)) != NULL) {
        if (tag->ti_Tag != PRM_BoardOwner)
            continue; /* only PRM_BoardOwner is settable */

        Forbid();
        if (f->Owner == NULL || (APTR)tag->ti_Data == NULL) {
            f->Owner = (APTR)tag->ti_Data;
            /* Nobody's again: the next to look over the bus finds it as the
             * first did. Prm_RemIntServer does this for a driver that gives
             * up the board first and its server last. */
            if (f->Owner == NULL && f->IntServers == 0)
                f->CommandTaken = FALSE;
            count++;
        }
        Permit();
    }

    return count;
}

/* ---- public API: config-space accessors (docs/pci-library.md section 3)
 *
 * Offsets are PCI's own and values are the CPU's: the word at 0 is the vendor
 * id, the word at 4 is COMMAND. The SDK's autodoc says otherwise, but the
 * SDK's library does this, and the drivers were written with that.
 *
 * NULL board: reads return all-ones, writes no-op. */

/* What somebody looking over the bus finds of bus mastering. The library of the
 * time turned it on for every card at start-up, and openpci.library takes a
 * card without it for one that cannot do it. On a real host it is not on yet
 * (section 2a), so it is said to be, until COMMAND is written or a driver
 * claims the board: a driver that reads, changes and writes back must see what
 * is there. */
static ULONG master_as_read(const struct PrometheusBase *base,
                            struct PciFunction *f, UBYTE offset, ULONG value)
{
    if (!base->HostLayout || f->CommandTaken || f->Owner != NULL ||
        offset != PCICFG_COMMAND || (value & PCI_CMD_MASTER))
        return value;

    /* A driver that never claims its board is told this too, and may end up
     * with DMA that does nothing: leave a trace. */
    if (!f->MasterTold) {
        f->MasterTold = TRUE;
        KPrintF((CONST_STRPTR)"prometheus.library: %02lx:%02lx.%ld bus "
                "mastering is off, shown as on until a driver claims it\n",
                (ULONG)f->Bus, (ULONG)f->Dev, (LONG)f->Fn);
    }
    return value | PCI_CMD_MASTER;
}

static ULONG Prm_ReadConfigLong(PCIBoard *board __asm("a0"),
                                UBYTE offset __asm("d0"),
                                struct PrometheusBase *base __asm("a6"))
{
    struct PciFunction *f = (struct PciFunction *)board;
    if (!f)
        return 0xFFFFFFFFUL;
    offset &= ~3;
    return master_as_read(base, f, offset, fn_cfg(base, f, offset, 4));
}

static UWORD Prm_ReadConfigWord(PCIBoard *board __asm("a0"),
                                UBYTE offset __asm("d0"),
                                struct PrometheusBase *base __asm("a6"))
{
    struct PciFunction *f = (struct PciFunction *)board;
    if (!f)
        return 0xFFFF;
    offset &= ~1;
    return (UWORD)master_as_read(base, f, offset, fn_cfg(base, f, offset, 2));
}

static UBYTE Prm_ReadConfigByte(PCIBoard *board __asm("a0"),
                                UBYTE offset __asm("d0"),
                                struct PrometheusBase *base __asm("a6"))
{
    struct PciFunction *f = (struct PciFunction *)board;
    if (!f)
        return 0xFF;
    return (UBYTE)master_as_read(base, f, offset, fn_cfg(base, f, offset, 1));
}

static VOID Prm_WriteConfigLong(PCIBoard *board __asm("a0"),
                                ULONG data __asm("d0"),
                                UBYTE offset __asm("d1"),
                                struct PrometheusBase *base __asm("a6"))
{
    struct PciFunction *f = (struct PciFunction *)board;
    if (!f)
        return;
    offset &= ~3;
    if (offset == PCICFG_COMMAND)
        f->CommandTaken = TRUE;
    fn_cfg_w(base, f, offset, 4, data);
}

static VOID Prm_WriteConfigWord(PCIBoard *board __asm("a0"),
                                UWORD data __asm("d0"),
                                UBYTE offset __asm("d1"),
                                struct PrometheusBase *base __asm("a6"))
{
    struct PciFunction *f = (struct PciFunction *)board;
    if (!f)
        return;
    offset &= ~1;
    if (offset == PCICFG_COMMAND)
        f->CommandTaken = TRUE;
    fn_cfg_w(base, f, offset, 2, (ULONG)data);
}

static VOID Prm_WriteConfigByte(PCIBoard *board __asm("a0"),
                                UBYTE data __asm("d0"),
                                UBYTE offset __asm("d1"),
                                struct PrometheusBase *base __asm("a6"))
{
    struct PciFunction *f = (struct PciFunction *)board;
    if (!f)
        return;
    if ((offset & ~1) == PCICFG_COMMAND)
        f->CommandTaken = TRUE;
    fn_cfg_w(base, f, offset, 1, (ULONG)data);
}

/* ---- public API: interrupts (docs/pci-library.md section 5) ---------- */

/* A line is let through while any function on it has a server. Worked out
 * afresh each time, so one driver's leaving cannot deafen another. Caller
 * holds Disable(). */
static void update_intx_enable(struct PrometheusBase *base)
{
    ULONG enable = 0, i;

    for (i = 0; i < base->BoardCount; i++) {
        const struct PciFunction *f = &base->Boards[i];

        if (f->IntServers != 0 && f->IntPin >= 1 && f->IntPin <= 4)
            enable |= 1UL << (f->IntPin - 1);
    }
    wr_reg(base, PCIB_INTX_ENABLE, enable);
}

static BOOL Prm_AddIntServer(PCIBoard *board __asm("a0"),
                             struct Interrupt *intr __asm("a1"),
                             struct PrometheusBase *base __asm("a6"))
{
    struct PciFunction *f = (struct PciFunction *)board;
    ULONG cmd;

    if (!f || !intr)
        return FALSE;

    AddIntServer(INTB_PORTS, intr);

    /* The API has no call to turn on bus mastering or interrupts, and a
     * driver written to it knows neither bit. The host turns both off when
     * the guest is reset (docs/warm-reset.md), so this is where they come
     * on. Pin 0: on the chain, but no line to let through. */
    Disable();
    f->IntServers++;
    f->CommandTaken = TRUE;
    cmd = fn_cfg(base, f, PCICFG_COMMAND, 2);
    fn_cfg_w(base, f, PCICFG_COMMAND, 2,
             (cmd | PCI_CMD_MASTER) & ~(ULONG)PCI_CMD_INTX_DISABLE);
    update_intx_enable(base);
    Enable();

    return TRUE;
}

static VOID Prm_RemIntServer(PCIBoard *board __asm("a0"),
                             struct Interrupt *intr __asm("a1"),
                             struct PrometheusBase *base __asm("a6"))
{
    struct PciFunction *f = (struct PciFunction *)board;

    if (!intr)
        return;

    /* The line first: with its server gone, one still up would interrupt
     * for ever, even past INTX_ENABLE if another function is on it. */
    if (f) {
        Disable();
        if (f->IntServers > 0 && --f->IntServers == 0) {
            ULONG cmd = fn_cfg(base, f, PCICFG_COMMAND, 2);

            fn_cfg_w(base, f, PCICFG_COMMAND, 2, cmd | PCI_CMD_INTX_DISABLE);
            update_intx_enable(base);
            if (f->Owner == NULL)
                f->CommandTaken = FALSE;
        }
        Enable();
    }

    RemIntServer(INTB_PORTS, intr);
}

/* ---- public API: DMA buffers and address translation (docs/pci-
 * library.md section 4) ------------------------------------------------ */

/* RAM as a device sees it: 0 if no device can be told. The host's table is
 * the last word. An address it does not have, or that needs more than the 32
 * bits this API has, fails: a wrong one would have the device write into
 * the host's memory. */
static ULONG ram_to_bus(const struct PrometheusBase *base, ULONG a)
{
    ULONG i;

    for (i = 0; i < base->DmaCount; i++) {
        const struct DmaRegion *r = &base->Dma[i];

        if (a >= r->Guest && a - r->Guest < r->Len) {
            ULONG bus = r->BusLo + (a - r->Guest);

            return r->BusHi != 0 || bus < r->BusLo ? 0 : bus;
        }
    }
    return 0;
}

static ULONG bus_to_ram(const struct PrometheusBase *base, ULONG a)
{
    ULONG i;

    for (i = 0; i < base->DmaCount; i++) {
        const struct DmaRegion *r = &base->Dma[i];

        if (r->BusHi == 0 && a >= r->BusLo && a - r->BusLo < r->Len)
            return r->Guest + (a - r->BusLo);
    }
    return 0;
}

/* One block lies in one region, but that can cross 4 GiB on the bus. */
static BOOL reachable(const struct PrometheusBase *base, APTR mem, ULONG size)
{
    return !base->DmaMapped ||
           (ram_to_bus(base, (ULONG)mem) != 0 &&
            ram_to_bus(base, (ULONG)mem + size - 1UL) != 0);
}

static APTR Prm_AllocDMABuffer(ULONG size __asm("d0"),
                               struct PrometheusBase *base __asm("a6"))
{
    APTR mem;

    if (size == 0 || size > ~3UL)
        return NULL;

    size = (size + 3UL) & ~3UL;
    mem = AllocMem(size, MEMF_PUBLIC);
    if (mem && !reachable(base, mem, size)) {
        /* Exec gives fast RAM first. A host that has it above 4 GiB can still
         * have chip RAM below. */
        FreeMem(mem, size);
        mem = AllocMem(size, MEMF_PUBLIC | MEMF_CHIP);
        if (mem && !reachable(base, mem, size)) {
            FreeMem(mem, size);
            mem = NULL;
        }
        if (!mem)
            KPrintF((CONST_STRPTR)"prometheus.library: no free RAM that a "
                    "device can reach -- DMA buffer refused\n");
    }
    return mem;
}

static VOID Prm_FreeDMABuffer(APTR buffer __asm("a0"), ULONG size __asm("d0"),
                              struct PrometheusBase *base __asm("a6"))
{
    (void)base;

    if (!buffer || size == 0)
        return;

    size = (size + 3UL) & ~3UL;
    FreeMem(buffer, size);
}

static APTR Prm_GetPhysicalAddress(APTR addr __asm("d0"),
                                   struct PrometheusBase *base __asm("a6"))
{
    ULONG a = (ULONG)addr;
    ULONG cpu_base = (ULONG)base->ApertureCpuBase;
    ULONG i;
    int b;

    if (!addr)
        return NULL;

    if (a >= cpu_base && a - cpu_base < PCIB_APERTURE_BYTES) {
        if (base->NoPlacement)
            return NULL;
        if (!base->HostLayout)
            return (APTR)(PCIB_PCI_MEM_BASE + (a - cpu_base));
        for (i = 0; i < base->BoardCount; i++) {
            const struct PciFunction *f = &base->Boards[i];

            for (b = 0; b < 6; b++)
                if (f->BarSize[b] && a >= f->BarCpu[b] &&
                    a - f->BarCpu[b] < f->BarSize[b])
                    /* above 4 GiB: more than this call can say */
                    return f->BarHi[b]
                               ? NULL
                               : (APTR)(f->BarPci[b] + (a - f->BarCpu[b]));
        }
        return NULL;
    }

    /* On the simulated bus a device calls RAM what the CPU calls it. */
    return base->DmaMapped ? (APTR)ram_to_bus(base, a) : addr;
}

static APTR Prm_GetVirtualAddress(APTR addr __asm("d0"),
                                  struct PrometheusBase *base __asm("a6"))
{
    ULONG a = (ULONG)addr;
    ULONG i;
    int b;

    if (!addr)
        return NULL;

    if (!base->HostLayout) {
        if (!base->NoPlacement && a >= PCIB_PCI_MEM_BASE &&
            a - PCIB_PCI_MEM_BASE < PCIB_PCI_MEM_BYTES)
            return (APTR)((ULONG)base->ApertureCpuBase +
                          (a - PCIB_PCI_MEM_BASE));
    } else {
        for (i = 0; i < base->BoardCount; i++) {
            const struct PciFunction *f = &base->Boards[i];

            for (b = 0; b < 6; b++)
                if (f->BarSize[b] && !f->BarIo[b] && f->BarHi[b] == 0 &&
                    a >= f->BarPci[b] &&
                    a - f->BarPci[b] < f->BarSize[b])
                    return (APTR)(f->BarCpu[b] + (a - f->BarPci[b]));
        }
    }

    return base->DmaMapped ? (APTR)bus_to_ram(base, a) : addr;
}

/* ---- standard AUTOINIT disk-library boilerplate -----------------------
 * Translated from m68k/rtgboard-card/rtgboard_card.c (itself from
 * amirfb_card.c, BSD 2-Clause, same owner). The difference from
 * rtgboard's .card form: there is no separate FindCard/InitCard phase
 * here, so LibInit does everything docs/pci-library.md section 2
 * describes, narrating every step and failing cleanly (returning NULL,
 * which aborts library creation and lets exec free the base memory it
 * allocated -- "library absent from a machine without --pcibridge is
 * correct").
 */

/* Gives the card back, or the library could not be loaded again after a flush:
 * LibInit looks for one that nobody has claimed. */
static void release_card(struct PrometheusBase *base)
{
    if (base->Card)
        base->Card->cd_Flags |= CDF_CONFIGME;
    base->Card = NULL;
}

static struct PrometheusBase *
LibInit(struct PrometheusBase *base __asm("d0"),
        BPTR             seglist __asm("a0"),
        struct ExecBase *sysbase __asm("a6"))
{
    struct ConfigDev *cd = NULL;
    BOOL claimed = FALSE;
    ULONG version;

    SysBase        = sysbase;
    base->ExecBase = sysbase;
    base->SegList  = (APTR)seglist;  /* PrometheusBase.SegList is APTR, not BPTR */

    KPrintF((CONST_STRPTR)"prometheus.library: LibInit entry\n");

    /* Step 1: FindConfigDev, claim CDF_CONFIGME (docs/pci-library.md
     * section 2 point 1; identical claim-loop shape to rtgboard_card.c's
     * FindCard). Never a hardcoded address -- everything below derives
     * from cd->cd_BoardAddr (docs/device-ledger.md's rule). */
    ExpansionBase = (struct ExpansionBase *)
        OpenLibrary((CONST_STRPTR)"expansion.library", 36);
    if (!ExpansionBase) {
        KPrintF((CONST_STRPTR)"prometheus.library: LibInit: "
                "expansion.library open failed\n");
        return NULL;
    }

    while ((cd = FindConfigDev(cd, PCIBRIDGE_MANUFACTURER,
                               PCIBRIDGE_PRODUCT)) != NULL) {
        if (cd->cd_Flags & CDF_CONFIGME) {
            cd->cd_Flags &= ~CDF_CONFIGME;
            claimed = TRUE;
            break;
        }
    }

    if (!claimed) {
        KPrintF((CONST_STRPTR)"prometheus.library: LibInit: no unclaimed "
                "pcibridge found (manufacturer 0x%lx product %ld) -- "
                "normal on a machine without --pcibridge\n",
                (ULONG)PCIBRIDGE_MANUFACTURER, (LONG)PCIBRIDGE_PRODUCT);
        CloseLibrary((struct Library *)ExpansionBase);
        ExpansionBase = NULL;
        return NULL;
    }

    base->Card = cd;
    base->RegisterBase = (UBYTE *)cd->cd_BoardAddr;

    CloseLibrary((struct Library *)ExpansionBase);
    ExpansionBase = NULL;

    /* utility.library: needed for the rest of this library's life
     * (NextTagItem, called from every TagList-taking public function),
     * so opened here and kept open, unlike the borrow-and-close
     * expansion.library pattern just above. A core V36+ ROM library --
     * failure here would mean a badly broken Kickstart, not a normal
     * "board absent" case, so it is narrated and fails init exactly
     * like any other step. */
    UtilityBase = OpenLibrary((CONST_STRPTR)"utility.library", 36);
    if (!UtilityBase) {
        KPrintF((CONST_STRPTR)"prometheus.library: LibInit: "
                "utility.library open failed\n");
        release_card(base);
        return NULL;
    }

    /* Step 2: refuse anything but PCIBRIDGE_PROTOCOL_VERSION (positive
     * rejection, docs/pci-library.md section 2 point 1). */
    version = *(volatile ULONG *)(base->RegisterBase + PCIB_VERSION);
    if (version != PCIBRIDGE_PROTOCOL_VERSION) {
        KPrintF((CONST_STRPTR)"prometheus.library: LibInit: PCIB_VERSION "
                "reports %ld, not %ld -- refusing to drive an "
                "unrecognised protocol revision\n",
                (LONG)version, (LONG)PCIBRIDGE_PROTOCOL_VERSION);
        CloseLibrary(UtilityBase);
        UtilityBase = NULL;
        release_card(base);
        return NULL;
    }
    KPrintF((CONST_STRPTR)"prometheus.library: LibInit: board at 0x%lx, "
            "PCIB_VERSION %ld confirmed\n",
            (ULONG)cd->cd_BoardAddr, (LONG)version);

    /* Board record storage: allocated once, up front (docs/pci-
     * library.md section 2 point 2's "cap at a fixed maximum"). */
    base->Boards = (struct PciFunction *)
        AllocMem((ULONG)(sizeof(struct PciFunction) * PRM_MAX_BOARDS),
                 MEMF_PUBLIC | MEMF_CLEAR);
    if (!base->Boards) {
        KPrintF((CONST_STRPTR)"prometheus.library: LibInit: AllocMem "
                "failed for the %ld-entry board table\n",
                (LONG)PRM_MAX_BOARDS);
        CloseLibrary(UtilityBase);
        UtilityBase = NULL;
        release_card(base);
        return NULL;
    }
    base->BoardCount = 0;

    base->LibBase.lib_Revision = LIBREVISION;
    base->ApertureCpuBase = (APTR)(base->RegisterBase + PCIB_APERTURE_OFFSET);

    /* Steps 3-4: enumerate the buses, sizing every function's BARs as it is
     * found, and assigning them if firmware has not. */
    read_host_layout(base);
    enumerate(base);
    map_kept_bars(base);

    /* Step 5: open the aperture on them, once: as slices, or as one bank
     * over the region the library assigned from. A library before this one
     * may have left the slices on. */
    if (base->SliceCount == 0)
        wr_reg(base, PCIB_APERTURE_BASE, PCIB_PCI_MEM_BASE);
    if (rd_reg(base, PCIB_FEATURES) & PCIB_FEAT_SLICES)
        *(volatile UBYTE *)(base->RegisterBase + PCIB_SLICE_CONTROL + 3) =
            base->SliceCount != 0;

    KPrintF((CONST_STRPTR)"prometheus.library: LibInit: %ld function(s) "
            "recorded, aperture CPU base 0x%lx\n",
            (LONG)base->BoardCount, (ULONG)base->ApertureCpuBase);

    KPrintF((CONST_STRPTR)"prometheus.library: LibInit complete\n");

    return base;
}

static struct PrometheusBase *
LibOpen(struct PrometheusBase *base __asm("a6"))
{
    base->LibBase.lib_OpenCnt++;
    base->LibBase.lib_Flags &= ~LIBF_DELEXP;
    return base;
}

static BPTR
LibExpungeInternal(struct PrometheusBase *base)
{
    BPTR seglist;

    if (base->LibBase.lib_OpenCnt) {
        base->LibBase.lib_Flags |= LIBF_DELEXP;
        return (BPTR)0;
    }

    release_card(base);

    if (base->Boards)
        FreeMem(base->Boards,
                (ULONG)(sizeof(struct PciFunction) * PRM_MAX_BOARDS));

    if (UtilityBase) {
        CloseLibrary(UtilityBase);
        UtilityBase = NULL;
    }

    seglist = (BPTR)base->SegList;
    Remove((struct Node *)base);
    FreeMem((char *)base - base->LibBase.lib_NegSize,
            (ULONG)(base->LibBase.lib_NegSize + base->LibBase.lib_PosSize));
    return seglist;
}

static BPTR
LibClose(struct PrometheusBase *base __asm("a6"))
{
    if (--base->LibBase.lib_OpenCnt == 0 &&
        (base->LibBase.lib_Flags & LIBF_DELEXP))
        return LibExpungeInternal(base);
    return (BPTR)0;
}

static BPTR
LibExpunge(struct PrometheusBase *base __asm("a6"))
{
    return LibExpungeInternal(base);
}

static ULONG
LibReserved(void)
{
    return 0;
}

/* FD order (docs/pci-library.md's brief, matching the FD's own bias-30
 * LVO grid via inline/prometheus.h): FindBoardTagList, GetBoardAttrs
 * TagList, the six config accessors, SetBoardAttrsTagList, AddIntServer/
 * RemIntServer, AllocDMABuffer/FreeDMABuffer, GetPhysicalAddress,
 * GetVirtualAddress. */
static const APTR FuncTab[] = {
    (APTR)LibOpen,
    (APTR)LibClose,
    (APTR)LibExpunge,
    (APTR)LibReserved,
    (APTR)Prm_FindBoardTagList,     /* -30 */
    (APTR)Prm_GetBoardAttrsTagList, /* -36 */
    (APTR)Prm_ReadConfigLong,       /* -42 */
    (APTR)Prm_ReadConfigWord,       /* -48 */
    (APTR)Prm_ReadConfigByte,       /* -54 */
    (APTR)Prm_WriteConfigLong,      /* -60 */
    (APTR)Prm_WriteConfigWord,      /* -66 */
    (APTR)Prm_WriteConfigByte,      /* -72 */
    (APTR)Prm_SetBoardAttrsTagList, /* -78 */
    (APTR)Prm_AddIntServer,         /* -84 */
    (APTR)Prm_RemIntServer,         /* -90 */
    (APTR)Prm_AllocDMABuffer,       /* -96 */
    (APTR)Prm_FreeDMABuffer,        /* -102 */
    (APTR)Prm_GetPhysicalAddress,   /* -108 */
    (APTR)Prm_GetVirtualAddress,    /* -114 */
    (APTR)-1
};

static const ULONG InitTab[4] = {
    sizeof(struct PrometheusBase),
    (ULONG)FuncTab,
    (ULONG)0,
    (ULONG)LibInit
};

static const struct Resident ROMTag;   /* self-ref for rt_MatchTag */

static const struct Resident ROMTag = {
    RTC_MATCHWORD,
    (struct Resident *)&ROMTag,
    (APTR)(&ROMTag + 1),
    RTF_AUTOINIT,
    LIBVERSION,
    NT_LIBRARY,
    0,
    (char *)LibName,
    (char *)LibIdString,
    (APTR)InitTab
};
