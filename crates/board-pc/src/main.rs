//! Board layer: a 64-bit PC with nothing of firmware's left running (trial,
//! `docs/boot-without-uefi.md`).
//!
//! `board-qemu-q35` is a UEFI application and uses UEFI's services until the end. This one is
//! started by a boot loader that speaks the Limine protocol, from BIOS as well as from UEFI, and
//! gets a framebuffer, the memory map, ACPI's tables and its files from it. Everything
//! else is the guest's own: its drivers, from `DRIVERS.ROM`, run the disks, USB and PS/2.
#![no_main]
#![no_std]

extern crate alloc;

mod config;
mod console;
mod irq;
mod limine;
mod memory;
mod pc;
mod pci;
mod screen;
mod second;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::fmt::Write;
use core::ptr::addr_of_mut;

use board_cpu::config::{Jit, ISO, PPC_LIBRARY, PPC_ROM};
use board_cpu::paced::{self, Host};
use board_cpu::picture::Turn;
use board_cpu::ppc::{self, Ppc, Runs};
use board_cpu::{beside, second as other, Bus, Cpu, Exit, Storage};
use config::Config;
use machine_core::block::MemoryCd;
use machine_core::clock::TimeSource;
use machine_core::iso::{find_kickstart, KICKSTART_SIZE};
use machine_core::pcibridge::Personality;
use machine_core::ppc::{PpcSide, SHARED_BYTES};
use machine_core::rtgboard::{Catalog, MAX_VRAM};
use machine_core::{bootmod, fdt, rom, MachineBus, CHIP_RAM_SIZE};

/// Started where there is no `KICKSTART.ROM`. Free to give away (`assets/aros/PROVENANCE.md`).
static AROS_ROM: &[u8] = include_bytes!("../../../assets/aros/aros-amiga-m68k-rom.bin");
static AROS_EXT_ROM: &[u8] = include_bytes!("../../../assets/aros/aros-amiga-m68k-ext.bin");

const HEAP: u64 = 32 << 20;
/// For native code.
const CODE: usize = 16 << 20;
const FAST_RAM_MB: [u64; 3] = [256, 128, 64];
const PROGRESS_FRAMES: u64 = 50;

static mut CPU_STORAGE: Storage = Storage::new();

#[no_mangle]
extern "C" fn _start() -> ! {
    pc::set_up_serial();
    irq::catch_exceptions();
    pc::start_sse();
    console::show();
    say!("m68k Machine -- board-pc");
    if let Err(why) = run() {
        console::show();
        say!("BOARD-PC: STOPPED, as {why}");
    }
    stop()
}

fn stop() -> ! {
    loop {
        // SAFETY: interrupts are off, so this is the end.
        unsafe { asm!("cli", "hlt", options(nomem, nostack)) };
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    // The screen and the serial port are the first processor's, which says so.
    if other::is_here() {
        other::fail(format_args!("{info}"));
    }
    console::show();
    say!("BOARD-PC: PANIC: {info}");
    stop()
}

fn run() -> Result<(), &'static str> {
    if !limine::supported() {
        return Err("the boot loader does not speak revision 6 of the Limine protocol");
    }
    let mut ram = memory::Ram::new().ok_or("the boot loader gave no memory map")?;
    say!(
        "started from {}, {} MB of RAM free",
        limine::firmware(),
        ram.total_mb()
    );
    if !memory::map_low_4g(&mut ram) {
        return Err("the first 4 GiB could not be mapped");
    }
    let chip: &'static mut [u8; CHIP_RAM_SIZE] = (ram.below_4g(CHIP_RAM_SIZE))
        .and_then(|mem| mem.try_into().ok())
        .ok_or("there is no room for chip RAM")?;
    if !ram.start_heap(HEAP) {
        return Err("there is no room for the heap");
    }
    // Last, as this one can be smaller.
    let config = Config::load();
    let same = (!config.ram_board)
        .then(|| {
            let mut sizes = FAST_RAM_MB.into_iter();
            sizes.find_map(|mb| ram.same_address(mb << 20))
        })
        .flatten();
    let fast = same.map(|(base, mem)| (Some(base), mem)).or_else(|| {
        let mut sizes = FAST_RAM_MB.into_iter();
        let mem = sizes.find_map(|mb| ram.below_4g((mb << 20) as usize))?;
        Some((None, mem))
    });
    let vram = (config.rtgboard && screen::size().is_some())
        .then(|| ram.anywhere(MAX_VRAM))
        .flatten();
    let mut code = (config.jit != Jit::Off).then(|| ram.code(CODE)).flatten();
    // For ever, as another processor may run it.
    let mut ppc_code = (config.ppc && code.is_some())
        .then(|| ram.code(CODE))
        .flatten()
        .map(|code| Box::leak(Box::new(code)));
    let mut clock = pc::Clock::new().ok_or("the PC has no clock that runs")?;
    say!("processor clock: {} MHz", clock.hz() / 1_000_000);

    let kickstart = kickstart(&config);
    // As on the UEFI board: a CD of AmigaOS is for a Kickstart.
    let mut iso = kickstart.and_then(|_| iso(&config));
    let mut host = pci::guest_bus(irq::messages(), config.old_cards, config.keep_disks);
    clock.rest();
    // Without one that is wanted too, so that they all rest.
    let alone = second::start(&mut ram, clock.hz(), config.ppc && !config.ppc_in_turns);
    let mut files = drivers(&config);
    let no_drivers = files.is_empty();
    let mut second = None;
    if config.ppc {
        let refused = ppc::refused(kickstart).or(host
            .is_err()
            .then_some("the guest gets no PCI, and its library is started from there"));
        let made =
            refused
                .map_or_else(|| make_ppc(&mut ram), Err)
                .and_then(|(side, ppc, library)| {
                    let mut both = files.clone();
                    put_file(&mut both, PPC_LIBRARY, library);
                    // The drivers go first.
                    bootmod::size(&both).ok_or(ppc::TOO_BIG)?;
                    Ok((side, ppc, both))
                });
        match made {
            Ok((side, ppc, both)) => {
                say!("ppc: beside the 68k");
                second = Some((side, ppc));
                files = both;
            }
            Err(why) => {
                warn!("ppc = yes: NOT done, as {why}");
                match &alone {
                    Ok(how) => say!("second processor: PASS, {how}"),
                    Err(why) => say!("second processor: NONE, as {why}"),
                }
            }
        }
    }
    let modules = modules(&files);

    let mut tree = vec![0; fdt::MACHINE_TREE_MAX];
    let catalog;
    let mut machine = match kickstart {
        Some(rom) => MachineBus::new(chip, rom),
        None => MachineBus::new(chip, AROS_ROM).with_ext_rom(AROS_EXT_ROM),
    };
    match fast {
        Some((None, mem)) => {
            say!("fast RAM: {} MB as a Zorro board", mem.len() >> 20);
            // Their drivers do not translate addresses (docs/pcie-library.md section 15).
            warn!("    the Amiga cannot use USB or NVMe with this");
            machine = machine.with_fast_ram(mem);
        }
        Some((Some(base), mem)) => {
            say!(
                "fast RAM: {} MB at {base:#x}, the guest's address for it too",
                mem.len() >> 20
            );
            machine = machine.with_fast_ram_at(mem, base);
        }
        None => warn!("fast RAM: NONE, as no 64 MB are free below 4 GiB"),
    }
    machine = machine.with_dtboard(&mut tree, "68040");
    match &mut host {
        Ok(host) => {
            machine = machine.with_pcibridge_personality(host, Personality::Pcie);
            if !modules.is_empty() {
                machine = machine.with_boot_modules(&modules);
            }
        }
        Err(why) => warn!("PCI: the guest gets NONE, as {why}: no disk, keyboard or mouse"),
    }
    if let Some(cd) = &mut iso {
        // After the bridge, whose ROM starts the CD's file system.
        if modules.is_empty() || no_drivers {
            warn!("The Amiga CANNOT use the CD, as its file system is in DRIVERS.ROM");
        }
        machine = machine.with_hostblk_cd(1, cd);
    }
    let mut battery_clock = pc::BatteryClock;
    if battery_clock.now().is_none() {
        warn!("clock: NO date for the Amiga, as the PC's battery clock has none");
    }
    machine = machine.with_clock(&mut battery_clock);
    match (vram, screen::size()) {
        (Some(vram), Some(panel)) => {
            // The last board, as on the UEFI board.
            let (w, h) = config.rotate.size(panel);
            catalog = Catalog::new(w as u32, h as u32, vram.len());
            machine = machine.with_rtgboard(vram, &catalog);
            say!("rtgboard: graphics board attached, for a display of {w}x{h}");
        }
        _ if config.rtgboard => {
            warn!("rtgboard: NOT attached, as there is no display or no memory for it");
        }
        _ => {}
    }
    let (side, mut second) = second.unzip();
    if let Some(side) = side {
        machine = machine.with_ppc(side);
    }
    let mut bus = Bus::new(machine);
    // SAFETY: the only use, and no other processor runs.
    let mut cpu = Cpu::new(unsafe { &mut *addr_of_mut!(CPU_STORAGE) });
    if config.jit != Jit::Off {
        let started = match &mut code {
            Some(code) => {
                say!(
                    "jit: {:?}, {} MB at {:#x}",
                    config.jit,
                    CODE >> 20,
                    code.address()
                );
                cpu.start_jit(code, config.jit == Jit::Check)
            }
            None => Err("there is no memory that code may be run from"),
        };
        if let Err(why) = started {
            warn!("jit: NOT started, as {why}");
        }
        if let Some(ppc) = &mut second {
            let started = match ppc_code.take() {
                Some(code) => ppc.start_jit(code),
                None => Err("there is no memory that code may be run from"),
            };
            match started {
                Ok(()) => say!("ppc: native code, {} MB", CODE >> 20),
                Err(why) => warn!("ppc: NO native code, as {why}"),
            }
        }
    }
    cpu.reset(&mut bus);
    say!("BOARD-PC: starting the guest on {}", Cpu::NAME);
    if console::warned() {
        say!("(in 10 seconds, so that you can read this)");
        let until = pc::Clock::now() + 10 * clock.hz();
        while pc::Clock::now() < until {
            clock.wait_until(until);
        }
    }
    paced::start(&mut bus, &clock);
    let second = second.map(|ppc| {
        let place = alone.and_then(|how| {
            let storage = ram.anywhere(beside::Storage::BYTES);
            let storage = storage.and_then(beside::Storage::place);
            Ok((how, storage.ok_or("there is no memory for it")?))
        });
        match place {
            Ok((how, storage)) => {
                clock.listen(&other::FIRST);
                say!("ppc: on a processor of its own, {how}");
                // SAFETY: the machine's memory is the loader's or the heap's, which both stay, and what this gives ends with `run_guest`.
                Runs::Beside(unsafe { beside::Beside::start(storage, ppc, &mut bus) })
            }
            Err(why) => {
                say!("ppc: in turns with the 68k, as {why}");
                Runs::InTurns(ppc)
            }
        }
    });
    run_guest(&mut cpu, &mut bus, clock, config.rotate, second);
    Err("the guest halted")
}

/// What the machine needs for a PowerPC, the PowerPC itself, and the 68k's half of its library.
fn make_ppc<'a>(
    ram: &mut memory::Ram,
) -> Result<(PpcSide<'a>, Ppc<'static>, &'static [u8]), &'static str> {
    /// Room for what the library says in one turn of either processor.
    const LOG: usize = 4096;
    const NO_ROOM: &str = "there is no memory for it";
    let rom = limine::file(PPC_ROM).ok_or("PPC.ROM is not there")?;
    let library = limine::file(PPC_LIBRARY).ok_or("POWERPC.LIBRARY is not there")?;
    let storage = ram.anywhere(ppc::Storage::BYTES).ok_or(NO_ROOM)?;
    let storage = ppc::Storage::place(storage).ok_or(NO_ROOM)?;
    let side = ppc::side(vec![0; SHARED_BYTES].leak(), rom, vec![0; LOG].leak())?;
    Ok((side, Ppc::new(storage), library))
}

/// The user's Kickstart, or else the one on the CD. With `iso = no` too, which is only about
/// starting from the CD. `None` starts AROS.
fn kickstart(config: &Config) -> Option<&'static [u8]> {
    let file = limine::file("KICKSTART.ROM");
    let path = config.cd;
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let on_cd = limine::file(name).map(|image| {
        let mut rom = vec![0; KICKSTART_SIZE].into_boxed_slice();
        let read = |at: u64, buf: &mut [u8]| {
            let at = usize::try_from(at).unwrap_or(usize::MAX);
            let from = image.get(at..).and_then(|i| i.get(..buf.len()));
            from.map(|from| buf.copy_from_slice(from)).is_some()
        };
        let whole = (&mut rom[..]).try_into().expect("it has that size");
        find_kickstart(read, whole).map(|found| (found, rom))
    });
    // One that is no ROM at all, as after a copy that was cut off, does not keep the CD's out.
    let file = match (file, &on_cd) {
        (Some(rom), Some(Ok(_))) if rom::identify(rom).is_none() => {
            warn!("KICKSTART.ROM: NOT used, as it is no Kickstart: remove it");
            None
        }
        _ => file,
    };
    match (file, on_cd) {
        (Some(rom), on_cd) => {
            say!("KICKSTART.ROM: {} bytes", rom.len());
            if let (Some(Ok((found, _))), Some(own)) = (on_cd, rom::identify(rom)) {
                if found.rev != own.rev {
                    say!(
                        "    It is {}.{}, and the one on {name} {}.{}: remove the file to use that",
                        own.rev.0,
                        own.rev.1,
                        found.rev.0,
                        found.rev.1
                    );
                }
            }
            Some(rom)
        }
        (None, Some(Ok((found, rom)))) => {
            say!(
                "KICKSTART.ROM: it is {} from {name}, {}.{}",
                found.name(),
                found.rev.0,
                found.rev.1
            );
            Some(Box::leak(rom))
        }
        (None, Some(Err(why))) => {
            warn!("{name}: NO Kickstart from it, as {why}");
            say!("KICKSTART.ROM: not there, so this starts AROS");
            None
        }
        (None, None) => {
            if name != ISO {
                not_there(name);
            }
            say!("KICKSTART.ROM: not there, so this starts AROS");
            None
        }
    }
}

/// The CD's image, which the boot loader has read into memory (`docs/hostblk-protocol.md` §4a).
fn iso(config: &Config) -> Option<MemoryCd<'static>> {
    let path = config.iso?;
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let Some(data) = limine::file(name) else {
        if name != ISO {
            not_there(name);
        }
        return None;
    };
    let cd = MemoryCd::new(data);
    match cd {
        Some(ref cd) => {
            say!("{name}: a CD of {} MB", data.len() >> 20);
            if cd.is_cut_off() {
                warn!("{name}: NOT complete, so files on the CD cannot be read");
            }
        }
        None => warn!("{name}: NOT used, as it is no image of a CD (ISO 9660)"),
    }
    cd
}

/// For a file that only the settings name.
fn not_there(name: &str) {
    warn!("{name}: NOT there");
    say!("    (limine.conf needs a line for it: module_path: boot():/{name})");
}

/// Name and contents.
type Files = Vec<(&'static str, &'static [u8])>;

/// The later of two with one name takes the place of the earlier.
fn put_file(files: &mut Files, name: &'static str, data: &'static [u8]) {
    match files.iter_mut().find(|f| f.0.eq_ignore_ascii_case(name)) {
        Some(old) => *old = (name, data),
        None => files.push((name, data)),
    }
}

/// The guest's drivers.
fn drivers(config: &Config) -> Files {
    let mut files = Files::new();
    let mut add = |name, data| put_file(&mut files, name, data);
    let set = config.drivers.then_some("DRIVERS.ROM");
    for path in set.into_iter().chain(config.modules.iter().copied()) {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        let Some(data) = limine::file(name) else {
            if set == Some(path) {
                warn!("{name}: NOT there");
            } else {
                not_there(name);
            }
            continue;
        };
        if !bootmod::is_set(data) && set != Some(path) {
            say!("{name}: {} bytes", data.len());
            add(name, data);
        } else if let Some(set) = bootmod::files(data) {
            let mut count = 0;
            for (name, data) in set {
                add(name, data);
                count += 1;
            }
            say!("{name}: {count} modules, {} bytes", data.len());
        } else {
            warn!("{name}: NOT used, as it is a damaged set");
        }
    }
    if files.is_empty() {
        warn!("The Amiga has NO driver for anything of the PC's");
    }
    files
}

/// The form that the bridge's ROM starts them from.
fn modules(files: &Files) -> Vec<u8> {
    if files.is_empty() {
        return Vec::new();
    }
    let Some(size) = bootmod::size(files) else {
        warn!("The drivers are NOT started, as they are too big for the store");
        return Vec::new();
    };
    let mut store = vec![0; size];
    bootmod::build(files, &mut store);
    store
}

/// Shows whole lines, and never more than there is room for: the heap takes nothing back.
fn put(who: &str, line: &mut String, byte: u8) {
    if byte == b'\n' || line.len() + 2 > line.capacity() {
        say!("{who} | {line}");
        line.clear();
    }
    if !matches!(byte, b'\r' | b'\n') {
        line.push(byte.into());
    }
}

fn run_guest(
    cpu: &mut Cpu,
    bus: &mut Bus,
    mut clock: pc::Clock,
    rotate: Turn,
    mut ppc: Option<Runs>,
) {
    let mut screen = screen::Screen::open(rotate);
    let (mut line, mut ppc_line) = (String::with_capacity(256), String::with_capacity(256));
    let (mut shown, mut told, mut instructions) = (bus.0.frames(), 0, 0);
    loop {
        let step = paced::step(cpu, bus, ppc.as_mut());
        instructions += u64::from(step.instructions);
        while let Some(byte) = bus.0.chipset.take_serial_byte() {
            put("GUEST", &mut line, byte);
        }
        if let Some(side) = bus.0.ppc() {
            side.take_log(|text, lost| {
                (text.iter()).for_each(|&byte| put("PPC", &mut ppc_line, byte));
                if lost {
                    say!("PPC | [some is lost]");
                }
            });
        }
        if let Some(at) = ppc.as_mut().and_then(Runs::stuck) {
            say!(
                "ppc: STUCK: it sleeps at {at:#010x} though the 68k, at {:#010x}, has rung",
                cpu.pc()
            );
        }
        match step.exit {
            Exit::Continue => {}
            Exit::Stopped if cpu.all_masked() => return,
            Exit::Stopped => paced::wait(bus, &mut clock, ppc.as_mut()),
            Exit::Trap(trap) => cpu.take(bus, trap),
        }
        let frame = bus.0.frames();
        if frame == shown {
            continue;
        }
        shown = frame;
        if let Some(screen) = &mut screen {
            screen.show(&mut bus.0);
        }
        if frame >= told + PROGRESS_FRAMES {
            told = frame;
            let bridge = bus.0.pcibridge_mut();
            let (messages, lines) =
                bridge.map_or((0, 0), |b| (b.messages_seen(), b.line_interrupts()));
            let _ = writeln!(
                pc::Serial,
                "progress: frame {frame}, PC {:#010x}, instr {instructions}, interrupts: {messages} by \
                 message, {lines} by line",
                cpu.pc()
            );
            if let Some(report) = cpu.jit_report() {
                let _ = writeln!(pc::Serial, "{report}");
            }
            if let Some(ppc) = &ppc {
                let _ = writeln!(pc::Serial, "{}", ppc.report());
            }
        }
    }
}
