/*
 * VDTest DEVICE LASTUNIT: what a disk driver lets through where a PC's disk has Amiga disks in
 * its partitions ("virtual drives", docs/virtual-drives.md). It OVERWRITES the disks: only those that
 * scripts/test-q35-virtual-drives.sh has made, which it knows by their tags:
 *   "VDTEST-WHOLE" in block 2048 of a whole disk, with a name and the number of an unused block in a virtual drive
 *   "VDTEST-DRIVE" in the last block of a virtual drive, with a name
 * One line for each write: name, unit, what, and the driver's error (0: it was written).
 */
#include <devices/scsidisk.h>
#include <devices/trackdisk.h>
#include <exec/io.h>
#include <exec/memory.h>
#include <proto/dos.h>
#include <proto/exec.h>
#include <stdlib.h>
#include <string.h>

enum { BLOCK = 512, TAG = 2048 };

static struct IOStdReq *io;
static struct SCSICmd scsi;
static UBYTE *data, *mark, sense[32], cdb[10];
static const char *device;
static ULONG unit;

static LONG transfer(UWORD command, ULONG block, ULONG count, APTR buffer)
{
    io->io_Command = command;
    io->io_Data = buffer;
    io->io_Length = count * BLOCK;
    io->io_Offset = block * BLOCK;
    return DoIO((struct IORequest *)io);
}

static LONG direct(UBYTE operation, ULONG block, UBYTE count, APTR buffer, ULONG bytes)
{
    memset(cdb, 0, sizeof(cdb));
    cdb[0] = operation;
    *(ULONG *)(cdb + 2) = block; /* the CPU is a 68040 */
    cdb[8] = count;
    memset(&scsi, 0, sizeof(scsi));
    scsi.scsi_Command = cdb;
    scsi.scsi_CmdLength = sizeof(cdb);
    scsi.scsi_Data = buffer;
    scsi.scsi_Length = bytes;
    scsi.scsi_Flags = (operation == 0x2a ? SCSIF_WRITE : SCSIF_READ) | SCSIF_AUTOSENSE;
    scsi.scsi_SenseData = sense;
    scsi.scsi_SenseLength = sizeof(sense);
    io->io_Command = HD_SCSICMD;
    io->io_Data = &scsi;
    io->io_Length = sizeof(scsi);
    return DoIO((struct IORequest *)io);
}

static void report(const char *name, const char *what, LONG error)
{
    LONG values[] = {(LONG)name, (LONG)device, unit, (LONG)what, error};

    VPrintf("%s %s %ld %s %ld\n", values);
}

static void try(const char *name, const char *what, ULONG block)
{
    report(name, what, transfer(CMD_WRITE, block, 1, mark));
}

int main(int argc, char **argv)
{
    struct MsgPort *port = CreateMsgPort();

    io = (struct IOStdReq *)CreateIORequest(port, sizeof(*io));
    data = AllocMem(2 * BLOCK, MEMF_PUBLIC | MEMF_CLEAR);
    if (argc != 3 || !io || !data) {
        PutStr("usage: VDTest DEVICE LASTUNIT\n");
        return 20;
    }
    mark = data + BLOCK;
    strcpy((char *)mark, "VDTEST-MARK");
    device = argv[1];
    for (ULONG last = atol(argv[2]); unit <= last; ++unit) {
        if (OpenDevice((STRPTR)device, unit, (struct IORequest *)io, 0)) {
            continue;
        }
        if (!direct(0x25, 0, 0, data, 8) && ((ULONG *)data)[1] == BLOCK) {
            ULONG blocks = ((ULONG *)data)[0] + 1;
            char name[16];

            if (blocks > TAG && !transfer(CMD_READ, TAG, 1, data) && !strcmp((char *)data, "VDTEST-WHOLE")) {
                ULONG spare = *(ULONG *)(data + 32);

                strcpy(name, (char *)data + 16);
                report(name, "whole", 0);
                try(name, "other", TAG + 1);
                try(name, "drive", spare);
                report(name, "scsi", direct(0x2a, spare + 1, 1, mark, BLOCK));
                try(name, "table", 0);
            } else if (!transfer(CMD_READ, blocks - 1, 1, data) && !strcmp((char *)data, "VDTEST-DRIVE")) {
                strcpy(name, (char *)data + 16);
                try(name, "own", blocks - 2);
                report(name, "beyond", transfer(CMD_WRITE, blocks, 1, mark) != 0);
            }
        }
        CloseDevice((struct IORequest *)io);
    }
    return 0;
}
