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

mod console;
mod irq;
mod limine;
mod memory;
mod pc;
mod pci;
mod screen;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::arch::asm;
use core::fmt::Write;
use core::ptr::addr_of_mut;

use board_cpu::paced::{self, Host};
use board_cpu::{Bus, Cpu, Exit, Storage};
use machine_core::pcibridge::Personality;
use machine_core::{bootmod, fdt, MachineBus, CHIP_RAM_SIZE};

const HEAP: u64 = 32 << 20;
const FAST_RAM_MB: [u64; 3] = [256, 128, 64];
const PROGRESS_FRAMES: u64 = 50;

static mut CPU_STORAGE: Storage = Storage::new();

#[no_mangle]
extern "C" fn _start() -> ! {
    pc::set_up_serial();
    irq::catch_exceptions();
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
    let fast = FAST_RAM_MB
        .into_iter()
        .find_map(|mb| ram.same_address(mb << 20));
    let mut clock = pc::Clock::new().ok_or("the PC has no clock that runs")?;
    say!("processor clock: {} MHz", clock.hz() / 1_000_000);

    let kickstart = limine::file("KICKSTART.ROM").ok_or("there is no KICKSTART.ROM beside it")?;
    say!("KICKSTART.ROM: {} bytes", kickstart.len());
    let modules = modules();
    let mut host = pci::guest_bus(irq::messages());
    clock.rest();

    let mut tree = vec![0; fdt::MACHINE_TREE_MAX];
    let mut machine = MachineBus::new(chip, kickstart);
    match fast {
        Some((base, mem)) => {
            say!(
                "fast RAM: {} MB at {base:#x}, the guest's address for it too",
                mem.len() >> 20
            );
            machine = machine.with_fast_ram_at(mem, base);
        }
        None => warn!("fast RAM: NONE, as no 64 MB are free where the guest could have them"),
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
    let mut bus = Bus::new(machine);
    // SAFETY: the only use, and no other processor runs.
    let mut cpu = Cpu::new(unsafe { &mut *addr_of_mut!(CPU_STORAGE) });
    cpu.reset(&mut bus);
    say!("BOARD-PC: starting the guest on {}", Cpu::NAME);
    if console::warned() {
        say!("(in 10 seconds, so that you can read this)");
        let until = pc::Clock::now() + 10 * clock.hz();
        while pc::Clock::now() < until {
            clock.wait_until(until);
        }
    }
    run_guest(&mut cpu, &mut bus, clock);
    Err("the guest halted")
}

/// `DRIVERS.ROM` in the form that the bridge's ROM starts them from.
fn modules() -> Vec<u8> {
    let Some(set) = limine::file("DRIVERS.ROM") else {
        warn!("DRIVERS.ROM: NOT there, so the guest has no driver for anything of the PC's");
        return Vec::new();
    };
    let files: Vec<(&str, &[u8])> = match bootmod::files(set) {
        Some(files) => files.collect(),
        None => {
            warn!("DRIVERS.ROM: NOT used, as it is a damaged set");
            return Vec::new();
        }
    };
    let Some(size) = bootmod::size(&files) else {
        warn!("DRIVERS.ROM: NOT used, as it is too big for the store");
        return Vec::new();
    };
    let mut store = vec![0; size];
    bootmod::build(&files, &mut store);
    say!("DRIVERS.ROM: {} modules, {} bytes", files.len(), set.len());
    store
}

fn run_guest(cpu: &mut Cpu, bus: &mut Bus, mut clock: pc::Clock) {
    let mut screen = screen::Screen::open();
    let mut line = String::with_capacity(256);
    let (mut shown, mut told, mut instructions) = (bus.0.frames(), 0, 0);
    paced::start(bus, &clock);
    loop {
        let step = paced::step(cpu, bus);
        instructions += u64::from(step.instructions);
        while let Some(byte) = bus.0.chipset.take_serial_byte() {
            // Whole lines, and never more than there is room for: the heap takes nothing back.
            if byte == b'\n' || line.len() + 2 > line.capacity() {
                say!("GUEST | {line}");
                line.clear();
            }
            if !matches!(byte, b'\r' | b'\n') {
                line.push(byte.into());
            }
        }
        match step.exit {
            Exit::Continue => {}
            Exit::Stopped if cpu.all_masked() => return,
            Exit::Stopped => paced::wait(bus, &mut clock),
            Exit::Trap(trap) => cpu.take(bus, trap),
        }
        let frame = bus.0.frames();
        if frame == shown {
            continue;
        }
        shown = frame;
        if let Some(screen) = &mut screen {
            screen.show(&bus.0);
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
        }
    }
}
