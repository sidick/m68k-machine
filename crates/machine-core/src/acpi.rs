//! Just enough ACPI to find the PCIe ECAM window: RSDP -> XSDT/RSDT -> `MCFG`.
//!
//! A real-ECAM [`crate::pci_ecam::EcamBackend`] needs the physical base of
//! the host's memory-mapped configuration space, and on every platform this
//! project's boards run on (UEFI on x86-64 q35, and later the ARM boards)
//! that base is published in the ACPI `MCFG` table. It is never a constant
//! (`docs/device-ledger.md`'s address rule applies to host layout as much as
//! to guest layout: the q35 value moves with `-m`, and real boards differ).
//!
//! The firmware tables are untrusted bytes in physical memory. Everything
//! here is therefore written like the rest of this crate's guest-facing
//! parsers: every length checked before it is used, every sum computed over
//! a bounded span, table sizes capped, arithmetic checked, and any
//! malformed input answers `None` rather than panicking. The caller supplies
//! the physical-memory view ([`PhysRead`]), so this module has no `unsafe`,
//! no allocator and no knowledge of how a board maps memory, and tests can
//! feed it synthetic tables.

/// Read-only view of physical memory, supplied by the board layer.
pub trait PhysRead {
    /// Fill `buf` from physical address `addr`; `false` if any part is not
    /// readable. Implementations must not panic.
    fn read(&self, addr: u64, buf: &mut [u8]) -> bool;
}

/// One `MCFG` allocation: the ECAM window of one PCI segment group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EcamRegion {
    /// Physical base of the window; bus `start_bus`, device 0, function 0,
    /// offset 0 is here.
    pub base: u64,
    pub segment: u16,
    pub start_bus: u8,
    pub end_bus: u8,
}

impl EcamRegion {
    /// Bytes the window covers: 1 MiB per bus.
    ///
    /// A region with `end_bus < start_bus` (the fields are public, so a
    /// caller can build one) covers nothing and answers 0 rather than
    /// underflowing.
    pub fn len(&self) -> u64 {
        match (self.end_bus as u64).checked_sub(self.start_bus as u64) {
            Some(span) => (span + 1) << 20,
            None => 0,
        }
    }

    /// Whether the region covers no buses at all.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Largest table this parser will checksum or walk (an `MCFG` is a few
/// hundred bytes; the cap only bounds hostile `length` fields).
const MAX_TABLE_BYTES: u32 = 1 << 20;
/// Most `XSDT`/`RSDT` entries examined: bounds the walk over a hostile table.
const MAX_ROOT_ENTRIES: usize = 512;
const SDT_HEADER: usize = 36;
const RSDP_V1_BYTES: usize = 20;
const RSDP_V2_BYTES: usize = 36;
const MCFG_PREAMBLE: usize = 8; // reserved bytes after the SDT header
const MCFG_ENTRY: usize = 16;

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        b.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}

fn le64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        b.get(at..at.checked_add(8)?)?.try_into().ok()?,
    ))
}

/// Sum of `len` bytes at `addr`, read in small chunks (no large stack
/// buffer, no allocation). `None` if unreadable or the span wraps.
fn byte_sum(mem: &dyn PhysRead, addr: u64, len: u32) -> Option<u8> {
    addr.checked_add(len as u64)?;
    let mut sum = 0u8;
    let mut done = 0u32;
    let mut chunk = [0u8; 64];
    while done < len {
        let n = ((len - done) as usize).min(chunk.len());
        if !mem.read(addr + done as u64, &mut chunk[..n]) {
            return None;
        }
        for b in &chunk[..n] {
            sum = sum.wrapping_add(*b);
        }
        done += n as u32;
    }
    Some(sum)
}

/// Header of the system description table at `addr`, checksum-verified:
/// `(signature, length)`.
fn read_sdt_header(mem: &dyn PhysRead, addr: u64) -> Option<([u8; 4], u32)> {
    let mut h = [0u8; SDT_HEADER];
    if !mem.read(addr, &mut h) {
        return None;
    }
    let length = le32(&h, 4)?;
    if !(SDT_HEADER as u32..=MAX_TABLE_BYTES).contains(&length) {
        return None;
    }
    if byte_sum(mem, addr, length)? != 0 {
        return None;
    }
    Some((h[0..4].try_into().ok()?, length))
}

/// The root-table candidates the RSDP names, best first: the XSDT (64-bit
/// entries) when the RSDP is revision 2+ with a valid extended checksum and
/// an XSDT address, then the RSDT (32-bit entries). Both are offered so a
/// corrupt or unreadable XSDT does not hide a good RSDT.
fn root_tables(mem: &dyn PhysRead, rsdp: u64) -> [Option<(u64, usize)>; 2] {
    let mut out = [None, None];
    let mut r = [0u8; RSDP_V2_BYTES];
    if !mem.read(rsdp, &mut r[..RSDP_V1_BYTES]) {
        return out;
    }
    if &r[0..8] != b"RSD PTR " || byte_sum(mem, rsdp, RSDP_V1_BYTES as u32) != Some(0) {
        return out;
    }
    let rsdt = le32(&r, 16).unwrap_or(0) as u64;
    if r[15] >= 2 && mem.read(rsdp, &mut r) {
        let length = le32(&r, 20).unwrap_or(0);
        if length as usize >= RSDP_V2_BYTES
            && length <= 4096
            && byte_sum(mem, rsdp, length) == Some(0)
        {
            let xsdt = le64(&r, 24).unwrap_or(0);
            if xsdt != 0 {
                out[0] = Some((xsdt, 8));
            }
        }
    }
    if rsdt != 0 {
        out[1] = Some((rsdt, 4));
    }
    out
}

/// Find the `MCFG` table's segment-0 ECAM allocation via the RSDP at
/// physical address `rsdp`. `None` for anything absent or malformed.
pub fn find_ecam(mem: &dyn PhysRead, rsdp: u64) -> Option<EcamRegion> {
    let (table, length) = find_table(mem, rsdp, b"MCFG")?;
    parse_mcfg(mem, table, length)
}

/// Every allocation of config space that `MCFG` names, of any segment, given to `found` as it is
/// there: for what has to stay clear of all of them. By the PCI Firmware Specification its base
/// is where bus 0 would be, also if `start_bus` is another.
pub fn find_config_space(mem: &dyn PhysRead, rsdp: u64, mut found: impl FnMut(EcamRegion)) {
    if let Some((table, length)) = find_table(mem, rsdp, b"MCFG") {
        let mut i = 0;
        while let Some(region) = mcfg_entry_at(mem, table, length, i) {
            found(region);
            i += 1;
        }
    }
}

/// An IOMMU that the firmware's tables name: where its registers are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Iommu {
    /// Intel VT-d, from `DMAR`.
    Intel(u64),
    /// AMD-Vi, from `IVRS`.
    Amd(u64),
}

impl Iommu {
    /// The register, and the bit in it, that say whether it translates what devices address:
    /// VT-d's Global Status (TES), AMD's Control (IommuEn).
    pub fn enabled_bit(self) -> (u64, u32) {
        match self {
            Iommu::Intel(base) => (base + 0x1C, 1 << 31),
            Iommu::Amd(base) => (base + 0x18, 1 << 0),
        }
    }
}

/// Every IOMMU that `DMAR` or `IVRS` names, given to `found`. AMD's table can name one twice.
pub fn find_iommus(mem: &dyn PhysRead, rsdp: u64, mut found: impl FnMut(Iommu)) {
    // Both tables: a fixed part, then structures with their own type and length.
    for (name, first, amd) in [(b"DMAR", 48u32, false), (b"IVRS", 48, true)] {
        let Some((table, length)) = find_table(mem, rsdp, name) else {
            continue;
        };
        let mut at = first;
        let mut s = [0u8; 16];
        while at.checked_add(16).is_some_and(|end| end <= length)
            && mem.read(table + u64::from(at), &mut s)
        {
            let base = le64(&s, 8).unwrap_or(0);
            if base != 0 && base.is_multiple_of(0x1000) && base < u64::MAX - 0x1000 {
                match (amd, s[0], s[1]) {
                    (false, 0, 0) => found(Iommu::Intel(base)), // DRHD; its type is 16 bits
                    (true, 0x10 | 0x11 | 0x40, _) => found(Iommu::Amd(base)), // IVHD
                    _ => {}
                }
            }
            match le16(&s, 2) {
                Some(len) if len >= 4 => at += u32::from(len),
                _ => break,
            }
        }
    }
}

/// Every range of memory below 4 GiB that the `DSDT` says a PCI root bridge passes on to its
/// bus, given to `found` as its base and length.
///
/// They are in the bridge's `_CRS`. What that returns is for an interpreter of ACPI's language
/// to say, and this is none: it looks for the descriptors as they lie in the table. So one
/// that the table's code would have changed or left out first comes out too, and the
/// caller has to have a second source for each. Only a range that is *passed on* counts (a
/// producer's), which devices other than bridges do not have, with fixed ends and the
/// same addresses on both sides.
pub fn find_bridge_memory(mem: &dyn PhysRead, rsdp: u64, mut found: impl FnMut(u32, u32)) {
    const DWORD: u8 = 0x87;
    const QWORD: u8 = 0x8A;
    let dsdt = || {
        let (fadt, length) = find_table(mem, rsdp, b"FACP")?;
        let field = |at: u32, bytes: usize| {
            let mut b = [0u8; 8];
            (at + bytes as u32 <= length && mem.read(fadt + u64::from(at), &mut b[..bytes]))
                .then(|| u64::from_le_bytes(b))
                .filter(|&address| address != 0)
        };
        let at = field(140, 8).or_else(|| field(40, 4))?;
        let (name, length) = read_sdt_header(mem, at)?;
        (&name == b"DSDT").then_some((at, length))
    };
    let Some((table, length)) = dsdt() else {
        return;
    };
    let mut d = [0u8; 46];
    for at in SDT_HEADER as u32..length {
        if !mem.read(table + u64::from(at), &mut d[..1]) {
            return;
        }
        let (bytes, field) = match d[0] {
            DWORD => (26, 4),
            QWORD => (46, 8),
            _ => continue,
        };
        if at + bytes as u32 > length || !mem.read(table + u64::from(at), &mut d[..bytes]) {
            continue;
        }
        let value = |n: usize| match field {
            4 => le32(&d, 6 + n * 4).map(u64::from),
            _ => le64(&d, 6 + n * 8),
        };
        // Its own length without the first three bytes, memory, and both ends fixed.
        if usize::from(d[1]) + 3 != bytes || d[2] != 0 || d[3] != 0 || d[4] & !2 != 0x0C {
            continue;
        }
        let (Some(granularity), Some(min), Some(max), Some(offset), Some(len)) =
            (value(0), value(1), value(2), value(3), value(4))
        else {
            continue;
        };
        if granularity == 0
            && offset == 0
            && min >= 1 << 20
            && min.is_multiple_of(0x1000)
            && max <= u64::from(u32::MAX)
            && max.checked_sub(min).map(|n| n + 1) == Some(len)
        {
            found(min as u32, len as u32);
        }
    }
}

/// The first table called `name` with a good checksum: its address and length.
fn find_table(mem: &dyn PhysRead, rsdp: u64, name: &[u8; 4]) -> Option<(u64, u32)> {
    for (root, entry_bytes) in root_tables(mem, rsdp).into_iter().flatten() {
        // ACPI: the RSDT is to be ignored when a valid XSDT exists. So the
        // RSDT is a fallback only for an XSDT that is unreadable or fails
        // its own header/checksum validation; a *valid* XSDT with no usable
        // MCFG is the answer ("none"), not a reason to trust the older table.
        match read_sdt_header(mem, root) {
            Some((sig, _)) if &sig == b"XSDT" || &sig == b"RSDT" => {
                return find_in_root(mem, root, entry_bytes, name);
            }
            _ => continue,
        }
    }
    None
}

fn find_in_root(
    mem: &dyn PhysRead,
    root: u64,
    entry_bytes: usize,
    name: &[u8; 4],
) -> Option<(u64, u32)> {
    let (sig, length) = read_sdt_header(mem, root)?;
    if &sig != b"XSDT" && &sig != b"RSDT" {
        return None;
    }
    let count = ((length as usize - SDT_HEADER) / entry_bytes).min(MAX_ROOT_ENTRIES);

    for i in 0..count {
        let at = root + SDT_HEADER as u64 + (i * entry_bytes) as u64;
        let mut e = [0u8; 8];
        if !mem.read(at, &mut e[..entry_bytes]) {
            return None;
        }
        let table = if entry_bytes == 8 {
            u64::from_le_bytes(e)
        } else {
            u32::from_le_bytes(e[..4].try_into().ok()?) as u64
        };
        if table == 0 {
            continue;
        }
        let Some((sig, tlen)) = read_sdt_header(mem, table) else {
            continue; // one bad table does not hide a good one
        };
        if &sig == name {
            return Some((table, tlen));
        }
    }
    None
}

/// `MCFG`'s allocation number `i`, unchecked; `None` after the last, or if unreadable.
fn mcfg_entry_at(mem: &dyn PhysRead, table: u64, length: u32, i: usize) -> Option<EcamRegion> {
    let body = (length as usize).checked_sub(SDT_HEADER + MCFG_PREAMBLE)?;
    if i >= body / MCFG_ENTRY {
        return None;
    }
    let at = table + (SDT_HEADER + MCFG_PREAMBLE + i * MCFG_ENTRY) as u64;
    let mut e = [0u8; MCFG_ENTRY];
    if !mem.read(at, &mut e) {
        return None;
    }
    Some(EcamRegion {
        base: le64(&e, 0)?,
        segment: le16(&e, 8)?,
        start_bus: e[10],
        end_bus: e[11],
    })
}

fn parse_mcfg(mem: &dyn PhysRead, table: u64, length: u32) -> Option<EcamRegion> {
    let mut i = 0;
    loop {
        let region = mcfg_entry_at(mem, table, length, i)?;
        // Segment group 0 is the one config cycles from the bridge reach;
        // a window must be 1 MiB-aligned, non-empty and must not wrap.
        if region.segment == 0
            && region.end_bus >= region.start_bus
            && region.base != 0
            && region.base.is_multiple_of(1 << 20)
            && region.base.checked_add(region.len()).is_some()
        {
            return Some(region);
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// Physical memory as a sparse list of (base, bytes) blocks.
    struct Mem(Vec<(u64, Vec<u8>)>);

    impl PhysRead for Mem {
        fn read(&self, addr: u64, buf: &mut [u8]) -> bool {
            for (base, bytes) in &self.0 {
                if addr >= *base && addr - base + buf.len() as u64 <= bytes.len() as u64 {
                    let off = (addr - base) as usize;
                    buf.copy_from_slice(&bytes[off..off + buf.len()]);
                    return true;
                }
            }
            false
        }
    }

    fn fix_checksum(t: &mut [u8], at: usize, span: usize) {
        t[at] = 0;
        let sum = t[..span].iter().fold(0u8, |a, b| a.wrapping_add(*b));
        t[at] = 0u8.wrapping_sub(sum);
    }

    fn sdt(sig: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut t = Vec::new();
        t.extend_from_slice(sig);
        t.extend_from_slice(&((SDT_HEADER + body.len()) as u32).to_le_bytes());
        t.resize(SDT_HEADER, 0);
        t[8] = 1;
        t.extend_from_slice(body);
        let n = t.len();
        fix_checksum(&mut t, 9, n);
        t
    }

    fn mcfg_entry(base: u64, seg: u16, start: u8, end: u8) -> Vec<u8> {
        let mut e = Vec::new();
        e.extend_from_slice(&base.to_le_bytes());
        e.extend_from_slice(&seg.to_le_bytes());
        e.push(start);
        e.push(end);
        e.extend_from_slice(&[0; 4]);
        e
    }

    fn mcfg(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut body = vec![0u8; MCFG_PREAMBLE];
        for e in entries {
            body.extend_from_slice(e);
        }
        sdt(b"MCFG", &body)
    }

    fn rsdp(revision: u8, rsdt: u32, xsdt: u64) -> Vec<u8> {
        let mut r = vec![0u8; RSDP_V2_BYTES];
        r[0..8].copy_from_slice(b"RSD PTR ");
        r[15] = revision;
        r[16..20].copy_from_slice(&rsdt.to_le_bytes());
        r[20..24].copy_from_slice(&(RSDP_V2_BYTES as u32).to_le_bytes());
        r[24..32].copy_from_slice(&xsdt.to_le_bytes());
        fix_checksum(&mut r, 8, RSDP_V1_BYTES);
        // extended checksum at 32 over the whole structure
        r[32] = 0;
        let sum = r.iter().fold(0u8, |a, b| a.wrapping_add(*b));
        r[32] = 0u8.wrapping_sub(sum);
        r
    }

    const RSDP: u64 = 0x1000;
    const XSDT: u64 = 0x2000;
    const TABLE: u64 = 0x3000;
    const OTHER: u64 = 0x4000;

    fn world(entries: &[Vec<u8>]) -> Mem {
        let other = sdt(b"APIC", &[0; 8]);
        let mut x = Vec::new();
        x.extend_from_slice(&OTHER.to_le_bytes());
        x.extend_from_slice(&TABLE.to_le_bytes());
        Mem(vec![
            (RSDP, rsdp(2, 0, XSDT)),
            (XSDT, sdt(b"XSDT", &x)),
            (TABLE, mcfg(entries)),
            (OTHER, other),
        ])
    }

    fn iommus(name: &[u8; 4], structures: &[Vec<u8>]) -> Vec<Iommu> {
        let mut body = vec![0u8; 12];
        body.extend(structures.concat());
        let mut mem = world(&[]);
        mem.0[2].1 = sdt(name, &body);
        let mut out = Vec::new();
        find_iommus(&mem, RSDP, |i| out.push(i));
        out
    }

    fn structure(kind: u8, len: u16, base: u64) -> Vec<u8> {
        let mut s = vec![0u8; usize::from(len).max(16)];
        s[0] = kind;
        s[2..4].copy_from_slice(&len.to_le_bytes());
        s[8..16].copy_from_slice(&base.to_le_bytes());
        s
    }

    /// An address space descriptor of 32 or 64 bits.
    fn descriptor(wide: bool, kind: u8, flags: u8, min: u64, max: u64, len: u64) -> Vec<u8> {
        let mut d = if wide {
            vec![0x8A, 43, 0, kind, flags, 1]
        } else {
            vec![0x87, 23, 0, kind, flags, 1]
        };
        for v in [0, min, max, 0, len] {
            d.extend_from_slice(&v.to_le_bytes()[..if wide { 8 } else { 4 }]);
        }
        d
    }

    fn bridge_memory(aml: &[Vec<u8>], x_dsdt: bool) -> Vec<(u32, u32)> {
        const DSDT: u64 = 0x5000;
        let mut fadt = vec![0u8; 148 - SDT_HEADER];
        if x_dsdt {
            fadt[140 - SDT_HEADER..].copy_from_slice(&DSDT.to_le_bytes());
        } else {
            fadt[40 - SDT_HEADER..44 - SDT_HEADER].copy_from_slice(&(DSDT as u32).to_le_bytes());
        }
        let mut mem = world(&[]);
        mem.0[2].1 = sdt(b"FACP", &fadt);
        mem.0.push((DSDT, sdt(b"DSDT", &aml.concat())));
        let mut out = Vec::new();
        find_bridge_memory(&mem, RSDP, |base, len| out.push((base, len)));
        out
    }

    #[test]
    fn names_every_allocation_of_config_space() {
        let mem = world(&[
            mcfg_entry(0xE000_0000, 0, 0, 0x7F),
            mcfg_entry(0xD000_0000, 1, 0, 0x0F),
            mcfg_entry(0xC000_0000, 0, 0x80, 0xFF),
        ]);
        let mut all = Vec::new();
        find_config_space(&mem, RSDP, |r| all.push((r.base, r.start_bus, r.end_bus)));
        assert_eq!(
            all,
            [
                (0xE000_0000, 0, 0x7F),
                (0xD000_0000, 0, 0x0F),
                (0xC000_0000, 0x80, 0xFF)
            ]
        );
    }

    #[test]
    fn finds_the_memory_that_a_root_bridge_passes_on() {
        let low = descriptor(false, 0, 0x0C, 0x1000_0000, 0x3EFE_FFFF, 0x2EFF_0000);
        let wide = descriptor(true, 0, 0x0C, 0x8000_0000, 0x8FFF_FFFF, 0x1000_0000);
        let high = descriptor(true, 0, 0x0C, 1 << 39, (1 << 40) - 1, 1 << 39);
        let code = vec![0x08, 0x87, 0x8A, b'_', b'C', b'R', b'S'];
        for x_dsdt in [true, false] {
            assert_eq!(
                bridge_memory(
                    &[code.clone(), low.clone(), high.clone(), wide.clone()],
                    x_dsdt
                ),
                [(0x1000_0000, 0x2EFF_0000), (0x8000_0000, 0x1000_0000)]
            );
        }
    }

    #[test]
    fn no_other_descriptor_is_a_bridges_memory() {
        let at = |flags, kind, min, max, len| descriptor(false, kind, flags, min, max, len);
        let (min, max, len) = (0x1000_0000, 0x1FFF_FFFF, 0x1000_0000);
        for bad in [
            at(0x0D, 0, min, max, len),                // a device's own
            at(0x0C, 1, min, max, len),                // ports
            at(0x04, 0, min, max, len),                // an end that is not fixed
            at(0x0C, 0, min, max, len - 1),            // its length is another
            at(0x0C, 0, 0xA_0000, 0xB_FFFF, 0x2_0000), // the old VGA range
            at(0x0C, 0, max + 1, min, len),            // the ends the wrong way round
            at(0x0C, 0, 0, u64::from(u32::MAX), 0),    // all of it, whose length does not fit
            at(0x0C, 0, min, max, len)[..20].to_vec(), // cut off by the table's end
        ] {
            assert_eq!(bridge_memory(&[bad], true), []);
        }
    }

    #[test]
    fn finds_the_iommus_of_both_makers() {
        let intel = [
            structure(1, 24, 0x7000_0000), // RMRR: memory, not a unit
            structure(0, 16, 0xFED9_0000),
            structure(0, 24, 0xFED9_1000),
        ];
        assert_eq!(
            iommus(b"DMAR", &intel),
            [Iommu::Intel(0xFED9_0000), Iommu::Intel(0xFED9_1000)]
        );
        let amd = [structure(0x10, 24, 0xFEB8_0000)];
        assert_eq!(iommus(b"IVRS", &amd), [Iommu::Amd(0xFEB8_0000)]);
        assert_eq!(
            Iommu::Intel(0xFED9_0000).enabled_bit(),
            (0xFED9_001C, 1 << 31)
        );
        assert_eq!(iommus(b"APIC", &intel), []);
        // A structure without a length ends the walk; one that says too much ends it too.
        let bad = [structure(1, 0, 0), structure(0, 16, 0xFED9_0000)];
        assert_eq!(iommus(b"DMAR", &bad), []);
        let long = [structure(0, 16, 0xFED9_0000), structure(0, 0xFFFF, 0)];
        assert_eq!(iommus(b"DMAR", &long), [Iommu::Intel(0xFED9_0000)]);
    }

    #[test]
    fn finds_the_ecam_window_through_the_xsdt() {
        let mem = world(&[mcfg_entry(0xB000_0000, 0, 0, 255)]);
        assert_eq!(
            find_ecam(&mem, RSDP),
            Some(EcamRegion {
                base: 0xB000_0000,
                segment: 0,
                start_bus: 0,
                end_bus: 255
            })
        );
        assert_eq!(find_ecam(&mem, RSDP).unwrap().len(), 256 << 20);
    }

    #[test]
    fn falls_back_to_the_rsdt_for_a_revision_0_rsdp() {
        let mut r = Vec::new();
        r.extend_from_slice(&(TABLE as u32).to_le_bytes());
        let mut mem = world(&[mcfg_entry(0xE000_0000, 0, 0, 63)]);
        mem.0[0] = (RSDP, rsdp(0, XSDT as u32, 0));
        mem.0[1] = (XSDT, sdt(b"RSDT", &r));
        assert_eq!(find_ecam(&mem, RSDP).unwrap().base, 0xE000_0000);
    }

    #[test]
    fn a_corrupt_xsdt_does_not_hide_a_good_rsdt() {
        let mut r = Vec::new();
        r.extend_from_slice(&(TABLE as u32).to_le_bytes());
        let mut mem = world(&[mcfg_entry(0xB000_0000, 0, 0, 255)]);
        // v2 RSDP naming BOTH: an XSDT whose checksum is broken, and an RSDT.
        mem.0[0] = (RSDP, rsdp(2, 0x5000, XSDT));
        mem.0[1].1[9] ^= 1; // corrupt the XSDT
        mem.0.push((0x5000, sdt(b"RSDT", &r)));
        assert_eq!(find_ecam(&mem, RSDP).unwrap().base, 0xB000_0000);
        // ...and with neither usable, nothing is found.
        mem.0.pop();
        assert_eq!(find_ecam(&mem, RSDP), None);
    }

    #[test]
    fn a_valid_xsdt_without_mcfg_does_not_fall_back_to_a_stale_rsdt() {
        // XSDT is valid but names no MCFG; an RSDT beside it does. ACPI says
        // the RSDT is ignored when the XSDT is valid, so the answer is None.
        let mut r = Vec::new();
        r.extend_from_slice(&(TABLE as u32).to_le_bytes());
        let mut mem = world(&[mcfg_entry(0xB000_0000, 0, 0, 255)]);
        mem.0[0] = (RSDP, rsdp(2, 0x5000, XSDT));
        mem.0[1] = (XSDT, sdt(b"XSDT", &OTHER.to_le_bytes())); // APIC only
        mem.0.push((0x5000, sdt(b"RSDT", &r)));
        assert_eq!(find_ecam(&mem, RSDP), None);
    }

    #[test]
    fn region_len_never_underflows() {
        let bad = EcamRegion {
            base: 0xB000_0000,
            segment: 0,
            start_bus: 9,
            end_bus: 3,
        };
        assert_eq!(bad.len(), 0);
        assert!(bad.is_empty());
        let one = EcamRegion { end_bus: 9, ..bad };
        assert_eq!(one.len(), 1 << 20);
        assert!(!one.is_empty());
    }

    #[test]
    fn skips_other_segments_and_takes_the_first_valid_segment_0_entry() {
        let mem = world(&[
            mcfg_entry(0x9000_0000, 1, 0, 255),
            mcfg_entry(0xB000_0000, 0, 0, 127),
        ]);
        let r = find_ecam(&mem, RSDP).unwrap();
        assert_eq!((r.base, r.end_bus), (0xB000_0000, 127));
    }

    #[test]
    fn rejects_malformed_entries() {
        for bad in [
            mcfg_entry(0xB000_0000, 0, 9, 3),                // end < start
            mcfg_entry(0, 0, 0, 255),                        // null base
            mcfg_entry(0xB000_0001, 0, 0, 255),              // misaligned
            mcfg_entry(u64::MAX - (1 << 20) + 1, 0, 0, 255), // wraps
        ] {
            assert_eq!(find_ecam(&world(&[bad]), RSDP), None);
        }
        assert_eq!(find_ecam(&world(&[]), RSDP), None);
    }

    #[test]
    fn rejects_bad_checksums_signatures_and_lengths() {
        // RSDP checksum
        let mut mem = world(&[mcfg_entry(0xB000_0000, 0, 0, 255)]);
        mem.0[0].1[9] ^= 1;
        assert_eq!(find_ecam(&mem, RSDP), None);
        // RSDP signature
        let mut mem = world(&[mcfg_entry(0xB000_0000, 0, 0, 255)]);
        mem.0[0].1[0] = b'X';
        assert_eq!(find_ecam(&mem, RSDP), None);
        // MCFG checksum: that table is skipped, so no ECAM is found
        let mut mem = world(&[mcfg_entry(0xB000_0000, 0, 0, 255)]);
        let n = mem.0[2].1.len();
        mem.0[2].1[n - 1] ^= 1;
        assert_eq!(find_ecam(&mem, RSDP), None);
        // absurd length field
        let mut mem = world(&[mcfg_entry(0xB000_0000, 0, 0, 255)]);
        mem.0[2].1[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(find_ecam(&mem, RSDP), None);
        // length shorter than the header
        let mut mem = world(&[mcfg_entry(0xB000_0000, 0, 0, 255)]);
        mem.0[2].1[4..8].copy_from_slice(&8u32.to_le_bytes());
        assert_eq!(find_ecam(&mem, RSDP), None);
    }

    #[test]
    fn unreadable_memory_and_wrapping_spans_fail_closed() {
        let empty = Mem(Vec::new());
        assert_eq!(find_ecam(&empty, RSDP), None);
        assert_eq!(find_ecam(&empty, u64::MAX), None);
        // an XSDT entry pointing at unreadable memory is skipped, not fatal
        let mut mem = world(&[mcfg_entry(0xB000_0000, 0, 0, 255)]);
        mem.0[3].0 = 0xFFFF_0000;
        assert!(find_ecam(&mem, RSDP).is_some());
        assert_eq!(byte_sum(&empty, u64::MAX - 3, 8), None);
    }
}
