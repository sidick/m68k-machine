//! A minimal virtio-input driver (virtio 1.x, PCI transport) for the
//! interactive mode's keyboard and pointer: QEMU's `virtio-tablet-pci` and
//! `virtio-keyboard-pci`, on x86 and ARM alike.
//!
//! Why not UEFI's own protocols: the EDK2 builds QEMU ships (OVMF,
//! ArmVirtQemu) carry a USB keyboard driver but no USB mouse or tablet
//! driver, so the only pointer UEFI publishes is the console splitter's
//! empty aggregate (verified on both: it never reports a state, even after
//! connecting every controller). And UEFI keys are press-only. virtio-input
//! gives absolute pointer positions and real key releases, with nothing
//! but config space, one BAR and one virtqueue.
//!
//! Found through ECAM (ACPI MCFG, the same window `pci.rs` uses), bus 0
//! only -- where QEMU's `-device` puts them on both `q35` and `virt`. BARs
//! are the firmware's assignments. Physical memory is identity-mapped under
//! UEFI, so the queue's addresses are its pointers, and QEMU's PCI is
//! cache-coherent (`docs/pcie-library.md` §14.2 on what real hardware would
//! add). The queue is polled, never interrupt-driven.
//!
//! Events are the Linux evdev ones (virtio 1.2 §5.8): `EV_KEY` with Linux
//! key codes, translated here to Amiga raw key codes; `EV_ABS` X/Y, scaled
//! by the axis ranges the device reports in its config space.

use alloc::alloc::{alloc_zeroed, Layout};
use alloc::vec::Vec;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use super::print_line;

const VENDOR_VIRTIO: u16 = 0x1AF4;
/// Modern (virtio 1.x) device id: 0x1040 + 18 (input).
const DEVICE_INPUT: u16 = 0x1052;

const CAP_COMMON: u8 = 1;
const CAP_NOTIFY: u8 = 2;
const CAP_DEVICE: u8 = 4;

const STATUS_ACK: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FEATURES_OK: u8 = 8;

/// Buffers kept posted on the event queue.
const QUEUE_LEN: u16 = 64;

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;

/// What one virtio-input device turned into, for `interactive.rs`.
pub enum Event {
    /// Amiga raw key code, down?
    Key(u8, bool),
    /// `machine_core::input::button` id, down?
    Button(u8, bool),
    /// A pointer position as a fraction of the axis range: (x, y) in
    /// 0..=65535 each.
    Position(u32, u32),
}

fn rd8(a: u64) -> u8 {
    // SAFETY (all accessors): addresses are inside ECAM or a BAR the
    // firmware assigned, identity-mapped under UEFI, naturally aligned.
    unsafe { read_volatile(a as *const u8) }
}
fn rd16(a: u64) -> u16 {
    unsafe { read_volatile(a as *const u16) }
}
fn rd32(a: u64) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}
fn wr8(a: u64, v: u8) {
    unsafe { write_volatile(a as *mut u8, v) }
}
fn wr16(a: u64, v: u16) {
    unsafe { write_volatile(a as *mut u16, v) }
}
fn wr32(a: u64, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}
fn wr64(a: u64, v: u64) {
    wr32(a, v as u32);
    wr32(a + 4, (v >> 32) as u32);
}

pub struct VirtioInput {
    /// Ring length actually negotiated (`QUEUE_LEN` or the device's
    /// smaller maximum): every ring index is modulo this.
    len: u16,
    notify: u64,
    avail: u64,
    used: u64,
    events: u64,
    avail_idx: u16,
    last_used: u16,
    /// Axis ranges (min, max) for X and Y, from config space.
    abs_range: [(u32, u32); 2],
    abs: [Option<u32>; 2],
    name: [u8; 32],
}

/// Every virtio-input device on the first ECAM bus, initialised.
pub fn find_all() -> Vec<VirtioInput> {
    let mut out = Vec::new();
    let Some(region) = super::pci::ecam_region() else {
        print_line("virtio-input: no ECAM window (ACPI MCFG) -- none searched for");
        return out;
    };
    for dev in 0u64..32 {
        let cfg = region.base + (dev << 15);
        if rd16(cfg) != VENDOR_VIRTIO || rd16(cfg + 2) != DEVICE_INPUT {
            continue;
        }
        match VirtioInput::init(cfg) {
            Some(d) => {
                let n = d.name.iter().position(|&b| b == 0).unwrap_or(d.name.len());
                print_line(&alloc::format!(
                    "virtio-input: 00:{dev:02x}.0 '{}' ready (abs X {:?}, Y {:?})",
                    core::str::from_utf8(&d.name[..n]).unwrap_or("?"),
                    d.abs_range[0],
                    d.abs_range[1]
                ));
                out.push(d);
            }
            None => print_line(&alloc::format!(
                "virtio-input: 00:{dev:02x}.0 failed to initialise -- ignored"
            )),
        }
    }
    out
}

/// A BAR's base address (memory BARs only; 64-bit aware).
fn bar_base(cfg: u64, bar: u8) -> Option<u64> {
    if bar > 5 {
        return None;
    }
    let off = cfg + 0x10 + 4 * bar as u64;
    let lo = rd32(off);
    if lo & 1 != 0 {
        return None; // I/O BAR
    }
    let hi = if lo & 0x6 == 0x4 && bar < 5 {
        rd32(off + 4) as u64
    } else {
        0
    };
    let base = (hi << 32) | (lo & !0xF) as u64;
    (base != 0).then_some(base)
}

/// Where a function's virtio registers are: common, notify and device, 0 for one that is not
/// there, and the notify multiplier.
fn registers(cfg: u64) -> Option<(u64, u64, u64, u32)> {
    let (mut common, mut notify, mut device, mut mult) = (0u64, 0u64, 0u64, 0u32);
    if rd16(cfg + 6) & 0x10 == 0 {
        return None; // no capability list
    }
    let mut ptr = rd8(cfg + 0x34) & 0xFC;
    let mut guard = 0;
    while ptr != 0 && guard < 48 {
        guard += 1;
        let c = cfg + ptr as u64;
        if rd8(c) == 0x09 {
            let ty = rd8(c + 3);
            let base = bar_base(cfg, rd8(c + 4));
            let off = rd32(c + 8) as u64;
            if let Some(b) = base {
                match ty {
                    CAP_COMMON => common = b + off,
                    CAP_NOTIFY => {
                        notify = b + off;
                        mult = rd32(c + 16);
                    }
                    CAP_DEVICE => device = b + off,
                    _ => {}
                }
            }
        }
        ptr = rd8(c + 1) & 0xFC;
    }
    Some((common, notify, device, mult))
}

/// Whether the device has gone back to its state after power-on.
fn reset(common: u64) -> bool {
    wr8(common + 20, 0);
    // Bounded: a device (or an unmapped BAR reading all-ones) that never
    // shows the reset is refused, not waited on forever.
    (0..1_000_000).any(|_| rd8(common + 20) == 0)
}

/// Reset the virtio device of the function whose config space is at `cfg`, whoever drove it.
/// `false` if it does not answer.
pub fn reset_function(cfg: u64) -> bool {
    wr16(cfg + 4, rd16(cfg + 4) | 0x2);
    registers(cfg).is_some_and(|(common, ..)| common != 0 && reset(common))
}

impl VirtioInput {
    fn init(cfg: u64) -> Option<VirtioInput> {
        // Memory decode + bus master on.
        wr16(cfg + 4, rd16(cfg + 4) | 0x6);

        let (common, notify, device, mult) = registers(cfg)?;
        if common == 0 || notify == 0 || device == 0 {
            return None;
        }

        // Reset, then ACK + DRIVER, accept VERSION_1 (feature bit 32) only.
        if !reset(common) {
            return None;
        }
        wr8(common + 20, STATUS_ACK | STATUS_DRIVER);
        wr32(common, 1); // device_feature_select = 1 (bits 32..63)
        if rd32(common + 4) & 1 == 0 {
            return None; // not a modern device
        }
        wr32(common + 8, 0);
        wr32(common + 12, 0);
        wr32(common + 8, 1);
        wr32(common + 12, 1);
        wr8(common + 20, STATUS_ACK | STATUS_DRIVER | STATUS_FEATURES_OK);
        if rd8(common + 20) & STATUS_FEATURES_OK == 0 {
            return None;
        }

        // Queue 0: the event queue.
        wr16(common + 22, 0);
        let max = rd16(common + 24);
        if max == 0 {
            return None;
        }
        let n = QUEUE_LEN.min(max);
        wr16(common + 24, n);
        let nn = n as u64;
        // desc 16n | avail 6+2n | used 6+8n, each 4 KiB aligned; events 8n.
        let layout = Layout::from_size_align(4 * 4096, 4096).ok()?;
        // SAFETY: non-zero size; leaked deliberately -- the device owns it
        // for the rest of the boot.
        let mem = unsafe { alloc_zeroed(layout) } as u64;
        if mem == 0 {
            return None;
        }
        let (desc, avail, used, events) = (mem, mem + 4096, mem + 8192, mem + 12288);
        for i in 0..nn {
            let d = desc + 16 * i;
            wr64(d, events + 8 * i);
            wr32(d + 8, 8);
            wr16(d + 12, 2); // VIRTQ_DESC_F_WRITE
            wr16(avail + 4 + 2 * i, i as u16);
        }
        wr64(common + 32, desc);
        wr64(common + 40, avail);
        wr64(common + 48, used);
        let notify_off = rd16(common + 30) as u64;
        wr16(common + 28, 1); // queue_enable

        let mut me = VirtioInput {
            len: n,
            notify: notify + notify_off * mult as u64,
            avail,
            used,
            events,
            avail_idx: n,
            last_used: 0,
            abs_range: [(0, 0x7FFF); 2],
            abs: [None; 2],
            name: [0; 32],
        };
        // Config space: the device's name (select 1), axis ranges
        // (select 0x12 ABS_INFO, subsel = axis).
        let read_cfg = |select: u8, subsel: u8, buf: &mut [u8]| -> u8 {
            wr8(device, select);
            wr8(device + 1, subsel);
            let size = rd8(device + 2);
            for (i, b) in buf.iter_mut().enumerate().take(size as usize) {
                *b = rd8(device + 8 + i as u64);
            }
            size
        };
        let mut name = [0u8; 32];
        read_cfg(1, 0, &mut name[..31]);
        me.name = name;
        for axis in 0..2u8 {
            let mut info = [0u8; 20];
            if read_cfg(0x12, axis, &mut info) >= 8 {
                let min = u32::from_le_bytes([info[0], info[1], info[2], info[3]]);
                let max = u32::from_le_bytes([info[4], info[5], info[6], info[7]]);
                if max > min {
                    me.abs_range[axis as usize] = (min, max);
                }
            }
        }

        fence(Ordering::SeqCst);
        wr16(avail + 2, n); // avail.idx: all n buffers posted
        wr8(
            common + 20,
            STATUS_ACK | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK,
        );
        fence(Ordering::SeqCst);
        wr16(me.notify, 0);
        Some(me)
    }

    /// Drain completed events into `out`, re-posting each buffer.
    pub fn poll(&mut self, out: &mut Vec<Event>) {
        let n = self.len as u64;
        fence(Ordering::SeqCst);
        let used_idx = rd16(self.used + 2);
        let mut reposted = false;
        while self.last_used != used_idx {
            let slot = (self.last_used as u64) % n;
            let id = rd32(self.used + 4 + 8 * slot) as u64 % n;
            let e = self.events + 8 * id;
            let (ty, code, value) = (rd16(e), rd16(e + 2), rd32(e + 4));
            self.event(ty, code, value, out);
            wr16(self.avail + 4 + 2 * (self.avail_idx as u64 % n), id as u16);
            self.avail_idx = self.avail_idx.wrapping_add(1);
            self.last_used = self.last_used.wrapping_add(1);
            reposted = true;
        }
        if reposted {
            fence(Ordering::SeqCst);
            wr16(self.avail + 2, self.avail_idx);
            fence(Ordering::SeqCst);
            wr16(self.notify, 0);
        }
    }

    fn event(&mut self, ty: u16, code: u16, value: u32, out: &mut Vec<Event>) {
        match ty {
            EV_KEY => {
                let down = value != 0; // 1 press, 2 autorepeat, 0 release
                let button = match code {
                    BTN_LEFT => Some(machine_core::input::button::LEFT),
                    BTN_RIGHT => Some(machine_core::input::button::RIGHT),
                    BTN_MIDDLE => Some(machine_core::input::button::MIDDLE),
                    _ => None,
                };
                if let Some(b) = button {
                    out.push(Event::Button(b, down));
                } else if value != 2 {
                    // Autorepeat is the guest's job (input.device).
                    if let Some(raw) = amiga_rawkey(code) {
                        out.push(Event::Key(raw, down));
                    }
                }
            }
            EV_ABS if code < 2 => self.abs[code as usize] = Some(value),
            EV_SYN if self.abs.iter().any(Option::is_some) => {
                let scale = |axis: usize, v: Option<u32>| -> Option<u32> {
                    let (lo, hi) = self.abs_range[axis];
                    let v = v?.clamp(lo, hi);
                    Some(((v - lo) as u64 * 65535 / (hi - lo).max(1) as u64) as u32)
                };
                if let (Some(x), Some(y)) = (scale(0, self.abs[0]), scale(1, self.abs[1])) {
                    out.push(Event::Position(x, y));
                }
            }
            _ => {}
        }
    }
}

/// Linux evdev key code -> Amiga raw key code (NDK 3.2
/// `devices/rawkeycodes.h`). Keys the Amiga has no equivalent for are
/// dropped; F11 is Help, the 102nd key is the international key left of
/// Z, the Windows keys are the Amiga keys.
fn amiga_rawkey(code: u16) -> Option<u8> {
    Some(match code {
        1 => 0x45,                           // Esc
        2..=11 => (code - 1) as u8,          // 1..9, 0 -> 0x01..0x0A
        12 => 0x0B,                          // -
        13 => 0x0C,                          // =
        14 => 0x41,                          // Backspace
        15 => 0x42,                          // Tab
        16..=25 => (code - 16 + 0x10) as u8, // Q..P
        26 => 0x1A,                          // [
        27 => 0x1B,                          // ]
        28 => 0x44,                          // Return
        29 | 97 => 0x63,                     // Ctrl
        30..=38 => (code - 30 + 0x20) as u8, // A..L
        39 => 0x29,                          // ;
        40 => 0x2A,                          // '
        41 => 0x00,                          // `
        42 => 0x60,                          // Left Shift
        43 => 0x0D,                          // backslash
        44..=50 => (code - 44 + 0x31) as u8, // Z..M
        51 => 0x38,                          // ,
        52 => 0x39,                          // .
        53 => 0x3A,                          // /
        54 => 0x61,                          // Right Shift
        55 => 0x5D,                          // KP *
        56 => 0x64,                          // Left Alt
        57 => 0x40,                          // Space
        58 => 0x62,                          // Caps Lock
        59..=68 => (code - 59 + 0x50) as u8, // F1..F10
        71 => 0x3D,                          // KP 7
        72 => 0x3E,                          // KP 8
        73 => 0x3F,                          // KP 9
        74 => 0x4A,                          // KP -
        75 => 0x2D,                          // KP 4
        76 => 0x2E,                          // KP 5
        77 => 0x2F,                          // KP 6
        78 => 0x5E,                          // KP +
        79 => 0x1D,                          // KP 1
        80 => 0x1E,                          // KP 2
        81 => 0x1F,                          // KP 3
        82 => 0x0F,                          // KP 0
        83 => 0x3C,                          // KP .
        86 => 0x30,                          // 102nd key
        87 => 0x5F,                          // F11 -> Help
        96 => 0x43,                          // KP Enter
        98 => 0x5C,                          // KP /
        100 => 0x65,                         // Right Alt
        103 => 0x4C,                         // Up
        105 => 0x4F,                         // Left
        106 => 0x4E,                         // Right
        108 => 0x4D,                         // Down
        111 => 0x46,                         // Delete
        125 => 0x66,                         // Left Amiga (Left Meta)
        126 | 127 => 0x67,                   // Right Amiga (Right Meta / Menu)
        _ => return None,
    })
}
