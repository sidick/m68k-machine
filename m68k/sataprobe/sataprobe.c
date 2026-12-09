/*
 * sataprobe.c -- SataProbe: reads and writes a SATA disk through
 * sata.device, over pcie.library, over a real PCIe/AHCI controller
 * (docs/pcie-library.md section 14, the "does the real driver work" test).
 *
 * A normal CLI program using only the public exec device interface
 * (CMD_READ / CMD_WRITE / TD_GETGEOMETRY / CMD_UPDATE), which is all any
 * Amiga program ever sees of a disk. It finds the test
 * disk by a SIGNATURE in sector 0 (never by unit number: sata.device
 * numbers units as it finds controllers, and the machine also has the
 * firmware's own disk), then:
 *
 *   1. checks the geometry,
 *   2. reads scattered sectors and a multi-sector run and compares them
 *      byte for byte with the pattern the host wrote into the image
 *      (scripts/make-sata-test-img.py has the same formula),
 *   3. writes a distinct pattern to a few sectors, flushes, reads it back,
 *      and compares -- the host then verifies the same bytes in the image
 *      file after QEMU exits, so a write that "worked" only in a cache
 *      cannot pass.
 *
 * Every marker line starts "SATAPROBE ". One line per check with the
 * concrete values either way, and one verdict.
 */

#include <exec/types.h>
#include <exec/io.h>
#include <exec/memory.h>
#include <exec/ports.h>
#include <devices/trackdisk.h>
#include <dos/dos.h>

#include <proto/exec.h>
#include <clib/debug_protos.h>

#define UNITS_TO_TRY 8
#define SECTOR 512UL

#define MAGIC "M68KSATA-TESTDISK-001"

/* The host's formula (scripts/make-sata-test-img.py): byte i of sector L. */
static UBYTE pat_read(ULONG lba, ULONG i)
{
    return (UBYTE)(lba * 131UL + i * 7UL + 13UL);
}

/* What this program writes (the host verifies it in the file afterwards). */
static UBYTE pat_write(ULONG lba, ULONG i)
{
    return (UBYTE)(lba * 37UL + i * 11UL + 0x5AUL);
}

#define WRITE_LBA 1000UL
#define WRITE_SECTORS 8UL

static LONG g_all_pass = 1;

static void check(CONST_STRPTR name, ULONG expected, ULONG got)
{
    BOOL pass = (expected == got);

    if (!pass)
        g_all_pass = 0;
    KPrintF((CONST_STRPTR)"SATAPROBE %s: expected $%08lx got $%08lx %s\n",
            name, expected, got,
            pass ? (CONST_STRPTR)"PASS" : (CONST_STRPTR)"FAIL");
}

static int fail_result(void)
{
    KPrintF((CONST_STRPTR)"SATAPROBE result: FAIL\n");
    return RETURN_FAIL;
}

static struct MsgPort *g_port;
static struct IOStdReq *g_io;

static LONG do_io(UWORD cmd, APTR data, ULONG len, ULONG offset)
{
    g_io->io_Command = cmd;
    g_io->io_Data = data;
    g_io->io_Length = len;
    g_io->io_Offset = offset;
    return (LONG)DoIO((struct IORequest *)g_io);
}

/* Compare `sectors` sectors in `buf` (starting at LBA `lba`) with `pat`;
 * returns the index of the first wrong byte, or -1 if all match. */
static LONG first_mismatch(const UBYTE *buf, ULONG lba, ULONG sectors,
                           UBYTE (*pat)(ULONG, ULONG), BOOL skip_magic)
{
    ULONG s, i;

    for (s = 0; s < sectors; s++)
        for (i = 0; i < SECTOR; i++) {
            if (skip_magic && lba + s == 0 && i < sizeof(MAGIC))
                continue;
            if (buf[s * SECTOR + i] != pat(lba + s, i))
                return (LONG)(s * SECTOR + i);
        }
    return -1;
}

int main(void)
{
    UBYTE *buf = NULL;
    ULONG unit, found_unit = 0xFFFFFFFFUL;
    BOOL opened = FALSE;
    struct DriveGeometry geo;

    KPrintF((CONST_STRPTR)"SATAPROBE start\n");

    g_port = CreateMsgPort();
    g_io = g_port ? (struct IOStdReq *)CreateIORequest(g_port, sizeof(struct IOStdReq))
                  : NULL;
    buf = (UBYTE *)AllocMem(WRITE_SECTORS * SECTOR * 2, MEMF_PUBLIC | MEMF_CLEAR);
    if (!g_io || !buf) {
        KPrintF((CONST_STRPTR)"SATAPROBE setup: FAIL out of memory\n");
        return fail_result();
    }

    /* ---- 1: find the test disk by signature. ------------------------- */
    for (unit = 0; unit < UNITS_TO_TRY; unit++) {
        UBYTE *sec0 = buf;
        LONG err = OpenDevice((CONST_STRPTR)"sata.device", unit,
                              (struct IORequest *)g_io, 0);

        if (err) {
            KPrintF((CONST_STRPTR)"SATAPROBE unit %ld: OpenDevice error %ld "
                    "(no such unit)\n", unit, (LONG)err);
            break;
        }
        if (do_io(TD_GETGEOMETRY, &geo, sizeof(geo), 0) == 0 &&
            do_io(CMD_READ, sec0, SECTOR, 0) == 0) {
            BOOL ours = TRUE;
            ULONG i;

            for (i = 0; i + 1 < sizeof(MAGIC); i++)
                if (sec0[i] != (UBYTE)MAGIC[i])
                    ours = FALSE;
            KPrintF((CONST_STRPTR)"SATAPROBE unit %ld: %ld sectors of %ld "
                    "bytes, sector 0 starts $%02lx%02lx%02lx%02lx%s\n",
                    unit, (LONG)geo.dg_TotalSectors, (LONG)geo.dg_SectorSize,
                    (ULONG)sec0[0], (ULONG)sec0[1], (ULONG)sec0[2],
                    (ULONG)sec0[3], ours ? " -- the SATAPROBE test disk" : "");
            if (ours) {
                found_unit = unit;
                opened = TRUE; /* leave it open for the tests below */
                break;
            }
        } else {
            KPrintF((CONST_STRPTR)"SATAPROBE unit %ld: geometry/read of "
                    "sector 0 failed\n", unit);
        }
        CloseDevice((struct IORequest *)g_io);
    }
    check((CONST_STRPTR)"test disk found by its signature", 1,
          (ULONG)(found_unit != 0xFFFFFFFFUL));
    if (!opened)
        return fail_result();

    /* ---- 2: geometry. ------------------------------------------------- */
    check((CONST_STRPTR)"geometry: sector size", 512, geo.dg_SectorSize);
    check((CONST_STRPTR)"geometry: total sectors (a 16 MiB disk)", 32768,
          geo.dg_TotalSectors);

    /* ---- 3: reads against the host's pattern. ------------------------- */
    {
        static const ULONG lbas[] = { 0, 1, 7, 255, 1023, 8191, 32767 };
        ULONG k;

        for (k = 0; k < sizeof(lbas) / sizeof(lbas[0]); k++) {
            LONG err = do_io(CMD_READ, buf, SECTOR, lbas[k] * SECTOR);
            LONG bad = err ? -2 : first_mismatch(buf, lbas[k], 1, pat_read,
                                                 TRUE);

            KPrintF((CONST_STRPTR)"SATAPROBE read lba %ld: io_Error %ld, "
                    "first mismatch %ld %s\n", lbas[k], err, bad,
                    bad == -1 ? (CONST_STRPTR)"PASS" : (CONST_STRPTR)"FAIL");
            if (bad != -1)
                g_all_pass = 0;
        }
        /* a multi-sector run, one command */
        {
            LONG err = do_io(CMD_READ, buf, WRITE_SECTORS * SECTOR,
                             8 * SECTOR);
            LONG bad = err ? -2 : first_mismatch(buf, 8, WRITE_SECTORS,
                                                 pat_read, FALSE);

            KPrintF((CONST_STRPTR)"SATAPROBE read 8 sectors at lba 8: "
                    "io_Error %ld, first mismatch %ld %s\n", err, bad,
                    bad == -1 ? (CONST_STRPTR)"PASS" : (CONST_STRPTR)"FAIL");
            if (bad != -1)
                g_all_pass = 0;
        }
    }

    /* ---- 4: write, flush, read back. ------------------------------------ */
    {
        UBYTE *wbuf = buf;
        UBYTE *rbuf = buf + WRITE_SECTORS * SECTOR;
        ULONG s, i;
        LONG err, bad;

        for (s = 0; s < WRITE_SECTORS; s++)
            for (i = 0; i < SECTOR; i++)
                wbuf[s * SECTOR + i] = pat_write(WRITE_LBA + s, i);

        err = do_io(CMD_WRITE, wbuf, WRITE_SECTORS * SECTOR,
                    WRITE_LBA * SECTOR);
        check((CONST_STRPTR)"write 8 sectors: io_Error", 0, (ULONG)err);
        err = do_io(CMD_UPDATE, NULL, 0, 0);
        check((CONST_STRPTR)"CMD_UPDATE (flush): io_Error", 0, (ULONG)err);

        err = do_io(CMD_READ, rbuf, WRITE_SECTORS * SECTOR,
                    WRITE_LBA * SECTOR);
        bad = err ? -2 : first_mismatch(rbuf, WRITE_LBA, WRITE_SECTORS,
                                        pat_write, FALSE);
        KPrintF((CONST_STRPTR)"SATAPROBE read back what was written: "
                "io_Error %ld, first mismatch %ld %s\n", err, bad,
                bad == -1 ? (CONST_STRPTR)"PASS" : (CONST_STRPTR)"FAIL");
        if (bad != -1)
            g_all_pass = 0;
    }

    CloseDevice((struct IORequest *)g_io);
    DeleteIORequest((struct IORequest *)g_io);
    DeleteMsgPort(g_port);
    FreeMem(buf, WRITE_SECTORS * SECTOR * 2);

    if (g_all_pass) {
        KPrintF((CONST_STRPTR)"SATAPROBE result: ALL PASS\n");
        return RETURN_OK;
    }
    return fail_result();
}
