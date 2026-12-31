/*
 * diskcheck.c -- DiskCheck: what AmiPart does not tell the installer about a
 * disk (docs/install-to-disk.md). To AmiPart a disk that cannot be read is one
 * without a table, and it takes every sector for 512 bytes.
 *
 *   DiskCheck DEVICE UNIT              can the installer use this disk?
 *   DiskCheck DEVICE UNIT CLEAR=<MB>   writes 9 MB of zeros from there on
 *
 * Returns 0 for yes, 5 for a disk that is not for the installer, 20 for an
 * error, with one line that says why. It reads and writes below 4 GB only.
 */

#include <devices/trackdisk.h>
#include <dos/dos.h>
#include <dos/rdargs.h>
#include <exec/errors.h>
#include <exec/io.h>
#include <exec/memory.h>
#include <proto/dos.h>
#include <proto/exec.h>

#define SECTOR 512UL
#define TABLES (64UL * SECTOR) /* where a table can be: an RDB is in the first 16 sectors */
#define CHUNK 65536UL
#define MB 1048576UL
/* A partition starts at the next cylinder, and the biggest (255 heads, 63 sectors) has 7.84 MB. */
#define CLEARED (9UL * MB)

static BYTE do_io(struct IOStdReq *io, UWORD command, APTR data, ULONG length, ULONG offset)
{
    io->io_Command = command;
    io->io_Flags = 0;
    io->io_Data = data;
    io->io_Length = length;
    io->io_Offset = offset;
    io->io_Actual = 0;
    if (DoIO((struct IORequest *)io) != 0)
        return io->io_Error ? io->io_Error : IOERR_ABORTED;
    if ((command == CMD_READ || command == CMD_WRITE) && io->io_Actual != length)
        return IOERR_BADLENGTH;
    return 0;
}

static BOOL is_long(const UBYTE *at, ULONG want)
{
    return *(const ULONG *)at == want;
}

static LONG check(struct IOStdReq *io, UBYTE *buffer)
{
    struct DriveGeometry geometry = { 0 };
    ULONG at;
    BYTE error = do_io(io, TD_GETGEOMETRY, &geometry, sizeof(geometry), 0);

    if (error) {
        Printf((CONST_STRPTR)"no geometry: error %ld\n", (LONG)error);
        return RETURN_WARN;
    }
    if (geometry.dg_SectorSize != SECTOR) {
        Printf((CONST_STRPTR)"sectors of %lu bytes\n", geometry.dg_SectorSize);
        return RETURN_WARN;
    }
    error = do_io(io, CMD_READ, buffer, TABLES, 0);
    if (error) {
        Printf((CONST_STRPTR)"cannot be read: error %ld\n", (LONG)error);
        return RETURN_WARN;
    }
    if (buffer[510] == 0x55 && buffer[511] == 0xAA) {
        Printf((CONST_STRPTR)"an MBR or a boot sector\n");
        return RETURN_WARN;
    }
    for (at = 0; at < TABLES; at += SECTOR) {
        /* "RDSK", and the "EFI " of "EFI PART" */
        if (is_long(buffer + at, 0x5244534BUL) || is_long(buffer + at, 0x45464920UL)) {
            Printf((CONST_STRPTR)"a partition table in sector %lu\n", at / SECTOR);
            return RETURN_WARN;
        }
    }
    Printf((CONST_STRPTR)"can be used\n");
    return RETURN_OK;
}

static LONG clear(struct IOStdReq *io, UBYTE *buffer, ULONG from)
{
    ULONG done, i;
    BYTE error = 0;

    for (done = 0; done < CLEARED && !error; done += CHUNK) {
        for (i = 0; i < CHUNK; i++)
            buffer[i] = 0;
        error = do_io(io, CMD_WRITE, buffer, CHUNK, from * MB + done);
    }
    if (!error)
        error = do_io(io, CMD_UPDATE, NULL, 0, 0);
    for (done = 0; done < CLEARED && !error; done += CHUNK) {
        buffer[0] = 1;
        error = do_io(io, CMD_READ, buffer, CHUNK, from * MB + done);
        for (i = 0; i < CHUNK && !error; i++)
            if (buffer[i])
                error = IOERR_BADADDRESS;
    }
    if (error) {
        Printf((CONST_STRPTR)"could not be cleared: error %ld\n", (LONG)error);
        return RETURN_FAIL;
    }
    Printf((CONST_STRPTR)"cleared\n");
    return RETURN_OK;
}

int main(void)
{
    LONG args[3] = { 0, 0, 0 };
    LONG result = RETURN_FAIL;
    struct RDArgs *rda = ReadArgs((CONST_STRPTR)"DEVICE/A,UNIT/A/N,CLEAR/K/N", args, NULL);
    struct MsgPort *port;
    struct IOStdReq *io = NULL;
    UBYTE *buffer;

    if (!rda) {
        PrintFault(IoErr(), (CONST_STRPTR)"DiskCheck");
        return RETURN_FAIL;
    }
    port = CreateMsgPort();
    if (port)
        io = (struct IOStdReq *)CreateIORequest(port, sizeof(*io));
    buffer = AllocMem(CHUNK, MEMF_PUBLIC | MEMF_CLEAR);
    if (!io || !buffer) {
        Printf((CONST_STRPTR)"no memory\n");
    } else if (args[2] && (*(LONG *)args[2] < 1 || *(LONG *)args[2] > 4086)) {
        Printf((CONST_STRPTR)"CLEAR is 1 to 4086\n");
    } else if (OpenDevice((CONST_STRPTR)args[0], *(ULONG *)args[1], (struct IORequest *)io, 0) != 0) {
        Printf((CONST_STRPTR)"cannot be opened: error %ld\n", (LONG)io->io_Error);
    } else {
        result = args[2] ? clear(io, buffer, *(ULONG *)args[2]) : check(io, buffer);
        CloseDevice((struct IORequest *)io);
    }
    if (buffer)
        FreeMem(buffer, CHUNK);
    if (io)
        DeleteIORequest((struct IORequest *)io);
    if (port)
        DeleteMsgPort(port);
    FreeArgs(rda);
    return result;
}
