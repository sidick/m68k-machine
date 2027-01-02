//! What this board asks of its boot loader: the Limine boot protocol, base revision 6, as its
//! specification describes it (<https://github.com/Limine-Bootloader/limine-protocol>, 0BSD).
//!
//! The loader looks through the loaded image for the requests' magic numbers and stores the
//! address of its answer in each before it starts us. Pointers it hands over are virtual ones.

use core::ffi::{c_char, CStr};
use core::ptr::{addr_of, null, read_volatile};
use core::sync::atomic::{AtomicU64, Ordering};

const COMMON: [u64; 2] = [0xc7b1_dd30_df4c_8b88, 0x0a82_e883_a194_f07b];

#[repr(C, align(8))]
pub struct Request<T: 'static> {
    id: [u64; 4],
    revision: u64,
    response: *const T,
}

impl<T> Request<T> {
    const fn new(a: u64, b: u64) -> Self {
        Request {
            id: [COMMON[0], COMMON[1], a, b],
            revision: 0,
            response: null(),
        }
    }
}

#[repr(C, align(8))]
struct StackRequest(Request<u64>, u64);

/// The flags stay 0, for APICs in the mode that they have without this request. It makes the loader start the other processors.
#[repr(C, align(8))]
struct ProcessorsRequest(Request<Processors>, u64);

#[repr(C)]
struct InternalModule {
    path: *const c_char,
    string: *const c_char,
    flags: u64,
}

#[repr(C, align(8))]
struct ModuleRequest {
    request: Request<Modules>,
    count: u64,
    modules: *const [*const InternalModule; 6],
}

// SAFETY: written by the loader before anything of ours runs, and only read after.
unsafe impl<T> Sync for Request<T> {}
unsafe impl Sync for StackRequest {}
unsafe impl Sync for ProcessorsRequest {}
unsafe impl Sync for ModuleRequest {}
unsafe impl Sync for InternalModule {}

/// What the loader needs for `MachineBus`, which is built by value.
const STACK: u64 = 1 << 20;

const fn module(path: &'static CStr) -> InternalModule {
    // Not marked as required: one that is missing is for the board to report.
    InternalModule {
        path: path.as_ptr(),
        string: c"".as_ptr(),
        flags: 0,
    }
}
static KICKSTART: InternalModule = module(c"KICKSTART.ROM");
static DRIVERS: InternalModule = module(c"DRIVERS.ROM");
static CONFIG: InternalModule = module(c"M68K.CFG");
static ISO: InternalModule = module(c"AMIGA.ISO");
static PPC_ROM: InternalModule = module(c"PPC.ROM");
static PPC_LIBRARY: InternalModule = module(c"POWERPC.LIBRARY");
#[repr(transparent)]
struct List([*const InternalModule; 6]);
// SAFETY: as above.
unsafe impl Sync for List {}
static LIST: List = List([&KICKSTART, &DRIVERS, &CONFIG, &ISO, &PPC_ROM, &PPC_LIBRARY]);

#[used]
static mut REVISION: [u64; 3] = [0xf956_2b2d_5c95_a6c8, 0x6a7b_3849_4453_6bdc, 6];
#[used]
static mut STACK_SIZE: StackRequest = StackRequest(
    Request::new(0x224e_f046_0a8e_8926, 0xe1cb_0fc2_5f46_ea3d),
    STACK,
);
#[used]
static mut HHDM: Request<Hhdm> = Request::new(0x48dc_f1cb_8ad2_b852, 0x6398_4e95_9a98_244b);
#[used]
static mut MEMMAP: Request<Memmap> = Request::new(0x67cf_3d9d_378a_806f, 0xe304_acdf_c50c_3c62);
#[used]
static mut FRAMEBUFFER: Request<Framebuffers> =
    Request::new(0x9d58_27dc_d881_dd75, 0xa314_8604_f6fa_b11b);
#[used]
static mut RSDP: Request<Rsdp> = Request::new(0xc5e7_7b6b_397e_7b43, 0x2763_7845_accd_cf3c);
#[used]
static mut FIRMWARE: Request<Firmware> = Request::new(0x8c2f_75d9_0bef_28a8, 0x7045_a468_8eac_00c3);
#[used]
static mut PROCESSORS: ProcessorsRequest = ProcessorsRequest(
    Request::new(0x95a6_7b81_9a1b_857e, 0xa0b6_1b72_3b6a_73e0),
    0,
);
#[used]
static mut MODULES: ModuleRequest = ModuleRequest {
    request: Request {
        id: [
            COMMON[0],
            COMMON[1],
            0x3e7e_2797_02be_32af,
            0xca1c_4f3b_d128_0cee,
        ],
        revision: 1,
        response: null(),
    },
    count: 6,
    modules: &LIST.0,
};

#[repr(C)]
struct Hhdm {
    revision: u64,
    offset: u64,
}
#[repr(C)]
struct Rsdp {
    revision: u64,
    address: u64,
}
#[repr(C)]
struct Firmware {
    revision: u64,
    kind: u64,
}
#[repr(C)]
struct Memmap {
    revision: u64,
    count: u64,
    entries: *const &'static Region,
}
#[repr(C)]
struct Framebuffers {
    revision: u64,
    count: u64,
    list: *const &'static Framebuffer,
}
#[repr(C)]
struct Modules {
    revision: u64,
    count: u64,
    list: *const &'static File,
}

#[repr(C)]
struct Processors {
    revision: u64,
    flags: u32,
    own: u32,
    count: u64,
    list: *const &'static Processor,
}

/// `struct limine_mp_info`: one of the PC's processors, which waits for [`Self::go`] if it is not this one.
#[repr(C)]
pub struct Processor {
    acpi: u32,
    /// Its local APIC's number.
    pub id: u32,
    /// The loader's.
    stack: AtomicU64,
    start: AtomicU64,
    argument: u64,
}

impl Processor {
    /// It goes there, once, on a stack of [`STACK`] bytes, in the state in which this one was started.
    pub fn go(&self, to: *const ()) {
        self.start.store(to as u64, Ordering::SeqCst);
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Region {
    pub base: u64,
    pub len: u64,
    pub kind: u64,
}
impl Region {
    pub const USABLE: u64 = 0;
    pub const RESERVED: u64 = 1;
    pub const BAD: u64 = 4;
    pub const FRAMEBUFFER: u64 = 7;
    pub fn end(&self) -> u64 {
        self.base.saturating_add(self.len)
    }
}

#[repr(C)]
pub struct Framebuffer {
    pub address: *mut u8,
    pub width: u64,
    pub height: u64,
    pub pitch: u64,
    pub bpp: u16,
    pub memory_model: u8,
    pub red: (u8, u8),
    pub green: (u8, u8),
    pub blue: (u8, u8),
}

impl Framebuffer {
    /// Whether pixels are 0x00RRGGBB, as the renderer has them and nearly every PC.
    pub fn usable(&self) -> bool {
        self.bpp == 32 && (self.red.1, self.green.1, self.blue.1) == (16, 8, 0)
    }

    fn at(&self, x: usize, y: usize, count: usize) -> *mut u32 {
        assert!(x + count <= self.width as usize && y < self.height as usize);
        // SAFETY: within the framebuffer, by the assertion.
        unsafe { self.address.add(y * self.pitch as usize + x * 4) }.cast()
    }

    /// Some pixels of a line.
    pub fn put(&self, x: usize, y: usize, line: &[u32]) {
        let at = self.at(x, y, line.len());
        // SAFETY: so many pixels are there.
        unsafe { core::ptr::copy_nonoverlapping(line.as_ptr(), at, line.len()) };
    }

    /// The same colour for `count` pixels of a line, or for those of them that there are.
    pub fn fill(&self, x: usize, y: usize, count: usize, colour: u32) {
        let count = count.min((self.width as usize).saturating_sub(x));
        if count == 0 || y >= self.height as usize {
            return;
        }
        let at = self.at(x, y, count);
        for n in 0..count {
            // SAFETY: as above.
            unsafe { at.add(n).write_volatile(colour) };
        }
    }
}

/// `struct limine_file`, as far as it is used.
#[repr(C)]
struct File {
    revision: u64,
    address: *const u8,
    size: u64,
    path: *const c_char,
}

/// The loader's answer to one request.
fn answer<T>(request: *const Request<T>) -> Option<&'static T> {
    // SAFETY: a request of this module. The loader has put null or the address of its answer
    // there, in memory that this board never uses for anything else. Volatile, as the compiler
    // sees nobody write it.
    unsafe { read_volatile(addr_of!((*request).response)).as_ref() }
}

/// Whether the loader knows the revision that all of this is written for.
pub fn supported() -> bool {
    // SAFETY: as in `answer`.
    unsafe { read_volatile(addr_of!(REVISION[2])) == 0 }
}

/// What to add to a physical address of memory to get to it.
pub fn direct_map() -> Option<u64> {
    answer(addr_of!(HHDM)).map(|a| a.offset)
}

pub fn memory() -> &'static [&'static Region] {
    // SAFETY, here and below: the loader's array of so many pointers, none of them null.
    answer(addr_of!(MEMMAP)).map_or(&[], |a| unsafe {
        core::slice::from_raw_parts(a.entries, a.count as usize)
    })
}

pub fn framebuffer() -> Option<&'static Framebuffer> {
    let all = answer(addr_of!(FRAMEBUFFER))?;
    unsafe { core::slice::from_raw_parts(all.list, all.count as usize) }
        .first()
        .copied()
}

/// This processor's number, and all that there are, this one included. None at all if the loader does not know of any.
pub fn processors() -> (u32, &'static [&'static Processor]) {
    // SAFETY: the request comes first in it, and below as for the memory map.
    answer(unsafe { addr_of!(PROCESSORS.0) }).map_or((0, &[]), |a| {
        let all = unsafe { core::slice::from_raw_parts(a.list, a.count as usize) };
        (a.own, all)
    })
}

/// The physical address of ACPI's root pointer.
pub fn rsdp() -> Option<u64> {
    // Since revision 4 of the protocol its virtual one.
    answer(addr_of!(RSDP))?.address.checked_sub(direct_map()?)
}

pub fn firmware() -> &'static str {
    match answer(addr_of!(FIRMWARE)).map(|a| a.kind) {
        Some(0) => "BIOS",
        Some(1) => "32-bit UEFI",
        Some(2) => "64-bit UEFI",
        _ => "unknown firmware",
    }
}

/// A file that the loader has read for us, by its name: those of [`LIST`], which are beside the
/// board's own, and any that `limine.conf` has a `module_path` for.
pub fn file(name: &str) -> Option<&'static [u8]> {
    // SAFETY: the request comes first in it.
    let all = answer(unsafe { addr_of!(MODULES.request) })?;
    let files = unsafe { core::slice::from_raw_parts(all.list, all.count as usize) };
    files.iter().find_map(|f| {
        let path = unsafe { CStr::from_ptr(f.path) }.to_bytes();
        let last = path.rsplit(|&b| b == b'/').next()?;
        last.eq_ignore_ascii_case(name.as_bytes())
            .then(|| unsafe { core::slice::from_raw_parts(f.address, f.size as usize) })
    })
}
