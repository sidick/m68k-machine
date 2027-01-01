/* SPDX-License-Identifier: MIT */
/* For scripts/test-hostblk-filesystems.sh: writes what FileSystem.resource has for a DOS type to a file,
 * each segment's address and size and then its contents. SegDump <type in hex> <file> */
#include <dos/dos.h>
#include <proto/exec.h>
#include <resources/filesysres.h>
#include <stdio.h>
#include <stdlib.h>

int main(int argc, char **argv)
{
    struct FileSysResource *res = OpenResource((CONST_STRPTR)"FileSystem.resource");
    struct FileSysEntry *e;
    ULONG type = argc == 3 ? strtoul(argv[1], NULL, 16) : 0;

    if (!type || !res)
        return 20;
    for (e = (struct FileSysEntry *)res->fsr_FileSysEntries.lh_Head; e->fse_Node.ln_Succ;
         e = (struct FileSysEntry *)e->fse_Node.ln_Succ)
        if (e->fse_DosType == type) {
            FILE *f = fopen(argv[2], "wb");
            ULONG *seg = BADDR(e->fse_SegList);

            if (!f)
                return 20;
            for (; seg; seg = BADDR(seg[0])) {
                ULONG head[2] = { (ULONG)(seg + 1), seg[-1] - 8 };

                fwrite(head, 1, 8, f);
                fwrite(seg + 1, 1, head[1], f);
            }
            printf("version %ld.%ld\n", (long)(e->fse_Version >> 16), (long)(e->fse_Version & 0xffff));
            return fclose(f) ? 20 : 0;
        }
    puts("not there");
    return 5;
}
