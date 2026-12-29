/* SPDX-License-Identifier: MIT
 *
 * devicetree_resource.c -- devicetree.resource for m68k-machine
 * (GitHub issue #19).
 *
 * Written from docs/devicetree-resource.md, which records the ABI and the
 * design; it is NOT derived from any third-party source (the Emu68
 * implementation is MPL-2.0 and sits behind the licensing firewall in
 * CLAUDE.md). Section numbers in comments refer to that document.
 *
 * ROM-safe by construction (the same rule as pcie.library): no writable
 * statics. Everything mutable lives in AllocMem'd memory reached through
 * the resource base; the only file-scope objects are const tables and
 * strings. exec is reached through the architectural pointer at address 4.
 *
 * The blob is INPUT (section 5): it is copied out of the card's window
 * into memory this resource owns, then validated token by token with every
 * offset and length checked against the copy, before a single node is
 * built. A blob that fails any check registers nothing: the resource
 * declines to start (returns NULL) and frees what it took.
 */

#include <exec/types.h>
#include <exec/resident.h>
#include <exec/libraries.h>
#include <exec/execbase.h>
#include <exec/memory.h>
#include <proto/exec.h>
#include <proto/expansion.h>
#include <libraries/configvars.h>
#include <stdarg.h>

#include "dt_card.h"

#undef SysBase
#define SysBase (*(struct ExecBase **)4UL)

#define DT_VERSION  1
#define DT_REVISION 4
#define DT_PRIORITY 100

static const char name_dt[] = "devicetree.resource";
static const char id_dt[] =
    "$VER: devicetree.resource 1.4 (29.12.2026) m68k-machine\r\n";
static const char exp_name[] = "expansion.library";
static const char null_str[] = "(null)";
static const char mem_name[] = "Fast Memory";

/* RAM without a board: above the 24-bit bus and below 2 GB (section 4a). */
#define MEM_LOWEST  0x01000000UL
#define MEM_HIGHEST 0x80000000UL

/* ---- diagnostics (RawDoFmt -> RawPutChar; same sink as pcie.library) --- */

extern void dt_putch(void);

static void dbg(const char *fmt, ...)
{
    va_list ap;

    va_start(ap, fmt);
    RawDoFmt((CONST_STRPTR)fmt, (APTR)ap, (void (*)())dt_putch, NULL);
    va_end(ap);
}

/* ---- the parsed tree; handles are pointers to these ------------------
 * The leading fields are public ABI (section 2a): clients such as Emu68's
 * ListDeviceTree walk them directly, so their order and offsets are fixed.
 * Private fields come after them. */

struct DtProp {
    struct DtProp *next;
    const char *name;
    ULONG len;
    const UBYTE *value; /* NULL when the property is empty */
};

struct DtNode {
    struct DtNode *next;       /* next sibling, document order */
    struct DtNode *parent;
    const char *name;          /* full name, including any @unit */
    struct DtNode *child;      /* first child */
    struct DtProp *props;
    /* private */
    struct DtNode *last_child; /* build-time append point */
    struct DtProp *last_prop;
};

struct DtBase {
    struct Library lib;
    struct ExecBase *exec;
    struct DtNode *root;
    const char *null_name;     /* what the name calls return for NULL */
    const ULONG *structs;      /* the owned blob's structure block */
    const char *strings;       /* the owned blob's strings block */
    /* private */
    UBYTE *blob;               /* the owned copy */
    ULONG blob_size;           /* allocation size, for freeing */
    APTR arena;                /* nodes + props, one allocation */
    ULONG arena_size;
};

/* The section 2a offsets, held at compile time: a field moved or a
 * toolchain that pads differently fails the build, not a client. */
#define AT(type, field, off) \
    _Static_assert(__builtin_offsetof(struct type, field) == (off), #type "." #field)
AT(DtProp, next, DT_PROP_NEXT);
AT(DtProp, name, DT_PROP_NAME);
AT(DtProp, len, DT_PROP_LEN);
AT(DtProp, value, DT_PROP_VALUE);
AT(DtNode, next, DT_NODE_NEXT);
AT(DtNode, parent, DT_NODE_PARENT);
AT(DtNode, name, DT_NODE_NAME);
AT(DtNode, child, DT_NODE_CHILD);
AT(DtNode, props, DT_NODE_PROPS);
AT(DtBase, exec, DT_BASE_EXEC);
AT(DtBase, root, DT_BASE_ROOT);
AT(DtBase, null_name, DT_BASE_NULL_NAME);
AT(DtBase, structs, DT_BASE_STRUCTS);
AT(DtBase, strings, DT_BASE_STRINGS);
#undef AT

/* ---- FDT validation + build (section 5) ------------------------------ */

#define FDT_MAGIC      0xd00dfeedUL
#define MAX_DEPTH      16
#define MAX_ITEMS      4096UL

/* The blob is at least longword-aligned (AllocMem), and every offset the
 * format uses is checked 4-aligned, so these are aligned loads. */
static BOOL be32(const UBYTE *b, ULONG total, ULONG off, ULONG *out)
{
    if (off > total || total - off < 4)
        return FALSE;
    *out = ((ULONG)b[off] << 24) | ((ULONG)b[off + 1] << 16) |
           ((ULONG)b[off + 2] << 8) | (ULONG)b[off + 3];
    return TRUE;
}

/* Validate the whole blob; with `arena` non-NULL also build the tree into
 * it (nodes first, then props, sized from a counting pass). Returns TRUE
 * on success and the totals in *nodes / *props. */
static BOOL parse_fdt(const UBYTE *blob, ULONG blob_len, APTR arena,
                      struct DtNode **root_out, ULONG *nodes_out,
                      ULONG *props_out)
{
    ULONG total, struct_off, str_off, rsv_off, version, last_comp;
    ULONG str_len, struct_len;
    const UBYTE *s, *strs;
    ULONG at = 0, depth = 0, items = 0, nodes = 0, props = 0;
    BOOL root_closed = FALSE;
    struct DtNode *stack[MAX_DEPTH];
    struct DtNode *node_pool = NULL;
    struct DtProp *prop_pool = NULL;

    if (!be32(blob, blob_len, 0, &total) || total != FDT_MAGIC)
        return FALSE;
    if (!be32(blob, blob_len, 4, &total) ||
        !be32(blob, blob_len, 8, &struct_off) ||
        !be32(blob, blob_len, 12, &str_off) ||
        !be32(blob, blob_len, 16, &rsv_off) ||
        !be32(blob, blob_len, 20, &version) ||
        !be32(blob, blob_len, 24, &last_comp) ||
        !be32(blob, blob_len, 32, &str_len) ||
        !be32(blob, blob_len, 36, &struct_len))
        return FALSE;
    if (total < 40 || total > blob_len)
        return FALSE;
    if (last_comp > 17 || version < last_comp || version < 16)
        return FALSE;
    if (struct_off > total || struct_len > total - struct_off ||
        str_off > total || str_len > total - str_off ||
        rsv_off > total || total - rsv_off < 16 ||
        (struct_off & 3) || (struct_len & 3))
        return FALSE;

    s = blob + struct_off;
    strs = blob + str_off;

    if (arena) {
        node_pool = (struct DtNode *)arena;
        prop_pool = (struct DtProp *)(node_pool + *nodes_out);
    }

    for (;;) {
        ULONG tok;

        if (!be32(s, struct_len, at, &tok))
            return FALSE;
        at += 4;
        switch (tok) {
        case DT_TOK_BEGIN_NODE: {
            ULONG n = 0, padded;
            struct DtNode *node = NULL;

            if (root_closed || depth >= MAX_DEPTH)
                return FALSE;
            while (at + n < struct_len && s[at + n] != 0)
                n++;
            if (at + n >= struct_len)
                return FALSE; /* unterminated */
            padded = (n + 1 + 3) & ~3UL;
            if (padded > struct_len - at)
                return FALSE;
            if (++items > MAX_ITEMS)
                return FALSE;
            if (node_pool) {
                node = node_pool++;
                node->name = (const char *)(s + at);
                node->parent = depth ? stack[depth - 1] : NULL;
                if (node->parent) {
                    if (node->parent->last_child)
                        node->parent->last_child->next = node;
                    else
                        node->parent->child = node;
                    node->parent->last_child = node;
                } else {
                    *root_out = node;
                }
            }
            stack[depth++] = node;
            nodes++;
            at += padded;
            break;
        }
        case DT_TOK_END_NODE:
            if (depth == 0)
                return FALSE;
            depth--;
            if (depth == 0)
                root_closed = TRUE;
            break;
        case DT_TOK_PROP: {
            ULONG len, nameoff, pad, n = 0;

            if (depth == 0)
                return FALSE;
            if (!be32(s, struct_len, at, &len) ||
                !be32(s, struct_len, at + 4, &nameoff))
                return FALSE;
            at += 8;
            if (len > struct_len - at)
                return FALSE;
            pad = (len + 3) & ~3UL;
            if (pad > struct_len - at)
                return FALSE;
            if (nameoff >= str_len)
                return FALSE;
            while (nameoff + n < str_len && strs[nameoff + n] != 0)
                n++;
            if (nameoff + n >= str_len)
                return FALSE; /* unterminated name */
            if (++items > MAX_ITEMS)
                return FALSE;
            if (prop_pool) {
                struct DtNode *owner = stack[depth - 1];
                struct DtProp *p = prop_pool++;

                p->name = (const char *)(strs + nameoff);
                p->value = len ? s + at : NULL;
                p->len = len;
                if (owner->last_prop)
                    owner->last_prop->next = p;
                else
                    owner->props = p;
                owner->last_prop = p;
            }
            props++;
            at += pad;
            break;
        }
        case DT_TOK_NOP:
            break;
        case DT_TOK_END:
            if (depth != 0 || !root_closed)
                return FALSE;
            *nodes_out = nodes;
            *props_out = props;
            return TRUE;
        default:
            return FALSE;
        }
    }
}

/* ---- the eleven calls (section 2) ------------------------------------ */

#define REG(r) __asm(#r)

static BOOL comp_matches(const char *name, const char *comp, ULONG clen)
{
    ULONG i;

    for (i = 0; i < clen; i++)
        if (name[i] != comp[i])
            return FALSE;
    return name[clen] == 0 || name[clen] == '@';
}

static APTR L_OpenKey(const char *path REG(a0), struct DtBase *b REG(a6))
{
    struct DtNode *cur = b->root;

    if (!path || path[0] != '/')
        return NULL;
    for (;;) {
        const char *comp;
        ULONG clen = 0;
        struct DtNode *c;

        while (*path == '/')
            path++;
        if (*path == 0)
            return cur;
        comp = path;
        while (path[clen] && path[clen] != '/')
            clen++;
        for (c = cur->child; c; c = c->next)
            if (comp_matches(c->name, comp, clen))
                break;
        if (!c)
            return NULL;
        cur = c;
        path += clen;
    }
}

static void L_CloseKey(APTR key REG(a0), struct DtBase *b REG(a6))
{
    (void)key;
    (void)b;
}

static APTR L_GetChild(struct DtNode *key REG(a0), struct DtNode *prev REG(a1),
                       struct DtBase *b REG(a6))
{
    if (prev)
        return prev->next;
    return (key ? key : b->root)->child;
}

static APTR L_FindProperty(struct DtNode *key REG(a0), const char *name REG(a1),
                           struct DtBase *b REG(a6))
{
    struct DtProp *p;

    (void)b;
    if (!key || !name)
        return NULL;
    for (p = key->props; p; p = p->next) {
        const char *x = p->name, *y = name;

        while (*x && *x == *y) {
            x++;
            y++;
        }
        if (*x == 0 && *y == 0)
            return p;
    }
    return NULL;
}

static APTR L_GetProperty(struct DtNode *key REG(a0), struct DtProp *prev REG(a1),
                          struct DtBase *b REG(a6))
{
    if (prev)
        return prev->next;
    return (key ? key : b->root)->props;
}

static ULONG L_GetPropLen(struct DtProp *p REG(a0), struct DtBase *b REG(a6))
{
    (void)b;
    return p ? p->len : 0;
}

static const char *L_GetPropName(struct DtProp *p REG(a0), struct DtBase *b REG(a6))
{
    (void)b;
    return p && p->name ? p->name : null_str;
}

static const UBYTE *L_GetPropValue(struct DtProp *p REG(a0), struct DtBase *b REG(a6))
{
    (void)b;
    return p ? p->value : NULL;
}

static APTR L_GetParent(struct DtNode *key REG(a0), struct DtBase *b REG(a6))
{
    return key ? key->parent : b->root;
}

static const char *L_GetKeyName(struct DtNode *key REG(a0), struct DtBase *b REG(a6))
{
    (void)b;
    return key && key->name ? key->name : null_str;
}

static APTR L_FindPropertyRecursive(struct DtNode *key REG(a0),
                                    const char *name REG(a1),
                                    struct DtBase *b REG(a6))
{
    while (key) {
        APTR p = L_FindProperty(key, name, b);

        if (p)
            return p;
        key = key->parent;
    }
    return NULL;
}

/* Eleven calls, no standard Open/Close/Expunge/Reserved slots (a
 * resource): the first is at -6. */
static const APTR FuncTab[] = {
    (APTR)L_OpenKey, (APTR)L_CloseKey, (APTR)L_GetChild,
    (APTR)L_FindProperty, (APTR)L_GetProperty, (APTR)L_GetPropLen,
    (APTR)L_GetPropName, (APTR)L_GetPropValue, (APTR)L_GetParent,
    (APTR)L_GetKeyName, (APTR)L_FindPropertyRecursive, (APTR)-1L
};

/* ---- resident init ---------------------------------------------------- */

static void free_base_parts(struct DtBase *b)
{
    if (b->arena)
        FreeMem(b->arena, b->arena_size);
    if (b->blob)
        FreeMem(b->blob, b->blob_size);
}

/* Whether the longword at p keeps what is written to it. */
static BOOL is_ram(volatile ULONG *p)
{
    ULONG was = *p, ok;

    *p = 0x5AA5C33CUL;
    ok = *p == 0x5AA5C33CUL;
    *p = 0xA55A3CC3UL;
    ok = ok && *p == 0xA55A3CC3UL;
    *p = was;
    return (BOOL)ok;
}

/* AROS runs with the 68040's MMU on, over the memory that it knew at the
 * start, and any other is a bus error. Its kernel.resource maps more
 * (section 4a). Kickstart has no such resource, and needs none. */
static BOOL map_for_aros(ULONG base, ULONG size)
{
    APTR kernel = OpenResource((CONST_STRPTR)"kernel.resource");
    register LONG ok __asm("d0");
    register APTR virt __asm("a0") = (APTR)base;
    register APTR phys __asm("a1") = (APTR)base;
    register ULONG flags __asm("d1") = 0x0700; /* read, write, execute */
    register APTR a6 __asm("a6") = kernel;

    if (!kernel)
        return TRUE;
    ok = (LONG)size;
    __asm volatile("jsr %%a6@(-96)" /* KrnMapGlobal(), its 16th */
                   : "+r"(ok), "+r"(virt), "+r"(phys), "+r"(flags)
                   : "r"(a6) : "cc", "memory");
    return (BOOL)(ok != 0);
}

/* Give exec the RAM that the tree marks as announced by no board (section
 * 4a). Expansion adds a memory board's; nobody else would add this. */
static void add_memory(struct DtBase *b)
{
    struct DtNode *n;

    for (n = L_GetChild(b->root, NULL, b); n; n = L_GetChild(b->root, n, b)) {
        struct DtProp *reg = L_FindProperty(n, "reg", b);
        const ULONG *v;
        struct MemHeader *mh;
        ULONG base, size;
        BOOL known = FALSE;

        if (!L_FindProperty(n, "m68k,add-memory", b))
            continue;
        if (!reg || L_GetPropLen(reg, b) != 8) {
            dbg("devicetree.resource: memory NOT added: no reg of 8 bytes\n");
            continue;
        }
        v = (const ULONG *)L_GetPropValue(reg, b);
        base = v[0];
        size = v[1];
        if (base < MEM_LOWEST || base >= MEM_HIGHEST || (base & 0xFFF) ||
            size < 0x1000 || (size & 0xFFF) || size > MEM_HIGHEST - base) {
            dbg("devicetree.resource: memory NOT added: %ld bytes at $%08lx "
                "is out of range\n", (LONG)size, base);
            continue;
        }
        Forbid();
        for (mh = (struct MemHeader *)SysBase->MemList.lh_Head;
             mh->mh_Node.ln_Succ; mh = (struct MemHeader *)mh->mh_Node.ln_Succ)
            if ((ULONG)mh->mh_Lower < base + size && base < (ULONG)mh->mh_Upper)
                known = TRUE;
        Permit();
        if (known) {
            dbg("devicetree.resource: memory NOT added: exec has some at $%08lx\n",
                base);
            continue;
        }
        if (!map_for_aros(base, size)) {
            dbg("devicetree.resource: memory NOT added: AROS did not map $%08lx\n",
                base);
            continue;
        }
        if (!is_ram((volatile ULONG *)base) ||
            !is_ram((volatile ULONG *)(base + size - 4))) {
            dbg("devicetree.resource: memory NOT added: no RAM at $%08lx\n", base);
            continue;
        }
        /* As expansion adds a board's. The header goes at its start. */
        AddMemList(size, MEMF_FAST | MEMF_PUBLIC, 0, (APTR)base, (STRPTR)mem_name);
        dbg("devicetree.resource: added %ld bytes of memory at $%08lx\n",
            (LONG)size, base);
    }
}

/* Put what the tree marks into expansion's list, as if a board were there (section 4b).
 * 68040.library maps what is in that list and exec's memory, and all other addresses to one
 * page of RAM, without a word. It comes after this. */
static void announce(struct DtBase *b)
{
    struct Library *ExpansionBase = OpenLibrary((CONST_STRPTR)exp_name, 36);
    struct DtNode *n;

    if (!ExpansionBase)
        return;
    for (n = L_GetChild(b->root, NULL, b); n; n = L_GetChild(b->root, n, b)) {
        struct DtProp *reg = L_FindProperty(n, "reg", b);
        struct ConfigDev *cd = NULL;
        const ULONG *v;

        if (!L_FindProperty(n, "m68k,announce", b))
            continue;
        v = reg && L_GetPropLen(reg, b) == 8 ? (const ULONG *)L_GetPropValue(reg, b) : NULL;
        if (!v || v[0] < MEM_HIGHEST || (v[0] & 0xFFF) || !v[1] || (v[1] & 0xFFF) ||
            v[1] - 1 > 0xFFFFFFFFUL - v[0]) {
            dbg("devicetree.resource: NOT announced: reg is not whole pages above 2 GB\n");
            continue;
        }
        if (!(cd = AllocConfigDev())) {
            dbg("devicetree.resource: NOT announced: out of memory\n");
            continue;
        }
        cd->cd_Rom.er_Type = ERT_ZORROIII;
        cd->cd_Rom.er_Product = DTB_ANNOUNCED_PRODUCT;
        cd->cd_Rom.er_Flags = ERFF_ZORRO_III;
        cd->cd_Rom.er_Manufacturer = DTBOARD_MANUFACTURER;
        cd->cd_BoardAddr = (APTR)v[0];
        cd->cd_BoardSize = v[1];
        AddConfigDev(cd);
        dbg("devicetree.resource: announced %ld bytes at $%08lx\n", (LONG)v[1], v[0]);
    }
    CloseLibrary(ExpansionBase);
}

/* CONTRACT with the board-ROM loader (the same one pcie.library keeps):
 * returns a base whose lib_IdString points into this image (started), the
 * base of a resource that was already present (shared), or NULL
 * (declined). Every NULL return happens before anything is registered, and
 * frees what was taken, because the loader then frees THIS image. */
static struct Library *init_resident(APTR seglist REG(a0),
                                     struct ExecBase *sys REG(a6))
{
    struct Library *existing;
    struct Library *ExpansionBase;
    struct ConfigDev *cd = NULL, *found = NULL;
    volatile UBYTE *regs;
    struct DtBase *b;
    ULONG len, off, status, board_size, i, nodes = 0, props = 0;
    UBYTE *copy;

    (void)sys;

    Forbid();
    existing = (struct Library *)FindName(&SysBase->ResourceList, (STRPTR)name_dt);
    Permit();
    if (existing)
        return existing;

    dbg("devicetree.resource: init entry\n");

    ExpansionBase = OpenLibrary((CONST_STRPTR)exp_name, 36);
    if (!ExpansionBase) {
        dbg("devicetree.resource: init: expansion.library open failed\n");
        return NULL;
    }
    while ((cd = FindConfigDev(cd, DTBOARD_MANUFACTURER, DTBOARD_PRODUCT)) != NULL) {
        if (cd->cd_Flags & CDF_CONFIGME) {
            cd->cd_Flags &= ~CDF_CONFIGME;
            found = cd;
            break;
        }
    }
    CloseLibrary(ExpansionBase);
    if (!found) {
        dbg("devicetree.resource: init: no unclaimed system board (manufacturer "
            "$%lx product %ld)\n",
            (ULONG)DTBOARD_MANUFACTURER, (LONG)DTBOARD_PRODUCT);
        return NULL;
    }
    regs = (volatile UBYTE *)found->cd_BoardAddr + DTBOARD_AT;
    board_size = DTBOARD_SIZE;

#define GIVE_BACK_AND_FAIL(msg, ...)                                         \
    do {                                                                     \
        dbg("devicetree.resource: init: " msg "\n", ##__VA_ARGS__);          \
        found->cd_Flags |= CDF_CONFIGME;                                     \
        return NULL;                                                         \
    } while (0)

    if (*(volatile ULONG *)(regs + DTB_MAGIC) != DTB_MAGIC_VALUE)
        GIVE_BACK_AND_FAIL("bad board magic $%08lx",
                           *(volatile ULONG *)(regs + DTB_MAGIC));
    if (*(volatile ULONG *)(regs + DTB_VERSION) != DTB_PROTOCOL_VERSION)
        GIVE_BACK_AND_FAIL("board protocol version %ld, not %ld",
                           (LONG)*(volatile ULONG *)(regs + DTB_VERSION),
                           (LONG)DTB_PROTOCOL_VERSION);

    /* Ring the doorbell: the host snapshots the live memory map now, after
     * expansion has configured every board (section 3). */
    *(volatile ULONG *)(regs + DTB_LATCH) = 1;
    status = *(volatile ULONG *)(regs + DTB_STATUS);
    if (status != DTB_ST_OK)
        GIVE_BACK_AND_FAIL("the host did not produce a tree (status %ld)",
                           (LONG)status);
    len = *(volatile ULONG *)(regs + DTB_FDT_LEN);
    off = *(volatile ULONG *)(regs + DTB_FDT_OFFSET);
    if (len < 40 || len > DTB_MAX_BLOB || (off & 3) || off > board_size ||
        len > board_size - off)
        GIVE_BACK_AND_FAIL("blob at +$%lx length %ld is outside the board",
                           off, (LONG)len);

    b = (struct DtBase *)MakeLibrary((APTR)FuncTab, NULL, NULL,
                                     sizeof(struct DtBase), (BPTR)seglist);
    if (!b)
        GIVE_BACK_AND_FAIL("MakeLibrary failed");

    /* Copy the blob out of the card's window: we never depend on it
     * staying put, and every later check is against memory we own. */
    b->blob_size = (len + 3) & ~3UL;
    copy = (UBYTE *)AllocMem(b->blob_size, MEMF_PUBLIC | MEMF_CLEAR);
    if (!copy) {
        FreeMem((UBYTE *)b - b->lib.lib_NegSize,
                b->lib.lib_NegSize + b->lib.lib_PosSize);
        GIVE_BACK_AND_FAIL("out of memory for the blob");
    }
    for (i = 0; i < b->blob_size / 4; i++)
        ((volatile ULONG *)copy)[i] = *(volatile ULONG *)(regs + off + i * 4);
    b->blob = copy;

#undef GIVE_BACK_AND_FAIL
#define DECLINE(msg)                                                         \
    do {                                                                     \
        dbg("devicetree.resource: init: " msg "\n");                         \
        free_base_parts(b);                                                  \
        FreeMem((UBYTE *)b - b->lib.lib_NegSize,                             \
                b->lib.lib_NegSize + b->lib.lib_PosSize);                    \
        found->cd_Flags |= CDF_CONFIGME;                                     \
        return NULL;                                                         \
    } while (0)

    /* Pass 1: validate everything, count. Pass 2: build. */
    if (!parse_fdt(copy, len, NULL, NULL, &nodes, &props))
        DECLINE("the device tree is malformed -- refusing to serve any of it");
    b->arena_size = nodes * sizeof(struct DtNode) + props * sizeof(struct DtProp);
    b->arena = AllocMem(b->arena_size, MEMF_PUBLIC | MEMF_CLEAR);
    if (!b->arena)
        DECLINE("out of memory for the tree");
    if (!parse_fdt(copy, len, b->arena, &b->root, &nodes, &props) || !b->root)
        DECLINE("the second pass disagreed with the first");
    {
        /* Both offsets were bounds-checked by the parse. */
        ULONG struct_off = 0, str_off = 0;

        be32(copy, len, 8, &struct_off);
        be32(copy, len, 12, &str_off);
        b->structs = (const ULONG *)(copy + struct_off);
        b->strings = (const char *)(copy + str_off);
    }
    b->exec = SysBase;
    b->null_name = null_str;

    b->lib.lib_Node.ln_Type = NT_RESOURCE;
    b->lib.lib_Node.ln_Name = (char *)name_dt;
    b->lib.lib_Flags = LIBF_SUMUSED | LIBF_CHANGED;
    b->lib.lib_Version = DT_VERSION;
    b->lib.lib_Revision = DT_REVISION;
    b->lib.lib_IdString = (APTR)id_dt;
    SumLibrary(&b->lib);
    AddResource(b);
    dbg("devicetree.resource: %ld node(s), %ld propert%s, %ld bytes\n",
        (LONG)nodes, (LONG)props, props == 1 ? "y" : "ies", (LONG)len);
    found->cd_Driver = b;
    add_memory(b);
    announce(b);
#undef DECLINE
    return &b->lib;
}

static const struct Resident ROMTag __attribute__((used)) = {
    RTC_MATCHWORD,
    (struct Resident *)&ROMTag,
    (APTR)(&ROMTag + 1),
    0, /* started by the board-ROM loader handing this Resident to
        * InitResident; no reliance on exec's cold-start scan */
    DT_VERSION,
    NT_RESOURCE,
    DT_PRIORITY,
    (char *)name_dt,
    (char *)id_dt,
    (APTR)init_resident
};
