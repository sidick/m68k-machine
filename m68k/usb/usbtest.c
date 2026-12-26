/* SPDX-License-Identifier: MIT
 * Copyright (c) 2026 Simon Dick
 *
 * The guest's side of scripts/test-q35-usb.sh, which builds it:
 *   UsbTest mark TEXT    one line on exec's raw serial output, for the test to wait for
 *   UsbTest input SECS   a window over the whole screen that prints each key and button with
 *                        the pointer's position, until Esc or for SECS
 *   UsbTest reboot       ColdReboot(), at once
 */
#include <exec/execbase.h>
#include <intuition/intuition.h>
#include <proto/dos.h>
#include <proto/exec.h>
#include <proto/intuition.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void serial(const char *s)
{
    for (; *s; s++) {
        register ULONG c __asm("d0") = (UBYTE)*s;
        register struct ExecBase *sys __asm("a6") = SysBase;
        __asm volatile("jsr -516(%%a6)" /* RawPutChar() */
                       : "+d"(c) : "a"(sys) : "d1", "a0", "a1", "cc", "memory");
    }
}

static void mark(const char *s)
{
    serial("USBTEST ");
    serial(s);
    serial("\n");
}

static int input(LONG seconds)
{
    struct Screen *screen = LockPubScreen(NULL);
    struct Window *w;
    LONG left = seconds * 10;
    BOOL over = FALSE;

    if (!screen)
        return 20;
    w = OpenWindowTags(NULL, WA_PubScreen, (ULONG)screen, WA_Left, 0, WA_Top, 0,
                       WA_Width, screen->Width, WA_Height, screen->Height, WA_Borderless, TRUE,
                       WA_Activate, TRUE, WA_RMBTrap, TRUE,
                       WA_IDCMP, IDCMP_RAWKEY | IDCMP_MOUSEBUTTONS, TAG_DONE);
    UnlockPubScreen(NULL, screen);
    if (!w)
        return 20;
    Delay(25);
    mark("input ready");
    while (!over && left-- > 0) {
        struct IntuiMessage *m;

        Delay(5);
        while ((m = (struct IntuiMessage *)GetMsg(w->UserPort))) {
            printf("%s %02x at %d,%d\n", m->Class == IDCMP_RAWKEY ? "key" : "button",
                   m->Code, m->MouseX, m->MouseY); /* then, not now */
            over |= m->Class == IDCMP_RAWKEY && m->Code == 0xC5;
            ReplyMsg((struct Message *)m);
        }
    }
    CloseWindow(w);
    puts(over ? "input over" : "input timed out");
    return over ? 0 : 5;
}

int main(int argc, char **argv)
{
    if (argc == 3 && !strcmp(argv[1], "mark"))
        return mark(argv[2]), 0;
    if (argc == 3 && !strcmp(argv[1], "input"))
        return input(atoi(argv[2]));
    if (argc == 2 && !strcmp(argv[1], "reboot"))
        ColdReboot();
    return 20;
}
