/*
 * pcie_library.c -- pcie.library (and its bcmpcie.library alias): the
 * OpenPCI v3 / bcmpcie-compatible PCI bus library for the `pcibridge`
 * Zorro III card in its product-7 personality.
 *
 * Written from docs/pcie-library.md, which records the ABI and the
 * design; it is NOT derived from any third-party library source (that
 * source is MPL-2.0 and sits behind the licensing firewall in
 * CLAUDE.md). Section numbers in comments refer to that document.
 *
 * ROM-safe by construction (section 2): there are no writable statics.
 * Everything mutable lives in one AllocMem'd `struct PcieShared`, reached
 * through the library base; the only file-scope objects are const tables
 * and strings. exec is reached through the architectural pointer at
 * address 4, never a SysBase global.
 *
 * Two library bases (pcie.library, bcmpcie.library) share that one state,
 * so a driver opening either name sees the same devices, ownership and
 * interrupt bookkeeping.
 */

#include <exec/types.h>
#include <exec/resident.h>
#include <exec/libraries.h>
#include <exec/execbase.h>
#include <exec/memory.h>
#include <exec/interrupts.h>
#include <exec/lists.h>
#include <hardware/intbits.h>
#include <dos/dos.h>
#include <proto/exec.h>
#include <proto/expansion.h>
#include <libraries/configvars.h>
#include <utility/tagitem.h>
#include <utility/hooks.h>
#include <stdarg.h>

#include <libraries/pcie.h>
#include "pcie_card.h"

/* exec via the fixed pointer at address 4 -- no writable global
 * (section 2). Defined AFTER the proto headers, which only extern-
 * declare SysBase for their inline call macros to name. */
#undef SysBase
#define SysBase (*(struct ExecBase **)4UL)

/* ---- identity ------------------------------------------------------- */

#define LIBVERSION  3 /* >= MIN_OPENPCI_VERSION, so an OpenLibrary asking
                       * for the interface version succeeds (section 2) */
#define LIBREVISION 3

static const char name_pcie[]  = "pcie.library";
static const char name_bcm[]   = "bcmpcie.library";
static const char id_pcie[]    =
    "$VER: pcie.library 3.3 (27.12.2026) m68k-machine\r\n";
static const char id_bcm[]     =
    "$VER: bcmpcie.library 3.3 (27.12.2026) pcie.library alias\r\n";
static const char exp_name[]   = "expansion.library";

/* ---- config-space constants used by this library's own enumeration -- */

#define CFG_VENDOR_DEVICE 0x00
#define CFG_COMMAND       0x04
#define CFG_STATUS        0x06
#define CFG_REVISION      0x08
#define CFG_INTERFACE     0x09
#define CFG_SUBCLASS      0x0A
#define CFG_CLASS         0x0B
#define CFG_HEADER_TYPE   0x0E
#define CFG_SECONDARY_BUS 0x19 /* of a bridge */
#define CFG_BAR0          0x10
#define CFG_SUBSYS_VENDOR 0x2C
#define CFG_SUBSYS_ID     0x2E
#define CFG_CAP_PTR       0x34
#define CFG_INT_PIN       0x3D

#define CAP_ID_MSI  0x05
#define CAP_ID_MSIX 0x11

#define CMD_MEMORY  0x0002U
#define CMD_MASTER  0x0004U
#define CMD_INTX_DISABLE 0x0400U /* PCI 2.3 */

#define STATUS_CAPLIST 0x0010U

#define PCIE_MAX_DEVS 64

/* ---- state ----------------------------------------------------------- */

struct PcieDev {
    struct pci_dev pub;       /* what callers see; MUST stay first */
    UBYTE  bus, dev, fn, intpin;
    UBYTE  revision, header;
    UWORD  subvendor, subdevice;
    ULONG  barpci[6];         /* PCI bus address, low 32 bits */
    ULONG  barhi[6];          /* its high 32 bits (a 64-bit BAR above 4 GiB) */
    ULONG  barlen[6];         /* 0 = unassigned (barpci may be 0 when set:
                               * 0xC0_0000_0000 has a zero low half) */
    struct Interrupt *client; /* the registered INTx server, or NULL */
    ULONG  slots;             /* message slots held (section 8.5) */
    UBYTE  vec_alloc;         /* AllocIntVectors held */
    UBYTE  vec_type;          /* PCI_IRQ_*; 0 = held after a failed write */
    UBYTE  masked;            /* INTx: the vector's holder masked it */
    UBYTE  intx_off;          /* CheckSetINTxMask() set INTx Disable */
};

struct DmaNode {
    struct MinNode node;
    APTR  mem;
    ULONG size;
};

/* One RAM region of the host's DMA map: addresses [guest, guest+len) are at
 * bus address bus_hi:bus_lo (+ offset). Straight from PCIB_DMA_TABLE. */
struct DmaMapEntry {
    ULONG guest, len, bus_hi, bus_lo;
};

struct PcieShared {
    struct ConfigDev *board;
    UBYTE *regs;              /* the pcibridge board (cd_BoardAddr) */
    UBYTE *aperture;          /* regs + PCIB_APERTURE_OFFSET */

    /* Host policy (docs/pcie-library.md section 14), read once at init. */
    ULONG features;           /* PCIB_FEATURES */
    ULONG win_base, win_len;  /* the PCI memory window BARs live in */
    ULONG win_end;            /* win_base + win_len, saturated at 2^32 - 1 */
    ULONG win_last;           /* the window's last byte (inclusive: safe at 4 GiB) */
    BOOL  no_placement;       /* the host's window is malformed: place nothing */
    BOOL  dma_mapped;         /* DMA_MAP advertised: the table is authoritative */
    ULONG bank_base;          /* PCI address the aperture's byte 0 maps to */
    /* Aperture slices (docs/pcibridge-protocol.md section 5a), when the
     * bridge has them: slice s maps aperture [s*slice_bytes, +slice_bytes)
     * to PCI slice_hi[s]:slice_lo[s]. A run of slices programmed back to back
     * ends (exclusive) at slice_end[s]; 0 = the slice is free. (ULONG, not
     * UBYTE: gcc turns a byte-fill loop into a memset call, and there is no
     * libc here.) */
    BOOL  sliced;
    ULONG nslices, slice_shift, slice_bytes;
    ULONG slice_hi[PCIB_SLICES_MAX], slice_lo[PCIB_SLICES_MAX];
    ULONG slice_end[PCIB_SLICES_MAX];
    ULONG alloc_end;          /* end of the region the library may allocate BARs in */
    BOOL  preassigned;        /* firmware placed the BARs: keep them */
    ULONG dma_count;          /* 0 = bus address == guest address (legacy) */
    struct DmaMapEntry dmap[PCIB_DMA_REGIONS_MAX];

    ULONG  ndevs;
    struct PcieDev devs[PCIE_MAX_DEVS];

    struct Interrupt ports_server; /* the one INTB_PORTS server */
    ULONG  server_clients;         /* clients riding it */

    BOOL   messages;               /* the host takes MSI and MSI-X */
    struct Interrupt *msg_client[PCIB_MSG_SLOTS_MAX]; /* by slot */
    ULONG  msg_vector[PCIB_MSG_SLOTS_MAX]; /* its number for the client */

    struct MinList dma;       /* DmaNode list */
    APTR   seglist;
    struct Library *bases[2];
};

struct PcieBase {
    struct Library lib;
    struct PcieShared *sh;
};

/* ---- diagnostics (RawDoFmt -> RawPutChar; no debug.lib) --------------- */

extern void pcie_putch(void);

static void dbg(const char *fmt, ...)
{
    va_list ap;

    va_start(ap, fmt);
    RawDoFmt((CONST_STRPTR)fmt, (APTR)ap, (void (*)())pcie_putch, NULL);
    va_end(ap);
}

/* ---- the config-cycle helper (docs/pcibridge-protocol.md section 4) --
 * Returns the DECODED VALUE the card latches -- real PCI values, so unlike
 * prometheus.library no offset swapping happens anywhere in this file
 * (section 6.1). Disable()-wrapped: the register file is shared state. */
static ULONG cfg_cycle(struct PcieShared *sh, UBYTE bus, UBYTE dev, UBYTE fn,
                       ULONG offset, UBYTE width, UBYTE op, ULONG wdata)
{
    UBYTE *regs = sh->regs;
    ULONG addr = ((ULONG)bus << 20) | ((ULONG)dev << 15) |
                 ((ULONG)fn << 12) | (offset & 0x0FFFUL);
    UBYTE status;
    BOOL rejected = FALSE;
    ULONG result = 0xFFFFFFFFUL;

    if (width == 1)
        result = 0xFFUL;
    else if (width == 2)
        result = 0xFFFFUL;

    Disable();

    if (op == PCIB_OP_WRITE)
        *(volatile ULONG *)(regs + PCIB_CFG_DATA) = wdata;

    *(volatile ULONG *)(regs + PCIB_CFG_ADDR) = addr;
    *(volatile UBYTE *)(regs + PCIB_CFG_WIDTH + 3) = width;
    *(volatile UBYTE *)(regs + PCIB_CFG_OP + 3) = op;

    status = *(volatile UBYTE *)(regs + PCIB_CFG_STATUS + 3);

    if (status & PCIB_STATUS_REJECTED) {
        rejected = TRUE;
    } else if (op == PCIB_OP_READ) {
        result = *(volatile ULONG *)(regs + PCIB_CFG_DATA);
    }

    *(volatile UBYTE *)(regs + PCIB_CFG_STATUS + 3) = 0xFF; /* W1C */

    Enable();

    /* Serial output after interrupts are back on, not during the window. */
    if (rejected)
        dbg("pcie.library: CFG_OP REJECTED %02lx:%02lx.%lx off $%03lx "
            "width %ld op %ld\n", (ULONG)bus, (ULONG)dev, (ULONG)fn,
            offset, (ULONG)width, (ULONG)op);
    return result;
}

static ULONG dev_cfg(struct PcieShared *sh, const struct PcieDev *d,
                     ULONG offset, UBYTE width)
{
    return cfg_cycle(sh, d->bus, d->dev, d->fn, offset, width,
                     PCIB_OP_READ, 0);
}

static void dev_cfg_w(struct PcieShared *sh, const struct PcieDev *d,
                      ULONG offset, UBYTE width, ULONG value)
{
    cfg_cycle(sh, d->bus, d->dev, d->fn, offset, width, PCIB_OP_WRITE, value);
}

/* ---- device lookup / validation -------------------------------------- */

/* Any pointer the library did not hand out is "no such device", never
 * dereferenced (section 3.2). */
static struct PcieDev *valid_dev(struct PcieShared *sh, const struct pci_dev *p)
{
    ULONG off;

    if (!p || (ULONG)p < (ULONG)sh->devs)
        return NULL;
    off = (ULONG)p - (ULONG)sh->devs;
    if (off >= sh->ndevs * sizeof(struct PcieDev) ||
        (off % sizeof(struct PcieDev)) != 0)
        return NULL;
    return (struct PcieDev *)p;
}

static ULONG dev_class(const struct PcieDev *d)
{
    return d->pub.devclass;
}

/* ---- host policy: where BARs live, and what bus addresses RAM has ----------
 * (docs/pcie-library.md section 14, docs/pcibridge-protocol.md section 4a).
 * Read once at init. A host that says nothing leaves every register 0, which
 * is the legacy contract: the library owns the fixed region and bus address
 * == guest address. */
static ULONG rd_reg(struct PcieShared *sh, ULONG off)
{
    return *(volatile ULONG *)(sh->regs + off);
}

static void read_policy(struct PcieShared *sh)
{
    ULONG i;
    const char *policy;

    sh->features = rd_reg(sh, PCIB_FEATURES);
    sh->win_base = PCIB_PCI_MEM_BASE;
    sh->win_len = PCIB_PCI_MEM_BYTES;
    sh->preassigned = FALSE;
    sh->no_placement = FALSE;
    policy = "legacy fixed BAR region";

    if (sh->features & PCIB_FEAT_HOST_WINDOW) {
        ULONG base = rd_reg(sh, PCIB_WINDOW_BASE);
        ULONG len = rd_reg(sh, PCIB_WINDOW_LEN);
        ULONG end = base + len;

        if (len != 0 && (end >= base || end == 0 /* ends exactly at 4 GiB */)) {
            sh->win_base = base;
            sh->win_len = len;
            sh->preassigned = (sh->features & PCIB_FEAT_BARS_PREASSIGNED) != 0;
            policy = sh->preassigned ? "BARs preassigned by the host"
                                     : "BARs allocated in the host window";
        } else {
            /* The host SAID there is a window but it is garbage. Do not
             * guess a region and rewrite firmware's BARs into it (the
             * bridge may not route it): place nothing. */
            sh->no_placement = TRUE;
            policy = "host window malformed -- NO BAR placement";
            dbg("pcie.library: host window $%08lx+$%08lx is malformed -- "
                "placing no BARs\n", base, len);
        }
    }

    sh->win_end = sh->win_base + sh->win_len;
    if (sh->win_end < sh->win_base)
        sh->win_end = 0xFFFFFFFFUL; /* a window ending exactly at 4 GiB */
    sh->win_last = sh->win_base + (sh->win_len - 1UL); /* len >= 1; no wrap */

    /* The library may allocate BARs only inside the part of the window the
     * 8 MB aperture can reach, starting at the window base. */
    {
        ULONG span = sh->win_len < PCIB_APERTURE_BYTES ? sh->win_len
                                                       : PCIB_APERTURE_BYTES;
        sh->alloc_end = sh->win_base + span;
        if (sh->alloc_end < sh->win_base)
            sh->alloc_end = 0xFFFFFFFFUL;
    }

    /* Slices: a power-of-two count up to what this library tracks, so the
     * slice size is a shift of the aperture (no division on the 68k). */
    sh->sliced = FALSE;
    if (sh->features & PCIB_FEAT_SLICES) {
        ULONG n = rd_reg(sh, PCIB_SLICE_COUNT), shift = 0;

        while (shift < 31 && (1UL << shift) < n)
            shift++;
        if (n != 0 && n == (1UL << shift) && n <= PCIB_SLICES_MAX) {
            sh->sliced = TRUE;
            sh->nslices = n;
            sh->slice_bytes = PCIB_APERTURE_BYTES >> shift;
            for (sh->slice_shift = 0;
                 (1UL << sh->slice_shift) < sh->slice_bytes; sh->slice_shift++)
                ;
        } else {
            dbg("pcie.library: the bridge offers %ld aperture slices -- not "
                "a power of two up to %ld, so not used\n", (LONG)n,
                (LONG)PCIB_SLICES_MAX);
        }
    }

    sh->dma_count = 0;
    sh->dma_mapped = (sh->features & PCIB_FEAT_DMA_MAP) != 0;
    if (sh->dma_mapped) {
        ULONG n = rd_reg(sh, PCIB_DMA_COUNT);

        if (n > PCIB_DMA_REGIONS_MAX)
            n = PCIB_DMA_REGIONS_MAX;
        for (i = 0; i < n; i++) {
            ULONG at = PCIB_DMA_TABLE + i * PCIB_DMA_ENTRY_BYTES;
            struct DmaMapEntry e;

            e.guest = rd_reg(sh, at);
            e.len = rd_reg(sh, at + 4);
            e.bus_hi = rd_reg(sh, at + 8);
            e.bus_lo = rd_reg(sh, at + 12);
            if (e.len == 0)
                continue; /* an unused/unmapped slot */
            sh->dmap[sh->dma_count++] = e;
        }
        if (sh->dma_count == 0)
            dbg("pcie.library: the host advertises a DMA map but published no "
                "usable region -- DMA translation will FAIL, not fall back to "
                "the identity\n");
    }

    dbg("pcie.library: policy: %s, window $%08lx+$%08lx, DMA map %ld "
        "region(s), aperture %s\n", policy, sh->win_base, sh->win_len,
        (LONG)sh->dma_count, sh->sliced ? "sliced" : "one bank");
    for (i = 0; i < sh->dma_count; i++)
        dbg("pcie.library:   RAM $%08lx+$%08lx -> bus $%08lx:%08lx\n",
            sh->dmap[i].guest, sh->dmap[i].len, sh->dmap[i].bus_hi,
            sh->dmap[i].bus_lo);
}

/* Guest RAM address -> the bus address a device uses, or FALSE if no device
 * can address it (not RAM, or its bus address does not fit the 32 bits a
 * driver can express). */
static BOOL ram_to_bus(struct PcieShared *sh, ULONG a, ULONG *bus)
{
    ULONG i;

    if (!TypeOfMem((APTR)a))
        return FALSE; /* not RAM, whatever the host's table says */
    if (!sh->dma_mapped) {
        *bus = a; /* legacy: bus address == guest address */
        return *bus != 0;
    }
    /* The host said bus addresses differ from guest addresses: its table is
     * authoritative. An empty table, or an address in no region, FAILS; it
     * must never degrade to the identity (a device would DMA to the wrong
     * host memory, silently). */
    for (i = 0; i < sh->dma_count; i++) {
        const struct DmaMapEntry *e = &sh->dmap[i];

        if (a >= e->guest && a - e->guest < e->len) {
            ULONG sum = e->bus_lo + (a - e->guest);

            if (e->bus_hi != 0 || sum < e->bus_lo)
                return FALSE; /* beyond 4 GiB: not expressible, not truncated */
            *bus = sum;
            /* A bus address of 0 cannot be told from "not translatable" in
             * an API that returns NULL for failure: refuse it. */
            return sum != 0;
        }
    }
    return FALSE;
}

/* The inverse: a bus address inside a mapped RAM region -> guest address. */
static BOOL bus_to_ram(struct PcieShared *sh, ULONG a, ULONG *ram)
{
    ULONG i;

    if (!sh->dma_mapped) {
        if (!TypeOfMem((APTR)a))
            return FALSE;
        *ram = a;
        return TRUE;
    }
    for (i = 0; i < sh->dma_count; i++) {
        const struct DmaMapEntry *e = &sh->dmap[i];

        if (e->bus_hi == 0 && a >= e->bus_lo && a - e->bus_lo < e->len) {
            ULONG g = e->guest + (a - e->bus_lo);

            /* Guest address 0 is as unrepresentable as bus address 0 in an
             * API whose failure value is NULL: refuse it, symmetrically. */
            if (g == 0 || !TypeOfMem((APTR)g))
                return FALSE;
            *ram = g;
            return TRUE;
        }
    }
    return FALSE;
}

/* After enumeration: pick the aperture bank (the PCI address its byte 0
 * maps to) and compute each BAR's CPU-visible address. With the library
 * allocating, the bank is simply the window base. With firmware's BARs it is
 * the lowest BAR the 8 MB aperture can hold, and any BAR that does not fit
 * the bank (or is bigger than it, a 16 MB VGA BAR) is left unmapped, said
 * aloud, never truncated. */
static void unmap_bar(struct PcieDev *d, ULONG b)
{
    d->barpci[b] = 0;
    d->barhi[b] = 0;
    d->barlen[b] = 0;
    d->pub.base_size[b] = 0;
    d->pub.base_address[b] = 0;
}

static void map_bars_banked(struct PcieShared *sh)
{
    ULONG i, b, best_count = 0, best_size = 0;

    /* The card keeps its slice state across a warm reboot (it has no reset
     * of its own): an earlier library may have left the aperture sliced. */
    if (sh->features & PCIB_FEAT_SLICES)
        *(volatile ULONG *)(sh->regs + PCIB_SLICE_CONTROL) = 0;
    sh->bank_base = sh->win_base;
    if (sh->preassigned) {
        /* Firmware's BARs can be anywhere in the window. The aperture is one
         * 8 MB bank, so choose the bank that covers the MOST BARs (then the
         * most bytes; ties go to the lowest), trying each mappable BAR's
         * address as a candidate bank base. */
        for (i = 0; i < sh->ndevs; i++)
            for (b = 0; b < 6; b++) {
                ULONG cand = sh->devs[i].barpci[b], count = 0, size = 0;
                ULONG j, c;

                if (!sh->devs[i].barlen[b] ||
                    sh->devs[i].barlen[b] > PCIB_APERTURE_BYTES)
                    continue;
                for (j = 0; j < sh->ndevs; j++)
                    for (c = 0; c < 6; c++) {
                        ULONG a2 = sh->devs[j].barpci[c];
                        ULONG l2 = sh->devs[j].barlen[c];

                        if (l2 && l2 <= PCIB_APERTURE_BYTES && a2 >= cand &&
                            a2 - cand <= PCIB_APERTURE_BYTES - l2) {
                            count++;
                            size += l2;
                        }
                    }
                if (count > best_count || (count == best_count &&
                    (size > best_size || (size == best_size &&
                                          cand < sh->bank_base)))) {
                    best_count = count;
                    best_size = size;
                    sh->bank_base = cand;
                }
            }
    }

    for (i = 0; i < sh->ndevs; i++)
        for (b = 0; b < 6; b++) {
            struct PcieDev *d = &sh->devs[i];
            ULONG addr = d->barpci[b], len = d->barlen[b];

            if (!len)
                continue;
            if (addr < sh->bank_base ||
                len > PCIB_APERTURE_BYTES ||
                addr - sh->bank_base > PCIB_APERTURE_BYTES - len) {
                dbg("pcie.library: %02lx:%02lx.%lx BAR%ld (PCI $%08lx size "
                    "$%06lx) does not fit the aperture -- unmapped\n",
                    (ULONG)d->bus, (ULONG)d->dev, (ULONG)d->fn, (LONG)b,
                    addr, len);
                unmap_bar(d, b);
                continue;
            }
            d->pub.base_address[b] = (ULONG)sh->aperture +
                                     (addr - sh->bank_base);
        }
    *(volatile ULONG *)(sh->regs + PCIB_APERTURE_BASE) = sh->bank_base;
}

/* Sliced aperture: each BAR goes through a slice (or a run of them) whose
 * base is the BAR's address rounded down to the slice size, so BARs firmware
 * packed together share one, and a BAR anywhere in 64-bit PCI space is
 * reachable. The smallest go first: the aperture is 8 MB, and a graphics
 * card's frame buffer must not leave another card's registers without a slice.
 * A BAR that no free run can take is left unmapped, said aloud. */
static void map_bars_sliced(struct PcieShared *sh)
{
    ULONG i, b, s, m;
    ULONG sb = sh->slice_bytes;

    for (;;) {
        struct PcieDev *d = NULL;
        ULONG lo, hi, len, base, n, run, at = 0;
        BOOL done = FALSE;

        for (i = 0; i < sh->ndevs; i++)
            for (b = 0; b < 6; b++) {
                struct PcieDev *c = &sh->devs[i];

                if (c->barlen[b] && !c->pub.base_address[b] &&
                    (!d || c->barlen[b] < d->barlen[at])) {
                    d = c;
                    at = b;
                }
            }
        if (!d)
            break;
        b = at;
        lo = d->barpci[b];
        hi = d->barhi[b];
        len = d->barlen[b];

        if (len > PCIB_APERTURE_BYTES) {
            dbg("pcie.library: %02lx:%02lx.%lx BAR%ld (size $%08lx) is "
                "bigger than the aperture -- unmapped\n", (ULONG)d->bus,
                (ULONG)d->dev, (ULONG)d->fn, (LONG)b, len);
            unmap_bar(d, b);
            continue;
        }
        /* Already covered by a slice run? (Differences, never ends: an
         * end can be exactly 2^32.) */
        for (s = 0; s < sh->nslices && !done; s++) {
            ULONG room;

            if (!sh->slice_end[s] || sh->slice_hi[s] != hi ||
                lo < sh->slice_lo[s])
                continue;
            room = (sh->slice_end[s] - s) << sh->slice_shift;
            if (len <= room && lo - sh->slice_lo[s] <= room - len) {
                d->pub.base_address[b] = (ULONG)sh->aperture +
                    (s << sh->slice_shift) + (lo - sh->slice_lo[s]);
                done = TRUE;
            }
        }
        if (done)
            continue;
        /* A new run: n slices from base, which is lo rounded down. */
        base = lo & ~(sb - 1UL);
        n = ((lo - base) + len + (sb - 1UL)) >> sh->slice_shift;
        for (s = 0; s + n <= sh->nslices && !done; s++) {
            for (run = 0; run < n && !sh->slice_end[s + run]; run++)
                ;
            if (run < n)
                continue;
            for (m = 0; m < n; m++) {
                ULONG mlo = base + (m << sh->slice_shift);

                sh->slice_end[s + m] = s + n;
                sh->slice_lo[s + m] = mlo;
                sh->slice_hi[s + m] = hi + (mlo < base ? 1UL : 0UL);
            }
            d->pub.base_address[b] = (ULONG)sh->aperture +
                                     (s << sh->slice_shift) + (lo - base);
            done = TRUE;
        }
        if (!done) {
            dbg("pcie.library: %02lx:%02lx.%lx BAR%ld (PCI $%08lx:%08lx "
                "size $%06lx): no free aperture slice -- unmapped\n",
                (ULONG)d->bus, (ULONG)d->dev, (ULONG)d->fn, (LONG)b, hi,
                lo, len);
            unmap_bar(d, b);
        }
    }

    for (s = 0; s < sh->nslices; s++) {
        *(volatile ULONG *)(sh->regs + PCIB_SLICE_TABLE +
                            s * PCIB_SLICE_ENTRY_BYTES) = sh->slice_hi[s];
        *(volatile ULONG *)(sh->regs + PCIB_SLICE_TABLE +
                            s * PCIB_SLICE_ENTRY_BYTES + 4) = sh->slice_lo[s];
        if (sh->slice_end[s] &&
            (s == 0 || sh->slice_end[s] != sh->slice_end[s - 1]))
            dbg("pcie.library: aperture slice %ld to %ld -> PCI "
                "$%08lx:%08lx\n", (LONG)s, (LONG)(sh->slice_end[s] - 1UL),
                sh->slice_hi[s], sh->slice_lo[s]);
    }
    *(volatile ULONG *)(sh->regs + PCIB_SLICE_CONTROL) = 1;
}

/* A BAR this large does not go through the aperture if the bridge has a place outside
 * the board (docs/pcibridge-protocol.md section 5c). */
#define DIRECT_FROM 0x100000UL

/* Have the system know of memory that no board announced. 68040.library, and others that
 * set up the MMU, map what is in expansion.library's list and in exec's memory. All other
 * addresses they may put on one page of RAM, without a word (docs/pcie-library.md section 14.9). They
 * come after this library if it is in the board's ROM. */
static BOOL announce(ULONG at, ULONG size)
{
    struct Library *ExpansionBase = OpenLibrary((CONST_STRPTR)exp_name, 36);
    struct ConfigDev *cd = NULL;

    if (!ExpansionBase)
        return FALSE;
    while ((cd = FindConfigDev(cd, PCIBRIDGE_MANUFACTURER, PCIB_DIRECT_PRODUCT)) != NULL)
        if ((ULONG)cd->cd_BoardAddr == at && (ULONG)cd->cd_BoardSize == size)
            break; /* by an earlier start */
    if (!cd && (cd = AllocConfigDev()) != NULL) {
        cd->cd_Rom.er_Type = ERT_ZORROIII;
        cd->cd_Rom.er_Product = PCIB_DIRECT_PRODUCT;
        cd->cd_Rom.er_Flags = ERFF_ZORRO_III;
        cd->cd_Rom.er_Manufacturer = PCIBRIDGE_MANUFACTURER;
        cd->cd_BoardAddr = (APTR)at;
        cd->cd_BoardSize = size;
        AddConfigDev(cd);
    }
    CloseLibrary(ExpansionBase);
    return cd != NULL;
}

/* The largest first, as they are the hardest to place. What is refused is left to the
 * aperture. */
static void map_bars_direct(struct PcieShared *sh)
{
    ULONG tried = 0xFFFFFFFFUL;

    *(volatile UBYTE *)(sh->regs + PCIB_DIRECT_OP + 3) = PCIB_DIRECT_OP_CLEAR;
    while (tried > DIRECT_FROM) {
        ULONG i, b, size = 0;

        for (i = 0; i < sh->ndevs; i++)
            for (b = 0; b < 6; b++) {
                ULONG len = sh->devs[i].barlen[b];

                if (len >= DIRECT_FROM && len < tried && len > size)
                    size = len;
            }
        if (!size)
            break;
        tried = size;
        for (i = 0; i < sh->ndevs; i++)
            for (b = 0; b < 6; b++) {
                struct PcieDev *d = &sh->devs[i];
                ULONG at;

                if (d->barlen[b] != size)
                    continue;
                *(volatile ULONG *)(sh->regs + PCIB_DIRECT_PCI_HIGH) = d->barhi[b];
                *(volatile ULONG *)(sh->regs + PCIB_DIRECT_PCI_LOW) = d->barpci[b];
                *(volatile ULONG *)(sh->regs + PCIB_DIRECT_LEN) = size;
                *(volatile UBYTE *)(sh->regs + PCIB_DIRECT_OP + 3) =
                    PCIB_DIRECT_OP_MAP;
                at = *(volatile ULONG *)(sh->regs + PCIB_DIRECT_GUEST);
                if (at && !announce(at, size)) {
                    dbg("pcie.library: no ConfigDev for $%08lx\n", at);
                    at = 0;
                }
                d->pub.base_address[b] = at;
                dbg("pcie.library: %02lx:%02lx.%lx BAR%ld (PCI $%08lx:%08lx "
                    "size $%08lx) is at $%08lx%s\n", (ULONG)d->bus,
                    (ULONG)d->dev, (ULONG)d->fn, (LONG)b, d->barhi[b],
                    d->barpci[b], size, at,
                    at ? "" : ": the bridge has no room, trying the aperture");
            }
    }
}

static void map_bars(struct PcieShared *sh)
{
    /* The aperture then takes what has no address yet, which only slices do. Not if
     * this library was loaded from a disk (the board's ROM has no segment list): 68040.library can have
     * set up the MMU by then, see announce(). */
    if (sh->sliced && (sh->features & PCIB_FEAT_DIRECT)) {
        if (!sh->seglist)
            map_bars_direct(sh);
        else
            dbg("pcie.library: loaded from a disk, so large BARs go through "
                "the aperture or nowhere\n");
    }
    if (sh->sliced)
        map_bars_sliced(sh);
    else
        map_bars_banked(sh);
}

/* ---- enumeration and BAR assignment (section 4) ----------------------- */

static void assign_bars(struct PcieShared *sh, struct PcieDev *d,
                        ULONG *next_free)
{
    UWORD cmd, orig_cmd;
    BOOL placed = FALSE, unplaced = FALSE;
    ULONG first_free = *next_free, found[6];
    int i, nbars;

    /* Offsets 0x10..0x27 are six BARs only in a type-0 header. A type-1
     * (PCI-PCI bridge) header has two and then bus-number and window
     * registers; a type-2 (CardBus) header has none there. Probing them
     * as BARs would scribble on a bridge's routing. */
    nbars = (d->header & 0x7F) == 0 ? 6 : (d->header & 0x7F) == 1 ? 2 : 0;

    cmd = (UWORD)dev_cfg(sh, d, CFG_COMMAND, 2);
    orig_cmd = cmd;
    /* A malformed host window: touch nothing. Nor a real host's bridge, which
     * refuses what is written to it, so that its BARs cannot be sized. */
    if (sh->no_placement || (sh->preassigned && (d->header & 0x7F) == 1)) {
        d->pub.master = cmd;
        return;
    }
    dev_cfg_w(sh, d, CFG_COMMAND, 2, (ULONG)(cmd & ~CMD_MEMORY));
    for (i = 0; i < nbars; i++)
        found[i] = dev_cfg(sh, d, CFG_BAR0 + (ULONG)i * 4, 4);

    for (i = 0; i < nbars; i++) {
        ULONG off = CFG_BAR0 + (ULONG)i * 4;
        ULONG orig, orig_hi = 0, probed, probed_hi = 0xFFFFFFFFUL;
        ULONG mask, size, aligned;
        int at = i;
        BOOL is64;

        orig = dev_cfg(sh, d, off, 4);

        if (orig & 1UL)
            continue; /* I/O BAR: not assigned (no I/O aperture) */

        is64 = ((orig >> 1) & 3UL) == 2UL;
        if (is64 && i + 1 >= nbars) {
            dbg("pcie.library: %02lx:%02lx.%lx BAR%ld claims 64 bits with no "
                "upper half -- ignored\n", (ULONG)d->bus, (ULONG)d->dev,
                (ULONG)d->fn, (LONG)i);
            continue;
        }

        dev_cfg_w(sh, d, off, 4, 0xFFFFFFFFUL);
        probed = dev_cfg(sh, d, off, 4);
        dev_cfg_w(sh, d, off, 4, orig);
        if (is64) {
            /* The upper half sizes the same way, and is not a BAR of its
             * own: the loop skips it. */
            orig_hi = dev_cfg(sh, d, off + 4, 4);
            dev_cfg_w(sh, d, off + 4, 4, 0xFFFFFFFFUL);
            probed_hi = dev_cfg(sh, d, off + 4, 4);
            dev_cfg_w(sh, d, off + 4, 4, orig_hi);
            i++;
        }

        mask = probed & ~0xFUL;
        if (mask == 0 && (!is64 || probed_hi == 0))
            continue; /* unimplemented: no writable address bit */
        /* Before the size: a 64-bit BAR of 4 GiB or more has its whole
         * low half (mask 0) as size, and must be said, not skipped. */
        if (is64 && (mask == 0 || probed_hi != 0xFFFFFFFFUL)) {
            dbg("pcie.library: %02lx:%02lx.%lx BAR%ld is 4 GiB or larger -- "
                "left alone\n", (ULONG)d->bus, (ULONG)d->dev, (ULONG)d->fn,
                (LONG)at);
            if ((orig & ~0xFUL) == 0 && orig_hi == 0)
                unplaced = TRUE;
            continue;
        }

        size = (~mask) + 1UL;
        if (size == 0)
            continue;

        if (sh->preassigned) {
            /* Firmware placed this BAR (and decoding): keep it. We only
             * sized it, and wrote the original back above. */
            ULONG addr = orig & ~0xFUL;

            if (orig_hi != 0) {
                /* Above 4 GiB, so outside the 32-bit window by definition:
                 * only an aperture slice reaches it. Refuse one that would
                 * run past the top of 64-bit space. */
                if (!sh->sliced ||
                    (orig_hi == 0xFFFFFFFFUL && size - 1UL > ~addr)) {
                    dbg("pcie.library: %02lx:%02lx.%lx BAR%ld (at "
                        "$%08lx:%08lx) is above 4 GiB and %s -- left alone\n",
                        (ULONG)d->bus, (ULONG)d->dev, (ULONG)d->fn,
                        (LONG)at, orig_hi, addr,
                        sh->sliced ? "wraps" : "the bridge has no slices");
                    continue;
                }
            } else if (addr == 0 || addr < sh->win_base ||
                       addr > sh->win_last ||
                       size - 1UL > sh->win_last - addr) {
                /* Inclusive-last comparison (a window may end exactly at
                 * 4 GiB): reject a BAR below OR above the window BEFORE
                 * subtracting, or win_last - addr wraps and an above-window
                 * BAR looks inside. */
                dbg("pcie.library: %02lx:%02lx.%lx BAR%ld (at $%08lx size "
                    "$%06lx) is unassigned or outside the host window -- "
                    "left alone\n", (ULONG)d->bus, (ULONG)d->dev,
                    (ULONG)d->fn, (LONG)at, addr, size);
                /* Not any address outside: the host names one window, and can
                 * have more. */
                if (addr == 0)
                    unplaced = TRUE;
                continue;
            }
            d->barpci[at] = addr;
            d->barhi[at] = orig_hi;
            d->barlen[at] = size;
            d->pub.base_size[at] = probed;
            placed = TRUE;
            dbg("pcie.library: %02lx:%02lx.%lx BAR%ld kept at PCI "
                "$%08lx:%08lx size $%06lx (firmware)\n", (ULONG)d->bus,
                (ULONG)d->dev, (ULONG)d->fn, (LONG)at, orig_hi, addr, size);
            continue;
        }

        aligned = (*next_free + (size - 1UL)) & ~(size - 1UL);
        if (aligned < *next_free ||
            aligned + size < aligned ||
            aligned + size > sh->alloc_end) { /* alloc_end <= 2^32-1: allocation stays below 4 GiB */
            dbg("pcie.library: %02lx:%02lx.%lx BAR%ld (size $%06lx) does "
                "not fit the PCI memory region -- left unassigned\n",
                (ULONG)d->bus, (ULONG)d->dev, (ULONG)d->fn, (LONG)at, size);
            if ((orig & ~0xFUL) == 0 && orig_hi == 0)
                unplaced = TRUE;
            continue;
        }

        d->barpci[at] = aligned;
        d->barhi[at] = 0;
        d->barlen[at] = size;
        d->pub.base_size[at] = probed; /* probe read-back (section 5.2) */
        placed = TRUE;
        *next_free = aligned + size;

        dev_cfg_w(sh, d, off, 4, aligned);
        if (is64)
            dev_cfg_w(sh, d, off + 4, 4, 0); /* below 4 GiB */

        dbg("pcie.library: %02lx:%02lx.%lx BAR%ld -> PCI $%08lx size "
            "$%06lx\n", (ULONG)d->bus, (ULONG)d->dev, (ULONG)d->fn,
            (LONG)at, aligned, size);
    }

    /* Decoding goes for all BARs of a function at once. On a real host, if it
     * was off and a BAR is still at address 0, that one would answer there: none
     * is used, and decoding stays off. */
    if (unplaced && !(orig_cmd & CMD_MEMORY) &&
        (sh->features & PCIB_FEAT_HOST_WINDOW)) {
        dbg("pcie.library: %02lx:%02lx.%lx has a BAR nobody placed and was "
            "off -- it stays off, and none of its BARs is mapped\n",
            (ULONG)d->bus, (ULONG)d->dev, (ULONG)d->fn);
        for (i = 0; i < 6; i++)
            unmap_bar(d, (ULONG)i);
        /* What it was given is the next one's. */
        for (i = 0; i < nbars; i++)
            dev_cfg_w(sh, d, CFG_BAR0 + (ULONG)i * 4, 4, found[i]);
        *next_free = first_free;
        placed = FALSE;
    }

    /* Bus mastering stays as it was found, for the driver to turn on with
     * pci_set_master() once it has reset its function: one that ran before a
     * warm reboot can still have the last boot's buffers
     * (docs/pcie-library.md section 4.3). Memory decode only if a BAR was actually placed, or firmware already had it on. A BAR
     * the library refused to place must not be left decoding at whatever
     * address it happens to hold (0 can be RAM on a real host). Everything
     * else in COMMAND is kept. */
    cmd = (UWORD)(cmd | (placed ? CMD_MEMORY : 0) |
                  (orig_cmd & CMD_MEMORY));
    dev_cfg_w(sh, d, CFG_COMMAND, 2, cmd);
    d->pub.master = cmd;
}

static BOOL record_function(struct PcieShared *sh, UBYTE bus, UBYTE dev,
                            UBYTE fn, ULONG *next_free)
{
    struct PcieDev *d;
    ULONG vd, cls;

    if (sh->ndevs >= PCIE_MAX_DEVS)
        return FALSE;

    d = &sh->devs[sh->ndevs];
    d->bus = bus;
    d->dev = dev;
    d->fn = fn;

    vd = cfg_cycle(sh, bus, dev, fn, CFG_VENDOR_DEVICE, 4, PCIB_OP_READ, 0);
    d->pub.vendor = (UWORD)(vd & 0xFFFFUL);
    d->pub.device = (UWORD)(vd >> 16);
    d->pub.devfn = (UBYTE)((dev << 3) | fn);

    cls = dev_cfg(sh, d, CFG_REVISION, 4);          /* class<<8 | revision */
    d->revision = (UBYTE)(cls & 0xFF);
    d->pub.devclass = cls >> 8;
    d->header = (UBYTE)dev_cfg(sh, d, CFG_HEADER_TYPE, 1);
    d->pub.hdr_type = d->header & 0x7F;
    d->subvendor = (UWORD)dev_cfg(sh, d, CFG_SUBSYS_VENDOR, 2);
    d->subdevice = (UWORD)dev_cfg(sh, d, CFG_SUBSYS_ID, 2);
    d->intpin = (UBYTE)dev_cfg(sh, d, CFG_INT_PIN, 1);
    d->pub.irq = (d->intpin >= 1 && d->intpin <= 4) ? d->intpin : 0;

    dbg("pcie.library: found %04lx:%04lx at %02lx:%02lx.%lx\n",
        (ULONG)d->pub.vendor, (ULONG)d->pub.device,
        (ULONG)bus, (ULONG)dev, (ULONG)fn);

    assign_bars(sh, d, next_free);

    sh->ndevs++;
    return TRUE;
}

/* One bus (section 4): devices 0-31, function 0 always, functions 1-7 only
 * under the multifunction header bit. FALSE: the device cap was reached. */
static BOOL scan_bus(struct PcieShared *sh, UBYTE bus, ULONG *next_free)
{
    UWORD dev;

    for (dev = 0; dev < 32; dev++) {
        UBYTE fn, fns = 1;

        for (fn = 0; fn < fns; fn++) {
            ULONG vd = cfg_cycle(sh, bus, (UBYTE)dev, fn, CFG_VENDOR_DEVICE,
                                 4, PCIB_OP_READ, 0);

            if ((UWORD)(vd & 0xFFFFUL) == 0xFFFF)
                continue; /* without function 0, no others */
            if (!record_function(sh, bus, (UBYTE)dev, fn, next_free)) {
                dbg("pcie.library: device cap (%ld) reached\n",
                    (LONG)PCIE_MAX_DEVS);
                return FALSE;
            }
            if (fn == 0 && (sh->devs[sh->ndevs - 1].header & 0x80))
                fns = 8;
        }
    }
    return TRUE;
}

/* The bus behind a bridge, or 0. Only where firmware has numbered the buses and
 * placed what is on them: this library programs no bridge. A bus is always
 * numbered higher than the one its bridge is on, and has one bridge. */
static UBYTE bus_behind(struct PcieShared *sh, ULONG at)
{
    struct PcieDev *d = &sh->devs[at];
    UBYTE behind;
    ULONG i;

    if (!sh->preassigned || (d->header & 0x7F) != 1)
        return 0;
    behind = (UBYTE)dev_cfg(sh, d, CFG_SECONDARY_BUS, 1);
    if (behind <= d->bus)
        return 0;
    for (i = 0; i < sh->ndevs; i++) {
        if (sh->devs[i].bus == behind)
            return 0;
    }
    return behind;
}

/* Bus 0, and those behind the bridges found so far, theirs after them. */
static void enumerate(struct PcieShared *sh)
{
    ULONG i, next_free = sh->win_base;
    BOOL room = scan_bus(sh, 0, &next_free);

    for (i = 0; room && i < sh->ndevs; i++) {
        UBYTE behind = bus_behind(sh, i);

        if (behind)
            room = scan_bus(sh, behind, &next_free);
    }

    /* Link the (private) next/pred pointers in enumeration order, on
     * every exit path of the scan. */
    for (i = 0; i < sh->ndevs; i++) {
        sh->devs[i].pub.next =
            (i + 1 < sh->ndevs) ? &sh->devs[i + 1].pub : NULL;
        sh->devs[i].pub.pred = i ? &sh->devs[i - 1].pub : NULL;
    }
}

/* ---- tag iteration (own, so no utility.library / amiga.lib needed) ---- */

static const struct TagItem *next_tag(const struct TagItem **ip)
{
    const struct TagItem *t = *ip;

    while (t) {
        switch (t->ti_Tag) {
        case TAG_DONE:
            *ip = NULL;
            return NULL;
        case TAG_IGNORE:
            t++;
            break;
        case TAG_MORE:
            t = (const struct TagItem *)t->ti_Data;
            break;
        case TAG_SKIP:
            t += t->ti_Data + 1;
            break;
        default:
            *ip = t + 1;
            return t;
        }
    }
    *ip = NULL;
    return NULL;
}

/* ---- port and memory-window I/O (section 6.2) ------------------------ */

static UWORD swap16(UWORD v) { return (UWORD)((v << 8) | (v >> 8)); }
static ULONG swap32(ULONG v)
{
    return (v << 24) | ((v & 0xFF00UL) << 8) | ((v >> 8) & 0xFF00UL) |
           (v >> 24);
}

static UWORD Lpci_bus(void)
{
    return PCIE_BUS_ID;
}

static UBYTE Lpci_inb(APTR a __asm("a0"))
{
    return a ? *(volatile UBYTE *)a : 0xFF;
}

static void Lpci_outb(UBYTE v __asm("d0"), APTR a __asm("a0"))
{
    if (a)
        *(volatile UBYTE *)a = v;
}

static UWORD Lpci_inw(APTR a __asm("a0"))
{
    return a ? swap16(*(volatile UWORD *)a) : 0xFFFF;
}

static void Lpci_outw(UWORD v __asm("d0"), APTR a __asm("a0"))
{
    if (a)
        *(volatile UWORD *)a = swap16(v);
}

static ULONG Lpci_inl(APTR a __asm("a0"))
{
    return a ? swap32(*(volatile ULONG *)a) : 0xFFFFFFFFUL;
}

static void Lpci_outl(ULONG v __asm("d0"), APTR a __asm("a0"))
{
    if (a)
        *(volatile ULONG *)a = swap32(v);
}

/* The three copy calls are plain CopyMem over the aperture: a byte
 * stream, byte order not adjusted (section 6.2). */
static void Lcopy(APTR src __asm("a0"), APTR dst __asm("a1"),
                  ULONG n __asm("d0"))
{
    if (src && dst && n)
        CopyMem(src, dst, n);
}

/* ---- find ------------------------------------------------------------- */

/* Where a walk resumes. FALSE iff `prev` is not a device this library
 * issued (a foreign continuation is never dereferenced). */
static BOOL find_next(struct PcieShared *sh, struct pci_dev *prev,
                      ULONG *start)
{
    if (prev) {
        struct PcieDev *p = valid_dev(sh, prev);
        if (!p)
            return FALSE;
        *start = (ULONG)(p - sh->devs) + 1;
    } else {
        *start = 0;
    }
    return TRUE;
}

static struct pci_dev *Lpci_find_device(UWORD vendor __asm("d0"),
                                        UWORD device __asm("d1"),
                                        struct pci_dev *prev __asm("a0"),
                                        struct PcieBase *b __asm("a6"))
{
    struct PcieShared *sh = b->sh;
    ULONG i;

    if (!find_next(sh, prev, &i))
        return NULL;
    for (; i < sh->ndevs; i++) {
        struct PcieDev *d = &sh->devs[i];
        if (vendor != 0xFFFF && d->pub.vendor != vendor)
            continue;
        if (device != 0xFFFF && d->pub.device != device)
            continue;
        return &d->pub;
    }
    return NULL;
}

static struct pci_dev *Lpci_find_class(ULONG cls __asm("d0"),
                                       struct pci_dev *prev __asm("a0"),
                                       struct PcieBase *b __asm("a6"))
{
    struct PcieShared *sh = b->sh;
    ULONG i;

    if (!find_next(sh, prev, &i))
        return NULL;
    for (; i < sh->ndevs; i++) {
        if (dev_class(&sh->devs[i]) == cls)
            return &sh->devs[i].pub;
    }
    return NULL;
}

static struct pci_dev *Lpci_find_slot(UBYTE bus __asm("d0"),
                                      ULONG devfn __asm("d1"),
                                      struct PcieBase *b __asm("a6"))
{
    struct PcieShared *sh = b->sh;
    ULONG i;

    for (i = 0; i < sh->ndevs; i++) {
        if (sh->devs[i].bus == bus && sh->devs[i].pub.devfn == (UBYTE)devfn)
            return &sh->devs[i].pub;
    }
    return NULL;
}

/* ---- config accessors (section 6) -------------------------------------- */

static ULONG read_cfg(struct PcieBase *b, struct pci_dev *dev,
                      ULONG offset, UBYTE width)
{
    struct PcieDev *d = valid_dev(b->sh, dev);

    if (!d || offset >= 0x1000UL || (offset & (width - 1)) != 0 ||
        offset + width > 0x1000UL)
        return width == 1 ? 0xFFUL : width == 2 ? 0xFFFFUL : 0xFFFFFFFFUL;
    return dev_cfg(b->sh, d, offset, width);
}

static void write_cfg(struct PcieBase *b, struct pci_dev *dev,
                      ULONG offset, UBYTE width, ULONG value)
{
    struct PcieDev *d = valid_dev(b->sh, dev);

    if (!d || offset >= 0x1000UL || (offset & (width - 1)) != 0 ||
        offset + width > 0x1000UL)
        return;
    dev_cfg_w(b->sh, d, offset, width, value);
}

/* Classic calls take a UBYTE offset; misaligned is a caller error and is
 * aligned down (section 6.1). */
static UBYTE Lrd_b(UBYTE reg __asm("d0"), struct pci_dev *dev __asm("a0"),
                   struct PcieBase *b __asm("a6"))
{ return (UBYTE)read_cfg(b, dev, reg, 1); }
static UWORD Lrd_w(UBYTE reg __asm("d0"), struct pci_dev *dev __asm("a0"),
                   struct PcieBase *b __asm("a6"))
{ return (UWORD)read_cfg(b, dev, reg & ~1UL, 2); }
static ULONG Lrd_l(UBYTE reg __asm("d0"), struct pci_dev *dev __asm("a0"),
                   struct PcieBase *b __asm("a6"))
{ return read_cfg(b, dev, reg & ~3UL, 4); }
static void Lwr_b(UBYTE reg __asm("d0"), UBYTE v __asm("d1"),
                  struct pci_dev *dev __asm("a0"),
                  struct PcieBase *b __asm("a6"))
{ write_cfg(b, dev, reg, 1, v); }
static void Lwr_w(UBYTE reg __asm("d0"), UWORD v __asm("d1"),
                  struct pci_dev *dev __asm("a0"),
                  struct PcieBase *b __asm("a6"))
{ write_cfg(b, dev, reg & ~1UL, 2, v); }
static void Lwr_l(UBYTE reg __asm("d0"), ULONG v __asm("d1"),
                  struct pci_dev *dev __asm("a0"),
                  struct PcieBase *b __asm("a6"))
{ write_cfg(b, dev, reg & ~3UL, 4, v); }

static UBYTE Lxrd_b(ULONG reg __asm("d0"), struct pci_dev *dev __asm("a0"),
                    struct PcieBase *b __asm("a6"))
{ return (UBYTE)read_cfg(b, dev, reg, 1); }
static UWORD Lxrd_w(ULONG reg __asm("d0"), struct pci_dev *dev __asm("a0"),
                    struct PcieBase *b __asm("a6"))
{ return (UWORD)read_cfg(b, dev, reg & ~1UL, 2); }
static ULONG Lxrd_l(ULONG reg __asm("d0"), struct pci_dev *dev __asm("a0"),
                    struct PcieBase *b __asm("a6"))
{ return read_cfg(b, dev, reg & ~3UL, 4); }
static void Lxwr_b(ULONG reg __asm("d0"), UBYTE v __asm("d1"),
                   struct pci_dev *dev __asm("a0"),
                   struct PcieBase *b __asm("a6"))
{ write_cfg(b, dev, reg, 1, v); }
static void Lxwr_w(ULONG reg __asm("d0"), UWORD v __asm("d1"),
                   struct pci_dev *dev __asm("a0"),
                   struct PcieBase *b __asm("a6"))
{ write_cfg(b, dev, reg & ~1UL, 2, v); }
static void Lxwr_l(ULONG reg __asm("d0"), ULONG v __asm("d1"),
                   struct pci_dev *dev __asm("a0"),
                   struct PcieBase *b __asm("a6"))
{ write_cfg(b, dev, reg & ~3UL, 4, v); }

static BOOL Lpci_set_master(struct pci_dev *dev __asm("a0"),
                            struct PcieBase *b __asm("a6"))
{
    struct PcieShared *sh = b->sh;
    struct PcieDev *d = valid_dev(sh, dev);
    UWORD cmd;

    if (!d)
        return FALSE;
    Disable(); /* an interrupt may change INTx Disable in the same register */
    cmd = (UWORD)(dev_cfg(sh, d, CFG_COMMAND, 2) | CMD_MASTER);
    dev_cfg_w(sh, d, CFG_COMMAND, 2, cmd);
    Enable();
    d->pub.master = cmd;
    return TRUE;
}

/* ---- capabilities (section 6.4) ----------------------------------------- */

static ULONG find_cap(struct PcieShared *sh, struct PcieDev *d, UBYTE id)
{
    ULONG status = dev_cfg(sh, d, CFG_STATUS, 2);
    ULONG hdr, offset, first, visited[2] = { 0, 0 };

    if (!(status & STATUS_CAPLIST))
        return 0;
    hdr = dev_cfg(sh, d, CFG_HEADER_TYPE, 1) & 0x7F;
    if (hdr > 2)
        return 0;
    offset = dev_cfg(sh, d, hdr == 2 ? 0x14 : CFG_CAP_PTR, 1);
    first = hdr == 2 ? 0x48 : 0x40;

    while ((offset &= 0xFC) != 0) {
        ULONG idx, bit, v;

        if (offset < first)
            return 0;
        idx = offset >> 2;
        bit = 1UL << (idx & 31);
        if (visited[idx >> 5] & bit)
            return 0;
        visited[idx >> 5] |= bit;
        v = dev_cfg(sh, d, offset, 2);
        if ((v & 0xFF) == 0xFF)
            return 0;
        if ((v & 0xFF) == id)
            return offset;
        offset = v >> 8;
    }
    return 0;
}

static ULONG find_ext_cap(struct PcieShared *sh, struct PcieDev *d, UWORD id)
{
    ULONG visited[32], offset = 0x100;
    int i;

    for (i = 0; i < 32; i++)
        visited[i] = 0;

    while (offset) {
        ULONG idx, bit, v;

        if (offset < 0x100 || offset > 0xFFC || (offset & 3))
            return 0;
        idx = offset >> 2;
        bit = 1UL << (idx & 31);
        if (visited[idx >> 5] & bit)
            return 0;
        visited[idx >> 5] |= bit;
        v = dev_cfg(sh, d, offset, 4);
        if (v == 0 || v == 0xFFFFFFFFUL)
            return 0;
        if ((v & 0xFFFF) == id)
            return offset;
        offset = v >> 20;
    }
    return 0;
}

static ULONG LFindCapability(struct pci_dev *dev __asm("a0"),
                             UBYTE id __asm("d0"),
                             struct PcieBase *b __asm("a6"))
{
    struct PcieDev *d = valid_dev(b->sh, dev);
    return d ? find_cap(b->sh, d, id) : 0;
}

static ULONG LFindExtCapability(struct pci_dev *dev __asm("a0"),
                                UWORD id __asm("d0"),
                                struct PcieBase *b __asm("a6"))
{
    struct PcieDev *d = valid_dev(b->sh, dev);
    return d ? find_ext_cap(b->sh, d, id) : 0;
}

/* ---- boards, tags and attributes (section 5) ----------------------------- */

static BOOL tag_matches(const struct PcieDev *d, ULONG tag, ULONG value)
{
    ULONG actual, mask = 0xFFFFFFFFUL;

    switch (tag) {
    case PRM_Vendor:       actual = d->pub.vendor;          mask = 0xFFFF; break;
    case PRM_Device:       actual = d->pub.device;          mask = 0xFFFF; break;
    case PRM_Class:        actual = d->pub.devclass >> 16;  mask = 0xFF;   break;
    case PRM_SubClass:     actual = d->pub.devclass >> 8;   mask = 0xFF;   break;
    case PRM_Interface:    actual = d->pub.devclass;        mask = 0xFF;   break;
    case PRM_Revision:     actual = d->revision;            mask = 0xFF;   break;
    case PRM_SubsysVendor: actual = d->subvendor;           mask = 0xFFFF; break;
    case PRM_SubsysID:     actual = d->subdevice;           mask = 0xFFFF; break;
    case PRM_BusNumber:    actual = d->bus;                 break;
    case PRM_SlotNumber:   actual = d->pub.devfn >> 3;      break;
    case PRM_FunctionNumber: actual = d->pub.devfn & 7;     break;
    case PRM_MemRangeLower:
    case PRM_MemRangeUpper:
        return FALSE; /* observable quirk: never matches (section 5.1) */
    default:
        return TRUE;  /* unrecognised tags are ignored */
    }
    return (actual & mask) == (value & mask);
}

static struct pci_dev *LFindBoardA(struct pci_dev *prev __asm("a0"),
                                   struct TagItem *tags __asm("a1"),
                                   struct PcieBase *b __asm("a6"))
{
    struct PcieShared *sh = b->sh;
    ULONG i;

    if (!find_next(sh, prev, &i))
        return NULL;
    for (; i < sh->ndevs; i++) {
        const struct TagItem *it = tags, *t;
        BOOL ok = TRUE;

        while (ok && (t = next_tag(&it)) != NULL)
            ok = tag_matches(&sh->devs[i], t->ti_Tag, t->ti_Data);
        if (ok)
            return &sh->devs[i].pub;
    }
    return NULL;
}

static BOOL attr(struct PcieShared *sh, const struct PcieDev *d, ULONG tag,
                 ULONG *out)
{
    if (tag >= PRM_MemoryAddr0 && tag <= PRM_MemoryAddr5) {
        *out = d->pub.base_address[tag - PRM_MemoryAddr0];
    } else if (tag >= PRM_MemoryFlags0 && tag <= PRM_MemoryFlags5) {
        *out = d->pub.base_size[tag - PRM_MemoryFlags0] & 15UL;
    } else if (tag >= PRM_MemorySize0 && tag <= PRM_MemorySize5) {
        ULONG raw = d->pub.base_size[tag - PRM_MemorySize0];
        *out = raw ? (ULONG)(0UL - (raw & 0xFFFFFFF0UL)) : 0;
    } else {
        switch (tag) {
        case PRM_Vendor:       *out = d->pub.vendor; break;
        case PRM_Device:       *out = d->pub.device; break;
        case PRM_Revision:     *out = d->revision; break;
        case PRM_Class:        *out = (d->pub.devclass >> 16) & 0xFF; break;
        case PRM_SubClass:     *out = (d->pub.devclass >> 8) & 0xFF; break;
        case PRM_Interface:    *out = d->pub.devclass & 0xFF; break;
        case PRM_HeaderType:   *out = d->header; break;
        case PRM_SubsysVendor: *out = d->subvendor; break;
        case PRM_SubsysID:     *out = d->subdevice; break;
        case PRM_BusNumber:    *out = d->bus; break;
        case PRM_SlotNumber:   *out = d->pub.devfn >> 3; break;
        case PRM_FunctionNumber: *out = d->pub.devfn & 7; break;
        case PRM_InterruptLine: *out = d->pub.irq; break;
        case PRM_InterruptPin: *out = d->intpin; break;
        case PRM_LegacyIOSpace: *out = (ULONG)d->pub.legacy_io; break;
        case PRM_PCIToHostOffset: *out = 0; break;
        case PRM_ROM_Address:  *out = d->pub.rom_address; break;
        case PRM_ROM_Size:     *out = d->pub.rom_size; break;
        case PRM_ROM_Flags:    *out = 0; break;
        case PRM_BoardOwner:   *out = (ULONG)d->pub.owner; break;
        case PRM_PCIMemWindowLow:  *out = sh->win_base; break;
        case PRM_PCIMemWindowHigh: *out = sh->win_end; break;
        default:
            (void)sh;
            return FALSE; /* incl. PRM_ConfigArea: no mapped config area */
        }
    }
    return TRUE;
}

static ULONG LGetBoardAttrsA(struct pci_dev *dev __asm("a0"),
                             struct TagItem *tags __asm("a1"),
                             struct PcieBase *b __asm("a6"))
{
    struct PcieDev *d = valid_dev(b->sh, dev);
    const struct TagItem *it = tags, *t;
    ULONG count = 0;

    if (!d || !tags)
        return 0;
    while ((t = next_tag(&it)) != NULL) {
        ULONG v;
        if (!t->ti_Data)
            continue;
        if (attr(b->sh, d, t->ti_Tag, &v)) {
            *(ULONG *)t->ti_Data = v;
            count++;
        }
    }
    return count;
}

/* Tell the host that a driver takes a function, or is done with it. The host may be drawing
 * on it, and has let go of it only when the answer is there (docs/pcibridge-protocol.md section
 * 8b). Call under Forbid(), which holds until then: the host needs no task of ours. */
static BOOL claim(struct PcieShared *sh, const struct PcieDev *d, UBYTE op)
{
    UBYTE *regs = sh->regs;
    UBYTE status;
    ULONG tries = 0x1000000;

    if (!(sh->features & PCIB_FEAT_CLAIMS))
        return TRUE;
    *(volatile ULONG *)(regs + PCIB_CLAIM_FUNCTION) =
        ((ULONG)d->bus << 20) | ((ULONG)d->dev << 15) | ((ULONG)d->fn << 12);
    *(volatile UBYTE *)(regs + PCIB_CLAIM_OP + 3) = op;
    do {
        status = *(volatile UBYTE *)(regs + PCIB_CLAIM_STATUS + 3);
    } while (status == PCIB_CLAIM_ST_WAITING && --tries);
    if (status == PCIB_CLAIM_ST_DONE)
        return TRUE;
    dbg("pcie.library: the host %s %02lx:%02lx.%lx\n",
        status == PCIB_CLAIM_ST_REFUSED ? "keeps" : "says nothing about",
        (ULONG)d->bus, (ULONG)d->dev, (ULONG)d->fn);
    if (op == PCIB_CLAIM_OP_TAKE && status == PCIB_CLAIM_ST_WAITING)
        *(volatile UBYTE *)(regs + PCIB_CLAIM_OP + 3) = PCIB_CLAIM_OP_RELEASE;
    return FALSE;
}

/* Under Forbid(). FALSE if it has an owner, or the host keeps it. */
static BOOL set_owner(struct PcieShared *sh, struct PcieDev *d,
                      struct Node *owner)
{
    if (owner == NULL) {
        if (d->pub.owner != NULL)
            claim(sh, d, PCIB_CLAIM_OP_RELEASE);
    } else if (d->pub.owner != NULL || !claim(sh, d, PCIB_CLAIM_OP_TAKE)) {
        return FALSE;
    }
    d->pub.owner = owner;
    return TRUE;
}

static BOOL LSetBoardAttrsA(struct pci_dev *dev __asm("a0"),
                            struct TagItem *tags __asm("a1"),
                            struct PcieBase *b __asm("a6"))
{
    struct PcieDev *d = valid_dev(b->sh, dev);
    const struct TagItem *it = tags, *t;
    BOOL ok = TRUE;

    if (!d || !tags)
        return FALSE;
    while ((t = next_tag(&it)) != NULL) {
        if (t->ti_Tag != PRM_BoardOwner) {
            ok = FALSE;
            continue;
        }
        Forbid();
        if (!set_owner(b->sh, d, (struct Node *)t->ti_Data))
            ok = FALSE;
        Permit();
    }
    return ok;
}

/* ---- ownership (section 5.4) ---------------------------------------------- */

static BOOL Lpci_obtain_card(struct pci_dev *dev __asm("a0"),
                             struct PcieBase *b __asm("a6"))
{
    struct PcieDev *d = valid_dev(b->sh, dev);
    BOOL ok;

    if (!d)
        return FALSE;
    Forbid();
    ok = set_owner(b->sh, d, (struct Node *)FindTask(NULL));
    Permit();
    return ok;
}

static void Lpci_release_card(struct pci_dev *dev __asm("a0"),
                              struct PcieBase *b __asm("a6"))
{
    struct PcieDev *d = valid_dev(b->sh, dev);

    if (!d)
        return;
    Forbid();
    if (d->pub.owner == (struct Node *)FindTask(NULL))
        set_owner(b->sh, d, NULL);
    Permit();
}

static ULONG Lprivate(void) { return 0; }

/* ---- regions, translation and DMA (section 7) ------------------------------- */

static APTR LObtainPCIRegion(struct pci_dev *dev __asm("a0"),
                             ULONG region __asm("a1"),
                             ULONG size __asm("d0"),
                             struct PcieBase *b __asm("a6"))
{
    struct PcieShared *sh = b->sh;
    struct PcieDev *d = valid_dev(sh, dev);
    int i;

    if (!d || region == 0)
        return NULL;
    for (i = 0; i < 6; i++) {
        ULONG base = d->barpci[i], len = d->barlen[i], off;

        /* A BAR above 4 GiB has no 32-bit PCI address to ask for. */
        if (!len || d->barhi[i] || region < base)
            continue;
        off = region - base;
        if (off > len || size > len - off)
            continue;
        return (APTR)(d->pub.base_address[i] + off);
    }
    return NULL;
}

static void LReleasePCIRegion(struct pci_dev *dev __asm("a0"),
                              APTR addr __asm("a1"))
{
    (void)dev;
    (void)addr; /* mappings last for the library's life */
}

static APTR Lpci_logic_to_physic(APTR addr __asm("a0"),
                                 struct pci_dev *dev __asm("a1"),
                                 struct PcieBase *b __asm("a6"))
{
    struct PcieShared *sh = b->sh;
    struct PcieDev *d = valid_dev(sh, dev);
    ULONG a = (ULONG)addr;
    int i;

    if (!addr)
        return NULL;
    if (d) {
        for (i = 0; i < 6; i++) {
            ULONG lbase = d->pub.base_address[i], len = d->barlen[i];

            if (!len)
                continue;
            if (a >= lbase && a - lbase < len) /* not expressible above 4 GiB */
                return d->barhi[i] ? NULL : (APTR)(d->barpci[i] + (a - lbase));
        }
    }
    /* RAM: through the host's DMA map (identity only on a legacy host). */
    {
        ULONG bus;

        return ram_to_bus(sh, a, &bus) ? (APTR)bus : NULL;
    }
}

static APTR Lpci_physic_to_logic(APTR addr __asm("a0"),
                                 struct pci_dev *dev __asm("a1"),
                                 struct PcieBase *b __asm("a6"))
{
    struct PcieShared *sh = b->sh;
    struct PcieDev *d = valid_dev(sh, dev);
    ULONG a = (ULONG)addr;
    int i;

    if (!addr)
        return NULL;
    if (d) {
        for (i = 0; i < 6; i++) {
            ULONG pbase = d->barpci[i], len = d->barlen[i];

            if (!len || d->barhi[i])
                continue;
            if (a >= pbase && a - pbase < len)
                return (APTR)(d->pub.base_address[i] + (a - pbase));
        }
    }
    {
        ULONG ram;

        return bus_to_ram(sh, a, &ram) ? (APTR)ram : NULL;
    }
}

static APTR dma_alloc(struct PcieShared *sh, ULONG size)
{
    struct DmaNode *n;
    APTR mem;

    if (size == 0)
        return NULL;
    size = (size + 3UL) & ~3UL;
    n = (struct DmaNode *)AllocMem(sizeof(*n), MEMF_PUBLIC | MEMF_CLEAR);
    if (!n)
        return NULL;
    mem = AllocMem(size, MEMF_PUBLIC);
    if (!mem) {
        FreeMem(n, sizeof(*n));
        return NULL;
    }
    n->mem = mem;
    n->size = size;
    Forbid();
    AddTail((struct List *)&sh->dma, (struct Node *)n);
    Permit();
    return mem;
}

static void dma_free(struct PcieShared *sh, APTR mem)
{
    struct DmaNode *n, *found = NULL;

    if (!mem)
        return;
    Forbid();
    for (n = (struct DmaNode *)sh->dma.mlh_Head; n->node.mln_Succ;
         n = (struct DmaNode *)n->node.mln_Succ) {
        if (n->mem == mem) {
            Remove((struct Node *)n);
            found = n;
            break;
        }
    }
    Permit();
    if (found) { /* unknown addresses are a no-op (section 7.3) */
        FreeMem(found->mem, found->size);
        FreeMem(found, sizeof(*found));
    }
}

/* flags (MEM_PCI/NONCACHEABLE/24BITDMA) are accepted and ignored. */
static APTR Lpci_allocdma(ULONG size __asm("d0"), ULONG flags __asm("d1"),
                          struct PcieBase *b __asm("a6"))
{
    (void)flags;
    return dma_alloc(b->sh, size);
}

static void Lpci_freedma(APTR mem __asm("a0"), ULONG size __asm("d0"),
                         struct PcieBase *b __asm("a6"))
{
    (void)size;
    dma_free(b->sh, mem);
}

static APTR LAllocDMAForBoard(struct pci_dev *dev __asm("a0"),
                              ULONG size __asm("d0"), ULONG flags __asm("d1"),
                              struct PcieBase *b __asm("a6"))
{
    (void)dev;
    (void)flags;
    return dma_alloc(b->sh, size);
}

static void LReleaseDMAForBoard(struct pci_dev *dev __asm("a0"),
                                APTR mem __asm("a1"), ULONG size __asm("d0"),
                                struct PcieBase *b __asm("a6"))
{
    (void)dev;
    (void)size;
    dma_free(b->sh, mem);
}

/* The reference accepts these and retains/calls nothing (section 7.3). */
static BOOL LAddMemHandler(struct pci_dev *dev __asm("a0"),
                           struct Hook *hook __asm("a1"),
                           BYTE pri __asm("d0"))
{
    (void)dev; (void)hook; (void)pri;
    return TRUE;
}

static BOOL LRemMemHandler(struct pci_dev *dev __asm("a0"),
                           struct Hook *hook __asm("a1"))
{
    (void)dev; (void)hook;
    return TRUE;
}

/* ---- MSI by hand, FLR (section 8.5, 6.6): present, minimal --------------------------- */

static LONG LEnableMSI(struct pci_dev *dev __asm("a0"))
{ (void)dev; return PCIE_ERR_NOTSUPP; }
static void LDisableMSI(struct pci_dev *dev __asm("a0")) { (void)dev; }
static void LMaskMSI(struct pci_dev *dev __asm("a0")) { (void)dev; }
static void LUnmaskMSI(struct pci_dev *dev __asm("a0")) { (void)dev; }
static LONG LFLR(struct pci_dev *dev __asm("a0"))
{ (void)dev; return PCIE_ERR_NOTSUPP; }

/* ---- interrupts (section 8) -------------------------------------------------- */

extern void pcie_int_server(void);
extern ULONG pcie_call_server(APTR code, APTR data, ULONG vector);

/* The bridge's INTX_ENABLE bit for a line = "some registered, unmasked
 * client sits on it". Recomputed from the device table every time, so
 * removing or masking one client can never deafen another sharing the
 * line (the section 8.3 hazard, solved by construction rather than by
 * reference counts). Caller holds Disable(). */
static void update_enable(struct PcieShared *sh)
{
    ULONG enable = 0, i;

    for (i = 0; i < sh->ndevs; i++) {
        struct PcieDev *d = &sh->devs[i];
        if (d->client && !d->masked && d->intpin >= 1 && d->intpin <= 4)
            enable |= 1UL << (d->intpin - 1);
    }
    *(volatile ULONG *)(sh->regs + PCIB_INTX_ENABLE) = enable;
}

/* The function's own switch for INTx, the PCI 2.3 bit in COMMAND. Caller holds
 * Disable(), up to where d->masked agrees with it: the line of a function that
 * is on while it counts as masked is served by nobody. */
static void intx_disable(struct PcieShared *sh, struct PcieDev *d, BOOL off)
{
    ULONG cmd = dev_cfg(sh, d, CFG_COMMAND, 2);

    cmd = off ? cmd | CMD_INTX_DISABLE : cmd & ~(ULONG)CMD_INTX_DISABLE;
    dev_cfg_w(sh, d, CFG_COMMAND, 2, cmd);
    d->intx_off = off ? 1 : 0;
}

/* ---- message interrupts (docs/pcibridge-protocol.md section 8a) ---------- */

static ULONG count_bits(ULONG v)
{
    ULONG n = 0;

    for (; v; v &= v - 1)
        n++;
    return n;
}

/* The slot (as a bit) of the function's vector `vec`; 0 if it has none. */
static ULONG vector_slot(const struct PcieDev *d, ULONG vec)
{
    ULONG v = d->slots;

    while (v && vec--)
        v &= v - 1;
    return v & (0UL - v);
}

static ULONG slot_number(ULONG slot)
{
    ULONG n = 0;

    while (slot >>= 1)
        n++;
    return n;
}

/* Ask the host. For an allocation `*slots` returns what it gave. A bridge that
 * does not answer reads 0, which is an error like any other. */
static LONG msg_request(struct PcieShared *sh, const struct PcieDev *d,
                        UBYTE op, ULONG count, ULONG *slots)
{
    UBYTE *regs = sh->regs;
    UBYTE status;

    Disable();
    if (d)
        *(volatile ULONG *)(regs + PCIB_MSG_FUNCTION) =
            ((ULONG)d->bus << 20) | ((ULONG)d->dev << 15) |
            ((ULONG)d->fn << 12);
    *(volatile ULONG *)(regs + PCIB_MSG_COUNT) = count;
    if (slots)
        *(volatile ULONG *)(regs + PCIB_MSG_SLOTS) = *slots;
    *(volatile UBYTE *)(regs + PCIB_MSG_OP + 3) = op;
    status = *(volatile UBYTE *)(regs + PCIB_MSG_STATUS + 3);
    if (slots && status == PCIB_MSG_ST_OK)
        *slots = *(volatile ULONG *)(regs + PCIB_MSG_SLOTS);
    Enable();

    switch (status) {
    case PCIB_MSG_ST_OK:      return PCIE_OK;
    case PCIB_MSG_ST_INVAL:   return PCIE_ERR_INVAL;
    case PCIB_MSG_ST_NOTSUPP: return PCIE_ERR_NOTSUPP;
    case PCIB_MSG_ST_NODEV:   return PCIE_ERR_NODEV;
    case PCIB_MSG_ST_NOMEM:   return PCIE_ERR_NOMEM;
    case PCIB_MSG_ST_BUSY:    return PCIE_ERR_BUSY;
    default:                  return PCIE_ERR_IO;
    }
}

/* Whether slots assert INT2. Interrupt-callable. */
static void enable_slots(struct PcieShared *sh, ULONG slots, BOOL on)
{
    volatile ULONG *enable = (volatile ULONG *)(sh->regs + PCIB_MSG_ENABLE);

    Disable();
    *enable = on ? (*enable | slots) : (*enable & ~slots);
    Enable();
}

/* Whether the function already sends messages: PCIE_ERR_BUSY, PCIE_ERR_IO if
 * it cannot be read, else PCIE_OK. */
static LONG messages_live(struct PcieShared *sh, struct PcieDev *d)
{
    static const UBYTE ids[2] = { CAP_ID_MSI, CAP_ID_MSIX };
    static const UWORD on[2] = { 0x0001, 0x8000 };
    int i;

    for (i = 0; i < 2; i++) {
        ULONG cap = find_cap(sh, d, ids[i]);
        ULONG control;

        if (!cap)
            continue;
        control = dev_cfg(sh, d, cap + 2, 2);
        if (control == 0xFFFFUL)
            return PCIE_ERR_IO;
        if (control & on[i])
            return PCIE_ERR_BUSY;
    }
    return PCIE_OK;
}

/* Whether `len` bytes at a table's place (its register: offset, and BAR in
 * bits 2-0) lie in a mapped BAR. The host cannot tell: only this library
 * knows the sizes. */
static BOOL table_mapped(const struct PcieDev *d, ULONG place, ULONG len)
{
    ULONG bar = place & 7, off = place & ~7UL;

    return bar < 6 && len <= d->barlen[bar] && off <= d->barlen[bar] - len;
}

static BOOL msix_mapped(struct PcieShared *sh, const struct PcieDev *d,
                        ULONG cap)
{
    ULONG size = (dev_cfg(sh, d, cap + 2, 2) & 0x7FF) + 1;

    return table_mapped(d, dev_cfg(sh, d, cap + 4, 4), size * 16) &&
           table_mapped(d, dev_cfg(sh, d, cap + 8, 4),
                        ((size + 63) >> 6) * 8);
}

void pcie_isr(struct PcieShared *sh); /* called only from pcie_asm.S */

/* INT2 dispatch (called from pcie_int_server, A1 = the shared state):
 * walk the registered clients whose line is asserted, in device order,
 * stopping at the first that claims it. Interrupt context: no
 * allocation, no waiting. */
static void serve_messages(struct PcieShared *sh)
{
    volatile ULONG *pending = (volatile ULONG *)(sh->regs + PCIB_MSG_PENDING);
    volatile ULONG *enable = (volatile ULONG *)(sh->regs + PCIB_MSG_ENABLE);
    ULONG come = *pending & *enable;

    while (come) {
        ULONG slot = come & (0UL - come);
        ULONG n = slot_number(slot);
        struct Interrupt *c = sh->msg_client[n];

        come &= ~slot;
        /* An earlier client may have masked or removed this one. */
        if (!c || !(*enable & slot))
            continue;
        /* Clear first: a message that comes while the client runs must set
         * the bit again, or it would be lost. */
        *pending = slot;
        pcie_call_server((APTR)c->is_Code, c->is_Data, sh->msg_vector[n]);
    }
}

void pcie_isr(struct PcieShared *sh)
{
    ULONG status = *(volatile ULONG *)(sh->regs + PCIB_INTX_STATUS);
    ULONG i;

    if (sh->messages)
        serve_messages(sh);

    status &= *(volatile ULONG *)(sh->regs + PCIB_INTX_ENABLE);
    if (!status)
        return;
    for (i = 0; i < sh->ndevs; i++) {
        struct PcieDev *d = &sh->devs[i];
        struct Interrupt *c = d->client;

        if (!c || d->masked || d->intpin < 1 || d->intpin > 4)
            continue;
        if (!(status & (1UL << (d->intpin - 1))))
            continue;
        if (pcie_call_server((APTR)c->is_Code, c->is_Data, 0))
            break;
    }
}

/* MSI-X, then MSI, then INTx, as far as `flags` allow: section 8.5.1. A step
 * that cannot serve the request gives way to the next; the last one's error
 * is the call's. */
static LONG alloc_vectors(struct PcieShared *sh, struct PcieDev *d,
                          ULONG min, ULONG max, ULONG flags, BOOL *touched)
{
    static const UBYTE types[2] = { PCI_IRQ_MSIX, PCI_IRQ_MSI };
    static const UBYTE ids[2] = { CAP_ID_MSIX, CAP_ID_MSI };
    static const UBYTE ops[2] = { PCIB_MSG_OP_ALLOC_MSIX,
                                  PCIB_MSG_OP_ALLOC_MSI };
    LONG result = messages_live(sh, d);
    ULONG slots = 0;
    int i;

    if (result != PCIE_OK)
        return result;
    result = PCIE_ERR_NOTSUPP;
    /* The bridge counts in 16 bits. No function has as many vectors. */
    if (max > 0xFFFFUL)
        max = 0xFFFFUL;

    for (i = 0; i < 2 && sh->messages; i++) {
        ULONG cap;

        if (!(flags & types[i]) || !(cap = find_cap(sh, d, ids[i])))
            continue;
        if (i == 0 && !msix_mapped(sh, d, cap))
            continue;
        result = min > max ? PCIE_ERR_NOMEM
                           : msg_request(sh, d, ops[i], min << 16 | max,
                                         &slots);
        if (result == PCIE_OK) {
            d->slots = slots;
            d->vec_type = types[i];
            return (LONG)count_bits(slots);
        }
        if (result == PCIE_ERR_IO)
            *touched = TRUE;
        if (result != PCIE_ERR_NOMEM && result != PCIE_ERR_NOTSUPP &&
            result != PCIE_ERR_NODEV)
            return result;
    }

    if ((flags & PCI_IRQ_INTX) && min == 1) {
        if (d->intpin < 1 || d->intpin > 4)
            return PCIE_ERR_NODEV;
        d->vec_type = PCI_IRQ_INTX;
        return 1;
    }
    return result;
}

static LONG LAllocIntVectors(struct pci_dev *dev __asm("a0"),
                             ULONG min __asm("d0"), ULONG max __asm("d1"),
                             ULONG flags __asm("d2"),
                             struct PcieBase *b __asm("a6"))
{
    struct PcieDev *d = valid_dev(b->sh, dev);
    BOOL busy, touched = FALSE;
    LONG result;

    if (min == 0)
        min = 1;
    if (!d || min > max || (flags & ~PCI_IRQ_ALL_TYPES) != 0)
        return PCIE_ERR_INVAL;

    Disable(); /* claim it, against another task */
    busy = d->vec_alloc != 0;
    d->vec_alloc = 1;
    Enable();
    if (busy)
        return PCIE_ERR_BUSY;

    d->vec_type = 0;
    d->slots = 0;
    d->masked = 0; /* not what an earlier holder left */
    result = alloc_vectors(b->sh, d, min, max, flags, &touched);
    /* After a failed write nobody knows what the function will do. It stays
     * allocated until FreeIntVectors sees it off (section 8.5.1). */
    if (result < 0 && !touched)
        d->vec_alloc = 0;
    return result;
}

/* Where the server of the function's vector `vec` is kept, or NULL. */
static struct Interrupt **client_of(struct PcieShared *sh, struct PcieDev *d,
                                    ULONG vec)
{
    ULONG slot;

    if (!d || !d->vec_alloc)
        return NULL;
    if (d->vec_type == PCI_IRQ_INTX)
        return vec == 0 ? &d->client : NULL;
    slot = vector_slot(d, vec);
    return slot ? &sh->msg_client[slot_number(slot)] : NULL;
}

/* Detach whatever is on the vector, whose interrupts are off; caller holds
 * Disable(). Returns TRUE if it dropped the last client riding the shared
 * PORTS server. */
static BOOL detach_client(struct PcieShared *sh, struct Interrupt **client)
{
    if (!client || !*client)
        return FALSE;
    *client = NULL;
    update_enable(sh);
    return --sh->server_clients == 0;
}

static void LFreeIntVectors(struct pci_dev *dev __asm("a0"),
                            struct PcieBase *b __asm("a6"))
{
    struct PcieShared *sh = b->sh;
    struct PcieDev *d = valid_dev(sh, dev);
    BOOL last = FALSE;
    LONG result = PCIE_OK;
    ULONG vec;

    if (!d || !d->vec_alloc)
        return;
    /* The "last client" decision and the RemIntServer it implies are one
     * unit: Forbid keeps another task from registering in between (the
     * INT2 handler never touches server_clients). */
    Forbid();
    if (d->vec_type != PCI_IRQ_INTX) {
        enable_slots(sh, d->slots, FALSE);
        result = msg_request(sh, d, PCIB_MSG_OP_RELEASE, 0, NULL);
    }
    Disable();
    for (vec = 0; vec < PCIB_MSG_SLOTS_MAX; vec++)
        last |= detach_client(sh, client_of(sh, d, vec));
    d->slots = 0;
    d->vec_type = 0;
    d->masked = 0;
    if (result == PCIE_OK)
        d->vec_alloc = 0;
    Enable();
    if (last)
        RemIntServer(INTB_PORTS, &sh->ports_server);
    Permit();
    if (result != PCIE_OK)
        dbg("pcie.library: %02lx:%02lx.%lx does not stop sending messages "
            "(error %ld): its vectors stay allocated\n", (ULONG)d->bus,
            (ULONG)d->dev, (ULONG)d->fn, result);
}

static LONG LAddIntVectorServer(struct pci_dev *dev __asm("a0"),
                                ULONG vec __asm("d0"),
                                struct Interrupt *intr __asm("a1"),
                                struct PcieBase *b __asm("a6"))
{
    struct PcieShared *sh = b->sh;
    struct PcieDev *d = valid_dev(sh, dev);
    struct Interrupt **client = client_of(sh, d, vec);
    BOOL first = FALSE, last = FALSE;
    LONG result = PCIE_OK;

    if (!client || !intr || !intr->is_Code)
        return PCIE_ERR_INVAL;

    Forbid(); /* decision + AddIntServer are one unit (see LFreeIntVectors) */
    if (*client) {
        result = (*client == intr) ? PCIE_OK : PCIE_ERR_BUSY;
        Permit();
        return result;
    }
    Disable();
    *client = intr;
    first = (sh->server_clients++ == 0);
    Enable();
    if (first)
        AddIntServer(INTB_PORTS, &sh->ports_server);

    if (d->vec_type == PCI_IRQ_INTX) {
        /* The host turns INTx off when the guest is reset, and an earlier
         * holder may have. If this one did, it wants it to stay off. */
        Disable();
        if (!d->masked)
            intx_disable(sh, d, FALSE);
        update_enable(sh);
        Enable();
    } else {
        ULONG slot = vector_slot(d, vec);

        sh->msg_vector[slot_number(slot)] = vec;
        result = msg_request(sh, d, PCIB_MSG_OP_OPEN, 0, &slot);
        if (result == PCIE_OK) {
            enable_slots(sh, slot, TRUE);
        } else {
            Disable();
            last = detach_client(sh, client);
            Enable();
            if (last)
                RemIntServer(INTB_PORTS, &sh->ports_server);
        }
    }
    Permit();
    return result;
}

static void LRemIntVectorServer(struct pci_dev *dev __asm("a0"),
                                ULONG vec __asm("d0"),
                                struct Interrupt *intr __asm("a1"),
                                struct PcieBase *b __asm("a6"))
{
    struct PcieShared *sh = b->sh;
    struct PcieDev *d = valid_dev(sh, dev);
    struct Interrupt **client = client_of(sh, d, vec);
    BOOL last;

    if (!client || !intr)
        return;
    Forbid();
    if (*client != intr) {
        Permit();
        return;
    }
    if (d->vec_type != PCI_IRQ_INTX) {
        ULONG slot = vector_slot(d, vec);

        /* The bridge's mask is what counts: a function may have none. */
        enable_slots(sh, slot, FALSE);
        msg_request(sh, d, PCIB_MSG_OP_CLOSE, 0, &slot);
    }
    Disable();
    last = detach_client(sh, client);
    Enable();
    if (last)
        RemIntServer(INTB_PORTS, &sh->ports_server);
    Permit();
}

/* ISR-callable: no semaphores, no waiting (section 8.2). A message that comes
 * while its vector is masked waits in the bridge. */
static BOOL set_mask(struct PcieShared *sh, struct PcieDev *d, ULONG vec,
                     BOOL mask)
{
    struct Interrupt **client = client_of(sh, d, vec);

    if (!client || !*client)
        return FALSE;
    if (d->vec_type != PCI_IRQ_INTX) {
        enable_slots(sh, vector_slot(d, vec), !mask);
        return TRUE;
    }
    Disable();
    if (!mask && d->intx_off)
        intx_disable(sh, d, FALSE);
    d->masked = mask ? 1 : 0;
    update_enable(sh);
    Enable();
    return TRUE;
}

static BOOL LMaskIntVector(struct pci_dev *dev __asm("a0"),
                           ULONG vec __asm("d0"),
                           struct PcieBase *b __asm("a6"))
{
    return set_mask(b->sh, valid_dev(b->sh, dev), vec, TRUE);
}

static BOOL LUnmaskIntVector(struct pci_dev *dev __asm("a0"),
                             ULONG vec __asm("d0"),
                             struct PcieBase *b __asm("a6"))
{
    return set_mask(b->sh, valid_dev(b->sh, dev), vec, FALSE);
}

static ULONG LGetIntVectorType(struct pci_dev *dev __asm("a0"),
                               struct PcieBase *b __asm("a6"))
{
    struct PcieDev *d = valid_dev(b->sh, dev);
    return d && d->vec_alloc ? d->vec_type : 0;
}

/* Masks or unmasks the function's INTx at BOTH places: the PCI 2.3 INTx
 * Disable bit in its COMMAND register (real hardware) and the
 * bridge-side enable (our virtual devices ignore the COMMAND bit, and a
 * level-triggered shared line must not storm). Returns TRUE iff the
 * function's line is currently asserted. */
static BOOL LCheckSetINTxMask(struct pci_dev *dev __asm("a0"),
                              BOOL mask __asm("d0"),
                              struct PcieBase *b __asm("a6"))
{
    struct PcieShared *sh = b->sh;
    struct PcieDev *d = valid_dev(sh, dev);
    ULONG status;

    if (!d || d->intpin < 1 || d->intpin > 4)
        return FALSE;
    if (d->slots) /* it sends messages, and the host turned its INTx off */
        return FALSE;
    Disable();
    intx_disable(sh, d, mask);
    /* The holder's mask counts for a server it adds later, too. */
    if (d->vec_alloc) {
        d->masked = mask ? 1 : 0;
        update_enable(sh);
    }
    Enable();
    status = *(volatile ULONG *)(sh->regs + PCIB_INTX_STATUS);
    return (status & (1UL << (d->intpin - 1))) ? TRUE : FALSE;
}

/* ---- legacy interrupt calls (section 8.4) --------------------------------------- */

static BOOL Lpci_add_intserver(struct Interrupt *intr __asm("a0"),
                               struct pci_dev *dev __asm("a1"),
                               struct PcieBase *b __asm("a6"))
{
    struct PcieDev *d = valid_dev(b->sh, dev);

    if (!d || !intr || !d->pub.irq)
        return FALSE;
    if (LAllocIntVectors(dev, 1, 1, PCI_IRQ_INTX, b) != 1)
        return FALSE;
    if (LAddIntVectorServer(dev, 0, intr, b) != PCIE_OK) {
        LFreeIntVectors(dev, b);
        return FALSE;
    }
    return TRUE;
}

static void Lpci_rem_intserver(struct Interrupt *intr __asm("a0"),
                               struct pci_dev *dev __asm("a1"),
                               struct PcieBase *b __asm("a6"))
{
    struct PcieDev *d = valid_dev(b->sh, dev);

    /* Only tear down the allocation if `intr` really is this device's
     * registered client; a stale or foreign pointer must not drop
     * somebody else's server. */
    if (!d || !intr || d->client != intr)
        return;
    LRemIntVectorServer(dev, 0, intr, b);
    LFreeIntVectors(dev, b);
}

/* ---- library plumbing --------------------------------------------------------------- */

static struct PcieBase *LOpen(ULONG ver __asm("d0"),
                              struct PcieBase *b __asm("a6"))
{
    (void)ver;
    b->lib.lib_OpenCnt++;
    b->sh->bases[0]->lib_Flags &= (UBYTE)~LIBF_DELEXP;
    b->sh->bases[1]->lib_Flags &= (UBYTE)~LIBF_DELEXP;
    return b;
}

static void free_base(struct Library *l)
{
    FreeMem((UBYTE *)l - l->lib_NegSize, l->lib_NegSize + l->lib_PosSize);
}

static APTR LExpunge(struct PcieBase *b __asm("a6"))
{
    struct PcieShared *sh = b->sh;
    APTR seg = NULL;

    /* From the board's ROM there is no segment list. Its code would stay in memory, and
     * nothing would start it again before the next reset: a driver opened after memory ran low
     * once would find no library. So it stays. */
    if (!sh->seglist)
        return NULL;
    Forbid();
    sh->bases[0]->lib_Flags |= LIBF_DELEXP;
    sh->bases[1]->lib_Flags |= LIBF_DELEXP;
    if (!sh->bases[0]->lib_OpenCnt && !sh->bases[1]->lib_OpenCnt) {
        struct DmaNode *n;

        /* First disable every interrupt at the bridge and remove the server,
         * as one: an interrupt that came with only the server gone would hold
         * INT2 for good, and a forgotten client that ran with only the bridge
         * disabled could enable itself again. Then release anything a driver
         * forgot, and drop the shared state. */
        Disable();
        *(volatile ULONG *)(sh->regs + PCIB_INTX_ENABLE) = 0;
        if (sh->messages)
            enable_slots(sh, 0xFFFFFFFFUL, FALSE);
        if (sh->server_clients)
            RemIntServer(INTB_PORTS, &sh->ports_server);
        Enable();
        if (sh->messages) {
            /* A function that does not obey keeps its slots, disabled; the
             * next start of this library tries again. */
            msg_request(sh, NULL, PCIB_MSG_OP_RELEASE_ALL, 0, NULL);
        }
        while ((n = (struct DmaNode *)RemHead((struct List *)&sh->dma)) != NULL) {
            FreeMem(n->mem, n->size);
            FreeMem(n, sizeof(*n));
        }

        seg = sh->seglist;
        sh->board->cd_Flags |= CDF_CONFIGME; /* for the next start */
        Remove((struct Node *)sh->bases[0]);
        Remove((struct Node *)sh->bases[1]);
        {
            struct Library *l0 = sh->bases[0], *l1 = sh->bases[1];
            FreeMem(sh, sizeof(*sh));
            free_base(l0);
            free_base(l1);
        }
    }
    Permit();
    return seg;
}

static APTR LClose(struct PcieBase *b __asm("a6"))
{
    if (--b->lib.lib_OpenCnt == 0 && (b->lib.lib_Flags & LIBF_DELEXP))
        return LExpunge(b);
    return NULL;
}

static ULONG LReserved(void) { return 0; }

/* The vector table (section 3.1): the four standard slots, then -30 ...
 * -378 in the documented order. A misplaced slot is a silent
 * wrong-function call, so the count is asserted at build time and the
 * probe spot-checks LVOs. */
static const APTR FuncTab[] = {
    (APTR)LOpen, (APTR)LClose, (APTR)LExpunge, (APTR)LReserved,
    (APTR)Lpci_bus,                 /*  -30 */
    (APTR)Lpci_inb,                 /*  -36 */
    (APTR)Lpci_outb,                /*  -42 */
    (APTR)Lpci_inw,                 /*  -48 */
    (APTR)Lpci_outw,                /*  -54 */
    (APTR)Lpci_inl,                 /*  -60 */
    (APTR)Lpci_outl,                /*  -66 */
    (APTR)Lcopy,                    /*  -72 pci_to_hostcpy */
    (APTR)Lcopy,                    /*  -78 host_to_pcicpy */
    (APTR)Lcopy,                    /*  -84 pci_to_pcicpy */
    (APTR)Lpci_find_device,         /*  -90 */
    (APTR)Lpci_find_class,          /*  -96 */
    (APTR)Lpci_find_slot,           /* -102 */
    (APTR)Lrd_b,                    /* -108 */
    (APTR)Lrd_w,                    /* -114 */
    (APTR)Lrd_l,                    /* -120 */
    (APTR)Lwr_b,                    /* -126 */
    (APTR)Lwr_w,                    /* -132 */
    (APTR)Lwr_l,                    /* -138 */
    (APTR)Lpci_set_master,          /* -144 */
    (APTR)Lpci_add_intserver,       /* -150 */
    (APTR)Lpci_rem_intserver,       /* -156 */
    (APTR)Lpci_allocdma,            /* -162 */
    (APTR)Lpci_freedma,             /* -168 */
    (APTR)Lpci_logic_to_physic,     /* -174 */
    (APTR)Lpci_physic_to_logic,     /* -180 */
    (APTR)Lpci_obtain_card,         /* -186 */
    (APTR)Lpci_release_card,        /* -192 */
    (APTR)Lprivate,                 /* -198 */
    (APTR)LFindBoardA,              /* -204 */
    (APTR)LGetBoardAttrsA,          /* -210 */
    (APTR)LSetBoardAttrsA,          /* -216 */
    (APTR)LAllocDMAForBoard,        /* -222 */
    (APTR)LReleaseDMAForBoard,      /* -228 */
    (APTR)LAddMemHandler,           /* -234 */
    (APTR)LRemMemHandler,           /* -240 */
    (APTR)LObtainPCIRegion,         /* -246 */
    (APTR)LReleasePCIRegion,        /* -252 */
    (APTR)LFindCapability,          /* -258 */
    (APTR)LFindExtCapability,       /* -264 */
    (APTR)LEnableMSI,               /* -270 */
    (APTR)LDisableMSI,              /* -276 */
    (APTR)LFLR,                     /* -282 */
    (APTR)Lxrd_b,                   /* -288 */
    (APTR)Lxrd_w,                   /* -294 */
    (APTR)Lxrd_l,                   /* -300 */
    (APTR)Lxwr_b,                   /* -306 */
    (APTR)Lxwr_w,                   /* -312 */
    (APTR)Lxwr_l,                   /* -318 */
    (APTR)LMaskMSI,                 /* -324 */
    (APTR)LUnmaskMSI,               /* -330 */
    (APTR)LCheckSetINTxMask,        /* -336 */
    (APTR)LAllocIntVectors,         /* -342 */
    (APTR)LFreeIntVectors,          /* -348 */
    (APTR)LAddIntVectorServer,      /* -354 */
    (APTR)LRemIntVectorServer,      /* -360 */
    (APTR)LMaskIntVector,           /* -366 */
    (APTR)LUnmaskIntVector,         /* -372 */
    (APTR)LGetIntVectorType,        /* -378 */
    (APTR)-1
};

/* 4 standard + 59 public slots + the terminator. */
typedef char pcie_functab_has_the_documented_length
    [(sizeof(FuncTab) / sizeof(FuncTab[0]) == 64) ? 1 : -1];

/* ---- resident init (non-AUTOINIT: we build two bases over one state) ---- */

static struct Library *make_base(struct PcieShared *sh, APTR seglist,
                                 const char *name, const char *id)
{
    struct PcieBase *b = (struct PcieBase *)MakeLibrary(
        (APTR)FuncTab, NULL, NULL, sizeof(struct PcieBase), (BPTR)seglist);

    if (!b)
        return NULL;
    b->sh = sh;
    b->lib.lib_Node.ln_Type = NT_LIBRARY;
    b->lib.lib_Node.ln_Name = (char *)name;
    b->lib.lib_Flags = LIBF_SUMUSED | LIBF_CHANGED;
    b->lib.lib_Version = LIBVERSION;
    b->lib.lib_Revision = LIBREVISION;
    b->lib.lib_IdString = (APTR)id;
    return &b->lib;
}

/* CONTRACT with the board-ROM loader (pcie-diagrom.s): this returns
 *   - a base whose lib_IdString points into this image: started;
 *   - the base of a library that was already resident: shared (the loader
 *     frees its own image, which nothing references);
 *   - NULL: declined. The loader then FREES the image, so every path that
 *     returns NULL must leave nothing referencing the image -- no interrupt
 *     server added, no SetFunction patch, no list node, no pointer handed
 *     to another library. Today every NULL return happens before any of
 *     that is created; keep it so (or free what was taken first). */
static struct Library *init_resident(APTR seglist __asm("a0"),
                                     struct ExecBase *sys __asm("a6"))
{
    struct Library *existing;
    struct Library *exp;
    struct ConfigDev *cd = NULL;
    struct PcieShared *sh;
    struct Library *l0, *l1;
    BOOL claimed = FALSE;
    ULONG version;
    /* Local names the expansion.library inline macros expect, so there
     * is no writable global (section 2). */
    struct Library *ExpansionBase;

    (void)sys;

    Forbid();
    existing = (struct Library *)FindName(&SysBase->LibList, (STRPTR)name_pcie);
    if (!existing)
        existing = (struct Library *)FindName(&SysBase->LibList,
                                              (STRPTR)name_bcm);
    Permit();
    if (existing)
        return existing; /* the other file loaded first: share it */

    dbg("pcie.library: init entry\n");

    exp = OpenLibrary((CONST_STRPTR)exp_name, 36);
    if (!exp) {
        dbg("pcie.library: init: expansion.library open failed\n");
        return NULL;
    }
    ExpansionBase = exp;

    while ((cd = FindConfigDev(cd, PCIBRIDGE_MANUFACTURER, PCIE_PRODUCT)) != NULL) {
        if (cd->cd_Flags & CDF_CONFIGME) {
            cd->cd_Flags &= ~CDF_CONFIGME;
            claimed = TRUE;
            break;
        }
    }
    if (!claimed) {
        dbg("pcie.library: init: no unclaimed pcibridge (manufacturer $%lx "
            "product %ld) -- normal unless --pcibridge=pcie\n",
            (ULONG)PCIBRIDGE_MANUFACTURER, (LONG)PCIE_PRODUCT);
        CloseLibrary(exp);
        return NULL;
    }
    {
        UBYTE *board = (UBYTE *)cd->cd_BoardAddr;
        CloseLibrary(exp);

        sh = (struct PcieShared *)AllocMem(sizeof(*sh),
                                           MEMF_PUBLIC | MEMF_CLEAR);
        if (!sh) {
            dbg("pcie.library: init: AllocMem failed\n");
            cd->cd_Flags |= CDF_CONFIGME; /* give the board back */
            return NULL;
        }
        sh->regs = board;
        sh->board = cd;
    }
    sh->aperture = sh->regs + PCIB_APERTURE_OFFSET;
    sh->seglist = seglist;
    sh->dma.mlh_Head = (struct MinNode *)&sh->dma.mlh_Tail;
    sh->dma.mlh_Tail = NULL;
    sh->dma.mlh_TailPred = (struct MinNode *)&sh->dma.mlh_Head;

    version = *(volatile ULONG *)(sh->regs + PCIB_VERSION);
    if (version != PCIBRIDGE_PROTOCOL_VERSION) {
        dbg("pcie.library: init: PCIB_VERSION %ld, not %ld -- refusing\n",
            (LONG)version, (LONG)PCIBRIDGE_PROTOCOL_VERSION);
        FreeMem(sh, sizeof(*sh));
        cd->cd_Flags |= CDF_CONFIGME; /* give the board back */
        return NULL;
    }
    dbg("pcie.library: board at $%08lx, PCIB_VERSION %ld confirmed\n",
        (ULONG)sh->regs, (LONG)version);

    /* Quiesce the interrupt gate before anything can be registered. */
    *(volatile ULONG *)(sh->regs + PCIB_INTX_ENABLE) = 0;

    read_policy(sh);
    sh->messages = (sh->features & PCIB_FEAT_MESSAGES) != 0;
    if (sh->messages) {
        /* A reset forgot who held what. The BARs cannot be placed before. */
        LONG result = msg_request(sh, NULL, PCIB_MSG_OP_RELEASE_ALL, 0, NULL);

        dbg("pcie.library: the host takes MSI and MSI-X%s\n",
            result == PCIE_OK ? "" : ", but a function does not stop sending");
    }
    enumerate(sh);
    map_bars(sh);

    sh->ports_server.is_Node.ln_Type = NT_INTERRUPT;
    sh->ports_server.is_Node.ln_Pri = 0;
    sh->ports_server.is_Node.ln_Name = (char *)name_pcie;
    sh->ports_server.is_Data = sh;
    sh->ports_server.is_Code = (void (*)())pcie_int_server;

    l0 = make_base(sh, seglist, name_pcie, id_pcie);
    l1 = make_base(sh, seglist, name_bcm, id_bcm);
    if (!l0 || !l1) {
        dbg("pcie.library: init: MakeLibrary failed\n");
        if (l0) free_base(l0);
        if (l1) free_base(l1);
        FreeMem(sh, sizeof(*sh));
        cd->cd_Flags |= CDF_CONFIGME; /* give the board back */
        return NULL;
    }
    sh->bases[0] = l0;
    sh->bases[1] = l1;

    dbg("pcie.library: %ld function(s) recorded, aperture CPU base $%08lx\n",
        (LONG)sh->ndevs, (ULONG)sh->aperture);

    Forbid();
    AddLibrary(l0);
    AddLibrary(l1);
    Permit();

    dbg("pcie.library: init complete (pcie.library + bcmpcie.library)\n");
    return l0;
}

static const struct Resident ROMTag __attribute__((used)) = {
    RTC_MATCHWORD,
    (struct Resident *)&ROMTag,
    (APTR)(&ROMTag + 1),
    0,                    /* no RTF_COLDSTART: ramlib's InitResident starts it
                           * when loaded from disk, and the board-ROM loader
                           * (pcie-diagrom.s) hands this very Resident to
                           * InitResident directly (section 10); neither
                           * relies on exec's cold-start scan */
    LIBVERSION,
    NT_LIBRARY,
    0,
    (char *)name_pcie,
    (char *)id_pcie,
    (APTR)init_resident
};
