//! The monitor can turn independently of the K2 video chip. The live
//! window, PNG encoder and RGB stream all read the same display pixels.
use crate::{
    board::Board,
    video::{self, HEIGHT, WIDTH},
};

#[derive(Default, Clone, Copy)]
pub enum Rotation {
    #[default]
    None,
    Right,
    Left,
}

pub struct Monitor {
    rotation: Rotation,
    top: usize,
    portrait_240: bool,
    showing_portrait: bool,
    landscape: Vec<u32>,
    portrait: Vec<u32>,
}

impl Monitor {
    pub fn new(rotation: Rotation, crop_200: bool, portrait_240: bool) -> Self {
        let top = if crop_200 { (HEIGHT - 400) / 2 } else { 0 };
        Self {
            rotation,
            top,
            portrait_240,
            showing_portrait: false,
            landscape: vec![0; WIDTH * HEIGHT],
            portrait: match rotation {
                Rotation::None => Vec::new(),
                _ => vec![0; WIDTH * (HEIGHT - top * 2)],
            },
        }
    }

    pub fn dimensions(&self) -> (usize, usize) {
        let rows = self.rows();
        match self.rotation {
            Rotation::None => (WIDTH, rows),
            _ => (rows, WIDTH),
        }
    }

    fn rows(&self) -> usize {
        HEIGHT - 2 * self.top
    }

    /// Invert minifb's aspect-preserving stretch, the monitor turn and
    /// finally the bitmap expansion. Bars never produce clicks.
    pub fn bitmap_point(
        &self,
        (width, height): (usize, usize),
        (x, y): (f32, f32),
        hz70: bool,
    ) -> Option<(i16, i16)> {
        let (cols, rows) = self.dimensions();
        let w = width.min(height * cols / rows);
        let h = height.min(width * rows / cols);
        let x = x - ((width - w) / 2) as f32;
        let y = y - ((height - h) / 2) as f32;
        if !(0.0..w as f32).contains(&x) || !(0.0..h as f32).contains(&y) {
            return None;
        }
        let col = (x * cols as f32 / w as f32) as usize;
        let row = (y * rows as f32 / h as f32) as usize;
        let (x, y) = match self.rotation {
            Rotation::None => (col, row),
            Rotation::Right => (row, self.rows() - 1 - col),
            Rotation::Left => (WIDTH - 1 - row, col),
        };
        // Restore the output's original raster position before accounting
        // for the 70 Hz border. A cropped 60 Hz display is just a viewport.
        let y = y + self.top;
        if self.showing_portrait {
            return (140..500)
                .contains(&x)
                .then(|| (((x - 140) * 2 / 3) as i16, (y * 2 / 3) as i16));
        }
        let margin = if hz70 { (HEIGHT - 400) / 2 } else { 0 };
        (margin..HEIGHT - margin)
            .contains(&y)
            .then(|| ((x / 2) as i16, ((y - margin) / 2) as i16))
    }

    // Replay coordinates are logical, unrotated viewport pixels. On a
    // cropped 60 Hz raster restore the same top margin as bitmap_point.
    pub fn replay_margin(&self, hz70: bool) -> i16 {
        if self.showing_portrait {
            (self.top * 2 / 3) as i16
        } else if hz70 {
            0
        } else {
            (self.top / 2) as i16
        }
    }

    pub fn pixels(&self) -> &[u32] {
        match self.rotation {
            Rotation::None => &self.landscape[self.top * WIDTH..(HEIGHT - self.top) * WIDTH],
            _ => &self.portrait,
        }
    }

    pub fn render(&mut self, board: &Board) {
        self.showing_portrait =
            self.portrait_240 && video::portrait_graphics(board.fpga, &board.io);
        if self.showing_portrait {
            video::graphics(board.fpga, &board.io, &board.ram, &mut self.landscape, true);
        } else {
            video::render(
                board.fpga,
                &board.io,
                &board.ram,
                board.frames,
                &mut self.landscape,
            );
        }
        self.turn();
    }

    // Drop the high byte of each 0x00RRGGBB pixel. Reuse one packed buffer
    // throughout a replay, including the optional final PNG.
    pub fn encode_rgb(&self, rgb: &mut Vec<u8>) {
        let pixels = self.pixels();
        rgb.resize(pixels.len() * 3, 0);
        for (pixel, color) in rgb.chunks_exact_mut(3).zip(pixels) {
            pixel.copy_from_slice(&color.to_be_bytes()[1..]);
        }
    }

    fn turn(&mut self) {
        // Each source row becomes a column. With the monitor turned right,
        // the top row reads downward along the right edge.
        let rows = self.rows();
        let active = &self.landscape[self.top * WIDTH..(HEIGHT - self.top) * WIDTH];
        for (y, row) in active.chunks_exact(WIDTH).enumerate() {
            match self.rotation {
                Rotation::None => return,
                Rotation::Right => {
                    for (x, &pixel) in row.iter().enumerate() {
                        self.portrait[x * rows + rows - 1 - y] = pixel;
                    }
                }
                Rotation::Left => {
                    for (x, &pixel) in row.iter().rev().enumerate() {
                        self.portrait[x * rows + y] = pixel;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portrait_pointer_follows_repeated_dots_and_excludes_side_bars() {
        let mut m = Monitor::new(Rotation::None, false, true);
        m.showing_portrait = true;
        let dot = |x, y| m.bitmap_point((640, 480), (x, y), false);
        assert_eq!(dot(139., 0.), None);
        assert_eq!(dot(140., 0.), Some((0, 0)));
        assert_eq!(dot(141., 1.), Some((0, 0)));
        assert_eq!(dot(142., 2.), Some((1, 1)));
        assert_eq!(dot(499., 479.), Some((239, 319)));
        assert_eq!(dot(500., 479.), None);
    }

    #[test]
    fn mouse_tracks_logical_pixels_through_scaling_bars_and_rotation() {
        let m = Monitor::new(Rotation::None, false, false);
        // 160 px of horizontal pillarboxing and 80 px of 70 Hz border.
        let size = (1600, 960);
        for (x, y) in [(159., 300.), (160., 79.), (1440., 200.), (600., 880.)] {
            assert_eq!(m.bitmap_point(size, (x, y), true), None);
        }
        assert_eq!(m.bitmap_point(size, (160., 80.), true), Some((0, 0)));
        assert_eq!(m.bitmap_point(size, (1439., 879.), true), Some((319, 199)));
        assert_eq!(m.bitmap_point(size, (800., 480.), true), Some((160, 100)));
        assert_eq!(m.bitmap_point(size, (1439., 959.), false), Some((319, 239)));
        assert_eq!(m.bitmap_point((320, 300), (0., 49.), true), None);
        assert_eq!(m.bitmap_point((320, 300), (0., 50.), true), Some((0, 0)));
        assert_eq!(
            m.bitmap_point((320, 300), (319., 249.), true),
            Some((319, 199))
        );
        assert_eq!(m.bitmap_point((0, 0), (0., 0.), true), None);

        for (rotation, start, end) in [
            (Rotation::Right, (439., 0.), (40., 639.)),
            (Rotation::Left, (40., 639.), (439., 0.)),
        ] {
            let m = Monitor::new(rotation, false, false);
            assert_eq!(m.bitmap_point(m.dimensions(), start, true), Some((0, 0)));
            assert_eq!(m.bitmap_point(m.dimensions(), end, true), Some((319, 199)));
        }
    }

    #[test]
    fn cropped_replays_reach_the_same_logical_rows_as_window_clicks() {
        for crop in [false, true] {
            let monitor = Monitor::new(Rotation::None, crop, false);
            for hz70 in [false, true] {
                let offset = monitor.replay_margin(hz70);
                assert_eq!(offset, if crop && !hz70 { 20 } else { 0 });
                if crop {
                    for y in 0..200 {
                        assert_eq!(
                            monitor.bitmap_point((640, 400), (100., 2.0 * y as f32), hz70),
                            Some((50, y + offset))
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn cropped_display_and_mouse_agree_for_every_dot_and_orientation() {
        for rotation in [Rotation::None, Rotation::Right, Rotation::Left] {
            let mut monitor = Monitor::new(rotation, true, false);
            for (i, pixel) in monitor.landscape.iter_mut().enumerate() {
                *pixel = i as u32;
            }
            monitor.turn();
            let (w, h) = monitor.dimensions();
            assert_eq!(w * h, 640 * 400);
            assert_eq!(monitor.pixels().len(), w * h);
            for y in 0..400 {
                for x in 0..640 {
                    let (u, v) = match rotation {
                        Rotation::None => (x, y),
                        Rotation::Right => (399 - y, x),
                        Rotation::Left => (y, 639 - x),
                    };
                    assert_eq!(monitor.pixels()[v * w + u] as usize, (40 + y) * WIDTH + x);
                    let p = (u as f32, v as f32);
                    assert_eq!(
                        monitor.bitmap_point((w, h), p, true),
                        Some(((x / 2) as i16, (y / 2) as i16))
                    );
                }
            }
        }
        let m = Monitor::new(Rotation::None, true, false);
        assert_eq!(
            m.bitmap_point((1280, 800), (1279., 799.), true),
            Some((319, 199))
        );
        assert_eq!(m.bitmap_point((640, 480), (10., 39.), true), None);
        assert_eq!(m.bitmap_point((640, 480), (10., 40.), true), Some((5, 0)));
        assert_eq!(m.bitmap_point((640, 400), (0., 0.), false), Some((0, 20)));
    }

    #[test]
    fn every_dot_keeps_its_value_in_all_three_orientations() {
        for rotation in [Rotation::None, Rotation::Right, Rotation::Left] {
            let mut monitor = Monitor::new(rotation, false, false);
            for (i, pixel) in monitor.landscape.iter_mut().enumerate() {
                *pixel = (i + 1) as u32;
            }
            monitor.turn();
            let (width, height) = monitor.dimensions();
            assert_eq!(monitor.pixels().len(), width * height);
            for (i, &pixel) in monitor.pixels().iter().enumerate() {
                let (col, row) = (i % width, i / width);
                let (x, y) = match rotation {
                    Rotation::None => (col, row),
                    Rotation::Right => (row, width - 1 - col),
                    Rotation::Left => (height - 1 - row, col),
                };
                assert_eq!(pixel, (y * WIDTH + x + 1) as u32);
            }
        }
    }
}
