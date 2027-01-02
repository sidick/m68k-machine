//! Interactive mode: the board as a machine someone sits in front of,
//! rather than a bounded boot CI reads markers from. Opted into from the
//! ESP (`\M68K.CFG`, [`Config`]); without that file nothing here runs and
//! the board behaves exactly as CI asserts.
//!
//! What it adds to the boot loop in `main.rs`:
//!
//! - **Live display.** Every emulated frame, the chipset display is
//!   rendered from chip RAM ([`MachineBus::chip_ram`]), or taken from the
//!   graphics board while its driver has the display, and blitted to GOP
//!   (`board_cpu::picture`).
//! - **Input.** UEFI's console input (`SimpleTextInput`: PS/2 on q35, a USB
//!   keyboard elsewhere) and pointer protocols (`AbsolutePointer`, e.g. a
//!   QEMU `usb-tablet`, preferred; else `SimplePointer`, e.g. `usb-mouse`)
//!   are polled once per frame and fed to the native `input` card --
//!   positions as absolute screen pixels, the card's own contract
//!   (`docs/input-protocol.md` §3).
//! - **Real time.** Device time follows the host's clock and the CPU runs as
//!   fast as the host can (`board_cpu::paced`, ADR 0006's wall-clock-paced
//!   model), where the CI boot counts both in instructions.
//!
//! UEFI gives keys as press-only strokes (no release), so each is sent to
//! the guest as a press immediately followed by its release.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
#[cfg(target_arch = "x86_64")]
use core::time::Duration;

use board_cpu::config;
use board_cpu::paced::Host;
use board_cpu::picture::{self, Buffers, Panel, Picture, Rect, Turn};
use machine_core::display::{MAX_HEIGHT, MAX_WIDTH};
use machine_core::input::button;
use machine_core::iso::{find_kickstart, Found, KICKSTART_SIZE};
use machine_core::render::DisplayLayout;
use machine_core::MachineBus;
use uefi::boot::{self, OpenProtocolAttributes, OpenProtocolParams, ScopedProtocol};
use uefi::proto::console::gop::{BltOp, BltPixel, BltRegion, GraphicsOutput};
use uefi::proto::console::pointer::{AbsolutePointer, Pointer};
use uefi::proto::console::text::{Key, ScanCode};
use uefi::proto::media::file::{File, FileAttribute, FileInfo, FileMode, RegularFile};

use super::print_line;
use super::sleep::{Nap, Sleeper};
use super::virtio_input::{Event as VirtioEvent, VirtioInput};

/// What `\M68K.CFG` asked for. One `key = value` per line, `#` comments.
#[derive(Default)]
pub struct Config {
    /// `interactive = yes`: run unbounded with live display and input.
    pub interactive: bool,
    /// `disk = writable`: attach the found RDB disk writable (default
    /// read-only, as for the CI boot: `main.rs`'s hostblk comment).
    pub disk_writable: bool,
    /// `interrupts = lines`: take every PCI card for one from before PCI 2.3, which
    /// interrupts by a line only the PC itself sees (`pic.rs`). For testing that, as
    /// QEMU has no card so old.
    pub old_cards: bool,
    /// `pci = prometheus`: show the PCI bus to `LIBS:prometheus.library`, and not to
    /// the board ROM's `pcie.library`, the default (`pci = pcie`). One bridge takes one
    /// of them (docs/pcie-library.md section 9).
    pub prometheus: bool,
    /// `fast_ram = board`: fast RAM is a Zorro board where Kickstart puts it, and not at its
    /// own address in the PC (`docs/pcie-library.md` §15).
    pub ram_board: bool,
    /// `disk = guest`: the host serves no disk (`hostblk`) and keeps none for itself. The
    /// guest has the controllers, and boots with a driver of its own from `modules`.
    pub guest_disk: bool,
    /// `disk_from = own`: look for the Amiga's disk only on the one the board was started
    /// from, and leave all others alone. `any`, the default, takes a whole disk first.
    pub own_disk: bool,
    /// `internal_disks = no`: the controllers of the disks inside the computer are not the guest's,
    /// and the host looks at no disk but the one the board was started from.
    pub keep_disks: bool,
    /// `usb = guest`: a USB controller (xHCI) that the host uses for nothing but keyboards and
    /// pointers is the guest's, for a USB stack of its own (docs/usb.md).
    pub guest_usb: bool,
    /// `ps2 = guest`: the PC's PS/2 keyboard and mouse are the guest's, for a driver of its
    /// own (docs/ps2.md).
    pub guest_ps2: bool,
    /// `display = guest`: the guest sees the card that the board draws on, and a driver of its
    /// own may claim it. The board then stops drawing (docs/pcie-library.md §14.8).
    pub guest_display: bool,
    /// `rtgboard = no`: the guest does not get the graphics board (docs/rtgboard-protocol.md),
    /// whose picture this board shows in place of the chipset's.
    pub no_rtgboard: bool,
    /// `rotate = 90`, `180` or `270`: the picture is turned clockwise, for a panel that is mounted
    /// on its side.
    pub rotate: Turn,
    /// `jit = on`, `off`, `auto` or `check`: native code for the guest's hot code (docs/jit-plan.md).
    pub jit: config::Jit,
    /// `ppc = yes`: a PowerPC beside the 68k, with both halves of its library: its ROM ([`config::PPC_ROM`]), and the
    /// module for the 68k.
    pub ppc: Option<(Vec<u8>, Vec<u8>)>,
    /// `ppc_thread = no`: it takes turns with the 68k, also if the computer has a second processor for it (docs/smp-plan.md).
    pub ppc_in_turns: bool,
    /// `module = \SATA.DEVICE`, once for each: 68k drivers on the ESP, name and contents,
    /// that the PCI bridge's ROM starts before DOS (docs/boot-modules.md). Those of the set
    /// `\DRIVERS.ROM` come first, if it is there; `drivers = no` leaves it alone.
    pub modules: Vec<(String, Vec<u8>)>,
    /// One that was asked for could not be read.
    pub module_missing: bool,
    /// `iso = NAME`: the image of a CD on the ESP. [`config::ISO`] without that line,
    /// `None` with `iso = no`.
    pub iso: Option<String>,
    /// The last one named, also with `iso = no` after it: the Kickstart can still come from it.
    pub cd: String,
}

impl Config {
    /// What else `internal_disks = no` needs. The host looks at no disk but its own, whatever
    /// `disk_from` says. And only interactive mode shares out the PCI bus; without it the board's
    /// self-check would even start a SATA controller.
    fn protect(&mut self) {
        self.keep_disks = true;
        self.own_disk = true;
        if !self.interactive {
            print_line("M68K.CFG: interactive = yes, as internal_disks = no needs it");
            self.interactive = true;
        }
    }

    pub fn load() -> Config {
        use uefi::fs::FileSystem;
        let mut cfg = Config::default();
        let Ok(sfs) = boot::get_image_file_system(boot::image_handle()) else {
            return cfg;
        };
        let mut fs = FileSystem::new(sfs);
        let path = uefi::cstr16!("\\M68K.CFG");
        match fs.try_exists(path) {
            Ok(true) => {}
            Ok(false) => return cfg, // absent: the normal (CI) case
            Err(e) => {
                print_line(&alloc::format!(
                    "M68K.CFG: cannot look for it ({e:?}) -- defaults"
                ));
                return cfg;
            }
        }
        let bytes = match fs.read(path) {
            Ok(b) => b,
            Err(e) => {
                print_line(&alloc::format!("M68K.CFG: unreadable ({e:?})"));
                cfg.protect(); // it may ask for that
                return cfg;
            }
        };
        cfg.keep_disks = !config::internal_disks(&bytes);
        if !config::is_text(&bytes) {
            print_line("M68K.CFG: NOT used, as it is no plain text");
            if cfg.keep_disks {
                cfg.protect();
            }
            return cfg;
        }
        let (mut use_set, mut ppc) = (true, false);
        cfg.iso = Some(String::from(config::ISO));
        cfg.cd = String::from(config::ISO);
        for (k, v) in config::settings(&bytes) {
            let v = v.to_ascii_lowercase();
            let flag = config::flag(&v);
            match (k, v.as_str(), flag) {
                ("interactive", _, Some(f)) => cfg.interactive = f,
                ("disk", "writable" | "rw", _) => {
                    (cfg.disk_writable, cfg.guest_disk) = (true, false);
                }
                ("disk", "guest", _) => cfg.guest_disk = true,
                ("module", path, _) => cfg.add_module(&mut fs, path, false),
                ("drivers", _, Some(f)) => use_set = f,
                ("ppc", _, Some(f)) => ppc = f,
                ("ppc_thread", _, Some(f)) => cfg.ppc_in_turns = !f,
                ("iso", name, _) => {
                    cfg.iso = config::iso(name).map(String::from);
                    if let Some(name) = &cfg.iso {
                        cfg.cd = name.clone();
                    }
                }
                ("disk", "read-only" | "readonly" | "ro", _) => {
                    (cfg.disk_writable, cfg.guest_disk) = (false, false);
                }
                // Read above, by a rule of its own.
                ("internal_disks", _, Some(_)) => {}
                ("internal_disks", ..) => print_line(&alloc::format!(
                    "M68K.CFG: {k} = {v:?} not understood -- taken for no"
                )),
                ("disk_from", "own", _) => cfg.own_disk = true,
                ("disk_from", "any", _) => cfg.own_disk = false,
                ("usb", "guest", _) => cfg.guest_usb = true,
                ("usb", "host", _) => cfg.guest_usb = false,
                ("ps2", "guest", _) => cfg.guest_ps2 = true,
                ("ps2", "host", _) => cfg.guest_ps2 = false,
                ("display", "guest", _) => cfg.guest_display = true,
                ("display", "host", _) => cfg.guest_display = false,
                ("rtgboard", _, Some(f)) => cfg.no_rtgboard = !f,
                ("rotate", degrees, _) if Turn::from_degrees(degrees).is_some() => {
                    cfg.rotate = Turn::from_degrees(degrees).unwrap_or_default();
                }
                ("jit", word, _) if config::Jit::from_word(word).is_some() => {
                    cfg.jit = config::Jit::from_word(word).unwrap_or_default();
                }
                ("interrupts", "lines", _) => cfg.old_cards = true,
                ("interrupts", "best", _) => cfg.old_cards = false,
                ("pci", "prometheus", _) => cfg.prometheus = true,
                ("pci", "pcie", _) => cfg.prometheus = false,
                ("fast_ram", "board", _) => cfg.ram_board = true,
                ("fast_ram", "same" | "same-address", _) => cfg.ram_board = false,
                (
                    "interactive" | "disk" | "disk_from" | "drivers" | "usb" | "ps2" | "display"
                    | "rtgboard" | "rotate" | "jit" | "ppc" | "ppc_thread" | "interrupts" | "pci"
                    | "fast_ram",
                    _,
                    _,
                ) => print_line(&alloc::format!(
                    "M68K.CFG: {k} = {v:?} not understood -- ignored"
                )),
                _ => print_line(&alloc::format!("M68K.CFG: unknown key {k:?} ignored")),
            }
        }
        if cfg.keep_disks {
            cfg.protect();
        }
        // Without the hand-over of interactive mode, firmware drives the same hardware.
        if !cfg.interactive && (cfg.guest_disk || !cfg.modules.is_empty()) {
            print_line("M68K.CFG: disk = guest and module need interactive = yes -- ignored");
            cfg.guest_disk = false;
            cfg.modules.clear();
        }
        if !cfg.interactive {
            cfg.iso = None;
        }
        if cfg.interactive && !cfg.prometheus && use_set {
            match fs.try_exists(uefi::cstr16!("\\DRIVERS.ROM")) {
                Ok(false) => {}
                // What the configuration names comes after the set, or in place of its own.
                _ => {
                    let named = core::mem::take(&mut cfg.modules);
                    cfg.add_module(&mut fs, "\\DRIVERS.ROM", true);
                    for module in named {
                        cfg.put_module(module);
                    }
                }
            }
        }
        if ppc {
            if let Err(why) = cfg.load_ppc(&mut fs) {
                print_line(&alloc::format!("M68K.CFG: ppc = yes: NOT done, as {why}"));
            }
        }
        print_line(&alloc::format!(
            "M68K.CFG: interactive {}, disk {}{}{}{}{}{}{}{}{}{}{}",
            cfg.interactive,
            if cfg.guest_disk {
                "the guest's own"
            } else if cfg.disk_writable {
                "writable"
            } else {
                "read-only"
            },
            if cfg.own_disk {
                ", only from the disk the board was started from"
            } else {
                ""
            },
            if cfg.keep_disks {
                ", internal disks kept from the guest"
            } else {
                ""
            },
            if cfg.guest_usb {
                ", USB the guest's own"
            } else {
                ""
            },
            if cfg.guest_ps2 {
                ", PS/2 the guest's own"
            } else {
                ""
            },
            if cfg.guest_display {
                ", the display the guest's once it wants it"
            } else {
                ""
            },
            if cfg.no_rtgboard {
                ", no graphics board"
            } else {
                ""
            },
            match cfg.rotate {
                Turn::None => "",
                Turn::Quarter => ", the picture turned by 90 degrees",
                Turn::Half => ", the picture turned by 180 degrees",
                Turn::ThreeQuarters => ", the picture turned by 270 degrees",
            },
            if cfg.old_cards {
                ", every PCI card taken for an old one"
            } else {
                ""
            },
            if cfg.prometheus {
                ", PCI for prometheus.library"
            } else {
                ""
            },
            if cfg.ram_board {
                ", fast RAM as a Zorro board"
            } else {
                ""
            }
        ));
        cfg
    }

    /// Both halves of the PowerPC's library, or neither.
    fn load_ppc(&mut self, fs: &mut uefi::fs::FileSystem) -> Result<(), String> {
        if !config::PPC_POSSIBLE {
            return Err(String::from("it needs the board's other CPU core, m68k-vp"));
        }
        if !self.interactive || self.prometheus {
            return Err(String::from("it needs interactive = yes and pci = pcie"));
        }
        let mut read = |name| {
            read_module(fs, &alloc::format!("\\{name}"))
                .map_err(|why| alloc::format!("\\{name} cannot be read: {why}"))
        };
        let (rom, library) = (read(config::PPC_ROM)?.1, read(config::PPC_LIBRARY)?.1);
        print_line(&alloc::format!(
            "M68K.CFG: ppc = yes: a ROM of {} bytes, and the 68k's library of {}",
            rom.len(),
            library.len()
        ));
        self.ppc = Some((rom, library));
        Ok(())
    }

    /// A driver, or a set of them. With `set` it has to be one: an empty file is no driver.
    fn add_module(&mut self, fs: &mut uefi::fs::FileSystem, path: &str, set: bool) {
        use machine_core::bootmod;
        let why = match read_module(fs, path) {
            Ok((name, data)) if !set && !bootmod::is_set(&data) => {
                let size = data.len();
                print_line(&alloc::format!("M68K.CFG: module {path:?}: {size} bytes"));
                return self.put_module((name, data));
            }
            Ok((_, data)) => match bootmod::files(&data) {
                Some(files) => {
                    let mut count = 0;
                    for (name, data) in files {
                        self.put_module((String::from(name), data.to_vec()));
                        count += 1;
                    }
                    let size = data.len();
                    print_line(&alloc::format!(
                        "M68K.CFG: {path:?}: a set of {count} modules, {size} bytes"
                    ));
                    return;
                }
                None => String::from("it is a damaged set"),
            },
            Err(why) => why,
        };
        print_line(&alloc::format!(
            "M68K.CFG: module {path:?} NOT loaded: {why}"
        ));
        self.module_missing = true;
    }

    /// The later of two with one name takes the place of the earlier.
    fn put_module(&mut self, module: (String, Vec<u8>)) {
        match (self.modules.iter_mut()).find(|m| m.0.eq_ignore_ascii_case(&module.0)) {
            Some(old) => *old = module,
            None => self.modules.push(module),
        }
    }
}

/// The CD's image that the settings name, in memory: the disk it is on may be the guest's later.
/// Straight into pages of its own, as it is big.
pub fn load_iso(cfg: &Config) -> Option<&'static [u8]> {
    let name = cfg.iso.as_deref()?;
    match read_iso(name) {
        Ok(Some(data)) => {
            print_line(&alloc::format!(
                "iso: {name}: a CD of {} MB",
                data.len() >> 20
            ));
            Some(data)
        }
        // Nobody asked for it.
        Ok(None) if name == config::ISO => None,
        Ok(None) => {
            print_line(&alloc::format!("iso: {name}: NOT there"));
            None
        }
        Err(why) => {
            print_line(&alloc::format!("iso: {name}: NOT used, as {why}"));
            None
        }
    }
}

fn says(what: &str, e: uefi::Error) -> String {
    alloc::format!("{what} ({:?})", e.status())
}

/// Do something with a file on the ESP and its size. `None` if it is not there.
fn with_file<T>(
    name: &str,
    then: impl FnOnce(RegularFile, usize) -> Result<T, String>,
) -> Result<Option<T>, String> {
    use uefi::Status;
    let path = uefi::CString16::try_from(name.replace('/', "\\").as_str())
        .map_err(|e| alloc::format!("that is no file name ({e:?})"))?;
    let mut sfs = boot::get_image_file_system(boot::image_handle())
        .map_err(|e| says("the volume cannot be opened", e))?;
    let mut root = sfs
        .open_volume()
        .map_err(|e| says("the volume cannot be opened", e))?;
    let file = match root.open(&path, FileMode::Read, FileAttribute::empty()) {
        Ok(file) => file,
        Err(e) if e.status() == Status::NOT_FOUND => return Ok(None),
        Err(e) => return Err(says("it cannot be opened", e)),
    };
    let mut file = file
        .into_regular_file()
        .ok_or_else(|| String::from("it is a directory"))?;
    let info = file
        .get_boxed_info::<FileInfo>()
        .map_err(|e| says("its size cannot be read", e))?;
    let size = info.file_size() as usize;
    if size == 0 {
        return Err(String::from("it is empty"));
    }
    then(file, size).map(Some)
}

fn read_iso(name: &str) -> Result<Option<&'static [u8]>, String> {
    with_file(name, |file, size| read_whole_iso(name, file, size))
}

fn read_whole_iso(name: &str, mut file: RegularFile, size: usize) -> Result<&'static [u8], String> {
    print_line(&alloc::format!("iso: {name}: reading {} MB...", size >> 20));
    let mem = super::fast_ram::pages(size, false)
        .ok_or_else(|| alloc::format!("there is no room for its {} MB", size >> 20))?;
    let mem = &mut mem[..size];
    let mut at = 0;
    while at < size {
        // Some firmware fails with much at once.
        let end = size.min(at + (1 << 20));
        match file.read(&mut mem[at..end]) {
            Ok(0) => return Err(String::from("it ends too early")),
            Ok(n) => at += n,
            Err(e) => return Err(says("it cannot be read", e)),
        }
    }
    match machine_core::block::MemoryCd::new(mem) {
        Some(cd) => {
            if cd.is_cut_off() {
                print_line(&alloc::format!(
                    "iso: {name}: NOT complete, so files on the CD cannot be read"
                ));
            }
            Ok(mem)
        }
        None => Err(String::from("it is no image of a CD (ISO 9660)")),
    }
}

/// The Kickstart on the CD, for a user who has put only that on the stick. With `iso = no` too,
/// which is only about starting from the CD. Only the CD's directories and that file are read.
/// It is written beside the CD as `KICKSTART.ROM`, so that the CD can go once AmigaOS is installed.
pub fn kickstart_from_iso(cfg: &Config) -> Option<Vec<u8>> {
    if !cfg.interactive {
        return None;
    }
    let name = cfg.cd.as_str();
    let (found, rom) = match find_on_iso(name) {
        Ok(Some(found)) => found,
        Ok(None) => {
            if name != config::ISO {
                print_line(&alloc::format!("iso: {name}: NOT there"));
            }
            return None;
        }
        Err(why) => {
            print_line(&alloc::format!(
                "iso: {name}: NO Kickstart from it, as {why}"
            ));
            return None;
        }
    };
    print_line(&alloc::format!(
        "Kickstart: {}.{} from {name}, where it is {}",
        found.rev.0,
        found.rev.1,
        found.name()
    ));
    print_line(&match keep_kickstart(&rom) {
        Ok(()) => String::from("Kickstart: written to \\KICKSTART.ROM for the next starts"),
        Err(why) => alloc::format!(
            "Kickstart: NOT written to \\KICKSTART.ROM, as {why} -- it comes from {name} each time"
        ),
    });
    Some(rom)
}

/// Say so if the CD has another Kickstart than the one that is used.
pub fn compare_kickstart(cfg: &Config, used: &[u8]) {
    let name = cfg.cd.as_str();
    if !cfg.interactive {
        return;
    }
    let (Ok(Some((found, _))), Some(own)) = (find_on_iso(name), machine_core::rom::identify(used))
    else {
        return;
    };
    if found.rev != own.rev {
        print_line(&alloc::format!(
            "Kickstart: \\KICKSTART.ROM is {}.{}, and the one on {name} {}.{}: remove the file to use that",
            own.rev.0, own.rev.1, found.rev.0, found.rev.1
        ));
    }
}

fn find_on_iso(name: &str) -> Result<Option<(Found, Vec<u8>)>, String> {
    with_file(name, |mut file, size| {
        let mut rom = alloc::vec![0; KICKSTART_SIZE];
        let read = |at: u64, buf: &mut [u8]| {
            // UEFI takes a position past the end, and the highest number for the end itself.
            if at >= size as u64 || file.set_position(at).is_err() {
                return false;
            }
            let mut done = 0;
            while done < buf.len() {
                match file.read(&mut buf[done..]) {
                    Ok(n) if n > 0 => done += n,
                    _ => return false,
                }
            }
            true
        };
        let whole = (&mut rom[..]).try_into().expect("it has that size");
        let found = find_kickstart(read, whole)?;
        Ok((found, rom))
    })
}

/// Written and read again, as a stick can be full or worse. What is wrong is not left there. The
/// ROM's header comes last: a file that was cut off by a reset has none, and is not taken for a
/// Kickstart.
fn keep_kickstart(rom: &[u8]) -> Result<(), String> {
    let mut sfs = boot::get_image_file_system(boot::image_handle())
        .map_err(|e| says("the volume cannot be opened", e))?;
    let mut root = sfs
        .open_volume()
        .map_err(|e| says("the volume cannot be opened", e))?;
    let path = uefi::cstr16!("\\KICKSTART.ROM");
    // The user's own, if it is one that could not be read, stays.
    if !matches!(root.open(path, FileMode::Read, FileAttribute::empty()),
        Err(e) if e.status() == uefi::Status::NOT_FOUND)
    {
        return Err(String::from("a file is there that is of no use: remove it"));
    }
    let mut file = root
        .open(path, FileMode::CreateReadWrite, FileAttribute::empty())
        .map_err(|e| says("the file cannot be made", e))?
        .into_regular_file()
        .ok_or("that is a directory")?;
    let written = (|| {
        let (header, body) = rom.split_at(512);
        for (at, data) in [(0, &[0; 512][..]), (512, body), (0, header)] {
            file.set_position(at)
                .map_err(|e| says("it cannot be written", e))?;
            file.write(data)
                .map_err(|e| says("it cannot be written", e.to_err_without_payload()))?;
            file.flush().map_err(|e| says("it cannot be written", e))?;
        }
        file.set_position(0)
            .map_err(|e| says("it cannot be read again", e))?;
        let mut again = alloc::vec![0; rom.len()];
        let n = file
            .read(&mut again)
            .map_err(|e| says("it cannot be read again", e.to_err_without_payload()))?;
        if n == rom.len() && again == rom {
            Ok(())
        } else {
            Err(String::from("it was not the same when read again"))
        }
    })();
    if written.is_err() && file.delete().is_err() {
        print_line("Kickstart: a bad \\KICKSTART.ROM is left there: REMOVE IT");
    }
    written
}

fn read_module(fs: &mut uefi::fs::FileSystem, path: &str) -> Result<(String, Vec<u8>), String> {
    let name = path.rsplit(['\\', '/']).next().unwrap_or(path);
    let path = uefi::CString16::try_from(path.replace('/', "\\").as_str())
        .map_err(|e| alloc::format!("not a file name ({e:?})"))?;
    let data = fs
        .read(path.as_ref())
        .map_err(|e| alloc::format!("{e:?}"))?;
    Ok((String::from(name), data))
}

// ---- time ---------------------------------------------------------------

/// A free-running counter and its rate: the TSC (calibrated against
/// `Stall`) on x86, the generic timer's virtual count on aarch64.
pub struct Clock {
    hz: u64,
    sleeper: Option<Sleeper>,
    /// Who else may end a wait: the second processor.
    other: Option<&'static Nap>,
}

impl Clock {
    #[cfg(target_arch = "x86_64")]
    fn count() -> u64 {
        // SAFETY: `rdtsc` has no preconditions.
        unsafe { core::arch::x86_64::_rdtsc() }
    }

    #[cfg(target_arch = "aarch64")]
    fn count() -> u64 {
        let v: u64;
        // SAFETY: reading the virtual count is permitted at EL1/EL2 under
        // UEFI.
        unsafe { core::arch::asm!("mrs {}, cntvct_el0", out(reg) v) };
        v
    }

    /// Its counts a second.
    pub fn rate() -> u64 {
        #[cfg(target_arch = "aarch64")]
        {
            let f: u64;
            // SAFETY: as for `count`.
            unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) f) };
            f
        }
        #[cfg(target_arch = "x86_64")]
        {
            let t0 = Self::count();
            boot::stall(Duration::from_millis(20));
            (Self::count() - t0) * 50
        }
    }

    pub fn new() -> Clock {
        let hz = Self::rate();
        let sleeper = match Sleeper::new(Self::count, hz) {
            Ok((sleeper, trial)) => {
                print_line(&alloc::format!(
                    "interactive: idle halts the processor (firmware's tick was {} us, wakes {} us late, costs {}%)",
                    trial.tick_us, trial.late_us, trial.cost
                ));
                Some(sleeper)
            }
            Err(why) => {
                print_line(&alloc::format!("interactive: idle spins, as {why}"));
                None
            }
        };
        Clock {
            hz,
            sleeper,
            other: None,
        }
    }

    /// The second processor ends a wait too, from now on.
    #[cfg(target_arch = "x86_64")]
    pub fn listen(&mut self, other: &'static Nap) {
        self.other = Some(other);
    }

    /// The guest has run since the clock was at `start`.
    pub fn ran_since(&mut self, start: u64) {
        self.ran(Self::count().saturating_sub(start));
    }
}

impl Host for Clock {
    fn now() -> u64 {
        Self::count()
    }

    fn hz(&self) -> u64 {
        self.hz
    }

    fn wait_until(&mut self, deadline: u64) {
        if let Some(sleeper) = &mut self.sleeper {
            return sleeper.sleep(deadline, self.other);
        }
        while Self::count() < deadline && !self.other.is_some_and(Nap::take) {
            core::hint::spin_loop();
        }
    }

    fn ran(&mut self, time: u64) {
        if let Some(sleeper) = &mut self.sleeper {
            sleeper.ran(time);
        }
    }
}

// ---- display ------------------------------------------------------------

/// What GOP draws on.
pub struct Gop {
    gop: ScopedProtocol<GraphicsOutput>,
    size: (usize, usize),
    pub failed: Option<uefi::Status>,
}

impl Gop {
    pub fn new(gop: ScopedProtocol<GraphicsOutput>) -> Gop {
        let size = gop.current_mode_info().resolution();
        Gop {
            gop,
            size,
            failed: None,
        }
    }

    fn blt(&mut self, op: BltOp) {
        if let Err(e) = self.gop.blt(op) {
            self.failed = Some(e.status());
        }
    }
}

/// `blt()`, not the framebuffer itself: firmware knows how its pixels are, and there need be none.
impl Panel for Gop {
    type Pixel = BltPixel;

    fn blank(&mut self, rect: Rect) {
        if rect.w != 0 && rect.h != 0 {
            self.blt(BltOp::VideoFill {
                color: BltPixel::new(0, 0, 0),
                dest: (rect.x, rect.y),
                dims: (rect.w, rect.h),
            });
        }
    }

    fn put(&mut self, rect: Rect, pixels: &[BltPixel]) {
        self.blt(BltOp::BufferToVideo {
            buffer: pixels,
            src: BltRegion::Full,
            dest: (rect.x, rect.y),
            dims: (rect.w, rect.h),
        });
    }
}

pub struct Display {
    pub panel: Gop,
    pub picture: Picture,
    canvas: Vec<u32>,
    rows: Vec<u32>,
    out: Vec<BltPixel>,
}

impl Display {
    /// The GOP handle [`Self::open`] presents on: in interactive mode the
    /// PCI function behind it stays the host's (`pci::hand_over`).
    pub fn handle() -> Option<uefi::Handle> {
        boot::get_handle_for_protocol::<GraphicsOutput>().ok()
    }

    /// The panel's size, without taking it from firmware's console.
    pub fn size() -> Option<(usize, usize)> {
        let params = OpenProtocolParams {
            handle: Self::handle()?,
            agent: boot::image_handle(),
            controller: None,
        };
        // SAFETY: only asked for its mode, while nobody changes that.
        let gop = unsafe {
            boot::open_protocol::<GraphicsOutput>(params, OpenProtocolAttributes::GetProtocol)
        };
        Some(gop.ok()?.current_mode_info().resolution())
    }

    pub fn open(rotate: Turn) -> Option<Display> {
        let gop = boot::open_protocol_exclusive::<GraphicsOutput>(Self::handle()?).ok()?;
        Some(Self::on(gop, rotate))
    }

    pub fn on(gop: ScopedProtocol<GraphicsOutput>, rotate: Turn) -> Display {
        let panel = Gop::new(gop);
        let strip = picture::strip_size(panel.size);
        Display {
            picture: Picture::new(panel.size, rotate),
            canvas: vec![0; picture::CANVAS],
            rows: vec![0; strip],
            out: vec![BltPixel::new(0, 0, 0); strip],
            panel,
        }
    }

    /// Set the display's mode again after another driver has had the card, which may have
    /// left it in any other.
    pub fn restore(&mut self) -> uefi::Result {
        let gop = &mut self.panel.gop;
        let current = gop.current_mode_info();
        let mode = gop
            .modes()
            .find(|m| {
                let info = m.info();
                info.resolution() == current.resolution()
                    && info.pixel_format() == current.pixel_format()
            })
            .ok_or(uefi::Status::NOT_FOUND)?;
        gop.set_mode(&mode)
    }

    pub fn present(&mut self, bus: &mut MachineBus) {
        let mut buffers = Buffers {
            canvas: &mut self.canvas,
            rows: &mut self.rows,
            out: &mut self.out,
        };
        if self.picture.show(bus, &mut self.panel, &mut buffers) {
            print_line(&self.describe());
        }
    }

    /// What is on the panel, for the log.
    pub fn describe(&self) -> String {
        let (w, h) = self.panel.size;
        let factor = self.picture.view().factor();
        match self.picture.board() {
            Some((bw, bh)) => {
                alloc::format!(
                    "interactive: display {w}x{h}, graphics board {bw}x{bh} at {factor}x"
                )
            }
            None => alloc::format!(
                "interactive: display {w}x{h}, canvas {MAX_WIDTH}x{MAX_HEIGHT} at {factor}x"
            ),
        }
    }
}

// ---- input --------------------------------------------------------------

/// A tablet's position in pixels of the guest's screen, unless it is beside that, and as a fraction.
type Mapped = (Option<(i32, i32)>, (u16, u16));

enum PointerDev {
    Absolute(ScopedProtocol<AbsolutePointer>),
    Relative(ScopedProtocol<Pointer>),
}

pub struct Input {
    /// Every pointer the firmware publishes, opened shared: EDK2's console
    /// splitter publishes its own aggregate handle beside the real device,
    /// and which one carries the events varies, so all are polled.
    pointers: Vec<PointerDev>,
    /// virtio-input devices (`virtio_input.rs`): the pointer and keyboard
    /// path that works on QEMU's EDK2 builds, which publish no USB pointer.
    virtio: Vec<VirtioInput>,
    pending: Vec<VirtioEvent>,
    x: i32,
    y: i32,
    /// The size of the screen that `x` and `y` are on.
    space: (i32, i32),
    buttons: [bool; 2],
    /// Whether the first pointer/key event has been narrated (once each,
    /// so a silent device is told apart from a working one on serial).
    seen_pointer: bool,
    /// The display fraction last pushed, so a reading off the chipset
    /// canvas is pushed only when it moved the pointer.
    last_frac: Option<(u16, u16)>,
    seen_key: bool,
}

/// A tablet reading `n` in `0..=range` scaled to `0..=size`: one formula
/// for the pixel mapping and the display fraction, in u128 because the
/// firmware's range is any u64.
fn scale_reading(n: u64, size: u128, range: u64) -> u128 {
    u128::from(n.min(range)) * size / u128::from(range.max(1))
}

/// The guest screen's pixel size, from the mode of the screen being shown
/// (`DisplayLayout::screen_mode`): the space absolute positions are in.
/// Not `bus.chipset.bplcon0`, which is only what the CPU last wrote, while
/// an OS screen sets its mode through its copper list -- reading it mapped
/// a hires Workbench's pointer at half its X.
fn screen_size(layout: &DisplayLayout) -> (i32, i32) {
    let m = layout.screen_mode();
    (
        if m.hires { 640 } else { 320 },
        if m.lace { 512 } else { 256 },
    )
}

/// UEFI special keys -> Amiga raw key codes (NDK `devices/rawkeycodes.h`
/// values; the ones with no Amiga key are dropped).
fn rawkey_for_scan(scan: ScanCode) -> Option<u8> {
    Some(match scan {
        ScanCode::UP => 0x4C,
        ScanCode::DOWN => 0x4D,
        ScanCode::RIGHT => 0x4E,
        ScanCode::LEFT => 0x4F,
        ScanCode::ESCAPE => 0x45,
        ScanCode::DELETE => 0x46,
        ScanCode::FUNCTION_1 => 0x50,
        ScanCode::FUNCTION_2 => 0x51,
        ScanCode::FUNCTION_3 => 0x52,
        ScanCode::FUNCTION_4 => 0x53,
        ScanCode::FUNCTION_5 => 0x54,
        ScanCode::FUNCTION_6 => 0x55,
        ScanCode::FUNCTION_7 => 0x56,
        ScanCode::FUNCTION_8 => 0x57,
        ScanCode::FUNCTION_9 => 0x58,
        ScanCode::FUNCTION_10 => 0x59,
        ScanCode::FUNCTION_11 => 0x5F, // Help
        _ => return None,
    })
}

/// Control characters that are keys on the Amiga, not characters.
fn rawkey_for_control(c: u16) -> Option<u8> {
    match c {
        0x0D => Some(0x44), // Return
        0x08 => Some(0x41), // Backspace
        0x09 => Some(0x42), // Tab
        0x1B => Some(0x45), // Esc
        _ => None,
    }
}

impl Input {
    pub fn open() -> Input {
        // UEFI's own pointers are polled in case a firmware build has a
        // working one; on QEMU's EDK2 only the console splitter's empty
        // aggregate exists (connecting every controller does not change
        // that -- tried), and virtio-input below is what actually works.
        // Nothing here connects drivers: that could rebind Block I/O under
        // the disk hostblk holds, or bind firmware to the virtio devices
        // this board programs.
        let mut pointers = Vec::new();
        // SAFETY (both opens): `GetProtocol` access only polls state; the
        // firmware's own consumers of the device are left connected.
        let shared = |handle| OpenProtocolParams {
            handle,
            agent: boot::image_handle(),
            controller: None,
        };
        if let Ok(hs) = boot::find_handles::<AbsolutePointer>() {
            for h in hs {
                if let Ok(p) = unsafe {
                    boot::open_protocol::<AbsolutePointer>(
                        shared(h),
                        OpenProtocolAttributes::GetProtocol,
                    )
                } {
                    pointers.push(PointerDev::Absolute(p));
                }
            }
        }
        if let Ok(hs) = boot::find_handles::<Pointer>() {
            for h in hs {
                if let Ok(p) = unsafe {
                    boot::open_protocol::<Pointer>(shared(h), OpenProtocolAttributes::GetProtocol)
                } {
                    pointers.push(PointerDev::Relative(p));
                }
            }
        }
        let abs = pointers
            .iter()
            .filter(|p| matches!(p, PointerDev::Absolute(_)))
            .count();
        print_line(&alloc::format!(
            "interactive: {abs} absolute and {} relative pointer handle(s)",
            pointers.len() - abs
        ));
        let virtio = super::virtio_input::find_all();
        Input {
            pointers,
            virtio,
            pending: Vec::new(),
            x: 0,
            y: 0,
            space: (1, 1),
            buttons: [false; 2],
            seen_pointer: false,
            last_frac: None,
            seen_key: false,
        }
    }

    /// Drain what UEFI has queued into the guest's input card.
    pub fn poll(&mut self, bus: &mut MachineBus, display: Option<&Display>) {
        // Map by the frame last presented (the picture the user aimed at);
        // without a display, walk the copper list once for this poll.
        let picture = display.map(|d| (&d.picture, d.panel.size));
        let board = picture.and_then(|(p, _)| p.board());
        let fresh;
        let layout = match picture.and_then(|(p, _)| p.layout()) {
            Some(l) => l,
            None => {
                fresh = DisplayLayout::new(&bus.chipset, bus.chip_ram());
                &fresh
            }
        };
        let (w, h) = match board {
            Some((w, h)) => (w as i32, h as i32),
            None => screen_size(layout),
        };
        if self.space != (w, h) {
            // The same place on the other screen.
            let to = |v: i32, from: i32, size: i32| (v as i64 * size as i64 / from as i64) as i32;
            self.x = to(self.x, self.space.0, w).clamp(0, w - 1);
            self.y = to(self.y, self.space.1, h).clamp(0, h - 1);
            self.space = (w, h);
        }
        // Where a tablet reading lands on the guest screen, computed before
        // the card is borrowed out of the bus. The same reading as a fraction
        // of the display the user is looking at is what the guest driver scales
        // to an RTG screen (`docs/input-protocol.md` §16). While that is the
        // graphics board's, its place on the display is known here; one on a card
        // of the guest's own fills that card's display.
        let place = |nx: u64, ny: u64, range: (u64, u64)| -> Mapped {
            let fraction = |n: u64, range: u64| scale_reading(n, 65535, range) as u16;
            let whole = (fraction(nx, range.0), fraction(ny, range.1));
            let Some((picture, size)) = picture else {
                return (None, whole);
            };
            let pixel = |n: u64, size: usize, range: u64| {
                (scale_reading(n, size as u128, range) as i64).min(size as i64 - 1)
            };
            let host = (pixel(nx, size.0, range.0), pixel(ny, size.1, range.1));
            let at = picture.view().at(host);
            if board.is_some() {
                let pixels = at.map(|(x, y)| (x as i32, y as i32));
                return (pixels, picture.view().fraction(host));
            }
            // Display coordinates from the View's origin, the chipset's own
            // DIWSTRT, held in the layout.
            (at.map(|(x, y)| layout.canvas_to_display(x, y)), whole)
        };
        let mut abs_target = None;
        let mut rel = (0i64, 0i64, None::<[bool; 2]>);
        for dev in self.pointers.iter_mut() {
            match dev {
                PointerDev::Absolute(p) => {
                    let m = *p.mode();
                    if let Ok(Some(st)) = p.read_state() {
                        let nx = st.current_x.saturating_sub(m.absolute_min_x);
                        let ny = st.current_y.saturating_sub(m.absolute_min_y);
                        let range = (
                            m.absolute_max_x.saturating_sub(m.absolute_min_x),
                            m.absolute_max_y.saturating_sub(m.absolute_min_y),
                        );
                        let (pixels, frac) = place(nx, ny, range);
                        abs_target = Some((
                            pixels,
                            frac,
                            [st.active_buttons & 1 != 0, st.active_buttons & 2 != 0],
                        ));
                    }
                }
                PointerDev::Relative(p) => {
                    let (rx, ry) = (p.mode().resolution_x, p.mode().resolution_y);
                    if let Ok(Some(st)) = p.read_state() {
                        // Counts per mm -> roughly 4 guest pixels per mm, more on
                        // a screen wider than the chipset's.
                        let wide = i64::from(w.max(640));
                        let scale = |d: i32, r: u64| {
                            let pixels = if r == 0 {
                                d as i64
                            } else {
                                d as i64 * 4 / r as i64
                            };
                            pixels * wide / 640
                        };
                        rel.0 += scale(st.relative_movement_x, rx);
                        rel.1 += scale(st.relative_movement_y, ry);
                        rel.2 = Some([bool::from(st.left_button), bool::from(st.right_button)]);
                    }
                }
            }
        }
        self.pending.clear();
        for dev in self.virtio.iter_mut() {
            dev.poll(&mut self.pending);
        }
        // A virtio tablet position, mapped like a UEFI tablet's. Mapped
        // here, before the card is borrowed out of the bus.
        let positions: Vec<Option<Mapped>> = self
            .pending
            .iter()
            .map(|ev| match ev {
                // virtio_input already normalises to 0..=65535.
                VirtioEvent::Position(x, y) => Some(place(*x as u64, *y as u64, (65535, 65535))),
                _ => None,
            })
            .collect();
        let Some(card) = bus.input_mut() else {
            return;
        };
        // In arrival order: a move-then-click in one frame must reach the
        // guest as the move, then the click at the new position.
        for (ev, pos) in self.pending.iter().zip(positions) {
            match *ev {
                VirtioEvent::Key(code, down) => {
                    card.push_key(code, down, 0);
                }
                VirtioEvent::Button(b, down) => {
                    card.push_button(b, down, 0);
                    if let Some(slot) = self.buttons.get_mut(b as usize) {
                        *slot = down;
                    }
                }
                VirtioEvent::Position(..) => {
                    // Off the chipset canvas (the letterbox) the pixel
                    // position stays put, but the fraction still moves the
                    // pointer on an RTG screen.
                    if let Some((pixels, frac)) = pos {
                        if let Some((x, y)) = pixels {
                            self.x = x;
                            self.y = y;
                        } else if self.last_frac == Some(frac) {
                            continue;
                        }
                        self.last_frac = Some(frac);
                        let (x, y) = (self.x, self.y);
                        card.push_pointer_position(x, y, Some(frac), 0);
                        if !self.seen_pointer {
                            self.seen_pointer = true;
                            print_line(&alloc::format!(
                                "interactive: first pointer event -> screen ({x}, {y})"
                            ));
                        }
                    }
                }
            }
        }

        // Keys: bounded per frame so a stuck stream cannot starve the CPU.
        for _ in 0..8 {
            let key = uefi::system::with_stdin(|i| i.read_key());
            let Ok(Some(key)) = key else { break };
            if !self.seen_key {
                self.seen_key = true;
                print_line(&alloc::format!("interactive: first key {key:?}"));
            }
            match key {
                Key::Special(scan) => {
                    if let Some(code) = rawkey_for_scan(scan) {
                        card.push_key(code, true, 0);
                        card.push_key(code, false, 0);
                    }
                }
                Key::Printable(c) => {
                    let c16 = u16::from(c);
                    if let Some(code) = rawkey_for_control(c16) {
                        card.push_key(code, true, 0);
                        card.push_key(code, false, 0);
                    } else if let Some(ch) = char::from_u32(c16 as u32) {
                        card.push_char(ch, true);
                        card.push_char(ch, false);
                    }
                }
            }
        }

        let mut frac = None;
        let (moved, buttons) = if let Some((pos, f, buttons)) = abs_target {
            // Off the canvas (letterbox): the pixel position stays where it
            // was, the fraction still counts (RTG), and so do the buttons.
            let moved = match pos {
                Some((x, y)) => {
                    self.x = x;
                    self.y = y;
                    true
                }
                None => self.last_frac != Some(f),
            };
            if moved {
                self.last_frac = Some(f);
                frac = Some(f);
            }
            (moved, buttons)
        } else if let Some(buttons) = rel.2 {
            // A relative move leaves the guest pointer away from wherever
            // the tablet last was, so the next tablet reading counts.
            self.last_frac = None;
            self.x = (self.x as i64 + rel.0).clamp(0, w as i64 - 1) as i32;
            self.y = (self.y as i64 + rel.1).clamp(0, h as i64 - 1) as i32;
            // The same position as a fraction. Of the chipset space it is for an RTG
            // screen on a card of the guest's, which the pointer then spans too
            // (coarser there).
            let f = |v: i32, size: i32| match board {
                Some(_) => picture::fraction(v as usize, size as usize),
                None => scale_reading(v as u64, 65535, (size - 1).max(1) as u64) as u16,
            };
            frac = Some((f(self.x, w), f(self.y, h)));
            (true, buttons)
        } else {
            (false, self.buttons)
        };
        if moved && !self.seen_pointer {
            self.seen_pointer = true;
            print_line(&alloc::format!(
                "interactive: first pointer event -> screen ({}, {})",
                self.x,
                self.y
            ));
        }
        if moved {
            card.push_pointer_position(self.x, self.y, frac, 0);
        }
        for (i, id) in [button::LEFT, button::RIGHT].into_iter().enumerate() {
            if buttons[i] != self.buttons[i] {
                card.push_button(id, buttons[i], 0);
                self.buttons[i] = buttons[i];
            }
        }
    }
}
