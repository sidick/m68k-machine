//! Flattened device tree (FDT) writer, validating reader, and the tree this
//! machine presents (`docs/devicetree-resource.md`).
//!
//! The format is the public Devicetree Specification (v0.4, chapter 5):
//! a 40-byte big-endian header, a memory-reservation map, a structure block of
//! 4-byte-aligned tokens, and a strings block of property names.
//!
//! Everything here is `no_std` and allocator-free like the rest of the core:
//! the writer fills a caller-supplied byte buffer, and the reader borrows the
//! blob it is given. The reader exists because **a blob is input** -- the
//! guest-side parser is C, but this reader is the host's differential oracle
//! for it, and the hostile-input tests (truncated, cyclic or out-of-range
//! offsets, oversized lengths, unterminated strings, runaway nesting) pin the
//! checks both must make. Every offset and length is checked arithmetic
//! against the blob; nothing indexes unchecked.

use crate::pcibridge::MAX_DMA_REGIONS;

/// `0xd00dfeed`, the header magic.
pub const MAGIC: u32 = 0xd00d_feed;
/// The version this writer emits, and the oldest the reader accepts a
/// `last_comp_version` of (anything newer than 17 is refused).
pub const VERSION: u32 = 17;
const LAST_COMP_VERSION: u32 = 16;

const HEADER_LEN: usize = 40;
const RSVMAP_LEN: usize = 16; // one all-zero terminator entry

const TOK_BEGIN_NODE: u32 = 1;
const TOK_END_NODE: u32 = 2;
const TOK_PROP: u32 = 3;
const TOK_NOP: u32 = 4;
const TOK_END: u32 = 9;

/// Deepest node nesting either side accepts. The tree we emit nests 3
/// deep; 16 is generous and bounds the reader's stack.
pub const MAX_DEPTH: usize = 16;
/// Most nodes plus properties the reader walks before refusing the blob.
pub const MAX_ITEMS: usize = 4096;
/// Bytes at the end of the writer's buffer reserved for property names.
const STRINGS_RESERVE: usize = 1024;

/// Why a blob could not be written or read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FdtError {
    /// The writer's buffer is too small.
    Overflow,
    /// `end_node` without `begin_node`, or `finish` with nodes open.
    Unbalanced,
    /// Header magic is not [`MAGIC`].
    BadMagic,
    /// Header version fields, sizes or offsets are inconsistent.
    BadHeader,
    /// A token, length or string runs past the end of its block.
    Truncated,
    /// A token the format does not define, or one in the wrong place.
    BadToken,
    /// A name that does not terminate, or a name offset outside the strings block.
    BadString,
    /// Nesting deeper than [`MAX_DEPTH`].
    TooDeep,
    /// More than [`MAX_ITEMS`] nodes and properties.
    TooMany,
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

// ---------------------------------------------------------------- writer ---

/// Builds an FDT into a caller-owned buffer.
///
/// Errors are sticky: after the first one every call is a no-op, and
/// [`Self::finish`] reports it. That keeps the tree-building code a flat list
/// of calls with one check at the end.
pub struct FdtWriter<'a> {
    buf: &'a mut [u8],
    /// Next free byte of the structure block (absolute offset into `buf`).
    pos: usize,
    /// Start of the scratch strings area at the buffer's end, and its fill.
    str_base: usize,
    str_len: usize,
    depth: usize,
    err: Option<FdtError>,
}

impl<'a> FdtWriter<'a> {
    /// Start a tree in `buf`. A buffer too small for the fixed parts makes
    /// every later call fail with [`FdtError::Overflow`].
    pub fn new(buf: &'a mut [u8]) -> Self {
        let reserve = STRINGS_RESERVE.min(buf.len() / 4);
        let str_base = buf.len() - reserve;
        let mut w = FdtWriter {
            buf,
            pos: HEADER_LEN + RSVMAP_LEN,
            str_base,
            str_len: 0,
            depth: 0,
            err: None,
        };
        if w.pos > w.str_base {
            w.err = Some(FdtError::Overflow);
        }
        w
    }

    fn fail(&mut self, e: FdtError) {
        if self.err.is_none() {
            self.err = Some(e);
        }
    }

    fn put(&mut self, bytes: &[u8]) {
        if self.err.is_some() {
            return;
        }
        match self.pos.checked_add(bytes.len()) {
            Some(end) if end <= self.str_base => {
                self.buf[self.pos..end].copy_from_slice(bytes);
                self.pos = end;
            }
            _ => self.fail(FdtError::Overflow),
        }
    }

    fn pad4(&mut self) {
        while !self.pos.is_multiple_of(4) && self.err.is_none() {
            self.put(&[0]);
        }
    }

    fn put_u32(&mut self, v: u32) {
        self.put(&v.to_be_bytes());
    }

    /// Offset of `name` in the strings block, adding it if new.
    fn string_offset(&mut self, name: &str) -> u32 {
        if self.err.is_some() {
            return 0;
        }
        let name = name.as_bytes();
        let mut at = 0;
        while at < self.str_len {
            let rest = &self.buf[self.str_base + at..self.str_base + self.str_len];
            let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
            if &rest[..end] == name {
                return at as u32;
            }
            at += end + 1;
        }
        let need = name.len() + 1;
        let start = self.str_base + self.str_len;
        if start + need > self.buf.len() {
            self.fail(FdtError::Overflow);
            return 0;
        }
        self.buf[start..start + name.len()].copy_from_slice(name);
        self.buf[start + name.len()] = 0;
        self.str_len += need;
        at as u32
    }

    /// Open a node. The root's name is the empty string.
    pub fn begin_node(&mut self, name: &str) {
        if self.depth >= MAX_DEPTH {
            self.fail(FdtError::TooDeep);
        }
        self.put_u32(TOK_BEGIN_NODE);
        self.put(name.as_bytes());
        self.put(&[0]);
        self.pad4();
        self.depth += 1;
    }

    /// Close the innermost node.
    pub fn end_node(&mut self) {
        if self.depth == 0 {
            self.fail(FdtError::Unbalanced);
            return;
        }
        self.put_u32(TOK_END_NODE);
        self.depth -= 1;
    }

    /// A property with raw bytes.
    pub fn prop(&mut self, name: &str, value: &[u8]) {
        let off = self.string_offset(name);
        let Ok(len) = u32::try_from(value.len()) else {
            self.fail(FdtError::Overflow);
            return;
        };
        self.put_u32(TOK_PROP);
        self.put_u32(len);
        self.put_u32(off);
        self.put(value);
        self.pad4();
    }

    /// An empty (boolean) property.
    pub fn prop_flag(&mut self, name: &str) {
        self.prop(name, &[]);
    }

    /// A string property (NUL-terminated).
    pub fn prop_str(&mut self, name: &str, value: &str) {
        let off = self.string_offset(name);
        self.put_u32(TOK_PROP);
        self.put_u32((value.len() + 1) as u32);
        self.put_u32(off);
        self.put(value.as_bytes());
        self.put(&[0]);
        self.pad4();
    }

    /// A property of big-endian 32-bit cells.
    pub fn prop_cells(&mut self, name: &str, cells: &[u32]) {
        let off = self.string_offset(name);
        self.put_u32(TOK_PROP);
        self.put_u32((cells.len() * 4) as u32);
        self.put_u32(off);
        for &c in cells {
            self.put_u32(c);
        }
    }

    /// Close the tree and return its total size. The blob occupies
    /// `buf[..size]` of the buffer passed to [`Self::new`].
    pub fn finish(mut self) -> Result<usize, FdtError> {
        if self.depth != 0 {
            self.fail(FdtError::Unbalanced);
        }
        self.put_u32(TOK_END);
        if let Some(e) = self.err {
            return Err(e);
        }
        let struct_off = HEADER_LEN + RSVMAP_LEN;
        let struct_len = self.pos - struct_off;
        let str_off = self.pos;
        let total = str_off + self.str_len;
        // `put` kept the structure block below `str_base`, and the strings
        // area is `str_base..`, so this is a forward-or-equal move inside
        // the buffer.
        self.buf
            .copy_within(self.str_base..self.str_base + self.str_len, str_off);
        // Everything below `str_off` is already written except the header
        // and the reservation terminator.
        let words = [
            MAGIC,
            total as u32,
            struct_off as u32,
            str_off as u32,
            HEADER_LEN as u32, // off_mem_rsvmap
            VERSION,
            LAST_COMP_VERSION,
            0, // boot_cpuid_phys
            self.str_len as u32,
            struct_len as u32,
        ];
        for (i, w) in words.iter().enumerate() {
            self.buf[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        self.buf[HEADER_LEN..HEADER_LEN + RSVMAP_LEN].fill(0);
        Ok(total)
    }
}

// ---------------------------------------------------------------- reader ---

/// One step of a validated walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event<'a> {
    /// A node opens at this depth (root = 0). `name` is the full node name,
    /// including any `@unit-address`.
    Begin { name: &'a [u8], depth: usize },
    /// A property of the innermost open node.
    Prop { name: &'a [u8], value: &'a [u8] },
    /// The innermost node closes.
    End,
}

/// A borrowed, header-checked FDT.
#[derive(Clone, Copy, Debug)]
pub struct Fdt<'a> {
    blob: &'a [u8],
    struct_off: usize,
    struct_len: usize,
    str_off: usize,
    str_len: usize,
}

impl<'a> Fdt<'a> {
    /// Check the header of `blob` (which may be longer than the tree: the
    /// header's `totalsize` is what counts) and bound every block inside it.
    /// Walking is still validated token by token ([`Self::walk`]).
    pub fn new(blob: &'a [u8]) -> Result<Self, FdtError> {
        if be32(blob, 0).ok_or(FdtError::Truncated)? != MAGIC {
            return Err(FdtError::BadMagic);
        }
        let h = |i: usize| be32(blob, i * 4).ok_or(FdtError::Truncated);
        let total = h(1)? as usize;
        let struct_off = h(2)? as usize;
        let str_off = h(3)? as usize;
        let rsv_off = h(4)? as usize;
        let version = h(5)?;
        let last_comp = h(6)?;
        let str_len = h(8)? as usize;
        let struct_len = h(9)? as usize;
        if total < HEADER_LEN || total > blob.len() {
            return Err(FdtError::BadHeader);
        }
        if last_comp > VERSION || version < last_comp || version < 16 {
            return Err(FdtError::BadHeader);
        }
        let within = |off: usize, len: usize| off.checked_add(len).is_some_and(|e| e <= total);
        if !within(struct_off, struct_len)
            || !within(str_off, str_len)
            || !within(rsv_off, RSVMAP_LEN)
            || !struct_off.is_multiple_of(4)
            || !struct_len.is_multiple_of(4)
        {
            return Err(FdtError::BadHeader);
        }
        Ok(Fdt {
            blob: &blob[..total],
            struct_off,
            struct_len,
            str_off,
            str_len,
        })
    }

    /// The blob's `totalsize`.
    pub fn total_size(&self) -> usize {
        self.blob.len()
    }

    fn structure(&self) -> &'a [u8] {
        &self.blob[self.struct_off..self.struct_off + self.struct_len]
    }

    fn strings(&self) -> &'a [u8] {
        &self.blob[self.str_off..self.str_off + self.str_len]
    }

    /// Walk the whole tree, calling `f` for every event, refusing anything
    /// malformed: bad tokens, runs past a block, unterminated names, name
    /// offsets outside the strings block, nesting over [`MAX_DEPTH`], more
    /// than [`MAX_ITEMS`] items, a missing `FDT_END`, content after the root
    /// closes, or no root. Returns the number of nodes.
    pub fn walk(&self, mut f: impl FnMut(Event<'a>)) -> Result<usize, FdtError> {
        let s = self.structure();
        let strings = self.strings();
        let mut at = 0usize;
        let mut depth = 0usize;
        let mut items = 0usize;
        let mut nodes = 0usize;
        let mut root_closed = false;
        loop {
            let tok = be32(s, at).ok_or(FdtError::Truncated)?;
            at += 4;
            match tok {
                TOK_BEGIN_NODE => {
                    if root_closed {
                        return Err(FdtError::BadToken);
                    }
                    let rest = s.get(at..).ok_or(FdtError::Truncated)?;
                    let n = rest
                        .iter()
                        .position(|&b| b == 0)
                        .ok_or(FdtError::BadString)?;
                    if depth >= MAX_DEPTH {
                        return Err(FdtError::TooDeep);
                    }
                    items += 1;
                    nodes += 1;
                    if items > MAX_ITEMS {
                        return Err(FdtError::TooMany);
                    }
                    f(Event::Begin {
                        name: &rest[..n],
                        depth,
                    });
                    depth += 1;
                    // name + NUL, padded to 4
                    at = at
                        .checked_add((n + 1 + 3) & !3)
                        .filter(|&e| e <= s.len())
                        .ok_or(FdtError::Truncated)?;
                }
                TOK_END_NODE => {
                    if depth == 0 {
                        return Err(FdtError::BadToken);
                    }
                    depth -= 1;
                    f(Event::End);
                    if depth == 0 {
                        root_closed = true;
                    }
                }
                TOK_PROP => {
                    if depth == 0 {
                        return Err(FdtError::BadToken);
                    }
                    let len = be32(s, at).ok_or(FdtError::Truncated)? as usize;
                    let nameoff = be32(s, at + 4).ok_or(FdtError::Truncated)? as usize;
                    at += 8;
                    let value_end = at
                        .checked_add(len)
                        .filter(|&e| e <= s.len())
                        .ok_or(FdtError::Truncated)?;
                    let value = &s[at..value_end];
                    let padded = at
                        .checked_add(len.checked_add(3).ok_or(FdtError::Truncated)? & !3)
                        .filter(|&e| e <= s.len())
                        .ok_or(FdtError::Truncated)?;
                    let name_rest = strings.get(nameoff..).ok_or(FdtError::BadString)?;
                    let n = name_rest
                        .iter()
                        .position(|&b| b == 0)
                        .ok_or(FdtError::BadString)?;
                    items += 1;
                    if items > MAX_ITEMS {
                        return Err(FdtError::TooMany);
                    }
                    f(Event::Prop {
                        name: &name_rest[..n],
                        value,
                    });
                    at = padded;
                }
                TOK_NOP => {}
                TOK_END => {
                    if depth != 0 || !root_closed {
                        return Err(FdtError::BadToken);
                    }
                    return Ok(nodes);
                }
                _ => return Err(FdtError::BadToken),
            }
        }
    }

    /// Validate the whole tree without using it.
    pub fn validate(&self) -> Result<usize, FdtError> {
        self.walk(|_| {})
    }

    /// The value of property `prop` on the node at absolute `path`
    /// (`"/"`, `"/cpus/cpu"`), with the same matching the guest resource
    /// gives `DT_OpenKey`: components match exactly, except that a node named
    /// `name@addr` also matches the bare `name`. `None` if absent (or the
    /// blob is malformed).
    pub fn find_property(&self, path: &str, prop: &str) -> Option<&'a [u8]> {
        let want: [&[u8]; MAX_DEPTH] = {
            let mut a: [&[u8]; MAX_DEPTH] = [b""; MAX_DEPTH];
            for (n, part) in path.split('/').filter(|p| !p.is_empty()).enumerate() {
                *a.get_mut(n)? = part.as_bytes();
            }
            a
        };
        let want_len = path.split('/').filter(|p| !p.is_empty()).count();
        // Per open node: does the path so far match?
        let mut matches = [false; MAX_DEPTH + 1];
        let mut depth = 0usize;
        let mut found: Option<&'a [u8]> = None;
        let ok = self.walk(|ev| match ev {
            Event::Begin { name, depth: d } => {
                depth = d + 1;
                let parent_ok = d == 0 || matches[d];
                let m = if d == 0 {
                    true
                } else {
                    parent_ok && d <= want_len && node_matches(name, want[d - 1])
                };
                matches[d + 1] = m;
                if d == 0 {
                    matches[1] = true;
                }
            }
            Event::End => depth -= 1,
            Event::Prop { name, value } => {
                if found.is_none()
                    && depth >= 1
                    && matches[depth]
                    && depth - 1 == want_len
                    && name == prop.as_bytes()
                {
                    found = Some(value);
                }
            }
        });
        ok.ok()?;
        found
    }
}

/// `DT_OpenKey`'s component rule: exact, or `want` equals the node name up
/// to its `@`.
fn node_matches(node: &[u8], want: &[u8]) -> bool {
    node == want
        || (node.len() > want.len() && node[want.len()] == b'@' && &node[..want.len()] == want)
}

// --------------------------------------------------------- the machine's tree

/// Largest tree [`build_machine_tree`] needs (a few hundred bytes today);
/// the card's window holds far more.
pub const MACHINE_TREE_MAX: usize = 4096;

/// What the bridge published about PCI, as the tree states it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PciDesc {
    /// The host's PCI memory window `(base, len)` as the guest may use it.
    pub window: Option<(u32, u32)>,
    /// Firmware already placed every BAR inside it.
    pub bars_preassigned: bool,
    /// DMA regions: `(guest_base, len, bus_address)`.
    pub dma: [(u32, u32, u64); MAX_DMA_REGIONS],
    pub dma_count: usize,
}

/// The property of a memory node that `devicetree.resource` is to add to exec's memory.
pub const ADD_MEMORY: &str = "m68k,add-memory";

/// The property of what no board announces and is no memory for exec either: `devicetree.resource`
/// adds a `ConfigDev` for it, or `68040.library` would not map it.
pub const ANNOUNCE: &str = "m68k,announce";

/// The machine, from the live memory map. Never constants: the caller reads
/// every value from `MachineBus`.
#[derive(Clone, Copy, Debug)]
pub struct MachineDesc<'a> {
    /// CPU model number as text, e.g. `"68040"`.
    pub cpu: &'a str,
    /// RAM regions `(base, len)`, in the order the tree names them. The first is what
    /// the bare path `/memory` finds, and some drivers take that for memory a PCI device
    /// reaches at the same address (`docs/devicetree-resource.md` §4a): only such a
    /// region may stand before chip RAM.
    pub memory: [(u32, u32); 2],
    pub memory_count: usize,
    /// The base of the region that no AUTOCONFIG board announces, so that
    /// `devicetree.resource` has to add it to exec's memory ([`ADD_MEMORY`]).
    pub unannounced: Option<u32>,
    pub pci: Option<PciDesc>,
    /// Where [`crate::timer`] is.
    pub timer: Option<u32>,
    /// Where the guest finds port 0 of the PC, if it has the PS/2 controller.
    pub i8042: Option<u32>,
    /// Which Emu68 to pass for: only with a PowerPC ([`crate::ppc`]).
    pub emu68_version: Option<[u32; 3]>,
}

/// The property of a device whose interrupt is the Amiga's `INT2`, shared with others.
pub const INT2: &str = "m68k,int2";

/// What the timer is, and what it can be read as: the name that Linux has for an HPET.
const TIMER_COMPATIBLE: &[u8] = b"m68k-machine,timer\0intel,ce4100-hpet\0";
const TIMER_BYTES: u32 = 0x400;

/// `prefix` + lowercase hex of `value` into `out`; the text it produced.
fn unit_name<'b>(prefix: &str, value: u32, out: &'b mut [u8; 32]) -> &'b str {
    let p = prefix.as_bytes();
    out[..p.len()].copy_from_slice(p);
    let mut n = p.len();
    let mut started = false;
    for shift in (0..8).rev() {
        let nib = ((value >> (shift * 4)) & 0xf) as u8;
        if nib != 0 || started || shift == 0 {
            started = true;
            out[n] = if nib < 10 {
                b'0' + nib
            } else {
                b'a' + nib - 10
            };
            n += 1;
        }
    }
    // Only ASCII went in.
    core::str::from_utf8(&out[..n]).unwrap_or("")
}

/// Write the machine's tree into `buf`; returns the blob size.
pub fn build_machine_tree(desc: &MachineDesc<'_>, buf: &mut [u8]) -> Result<usize, FdtError> {
    let mut w = FdtWriter::new(buf);
    let mut name = [0u8; 32];

    w.begin_node("");
    w.prop_cells("#address-cells", &[1]);
    w.prop_cells("#size-cells", &[1]);
    w.prop_str("compatible", "m68k-machine,amiga");
    w.prop_str("model", "m68k-machine");

    w.begin_node("cpus");
    w.prop_cells("#address-cells", &[1]);
    w.prop_cells("#size-cells", &[0]);
    w.begin_node("cpu@0");
    w.prop_str("device_type", "cpu");
    // "motorola,mc" + model, built without an allocator.
    let mut compat = [0u8; 32];
    let prefix = b"motorola,mc";
    let cpu = desc.cpu.as_bytes();
    if prefix.len() + cpu.len() <= compat.len() && desc.cpu.is_ascii() {
        compat[..prefix.len()].copy_from_slice(prefix);
        compat[prefix.len()..prefix.len() + cpu.len()].copy_from_slice(cpu);
        if let Ok(s) = core::str::from_utf8(&compat[..prefix.len() + cpu.len()]) {
            w.prop_str("compatible", s);
        }
    } else {
        // Never a cpu node quietly missing its identity.
        w.fail(FdtError::Overflow);
    }
    w.prop_cells("reg", &[0]);
    w.end_node();
    w.end_node();

    for &(base, len) in desc.memory.iter().take(desc.memory_count) {
        let n = unit_name("memory@", base, &mut name);
        w.begin_node(n);
        w.prop_str("device_type", "memory");
        w.prop_cells("reg", &[base, len]);
        if desc.unannounced == Some(base) {
            w.prop_flag(ADD_MEMORY);
        }
        w.end_node();
    }

    w.begin_node("chosen");
    w.end_node();

    // How drivers of the Emu68 family are told that the addresses at the root are the guest's.
    // Without it they take them for the host's, and use none.
    w.begin_node("emu68");
    w.prop_cells("guest-ranges", &[1]);
    if let Some(version) = &desc.emu68_version {
        w.prop_cells("version", version);
    }
    w.end_node();

    if desc.emu68_version.is_some() {
        use crate::ppc::{SHARED_BASE, SHARED_BYTES};
        w.begin_node(unit_name("ppc-shared@", SHARED_BASE, &mut name));
        w.prop_str("compatible", "m68k-machine,ppc-shared");
        w.prop_cells("reg", &[SHARED_BASE, SHARED_BYTES as u32]);
        w.prop_flag(ANNOUNCE);
        w.end_node();
    }

    if let Some(timer) = desc.timer {
        w.begin_node(unit_name("timer@", timer, &mut name));
        w.prop("compatible", TIMER_COMPATIBLE);
        w.prop_cells("reg", &[timer, TIMER_BYTES]);
        w.end_node();
    }

    if let Some(pci) = &desc.pci {
        // The guest reaches PCI through the bridge's registers, never
        // through ECAM memory, so this node names no ECAM `reg` and does
        // not claim an ECAM-generic programming model.
        w.begin_node("pci");
        w.prop_str("compatible", "m68k-machine,pcibridge");
        w.prop_str("device_type", "pci");
        w.prop_cells("#address-cells", &[3]);
        w.prop_cells("#size-cells", &[2]);
        if pci.bars_preassigned {
            w.prop_flag("m68k,bars-preassigned");
        }
        if let Some((base, len)) = pci.window {
            // child(3) | parent(1) | size(2): 32-bit memory space, 1:1.
            w.prop_cells("ranges", &[0x0200_0000, 0, base, base, 0, len]);
        }
        if pci.dma_count > 0 {
            let mut cells = [0u32; MAX_DMA_REGIONS * 6];
            for (i, &(guest, len, bus)) in pci.dma.iter().take(pci.dma_count).enumerate() {
                cells[i * 6..i * 6 + 6].copy_from_slice(&[
                    0x0200_0000,
                    (bus >> 32) as u32,
                    bus as u32,
                    guest,
                    0,
                    len,
                ]);
            }
            w.prop_cells("dma-ranges", &cells[..pci.dma_count * 6]);
        }
        w.end_node();
    }

    if let Some(ports) = desc.i8042 {
        // As Emu68 for PCs describes what ACPI does, with the names that ACPI has for
        // these two, so that one driver finds them on both.
        use crate::i8042::{DATA, STATUS};
        let (data, status) = (ports + u32::from(DATA), ports + u32::from(STATUS));
        w.begin_node(unit_name("keyboard@", data, &mut name));
        w.prop_str("compatible", "acpi,device");
        w.prop_str("acpi,hid", "PNP0303");
        w.prop_cells("reg", &[data, 1, status, 1]);
        w.prop_flag(INT2);
        w.end_node();
        w.begin_node("mouse");
        w.prop_str("compatible", "acpi,device");
        w.prop_str("acpi,hid", "PNP0F13");
        w.prop_flag(INT2);
        w.end_node();
    }

    w.end_node();
    w.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    extern crate std;
    use std::vec;
    use std::vec::Vec;

    fn desc() -> MachineDesc<'static> {
        MachineDesc {
            cpu: "68040",
            memory: [(0, 0x0020_0000), (0x4000_0000, 0x1000_0000)],
            memory_count: 2,
            unannounced: None,
            pci: None,
            timer: Some(0x4104_0000),
            i8042: None,
            emu68_version: None,
        }
    }

    fn build(d: &MachineDesc<'_>) -> Vec<u8> {
        let mut buf = vec![0u8; MACHINE_TREE_MAX];
        let n = build_machine_tree(d, &mut buf).expect("builds");
        buf.truncate(n);
        buf
    }

    fn cells(v: &[u8]) -> Vec<u32> {
        v.chunks(4)
            .map(|c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }

    #[test]
    fn only_the_unannounced_region_is_marked_for_exec() {
        let blob = build(&MachineDesc {
            memory: [(0x1000_0000, 0x1000_0000), (0, 0x0020_0000)],
            unannounced: Some(0x1000_0000),
            ..desc()
        });
        let fdt = Fdt::new(&blob).unwrap();
        assert!(fdt.find_property("/memory@10000000", ADD_MEMORY).is_some());
        assert!(fdt.find_property("/memory@0", ADD_MEMORY).is_none());
        assert_eq!(
            fdt.find_property("/memory", "reg"),
            fdt.find_property("/memory@10000000", "reg")
        );
    }

    #[test]
    fn machine_tree_round_trips_through_the_reader() {
        let blob = build(&desc());
        let fdt = Fdt::new(&blob).unwrap();
        assert_eq!(fdt.total_size(), blob.len());
        assert_eq!(fdt.validate(), Ok(8)); // root, cpus, cpu, 2x memory, chosen, emu68, timer
        assert_eq!(
            fdt.find_property("/", "model"),
            Some(&b"m68k-machine\0"[..])
        );
        assert_eq!(
            fdt.find_property("/cpus/cpu", "compatible"),
            Some(&b"motorola,mc68040\0"[..])
        );
        // bare name matches name@unit; the unit address is the base, in hex.
        assert_eq!(
            cells(fdt.find_property("/memory@40000000", "reg").unwrap()),
            [0x4000_0000, 0x1000_0000]
        );
        assert_eq!(
            cells(fdt.find_property("/memory@0", "reg").unwrap()),
            [0, 0x0020_0000]
        );
        // The bare name finds the first.
        assert_eq!(
            fdt.find_property("/memory", "reg"),
            fdt.find_property("/memory@0", "reg")
        );
        assert!(fdt.find_property("/memory@40000000", ADD_MEMORY).is_none());
        assert!(fdt.find_property("/pci", "compatible").is_none());
        assert!(fdt.find_property("/nonesuch", "reg").is_none());
        assert!(fdt.find_property("/cpus", "reg").is_none());
    }

    #[test]
    fn a_driver_that_looks_for_an_hpet_finds_the_timer() {
        let blob = build(&desc());
        let fdt = Fdt::new(&blob).unwrap();
        let compatible = fdt.find_property("/timer", "compatible").unwrap();
        assert!(compatible
            .split(|&b| b == 0)
            .any(|name| name == b"intel,ce4100-hpet"));
        assert_eq!(
            cells(fdt.find_property("/timer@41040000", "reg").unwrap()),
            [0x4104_0000, 0x400]
        );
        // Without this it would not believe the address.
        assert_eq!(
            fdt.find_property("/emu68", "guest-ranges").map(cells),
            Some(vec![1])
        );
        let blob = build(&MachineDesc {
            timer: None,
            ..desc()
        });
        let fdt = Fdt::new(&blob).unwrap();
        assert!(fdt.find_property("/timer", "reg").is_none());
    }

    #[test]
    fn pci_node_carries_exactly_what_the_bridge_published() {
        let mut pci = PciDesc {
            window: Some((0x8000_0000, 0x0100_0000)),
            bars_preassigned: true,
            ..Default::default()
        };
        pci.dma[0] = (0, 0x0020_0000, 0x1_0000_0000);
        pci.dma[1] = (0x4000_0000, 0x1000_0000, 0x1_5000_0000);
        pci.dma_count = 2;
        let mut d = desc();
        d.pci = Some(pci);
        let blob = build(&d);
        let fdt = Fdt::new(&blob).unwrap();
        fdt.validate().unwrap();
        assert_eq!(
            cells(fdt.find_property("/pci", "ranges").unwrap()),
            [0x0200_0000, 0, 0x8000_0000, 0x8000_0000, 0, 0x0100_0000]
        );
        assert_eq!(
            cells(fdt.find_property("/pci", "dma-ranges").unwrap()),
            [
                0x0200_0000,
                1,
                0,
                0,
                0,
                0x0020_0000, // bus 0x1_0000_0000 -> guest 0
                0x0200_0000,
                1,
                0x5000_0000,
                0x4000_0000,
                0,
                0x1000_0000,
            ]
        );
        assert_eq!(
            fdt.find_property("/pci", "m68k,bars-preassigned"),
            Some(&[][..])
        );
        // No ECAM claim: the guest has no memory-mapped config space.
        assert!(fdt.find_property("/pci", "reg").is_none());
    }

    #[test]
    fn the_ps2_controller_is_there_only_if_the_guest_has_it() {
        assert!(Fdt::new(&build(&desc()))
            .unwrap()
            .find_property("/mouse", "acpi,hid")
            .is_none());
        let d = MachineDesc {
            i8042: Some(0x4340_0000),
            ..desc()
        };
        let blob = build(&d);
        let t = Fdt::new(&blob).unwrap();
        let get = |path, prop| t.find_property(path, prop);
        assert_eq!(
            get("/keyboard@43400060", "acpi,hid"),
            Some(&b"PNP0303\0"[..])
        );
        assert_eq!(get("/mouse", "acpi,hid"), Some(&b"PNP0F13\0"[..]));
        assert_eq!(
            cells(get("/keyboard@43400060", "reg").unwrap()),
            [0x4340_0060, 1, 0x4340_0064, 1]
        );
        assert_eq!(get("/keyboard@43400060", INT2), Some(&[][..]));
    }

    #[test]
    fn it_passes_for_an_emu68_only_with_a_powerpc() {
        let none = build(&desc());
        let none = Fdt::new(&none).unwrap();
        assert!(none.find_property("/emu68", "version").is_none());
        assert!(none.find_property("/ppc-shared@ffef0000", "reg").is_none());
        let blob = build(&MachineDesc {
            emu68_version: Some([26, 0, 0]),
            ..desc()
        });
        let t = Fdt::new(&blob).unwrap();
        let get = |path, prop| t.find_property(path, prop);
        assert_eq!(cells(get("/emu68", "version").unwrap()), [26, 0, 0]);
        let shared = "/ppc-shared@ffef0000";
        assert_eq!(cells(get(shared, "reg").unwrap()), [0xFFEF_0000, 0x1_0000]);
        assert_eq!(get(shared, ANNOUNCE), Some(&[][..]));
    }

    #[test]
    fn a_missing_window_or_dma_map_emits_no_ranges() {
        let mut d = desc();
        d.pci = Some(PciDesc::default());
        let blob = build(&d);
        let fdt = Fdt::new(&blob).unwrap();
        assert!(fdt.find_property("/pci", "compatible").is_some());
        assert!(fdt.find_property("/pci", "ranges").is_none());
        assert!(fdt.find_property("/pci", "dma-ranges").is_none());
    }

    #[test]
    fn an_empty_fast_ram_slot_is_not_a_memory_node() {
        let mut d = desc();
        d.memory_count = 1;
        let blob = build(&d);
        let fdt = Fdt::new(&blob).unwrap();
        assert_eq!(fdt.validate(), Ok(7));
        assert!(fdt.find_property("/memory@40000000", "reg").is_none());
    }

    #[test]
    fn an_unrepresentable_cpu_name_is_an_error_not_a_nameless_cpu() {
        let mut d = desc();
        d.cpu = "this-model-name-is-far-too-long-to-fit";
        let mut buf = vec![0u8; MACHINE_TREE_MAX];
        assert!(build_machine_tree(&d, &mut buf).is_err());
        d.cpu = "68\u{e9}";
        assert!(build_machine_tree(&d, &mut buf).is_err());
    }

    #[test]
    fn a_too_small_buffer_is_an_error_not_a_partial_blob() {
        for len in [0usize, 10, 56, 100, 200] {
            let mut buf = vec![0u8; len];
            assert!(
                build_machine_tree(&desc(), &mut buf).is_err(),
                "len {len} must fail"
            );
        }
    }

    #[test]
    fn writer_rejects_unbalanced_nodes() {
        let mut buf = vec![0u8; 512];
        let mut w = FdtWriter::new(&mut buf);
        w.begin_node("");
        assert_eq!(w.finish(), Err(FdtError::Unbalanced));
        let mut buf = vec![0u8; 512];
        let mut w = FdtWriter::new(&mut buf);
        w.end_node();
        assert_eq!(w.finish(), Err(FdtError::Unbalanced));
    }

    #[test]
    fn writer_dedupes_property_names() {
        let mut buf = vec![0u8; 512];
        let mut w = FdtWriter::new(&mut buf);
        w.begin_node("");
        w.begin_node("a");
        w.prop_cells("reg", &[1]);
        w.end_node();
        w.begin_node("b");
        w.prop_cells("reg", &[2]);
        w.end_node();
        w.end_node();
        let n = w.finish().unwrap();
        let fdt = Fdt::new(&buf[..n]).unwrap();
        // "reg\0" once: strings block is 4 bytes.
        assert_eq!(be32(&buf, 32), Some(4));
        assert_eq!(fdt.find_property("/b", "reg").map(cells), Some(vec![2]));
    }

    #[test]
    fn deep_nesting_is_refused_by_both_sides() {
        let mut buf = vec![0u8; 2048];
        let mut w = FdtWriter::new(&mut buf);
        for _ in 0..=MAX_DEPTH {
            w.begin_node("n");
        }
        assert_eq!(w.finish(), Err(FdtError::TooDeep));
    }

    // ---- hostile input: the reader must fail closed, never panic ----------

    fn good() -> Vec<u8> {
        build(&desc())
    }

    fn set32(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_be_bytes());
    }

    #[test]
    fn truncating_a_good_blob_anywhere_never_validates() {
        let blob = good();
        for cut in 0..blob.len() {
            let r = Fdt::new(&blob[..cut]).and_then(|f| f.validate());
            assert!(r.is_err(), "truncated to {cut} validated");
        }
    }

    #[test]
    fn header_lies_are_refused() {
        let blob = good();
        let tweak = |at: usize, v: u32| {
            let mut b = blob.clone();
            set32(&mut b, at, v);
            Fdt::new(&b).and_then(|f| f.validate())
        };
        assert_eq!(tweak(0, 0), Err(FdtError::BadMagic));
        assert_eq!(tweak(4, u32::MAX), Err(FdtError::BadHeader)); // totalsize
        assert_eq!(tweak(8, u32::MAX), Err(FdtError::BadHeader)); // struct off
        assert_eq!(tweak(12, u32::MAX), Err(FdtError::BadHeader)); // strings off
        assert_eq!(tweak(8, 58), Err(FdtError::BadHeader)); // misaligned
        assert_eq!(tweak(32, u32::MAX), Err(FdtError::BadHeader)); // strings len
        assert_eq!(tweak(36, u32::MAX), Err(FdtError::BadHeader)); // struct len
        assert_eq!(tweak(20, 15), Err(FdtError::BadHeader)); // version < 16
        assert_eq!(tweak(24, 99), Err(FdtError::BadHeader)); // last_comp > ours
        assert_eq!(tweak(16, u32::MAX), Err(FdtError::BadHeader)); // rsvmap
    }

    #[test]
    fn oversized_property_length_is_refused() {
        let mut b = good();
        // Find the first FDT_PROP token in the structure block and lie about its length.
        let s = be32(&b, 8).unwrap() as usize;
        let mut at = s;
        while be32(&b, at) != Some(TOK_PROP) {
            at += 4;
        }
        set32(&mut b, at + 4, 0x7fff_fff0);
        assert!(Fdt::new(&b).and_then(|f| f.validate()).is_err());
        set32(&mut b, at + 4, u32::MAX);
        assert!(Fdt::new(&b).and_then(|f| f.validate()).is_err());
    }

    #[test]
    fn out_of_range_and_unterminated_name_offsets_are_refused() {
        let mut b = good();
        let s = be32(&b, 8).unwrap() as usize;
        let mut at = s;
        while be32(&b, at) != Some(TOK_PROP) {
            at += 4;
        }
        set32(&mut b, at + 8, 0x00ff_ffff); // nameoff far outside
        assert_eq!(
            Fdt::new(&b).and_then(|f| f.validate()),
            Err(FdtError::BadString)
        );
        // strings block with no NUL anywhere: every name unterminated
        let mut b = good();
        let so = be32(&b, 12).unwrap() as usize;
        let sl = be32(&b, 32).unwrap() as usize;
        b[so..so + sl].fill(b'x');
        assert_eq!(
            Fdt::new(&b).and_then(|f| f.validate()),
            Err(FdtError::BadString)
        );
    }

    #[test]
    fn structure_errors_are_refused() {
        let base = good();
        let s = be32(&base, 8).unwrap() as usize;
        let l = be32(&base, 36).unwrap() as usize;

        // unknown token: replace the first property's token
        let mut b = base.clone();
        let mut at = s;
        while be32(&b, at) != Some(TOK_PROP) {
            at += 4;
        }
        set32(&mut b, at, 0xdead_beef);
        assert!(Fdt::new(&b).and_then(|f| f.validate()).is_err());

        // missing FDT_END: overwrite it with a NOP, structure now runs off the end
        let mut b = base.clone();
        set32(&mut b, s + l - 4, TOK_NOP);
        assert!(Fdt::new(&b).and_then(|f| f.validate()).is_err());

        // extra END_NODE (depth underflow): turn the final END into END_NODE
        let mut b = base.clone();
        set32(&mut b, s + l - 4, TOK_END_NODE);
        assert!(Fdt::new(&b).and_then(|f| f.validate()).is_err());

        // a second root after the first
        let mut w = vec![0u8; 512];
        let mut wr = FdtWriter::new(&mut w);
        wr.begin_node("");
        wr.end_node();
        wr.begin_node("");
        wr.end_node();
        let n = wr.finish().unwrap();
        assert_eq!(
            Fdt::new(&w[..n]).and_then(|f| f.validate()),
            Err(FdtError::BadToken)
        );
    }

    #[test]
    fn runaway_nesting_in_a_blob_is_refused() {
        // Hand-build 40 nested nodes: the writer won't, so craft the bytes.
        let mut st: Vec<u8> = Vec::new();
        for _ in 0..40 {
            st.extend_from_slice(&TOK_BEGIN_NODE.to_be_bytes());
            st.extend_from_slice(&[0, 0, 0, 0]); // "" padded
        }
        for _ in 0..40 {
            st.extend_from_slice(&TOK_END_NODE.to_be_bytes());
        }
        st.extend_from_slice(&TOK_END.to_be_bytes());
        let total = HEADER_LEN + RSVMAP_LEN + st.len();
        let mut b = vec![0u8; total];
        let words = [
            MAGIC,
            total as u32,
            (HEADER_LEN + RSVMAP_LEN) as u32,
            total as u32,
            HEADER_LEN as u32,
            17,
            16,
            0,
            0,
            st.len() as u32,
        ];
        for (i, w) in words.iter().enumerate() {
            set32(&mut b, i * 4, *w);
        }
        b[HEADER_LEN + RSVMAP_LEN..].copy_from_slice(&st);
        assert_eq!(
            Fdt::new(&b).and_then(|f| f.validate()),
            Err(FdtError::TooDeep)
        );
    }

    #[test]
    fn nothing_the_reader_is_given_can_panic() {
        // Cheap fuzz: flip every byte of a good blob to a few values and walk.
        let base = good();
        for i in 0..base.len() {
            for v in [0u8, 0xff, 0x80, 0x01] {
                let mut b = base.clone();
                b[i] = v;
                let _ = Fdt::new(&b).and_then(|f| {
                    let _ = f.find_property("/memory", "reg");
                    f.validate()
                });
            }
        }
    }

    #[test]
    fn a_longer_window_than_the_tree_is_fine() {
        let mut blob = good();
        let n = blob.len();
        blob.resize(n + 4096, 0xaa);
        let fdt = Fdt::new(&blob).unwrap();
        assert_eq!(fdt.total_size(), n);
        fdt.validate().unwrap();
    }
}
