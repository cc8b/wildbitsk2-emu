//! Headless audio uses the same clock and mixer as the host device. Keep
//! only one refresh of PCM in memory, including across video mode changes.
use super::synth::{Clock, Mixer};
use std::{
    fs::File,
    io::{self, Seek, Write},
    path::Path,
};

const RATE: u32 = 48_000;
const BYTES_PER_PAIR: u16 = 4;

pub(super) struct Recorder {
    file: File,
    clock: Clock,
    frame: Vec<u8>,
    written: u32,
}

impl Recorder {
    pub(super) fn new(path: &Path) -> io::Result<Self> {
        let mut file = File::create(path)?;
        file.write_all(&header(0))?;
        Ok(Self {
            file,
            clock: Clock::new(RATE),
            frame: Vec::with_capacity(3200),
            written: 0,
        })
    }

    pub(super) fn advance(&mut self, mixer: &mut Mixer, cycles: u32) {
        self.clock.advance(mixer, cycles, |pair| {
            for value in pair {
                let sample = (value * f32::from(i16::MAX)).round() as i16;
                self.frame.extend_from_slice(&sample.to_le_bytes());
            }
        });
    }

    pub(super) fn end_frame(&mut self) -> io::Result<()> {
        if self.frame.len() > (u32::MAX - 36 - self.written) as usize {
            return Err(io::Error::other(
                "WAV recording exceeds the RIFF size limit",
            ));
        }
        self.file.write_all(&self.frame)?;
        self.written += self.frame.len() as u32;
        self.frame.clear();
        Ok(())
    }

    pub(super) fn finish(mut self) -> io::Result<()> {
        self.file.rewind()?;
        self.file.write_all(&header(self.written))?;
        self.file.flush()
    }
}

// Use the number of samples actually emitted. The guest may switch
// between 60 and 70 Hz at any time during the recording.
fn header(bytes: u32) -> [u8; 44] {
    let mut h = [0; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + bytes).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&2u16.to_le_bytes()); // left, right
    h[24..28].copy_from_slice(&RATE.to_le_bytes());
    h[28..32].copy_from_slice(&(RATE * u32::from(BYTES_PER_PAIR)).to_le_bytes());
    h[32..34].copy_from_slice(&BYTES_PER_PAIR.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&bytes.to_le_bytes());
    h
}
