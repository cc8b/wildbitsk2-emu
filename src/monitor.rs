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
    landscape: Vec<u32>,
    portrait: Vec<u32>,
}

impl Monitor {
    pub fn new(rotation: Rotation, crop_200: bool) -> Self {
        let top = if crop_200 { (HEIGHT - 400) / 2 } else { 0 };
        Self {
            rotation,
            top,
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
    /// finally the K2's 2x bitmap expansion. Bars never produce clicks.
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
        let margin = if hz70 { (HEIGHT - 400) / 2 } else { 0 };
        (margin..HEIGHT - margin)
            .contains(&y)
            .then(|| ((x / 2) as i16, ((y - margin) / 2) as i16))
    }

    pub fn pixels(&self) -> &[u32] {
        match self.rotation {
            Rotation::None => &self.landscape[self.top * WIDTH..(HEIGHT - self.top) * WIDTH],
            _ => &self.portrait,
        }
    }

    pub fn render(&mut self, board: &Board) {
        video::render(&board.io, &board.ram, board.frames, &mut self.landscape);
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
    fn mouse_tracks_logical_pixels_through_scaling_bars_and_rotation() {
        let m = Monitor::new(Rotation::None, false);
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
            let m = Monitor::new(rotation, false);
            assert_eq!(m.bitmap_point(m.dimensions(), start, true), Some((0, 0)));
            assert_eq!(m.bitmap_point(m.dimensions(), end, true), Some((319, 199)));
        }
    }

    #[test]
    fn cropped_display_and_mouse_agree_for_every_dot_and_orientation() {
        for rotation in [Rotation::None, Rotation::Right, Rotation::Left] {
            let mut monitor = Monitor::new(rotation, true);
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
        let m = Monitor::new(Rotation::None, true);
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
            let mut monitor = Monitor::new(rotation, false);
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
