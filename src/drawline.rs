//! Core2x VICKY line engine, page zero $D180..$D187.
//! The FIFO holds pending bitmap writes. Its drain rate is a timing
//! approximation. Endpoints, color and bitmap base are latched at GO.
use crate::video::{address, LINE_MASTER};
use std::collections::VecDeque;

pub const CONTROL: usize = 0x1180;
pub const COUNT_LO: usize = CONTROL + 2;
pub const COUNT_HI: usize = CONTROL + 3;
const LIMIT: usize = 0x1fff;
const STRIDE: usize = 320;

#[derive(Default)]
pub struct DrawLine {
    pending: VecDeque<(usize, u8)>,
    remainder: u64,
}

impl DrawLine {
    pub fn busy(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn count(&self) -> u16 {
        self.pending.len() as u16
    }

    pub fn command(&mut self, io: &[u8]) {
        let ctrl = io[CONTROL];
        if ctrl & 0x10 != 0 {
            self.pending.clear();
            self.remainder = 0;
            return;
        }
        let plane = (ctrl >> 2) & 3;
        if io[LINE_MASTER] & 1 == 0 || ctrl & 3 != 3 || plane == 3 {
            return;
        }
        let base = address(io, 0x1101 + 8 * plane as usize);
        let color = io[CONTROL + 1];
        let x = |r| i32::from(u16::from_le_bytes([io[CONTROL + r], io[CONTROL + r + 1]]));
        let (mut x0, x1) = (x(2), x(4));
        let (mut y0, y1) = (i32::from(io[CONTROL + 6]), i32::from(io[CONTROL + 7]));
        let height = if io[0x1001] & 1 == 0 { 240 } else { 200 };
        if x0.min(x1) >= STRIDE as i32 || y0.min(y1) >= height {
            return;
        }

        // Bresenham in all octants, including both endpoints. Skip long
        // runs beyond the right edge without changing the error phase.
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = (x1 - x0).signum();
        let sy = (y1 - y0).signum();
        let mut error = dx + dy;
        if x0 >= STRIDE as i32 && dx > -dy {
            let skip = x0 - STRIDE as i32 + 1;
            let rows = (skip * -dy + dx / 2) / dx;
            x0 -= skip;
            y0 += rows * sy;
            error += skip * dy + rows * dx;
        }
        while self.pending.len() < LIMIT {
            if x0 < STRIDE as i32 && y0 < height {
                let dest = base + y0 as usize * STRIDE + x0 as usize;
                self.pending.push_back((dest & 0x1f_ffff, color));
            }
            if (x0 == x1 && y0 == y1) || (x0 >= STRIDE as i32 && sx >= 0) {
                break;
            }
            let twice = 2 * error;
            if twice >= dy {
                error += dy;
                x0 += sx;
            }
            if twice <= dx {
                error += dx;
                y0 += sy;
            }
        }
    }

    pub fn advance(&mut self, ram: &mut [u8], cycles: u64, scale: u64) {
        let clocks = cycles + self.remainder;
        self.remainder = clocks % scale;
        for _ in 0..(clocks / scale).min(self.pending.len() as u64) {
            let (dest, color) = self.pending.pop_front().unwrap();
            ram[dest] = color;
        }
        if self.pending.is_empty() {
            self.remainder = 0;
        }
    }
}
