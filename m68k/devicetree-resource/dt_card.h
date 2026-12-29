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
#define DTB_ANNOUNCED_PRODUCT 12      /* no board has it: what the tree has us announce */
#define DTBOARD_PRODUCT      10       /* the system board (docs/system-board.md) ... */
#define DTBOARD_AT           0x10000UL /* ... and where on it the registers below are */
#define DTBOARD_SIZE         0x10000UL

#define DTB_MAGIC        0x00 /* RO: 'DTRE' */
#define DTB_VERSION      0x04 /* RO: 1 */
#define DTB_FDT_LEN      0x08 /* RO: blob length in bytes (0 until latched) */
#define DTB_FDT_OFFSET   0x0C /* RO: blob offset, from MAGIC */
#define DTB_LATCH        0x10 /* WO: a write covering the low-order byte (any
                          * 32-bit store) snapshots the live machine */
#define DTB_STATUS       0x14 /* RO: DTB_ST_* of the last latch */

#define DTB_MAGIC_VALUE  0x44545245UL /* 'DTRE' */
#define DTB_PROTOCOL_VERSION 1

#define DTB_ST_NEVER     0 /* LATCH not yet written */
#define DTB_ST_OK        1 /* tree generated; FDT_LEN/FDT_OFFSET valid */
#define DTB_ST_FAILED    2 /* generation failed (buffer too small ...) */

#define DTB_MAX_BLOB     0x8000UL /* the blob window's size */

/* The resource's public structures (docs/devicetree-resource.md section
 * 2a): byte offsets clients such as Emu68's ListDeviceTree read directly.
 * The resource asserts its structures against these at compile time, and
 * DTProbe reads by them, so the two cannot disagree. */
#define DT_BASE_EXEC      34
#define DT_BASE_ROOT      38
#define DT_BASE_NULL_NAME 42
#define DT_BASE_STRUCTS   46
#define DT_BASE_STRINGS   50
#define DT_NODE_NEXT      0
#define DT_NODE_PARENT    4
#define DT_NODE_NAME      8
#define DT_NODE_CHILD     12
#define DT_NODE_PROPS     16
#define DT_PROP_NEXT      0
#define DT_PROP_NAME      4
#define DT_PROP_LEN       8
#define DT_PROP_VALUE     12

/* FDT structure-block tokens (Devicetree Specification v0.4 §5.4), for the
 * resource's parser and DTProbe's raw read of the block. */
#define DT_TOK_BEGIN_NODE 1UL
#define DT_TOK_END_NODE   2UL
#define DT_TOK_PROP       3UL
#define DT_TOK_NOP        4UL
#define DT_TOK_END        9UL

#endif
