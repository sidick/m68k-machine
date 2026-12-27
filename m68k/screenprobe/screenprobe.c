/* Opens old-style screens beside an RTG Workbench and says what came of them, on serial:
 * docs/native-screens.md. scripts/test-rtgboard-native-screens.sh builds and runs it. The last screen
 * changes its colours after drawing, and then scrolls to its last lines. */
#include <exec/types.h>
#include <exec/libraries.h>
#include <intuition/intuition.h>
#include <intuition/screens.h>
#include <graphics/displayinfo.h>
#include <graphics/modeid.h>
#include <graphics/gfxbase.h>
#include <proto/exec.h>
#include <proto/dos.h>
#include <proto/intuition.h>
#include <proto/graphics.h>
#include <clib/debug_protos.h>

#define P96BD_MonitorSwitch (TAG_USER + 0x50000 + 96 + 7)
#define P96BD_BoardName (TAG_USER + 0x50000 + 96 + 1)
#define P96BD_RGBFormats (TAG_USER + 0x50000 + 96 + 8)
#define P96BMA_ISP96 8

static struct Library *P96Base;
static BOOL last;

static LONG board_data(ULONG board, struct TagItem *tags)
{
    register LONG d0 __asm("d0") = (LONG)board;
    register struct TagItem *a0 __asm("a0") = tags;
    register struct Library *a6 __asm("a6") = P96Base;
    __asm volatile("jsr a6@(-186:W)" : "+r"(d0), "+r"(a0) : "r"(a6) : "d1", "a1", "cc", "memory");
    return d0;
}
static ULONG bm_attr(struct BitMap *bm, ULONG attr)
{
    register ULONG d0 __asm("d0") = attr;
    register struct BitMap *a0 __asm("a0") = bm;
    register struct Library *a6 __asm("a6") = P96Base;
    __asm volatile("jsr a6@(-42:W)" : "+r"(d0), "+r"(a0) : "r"(a6) : "d1", "a1", "cc", "memory");
    return d0;
}
static ULONG monitor_switch(void)
{
    ULONG v = 0xDEAD;
    struct TagItem t[2] = {{P96BD_MonitorSwitch, 0}, {TAG_DONE, 0}};
    t[0].ti_Data = (ULONG)&v;
    if (!P96Base || board_data(0, t) < 1)
        return 0xBAD;
    return v;
}
static void name_of(ULONG id, char *out)
{
    struct NameInfo n;
    out[0] = '-'; out[1] = 0;
    if (GetDisplayInfoData(NULL, (UBYTE *)&n, sizeof n, DTAG_NAME, id) > 0)
        CopyMem(n.Name, out, DISPLAYNAMELEN);
}
static void list_modes(void)
{
    ULONG id = INVALID_ID;
    while ((id = NextDisplayInfo(id)) != (ULONG)INVALID_ID) {
        struct DimensionInfo d;
        struct DisplayInfo i;
        char name[DISPLAYNAMELEN + 1];
        if (GetDisplayInfoData(NULL, (UBYTE *)&d, sizeof d, DTAG_DIMS, id) <= 0 ||
            GetDisplayInfoData(NULL, (UBYTE *)&i, sizeof i, DTAG_DISP, id) <= 0)
            continue;
        name_of(id, name);
        KPrintF((CONST_STRPTR)"SCREENPROBE mode $%08lx %ldx%ld depth %ld flags $%08lx avail $%04lx %s\n", id,
                (LONG)(d.Nominal.MaxX - d.Nominal.MinX + 1), (LONG)(d.Nominal.MaxY - d.Nominal.MinY + 1),
                (ULONG)d.MaxDepth, i.PropertyFlags, (ULONG)i.NotAvailable, name);
    }
}
static void about(const char *what, struct Screen *s)
{
    ULONG id = GetVPModeID(&s->ViewPort);
    char name[DISPLAYNAMELEN + 1];
    name_of(id, name);
    KPrintF((CONST_STRPTR)"SCREENPROBE %s: id $%08lx (%s) %ldx%ld depth %ld, on the card %ld, switch %ld\n", what, id,
            name, (LONG)s->Width, (LONG)s->Height, GetBitMapAttr(s->RastPort.BitMap, BMA_DEPTH),
            P96Base ? bm_attr(s->RastPort.BitMap, P96BMA_ISP96) : 0, monitor_switch());
}
static void try_screen(ULONG n, const char *what, ULONG id, BOOL with_id, ULONG depth, ULONG w, ULONG h)
{
    static const UWORD pens[] = {(UWORD)~0};
    ULONG err = 0, x;
    struct Screen *s = OpenScreenTags(NULL, SA_Width, w, SA_Height, h, SA_Depth, depth, SA_Title, (ULONG)what,
                                      SA_Pens, (ULONG)pens, SA_ErrorCode, (ULONG)&err,
                                      with_id ? SA_DisplayID : TAG_IGNORE, id, TAG_DONE);
    if (!s) {
        KPrintF((CONST_STRPTR)"SCREENPROBE %s: not opened, error %ld\nSCREENPROBE shown %ld\n", what, err, n);
        return;
    }
    for (x = 0; x < (1UL << depth); x++) {
        SetRGB4(&s->ViewPort, x, (x * 5) & 15, (x * 3) & 15, 15 - (x & 15));
        SetAPen(&s->RastPort, x);
        RectFill(&s->RastPort, x * (w >> depth), 20, (x + 1) * (w >> depth) - 1, h - 20);
    }
    WaitTOF();
    Delay(25);
    if (last)
        for (x = 0; x < (1UL << depth); x++)
            SetRGB4(&s->ViewPort, x, 15, 0, 0);
    Delay(5);
    about(what, s);
    KPrintF((CONST_STRPTR)"SCREENPROBE shown %ld\n", n);
    Delay(150);
    if (last) {
        SetRGB4(&s->ViewPort, 1, 0, 15, 0);
        SetAPen(&s->RastPort, 1);
        RectFill(&s->RastPort, 0, h - 32, w - 1, h - 1);
        s->ViewPort.RasInfo->RyOffset = 32;
        ScrollVPort(&s->ViewPort);
        KPrintF((CONST_STRPTR)"SCREENPROBE scrolled\n");
        Delay(100);
    }
    CloseScreen(s);
    Delay(50);
    KPrintF((CONST_STRPTR)"SCREENPROBE closed %ld, switch %ld\n", n, monitor_switch());
}
int main(void)
{
    struct Screen *wb;
    P96Base = OpenLibrary((CONST_STRPTR)"Picasso96API.library", 2);
    if (P96Base) {
        ULONG formats = 0;
        STRPTR name = NULL;
        struct TagItem t[3] = {{P96BD_BoardName, 0}, {P96BD_RGBFormats, 0}, {TAG_DONE, 0}};
        t[0].ti_Data = (ULONG)&name;
        t[1].ti_Data = (ULONG)&formats;
        KPrintF((CONST_STRPTR)"SCREENPROBE Picasso96API %ld.%ld, tags %ld", (ULONG)P96Base->lib_Version,
                (ULONG)P96Base->lib_Revision, board_data(0, t));
        KPrintF((CONST_STRPTR)" board %s formats $%08lx\n", name ? (char *)name : "?", formats);
    } else
        KPrintF((CONST_STRPTR)"SCREENPROBE no Picasso96API\n");
    list_modes();
    if ((wb = LockPubScreen((CONST_STRPTR)"Workbench"))) {
        about("Workbench", wb);
        UnlockPubScreen(NULL, wb);
    }
    KPrintF((CONST_STRPTR)"SCREENPROBE shown 0\n");
    Delay(150);
    try_screen(1, "PAL low", PAL_MONITOR_ID | LORES_KEY, TRUE, 4, 320, 256);
    try_screen(2, "PAL high", PAL_MONITOR_ID | HIRES_KEY, TRUE, 2, 640, 256);
    try_screen(3, "no mode given", 0, FALSE, 4, 320, 200);
    last = TRUE;
    try_screen(4, "PAL high laced", PAL_MONITOR_ID | HIRESLACE_KEY, TRUE, 4, 640, 512);
    KPrintF((CONST_STRPTR)"SCREENPROBE done\n");
    if (P96Base)
        CloseLibrary(P96Base);
    return 0;
}
