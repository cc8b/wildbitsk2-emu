//! Three-byte PS/2 stream mouse. Inputs are absolute logical bitmap points.
//! Only relative motion crosses the emulated wire.
//! https://wiki.osdev.org/PS/2_Mouse

use std::collections::VecDeque;

const ACK: u8 = 0xfa;
const RESEND: u8 = 0xfe;
const MAX_BACKLOG: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Point {
    x: i16,
    y: i16,
    buttons: u8,
}

impl Default for Point {
    fn default() -> Self {
        Self {
            x: 160,
            y: 100,
            buttons: 0,
        }
    }
}

#[derive(Debug, Default)]
pub struct Mouse {
    input: VecDeque<u8>,
    enabled: bool,
    parameter: bool,
    // Remember a held position across guest initialization. The packet
    // following Enable Reporting is relative to the guest's start point.
    target: Point,
    reported: Point,
}

impl Mouse {
    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn irq_pending(&self) -> bool {
        !self.input.is_empty()
    }

    pub fn read(&mut self) -> u8 {
        let byte = self.input.pop_front().unwrap_or(0);
        // A stalled guest may have filled the FIFO. Catch up to the latest
        // sample once there's space, including a release outside the window.
        self.report();
        byte
    }

    pub fn clear(&mut self) {
        self.input.clear();
    }

    pub fn command(&mut self, byte: u8) -> bool {
        let reply: &[u8] = if self.parameter {
            self.parameter = false;
            &[ACK]
        } else {
            match byte {
                0xff => {
                    self.enabled = false;
                    self.reported = Point::default();
                    &[ACK, 0xaa, 0] // Self-test and standard mouse ID.
                }
                0xf2 => &[ACK, 0],
                0xf4..=0xf6 => {
                    self.enabled = byte == 0xf4;
                    &[ACK]
                }
                0xe8 | 0xf3 => {
                    // The display fixes sampling rate and counts per pixel.
                    self.parameter = true;
                    &[ACK]
                }
                0xe6 | 0xea => &[ACK], // 1:1 scaling, stream mode
                _ => &[RESEND],
            }
        };
        // Reserve space for command replies separately from pointer traffic.
        if self.input.len() + reply.len() > MAX_BACKLOG {
            return false;
        }
        self.input.extend(reply);
        self.report();
        reply[0] == ACK
    }

    pub fn point(&mut self, x: i16, y: i16, buttons: u8) {
        self.target = Point { x, y, buttons };
        self.report();
    }

    pub fn release(&mut self) {
        self.target.buttons = 0;
        self.report();
    }

    fn report(&mut self) {
        // Reserve the final three bytes for a command. Split long motions
        // into signed-byte steps so simple guests need no 9-bit arithmetic.
        while self.enabled && self.target != self.reported && self.input.len() + 6 <= MAX_BACKLOG {
            let dx = self.target.x - self.reported.x;
            let dy = self.reported.y - self.target.y; // PS/2 positive Y is up.
            let parts = (dx.abs().max(dy.abs()).max(1) + 126) / 127;
            let (dx, dy) = (dx / parts, dy / parts);
            self.reported.x += dx;
            self.reported.y -= dy;
            if parts == 1 {
                self.reported.buttons = self.target.buttons;
            }
            let flags =
                8 | self.reported.buttons | (u8::from(dx < 0) << 4) | (u8::from(dy < 0) << 5);
            self.input.extend([flags, dx as u8, dy as u8]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enable(mouse: &mut Mouse) {
        assert!(mouse.command(0xf4));
        assert_eq!(mouse.read(), ACK);
    }

    fn read_packet(mouse: &mut Mouse, point: &mut Point) {
        assert!(mouse.input.len() >= 3);
        let flags = mouse.read();
        let dx = i16::from(mouse.read() as i8);
        let dy = i16::from(mouse.read() as i8);
        assert_eq!(flags & 0xcc, 8);
        assert_eq!(flags & 0x10 != 0, dx < 0);
        assert_eq!(flags & 0x20 != 0, dy < 0);
        assert!(dx.abs() <= 127 && dy.abs() <= 127);
        point.x += dx;
        point.y -= dy;
        point.buttons = flags & 3;
    }

    #[test]
    fn every_bitmap_point_round_trips_including_rapid_diagonal_moves() {
        let mut m = Mouse::default();
        enable(&mut m);
        let mut cursor = Point::default();
        for y in 0..240 {
            for x in 0..320 {
                let target = Point {
                    x,
                    y,
                    buttons: ((x + y) % 4) as u8,
                };
                for p in [
                    target,
                    Point {
                        x: 319 - x,
                        y: 239 - y,
                        buttons: 0,
                    },
                ] {
                    m.point(p.x, p.y, p.buttons);
                    let start = cursor.buttons;
                    while m.irq_pending() {
                        read_packet(&mut m, &mut cursor);
                        if m.irq_pending() {
                            assert_eq!(cursor.buttons, start);
                        }
                    }
                    assert_eq!(cursor, p);
                    m.point(p.x, p.y, p.buttons);
                    assert!(!m.irq_pending());
                }
            }
        }
    }

    #[test]
    fn a_full_fifo_preserves_whole_packets_and_the_final_release() {
        let mut m = Mouse::default();
        enable(&mut m);
        for _ in 0..1000 {
            m.point(0, 0, 1);
            m.point(319, 199, 3);
        }
        m.release();
        assert!(m.input.len() <= MAX_BACKLOG);
        let mut cursor = Point::default();
        while m.irq_pending() {
            read_packet(&mut m, &mut cursor);
        }
        assert_eq!(
            cursor,
            Point {
                x: 319,
                y: 199,
                buttons: 0
            }
        );
    }

    #[test]
    fn commands_and_parameters_preserve_the_three_byte_protocol() {
        let mut m = Mouse::default();
        m.point(164, 110, 1);
        assert!(!m.enabled() && !m.irq_pending());
        for b in [0xff, 0xf2, 0xe8, 2, 0xf3, 100, 0xea, 0xe6] {
            assert!(m.command(b));
        }
        for b in [ACK, 0xaa, 0, ACK, 0, ACK, ACK, ACK, ACK, ACK, ACK] {
            assert_eq!(m.read(), b);
        }
        assert!(!m.irq_pending());
        enable(&mut m);
        assert_eq!([m.read(), m.read(), m.read()], [0x29, 4, 246]);
        assert!(m.command(0xf5));
        assert_eq!(m.read(), ACK);
        m.release();
        assert!(!m.irq_pending());
        enable(&mut m);
        assert_eq!([m.read(), m.read(), m.read()], [8, 0, 0]);
        assert!(!m.irq_pending());
    }
}
