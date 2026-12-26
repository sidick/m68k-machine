//! The Amiga's picture on the framebuffer that the boot loader has set up.

use alloc::vec;
use alloc::vec::Vec;

use machine_core::display::{Framebuffer, MAX_HEIGHT, MAX_WIDTH};
use machine_core::render::Renderer;
use machine_core::MachineBus;

use crate::{console, limine, say};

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
        if !fb.usable() {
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
        console::hide();
        (0..height).for_each(|y| fb.fill(0, y, width, 0));
        Some(screen)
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
                self.fb.put(left, top + y, &line);
            }
        }
        self.line = line;
    }
}
