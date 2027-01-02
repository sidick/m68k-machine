//! Board layer: x86-64 UEFI application targeting QEMU's `q35` machine.
//!
//! Phase 0's job for this board is the mirror of `board-qemu-virt`: prove
//! the harness (UEFI boot under OVMF/edk2, serial reachable) and exercise
//! `machine-core`'s `MachineBus` with the same checks the virt board runs,
//! since there is no CPU core to step yet (see
//! `docs/phase0-findings.md` — `m68k` is hosted-only, not `no_std`).
//!
//! Output goes to two places:
//! - the UEFI console (text output protocol), via `uefi::println!`, so a
//!   human watching the display (if any) sees it too;
//! - the COM1 16550 UART at I/O port `0x3F8`, via raw `in`/`out`
//!   instructions. This is the load-bearing path: CI runs QEMU with
//!   `-serial stdio` and greps the captured serial output for the final
//!   marker line, not the (usually headless, `-display none`) console.
//!
//! QEMU's default COM1 needs no initialisation beyond the polled
//! transmit-holding-register-empty wait implemented below; this
//! deliberately skips baud/divisor/LCR setup since it isn't needed under
//! QEMU and keeping the UART driver minimal keeps the bring-up surface
//! small (proposal §13: UEFI is the first bare-metal target precisely
//! because it needs the least platform-specific bring-up).
#![no_main]
#![no_std]

extern crate alloc;

mod clock;
mod code;
mod fast_ram;
mod interactive;
mod irq;
mod pci;
mod pci_room;
mod second;
mod sleep;
mod stack;
mod storage;
mod virtio_input;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::fmt::Write;

use board_cpu::config::Jit;
use board_cpu::config::PPC_LIBRARY;
use board_cpu::paced::{self, Host};
use board_cpu::picture::Turn;
use board_cpu::ppc::{self, Ppc, Runs};
use board_cpu::{Bus, Cpu, Exit, Storage};
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicBool, Ordering};
use machine_core::clock::TimeSource;
use machine_core::display::{MAX_HEIGHT, MAX_WIDTH};
use machine_core::ppc::{PpcSide, SHARED_BYTES};
use machine_core::{MachineBus, CHIP_RAM_SIZE, ROM_WINDOW_SIZE};
use uefi::boot::ScopedProtocol;
use uefi::prelude::*;
use uefi::proto::console::gop::GraphicsOutput;

/// COM1 I/O port base, per the standard PC UART memory map.
///
/// x86 only: there is no PC-compatible UART at a fixed I/O port on other
/// UEFI targets, and the diagnostics path falls back to the UEFI console
/// there (see `serial_write_byte`).
#[cfg(target_arch = "x86_64")]
const COM1_PORT: u16 = 0x3F8;

/// Line Status Register offset from the UART base; bit 5 (`0x20`) is
/// Transmit Holding Register Empty (THRE).
#[cfg(target_arch = "x86_64")]
const LSR_OFFSET: u16 = 5;
#[cfg(target_arch = "x86_64")]
const LSR_THRE: u8 = 0x20;

/// Read one byte from an x86 I/O port.
///
/// # Safety
/// The caller must ensure `port` is a valid, safe-to-read I/O port for the
/// current platform. This module only ever calls it with the fixed COM1
/// port numbers above, which is always safe to probe under QEMU/OVMF.
#[cfg(target_arch = "x86_64")]
unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    unsafe {
        asm!("in al, dx", out("al") value, in("dx") port, options(nomem, nostack, preserves_flags));
    }
    value
}

/// Write one byte to an x86 I/O port.
///
/// # Safety
/// The caller must ensure `port` is a valid, safe-to-write I/O port for the
/// current platform. This module only ever calls it with the fixed COM1
/// port numbers above, which is always safe to drive under QEMU/OVMF.
#[cfg(target_arch = "x86_64")]
unsafe fn outb(port: u16, value: u8) {
    unsafe {
        asm!("out dx, al", in("dx") port, in("al") value, options(nomem, nostack, preserves_flags));
    }
}

/// Write one byte to the COM1 serial port, polling THRE first.
///
/// Polled and blocking: fine for a low-volume Phase 0 hello banner, not
/// meant to be a real serial driver (that lands, if ever needed, with the
/// rest of the chipset in later phases).
#[cfg(target_arch = "x86_64")]
fn serial_write_byte(byte: u8) {
    // SAFETY: COM1_PORT + LSR_OFFSET is the fixed, well-known Line Status
    // Register address for the first PC-compatible UART; reading it has no
    // side effects that matter here.
    while unsafe { inb(COM1_PORT + LSR_OFFSET) } & LSR_THRE == 0 {
        core::hint::spin_loop();
    }
    // SAFETY: COM1_PORT is the fixed, well-known transmit register for the
    // first PC-compatible UART.
    unsafe { outb(COM1_PORT, byte) };
}

/// The same, where there is no PC-compatible UART at a fixed I/O port --
/// which is every non-x86 UEFI target.
///
/// This board is *the UEFI board*, not the x86 board: every protocol it
/// uses (GOP for display, boot services for allocation) is
/// architecture-neutral, and `aarch64-unknown-uefi` is a supported Rust
/// target, so a SystemReady ARM machine should be a retarget rather than
/// a rewrite (ADR 0001, "The trigger for ARM is SystemReady"). Building
/// for aarch64 established that claim is very nearly true: the *only*
/// x86-specific code in this crate was the four `in`/`out` instructions
/// above. Gating them keeps that true rather than letting it rot.
///
/// Diagnostics still reach the UEFI console on every target -- this
/// board already prints to both, which is why q35's serial log shows
/// each line twice -- so nothing is lost here beyond the second copy.
/// A UEFI Serial I/O Protocol path would restore it portably if a
/// non-x86 target ever needs the serial capture that CI greps on q35.
#[cfg(not(target_arch = "x86_64"))]
fn serial_write_byte(_byte: u8) {}

/// Write a string to the COM1 serial port, translating `\n` to `\r\n` so
/// terminal capture (e.g. `-serial stdio`) renders lines correctly.
fn serial_write_str(s: &str) {
    for byte in s.bytes() {
        if byte == b'\n' {
            serial_write_byte(b'\r');
        }
        serial_write_byte(byte);
    }
}

/// A small `core::fmt::Write` adapter so `write!`/`writeln!` can target the
/// serial port the same way they target the UEFI console.
struct Serial;

impl Write for Serial {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        serial_write_str(s);
        Ok(())
    }
}

/// Whether firmware's console would draw over the picture: one of the guest's own driver, or this board's.
static CONSOLE_QUIET: AtomicBool = AtomicBool::new(false);
/// Whether it may have, as on ARM, where it is the only way to the serial port.
static CONSOLE_DREW: AtomicBool = AtomicBool::new(false);

/// The board has a picture on the display from now on, or none any more.
fn console_beside_picture(shown: bool) {
    CONSOLE_QUIET.store(shown && cfg!(target_arch = "x86_64"), Ordering::Relaxed);
}

/// Print one line to both the UEFI console and COM1 serial.
///
/// The UEFI console write is best-effort: if it fails (no console attached,
/// e.g. `-display none` without a virtual GPU) the banner still reaches
/// serial, which is what CI actually checks.
fn print_line(line: &str) {
    if !CONSOLE_QUIET.load(Ordering::Relaxed) {
        CONSOLE_DREW.store(true, Ordering::Relaxed);
        uefi::system::with_stdout(|stdout| {
            let _ = writeln!(stdout, "{line}");
        });
    }
    let _ = writeln!(Serial, "{line}");
}

/// Static backing storage for the `MachineBus` under test: 2 MB of chip
/// RAM and a small test ROM, both `.bss`/`.data`. `machine-core` has no
/// allocator, so it borrows caller-owned storage (see its `MachineBus`
/// doc comment); a UEFI application could use the boot-services allocator
/// instead, but a static buffer avoids allocator setup entirely, which is
/// the simplest thing that works for a Phase 0 smoke test.
static mut CHIP_RAM: [u8; CHIP_RAM_SIZE] = [0; CHIP_RAM_SIZE];

/// Test ROM image: smaller than the 512 KB window, so the bus's
/// undersized-ROM mirroring path gets exercised too. Content is
/// arbitrary; only the read-back and mirroring behaviour is checked.
const TEST_ROM_LEN: usize = ROM_WINDOW_SIZE / 4;
static TEST_ROM: [u8; TEST_ROM_LEN] = build_test_rom();

const fn build_test_rom() -> [u8; TEST_ROM_LEN] {
    let mut rom = [0u8; TEST_ROM_LEN];
    rom[0] = 0x11;
    rom[4] = 0x22;
    rom
}

/// Run the machine-core bus checks, printing PASS/FAIL per check.
///
/// Mirrors `board-qemu-virt`'s checks (and `machine-core`'s own unit
/// tests): open-bus read at an unmapped Gayle-ID-like address, chip RAM
/// write/read roundtrip, ROM read plus undersized-ROM mirroring. There is
/// no CPU core to step (see module doc comment / `phase0-findings.md`),
/// so this is bus-only.
fn run_checks() -> bool {
    // SAFETY: single-threaded, single-call-site access to the static mut
    // buffer; `addr_of_mut!` avoids creating an intermediate `&mut`
    // reference to the whole static before we have exclusive access.
    let chip_ram: &mut [u8; CHIP_RAM_SIZE] = unsafe { &mut *addr_of_mut!(CHIP_RAM) };
    let mut bus = MachineBus::new(chip_ram, &TEST_ROM);

    let mut all_passed = true;

    // This probed $DE1000 until Phase 3, which was the proposal's Gayle ID
    // address -- chosen because nothing answered there, and then Gayle
    // landed and legitimately claimed it (`gayle::GAYLE_ID_BASE`), failing
    // the check on a correctly behaving machine. $C80000 sits in a gap the
    // memory map actually reserves, between CIA_END ($C00000) and Gayle's
    // window, rather than one that merely happens to be empty today.
    const OPEN_BUS_PROBE: u32 = 0x00C8_0000;
    let open_bus_ok = bus.read_long(OPEN_BUS_PROBE) == 0xFFFF_FFFF;
    report_check(
        "open-bus read at $C80000 == $FFFFFFFF",
        open_bus_ok,
        &mut all_passed,
    );

    bus.write_long(0x0010_0000, 0xDEAD_BEEF);
    let chip_ram_ok = bus.read_long(0x0010_0000) == 0xDEAD_BEEF;
    report_check(
        "chip RAM write/read roundtrip",
        chip_ram_ok,
        &mut all_passed,
    );

    let rom_base_ok = bus.read_byte(machine_core::ROM_BASE) == 0x11;
    let rom_offset_ok = bus.read_byte(machine_core::ROM_BASE + 4) == 0x22;
    report_check("ROM read", rom_base_ok && rom_offset_ok, &mut all_passed);

    let mirror_addr = machine_core::ROM_BASE + TEST_ROM_LEN as u32;
    let rom_mirror_ok = bus.read_byte(mirror_addr) == 0x11;
    report_check("ROM mirroring", rom_mirror_ok, &mut all_passed);

    all_passed
}

fn report_check(name: &str, passed: bool, all_passed: &mut bool) {
    if passed {
        print_line(&format_check(name, true));
    } else {
        print_line(&format_check(name, false));
        *all_passed = false;
    }
}

/// Format a `PASS`/`FAIL` line without `alloc`: a small fixed-size buffer
/// and `core::fmt::Write` stand in for `format!`.
fn format_check(name: &str, passed: bool) -> heapless_line::Line {
    let mut line = heapless_line::Line::new();
    let _ = write!(line, "[{}] {name}", if passed { "PASS" } else { "FAIL" });
    line
}

/// Tiny fixed-capacity string buffer, just enough to avoid pulling in
/// `alloc` for a handful of short status lines. Not a general-purpose
/// utility; local to this board's Phase 0 smoke test.
mod heapless_line {
    use core::fmt;
    use core::ops::Deref;

    const CAPACITY: usize = 128;

    pub struct Line {
        buf: [u8; CAPACITY],
        len: usize,
    }

    impl Line {
        pub fn new() -> Self {
            Self {
                buf: [0; CAPACITY],
                len: 0,
            }
        }
    }

    impl fmt::Write for Line {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            let bytes = s.as_bytes();
            let remaining = CAPACITY - self.len;
            let take = bytes.len().min(remaining);
            self.buf[self.len..self.len + take].copy_from_slice(&bytes[..take]);
            self.len += take;
            Ok(())
        }
    }

    impl Deref for Line {
        type Target = str;

        fn deref(&self) -> &str {
            // SAFETY: only ever written via `write_str`, which only copies
            // valid UTF-8 (`&str` bytes) and never splits a multi-byte
            // sequence at the truncation boundary in practice for the
            // short ASCII lines this board prints.
            core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
        }
    }
}

/// Defensively enable SSE state before touching `m68k::CpuCore` — the x86
/// analogue of `board-qemu-virt`'s `_start` enabling FP/SIMD before its
/// first CPU-linked call (see that crate's `main.rs` module doc comment,
/// and the commit that adopted the `no_std` `m68k` fork, for the root
/// cause: `CpuCore::new()`'s ~1.5 KB struct literal lowers to vector
/// (there, NEON; here, SSE) load/store instructions regardless of whether
/// the source touches floating point, so an unready FPU/SIMD state faults
/// or misbehaves the instant that call runs, not at some later, easier-
/// to-diagnose point).
///
/// UEFI firmware is required by spec to leave the CPU in a state where
/// SSE is already usable — the x86-64 UEFI calling convention itself
/// passes some arguments in XMM registers — so this is expected to be a
/// no-op under OVMF/edk2. It is cheap defensive setup, not a workaround
/// for an observed failure: unlike the aarch64 EL1/EL2 trap (which had no
/// vector table to land in and produced a silent hang), a real
/// `#UD`/`#NM` here would be a visible CPU exception, but nothing in this
/// `no_std` payload installs an IDT to report one legibly, so it is worth
/// ruling out up front rather than debugging blind if AROS ever stalls
/// immediately after `CpuCore::new()`.
#[cfg(target_arch = "x86_64")]
fn enable_sse() {
    unsafe {
        let mut cr0: u64;
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        cr0 &= !(1 << 2); // clear EM: no x87/SSE emulation
        cr0 |= 1 << 1; // set MP: monitor coprocessor (WAIT/FWAIT traps on TS)
        asm!("mov cr0, {}", in(reg) cr0, options(nomem, nostack, preserves_flags));

        let mut cr4: u64;
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack, preserves_flags));
        cr4 |= (1 << 9) | (1 << 10); // OSFXSR, OSXMMEXCPT: required for SSE
        asm!("mov cr4, {}", in(reg) cr4, options(nomem, nostack, preserves_flags));
    }
}

/// Nothing to do off x86: `cr0`/`cr4` do not exist, and the aarch64 UEFI
/// environment is required to hand a payload a usable floating-point and
/// SIMD state already -- the same guarantee this function leans on for
/// x86, where it is defensive rather than corrective (see above).
#[cfg(not(target_arch = "x86_64"))]
fn enable_sse() {}

/// The end. On the second processor it is the first that says so, as firmware must not be called from there.
#[panic_handler]
fn panicked(info: &core::panic::PanicInfo) -> ! {
    #[cfg(target_arch = "x86_64")]
    if board_cpu::second::is_here() {
        board_cpu::second::fail(format_args!("{info}"));
    }
    CONSOLE_QUIET.store(false, Ordering::Relaxed);
    uefi::system::with_stdout(|stdout| {
        let _ = writeln!(stdout, "[PANIC]: {info}");
    });
    let _ = writeln!(Serial, "[PANIC]: {info}");
    // Time to read it.
    boot::stall(core::time::Duration::from_secs(10));
    uefi::runtime::reset(uefi::runtime::ResetType::SHUTDOWN, Status::ABORTED, None);
    loop {
        core::hint::spin_loop();
    }
}

#[entry]
fn main() -> Status {
    uefi::helpers::init().unwrap();
    enable_sse();

    print_line("m68k Machine -- board-qemu-q35 -- Phase 0");
    print_line("hello from x86-64 UEFI (QEMU q35 / OVMF)");

    stack::with_own(run);
    Status::ABORTED
}

/// All of the board's work, which does not end.
extern "C" fn run() {
    let all_passed = run_checks();

    if all_passed {
        print_line("PHASE0 BOARD-QEMU-Q35: ALL CHECKS PASSED");
    } else {
        print_line("PHASE0 BOARD-QEMU-Q35: CHECKS FAILED");
    }

    let cfg = interactive::Config::load();

    // In interactive mode only a PowerPC needs one, and there this comes later.
    if !cfg.interactive {
        match second::start(interactive::Clock::rate()) {
            Ok(how) => print_line(&format!("second processor: PASS, {how}")),
            Err(why) => print_line(&format!("second processor: NONE, as {why}")),
        }
    }

    // Real PCIe (milestone 1): ECAM backend + pcibridge over whatever QEMU
    // puts on the bus, read through the whole stack. Not in interactive
    // mode: the check reprograms an AHCI controller, and on someone's own
    // VM that may be the controller their disk is on.
    // In interactive mode the bus is shared instead: `boot_guest` hands the
    // guest every function the host is not using (`pci::hand_over`).
    let ecam = if cfg.interactive {
        pci::guest_bus(cfg.old_cards)
    } else {
        let mut pci_passed = true;
        let ecam = pci::run_check(&mut pci_passed);
        if pci_passed {
            print_line("PHASE4 BOARD-QEMU-Q35: PCI CHECKS PASSED");
        } else {
            print_line("PHASE4 BOARD-QEMU-Q35: PCI CHECKS FAILED");
        }
        ecam
    };
    if let Some(line) = pci::iommu_report() {
        print_line(&line);
    }

    if cfg.interactive {
        // Firmware arms a five-minute watchdog for a boot application;
        // an interactive session is meant to outlive it.
        if let Err(e) = boot::set_watchdog_timer(0, 0x10000, None) {
            print_line(&format!(
                "interactive: could not disable the watchdog ({e:?})"
            ));
        }
    }

    let mut kickstart = load_kickstart(cfg.own_disk);
    match &kickstart {
        // No ROM at all, as after a copy that was cut off. It does not keep the CD's out.
        Some(rom) if machine_core::rom::identify(rom).is_none() => {
            print_line("Kickstart: \\KICKSTART.ROM is NOT a Kickstart");
            kickstart = interactive::kickstart_from_iso(&cfg).or(kickstart);
        }
        Some(rom) => interactive::compare_kickstart(&cfg, rom),
        None => kickstart = interactive::kickstart_from_iso(&cfg),
    }
    boot_guest(kickstart, ecam, &cfg);

    // Nothing left to do: park the core. The CI/dev harness kills QEMU
    // once it has seen the marker line above rather than waiting for this
    // to return (returning would hand control back to firmware, which
    // would then fall through to a boot menu or reset -- `hlt` looping
    // here is simpler and matches board-qemu-virt).
    loop {
        // `hlt` on x86, `wfi` on aarch64 -- the same "park until an
        // interrupt that will never come" idle, spelled differently. The
        // only other architecture-specific line in this crate, and worth
        // gating rather than replacing with a spin: a busy loop would peg
        // a core for the whole run.
        #[cfg(target_arch = "x86_64")]
        unsafe {
            asm!("hlt", options(nomem, nostack))
        };
        #[cfg(target_arch = "aarch64")]
        unsafe {
            asm!("wfi", options(nomem, nostack))
        };
    }
}

/// The AROS 68k ROM pair (proposal §11.2), embedded directly into this
/// binary: there is no filesystem on bare metal to load them from at run
/// time. Freely redistributable (`assets/aros/LICENSE`,
/// `assets/aros/PROVENANCE.md`) — unlike Kickstart, which is why this is
/// the public CI boot target rather than a real Kickstart image.
static AROS_ROM: &[u8] = include_bytes!("../../../assets/aros/aros-amiga-m68k-rom.bin");
static AROS_EXT_ROM: &[u8] = include_bytes!("../../../assets/aros/aros-amiga-m68k-ext.bin");

/// A Kickstart ROM the operator put on the ESP, if any: `\KICKSTART.ROM`.
///
/// Kickstart is licensed media and cannot be embedded the way the AROS pair
/// is (`nondistribution/README.md`), so this board only ever boots it from a
/// file the operator supplied (`scripts/run-qemu-q35-kickstart.sh` stages
/// one). With no such file the board boots its embedded AROS exactly as
/// before, which is what public CI runs.
///
/// With `own_only` (`disk_from = own`) a ROM elsewhere is not for this board, and not looked at.
fn load_kickstart(own_only: bool) -> Option<Vec<u8>> {
    use uefi::fs::FileSystem;
    use uefi::proto::media::fs::SimpleFileSystem;
    // The board's own ESP first, then any other FAT volume UEFI mounted:
    // the try-it VM image takes a user's ROM from a separate drop-in
    // volume (QEMU's virtual FAT over a host folder) so the image itself
    // never has to be edited.
    let own = boot::get_image_file_system(boot::image_handle()).ok();
    let own_first = own.is_some();
    let mut volumes = Vec::new();
    if let Some(v) = own {
        volumes.push(v);
    }
    let others = (!own_only).then(boot::find_handles::<SimpleFileSystem>);
    if let Some(Ok(handles)) = others {
        for h in handles {
            if let Ok(v) = boot::open_protocol_exclusive::<SimpleFileSystem>(h) {
                volumes.push(v);
            }
        }
    }
    let path = uefi::cstr16!("\\KICKSTART.ROM");
    for (i, sfs) in volumes.into_iter().enumerate() {
        let mut fs = FileSystem::new(sfs);
        match fs.try_exists(path) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(e) => {
                // Never a silent skip: a ROM may be there and unreadable.
                print_line(&format!(
                    "Kickstart: cannot look for \\KICKSTART.ROM on volume {i} ({e:?}) -- skipped"
                ));
                continue;
            }
        }
        let which = if i == 0 && own_first {
            "the ESP"
        } else {
            "a drop-in volume"
        };
        match fs.read(path) {
            Ok(bytes) if !bytes.is_empty() => {
                print_line(&format!(
                    "Kickstart: \\KICKSTART.ROM loaded from {which} ({} bytes)",
                    bytes.len()
                ));
                return Some(bytes);
            }
            Ok(_) => print_line(&format!(
                "Kickstart: \\KICKSTART.ROM on {which} is empty -- ignored"
            )),
            // It IS there and could not be read: say so, never quietly.
            Err(e) => print_line(&format!(
                "Kickstart: \\KICKSTART.ROM on {which} unreadable ({e:?}) -- ignored"
            )),
        }
    }
    None
}

/// Run limits for one boot: frames, retired instructions, and the longest
/// run of identical PCs before it is called a wedge.
struct RunLimits {
    max_frames: u64,
    max_instructions: u64,
    tight_loop: u64,
}

/// Kickstart is a much longer boot than AROS (to a DOS prompt and a
/// startup-sequence), and it has legitimately long polling loops, so every
/// bound is larger. Same figures `machine-hosted`'s Kickstart tests use.
const KICKSTART_LIMITS: RunLimits = RunLimits {
    max_frames: 6000,
    max_instructions: 4_000_000_000,
    tight_loop: 200_000_000,
};

/// Bounds and pacing for the AROS boot run below. See
/// `board-qemu-virt/src/main.rs`'s identical constants for the
/// measurement behind these numbers (a hosted run of the same ROM pair
/// reaches AROS's post-boot `STOP` idle, PC `$00FE8B88`, by frame ~40-50
/// and a few million instructions) — duplicated here rather than shared
/// because the two boards are independent `no_std` binary crates with no
/// common library to hold them.
const BOOT_MAX_FRAMES: u64 = 200;
const BOOT_MAX_INSTRUCTIONS: u64 = 50_000_000;
const BOOT_RUN_BATCH_CLOCKS: u32 = 2_000_000;
const BOOT_PROGRESS_EVERY_FRAMES: u64 = 10;
const JIT_REPORT_EVERY_FRAMES: u64 = 250;
/// See `board-qemu-virt`'s identical constant's doc comment.
const BOOT_TIGHT_LOOP_THRESHOLD: u64 = 5_000_000;
const BOOT_EXCEPTION_STORM_THRESHOLD: u64 = 1_000;

/// The CPU's own memory, such as `m68k-vp`'s translations.
static mut CPU_STORAGE: Storage = Storage::new();

/// Why the AROS boot run ended — see `board-qemu-virt`'s identical enum
/// for the full rationale (not shared for the same independent-crates
/// reason as the constants above).
enum BootOutcome {
    CleanHalt,
    LimitReached(&'static str),
    Wedged,
}

/// Buffers guest `SERDAT` bytes into lines, printed `GUEST |`-prefixed —
/// same split `machine-hosted`'s `Console` draws between guest output and
/// host diagnostics. Unlike `board-qemu-virt`'s fixed-capacity
/// equivalent, this can just use `alloc::string::String`: this crate
/// already needs `alloc` for `m68k::CpuCore` (see `Cargo.toml`), so there
/// is no reason to hand-roll a bounded buffer here too.
struct GuestLine {
    who: &'static str,
    buf: String,
}

impl GuestLine {
    fn new(who: &'static str) -> Self {
        let buf = String::new();
        Self { who, buf }
    }

    fn push(&mut self, byte: u8) {
        match byte {
            b'\n' => self.flush(),
            b'\r' => {}
            _ => self.buf.push(byte as char),
        }
    }

    fn flush(&mut self) {
        if self.buf.is_empty() {
            return;
        }
        print_line(&format!("{} | {}", self.who, self.buf));
        self.buf.clear();
    }
}

/// Drain any bytes the guest has written to `SERDAT` since the last call.
#[inline]
fn drain_serial(bus: &mut Bus, guest_line: &mut GuestLine) {
    // Mirrors `machine-hosted`'s `run.rs::drain_serial`: guest serial
    // writes are rare next to instruction throughput, so checking the
    // cheap `has_serial_byte` first skips the whole drain on the
    // overwhelming majority of per-instruction hook calls.
    if !bus.0.chipset.has_serial_byte() {
        return;
    }
    while let Some(byte) = bus.0.chipset.take_serial_byte() {
        guest_line.push(byte);
    }
}

/// What the PowerPC's library has said, either half of it.
fn drain_ppc_log(bus: &mut Bus, line: &mut GuestLine) {
    let Some(side) = bus.0.ppc() else { return };
    side.take_log(|text, lost| {
        text.iter().for_each(|&byte| line.push(byte));
        if lost {
            line.flush();
            print_line("PPC | [some is lost]");
        }
    });
}

/// What the machine needs for a PowerPC, and the PowerPC itself.
fn make_ppc(rom: &[u8]) -> Result<(PpcSide<'_>, Ppc<'static>), &'static str> {
    /// Room for what the library says in one turn of either processor.
    const LOG: usize = 4096;
    const NO_ROOM: &str = "there is no memory for it";
    let storage = fast_ram::pages(ppc::Storage::BYTES, false).ok_or(NO_ROOM)?;
    let storage = ppc::Storage::place(storage).ok_or(NO_ROOM)?;
    let shared = &mut fast_ram::pages(SHARED_BYTES, false).ok_or(NO_ROOM)?[..SHARED_BYTES];
    let side = ppc::side(shared, rom, vec![0; LOG].leak())?;
    Ok((side, Ppc::new(storage)))
}

/// Report what `machine_core::rom::identify` could determine about one
/// embedded ROM image.
fn report_rom_identify(label: &str, image: &[u8]) {
    match machine_core::rom::identify(image) {
        Some(info) => {
            print_line(&format!(
                "{label} ROM: {:?} rev {}.{}, exec {}.{}, {} bytes, checksum {}, boot_pc {:#010x}",
                info.kind,
                info.rev.0,
                info.rev.1,
                info.exec_rev.0,
                info.exec_rev.1,
                info.size,
                if info.checksum_ok { "ok" } else { "FAILED" },
                info.boot_pc,
            ));
        }
        None => {
            print_line(&format!(
                "{label} ROM: unidentified ({} bytes) -- booting anyway",
                image.len()
            ));
        }
    }
}

/// Update the exception-storm tracker; returns `true` once the same kind
/// of exception has fired at the same PC `BOOT_EXCEPTION_STORM_THRESHOLD`
/// times in a row. Identical to `board-qemu-virt`'s helper of the same
/// name.
fn track_exception(
    kind: &'static str,
    pc: u32,
    last: &mut Option<(&'static str, u32)>,
    streak: &mut u64,
) -> bool {
    if *last == Some((kind, pc)) {
        *streak += 1;
    } else {
        *last = Some((kind, pc));
        *streak = 1;
    }
    if *streak >= BOOT_EXCEPTION_STORM_THRESHOLD {
        print_line(&format!(
            "wedge: exception storm: {kind} at PC {pc:#010x} repeated {streak} times"
        ));
        true
    } else {
        false
    }
}

/// Boot the embedded AROS ROM pair on a real CPU core, reporting
/// progress over serial, and print the `PHASE1 BOARD-QEMU-Q35:` marker
/// line CI greps for once the run ends.
///
/// Drives the CPU exactly as `machine-hosted/src/run.rs` documents (that
/// module's doc comment is the canonical source for this contract) and
/// exactly as `board-qemu-virt`'s `boot_aros` does: `Cpu::run`,
/// ticking the bus and resampling `pending_irq_level` from the
/// hook after every retired instruction, delivering A-line/F-line/TRAP/
/// BKPT/illegal exceptions via `Cpu::take`, and
/// ticking the bus in raster-line slices while the CPU is `Stopped`
/// (`docs/phase0-findings.md`'s STOP/interrupt-resume contract) instead
/// of freezing machine time along with the CPU.
fn boot_guest(
    kickstart: Option<Vec<u8>>,
    mut ecam: Option<pci::EcamHost>,
    cfg: &interactive::Config,
) {
    print_line("");
    let limits = if cfg.interactive {
        print_line("-- interactive: unbounded run, live display and input --");
        RunLimits {
            max_frames: u64::MAX,
            max_instructions: u64::MAX,
            tight_loop: u64::MAX,
        }
    } else if kickstart.is_some() {
        print_line(&format!("-- booting Kickstart on {} --", Cpu::NAME));
        KICKSTART_LIMITS
    } else {
        print_line(&format!("-- booting AROS 68k on {} --", Cpu::NAME));
        RunLimits {
            max_frames: BOOT_MAX_FRAMES,
            max_instructions: BOOT_MAX_INSTRUCTIONS,
            tight_loop: BOOT_TIGHT_LOOP_THRESHOLD,
        }
    };
    print_line("");

    let (main_rom, ext_rom): (&[u8], Option<&[u8]>) = match &kickstart {
        Some(k) => (k.as_slice(), None),
        None => (AROS_ROM, Some(AROS_EXT_ROM)),
    };
    report_rom_identify("main", main_rom);
    if let Some(ext) = ext_rom {
        report_rom_identify("ext", ext);
    }

    // From boot services (2 MB is too large for this payload's stack), and
    // below 4 GiB when it can be: chip RAM is in the bridge's DMA table at
    // its host physical address, which a PCI driver can only express in 32
    // bits (`fast_ram` module docs). Anywhere is the fallback, said so.
    let chip_ram: &'static mut [u8; CHIP_RAM_SIZE] = {
        let mem = fast_ram::pages(CHIP_RAM_SIZE, true)
            .or_else(|| fast_ram::pages(CHIP_RAM_SIZE, false))
            .expect("boot services cannot spare 2 MB for chip RAM");
        if !fast_ram::below_4g(mem) {
            print_line("chip RAM: NOT below 4 GiB -- not DMA-reachable by PCI drivers");
        }
        let len = mem.len();
        match (&mut mem[..CHIP_RAM_SIZE]).try_into() {
            Ok(a) => a,
            Err(_) => unreachable!("pages() returned {len} >= CHIP_RAM_SIZE bytes"),
        }
    };

    // Fast RAM: allocated from boot services, matching
    // `machine-hosted`'s 256 MB default (`tools/amibake/m68k-machine.toml`'s
    // declared machine shape) when boot services can spare it, falling
    // back gracefully otherwise (`fast_ram` module doc comment).
    // The PCI bus, and the card that describes the machine. AROS gets them for the drivers in
    // `DRIVERS.ROM`; without those, and in the bounded run that CI asserts, it stays as it was.
    let bridged =
        kickstart.is_some() || (cfg.interactive && !cfg.prometheus && !cfg.modules.is_empty());

    // At its own address only with the `dtboard`, which has to tell the guest of it.
    let fast_ram = fast_ram::allocate(bridged && !cfg.ram_board);
    print_line(&fast_ram.describe());

    // After those two, for which it matters where they are.
    let iso = if kickstart.is_some() {
        interactive::load_iso(cfg)
    } else {
        None
    };
    let mut cd = iso.and_then(machine_core::block::MemoryCd::new);

    let mut files: Vec<(&str, &[u8])> = (cfg.modules.iter())
        .map(|(name, data)| (name.as_str(), data.as_slice()))
        .collect();
    // Without the PowerPC the 68k's half of the library would wait for it, so it is there with it or not at all.
    let mut second = None;
    if let Some((rom, library)) = &cfg.ppc {
        let refused = ppc::refused(kickstart.as_deref()).or(ecam
            .is_none()
            .then_some("there is no PCI bus to give, and its library is started from there"));
        let mut both = files.clone();
        both.retain(|f| !f.0.eq_ignore_ascii_case(PPC_LIBRARY));
        both.push((PPC_LIBRARY, library));
        // The drivers go first.
        let too_big = machine_core::bootmod::size(&both).is_none();
        let refused = refused.or(too_big.then_some(ppc::TOO_BIG));
        match refused.map_or_else(|| make_ppc(rom), Err) {
            Ok(made) => {
                files = both;
                second = Some(made);
                print_line("ppc: beside the 68k");
            }
            Err(why) => print_line(&format!("ppc = yes: NOT done, as {why}")),
        }
    }
    let boot_modules = match machine_core::bootmod::size(&files) {
        _ if files.is_empty() => Vec::new(),
        Some(size) => {
            let mut store = vec![0; size];
            machine_core::bootmod::build(&files, &mut store);
            store
        }
        None => {
            print_line("boot modules: NONE started, as they are too big for the store");
            Vec::new()
        }
    };

    // The PowerPC's library alone drives nothing.
    let no_drivers = boot_modules.is_empty() || cfg.modules.is_empty();

    // Without a driver of its own that will start, the guest would have no disk at all.
    let cannot = if !bridged {
        Some("AROS has the PCI bridge only with drivers, for pci = pcie")
    } else if ecam.is_none() {
        Some("there is no PCI bus to give")
    } else if cfg.prometheus {
        Some("only pci = pcie has the ROM that starts drivers")
    } else if no_drivers {
        Some("no module is there to start")
    } else if cfg.module_missing {
        Some("a module could not be read, which may be the disk's")
    } else {
        None
    };
    let mut guest_disk = cfg.guest_disk;
    if let (true, Some(why)) = (guest_disk, cannot) {
        print_line(&format!(
            "disk = guest: NOT done, as {why} -- the host serves the disk"
        ));
        guest_disk = false;
    }

    // Storage: scan every EFI_BLOCK_IO_PROTOCOL handle for the one
    // positively carrying an Amiga Rigid Disk Block, and report exactly
    // what was checked either way (`storage` module doc comment).
    let own_disk = cfg.own_disk.then(|| pci::own_disk().unwrap_or_default());
    let mut rdb_scan = storage::find_rdb_disk(own_disk.as_deref());
    for line in &rdb_scan.log {
        print_line(line);
    }
    // Which one it is, for after the hand-over. With none, there is none to serve either.
    let mut disk = rdb_scan.handle;
    let mut keep_disk = false;
    if let (true, Some(h), Some(host)) = (guest_disk, disk, ecam.as_mut()) {
        if let Some((_, false)) = pci::usb_controller_behind(host, h) {
            print_line(
                "disk = guest: NOT done for that disk, as it is on a USB controller older than \
                 xHCI, which the guest has no driver for -- the host serves it",
            );
            // The other controllers are the guest's all the same, the ESP's among them.
            keep_disk = true;
            disk = None;
        }
    }
    if guest_disk && !keep_disk {
        rdb_scan.device = None;
        rdb_scan.handle = None;
        print_line(&match disk {
            Some(h) => format!(
                "storage: that disk is to be the guest's (disk = guest): on {}",
                pci::describe_location(h)
            ),
            None => String::from("storage: the guest is to look for a disk (disk = guest)"),
        });
    }

    // `display = guest`: the card the board draws on, for a driver to claim.
    let mut shared_display: Option<pci::SharedDisplay> = None;
    // Interactive: the guest gets only what the host is not using. Every
    // GOP handle is logged with the PCI function behind it, since which
    // display the board presents on decides what the guest may have.
    if cfg.interactive && bridged {
        if let Some(host) = ecam.as_mut() {
            let mut in_use: Vec<uefi::Handle> = Vec::new();
            in_use.extend(rdb_scan.handle);
            // SAFETY: `GetProtocol`, read-only use of our own image's
            // `DeviceHandle` in this scope.
            if let Ok(image) = unsafe {
                boot::open_protocol::<uefi::proto::loaded_image::LoadedImage>(
                    boot::OpenProtocolParams {
                        handle: boot::image_handle(),
                        agent: boot::image_handle(),
                        controller: None,
                    },
                    boot::OpenProtocolAttributes::GetProtocol,
                )
            } {
                // The ESP's disk. All that the board wanted from it is in memory by now, and
                // a PC with one disk has the Amiga's partitions on the same.
                if !guest_disk {
                    in_use.extend(image.device());
                }
            }
            // The host's own console input (UEFI keys and pointers are
            // interactive mode's fallback when there is no virtio-input --
            // a USB keyboard behind an xHCI, say) and serial devices: the
            // controllers behind them stay the host's. With `usb = guest` those on USB do not
            // count; a disk or a serial port the host uses there still does.
            use uefi::proto::console::pointer::{AbsolutePointer, Pointer};
            use uefi::proto::console::{serial::Serial, text::Input};
            let mut usb = Vec::new();
            let mut ps2 = Vec::new();
            for handles in [
                boot::find_handles::<Input>(),
                boot::find_handles::<Pointer>(),
                boot::find_handles::<AbsolutePointer>(),
            ] {
                for h in handles.unwrap_or_default() {
                    if cfg.guest_ps2 && pci::is_ps2(h) {
                        ps2.push(h);
                        continue;
                    }
                    match pci::usb_controller_behind(host, h) {
                        Some((bdf, true)) if cfg.guest_usb => usb.push(bdf),
                        Some((bdf, false)) if cfg.guest_usb => {
                            print_line(&format!(
                                "usb = guest: not for {:02x}:{:02x}.{}, which is no xHCI -- the host \
                                 keeps it for its keyboard or pointer",
                                bdf.bus, bdf.device, bdf.function
                            ));
                            in_use.push(h);
                        }
                        _ => in_use.push(h),
                    }
                }
            }
            in_use.extend(boot::find_handles::<Serial>().unwrap_or_default());
            let shown = interactive::Display::handle();
            let displays = boot::find_handles::<GraphicsOutput>().unwrap_or_default();
            // Firmware's console splitter is no device: it shows the picture on all the
            // others, so the card with the screen is one of them.
            let on_all = shown.is_some_and(|h| !pci::is_a_device(h));
            for &h in &displays {
                print_line(&format!(
                    "display: GOP on {}{}",
                    pci::describe_location(h),
                    if Some(h) == shown && on_all {
                        " -- the board presents here, which goes to all displays: the host keeps them"
                    } else if Some(h) == shown {
                        " -- the board presents here"
                    } else {
                        ""
                    }
                ));
            }
            if cfg.guest_display {
                let mut cards: Vec<_> = (displays.iter())
                    .filter_map(|&h| pci::pci_function_behind(h))
                    .collect();
                cards.sort_unstable_by_key(|b| (b.bus, b.device, b.function));
                cards.dedup();
                // The board would stop drawing on this one too.
                let elsewhere = (displays.iter())
                    .any(|&h| pci::is_a_device(h) && pci::pci_function_behind(h).is_none());
                let why = match cards[..] {
                    _ if cfg.prometheus => "only pci = pcie has the calls for it",
                    [_, ..] if elsewhere => "there is another display, which is not on PCI",
                    [] => "it is not on PCI",
                    [bdf] => {
                        shared_display = pci::SharedDisplay::new(host, bdf);
                        "firmware has no handle for its card"
                    }
                    // Nothing says which of them the user looks at.
                    _ => "there are several cards with one",
                };
                if shared_display.is_none() {
                    print_line(&format!("display = guest: NOT done, as {why}"));
                }
            }
            if shared_display.is_none() {
                in_use.extend(shown);
                if on_all {
                    in_use.extend(displays);
                }
            }
            let disk = disk.map(pci::pci_function_behind);
            let split = pci::hand_over(
                host,
                &in_use,
                cfg.old_cards,
                cfg.keep_disks,
                shared_display.as_ref().map(|d| d.bdf),
            );
            // Firmware's keyboard is on these. One that the guest did not get after all must
            // not be left with nobody: its driver may be stopped, or half stopped.
            usb.sort_unstable_by_key(|b| (b.bus, b.device, b.function));
            usb.dedup();
            for bdf in usb {
                if split && pci::guest_sees(host, bdf) {
                    continue;
                }
                print_line(&format!(
                    "usb = guest: NOT done for {:02x}:{:02x}.{} -- the host has it",
                    bdf.bus, bdf.device, bdf.function
                ));
                // Left alone if it was kept for something else, such as the disk.
                if !in_use
                    .iter()
                    .any(|&h| pci::pci_function_behind(h) == Some(bdf))
                {
                    pci::take_back(Some(bdf));
                }
            }
            if cfg.guest_ps2 {
                let given = if split {
                    pci::give_ps2(host)
                } else {
                    Err("the guest gets no PCI, and its ports with that")
                };
                print_line(&match given {
                    Ok(()) => format!(
                        "ps2 = guest: ports 0x60 and 0x64 are the guest's, with their interrupts; {}",
                        match ps2.len() {
                            // It may not have started one. If it did, both read the same bytes.
                            0 => String::from("NO firmware driver was found on them"),
                            n => format!("taken from {n} firmware device(s)"),
                        }
                    ),
                    Err(why) => format!("ps2 = guest: NOT done, as {why}"),
                });
            }
            let lost = if !split {
                print_line("PCI: the bus could not be split safely (above) -- guest gets no PCI");
                if guest_disk {
                    pci::take_back(None);
                }
                ecam = None;
                Some("the guest gets no PCI")
            } else {
                match disk {
                    Some(Some(bdf)) if !pci::guest_sees(host, bdf) => {
                        if guest_disk {
                            pci::take_back(Some(bdf));
                        }
                        Some("the guest did not get its controller (above)")
                    }
                    Some(None) => Some("it is not on PCI"),
                    _ => None,
                }
            };
            if let (true, Some(why)) = (guest_disk, lost) {
                print_line(&format!(
                    "disk = guest: NOT done, as {why} -- the host serves the disk"
                ));
                // Firmware may find what is on USB only some time after it has the controller again.
                for wait in 0..=10 {
                    rdb_scan = storage::find_rdb_disk(own_disk.as_deref());
                    if rdb_scan.device.is_some() || disk.is_none() || wait == 10 {
                        break;
                    }
                    boot::stall(core::time::Duration::from_millis(500));
                }
                for line in &rdb_scan.log {
                    print_line(line);
                }
            }
        }
    }

    // The tree the dtboard card generates into (only with the pcibridge it describes).
    let mut dt_blob = vec![0u8; machine_core::fdt::MACHINE_TREE_MAX];

    let mut machine_bus = MachineBus::new(chip_ram, main_rom);
    if let Some(ext) = ext_rom {
        machine_bus = machine_bus.with_ext_rom(ext);
    }
    if let Some(mem) = fast_ram.mem {
        machine_bus = match fast_ram.same_address {
            Some(base) => machine_bus.with_fast_ram_at(mem, base),
            None => machine_bus.with_fast_ram(mem),
        };
    }
    // With a CD the card goes after the bridge's, whose ROM starts the CD's file system
    // (docs/hostblk-protocol.md section 4a).
    let device = rdb_scan.device.as_mut();
    let (first, last) = if cd.is_some() {
        (None, device)
    } else {
        (device, None)
    };
    if last.is_none() && first.is_none() {
        print_line("hostblk: no drive attached");
    }
    let attached = if cfg.disk_writable {
        "hostblk: unit 0 attached (writable, per M68K.CFG)"
    } else {
        "hostblk: unit 0 attached (read-only)"
    };
    if let Some(device) = first {
        // Write-protected: this board has no CLI to opt in the way
        // `machine-hosted --hostblk-writable` does, and the disk here
        // was found by scanning rather than named by the operator, so
        // the safer default carries over unchanged (`docs/storage.md`'s
        // `--hostblk` read-only-by-default reasoning).
        machine_bus = machine_bus.with_hostblk(0, device, !cfg.disk_writable);
        print_line(attached);
    }

    // The pcibridge, in its ROM-carrying pcie personality, on the real ECAM
    // bus. The guest's pcie.library comes out of the
    // card's own board ROM; nothing is installed on the disk for it.
    let has_bridge = ecam.is_some();
    if bridged {
        // The machine's own device tree (docs/devicetree-resource.md), generated from the
        // live map when the guest asks. Before the bridge, as Kickstart starts board ROMs in
        // the order of the boards, and a driver from the bridge's may look for the resource.
        // The firmware's tree (ACPI here) describes the host, not the machine
        // the guest sees, so it is deliberately not passed through.
        machine_bus = machine_bus.with_dtboard(&mut dt_blob, "68040");
        print_line("dtboard: device-tree card attached");
        match ecam.as_mut() {
            Some(host) => {
                use machine_core::pcibridge::Personality;
                let (personality, name) = if cfg.prometheus {
                    (Personality::Prometheus, "prometheus personality")
                } else {
                    (Personality::Pcie, "pcie personality (board ROM)")
                };
                machine_bus = machine_bus.with_pcibridge_personality(host, personality);
                print_line(&format!("pcibridge: {name} attached to the real ECAM bus"));
                if let (Some(shared), Some(bridge)) = (&shared_display, machine_bus.pcibridge_mut())
                {
                    bridge.share_display(shared.bdf);
                }
                if !boot_modules.is_empty() {
                    if personality.has_rom() {
                        machine_bus = machine_bus.with_boot_modules(&boot_modules);
                    } else {
                        print_line(
                            "boot modules: NOT started, as only pci = pcie has the ROM for it",
                        );
                    }
                }
            }
            None => print_line("pcibridge: no ECAM bus found -- guest has no PCI"),
        }
    }
    if let Some(device) = last {
        machine_bus = machine_bus.with_hostblk(0, device, !cfg.disk_writable);
        print_line(attached);
    }
    if let Some(cd) = cd.as_mut() {
        machine_bus = machine_bus.with_hostblk_cd(1, cd);
        print_line("hostblk: unit 1 attached (the CD)");
        if no_drivers || cfg.prometheus || !has_bridge {
            print_line(
                "iso: the Amiga CANNOT use the CD, as its file system is in DRIVERS.ROM, for pci = pcie",
            );
        }
    }

    if cfg.interactive {
        machine_bus = machine_bus.with_input();
        print_line("input: native input card attached");
    }

    // Not in the CI boot, which is the same every time.
    let mut firmware_clock = clock::FirmwareClock;
    if cfg.interactive {
        if TimeSource::now(&mut firmware_clock).is_none() {
            print_line("clock: the firmware has NO date for the Amiga");
        }
        machine_bus = machine_bus.with_clock(&mut firmware_clock);
        print_line("clock: attached");
    }

    // The last board, so that it takes no place from one that was there before it. A guest that gets
    // the display's own card has its driver for that.
    let mut rtg = None;
    if cfg.interactive && !cfg.no_rtgboard && shared_display.is_none() {
        use machine_core::rtgboard::{Catalog, MAX_VRAM};
        match (
            interactive::Display::size(),
            fast_ram::pages(MAX_VRAM, false),
        ) {
            (Some(panel), Some(vram)) => {
                let (w, h) = cfg.rotate.size(panel);
                rtg = Some((Catalog::new(w as u32, h as u32, vram.len()), vram, w, h));
            }
            (None, _) => print_line("rtgboard: NOT attached, as there is no display"),
            (_, None) => print_line("rtgboard: NOT attached, as there is no memory for it"),
        }
    }
    if let Some((catalog, vram, w, h)) = &mut rtg {
        machine_bus = machine_bus.with_rtgboard(vram, catalog);
        print_line(&format!(
            "rtgboard: graphics board attached, for a display of {w}x{h}"
        ));
    }

    let (side, mut second) = second.unzip();
    if let Some(side) = side {
        machine_bus = machine_bus.with_ppc(side);
    }

    let mut bus = Bus::new(machine_bus);

    // SAFETY: single-threaded, and no other CPU is alive.
    let mut cpu = Cpu::new(unsafe { &mut *addr_of_mut!(CPU_STORAGE) });
    if cfg.jit != Jit::Off {
        let started = code::region().and_then(|(region, what)| {
            cpu.start_jit(region, cfg.jit == Jit::Check)?;
            Ok(what)
        });
        print_line(&match started {
            Ok(what) => format!("jit: {:?}, {what}", cfg.jit),
            Err(why) => format!("jit: NOT started, as {why}"),
        });
        if let Some(ppc) = &mut second {
            let started = code::region().and_then(|(region, what)| {
                ppc.start_jit(region)?;
                Ok(what)
            });
            print_line(&match started {
                Ok(what) => format!("ppc: native code, {what}"),
                Err(why) => format!("ppc: NO native code, as {why}"),
            });
        }
    }
    cpu.reset(&mut bus);

    print_line(&format!(
        "reset vector: SSP {:#010x} PC {:#010x} (overlay {})",
        cpu.sp(),
        cpu.pc(),
        if bus.0.overlay() { "mapped" } else { "clear" }
    ));

    let mut guest_line = GuestLine::new("GUEST");
    let mut total_instructions: u64 = 0;
    let outcome = if cfg.interactive {
        run_interactive(
            &mut cpu,
            &mut bus,
            &mut guest_line,
            &mut total_instructions,
            shared_display,
            cfg,
            second,
        )
    } else {
        run_bounded(
            &mut cpu,
            &mut bus,
            &limits,
            &mut guest_line,
            &mut total_instructions,
        )
    };

    guest_line.flush();

    let frames = bus.0.frames();
    let overlay_cleared = !bus.0.overlay();
    let final_pc = cpu.pc();
    let overlay_word = if overlay_cleared {
        "cleared"
    } else {
        "still mapped"
    };

    // A Kickstart run ends with its own marker name, so a grep for the
    // AROS markers CI asserts can never be satisfied by a Kickstart run
    // (or the reverse).
    let marker = if kickstart.is_some() {
        "PHASE1 BOARD-QEMU-Q35-KICKSTART"
    } else {
        "PHASE1 BOARD-QEMU-Q35"
    };
    print_line("");
    match outcome {
        BootOutcome::CleanHalt => print_line(&format!(
            "{marker}: CPU HALTED CLEANLY -- {total_instructions} instructions, {frames} frames, overlay {overlay_word}, final PC {final_pc:#010x}"
        )),
        BootOutcome::LimitReached(which) => print_line(&format!(
            "{marker}: LIMIT REACHED ({which}) -- {total_instructions} instructions, {frames} frames, overlay {overlay_word}, final PC {final_pc:#010x}"
        )),
        BootOutcome::Wedged => print_line(&format!(
            "{marker}: WEDGED -- {total_instructions} instructions, {frames} frames, overlay {overlay_word}, final PC {final_pc:#010x}"
        )),
    }

    if let Some(report) = cpu.jit_report() {
        print_line(&format!("{report}"));
    }

    // After -- never before -- the marker line above: CI polls for and
    // then kills QEMU on an earlier line (`ci-grep-serial.sh`'s doc
    // comment / `.github/workflows/ci.yml`), so any new narration has to
    // land after everything CI already asserts (this project's own past
    // CI race, referenced in the task brief this was written against).
    present_to_gop(&mut bus, cfg.rotate);
}

/// The CI boot: a fixed number of instructions per raster line, as fast as
/// the host can, until something ends it. The same run every time.
fn run_bounded(
    cpu: &mut Cpu,
    bus: &mut Bus,
    limits: &RunLimits,
    guest_line: &mut GuestLine,
    total_instructions: &mut u64,
) -> BootOutcome {
    let mut last_progress_frame: u64 = 0;
    let mut overlay_was_cleared = false;
    let mut last_pc: u32 = cpu.pc();
    let mut same_pc_streak: u64 = 0;
    let mut last_exception: Option<(&'static str, u32)> = None;
    let mut exception_streak: u64 = 0;

    'outer: loop {
        let mut hook_wedge = false;
        let mut hook_limit: Option<&'static str> = None;

        let exit =
            cpu.run(bus, BOOT_RUN_BATCH_CLOCKS, |bus, retired| {
                bus.0.tick(retired.clocks);
                drain_serial(bus, guest_line);

                *total_instructions += u64::from(retired.instructions);
                let pc = retired.ppc;

                // Not with native code, where a call stands for many instructions and does not say where they
                // were. A guest that hangs there ends at the limit of instructions.
                if retired.instructions != 1 {
                    same_pc_streak = 0;
                } else if pc == last_pc {
                    same_pc_streak += 1;
                } else {
                    last_pc = pc;
                    same_pc_streak = 1;
                }
                if same_pc_streak >= limits.tight_loop {
                    print_line(&format!(
                        "wedge: tight loop at PC {pc:#010x} ({same_pc_streak} instructions with no progress)"
                    ));
                    hook_wedge = true;
                    return false;
                }

                let frames = bus.0.frames();
                if !overlay_was_cleared && !bus.0.overlay() {
                    overlay_was_cleared = true;
                    print_line(&format!(
                        "PHASE1 BOARD-QEMU-Q35: overlay cleared (frame {frames}, instr {total_instructions}, PC {:#010x})",
                        retired.pc
                    ));
                }
                if frames >= last_progress_frame + BOOT_PROGRESS_EVERY_FRAMES {
                    last_progress_frame = frames;
                    let interrupts = pci_interrupts(bus);
                    print_line(&format!(
                        "progress: frame {frames}, PC {:#010x}, overlay {}, INTENA {:#06x}, INTREQ {:#06x}{interrupts}",
                        retired.pc,
                        if bus.0.overlay() { "mapped" } else { "clear" },
                        bus.0.chipset.intena,
                        bus.0.chipset.intreq,
                    ));
                }

                if *total_instructions >= limits.max_instructions {
                    hook_limit = Some("max-instructions");
                    return false;
                }
                if frames >= limits.max_frames {
                    hook_limit = Some("max-frames");
                    return false;
                }

                true
            });

        if hook_wedge {
            break 'outer BootOutcome::Wedged;
        }
        if let Some(which) = hook_limit {
            break 'outer BootOutcome::LimitReached(which);
        }

        match exit {
            Exit::Continue => continue 'outer,
            Exit::Stopped => {
                if cpu.all_masked() {
                    break 'outer BootOutcome::CleanHalt;
                }

                let frames = bus.0.frames();
                if frames >= limits.max_frames {
                    break 'outer BootOutcome::LimitReached("max-frames");
                }

                // The machine clock must keep advancing while STOPped --
                // see this function's doc comment and
                // `docs/phase0-findings.md`'s STOP section. Tick in
                // raster-line slices, never one `RUN_BATCH_CYCLES` gulp
                // (see `machine-hosted/src/run.rs`'s comment on why a
                // gulp undercounts VERTBs and CIA timer underflows).
                const STOP_TICK_SLICE: u32 = machine_core::chipset::PAL_COLOUR_CLOCKS_PER_LINE
                    * machine_core::CPU_CLOCKS_PER_COLOUR_CLOCK;
                let mut budget = BOOT_RUN_BATCH_CLOCKS;
                while budget > 0 {
                    bus.0.tick(STOP_TICK_SLICE.min(budget));
                    budget = budget.saturating_sub(STOP_TICK_SLICE);
                    if bus.0.pending_irq_level() != 0 {
                        break;
                    }
                }
                cpu.set_irq(bus.0.pending_irq_level());
                drain_serial(bus, guest_line);

                let frames = bus.0.frames();
                if frames >= last_progress_frame + BOOT_PROGRESS_EVERY_FRAMES {
                    last_progress_frame = frames;
                    let interrupts = pci_interrupts(bus);
                    print_line(&format!(
                        "progress: frame {frames}, PC {:#010x} (stopped), overlay {}, INTENA {:#06x}, INTREQ {:#06x}{interrupts}",
                        cpu.pc(),
                        if bus.0.overlay() { "mapped" } else { "clear" },
                        bus.0.chipset.intena,
                        bus.0.chipset.intreq,
                    ));
                }
                continue 'outer;
            }
            Exit::Trap(trap) => {
                if track_exception(
                    trap.name(),
                    cpu.ppc(),
                    &mut last_exception,
                    &mut exception_streak,
                ) {
                    break 'outer BootOutcome::Wedged;
                }
                cpu.take(bus, trap);
            }
        }
    }
}

/// The machine someone sits in front of: real time, with a display update and an
/// input poll per emulated frame. It is their desktop, so no watchdog of
/// ours ends it: not the limits, and not the exception-storm detector (a
/// program may legitimately take the same trap in a loop, e.g. F-line
/// emulation). Only a clean halt does.
fn run_interactive(
    cpu: &mut Cpu,
    bus: &mut Bus,
    guest_line: &mut GuestLine,
    total_instructions: &mut u64,
    mut shared: Option<pci::SharedDisplay>,
    cfg: &interactive::Config,
    ppc: Option<Ppc<'static>>,
) -> BootOutcome {
    let rotate = cfg.rotate;
    let mut ppc_line = GuestLine::new("PPC");
    let mut display = interactive::Display::open(rotate);
    if let Some(display) = &display {
        print_line(&display.describe());
    }
    let mut input = interactive::Input::open();
    let mut clock = interactive::Clock::new();
    console_beside_picture(display.is_some());
    paced::start(bus, &clock);
    let mut ppc = ppc.map(|ppc| {
        // SAFETY: this function's caller has the machine's memory and the ROM, and what this gives ends with this function.
        let (ppc, how) = unsafe { second::move_there(ppc, bus, &mut clock, !cfg.ppc_in_turns) };
        print_line(&how);
        ppc
    });
    let mut shown_frame = bus.0.frames();
    let mut last_progress_frame: u64 = 0;
    let mut overlay_was_cleared = false;
    let mut last_report: u64 = 0;

    loop {
        let start = interactive::Clock::now();
        let step = paced::step(cpu, bus, ppc.as_mut());
        clock.ran_since(start);
        *total_instructions += u64::from(step.instructions);
        drain_serial(bus, guest_line);
        drain_ppc_log(bus, &mut ppc_line);
        if let Some(at) = ppc.as_mut().and_then(Runs::stuck) {
            print_line(&format!(
                "ppc: STUCK: it sleeps at {at:#010x} though the 68k, at {:#010x}, has rung",
                cpu.pc()
            ));
        }
        match step.exit {
            Exit::Continue => {}
            Exit::Stopped if cpu.all_masked() => {
                console_beside_picture(false);
                return BootOutcome::CleanHalt;
            }
            Exit::Stopped => paced::wait(bus, &mut clock, ppc.as_mut()),
            Exit::Trap(trap) => cpu.take(bus, trap),
        }
        if let Some(shared) = shared.as_mut() {
            pass_display(bus, &mut display, shared, rotate);
        }

        if !overlay_was_cleared && !bus.0.overlay() {
            overlay_was_cleared = true;
            print_line(&format!(
                "PHASE1 BOARD-QEMU-Q35: overlay cleared (frame {}, instr {total_instructions}, PC {:#010x})",
                bus.0.frames(),
                cpu.pc()
            ));
        }
        let frame = bus.0.frames();
        if frame == shown_frame {
            continue;
        }
        shown_frame = frame;
        if let Some(d) = display.as_mut() {
            if CONSOLE_DREW.swap(false, Ordering::Relaxed) {
                d.picture.redraw();
            }
            d.present(&mut bus.0);
        }
        input.poll(&mut bus.0, display.as_ref());
        if frame >= last_progress_frame + BOOT_PROGRESS_EVERY_FRAMES {
            last_progress_frame = frame;
            let interrupts = pci_interrupts(bus);
            print_line(&format!(
                "progress: frame {frame}, PC {:#010x}, instr {total_instructions}, INTENA {:#06x}, INTREQ {:#06x}{interrupts}",
                cpu.pc(),
                bus.0.chipset.intena,
                bus.0.chipset.intreq,
            ));
        }
        if frame >= last_report + JIT_REPORT_EVERY_FRAMES {
            last_report = frame;
            if let Some(report) = cpu.jit_report() {
                print_line(&format!("{report}"));
            }
            if let Some(ppc) = &ppc {
                print_line(&format!("{}", ppc.report()));
            }
        }
    }
}

/// Let go of the display for a driver of the guest's that has claimed it, or have it back. The
/// driver waits for the answer, so nobody else draws when it starts.
fn pass_display(
    bus: &mut Bus,
    display: &mut Option<interactive::Display>,
    shared: &mut pci::SharedDisplay,
    rotate: Turn,
) {
    let request = |bus: &mut Bus| bus.0.pcibridge_mut().and_then(|b| b.display_request());
    let Some(guest) = request(bus) else {
        return;
    };
    let name = format!(
        "{:02x}:{:02x}.{}",
        shared.bdf.bus, shared.bdf.device, shared.bdf.function
    );
    let done = if guest {
        print_line(&format!("display: a driver of the guest's claims {name}"));
        // Its protocol has to be closed before firmware's driver can stop.
        *display = None;
        CONSOLE_QUIET.store(shared.console_draws(), Ordering::Relaxed);
        let given = shared.give();
        if given.is_err() {
            *display = interactive::Display::open(rotate);
            console_beside_picture(display.is_some());
        }
        print_line(&match given {
            Ok(how) => format!("display: {name} is the guest's ({how})"),
            Err(e) => format!("display: {name} is NOT given ({e:?}), the board draws on"),
        });
        given.is_ok()
    } else {
        let back = shared.take_back();
        *display = interactive::Display::open(rotate);
        let set = display.as_mut().map(|d| d.restore());
        console_beside_picture(display.is_some());
        print_line(&match (back, set) {
            (Ok(()), Some(Ok(()))) => format!("display: {name} is the board's again"),
            (back, set) => format!(
                "display: {name} is back, but there may be NO picture (driver {back:?}, mode {set:?})"
            ),
        });
        // The guest's driver is gone, whatever became of the picture.
        true
    };
    if let Some(bridge) = bus.0.pcibridge_mut() {
        bridge.answer_display(done);
    }
}

/// For the log: how many interrupts the guest's PCI functions have sent by message, or by
/// the PC's own lines, if any. And whether the guest has lost its fast RAM.
fn pci_interrupts(bus: &mut Bus) -> alloc::string::String {
    let mut text = alloc::string::String::new();
    if let Some(board) = bus.0.fast_ram_clash() {
        text += &format!(", NO FAST RAM: the board at {board:#x} is in its place");
    }
    if let Some(bridge) = bus.0.pcibridge_mut() {
        for (n, what) in [
            (bridge.messages_seen(), "MSI or MSI-X"),
            (bridge.line_interrupts(), "older cards'"),
        ] {
            if n != 0 {
                text += &format!(", {n} {what} interrupt(s)");
            }
        }
    }
    text
}

/// Render the boot run's final picture and present it through the UEFI
/// Graphics Output Protocol, if one is available. Narrates the outcome
/// over serial (see this function's call site for why that has to happen
/// after the `PHASE1 BOARD-QEMU-Q35:` marker, not before).
///
/// **Uses `blt()`, not a raw framebuffer write.** GOP's `BltBuffer` format
/// (`gop.rs`'s own doc comment: "BGR 24-bit ... with an 8-bit padding") is
/// fixed regardless of the real framebuffer's `PixelFormat`/stride --
/// firmware does the conversion to whatever the hardware actually wants,
/// including the `PixelFormat::BltOnly` case where there is no
/// CPU-writable framebuffer to honour a stride for at all. That sidesteps
/// exactly the red/blue-swap and stride-vs-width mistakes a raw
/// `frame_buffer()` pointer write would risk, at the cost of one extra
/// buffer copy (`Vec<BltPixel>`, freed at the end of this function) --
/// worth it for a single end-of-boot presentation that is not on any hot
/// path.
fn present_to_gop(bus: &mut Bus, rotate: Turn) {
    let handle = match uefi::boot::get_handle_for_protocol::<GraphicsOutput>() {
        Ok(h) => h,
        Err(e) => {
            print_line(&format!(
                "display: no GraphicsOutput protocol handle found ({e:?}) -- skipping display presentation"
            ));
            return;
        }
    };
    let gop: ScopedProtocol<GraphicsOutput> = match uefi::boot::open_protocol_exclusive::<
        GraphicsOutput,
    >(handle)
    {
        Ok(g) => g,
        Err(e) => {
            print_line(&format!(
                    "display: failed to open GraphicsOutput exclusively ({e:?}) -- skipping display presentation"
                ));
            return;
        }
    };

    let mode = gop.current_mode_info();
    let (host_w, host_h) = mode.resolution();
    print_line(&format!(
        "display: GOP mode {}x{}, stride {} px/scanline, format {:?}",
        host_w,
        host_h,
        mode.stride(),
        mode.pixel_format()
    ));

    let mut display = interactive::Display::on(gop, rotate);
    display.present(&mut bus.0);
    match display.panel.failed {
        None => print_line(&format!(
            "display: presented via GOP blt -- host {host_w}x{host_h}, amiga canvas {MAX_WIDTH}x{MAX_HEIGHT} at {}x integer scale",
            display.picture.view().factor()
        )),
        Some(e) => print_line(&format!("display: GOP blt failed ({e:?})")),
    }
}
