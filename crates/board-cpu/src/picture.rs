//! The Amiga's picture on a PC's display: how big, where, and which way up.
//!
//! It is the chipset's, or that of the graphics board (`machine_core::rtgboard`) while its driver has the
//! display. Either is shown at the largest whole factor that fits, in the middle: a pixel shown as 2x2 is as
//! crisp as before, and at 1.5 text is blurred. A panel that is mounted on its side has the picture
//! turned. Of the board's picture only the rows that were drawn into are done again, as the memory of
//! a real display is slow to write.

use machine_core::display::{Framebuffer, MAX_HEIGHT, MAX_WIDTH};
use machine_core::render::{DisplayLayout, Renderer};
use machine_core::MachineBus;

/// How far the picture is turned, clockwise.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Turn {
    #[default]
    None,
    Quarter,
    Half,
    ThreeQuarters,
}

impl Turn {
    /// From `rotate` in `M68K.CFG`.
    pub fn from_degrees(value: &str) -> Option<Turn> {
        Some(match value {
            "0" => Turn::None,
            "90" => Turn::Quarter,
            "180" => Turn::Half,
            "270" => Turn::ThreeQuarters,
            _ => return None,
        })
    }

    pub fn degrees(self) -> u32 {
        self as u32 * 90
    }

    /// The display's width and height as the user looks at it, or the panel's from those.
    pub fn size(self, (w, h): (usize, usize)) -> (usize, usize) {
        match self {
            Turn::None | Turn::Half => (w, h),
            Turn::Quarter | Turn::ThreeQuarters => (h, w),
        }
    }
}

/// A part of the panel, in its own pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

/// Where a picture of one size is on a panel of one size.
#[derive(Clone, Copy, Debug)]
pub struct View {
    panel: (usize, usize),
    picture: (usize, usize),
    turn: Turn,
    factor: usize,
    /// The picture's corner and size on the display as the user looks at it, less what has no room.
    corner: (usize, usize),
    shown: (usize, usize),
}

/// Lines of the panel that are done at a time.
const STRIP: usize = 64;

impl View {
    pub fn new(panel: (usize, usize), picture: (usize, usize), turn: Turn) -> View {
        let (w, h) = turn.size(panel);
        let factor = (w / picture.0.max(1))
            .min(h / picture.1.max(1))
            .clamp(1, STRIP);
        let shown = ((picture.0 * factor).min(w), (picture.1 * factor).min(h));
        View {
            panel,
            picture,
            turn,
            factor,
            corner: ((w - shown.0) / 2, (h - shown.1) / 2),
            shown,
        }
    }

    pub fn factor(&self) -> usize {
        self.factor
    }

    /// What of the panel is beside the picture, some of it maybe empty.
    fn border(&self) -> [Rect; 4] {
        let (x, y) = self.turn.size(self.corner);
        let (w, h) = self.turn.size(self.shown);
        // An odd pixel is on the side that the turn puts it.
        let (pw, ph) = self.panel;
        let (x, y) = match self.turn {
            Turn::None => (x, y),
            Turn::Quarter => (pw - x - w, y),
            Turn::Half => (pw - x - w, ph - y - h),
            Turn::ThreeQuarters => (x, ph - y - h),
        };
        let rect = |x, y, w, h| Rect { x, y, w, h };
        [
            rect(0, 0, pw, y),
            rect(0, y + h, pw, ph - y - h),
            rect(0, y, x, h),
            rect(x + w, y, pw - x - w, h),
        ]
    }

    /// Rows of the picture for one call of [`Self::draw`].
    fn strip(&self) -> usize {
        STRIP / self.factor
    }

    /// A pixel of the panel on the display as the user looks at it.
    fn upright(&self, (x, y): (i64, i64)) -> (i64, i64) {
        let (w, h) = (self.panel.0 as i64, self.panel.1 as i64);
        match self.turn {
            Turn::None => (x, y),
            Turn::Quarter => (y, w - 1 - x),
            Turn::Half => (w - 1 - x, h - 1 - y),
            Turn::ThreeQuarters => (h - 1 - y, x),
        }
    }

    /// The picture's pixel at one of the panel's, or `None` beside the picture.
    pub fn at(&self, panel: (i64, i64)) -> Option<(i64, i64)> {
        let (x, y) = self.upright(panel);
        let (x, y) = (x - self.corner.0 as i64, y - self.corner.1 as i64);
        let inside = x >= 0 && y >= 0 && x < self.shown.0 as i64 && y < self.shown.1 as i64;
        let factor = self.factor as i64;
        inside.then_some((x / factor, y / factor))
    }

    /// The same as a fraction of the picture, `0..=65535` each: the guest's input driver takes
    /// `fraction * width / 65536` for the pixel (`docs/input-protocol.md` section 16). Beside the picture it is
    /// the nearest edge.
    pub fn fraction(&self, panel: (i64, i64)) -> (u16, u16) {
        let (x, y) = self.upright(panel);
        let part = |v: i64, corner: usize, shown: usize, size: usize| {
            let v = (v - corner as i64).clamp(0, (shown as i64 - 1).max(0)) as usize;
            fraction(v / self.factor, size)
        };
        (
            part(x, self.corner.0, self.shown.0, self.picture.0),
            part(y, self.corner.1, self.shown.1, self.picture.1),
        )
    }

    /// Some rows of the picture, from `first`, as the panel has them: written to `out`, line by line,
    /// and where they go. `None` if they have no room there.
    fn draw<P: Copy + From<u32>>(
        &self,
        first: usize,
        rows: &[u32],
        out: &mut [P],
    ) -> Option<(Rect, usize)> {
        let width = self.picture.0;
        let top = first * self.factor;
        let bottom = (top + rows.len() / width * self.factor).min(self.shown.1);
        if top >= bottom || self.shown.0 == 0 {
            return None;
        }
        let (across, down) = (self.shown.0, bottom - top);
        let (x, y) = (self.corner.0, self.corner.1 + top);
        let (pw, ph) = self.panel;
        let rect = match self.turn {
            Turn::None => (x, y, across, down),
            Turn::Quarter => (pw - y - down, x, down, across),
            Turn::Half => (pw - x - across, ph - y - down, across, down),
            Turn::ThreeQuarters => (y, ph - x - across, down, across),
        };
        let rect = Rect {
            x: rect.0,
            y: rect.1,
            w: rect.2,
            h: rect.3,
        };
        // A line of the panel is a row of the picture or a column, and either can run backwards.
        let sideways = matches!(self.turn, Turn::Quarter | Turn::ThreeQuarters);
        let lines_backwards = matches!(self.turn, Turn::Half | Turn::ThreeQuarters);
        let backwards = matches!(self.turn, Turn::Quarter | Turn::Half);
        let (line_step, step) = if sideways { (1, width) } else { (width, 1) };
        let mut before = None;
        for line in 0..rect.h {
            let n = if lines_backwards {
                rect.h - 1 - line
            } else {
                line
            } / self.factor;
            if before == Some(n) {
                out.copy_within((line - 1) * rect.w..line * rect.w, line * rect.w);
                continue;
            }
            before = Some(n);
            let to = &mut out[line * rect.w..][..rect.w];
            let from = &rows[n * line_step..];
            if self.factor == 1 && !backwards {
                for (to, from) in to.iter_mut().zip(from.iter().step_by(step)) {
                    *to = P::from(*from);
                }
                continue;
            }
            for (i, to) in to.iter_mut().enumerate() {
                let i = if backwards { rect.w - 1 - i } else { i };
                *to = P::from(from[i / self.factor * step]);
            }
        }
        Some((rect, rect.w * rect.h))
    }
}

/// Pixel `v` of `size` as the smallest fraction of 65536 that is turned back into it.
pub fn fraction(v: usize, size: usize) -> u16 {
    (v * 65536).div_ceil(size.max(1)).min(65535) as u16
}

/// A board's display.
pub trait Panel {
    /// Made of `$FFRRGGBB`.
    type Pixel: Copy + From<u32>;
    /// A part of it black.
    fn blank(&mut self, rect: Rect);
    /// `pixels` are the lines of `rect`, one after the other.
    fn put(&mut self, rect: Rect, pixels: &[Self::Pixel]);
}

/// Memory for [`Picture::show`], of the board's, as this crate has no allocator.
pub struct Buffers<'a, P> {
    /// [`CANVAS`] pixels.
    pub canvas: &'a mut [u32],
    /// [`strip_size`] pixels each.
    pub rows: &'a mut [u32],
    pub out: &'a mut [P],
}

pub const CANVAS: usize = MAX_WIDTH * MAX_HEIGHT;

/// Pixels of each of the two other buffers for a panel of that size.
pub fn strip_size((w, h): (usize, usize)) -> usize {
    STRIP * w.max(h).max(MAX_WIDTH)
}

/// What the panel shows.
pub struct Picture {
    view: View,
    /// The graphics board's, and not the chipset's.
    board: bool,
    looks: u32,
    /// Nothing of it is there yet, nor is the rest of the panel black.
    fresh: bool,
    stale: bool,
    /// Of the chipset's picture that was shown last: what the user aimed at.
    layout: Option<DisplayLayout>,
}

impl Picture {
    pub fn new(panel: (usize, usize), turn: Turn) -> Picture {
        Picture {
            view: View::new(panel, (MAX_WIDTH, MAX_HEIGHT), turn),
            board: false,
            looks: 0,
            fresh: true,
            stale: false,
            layout: None,
        }
    }

    pub fn view(&self) -> &View {
        &self.view
    }

    pub fn layout(&self) -> Option<&DisplayLayout> {
        self.layout.as_ref()
    }

    /// What was shown is no longer all there, as someone else has drawn on the panel.
    pub fn redraw(&mut self) {
        self.stale = true;
    }

    /// The size of the graphics board's picture while it is that.
    pub fn board(&self) -> Option<(usize, usize)> {
        self.board.then_some(self.view.picture)
    }

    /// Show what the guest shows now. Whether that is another kind of picture, or one of another size,
    /// than before.
    pub fn show<T: Panel>(
        &mut self,
        bus: &mut MachineBus,
        panel: &mut T,
        buffers: &mut Buffers<T::Pixel>,
    ) -> bool {
        let mode = (bus.rtgboard().and_then(|b| b.shown_mode()))
            .map(|(w, h, ..)| (w as usize, h as usize))
            // A mode larger than the display is none of the board's own catalog.
            .filter(|&(w, h)| {
                let (pw, ph) = self.view.turn.size(self.view.panel);
                w <= pw && h <= ph
            });
        let size = mode.unwrap_or((MAX_WIDTH, MAX_HEIGHT));
        let other = self.board != mode.is_some() || self.view.picture != size;
        let fresh = core::mem::take(&mut self.fresh) || other;
        if fresh {
            self.board = mode.is_some();
            self.view = View::new(self.view.panel, size, self.view.turn);
        }
        let view = self.view;
        let all = core::mem::take(&mut self.stale) || fresh;
        if all {
            view.border().into_iter().for_each(|rect| panel.blank(rect));
        }
        let mut put = |first: usize, rows: &[u32], out: &mut [T::Pixel]| {
            if let Some((rect, len)) = view.draw(first, rows, out) {
                panel.put(rect, &out[..len]);
            }
        };
        let strip = view.strip();
        let Some(board) = bus.rtgboard_mut().filter(|_| self.board) else {
            if let Some(mut fb) = Framebuffer::new(buffers.canvas, MAX_WIDTH, MAX_HEIGHT) {
                let layout =
                    Renderer::new().render_with_layout(&bus.chipset, bus.chip_ram(), &mut fb);
                self.layout = Some(layout);
            }
            for (n, rows) in buffers.canvas.chunks(MAX_WIDTH * strip).enumerate() {
                put(n * strip, rows, buffers.out);
            }
            return other;
        };
        let all = all || board.looks() != self.looks;
        self.looks = board.looks();
        let (width, height) = (size.0, size.1 as u32);
        let mut from = 0;
        while from < height {
            let changed = if all {
                Some(from..height)
            } else {
                board.changed_rows(from)
            };
            let Some(changed) = changed else { break };
            let end = changed.end.min(changed.start + strip as u32);
            let rows = &mut buffers.rows[..width * (end - changed.start) as usize];
            for (row, y) in rows.chunks_mut(width).zip(changed.start..end) {
                board.draw_row(y, row);
            }
            put(changed.start as usize, rows, buffers.out);
            from = end;
        }
        board.changes_seen();
        other
    }
}

#[cfg(test)]
mod tests {
    extern crate std;
    use super::*;
    use machine_core::rtgboard::{format, reg, Catalog, VRAM_BASE};
    use std::vec;
    use std::vec::Vec;

    const TURNS: [Turn; 4] = [Turn::None, Turn::Quarter, Turn::Half, Turn::ThreeQuarters];

    struct Paper {
        size: (usize, usize),
        dots: Vec<u32>,
        put: usize,
    }

    impl Paper {
        fn new(size: (usize, usize)) -> Paper {
            Paper {
                size,
                dots: vec![1; size.0 * size.1],
                put: 0,
            }
        }
    }

    impl Panel for Paper {
        type Pixel = u32;
        fn blank(&mut self, r: Rect) {
            for y in r.y..r.y + r.h {
                self.dots[y * self.size.0 + r.x..][..r.w].fill(0);
            }
        }
        fn put(&mut self, r: Rect, pixels: &[u32]) {
            assert_eq!(pixels.len(), r.w * r.h);
            assert!(r.x + r.w <= self.size.0 && r.y + r.h <= self.size.1);
            self.put += pixels.len();
            for (n, line) in pixels.chunks(r.w).enumerate() {
                self.dots[(r.y + n) * self.size.0 + r.x..][..r.w].copy_from_slice(line);
            }
        }
    }

    /// Draw a picture of numbered pixels in strips, and look at every pixel of the panel.
    fn all_there(panel: (usize, usize), picture: (usize, usize), turn: Turn) {
        let view = View::new(panel, picture, turn);
        let numbers: Vec<u32> = (1..=(picture.0 * picture.1) as u32).collect();
        let mut paper = Paper::new(panel);
        // One that no pixel of the picture has, so that nothing is left out.
        paper.dots.fill(u32::MAX);
        view.border().into_iter().for_each(|rect| paper.blank(rect));
        let mut out = vec![0; strip_size(panel)];
        for (n, rows) in numbers.chunks(picture.0 * view.strip()).enumerate() {
            if let Some((rect, len)) = view.draw(n * view.strip(), rows, &mut out) {
                paper.put(rect, &out[..len]);
            }
        }
        for y in 0..panel.1 {
            for x in 0..panel.0 {
                let at = (x as i64, y as i64);
                let number = view
                    .at(at)
                    .map_or(0, |(x, y)| y as u32 * picture.0 as u32 + x as u32 + 1);
                assert_eq!(
                    paper.dots[y * panel.0 + x],
                    number,
                    "{panel:?} {picture:?} {turn:?} at {x},{y}"
                );
                if let Some((x, y)) = view.at(at) {
                    // As the guest's driver turns it back.
                    let (fx, fy) = view.fraction(at);
                    assert_eq!(
                        (
                            fx as i64 * picture.0 as i64 / 65536,
                            fy as i64 * picture.1 as i64 / 65536
                        ),
                        (x, y)
                    );
                }
            }
        }
        let (w, h) = turn.size(panel);
        let area = (picture.0 * view.factor()).min(w) * (picture.1 * view.factor()).min(h);
        assert_eq!(paper.dots.iter().filter(|&&d| d != 0).count(), area);
    }

    #[test]
    fn every_pixel_is_where_the_pointer_finds_it() {
        for turn in TURNS {
            all_there((64, 40), (64, 40), turn);
            all_there((97, 61), (16, 9), turn);
            all_there((61, 97), (16, 9), turn);
            // Taller than a strip, and more than there is room for.
            all_there((210, 330), (70, 100), turn);
            all_there((50, 30), (64, 40), turn);
        }
    }

    /// `rotate = 90`: what is at the picture's top left is at the panel's top right.
    #[test]
    fn a_turn_is_clockwise() {
        let corner = |turn| {
            let view = View::new((40, 20), Turn::size(turn, (40, 20)), turn);
            let mut at = (0..40).flat_map(|x| (0..20).map(move |y| (x, y)));
            at.find(|&p| view.at(p) == Some((0, 0))).unwrap()
        };
        assert_eq!(TURNS.map(corner), [(0, 0), (39, 0), (39, 19), (0, 19)]);
        for turn in TURNS {
            let text = std::format!("{}", turn.degrees());
            assert_eq!(Turn::from_degrees(&text), Some(turn));
        }
        assert_eq!(Turn::from_degrees("45"), None);
    }

    #[test]
    fn beside_the_picture_the_pointer_is_at_its_edge() {
        let view = View::new((100, 100), (40, 20), Turn::None);
        assert_eq!(view.at((0, 50)), None);
        assert_eq!(view.fraction((0, 0)), (0, 0));
        let (x, y) = view.fraction((99, 99));
        assert_eq!((x as usize * 40 / 65536, y as usize * 20 / 65536), (39, 19));
    }

    /// The chipset's picture, then the board's, of which only changed rows are done again.
    #[test]
    fn the_board_shows_its_picture_while_it_has_the_display() {
        const PANEL: (usize, usize) = (640, 480);
        let mut chip = vec![0u8; machine_core::CHIP_RAM_SIZE];
        let rom = vec![0u8; 512 * 1024];
        let mut vram = vec![0u8; 2 << 20];
        let catalog = Catalog::new(PANEL.0 as u32, PANEL.1 as u32, vram.len());
        let mut bus = MachineBus::new(chip.as_mut_slice().try_into().unwrap(), &rom)
            .with_rtgboard(&mut vram, &catalog);
        let mut paper = Paper::new(PANEL);
        let (mut canvas, mut rows, mut out) = (
            vec![0; CANVAS],
            vec![0; strip_size(PANEL)],
            vec![0; strip_size(PANEL)],
        );
        let mut buffers = Buffers {
            canvas: &mut canvas,
            rows: &mut rows,
            out: &mut out,
        };
        let mut picture = Picture::new(PANEL, Turn::None);
        assert!(!picture.show(&mut bus, &mut paper, &mut buffers));
        assert_eq!(picture.board(), None);
        assert!(picture.layout().is_some());

        let board = bus.rtgboard_mut().unwrap();
        for (register, value) in [
            (reg::SET_WIDTH, 640u32),
            (reg::SET_HEIGHT, 480),
            (reg::SET_FORMAT, format::BGRX_8888.into()),
            (reg::SET_STRIDE, 640 * 4),
            (reg::SET_FB_OFFSET, 0),
            (reg::COMMIT, 0),
        ] {
            for (at, byte) in (register..).zip(value.to_be_bytes()) {
                board.write(at, byte);
            }
        }
        assert!(picture.show(&mut bus, &mut paper, &mut buffers));
        assert_eq!(picture.board(), Some(PANEL));

        paper.put = 0;
        assert!(!picture.show(&mut bus, &mut paper, &mut buffers));
        assert_eq!(paper.put, 0, "nothing was drawn");

        // Someone's text, on a part that the guest does not draw into.
        paper.dots[5] = 0x55;
        picture.redraw();
        assert!(!picture.show(&mut bus, &mut paper, &mut buffers));
        assert_ne!(paper.dots[5], 0x55);
        paper.put = 0;

        // A pixel of row 100, BGRX.
        let at = VRAM_BASE + (100 * 640 + 7) * 4;
        bus.rtgboard_mut().unwrap().write(at + 2, 0xEE);
        assert!(!picture.show(&mut bus, &mut paper, &mut buffers));
        assert_eq!(paper.dots[100 * 640 + 7] & 0xFF_FFFF, 0xEE_0000);
        assert!(paper.put > 0 && paper.put <= 8 * 640, "{}", paper.put);

        bus.rtgboard_mut().unwrap().write(reg::OUTPUT + 3, 0);
        assert!(picture.show(&mut bus, &mut paper, &mut buffers));
        assert_eq!(picture.board(), None);
    }

    #[test]
    fn a_text_beside_the_picture_goes_with_the_next_one() {
        const PANEL: (usize, usize) = (800, 600);
        let mut chip = vec![0u8; machine_core::CHIP_RAM_SIZE];
        let rom = vec![0u8; 512 * 1024];
        let mut bus = MachineBus::new(chip.as_mut_slice().try_into().unwrap(), &rom);
        let mut paper = Paper::new(PANEL);
        let mut buffers = Buffers {
            canvas: &mut vec![0; CANVAS],
            rows: &mut vec![0; strip_size(PANEL)],
            out: &mut vec![0; strip_size(PANEL)],
        };
        let mut picture = Picture::new(PANEL, Turn::None);
        picture.show(&mut bus, &mut paper, &mut buffers);
        paper.dots[3] = 0x55;
        picture.redraw();
        picture.show(&mut bus, &mut paper, &mut buffers);
        assert_eq!(paper.dots[3], 0);
    }
}
