*-----------------------------------------------------------------------------
* hostblk-diagrom.s -- the hostblk card's DiagArea boot ROM, hostblk.device
* exec device driver, and RDB boot-partition mounter.
*
* MIT License. Copyright (c) 2026 the m68k Machine project. See ../LICENSE.
*
* Scope, this increment: a struct Resident with deferred rt_Init (the
* DiagArea mechanism proved in the previous increment stays exactly as it
* was -- DiagEntry still just proves the board is reachable and marks the
* RAM copy); hostblk.device implementing OpenDevice/CloseDevice/BeginIO/
* AbortIO plus CMD_READ/CMD_WRITE/CMD_UPDATE/TD_GETGEOMETRY/TD_CHANGENUM/
* TD_CHANGESTATE/TD_PROTSTATUS/TD_READ64/TD_WRITE64/TD_FORMAT/TD_FORMAT64/
* NSCMD_TD_READ64/NSCMD_TD_WRITE64/NSCMD_TD_FORMAT64/NSCMD_DEVICEQUERY;
* asynchronous completion via an INT2 interrupt server draining the
* completion queue (docs/hostblk-protocol.md section 5) and self-limiting
* against SUBMIT_CAPACITY (section 8) with a pending-request list rather
* than ever over-submitting; and an RDB partition mounter run from
* rt_Init that calls expansion.library's MakeDosNode/AddBootNode per
* partition, with the file system that the RDB has for it, if any (PFS3,
* SFS). NOT implemented: HD_SCSICMD direct-SCSI CDBs,
* TD_ADDCHANGEINT/TD_EJECT.
*
* Assembled with vasm (Motorola syntax) to a flat binary; see
* ../../scripts/build-hostblk-rom.sh. Two different addressing regimes
* meet in this one file, and each routine's header says which applies:
*
*   - The DiagArea (DiagStart..EndCopy below) is *copied* by
*     expansion.library to a RAM address chosen at boot time (RKRM 3rd
*     ed. "Expansion Library", "Events At DIAG Time"), so anything in it
*     that holds its own address (the Resident's rt_MatchTag/rt_EndSkip/
*     rt_Name/rt_IdString, which point back into itself) needs a runtime
*     patch -- DiagEntry does this, exactly as the previous increment's
*     header already explained for the (then absolute-pointer-free)
*     DiagArea alone.
*
*   - Everything after EndCopy executes *in place*, straight off this
*     board's own AUTOCONFIG bus window -- an AutoConfig board's window is
*     ordinary bus-addressable memory the CPU reads code from directly,
*     the same way it would from an actual ROM chip; nothing there is
*     ever copied anywhere. So it needs no patching at all and uses
*     ordinary compiler-grade PC-relative addressing (bra.w, lea
*     label(pc)) freely -- vasm resolves every such displacement at
*     assemble time, all labels are in this one file, and there is
*     nothing here resembling the cross-object-file `.short symA-symB`
*     trap `~/src/external/Copperline`'s guest/copperhf/entry.s and
*     guest/services/entry.s warn about (that trap is specific to linking
*     separately-assembled/compiled object files under gcc -mpcrel; a
*     single vasm -Fbin source file never hits it -- read for
*     understanding, not copied). One consequence: rt_Init's *target*
*     lives here, in the always-mapped board window, not in the DiagArea
*     RAM copy, so DiagEntry patches rt_Init with the *board base* (a0),
*     not the diag copy address (a2) -- see DiagEntry below.
*
*   Because this file's own DiagStart label sits at this board's ROM_BASE
*   offset (crates/machine-core/src/hostblk.rs) within the AUTOCONFIG
*   window, `lea DiagStart(pc),a0` from *any* routine below computes
*   (board base + ROM_BASE) at runtime -- `suba.l #HB_ROM_BASE,a0` from
*   there recovers the board base, i.e. the register file, with no
*   GetCurrentBinding()/ConfigDev search needed to find it (contrast
*   copperhf's device.c, which does need that search -- its register
*   window and ROM apparently are not both reachable this way). This
*   file still calls GetCurrentBinding() once, in resident_init, but only
*   for the ConfigDev pointer AddBootNode's own INPUTS require.
*
* Register access convention: every hostblk register (docs/hostblk-
* protocol.md section 4) is read and written with a plain `move.l`
* addressing the register's base offset directly, for byte-wide
* registers too. crates/machine-core/src/hostblk.rs's bus routing
* decomposes any CPU access into per-byte `read`/`write` calls in
* address order, and a byte register's three high lanes are defined as
* discarded-on-write/zero-on-read (section 4: "one hot byte per slot"),
* so a `move.l` naturally writes the reserved lanes harmlessly and ends
* with the low-order byte -- for DOORBELL, exactly the byte section 4
* says submits the doorbell. The previous increment's DiagEntry already
* proved this pattern against VERSION.
*
* Struct layout and register-convention sources, cited at each site
* below (not repeated in every equ block that draws on the same file):
*   - libraries/configregs.h, libraries/configvars.h (NDK 3.2): DiagArea,
*     ConfigDev, ExpansionRom.
*   - exec/resident.h, exec/nodes.h, exec/libraries.h, exec/devices.h,
*     exec/ports.h, exec/lists.h, exec/io.h, exec/interrupts.h,
*     exec/memory.h, hardware/intbits.h (NDK 3.2): Resident, Node,
*     Library/Device, Message/MsgPort, List/MinList, IORequest/IOStdReq,
*     Interrupt, MEMF_*/NT_* constants, INTB_PORTS (this board's INT2).
*   - devices/trackdisk.h, devices/newstyle.h (NDK 3.2): TD_*/NSCMD_*
*     command numbers, struct DriveGeometry, struct NSDeviceQueryResult.
*   - devices/hardblocks.h (NDK 3.2): RigidDiskBlock/PartitionBlock, the
*     on-disk RDB structures this file's mounter walks.
*   - dos/filehandler.h (NDK 3.2): DosEnvec, FileSysStartupMsg,
*     DeviceNode -- the structures MakeDosNode builds.
*   - Autodocs/expansion.doc (NDK 3.2): MakeDosNode's parameter-packet
*     shape, AddBootNode/GetCurrentBinding's register conventions.
*   - Autodocs/exec.doc (NDK 3.2): InitResident's non-AUTOINIT rt_Init
*     calling convention (D0=0, A0=segList, A6=ExecBase, D0 result =
*     device base or NULL), MakeLibrary's register conventions, the
*     device Open/Close/BeginIO/AbortIO calling convention (A6=device
*     base, A1=IORequest -- exec/io.h's own BEGINIO/ABORTIO macros show
*     this for BeginIO/AbortIO; Open/Close follow the same A1=IORequest
*     shape universally across every shipped Amiga device).
*   - Amiga ROM Kernel Reference Manual, 3rd ed. (1991), "Expansion
*     Library" chapter, "Events At DIAG Time": the RAM-copy precondition
*     on da_BootPoint (unchanged from the previous increment).
*   - ~/src/external/Copperline's guest/copperhf/ (GPL-3, read for
*     understanding only, nothing copied): the closest existing working
*     example of this exact shape (DiagArea + deferred-init Resident +
*     exec device + RDB mounter for a doorbell-style card). Its
*     README.md documents the ordering constraint this file also follows
*     -- mount partitions and AddBootNode them *before* AddIntServer
*     enables interrupt-driven completion, so the mounter's own
*     synchronous doorbell/completion polling (see chb_mount_all below)
*     never races a completion the interrupt handler would otherwise
*     drain first.
*-----------------------------------------------------------------------------

* ============================================================================
* hostblk register offsets (docs/hostblk-protocol.md section 4;
* crates/machine-core/src/hostblk.rs's `reg` module)
* ============================================================================
HB_UNIT_SELECT        equ     $00     ; W  byte
HB_UNIT_PRESENT        equ     $04     ; R  byte
HB_UNIT_WRITE_PROTECT   equ     $08     ; R  byte
HB_UNIT_CHANGE_COUNT    equ     $0c     ; R  u32
HB_UNIT_SECTORS_HI      equ     $10     ; R  u32
HB_UNIT_SECTORS_LO      equ     $14     ; R  u32
HB_DOORBELL             equ     $18     ; W  u32
HB_SUBMIT_OVERFLOW      equ     $1c     ; R  u32
HB_COMPLETION_PTR       equ     $20     ; R  u32
HB_COMPLETION_ERROR     equ     $24     ; R  byte
HB_COMPLETION_ACTUAL    equ     $28     ; R  u32
HB_COMPLETION_ADVANCE   equ     $2c     ; W  byte
HB_COMPLETION_COUNT     equ     $30     ; R  u32
HB_INT_ENABLE           equ     $34     ; RW byte
HB_SUBMIT_CAPACITY      equ     $38     ; R  u32 -- read it, never hardcode
HB_VERSION              equ     $3c     ; R  u32
HB_UNIT_BLOCK_BYTES     equ     $40     ; R  u32, 512 or 2048 (a CD); 0 from
                                        ; a host that is older than this

* Descriptor command codes and completion error codes (protocol section 3
* and section 6; hostblk.rs's `cmd`/`error` modules).
HB_CMD_READ             equ     1
HB_CMD_WRITE            equ     2
HB_CMD_FLUSH            equ     3

HB_ERR_OK               equ     0
HB_ERR_BAD_UNIT         equ     1
HB_ERR_WRITE_PROTECTED  equ     2
HB_ERR_INVALID_COMMAND  equ     3
HB_ERR_INVALID_LENGTH   equ     4
HB_ERR_MISALIGNED       equ     5
HB_ERR_OUT_OF_RANGE     equ     6
HB_ERR_BAD_ADDRESS      equ     7
HB_ERR_IO_ERROR         equ     8

* 20-byte descriptor layout (protocol section 3), written by the driver,
* never by the host.
DESC_COMMAND    equ     0       ; byte
DESC_UNIT       equ     1       ; byte
* DESC_RESERVED at 2, 2 bytes, must be zero -- no symbol needed, never
* written explicitly (the slot pool is AllocMem'd with MEMF_CLEAR).
DESC_LENGTH     equ     4       ; u32
DESC_OFFSET     equ     8       ; u64 (big-endian: hi at +8, lo at +12)
DESC_BUFFER     equ     16      ; u32
DESC_SIZE       equ     20

* crates/machine-core/src/hostblk.rs: `pub const ROM_BASE: u32 = 0x1000;`
* -- where DIAG_ROM (this file, assembled) is mapped in the board's own
* AUTOCONFIG window. See the file header for how routines below use this
* to recover the board base from their own PC.
HB_ROM_BASE     equ     $1000

* ============================================================================
* AmigaOS structure offsets, hand-derived from the NDK 3.2 C headers cited
* in the file header (this project's convention, matching the previous
* increment and device_layout.h's CHF_DEV_BOARDBASE_OFFSET comment in
* Copperline -- vasm has no C struct-layout support, so every offset here
* is a citation, not a guess).
* ============================================================================

* exec/nodes.h: struct Node (14 bytes) -- ln_Succ.l ln_Pred.l ln_Type.b
* ln_Pri.b ln_Name.l.
LN_TYPE         equ     8
LN_NAME         equ     10
NODE_SIZE       equ     14

NT_INTERRUPT    equ     2
NT_DEVICE       equ     3
NT_MESSAGE      equ     5       ; exec/nodes.h -- see dev_beginio for why
                                ; this driver writes it

* exec/libraries.h: struct Library (34 bytes) -- struct Node lib_Node(14),
* UBYTE lib_Flags, UBYTE lib_pad, UWORD lib_NegSize, UWORD lib_PosSize,
* UWORD lib_Version, UWORD lib_Revision, APTR lib_IdString, ULONG
* lib_Sum, UWORD lib_OpenCnt. exec/devices.h: struct Device is exactly
* struct Library, no extra fields -- so LIB_SIZE below is also this
* device's own base-structure size before its private data starts.
LIB_FLAGS       equ     14
LIB_VERSION     equ     20
LIB_REVISION    equ     22
LIB_IDSTRING    equ     24
LIB_OPENCNT     equ     32
LIB_SIZE        equ     34

LIBF_DELEXP     equ     (1<<3)

* exec/resident.h: struct Resident (26 bytes) -- UWORD rt_MatchWord,
* APTR rt_MatchTag, APTR rt_EndSkip, UBYTE rt_Flags, UBYTE rt_Version,
* UBYTE rt_Type, BYTE rt_Pri, char *rt_Name, char *rt_IdString,
* APTR rt_Init.
RT_MATCHWORD    equ     0
RT_MATCHTAG     equ     2
RT_ENDSKIP      equ     6
RT_FLAGS        equ     10
RT_VERSION      equ     11
RT_TYPE         equ     12
RT_PRI          equ     13
RT_NAME         equ     14
RT_IDSTRING     equ     18
RT_INIT         equ     22
RT_SIZE         equ     26

RTC_MATCHWORD   equ     $4afc
RTF_COLDSTART   equ     1

* exec/ports.h: struct Message (20 bytes) -- struct Node mn_Node(14),
* struct MsgPort *mn_ReplyPort, UWORD mn_Length. struct MsgPort (34
* bytes) -- struct Node mp_Node(14), UBYTE mp_Flags, UBYTE mp_SigBit,
* void *mp_SigTask, struct List mp_MsgList(14).
MN_SIZE         equ     20

* exec/lists.h: struct List (14 bytes) -- Node* lh_Head, Node* lh_Tail,
* Node* lh_TailPred, UBYTE lh_Type, UBYTE l_pad.
LH_HEAD         equ     0
LH_TAIL         equ     4
LH_TAILPRED     equ     8
LIST_SIZE       equ     14

* exec/io.h: struct IORequest (32 bytes, = MN_SIZE + APTR io_Device +
* APTR io_Unit + UWORD io_Command + UBYTE io_Flags + BYTE io_Error).
* struct IOStdReq extends it (48 bytes total) with ULONG io_Actual,
* ULONG io_Length, APTR io_Data, ULONG io_Offset -- io.i's own IO_*
* offsets (transcribed by hand from the same header, since vasm cannot
* consume Include_I's STRUCTURE-macro form directly).
IO_DEVICE       equ     20
IO_UNIT         equ     24
IO_COMMAND      equ     28
IO_FLAGS        equ     30
IO_ERROR        equ     31
IO_ACTUAL       equ     32
IO_LENGTH       equ     36
IO_DATA         equ     40
IO_OFFSET       equ     44
IOSTD_SIZE      equ     48

IOB_QUICK       equ     0

* exec/io.h, devices/trackdisk.h, devices/newstyle.h: device command
* numbers this driver implements.
CMD_RESET       equ     1
CMD_READ        equ     2
CMD_WRITE       equ     3
CMD_UPDATE      equ     4
CMD_CLEAR       equ     5
CMD_FLUSH       equ     8
TD_FORMAT       equ     (CMD_FLUSH+1+2)         ; CMD_NONSTD(9)+2 = 11
TD_CHANGENUM    equ     (CMD_FLUSH+1+4)         ; CMD_NONSTD(9)+4 = 13
TD_CHANGESTATE  equ     (CMD_FLUSH+1+5)         ; 14
TD_PROTSTATUS   equ     (CMD_FLUSH+1+6)         ; 15
TD_GETGEOMETRY  equ     (CMD_FLUSH+1+13)        ; 22
TD_READ64       equ     (CMD_FLUSH+1+15)        ; 24
TD_WRITE64      equ     (CMD_FLUSH+1+16)        ; 25
TD_FORMAT64     equ     (CMD_FLUSH+1+18)        ; 27
NSCMD_DEVICEQUERY equ   $4000
NSCMD_TD_READ64 equ     $c000
NSCMD_TD_WRITE64 equ    $c001
NSCMD_TD_FORMAT64 equ   $c003

* exec/errors.h, devices/trackdisk.h: io_Error values this driver
* returns, mapped from hostblk's own completion error codes (protocol
* section 6) by hb_err_table below.
IOERR_OPENFAIL  equ     -1
IOERR_ABORTED   equ     -2
IOERR_NOCMD     equ     -3
IOERR_BADLENGTH equ     -4
IOERR_BADADDRESS equ    -5
TDERR_NotSpecified equ  20
TDERR_WriteProt equ     28
TDERR_SeekError equ     30
TDERR_BadUnitNum equ    32

* devices/trackdisk.h: struct DriveGeometry (32 bytes).
DG_SECTORSIZE   equ     0
DG_TOTALSECTORS equ     4
DG_CYLINDERS    equ     8
DG_CYLSECTORS   equ     12
DG_HEADS        equ     16
DG_TRACKSECTORS equ     20
DG_BUFMEMTYPE   equ     24
DG_DEVICETYPE   equ     28
DG_FLAGS        equ     29
DG_SIZE         equ     32
DG_DIRECT_ACCESS equ    0
DG_CDROM        equ     5

* devices/newstyle.h: struct NSDeviceQueryResult (20 bytes read-only
* part used here).
NSDQR_FORMAT    equ     0
NSDQR_SIZEAVAIL equ     4
NSDQR_DEVTYPE   equ     8
NSDQR_DEVSUBTYPE equ    10
NSDQR_SUPPORTED equ     12
NSDQR_SIZE      equ     16      ; devices/newstyle.h: ULONG DevQueryFormat +
                                ; ULONG SizeAvailable + UWORD DeviceType +
                                ; UWORD DeviceSubType + APTR
                                ; SupportedCommands = 16, not 20. Was 20,
                                ; which over-claimed both nsdqr_SizeAvailable
                                ; and io_Actual by four bytes; devsoak
                                ; rejected the reply as malformed and fell
                                ; back to the 32-bit CMD dialect only, so
                                ; TD64/NSD went untested despite being
                                ; implemented.
NSDEVTYPE_TRACKDISK equ 5

* exec/interrupts.h: struct Interrupt (22 bytes) -- struct Node
* is_Node(14), APTR is_Data, VOID (*is_Code)().
IS_DATA         equ     14
IS_CODE         equ     18
INTERRUPT_SIZE  equ     22

* hardware/intbits.h: this board's INT2 is the CPU-level-2 "PORTS"
* server chain -- INTB_PORTS, not a raw CPU interrupt level (AddIntServer
* takes an exec server-chain index, exec/interrupts.h/hardware/
* intbits.h).
INTB_PORTS      equ     3

* exec/memory.h.
MEMF_PUBLIC     equ     (1<<0)
MEMF_CHIP       equ     (1<<1)
MEMF_FAST       equ     (1<<2)
MEMF_CLEAR      equ     (1<<16)

* libraries/configvars.h: struct ConfigDev -- struct Node cd_Node(14),
* UBYTE cd_Flags, UBYTE cd_Pad, struct ExpansionRom cd_Rom(16),
* APTR cd_BoardAddr, ULONG cd_BoardSize, ... . Only cd_BoardAddr is used
* below (to sanity-confirm the PC-relative board-base recovery in
* resident_init).
CD_BOARDADDR    equ     32

* Autodocs/expansion.doc: struct CurrentBinding -- ConfigDev *
* cb_ConfigDev, STRPTR cb_FileName, STRPTR cb_ProductString,
* STRPTR *cb_ToolTypes. GetCurrentBinding(cb, sizeof(cb)) fills as many
* leading fields as fit; only cb_ConfigDev (the first) is used here.
CB_CONFIGDEV    equ     0
CB_SIZE         equ     16

* devices/hardblocks.h: struct RigidDiskBlock (fields used here only --
* the full struct is far larger; every field this mounter reads is
* listed with its real offset, computed by hand-summing the header's
* field list up to that point).
RDB_ID                  equ     0
RDB_PARTITIONLIST        equ     28
RDB_FILESYSHEADERLIST    equ     32
IDNAME_RIGIDDISK         equ     $5244534b       ; 'RDSK'
RDB_LOCATION_LIMIT       equ     16

* devices/hardblocks.h: struct PartitionBlock.
* Offsets by hand-summing the header's fields: pb_ID(0) pb_SummedLongs(4)
* pb_ChkSum(8) pb_HostID(12) pb_Next(16) pb_Flags(20) pb_Reserved1[2](24)
* pb_DevFlags(32) pb_DriveName[32](36) pb_Reserved2[15](68)
* pb_Environment[20](128).
PB_ID           equ     0
PB_NEXT         equ     16
PB_FLAGS        equ     20
PB_DRIVENAME    equ     36      ; NOT 32 -- 32 is pb_DevFlags ("preferred
                                 ; flags for OpenDevice", a ULONG whose
                                 ; high byte is 0), which an earlier
                                 ; increment misread as the name's BSTR
                                 ; length byte, silently synthesizing
                                 ; "HB0" for every partition
PB_ENVIRONMENT  equ     128
IDNAME_PARTITION equ    $50415254       ; 'PART'
PBFB_BOOTABLE   equ     0
PBFF_NOMOUNT    equ     2

* devices/hardblocks.h: struct FileSysHeaderBlock, and LoadSegBlock, one of
* the blocks that hold the file system itself. From fhb_DosType to
* fhb_GlobalVec it is the same as FileSysEntry from fse_DosType on, but for
* the first LoadSegBlock's number in place of the BPTR to the segments.
RB_SUMMEDLONGS  equ     4       ; the same in every kind of these blocks
FHB_NEXT        equ     16
FHB_DOSTYPE     equ     32
IDNAME_FILESYSHEADER equ $46534844      ; 'FSHD'
LSB_NEXT        equ     16
LSB_LOADDATA    equ     20
IDNAME_LOADSEG  equ     $4c534547       ; 'LSEG'
MAX_FSHD        equ     32      ; a chain that is longer goes in a circle
MAX_LSEG        equ     8192    ; 4 MB, likewise

* dos/doshunks.h.
HUNK_NAME       equ     $3e8
HUNK_CODE       equ     $3e9
HUNK_DATA       equ     $3ea
HUNK_BSS        equ     $3eb
HUNK_RELOC32    equ     $3ec
HUNK_SYMBOL     equ     $3f0
HUNK_DEBUG      equ     $3f1
HUNK_END        equ     $3f2
HUNK_HEADER     equ     $3f3
HUNK_DREL32     equ     $3f7    ; RELOC32SHORT, by its number in V37
HUNK_RELOC32SHORT equ   $3fc
HUNKF_CHIP      equ     30      ; bits of a size in the header
HUNKF_FAST      equ     31
MAX_HUNK_LONGS  equ     $400000 ; 16 MB

* dos/filehandler.h: struct DosEnvec index numbers (longwords, matching
* struct PartitionBlock's pb_Environment array one-for-one -- the RDB's
* own documented convention, hardblocks.h's own comment on
* pb_Environment: "environment vector for this partition").
DE_TABLESIZE    equ     0
DE_BOOTPRI      equ     15
DE_DOSTYPE      equ     16

* dos/filehandler.h: MakeDosNode's parameter-packet longword indices
* (Autodocs/expansion.doc's INPUTS list).
PP_DOSNAME      equ     0
PP_DEVNAME      equ     4
PP_UNIT         equ     8
PP_FLAGS        equ     12
PP_ENV          equ     16      ; longword 4 (env table size) onward

* struct FileSysResource and FileSysEntry (NDK resources/filesysres.h), and
* struct DeviceNode (dos/filehandler.h).
CD_BLOCK        equ     2048
CD_ENV_LONGS    equ     DE_DOSTYPE+1
CD_BOOTPRI      equ     2       ; before a hard disk's usual 0: whoever puts an
                                ; installation CD in wants it. A floppy's 5 wins.
NO_BOOTPRI      equ     -128    ; never booted from
ID_CD01         equ     $43443031       ; 'CD01'
ID_DOS          equ     $444f5300       ; 'DOS\0'
DE_HIGHCYL      equ     10
FSR_ENTRIES     equ     18
FSE_DOSTYPE     equ     14
FSE_VERSION     equ     18
FSE_PATCHFLAGS  equ     22
FSE_TYPE        equ     26
FSE_PATCHES     equ     9
FSE_SEGLIST     equ     54
FSE_SIZE        equ     62
FSE_COPIED      equ     (FSE_SIZE-FSE_DOSTYPE)/4
DN_TYPE         equ     4

* This device's own private data, appended after the standard Device
* (struct Library) fields MakeLibrary allocates -- offsets past LIB_SIZE
* are this file's own layout, not an OS structure, so no citation beyond
* "chosen here".
DEV_SYSBASE     equ     LIB_SIZE                ; APTR ExecBase
DEV_BOARDBASE   equ     DEV_SYSBASE+4           ; APTR, register file base
DEV_EXPBASE     equ     DEV_BOARDBASE+4         ; APTR, expansion.library base
                                                 ; (opened once in resident_init,
                                                 ; never closed -- see its comment)
DEV_CONFIGDEV   equ     DEV_EXPBASE+4           ; APTR, this board's ConfigDev,
                                                 ; from GetCurrentBinding -- kept
                                                 ; only for AddBootNode's INPUTS
DEV_CAPACITY    equ     DEV_CONFIGDEV+4         ; ULONG, cached SUBMIT_CAPACITY
DEV_OUTSTANDING equ     DEV_CAPACITY+4          ; ULONG, slots currently in flight
DEV_SLOTBASE    equ     DEV_OUTSTANDING+4       ; APTR, DEV_CAPACITY*SLOT_SIZE pool
DEV_PENDING     equ     DEV_SLOTBASE+4          ; struct List (14), IORequests
                                                 ; waiting for a free slot
DEV_INT         equ     DEV_PENDING+LIST_SIZE   ; struct Interrupt (22),
                                                 ; embedded here rather than
                                                 ; AllocMem'd separately --
                                                 ; AddIntServer links it in
                                                 ; place, so it must live as
                                                 ; long as the device does,
                                                 ; which this struct already
                                                 ; does by construction
DEV_OPENCALLS   equ     DEV_INT+INTERRUPT_SIZE  ; ULONG, diagnostic: every
                                                 ; dev_open *attempt* (before
                                                 ; any validation), so
                                                 ; --inspect can distinguish
                                                 ; "OpenDevice never called"
                                                 ; from "called and rejected"
DEV_SIZE        equ     DEV_OPENCALLS+4

* One submission slot: a 20-byte descriptor plus the 4-byte pointer to
* the IORequest that owns it (0 = slot free). The descriptor's own
* address (SLOT_DESC offset 0) is exactly what gets written to
* HB_DOORBELL and later read back from HB_COMPLETION_PTR, so a slot's
* address IS its descriptor's address -- no separate translation table.
SLOT_DESC       equ     0
SLOT_OWNER      equ     DESC_SIZE
SLOT_SIZE       equ     SLOT_OWNER+4

* ============================================================================
* exec.library / expansion.library LVOs (Include_I/lvo/exec_lib.i,
* Include_I/lvo/expansion_lib.i -- transcribed by hand for the same
* reason the struct offsets above are; vasm never reads those files, but
* the numbers are exactly theirs, not independently derived).
* ============================================================================
_LVODisable     equ     -120
_LVORawPutChar  equ     -516
_LVOEnable      equ     -126
_LVOAddIntServer equ    -168
_LVOAllocMem    equ     -198
_LVOFreeMem     equ     -210
_LVOReplyMsg    equ     -378
_LVOAddDevice   equ     -432
_LVOAddTail     equ     -246
_LVORemove      equ     -252
_LVORemHead     equ     -258
_LVOAddHead     equ     -240
_LVOCacheClearU equ     -636    ; V37

_LVOAddBootNode equ     -36
_LVOGetCurrentBinding equ -138
_LVOMakeDosNode equ     -144

_LVOMakeLibrary equ     -84
_LVOFindResident equ    -96
_LVOForbid      equ     -132
_LVOPermit      equ     -138
_LVOOpenResource equ    -498
_LVOInitResident equ    -102
_LVOOpenLibrary equ     -552

* ---- libraries/configregs.h: struct DiagArea's da_Config bit layout ------
* da_Config's two independent bitfields (configregs.h: DAC_BUSWIDTH mask
* $C0, DAC_BOOTTIME mask $30). Unchanged from the previous increment.
DAC_WORDWIDE    equ     $80
DAC_CONFIGTIME  equ     $10

*-----------------------------------------------------------------------------
* struct DiagArea (configregs.h): UBYTE da_Config, UBYTE da_Flags,
* UWORD da_Size, UWORD da_DiagPoint, UWORD da_BootPoint, UWORD da_Name,
* UWORD da_Reserved01, UWORD da_Reserved02 -- 14 bytes. da_DiagPoint/
* da_BootPoint/da_Name are word offsets from DiagStart, computed as label
* differences.
*
* This increment extends da_Size (the "OtherData" RKRM's worked example
* describes) to also cover a struct Resident and its two name strings,
* right after the diagnostic marker the previous increment already used
* -- DiagMarker's own offset (14, right after the 14-byte DiagArea
* header) is unchanged and still asserted by hostblk.rs's own tests, so
* nothing here may move it.
*-----------------------------------------------------------------------------
DiagStart:
        dc.b    DAC_WORDWIDE+DAC_CONFIGTIME  ; da_Config
        dc.b    0                       ; da_Flags -- none defined, must be 0
        dc.w    EndCopy-DiagStart       ; da_Size: bytes copied into RAM
        dc.w    DiagEntry-DiagStart     ; da_DiagPoint
        dc.w    BootEntry-DiagStart     ; da_BootPoint (see DAC_CONFIGTIME,
                                         ; previous increment's header)
        dc.w    0                       ; da_Name: no identifier string yet
        dc.w    0                       ; da_Reserved01 -- must be zero
        dc.w    0                       ; da_Reserved02 -- must be zero

* Diagnostic scratch cell: DiagEntry writes the VERSION register's value
* here so a host-side inspector can confirm DiagEntry ran (previous
* increment's mechanism, unchanged).
DiagMarker:
        dc.l    0

* Diagnostic scratch cell #2 (offset 18 in the RAM copy): BootEntry
* counts its own invocations here, so a host-side inspector can answer
* "does this Kickstart's strap actually call da_BootPoint?" with guest
* evidence instead of folklore (copperhf's entry.s asserts V36+ never
* calls it; nothing in this project had ever tested that).
BootMarker:
        dc.l    0

*-----------------------------------------------------------------------------
* DiagEntry -- da_DiagPoint. Calling convention (configregs.h; previous
* increment's header quotes it in full): A0=board base, A2=RAM copy base.
* Return D0 non-zero to keep the RAM copy (required: both the VERSION
* proof-of-life marker and the Resident struct below need to live in it
* permanently). This code must itself be *inside* da_Size -- da_DiagPoint
* is an offset Kickstart adds to the RAM copy's own address, not this
* ROM's, so DiagEntry has to physically be part of what gets copied
* (hence it comes before EndCopy, right after the marker, exactly where
* the previous increment already had it -- only BootEntry and the
* Resident struct/strings after it are new).
*-----------------------------------------------------------------------------
DiagEntry:
        move.l  HB_VERSION(a0),d0      ; read hostblk's own VERSION register
        move.l  d0,(DiagMarker-DiagStart)(a2)  ; previous increment's proof
                                                ; DiagEntry actually ran
        move.l  a2,d0
        add.l   d0,(RtMatchTag-DiagStart)(a2)
        add.l   d0,(RtEndSkip-DiagStart)(a2)
        add.l   d0,(RtName-DiagStart)(a2)
        add.l   d0,(RtIdString-DiagStart)(a2)
        move.l  a0,d0                   ; rt_Init: board base + ROM_BASE (code
        add.l   #HB_ROM_BASE,d0         ; lives in the mapped window at
        add.l   d0,(RtInitField-DiagStart)(a2)  ; boardbase+ROM_BASE, not at
                                         ; boardbase+0 like the registers --
                                         ; see struct Resident comment below)
        moveq   #1,d0
        rts

*-----------------------------------------------------------------------------
* BootEntry -- da_BootPoint. NOT a placeholder: this Kickstart's (3.2.2,
* V47) strap really does call it, and it is the node's *entire* boot
* attempt. An earlier increment left this a bare RTS on the belief that
* "V36+ never calls da_BootPoint at all -- AddBootNode suffices"
* (copperhf's entry.s asserts the same); BootMarker below disproved that
* with guest evidence (--inspect read it back as 1 after a boot), and
* disassembly of this ROM's own strap module (strap 47.2, code at
* $FC746E/$FC769C) shows the exact gate: for every non-floppy BootNode
* whose bn_Node.ln_Name ConfigDev has ERTF_DIAGVALID set, a non-zero
* diag-copy address in er_Reserved0c, and DAC_CONFIGTIME in the copied
* da_Config, strap (1) moves that BootNode to MountList's head, (2)
* pushes the ConfigDev on the stack C-style and calls da_BootPoint with
* A6=ExecBase (A5=ExpansionBase live too -- strap sets EBB_SILENTSTART
* on it first), then (3) if it *returns*, re-Enqueues the node and moves
* on. A bare RTS therefore made every hostblk boot fail silently, with
* the device never opened -- exactly the "DOS never reads a single
* block" symptom.
*
* The implementation is the RKRM 3rd ed. autoboot convention (Appendix,
* A2091-style boot ROMs; "Expansion Library" chapter): find dos.library's
* Resident and call its rt_Init -- DOS then takes over the machine and
* boots from MountList's head node, which strap just made ours. On
* success that call never returns; if it does (or dos.library is
* missing), fall through to RTS and let strap try the next node.
*-----------------------------------------------------------------------------
BootEntry:
        move.l  a0,-(sp)
        lea     BootMarker(pc),a0        ; both labels live in the RAM copy,
        addq.l  #1,(a0)                   ; so the pc-relative displacement
        move.l  (sp)+,a0                  ; survives the copy unchanged --
                                           ; kept as a permanent diagnostic:
                                           ; --inspect reports this cell as
                                           ; "da_BootPoint call count"
        lea     DosResName(pc),a1
        jsr     _LVOFindResident(a6)     ; A1=name (exec.doc FindResident)
        tst.l   d0
        beq.s   .no_dos
        move.l  d0,a1
        moveq   #0,d1                    ; segList = NULL: ROM module.
        jsr     _LVOInitResident(a6)     ; NOT a raw jsr into rt_Init: exec's
                                          ; InitResident supplies the
                                          ; documented entry conditions
                                          ; (exec.doc: D0=0, A0=segList,
                                          ; A6=ExecBase) -- a first draft
                                          ; jumped rt_Init directly with a
                                          ; stale D0/A0, and DOS came up just
                                          ; far enough to mount the boot
                                          ; volume and then stalled without
                                          ; ever running Startup-Sequence.
                                          ; On success this never returns.
.no_dos:
        rts

*-----------------------------------------------------------------------------
* struct Resident ("Romtag"; exec/resident.h), inside the RAM copy so
* Kickstart's cold-start scan (which walks system memory, not arbitrary
* AutoConfig board space -- see the file header) can find it. rt_Type is
* NT_DEVICE (this board is a device, not a library or DOS handler);
* rt_Flags is RTF_COLDSTART only (not RTF_AUTOINIT: rt_Init here is
* ordinary code, called per InitResident's non-AUTOINIT convention --
* D0=0, A0=segList, A6=ExecBase, D0 result=our device base or NULL --
* not the four-longword MakeLibrary-table shape AUTOINIT expects).
*
* rt_MatchTag/rt_EndSkip/rt_Name/rt_IdString point back into this same
* RAM copy, so DiagEntry patches them with +a2 (the copy's own runtime
* address). rt_Init points into the always-mapped board window instead
* (RtInit, after EndCopy below), so DiagEntry patches it with +a0 (the
* board base DiagPoint was handed) rather than +a2.
*-----------------------------------------------------------------------------
Romtag:
        dc.w    RTC_MATCHWORD                   ; rt_MatchWord
RtMatchTag:
        dc.l    Romtag-DiagStart                ; rt_MatchTag (patched: +a2)
RtEndSkip:
        dc.l    EndCopy-DiagStart                ; rt_EndSkip (patched: +a2)
        dc.b    RTF_COLDSTART                    ; rt_Flags
        dc.b    0                                ; rt_Version
        dc.b    NT_DEVICE                        ; rt_Type
        dc.b    20                               ; rt_Pri
RtName:
        dc.l    DeviceNameString-DiagStart        ; rt_Name (patched: +a2)
RtIdString:
        dc.l    IdString-DiagStart                ; rt_IdString (patched: +a2)
RtInitField:
        dc.l    RtInit-DiagStart                  ; rt_Init (patched: +a0,
                                                    ; see above -- RtInit is
                                                    ; NOT in the RAM copy)

DeviceNameString:
        dc.b    "hostblk.device",0
        even
* Inside the copy region deliberately: BootEntry runs in the RAM copy and
* reaches this PC-relative, so the string must be copied along with it.
DosResName:
        dc.b    "dos.library",0
        even
IdString:
        dc.b    "hostblk.device 1.0 (2026)",0
        even

EndCopy:

*=============================================================================
* Everything below here executes in place, straight off this board's own
* AUTOCONFIG window -- see the file header for why that means ordinary
* PC-relative addressing (no patching) but also why rt_Init was patched
* with (board base + HB_ROM_BASE), not with a2.
*=============================================================================

*-----------------------------------------------------------------------------
* RtInit -- rt_Init, called by InitResident's non-AUTOINIT path
* (Autodocs/exec.doc, "InitResident"): D0=0, A0=segList (NULL for a ROM
* module), A6=ExecBase. Builds hostblk.device with MakeLibrary, wires up
* its own private state (board base, capacity-sized slot pool, pending
* list, embedded Interrupt), mounts every unit's RDB partitions and
* AddBootNode's them (copperhf's README.md: strictly before
* AddIntServer/interrupt-driven completion, so the mounter's own
* synchronous doorbell polling below can never race the interrupt
* handler draining the same completion queue), then finally enables
* INT2 and AddDevice()s it. Returns the device base in D0, or NULL (per
* InitResident's own contract) on any unrecoverable failure.
*-----------------------------------------------------------------------------
RtInit:
        movem.l d2-d7/a2-a6,-(sp)

        lea     DiagStart(pc),a5
        suba.l  #HB_ROM_BASE,a5         ; a5 = board base (file header)

        move.l  HB_VERSION(a5),d0       ; refuse a protocol version we don't
        cmp.l   #1,d0                   ; know (docs/hostblk-protocol.md
        bne     .fail                   ; section 4)

        lea     FuncTable(pc),a0
        suba.l  a1,a1                    ; structure = NULL
        suba.l  a2,a2                    ; init = NULL
        move.l  #DEV_SIZE,d0
        moveq   #0,d1                    ; segList
        jsr     _LVOMakeLibrary(a6)      ; a6 = SysBase throughout (InitResident
        tst.l   d0                       ; handed it to us; every exec LVO
        beq     .fail                    ; below wants it there too)
        move.l  d0,a3                    ; a3 = device base, kept for the rest

        move.l  a6,DEV_SYSBASE(a3)
        move.l  a5,DEV_BOARDBASE(a3)
        clr.l   DEV_EXPBASE(a3)
        clr.l   DEV_CONFIGDEV(a3)

        move.b  #NT_DEVICE,LN_TYPE(a3)
        moveq   #0,d0
        move.b  d0,LN_TYPE+1(a3)         ; ln_Pri = 0
        lea     DevName(pc),a0
        move.l  a0,LN_NAME(a3)
        move.l  #1,d0
        move.w  d0,LIB_VERSION(a3)
        clr.w   LIB_REVISION(a3)
        lea     DevIdString(pc),a0
        move.l  a0,LIB_IDSTRING(a3)
        clr.b   LIB_FLAGS(a3)
        clr.w   LIB_OPENCNT(a3)

        ; Empty-list init for the pending queue (exec/lists.h's own
        ; "two ghost nodes" trick: lh_Head = &lh_Tail, lh_Tail = NULL,
        ; lh_TailPred = &lh_Head -- unchanged by AddTail/RemHead/Remove,
        ; which all already assume exactly this shape).
        lea     DEV_PENDING(a3),a0
        move.l  a0,d0
        addq.l  #4,d0
        move.l  d0,LH_HEAD(a0)
        clr.l   LH_TAIL(a0)
        move.l  a0,LH_TAILPRED(a0)
        clr.b   LH_TAILPRED+4(a0)        ; lh_Type -- unused (NT_UNKNOWN)

        clr.l   DEV_OUTSTANDING(a3)
        clr.l   DEV_OPENCALLS(a3)

        move.l  (HB_SUBMIT_CAPACITY)(a5),d0   ; never hardcode this (protocol
        move.l  d0,DEV_CAPACITY(a3)           ; section 8) -- it sizes the
        tst.l   d0                            ; slot pool below
        beq     .fail                         ; a zero-depth ring can never
                                               ; be used -- treat as fatal
                                               ; rather than silently offering
                                               ; a device that can only ever
                                               ; queue and never submit
        mulu.w  #SLOT_SIZE,d0            ; capacity fits comfortably in a
                                          ; word -- mulu.w's 32-bit result
                                          ; lands back in d0
        move.l  #MEMF_PUBLIC+MEMF_CLEAR,d1  ; MEMF_FAST here would make this
                                          ; device's own construction fail
                                          ; outright on a machine with no
                                          ; fast RAM attached at all --
                                          ; confirmed the hard way (AllocMem
                                          ; returned NULL, RtInit silently
                                          ; bailed, no error anywhere). The
                                          ; protocol only says descriptor/
                                          ; buffer addresses *may* be
                                          ; MEMF_FAST (section 12), never
                                          ; that they must be -- MEMF_PUBLIC
                                          ; is satisfied by whatever memory
                                          ; actually exists.
        jsr     _LVOAllocMem(a6)
        tst.l   d0
        beq     .fail
        move.l  d0,DEV_SLOTBASE(a3)

        ; struct Interrupt (exec/interrupts.h), embedded in the device so
        ; it lives exactly as long as the device does (DEV_INT's own
        ; comment). AddIntServer links it in place -- it is never copied.
        lea     DEV_INT(a3),a0
        move.b  #NT_INTERRUPT,LN_TYPE(a0)
        clr.b   LN_TYPE+1(a0)            ; is_Node.ln_Pri = 0
        lea     DevName(pc),a1
        move.l  a1,LN_NAME(a0)
        move.l  a3,IS_DATA(a0)           ; is_Data = device base -- int_handler
                                          ; re-derives boardbase/sysbase from it
        lea     IntHandler(pc),a1
        move.l  a1,IS_CODE(a0)

        move.b  #NT_DEVICE,LN_TYPE(a3)   ; (LN_TYPE(a3) was already NT_DEVICE
                                          ; from above; re-asserted here only
                                          ; because the Interrupt-struct code
                                          ; just above reused a0 at DEV_INT(a3)
                                          ; -- a3's own lib_Node fields are
                                          ; untouched by that, this line is
                                          ; belt-and-braces, not a fix)

        ; expansion.library: needed for GetCurrentBinding (this board's own
        ; ConfigDev, required by AddBootNode's own INPUTS) and MakeDosNode/
        ; AddBootNode themselves. Opened once and never closed -- it is a
        ; core system library for the life of the machine regardless, so
        ; leaving one open count on it is harmless and simpler than
        ; threading a CloseLibrary through every exit path below.
        lea     ExpName(pc),a1          ; OpenLibrary: A1=libName, D0=version
        moveq   #0,d0                   ; (Include_H/inline/exec_protos.h --
        jsr     _LVOOpenLibrary(a6)     ; NOT A0, unlike most other calls here)
        move.l  d0,DEV_EXPBASE(a3)
        beq     .mount_done              ; no expansion.library -- device
                                          ; still works, just unbootable
                                          ; (AddDevice below still runs)

        move.l  d0,a6                    ; a6 = ExpansionBase for this call
        sub.l   #CB_SIZE,sp
        move.l  sp,a0
        move.l  #CB_SIZE,d0
        jsr     _LVOGetCurrentBinding(a6)
        move.l  (sp),d0                  ; cb_ConfigDev
        add.l   #CB_SIZE,sp
        move.l  DEV_SYSBASE(a3),a6       ; back to SysBase
        move.l  d0,DEV_CONFIGDEV(a3)
        beq     .mount_done              ; no binding -- can't AddBootNode
                                          ; (INPUTS: "Pass a NULL ConfigDev
                                          ; pointer to create a non-bootable
                                          ; node" -- mount_all checks this
                                          ; itself too, this is a fast exit)

        bsr     mount_all
.mount_done:

        move.l  a3,a1
        jsr     _LVOAddDevice(a6)

        move.l  #INTB_PORTS,d0
        lea     DEV_INT(a3),a1
        jsr     _LVOAddIntServer(a6)

        moveq   #1,d0
        move.l  d0,(HB_INT_ENABLE)(a5)   ; only now -- after every unit is
                                          ; mounted -- do completions start
                                          ; arriving through the interrupt
                                          ; path (this file's header, citing
                                          ; copperhf's README.md)

        move.l  a3,d0
        movem.l (sp)+,d2-d7/a2-a6
        rts

.fail:
        moveq   #0,d0
        movem.l (sp)+,d2-d7/a2-a6
        rts

*-----------------------------------------------------------------------------
* MakeLibrary's vector table (Autodocs/exec.doc "MakeLibrary" INPUTS): a
* leading -1 selects word-displacement mode (each entry is a word offset
* from the table's own address, the only form that can be an assemble-
* time constant); the four standard LVOs (Open/Close/Expunge/Reserved)
* come first, exactly like every Amiga library/device, followed by this
* device's own BeginIO/AbortIO. Every entry here is a same-file label
* difference (see file header -- this is a single-object vasm build, so
* there is no cross-object-file `.short symA-symB` hazard to route
* around with trampolines the way copperhf's gcc-linked entry.s must).
*-----------------------------------------------------------------------------
* NO SPACES inside these expressions: vasm's Motorola syntax ends an
* operand at the first blank and silently treats the rest of the line as
* a comment, so `dc.w dev_open - FuncTable` assembles as `dc.w dev_open`
* -- the label's bare section offset -- and MakeLibrary then builds every
* vector pointing FuncTable's own offset *past* the real routine.
* Confirmed by minimal repro against vasm 2.0b, and it was this file's
* actual shipped bug: OpenDevice jumped into the middle of unrelated code
* and hostblk.device could never be opened.
FuncTable:
        dc.w    -1
        dc.w    dev_open-FuncTable
        dc.w    dev_close-FuncTable
        dc.w    dev_expunge-FuncTable
        dc.w    dev_extfunc-FuncTable
        dc.w    dev_beginio-FuncTable
        dc.w    dev_abortio-FuncTable
        dc.w    -1

*-----------------------------------------------------------------------------
* dev_open -- Open vector (LVO -6). Universal Amiga device convention
* (file header): A6=device base, A1=IORequest, D0=unit, D1=flags. Must
* set io_Error and, on failure, io_Device=0 (RKRM); on success it must
* bump lib_OpenCnt itself -- exec does not do this for devices.
*-----------------------------------------------------------------------------
dev_open:
        movem.l d2-d7/a2-a5,-(sp)
        addq.l  #1,DEV_OPENCALLS(a6)     ; diagnostic (DEV_OPENCALLS above)
        cmp.l   #UNIT_COUNT,d0
        bhs     .fail

        move.l  DEV_BOARDBASE(a6),a5
        move.l  d0,d2                    ; the unit, kept for .checked
        move.l  a6,-(sp)
        move.l  DEV_SYSBASE(a6),a6
        moveq   #HB_UNIT_PRESENT,d1
        bsr     unit_reg
        move.l  (sp)+,a6
        exg     d0,d2                    ; d0 = unit, d2 = whether it is there
        bra     .checked
.fail:
        move.b  #IOERR_OPENFAIL,IO_ERROR(a1)
        clr.l   IO_DEVICE(a1)
        movem.l (sp)+,d2-d7/a2-a5
        rts
.checked:
        tst.l   d2
        beq     .fail

        move.l  d0,IO_UNIT(a1)           ; this driver never dereferences
                                          ; io_Unit as a struct Unit* -- a raw
                                          ; unit number is all BeginIO needs
                                          ; (file header)
        clr.b   IO_ERROR(a1)
        addq.w  #1,LIB_OPENCNT(a6)
        bclr    #3,LIB_FLAGS(a6)          ; LIBF_DELEXP
        movem.l (sp)+,d2-d7/a2-a5
        rts

*-----------------------------------------------------------------------------
* dev_close -- Close vector (LVO -12). A6=device base, A1=IORequest.
*-----------------------------------------------------------------------------
dev_close:
        subq.w  #1,LIB_OPENCNT(a6)
        clr.l   IO_DEVICE(a1)
        moveq   #0,d0
        rts

*-----------------------------------------------------------------------------
* dev_expunge -- Expunge vector (LVO -18). A6=device base. This device
* has no unload story (it is ROM-resident for the life of the machine)
* and refuses to go away: always returns a NULL seglist and never frees
* anything, the same simplification a number of ROM-resident Amiga
* devices make (documented here rather than silently, per this project's
* review conventions).
*-----------------------------------------------------------------------------
dev_expunge:
        moveq   #0,d0
        rts

*-----------------------------------------------------------------------------
* dev_extfunc -- reserved vector (LVO -24). Never called by anything in
* this OS version; present only because MakeLibrary's vector table
* format requires all four standard slots.
*-----------------------------------------------------------------------------
dev_extfunc:
        moveq   #0,d0
        rts

*-----------------------------------------------------------------------------
* dev_beginio -- BeginIO vector (LVO -30). A6=device base, A1=IORequest
* (exec/io.h's BEGINIO macro convention). Must preserve every register
* except D0/D1/A0/A1 (universal Amiga library/device call contract).
*
* Commands split three ways:
*   - synchronous (TD_GETGEOMETRY/TD_CHANGENUM/TD_CHANGESTATE/
*     TD_PROTSTATUS/NSCMD_DEVICEQUERY/CMD_RESET/CMD_CLEAR): answered from
*     the discovery registers or built in place, no doorbell round trip
*     (protocol section 4: these registers are synchronous by design).
*   - asynchronous (CMD_READ/CMD_WRITE/CMD_UPDATE/CMD_FLUSH/TD_READ64/
*     TD_WRITE64/NSCMD_TD_READ64/NSCMD_TD_WRITE64): IOF_QUICK is always
*     cleared (protocol section 7: the doorbell write never completes in
*     the same bus access) and handed to submit_or_queue, which either
*     occupies a free slot immediately or -- if every slot sized by
*     SUBMIT_CAPACITY is already busy -- queues the request until
*     int_handler frees one (this is this driver's whole answer to
*     protocol section 8's self-limiting requirement: it structurally
*     cannot over-submit, so it needs no devsoak `maxinflight` quirk).
*     Clearing IOF_QUICK on a DoIO() caller is fine: exec's DoIO then
*     waits for the ReplyMsg int_handler posts (exec 47.13's inline
*     WaitIO at $F809D4 tests the request's ln_Type for NT_REPLYMSG and
*     only Wait()s if it is not already set). This was
*     re-verified deliberately after a debugging detour: a find_free_slot
*     register clobber (see its header) once made int_handler "reply"
*     garbage instead of the real IORequest, which mimicked a
*     DoIO-needs-IOF_QUICK problem convincingly enough that a synchronous
*     quick-completion path was drafted -- with the clobber fixed, the
*     always-asynchronous form boots Kickstart's ROM FFS to Workbench
*     unmodified, so that extra path was dropped again.
*   - anything else: IOERR_NOCMD.
*
* ln_Type = NT_MESSAGE on entry, before anything else (in particular
* before submit_or_queue can ring the doorbell): exec's WaitIO/CheckIO
* (and DoIO's inline WaitIO) take "ln_Type == NT_REPLYMSG" to mean "this
* request is finished", and ReplyMsg leaves NT_REPLYMSG set on the node
* forever afterwards. Kickstart's ROM FFS reuses a single IORequest for
* every DoIO it issues, so without this line each resubmission starts
* out already looking complete. That was masked for as long as
* MachineBus::tick ran the card's engine on every instruction: the
* completion interrupt always landed before BeginIO even returned, so
* by the time DoIO looked, NT_REPLYMSG was true again. With the engine
* ticked once per raster line (docs/bus-fast-path-plan.md step 4.1) the
* reply arrives ~100 instructions later instead, DoIO saw the stale
* NT_REPLYMSG, skipped Wait(), Remove()d a node that was not on the
* reply port's list, and returned; FFS then reused the IORequest for
* TD_MOTOR while its read was still in flight, and the late ReplyMsg
* landed on an idle request -- the boot wedged after the fourth
* FFS read. Confirmed by a guest-state trace at each doorbell (ln_Type
* was already 7 on every resubmission, in both the per-instruction and
* per-line runs) and an instruction trace through exec's DoIO.
* Autodocs/exec.doc "DoIO", IMPLEMENTATION: "Active requests have type
* NT_MESSAGE"; the same note calls resubmitting an NT_REPLYMSG request
* illegal, but ROM FFS does it on every call, so the device has to be
* the one that marks a request active. Harmless for the quick/synchronous commands below:
* an IOF_QUICK caller never looks at ln_Type, and a non-quick one gets
* ReplyMsg, which sets NT_REPLYMSG itself.
*-----------------------------------------------------------------------------
dev_beginio:
        move.b  #NT_MESSAGE,LN_TYPE(a1)   ; see header: must precede the
                                           ; doorbell
        movem.l d2-d7/a2-a6,-(sp)
        move.l  a6,a3                     ; a3 = device base for the rest of
                                           ; this routine
        move.l  DEV_SYSBASE(a3),a6
        move.l  DEV_BOARDBASE(a3),a5

        move.w  IO_COMMAND(a1),d0
        cmp.w   #CMD_READ,d0
        beq     .async
        cmp.w   #CMD_WRITE,d0
        beq     .async
        cmp.w   #CMD_UPDATE,d0
        beq     .async
        cmp.w   #CMD_FLUSH,d0
        beq     .async
        cmp.w   #TD_READ64,d0
        beq     .async
        cmp.w   #TD_WRITE64,d0
        beq     .async
        cmp.w   #NSCMD_TD_READ64,d0
        beq     .async
        cmp.w   #NSCMD_TD_WRITE64,d0
        beq     .async
        cmp.w   #TD_FORMAT,d0                 ; dos: "write without
        beq     .async                        ; preserving" -- on a
                                                ; hard-disk-class device
                                                ; this *is* a write, so it
                                                ; routes exactly like
                                                ; CMD_WRITE (classify_async).
        cmp.w   #TD_FORMAT64,d0
        beq     .async
        cmp.w   #NSCMD_TD_FORMAT64,d0
        beq     .async

        cmp.w   #CMD_RESET,d0
        beq     .quick_ok
        cmp.w   #CMD_CLEAR,d0
        beq     .quick_ok
        cmp.w   #TD_GETGEOMETRY,d0
        beq     .geometry
        cmp.w   #TD_CHANGENUM,d0
        beq     .changenum
        cmp.w   #TD_CHANGESTATE,d0
        beq     .changestate
        cmp.w   #TD_PROTSTATUS,d0
        beq     .protstatus
        cmp.w   #NSCMD_DEVICEQUERY,d0
        beq     .devicequery
        bra     .nocmd

.async:
        bclr    #IOB_QUICK,IO_FLAGS(a1)   ; task spec: never complete an
        bsr     submit_or_queue           ; async command in the same call
        bra     .out                      ; (submit_or_queue itself replies
                                           ; nothing -- completion, and the
                                           ; ReplyMsg, always happens later,
                                           ; from int_handler)

.quick_ok:
        clr.b   IO_ERROR(a1)
        bra     .maybe_reply

.nocmd:
        move.b  #IOERR_NOCMD,IO_ERROR(a1)
        bra     .maybe_reply

.geometry:
        bsr     do_geometry
        bra     .maybe_reply

.changenum:
        move.l  IO_UNIT(a1),d0
        moveq   #HB_UNIT_CHANGE_COUNT,d1
        bsr     unit_reg
        move.l  d0,IO_ACTUAL(a1)
        clr.b   IO_ERROR(a1)
        bra     .maybe_reply

.changestate:
        move.l  IO_UNIT(a1),d0
        moveq   #HB_UNIT_PRESENT,d1
        bsr     unit_reg
        beq.s   .cs_absent
        clr.l   IO_ACTUAL(a1)             ; 0 = disk present (RKRM convention)
        bra.s   .cs_done
.cs_absent:
        moveq   #1,d0
        move.l  d0,IO_ACTUAL(a1)
.cs_done:
        clr.b   IO_ERROR(a1)
        bra     .maybe_reply

.protstatus:
        move.l  IO_UNIT(a1),d0
        moveq   #HB_UNIT_WRITE_PROTECT,d1
        bsr     unit_reg
        move.l  d0,IO_ACTUAL(a1)
        clr.b   IO_ERROR(a1)
        bra     .maybe_reply

.devicequery:
        bsr     do_devicequery
        bra     .maybe_reply

.maybe_reply:
        btst    #IOB_QUICK,IO_FLAGS(a1)
        bne.s   .out
        jsr     _LVOReplyMsg(a6)
.out:
        movem.l (sp)+,d2-d7/a2-a6
        rts

*-----------------------------------------------------------------------------
* do_geometry -- TD_GETGEOMETRY, called from dev_beginio with a1=ioreq,
* a5=boardbase. devices/trackdisk.h's struct DriveGeometry has no 64-bit
* total-sectors field, so this reports the low 32 bits of sector_count()
* only -- a pre-existing limitation of this particular query, not
* something this driver works around (PFS3/SFS get the real size from
* the RDB partition environment, not this call).
*-----------------------------------------------------------------------------
do_geometry:
        move.l  IO_UNIT(a1),d0
        moveq   #HB_UNIT_BLOCK_BYTES,d1
        bsr     unit_reg
        move.l  IO_DATA(a1),a0
        cmp.l   #CD_BLOCK,d0
        beq.s   .cd
        move.l  #512,DG_SECTORSIZE(a0)
        move.b  #DG_DIRECT_ACCESS,DG_DEVICETYPE(a0)
        move.l  IO_UNIT(a1),d0
        moveq   #HB_UNIT_SECTORS_LO,d1
        bsr     unit_reg
        bra.s   .sized
.cd:
        move.l  #CD_BLOCK,DG_SECTORSIZE(a0)
        move.b  #DG_CDROM,DG_DEVICETYPE(a0)
        move.l  IO_UNIT(a1),d0
        bsr     cd_blocks                 ; -> d0
.sized:
        move.l  d0,DG_TOTALSECTORS(a0)
        move.l  #1,DG_CYLINDERS(a0)       ; no real CHS geometry behind this
        move.l  d0,DG_CYLSECTORS(a0)      ; card -- one giant "cylinder"
        move.l  #1,DG_HEADS(a0)
        move.l  d0,DG_TRACKSECTORS(a0)
        move.l  #MEMF_PUBLIC,DG_BUFMEMTYPE(a0)
        clr.b   DG_FLAGS(a0)
        clr.w   30(a0)                    ; dg_Reserved
        move.l  #DG_SIZE,IO_ACTUAL(a1)
        clr.b   IO_ERROR(a1)
        rts

*-----------------------------------------------------------------------------
* do_devicequery -- NSCMD_DEVICEQUERY (devices/newstyle.h), called from
* dev_beginio with a1=ioreq. Advertises exactly the commands this driver
* implements (SupportedCmds, static data section below) -- HD_SCSICMD is
* deliberately not in that list (not implemented this increment; see the
* file's end-of-file summary).
*-----------------------------------------------------------------------------
do_devicequery:
        move.l  IO_LENGTH(a1),d0
        cmp.l   #16,d0
        bhs.s   .ok
        move.b  #IOERR_BADLENGTH,IO_ERROR(a1)
        rts
.ok:
        move.l  IO_DATA(a1),a0
        clr.l   NSDQR_FORMAT(a0)
        move.l  #NSDQR_SIZE,NSDQR_SIZEAVAIL(a0)
        move.w  #NSDEVTYPE_TRACKDISK,NSDQR_DEVTYPE(a0)
        clr.w   NSDQR_DEVSUBTYPE(a0)
        lea     SupportedCmds(pc),a2
        move.l  a2,NSDQR_SUPPORTED(a0)
        move.l  #NSDQR_SIZE,IO_ACTUAL(a1)
        clr.b   IO_ERROR(a1)
        rts

*-----------------------------------------------------------------------------
* classify_async -- translate an IORequest's io_Command into a hostblk
* descriptor command byte (d1) and a 64-bit offset's high word (d2).
* Input: a1=ioreq. Used both when a command first arrives (dev_beginio's
* .async case) and when int_handler resubmits a request that had been
* waiting on DEV_PENDING -- in both cases io_Actual still holds whatever
* the caller put there (untouched until a completion actually lands, see
* devices/trackdisk.h's own comment on TD64/NSD's convention: "the
* higher 32 bits are ... in io_Actual", cited in protocol section 13
* too), so recomputing here instead of stashing it once is both simpler
* and always correct.
*-----------------------------------------------------------------------------
classify_async:
        move.w  IO_COMMAND(a1),d0
        moveq   #0,d2
        cmp.w   #CMD_READ,d0
        beq.s   .rd
        cmp.w   #TD_READ64,d0
        beq.s   .rd64
        cmp.w   #NSCMD_TD_READ64,d0
        beq.s   .rd64
        cmp.w   #CMD_WRITE,d0
        beq.s   .wr
        cmp.w   #TD_FORMAT,d0             ; dos "write without preserving"
        beq.s   .wr                       ; -- same descriptor as CMD_WRITE
        cmp.w   #TD_WRITE64,d0
        beq.s   .wr64
        cmp.w   #NSCMD_TD_WRITE64,d0
        beq.s   .wr64
        cmp.w   #TD_FORMAT64,d0
        beq.s   .wr64
        cmp.w   #NSCMD_TD_FORMAT64,d0
        beq.s   .wr64
        moveq   #HB_CMD_FLUSH,d1          ; CMD_UPDATE or CMD_FLUSH
        rts
.rd:
        moveq   #HB_CMD_READ,d1
        rts
.rd64:
        moveq   #HB_CMD_READ,d1
        move.l  IO_ACTUAL(a1),d2
        rts
.wr:
        moveq   #HB_CMD_WRITE,d1
        rts
.wr64:
        moveq   #HB_CMD_WRITE,d1
        move.l  IO_ACTUAL(a1),d2
        rts

*-----------------------------------------------------------------------------
* find_free_slot -- input a3=devbase. Output: a0 = a free slot's address,
* or a0=0 (and Z set) if every slot sized by DEV_CAPACITY is occupied.
* Linear scan: this driver's whole point is that concurrency is bounded
* by SUBMIT_CAPACITY (typically single digits), so an O(capacity) scan
* on every submit is not a real cost next to a host file I/O round trip.
*-----------------------------------------------------------------------------
* Scans with a0 only. It MUST NOT touch a1: every caller's a1 is the
* IORequest being submitted, and an earlier version of this routine
* walked the pool through a1 -- so by the time the caller read
* IO_UNIT(a1)/IO_LENGTH(a1)/... and stored SLOT_OWNER, a1 pointed at the
* just-found *slot*, not the request. The descriptor got garbage, the
* completion's "owner" was the slot's own address, and int_handler then
* faithfully completed and ReplyMsg'd a block of pool memory while the
* real IORequest -- and the FFS process waiting on it -- hung forever.
* That single clobber was the driver's deepest boot-blocking bug, found
* by instruction-tracing FFS's first SendIO'd read.
find_free_slot:
        move.l  DEV_SLOTBASE(a3),a0
        move.l  DEV_CAPACITY(a3),d0
        tst.l   d0
        beq.s   .none
.scan:
        tst.l   SLOT_OWNER(a0)
        beq.s   .found
        add.l   #SLOT_SIZE,a0
        subq.l  #1,d0
        bne.s   .scan
.none:
        suba.l  a0,a0
.found:
        rts

*-----------------------------------------------------------------------------
* submit_or_queue -- the self-limiting core (protocol section 8). Input:
* a1=ioreq, a3=devbase, a5=boardbase, a6=sysbase (all already established
* by the caller -- dev_beginio's .async case and int_handler's drain loop
* both set these up the same way before calling here). Disable()/Enable()
* bracket the shared-state access because int_handler (interrupt level)
* and dev_beginio (task level) both touch the slot pool, DEV_OUTSTANDING
* and DEV_PENDING -- Forbid()/Permit() would not be enough, since
* int_handler runs at interrupt time regardless of Forbid (RKRM's
* standard task-vs-interrupt-shared-state guidance).
*-----------------------------------------------------------------------------
submit_or_queue:
        bsr     classify_async            ; -> d1=desc command, d2=hi offset
                                           ; (before Disable and before
                                           ; find_free_slot, while a1 is
                                           ; untouched)
        jsr     _LVODisable(a6)

        bsr     find_free_slot            ; returns a0; preserves a1 (its
        cmpa.l  #0,a0                     ; header explains why that matters)
        beq.s   .no_slot                  ; TST An is 68020+; this ROM stays
                                           ; 68000-safe (build script's own
                                           ; -m68000 choice)

        move.b  d1,DESC_COMMAND(a0)
        move.l  IO_UNIT(a1),d0
        move.b  d0,DESC_UNIT(a0)
        clr.w   DESC_COMMAND+2(a0)        ; reserved -- must be zero
        move.l  IO_LENGTH(a1),DESC_LENGTH(a0)
        move.l  d2,DESC_OFFSET(a0)
        move.l  IO_OFFSET(a1),DESC_OFFSET+4(a0)
        move.l  IO_DATA(a1),DESC_BUFFER(a0)
        move.l  a1,SLOT_OWNER(a0)
        addq.l  #1,DEV_OUTSTANDING(a3)
        move.l  a0,(HB_DOORBELL)(a5)      ; a plain move.l submits: it writes
                                           ; the reserved lanes harmlessly and
                                           ; ends on the low-order byte, the
                                           ; byte protocol section 4 says
                                           ; actually submits (file header)
        jsr     _LVOEnable(a6)
        rts

.no_slot:
        lea     DEV_PENDING(a3),a0
        jsr     _LVOAddTail(a6)           ; a1 is still the ioreq -- exactly
                                           ; the node AddTail wants (a Node
                                           ; sits at offset 0 of Message,
                                           ; which sits at offset 0 of
                                           ; IORequest)
        jsr     _LVOEnable(a6)
        rts

*-----------------------------------------------------------------------------
* dev_abortio -- AbortIO vector (LVO -36). A6=device base, A1=IORequest.
* Only handles the case this driver can actually do something about: a
* request still sitting on DEV_PENDING (never yet given to the card).
* Once a descriptor has been handed to the doorbell, protocol section 8
* offers no cancel-in-flight mechanism, so (per RKRM's own note that
* AbortIO is a request the device "may or may not grant") this simply
* does nothing for that case -- the request completes normally, later.
*-----------------------------------------------------------------------------
dev_abortio:
        movem.l d2-d7/a2-a5,-(sp)
        move.l  a6,a3
        move.l  DEV_SYSBASE(a3),a6
        jsr     _LVODisable(a6)

        lea     DEV_PENDING(a3),a2
        move.l  LH_HEAD(a2),a0
.scan:
        tst.l   (a0)                      ; ln_Succ; the list-tail sentinel's
        beq.s   .not_found                ; own contents are always 0
                                           ; (exec/lists.h's ghost-node trick)
        cmp.l   a1,a0
        beq.s   .hit
        move.l  (a0),a0
        bra.s   .scan
.hit:
        move.l  a0,d7
        move.l  a0,a1
        jsr     _LVORemove(a6)
        move.l  d7,a1
        move.b  #IOERR_ABORTED,IO_ERROR(a1)
        jsr     _LVOReplyMsg(a6)
.not_found:
        jsr     _LVOEnable(a6)
        movem.l (sp)+,d2-d7/a2-a5
        rts

*-----------------------------------------------------------------------------
* IntHandler -- INT2 (INTB_PORTS) server (docs/hostblk-protocol.md
* section 5's own pseudocode, adapted: COMPLETION_PTR is the descriptor's
* -- i.e. this driver's own slot's -- address, never the IORequest
* itself, so SLOT_OWNER is what recovers the real IORequest). Called
* with A1 = is_Data = device base (set in RtInit above). Standard exec
* interrupt-server contract: preserve every register except D0/D1/A0/A1.
*-----------------------------------------------------------------------------
IntHandler:
        movem.l d2-d7/a2-a6,-(sp)
        move.l  a1,a3
        move.l  DEV_SYSBASE(a3),a6
        move.l  DEV_BOARDBASE(a3),a5

.drain:
        move.l  (HB_COMPLETION_PTR)(a5),d0
        beq     .out
        move.l  d0,a2                     ; a2 = completed slot address

        move.l  (HB_COMPLETION_ERROR)(a5),d1
        move.l  (HB_COMPLETION_ACTUAL)(a5),d2
        clr.l   d0
        move.l  d0,(HB_COMPLETION_ADVANCE)(a5)   ; pop, reveal next

        move.l  SLOT_OWNER(a2),a4         ; a4 = the completed IORequest
        clr.l   SLOT_OWNER(a2)
        subq.l  #1,DEV_OUTSTANDING(a3)

        bsr     hb_err_to_io_error        ; d1 -> d1
        move.b  d1,IO_ERROR(a4)
        move.l  d2,IO_ACTUAL(a4)

        ; Submit anything waiting into the slot that was just freed, before
        ; replying the request that freed it -- keeps the ring as full as
        ; demand allows (protocol section 8: "drain completions promptly").
        lea     DEV_PENDING(a3),a0
        jsr     _LVORemHead(a6)
        tst.l   d0
        beq.s   .no_pending
        move.l  d0,a1
        bsr     submit_or_queue           ; clobbers d0-d2/a0/a1 only; a2-a6
                                           ; (this routine's own state) survive
.no_pending:
        move.l  a4,a1
        jsr     _LVOReplyMsg(a6)
        bra     .drain

.out:
        ; Z-flag contract (Autodocs/exec.doc "AddIntServer": a server
        ; should return with Z clear only if the interrupt was "specifically
        ; for that server, and no one else" -- copperhf's README.md flags
        ; this as its own hard-won gotcha, and warns MOVEM never touches the
        ; CCR, so whatever set the flags last is what the OS sees). This
        ; handler always falls through to here by testing
        ; HB_COMPLETION_PTR==0 (the `beq .out` above), so Z is always SET on
        ; return, regardless of how many completions were actually drained
        ; this call -- deliberately: INTB_PORTS is a shared chain (RKRM),
        ; and this driver has no way to know it is the chain's only member,
        ; so it never claims exclusivity. The cost is every other PORTS
        ; server also gets polled on every hostblk interrupt; the
        ; alternative (falsely claiming Z-clear) risks starving a real
        ; sibling device sharing the line, which is the worse failure.
        movem.l (sp)+,d2-d7/a2-a6
        rts

*-----------------------------------------------------------------------------
* hb_err_to_io_error -- protocol section 6's completion error code (d1,
* 0-8) to a standard AmigaOS io_Error byte (exec/errors.h,
* devices/trackdisk.h), via ErrTable in the static data section below.
*-----------------------------------------------------------------------------
hb_err_to_io_error:
        lea     ErrTable(pc),a0
        move.b  (a0,d1.w),d1
        rts

*=============================================================================
* RDB partition mounter (Autodocs/expansion.doc "MakeDosNode"/
* "AddBootNode"; devices/hardblocks.h's RigidDiskBlock/PartitionBlock).
* Called once from RtInit, before AddIntServer -- see IntHandler's header
* and this file's own header for why that ordering matters. Every read
* here is a synchronous doorbell-write-then-poll round trip (no MsgPort,
* no interrupts yet, exactly one request ever outstanding), the same
* shape copperhf's mounter.c uses for the same reason.
*=============================================================================

* mount_all's stack-frame locals (link a4,#-MA_FRAMESIZE). Using the
* stack rather than AllocMem for these means there is no allocation-
* failure path to handle during boot-time mounting at all.
MA_DESC         equ     -DESC_SIZE                     ; -20
MA_SECBUF       equ     MA_DESC-512                    ; -532
MA_NAMEBUF      equ     MA_SECBUF-32                    ; -564 (pb_DriveName,
                                                         ; BSTR max 31 chars,
                                                         ; converted to a
                                                         ; NUL-terminated
                                                         ; C string here)
MA_PARMPKT      equ     MA_NAMEBUF-(4*4+20*4)           ; -660 (MakeDosNode's
                                                         ; parameter packet:
                                                         ; PP_DOSNAME..PP_FLAGS
                                                         ; then up to 20
                                                         ; environment
                                                         ; longwords)
; load_seg's: the executable is read as a stream of longwords.
LS_NEXT         equ     MA_PARMPKT-4                    ; next LoadSegBlock
LS_COUNT        equ     LS_NEXT-4                       ; how many may still come
LS_PTR          equ     LS_COUNT-4                      ; into MA_SECBUF
LS_LEFT         equ     LS_PTR-4                        ; longwords there
LS_HALF         equ     LS_LEFT-4                       ; next_word's: a second
LS_ISHALF       equ     LS_HALF-4                       ; half, if there is one
LS_SEGS         equ     LS_ISHALF-4                     ; BPTR to the segments
LS_SP           equ     LS_SEGS-4                       ; where a failure goes to
MA_FRAMESIZE    equ     -LS_SP

*-----------------------------------------------------------------------------
* mount_all -- input a3=devbase. Walks all 8 units; for each present
* unit, scans blocks 0..RDB_LOCATION_LIMIT-1 for an 'RDSK' signature
* (devices/hardblocks.h: "must exist ... within the first
* RDB_LOCATION_LIMIT blocks"), then walks rdb_PartitionList, mounting
* every partition that doesn't carry PBFF_NOMOUNT.
*-----------------------------------------------------------------------------
mount_all:
        link    a4,#-MA_FRAMESIZE
        move.l  DEV_SYSBASE(a3),a6
        move.l  DEV_BOARDBASE(a3),a5

        moveq   #0,d4                     ; d4 = CDs mounted so far
        moveq   #0,d7                     ; d7 = unit number, 0..7
.unit_loop:
        cmp.b   #UNIT_COUNT,d7
        beq     .done

        move.l  d7,d0
        moveq   #HB_UNIT_PRESENT,d1
        bsr     unit_reg
        beq     .next_unit

        move.l  d7,d0
        moveq   #HB_UNIT_BLOCK_BYTES,d1
        bsr     unit_reg
        cmp.l   #CD_BLOCK,d0
        bne.s   .disk
        bsr     mount_cd
        bra     .next_unit
.disk:
        moveq   #0,d6                     ; d6 = candidate RDSK block number
.rdsk_scan:
        cmp.l   #RDB_LOCATION_LIMIT,d6
        bge     .next_unit                ; no RDB found on this unit
        move.l  d6,d1
        bsr     read_block                ; unit=d7 (via DESC_UNIT below),
                                           ; block=d1 -> MA_SECBUF(a4); d0=0
                                           ; on success
        tst.l   d0
        bne     .next_unit                ; a read error here means give up
                                           ; on this unit rather than spin
        lea     MA_SECBUF(a4),a2
        cmp.l   #IDNAME_RIGIDDISK,RDB_ID(a2)
        beq.s   .found_rdsk
        addq.l  #1,d6
        bra     .rdsk_scan

.found_rdsk:
        move.l  RDB_PARTITIONLIST(a2),d5  ; d5 = next partition block
                                           ; ($FFFFFFFF terminates the chain)
        move.l  RDB_FILESYSHEADERLIST(a2),d1
        bsr     load_filesystems          ; before the nodes that need them
.part_loop:
        move.l  d5,d0
        not.l   d0
        beq     .next_unit
        move.l  d5,d1
        bsr     read_block
        tst.l   d0
        bne     .next_unit
        lea     MA_SECBUF(a4),a2
        cmp.l   #IDNAME_PARTITION,PB_ID(a2)
        bne     .next_unit                ; corrupt chain -- stop here
        move.l  PB_NEXT(a2),d5            ; capture before mount_partition
                                           ; may reuse this buffer's fields
        move.l  PB_FLAGS(a2),d0
        btst    #1,d0                     ; PBFF_NOMOUNT
        bne     .part_loop
        bsr     mount_partition           ; a2=partition block, a3=devbase,
                                           ; a4=frame, a5=boardbase,
                                           ; a6=sysbase, d7=unit
        bra     .part_loop

.next_unit:
        addq.b  #1,d7
        bra     .unit_loop
.done:
        unlk    a4
        rts

*-----------------------------------------------------------------------------
* read_block -- input a3=devbase (unused directly but kept live by
* caller), a5=boardbase, d7=unit, d1=block number (blocks this mounter
* reads are always small RDB-area numbers, so a plain 32-bit
* block*512 -- computed with lsl.l #9 -- never overflows). Reads 512
* bytes into MA_SECBUF(a4). Output: d0=0 on success, non-zero (the
* hostblk completion error byte) otherwise.
*-----------------------------------------------------------------------------
read_block:
        lea     MA_DESC(a4),a0
        move.b  #HB_CMD_READ,DESC_COMMAND(a0)
        move.b  d7,DESC_UNIT(a0)
        clr.w   DESC_COMMAND+2(a0)
        move.l  #512,DESC_LENGTH(a0)
        clr.l   DESC_OFFSET(a0)
        lsl.l   #8,d1                     ; #9 in one shot needs a 68020+
        lsl.l   #1,d1                     ; register-count form; 8+1=9 stays
                                           ; 68000-safe (immediate shifts are
                                           ; limited to 1..8 on this CPU)
        move.l  d1,DESC_OFFSET+4(a0)
        lea     MA_SECBUF(a4),a1
        move.l  a1,DESC_BUFFER(a0)

        move.l  a0,(HB_DOORBELL)(a5)
.poll:
        move.l  (HB_COMPLETION_PTR)(a5),d0
        beq.s   .poll
        move.l  (HB_COMPLETION_ERROR)(a5),d1
        clr.l   d0
        move.l  d0,(HB_COMPLETION_ADVANCE)(a5)
        move.l  d1,d0
        rts

*-----------------------------------------------------------------------------
* mount_partition -- input a2=partition block (MA_SECBUF(a4)), a3=devbase,
* a4=mount_all's frame, a5=boardbase, a6=sysbase, d7=unit. Preserves
* d5/d7/a2/a3/a4/a5 (mount_all's own loop state); everything else is
* scratch. Builds MakeDosNode's parameter packet directly from
* pb_Environment (hardblocks.h's own documented convention: it *is* a
* DosEnvec-shaped array, one-for-one), then AddBootNode's it.
*-----------------------------------------------------------------------------
mount_partition:
        ; pb_DriveName (BSTR: length byte then chars, not NUL-terminated)
        ; -> a NUL-terminated C string MakeDosNode's parmPkt[0] wants
        ; (Autodocs/expansion.doc's EXAMPLE passes a plain C string).
        moveq   #0,d0
        move.b  PB_DRIVENAME(a2),d0
        cmp.l   #31,d0
        bls.s   .len_ok
        moveq   #31,d0                    ; defend against a corrupt RDB;
                                           ; MA_NAMEBUF is exactly 32 bytes
.len_ok:
        lea     PB_DRIVENAME+1(a2),a0
        lea     MA_NAMEBUF(a4),a1
        move.l  d0,d1
        beq.s   .synth_name           ; empty pb_DriveName: this project's
                                       ; own test RDB has exactly this shape
                                       ; (confirmed against the real image),
                                       ; and a nameless DOS device node is
                                       ; not obviously something DOS's own
                                       ; boot-node validation accepts --
                                       ; synthesize one rather than pass an
                                       ; empty string through unexamined.
.name_copy:
        move.b  (a0)+,(a1)+
        subq.l  #1,d1
        bne.s   .name_copy
        bra.s   .name_done
.synth_name:
        move.b  #'H',(a1)+
        move.b  #'B',(a1)+
        move.b  d7,d0
        add.b   #'0',d0
        move.b  d0,(a1)+
.name_done:
        clr.b   (a1)

        lea     PB_ENVIRONMENT(a2),a0
        move.l  (a0),d0                   ; de_TableSize
        cmp.l   #19,d0                    ; pb_Environment holds 20 longwords
        bls.s   .n_ok                     ; (hardblocks.h) -- clamp against a
        moveq   #19,d0                    ; corrupt RDB overrunning MA_PARMPKT
.n_ok:
        lea     MA_PARMPKT+PP_ENV(a4),a1
        move.l  d0,d1
        addq.l  #1,d1                     ; copy indices 0..N (N+1 longwords)
.env_copy:
        move.l  (a0)+,(a1)+
        subq.l  #1,d1
        bne.s   .env_copy

        lea     MA_NAMEBUF(a4),a0
        move.l  a0,MA_PARMPKT+PP_DOSNAME(a4)
        lea     DevName(pc),a0
        move.l  a0,MA_PARMPKT+PP_DEVNAME(a4)
        move.l  d7,MA_PARMPKT+PP_UNIT(a4)
        clr.l   MA_PARMPKT+PP_FLAGS(a4)

        move.l  a6,-(sp)                  ; save SysBase
        move.l  DEV_EXPBASE(a3),a6
        lea     MA_PARMPKT(a4),a0
        jsr     _LVOMakeDosNode(a6)
        move.l  d0,d6                     ; d6 = DeviceNode* (free to reuse:
                                           ; mount_all's own d6 use, the RDSK
                                           ; scan counter, is long finished
                                           ; by the time mount_partition runs)
        move.l  (sp)+,a6
        tst.l   d6
        beq     .out                      ; MakeDosNode OOM -- skip this
                                           ; partition, keep walking the chain

        ; Its file system. DOS takes its own, FFS, for a node without one.
        moveq   #DE_DOSTYPE,d0
        cmp.l   PB_ENVIRONMENT(a2),d0     ; de_TableSize
        bhi.s   .fs_done                  ; no type given: FFS
        move.l  PB_ENVIRONMENT+DE_DOSTYPE*4(a2),d2
        move.l  d2,d0
        bsr     find_fs
        beq.s   .no_fs
        bsr     patch_node
        bra.s   .fs_done
.no_fs:
        clr.b   d2
        cmp.l   #ID_DOS,d2
        beq.s   .fs_done
        lea     NoPartFsText(pc),a0
        bsr     say
.fs_done:

        move.l  a6,-(sp)
        move.l  DEV_EXPBASE(a3),a6
        ; Flags and ConfigDev depend on the partition's own PBFF_BOOTABLE
        ; (hardblocks.h pb_Flags bit 0), exactly as expansion.doc's
        ; AddBootNode INPUTS describe and copperhf's mounter.c (M6 comment)
        ; independently arrived at: a *bootable* partition needs
        ; ADNF_STARTPROC -- strap's boot-time device scan only starts (and
        ; therefore only boots from) handlers it was told to start; without
        ; it the node just sits unreferenced and the strap falls through to
        ; the insert-disk screen (this was the bug: hostblk's node was
        ; complete and correct but added with flags=0, so DOS never opened
        ; hostblk.device at all) -- while a non-bootable one should get
        ; neither the flag nor a ConfigDev ("Pass a NULL ConfigDev pointer
        ; to create a non-bootable node").
        move.l  PB_FLAGS(a2),d0
        btst    #PBFB_BOOTABLE,d0
        beq.s   .not_bootable
        moveq   #1,d1                     ; ADNF_STARTPROC (expansion.h)
        move.l  DEV_CONFIGDEV(a3),a1
        bra.s   .add
.not_bootable:
        moveq   #0,d1
        suba.l  a1,a1                     ; NULL ConfigDev: non-bootable
.add:
        move.b  PB_ENVIRONMENT+(DE_BOOTPRI*4)+3(a2),d0
        ext.w   d0
        ext.l   d0                        ; sign-extend the BYTE bootPri
                                           ; AddBootNode's D0 input wants
        move.l  d6,a0                     ; deviceNode
        jsr     _LVOAddBootNode(a6)
        move.l  (sp)+,a6
.out:
        rts

*-----------------------------------------------------------------------------
* unit_reg -- input d0=unit, d1=a discovery register's offset, a5=boardbase,
* a6=sysbase. Output d0: the register for that unit, and the flags for it.
* Everything else is kept. ALL READS OF THOSE REGISTERS GO THROUGH HERE: the
* card has one UNIT_SELECT for every task that uses it.
*-----------------------------------------------------------------------------
unit_reg:
        movem.l d1-d3/a0-a1,-(sp)
        move.l  d0,d2
        move.l  d1,d3
        jsr     _LVODisable(a6)
        move.l  d2,(HB_UNIT_SELECT)(a5)
        move.l  (a5,d3.l),d2
        jsr     _LVOEnable(a6)
        move.l  d2,d0
        movem.l (sp)+,d1-d3/a0-a1
        tst.l   d0
        rts

*-----------------------------------------------------------------------------
* cd_blocks -- input d0=unit, a5=boardbase, a6=sysbase. Output d0: how many
* blocks of 2048 bytes it has. Everything else is kept.
*-----------------------------------------------------------------------------
cd_blocks:
        movem.l d1-d3,-(sp)
        move.l  d0,d2
        moveq   #HB_UNIT_SECTORS_HI,d1
        bsr     unit_reg
        ror.l   #2,d0
        and.l   #$c0000000,d0
        move.l  d0,d3
        move.l  d2,d0
        moveq   #HB_UNIT_SECTORS_LO,d1
        bsr     unit_reg
        lsr.l   #2,d0
        or.l    d3,d0
        movem.l (sp)+,d1-d3
        rts

*-----------------------------------------------------------------------------
* mount_cd -- input a3=devbase, a4=mount_all's frame, a5=boardbase,
* a6=sysbase, d4=CDs so far, d7=unit. Counts d4 up; d0-d3/d6 and
* a0-a2 are scratch.
*
* A CD has no RDB. It becomes one volume, CD0 (CD1, ...), bootable only if
* its System ID is "CDTV" or "AMIGA BOOT", as with the boot ROMs of other
* controllers: DOS does not try the next disk if there is no system. For the
* file system that FileSystem.resource has for 'CD01'. Kickstart for an A1200
* has none: it has to have been put there by a board that was started before
* this one (docs/hostblk-protocol.md section 4a). WITHOUT ONE THERE IS NO
* VOLUME: DOS would take its own file system for the node and crash.
*
* What a file system wants changed in the node is told by fse_PatchFlags
* (NDK resources/filesysres.h): bit n for the nth longword from fse_Type,
* which are those from dn_Type on.
*-----------------------------------------------------------------------------
mount_cd:
        move.l  #ID_CD01,d0
        bsr     find_fs
        beq     .no_fs
        move.l  a0,a2

        lea     CdEnv(pc),a0
        lea     MA_PARMPKT+PP_ENV(a4),a1
        moveq   #CD_ENV_LONGS-1,d1
.env_copy:
        move.l  (a0)+,(a1)+
        dbra    d1,.env_copy
        move.l  d7,d0
        bsr     cd_blocks
        subq.l  #1,d0
        bcs     .out                      ; an empty one
        move.l  d0,MA_PARMPKT+PP_ENV+DE_HIGHCYL*4(a4)

        ; ISO 9660: the volume descriptor is in block 16, from byte 0: type 1,
        ; "CD001", version 1, 0, and the System ID, 32 characters.
        moveq   #0,d3                     ; d3 = whether it is to be booted
        moveq   #16*(CD_BLOCK/512),d1
        bsr     read_block
        tst.l   d0
        bne.s   .is_data
        lea     MA_SECBUF(a4),a0
        cmp.l   #$01434430,(a0)+          ; 1, 'CD0'
        bne.s   .is_data
        cmp.l   #$30310100,(a0)+          ; '01', 1, 0
        bne.s   .is_data
        cmp.l   #$43445456,(a0)           ; 'CDTV'
        beq.s   .system_id
        cmp.l   #$414d4947,(a0)+          ; 'AMIG'
        bne.s   .is_data
        cmp.l   #$4120424f,(a0)+          ; 'A BO'
        bne.s   .is_data
        cmp.w   #$4f54,(a0)               ; 'OT'
        bne.s   .is_data
.system_id:
        moveq   #1,d3
        bra.s   .boots
.is_data:
        moveq   #NO_BOOTPRI,d0
        move.l  d0,MA_PARMPKT+PP_ENV+DE_BOOTPRI*4(a4)
.boots:

        lea     MA_NAMEBUF(a4),a0
        move.l  a0,MA_PARMPKT+PP_DOSNAME(a4)
        move.b  #'C',(a0)+
        move.b  #'D',(a0)+
        move.b  d4,d0
        add.b   #'0',d0
        move.b  d0,(a0)+
        clr.b   (a0)
        lea     DevName(pc),a0
        move.l  a0,MA_PARMPKT+PP_DEVNAME(a4)
        move.l  d7,MA_PARMPKT+PP_UNIT(a4)
        clr.l   MA_PARMPKT+PP_FLAGS(a4)

        move.l  a6,-(sp)
        move.l  DEV_EXPBASE(a3),a6
        lea     MA_PARMPKT(a4),a0
        jsr     _LVOMakeDosNode(a6)
        tst.l   d0
        beq.s   .no_node
        move.l  d0,d6
        move.l  a2,a0
        bsr     patch_node

        move.l  MA_PARMPKT+PP_ENV+DE_BOOTPRI*4(a4),d0
        moveq   #1,d1                     ; ADNF_STARTPROC, as for a disk
        move.l  d6,a0
        suba.l  a1,a1                     ; NULL ConfigDev: not bootable
        tst.l   d3
        beq.s   .add
        move.l  DEV_CONFIGDEV(a3),a1
.add:
        jsr     _LVOAddBootNode(a6)
        addq.l  #1,d4
.no_node:
        move.l  (sp)+,a6
.out:
        rts

.no_fs:
        ; Say so, or nobody would know why there is no CD0.
        lea     NoFsText(pc),a0
*       falls into say

*-----------------------------------------------------------------------------
* say -- input a0=text, a6=sysbase. To the serial port. d0-d1/a0-a1 are
* scratch.
*-----------------------------------------------------------------------------
say:
        move.l  a2,-(sp)
        move.l  a0,a2
.char:
        moveq   #0,d0
        move.b  (a2)+,d0
        beq.s   .said
        jsr     _LVORawPutChar(a6)
        bra.s   .char
.said:
        move.l  (sp)+,a2
        rts

*-----------------------------------------------------------------------------
* find_fs -- input d0=DOS type, a6=sysbase. Output a0 and d0: the newest
* FileSysEntry for it, or 0, and the flags for that. d1/a1 are scratch.
*-----------------------------------------------------------------------------
find_fs:
        movem.l d2/a2,-(sp)
        move.l  d0,d2
        suba.l  a2,a2
        lea     FsResName(pc),a1
        jsr     _LVOOpenResource(a6)
        tst.l   d0
        beq.s   .out
        move.l  d0,a0
        jsr     _LVOForbid(a6)            ; keeps every register
        move.l  FSR_ENTRIES+LH_HEAD(a0),a0
.entry:
        move.l  (a0),d0                   ; ln_Succ: 0 for the list's own end
        beq.s   .end
        cmp.l   FSE_DOSTYPE(a0),d2
        bne.s   .next
        move.l  a2,d1
        beq.s   .take
        move.l  FSE_VERSION(a0),d1
        cmp.l   FSE_VERSION(a2),d1
        bls.s   .next
.take:
        move.l  a0,a2
.next:
        move.l  d0,a0
        bra.s   .entry
.end:
        jsr     _LVOPermit(a6)            ; entries are never removed
.out:
        move.l  a2,a0
        movem.l (sp)+,d2/a2
        move.l  a0,d0
        rts

*-----------------------------------------------------------------------------
* patch_node -- input a0=FileSysEntry, d6=DeviceNode. Puts into the node what
* the entry's fse_PatchFlags say (mount_cd's header). d0-d1/a0-a1 are scratch.
*-----------------------------------------------------------------------------
patch_node:
        move.l  d2,-(sp)
        move.l  d6,a1
        addq.l  #DN_TYPE,a1
        move.l  FSE_PATCHFLAGS(a0),d0
        lea     FSE_TYPE(a0),a0
        moveq   #FSE_PATCHES,d1
.patch:
        move.l  (a0)+,d2
        lsr.l   #1,d0
        bcc.s   .keep
        move.l  d2,(a1)
.keep:
        addq.l  #4,a1
        subq.l  #1,d1                     ; not DBRA: after its last round
        bne.s   .patch                    ; m68k-rs reads the next word as
                                          ; data, here from this board, and
                                          ; vp does not (docs/replay-log.md)
        move.l  (sp)+,d2
        rts

*-----------------------------------------------------------------------------
* load_filesystems -- input d1=the first FileSysHeaderBlock's number, a3=
* devbase, a4=mount_all's frame, a5=boardbase, a6=sysbase, d7=unit. d0-d1 and
* a0-a1 are scratch, and MA_SECBUF.
*
* Enters each file system of this RDB in FileSystem.resource, as the drivers
* of other controllers do, unless what is there is as new. Kickstart has its
* own versions of FFS there, so an old one on a disk does not replace them.
*-----------------------------------------------------------------------------
load_filesystems:
        movem.l d2-d6/a2-a3,-(sp)
        move.l  d1,d5                     ; d5 = next header
        moveq   #MAX_FSHD,d6
        lea     FsResName(pc),a1
        jsr     _LVOOpenResource(a6)
        move.l  d0,d4                     ; d4 = the resource
        beq     .out
.header:
        move.l  d5,d0
        addq.l  #1,d0
        beq     .out                      ; $ffffffff: the end
        subq.l  #1,d6
        bcs     .out
        move.l  d5,d1
        move.l  #IDNAME_FILESYSHEADER,d2
        bsr     read_checked
        bne     .bad
        lea     MA_SECBUF(a4),a2
        move.l  FHB_NEXT(a2),d5

        move.l  FHB_DOSTYPE(a2),d0
        bsr     find_fs
        beq.s   .wanted
        move.l  FSE_VERSION(a0),d0
        cmp.l   FHB_DOSTYPE+FSE_VERSION-FSE_DOSTYPE(a2),d0
        bcc.s   .header
.wanted:
        moveq   #FSE_SIZE,d0
        move.l  #MEMF_PUBLIC+MEMF_CLEAR,d1
        jsr     _LVOAllocMem(a6)
        tst.l   d0
        beq.s   .bad
        move.l  d0,a3
        lea     FHB_DOSTYPE(a2),a0
        lea     FSE_DOSTYPE(a3),a1
        moveq   #FSE_COPIED,d1
.copy:
        move.l  (a0)+,(a1)+
        subq.l  #1,d1
        bne.s   .copy

        move.l  FSE_SEGLIST(a3),d1
        bsr     load_seg
        move.l  d0,FSE_SEGLIST(a3)
        beq.s   .free
        lea     DevName(pc),a0
        move.l  a0,LN_NAME(a3)
        jsr     _LVOForbid(a6)
        move.l  d4,a0
        lea     FSR_ENTRIES(a0),a0
        move.l  a3,a1
        jsr     _LVOAddHead(a6)
        jsr     _LVOPermit(a6)
        bra     .header
.free:
        move.l  a3,a1
        moveq   #FSE_SIZE,d0
        jsr     _LVOFreeMem(a6)
        lea     BadFsText(pc),a0
        bsr     say
        bra     .header
.bad:
        lea     BadFsText(pc),a0
        bsr     say
.out:
        movem.l (sp)+,d2-d6/a2-a3
        rts

*-----------------------------------------------------------------------------
* read_checked -- read_block, for block d1, and then whether it is one of the
* kind d2 and has the right sum. Output d0: 0 if so, and the flags for it.
*-----------------------------------------------------------------------------
read_checked:
        bsr     read_block
        tst.l   d0
        bne.s   .bad
        lea     MA_SECBUF(a4),a0
        cmp.l   (a0),d2
        bne.s   .bad
        move.l  RB_SUMMEDLONGS(a0),d1
        beq.s   .bad
        cmp.l   #512/4,d1
        bhi.s   .bad
.sum:
        add.l   (a0)+,d0                  ; from 0, read_block's
        subq.l  #1,d1
        bne.s   .sum
        tst.l   d0
        rts
.bad:
        moveq   #1,d0
        rts

*-----------------------------------------------------------------------------
* load_seg -- input d1=the first LoadSegBlock's number, a4=mount_all's frame,
* a5=boardbase, a6=sysbase, d7=unit. Output d0: BPTR to the segments as
* LoadSeg() makes them, or 0. d1/a0-a1 are scratch.
*
* The blocks hold an executable (hunk) file. DOS, whose LoadSeg() would read
* it, is not there yet. Every number in it is checked, as the disk may be
* damaged: next_long and all of this end at .fail, from any depth.
*-----------------------------------------------------------------------------
load_seg:
        movem.l d2-d6/a2-a3,-(sp)
        move.l  sp,LS_SP(a4)
        move.l  d1,LS_NEXT(a4)
        move.l  #MAX_LSEG,LS_COUNT(a4)
        clr.l   LS_LEFT(a4)
        clr.l   LS_SEGS(a4)

        bsr     next_long
        cmp.l   #HUNK_HEADER,d0
        bne     .fail
        bsr     next_long                 ; names of resident libraries
        bne     .fail
        bsr     next_long                 ; size of the table
        move.l  d0,d4
        beq     .fail
        bsr     next_long                 ; first hunk
        bne     .fail
        bsr     next_long                 ; last hunk
        addq.l  #1,d0
        cmp.l   d0,d4
        bne     .fail

        lea     LS_SEGS(a4),a3            ; a3 = where the next one's BPTR goes
.alloc:
        bsr     next_long
        move.l  d0,d3                     ; d3 = size in longwords, and flags
        move.l  #MEMF_PUBLIC+MEMF_CLEAR,d2
        btst    #HUNKF_CHIP,d3
        beq.s   .kind_done
        btst    #HUNKF_FAST,d3
        beq.s   .chip
        bsr     next_long                 ; both: the kind in full. Anything
        bra.s   .kind_done                ; public has to do.
.chip:
        or.l    #MEMF_CHIP,d2
.kind_done:
        and.l   #$3fffffff,d3
        cmp.l   #MAX_HUNK_LONGS,d3
        bhi     .fail
        addq.l  #2,d3                     ; its size and the next one's BPTR
        lsl.l   #2,d3
        move.l  d3,d0
        move.l  d2,d1
        jsr     _LVOAllocMem(a6)
        tst.l   d0
        beq     .fail
        move.l  d0,a0
        move.l  d3,(a0)+
        move.l  a0,d0
        lsr.l   #2,d0
        move.l  d0,(a3)
        move.l  a0,a3
        subq.l  #1,d4
        bne.s   .alloc

        move.l  LS_SEGS(a4),d0
.hunk:
        lsl.l   #2,d0
        beq     .loaded
        move.l  d0,a2                     ; a2 = the hunk, from its BPTR on
        move.l  -4(a2),d5
        subq.l  #8,d5                     ; d5 = bytes it has
.block:
        bsr     next_long
        and.l   #$3fffffff,d0
        cmp.l   #HUNK_END,d0
        beq.s   .hunk_end
        cmp.l   #HUNK_CODE,d0
        beq.s   .contents
        cmp.l   #HUNK_DATA,d0
        beq.s   .contents
        cmp.l   #HUNK_BSS,d0
        beq.s   .bss
        cmp.l   #HUNK_RELOC32,d0
        beq.s   .reloc
        cmp.l   #HUNK_RELOC32SHORT,d0
        beq     .short
        cmp.l   #HUNK_DREL32,d0
        beq     .short
        cmp.l   #HUNK_SYMBOL,d0
        beq     .symbol
        cmp.l   #HUNK_DEBUG,d0
        beq     .skip
        cmp.l   #HUNK_NAME,d0
        beq     .skip
        bra     .fail

.hunk_end:
        move.l  (a2),d0
        bra.s   .hunk

.bss:
        bsr     next_long                 ; it is clear already
        bra.s   .block

.contents:
        bsr     next_long
        and.l   #$3fffffff,d0
        move.l  d0,d3
        move.l  d5,d1
        lsr.l   #2,d1
        cmp.l   d1,d3
        bhi     .fail
        lea     4(a2),a3
.load:
        subq.l  #1,d3
        bcs     .block
        bsr     next_long
        move.l  d0,(a3)+
        bra.s   .load

.reloc:
        bsr     next_long
        move.l  d0,d3                     ; d3 = how many
        beq     .block
        bsr     next_long
        bsr     hunk_address              ; -> d6
        beq     .fail
.reloc_next:
        bsr     next_long
        bsr     relocate
        bne     .fail
        subq.l  #1,d3
        bne.s   .reloc_next
        bra.s   .reloc

.short:
        clr.l   LS_ISHALF(a4)
.short_group:
        bsr     next_word
        move.l  d0,d3
        beq     .block                    ; with what is left of a longword
        bsr     next_word
        bsr     hunk_address
        beq     .fail
.short_next:
        bsr     next_word
        bsr     relocate
        bne     .fail
        subq.l  #1,d3
        bne.s   .short_next
        bra.s   .short_group

.symbol:
        bsr     next_long
        and.l   #$ffffff,d0
        beq     .block
        move.l  d0,d3                     ; the name, and the value after it
.symbol_skip:
        bsr     next_long
        subq.l  #1,d3
        bcc.s   .symbol_skip
        bra.s   .symbol

.skip:
        bsr     next_long
        move.l  d0,d3
.skip_next:
        subq.l  #1,d3
        bcs     .block
        bsr     next_long
        bra.s   .skip_next

.loaded:
        cmp.w   #37,LIB_VERSION(a6)
        bcs.s   .cached
        jsr     _LVOCacheClearU(a6)       ; this is code from now on
.cached:
        move.l  LS_SEGS(a4),d0
        bra     load_seg_out

.fail:
        ; Local labels end here: next_long needs the name.
load_seg_fail:
        move.l  LS_SP(a4),sp
        move.l  LS_SEGS(a4),d2
.free:
        lsl.l   #2,d2
        beq.s   .freed
        move.l  d2,a1
        move.l  (a1),d2
        move.l  -(a1),d0
        jsr     _LVOFreeMem(a6)
        bra.s   .free
.freed:
        moveq   #0,d0
load_seg_out:
        movem.l (sp)+,d2-d6/a2-a3
        rts

*-----------------------------------------------------------------------------
* hunk_address -- input d0=a hunk's number. Output d6: the address of its
* contents, or 0, and the flags for it. d0-d1/a0 are scratch.
*-----------------------------------------------------------------------------
hunk_address:
        move.l  d0,d1
        move.l  LS_SEGS(a4),d6
.next:
        lsl.l   #2,d6
        beq.s   .out
        subq.l  #1,d1
        bcs.s   .found
        move.l  d6,a0
        move.l  (a0),d6
        bra.s   .next
.found:
        addq.l  #4,d6
.out:
        rts

*-----------------------------------------------------------------------------
* relocate -- input d0=an offset into the hunk a2, which has d5 bytes, d6=
* what to add there. Output d0: 0 if the offset was good, and the flags for
* it. d1/a0 are scratch.
*-----------------------------------------------------------------------------
relocate:
        btst    #0,d0
        bne.s   .bad
        move.l  d5,d1
        subq.l  #4,d1
        bcs.s   .bad
        cmp.l   d1,d0
        bhi.s   .bad
        lea     4(a2),a0
        add.l   d6,(a0,d0.l)
        moveq   #0,d0
        rts
.bad:
        moveq   #1,d0
        rts

*-----------------------------------------------------------------------------
* next_long -- for load_seg only: the next longword of the executable in d0,
* and the flags for it. d1/a0-a1 are scratch. Goes to load_seg's failure if
* there is none.
*-----------------------------------------------------------------------------
next_long:
        tst.l   LS_LEFT(a4)
        bne.s   .have
        subq.l  #1,LS_COUNT(a4)
        beq     load_seg_fail
        move.l  LS_NEXT(a4),d1
        move.l  d1,d0
        addq.l  #1,d0
        beq     load_seg_fail
        move.l  d2,-(sp)
        move.l  #IDNAME_LOADSEG,d2
        bsr     read_checked
        move.l  (sp)+,d2
        tst.l   d0
        bne     load_seg_fail
        lea     MA_SECBUF(a4),a0
        move.l  LSB_NEXT(a0),LS_NEXT(a4)
        move.l  RB_SUMMEDLONGS(a0),d1     ; 1 to 128
        subq.l  #LSB_LOADDATA/4,d1
        bls     load_seg_fail
        move.l  d1,LS_LEFT(a4)
        lea     LSB_LOADDATA(a0),a0
        move.l  a0,LS_PTR(a4)
.have:
        subq.l  #1,LS_LEFT(a4)
        move.l  LS_PTR(a4),a0
        move.l  (a0)+,d0
        move.l  a0,LS_PTR(a4)
        tst.l   d0
        rts

*-----------------------------------------------------------------------------
* next_word -- likewise a word, as an unsigned longword. LS_ISHALF has to be
* clear before the first.
*-----------------------------------------------------------------------------
next_word:
        not.l   LS_ISHALF(a4)
        beq.s   .second
        bsr     next_long
        move.l  d0,LS_HALF(a4)
        clr.w   d0
        swap    d0
        tst.l   d0
        rts
.second:
        moveq   #0,d0
        move.w  LS_HALF+2(a4),d0
        rts

*=============================================================================
* Static data -- lives permanently in the board's own ROM window (this
* file header explains why that needs no patching). Placed after all
* code so no routine above accidentally falls through into it.
*=============================================================================

DevName:
        dc.b    "hostblk.device",0
        even

DevIdString:
        dc.b    "hostblk.device 1.0 (2026)",0
        even

NoFsText:
        dc.b    "hostblk: the CD is NOT mounted, as no file system for it (CD01) was started",10,0
        even

NoPartFsText:
        dc.b    "hostblk: no file system for a partition's type, neither in Kickstart nor on its disk",10,0
        even

BadFsText:
        dc.b    "hostblk: a file system in a disk's RDB could NOT be loaded",10,0
        even

FsResName:
        dc.b    "FileSystem.resource",0
        even

* dos/filehandler.h: struct DosEnvec for a CD. DE_HIGHCYL is filled in. A
* block is a cylinder.
CdEnv:
        dc.l    CD_ENV_LONGS-1             ; de_TableSize
        dc.l    CD_BLOCK/4                 ; de_SizeBlock, in longwords
        dc.l    0,1,1,1                    ; SecOrg, Surfaces, SectorPerBlock,
                                           ;   BlocksPerTrack
        dc.l    0,0,0                      ; Reserved, PreAlloc, Interleave
        dc.l    0,0                        ; LowCyl, HighCyl
        dc.l    20,MEMF_PUBLIC             ; NumBuffers, BufMemType
        dc.l    $7ffffe00,$fffffffe        ; MaxTransfer, Mask: the host copies
        dc.l    CD_BOOTPRI,ID_CD01         ; BootPri, DosType

ExpName:
        dc.b    "expansion.library",0
        even

* devices/newstyle.h: struct NSDeviceQueryResult's nsdqr_SupportedCommands
* -- a 0-terminated UWORD list of every command this driver answers.
* HD_SCSICMD is deliberately absent (not implemented -- file's end-of-
* file summary).
SupportedCmds:
        dc.w    CMD_READ,CMD_WRITE,CMD_UPDATE,CMD_FLUSH,CMD_CLEAR,CMD_RESET
        dc.w    TD_GETGEOMETRY,TD_CHANGENUM,TD_CHANGESTATE,TD_PROTSTATUS
        dc.w    TD_READ64,TD_WRITE64,TD_FORMAT,TD_FORMAT64
        dc.w    NSCMD_TD_READ64,NSCMD_TD_WRITE64,NSCMD_TD_FORMAT64
        dc.w    NSCMD_DEVICEQUERY
        dc.w    0
        even

* docs/hostblk-protocol.md section 6 order (index = hostblk error code);
* exec/errors.h and devices/trackdisk.h values (this file's equ block).
ErrTable:
        dc.b    0                          ; OK
        dc.b    TDERR_BadUnitNum            ; BAD_UNIT
        dc.b    TDERR_WriteProt             ; WRITE_PROTECTED
        dc.b    IOERR_NOCMD                 ; INVALID_COMMAND
        dc.b    IOERR_BADLENGTH             ; INVALID_LENGTH
        dc.b    IOERR_BADADDRESS            ; MISALIGNED
        dc.b    TDERR_SeekError             ; OUT_OF_RANGE
        dc.b    IOERR_BADADDRESS            ; BAD_ADDRESS
        dc.b    TDERR_NotSpecified          ; IO_ERROR
        even

* docs/hostblk-protocol.md section 4: UNIT_COUNT is 8 (also
* crates/machine-core/src/hostblk.rs's own `UNIT_COUNT`).
UNIT_COUNT      equ     8
