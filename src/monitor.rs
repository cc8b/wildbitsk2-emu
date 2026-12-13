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
