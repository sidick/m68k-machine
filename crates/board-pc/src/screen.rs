//! The Amiga's picture on the framebuffer that the boot loader has set up.

use alloc::vec;
use alloc::vec::Vec;

use board_cpu::picture::{self, Buffers, Panel, Picture, Rect, Turn};
use machine_core::display::{MAX_HEIGHT, MAX_WIDTH};
use machine_core::MachineBus;

use crate::{console, limine, say};

pub struct Screen {
    panel: &'static limine::Framebuffer,
    picture: Picture,
    canvas: Vec<u32>,
    rows: Vec<u32>,
    out: Vec<u32>,
}

impl Panel for &'static limine::Framebuffer {
    type Pixel = u32;

    fn blank(&mut self, rect: Rect) {
        (rect.y..rect.y + rect.h).for_each(|y| self.fill(rect.x, y, rect.w, 0));
    }

    fn put(&mut self, rect: Rect, pixels: &[u32]) {
        for (y, line) in (rect.y..).zip(pixels.chunks(rect.w)) {
            limine::Framebuffer::put(self, rect.x, y, line);
        }
    }
}

/// The display's size in pixels, if there is one that this board can draw on.
pub fn size() -> Option<(usize, usize)> {
    let fb = limine::framebuffer().filter(|fb| fb.usable())?;
    Some((fb.width as usize, fb.height as usize))
}

impl Screen {
    pub fn open(rotate: Turn) -> Option<Screen> {
        let Some(panel) = limine::framebuffer() else {
            say!("display: the boot loader found none");
            return None;
        };
        let Some(size) = size() else {
            say!(
                "display: NOT used, as its {} bits per pixel are in another order",
                panel.bpp
            );
            return None;
        };
        let strip = picture::strip_size(size);
        let screen = Screen {
            panel,
            picture: Picture::new(size, rotate),
            canvas: vec![0; picture::CANVAS],
            rows: vec![0; strip],
            out: vec![0; strip],
        };
        screen.tell();
        console::hide();
        Some(screen)
    }

    fn tell(&self) {
        let (width, height) = (self.panel.width, self.panel.height);
        let (what, (w, h)) = match self.picture.board() {
            Some(size) => ("graphics board", size),
            None => ("canvas", (MAX_WIDTH, MAX_HEIGHT)),
        };
        let factor = self.picture.view().factor();
        say!("display: {width}x{height}, {what} {w}x{h} at {factor}x");
    }

    pub fn show(&mut self, bus: &mut MachineBus) {
        let mut buffers = Buffers {
            canvas: &mut self.canvas,
            rows: &mut self.rows,
            out: &mut self.out,
        };
        if self.picture.show(bus, &mut self.panel, &mut buffers) {
            self.tell();
        }
    }
}
