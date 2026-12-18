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
    landscape: Vec<u32>,
    portrait: Vec<u32>,
}

impl Monitor {
    pub fn new(rotation: Rotation) -> Self {
        Self {
            rotation,
            landscape: vec![0; WIDTH * HEIGHT],
            portrait: match rotation {
                Rotation::None => Vec::new(),
                _ => vec![0; WIDTH * HEIGHT],
            },
        }
    }

    pub fn dimensions(&self) -> (usize, usize) {
        match self.rotation {
            Rotation::None => (WIDTH, HEIGHT),
            _ => (HEIGHT, WIDTH),
        }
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
            Rotation::Right => (row, HEIGHT - 1 - col),
            Rotation::Left => (WIDTH - 1 - row, col),
        };
        let margin = if hz70 { (HEIGHT - 400) / 2 } else { 0 };
        (margin..HEIGHT - margin)
            .contains(&y)
            .then(|| ((x / 2) as i16, ((y - margin) / 2) as i16))
    }

    pub fn pixels(&self) -> &[u32] {
        match self.rotation {
            Rotation::None => &self.landscape,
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
        for (y, row) in self.landscape.chunks_exact(WIDTH).enumerate() {
            match self.rotation {
                Rotation::None => return,
                Rotation::Right => {
                    for (x, &pixel) in row.iter().enumerate() {
                        self.portrait[x * HEIGHT + HEIGHT - 1 - y] = pixel;
                    }
                }
                Rotation::Left => {
                    for (x, &pixel) in row.iter().rev().enumerate() {
                        self.portrait[x * HEIGHT + y] = pixel;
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
        let m = Monitor::new(Rotation::None);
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
            let m = Monitor::new(rotation);
            assert_eq!(m.bitmap_point(m.dimensions(), start, true), Some((0, 0)));
            assert_eq!(m.bitmap_point(m.dimensions(), end, true), Some((319, 199)));
        }
    }

    #[test]
    fn every_dot_keeps_its_value_in_all_three_orientations() {
        for rotation in [Rotation::None, Rotation::Right, Rotation::Left] {
            let mut monitor = Monitor::new(rotation);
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
