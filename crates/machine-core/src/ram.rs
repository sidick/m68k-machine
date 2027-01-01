//! Guest RAM that others may hold a pointer into, and the numbers that say when such a pointer has had its day.
//!
//! A `&mut [u8]` promises that nothing else touches those bytes, which is untrue once a CPU core reads and writes
//! them by itself ([`crate::MachineBus::lend_page`], `docs/jit-plan.md` section 5.9), and more so once two do at the same
//! time (`docs/smp-plan.md` section 5.1). So the machine keeps only the address. What the guest reads and writes goes through
//! [`Region`], one access of the host's for each of the guest's, so that nobody sees half of one.

use core::marker::PhantomData;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, Ordering};

/// What is lent at a time: the smallest page of a 68040.
pub const PAGE_SIZE: usize = 4096;

/// Memory borrowed for `'a`, as the machine's devices see it: a `T`. The CPU cores have pointers to it.
pub struct Ram<'a, T: ?Sized> {
    memory: NonNull<T>,
    borrowed: PhantomData<&'a mut T>,
}

impl<'a, T: ?Sized> Ram<'a, T> {
    pub fn new(memory: &'a mut T) -> Self {
        Ram {
            memory: NonNull::from(memory),
            borrowed: PhantomData,
        }
    }

    /// Where it begins.
    pub(crate) fn first(&self) -> NonNull<u8> {
        self.memory.cast()
    }

    /// All of it as a reference, for the capped chipset's blitter and renderer, and for m68k-rs: what runs while no CPU
    /// core does, or while only pictures can come out wrong (`docs/smp-plan.md` question 4).
    pub(crate) fn whole(&self) -> &T {
        // SAFETY: the memory is borrowed for longer than `self`, and whoever else could write to it is on this thread,
        // and does not run.
        unsafe { self.memory.as_ref() }
    }

    pub(crate) fn whole_mut(&mut self) -> &mut T {
        // SAFETY: as above, and `self` is borrowed mutably.
        unsafe { self.memory.as_mut() }
    }
}

impl<const N: usize> Ram<'_, [u8; N]> {
    pub(crate) fn region(&self) -> Region<'_> {
        Region::of(self.memory.cast(), N)
    }
    pub(crate) fn region_mut(&mut self) -> RegionMut<'_> {
        RegionMut(Region::of(self.memory.cast(), N))
    }
}

impl Ram<'_, [u8]> {
    pub(crate) fn region(&self) -> Region<'_> {
        Region::of(self.memory.cast(), self.memory.len())
    }
    pub(crate) fn region_mut(&mut self) -> RegionMut<'_> {
        RegionMut(Region::of(self.memory.cast(), self.memory.len()))
    }
}

/// Some of the guest's memory, to be read by offset. An offset that is not in it reads as `None`.
#[derive(Clone, Copy)]
pub(crate) struct Region<'a> {
    memory: NonNull<u8>,
    len: usize,
    borrowed: PhantomData<&'a [u8]>,
}

impl<'a> Region<'a> {
    fn of(memory: NonNull<u8>, len: usize) -> Self {
        Region {
            memory,
            len,
            borrowed: PhantomData,
        }
    }

    /// Where `n` bytes at `offset` are, if all of them are here.
    #[inline(always)]
    fn at(self, offset: usize, n: usize) -> Option<NonNull<u8>> {
        let fits = offset <= self.len && n <= self.len - offset;
        // SAFETY: `offset` is within the memory, whose length is `len`, or at its end.
        fits.then(|| unsafe { self.memory.add(offset) })
    }

    pub(crate) fn len(self) -> usize {
        self.len
    }

    pub(crate) fn address(self) -> usize {
        self.memory.as_ptr() as usize
    }

    /// `N` bytes in one access.
    #[inline(always)]
    pub(crate) fn read<const N: usize>(self, offset: usize) -> Option<[u8; N]> {
        let p = self.at(offset, N)?;
        // SAFETY: all of it is here, and an array of bytes can be anywhere. Volatile, as another processor or a card may
        // write there.
        Some(unsafe { p.cast().read_volatile() })
    }

    /// Copies what is at `offset` to `to`, longwords in one access each where the host has them aligned.
    pub(crate) fn copy_out(self, offset: usize, to: &mut [u8]) -> Option<()> {
        let from = self.at(offset, to.len())?;
        let (head, rest) = to.split_at_mut(from.align_offset(4).min(to.len()));
        let (longs, tail) = rest.as_chunks_mut::<4>();
        let mut at = offset;
        for byte in head {
            [*byte] = self.read(at)?;
            at += 1;
        }
        for long in longs {
            *long = self.read(at)?;
            at += 4;
        }
        for byte in tail {
            [*byte] = self.read(at)?;
            at += 1;
        }
        Some(())
    }

    /// The page at `offset`, if all of it is here.
    pub(crate) fn page(self, offset: usize) -> Option<NonNull<u8>> {
        self.at(offset, PAGE_SIZE)
    }

    /// For as long as what it was made from.
    pub(crate) fn slice(self, offset: usize, len: usize) -> Option<&'a [u8]> {
        let p = self.at(offset, len)?;
        // SAFETY: it is here, and [`crate::GuestMemory::ram_slice`] says what its caller promises.
        Some(unsafe { core::slice::from_raw_parts(p.as_ptr(), len) })
    }
}

impl<'a> From<&'a [u8]> for Region<'a> {
    fn from(bytes: &'a [u8]) -> Self {
        Region::of(NonNull::from(bytes).cast(), bytes.len())
    }
}

/// The same, to be written too.
pub(crate) struct RegionMut<'a>(Region<'a>);

impl<'a> RegionMut<'a> {
    /// `N` bytes in one access.
    #[inline(always)]
    pub(crate) fn write<const N: usize>(&mut self, offset: usize, bytes: [u8; N]) -> Option<()> {
        let p = self.0.at(offset, N)?;
        // SAFETY: as in `Region::read`. It was made from a mutable borrow.
        unsafe { p.cast().write_volatile(bytes) };
        Some(())
    }

    /// Copies `from` to `offset`, as [`Region::copy_out`] does.
    pub(crate) fn copy_in(&mut self, offset: usize, from: &[u8]) -> Option<()> {
        let to = self.0.at(offset, from.len())?;
        let (head, rest) = from.split_at(to.align_offset(4).min(from.len()));
        let mut at = offset;
        for &byte in head {
            self.write(at, [byte])?;
            at += 1;
        }
        let (longs, tail) = rest.as_chunks::<4>();
        for &long in longs {
            self.write(at, long)?;
            at += 4;
        }
        for &byte in tail {
            self.write(at, [byte])?;
            at += 1;
        }
        Some(())
    }

    pub(crate) fn slice(self, offset: usize, len: usize) -> Option<&'a mut [u8]> {
        let p = self.0.at(offset, len)?;
        // SAFETY: as in `Region::slice`, and it was made from a mutable borrow.
        Some(unsafe { core::slice::from_raw_parts_mut(p.as_ptr(), len) })
    }
}

/// A page of the guest's memory in the host's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Page {
    /// [`PAGE_SIZE`] bytes, valid until [`crate::MachineBus::map_generation`] changes.
    pub memory: NonNull<u8>,
    /// It may be written too.
    pub writable: bool,
}

/// A number for a memory map, which no other map had or will have, whichever machine it is.
pub fn new_generation() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed) + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_pages_are_lent() {
        let mut memory = std::vec![0u8; 2 * PAGE_SIZE + 100];
        let ram = Ram::new(&mut memory[..]);
        assert!(ram.region().page(0).is_some());
        assert!(ram.region().page(PAGE_SIZE).is_some());
        assert!(ram.region().page(2 * PAGE_SIZE).is_none());
        assert!(ram.region().page(usize::MAX - 10).is_none());
    }

    #[test]
    fn a_page_and_the_whole_are_the_same_memory() {
        let mut memory = std::vec![0u8; 2 * PAGE_SIZE];
        let mut ram = Ram::new(&mut memory[..]);
        let page = ram.region().page(PAGE_SIZE).unwrap();
        for i in 0..4u8 {
            // SAFETY: the page is there for as long as `ram`, and no reference to it is live.
            unsafe { page.write(i) };
            assert_eq!(ram.region().read(PAGE_SIZE), Some([i]));
            assert_eq!(ram.whole()[PAGE_SIZE], i);
            ram.region_mut().write(PAGE_SIZE, [i + 100]).unwrap();
            assert_eq!(unsafe { page.read() }, i + 100);
            ram.whole_mut()[PAGE_SIZE] = i + 50;
            assert_eq!(unsafe { page.read() }, i + 50);
        }
    }

    #[test]
    fn what_is_not_all_there_is_not_touched() {
        let mut memory = [1u8, 2, 3, 4, 5, 6, 7];
        let mut ram = Ram::new(&mut memory[..]);
        assert_eq!(ram.region().read(3), Some([4, 5, 6, 7]));
        assert_eq!(ram.region().read::<4>(4), None);
        assert_eq!(ram.region().read::<1>(7), None);
        assert_eq!(ram.region().read::<2>(usize::MAX), None);
        assert_eq!(ram.region_mut().write(5, [0; 4]), None);
        assert_eq!(ram.region_mut().copy_in(6, &[0; 2]), None);
        assert_eq!(ram.region().copy_out(6, &mut [0; 2]), None);
        assert!(ram.region().slice(7, 1).is_none() && ram.region_mut().slice(0, 8).is_none());
        // Nothing at all may be at the end.
        assert!(ram.region().slice(7, 0).is_some() && ram.region().slice(8, 0).is_none());
        assert_eq!(ram.region_mut().copy_in(7, &[]), Some(()));
        assert_eq!(memory, [1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn copies_of_any_length_from_anywhere() {
        let bytes: std::vec::Vec<u8> = (1..=40).collect();
        for at in 0..8 {
            for len in 0..20 {
                let mut memory = std::vec![0u8; 40];
                let mut ram = Ram::new(&mut memory[..]);
                ram.region_mut().copy_in(at, &bytes[..len]).unwrap();
                let mut back = std::vec![0; len];
                ram.region().copy_out(at, &mut back).unwrap();
                assert_eq!(back, bytes[..len]);
                let written = memory.iter().enumerate().filter(|(_, &b)| b != 0);
                assert!(written.map(|(i, _)| i).eq(at..at + len), "{at} {len}");
            }
        }
    }
}
