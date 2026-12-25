/*
 * prometheus_library.h -- internal (non-public) structures for
 * prometheus.library: the library base and the per-function board
 * record that PCIBoard* opaquely points to.
 *
 * This is NOT part of the fixed seam (pcibridge_card.h, the public
 * include tree): those are the caller-visible/hardware contract and
 * must not change here. This header only exists to share the
 * library's own private layout between prometheus_library.c and
 * nothing else (no caller ever includes it, exactly as
 * rtgboard_card.h's register/struct split is private to
 * rtgboard_card.c's own translation unit, though that one happens to
 * also carry public register offsets -- this one carries none of
 * those, they live in pcibridge_card.h instead).
 */

#ifndef PROMETHEUS_LIBRARY_H
#define PROMETHEUS_LIBRARY_H

#include <exec/types.h>
#include <exec/libraries.h>
#include <exec/execbase.h>
#include <libraries/configvars.h>

#include "pcibridge_card.h"

/* Fixed cap on recorded PCI functions (docs/pci-library.md section 2 /
 * this increment's brief): allocated once, up front, in LibInit. Bus 0
 * only, 32 devices * up to 8 functions could in principle exceed this,
 * but every real topology this machine presents (the virtual root
 * bridge plus one virtio-net stub, docs/pcibridge-protocol.md section
 * 2) is nowhere near it -- the cap exists so enumeration can never run
 * away, not because it is expected to bind. */
#define PRM_MAX_BOARDS 32

/* One recorded PCI function -- the opaque object behind every PCIBoard*
 * this library hands to callers. Never exposed by definition to
 * drivers: they only ever see PCIBoard* (typedef VOID in
 * libraries/prometheus.h), exactly like the real SDK. */
struct PciFunction {
    UBYTE Bus;
    UBYTE Dev;
    UBYTE Fn;
    UBYTE IntPin;        /* 0 = none, 1-4 = INTA-D (config offset 0x3D) */

    UWORD Vendor;
    UWORD Device;
    UBYTE Revision;
    UBYTE Class;
    UBYTE SubClass;

    /* Where each memory BAR is (docs/pci-library.md section 2): its PCI
     * bus address (BarHi:BarPci), its size, and the CPU address a driver
     * uses. BarSize and BarCpu are 0 for one that cannot be used: an
     * unimplemented one, one there was no room for, an I/O BAR on a host without
     * port I/O. BarHi is only ever nonzero for a 64-bit BAR a real host's firmware
     * put above 4 GiB. For an I/O BAR, BarIo is set and BarPci is a port. */
    ULONG BarPci[6];
    ULONG BarHi[6];
    ULONG BarSize[6];
    ULONG BarCpu[6];
    BOOL BarIo[6];

    /* Somebody has written COMMAND, or added a server, since the board was
     * last nobody's: it reads as it is. Until then, or a driver claims the
     * board, bus mastering reads as on (section 2a). */
    BOOL CommandTaken;
    BOOL MasterTold;     /* the log has it that mastering only reads as on */

    /* Interrupt servers added for this function (section 5). */
    UWORD IntServers;

    /* PRM_BoardOwner (V2 tag): NULL until some driver claims the
     * board via Prm_SetBoardAttrsTagList. */
    APTR Owner;
};

/* One stretch of guest RAM, and the bus address its first byte has. */
struct DmaRegion {
    ULONG Guest;
    ULONG Len;
    ULONG BusHi;
    ULONG BusLo;
};

/* The library base -- this library's analogue of rtgboard_card.h's
 * struct CardBase, sized via InitTab[0] and zeroed by exec before
 * LibInit runs (so every field below not explicitly set by LibInit
 * starts at a well-defined 0/NULL). */
struct PrometheusBase {
    struct Library LibBase;

    struct ExecBase *ExecBase;
    APTR SegList;               /* APTR, not BPTR -- see LibInit's comment */

    struct ConfigDev *Card;     /* ours until expunge: release_card */
    UBYTE *RegisterBase;        /* pcibridge board's cd_BoardAddr */
    APTR PortCpuBase;           /* where port 0 is; NULL: no port I/O */
    APTR ApertureCpuBase;       /* RegisterBase + PCIB_APERTURE_OFFSET */

    struct PciFunction *Boards; /* AllocMem'd once, PRM_MAX_BOARDS entries */
    ULONG BoardCount;           /* functions actually recorded, <= PRM_MAX_BOARDS */

    /* On a real host the BARs are its firmware's, within the window it names
     * (section 2a). Otherwise the library places them in its own 8 MB. */
    BOOL  HostLayout;
    BOOL  NoPlacement;          /* a real host that does not say: none usable */
    ULONG WindowBase;           /* HostLayout only, both */
    ULONG WindowLast;           /* its last byte, so it may end at 4 GiB */

    /* The aperture's slices, on such a host only (docs/pcibridge-
     * protocol.md section 5a). SliceCount 0: one bank. SliceEnd is one past
     * the last slice of the run a slice is in, 0 for a free one. */
    ULONG SliceCount;
    ULONG SliceBytes;
    ULONG SliceHi[PCIB_SLICES_MAX];
    ULONG SliceLo[PCIB_SLICES_MAX];
    ULONG SliceEnd[PCIB_SLICES_MAX];

    /* What a device calls the machine's RAM (section 4). Without DmaMapped,
     * what the CPU calls it. */
    BOOL  DmaMapped;
    ULONG DmaCount;
    struct DmaRegion Dma[PCIB_DMA_REGIONS_MAX];
};

#endif /* PROMETHEUS_LIBRARY_H */
