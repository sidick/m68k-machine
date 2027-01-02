//! A second processor of a PC, for a PowerPC that runs at the same time as the 68k (`docs/smp-plan.md` sections 5.7 and 7.6).
//!
//! Whoever started it, firmware or a boot loader, has it call [`enter`]. From then on it is this module's: it has a stack of its
//! own, an interrupt table of its own, and never goes back. It first does [`self_test`] together with the first processor, and then waits
//! for [`give`].
//!
//! **Interrupts are off on it**, except in the one place where it halts. They all have one vector, whether the first processor rings or
//! its timer is through, and the handler does nothing: that the halt ends is all there is to say. So no code that runs here can be
//! interrupted, native code included.
//!
//! It must not call firmware, which would not expect it. So whatever goes wrong there, [`fail`] writes down for the first processor to say.
//!
//! There is one second processor, so its state is in statics.

use core::arch::{asm, naked_asm};
use core::cell::UnsafeCell;
use core::fmt::{self, Write};
use core::hint::spin_loop;
use core::ptr::addr_of;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use machine_core::link::Sleep;

use crate::apic::Apic;

/// What ends the second processor's halt.
const VECTOR: u8 = 0x41;
const SPURIOUS: u8 = 0xFF;

/// How often both take the lock in the test, and how often one wakes the other.
const LOCKS: u32 = 20_000;
const WAKES: u32 = 100;
/// How often the two clocks are compared, and by how much they may differ: a part of a second, so 1 µs.
const CLOCKS: u32 = 1000;
const APART: u64 = 1_000_000;
/// Who waits looks for so long before it halts, a part of a second: 20 µs. To end a halt takes some microseconds, and more in a VM.
const SPIN: u64 = 50_000;

const NEW: u32 = 0;
const READY: u32 = 1;
const TESTED: u32 = 2;
const WORKS: u32 = 3;
const FAILED: u32 = 4;

static STATE: AtomicU32 = AtomicU32::new(NEW);
/// The first's clock in counts a second, and its control registers.
static HZ: AtomicU64 = AtomicU64::new(0);
static CONTROL: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// The stack, from and to.
static STACK: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];
/// What to call with what.
static JOB: [AtomicUsize; 2] = [const { AtomicUsize::new(0) }; 2];

/// Where the first processor sleeps, and the second.
pub static FIRST: Nap = Nap::new();
pub static SECOND: Nap = Nap::new();

/// The counter that both read.
#[inline]
pub fn now() -> u64 {
    // SAFETY: `rdtsc` has no preconditions.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// How one processor sleeps, and the other wakes it.
pub struct Nap {
    woken: AtomicBool,
    /// It halts, or is about to, and needs an interrupt to come out of it.
    halts: AtomicBool,
    /// That interrupt: who gets it, and its vector in the lowest byte. 0: none is possible.
    ring: AtomicU64,
    /// The APIC of who sends it.
    sender: AtomicU64,
    /// Ticks of the timer that ends a halt for a count of the clock, in units of 1 / 2^32. 0: there is none that is this module's.
    rate: AtomicU64,
}

impl Nap {
    const fn new() -> Self {
        Nap {
            woken: AtomicBool::new(false),
            halts: AtomicBool::new(false),
            ring: AtomicU64::new(0),
            sender: AtomicU64::new(0),
            rate: AtomicU64::new(0),
        }
    }

    /// Whether the other processor has called [`Sleep::wake`] since this last said so.
    #[inline]
    pub fn take(&self) -> bool {
        self.woken.load(Ordering::Relaxed) && self.woken.swap(false, Ordering::SeqCst)
    }

    /// Halts until any interrupt, and not at all if the other processor has called [`Sleep::wake`] already.
    ///
    /// # Safety
    ///
    /// For the processor that sleeps here. Something interrupts it, and who handles that lets it go on. Interrupts are on after this.
    pub unsafe fn halt(&self) {
        // Off while it looks, so that the interrupt that it would miss ends the halt: `sti` lets none in before the next instruction is done.
        asm!("cli", options(nostack));
        self.halts.store(true, Ordering::SeqCst);
        if self.woken.load(Ordering::SeqCst) {
            asm!("sti", options(nostack));
        } else {
            asm!("sti", "hlt");
        }
        self.halts.store(false, Ordering::SeqCst);
    }

    /// The same for the second processor, whose interrupts are off before and after, for no longer than until `until`.
    fn halt_second(&self, until: Option<u64>) {
        // SAFETY: this processor has said where its APIC is, in the mode that it is in.
        let apic = unsafe { Apic::from_raw(FIRST.sender.load(Ordering::Relaxed)) };
        let ticks = until.map_or(0, |until| {
            let left = u128::from(until.saturating_sub(now()));
            let ticks = (left * u128::from(self.rate.load(Ordering::Relaxed))) >> 32;
            ticks.clamp(1, u32::MAX.into()) as u32
        });
        apic.start_timer(ticks);
        self.halts.store(true, Ordering::SeqCst);
        if !self.woken.load(Ordering::SeqCst) {
            // SAFETY: this processor's interrupt table lets every interrupt go on.
            unsafe { asm!("sti", "hlt", "cli") };
        }
        self.halts.store(false, Ordering::SeqCst);
        // Whether there was one or not. One that came late ends the next halt at once, which then looks again.
        apic.done();
    }
}

impl Sleep for &Nap {
    fn sleep(&self, until: Option<u64>) -> bool {
        let late = || until.is_some_and(|until| now() >= until);
        // The first only sleeps here for the time that the second needs to stand still.
        let spin = match self.rate.load(Ordering::Relaxed) {
            0 => u64::MAX,
            _ => now() + HZ.load(Ordering::Relaxed) / SPIN,
        };
        loop {
            if self.take() || late() {
                return late();
            }
            if now() < spin {
                check();
                spin_loop();
            } else {
                self.halt_second(until);
            }
        }
    }

    fn wake(&self) {
        self.woken.store(true, Ordering::SeqCst);
        if self.halts.load(Ordering::SeqCst) {
            let ring = self.ring.load(Ordering::Relaxed);
            if ring != 0 {
                // SAFETY: the processor that this runs on has said where it is, in the mode that it is in.
                let apic = unsafe { Apic::from_raw(self.sender.load(Ordering::Relaxed)) };
                apic.send((ring >> 8) as u32, ring as u8);
            }
        }
    }
}

// ---- what goes wrong ----------------------------------------------------

/// What [`fail`] was told.
struct Text(UnsafeCell<[u8; 256]>, AtomicUsize);
// SAFETY: written once, by the second processor, before `STATE` says so, and only read after that.
unsafe impl Sync for Text {}
static TEXT: Text = Text(UnsafeCell::new([0; 256]), AtomicUsize::new(0));

/// Whether this runs on the second processor.
pub fn is_here() -> bool {
    let here = 0u8;
    let at = addr_of!(here) as usize;
    let [from, to] = [0, 1].map(|i| STACK[i].load(Ordering::Relaxed));
    (from..to).contains(&at)
}

/// The end of the second processor, which says why. For a panic there too.
pub fn fail(why: fmt::Arguments) -> ! {
    struct Out<'a>(&'a mut [u8; 256], usize);
    impl Write for Out<'_> {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            for c in text.chars() {
                let Some(slot) = self.0.get_mut(self.1) else {
                    return Err(fmt::Error);
                };
                *slot = if c.is_ascii_graphic() { c as u8 } else { b' ' };
                self.1 += 1;
            }
            Ok(())
        }
    }
    // Once: what goes wrong in here is not worth more.
    static FAILING: AtomicBool = AtomicBool::new(false);
    if !FAILING.swap(true, Ordering::SeqCst) {
        // SAFETY: only this is here, and nobody reads it yet.
        let mut out = Out(unsafe { &mut *TEXT.0.get() }, 0);
        let _ = out.write_fmt(why);
        TEXT.1.store(out.1, Ordering::Relaxed);
        STATE.store(FAILED, Ordering::SeqCst);
        (&FIRST).wake();
    }
    loop {
        // SAFETY: for good.
        unsafe { asm!("cli", "hlt") };
    }
}

/// Why the second processor has ended, if it has.
pub fn failed() -> Option<&'static str> {
    if STATE.load(Ordering::Acquire) != FAILED {
        return None;
    }
    // SAFETY: it is written, and stays as it is.
    let text = unsafe { &*TEXT.0.get() };
    let text = &text[..TEXT.1.load(Ordering::Relaxed)];
    Some(core::str::from_utf8(text).unwrap_or("?"))
}

/// The first processor must not wait for one that has ended. So this is the first's end too.
pub fn check() {
    if let Some(why) = failed() {
        if !is_here() {
            panic!("the second processor: {why}");
        }
    }
}

// ---- its interrupt table ------------------------------------------------

/// One for each exception, of 16 bytes, which puts its number below what the processor has put on the stack.
#[unsafe(naked)]
unsafe extern "C" fn exceptions() {
    naked_asm!(
        ".set second_vector, 0",
        ".rept 32",
        ".balign 16",
        ".byte 0x6a, second_vector", // PUSH imm8
        "jmp 2f",
        ".set second_vector, second_vector + 1",
        ".endr",
        "2:",
        "mov rdi, rsp",
        "and rsp, -16",
        "cld",
        "call {}",
        "ud2",
        sym exception,
    )
}

/// That the halt has ended is all there is to say.
#[unsafe(naked)]
unsafe extern "C" fn interrupt() {
    naked_asm!("iretq")
}

/// `frame`: the exception's number, an error code for some, and where it was.
unsafe extern "sysv64" fn exception(frame: *const u64) -> ! {
    const WITH_CODE: u32 = 1 << 8 | 0x1F << 10 | 1 << 17 | 1 << 21 | 1 << 29 | 1 << 30;
    const PAGE_FAULT: u64 = 14;
    let at = |n| frame.add(n).read();
    let vector = at(0);
    let (code, pc) = if WITH_CODE >> vector & 1 != 0 {
        (at(1), at(2))
    } else {
        (0, at(1))
    };
    let mut address = 0u64;
    if vector == PAGE_FAULT {
        asm!("mov {}, cr2", out(reg) address, options(nomem, nostack, preserves_flags));
    }
    fail(format_args!(
        "exception {vector}, code {code:#x}, at {pc:#x} (the board's {:#x}), address {address:#x}",
        enter as *const () as usize
    ))
}

const VECTORS: usize = 256;
/// Not maskable, and not ours: whoever sends one to all processors means the first.
const NMI: usize = 2;
static mut TABLE: [[u64; 2]; VECTORS] = [[0; 2]; VECTORS];

/// The table for processors with this one's code segment.
///
/// # Safety
///
/// Only one processor does this at a time. To one that has the table already it makes no difference.
pub unsafe fn make_table() {
    let code: u16;
    asm!("mov {:x}, cs", out(reg) code, options(nomem, nostack, preserves_flags));
    let table = &raw mut TABLE;
    for vector in 0..VECTORS {
        let handler = if vector < 32 && vector != NMI {
            exceptions as *const () as usize + 16 * vector
        } else {
            interrupt as *const () as usize
        } as u64;
        // Present, and interrupts stay off in it.
        const GATE: u64 = 0x8E00;
        (*table)[vector] = [
            (handler >> 16 & 0xFFFF) << 48 | GATE << 32 | u64::from(code) << 16 | handler & 0xFFFF,
            handler >> 32,
        ];
    }
}

/// # Safety
///
/// With interrupts off, and the table made.
unsafe fn load_table() {
    #[repr(C, packed)]
    struct Where(u16, u64);
    let here = Where(
        (size_of::<[[u64; 2]; VECTORS]>() - 1) as u16,
        &raw const TABLE as u64,
    );
    asm!("lidt [{}]", in(reg) &here, options(readonly, nostack, preserves_flags));
}

/// The end of a processor that nobody has work for, for who starts one: a halt that nothing but an NMI or an SMI interrupts, and only for a moment.
///
/// # Safety
///
/// On that processor, in the most privileged mode, with a stack, after [`make_table`].
pub unsafe extern "sysv64" fn rest() -> ! {
    asm!("cli", options(nomem, nostack));
    load_table();
    loop {
        asm!("hlt", options(nomem, nostack));
    }
}

// ---- which one ----------------------------------------------------------

/// How many of the lowest bits of an APIC's number tell the threads of one core apart. With none, each processor is a core.
pub fn thread_bits() -> u32 {
    thread_bits_by(|leaf, sub| {
        let r = core::arch::x86_64::__cpuid_count(leaf, sub);
        [r.eax, r.ebx, r.ecx, r.edx]
    })
}

/// The same by what CPUID gives for a leaf and a subleaf: EAX, EBX, ECX and EDX.
pub(crate) fn thread_bits_by(cpuid: impl Fn(u32, u32) -> [u32; 4]) -> u32 {
    /// Kinds of level in leaf 0xB.
    const THREADS: u32 = 1;
    // For so many numbers.
    let bits = |count: u32| count.max(1).next_power_of_two().trailing_zeros();
    let last = cpuid(0, 0)[0];
    let [_, ebx, _, edx] = cpuid(1, 0);
    if edx >> 28 & 1 == 0 {
        return 0;
    }
    if last >= 0xB {
        let [shift, count, level, _] = cpuid(0xB, 0);
        if count & 0xFFFF != 0 && level >> 8 & 0xFF == THREADS {
            return shift & 0x1F;
        }
    }
    let logical = ebx >> 16 & 0xFF;
    // AMD's, where leaf 4 says nothing.
    let more = cpuid(0x8000_0000, 0)[0];
    if more >= 0x8000_0001 {
        let ecx = cpuid(0x8000_0001, 0)[2];
        // Two to a compute unit share its floating point.
        if ecx >> 22 & 1 != 0 && more >= 0x8000_001E {
            return bits((cpuid(0x8000_001E, 0)[1] >> 8 & 0xFF) + 1);
        }
        // All of them are cores.
        if ecx >> 1 & 1 != 0 {
            return 0;
        }
    }
    let cores = if last >= 4 {
        (cpuid(4, 0)[0] >> 26) + 1
    } else {
        1
    };
    bits(logical).saturating_sub(bits(cores))
}

// ---- its life -----------------------------------------------------------

/// To be called before the second processor is started, by the first, whose clock has `hz` counts a second. `stack` is for the second.
/// `ring` is the vector by which the second may interrupt the first, whose handler calls [`rung`].
///
/// # Safety
///
/// Nobody else uses `stack` from now on. This is the processor's most privileged mode, with memory at its own addresses, and will be on the
/// second too.
pub unsafe fn prepare(hz: u64, stack: &'static mut [u8], ring: u8) -> Result<(), &'static str> {
    const OFF: &str = "the local APIC is off";
    const FAR: &str = "this processor's number does not fit a message";
    if !(exceptions as *const () as usize).is_multiple_of(16) {
        return Err("the board's own code is not where it has to be");
    }
    let apic = Apic::find().ok_or(OFF)?;
    if !apic.is_x2() && apic.id() >= 0xFF {
        return Err(FAR);
    }
    HZ.store(hz, Ordering::Relaxed);
    let range = stack.as_mut_ptr_range();
    STACK[0].store(range.start as usize, Ordering::Relaxed);
    STACK[1].store(range.end as usize & !15, Ordering::Relaxed);
    for (place, value) in CONTROL.iter().zip(control()) {
        place.store(value, Ordering::Relaxed);
    }
    SECOND.sender.store(apic.raw(), Ordering::Relaxed);
    let to = u64::from(apic.id()) << 8 | u64::from(ring);
    FIRST.ring.store(to, Ordering::SeqCst);
    Ok(())
}

const OSXSAVE: u64 = 1 << 18;

/// What this processor lets its programs use: CR0, CR4, and XCR0, if there is one.
unsafe fn control() -> [u64; 3] {
    let (cr0, cr4): (u64, u64);
    asm!("mov {}, cr0", "mov {}, cr4", out(reg) cr0, out(reg) cr4, options(nomem, nostack, preserves_flags));
    let mut extended = 0;
    if cr4 & OSXSAVE != 0 {
        let (low, high): (u32, u32);
        asm!("xgetbv", in("ecx") 0, out("eax") low, out("edx") high, options(nomem, nostack, preserves_flags));
        extended = u64::from(high) << 32 | u64::from(low);
    }
    [cr0, cr4, extended]
}

/// The second processor comes here from whoever started it, and stays.
///
/// # Safety
///
/// On that processor, after [`prepare`], and once.
#[unsafe(naked)]
pub unsafe extern "C" fn enter() -> ! {
    naked_asm!(
        "cli",
        "cld",
        "mov rsp, qword ptr [rip + {stack} + 8]",
        "xor ebp, ebp",
        "call {live}",
        "ud2",
        stack = sym STACK,
        live = sym live,
    )
}

unsafe extern "sysv64" fn live() -> ! {
    // What the first may use, this may: code that was made for what that one has runs here.
    let [cr0, cr4, extended] = [0, 1, 2].map(|i| CONTROL[i].load(Ordering::Relaxed));
    asm!("mov cr0, {}", "mov cr4, {}", in(reg) cr0, in(reg) cr4, options(nostack));
    if cr4 & OSXSAVE != 0 {
        asm!("xsetbv", in("ecx") 0, in("eax") extended as u32, in("edx") (extended >> 32) as u32, options(nostack));
    }
    // As after a reset, which is not what starts a processor: to nearest, and no exceptions.
    let plain = 0x1F80u32;
    asm!("ldmxcsr [{}]", in(reg) &plain, options(readonly, nostack, preserves_flags));
    make_table();
    load_table();
    let Some(apic) = Apic::find() else {
        fail(format_args!("its local APIC is off"));
    };
    apic.turn_on(SPURIOUS);
    // How fast its timer is, in 2 ms.
    apic.set_timer(None);
    let hz = HZ.load(Ordering::Relaxed);
    apic.start_timer(u32::MAX);
    let start = now();
    while now() - start < hz / 500 {
        spin_loop();
    }
    let (ticks, counts) = (u32::MAX - apic.timer_left(), now() - start);
    apic.start_timer(0);
    if ticks == 0 {
        fail(format_args!("its timer does not run"));
    }
    apic.set_timer(Some(VECTOR));
    let rate = ((u64::from(ticks) as u128) << 32) / u128::from(counts);
    SECOND.rate.store((rate as u64).max(1), Ordering::Relaxed);
    FIRST.sender.store(apic.raw(), Ordering::Relaxed);
    let to = u64::from(apic.id()) << 8 | u64::from(VECTOR);
    SECOND.ring.store(to, Ordering::Relaxed);
    STATE.store(READY, Ordering::SeqCst);
    answer_tests(hz);
    STATE.store(TESTED, Ordering::SeqCst);
    while STATE.load(Ordering::Acquire) != WORKS {
        (&SECOND).sleep(None);
    }
    // The first may have changed what code may do since this last looked at the tables.
    asm!("mov {0}, cr3", "mov cr3, {0}", out(reg) _, options(nostack, preserves_flags));
    let [job, with] = [0, 1].map(|i| JOB[i].load(Ordering::Relaxed));
    // SAFETY: `give` has put it there.
    let job = core::mem::transmute::<usize, Job>(job);
    job(with as *mut ());
    loop {
        asm!("cli", "hlt", options(nomem, nostack));
    }
}

pub type Job = unsafe extern "C" fn(*mut ());

/// What the second processor is to do from now on, after [`self_test`]. There is nothing more for it after that.
///
/// # Safety
///
/// `job` may be called with `with` on another processor, at any time from now on, and everything that it uses stays.
pub unsafe fn give(job: Job, with: *mut ()) {
    JOB[0].store(job as *const () as usize, Ordering::Relaxed);
    JOB[1].store(with as usize, Ordering::Relaxed);
    STATE.store(WORKS, Ordering::SeqCst);
    (&SECOND).wake();
}

// ---- the test -----------------------------------------------------------

/// What the first asks for: the clock, by all numbers up to [`CLOCKS`], and these.
const LOCK: u32 = CLOCKS + 1;
const RING: u32 = LOCK + 1;
const TIMER: u32 = RING + 1;
const WAKE: u32 = TIMER + 1;
const LAST: u32 = WAKE + WAKES - 1;

static ASKED: AtomicU32 = AtomicU32::new(0);
static ANSWERED: AtomicU32 = AtomicU32::new(0);
static TIME: AtomicU64 = AtomicU64::new(0);
static RUNG: AtomicU32 = AtomicU32::new(0);
/// The test has failed, so the second is to halt for good, and not to go on spinning.
static NOT_WANTED: AtomicBool = AtomicBool::new(false);

/// A lock, and what it keeps. Without it some of the counts would be lost.
struct Kept(AtomicU32, UnsafeCell<u32>);
// SAFETY: the number is only used by who has the lock.
unsafe impl Sync for Kept {}
static KEPT: Kept = Kept(AtomicU32::new(0), UnsafeCell::new(0));

fn count_together() {
    for _ in 0..LOCKS {
        while KEPT.0.swap(1, Ordering::Acquire) != 0 {
            spin_loop();
        }
        // SAFETY: this has the lock.
        unsafe {
            let n = KEPT.1.get();
            n.write_volatile(n.read_volatile() + 1);
        }
        KEPT.0.store(0, Ordering::Release);
    }
}

/// For the first processor's handler: the second has interrupted it.
pub fn rung() {
    RUNG.fetch_add(1, Ordering::Relaxed);
}

/// The second's half of it.
fn answer_tests(hz: u64) {
    let mut done = 0;
    while done != LAST {
        // Only the wakes are to end a halt.
        if done < WAKE - 1 {
            if NOT_WANTED.load(Ordering::Relaxed) {
                fail(format_args!("its test has failed"));
            }
            spin_loop();
        } else {
            let limit = now() + hz;
            while !SECOND.take() {
                if now() >= limit {
                    fail(format_args!("an interrupt of the first's did not come"));
                }
                SECOND.halt_second(Some(limit));
            }
        }
        let asked = ASKED.load(Ordering::Acquire);
        if asked == done {
            continue;
        }
        match asked {
            LOCK => count_together(),
            RING => {
                // As if the first halted.
                FIRST.halts.store(true, Ordering::SeqCst);
                (&FIRST).wake();
            }
            TIMER => {
                let due = now() + hz / 1000;
                while now() < due {
                    SECOND.halt_second(Some(due));
                }
            }
            _ => {}
        }
        TIME.store(now(), Ordering::Relaxed);
        done = asked;
        ANSWERED.store(done, Ordering::Release);
    }
}

/// How the test went, in ns.
#[derive(Clone, Copy, Debug)]
pub struct Trial {
    /// How long it takes to wake the second and hear from it, half of the times.
    pub wake: u64,
    /// How late its timer is.
    pub late: u64,
}

impl fmt::Display for Trial {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(
            f,
            "the lock holds, the clocks agree, {} ns to wake it and hear of that, its timer {} ns late",
            self.wake, self.late
        )
    }
}

/// Whether the two processors can work together: the first's half, once [`enter`] is called on the second. Nothing is relied on that was
/// not seen here.
pub fn self_test() -> Result<Trial, &'static str> {
    try_out().inspect_err(|_| NOT_WANTED.store(true, Ordering::Relaxed))
}

fn try_out() -> Result<Trial, &'static str> {
    let hz = HZ.load(Ordering::Relaxed);
    // So long that only what never comes takes longer, on a busy computer too.
    let wait = |what: &dyn Fn() -> bool, missing| {
        let limit = now() + 5 * hz;
        while !what() {
            if let Some(why) = failed() {
                return Err(why);
            }
            if now() > limit {
                return Err(missing);
            }
            spin_loop();
        }
        Ok(())
    };
    let ask = |n: u32, missing| {
        ASKED.store(n, Ordering::Release);
        wait(&|| ANSWERED.load(Ordering::Acquire) == n, missing)?;
        Ok(TIME.load(Ordering::Relaxed))
    };
    wait(
        &|| STATE.load(Ordering::Acquire) >= READY,
        "the processor did not start",
    )?;
    for n in 1..=CLOCKS {
        let before = now();
        let between = ask(n, "the processor stopped")?;
        if between + hz / APART < before || between > now() + hz / APART {
            return Err("the two processors' clocks do not agree");
        }
    }
    ASKED.store(LOCK, Ordering::Release);
    count_together();
    ask(LOCK, "the processor stopped at the lock")?;
    // SAFETY: both are done with it.
    if unsafe { KEPT.1.get().read_volatile() } != 2 * LOCKS {
        return Err("a lock between the two processors does not hold");
    }
    let before = RUNG.load(Ordering::Relaxed);
    ask(RING, "the processor stopped before it rang")?;
    wait(
        &|| RUNG.load(Ordering::Relaxed) != before,
        "an interrupt of the second's did not come",
    )?;
    FIRST.halts.store(false, Ordering::SeqCst);
    FIRST.take();
    let start = now();
    let timer = ask(TIMER, "the processor's timer does not end its halt")?;
    let ns = |counts: u64| (u128::from(counts) * 1_000_000_000 / u128::from(hz)) as u64;
    let late = ns((timer.saturating_sub(start)).saturating_sub(hz / 1000));
    let mut wakes = [0; WAKES as usize];
    for (n, time) in (WAKE..).zip(&mut wakes) {
        // It is about to halt, or does.
        let halts = || SECOND.halts.load(Ordering::SeqCst);
        wait(&halts, "the processor did not halt")?;
        let start = now();
        ASKED.store(n, Ordering::Release);
        (&SECOND).wake();
        ask(n, "the processor did not wake")?;
        *time = now() - start;
        // Its timer ends the halt after a second, and then it finds what it was woken for.
        if *time > hz / 2 {
            return Err("an interrupt of the first's did not come");
        }
    }
    wakes.sort_unstable();
    wait(
        &|| STATE.load(Ordering::Acquire) >= TESTED,
        "the processor stopped after its test",
    )?;
    Ok(Trial {
        wake: ns(wakes[WAKES as usize / 2]),
        late,
    })
}
