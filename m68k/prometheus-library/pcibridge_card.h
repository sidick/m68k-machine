/*
 * pcibridge_card.h -- the guest-side view of the pcibridge Zorro III
 * shim's register file (docs/pcibridge-protocol.md, protocol VERSION 2).
 *
 * Shared by prometheus.library (m68k/prometheus-library/) and the
 * PCIProbe tool (m68k/pciprobe/). Register semantics live in the
 * protocol document; this header only names the offsets and values so
 * the two guest halves cannot drift apart.
 *
 * Register idiom (same as every native card here, see
 * m68k/rtgboard-card/rtgboard_card.c's file-top comment): the bus is
 * byte-granular for the register file, u32 registers are four
 * big-endian byte lanes so a 68k move.l works directly, and byte-wide
 * registers respond only at the LOW byte of their 4-byte slot -- i.e.
 * at offset+3.
 *
 * Never hardcode the board's address: find it with
 * FindConfigDev(PCIBRIDGE_MANUFACTURER, PCIBRIDGE_PRODUCT) and use
 * cd_BoardAddr (docs/device-ledger.md, the rule for addresses).
 */

#ifndef PCIBRIDGE_CARD_H
#define PCIBRIDGE_CARD_H

/* AUTOCONFIG identity (docs/pcibridge-protocol.md section 1). */
#define PCIBRIDGE_MANUFACTURER 0x07DB
#define PCIBRIDGE_PRODUCT      6

/* The protocol version this header describes. prometheus.library
 * refuses any other value read back from PCIB_VERSION: the INTx
 * registers below are part of its contract, so a version-1 card is
 * positively rejected rather than half-used. */
#define PCIBRIDGE_PROTOCOL_VERSION 2

/* Register file offsets from the board base (u32 unless noted). */
#define PCIB_VERSION       0x00 /* R:  protocol version */
#define PCIB_CFG_ADDR      0x04 /* RW: bus<<20 | dev<<15 | fn<<12 | offset */
#define PCIB_CFG_WIDTH     0x08 /* RW byte (+3): access size 1, 2 or 4 */
#define PCIB_CFG_DATA      0x0C /* RW: staged write data / latched result */
#define PCIB_CFG_OP        0x10 /* W  byte (+3): 0 = read, 1 = write */
#define PCIB_CFG_STATUS    0x14 /* RW byte (+3): write-1-to-clear */
#define PCIB_APERTURE_BASE 0x18 /* RW: PCI address the aperture maps to */
#define PCIB_INTX_STATUS   0x1C /* R:  live INTA-D levels, bits 0-3 */
#define PCIB_INTX_ENABLE   0x20 /* RW: INT2 mask for those bits */
#define PCIB_INTX_TEST     0x24 /* RW: diagnostic line assertion, bits 0-3 */

/* Host layout registers (docs/pcibridge-protocol.md section 4a). Read-only,
 * and ZERO on a host that does not implement them -- the legacy contract,
 * where the library decides (docs/pci-library.md sections 2 and 2a). */
#define PCIB_FEATURES      0x28 /* R:  PCIB_FEAT_* bits */
#define PCIB_WINDOW_BASE   0x2C /* R:  PCI memory window to use for BARs */
#define PCIB_WINDOW_LEN    0x30 /* R:  its length (base + len <= 2^32) */
#define PCIB_DMA_COUNT     0x34 /* R:  valid PCIB_DMA_TABLE entries */
#define PCIB_DMA_TABLE     0x40 /* R:  up to 4 x 16 bytes: guest_base, len,
                                 *     bus_base_hi, bus_base_lo (u32 each) */

#define PCIB_FEAT_HOST_WINDOW      0x01UL /* WINDOW_* are valid */
#define PCIB_FEAT_BARS_PREASSIGNED 0x02UL /* keep the BARs firmware placed */
#define PCIB_FEAT_DMA_MAP          0x04UL /* bus address != guest address */
#define PCIB_FEAT_SLICES           0x08UL /* the aperture can be sliced */
#define PCIB_FEAT_MESSAGES         0x10UL /* the PCIB_MSG_* registers work */
#define PCIB_FEAT_PORTS            0x20UL /* the port window works */
#define PCIB_FEAT_CLAIMS           0x40UL /* the PCIB_CLAIM_* registers work */
#define PCIB_FEAT_DIRECT           0x80UL /* the PCIB_DIRECT_* registers work */

#define PCIB_DMA_REGIONS_MAX 4
#define PCIB_DMA_ENTRY_BYTES 16

/* Aperture slices (docs/pcibridge-protocol.md section 5a): with bit 0 of
 * SLICE_CONTROL set, the aperture is SLICE_COUNT equal slices, slice i
 * mapping to the 64-bit PCI address in SLICE_TABLE entry i (hi, then lo). */
#define PCIB_SLICE_CONTROL 0x80  /* RW byte (+3): bit 0 = sliced */
#define PCIB_SLICE_COUNT   0x84  /* R:  number of slices */
#define PCIB_SLICE_TABLE   0x100 /* RW: SLICE_COUNT x 8 bytes: base_hi, base_lo */
#define PCIB_SLICE_ENTRY_BYTES 8
#define PCIB_SLICES_MAX    128   /* the most this library will use */

/* Message interrupts, MSI and MSI-X (docs/pcibridge-protocol.md section 8a).
 * A slot is one bit; a function's vector n is the n-th lowest slot it holds. */
#define PCIB_MSG_FUNCTION  0x90  /* RW: bus<<20 | dev<<15 | fn<<12 */
#define PCIB_MSG_COUNT     0x94  /* RW: least<<16 | most vectors to allocate */
#define PCIB_MSG_SLOTS     0x98  /* RW: slots allocated / to open or close */
#define PCIB_MSG_OP        0x9C  /* W  byte (+3): PCIB_MSG_OP_* */
#define PCIB_MSG_STATUS    0xA0  /* R  byte (+3): PCIB_MSG_ST_* */
#define PCIB_MSG_PENDING   0xA4  /* RW: slots whose message came; W1C */
#define PCIB_MSG_ENABLE    0xA8  /* RW: which of them assert INT2 */
#define PCIB_MSG_TEST      0xAC  /* W:  diagnostic: act as if a message came */
#define PCIB_MSG_SLOTS_MAX 32

/* The host may draw on one of the functions until a driver claims it (section 8b). */
#define PCIB_CLAIM_FUNCTION 0xB0 /* RW: bus<<20 | dev<<15 | fn<<12 */
#define PCIB_CLAIM_OP       0xB4 /* W  byte (+3): PCIB_CLAIM_OP_* */
#define PCIB_CLAIM_STATUS   0xB8 /* R  byte (+3): PCIB_CLAIM_ST_* */
#define PCIB_CLAIM_OP_TAKE    1
#define PCIB_CLAIM_OP_RELEASE 2
#define PCIB_CLAIM_ST_WAITING 1
#define PCIB_CLAIM_ST_DONE    2
#define PCIB_CLAIM_ST_REFUSED 3

/* PCI memory outside the board, for what no slice can take (section 5c). */
#define PCIB_DIRECT_PCI_HIGH 0xC0 /* RW: the PCI address of the range */
#define PCIB_DIRECT_PCI_LOW  0xC4 /* RW */
#define PCIB_DIRECT_LEN      0xC8 /* RW: its length */
#define PCIB_DIRECT_OP       0xCC /* W  byte (+3): PCIB_DIRECT_OP_* */
#define PCIB_DIRECT_GUEST    0xD0 /* R:  the 68k's address for it, 0 = refused */
#define PCIB_DIRECT_OP_MAP    1
#define PCIB_DIRECT_OP_CLEAR  2
/* The product number of the ConfigDev that says so to the system. No board has it. */
#define PCIB_DIRECT_PRODUCT   11

#define PCIB_MSG_OP_ALLOC_MSIX  1
#define PCIB_MSG_OP_ALLOC_MSI   2
#define PCIB_MSG_OP_OPEN        3
#define PCIB_MSG_OP_CLOSE       4
#define PCIB_MSG_OP_RELEASE     5
#define PCIB_MSG_OP_RELEASE_ALL 6

#define PCIB_MSG_ST_OK      1
#define PCIB_MSG_ST_INVAL   2
#define PCIB_MSG_ST_NOTSUPP 3
#define PCIB_MSG_ST_NODEV   4
#define PCIB_MSG_ST_NOMEM   5
#define PCIB_MSG_ST_BUSY    6
#define PCIB_MSG_ST_IO      7

/* CFG_OP values. */
#define PCIB_OP_READ  0
#define PCIB_OP_WRITE 1

/* CFG_STATUS bits (mutually exclusive per op; W1C, ungated). */
#define PCIB_STATUS_REJECTED  0x01
#define PCIB_STATUS_COMPLETED 0x02

/* INTX_STATUS / INTX_ENABLE / INTX_TEST line bits. */
#define PCIB_INTX_A 0x01
#define PCIB_INTX_B 0x02
#define PCIB_INTX_C 0x04
#define PCIB_INTX_D 0x08

/* The BAR aperture: upper 8 MB of the 16 MB board window. An access at
 * board base + PCIB_APERTURE_OFFSET + k is a PCI memory-space access at
 * APERTURE_BASE + k, address-invariant at every width -- multi-byte
 * loads see little-endian device registers byte-swapped, and the
 * DRIVER swaps, exactly as on the real Prometheus bridge. */
#define PCIB_APERTURE_OFFSET 0x800000UL
#define PCIB_APERTURE_BYTES  0x800000UL

/* PCI I/O space (docs/pcibridge-protocol.md section 5b): board base +
 * PCIB_PORT_OFFSET + k is port k, with the aperture's rules for widths and byte
 * order. The host lets nobody at ports below PCIB_PORT_LOWEST. */
#define PCIB_PORT_OFFSET 0x400000UL
#define PCIB_PORT_BYTES  0x10000UL
#define PCIB_PORT_LOWEST 0x1000UL

/* prometheus.library's BAR allocation policy (docs/pci-library.md
 * section 2): 32-bit memory BARs assigned ascending from this PCI
 * memory-space base, the aperture banked there once at library init.
 * This is a PCI-bus-space policy constant, not a guest address --
 * everything CPU-visible still derives from the ConfigDev. */
#define PCIB_PCI_MEM_BASE  0x20000000UL
#define PCIB_PCI_MEM_BYTES PCIB_APERTURE_BYTES

#endif /* PCIBRIDGE_CARD_H */
