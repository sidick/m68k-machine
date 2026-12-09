/*
 * libraries/pcie.h -- the public interface of pcie.library (and its
 * bcmpcie.library alias): struct pci_dev, the PRM_* tag values, the
 * PCIE_ERR_* codes and the flag constants.
 *
 * Written for this project from docs/pcie-library.md (section 3, the
 * ABI), not copied from any third-party header. The NUMBERS and the
 * struct layout are the compatibility contract with existing m68k PCI
 * drivers; the text is ours.
 */

#ifndef LIBRARIES_PCIE_H
#define LIBRARIES_PCIE_H

#include <exec/types.h>
#include <exec/nodes.h>

/* ---- struct pci_dev (docs/pcie-library.md section 3.2) ------------- */

#pragma pack(push, 2)
struct pci_dev {
    void           *bus;          /* opaque */
    struct pci_dev *next;         /* private */
    struct pci_dev *pred;         /* private */
    UBYTE           devfn;        /* (device << 3) | function */
    UBYTE           kludgefill;
    UWORD           vendor;
    UWORD           device;
    ULONG           devclass;     /* base<<16 | sub<<8 | interface */
    ULONG           hdr_type;
    UWORD           master;       /* mirrors config COMMAND */
    ULONG           irq;          /* nonzero iff the function interrupts */
    ULONG           base_address[6];
    ULONG           base_size[6];
    ULONG           rom_address;
    ULONG           rom_size;
    void           *reserved;
    UBYTE          *legacy_io;
    struct Node    *owner;
};
#pragma pack(pop)

/* ---- error codes (section 3.3) ------------------------------------- */

#define PCIE_OK          0
#define PCIE_ERR_INVAL  (-1)
#define PCIE_ERR_BUSY   (-2)
#define PCIE_ERR_NODEV  (-3)
#define PCIE_ERR_NOTSUPP (-4)
#define PCIE_ERR_NOMEM  (-5)
#define PCIE_ERR_IO     (-6)

/* ---- flags (section 3.4) ------------------------------------------- */

#define PCI_IRQ_INTX       1UL
#define PCI_IRQ_MSI        2UL
#define PCI_IRQ_MSIX       4UL
#define PCI_IRQ_ALL_TYPES  (PCI_IRQ_INTX | PCI_IRQ_MSI | PCI_IRQ_MSIX)

#define MEM_PCI            0x1UL
#define MEM_NONCACHEABLE   0x2UL
#define MEM_24BITDMA       0x4UL

#define MIN_OPENPCI_VERSION 3
#define PCIE_BUS_ID         0x80  /* what pci_bus() returns */

/* ---- tags (section 5) ----------------------------------------------- */

#define PRM_Vendor          0x6eda0000UL
#define PRM_Device          0x6eda0001UL
#define PRM_Revision        0x6eda0002UL
#define PRM_Class           0x6eda0003UL
#define PRM_SubClass        0x6eda0004UL
#define PRM_BoardOwner      0x6eda0005UL
#define PRM_SlotNumber      0x6eda0006UL
#define PRM_FunctionNumber  0x6eda0007UL
#define PRM_BusNumber       0x6eda0008UL
#define PRM_HeaderType      0x6eda0009UL
#define PRM_SubsysVendor    0x6eda000aUL
#define PRM_SubsysID        0x6eda000bUL
#define PRM_Interface       0x6eda000cUL
#define PRM_InterruptPin    0x6eda000dUL
#define PRM_LegacyIOSpace   0x6eda000eUL
#define PRM_PCIToHostOffset 0x6eda000fUL
#define PRM_MemoryAddr0     0x6eda0010UL
#define PRM_MemoryAddr1     0x6eda0011UL
#define PRM_MemoryAddr2     0x6eda0012UL
#define PRM_MemoryAddr3     0x6eda0013UL
#define PRM_MemoryAddr4     0x6eda0014UL
#define PRM_MemoryAddr5     0x6eda0015UL
#define PRM_ROM_Address     0x6eda0016UL
#define PRM_InterruptLine   0x6eda001dUL
#define PRM_ConfigArea      0x6eda001eUL
#define PRM_MemorySize0     0x6eda0020UL
#define PRM_MemorySize1     0x6eda0021UL
#define PRM_MemorySize2     0x6eda0022UL
#define PRM_MemorySize3     0x6eda0023UL
#define PRM_MemorySize4     0x6eda0024UL
#define PRM_MemorySize5     0x6eda0025UL
#define PRM_ROM_Size        0x6eda0026UL
#define PRM_MemoryFlags0    0x6eda0030UL
#define PRM_MemoryFlags1    0x6eda0031UL
#define PRM_MemoryFlags2    0x6eda0032UL
#define PRM_MemoryFlags3    0x6eda0033UL
#define PRM_MemoryFlags4    0x6eda0034UL
#define PRM_MemoryFlags5    0x6eda0035UL
#define PRM_ROM_Flags       0x6eda0036UL
#define PRM_PCIMemWindowLow  0x6eda0050UL
#define PRM_PCIMemWindowHigh 0x6eda0051UL
#define PRM_MemRangeLower   0x6eda1000UL
#define PRM_MemRangeUpper   0x6eda1001UL

#endif /* LIBRARIES_PCIE_H */
