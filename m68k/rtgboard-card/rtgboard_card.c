/*
 * rtgboard_card.c -- rtgboard.card: the Picasso96 driver for the `rtgboard`
 * device (docs/rtgboard-protocol.md).
 *
 * A standard Exec AUTOINIT library, disk-loaded from LIBS:Picasso96/
 * rtgboard.card by rtg.library when a Monitor icon carries a BOARDTYPE=
 * rtgboard tooltype. No DiagArea and no boot ROM are involved -- this
 * board's er_InitDiagVec is 0 and ERTF_DIAGVALID is unset (docs/
 * rtgboard-protocol.md SS1, and docs/rtgboard-driver-scope.md SS1).
 *
 * The AUTOINIT/Open-Close-Expunge boilerplate below is translated
 * directly from amirfb.card (~/src/amirfb/src/card/amirfb_card.c, BSD
 * 2-Clause, same owner) -- same struct CardBase, same LibInit/LibOpen/
 * LibClose/LibExpunge/LibReserved/FuncTab/InitTab/ROMTag shape, same
 * SysBase-must-be-defined-not-just-declared reasoning (no startup code
 * exists under -nostdlib), same "CardBase.SegList is APTR, not BPTR" note.
 *
 * Every BoardInfo vector that docs/rtgboard-protocol.md SS2 lists as
 * mandatory, plus amirfb's never-leave-NULL stub set for the rest. The
 * board carries no accelerator (SS2) -- zero render/sprite-render vectors
 * are wired, P96's own *Default CPU renderers draw everything. The modes are
 * the board's catalog, registered here (add_resolutions).
 *
 * Register access sizes (design note A): CONFIRMED against crates/
 * machine-core/src/rtgboard.rs's `read`/`write`, which are byte-granular
 * (one call per address, exactly the "one hot byte per 4-byte-aligned
 * slot" idiom hostblk.rs/input.rs/mirage.rs all share) -- the same
 * convention hostblk-diagrom.s's own register-access comment documents
 * and relies on: a plain `move.l` to a u32 register's base offset works
 * correctly (the bus decomposes it into four consecutive byte accesses in
 * address order, matching the register's four big-endian byte lanes), and
 * a byte-wide register (MODE_INDEX/SET_FORMAT/COMMIT/STATUS/CUR_FORMAT/
 * MODE_FORMAT/OUTPUT) only responds at the LOW byte of its 4-byte slot (offset
 * +3) -- the other three offsets in the slot discard writes and read as
 * 0. rtg_reg_write8/read8 below fold that "+3" in once, here, rather than
 * asking every call site to remember it.
 */

#include <exec/types.h>
#include <exec/resident.h>
#include <exec/libraries.h>
#include <exec/execbase.h>
#include <exec/memory.h>
#include <proto/exec.h>
#include <proto/expansion.h>
#include <libraries/configvars.h>
#include <clib/debug_protos.h>

#include <boardinfo.h>
#include <settings.h>

#include "rtgboard_card.h"

/* SysBase/ExpansionBase: consumed by <proto/exec.h>'s/<proto/expansion.h>'s
 * inline call macros. Those headers only extern-declare the globals
 * (expecting ixemul/libnix startup code to define and set them); since we
 * build with -nostdlib and no such runtime, WE must provide the actual
 * definitions. SysBase is set in LibInit (identical pattern to
 * amirfb_card.c); ExpansionBase is opened/closed entirely within FindCard
 * (nothing else in this driver needs expansion.library). */
struct ExecBase *SysBase;
struct ExpansionBase *ExpansionBase;

/* ---- identity ------------------------------------------------------------ */

const char LibName[] = "rtgboard.card";
static const char LibIdString[] = "$VER: rtgboard.card 0.5 (31.12.2026)\r\n";

#define LIBVERSION  0
#define LIBREVISION 5

/* ---- register accessors (design note A) -----------------------------------
 * volatile accessors over bi->RegisterBase -- see the file-top comment for
 * the access-size confirmation against rtgboard.rs. */

static inline ULONG rtg_reg_read32(struct BoardInfo *bi, ULONG off)
{
    return *(volatile ULONG *)(bi->RegisterBase + off);
}

static inline void rtg_reg_write32(struct BoardInfo *bi, ULONG off, ULONG val)
{
    *(volatile ULONG *)(bi->RegisterBase + off) = val;
}

/* Byte-wide registers live at the LOW byte of their 4-byte slot (file-top
 * comment) -- fold the "+3" in here so no call site has to remember it. */
static inline UBYTE rtg_reg_read8(struct BoardInfo *bi, ULONG off)
{
    return *(volatile UBYTE *)(bi->RegisterBase + off + 3);
}

static inline void rtg_reg_write8(struct BoardInfo *bi, ULONG off, UBYTE val)
{
    *(volatile UBYTE *)(bi->RegisterBase + off + 3) = val;
}

/* Shared by SetGC/SetPanning (the board's SET_STRIDE) and
 * CalculateBytesPerRow (P96's own query), so that they agree. This driver
 * never asks for padding. */
static ULONG rtg_row_bytes(UWORD width, UBYTE format)
{
    return format == RTG_FMT_CLUT_8 ? width
         : format == RTG_FMT_RGB_565 ? (ULONG)width * 2 : (ULONG)width * 4;
}

/* The board has one format of each depth. */
static UBYTE format_of_depth(struct BoardInfo *bi, UBYTE depth)
{
    return depth <= 8 ? RTG_FMT_CLUT_8
         : depth <= 16 ? RTG_FMT_RGB_565
         : bi->RGBFormats & RGBFF_B8G8R8A8 ? RTG_FMT_BGRX_8888 : RTG_FMT_RGBX_8888;
}

/* The board's for one of Picasso96's. */
static UBYTE board_format(RGBFTYPE format)
{
    return format == RGBFB_CLUT ? RTG_FMT_CLUT_8
         : format == RGBFB_R5G6B5 ? RTG_FMT_RGB_565
         : format == RGBFB_B8G8R8A8 ? RTG_FMT_BGRX_8888
         : format == RGBFB_R8G8B8A8 ? RTG_FMT_RGBX_8888 : RTG_FMT_INVALID;
}

/* The format of the last SetGC, or RTG_FMT_INVALID if the board refused it:
 * SetPanning then must not show the new bitmap in the format of the old one.
 * In the BoardInfo, as this driver keeps nothing global. */
#define WANTED_FORMAT(bi) ((bi)->CardData[0])

/* ---- FindCard --------------------------------------------------------- */

static BOOL FindCard(struct BoardInfo *bi __asm("a0"),
                     struct CardBase *base __asm("a6"))
{
    struct ConfigDev *cd = NULL;
    BOOL claimed = FALSE;

    (void)base;

    ExpansionBase = (struct ExpansionBase *)
        OpenLibrary((CONST_STRPTR)"expansion.library", 36);
    if (!ExpansionBase) {
        KPrintF((CONST_STRPTR)"rtgboard: FindCard: expansion.library open "
                "failed\n");
        return FALSE;
    }

    /* FindConfigDev loop, claiming one unclaimed instance by clearing
     * CDB_CONFIGME (p96-driver-development skill's FindCard guidance;
     * PiccoloSD64.card.asm's own real-Zorro loop follows the identical
     * shape) -- a second rtgboard, if this host ever grows more than one,
     * would then be picked up by a second driver instance rather than
     * colliding with this one. AUTOCONFIG places the board; this driver
     * only ever asks the bus for it (this project's "no hardcoded memory
     * addresses" discipline), never compares against a constant address. */
    while ((cd = FindConfigDev(cd, RTG_BOARD_MANUFACTURER,
                               RTG_BOARD_PRODUCT)) != NULL) {
        if (cd->cd_Flags & CDF_CONFIGME) {
            cd->cd_Flags &= ~CDF_CONFIGME;
            claimed = TRUE;
            break;
        }
    }

    if (!claimed) {
        /* Absent (the normal case on a machine run without --rtgboard) or
         * already claimed by another instance -- either way "no board",
         * not an error. */
        KPrintF((CONST_STRPTR)"rtgboard: FindCard: no unclaimed rtgboard "
                "found (manufacturer 0x%lx product %ld) -- normal on a "
                "machine without --rtgboard\n",
                (ULONG)RTG_BOARD_MANUFACTURER, (LONG)RTG_BOARD_PRODUCT);
        CloseLibrary((struct Library *)ExpansionBase);
        ExpansionBase = NULL;
        return FALSE;
    }

    bi->RegisterBase = (UBYTE *)cd->cd_BoardAddr;
    bi->MemoryBase   = (UBYTE *)cd->cd_BoardAddr + RTG_VRAM_BASE_OFFSET;
    bi->MemoryIOBase = bi->MemoryBase;

    /* Only needed to make the FindConfigDev call above; register access
     * from here on is plain memory-mapped I/O against bi->RegisterBase,
     * no library calls involved. */
    CloseLibrary((struct Library *)ExpansionBase);
    ExpansionBase = NULL;

    /* Positive-evidence version check (this project's discipline: never
     * assume a board is what it claims to be -- confirm). */
    {
        ULONG version = rtg_reg_read32(bi, RTG_REG_VERSION);

        if (version != 1) {
            KPrintF((CONST_STRPTR)"rtgboard: FindCard: VERSION register "
                    "reports %ld, not 1 -- refusing to drive an "
                    "unrecognised protocol revision\n", (LONG)version);
            return FALSE;
        }
    }

    /* VRAM_BYTES clamped to what this one 16 MB AUTOCONFIG window can
     * actually reach: VRAM starts at RTG_VRAM_BASE_OFFSET (1 MB in) and
     * the window ends at RTG_WINDOW_BYTES, so at most RTG_WINDOW_BYTES -
     * RTG_VRAM_BASE_OFFSET (0x00F00000, 15 MB) of it is ever addressable
     * through this aperture, however much VRAM the board reports it has
     * attached (docs/rtgboard-protocol.md SS1). */
    {
        ULONG vram_bytes = rtg_reg_read32(bi, RTG_REG_VRAM_BYTES);
        ULONG max_reachable = RTG_WINDOW_BYTES - RTG_VRAM_BASE_OFFSET;
        ULONG mode_count = rtg_reg_read32(bi, RTG_REG_MODE_COUNT);

        if (vram_bytes > max_reachable)
            vram_bytes = max_reachable;
        bi->MemorySize = vram_bytes;

        KPrintF((CONST_STRPTR)"rtgboard: FindCard: board at 0x%lx, VRAM "
                "%ld bytes (aperture allows up to %ld), %ld catalog "
                "mode(s)\n",
                (ULONG)cd->cd_BoardAddr, (LONG)vram_bytes,
                (LONG)max_reachable, (LONG)mode_count);
    }

    return TRUE;
}

/* ---- vectors InitCard installs (no *Default exists for any of these,
 * per docs/rtgboard-protocol.md SS2 -- this board carries no accelerator,
 * so nothing beyond these fourteen-plus-stubs is required) -------------- */

/* One display for the board and the chipset: Picasso96 says whose picture it
 * has, and calls this when a native screen comes to the front. A board from
 * before OUTPUT discards the write. */
static BOOL RtgSetSwitch(struct BoardInfo *bi __asm("a0"),
                         BOOL enable __asm("d0"))
{
    BOOL before = (BOOL)bi->MoniSwitch;

    bi->MoniSwitch = enable ? 1 : 0;
    rtg_reg_write8(bi, RTG_REG_OUTPUT, enable ? 1 : 0);
    if (!before != !enable)
        KPrintF((CONST_STRPTR)"rtgboard: SetSwitch: the display has %s picture\n",
                (ULONG)(enable ? "the board's" : "the chipset's"));
    return before;
}

/* bi->CLUT is P96's; its components have bi->BitsPerCannon (8) bits. */
static void RtgSetColorArray(struct BoardInfo *bi __asm("a0"),
                             UWORD start __asm("d0"),
                             UWORD count __asm("d1"))
{
    ULONG i, end = (ULONG)start + count;

    if (!(bi->RGBFormats & RGBFF_CLUT))
        return;
    for (i = start; i < end && i < 256; i++)
        rtg_reg_write32(bi, RTG_REG_PALETTE + 4 * i,
                        ((ULONG)bi->CLUT[i].Red << 16) |
                        ((ULONG)bi->CLUT[i].Green << 8) | bi->CLUT[i].Blue);
}

static void RtgSetDAC(struct BoardInfo *bi __asm("a0"),
                      UWORD unused __asm("d0"),
                      RGBFTYPE format __asm("d7"))
{
    (void)bi; (void)unused; (void)format;
}

/* Programs the board's timing (CRTC-equivalent: SET_WIDTH/HEIGHT/FORMAT/
 * STRIDE) via COMMIT -- must NOT set the framebuffer base (P96 will call
 * SetPanning for that; p96-driver-development skill's own division-of-
 * labour note). */
static void RtgSetGC(struct BoardInfo *bi __asm("a0"),
                     struct ModeInfo *mi __asm("a1"),
                     BOOL border __asm("d0"))
{
    ULONG stride;
    UBYTE status, format;

    bi->Border = border;

    if (!mi || mi->Width == 0 || mi->Height == 0)
        return;

    bi->ModeInfo = mi;
    format = format_of_depth(bi, mi->Depth);
    stride = rtg_row_bytes(mi->Width, format);

    rtg_reg_write32(bi, RTG_REG_SET_WIDTH, mi->Width);
    rtg_reg_write32(bi, RTG_REG_SET_HEIGHT, mi->Height);
    rtg_reg_write8(bi, RTG_REG_SET_FORMAT, format);
    rtg_reg_write32(bi, RTG_REG_SET_STRIDE, stride);
    /* Not the offset of the screen before: a 16-bit picture can lack the room
     * where an 8-bit one had it. SetPanning follows with the real one. */
    rtg_reg_write32(bi, RTG_REG_SET_FB_OFFSET, 0);

    rtg_reg_write8(bi, RTG_REG_COMMIT, 1);
    status = rtg_reg_read8(bi, RTG_REG_STATUS);
    WANTED_FORMAT(bi) = status & RTG_STATUS_APPLIED ? format : RTG_FMT_INVALID;

    if (status & RTG_STATUS_APPLIED)
        KPrintF((CONST_STRPTR)"rtgboard: SetGC %ldx%ld committed: "
                "APPLIED, depth %ld\n", (LONG)mi->Width, (LONG)mi->Height, (LONG)mi->Depth);
    else
        KPrintF((CONST_STRPTR)"rtgboard: SetGC %ldx%ld committed: "
                "REJECTED, depth %ld\n", (LONG)mi->Width, (LONG)mi->Height, (LONG)mi->Depth);

    rtg_reg_write8(bi, RTG_REG_STATUS, 0xFF);
}

/* Programs the board's display start address -- copies amirfb_card.c's
 * exact signature/parameter order (design note E): register tags make the
 * *calling* convention order-independent, but plain-C function-pointer
 * assignment (bi->SetPanning = RtgSetPanning) is positional, so this MUST
 * match include/p96sdk/boardinfo.h's declared order (d0,d3,d1,d2,d7) or
 * the assignment silently mistypes the pointer. d3 (max_x) was settled
 * live by amirfb (issue #65): two internal references disagreed on
 * whether d3 even exists and what it means; live tracing showed it's the
 * bitmap's rightmost valid column (width-1), unrelated to height, and
 * unused here for the same reason amirfb leaves it unused.
 *
 * The size is the board's current one, and the format is what SetGC left in
 * WANTED_FORMAT. Without one there is no commit, and neither with another
 * than the bitmap's: Picasso96 can call this for a new screen already before
 * its SetGC, and then does so again after it. */
static void RtgSetPanning(struct BoardInfo *bi __asm("a0"),
                          UBYTE *memory __asm("a1"),
                          UWORD width __asm("d0"),
                          UWORD max_x __asm("d3"),
                          WORD xoffset __asm("d1"),
                          WORD yoffset __asm("d2"),
                          RGBFTYPE format __asm("d7"))
{
    ULONG wanted = WANTED_FORMAT(bi);
    ULONG offset, stride;
    UBYTE status;

    (void)max_x;

    /* Documented driver obligation: copy d1/d2 into bi->XOffset/YOffset,
     * or sprite positioning breaks (p96-driver-development skill,
     * functions-core.md). */
    bi->XOffset = xoffset;
    bi->YOffset = yoffset;

    if (wanted == RTG_FMT_INVALID) {
        KPrintF((CONST_STRPTR)"rtgboard: SetPanning: no mode, or the board "
                "refused it -- not committing\n");
        return;
    }

    if (wanted != board_format(format))
        return;

    if (!memory) {
        KPrintF((CONST_STRPTR)"rtgboard: SetPanning: NULL memory -- not "
                "committing\n");
        return;
    }

    /* P96's allocator can legitimately fall back to system RAM when this
     * board's arena is full (amirfb saw this live) -- only trust an
     * address actually inside bi->MemoryBase..+MemorySize. Guard the
     * pointer comparison before subtracting, so a memory pointer before
     * MemoryBase can't underflow into a bogus small offset. */
    if (memory < bi->MemoryBase) {
        KPrintF((CONST_STRPTR)"rtgboard: SetPanning: bitmap at 0x%lx is "
                "before this board's VRAM (0x%lx) -- not committing\n",
                (ULONG)memory, (ULONG)bi->MemoryBase);
        return;
    }
    offset = (ULONG)(memory - bi->MemoryBase);
    if (offset >= bi->MemorySize) {
        KPrintF((CONST_STRPTR)"rtgboard: SetPanning: bitmap offset 0x%lx "
                "is outside this board's %ld-byte VRAM -- not "
                "committing\n", offset, (LONG)bi->MemorySize);
        return;
    }

    /* The board has nothing to show above or left of a bitmap. */
    if (xoffset < 0)
        xoffset = 0;
    if (yoffset < 0)
        yoffset = 0;

    /* The bitmap can be larger than the mode: `width` is the bitmap's, and
     * so is the stride. COMMIT checks that the picture is within VRAM. */
    stride = rtg_row_bytes(width, (UBYTE)wanted);
    offset += (ULONG)yoffset * stride + rtg_row_bytes((UWORD)xoffset, (UBYTE)wanted);

    rtg_reg_write32(bi, RTG_REG_SET_WIDTH, rtg_reg_read32(bi, RTG_REG_CUR_WIDTH));
    rtg_reg_write32(bi, RTG_REG_SET_HEIGHT, rtg_reg_read32(bi, RTG_REG_CUR_HEIGHT));
    rtg_reg_write8(bi, RTG_REG_SET_FORMAT, (UBYTE)wanted);
    rtg_reg_write32(bi, RTG_REG_SET_STRIDE, stride);
    rtg_reg_write32(bi, RTG_REG_SET_FB_OFFSET, offset);

    rtg_reg_write8(bi, RTG_REG_COMMIT, 1);
    status = rtg_reg_read8(bi, RTG_REG_STATUS);

    if (status & RTG_STATUS_APPLIED)
        KPrintF((CONST_STRPTR)"rtgboard: SetPanning: offset 0x%lx "
                "committed: APPLIED\n", offset);
    else
        KPrintF((CONST_STRPTR)"rtgboard: SetPanning: offset 0x%lx "
                "committed: REJECTED\n", offset);

    rtg_reg_write8(bi, RTG_REG_STATUS, 0xFF);
}

/* Correctness-critical (docs/rtgboard-protocol.md SS5: "stride is not
 * width", CalculateBytesPerRow is a driver's own formula, never assumed
 * width*bpp by the board) -- real logic, not a stub.
 *
 * A bitmap larger than its mode is welcome, as SetPanning can show any part
 * of it. P96 needs that for FakeNativeModes: it asks for 640x481 for a low
 * resolution screen on the 640x480 mode, and an interlaced PAL screen has
 * 512 lines. Refused, the screen opens outside the card and is not seen. */
static UWORD RtgCalculateBytesPerRow(struct BoardInfo *bi __asm("a0"),
                                     UWORD width __asm("d0"),
                                     UWORD height_331 __asm("d1"),
                                     struct ModeInfo *mi __asm("a1"),
                                     RGBFTYPE format __asm("d7"))
{
    ULONG bytes;

    (void)bi; (void)height_331; (void)mi;

    bytes = rtg_row_bytes(width, board_format(format));
    return bytes <= 0xFFFF ? (UWORD)bytes : 0;
}

/* No alignment requirement (BIF_NEEDSALIGNMENT is not set) -- identity. */
static APTR RtgCalculateMemory(struct BoardInfo *bi __asm("a0"),
                               APTR memory __asm("a1"),
                               struct RenderInfo *ri __asm("d0"),
                               RGBFTYPE format __asm("d7"))
{
    (void)bi; (void)ri; (void)format;
    return memory;
}

/* The formats can be mixed in memory as they come. */
static ULONG RtgGetCompatibleFormats(struct BoardInfo *bi __asm("a0"),
                                     RGBFTYPE format __asm("d7"))
{
    (void)format;
    return bi->RGBFormats;
}

/* No physical display to blank/unblank. */
static BOOL RtgSetDisplay(struct BoardInfo *bi __asm("a0"),
                         BOOL enable __asm("d0"))
{
    (void)bi; (void)enable;
    return TRUE;
}

static LONG RtgResolvePixelClock(struct BoardInfo *bi __asm("a0"),
                                 struct ModeInfo *mi __asm("a1"),
                                 ULONG clock __asm("d0"),
                                 RGBFTYPE format __asm("d7"))
{
    (void)bi; (void)clock; (void)format;
    if (mi) {
        mi->pll1.Clock       = 0;
        mi->pll2.ClockDivide = 0;
        mi->PixelClock       = RTG_PIXELCLOCK(mi->Width, mi->Height);
    }
    return 0;
}

static ULONG RtgGetPixelClock(struct BoardInfo *bi __asm("a0"),
                              struct ModeInfo *mi __asm("a1"),
                              ULONG index __asm("d0"),
                              RGBFTYPE format __asm("d7"))
{
    (void)bi; (void)format;
    if (index != 0)
        return 0;
    if (mi)
        return RTG_PIXELCLOCK(mi->Width, mi->Height);
    /* No ModeInfo to derive a real value from -- the nominal blessed-mode
     * clock (640x480@60). */
    return RTG_PIXELCLOCK(640, 480);
}

/* No real PLL to load -- ResolvePixelClock already recorded the (fixed)
 * nominal clock in the ModeInfo.
 *
 * WARNING -- register-preservation contract (p96-driver-development
 * skill, rule 4; iComp P96 driver-development docs): SetMemoryMode/
 * SetWriteMask/SetClearMask/SetReadPlane below are called inline in hot
 * render paths and MUST preserve every CPU register, not just the usual
 * scratch set (d0/d1/a0/a1) an ordinary vector call gets away with
 * clobbering. These five (SetClock included, same contract) are safe
 * today only because they are empty C functions that -O2 compiles down
 * to a bare `rts` touching no registers at all -- confirmed for this
 * exact toolchain/flags via `m68k-amigaos-objdump -d` (see this
 * increment's build report). That is incidental to the source being
 * trivial, not something the compiler is asked to guarantee: if any of
 * these ever needs a real body, plain C compilation is NOT enough to keep
 * the contract -- wrap it in hand-written asm (movem.l save/restore of
 * everything the C body touches) or re-verify the generated code has
 * zero register clobber before trusting it inline. */
static void RtgSetClock(struct BoardInfo *bi __asm("a0"))
{
    (void)bi;
}

/* Single memory access mode: chunky VRAM, no bank switching. */
static void RtgSetMemoryMode(struct BoardInfo *bi __asm("a0"),
                             RGBFTYPE format __asm("d7"))
{
    (void)bi; (void)format;
}

/* Planar write/clear/read-plane controls are meaningless: this board
 * never advertises RGBFB_NONE (planar). */
static void RtgSetWriteMask(struct BoardInfo *bi __asm("a0"),
                            UBYTE mask __asm("d0"))
{
    (void)bi; (void)mask;
}

static void RtgSetClearMask(struct BoardInfo *bi __asm("a0"),
                            UBYTE mask __asm("d0"))
{
    (void)bi; (void)mask;
}

static void RtgSetReadPlane(struct BoardInfo *bi __asm("a0"),
                            UBYTE plane __asm("d0"))
{
    (void)bi; (void)plane;
}

/* No vsync exists on this board (docs/rtgboard-protocol.md SS8: COMMIT is
 * synchronous, there is no interrupt of any kind) -- return immediately.
 * No dos.library is opened by this driver at all; pacing refinement (a
 * real frame-rate throttle, the way amirfb's own WaitVerticalSync blocks
 * on its RFB server's frame cadence) is deferred until something actually
 * needs it. */
static void RtgWaitVerticalSync(struct BoardInfo *bi __asm("a0"),
                                BOOL wait __asm("d0"))
{
    (void)bi; (void)wait;
}

/* MUST be a self-progressing toggle, not one that only advances on
 * another task's progress -- amirfb's own issue #11 live debugging
 * (2026-08-11) found the P96 core busy-polls this vector in a tight loop
 * on the CALLER's task, and a value that only flips when some OTHER,
 * possibly lower-priority task makes progress is a genuine priority-
 * inversion livelock (amirfb's own case: its RFB server task, lower
 * priority, never got scheduled while a higher-priority caller spun on a
 * bit only that server could flip -- a machine-wide wedge, intermittent
 * by parity). This board has no equivalent async producer at all, so the
 * toggle here is trivially safe -- but the shape (self-progressing on
 * every CALL) is copied deliberately, not by accident, since it's the
 * only shape that can never repeat that failure. */
static BOOL RtgGetVSyncState(struct BoardInfo *bi __asm("a0"),
                             BOOL unused __asm("d0"))
{
    static BOOL toggle;
    (void)bi; (void)unused;
    toggle = (BOOL)!toggle;
    return toggle;
}

/* This board has no interrupt of any kind (docs/rtgboard-protocol.md
 * SS8). */
static BOOL RtgSetInterrupt(struct BoardInfo *bi __asm("a0"),
                           BOOL enable __asm("d0"))
{
    (void)bi; (void)enable;
    return FALSE;
}

/* No accelerator, so nothing is ever busy. */
static void RtgWaitBlitter(struct BoardInfo *bi __asm("a0"))
{
    (void)bi;
}

static ULONG RtgGetVBeamPos(struct BoardInfo *bi __asm("a0"))
{
    (void)bi;
    return 0;
}

/* No real monitor power states to enter. */
static void RtgSetDPMSLevel(struct BoardInfo *bi __asm("a0"),
                           ULONG level __asm("d0"))
{
    (void)bi; (void)level;
}

/* No hardware mouse sprite -- SoftSpriteFlags covers this board's one
 * format, so the core routes the pointer through the soft-sprite path
 * instead. Real, harmless stubs rather than NULL in case any of these
 * are ever called anyway (p96-driver-development skill: never leave a
 * driver-owned vector unset). */
static BOOL RtgSetSprite(struct BoardInfo *bi __asm("a0"),
                        BOOL enable __asm("d0"),
                        RGBFTYPE format __asm("d7"))
{
    (void)bi; (void)enable; (void)format;
    return FALSE;
}

static void RtgSetSpritePosition(struct BoardInfo *bi __asm("a0"),
                                WORD x __asm("d0"),
                                WORD y __asm("d1"),
                                RGBFTYPE format __asm("d7"))
{
    (void)bi; (void)x; (void)y; (void)format;
}

static void RtgSetSpriteImage(struct BoardInfo *bi __asm("a0"),
                              RGBFTYPE format __asm("d7"))
{
    (void)bi; (void)format;
}

static void RtgSetSpriteColor(struct BoardInfo *bi __asm("a0"),
                              UBYTE index __asm("d0"),
                              UBYTE red __asm("d1"),
                              UBYTE green __asm("d2"),
                              UBYTE blue __asm("d3"),
                              RGBFTYPE format __asm("d7"))
{
    (void)bi; (void)index; (void)red; (void)green; (void)blue; (void)format;
}

/* Screen dragging (split-scroll) is not in scope; no split position to
 * program. */
static void RtgSetSplitPosition(struct BoardInfo *bi __asm("a0"),
                               SHORT ypos __asm("d0"))
{
    (void)bi; (void)ypos;
}

/* Only meaningful for boards that switch VRAM access mode per format;
 * this board has one access mode and one allocation pool. */
static void RtgReInitMemory(struct BoardInfo *bi __asm("a0"),
                           RGBFTYPE format __asm("d7"))
{
    (void)bi; (void)format;
}

/* Fixed-address allocation is only needed for screen dragging (out of
 * scope) -- report failure honestly rather than pretending to honour a
 * target address this driver can't allocate at. */
static APTR RtgAllocCardMemAbs(struct BoardInfo *bi __asm("a0"),
                              ULONG size __asm("d0"),
                              char *target __asm("a1"))
{
    (void)bi; (void)size; (void)target;
    return NULL;
}

/* ---- InitCard ----------------------------------------------------------- */

/* The next size of the board's catalog that no entry before `*index` has,
 * and in `*formats` a bit for each format it comes in. */
static BOOL next_size(struct BoardInfo *bi, ULONG *index, ULONG *w, ULONG *h, ULONG *formats)
{
    ULONG count = rtg_reg_read32(bi, RTG_REG_MODE_COUNT);

    if (count > 256)
        count = 256; /* MODE_INDEX is a byte */
    for (; *index < count; ++*index) {
        ULONG i;
        BOOL seen = FALSE;

        rtg_reg_write8(bi, RTG_REG_MODE_INDEX, (UBYTE)*index);
        *w = rtg_reg_read32(bi, RTG_REG_MODE_WIDTH);
        *h = rtg_reg_read32(bi, RTG_REG_MODE_HEIGHT);
        *formats = 0;
        for (i = 0; i < count; i++) {
            UBYTE format;

            rtg_reg_write8(bi, RTG_REG_MODE_INDEX, (UBYTE)i);
            if (rtg_reg_read32(bi, RTG_REG_MODE_WIDTH) != *w ||
                rtg_reg_read32(bi, RTG_REG_MODE_HEIGHT) != *h)
                continue;
            seen |= i < *index;
            format = rtg_reg_read8(bi, RTG_REG_MODE_FORMAT);
            if (format < 32)
                *formats |= 1UL << format;
        }
        if (!seen && *w && *h && *w <= RTG_MAX_BITMAP && *h <= RTG_MAX_BITMAP) {
            ++*index;
            return TRUE;
        }
    }
    return FALSE;
}

static BOOL id_is_free(struct BoardInfo *bi, ULONG id)
{
    struct Node *node = (struct Node *)bi->ResolutionsList.mlh_Head;

    for (; node->ln_Succ; node = node->ln_Succ)
        if (((struct LibResolution *)node)->DisplayID == id)
            return FALSE;
    return TRUE;
}

/* A mode's number is saved by Workbench's ScreenMode, so it goes by the size
 * alone: with another display, or more sizes, it is the same. The low half
 * is Picasso96's; 640x480 has the number of this driver's versions before. */
static ULONG display_id(struct BoardInfo *bi, ULONG w, ULONG h)
{
    ULONG n = w == 640 && h == 480 ? 0 : 1 + (w * 5 + h * 3) % 0xFFF, i;

    for (i = 0; i < 0x1000; i++) {
        ULONG id = 0x60001000UL | ((n + i) % 0x1000) << 16;

        if (id_is_free(bi, id))
            return id;
    }
    return 0;
}

static struct ModeInfo *make_mode(ULONG w, ULONG h, UBYTE depth)
{
    struct ModeInfo *mi = AllocVec(sizeof *mi, MEMF_PUBLIC | MEMF_CLEAR);

    if (!mi)
        return NULL;
    /* Nominal timing, as amirfb's: there is no monitor to be driven. */
    mi->Active = TRUE;
    mi->Width = (UWORD)w;
    mi->Height = (UWORD)h;
    mi->Depth = depth;
    mi->Flags = GMF_HPOLARITY | GMF_VPOLARITY;
    mi->HorTotal = (UWORD)(w + 8);
    mi->HorSyncStart = mi->HorSyncSize = 2;
    mi->VerTotal = (UWORD)(h + 8);
    mi->VerSyncStart = mi->VerSyncSize = 2;
    mi->pll2.ClockDivide = 1;
    mi->PixelClock = RTG_PIXELCLOCK(w, h);
    return mi;
}

/* "rtgboard:1280x800", at most 17 of the 22 characters. */
static void name_size(char *to, ULONG w, ULONG h)
{
    const char *from = "rtgboard:";
    ULONG n;

    while (*from)
        *to++ = *from++;
    for (n = 0; n < 2; n++) {
        ULONG v = n ? h : w, unit = 1000;

        for (; unit > 1 && v < unit; unit /= 10)
            ;
        for (; unit; unit /= 10)
            *to++ = (char)('0' + v / unit % 10);
        *to++ = n ? 0 : 'x';
    }
}

/* Every size in the board's catalog as a resolution of Picasso96's, which
 * looks into this list after InitCard: so the user needs no settings file, and has the modes of the display that is there. Returns the
 * formats, as RGBFF_. */
static ULONG add_resolutions(struct BoardInfo *bi)
{
    ULONG index = 0, w, h, formats, all = 0;
    /* Only one of these two can be offered, as both have 32 bits. */
    ULONG skip = 0;

    while (next_size(bi, &index, &w, &h, &formats))
        if (formats & 1UL << RTG_FMT_BGRX_8888)
            skip = 1UL << RTG_FMT_RGBX_8888;

    for (index = 0; next_size(bi, &index, &w, &h, &formats);) {
        struct LibResolution *res = AllocVec(sizeof *res, MEMF_PUBLIC | MEMF_CLEAR);
        ULONG i, id = display_id(bi, w, h);

        if (!res || !id) {
            FreeVec(res);
            break;
        }
        formats &= ~skip;
        if (formats & 1UL << RTG_FMT_CLUT_8)
            res->Modes[CHUNKY] = make_mode(w, h, 8);
        if (formats & 1UL << RTG_FMT_RGB_565)
            res->Modes[HICOLOR] = make_mode(w, h, 16);
        if (formats & (1UL << RTG_FMT_BGRX_8888 | 1UL << RTG_FMT_RGBX_8888))
            res->Modes[TRUEALPHA] = make_mode(w, h, 32);
        for (i = 0; i < MAXMODES && !res->Modes[i]; i++)
            ;
        if (i == MAXMODES) {
            FreeVec(res);
            continue;
        }
        CopyMem((APTR)"P96-0:", res->P96ID, sizeof res->P96ID);
        res->P96ID[4] += (char)bi->BoardNum;
        name_size(res->Name, w, h);
        res->Node.ln_Name = res->P96ID;
        res->DisplayID = id;
        res->Width = (UWORD)w;
        res->Height = (UWORD)h;
        res->Flags = P96F_PUBLIC;
        res->BoardInfo = bi;
        AddTail((struct List *)&bi->ResolutionsList, &res->Node);
        KPrintF((CONST_STRPTR)"rtgboard: InitCard: %ldx%ld, id 0x%lx, formats 0x%lx\n",
                w, h, id, formats);

        /* MaxHorValue/MaxVerValue are with the blanking, and have to be
         * more than the picture: nominal, as above. */
        for (; i < MAXMODES; i++) {
            if (!res->Modes[i])
                continue;
            if (bi->MaxHorResolution[i] < w) {
                bi->MaxHorResolution[i] = (UWORD)w;
                bi->MaxHorValue[i] = (UWORD)(w + 40);
            }
            if (bi->MaxVerResolution[i] < h) {
                bi->MaxVerResolution[i] = (UWORD)h;
                bi->MaxVerValue[i] = (UWORD)(h + 28);
            }
            bi->PixelClockCount[i] = 1;
        }
        all |= formats;
    }
    return (all & 1UL << RTG_FMT_CLUT_8 ? RGBFF_CLUT : 0) |
           (all & 1UL << RTG_FMT_RGB_565 ? RGBFF_R5G6B5 : 0) |
           (all & 1UL << RTG_FMT_RGBX_8888 ? RGBFF_R8G8B8A8 : 0) |
           (all & 1UL << RTG_FMT_BGRX_8888 ? RGBFF_B8G8R8A8 : 0);
}

static BOOL InitCard(struct BoardInfo *bi __asm("a0"),
                     STRPTR *toolTypes __asm("a1"),
                     struct CardBase *base __asm("a6"))
{
    int i;
    UWORD rtg_version = 0;

    (void)toolTypes;
    (void)base;

    KPrintF((CONST_STRPTR)"rtgboard: InitCard entry\n");

    /* With Picasso96, rtg.library is our caller, so it's guaranteed to be on the
     * Exec library list right now -- FindName under Forbid rather than
     * OpenLibrary (nothing to hold open: only lib_Version is wanted, for the log, and
     * the core can't be expunged out from under a driver it's mid-way
     * through initialising). */
    Forbid();
    {
        struct Library *rtg =
            (struct Library *)FindName(&SysBase->LibList,
                                       (STRPTR)"rtg.library");
        if (rtg)
            rtg_version = rtg->lib_Version;
    }
    Permit();
    KPrintF((CONST_STRPTR)"rtgboard: InitCard: rtg.library version %ld\n",
            (LONG)rtg_version);
    WANTED_FORMAT(bi) = RTG_FMT_INVALID;

    bi->BoardName = (char *)LibName;

    /* No type of its own, as a type is for the settings file that belongs to
     * it: this board has none (add_resolutions). */
    bi->BoardType = BT_Prototype7;

    bi->PaletteChipType        = PCT_Unknown;
    bi->GraphicsControllerType = GCT_Unknown;

    bi->BitsPerCannon = 8;
    /* The low half is what the hardware has: no sprite, blitter or interrupt.
     * The upper has the user's wishes from the icon. Without BIF_INTERNALMODESONLY,
     * although all modes are the driver's: with it Picasso96 ignores
     * FakeNativeModes (docs/native-screens.md). */
    bi->Flags         = (bi->Flags & 0xFFFF0000UL) | BIF_INDISPLAYCHAIN |
                        BIF_GRANTDIRECTACCESS | BIF_NOBLITTER;
    /* PrismRTG opens this driver without a rtg.library. It takes the modes from
     * the driver only with this flag, and has none for the board otherwise. */
    if (!rtg_version)
        bi->Flags |= BIF_INTERNALMODESONLY;
    /* The chipset's picture until Picasso96 opens a screen here. */
    bi->MoniSwitch    = 0;
    rtg_reg_write8(bi, RTG_REG_OUTPUT, 0);
    bi->ChipFlags     = 0;
    bi->CardFlags     = 0;

    for (i = 0; i < MAXMODES; i++) {
        bi->MaxHorValue[i]      = 0;
        bi->MaxVerValue[i]      = 0;
        bi->MaxHorResolution[i] = 0;
        bi->MaxVerResolution[i] = 0;
        bi->PixelClockCount[i]  = 0;
    }

    if (bi->ResolutionsList.mlh_Head != (APTR)&bi->ResolutionsList.mlh_Tail) {
        KPrintF((CONST_STRPTR)"rtgboard: InitCard: Picasso96 has modes for the board already\n");
        return FALSE;
    }
    bi->RGBFormats      = add_resolutions(bi);
    bi->SoftSpriteFlags = bi->RGBFormats;
    if (!bi->RGBFormats) {
        KPrintF((CONST_STRPTR)"rtgboard: InitCard: the board has no mode of use\n");
        return FALSE;
    }

    /* The largest bitmap: SetPanning shows a part of one larger than the
     * mode. Left unset it is 4096x4096, and a "create all the modes" tool
     * then makes a huge settings file (amirfb issue #45/#48). */
    bi->MaxBMWidth  = RTG_MAX_BITMAP;
    bi->MaxBMHeight = RTG_MAX_BITMAP;

    bi->MaxMemorySize = bi->MemorySize;
    bi->MaxChunkSize  = bi->MemorySize;
    bi->MemoryClock   = 0;   /* not applicable -- no real PLL */

    bi->SetSwitch             = RtgSetSwitch;
    bi->SetColorArray         = RtgSetColorArray;
    bi->SetDAC                = RtgSetDAC;
    bi->SetGC                 = RtgSetGC;
    bi->SetPanning            = RtgSetPanning;
    bi->CalculateBytesPerRow  = RtgCalculateBytesPerRow;
    bi->CalculateMemory       = RtgCalculateMemory;
    bi->GetCompatibleFormats  = RtgGetCompatibleFormats;
    bi->SetDisplay            = RtgSetDisplay;
    bi->ResolvePixelClock     = RtgResolvePixelClock;
    bi->GetPixelClock         = RtgGetPixelClock;
    bi->SetClock              = RtgSetClock;
    bi->SetMemoryMode         = RtgSetMemoryMode;
    bi->SetWriteMask          = RtgSetWriteMask;
    bi->SetClearMask          = RtgSetClearMask;
    bi->SetReadPlane          = RtgSetReadPlane;
    bi->WaitVerticalSync      = RtgWaitVerticalSync;
    bi->SetInterrupt          = RtgSetInterrupt;
    bi->WaitBlitter           = RtgWaitBlitter;
    bi->GetVSyncState         = RtgGetVSyncState;
    bi->GetVBeamPos           = RtgGetVBeamPos;
    bi->SetDPMSLevel          = RtgSetDPMSLevel;
    bi->SetSprite             = RtgSetSprite;
    bi->SetSpritePosition     = RtgSetSpritePosition;
    bi->SetSpriteImage        = RtgSetSpriteImage;
    bi->SetSpriteColor        = RtgSetSpriteColor;
    bi->SetSplitPosition      = RtgSetSplitPosition;
    bi->ReInitMemory          = RtgReInitMemory;
    bi->AllocCardMemAbs       = RtgAllocCardMemAbs;

    KPrintF((CONST_STRPTR)"rtgboard: InitCard complete\n");
    return TRUE;
}

/* ---- standard AUTOINIT library boilerplate --------------------------------
 * Translated from amirfb_card.c (BSD 2-Clause, same owner).
 */

static struct CardBase *
LibInit(struct CardBase *base    __asm("d0"),
        BPTR             seglist __asm("a0"),
        struct ExecBase *sysbase __asm("a6"))
{
    SysBase        = sysbase;
    base->ExecBase = sysbase;
    base->SegList  = (APTR)seglist;  /* CardBase.SegList is APTR, not BPTR */
    return base;
}

static struct CardBase *
LibOpen(struct CardBase *base __asm("a6"))
{
    base->LibBase.lib_OpenCnt++;
    base->LibBase.lib_Flags &= ~LIBF_DELEXP;
    return base;
}

static BPTR
LibExpungeInternal(struct CardBase *base)
{
    BPTR seglist;

    if (base->LibBase.lib_OpenCnt) {
        base->LibBase.lib_Flags |= LIBF_DELEXP;
        return (BPTR)0;
    }

    seglist = (BPTR)base->SegList;
    Remove((struct Node *)base);
    FreeMem((char *)base - base->LibBase.lib_NegSize,
            (ULONG)(base->LibBase.lib_NegSize + base->LibBase.lib_PosSize));
    return seglist;
}

static BPTR
LibClose(struct CardBase *base __asm("a6"))
{
    if (--base->LibBase.lib_OpenCnt == 0 &&
        (base->LibBase.lib_Flags & LIBF_DELEXP))
        return LibExpungeInternal(base);
    return (BPTR)0;
}

static BPTR
LibExpunge(struct CardBase *base __asm("a6"))
{
    return LibExpungeInternal(base);
}

static ULONG
LibReserved(void)
{
    return 0;
}

static const APTR FuncTab[] = {
    (APTR)LibOpen,
    (APTR)LibClose,
    (APTR)LibExpunge,
    (APTR)LibReserved,
    (APTR)FindCard,     /* -30 */
    (APTR)InitCard,     /* -36 */
    (APTR)-1
};

static const ULONG InitTab[4] = {
    sizeof(struct CardBase),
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
