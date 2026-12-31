/* The work behind Install-to-disk (docs/install-to-disk.md). Not to be started by itself.

   SCAN                      looks for disks with nothing on them
   PREPARE device unit size  a boot partition with its files on such a disk, and an empty virtual drive for the
                             Amiga: size in MB, or REST

   Every answer is a variable in ENV: with a name that starts with M68KI_. M68KI_Result is OK with
   the command behind it, or says what went wrong. AmiPart (John Hertell, MIT) does all that touches a disk's tables. */

OPTIONS RESULTS
IF ~SHOW('L', 'rexxsupport.library') THEN CALL ADDLIB('rexxsupport.library', 0, -30, 0)

here = 'SYS:Install/'
amipart = here'AmiPart'
log = here'Log'
tmp = 'T:m68ki'
bootMB = 256                      /* where the Amiga's part starts: what BOOT.IMG leaves room for */
lf = '0A'X

PARSE ARG what rest
what = UPPER(what)
CALL say_env 'Result', 'The script ended early'
SELECT
    WHEN what = 'SCAN' THEN CALL scan
    WHEN what = 'PREPARE' THEN CALL prepare
    OTHERWISE CALL give_up 'Unknown command:' what
END
CALL say_env 'Result', 'OK' what
EXIT 0

/* ---- finding a disk ---- */

scan:
    DO i = 0 TO 7
        CALL say_env 'Disk'i, ''
    END
    CALL say_env 'Count', 0
    CALL say_env 'Others', 0
    CALL DELETE(log)
    CALL needs 'M68K:INSTALL/BOOT.IMG'
    CALL needs 'M68K:KICKSTART.ROM'
    CALL needs 'M68K:DRIVERS.ROM'
    CALL find_empty
    DO i = 0 TO MIN(empties, 8) - 1
        CALL say_env 'Disk'i, WORD(empty.i, 1) 'unit' WORD(empty.i, 2)':' disk_name.i
        CALL say_env 'Dev'i, empty.i
        CALL say_env 'Size'i, disk_size.i
    END
    CALL say_env 'Count', empties
    CALL say_env 'Others', others
    RETURN

/* The empty disks: empty.0 to empty.(empties - 1), each "device unit", with disk_name. and disk_size. in MB; and others, how many
   there are that are not empty, too small, or without sectors of 512 bytes. */
find_empty:
    text = run('LISTDEV UNITS')
    IF rcode > 5 THEN CALL give_up 'AmiPart could not list the disks'
    empties = 0; others = 0; dev = ''
    DO WHILE text ~= ''
        PARSE VAR text line (lf) text
        IF LEFT(line, 1) ~= ' ' THEN DO
            PARSE VAR line dev .
            parted = 0
            ITERATE
        END
        IF FIND('nvme.device sata.device virtioblk.device usbscsi.device', dev) = 0 THEN ITERATE
        PARSE VAR line word unit name
        IF word ~= 'Unit' | ~DATATYPE(unit, 'W') THEN ITERATE
        name = SPACE(name, 1)
        size = size_of(name)
        PARSE VALUE kind_of(dev, unit) WITH found model
        /* sata.device and virtioblk.device count the drive in a partition as one more disk, after its own and with the
           same name. An empty one is not an empty disk. */
        inside = parted & model = parted_model & size < parted_size
        CALL note 'DISK:' dev 'unit' unit':' found', size' size 'MB, in a partition of the one before:' inside
        IF inside THEN ITERATE
        parted = (found = 'PARTED')
        parted_model = model
        parted_size = size
        IF found ~= 'EMPTY' | size < bootMB + 512 THEN others = others + 1
        ELSE DO
            empty.empties = dev unit
            disk_name.empties = name
            disk_size.empties = size
            empties = empties + 1
        END
    END
    RETURN

/* Megabytes, from "WD Blue  500 GB (476940 MB)", "Stick  265 MB" or "2 TB (1907729 MB)"; 0 if there are none. */
size_of: PROCEDURE
    PARSE ARG text
    text = SPACE(TRANSLATE(text, '  ', '()'), 1)
    DO i = WORDS(text) TO 2 BY -1
        IF WORD(text, i) = 'MB' & DATATYPE(WORD(text, i - 1), 'W') THEN RETURN WORD(text, i - 1)
    END
    DO i = WORDS(text) TO 2 BY -1
        IF WORD(text, i) = 'GB' & DATATYPE(WORD(text, i - 1), 'W') THEN RETURN WORD(text, i - 1) * 1024
    END
    RETURN 0

/* What AmiPart knows of a disk, and its model: EMPTY, PARTED (there can be Amiga drives in its partitions) or USED. EMPTY
   takes the lines that AmiPart has for an empty disk and no other, so whatever it finds, or an error, or an AmiPart that
   says it differently, is not EMPTY. */
kind_of:
    PARSE ARG bdev, bunit
    answer = run('DEV='bdev':'bunit 'INFO')
    IF rcode ~= 0 THEN RETURN 'USED ?'
    PARSE VAR answer '[' model '  ' . ']'
    found = 'USED'
    IF INDEX(answer, 'Emu68') > 0 | INDEX(answer, '0xEE') > 0 THEN found = 'PARTED'
    seen = 0
    DO WHILE answer ~= ''
        PARSE VAR answer line (lf) answer
        line = STRIP(line)
        SELECT
            WHEN line = '' THEN NOP
            WHEN LEFT(line, 8) = 'Opening ' THEN NOP
            WHEN LEFT(line, 9) = 'Device : ' THEN NOP
            WHEN line = 'No valid RDB found.' THEN seen = 1
            OTHERWISE RETURN found model
        END
    END
    /* A disk that AmiPart cannot read gives the same answer. */
    IF seen THEN DO
        CALL shell here'DiskCheck >'tmp'.check' bdev bunit
        IF rcode = 0 THEN RETURN 'EMPTY' model
        IF OPEN('c', tmp'.check', 'R') THEN DO
            CALL note bdev 'unit' bunit':' READLN('c')
            CALL CLOSE('c')
        END
    END
    RETURN found model

/* ---- the work ---- */

prepare:
    PARSE VAR rest dev unit amount .
    IF ~DATATYPE(unit, 'W') | (amount ~= 'REST' & ~DATATYPE(amount, 'W')) THEN CALL give_up 'PREPARE' rest'?'
    /* Once more, right before the first write, and by the same rules. */
    want = dev unit
    CALL find_empty
    ok = 0
    DO i = 0 TO empties - 1
        IF empty.i = want THEN ok = 1
    END
    IF ~ok THEN CALL give_up want 'is not an empty disk. Nothing was changed.'
    PARSE VAR want dev unit .
    /* A name for each disk, as it stays until the restart. If it is there, its file system still knows what was on the disk before. */
    volume = 'M68K_'UPPER(LEFT(dev, 1))unit
    IF SHOWLIST('H', volume) THEN CALL give_up want 'was prepared before. Restart the Amiga first. Nothing was changed.'
    /* These two count the new drive as a disk after the restart, so the units behind it get other numbers. */
    IF dev = 'sata.device' | dev = 'virtioblk.device' THEN DO i = 0 TO 63
        IF SHOWLIST('H', 'M68K_'UPPER(LEFT(dev, 1))i) THEN
            CALL give_up 'Another disk of' dev 'was prepared, which changes the unit numbers. Restart the Amiga first. Nothing was changed.'
    END

    CALL amiga 'DEV='dev':'unit 'IMAGEIN=M68K:INSTALL/BOOT.IMG FORCE', 'Writing the start of the disk'
    /* AmiPart counts in cylinders, and each driver has its own idea of those. */
    PARSE VALUE run('DEV='dev':'unit 'INFO') WITH 'MBR1' 'cyls' . '-' last .
    IF ~DATATYPE(last, 'W') THEN CALL give_up 'The boot partition is not there after writing it'
    /* An RDB of an earlier life would come back with the partition. */
    CALL shell here'DiskCheck >NIL:' dev unit 'CLEAR='bootMB
    IF rcode ~= 0 THEN CALL give_up 'The start of the Amiga partition could not be cleared'
    IF amount = 'REST' THEN upto = 'END'
    ELSE upto = '+'amount'M'
    CALL amiga 'DEV='dev':'unit 'ADDMBR MBRTYPE=EMU68 STARTCYL='last + 1 'ENDCYL='upto 'FORCE', 'Making the Amiga partition'

    /* Mounted by hand, as not every driver shows PC partitions by itself. */
    CALL OPEN('f', tmp'.mount', 'W')
    CALL WRITELN('f', volume':')
    CALL WRITELN('f', ' Device = 'dev)
    CALL WRITELN('f', ' Unit = 'unit)
    CALL WRITELN('f', ' Flags = 0  Surfaces = 1  BlocksPerTrack = 2048  Reserved = 0')
    CALL WRITELN('f', ' LowCyl = 1  HighCyl = 'bootMB - 1)
    CALL WRITELN('f', ' Buffers = 100  BufMemType = 1  MaxTransfer = 0x1FE00  Mask = 0x7FFFFFFE')
    CALL WRITELN('f', ' DosType = 0x46415401  GlobVec = -1  Activate = 1')
    CALL WRITELN('f', '#')
    CALL CLOSE('f')
    CALL shell 'C:Mount' volume': FROM' tmp'.mount'
    IF rcode ~= 0 | ~wait_for(volume':') THEN CALL give_up 'The new boot partition cannot be mounted'
    /* All but the CD's image: it can be bigger than the partition, and is not needed to start. */
    CALL shell 'C:Copy M68K:~(#?.ISO) ' || volume': ALL CLONE QUIET'
    IF rcode ~= 0 THEN CALL give_up 'The boot files could not be copied'
    CALL same 'M68K:', volume':', '~(#?.ISO)'

    CALL shell 'C:Wait 5'         /* the file system writes back */

    PARSE VALUE run('DEV='dev':'unit 'INFO') WITH 'MBR2' kind (lf)
    IF INDEX(kind, 'Emu68') = 0 THEN CALL give_up 'The Amiga partition is not there after making it'
    /* What HDToolBox and AmiPart find it by after a restart (docs/virtual-drives.md). */
    SELECT
        WHEN dev = 'nvme.device' THEN drive = 'nvmevd.device unit' unit * 10
        WHEN dev = 'usbscsi.device' THEN drive = 'usbscsivd.device unit' unit * 10
        OTHERWISE drive = dev 'unit' unit + 1
    END
    CALL say_env 'Drive', drive
    RETURN

/* ---- tools ---- */

/* All files of one are on the other, each with the same size. */
same: PROCEDURE EXPOSE tmp log rcode lf
    PARSE ARG from, to, pattern
    from_files = files(from, pattern, tmp'.from')
    to_files = files(to, pattern, tmp'.to')
    IF from_files = 0 | from_files ~= to_files THEN CALL give_up 'Not all files arrived on' to '('from_files',' to_files')'
    CALL OPEN('a', tmp'.from', 'R')
    CALL OPEN('b', tmp'.to', 'R')
    DO from_files
        IF READLN('a') ~= READLN('b') THEN CALL give_up 'A file on' to 'is not as long as the one on' from
    END
    CALL CLOSE('a')
    CALL CLOSE('b')
    RETURN

files: PROCEDURE EXPOSE tmp log rcode lf
    PARSE ARG root, pattern, list
    CALL shell 'C:List >'list'.raw' root 'P='pattern 'FILES ALL LFORMAT "%N %L"'
    IF rcode ~= 0 THEN RETURN 0
    CALL shell 'C:Sort' list'.raw' list
    IF rcode ~= 0 | ~OPEN('l', list, 'R') THEN RETURN 0
    n = 0
    DO UNTIL EOF('l')
        IF READLN('l') ~= '' THEN n = n + 1
    END
    CALL CLOSE('l')
    RETURN n

/* AmiPart's answer; rcode is its return code. */
run:
    PARSE ARG command
    CALL DELETE(tmp'.out')
    ADDRESS COMMAND amipart '>'tmp'.out' command
    rcode = RC
    output = ''
    IF OPEN('o', tmp'.out', 'R') THEN DO
        DO UNTIL EOF('o')
            output = output || READCH('o', 32000)
        END
        CALL CLOSE('o')
    END
    CALL note 'AmiPart' command lf || output || 'returned' rcode
    RETURN output

amiga:
    PARSE ARG command, doing
    CALL run command
    IF rcode ~= 0 THEN CALL give_up doing 'failed: AmiPart returned' rcode
    RETURN

shell:
    PARSE ARG command
    ADDRESS COMMAND command
    rcode = RC
    CALL note command lf'returned' rcode
    RETURN

wait_for: PROCEDURE EXPOSE rcode log lf
    PARSE ARG place
    DO 15
        IF EXISTS(place) THEN RETURN 1
        ADDRESS COMMAND 'C:Wait 1'
    END
    RETURN 0

needs:
    PARSE ARG file
    IF ~EXISTS(file) THEN CALL give_up file 'is not there'
    RETURN

note: PROCEDURE EXPOSE log lf
    PARSE ARG text
    IF EXISTS(log) THEN ok = OPEN('n', log, 'A')
    ELSE ok = OPEN('n', log, 'W')
    IF ok THEN DO
        CALL WRITELN('n', text)
        CALL CLOSE('n')
    END
    RETURN

say_env: PROCEDURE
    PARSE ARG name, value
    IF OPEN('e', 'ENV:M68KI_'name, 'W') THEN DO
        CALL WRITECH('e', value)
        CALL CLOSE('e')
    END
    RETURN

give_up:
    PARSE ARG reason
    CALL note 'GIVING UP:' reason
    CALL say_env 'Result', reason
    EXIT 10
