//! Guest RAM that others may hold a pointer into, and the numbers that say when such a pointer has had its day.
//!
//! A `&mut [u8]` promises that nothing else touches those bytes, which is untrue once a CPU core reads and writes
//! them by itself ([`crate::MachineBus::lend_page`], `docs/jit-plan.md` section 5.9). So the machine keeps only the
//! address, and makes a reference for as long as one access takes.

use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, Ordering};

/// What is lent at a time: the smallest page of a 68040.
pub const PAGE_SIZE: usize = 4096;

/// Memory borrowed for `'a`, as the machine's devices see it: a `T`. The CPU core has pointers to it, but only one of
/// the two runs at any time, on one thread.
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
}

impl<const N: usize> Ram<'_, [u8; N]> {
    pub(crate) fn page(&self, offset: usize) -> Option<NonNull<u8>> {
        page(self.memory.cast(), N, offset)
    }
}

impl Ram<'_, [u8]> {
    pub(crate) fn page(&self, offset: usize) -> Option<NonNull<u8>> {
        page(self.memory.cast(), self.memory.len(), offset)
    }
}

/// The page at `offset`, if all of it is there.
fn page(memory: NonNull<u8>, len: usize, offset: usize) -> Option<NonNull<u8>> {
    let end = offset.checked_add(PAGE_SIZE)?;
    // SAFETY: `offset` is within the memory, whose length is `len`.
    (end <= len).then(|| unsafe { memory.add(offset) })
}

impl<T: ?Sized> Deref for Ram<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: the memory is borrowed for longer than `self`, and nobody writes to it while this reference lives:
        // the only others who could are on this thread, and do not run.
        unsafe { self.memory.as_ref() }
    }
}

impl<T: ?Sized> DerefMut for Ram<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as above, and `self` is borrowed mutably.
        unsafe { self.memory.as_mut() }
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
        assert!(ram.page(0).is_some());
        assert!(ram.page(PAGE_SIZE).is_some());
        assert!(ram.page(2 * PAGE_SIZE).is_none());
        assert!(ram.page(usize::MAX - 10).is_none());
    }

    #[test]
    fn a_page_and_the_whole_are_the_same_memory() {
        let mut memory = std::vec![0u8; 2 * PAGE_SIZE];
        let mut ram = Ram::new(&mut memory[..]);
        let page = ram.page(PAGE_SIZE).unwrap();
        for i in 0..4u8 {
            // SAFETY: the page is there for as long as `ram`, and no reference to it is live.
            unsafe { page.write(i) };
            assert_eq!(ram[PAGE_SIZE], i);
            ram[PAGE_SIZE] = i + 100;
            assert_eq!(unsafe { page.read() }, i + 100);
        }
    }
}
