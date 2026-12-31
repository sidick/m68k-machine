/*
 * diskwork.c -- DiskWork: the work behind Install-to-disk
 * (docs/install-to-disk.md). For AmigaOS from 2.04 on, and for AROS.
 *
 *   DiskWork SCAN                      looks for disks with nothing on them
 *   DiskWork PREPARE device unit size  a boot partition with its files on such
 *                                      a disk, and an empty virtual drive for
 *                                      the Amiga: size in MB, or REST
 *   DiskWork ASK                       both, with the questions as text
 *   DiskWork CHECK device unit         can this disk be used, and if not, why
 *
 * SCAN and PREPARE answer with variables in ENV: whose names start with M68KI_,
 * for the Installer script. M68KI_Result is OK and the command, or says what
 * went wrong. AmiPart (John Hertell, MIT) does all that touches a disk's tables.
 */

#include <devices/trackdisk.h>
#include <dos/dos.h>
#include <dos/dosextens.h>
#include <dos/dostags.h>
#include <dos/rdargs.h>
#include <exec/errors.h>
#include <exec/io.h>
#include <exec/memory.h>
#include <proto/dos.h>
#include <proto/exec.h>
#include <stdarg.h>
#include <string.h>

#define STICK "M68K:"
#define HERE STICK "INSTALL/"
#define LOG "T:Install-to-disk.log"
#define OUTPUT "T:m68ki.out"
#define MOUNTLIST "T:m68ki.mount"

#define BOOT_MB 256UL /* where the Amiga's part starts: what BOOT.IMG leaves room for */
#define LEAST_MB (BOOT_MB + 512UL)
#define SECTOR 512UL
#define TABLES (64UL * SECTOR) /* where a table can be: an RDB is in the first 16 sectors */
#define CHUNK 65536UL
#define MB 1048576UL
/* A partition starts at the next cylinder, and the biggest (255 heads, 63 sectors) has 7.84 MB. */
#define CLEARED (9UL * MB)

/* AROS's file system writes back more than 5 seconds after a change (seen: files cut short by a restart after 5). */
#define SETTLED (15UL * 50UL)

#define MAX_EMPTY 8
#define UNITS 16
#ifndef ANSWER
#define ANSWER 32768 /* a GPT can have 128 partitions, and AmiPart a line for each */
#endif

/* The drivers that a virtual drive can be on, and what that is called there. */
static const struct driver {
    const char *name;
    const char *drives; /* a device of its own for them, at unit * 10; or NULL: the next unit */
} drivers[] = {
    { "nvme.device", "nvmevd.device" },
    { "sata.device", NULL },
    { "virtioblk.device", NULL },
    { "usbscsi.device", "usbscsivd.device" },
};
#define DRIVERS (sizeof(drivers) / sizeof(drivers[0]))

struct disk {
    const struct driver *driver;
    ULONG unit;
    ULONG mb;
    char model[64];
};

enum kind { EMPTY, PARTED, USED }; /* PARTED: there can be Amiga drives in its partitions, or nobody knows */

static struct disk empties[MAX_EMPTY];
static ULONG empty_count, other_count;
static UBYTE *buffer;            /* CHUNK bytes */
static UBYTE *second;            /* CHUNK bytes */
static char answer[ANSWER + 1];  /* AmiPart's last */
static char reason[256];
static BOOL talk;                /* ASK: progress and errors as text */
static LONG last_code;

/* ---- text ---- */

struct sink {
    char *at;
    char *end;
};

static void put(struct sink *s, char c)
{
    if (s->at < s->end)
        *s->at++ = c;
}

/* %s, %lu and %%, always ended, never longer than there is room for. */
static void format_list(char *out, ULONG size, const char *f, va_list args)
{
    struct sink s = { out, out + size - 1 };

    for (; *f; f++) {
        if (*f != '%') {
            put(&s, *f);
        } else if (*++f == 's') {
            const char *t = va_arg(args, const char *);
            while (*t)
                put(&s, *t++);
        } else if (*f == 'l') {
            char digits[12];
            ULONG n = 0, v = va_arg(args, ULONG);
            f++;
            do
                digits[n++] = '0' + v % 10;
            while ((v /= 10) != 0);
            while (n)
                put(&s, digits[--n]);
        } else {
            put(&s, *f);
        }
    }
    *s.at = 0;
}

static void format(char *out, ULONG size, const char *f, ...)
{
    va_list args;

    va_start(args, f);
    format_list(out, size, f, args);
    va_end(args);
}

static void say(const char *f, ...)
{
    char line[512];
    va_list args;

    va_start(args, f);
    format_list(line, sizeof(line), f, args);
    va_end(args);
    PutStr((CONST_STRPTR)line);
    Flush(Output());
}

static void note(const char *text)
{
    BPTR f = Open((CONST_STRPTR)LOG, MODE_READWRITE);

    if (!f)
        return;
    Seek(f, 0, OFFSET_END);
    Write(f, (APTR)text, strlen(text));
    Write(f, (APTR)"\n", 1);
    Close(f);
}

static BOOL give_up(const char *f, ...)
{
    va_list args;

    va_start(args, f);
    format_list(reason, sizeof(reason), f, args);
    va_end(args);
    note("GIVING UP:");
    note(reason);
    return FALSE;
}

static BOOL is_env_set(const char *name, const char *value)
{
    char path[48];
    BPTR f;
    BOOL ok;

    format(path, sizeof(path), "ENV:M68KI_%s", name);
    f = Open((CONST_STRPTR)path, MODE_NEWFILE);
    if (!f)
        return FALSE;
    ok = Write(f, (APTR)value, strlen(value)) == (LONG)strlen(value);
    return Close(f) && ok;
}

static void set_number(const char *name, ULONG value)
{
    char text[12];

    format(text, sizeof(text), "%lu", value);
    is_env_set(name, text);
}

static void set_of(const char *name, ULONG i, const char *value)
{
    char full[16];

    format(full, sizeof(full), "%s%lu", name, i);
    is_env_set(full, value);
}

static BOOL number(const char *s, ULONG *out)
{
    ULONG v = 0;

    if (!*s)
        return FALSE;
    for (; *s; s++) {
        if (*s < '0' || *s > '9' || v > 100000000UL)
            return FALSE;
        v = v * 10 + (*s - '0');
    }
    *out = v;
    return TRUE;
}

/* ---- a disk itself ---- */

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

static struct IOStdReq *open_disk(const char *device, ULONG unit)
{
    struct MsgPort *port = CreateMsgPort();
    struct IOStdReq *io;

    if (!port)
        return NULL;
    io = (struct IOStdReq *)CreateIORequest(port, sizeof(*io));
    if (io && OpenDevice((CONST_STRPTR)device, unit, (struct IORequest *)io, 0) == 0)
        return io;
    if (io)
        DeleteIORequest((struct IORequest *)io);
    DeleteMsgPort(port);
    return NULL;
}

static void close_disk(struct IOStdReq *io)
{
    struct MsgPort *port = io->io_Message.mn_ReplyPort;

    CloseDevice((struct IORequest *)io);
    DeleteIORequest((struct IORequest *)io);
    DeleteMsgPort(port);
}

static ULONG long_at(const UBYTE *at)
{
    return (ULONG)at[0] << 24 | (ULONG)at[1] << 16 | (ULONG)at[2] << 8 | at[3];
}

/* The size in MB, 0 if it has none. */
static ULONG size_of(struct IOStdReq *io, ULONG *sector)
{
    struct DriveGeometry g;

    memset(&g, 0, sizeof(g));
    *sector = 0;
    if (do_io(io, TD_GETGEOMETRY, &g, sizeof(g), 0) || !g.dg_SectorSize)
        return 0;
    *sector = g.dg_SectorSize;
    if (g.dg_SectorSize >= MB || MB % g.dg_SectorSize)
        return 0;
    return g.dg_TotalSectors / (MB / g.dg_SectorSize);
}

/* What AmiPart does not tell: to it a disk that cannot be read is one without a table, and it takes every
   sector for 512 bytes. */
static BOOL can_be_used(struct IOStdReq *io, char *why, ULONG size)
{
    ULONG sector, at;

    size_of(io, &sector);
    if (sector != SECTOR) {
        format(why, size, sector ? "sectors of %lu bytes" : "no geometry", sector);
        return FALSE;
    }
    if (do_io(io, CMD_READ, buffer, TABLES, 0)) {
        format(why, size, "cannot be read");
        return FALSE;
    }
    if (buffer[510] == 0x55 && buffer[511] == 0xAA) {
        format(why, size, "an MBR or a boot sector");
        return FALSE;
    }
    for (at = 0; at < TABLES; at += SECTOR) {
        /* "RDSK", and the "EFI " of "EFI PART" */
        if (long_at(buffer + at) == 0x5244534BUL || long_at(buffer + at) == 0x45464920UL) {
            format(why, size, "a partition table in sector %lu", at / SECTOR);
            return FALSE;
        }
    }
    format(why, size, "can be used");
    return TRUE;
}

/* Zeros where the Amiga's drive will start, and a look whether they are there. */
static BOOL clear(struct IOStdReq *io, ULONG from)
{
    ULONG done, i;
    BYTE error = 0;

    memset(buffer, 0, CHUNK);
    for (done = 0; done < CLEARED && !error; done += CHUNK)
        error = do_io(io, CMD_WRITE, buffer, CHUNK, from * MB + done);
    if (!error)
        error = do_io(io, CMD_UPDATE, NULL, 0, 0);
    for (done = 0; done < CLEARED && !error; done += CHUNK) {
        memset(buffer, 1, CHUNK);
        error = do_io(io, CMD_READ, buffer, CHUNK, from * MB + done);
        for (i = 0; i < CHUNK && !error; i++)
            if (buffer[i])
                error = IOERR_BADADDRESS;
    }
    return error == 0;
}

/* ---- other programs ---- */

static LONG shell(const char *command)
{
    BPTR in = Open((CONST_STRPTR)"NIL:", MODE_OLDFILE);
    BPTR out = Open((CONST_STRPTR)"NIL:", MODE_NEWFILE);
    char line[48];

    last_code = -1;
    if (in && out)
        last_code = SystemTags((CONST_STRPTR)command, SYS_Input, (ULONG)in, SYS_Output, (ULONG)out, TAG_DONE);
    if (in)
        Close(in);
    if (out)
        Close(out);
    note(command);
    format(line, sizeof(line), "returned %s%lu", last_code < 0 ? "-" : "",
        (ULONG)(last_code < 0 ? -last_code : last_code));
    note(line);
    return last_code;
}

/* AmiPart, with what it says in `answer`. An answer that is cut off is no answer. */
static BOOL amipart(const char *f, ...)
{
    char command[256], what[192];
    va_list args;
    BPTR file;
    LONG got = 0, n;

    va_start(args, f);
    format_list(what, sizeof(what), f, args);
    va_end(args);
    format(command, sizeof(command), HERE "AmiPart >" OUTPUT " %s", what);
    DeleteFile((CONST_STRPTR)OUTPUT);
    answer[0] = 0;
    shell(command);
    file = Open((CONST_STRPTR)OUTPUT, MODE_OLDFILE);
    if (!file)
        return FALSE;
    while (got < ANSWER && (n = Read(file, answer + got, ANSWER - got)) > 0)
        got += n;
    Close(file);
    answer[got] = 0;
    note(answer);
    return last_code == 0 && got < ANSWER;
}

/* ---- finding a disk ---- */

static const char *skip_spaces(const char *s)
{
    while (*s == ' ' || *s == '\r')
        s++;
    return s;
}

static BOOL starts(const char *s, const char *with)
{
    return strncmp(s, with, strlen(with)) == 0;
}

/* Whether AmiPart's last answer to INFO has the lines that it has for an empty disk, and no other. So whatever
   it finds, or an error, or an AmiPart that says it differently, is not an empty disk. */
static BOOL says_empty(void)
{
    const char *line = answer;
    BOOL seen = FALSE;

    while (*line) {
        const char *end = strchr(line, '\n');
        const char *text = skip_spaces(line);

        if (!end)
            end = line + strlen(line);
        if (text < end && !starts(text, "Opening ") && !starts(text, "Device : ")) {
            const char *rest = text + strlen("No valid RDB found.");
            if (!starts(text, "No valid RDB found.") || skip_spaces(rest) < end)
                return FALSE;
            seen = TRUE;
        }
        line = *end ? end + 1 : end;
    }
    return seen;
}

static void take_model(char *out, ULONG size)
{
    const char *from = strchr(answer, '['), *to = from ? strchr(from, ']') : NULL, *p;

    out[0] = 0;
    if (!to)
        return;
    /* "[model  6 GB]" */
    for (p = from + 1; p + 1 < to; p++)
        if (p[0] == ' ' && p[1] == ' ' && p > from + 1)
            to = p;
    if ((ULONG)(to - from) > size)
        to = from + size;
    memcpy(out, from + 1, to - from - 1);
    out[to - from - 1] = 0;
}

static enum kind kind_of(struct disk *d, char *why, ULONG size)
{
    struct IOStdReq *io;
    BOOL usable;

    format(why, size, "AmiPart cannot tell what is on it");
    if (!amipart("DEV=%s:%lu INFO", d->driver->name, d->unit)) {
        take_model(d->model, sizeof(d->model)); /* as far as it got */
        return PARTED;
    }
    take_model(d->model, sizeof(d->model));
    if (!says_empty()) {
        format(why, size, "has something on it");
        return strstr(answer, "Emu68") || strstr(answer, "0xEE") ? PARTED : USED;
    }
    io = open_disk(d->driver->name, d->unit);
    if (!io) {
        format(why, size, "cannot be opened");
        return USED;
    }
    usable = can_be_used(io, why, size);
    close_disk(io);
    if (usable && d->mb < LEAST_MB) {
        format(why, size, "smaller than %lu MB", LEAST_MB);
        usable = FALSE;
    }
    return usable ? EMPTY : USED;
}

/* Fills `empties`, by the same rules for SCAN and right before the first write. */
static void find_empty(void)
{
    ULONG i, unit;

    empty_count = other_count = 0;
    for (i = 0; i < DRIVERS; i++) {
        struct disk before = { &drivers[i], 0, 0, "" };
        BOOL parted = FALSE;

        for (unit = 0; unit < UNITS; unit++) {
            struct disk d = { &drivers[i], unit, 0, "" };
            struct IOStdReq *io = open_disk(d.driver->name, unit);
            char why[64], line[192];
            ULONG sector;
            enum kind kind;
            BOOL inside;

            if (!io)
                continue;
            d.mb = size_of(io, &sector);
            close_disk(io);
            kind = kind_of(&d, why, sizeof(why));
            /* sata.device and virtioblk.device count the drive in a partition as one more disk, after its own and
               with the same name. An empty one is not an empty disk. What is not known of the one before counts
               against this one: rather a disk too few than a partition taken for a disk. But one with neither
               a size nor a name hides nothing, or it would hide all. */
            inside = !d.driver->drives && parted && (before.mb || before.model[0]) &&
                (!before.mb || d.mb < before.mb) && (!before.model[0] || !strcmp(d.model, before.model));
            format(line, sizeof(line), "DISK: %s unit %lu: %s, %lu MB: %s%s", d.driver->name, unit, d.model, d.mb, why,
                inside ? " (in a partition of the one before)" : "");
            note(line);
            if (inside)
                continue;
            parted = kind == PARTED;
            before = d;
            if (kind == EMPTY && empty_count < MAX_EMPTY)
                empties[empty_count++] = d;
            else
                other_count++;
        }
    }
}

static BOOL is_there(const char *name)
{
    BPTR lock = Lock((CONST_STRPTR)name, SHARED_LOCK);

    if (!lock)
        return FALSE;
    UnLock(lock);
    return TRUE;
}

static BOOL on_aros(void)
{
    struct Library *aros = OpenLibrary((CONST_STRPTR)"aros.library", 0);

    if (!aros)
        return FALSE;
    CloseLibrary(aros);
    return TRUE;
}

static BOOL scan(void)
{
    static const char *const needed[] = { HERE "BOOT.IMG", HERE "AmiPart", STICK "DRIVERS.ROM", STICK "KICKSTART.ROM" };
    ULONG i;
    /* Without a Kickstart the machine starts the AROS that it has with it. */
    ULONG count = on_aros() ? 3 : 4;

    DeleteFile((CONST_STRPTR)LOG);
    for (i = 0; i < count; i++)
        if (!is_there(needed[i]))
            return give_up("%s is not there", needed[i]);
    find_empty();
    return TRUE;
}

/* ---- the work ---- */

static BOOL is_mounted(const char *name)
{
    struct DosList *list = LockDosList(LDF_DEVICES | LDF_READ);
    BOOL found = FindDosEntry(list, (CONST_STRPTR)name, LDF_DEVICES) != NULL;

    UnLockDosList(LDF_DEVICES | LDF_READ);
    return found;
}

/* A name for each disk, as it stays until the restart. */
static void volume_name(char *out, ULONG size, const struct driver *driver, ULONG unit)
{
    char letter[2] = { driver->name[0] - 'a' + 'A', 0 };

    format(out, size, "M68K_%s%lu", letter, unit);
}

/* The last cylinder of the boot partition, from "  MBR1   cyls    0-  63  FAT32 LBA     Active". */
static BOOL last_cylinder(ULONG *last)
{
    const char *p = strstr(answer, "MBR1");
    char digits[12];
    ULONG n = 0;

    p = p ? strchr(p, '-') : NULL;
    if (!p)
        return FALSE;
    for (p = skip_spaces(p + 1); *p >= '0' && *p <= '9' && n < sizeof(digits) - 1; p++)
        digits[n++] = *p;
    digits[n] = 0;
    return number(digits, last);
}

static BOOL write_mountlist(const char *volume, const struct disk *d)
{
    char text[512];
    BPTR f = Open((CONST_STRPTR)MOUNTLIST, MODE_NEWFILE);
    BOOL ok;

    if (!f)
        return FALSE;
    format(text, sizeof(text),
        "%s:\n Device = %s\n Unit = %lu\n Flags = 0  Surfaces = 1  BlocksPerTrack = 2048  Reserved = 0\n"
        " LowCyl = 1  HighCyl = %lu\n Buffers = 100  BufMemType = 1  MaxTransfer = 0x1FE00  Mask = 0x7FFFFFFE\n"
        " DosType = 0x46415401  GlobVec = -1  Activate = 1\n#\n",
        volume, d->driver->name, d->unit, BOOT_MB - 1);
    ok = Write(f, text, strlen(text)) == (LONG)strlen(text);
    return Close(f) && ok;
}

static BOOL is_image(const char *name)
{
    ULONG n = strlen(name);

    return n > 4 && name[n - 4] == '.' && (name[n - 3] | 32) == 'i' && (name[n - 2] | 32) == 's' &&
           (name[n - 1] | 32) == 'o';
}

static BOOL same_file(const char *a, const char *b)
{
    BPTR fa = Open((CONST_STRPTR)a, MODE_OLDFILE), fb = Open((CONST_STRPTR)b, MODE_OLDFILE);
    BOOL same = fa && fb;

    while (same) {
        LONG n = Read(fa, buffer, CHUNK), m = Read(fb, second, CHUNK);
        if (n < 0 || n != m || memcmp(buffer, second, n))
            same = FALSE;
        if (n <= 0)
            break;
    }
    if (fa)
        Close(fa);
    if (fb)
        Close(fb);
    return same;
}

/* Every file in one drawer is in the other too, with the same in it; images of CDs, which are not copied, aside. */
static BOOL same_files(const char *from, const char *to, ULONG *files, ULONG depth)
{
    struct FileInfoBlock *fib = AllocDosObject(DOS_FIB, NULL);
    BPTR lock = Lock((CONST_STRPTR)from, SHARED_LOCK);
    BOOL ok = fib && lock && depth < 8 && Examine(lock, fib);

    while (ok) {
        char *a, *b;

        if (!ExNext(lock, fib)) {
            ok = IoErr() == ERROR_NO_MORE_ENTRIES;
            break;
        }
        if (is_image((char *)fib->fib_FileName))
            continue;
        a = AllocVec(1024, MEMF_ANY);
        if (!a) {
            ok = FALSE;
            break;
        }
        b = a + 512;
        strcpy(a, from);
        strcpy(b, to);
        ok = AddPart((STRPTR)a, (CONST_STRPTR)fib->fib_FileName, 512) &&
             AddPart((STRPTR)b, (CONST_STRPTR)fib->fib_FileName, 512);
        if (ok && fib->fib_DirEntryType > 0) {
            ok = same_files(a, b, files, depth + 1);
        } else if (ok) {
            ok = same_file(a, b);
            if (!ok)
                give_up("%s did not arrive as it is on the stick", b);
            ++*files;
        }
        FreeVec(a);
    }
    if (lock)
        UnLock(lock);
    if (fib)
        FreeDosObject(DOS_FIB, fib);
    return ok;
}

static void drive_name(char *out, ULONG size, const struct disk *d)
{
    if (d->driver->drives)
        format(out, size, "%s unit %lu", d->driver->drives, d->unit * 10);
    else
        format(out, size, "%s unit %lu", d->driver->name, d->unit + 1);
}

/* `mb` 0 is the rest of the disk. */
static BOOL prepare(const char *device, ULONG unit, ULONG mb)
{
    char volume[16], root[17], text[80], upto[20];
    struct IOStdReq *io;
    struct disk d;
    ULONG i, last, files = 0;
    BOOL ok;

    /* Once more, right before the first write, and by the same rules. */
    find_empty();
    for (i = 0; i < empty_count; i++)
        if (!strcmp(empties[i].driver->name, device) && empties[i].unit == unit)
            break;
    if (i == empty_count)
        return give_up("%s %lu is not an empty disk. Nothing was changed.", device, unit);
    d = empties[i];
    if (mb && mb > d.mb - BOOT_MB)
        return give_up("%s %lu has no room for that. Nothing was changed.", device, unit);
    /* If it is there, its file system still knows what was on the disk before. */
    volume_name(volume, sizeof(volume), d.driver, unit);
    if (is_mounted(volume))
        return give_up("%s %lu was prepared before. Restart the Amiga first. Nothing was changed.", device, unit);
    /* These count the new drive as a disk after the restart, so the units behind it get other numbers. */
    for (i = 0; !d.driver->drives && i < 64; i++) {
        volume_name(text, sizeof(text), d.driver, i);
        if (is_mounted(text))
            return give_up("Another disk of %s was prepared, which changes the unit numbers. Restart the Amiga first. "
                           "Nothing was changed.", device);
    }

    if (talk)
        say("Writing the boot partition...\n");
    if (!amipart("DEV=%s:%lu IMAGEIN=" HERE "BOOT.IMG FORCE", device, unit))
        return give_up("Writing the start of the disk failed");
    /* AmiPart counts in cylinders, and each driver has its own idea of those. */
    if (!amipart("DEV=%s:%lu INFO", device, unit) || !last_cylinder(&last))
        return give_up("The boot partition is not there after writing it");
    /* An RDB of an earlier life would come back with the partition. */
    io = open_disk(device, unit);
    ok = io && clear(io, BOOT_MB);
    if (io)
        close_disk(io);
    if (!ok)
        return give_up("The start of the Amiga partition could not be cleared");
    if (mb)
        format(upto, sizeof(upto), "+%luM", mb);
    else
        strcpy(upto, "END");
    if (!amipart("DEV=%s:%lu ADDMBR MBRTYPE=EMU68 STARTCYL=%lu ENDCYL=%s FORCE", device, unit, last + 1, upto))
        return give_up("Making the Amiga partition failed");

    /* Mounted by hand, as not every driver shows PC partitions by itself. */
    if (!write_mountlist(volume, &d))
        return give_up("T: cannot be written to");
    format(text, sizeof(text), "C:Mount %s: FROM " MOUNTLIST, volume);
    format(root, sizeof(root), "%s:", volume);
    ok = shell(text) == 0;
    for (i = 0; ok && !is_there(root); i++) {
        if (i == 15)
            ok = FALSE;
        Delay(50);
    }
    if (!ok)
        return give_up("The new boot partition cannot be mounted");
    if (talk)
        say("Copying the boot files...\n");
    /* All but the CD's image: it can be bigger than the partition, and is not needed to start. */
    format(text, sizeof(text), "C:Copy " STICK "~(#?.ISO) %s ALL CLONE QUIET", root);
    if (shell(text) != 0)
        return give_up("The boot files could not be copied");
    if (talk)
        say("Comparing them...\n");
    reason[0] = 0;
    if (!same_files(STICK, root, &files, 0) || !files)
        return reason[0] ? FALSE : give_up("The boot files could not be compared");
    if (talk)
        say("Waiting until all is written...\n");
    Delay(on_aros() ? SETTLED : 250);

    ok = amipart("DEV=%s:%lu INFO", device, unit);
    for (i = 0; ok && answer[i] && !starts(answer + i, "MBR2"); i++)
        ;
    if (ok) {
        char *end = strchr(answer + i, '\n');
        if (end)
            *end = 0;
    }
    if (!ok || !strstr(answer + i, "Emu68"))
        return give_up("The Amiga partition is not there after making it");
    return TRUE;
}

/* ---- the questions, as text ---- */

static BOOL ask(char *line, ULONG size)
{
    ULONG n;

    Flush(Output());
    if (!FGets(Input(), (STRPTR)line, size - 1))
        return FALSE;
    n = strlen(line);
    while (n && (line[n - 1] == '\n' || line[n - 1] == '\r' || line[n - 1] == ' '))
        line[--n] = 0;
    return TRUE;
}

/* A number up to `most`, 0 for nothing, or -1 to stop. */
static LONG ask_number(ULONG most)
{
    char line[32];
    ULONG n;

    while (ask(line, sizeof(line))) {
        if (!line[0])
            return 0;
        if ((line[0] | 32) == 'q')
            return -1;
        if (number(line, &n) && n >= 1 && n <= most)
            return n;
        say("1 to %lu, please: ", most);
    }
    return -1;
}

/* Narrow: AROS has 40 characters to a line here. */
static LONG questions(void)
{
    char line[32], name[48];
    struct disk d;
    ULONG i, most, gb = 0;
    LONG n;

    talk = TRUE;
    say("\nPREPARE A DISK OF THIS COMPUTER\n\n"
        "It gets a partition that starts the\nAmiga without the stick, and an empty\ndrive for the Amiga.\n\n"
        "Looking at the disks...\n");
    if (!scan())
        goto failed;
    if (!empty_count) {
        say("\nThere is no empty disk here.\n"
            "Not empty, too small, or of no use: %lu\n\n"
            "A disk with a partition table or a\nfile system is never touched. If one\nmay go, erase it yourself first.\n",
            other_count);
        return RETURN_WARN;
    }
    say("\nThese are empty:\n\n");
    for (i = 0; i < empty_count; i++)
        say(" %lu  %s\n    %lu MB, %s %lu\n", i + 1, empties[i].model, empties[i].mb, empties[i].driver->name,
            empties[i].unit);
    say("\nA disk that a system uses without any\npartitions, as Linux can, looks empty\ntoo. Do not take one of those.\n\n"
        "Which one? Its number, or Q to stop: ");
    do
        n = ask_number(empty_count);
    while (n == 0 && (say("Its number, or Q: "), TRUE));
    if (n < 0)
        goto stopped;
    d = empties[n - 1];
    most = (d.mb - BOOT_MB - 4) / 1024;
    if (most) {
        say("\nHow many GB are for the Amiga?\n1 to %lu, or just RETURN for all the\nrest of the disk: ", most);
        n = ask_number(most);
        if (n < 0)
            goto stopped;
        gb = n;
    }
    say("\nTHIS DISK WILL BE WRITTEN TO:\n\n %s\n %lu MB, %s %lu\n\n", d.model, d.mb, d.driver->name, d.unit);
    if (gb)
        say("with an Amiga drive of %lu GB.\n", gb);
    else
        say("with all the rest for the Amiga.\n");
    say("Whatever is on it is lost.\n\nType YES to go on: ");
    if (!ask(line, sizeof(line)) || (strcmp(line, "YES") && strcmp(line, "yes")))
        goto stopped;
    say("\n");
    if (!prepare(d.driver->name, d.unit, gb * 1024))
        goto failed;
    drive_name(name, sizeof(name), &d);
    say("\nThe disk is ready. After a restart its\nAmiga drive is\n\n  %s\n\n"
        "and empty. README.TXT on the stick has\nwhat comes next.\n\nRestart now? Y or N: ", name);
    if (ask(line, sizeof(line)) && (line[0] | 32) == 'y')
        shell("C:Reboot");
    return RETURN_OK;
stopped:
    say("\nNothing was changed.\n");
    return RETURN_WARN;
failed:
    say("\nIt did not work:\n%s\n\n" LOG "\nhas what was done.\n", reason);
    return RETURN_ERROR;
}

/* ---- */

static LONG for_the_installer(BOOL (*work)(LONG *), LONG *args, const char *name)
{
    char text[300];

    format(text, sizeof(text), "The program ended early");
    if (!is_env_set("Result", text))
        return RETURN_FAIL;
    if (work(args))
        format(text, sizeof(text), "OK %s", name);
    else
        format(text, sizeof(text), "%s", reason);
    is_env_set("Result", text);
    say("%s\n", text);
    return starts(text, "OK ") ? RETURN_OK : RETURN_ERROR;
}

static BOOL work_scan(LONG *args)
{
    char text[128];
    ULONG i;

    (void)args;
    for (i = 0; i < MAX_EMPTY; i++)
        set_of("Disk", i, "");
    set_number("Count", 0);
    set_number("Others", 0);
    if (!scan())
        return FALSE;
    for (i = 0; i < empty_count; i++) {
        struct disk *d = &empties[i];
        format(text, sizeof(text), "%s unit %lu: %s, %lu MB", d->driver->name, d->unit, d->model, d->mb);
        set_of("Disk", i, text);
        format(text, sizeof(text), "%s %lu", d->driver->name, d->unit);
        set_of("Dev", i, text);
        format(text, sizeof(text), "%lu", d->mb);
        set_of("Size", i, text);
    }
    set_number("Count", empty_count);
    set_number("Others", other_count);
    return TRUE;
}

static BOOL work_prepare(LONG *args)
{
    ULONG mb = 0, i;
    char name[48];

    if (!args[1] || !args[2] || !args[3] || *(LONG *)args[2] < 0 ||
        (strcmp((char *)args[3], "REST") && (!number((char *)args[3], &mb) || !mb)))
        return give_up("PREPARE wants a device, a unit, and a size in MB or REST");
    if (!prepare((char *)args[1], *(ULONG *)args[2], mb))
        return FALSE;
    for (i = 0; i < empty_count; i++)
        if (!strcmp(empties[i].driver->name, (char *)args[1]) && empties[i].unit == *(ULONG *)args[2])
            drive_name(name, sizeof(name), &empties[i]);
    return is_env_set("Drive", name) ? TRUE : give_up("ENV: cannot be written to");
}

static LONG check(LONG *args)
{
    char why[64];
    struct IOStdReq *io;
    BOOL ok;

    if (!args[1] || !args[2])
        return RETURN_FAIL;
    io = open_disk((char *)args[1], *(ULONG *)args[2]);
    if (!io) {
        say("cannot be opened\n");
        return RETURN_FAIL;
    }
    ok = can_be_used(io, why, sizeof(why));
    close_disk(io);
    say("%s\n", why);
    return ok ? RETURN_OK : RETURN_WARN;
}

static BOOL word_is(const char *s, const char *word)
{
    while (*s && *word && (*s | 0x20) == (*word | 0x20)) {
        s++;
        word++;
    }
    return *s == *word;
}

int main(void)
{
    struct Process *me = (struct Process *)FindTask(NULL);
    LONG args[4] = { 0, 0, 0, 0 };
    LONG result = RETURN_FAIL;
    struct RDArgs *rda = ReadArgs((CONST_STRPTR)"WHAT/A,DEVICE,UNIT/N,SIZE", args, NULL);
    APTR window = me->pr_WindowPtr;

    if (!rda) {
        PrintFault(IoErr(), (CONST_STRPTR)"DiskWork");
        return RETURN_FAIL;
    }
    me->pr_WindowPtr = (APTR)-1; /* no "Please insert volume" */
    buffer = AllocMem(2 * CHUNK, MEMF_PUBLIC | MEMF_CLEAR);
    if (buffer) {
        const char *what = (const char *)args[0];

        second = buffer + CHUNK;
        if (word_is(what, "SCAN"))
            result = for_the_installer(work_scan, args, "SCAN");
        else if (word_is(what, "PREPARE"))
            result = for_the_installer(work_prepare, args, "PREPARE");
        else if (word_is(what, "ASK"))
            result = questions();
        else if (word_is(what, "CHECK"))
            result = check(args);
        else
            say("SCAN, PREPARE, ASK or CHECK?\n");
        FreeMem(buffer, 2 * CHUNK);
    } else {
        say("no memory\n");
    }
    me->pr_WindowPtr = window;
    FreeArgs(rda);
    return result;
}
