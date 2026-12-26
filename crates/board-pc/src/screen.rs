//! The Amiga's picture on the framebuffer that the boot loader has set up.

use alloc::vec;
use alloc::vec::Vec;

use machine_core::display::{Framebuffer, MAX_HEIGHT, MAX_WIDTH};
use machine_core::render::Renderer;
use machine_core::MachineBus;

use crate::limine;
use crate::say;

pub struct Screen {
    fb: &'static limine::Framebuffer,
    picture: Vec<u32>,
    line: Vec<u32>,
    factor: usize,
}

impl Screen {
    pub fn open() -> Option<Screen> {
        let Some(fb) = limine::framebuffer() else {
            say!("display: the boot loader found none");
            return None;
        };
        // The renderer's 0x00RRGGBB, which is what nearly every PC has.
        if fb.bpp != 32 || (fb.red.1, fb.green.1, fb.blue.1) != (16, 8, 0) {
            say!(
                "display: NOT used, as its {} bits per pixel are in another order",
                fb.bpp
            );
            return None;
        }
        let (width, height) = (fb.width as usize, fb.height as usize);
        // Whole factors only, as on the other boards.
        let factor = (width / MAX_WIDTH).min(height / MAX_HEIGHT).max(1);
        say!("display: {width}x{height}, canvas {MAX_WIDTH}x{MAX_HEIGHT} at {factor}x");
        let screen = Screen {
            fb,
            picture: vec![0; MAX_WIDTH * MAX_HEIGHT],
            line: vec![0; (MAX_WIDTH * factor).min(width)],
            factor,
        };
        let black = vec![0; width];
        (0..height).for_each(|y| screen.put(0, y, &black));
        Some(screen)
    }

    fn put(&self, x: usize, y: usize, line: &[u32]) {
        assert!(x + line.len() <= self.fb.width as usize && y < self.fb.height as usize);
        // SAFETY: within the framebuffer, by the assertion.
        unsafe {
            let at = self.fb.address.add(y * self.fb.pitch as usize + x * 4);
            core::ptr::copy_nonoverlapping(line.as_ptr().cast::<u8>(), at, line.len() * 4);
        }
    }

    pub fn show(&mut self, bus: &MachineBus) {
        let Some(mut canvas) = Framebuffer::new(&mut self.picture, MAX_WIDTH, MAX_HEIGHT) else {
            return;
        };
        Renderer::new().render(&bus.chipset, bus.chip_ram(), &mut canvas);
        let (width, height) = (self.fb.width as usize, self.fb.height as usize);
        let left = (width - self.line.len()) / 2;
        let lines = (MAX_HEIGHT * self.factor).min(height);
        let top = (height - lines) / 2;
        let mut line = core::mem::take(&mut self.line);
        for (n, row) in self.picture.as_chunks::<MAX_WIDTH>().0.iter().enumerate() {
            for (group, pixel) in line.chunks_mut(self.factor).zip(row) {
                group.fill(*pixel);
            }
            for y in n * self.factor..((n + 1) * self.factor).min(lines) {
                self.put(left, top + y, &line);
            }
        }
        self.line = line;
    }
}
