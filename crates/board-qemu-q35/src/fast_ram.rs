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
//!
//! **At its own address when it can be.** Drivers written for Emu68 give a PCI card the
//! guest's address of a buffer as it is. So with the `dtboard`, [`allocate`] first looks for
//! pages that the guest can have at the address they have in the PC (`docs/pcie-library.md`
//! §15). Which pages is up to firmware's memory map; no address is demanded.

use alloc::string::String;
use alloc::vec::Vec;

use machine_core::fastram::{fits_unboarded, UNBOARDED_RANGE};
use uefi::boot::{self, AllocateType, MemoryType};
use uefi::mem::memory_map::MemoryMap;

/// Preferred fast RAM size, matching `machine-hosted --fast-ram-mb`'s
/// default and `tools/amibake/m68k-machine.toml`'s declared machine
/// shape.
const PREFERRED_MB: u32 = 256;

/// Below this, don't bother -- not enough to be worth a Zorro III board
/// and an AUTOCONFIG slot for. `machine_core::fastram`'s own minimum
/// extended-table size is smaller than this, but a few hundred KB of
/// fast RAM buys this board nothing devsoak's ~2 MB working set needs.
const FLOOR_MB: u32 = 1;

/// Below this, more fast RAM elsewhere is better than some at its own address.
const SAME_ADDRESS_FLOOR_MB: u32 = 64;

/// Where Kickstart starts to place Zorro III boards. RAM below it cannot be in their way.
/// Only a preference: `MachineBus` looks where the boards really went.
const BOARDS_FROM: u64 = 0x4000_0000;

/// What the boards can take from there on: as many as the chain holds, of 16 MB each.
const BOARDS_ROOM: u64 = (machine_core::autoconfig::MAX_BOARDS as u64) << 24;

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
    /// The guest is to have it at the address it has here, for `with_fast_ram_at`.
    pub same_address: Option<u32>,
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
            let reach = if self.same_address.is_some() {
                "the guest's address for it too"
            } else if self.below_4g {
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
    // MaxAddress names the highest address the allocation may END at.
    let kind = if low {
        AllocateType::MaxAddress(0xFFFF_FFFF)
    } else {
        AllocateType::AnyPages
    };
    allocate_zeroed(kind, bytes)
}

fn allocate_zeroed(kind: AllocateType, bytes: usize) -> Option<&'static mut [u8]> {
    let pages = bytes.div_ceil(uefi::boot::PAGE_SIZE);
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

/// Free memory of `size` bytes at an address that the guest can use too: as high as possible
/// below where the boards go, or else as high as possible past them.
fn same_address_pages(size: u64) -> Option<(u32, &'static mut [u8])> {
    const ALIGN: u64 = 1 << 20;
    let map = boot::memory_map(MemoryType::LOADER_DATA).ok()?;
    let past_boards = BOARDS_FROM + BOARDS_ROOM..UNBOARDED_RANGE.end;
    for range in [UNBOARDED_RANGE.start..BOARDS_FROM, past_boards] {
        let mut bases: Vec<u64> = map
            .entries()
            .filter(|d| d.ty == MemoryType::CONVENTIONAL)
            .filter_map(|d| {
                let end = d.phys_start + d.page_count * boot::PAGE_SIZE as u64;
                let base = end.min(range.end).checked_sub(size)? & !(ALIGN - 1);
                (base >= d.phys_start.max(range.start) && fits_unboarded(base, size))
                    .then_some(base)
            })
            .collect();
        bases.sort_unstable();
        for base in bases.into_iter().rev() {
            let at = AllocateType::Address(base);
            if let (Some(mem), Ok(base)) = (allocate_zeroed(at, size as usize), base.try_into()) {
                return Some((base, mem));
            }
        }
    }
    None
}

/// Try to allocate [`PREFERRED_MB`] of fast RAM from UEFI boot services,
/// halving on failure down to [`FLOOR_MB`]: every size below 4 GiB first
/// (module docs -- smaller DMA-reachable RAM beats larger RAM a driver
/// cannot use), then every size anywhere. Returns the first that
/// succeeded, or `None` if even the floor size failed everywhere.
///
/// With `same_address`, memory that the guest can have at its own address goes before all that.
pub fn allocate(same_address: bool) -> FastRam {
    let mut size_mb = PREFERRED_MB;
    while same_address && size_mb >= SAME_ADDRESS_FLOOR_MB {
        if let Some((base, mem)) = same_address_pages(u64::from(size_mb) << 20) {
            return FastRam {
                below_4g: true,
                mem: Some(mem),
                requested_mb: PREFERRED_MB,
                got_mb: size_mb,
                same_address: Some(base),
            };
        }
        size_mb /= 2;
    }
    for low in [true, false] {
        let mut size_mb = PREFERRED_MB;
        loop {
            if let Some(mem) = pages((size_mb as usize) * 1024 * 1024, low) {
                return FastRam {
                    below_4g: below_4g(mem),
                    mem: Some(mem),
                    requested_mb: PREFERRED_MB,
                    got_mb: size_mb,
                    same_address: None,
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
        same_address: None,
    }
}
