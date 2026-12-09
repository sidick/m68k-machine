/* SPDX-License-Identifier: MIT
 *
 * dt_card.h -- the dtboard card's register file, shared by the guest
 * resource, the probe and (as constants mirrored in crates/machine-core/
 * src/dtboard.rs) the host. The contract is docs/devicetree-resource.md
 * section 3; this header restates it for C.
 *
 * One hot longword per 4-byte slot, big-endian, accessed as 32-bit reads.
 */
#ifndef DT_CARD_H
#define DT_CARD_H

#define DTBOARD_MANUFACTURER 0x07DB
#define DTBOARD_PRODUCT      8

#define DTB_MAGIC        0x00 /* RO: 'DTRE' */
#define DTB_VERSION      0x04 /* RO: 1 */
#define DTB_FDT_LEN      0x08 /* RO: blob length in bytes (0 until latched) */
#define DTB_FDT_OFFSET   0x0C /* RO: blob offset within the board */
#define DTB_LATCH        0x10 /* WO: a write covering the low-order byte (any
                          * 32-bit store) snapshots the live machine */
#define DTB_STATUS       0x14 /* RO: DTB_ST_* of the last latch */

#define DTB_MAGIC_VALUE  0x44545245UL /* 'DTRE' */
#define DTB_PROTOCOL_VERSION 1

#define DTB_ST_NEVER     0 /* LATCH not yet written */
#define DTB_ST_OK        1 /* tree generated; FDT_LEN/FDT_OFFSET valid */
#define DTB_ST_FAILED    2 /* generation failed (buffer too small ...) */

#define DTB_MAX_BLOB     0x8000UL /* the blob window's size */

#endif
