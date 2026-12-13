//! Fast RAM allocated from UEFI boot services.
//!
//! `MachineBus::with_fast_ram` (`machine-core` has no allocator) borrows
//! caller-owned storage for as long as the bus lives, exactly like chip
//! RAM and VRAM. On this board that storage comes from
//! `uefi::boot::allocate_pages` rather than a static buffer --
//! `board-qemu-q35`'s boot-services allocator is already in play for
//! everything else (`main.rs`'s module doc comment), and 256 MB is far
//! too large for a static `.bss` array or this payload's stack.
//!
//! **Why 256 MB, and why it can fall back:** `machine-hosted --fast-ram-mb`
//! defaults to 256 (`crates/machine-hosted/src/cli.rs`), and
//! `tools/amibake/m68k-machine.toml` declares that as this machine's
//! shape -- so this board matches it when it can. But a UEFI boot-time
//! allocator has none of a hosted process's virtual-memory headroom
//! (real firmware, or QEMU given a small `-m`, may simply not have 256
//! MB of pages free this early), and devsoak's four workers only ever
//! needed on the order of 2 MB of buffers (`docs/hostblk-soak.md`) --
//! so less fast RAM is a real, useful machine, not a failed one.
//! [`allocate`] halves its request on `OUT_OF_RESOURCES`/`NOT_FOUND`
//! down to a floor, and reports exactly what it got (or that it got
//! nothing) rather than failing the whole boot over a RAM board that
//! was never mandatory to begin with (`MachineBus::with_fast_ram`'s own
//! doc comment: omitting it just means the chain and its address space
//! go untouched).
//!
//! **Below 4 GiB when it can be.** Fast RAM is where a PCI driver's DMA
//! buffers land (a framebuffer for `virtiogfx.card` is several MB, more
//! than chip RAM), and the bridge's DMA table hands drivers its *host
//! physical* address (`docs/pcibridge-protocol.md` §4a). A driver can
//! only express 32 bits, so [`allocate`] tries every size below 4 GiB
//! before any size anywhere, and says which it got: above 4 GiB the RAM
//! still works, but `pcie.library` refuses to translate it for DMA. Chip
//! RAM, also in the DMA table, comes from [`pages`] below 4 GiB too
//! (`main.rs`).

use alloc::string::String;

use uefi::boot::{self, AllocateType, MemoryType};

/// Preferred fast RAM size, matching `machine-hosted --fast-ram-mb`'s
/// default and `tools/amibake/m68k-machine.toml`'s declared machine
/// shape.
const PREFERRED_MB: u32 = 256;

/// Below this, don't bother -- not enough to be worth a Zorro III board
/// and an AUTOCONFIG slot for. `machine_core::fastram`'s own minimum
/// extended-table size is smaller than this, but a few hundred KB of
/// fast RAM buys this board nothing devsoak's ~2 MB working set needs.
const FLOOR_MB: u32 = 1;

/// Outcome of [`allocate`]: the memory (if any), and how it compares to
/// what was asked for -- both worth reporting, per this module's doc
/// comment.
pub struct FastRam {
    pub mem: Option<&'static mut [u8]>,
    pub requested_mb: u32,
    pub got_mb: u32,
    /// Whether the whole buffer lies below 4 GiB, so a 32-bit DMA
    /// address can name every byte of it.
    pub below_4g: bool,
}

impl FastRam {
    pub fn describe(&self) -> String {
        if let Some(mem) = &self.mem {
            let size = if self.got_mb == self.requested_mb {
                alloc::format!("{} MB", self.got_mb)
            } else {
                alloc::format!(
                    "{} MB (wanted {} MB; halved down until an allocation succeeded)",
                    self.got_mb,
                    self.requested_mb
                )
            };
            let reach = if self.below_4g {
                "below 4 GiB, so 32-bit DMA reaches it"
            } else {
                "NOT below 4 GiB, so pcie.library will refuse it for DMA"
            };
            alloc::format!(
                "fast RAM: {size} allocated from boot services at {:#x}, {reach}",
                mem.as_ptr() as usize
            )
        } else {
            alloc::format!(
                "fast RAM: none -- boot services could not satisfy even a {FLOOR_MB} MB \
                 request -- continuing with chip RAM only"
            )
        }
    }
}

/// Zeroed pages from boot services, never freed (this board never calls
/// `ExitBootServices`, so they live for the run, like every other buffer
/// it owns). `low` asks for them to end at or below 4 GiB.
pub fn pages(bytes: usize, low: bool) -> Option<&'static mut [u8]> {
    let pages = bytes.div_ceil(uefi::boot::PAGE_SIZE);
    // MaxAddress names the highest address the allocation may END at.
    let kind = if low {
        AllocateType::MaxAddress(0xFFFF_FFFF)
    } else {
        AllocateType::AnyPages
    };
    let ptr = boot::allocate_pages(kind, MemoryType::LOADER_DATA, pages).ok()?;
    let len = pages * uefi::boot::PAGE_SIZE;
    // SAFETY: `allocate_pages` just returned this pointer as the start of a
    // fresh, exclusively-owned allocation of `len` bytes; nothing else can
    // alias it, and it is never freed (above).
    let mem: &'static mut [u8] = unsafe { core::slice::from_raw_parts_mut(ptr.as_ptr(), len) };
    mem.fill(0);
    Some(mem)
}

/// Whether `mem` ends at or below 4 GiB, so its host physical addresses
/// fit a 32-bit bus address.
pub fn below_4g(mem: &[u8]) -> bool {
    mem.as_ptr() as u64 + mem.len() as u64 <= 1 << 32
}

/// [`pages`] below 4 GiB if boot services have them, anywhere otherwise;
/// the flag says which (true: DMA-reachable).
pub fn pages_prefer_low(bytes: usize) -> Option<(&'static mut [u8], bool)> {
    let mem = pages(bytes, true).or_else(|| pages(bytes, false))?;
    let low = below_4g(mem);
    Some((mem, low))
}

/// Try to allocate [`PREFERRED_MB`] of fast RAM from UEFI boot services,
/// halving on failure down to [`FLOOR_MB`]: every size below 4 GiB first
/// (module docs -- smaller DMA-reachable RAM beats larger RAM a driver
/// cannot use), then every size anywhere. Returns the first that
/// succeeded, or `None` if even the floor size failed everywhere.
pub fn allocate() -> FastRam {
    for low in [true, false] {
        let mut size_mb = PREFERRED_MB;
        loop {
            if let Some(mem) = pages((size_mb as usize) * 1024 * 1024, low) {
                return FastRam {
                    below_4g: below_4g(mem),
                    mem: Some(mem),
                    requested_mb: PREFERRED_MB,
                    got_mb: size_mb,
                };
            }
            if size_mb == FLOOR_MB {
                break;
            }
            size_mb = (size_mb / 2).max(FLOOR_MB);
        }
    }
    FastRam {
        mem: None,
        requested_mb: PREFERRED_MB,
        got_mb: 0,
        below_4g: false,
    }
}
