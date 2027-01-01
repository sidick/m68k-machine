//! The two real cores, `m68k-vp` and `ppc-vp`, each on a thread of its own over one RAM, interpreted and as native code, with
//! `machine_core::link` between them (`docs/smp-plan.md` section 7.2). Nothing of an Amiga, so this runs anywhere.
//!
//! Every rule has a test that fails without it: a mistake is put in, and has to show. Where a host's own order of accesses hides one, the
//! test says so.
//!
//! What is *not* promised: on aarch64 a 68k that gives back a lock with a plain store has no barrier before that, as on a PiStorm
//! (section 5.2). So the guest code here has a `NOP` and a `sync` there.
#![cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]

use m68k_vp::{VpBus, VpCore, VpCpu, VpExit};
use machine_core::link::{Host, Leave, Link, Main, Request, Second, Sleep, Watched};
use ppc_vp::{Ppc, Stop};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// The mistakes.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
struct Wrong {
    /// `TAS` and `CAS` read, and then write.
    tas: bool,
    /// `stwcx.` stores whatever is there.
    stwcx: bool,
    /// `NOP` is nothing.
    nop: bool,
    /// Longwords are written by bytes.
    bytes: bool,
}

const SIZE: usize = 1 << 16;

/// Only the address is kept, as in the machine.
#[derive(Clone, Copy)]
struct Ram(NonNull<u8>);

// SAFETY: every access is volatile or atomic, of memory that is never given back (`docs/smp-plan.md` section 5.1).
unsafe impl Send for Ram {}
unsafe impl Sync for Ram {}

impl Ram {
    fn new() -> Ram {
        let layout = std::alloc::Layout::from_size_align(SIZE, 4096).unwrap();
        // SAFETY: the size is not 0.
        Ram(NonNull::new(unsafe { std::alloc::alloc_zeroed(layout) }).unwrap())
    }
    fn at<const N: usize>(self, addr: u32) -> NonNull<[u8; N]> {
        let at = addr as usize;
        assert!(at + N <= SIZE, "{addr:#x}");
        // SAFETY: it is within the memory.
        unsafe { self.0.add(at) }.cast()
    }
    fn read<const N: usize>(self, addr: u32) -> [u8; N] {
        // SAFETY: `at` has looked.
        unsafe { self.at(addr).read_volatile() }
    }
    fn write<const N: usize>(self, addr: u32, bytes: [u8; N]) {
        // SAFETY: as above.
        unsafe { self.at(addr).write_volatile(bytes) };
    }
    fn long(self, addr: u32) -> u32 {
        u32::from_be_bytes(self.read(addr))
    }
    fn words(self, addr: u32, words: &[u32]) {
        for (i, word) in words.iter().enumerate() {
            self.write(addr + 4 * i as u32, word.to_be_bytes());
        }
    }
    fn page(self, addr: u32) -> NonNull<u8> {
        self.at::<4096>(addr & !4095).cast()
    }
}

/// An address from here on is a device's: the 68k's side has it, and counts the accesses.
const DEVICE: u32 = 0x1000_0000;

struct Bus68<'a> {
    ram: Ram,
    wrong: Wrong,
    /// Where the doorbell is.
    main: Option<&'a mut Main<'a, Std>>,
}

impl VpBus for Bus68<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        self.ram.read::<1>(addr)[0]
    }
    fn read16(&mut self, addr: u32) -> u16 {
        u16::from_be_bytes(self.ram.read(addr))
    }
    fn read32(&mut self, addr: u32) -> u32 {
        self.ram.long(addr)
    }
    fn write8(&mut self, addr: u32, v: u8) {
        self.ram.write(addr, [v]);
    }
    fn write16(&mut self, addr: u32, v: u16) {
        self.ram.write(addr, v.to_be_bytes());
    }
    fn write32(&mut self, addr: u32, v: u32) {
        if self.wrong.bytes {
            for (i, byte) in v.to_be_bytes().into_iter().enumerate() {
                self.ram.write(addr + i as u32, [byte]);
            }
        } else {
            self.ram.write(addr, v.to_be_bytes());
        }
    }
    fn write_control(&mut self, _: u16, _: u32) {
        if let Some(main) = &mut self.main {
            main.ring();
        }
    }
    fn beside_another(&self) -> bool {
        !self.wrong.nop
    }
    fn lend_page(&mut self, addr: u32) -> Option<m68k_vp::HostPage> {
        // SAFETY: the memory stays, and is never another.
        (!self.wrong.bytes).then(|| unsafe { m68k_vp::HostPage::new(self.ram.page(addr), true) })
    }
    fn lock_page(&mut self, addr: u32) -> Option<m68k_vp::HostPage> {
        // SAFETY: as above.
        (!self.wrong.tas).then(|| unsafe { m68k_vp::HostPage::new(self.ram.page(addr), true) })
    }
    fn map_generation(&self) -> u64 {
        1
    }
}

struct BusPpc<'a, 'l> {
    ram: Ram,
    wrong: Wrong,
    second: Option<&'a mut Second<'l, Std>>,
    leave: Option<Leave>,
}

impl BusPpc<'_, '_> {
    fn ask(&mut self, address: u32, size: u32, write: Option<u32>) -> Option<u32> {
        let request = Request {
            address,
            size,
            write,
        };
        let answer = self.second.as_mut()?.request(request);
        self.leave = answer.err();
        answer.ok()
    }
}

impl ppc_vp::Bus for BusPpc<'_, '_> {
    fn fetch(&mut self, addr: u32) -> Option<u32> {
        Some(self.ram.long(addr))
    }
    fn read8(&mut self, addr: u32) -> Option<u8> {
        Some(self.ram.read::<1>(addr)[0])
    }
    fn read16(&mut self, addr: u32) -> Option<u16> {
        Some(u16::from_be_bytes(self.ram.read(addr)))
    }
    fn read32(&mut self, addr: u32) -> Option<u32> {
        if addr >= DEVICE {
            return self.ask(addr, 4, None);
        }
        Some(self.ram.long(addr))
    }
    fn write8(&mut self, addr: u32, v: u8) -> Option<()> {
        self.ram.write(addr, [v]);
        Some(())
    }
    fn write16(&mut self, addr: u32, v: u16) -> Option<()> {
        self.ram.write(addr, v.to_be_bytes());
        Some(())
    }
    fn write32(&mut self, addr: u32, v: u32) -> Option<()> {
        if addr >= DEVICE {
            return self.ask(addr, 4, Some(v)).map(|_| ());
        }
        self.ram.write(addr, v.to_be_bytes());
        Some(())
    }
    fn store_conditional(&mut self, addr: u32, old: u32, new: u32) -> Option<bool> {
        if self.wrong.stwcx {
            return self.write32(addr, new).map(|()| true);
        }
        // SAFETY: the word is in the memory, and aligned, or the core would not ask.
        let word = unsafe { AtomicU32::from_ptr(self.ram.at::<4>(addr).as_ptr().cast()) };
        Some(
            word.compare_exchange(old.to_be(), new.to_be(), SeqCst, SeqCst)
                .is_ok(),
        )
    }
    fn lend_page(&mut self, addr: u32) -> Option<ppc_vp::HostPage> {
        // SAFETY: as for the 68k.
        (addr < DEVICE).then(|| unsafe { ppc_vp::HostPage::new(self.ram.page(addr), true) })
    }
    fn map_generation(&self) -> u64 {
        1
    }
    fn time_base(&mut self) -> u64 {
        0
    }
}

/// `f` with a 68k at [`CODE_68K`].
fn with_68k(native: bool, f: impl FnOnce(&mut VpCore)) {
    use m68k_vp::jit::{Jit, JitTables};
    use m68k_vp::{BlockCache, BlockSlot, IrInstr};
    let (mut slots, mut ops) = (vec![BlockSlot::EMPTY; 1024], vec![IrInstr::EMPTY; 16384]);
    let mut cpu = VpCpu::new();
    let mut core = VpCore::new(&mut cpu, BlockCache::new(&mut slots, &mut ops));
    let mut code = vp_jit::hosted::HostedCode::new(1 << 22).expect("memory for code");
    let mut tables = Box::new_uninit();
    if native {
        core.jit = Jit::new(&mut code, JitTables::new(&mut tables));
        assert!(core.jit.is_some());
    }
    core.cpu.sys = 0x2700;
    core.cpu.cacr = 0x8000;
    core.cpu.flush_pending = true;
    core.cpu.r[15] = 0xF000;
    core.cpu.pc = CODE_68K;
    f(&mut core);
}

/// `f` with a PowerPC at [`CODE_PPC`], which returns to [`BACK`].
fn with_ppc(native: bool, f: impl FnOnce(&mut Ppc)) {
    use ppc_vp::cache::MAX_OPS;
    use ppc_vp::jit::{Jit, JitTables};
    use ppc_vp::{BlockCache, BlockSlot, IrInstr};
    let mut slots = vec![BlockSlot::EMPTY; 1024];
    let mut ops = vec![IrInstr::EMPTY; 64 * MAX_OPS];
    let mut ppc = Ppc::new(BlockCache::new(&mut slots, &mut ops));
    let mut code = vp_jit::hosted::HostedCode::new(1 << 22).expect("memory for code");
    let mut tables = Box::new_uninit();
    if native {
        ppc.jit = Jit::new(&mut code, JitTables::new(&mut tables));
        assert!(ppc.jit.is_some());
    }
    ppc.set_stubs(BACK..BACK + 4);
    ppc.state.lr = BACK;
    ppc.state.pc = CODE_PPC;
    f(&mut ppc);
}

const BACK: u32 = 0x100;
const CODE_68K: u32 = 0x1000;
const CODE_PPC: u32 = 0x2000;
const LOCK: u32 = 0x8000;
const COUNTER: u32 = 0x9000;
/// How long it takes at most: of a test that is right, on a computer that has much else to do; and of one with a mistake, which may
/// fail by standing still.
const PATIENCE: [Duration; 2] = [Duration::from_secs(60), Duration::from_secs(5)];

/// Runs both programs to their ends, or until [`PATIENCE`] is over. Whether both got there. `set` gives the registers.
fn both(
    ram: Ram,
    native: bool,
    wrong: Wrong,
    code: (&[u16], &[u32]),
    set: impl Fn(&mut [u32; 32], &mut [u32; 32]) + Sync,
) -> bool {
    for (i, word) in code.0.iter().enumerate() {
        ram.write(CODE_68K + 2 * i as u32, word.to_be_bytes());
    }
    ram.words(CODE_PPC, code.1);
    let (start, ready, stuck) = (Instant::now(), AtomicU32::new(0), AtomicBool::new(false));
    // Both begin together, or one is done before the other is there.
    let together = || {
        ready.fetch_add(1, SeqCst);
        while ready.load(SeqCst) < 2 {
            std::hint::spin_loop();
        }
    };
    let late = || {
        let late = start.elapsed() > PATIENCE[usize::from(wrong != Wrong::default())];
        stuck.fetch_or(late, SeqCst);
        late
    };
    std::thread::scope(|scope| {
        scope.spawn(|| {
            with_ppc(native, |ppc| {
                set(&mut [0; 32], &mut ppc.state.gpr);
                let mut bus = BusPpc {
                    ram,
                    wrong,
                    second: None,
                    leave: None,
                };
                together();
                loop {
                    match ppc.run(&mut bus, 1 << 16).0 {
                        Stop::Limit if late() => break,
                        Stop::Limit => {}
                        Stop::Stub => break,
                        why => panic!("PowerPC: {why:?} at {:#x}", ppc.state.pc),
                    }
                }
            });
        });
        with_68k(native, |core| {
            set(&mut core.cpu.r, &mut [0; 32]);
            let mut bus = Bus68 {
                ram,
                wrong,
                main: None,
            };
            together();
            loop {
                match core.run(&mut bus, 1 << 16, &[]).exit {
                    VpExit::BudgetExhausted if late() => break,
                    VpExit::BudgetExhausted => {}
                    VpExit::Stopped => break,
                    exit => panic!("68k: {exit:?} at {:#x}", core.cpu.pc),
                }
            }
        });
    });
    !stuck.load(SeqCst)
}

/// A lock and a counter under it. A0 is the lock, A1 the counter, D1 how often.
const LOCK_68K: [u16; 9] = [
    0x4AD0, // loop: tas (a0)
    0x6BFC, //       bmi.s loop
    0x5291, //       addq.l #1,(a1)
    0x4E71, //       nop
    0x4210, //       clr.b (a0)
    0x5381, //       subq.l #1,d1
    0x66F2, //       bne.s loop
    0x4E72, 0x2700, // stop #$2700
];
/// The same, on the word whose first byte the 68k's `TAS` sets. r3 is the lock, r4 the counter, r5 how often.
const LOCK_PPC: [u32; 16] = [
    0x7CA9_03A6, //       mtctr r5
    0x7CC0_1828, // loop: lwarx r6,0,r3
    0x74C7_8000, //       andis. r7,r6,0x8000
    0x4082_FFF8, //       bne loop
    0x64C6_8000, //       oris r6,r6,0x8000
    0x7CC0_192D, //       stwcx. r6,0,r3
    0x4082_FFEC, //       bne loop
    0x4C00_012C, //       isync
    0x80E4_0000, //       lwz r7,0(r4)
    0x38E7_0001, //       addi r7,r7,1
    0x90E4_0000, //       stw r7,0(r4)
    0x7C00_04AC, //       sync
    0x38C0_0000, //       li r6,0
    0x98C3_0000, //       stb r6,0(r3)
    0x4200_FFCC, //       bdnz loop
    0x4E80_0020, //       blr
];

/// How many of the counts are missing, or `None` if nobody had the lock in the end.
fn lock(native: bool, wrong: Wrong, each: u32) -> Option<u32> {
    let ram = Ram::new();
    let through = both(ram, native, wrong, (&LOCK_68K, &LOCK_PPC), |r, gpr| {
        (r[8], r[9], r[1]) = (LOCK, COUNTER, each);
        (gpr[3], gpr[4], gpr[5]) = (LOCK, COUNTER, each);
    });
    through.then(|| (2 * each).wrapping_sub(ram.long(COUNTER)))
}

/// `f` with a mistake in it has to go wrong sooner or later.
fn goes_wrong(what: &str, f: impl Fn(bool) -> bool) {
    let start = Instant::now();
    for i in 0.. {
        if f(i % 2 == 0) {
            eprintln!("{what}: found in {:?}, try {}", start.elapsed(), i + 1);
            return;
        }
        assert!(start.elapsed().as_secs() < 120, "{what}: went unseen");
    }
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "needs --release: a debug build may be too slow"
)]
fn a_lock_that_both_take_holds() {
    for native in [false, true] {
        for _ in 0..3 {
            assert_eq!(lock(native, Wrong::default(), 200_000), Some(0), "{native}");
        }
    }
    let tas = Wrong {
        tas: true,
        ..Wrong::default()
    };
    goes_wrong("TAS by a read and a write", |native| {
        lock(native, tas, 200_000) != Some(0)
    });
    let stwcx = Wrong {
        stwcx: true,
        ..Wrong::default()
    };
    goes_wrong("stwcx. without the comparison", |native| {
        lock(native, stwcx, 200_000) != Some(0)
    });
}

/// Both add to one word, the 68k with `CAS`.
const ADD_68K: [u16; 10] = [
    0x2010, //               move.l (a0),d0
    0x2400, //         loop: move.l d0,d2
    0x5282, //               addq.l #1,d2
    0x0ED0, 0x0080, //       cas.l d0,d2,(a0)
    0x66F6, //               bne.s loop
    0x5381, //               subq.l #1,d1
    0x66F2, //               bne.s loop
    0x4E72, 0x2700, //       stop #$2700
];
const ADD_PPC: [u32; 7] = [
    0x7CA9_03A6, //       mtctr r5
    0x7CC0_1828, // loop: lwarx r6,0,r3
    0x38C6_0001, //       addi r6,r6,1
    0x7CC0_192D, //       stwcx. r6,0,r3
    0x4082_FFF4, //       bne loop
    0x4200_FFF0, //       bdnz loop
    0x4E80_0020, //       blr
];

/// How many are missing, or `None` if it took too long, which says nothing.
fn add(native: bool, wrong: Wrong, each: u32) -> Option<u32> {
    let ram = Ram::new();
    let through = both(ram, native, wrong, (&ADD_68K, &ADD_PPC), |r, gpr| {
        (r[8], r[1]) = (COUNTER, each);
        (gpr[3], gpr[5]) = (COUNTER, each);
    });
    through.then(|| (2 * each).wrapping_sub(ram.long(COUNTER)))
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "needs --release: a debug build may be too slow"
)]
fn cas_and_stwcx_add_to_one_word() {
    for native in [false, true] {
        assert_eq!(add(native, Wrong::default(), 300_000), Some(0), "{native}");
    }
    let wrong = Wrong {
        tas: true,
        ..Wrong::default()
    };
    goes_wrong("CAS by a read and a write", |native| {
        add(native, wrong, 300_000).is_some_and(|n| n != 0)
    });
}

/// Store buffering: each writes its own word and reads the other's, in rounds. With `NOP` and `sync` between the two at least one sees the
/// other's write. The PowerPC's own part has its barrier always; that of the 68k can be left out.
///
/// A0 mine, A1 the other's, A2 the other's round, A3 mine, A5 where what I saw goes, D0 this round, D1 the last.
/// Rounds are counted in the first byte of a word, so D3 is a round.
const ORDER_68K: [u16; 11] = [
    0xD083, // loop: add.l d3,d0
    0x2680, //       move.l d0,(a3)      I am in this round
    0xB092, // wait: cmp.l (a2),d0       and the other?
    0x62FC, //       bhi.s wait
    0x2080, //       move.l d0,(a0)
    0x4E71, //       nop
    0x1AD1, //       move.b (a1),(a5)+
    0xB081, //       cmp.l d1,d0
    0x66EE, //       bne.s loop
    0x4E72, 0x2700, // stop #$2700
];

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "needs --release: a debug build may be too slow"
)]
fn nop_and_sync_keep_a_store_before_a_load() {
    fn rounds(native: bool, wrong: Wrong, rounds: u32) -> Option<u32> {
        const MINE: u32 = 0x8000;
        const OTHERS: u32 = 0x8800;
        const AT: [u32; 2] = [0x9000, 0x9800];
        const SEEN: u32 = 0xA000; // two bytes for each round
        let ram = Ram::new();
        let other = [
            0x38C0_0000u32, //       li r6,0
            0x3CC6_0100,    // loop: addis r6,r6,0x100
            0x90C9_0000,    //       stw r6,0(r9)
            0x80E8_0000,    // wait: lwz r7,0(r8)
            0x7C07_3040,    //       cmplw r7,r6
            0x4180_FFF8,    //       blt wait
            0x90C3_0000,    //       stw r6,0(r3)
            0x7C00_04AC,    //       sync
            0x88E4_0000,    //       lbz r7,0(r4)
            0x98EA_0000,    //       stb r7,0(r10)
            0x394A_0001,    //       addi r10,r10,1
            0x7C06_2840,    //       cmplw r6,r5
            0x4082_FFD4,    //       bne loop
            0x4E80_0020,    //       blr
        ];
        let step = 1 << 24;
        let through = both(ram, native, wrong, (&ORDER_68K, &other), |r, gpr| {
            (r[0], r[1], r[3]) = (0, rounds * step, step);
            (r[8], r[9], r[10], r[11], r[13]) = (MINE, OTHERS, AT[1], AT[0], SEEN);
            (gpr[3], gpr[4], gpr[5]) = (OTHERS, MINE, rounds * step);
            (gpr[8], gpr[9], gpr[10]) = (AT[0], AT[1], SEEN + 0x800);
        });
        // Nobody saw the other's write of this round.
        let unseen = (1..=rounds)
            .filter(|n| {
                let seen = |base| u32::from(ram.read::<1>(base + n - 1)[0]);
                seen(SEEN) < *n && seen(SEEN + 0x800) < *n
            })
            .count() as u32;
        through.then_some(unseen)
    }
    let many = |native, wrong, times| {
        (0..times)
            .map(|_| rounds(native, wrong, 250))
            .sum::<Option<u32>>()
    };
    for native in [false, true] {
        assert_eq!(many(native, Wrong::default(), 200), Some(0), "{native}");
    }
    let wrong = Wrong {
        nop: true,
        ..Wrong::default()
    };
    goes_wrong("NOP without a barrier", |_| {
        many(true, wrong, 50).is_some_and(|n| n != 0)
    });
}

/// A longword of four equal bytes is never seen with two kinds of them.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "needs --release: a debug build may be too slow"
)]
fn a_longword_is_written_at_once() {
    fn torn(native: bool, wrong: Wrong) -> Option<u32> {
        let ram = Ram::new();
        // loop: move.l d2,(a0); move.l d3,(a0); subq.l #1,d1; bne.s loop; stop
        let code = [0x2082u16, 0x2083, 0x5381, 0x66F8, 0x4E72, 0x2700];
        let other = [
            0x7CA9_03A6u32, //       mtctr r5
            0x3900_0000,    //       li r8,0
            0x80C3_0000,    // loop: lwz r6,0(r3)
            0x54C7_403E,    //       rotlwi r7,r6,8
            0x7C06_3840,    //       cmplw r6,r7
            0x4182_0008,    //       beq +8
            0x3908_0001,    //       addi r8,r8,1
            0x4200_FFEC,    //       bdnz loop
            0x9104_0000,    //       stw r8,0(r4)
            0x4E80_0020,    //       blr
        ];
        let through = both(ram, native, wrong, (&code, &other), |r, gpr| {
            (r[1], r[2], r[3], r[8]) = (1_000_000, 0, !0, LOCK);
            (gpr[3], gpr[4], gpr[5]) = (LOCK, COUNTER, 1_000_000);
        });
        through.then(|| ram.long(COUNTER))
    }
    for native in [false, true] {
        assert_eq!(torn(native, Wrong::default()), Some(0), "{native}");
    }
    let wrong = Wrong {
        bytes: true,
        ..Wrong::default()
    };
    goes_wrong("a longword by bytes", |native| {
        torn(native, wrong).is_some_and(|n| n != 0)
    });
}

/// Sleep and wake with what the system has. The machine's own will be like this.
#[derive(Default)]
struct Nap {
    woken: AtomicBool,
    asleep: Mutex<()>,
    bell: Condvar,
    /// The 68k's: it has to come to a boundary.
    sleeps: AtomicU64,
}

fn now() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

impl Sleep for Nap {
    fn sleep(&self, until: Option<u64>) -> bool {
        self.sleeps.fetch_add(1, Relaxed);
        let mut guard = self.asleep.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if self.woken.swap(false, AcqRel) {
                return until.is_some_and(|t| now() >= t);
            }
            // Nothing here takes this long: it is a wake-up that was lost.
            let mut left = PATIENCE[0];
            if let Some(until) = until {
                left = Duration::from_nanos(until.saturating_sub(now()));
                if left.is_zero() {
                    return true;
                }
            }
            let (g, timeout) =
                (self.bell.wait_timeout(guard, left)).unwrap_or_else(|e| e.into_inner());
            guard = g;
            assert!(
                !timeout.timed_out() || until.is_some(),
                "nobody woke this one"
            );
        }
    }
    fn wake(&self) {
        self.woken.store(true, Release);
        drop(self.asleep.lock().unwrap_or_else(|e| e.into_inner()));
        self.bell.notify_one();
    }
}

struct Std;
impl Host for Std {
    type Word = AtomicU32;
    type Sleep = Nap;
}

/// The whole of it, as the machine will have it: the 68k gives the PowerPC numbers through RAM and rings, the PowerPC waits for that, asks for a
/// device, answers in RAM and rings back; the 68k's side stops the PowerPC now and then, and resets it in the middle of anything.
#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "needs --release: a debug build may be too slow"
)]
fn rings_requests_stops_and_resets_with_two_threads() {
    const WORD: u32 = 0x8000;
    const ANSWER: u32 = 0x8100;
    const PRIVATE: u32 = 0x8200;
    for seed in 1..=4u32 {
        let ram = Ram::new();
        let mut link = Link::<Std>::new(Nap::default(), Nap::default());
        let (main, mut second) = link.ends();
        std::thread::scope(|scope| {
            // Here, so that it is dropped if something is wrong below, and the other thread ends.
            let mut main = main;
            scope.spawn(move || {
                // What the PowerPC does when it is rung for: a device's longword, and twice what it was given.
                ram.words(
                    CODE_PPC,
                    &[
                        0x80C3_0000, // lwz r6,0(r3)
                        0x80E5_0000, // lwz r7,0(r5)
                        0x7CC6_3214, // add r6,r6,r6
                        0x7CC6_3A14, // add r6,r6,r7
                        0x90C4_0000, // stw r6,0(r4)
                        0x4E80_0020, // blr
                    ],
                );
                with_ppc(seed % 2 == 0, |ppc| {
                    let mut last = ram.long(WORD);
                    let mut work = |second: &mut Second<Std>| -> Result<(), Leave> {
                        loop {
                            second.boundary()?;
                            let changed = || ram.long(WORD) != last;
                            match second.watch(WORD, Some(now() + 50_000), changed)? {
                                Watched::Late => continue,
                                Watched::Rung | Watched::Changed => {}
                            }
                            second.started();
                            while !second.take_ring() {
                                second.wait(None)?;
                            }
                            last = ram.long(WORD);
                            // Alone with this, or the 68k's side says so.
                            let n = ram.long(PRIVATE);
                            ram.words(PRIVATE, &[n + 1]);
                            ppc.state.pc = CODE_PPC;
                            ppc.state.lr = BACK;
                            (ppc.state.gpr[3], ppc.state.gpr[4]) = (WORD, ANSWER);
                            ppc.state.gpr[5] = DEVICE;
                            let mut bus = BusPpc {
                                ram,
                                wrong: Wrong::default(),
                                second: Some(second),
                                leave: None,
                            };
                            let why = ppc.run(&mut bus, 100).0;
                            if let Some(leave) = bus.leave {
                                return Err(leave);
                            }
                            assert_eq!(why, Stop::Stub);
                            second.ring();
                        }
                    };
                    while work(&mut second) == Err(Leave::Reset) {
                        if second.reset().is_err() {
                            break;
                        }
                    }
                });
            });

            let (mut random, mut served) = (seed, 0);
            let mut chance = |n: u32| {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                random.is_multiple_of(n)
            };
            for round in 1..=20_000u32 {
                ram.words(WORD, &[round]);
                main.wrote(WORD, 4);
                main.ring();
                if chance(50) {
                    main.reset();
                    // Nobody is there now, and what was asked is forgotten.
                    ram.words(PRIVATE, &[0]);
                    main.let_go();
                    continue;
                }
                let mut stop = chance(4);
                while !main.rung() {
                    main.sleep(None, true);
                    assert!(!main.is_dead(), "the PowerPC's thread is gone");
                    if stop {
                        main.hold();
                        let before = ram.long(PRIVATE);
                        for _ in 0..200 {
                            assert_eq!(ram.long(PRIVATE), before);
                        }
                        main.go_on();
                        stop = false;
                    }
                    main.serve(|request| {
                        served += 1;
                        assert_eq!((request.address, request.write), (DEVICE, None));
                        round
                    });
                }
                main.ring_seen();
                assert_eq!(ram.long(ANSWER), 3 * round, "round {round}");
            }
            assert!(served > 19_000, "{served}");
            drop(main);
        });
    }
}
