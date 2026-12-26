//! What every virtio PCI function has: the capabilities, the common registers, split
//! virtqueues and MSI-X (virtio 1.x sections 2.7 and 4.1). [`Transport`] is embedded by
//! [`super::VirtioNetStub`] and [`super::VirtioBlk`], which add their configuration and what
//! they do with a buffer.
//!
//! Every guest-controlled ring field is walked with checked arithmetic. What fails validation
//! sets [`status_bits::DEVICE_NEEDS_RESET`], and the device does nothing more until the driver
//! resets it.

use super::{all_ones, command_bits, AccessWidth, BarKind, ConfigSpace, ConfigSpaceIdentity};

/// BAR0: 16 KiB, exactly tiled by the four capability windows below.
pub(super) const BAR0_SIZE: u32 = 16 * 1024;

/// First byte of the capability chain: past the fixed header, where nothing else claims space.
pub(super) const CAP_COMMON_OFFSET: u16 = 0x40;
const CAP_NOTIFY_OFFSET: u16 = CAP_COMMON_OFFSET + virtio_cap::BASIC_LEN as u16;
const CAP_ISR_OFFSET: u16 = CAP_NOTIFY_OFFSET + virtio_cap::NOTIFY_LEN as u16;
pub(super) const CAP_DEVICE_OFFSET: u16 = CAP_ISR_OFFSET + virtio_cap::BASIC_LEN as u16;
/// Only with [`Transport::with_msix`].
pub(super) const CAP_MSIX_OFFSET: u16 = CAP_DEVICE_OFFSET + virtio_cap::BASIC_LEN as u16;
const CAPS_LEN: usize = (CAP_MSIX_OFFSET - CAP_COMMON_OFFSET) as usize;
const MSIX_CAP_LEN: usize = 12;

const COMMON_CFG_BAR_OFFSET: u32 = 0x0000;
const COMMON_CFG_BAR_LEN: u32 = 0x1000;
const NOTIFY_CFG_BAR_OFFSET: u32 = 0x1000;
const NOTIFY_CFG_BAR_LEN: u32 = 0x1000;
/// One `le32` for each queue, as common real devices have it.
const NOTIFY_OFF_MULTIPLIER: u32 = 4;
pub(super) const ISR_CFG_BAR_OFFSET: u32 = 0x2000;
const ISR_CFG_BAR_LEN: u32 = 0x1000;
pub(super) const DEVICE_CFG_BAR_OFFSET: u32 = 0x3000;
const DEVICE_CFG_BAR_LEN: u32 = 0x1000;

/// The largest queue a driver may negotiate down from, and what `queue_size` reads before it
/// has. Small enough that the bound on a descriptor chain stays cheap.
pub(super) const QUEUE_SIZE_MAX: u16 = 256;
/// "No vector": what the vector registers read before the driver chose one, after it chose one
/// that does not exist, and always without MSI-X.
const NO_VECTOR: u16 = 0xFFFF;
/// The MSI-X table and pending bits.
const MSIX_BAR: usize = 1;
/// The most vectors a function here has: one for each of two queues, one for configuration.
const MAX_VECTORS: usize = 3;

/// `VIRTIO_F_VERSION_1`, bit 32 (virtio 1.x section 6): required of every non-transitional
/// device, and what the `FEATURES_OK` guard checks for.
pub(super) const F_VERSION_1: u64 = 1 << 32;

/// Byte layout of the OASIS virtio 1.x `struct virtio_pci_cap` this file
/// hand-encodes for [`Transport`] — kept as a private module of named
/// field-offset consts rather than a `#[repr(C)]` struct so the encoding
/// is visibly explicit (this crate has no reason to trust the host
/// compiler's layout for a byte format a guest driver parses field by
/// field), matching the "encode these bytes by hand" instruction this
/// increment was scoped under.
pub(super) mod virtio_cap {
    /// `PCI_CAP_ID_VNDR` — every virtio structure capability uses this.
    pub const CAP_VNDR: u8 = 0x09;

    pub const CFG_TYPE_COMMON: u8 = 1;
    pub const CFG_TYPE_NOTIFY: u8 = 2;
    pub const CFG_TYPE_ISR: u8 = 3;
    pub const CFG_TYPE_DEVICE: u8 = 4;

    /// `sizeof(struct virtio_pci_cap)`: cap_vndr, cap_next, cap_len,
    /// cfg_type, bar, id, `padding[2]`, offset (le32), length (le32).
    pub const BASIC_LEN: u8 = 16;
    /// `NOTIFY_CFG`'s capability additionally carries `notify_off_multiplier`
    /// (le32) after the basic fields.
    pub const NOTIFY_LEN: u8 = 20;

    /// Field byte offsets *within* one capability structure.
    pub const F_CAP_VNDR: usize = 0;
    pub const F_CAP_NEXT: usize = 1;
    pub const F_CAP_LEN: usize = 2;
    pub const F_CFG_TYPE: usize = 3;
    pub const F_BAR: usize = 4;
    pub const F_ID: usize = 5;
    // F_PADDING: usize = 6..8
    pub const F_OFFSET: usize = 8;
    pub const F_LENGTH: usize = 12;
    pub const F_NOTIFY_OFF_MULTIPLIER: usize = 16;
}

/// Split-virtqueue descriptor flags (module docs, virtio 1.x §2.7.5).
pub(super) mod desc_flags {
    /// This descriptor continues via `next`.
    pub const NEXT: u16 = 1;
    /// Device-writable (a receive buffer), rather than device-readable
    /// (a transmit buffer).
    pub const WRITE: u16 = 2;
    /// Indirect descriptor table -- not supported by this device; seeing
    /// this flag on a chain fails that chain closed (module docs on
    /// [`super::Transport`]'s hostile-input posture).
    pub const INDIRECT: u16 = 4;
}

/// Device-status bits (module docs, virtio 1.x §2.1).
/// Recorded in full even though this device's own logic only ever tests
/// `FEATURES_OK`/`DRIVER_OK`/`DEVICE_NEEDS_RESET` by name (the rest are
/// simply passed through a `device_status` write verbatim) -- a reader
/// checking this device's behaviour against the spec's status-bit table
/// should find the whole table here, not just the bits this file happens
/// to branch on.
#[allow(dead_code)]
pub(super) mod status_bits {
    pub const ACKNOWLEDGE: u8 = 1;
    pub const DRIVER: u8 = 2;
    pub const DRIVER_OK: u8 = 4;
    pub const FEATURES_OK: u8 = 8;
    pub const DEVICE_NEEDS_RESET: u8 = 64;
    pub const FAILED: u8 = 128;
}

/// Byte offsets within the `COMMON_CFG` window (module docs) -- the
/// modern virtio-pci `struct virtio_pci_common_cfg` layout (virtio 1.x
/// §4.1.4.3), hand-encoded the same way [`virtio_cap`] hand-encodes the
/// capability structures: this crate has no reason to trust the host
/// compiler's layout for a byte format a guest driver parses field by
/// field.
pub(super) mod common_off {
    pub const DEVICE_FEATURE_SELECT: u32 = 0x00;
    pub const DEVICE_FEATURE: u32 = 0x04;
    pub const DRIVER_FEATURE_SELECT: u32 = 0x08;
    pub const DRIVER_FEATURE: u32 = 0x0C;
    pub const MSIX_CONFIG: u32 = 0x10;
    pub const NUM_QUEUES: u32 = 0x12;
    pub const DEVICE_STATUS: u32 = 0x14;
    pub const CONFIG_GENERATION: u32 = 0x15;
    pub const QUEUE_SELECT: u32 = 0x16;
    pub const QUEUE_SIZE: u32 = 0x18;
    pub const QUEUE_MSIX_VECTOR: u32 = 0x1A;
    pub const QUEUE_ENABLE: u32 = 0x1C;
    pub const QUEUE_NOTIFY_OFF: u32 = 0x1E;
    pub const QUEUE_DESC: u32 = 0x20;
    pub const QUEUE_DRIVER: u32 = 0x28;
    pub const QUEUE_DEVICE: u32 = 0x30;
    // Byte 0x38 and up, to `VirtioNetStub::COMMON_CFG_BAR_LEN`, is not
    // named here at all: it reads `0`/discards writes via
    // `VirtioNetStub::common_read_byte`/`common_write_byte`'s own
    // catch-all arm, the same "reserved reads as zero" posture
    // `ConfigSpace` takes.
}

/// One virtqueue's negotiated shape and ring position.
#[derive(Clone, Copy)]
pub(super) struct VirtQueueState {
    /// Driver-selected size, `1..=`[`QUEUE_SIZE_MAX`].
    /// Never `0`: every place that could set it that way clamps instead
    /// (module docs) -- so every modulo against `size` elsewhere in this
    /// file is safe without an extra runtime check at the use site.
    size: u16,
    pub(super) enabled: bool,
    /// Guest address of the descriptor table.
    desc_addr: u64,
    /// Guest address of the avail (driver-owned) ring.
    driver_addr: u64,
    /// Guest address of the used (device-owned) ring.
    device_addr: u64,
    /// The avail ring index this device has consumed up to -- this
    /// device's own shadow, compared against the guest's live
    /// `avail.idx` each poll; never read back out of guest memory.
    last_avail_idx: u16,
    /// The next slot this device will publish into the used ring, and
    /// the value written to `used.idx` after it does -- this device's
    /// own shadow of state it, not the driver, owns.
    used_idx: u16,
}

impl VirtQueueState {
    /// The state every queue starts in, both at construction and after a
    /// `device_status` reset-to-zero (module docs) -- `size` starts at
    /// the device's maximum, matching a real device's queue_size
    /// register before any driver has negotiated a smaller one down.
    const fn reset(max_size: u16) -> Self {
        Self {
            size: max_size,
            enabled: false,
            desc_addr: 0,
            driver_addr: 0,
            device_addr: 0,
            last_avail_idx: 0,
            used_idx: 0,
        }
    }
}

/// Read a little-endian `u16` from guest memory at `addr`, or `None` if
/// `addr` does not fit a 32-bit guest address or the span is not fully
/// mapped -- see [`crate::GuestMemory::ram_slice`]'s own contract. Free function
/// (not a method) because both directions of ring-walking need it and
/// neither needs `self`.
fn gm_read_u16(mem: &dyn crate::GuestMemory, addr: u64) -> Option<u16> {
    let a = u32::try_from(addr).ok()?;
    let s = mem.ram_slice(a, 2)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

/// Write a little-endian `u16` into guest memory at `addr`, or `None` on
/// the same failure conditions as [`gm_read_u16`] -- never partially
/// written: [`crate::GuestMemory::ram_slice_mut`] hands back the whole span or
/// nothing.
fn gm_write_u16(mem: &mut dyn crate::GuestMemory, addr: u64, value: u16) -> Option<()> {
    let a = u32::try_from(addr).ok()?;
    let s = mem.ram_slice_mut(a, 2)?;
    s.copy_from_slice(&value.to_le_bytes());
    Some(())
}

/// The `u32` equivalent of [`gm_write_u16`].
fn gm_write_u32(mem: &mut dyn crate::GuestMemory, addr: u64, value: u32) -> Option<()> {
    let a = u32::try_from(addr).ok()?;
    let s = mem.ram_slice_mut(a, 4)?;
    s.copy_from_slice(&value.to_le_bytes());
    Some(())
}

fn lane_u16(value: u16, lane: u32) -> u8 {
    value.to_le_bytes()[lane as usize]
}

fn merge_u16(value: u16, lane: u32, byte: u8) -> u16 {
    let mut bytes = value.to_le_bytes();
    bytes[lane as usize] = byte;
    u16::from_le_bytes(bytes)
}

fn lane_u32_of(value: u32, lane: u32) -> u8 {
    value.to_le_bytes()[lane as usize]
}

fn merge_u32_of(value: u32, lane: u32, byte: u8) -> u32 {
    let mut bytes = value.to_le_bytes();
    bytes[lane as usize] = byte;
    u32::from_le_bytes(bytes)
}

fn lane_u64(value: u64, lane: u32) -> u8 {
    value.to_le_bytes()[lane as usize]
}

fn merge_u64(value: u64, lane: u32, byte: u8) -> u64 {
    let mut bytes = value.to_le_bytes();
    bytes[lane as usize] = byte;
    u64::from_le_bytes(bytes)
}

/// The MSI-X half of a function: its control bits, a table of vectors, and
/// what it has sent.
pub(super) struct Msix {
    enabled: bool,
    mask_all: bool,
    /// Address low and high, data, and control (bit 0 masks the vector).
    table: [[u32; 4]; MAX_VECTORS],
    /// How many of the table's entries there are.
    vectors: usize,
    /// Vectors that came up while masked: the pending bit array.
    pending: u32,
    /// Vectors whose message is on its way.
    sent: u32,
}

impl Msix {
    /// Where the pending bits are in the BAR that has the table at 0.
    pub(super) const PBA: u32 = 0x800;

    fn new(vectors: usize) -> Self {
        debug_assert!(vectors <= MAX_VECTORS);
        Self {
            enabled: false,
            mask_all: false,
            table: [[0, 0, 0, 1]; MAX_VECTORS],
            vectors,
            pending: 0,
            sent: 0,
        }
    }

    /// The capability, last in its chain, for a table in BAR `bar`.
    fn capability(&self, bar: u8) -> [u8; MSIX_CAP_LEN] {
        let mut cap = [0; MSIX_CAP_LEN];
        cap[0] = 0x11;
        cap[2] = self.vectors as u8 - 1;
        cap[4] = bar;
        cap[8..12].copy_from_slice(&(Self::PBA | bar as u32).to_le_bytes());
        cap
    }

    /// The control word's high byte.
    fn control(&self) -> u8 {
        (self.enabled as u8) << 7 | (self.mask_all as u8) << 6
    }

    fn set_control(&mut self, byte: u8) {
        self.enabled = byte & 0x80 != 0;
        self.mask_all = byte & 0x40 != 0;
        self.send_pending();
    }

    fn raise(&mut self, vector: u16) {
        if (vector as usize) < self.vectors {
            self.pending |= 1 << vector;
            self.send_pending();
        }
    }

    fn send_pending(&mut self) {
        if !self.enabled || self.mask_all {
            return;
        }
        for (n, entry) in self.table.iter().enumerate() {
            if entry[3] & 1 == 0 {
                self.sent |= self.pending & 1 << n;
                self.pending &= !(1 << n);
            }
        }
    }

    fn take(&mut self) -> Option<(u64, u32)> {
        let n = self.sent.trailing_zeros() as usize;
        let entry = self.table.get(n)?;
        self.sent &= !(1 << n);
        Some(((entry[1] as u64) << 32 | entry[0] as u64, entry[2]))
    }

    /// The long at `offset` of the BAR. Like most hardware it only takes whole
    /// longs.
    fn read(&self, offset: u64) -> u32 {
        let entry = self.table[..self.vectors].get(offset as usize / 16);
        match entry {
            Some(entry) => entry[offset as usize % 16 / 4],
            None if offset == Self::PBA as u64 => self.pending,
            None => 0,
        }
    }

    fn write(&mut self, offset: u64, value: u32) {
        if let Some(entry) = self.table[..self.vectors].get_mut(offset as usize / 16) {
            let field = offset as usize % 16 / 4;
            entry[field] = if field == 3 { value & 1 } else { value };
            self.send_pending();
        }
    }
}

/// The half of a virtio PCI function that is the same for all of them, with `QUEUES` queues.
///
/// # BAR0 region map
///
/// | BAR0 offset | Region | Behaviour |
/// |---|---|---|
/// | `0x0000..0x1000` | `COMMON_CFG` | feature negotiation, status, per-queue registers |
/// | `0x1000..0x2000` | `NOTIFY` | write-only: the queue's number, see [`Self::take_notified`]; reads `0` |
/// | `0x2000..0x3000` | `ISR` | byte `0` is the read-to-clear ISR status; everything else reads `0` |
/// | `0x3000..0x4000` | `DEVICE_CFG` | the device's own bytes, read-only; reads `0` past them |
///
/// # Feature negotiation and the reset dance
///
/// `device_status` writes implement the specification's reset (`0` resets everything), and a
/// guard: a driver that sets `FEATURES_OK` without having acked `VIRTIO_F_VERSION_1` reads it
/// back clear (3.1.1's own "re-read and check"), and one that sets `DRIVER_OK` without
/// `FEATURES_OK` gets [`status_bits::DEVICE_NEEDS_RESET`] instead.
pub(super) struct Transport<const QUEUES: usize> {
    pub(super) config: ConfigSpace,
    offered: u64,

    device_feature_select: u32,
    driver_feature_select: u32,
    /// Bits the driver has acked, masked by what is offered as they are written.
    pub(super) acked_features: u64,
    pub(super) device_status: u8,
    queue_select: u16,
    pub(super) queues: [VirtQueueState; QUEUES],
    /// Queues whose doorbell rang since [`Self::take_notified`].
    notified: u32,

    /// Bit 0 set when a used buffer was added since the last read. Read-to-clear.
    isr_status: u8,

    /// Only with [`Self::with_msix`].
    msix: Option<Msix>,
    /// The vectors the driver chose for a change of configuration, and for each queue.
    config_vector: u16,
    queue_vectors: [u16; QUEUES],
}

impl<const QUEUES: usize> Transport<QUEUES> {
    pub(super) fn new(identity: ConfigSpaceIdentity, offered: u64) -> Self {
        let mut bars = [BarKind::None; 6];
        bars[0] = BarKind::Mem32 { size: BAR0_SIZE };
        let mut config = ConfigSpace::new(identity, bars);
        config.install_capabilities(CAP_COMMON_OFFSET, &Self::build_capability_chain());
        Self {
            config,
            offered,
            device_feature_select: 0,
            driver_feature_select: 0,
            acked_features: 0,
            device_status: 0,
            queue_select: 0,
            queues: [VirtQueueState::reset(QUEUE_SIZE_MAX); QUEUES],
            notified: 0,
            isr_status: 0,
            msix: None,
            config_vector: NO_VECTOR,
            queue_vectors: [NO_VECTOR; QUEUES],
        }
    }

    /// The same function with MSI-X: a capability after the others, and its table in BAR1. One
    /// vector for each queue and one for configuration changes.
    pub(super) fn with_msix(mut self) -> Self {
        let msix = Msix::new(QUEUES + 1);
        let mut caps = [0; CAPS_LEN + MSIX_CAP_LEN];
        caps[..CAPS_LEN].copy_from_slice(&Self::build_capability_chain());
        let last = (CAP_DEVICE_OFFSET - CAP_COMMON_OFFSET) as usize;
        caps[last + virtio_cap::F_CAP_NEXT] = CAP_MSIX_OFFSET as u8;
        caps[CAPS_LEN..].copy_from_slice(&msix.capability(MSIX_BAR as u8));
        self.config.install_capabilities(CAP_COMMON_OFFSET, &caps);
        self.config.bar_kinds[MSIX_BAR] = BarKind::Mem32 { size: 4096 };
        self.msix = Some(msix);
        self
    }

    /// `vector` as the driver reads it back.
    fn effective_vector(&self, vector: u16) -> u16 {
        if self.msix.is_some() && (vector as usize) <= QUEUES {
            vector
        } else {
            NO_VECTOR
        }
    }

    /// Hand-encode the four `virtio_pci_cap` structures at `0x40..0x84`
    /// (module docs, `virtio_cap`): little-endian throughout, `cap_next`
    /// chaining `COMMON_CFG -> NOTIFY_CFG -> ISR_CFG -> DEVICE_CFG -> 0`.
    fn build_capability_chain() -> [u8; CAPS_LEN] {
        let mut buf = [0u8; CAPS_LEN];
        Self::write_cap(
            &mut buf,
            CAP_COMMON_OFFSET,
            CAP_NOTIFY_OFFSET,
            virtio_cap::BASIC_LEN,
            virtio_cap::CFG_TYPE_COMMON,
            COMMON_CFG_BAR_OFFSET,
            COMMON_CFG_BAR_LEN,
            None,
        );
        Self::write_cap(
            &mut buf,
            CAP_NOTIFY_OFFSET,
            CAP_ISR_OFFSET,
            virtio_cap::NOTIFY_LEN,
            virtio_cap::CFG_TYPE_NOTIFY,
            NOTIFY_CFG_BAR_OFFSET,
            NOTIFY_CFG_BAR_LEN,
            Some(NOTIFY_OFF_MULTIPLIER),
        );
        Self::write_cap(
            &mut buf,
            CAP_ISR_OFFSET,
            CAP_DEVICE_OFFSET,
            virtio_cap::BASIC_LEN,
            virtio_cap::CFG_TYPE_ISR,
            ISR_CFG_BAR_OFFSET,
            ISR_CFG_BAR_LEN,
            None,
        );
        Self::write_cap(
            &mut buf,
            CAP_DEVICE_OFFSET,
            0, // last capability: cap_next = 0
            virtio_cap::BASIC_LEN,
            virtio_cap::CFG_TYPE_DEVICE,
            DEVICE_CFG_BAR_OFFSET,
            DEVICE_CFG_BAR_LEN,
            None,
        );
        buf
    }

    /// Encode one `virtio_pci_cap` (module docs, `virtio_cap`) into `buf`
    /// at `at` (an absolute config-space offset; `buf` itself starts at
    /// [`CAP_COMMON_OFFSET`]), with `cap_next` as an absolute offset
    /// too (`0` terminates the chain, matching real PCI capability lists).
    #[allow(clippy::too_many_arguments)]
    fn write_cap(
        buf: &mut [u8],
        at: u16,
        cap_next: u16,
        cap_len: u8,
        cfg_type: u8,
        bar_offset: u32,
        bar_len: u32,
        notify_off_multiplier: Option<u32>,
    ) {
        let base = (at - CAP_COMMON_OFFSET) as usize;
        buf[base + virtio_cap::F_CAP_VNDR] = virtio_cap::CAP_VNDR;
        buf[base + virtio_cap::F_CAP_NEXT] = cap_next as u8;
        buf[base + virtio_cap::F_CAP_LEN] = cap_len;
        buf[base + virtio_cap::F_CFG_TYPE] = cfg_type;
        buf[base + virtio_cap::F_BAR] = 0; // every capability window lives in BAR0
        buf[base + virtio_cap::F_ID] = 0;
        // Two padding bytes at F_ID+1..F_OFFSET are left zeroed.
        buf[base + virtio_cap::F_OFFSET..base + virtio_cap::F_OFFSET + 4]
            .copy_from_slice(&bar_offset.to_le_bytes());
        buf[base + virtio_cap::F_LENGTH..base + virtio_cap::F_LENGTH + 4]
            .copy_from_slice(&bar_len.to_le_bytes());
        if let Some(mult) = notify_off_multiplier {
            buf[base + virtio_cap::F_NOTIFY_OFF_MULTIPLIER
                ..base + virtio_cap::F_NOTIFY_OFF_MULTIPLIER + 4]
                .copy_from_slice(&mult.to_le_bytes());
        }
    }

    /// Whether this device is currently in a state where a driver's next
    /// action must be a `device_status` reset -- [`Self::next_available`] refuses
    /// to touch the rings while this is true, the same "stop, don't
    /// pretend" posture the register write path already takes.
    pub(super) fn needs_reset(&self) -> bool {
        self.device_status & status_bits::DEVICE_NEEDS_RESET != 0
    }

    /// Fail this poll closed: the narratable posture this file's brief
    /// asks for, in place of this platform's usual silent-failure norm
    /// (module docs on [`Self`]). A running driver is told, once, with a
    /// configuration change interrupt (section 2.1.2): it may be asleep until
    /// a request ends that never will.
    pub(super) fn fail_closed(&mut self) {
        if self.running() {
            match &mut self.msix {
                Some(msix) if msix.enabled => msix.raise(self.config_vector),
                _ => self.isr_status |= 0x2,
            }
        }
        self.device_status |= status_bits::DEVICE_NEEDS_RESET;
    }

    /// Return every piece of negotiable state to its power-on default --
    /// `device_status` write of `0` (virtio 1.x §2.1: "the driver...
    /// should re-initialize the device") and this struct's own
    /// construction-time state alike.
    fn reset(&mut self) {
        self.device_feature_select = 0;
        self.driver_feature_select = 0;
        self.acked_features = 0;
        self.device_status = 0;
        self.queue_select = 0;
        self.queues = [VirtQueueState::reset(QUEUE_SIZE_MAX); QUEUES];
        self.notified = 0;
        self.isr_status = 0;
        self.config_vector = NO_VECTOR;
        self.queue_vectors = [NO_VECTOR; QUEUES];
    }

    /// Queue `idx`'s size, clamped to `1..=QUEUE_SIZE_MAX` -- the value
    /// every ring-math use site sees, and what a `queue_size` register
    /// read reports, even if the raw stored value is momentarily `0` or
    /// out of range mid-write (module docs on [`Self::common_write_byte`]'s
    /// `QUEUE_SIZE` arm). Never `0`, so every modulo against it
    /// elsewhere in this file is safe.
    pub(super) fn effective_queue_size(&self, idx: usize) -> u16 {
        self.queues[idx].size.clamp(1, QUEUE_SIZE_MAX)
    }

    /// The currently `queue_select`-ed queue's index, or `None` if the
    /// driver has selected past `QUEUES` -- every
    /// queue-specific register read/write goes through this and treats
    /// `None` as "reads 0, discards writes", the same fail-closed
    /// posture an out-of-range `Bdf` gets elsewhere in this file.
    fn selected_queue(&self) -> Option<usize> {
        let idx = self.queue_select as usize;
        (idx < QUEUES).then_some(idx)
    }

    /// The 32-bit window of [`Self::offered`] named by
    /// `device_feature_select`, or `0` for any select value beyond `0`/`1`
    /// -- there are no more feature bits to report past bit 63, and this
    /// device only ever offers bits within the first two 32-bit windows
    /// anyway.
    fn device_feature_window(&self) -> u32 {
        match self.device_feature_select {
            0 => self.offered as u32,
            1 => (self.offered >> 32) as u32,
            _ => 0,
        }
    }

    /// The 32-bit window of [`Self::acked_features`] named by
    /// `driver_feature_select`, the read-back half of feature negotiation.
    fn driver_feature_window(&self) -> u32 {
        match self.driver_feature_select {
            0 => self.acked_features as u32,
            1 => (self.acked_features >> 32) as u32,
            _ => 0,
        }
    }

    /// Merge one byte into `driver_feature`'s currently-selected 32-bit
    /// window of [`Self::acked_features`], masking the result against
    /// [`Self::offered`] so a driver acking a bit this device
    /// never offered simply never sticks (module docs on
    /// [`Self::acked_features`]). A no-op once `FEATURES_OK` is set
    /// (virtio 1.x: feature negotiation is over at that point) or while
    /// `driver_feature_select` names a window past bit 63.
    fn merge_driver_feature_byte(&mut self, lane: u32, byte: u8) {
        if self.device_status & status_bits::FEATURES_OK != 0 {
            return;
        }
        let sel = self.driver_feature_select;
        if sel > 1 {
            return;
        }
        let shift = 32 * sel as u64;
        let window = (self.acked_features >> shift) as u32;
        let merged = merge_u32_of(window, lane, byte);
        let mask = 0xFFFF_FFFFu64 << shift;
        self.acked_features =
            (self.acked_features & !mask) | (((merged as u64) << shift) & self.offered & mask);
    }

    /// Apply a `device_status` write: reset-to-zero (module docs,
    /// [`Self::reset`]), or the negotiation guard described in [`Self`]'s
    /// own doc comment ("Feature negotiation and the reset dance").
    fn write_device_status(&mut self, value: u8) {
        if value == 0 {
            self.reset();
            return;
        }
        let mut new_status = value;

        let requesting_features_ok = new_status & status_bits::FEATURES_OK != 0;
        let already_features_ok = self.device_status & status_bits::FEATURES_OK != 0;
        if requesting_features_ok && !already_features_ok && self.acked_features & F_VERSION_1 == 0
        {
            // Refuse: strip FEATURES_OK back out. The driver discovers
            // this by reading device_status back, exactly as spec 3.1.1
            // describes -- no separate error channel invented here.
            new_status &= !status_bits::FEATURES_OK;
        }

        if new_status & status_bits::DRIVER_OK != 0 && new_status & status_bits::FEATURES_OK == 0 {
            // Refuse DRIVER_OK without FEATURES_OK: fail closed with a
            // narratable, stuck status register rather than silently
            // pretending to run (module docs, [`Self`]).
            new_status = (new_status & !status_bits::DRIVER_OK) | status_bits::DEVICE_NEEDS_RESET;
        }

        self.device_status = new_status;
    }

    /// Read one byte of the `COMMON_CFG` window at `rel` (module docs,
    /// [`common_off`]). Reserved/out-of-range bytes read `0`.
    fn common_read_byte(&self, rel: u32) -> u8 {
        match rel {
            common_off::DEVICE_FEATURE_SELECT..=3 => lane_u32_of(
                self.device_feature_select,
                rel - common_off::DEVICE_FEATURE_SELECT,
            ),
            common_off::DEVICE_FEATURE..=7 => lane_u32_of(
                self.device_feature_window(),
                rel - common_off::DEVICE_FEATURE,
            ),
            common_off::DRIVER_FEATURE_SELECT..=11 => lane_u32_of(
                self.driver_feature_select,
                rel - common_off::DRIVER_FEATURE_SELECT,
            ),
            common_off::DRIVER_FEATURE..=15 => lane_u32_of(
                self.driver_feature_window(),
                rel - common_off::DRIVER_FEATURE,
            ),
            common_off::MSIX_CONFIG..=17 => {
                let vector = self.effective_vector(self.config_vector);
                lane_u16(vector, rel - common_off::MSIX_CONFIG)
            }
            common_off::NUM_QUEUES..=19 => lane_u16(QUEUES as u16, rel - common_off::NUM_QUEUES),
            common_off::DEVICE_STATUS => self.device_status,
            common_off::CONFIG_GENERATION => 0, // device config never changes post-construction
            common_off::QUEUE_SELECT..=23 => {
                lane_u16(self.queue_select, rel - common_off::QUEUE_SELECT)
            }
            common_off::QUEUE_SIZE..=25 => {
                let size = self
                    .selected_queue()
                    .map_or(0, |i| self.effective_queue_size(i));
                lane_u16(size, rel - common_off::QUEUE_SIZE)
            }
            common_off::QUEUE_MSIX_VECTOR..=27 => {
                let vector = self
                    .selected_queue()
                    .map_or(NO_VECTOR, |i| self.effective_vector(self.queue_vectors[i]));
                lane_u16(vector, rel - common_off::QUEUE_MSIX_VECTOR)
            }
            common_off::QUEUE_ENABLE..=29 => {
                let enable = self
                    .selected_queue()
                    .is_some_and(|i| self.queues[i].enabled);
                lane_u16(enable as u16, rel - common_off::QUEUE_ENABLE)
            }
            common_off::QUEUE_NOTIFY_OFF..=31 => {
                // One `notify_off_multiplier`-sized slot per queue index
                // -- see this device's report on notify semantics.
                let off = self.selected_queue().map_or(0, |i| i as u16);
                lane_u16(off, rel - common_off::QUEUE_NOTIFY_OFF)
            }
            common_off::QUEUE_DESC..=39 => {
                let addr = self
                    .selected_queue()
                    .map_or(0, |i| self.queues[i].desc_addr);
                lane_u64(addr, rel - common_off::QUEUE_DESC)
            }
            common_off::QUEUE_DRIVER..=47 => {
                let addr = self
                    .selected_queue()
                    .map_or(0, |i| self.queues[i].driver_addr);
                lane_u64(addr, rel - common_off::QUEUE_DRIVER)
            }
            common_off::QUEUE_DEVICE..=55 => {
                let addr = self
                    .selected_queue()
                    .map_or(0, |i| self.queues[i].device_addr);
                lane_u64(addr, rel - common_off::QUEUE_DEVICE)
            }
            _ => 0,
        }
    }

    /// Write one byte of the `COMMON_CFG` window at `rel`, same contract
    /// as [`Self::common_read_byte`]. Read-only fields
    /// (`device_feature`, `num_queues`, `config_generation`,
    /// `queue_notify_off`) and out-of-range bytes discard the write.
    fn common_write_byte(&mut self, rel: u32, byte: u8) {
        match rel {
            common_off::DEVICE_FEATURE_SELECT..=3 => {
                self.device_feature_select = merge_u32_of(
                    self.device_feature_select,
                    rel - common_off::DEVICE_FEATURE_SELECT,
                    byte,
                );
            }
            common_off::DRIVER_FEATURE_SELECT..=11 => {
                self.driver_feature_select = merge_u32_of(
                    self.driver_feature_select,
                    rel - common_off::DRIVER_FEATURE_SELECT,
                    byte,
                );
            }
            common_off::DRIVER_FEATURE..=15 => {
                self.merge_driver_feature_byte(rel - common_off::DRIVER_FEATURE, byte);
            }
            common_off::MSIX_CONFIG..=17 => {
                self.config_vector =
                    merge_u16(self.config_vector, rel - common_off::MSIX_CONFIG, byte);
            }
            common_off::DEVICE_STATUS => self.write_device_status(byte),
            common_off::QUEUE_SELECT..=23 => {
                self.queue_select =
                    merge_u16(self.queue_select, rel - common_off::QUEUE_SELECT, byte);
            }
            common_off::QUEUE_SIZE..=25 => {
                if let Some(i) = self.selected_queue() {
                    if !self.queues[i].enabled {
                        // Not clamped here: a 2-byte write merges one
                        // byte at a time (this function's own contract),
                        // and clamping mid-merge would corrupt the
                        // still-incomplete value the *other* lane is
                        // about to land on top of. Clamped instead at
                        // every point this value is actually used --
                        // [`Self::effective_queue_size`] -- so an
                        // in-flight two-byte write is never observed
                        // half-clamped.
                        self.queues[i].size =
                            merge_u16(self.queues[i].size, rel - common_off::QUEUE_SIZE, byte);
                    }
                }
            }
            common_off::QUEUE_MSIX_VECTOR..=27 => {
                if let Some(i) = self.selected_queue() {
                    let lane = rel - common_off::QUEUE_MSIX_VECTOR;
                    self.queue_vectors[i] = merge_u16(self.queue_vectors[i], lane, byte);
                }
            }
            common_off::QUEUE_ENABLE..=29 => {
                // Only the low byte (bit 0) is defined; only 0 -> 1 is a
                // legal transition (virtio 1.x §4.1.4.3.2: a driver must
                // not clear queue_enable except via a full device reset).
                if rel == common_off::QUEUE_ENABLE {
                    if let Some(i) = self.selected_queue() {
                        if byte & 1 != 0 && !self.queues[i].enabled {
                            self.queues[i].enabled = true;
                            self.queues[i].last_avail_idx = 0;
                            self.queues[i].used_idx = 0;
                        }
                    }
                }
            }
            common_off::QUEUE_DESC..=39 => {
                if let Some(i) = self.selected_queue() {
                    if !self.queues[i].enabled {
                        self.queues[i].desc_addr =
                            merge_u64(self.queues[i].desc_addr, rel - common_off::QUEUE_DESC, byte);
                    }
                }
            }
            common_off::QUEUE_DRIVER..=47 => {
                if let Some(i) = self.selected_queue() {
                    if !self.queues[i].enabled {
                        self.queues[i].driver_addr = merge_u64(
                            self.queues[i].driver_addr,
                            rel - common_off::QUEUE_DRIVER,
                            byte,
                        );
                    }
                }
            }
            common_off::QUEUE_DEVICE..=55 => {
                if let Some(i) = self.selected_queue() {
                    if !self.queues[i].enabled {
                        self.queues[i].device_addr = merge_u64(
                            self.queues[i].device_addr,
                            rel - common_off::QUEUE_DEVICE,
                            byte,
                        );
                    }
                }
            }
            _ => {} // includes every read-only field: DEVICE_FEATURE,
                    // NUM_QUEUES, CONFIG_GENERATION, QUEUE_NOTIFY_OFF
        }
    }

    /// Compose a `width`-byte read of the `COMMON_CFG` window at `rel`,
    /// the same byte-lane composition [`ConfigSpace::read`] uses.
    fn common_cfg_read(&self, rel: u32, width: AccessWidth) -> u32 {
        let mut value = 0u32;
        for lane in 0..width.bytes() {
            value |= (self.common_read_byte(rel + lane) as u32) << (8 * lane);
        }
        value
    }

    /// The `COMMON_CFG` write equivalent of [`Self::common_cfg_read`].
    fn common_cfg_write(&mut self, rel: u32, width: AccessWidth, value: u32) {
        for lane in 0..width.bytes() {
            let byte = (value >> (8 * lane)) as u8;
            self.common_write_byte(rel + lane, byte);
        }
    }

    /// Mark a used buffer added to queue `qidx`: the message the driver chose
    /// for it with MSI-X on, else ISR bit 0, which holds INTx
    /// until the driver reads the ISR status.
    pub(super) fn raise_used_irq(&mut self, qidx: usize) {
        match &mut self.msix {
            Some(msix) if msix.enabled => msix.raise(self.queue_vectors[qidx]),
            _ => self.isr_status |= 0x1,
        }
    }

    /// Read one descriptor-table entry (virtio 1.x §2.7.5, 16 bytes:
    /// `addr:u64, len:u32, flags:u16, next:u16`) at table `desc_addr`,
    /// index `idx`. `None` on anything hostile: `idx >= size` (never
    /// masked/modulo'd -- a descriptor *index* is not a ring position),
    /// the entry's own address arithmetic overflowing, or the entry's
    /// 16 bytes not lying entirely within mapped guest RAM.
    pub(super) fn read_desc(
        mem: &dyn crate::GuestMemory,
        desc_addr: u64,
        size: u16,
        idx: u16,
    ) -> Option<(u64, u32, u16, u16)> {
        if idx >= size {
            return None;
        }
        let entry_addr = desc_addr.checked_add(16u64.checked_mul(idx as u64)?)?;
        let a = u32::try_from(entry_addr).ok()?;
        let s = mem.ram_slice(a, 16)?;
        let addr = u64::from_le_bytes(s[0..8].try_into().ok()?);
        let len = u32::from_le_bytes(s[8..12].try_into().ok()?);
        let flags = u16::from_le_bytes(s[12..14].try_into().ok()?);
        let next = u16::from_le_bytes(s[14..16].try_into().ok()?);
        Some((addr, len, flags, next))
    }

    /// The guest address of avail ring position `pos` (module docs on
    /// [`VirtQueueState::last_avail_idx`]) -- `driver_addr + 4 + 2*pos`,
    /// checked throughout since `driver_addr` is guest-controlled.
    fn avail_ring_slot_addr(driver_addr: u64, pos: u16) -> Option<u64> {
        driver_addr
            .checked_add(4)?
            .checked_add(2u64.checked_mul(pos as u64)?)
    }

    /// The guest address of used ring element `pos` -- `device_addr + 4 +
    /// 8*pos`, same checked-arithmetic posture as
    /// [`Self::avail_ring_slot_addr`].
    fn used_ring_elem_addr(device_addr: u64, pos: u16) -> Option<u64> {
        device_addr
            .checked_add(4)?
            .checked_add(8u64.checked_mul(pos as u64)?)
    }

    /// Publish one used-buffer completion for queue `qidx`: the used
    /// element (`id`, `len`) at this device's own shadow `used_idx`, then
    /// bump `used.idx` in guest memory and raise the ISR/`INTx`. `false`
    /// (never a panic) on any hostile `device_addr`/arithmetic failure --
    /// the caller treats that exactly like every other ring failure
    /// (module docs, [`Self::fail_closed`]).
    pub(super) fn complete_used(
        &mut self,
        mem: &mut dyn crate::GuestMemory,
        qidx: usize,
        desc_id: u16,
        len: u32,
    ) -> bool {
        let (device_addr, used_idx) = {
            let q = &self.queues[qidx];
            (q.device_addr, q.used_idx)
        };
        let size = self.effective_queue_size(qidx);
        let slot = used_idx % size;
        let Some(elem_addr) = Self::used_ring_elem_addr(device_addr, slot) else {
            return false;
        };
        if gm_write_u32(mem, elem_addr, desc_id as u32).is_none() {
            return false;
        }
        if gm_write_u32(mem, elem_addr.wrapping_add(4), len).is_none() {
            return false;
        }
        let new_used_idx = used_idx.wrapping_add(1);
        if gm_write_u16(mem, device_addr.wrapping_add(2), new_used_idx).is_none() {
            return false;
        }
        self.queues[qidx].used_idx = new_used_idx;
        self.raise_used_irq(qidx);
        true
    }

    /// Whether the driver has set the device going and nothing has gone wrong since.
    pub(super) fn running(&self) -> bool {
        self.device_status & status_bits::DRIVER_OK != 0 && !self.needs_reset()
    }

    /// Whether the function may read and write memory by itself: `COMMAND`'s bus master bit.
    pub(super) fn bus_master(&self) -> bool {
        self.config.command & command_bits::BUS_MASTER != 0
    }

    /// Whether queue `qidx`'s doorbell rang since the last call.
    pub(super) fn take_notified(&mut self, qidx: usize) -> bool {
        let bit = 1 << qidx;
        let rang = self.notified & bit != 0;
        self.notified &= !bit;
        rang
    }

    /// The first descriptor of the next buffer the driver made available in queue `qidx`, or
    /// `None` if there is none. Hostile ring content is none too, and fails the device closed.
    /// The buffer stays the next one until [`Self::consume`].
    pub(super) fn next_available(
        &mut self,
        mem: &dyn crate::GuestMemory,
        qidx: usize,
    ) -> Option<u16> {
        if self.needs_reset() || !self.queues[qidx].enabled {
            return None;
        }
        let q = self.queues[qidx];
        let size = self.effective_queue_size(qidx);
        let Some(avail_idx) = gm_read_u16(mem, q.driver_addr.wrapping_add(2)) else {
            self.fail_closed();
            return None;
        };
        let waiting = avail_idx.wrapping_sub(q.last_avail_idx);
        if waiting == 0 {
            return None;
        }
        if waiting > size {
            self.fail_closed(); // more buffers than the queue has room for
            return None;
        }
        let head = Self::avail_ring_slot_addr(q.driver_addr, q.last_avail_idx % size)
            .and_then(|slot| gm_read_u16(mem, slot));
        if head.is_none() {
            self.fail_closed();
        }
        head
    }

    /// Go on to the buffer after the one [`Self::next_available`] gave.
    pub(super) fn consume(&mut self, qidx: usize) {
        let q = &mut self.queues[qidx];
        q.last_avail_idx = q.last_avail_idx.wrapping_add(1);
    }

    /// Entry `idx` of queue `qidx`'s descriptor table.
    pub(super) fn descriptor(
        &self,
        mem: &dyn crate::GuestMemory,
        qidx: usize,
        idx: u16,
    ) -> Option<(u64, u32, u16, u16)> {
        let size = self.effective_queue_size(qidx);
        Self::read_desc(mem, self.queues[qidx].desc_addr, size, idx)
    }

    /// The reset of the PCI function, which takes its configuration space and MSI-X along.
    pub(super) fn reset_function(&mut self) {
        self.reset();
        self.config.reset();
        self.msix = self.msix.as_ref().map(|_| Msix::new(QUEUES + 1));
    }

    pub(super) fn config_write(&mut self, offset: u16, width: AccessWidth, value: u32) {
        self.config.write(offset, width, value);
        // The one writable byte of the MSI-X capability.
        let at = CAP_MSIX_OFFSET + 3;
        if let (Some(msix), Some(lane)) = (&mut self.msix, at.checked_sub(offset)) {
            if (lane as u32) < width.bytes() {
                msix.set_control((value >> (8 * lane)) as u8);
                self.config.image[at as usize] = msix.control();
            }
        }
    }

    /// Read a BAR; `device_cfg` is the content of the `DEVICE_CFG` window.
    pub(super) fn bar_read(
        &mut self,
        bar: usize,
        offset: u64,
        width: AccessWidth,
        device_cfg: &[u8],
    ) -> u32 {
        match (bar, &self.msix) {
            (0, _) => self.bar0_read(offset, width, device_cfg),
            (MSIX_BAR, Some(msix)) if width == AccessWidth::W32 => msix.read(offset),
            _ => all_ones(width),
        }
    }

    pub(super) fn bar_write(&mut self, bar: usize, offset: u64, width: AccessWidth, value: u32) {
        match (bar, &mut self.msix) {
            (0, _) => self.bar0_write(offset, width, value),
            (MSIX_BAR, Some(msix)) if width == AccessWidth::W32 => msix.write(offset, value),
            _ => {}
        }
    }

    fn bar0_read(&mut self, offset: u64, width: AccessWidth, device_cfg: &[u8]) -> u32 {
        let rel = offset as u32; // BAR containment already guarantees offset < BAR0_SIZE
        if rel < NOTIFY_CFG_BAR_OFFSET {
            self.common_cfg_read(rel, width)
        } else if rel < ISR_CFG_BAR_OFFSET {
            0 // write-only
        } else if rel < DEVICE_CFG_BAR_OFFSET {
            if rel == ISR_CFG_BAR_OFFSET {
                core::mem::take(&mut self.isr_status) as u32 // read-to-clear
            } else {
                0
            }
        } else {
            // A driver may read a field at any width, so compose it of bytes.
            let at = (rel - DEVICE_CFG_BAR_OFFSET) as usize;
            let mut value = 0u32;
            for lane in 0..width.bytes() {
                let byte = device_cfg.get(at + lane as usize).copied().unwrap_or(0);
                value |= (byte as u32) << (8 * lane);
            }
            value
        }
    }

    fn bar0_write(&mut self, offset: u64, width: AccessWidth, value: u32) {
        let rel = offset as u32;
        if rel < NOTIFY_CFG_BAR_OFFSET {
            self.common_cfg_write(rel, width, value);
        } else if rel < ISR_CFG_BAR_OFFSET {
            // Section 4.1.5.2: the queue's number, at the queue's own place.
            let queue = value as u16 as usize;
            let place = (rel - NOTIFY_CFG_BAR_OFFSET) / NOTIFY_OFF_MULTIPLIER;
            if queue < QUEUES && place as usize == queue && width != AccessWidth::W8 {
                self.notified |= 1 << queue;
            }
        }
        // ISR and DEVICE_CFG are read-only.
    }

    pub(super) fn intx_level(&self) -> bool {
        self.isr_status != 0 && !self.msix.as_ref().is_some_and(|m| m.enabled)
    }

    pub(super) fn take_message(&mut self) -> Option<(u64, u32)> {
        self.msix.as_mut()?.take()
    }
}
