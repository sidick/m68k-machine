/*
 * pcieprobe.c -- PCIEProbe: the guest-side probe for pcie.library
 * (docs/pcie-library.md section 11), the pcie-personality sibling of
 * m68k/pciprobe/pciprobe.c.
 *
 * A normal CLI program (libnix startup) that exercises only the PUBLIC
 * pcie.library API a driver would call, narrating every check over
 * serial with KPrintF. Every line starts "PCIEPROBE "; each check prints
 * expected and got in hex and PASS/FAIL (absence of a complaint is never
 * success on this platform). The single verdict is "PCIEPROBE result:
 * ALL PASS" only if every check passed.
 *
 * The one deliberately out-of-band step is the INT2 harness: finding the
 * pcibridge card itself (FindConfigDev, product 7) to poke INTX_TEST, the
 * same labelled harness step pciprobe.c uses.
 */

#include <exec/types.h>
#include <exec/nodes.h>
#include <exec/interrupts.h>
#include <exec/libraries.h>
#include <dos/dos.h>
#include <utility/tagitem.h>
#include <libraries/configvars.h>

#include <proto/exec.h>
#include <proto/expansion.h>
#include <proto/dos.h>
#include <clib/debug_protos.h>

#include <libraries/pcie.h>
#include <inline/pcie.h>
#include "pcie_card.h"

#define NET_VENDOR 0x1AF4UL
#define NET_DEVICE 0x1041UL
#define NET_BAR0_SIZE 0x4000UL

/* The BAR window and DMA mapping are NOT constants here: they are whatever
 * the host says (docs/pcie-library.md section 14). The probe reads the
 * card's raw registers itself -- out-of-band, the same labelled harness step
 * as INTX_TEST -- and checks the library's answers against that independent
 * reading, in whichever mode the host is in. */
static volatile UBYTE *g_regs; /* the pcibridge board, from FindConfigDev */
static ULONG g_features;
static BOOL g_rom; /* the board has a ROM, so the library is that one */
static ULONG g_win_lo, g_win_hi;

static ULONG rd(ULONG off)
{
    return *(volatile ULONG *)(g_regs + off);
}

/* The bus address the HOST's table gives RAM address `a`; 0 if it is not
 * in any mapped region. On a legacy host (no DMA_MAP) that is `a` itself. */
static ULONG expected_bus(ULONG a)
{
    ULONG n, i;

    if (!(g_features & PCIB_FEAT_DMA_MAP))
        return a;
    n = rd(PCIB_DMA_COUNT);
    for (i = 0; i < n && i < PCIB_DMA_REGIONS_MAX; i++) {
        ULONG at = PCIB_DMA_TABLE + i * PCIB_DMA_ENTRY_BYTES;
        ULONG g = rd(at), len = rd(at + 4), hi = rd(at + 8), lo = rd(at + 12);

        if (len && a >= g && a - g < len && hi == 0)
            return lo + (a - g);
    }
    return 0;
}

#define INTX_POLL_LIMIT 2000000UL
#define QUIET_POLL      300000UL /* "nothing arrives" window */

struct Library *PCIEBase;
struct ExpansionBase *ExpansionBase;

static LONG g_all_pass = 1;

struct IntxState {
    volatile UBYTE *regbase;
    volatile ULONG counter;
};
static struct IntxState g_intx;
static struct Interrupt g_intr;
extern void pcieprobe_int_server(void);

/* The C half of the INT2 server (see pcieprobe_int.S): acknowledge by
 * deasserting the diagnostic line, count the dispatch. */
void pcieprobe_intx_handler(struct IntxState *state)
{
    volatile ULONG *status = (volatile ULONG *)(state->regbase + PCIB_INTX_STATUS);
    volatile ULONG *test   = (volatile ULONG *)(state->regbase + PCIB_INTX_TEST);

    if (*status & PCIB_INTX_A) {
        *test = 0;
        state->counter++;
    }
}

/* A message server, as a C driver writes one: D0 = the vector. */
struct MsgState {
    volatile ULONG *test;   /* PCIB_MSG_TEST */
    volatile ULONG count;
    volatile ULONG vector;  /* the last one served */
    volatile ULONG again;   /* slot to fire once more from inside */
};
static struct MsgState g_msg;
static struct Interrupt g_msg_intr, g_msg_intr2;

static ULONG msg_server(ULONG vector __asm("d0"),
                        struct MsgState *st __asm("a1"))
{
    ULONG again = st->again;

    st->count++;
    st->vector = vector;
    st->again = 0;
    if (again)
        *st->test = again;
    return 1;
}

static void check(CONST_STRPTR name, ULONG expected, ULONG got)
{
    BOOL pass = (expected == got);

    if (!pass)
        g_all_pass = 0;
    KPrintF((CONST_STRPTR)"PCIEPROBE %s: expected $%08lx got $%08lx %s\n",
            name, expected, got,
            pass ? (CONST_STRPTR)"PASS" : (CONST_STRPTR)"FAIL");
}

static void hex_upper(ULONG v, int digits, char *buf)
{
    static const char hexchars[] = "0123456789ABCDEF";
    int i;

    buf[digits] = '\0';
    for (i = digits - 1; i >= 0; i--) {
        buf[i] = hexchars[v & 0xFUL];
        v >>= 4;
    }
}

static int fail_result(void)
{
    KPrintF((CONST_STRPTR)"PCIEPROBE result: FAIL\n");
    return RETURN_FAIL;
}

static void pump_ints(void)
{
    /* Give INT2 a window to be delivered. */
    ULONG i;
    for (i = 0; i < QUIET_POLL; i++)
        __asm volatile("" ::: "memory");
}

static ULONG wait_messages(ULONG want)
{
    ULONG i;

    for (i = 0; i < INTX_POLL_LIMIT && g_msg.count < want; i++)
        ;
    return g_msg.count;
}

/* MSI-X on the network card (docs/pcie-library.md section 8.5), when the host
 * takes messages. PCIB_MSG_TEST stands in for the card, whose own messages
 * need a driver (the virtionet.device test has them). */
static void probe_messages(struct pci_dev *net)
{
    volatile ULONG *enable = (volatile ULONG *)(g_regs + PCIB_MSG_ENABLE);
    ULONG cap = FindCapability(net, 0x11), slot0, slot2, bar1 = 0;
    struct TagItem a[] = { { PRM_MemoryAddr1, (ULONG)&bar1 }, { TAG_DONE, 0 } };

    if (!(g_features & PCIB_FEAT_MESSAGES)) {
        KPrintF((CONST_STRPTR)"PCIEPROBE messages: this host takes none\n");
        check((CONST_STRPTR)"AllocIntVectors MSI-X only",
              (ULONG)PCIE_ERR_NOTSUPP,
              (ULONG)AllocIntVectors(net, 1, 1, PCI_IRQ_MSIX));
        return;
    }
    KPrintF((CONST_STRPTR)"PCIEPROBE messages: MSI-X capability at $%02lx\n",
            cap);
    GetBoardAttrsA(net, a);

    check((CONST_STRPTR)"MSI-X min 4 of 3", (ULONG)PCIE_ERR_NOMEM,
          (ULONG)AllocIntVectors(net, 4, 8, PCI_IRQ_MSIX | PCI_IRQ_MSI));
    check((CONST_STRPTR)"MSI-X preferred to INTx", 1,
          (ULONG)AllocIntVectors(net, 1, 1, PCI_IRQ_MSIX | PCI_IRQ_INTX));
    check((CONST_STRPTR)"vector type MSI-X", PCI_IRQ_MSIX,
          GetIntVectorType(net));
    FreeIntVectors(net);
    check((CONST_STRPTR)"MSI-X 2 to 8 gives 3", 3,
          (ULONG)AllocIntVectors(net, 2, 8, PCI_IRQ_ALL_TYPES));
    check((CONST_STRPTR)"allocated is busy", (ULONG)PCIE_ERR_BUSY,
          (ULONG)AllocIntVectors(net, 1, 1, PCI_IRQ_INTX));
    check((CONST_STRPTR)"MSI-X still off", 0,
          (ULONG)pci_read_config_word(cap + 2, net) & 0x8000UL);
    pci_write_config_word(cap + 2, 0x8000, net);
    check((CONST_STRPTR)"a driver cannot turn it on itself", 0,
          (ULONG)pci_read_config_word(cap + 2, net) & 0x8000UL);

    g_msg.test = (volatile ULONG *)(g_regs + PCIB_MSG_TEST);
    g_msg_intr.is_Node.ln_Type = NT_INTERRUPT;
    g_msg_intr.is_Node.ln_Name = (char *)"PCIEProbe message";
    g_msg_intr.is_Data = (APTR)&g_msg;
    g_msg_intr.is_Code = (VOID (*)())(APTR)msg_server;
    g_msg_intr2 = g_msg_intr;

    check((CONST_STRPTR)"message server on vector 3", (ULONG)PCIE_ERR_INVAL,
          (ULONG)AddIntVectorServer(net, 3, &g_msg_intr));
    check((CONST_STRPTR)"message server on vector 0", (ULONG)PCIE_OK,
          (ULONG)AddIntVectorServer(net, 0, &g_msg_intr));
    slot0 = *enable;
    check((CONST_STRPTR)"a second server on vector 0", (ULONG)PCIE_ERR_BUSY,
          (ULONG)AddIntVectorServer(net, 0, &g_msg_intr2));
    check((CONST_STRPTR)"message server on vector 2", (ULONG)PCIE_OK,
          (ULONG)AddIntVectorServer(net, 2, &g_msg_intr2));
    slot2 = *enable & ~slot0;
    check((CONST_STRPTR)"MSI-X on", 0x8000UL,
          (ULONG)pci_read_config_word(cap + 2, net) & 0xC000UL);
    check((CONST_STRPTR)"table: 0 open, 1 masked, 2 open", 0x010UL,
          (pci_inl((APTR)(bar1 + 0x0C)) & 1) << 8 |
          (pci_inl((APTR)(bar1 + 0x1C)) & 1) << 4 |
          (pci_inl((APTR)(bar1 + 0x2C)) & 1));

    *g_msg.test = slot2;
    check((CONST_STRPTR)"message served (count)", 1, wait_messages(1));
    check((CONST_STRPTR)"message served (vector)", 2, g_msg.vector);
    *g_msg.test = slot0;
    check((CONST_STRPTR)"the other vector (count)", 2, wait_messages(2));
    check((CONST_STRPTR)"the other vector (vector)", 0, g_msg.vector);

    /* One that comes while its server runs is a new one. */
    g_msg.again = slot2;
    *g_msg.test = slot2;
    check((CONST_STRPTR)"a message during its server is not lost", 4,
          wait_messages(4));

    check((CONST_STRPTR)"mask vector 2", 1, (ULONG)MaskIntVector(net, 2));
    check((CONST_STRPTR)"mask vector 1 (no server)", 0,
          (ULONG)MaskIntVector(net, 1));
    *g_msg.test = slot2;
    pump_ints();
    check((CONST_STRPTR)"a masked message waits", 4, g_msg.count);
    check((CONST_STRPTR)"unmask vector 2", 1, (ULONG)UnmaskIntVector(net, 2));
    check((CONST_STRPTR)"and comes after unmask", 5, wait_messages(5));

    RemIntVectorServer(net, 2, &g_msg_intr); /* not the one on it */
    check((CONST_STRPTR)"only its own server is removed", slot0 | slot2,
          *enable);
    RemIntVectorServer(net, 2, &g_msg_intr2);
    check((CONST_STRPTR)"vector 2 removed", slot0, *enable);
    FreeIntVectors(net); /* with vector 0's server still there */
    check((CONST_STRPTR)"freed: nothing enabled", 0, *enable);
    check((CONST_STRPTR)"freed: MSI-X off", 0,
          (ULONG)pci_read_config_word(cap + 2, net) & 0x8000UL);
    check((CONST_STRPTR)"freed: no type", 0, GetIntVectorType(net));
    *g_msg.test = slot0 | slot2;
    pump_ints();
    check((CONST_STRPTR)"freed: no message", 5, g_msg.count);
}

/* A driver that closes the library and forgets its message vector: once the
 * library has gone nobody could serve a message, so none may assert INT2. */
static BOOL forget_vector(struct pci_dev *net)
{
    LONG got;

    if (!(g_features & PCIB_FEAT_MESSAGES))
        return FALSE;
    got = AllocIntVectors(net, 1, 1, PCI_IRQ_MSIX);
    check((CONST_STRPTR)"forgotten vector: allocated", 1, (ULONG)got);
    if (got != 1)
        return got == PCIE_ERR_IO; /* the one error that may leave the card
                                    * held for us */
    check((CONST_STRPTR)"forgotten vector: server", (ULONG)PCIE_OK,
          (ULONG)AddIntVectorServer(net, 0, &g_msg_intr));
    return TRUE;
}

/* `ours`: what the card holds, if anything, is forget_vector()'s. */
static void probe_expunge(struct pci_dev *net, BOOL ours)
{
    struct Library *lib;
    ULONG count = g_msg.count;

    if (!(g_features & PCIB_FEAT_MESSAGES))
        return;
    Forbid();
    lib = (struct Library *)FindName(&SysBase->LibList,
                                     (CONST_STRPTR)"pcie.library");
    if (lib)
        RemLibrary(lib);
    lib = (struct Library *)FindName(&SysBase->LibList,
                                     (CONST_STRPTR)"pcie.library");
    Permit();
    if (g_rom)
        check((CONST_STRPTR)"the board's ROM: not expunged", 1, (ULONG)(lib != NULL));
    else
        check((CONST_STRPTR)"expunged", 0, (ULONG)lib);
    if (lib) {
        /* The ROM's, or someone else has it open. Leave no server in our memory, and their
         * slots alone. */
        if (ours &&
            (PCIEBase = OpenLibrary((CONST_STRPTR)"pcie.library", 0))) {
            FreeIntVectors(net);
            CloseLibrary(PCIEBase);
            PCIEBase = NULL;
        }
        return;
    }
    check((CONST_STRPTR)"expunged: no message enabled", 0,
          *(volatile ULONG *)(g_regs + PCIB_MSG_ENABLE));
    *(volatile ULONG *)(g_regs + PCIB_MSG_TEST) = 0xFFFFFFFFUL;
    check((CONST_STRPTR)"expunged: no slot held", 0,
          *(volatile ULONG *)(g_regs + PCIB_MSG_PENDING));
    check((CONST_STRPTR)"expunged: server not called", count, g_msg.count);
    lib = OpenLibrary((CONST_STRPTR)"pcie.library", 0);
    check((CONST_STRPTR)"expunged: it can be started again", 1, (ULONG)(lib != NULL));
    if (lib)
        CloseLibrary(lib);
}

static ULONG wait_count(ULONG want)
{
    ULONG i;
    for (i = 0; i < INTX_POLL_LIMIT; i++) {
        if (g_intx.counter >= want)
            break;
    }
    return g_intx.counter;
}

/* `PCIEProbe DISPLAY`: be a display driver for QEMU's standard VGA for ten seconds. It claims the
 * card, sets a mode of its own, 320x200, and gives the card back in it. */
static void vga(volatile UBYTE *regs, UWORD index, UWORD value)
{
    /* The registers of the Bochs display, 16 bits each and little-endian. */
    *(volatile UWORD *)(regs + 0x500 + index * 2) =
        (UWORD)(value << 8 | value >> 8);
}

static int display(void)
{
    struct pci_dev *card;
    struct Node owner = { 0 };
    ULONG regs = 0;
    struct TagItem where[] = { { PRM_MemoryAddr2, (ULONG)&regs }, { TAG_DONE, 0 } };
    struct TagItem claim[] = { { PRM_BoardOwner, (ULONG)&owner }, { TAG_DONE, 0 } };

    PCIEBase = OpenLibrary((CONST_STRPTR)"pcie.library", 3);
    if (!PCIEBase)
        return fail_result();
    owner.ln_Name = (char *)"PCIEProbe";
    card = pci_find_device(0x1234, 0x1111, NULL);
    if (!card || GetBoardAttrsA(card, where) != 1 || !regs ||
        !SetBoardAttrsA(card, claim)) {
        KPrintF((CONST_STRPTR)"PCIEPROBE display: FAIL card $%08lx "
                "registers $%08lx\n", (ULONG)card, regs);
        CloseLibrary(PCIEBase);
        return fail_result();
    }
    vga((volatile UBYTE *)regs, 4, 0);
    vga((volatile UBYTE *)regs, 1, 320);
    vga((volatile UBYTE *)regs, 2, 200);
    vga((volatile UBYTE *)regs, 3, 32);
    vga((volatile UBYTE *)regs, 4, 0x41);
    KPrintF((CONST_STRPTR)"PCIEPROBE display: claimed\n");
    Delay(500);
    claim[0].ti_Data = 0;
    SetBoardAttrsA(card, claim);
    KPrintF((CONST_STRPTR)"PCIEPROBE display: released\n");
    CloseLibrary(PCIEBase);
    return RETURN_OK;
}

/* `PCIEProbe MEMORY`: write to both ends of every prefetchable BAR of 16 MB or more, read it
 * back, and time writes. The test looks at the same bytes from the PC's side. Only prefetchable ones are
 * memory: a graphics card can have 16 MB of registers. It destroys what is there, such as a picture. */
#define BIG_BAR 0x1000000UL
#define SPEED_BYTES 0x400000UL

static ULONG frames(void)
{
    struct DateStamp now;

    DateStamp(&now);
    return (ULONG)(now.ds_Minute * 60 * TICKS_PER_SECOND + now.ds_Tick);
}

static int memory(void)
{
    static const ULONG address_tag[] = { PRM_MemoryAddr0, PRM_MemoryAddr1, PRM_MemoryAddr2,
                                         PRM_MemoryAddr3, PRM_MemoryAddr4, PRM_MemoryAddr5 };
    static const ULONG size_tag[] = { PRM_MemorySize0, PRM_MemorySize1, PRM_MemorySize2,
                                      PRM_MemorySize3, PRM_MemorySize4, PRM_MemorySize5 };
    static const ULONG flags_tag[] = { PRM_MemoryFlags0, PRM_MemoryFlags1, PRM_MemoryFlags2,
                                       PRM_MemoryFlags3, PRM_MemoryFlags4, PRM_MemoryFlags5 };
    struct pci_dev *card = NULL;
    ULONG found = 0;

    PCIEBase = OpenLibrary((CONST_STRPTR)"pcie.library", 3);
    if (!PCIEBase)
        return fail_result();
    while ((card = FindBoardA(card, NULL)) != NULL) {
        int b;

        for (b = 0; b < 6; b++) {
            ULONG at = 0, size = 0, flags = 0, i, ticks;
            struct TagItem where[] = { { address_tag[b], (ULONG)&at },
                                       { size_tag[b], (ULONG)&size },
                                       { flags_tag[b], (ULONG)&flags }, { TAG_DONE, 0 } };
            volatile ULONG *first, *last;

            GetBoardAttrsA(card, where);
            if (size < BIG_BAR || (flags & 9) != 8) /* bit 0: ports, 3: prefetchable */
                continue;
            if (!at) {
                KPrintF((CONST_STRPTR)"PCIEPROBE memory: FAIL %04lx:%04lx BAR%ld of "
                        "$%08lx has no address\n", (ULONG)card->vendor,
                        (ULONG)card->device, (LONG)b, size);
                continue;
            }
            first = (volatile ULONG *)at;
            last = (volatile ULONG *)(at + size - 4);
            *first = 0x416D6967UL;              /* "Amig" */
            *last = 0x61204D34UL;               /* "a M4" */
            *(volatile UBYTE *)(at + 5) = 0x5A; /* and one byte beside it */
            *(volatile UWORD *)(at + 8 + 1) = 0xBEEF; /* not aligned */
            check((CONST_STRPTR)"memory: the first long", 0x416D6967UL, *first);
            check((CONST_STRPTR)"memory: the last long", 0x61204D34UL, *last);
            check((CONST_STRPTR)"memory: a byte", 0x5A,
                  *(volatile UBYTE *)(at + 5));
            check((CONST_STRPTR)"memory: a word at an odd address", 0xBEEF,
                  *(volatile UWORD *)(at + 9));
            ticks = frames();
            for (i = 0; i < SPEED_BYTES / 4; i++)
                first[0x1000 + i] = i;
            ticks = frames() - ticks;
            check((CONST_STRPTR)"memory: the last of many", SPEED_BYTES / 4 - 1,
                  first[0x1000 + SPEED_BYTES / 4 - 1]);
            /* Where the MMU has no memory it can have one page for all addresses, and that
             * passes everything before this. */
            check((CONST_STRPTR)"memory: the first long after them", 0x416D6967UL, *first);
            KPrintF((CONST_STRPTR)"PCIEPROBE memory: %04lx:%04lx BAR%ld of $%08lx at "
                    "$%08lx: 4 MB written in %ld/50 s\n", (ULONG)card->vendor,
                    (ULONG)card->device, (LONG)b, size, at, ticks);
            found++;
        }
    }
    KPrintF((CONST_STRPTR)"PCIEPROBE memory: done, %ld BAR(s), %s\n", found,
            g_all_pass && found ? (CONST_STRPTR)"all pass" : (CONST_STRPTR)"FAIL");
    CloseLibrary(PCIEBase);
    return g_all_pass && found ? RETURN_OK : fail_result();
}

int main(int argc, char **argv)
{
    BOOL forgot;
    struct pci_dev *board, *net;
    struct Library *bcm;
    LONG count = 0;
    ULONG memaddr0 = 0, memsize0 = 0, memflags0 = 0xFF;
    ULONG pci_addr;
    struct ConfigDev *cd = NULL;

    if (argc > 1 && argv[1][0] == 'D')
        return display();
    if (argc > 1 && argv[1][0] == 'M')
        return memory();

    /* ---- 0: the host, read raw (harness step). --------------------- */
    ExpansionBase = (struct ExpansionBase *)
        OpenLibrary((CONST_STRPTR)"expansion.library", 36);
    if (ExpansionBase)
        cd = FindConfigDev(NULL, PCIBRIDGE_MANUFACTURER, PCIE_PRODUCT);
    if (!cd) {
        KPrintF((CONST_STRPTR)"PCIEPROBE host: FAIL no pcibridge ConfigDev "
                "(manufacturer $%04lx product %ld)\n",
                (ULONG)PCIBRIDGE_MANUFACTURER, (LONG)PCIE_PRODUCT);
        return fail_result();
    }
    g_regs = (volatile UBYTE *)cd->cd_BoardAddr;
    g_rom = (cd->cd_Rom.er_Type & ERTF_DIAGVALID) != 0;
    g_features = rd(PCIB_FEATURES);
    if (g_features & PCIB_FEAT_HOST_WINDOW) {
        g_win_lo = rd(PCIB_WINDOW_BASE);
        g_win_hi = g_win_lo + rd(PCIB_WINDOW_LEN);
        if (g_win_hi < g_win_lo)
            g_win_hi = 0xFFFFFFFFUL;
    } else {
        g_win_lo = PCIB_PCI_MEM_BASE;
        g_win_hi = PCIB_PCI_MEM_BASE + PCIB_PCI_MEM_BYTES;
    }
    KPrintF((CONST_STRPTR)"PCIEPROBE host: features $%02lx window "
            "[$%08lx,$%08lx) dma regions %ld (%s)\n", g_features, g_win_lo,
            g_win_hi, (LONG)((g_features & PCIB_FEAT_DMA_MAP) ?
                             rd(PCIB_DMA_COUNT) : 0),
            (g_features & PCIB_FEAT_BARS_PREASSIGNED) ?
                (CONST_STRPTR)"BARs preassigned" :
            (g_features & PCIB_FEAT_HOST_WINDOW) ?
                (CONST_STRPTR)"host window, library allocates" :
                (CONST_STRPTR)"legacy host");

    /* ---- 1: open both names; they share one state. ---------------- */
    PCIEBase = OpenLibrary((CONST_STRPTR)"pcie.library", 3);
    if (!PCIEBase) {
        KPrintF((CONST_STRPTR)"PCIEPROBE openlibrary: FAIL pcie.library "
                "version 3 not available\n");
        return fail_result();
    }
    KPrintF((CONST_STRPTR)"PCIEPROBE openlibrary: PASS pcie.library opened "
            "(version %ld)\n", (LONG)PCIEBase->lib_Version);

    bcm = OpenLibrary((CONST_STRPTR)"bcmpcie.library", 3);
    if (!bcm) {
        g_all_pass = 0;
        KPrintF((CONST_STRPTR)"PCIEPROBE openlibrary alias: FAIL "
                "bcmpcie.library not available\n");
    } else {
        KPrintF((CONST_STRPTR)"PCIEPROBE openlibrary alias: PASS "
                "bcmpcie.library opened (version %ld)\n",
                (LONG)bcm->lib_Version);
        check((CONST_STRPTR)"alias is a distinct base", 1,
              (ULONG)(bcm != PCIEBase));
    }

    /* The 59 documented slots after the 4 standard ones end at -378;
     * lib_NegSize is that rounded up to a longword boundary. */
    check((CONST_STRPTR)"vector table length (NegSize 378..380)", 1,
          (ULONG)(PCIEBase->lib_NegSize >= 378 &&
                  PCIEBase->lib_NegSize <= 380));
    check((CONST_STRPTR)"pci_bus id", PCIE_BUS_ID, pci_bus());

    /* ---- 2: walk the bus. ------------------------------------------- */
    board = NULL;
    while ((board = FindBoardA(board, NULL)) != NULL) {
        ULONG v = 0, d = 0, rev = 0, cl = 0, sc = 0, slot = 0, fn = 0;
        struct TagItem attrs[] = {
            { PRM_Vendor, (ULONG)&v }, { PRM_Device, (ULONG)&d },
            { PRM_Revision, (ULONG)&rev }, { PRM_Class, (ULONG)&cl },
            { PRM_SubClass, (ULONG)&sc }, { PRM_SlotNumber, (ULONG)&slot },
            { PRM_FunctionNumber, (ULONG)&fn }, { TAG_DONE, 0 }
        };
        GetBoardAttrsA(board, attrs);
        KPrintF((CONST_STRPTR)"PCIEPROBE board %ld: vendor $%04lx device "
                "$%04lx revision $%02lx class $%02lx subclass $%02lx slot "
                "%ld function %ld\n", count, v, d, rev, cl, sc,
                (LONG)slot, (LONG)fn);
        count++;
    }
    KPrintF((CONST_STRPTR)"PCIEPROBE bus walk: %ld board(s) found\n", count);

    /* ---- 3: find the virtio-net function three ways. ------------------ */
    {
        struct TagItem filter[] = {
            { PRM_Vendor, NET_VENDOR }, { PRM_Device, NET_DEVICE },
            { TAG_DONE, 0 }
        };
        struct TagItem wide[] = { /* junk in the high halves is masked */
            { PRM_Vendor, 0xABCD0000UL | NET_VENDOR },
            { PRM_Device, 0x12340000UL | NET_DEVICE }, { TAG_DONE, 0 }
        };
        struct TagItem ranged[] = { /* the observable never-matches quirk */
            { PRM_Vendor, NET_VENDOR }, { PRM_MemRangeLower, 0 },
            { TAG_DONE, 0 }
        };
        struct pci_dev *by_dev;

        net = FindBoardA(NULL, filter);
        if (!net) {
            KPrintF((CONST_STRPTR)"PCIEPROBE find virtio-net: FAIL no board "
                    "matched vendor $%04lx device $%04lx\n",
                    NET_VENDOR, NET_DEVICE);
            return fail_result();
        }
        KPrintF((CONST_STRPTR)"PCIEPROBE find virtio-net: PASS board "
                "$%08lx\n", (ULONG)net);
        check((CONST_STRPTR)"find by tags masks junk bits",
              (ULONG)net, (ULONG)FindBoardA(NULL, wide));
        by_dev = pci_find_device(NET_VENDOR, NET_DEVICE, NULL);
        check((CONST_STRPTR)"pci_find_device agrees",
              (ULONG)net, (ULONG)by_dev);
        check((CONST_STRPTR)"pci_find_device wildcard continues",
              0, (ULONG)pci_find_device(NET_VENDOR, 0xFFFF, net));
        check((CONST_STRPTR)"pci_find_class (net 0x020000)",
              (ULONG)net, (ULONG)pci_find_class(0x020000UL, NULL));
        check((CONST_STRPTR)"pci_find_slot (00:01.0)",
              (ULONG)net, (ULONG)pci_find_slot(0, 1 << 3));
        check((CONST_STRPTR)"FindBoard memrange tag never matches",
              0, (ULONG)FindBoardA(NULL, ranged));
        check((CONST_STRPTR)"alias shares the device records",
              (ULONG)net,
              (ULONG)({ struct Library *save = PCIEBase; struct pci_dev *r;
                        PCIEBase = bcm ? bcm : PCIEBase;
                        r = pci_find_device(NET_VENDOR, NET_DEVICE, NULL);
                        PCIEBase = save; r; }));
    }

    /* ---- 4: LITTLE-ENDIAN-CORRECT config values (section 6.1) -- the
     * opposite of prometheus.library's swapped presentation. ---------- */
    check((CONST_STRPTR)"config long@0", 0x10411AF4UL,
          pci_read_config_long(0, net));
    check((CONST_STRPTR)"config word@0 (vendor)", 0x1AF4UL,
          (ULONG)pci_read_config_word(0, net));
    check((CONST_STRPTR)"config word@2 (device)", 0x1041UL,
          (ULONG)pci_read_config_word(2, net));
    check((CONST_STRPTR)"config byte@0", 0xF4UL,
          (ULONG)pci_read_config_byte(0, net));
    check((CONST_STRPTR)"config byte@1", 0x1AUL,
          (ULONG)pci_read_config_byte(1, net));
    check((CONST_STRPTR)"config byte@3", 0x10UL,
          (ULONG)pci_read_config_byte(3, net));
    check((CONST_STRPTR)"ext config long@0 agrees",
          0x10411AF4UL, ReadExtConfigLong(0, net));
    check((CONST_STRPTR)"ext config long@0x100 (no ext caps)",
          0UL, ReadExtConfigLong(0x100, net));
    check((CONST_STRPTR)"ext config past 4K fails closed",
          0xFFFFFFFFUL, ReadExtConfigLong(0x1000, net));
    check((CONST_STRPTR)"FindExtCapability (none)", 0UL,
          FindExtCapability(net, 0x0001));
    check((CONST_STRPTR)"FindCapability vendor-specific present", 1UL,
          (ULONG)(FindCapability(net, 0x09) != 0));
    check((CONST_STRPTR)"FindCapability absent id", 0UL,
          FindCapability(net, 0x7E));

    /* ---- 5: BAR0, regions, translation. -------------------------------- */
    {
        ULONG ma = 0, ms = 0, mf = 0xFF, wlo = 0, whi = 0, owner = 0xDEAD;
        struct TagItem a[] = {
            { PRM_MemoryAddr0, (ULONG)&ma }, { PRM_MemorySize0, (ULONG)&ms },
            { PRM_MemoryFlags0, (ULONG)&mf },
            { PRM_PCIMemWindowLow, (ULONG)&wlo },
            { PRM_PCIMemWindowHigh, (ULONG)&whi },
            { PRM_BoardOwner, (ULONG)&owner }, { TAG_DONE, 0 }
        };
        ULONG answered = GetBoardAttrsA(net, a);
        ULONG cfgarea = 0x5555, ca = 0;
        struct TagItem unk[] = { { PRM_ConfigArea, (ULONG)&cfgarea },
                                 { TAG_DONE, 0 } };
        (void)ca;

        memaddr0 = ma; memsize0 = ms; memflags0 = mf;
        check((CONST_STRPTR)"attrs answered", 6, answered);
        check((CONST_STRPTR)"attr PRM_ConfigArea unanswered", 0,
              GetBoardAttrsA(net, unk));
        check((CONST_STRPTR)"bar0 memsize0", NET_BAR0_SIZE, memsize0);
        check((CONST_STRPTR)"bar0 memflags0 (32-bit, non-prefetch)", 0,
              memflags0);
        check((CONST_STRPTR)"pci window low (vs the host's own)", g_win_lo, wlo);
        check((CONST_STRPTR)"pci window high (vs the host's own)", g_win_hi, whi);
        check((CONST_STRPTR)"initial owner", 0, owner);
        if (memaddr0 == 0) {
            g_all_pass = 0;
            KPrintF((CONST_STRPTR)"PCIEPROBE bar0 memaddr0: FAIL zero\n");
        } else {
            KPrintF((CONST_STRPTR)"PCIEPROBE bar0 memaddr0: PASS nonzero "
                    "($%08lx)\n", memaddr0);
        }
    }

    pci_addr = pci_read_config_long(0x10, net) & ~0xFUL;
    {
        char cpubuf[9], pcibuf[9], sizebuf[5];
        hex_upper(memaddr0, 8, cpubuf);
        hex_upper(pci_addr, 8, pcibuf);
        hex_upper(memsize0, 4, sizebuf);
        /* Parsed by the host test and cross-checked against --inspect. */
        KPrintF((CONST_STRPTR)"PCIEPROBE bar0: cpu $%s pci $%s size $%s\n",
                (CONST_STRPTR)cpubuf, (CONST_STRPTR)pcibuf,
                (CONST_STRPTR)sizebuf);
    }
    if (pci_addr >= g_win_lo && pci_addr < g_win_hi) {
        KPrintF((CONST_STRPTR)"PCIEPROBE bar0 pci range: PASS $%08lx in "
                "[$%08lx,$%08lx)\n", pci_addr, g_win_lo,
                g_win_hi);
    } else {
        g_all_pass = 0;
        KPrintF((CONST_STRPTR)"PCIEPROBE bar0 pci range: FAIL $%08lx not in "
                "[$%08lx,$%08lx)\n", pci_addr, g_win_lo,
                g_win_hi);
    }
    check((CONST_STRPTR)"ObtainPCIRegion whole BAR", memaddr0,
          (ULONG)ObtainPCIRegion(net, pci_addr, memsize0));
    check((CONST_STRPTR)"ObtainPCIRegion offset inside BAR", memaddr0 + 0x3000,
          (ULONG)ObtainPCIRegion(net, pci_addr + 0x3000, 0x100));
    check((CONST_STRPTR)"ObtainPCIRegion overruns BAR", 0,
          (ULONG)ObtainPCIRegion(net, pci_addr + 0x3F00, 0x200));
    check((CONST_STRPTR)"ObtainPCIRegion size wraps", 0,
          (ULONG)ObtainPCIRegion(net, pci_addr, 0xFFFFFFF0UL));
    check((CONST_STRPTR)"ObtainPCIRegion address 0", 0,
          (ULONG)ObtainPCIRegion(net, 0, 4));
    check((CONST_STRPTR)"logic->physic BAR", pci_addr,
          (ULONG)pci_logic_to_physic_addr((APTR)memaddr0, net));
    check((CONST_STRPTR)"physic->logic BAR", memaddr0,
          (ULONG)pci_physic_to_logic_addr((APTR)pci_addr, net));
    check((CONST_STRPTR)"logic->physic NULL", 0,
          (ULONG)pci_logic_to_physic_addr(NULL, net));

    /* ---- 6: aperture accesses through the LE-correct port I/O. ---------- */
    {
        /* Past every BAR of the bus, in the same aperture slice. */
        volatile UBYTE *unclaimed = (volatile UBYTE *)(memaddr0 + 0x40000UL);
        volatile UBYTE *devcfg = (volatile UBYTE *)(memaddr0 + 0x3000UL);
        static const UBYTE mac[6] = { 0x02, 0x6D, 0x36, 0x4B, 0x00, 0x01 };
        UBYTE got[6];
        BOOL pass = TRUE;
        int i;

        check((CONST_STRPTR)"aperture long (master-abort)", 0xFFFFFFFFUL,
              pci_inl((APTR)unclaimed));
        check((CONST_STRPTR)"aperture word (master-abort)", 0xFFFFUL,
              (ULONG)pci_inw((APTR)unclaimed));
        check((CONST_STRPTR)"pci_inb(NULL) all ones", 0xFFUL,
              (ULONG)pci_inb(NULL));
        for (i = 0; i < 6; i++) {
            got[i] = pci_inb((APTR)(devcfg + i));
            if (got[i] != mac[i])
                pass = FALSE;
        }
        if (!pass)
            g_all_pass = 0;
        KPrintF((CONST_STRPTR)"PCIEPROBE bar0 device mac: expected "
                "%02lx:%02lx:%02lx:%02lx:%02lx:%02lx got "
                "%02lx:%02lx:%02lx:%02lx:%02lx:%02lx %s\n",
                (ULONG)mac[0], (ULONG)mac[1], (ULONG)mac[2], (ULONG)mac[3],
                (ULONG)mac[4], (ULONG)mac[5], (ULONG)got[0], (ULONG)got[1],
                (ULONG)got[2], (ULONG)got[3], (ULONG)got[4], (ULONG)got[5],
                pass ? (CONST_STRPTR)"PASS" : (CONST_STRPTR)"FAIL");
        /* Address-invariant aperture: bytes 02 6D 36 4B land big-endian
         * as $026D364B; the LE-correcting pci_inl swaps them. */
        check((CONST_STRPTR)"pci_inl swaps (LE-corrected)", 0x4B366D02UL,
              pci_inl((APTR)devcfg));
        check((CONST_STRPTR)"pci_inw swaps (LE-corrected)", 0x6D02UL,
              (ULONG)pci_inw((APTR)devcfg));
    }

    /* ---- 7: DMA. ------------------------------------------------------- */
    {
        APTR buf = pci_allocdma_mem(256, MEM_PCI | MEM_NONCACHEABLE);
        APTR buf2 = AllocateDMAMemoryForBoard(net, 64, 0);

        check((CONST_STRPTR)"dma alloc non-NULL", 1, (ULONG)(buf != NULL));
        check((CONST_STRPTR)"dma alloc for board non-NULL", 1,
              (ULONG)(buf2 != NULL));
        check((CONST_STRPTR)"dma 0-byte alloc is NULL", 0,
              (ULONG)pci_allocdma_mem(0, 0));
        if (buf) {
            /* The library's answer against the host's own table, read raw.
             * (Identity on a legacy host; shifted on a mapped one.) */
            ULONG want = expected_bus((ULONG)buf);

            check((CONST_STRPTR)"dma logic->physic (vs the host's table)",
                  want, (ULONG)pci_logic_to_physic_addr(buf, net));
            check((CONST_STRPTR)"dma physic->logic round trip", (ULONG)buf,
                  (ULONG)pci_physic_to_logic_addr((APTR)want, net));
            check((CONST_STRPTR)"dma last byte translates contiguously",
                  want + 255,
                  (ULONG)pci_logic_to_physic_addr((UBYTE *)buf + 255, net));
            if (g_features & PCIB_FEAT_DMA_MAP) {
                check((CONST_STRPTR)"mapped host: bus address differs from "
                      "the guest address", 1, (ULONG)(want != (ULONG)buf));
                check((CONST_STRPTR)"mapped host: the guest address is not "
                      "also a bus address of RAM", 0,
                      (ULONG)pci_physic_to_logic_addr(buf, net) ==
                      (ULONG)buf);
            }
            pci_freedma_mem(buf, 256);
        }
        if (buf2)
            ReleaseDMAMemoryForBoard(net, buf2, 64);
        pci_freedma_mem((APTR)0x00000004UL, 16); /* unknown: a no-op */
        pci_freedma_mem(NULL, 16);
        KPrintF((CONST_STRPTR)"PCIEPROBE dma free: done (incl. unknown and "
                "NULL, no fault)\n");
    }

    /* ---- 8: ownership. ----------------------------------------------------- */
    {
        ULONG owner = 0;
        struct TagItem own[] = { { PRM_BoardOwner, (ULONG)&owner },
                                 { TAG_DONE, 0 } };
        struct TagItem set1[] = { { PRM_BoardOwner, 0x1234 }, { TAG_DONE, 0 } };
        struct TagItem set2[] = { { PRM_BoardOwner, 0x5678 }, { TAG_DONE, 0 } };
        struct TagItem clr[] = { { PRM_BoardOwner, 0 }, { TAG_DONE, 0 } };
        struct TagItem bad[] = { { PRM_Vendor, 1 }, { TAG_DONE, 0 } };

        check((CONST_STRPTR)"obtain_card", 1, (ULONG)pci_obtain_card(net));
        check((CONST_STRPTR)"obtain_card again (owned)", 0,
              (ULONG)pci_obtain_card(net));
        GetBoardAttrsA(net, own);
        check((CONST_STRPTR)"owner is this task", (ULONG)FindTask(NULL), owner);
        pci_release_card(net);
        GetBoardAttrsA(net, own);
        check((CONST_STRPTR)"owner cleared by release", 0, owner);
        check((CONST_STRPTR)"SetBoardAttrs owner (free)", 1,
              (ULONG)SetBoardAttrsA(net, set1));
        check((CONST_STRPTR)"SetBoardAttrs owner (taken)", 0,
              (ULONG)SetBoardAttrsA(net, set2));
        check((CONST_STRPTR)"obtain_card while owned elsewhere", 0,
              (ULONG)pci_obtain_card(net));
        check((CONST_STRPTR)"SetBoardAttrs owner NULL clears", 1,
              (ULONG)SetBoardAttrsA(net, clr));
        check((CONST_STRPTR)"SetBoardAttrs non-owner tag fails", 0,
              (ULONG)SetBoardAttrsA(net, bad));
    }

    /* ---- 9: hostile calls fail closed. ------------------------------------------ */
    {
        struct pci_dev *bogus = (struct pci_dev *)0x00001234UL;
        ULONG v = 0;
        struct TagItem t[] = { { PRM_Vendor, (ULONG)&v }, { TAG_DONE, 0 } };

        check((CONST_STRPTR)"bogus dev config read", 0xFFFFFFFFUL,
              pci_read_config_long(0, bogus));
        check((CONST_STRPTR)"bogus dev attrs", 0, GetBoardAttrsA(bogus, t));
        check((CONST_STRPTR)"bogus dev as FindBoard continuation", 0,
              (ULONG)FindBoardA(bogus, NULL));
        check((CONST_STRPTR)"bogus dev ObtainPCIRegion", 0,
              (ULONG)ObtainPCIRegion(bogus, pci_addr, 4));
        check((CONST_STRPTR)"bogus dev set_master", 0,
              (ULONG)pci_set_master(bogus));
        check((CONST_STRPTR)"bogus dev AllocIntVectors", (ULONG)PCIE_ERR_INVAL,
              (ULONG)AllocIntVectors(bogus, 1, 1, PCI_IRQ_INTX));
        check((CONST_STRPTR)"NULL dev config read", 0xFFFFFFFFUL,
              pci_read_config_long(0, NULL));
    }

    /* ---- 10: stubs that report NOTSUPP. ------------------------------------------- */
    check((CONST_STRPTR)"EnableMSI notsupp", (ULONG)PCIE_ERR_NOTSUPP,
          (ULONG)EnableMSI(net));
    check((CONST_STRPTR)"FLR notsupp", (ULONG)PCIE_ERR_NOTSUPP, (ULONG)FLR(net));

    /* ---- 11: interrupts. --------------------------------------------------------------- */
    {
        volatile UBYTE *regs = (volatile UBYTE *)cd->cd_BoardAddr;
        volatile ULONG *test = (volatile ULONG *)(regs + PCIB_INTX_TEST);
        volatile ULONG *enable = (volatile ULONG *)(regs + PCIB_INTX_ENABLE);

        KPrintF((CONST_STRPTR)"PCIEPROBE intx harness: found pcibridge board "
                "at $%08lx (out-of-band harness step, not public API)\n",
                (ULONG)cd->cd_BoardAddr);

        g_intx.regbase = regs;
        g_intx.counter = 0;
        g_intr.is_Node.ln_Type = NT_INTERRUPT;
        g_intr.is_Node.ln_Name = (char *)"PCIEProbe";
        g_intr.is_Data = (APTR)&g_intx;
        g_intr.is_Code = (VOID (*)())pcieprobe_int_server;

        check((CONST_STRPTR)"intx type before alloc", 0,
              GetIntVectorType(net));
        check((CONST_STRPTR)"AllocIntVectors min 0 is 1", 1,
              (ULONG)AllocIntVectors(net, 0, 1, PCI_IRQ_INTX));
        FreeIntVectors(net);
        check((CONST_STRPTR)"AllocIntVectors min>max", (ULONG)PCIE_ERR_INVAL,
              (ULONG)AllocIntVectors(net, 2, 1, PCI_IRQ_INTX));
        check((CONST_STRPTR)"AllocIntVectors junk flags",
              (ULONG)PCIE_ERR_INVAL,
              (ULONG)AllocIntVectors(net, 1, 1, 0x80));
        check((CONST_STRPTR)"AllocIntVectors MSI only",
              (ULONG)PCIE_ERR_NOTSUPP,
              (ULONG)AllocIntVectors(net, 1, 1, PCI_IRQ_MSI));
        check((CONST_STRPTR)"AllocIntVectors min 2", (ULONG)PCIE_ERR_NOTSUPP,
              (ULONG)AllocIntVectors(net, 2, 4, PCI_IRQ_INTX));
        check((CONST_STRPTR)"AddIntVectorServer before alloc",
              (ULONG)PCIE_ERR_INVAL,
              (ULONG)AddIntVectorServer(net, 0, &g_intr));
        check((CONST_STRPTR)"AllocIntVectors (MSI|INTX) -> 1", 1,
              (ULONG)AllocIntVectors(net, 1, 1, PCI_IRQ_MSI | PCI_IRQ_INTX));
        check((CONST_STRPTR)"AllocIntVectors again busy",
              (ULONG)PCIE_ERR_BUSY,
              (ULONG)AllocIntVectors(net, 1, 1, PCI_IRQ_INTX));
        check((CONST_STRPTR)"intx type after alloc", PCI_IRQ_INTX,
              GetIntVectorType(net));
        check((CONST_STRPTR)"INTX_ENABLE before a server", 0, *enable);
        check((CONST_STRPTR)"AddIntVectorServer vector 1",
              (ULONG)PCIE_ERR_INVAL,
              (ULONG)AddIntVectorServer(net, 1, &g_intr));
        check((CONST_STRPTR)"AddIntVectorServer", (ULONG)PCIE_OK,
              (ULONG)AddIntVectorServer(net, 0, &g_intr));
        check((CONST_STRPTR)"AddIntVectorServer same again (idempotent)",
              (ULONG)PCIE_OK,
              (ULONG)AddIntVectorServer(net, 0, &g_intr));
        check((CONST_STRPTR)"INTX_ENABLE line A on", PCIB_INTX_A, *enable);

        /* Real INT2 dispatch through exec's chain into our client. */
        *test = PCIB_INTX_A;
        check((CONST_STRPTR)"server called via INT2 (count)", 1,
              wait_count(1));

        /* MaskIntVector drops the bridge-side enable, so a newly
         * asserted line must NOT arrive; unmask must deliver it. */
        check((CONST_STRPTR)"MaskIntVector", 1, (ULONG)MaskIntVector(net, 0));
        check((CONST_STRPTR)"INTX_ENABLE while masked", 0, *enable);
        *test = PCIB_INTX_A;
        pump_ints();
        check((CONST_STRPTR)"no dispatch while masked", 1, g_intx.counter);
        check((CONST_STRPTR)"UnmaskIntVector", 1,
              (ULONG)UnmaskIntVector(net, 0));
        check((CONST_STRPTR)"dispatch after unmask (count)", 2, wait_count(2));
        check((CONST_STRPTR)"CheckSetINTxMask reports idle line", 0,
              (ULONG)CheckSetINTxMask(net, TRUE));
        check((CONST_STRPTR)"CheckSetINTxMask(TRUE) masks at the bridge", 0,
              *enable);
        (void)CheckSetINTxMask(net, FALSE);
        check((CONST_STRPTR)"CheckSetINTxMask(FALSE) unmasks", PCIB_INTX_A,
              *enable);

        RemIntVectorServer(net, 0, &g_intr);
        check((CONST_STRPTR)"INTX_ENABLE after RemIntVectorServer", 0,
              *enable);
        FreeIntVectors(net);
        check((CONST_STRPTR)"intx type after free", 0, GetIntVectorType(net));

        /* A mask set before the server holds for it, until it is unmasked. */
        (void)AllocIntVectors(net, 1, 1, PCI_IRQ_INTX);
        (void)CheckSetINTxMask(net, TRUE);
        (void)AddIntVectorServer(net, 0, &g_intr);
        check((CONST_STRPTR)"INTX_ENABLE, masked before the server", 0,
              *enable);
        (void)UnmaskIntVector(net, 0);
        check((CONST_STRPTR)"INTX_ENABLE, then unmasked", PCIB_INTX_A,
              *enable);
        RemIntVectorServer(net, 0, &g_intr);
        FreeIntVectors(net);

        /* The legacy pair rides the same machinery. It must not mind a mask
         * that somebody left on a function nobody holds. */
        (void)CheckSetINTxMask(net, TRUE);
        g_intx.counter = 0;
        check((CONST_STRPTR)"pci_add_intserver", 1,
              (ULONG)pci_add_intserver(&g_intr, net));
        *test = PCIB_INTX_A;
        check((CONST_STRPTR)"legacy server called via INT2 (count)", 1,
              wait_count(1));
        /* A foreign Interrupt must not tear down someone else's server. */
        {
            static struct Interrupt other;
            other.is_Node.ln_Type = NT_INTERRUPT;
            other.is_Data = (APTR)&g_intx;
            other.is_Code = (VOID (*)())pcieprobe_int_server;
            pci_rem_intserver(&other, net);
        }
        check((CONST_STRPTR)"foreign pci_rem_intserver leaves ours", PCIB_INTX_A,
              *enable);
        *test = PCIB_INTX_A;
        check((CONST_STRPTR)"still dispatched after foreign remove (count)", 2,
              wait_count(2));
        pci_rem_intserver(&g_intr, net);
        check((CONST_STRPTR)"INTX_ENABLE after pci_rem_intserver", 0,
              *enable);
        KPrintF((CONST_STRPTR)"PCIEPROBE intx: observed INTA via INT2 "
                "through both interfaces\n");
    }
    probe_messages(net);
    forgot = forget_vector(net);
    if (ExpansionBase) {
        CloseLibrary((struct Library *)ExpansionBase);
        ExpansionBase = NULL;
    }

    /* ---- 12: close. --------------------------------------------------------------------- */
    if (bcm)
        CloseLibrary(bcm);
    CloseLibrary(PCIEBase);
    PCIEBase = NULL;
    probe_expunge(net, forgot);

    if (g_all_pass) {
        KPrintF((CONST_STRPTR)"PCIEPROBE result: ALL PASS\n");
        return RETURN_OK;
    }
    return fail_result();
}
