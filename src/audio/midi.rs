//! K2 MIDI OUT. A serial byte has a start bit, eight data bits and a stop
//! bit. Keep the transmit clock running even when there is no PCM output.
use std::collections::VecDeque;

const BYTE_CLOCKS: u32 = 6_300_000 * 10 / 31_250;

#[derive(Default)]
pub(super) struct Port {
    fifo: VecDeque<u8>,
    clocks: u32,
}

impl Port {
    pub(super) fn read(&self, addr: u16) -> u8 {
        match addr {
            0xdda0 => 2 | (u8::from(self.fifo.is_empty()) << 2),
            0xdda4 => self.fifo.len() as u8,
            0xdda5 => (self.fifo.len() >> 8) as u8,
            _ => 0, // no external MIDI IN
        }
    }

    pub(super) fn write(&mut self, data: u8) {
        if self.fifo.len() < 0xfff {
            self.fifo.push_back(data);
        }
    }

    pub(super) fn advance(&mut self, cycles: u32) -> Option<u8> {
        // Board::frame advances audio at most one scanline (200 clocks).
        debug_assert!(cycles < BYTE_CLOCKS);
        if self.fifo.is_empty() {
            return None;
        }
        self.clocks += cycles;
        if self.clocks < BYTE_CLOCKS {
            return None;
        }
        self.clocks -= BYTE_CLOCKS;
        let byte = self.fifo.pop_front();
        if self.fifo.is_empty() {
            self.clocks = 0;
        }
        byte
    }
}

#[cfg(any(feature = "midi", test))]
#[derive(Default)]
pub(super) struct Decoder {
    status: u8,
    first: Option<u8>,
}

#[cfg(any(feature = "midi", test))]
impl Decoder {
    pub(super) fn push(&mut self, byte: u8) -> Option<[u8; 3]> {
        match byte {
            0xff => {
                *self = Self::default();
                Some([byte, 0, 0])
            }
            0xf8.. => None, // realtime messages do not interrupt running status
            0x80.. => {
                self.first = None;
                self.status = if byte < 0xf0 { byte } else { 0 };
                None
            }
            _ if self.status == 0 => None,
            _ if matches!(self.status, 0xc0..=0xdf) => Some([self.status, byte, 0]),
            _ => {
                if let Some(first) = self.first.take() {
                    Some([self.status, first, byte])
                } else {
                    self.first = Some(byte);
                    None
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_timing_and_empty_flags() {
        let mut uart = Port::default();
        assert_eq!(uart.read(0xdda0), 6);
        uart.write(0x90);
        uart.write(60);
        assert_eq!(uart.read(0xdda0), 2);
        assert_eq!(uart.read(0xdda4), 2);
        for _ in 0..10 {
            assert_eq!(uart.advance(200), None);
        }
        assert_eq!(uart.advance(17), Some(0x90));
        assert_eq!(uart.advance(2014), None);
        assert_eq!(uart.advance(1), Some(60));
        assert_eq!(uart.read(0xdda0), 6);
    }

    #[test]
    fn handles_running_status_and_realtime_bytes() {
        let mut d = Decoder::default();
        let bytes = [
            0xc2, 75, 0xb2, 91, 60, 93, 21, 0x92, 69, 0xf8, 97, 69, 0, 0xf0, 1, 2, 0xf7, 3, 4,
        ];
        let events: Vec<_> = bytes.into_iter().filter_map(|b| d.push(b)).collect();
        assert_eq!(
            events,
            [
                [0xc2, 75, 0],
                [0xb2, 91, 60],
                [0xb2, 93, 21],
                [0x92, 69, 97],
                [0x92, 69, 0]
            ]
        );
    }
}
