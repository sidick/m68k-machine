/*
 * inline/pcie.h -- client-side call stubs for pcie.library, written for
 * this project from the LVO table in docs/pcie-library.md section 3.1.
 *
 * Usage: define `struct Library *PCIEBase;` in the client, OpenLibrary
 * it, include this header. Each wrapper loads the documented registers
 * and does a jsr through the library base in A6. Every wrapper declares
 * D1/A0/A1 clobbered (scratch by AmigaOS convention); D2-D7/A2-A5 are
 * preserved by the callee.
 */

#ifndef INLINE_PCIE_H
#define INLINE_PCIE_H

#include <exec/types.h>
#include <exec/interrupts.h>
#include <utility/tagitem.h>
#include <libraries/pcie.h>

extern struct Library *PCIEBase;

/* One generic call: all five argument registers are always loaded (the
 * unused ones with 0), which is wasteful but obviously correct. */
#define PCIE_CALL(lvo, d0v, d1v, d2v, a0v, a1v) ({                         \
    register struct Library *_a6 __asm("a6") = PCIEBase;                   \
    register ULONG _d0 __asm("d0") = (ULONG)(d0v);                         \
    register ULONG _d1 __asm("d1") = (ULONG)(d1v);                         \
    register ULONG _d2 __asm("d2") = (ULONG)(d2v);                         \
    register ULONG _a0 __asm("a0") = (ULONG)(a0v);                         \
    register ULONG _a1 __asm("a1") = (ULONG)(a1v);                         \
    __asm volatile("jsr " #lvo "(%%a6)"                                    \
                   : "+r"(_d0), "+r"(_d1), "+r"(_a0), "+r"(_a1)            \
                   : "r"(_a6), "r"(_d2)                                    \
                   : "cc", "memory");                                      \
    _d0; })

static inline UWORD pci_bus(void)
{ return (UWORD)PCIE_CALL(-30, 0, 0, 0, 0, 0); }
static inline UBYTE pci_inb(APTR a)
{ return (UBYTE)PCIE_CALL(-36, 0, 0, 0, a, 0); }
static inline void pci_outb(UBYTE v, APTR a)
{ (void)PCIE_CALL(-42, v, 0, 0, a, 0); }
static inline UWORD pci_inw(APTR a)
{ return (UWORD)PCIE_CALL(-48, 0, 0, 0, a, 0); }
static inline void pci_outw(UWORD v, APTR a)
{ (void)PCIE_CALL(-54, v, 0, 0, a, 0); }
static inline ULONG pci_inl(APTR a)
{ return PCIE_CALL(-60, 0, 0, 0, a, 0); }
static inline void pci_outl(ULONG v, APTR a)
{ (void)PCIE_CALL(-66, v, 0, 0, a, 0); }

static inline struct pci_dev *pci_find_device(UWORD vendor, UWORD device,
                                              struct pci_dev *prev)
{ return (struct pci_dev *)PCIE_CALL(-90, vendor, device, 0, prev, 0); }
static inline struct pci_dev *pci_find_class(ULONG cls, struct pci_dev *prev)
{ return (struct pci_dev *)PCIE_CALL(-96, cls, 0, 0, prev, 0); }
static inline struct pci_dev *pci_find_slot(UBYTE bus, ULONG devfn)
{ return (struct pci_dev *)PCIE_CALL(-102, bus, devfn, 0, 0, 0); }

static inline UBYTE pci_read_config_byte(UBYTE reg, struct pci_dev *d)
{ return (UBYTE)PCIE_CALL(-108, reg, 0, 0, d, 0); }
static inline UWORD pci_read_config_word(UBYTE reg, struct pci_dev *d)
{ return (UWORD)PCIE_CALL(-114, reg, 0, 0, d, 0); }
static inline ULONG pci_read_config_long(UBYTE reg, struct pci_dev *d)
{ return PCIE_CALL(-120, reg, 0, 0, d, 0); }
static inline void pci_write_config_byte(UBYTE reg, UBYTE v, struct pci_dev *d)
{ (void)PCIE_CALL(-126, reg, v, 0, d, 0); }
static inline void pci_write_config_word(UBYTE reg, UWORD v, struct pci_dev *d)
{ (void)PCIE_CALL(-132, reg, v, 0, d, 0); }
static inline void pci_write_config_long(UBYTE reg, ULONG v, struct pci_dev *d)
{ (void)PCIE_CALL(-138, reg, v, 0, d, 0); }
static inline BOOL pci_set_master(struct pci_dev *d)
{ return (BOOL)PCIE_CALL(-144, 0, 0, 0, d, 0); }

static inline BOOL pci_add_intserver(struct Interrupt *i, struct pci_dev *d)
{ return (BOOL)PCIE_CALL(-150, 0, 0, 0, i, d); }
static inline void pci_rem_intserver(struct Interrupt *i, struct pci_dev *d)
{ (void)PCIE_CALL(-156, 0, 0, 0, i, d); }

static inline APTR pci_allocdma_mem(ULONG size, ULONG flags)
{ return (APTR)PCIE_CALL(-162, size, flags, 0, 0, 0); }
static inline void pci_freedma_mem(APTR buf, ULONG size)
{ (void)PCIE_CALL(-168, size, 0, 0, buf, 0); }
static inline APTR pci_logic_to_physic_addr(APTR a, struct pci_dev *d)
{ return (APTR)PCIE_CALL(-174, 0, 0, 0, a, d); }
static inline APTR pci_physic_to_logic_addr(APTR a, struct pci_dev *d)
{ return (APTR)PCIE_CALL(-180, 0, 0, 0, a, d); }
static inline BOOL pci_obtain_card(struct pci_dev *d)
{ return (BOOL)PCIE_CALL(-186, 0, 0, 0, d, 0); }
static inline void pci_release_card(struct pci_dev *d)
{ (void)PCIE_CALL(-192, 0, 0, 0, d, 0); }

static inline struct pci_dev *FindBoardA(struct pci_dev *prev,
                                         struct TagItem *tags)
{ return (struct pci_dev *)PCIE_CALL(-204, 0, 0, 0, prev, tags); }
static inline ULONG GetBoardAttrsA(struct pci_dev *d, struct TagItem *tags)
{ return PCIE_CALL(-210, 0, 0, 0, d, tags); }
static inline BOOL SetBoardAttrsA(struct pci_dev *d, struct TagItem *tags)
{ return (BOOL)PCIE_CALL(-216, 0, 0, 0, d, tags); }
static inline APTR AllocateDMAMemoryForBoard(struct pci_dev *d, ULONG size,
                                             ULONG flags)
{ return (APTR)PCIE_CALL(-222, size, flags, 0, d, 0); }
static inline void ReleaseDMAMemoryForBoard(struct pci_dev *d, APTR m,
                                            ULONG size)
{ (void)PCIE_CALL(-228, size, 0, 0, d, m); }
static inline APTR ObtainPCIRegion(struct pci_dev *d, ULONG region, ULONG size)
{ return (APTR)PCIE_CALL(-246, size, 0, 0, d, region); }
static inline void ReleasePCIRegion(struct pci_dev *d, APTR addr)
{ (void)PCIE_CALL(-252, 0, 0, 0, d, addr); }
static inline ULONG FindCapability(struct pci_dev *d, UBYTE cap)
{ return PCIE_CALL(-258, cap, 0, 0, d, 0); }
static inline ULONG FindExtCapability(struct pci_dev *d, UWORD cap)
{ return PCIE_CALL(-264, cap, 0, 0, d, 0); }
static inline LONG EnableMSI(struct pci_dev *d)
{ return (LONG)PCIE_CALL(-270, 0, 0, 0, d, 0); }
static inline LONG FLR(struct pci_dev *d)
{ return (LONG)PCIE_CALL(-282, 0, 0, 0, d, 0); }
static inline UBYTE ReadExtConfigByte(ULONG reg, struct pci_dev *d)
{ return (UBYTE)PCIE_CALL(-288, reg, 0, 0, d, 0); }
static inline UWORD ReadExtConfigWord(ULONG reg, struct pci_dev *d)
{ return (UWORD)PCIE_CALL(-294, reg, 0, 0, d, 0); }
static inline ULONG ReadExtConfigLong(ULONG reg, struct pci_dev *d)
{ return PCIE_CALL(-300, reg, 0, 0, d, 0); }
static inline void WriteExtConfigLong(ULONG reg, ULONG v, struct pci_dev *d)
{ (void)PCIE_CALL(-318, reg, v, 0, d, 0); }
static inline BOOL CheckSetINTxMask(struct pci_dev *d, BOOL mask)
{ return (BOOL)PCIE_CALL(-336, mask, 0, 0, d, 0); }
static inline LONG AllocIntVectors(struct pci_dev *d, ULONG min, ULONG max,
                                   ULONG flags)
{ return (LONG)PCIE_CALL(-342, min, max, flags, d, 0); }
static inline void FreeIntVectors(struct pci_dev *d)
{ (void)PCIE_CALL(-348, 0, 0, 0, d, 0); }
static inline LONG AddIntVectorServer(struct pci_dev *d, ULONG vec,
                                      struct Interrupt *i)
{ return (LONG)PCIE_CALL(-354, vec, 0, 0, d, i); }
static inline void RemIntVectorServer(struct pci_dev *d, ULONG vec,
                                      struct Interrupt *i)
{ (void)PCIE_CALL(-360, vec, 0, 0, d, i); }
static inline BOOL MaskIntVector(struct pci_dev *d, ULONG vec)
{ return (BOOL)PCIE_CALL(-366, vec, 0, 0, d, 0); }
static inline BOOL UnmaskIntVector(struct pci_dev *d, ULONG vec)
{ return (BOOL)PCIE_CALL(-372, vec, 0, 0, d, 0); }
static inline ULONG GetIntVectorType(struct pci_dev *d)
{ return PCIE_CALL(-378, 0, 0, 0, d, 0); }

#endif /* INLINE_PCIE_H */
