//! VS1053b audio decoder and the K2's FPGA interface to it.
//!
//! Guest ports: https://wiki.f256foenix.com/index.php?title=Use_the_VS1053b_chip
//! and the working K2 programs in https://github.com/Mu0n/F256KsimpleCdoodles
//! (sfx4, mp3). Chip behavior: VLSI's VS1053b datasheet, chapters 8 and 9.
//!
//! | Port        | Read                                   | Write              |
//! | ----------- | -------------------------------------- | ------------------ |
//! | $D700       | control, bit 7 busy                    | bit 0 start, bit 1 read |
//! | $D701       | register number                        | register number    |
//! | $D702-$D703 | result of the last register read       | value to send      |
//! | $D704       | bytes waiting in the FIFO, bits 7-0    |                    |
//! | $D705       | bit 7 empty, bit 6 full, count bits 10-8 |                  |
//! | $D707       |                                        | stream data        |
//!
//! Data passes from the 2 KiB FPGA FIFO to the chip's own stream buffer, and
//! as decoded samples through its audio buffer, so a program hears the delay
//! of everything it queued. WAV (8 and 16 bit PCM, IMA ADPCM) and MP3 play.
//! Other formats, plug-ins and real-time MIDI are accepted but silent.
use nanomp3_core::{Channels, Decoder, MAX_SAMPLES_PER_FRAME};
use std::collections::VecDeque;

const FIFO: usize = 2048;
const STREAM: usize = 2048;
const PCM: usize = 2048;
// The FPGA's serial clock is undocumented. This is about 500 KB/s, well
// above what any supported format consumes and below the chip's limit.
const CYCLES_PER_BYTE: u32 = 12;
// A 32-bit register command at a similar clock.
const COMMAND_CYCLES: u32 = 100;
// Loudness beside the PSG pair is a matter of the board's analog mixer.
const GAIN: f32 = 0.6;

const MODE: usize = 0;
const STATUS: usize = 1;
const CLOCKF: usize = 3;
const DECODE_TIME: usize = 4;
const AUDATA: usize = 5;
const WRAM: usize = 6;
const WRAMADDR: usize = 7;
const HDAT0: usize = 8;
const HDAT1: usize = 9;
const VOL: usize = 11;

const SM_RESET: u16 = 4;
const SM_CANCEL: u16 = 8;

#[derive(Clone, Copy, Default)]
struct Pcm {
    rate: u32,
    stereo: bool,
    bits: u16,
    /// IMA ADPCM block length, or zero for linear PCM
    block: usize,
    /// None plays until the guest cancels
    left: Option<u32>,
}

enum State {
    /// Looking for the start of a file.
    Idle,
    /// Inside a RIFF file, before its samples. Holds the format once known.
    Chunks(Option<Pcm>),
    /// Skip an uninteresting chunk, then return to the chunk list.
    Skip(u32, Option<Pcm>),
    Samples(Pcm),
    Mp3,
    /// A file this model cannot play. Discard it until cancelled.
    Ignored,
}

pub(super) struct Vs1053 {
    control: u8,
    address: u8,
    data: [u8; 2],
    result: [u8; 2],
    busy: u32,
    credit: u32,
    fifo: VecDeque<u8>,
    stream: VecDeque<u8>,
    pcm: VecDeque<[f32; 2]>,
    regs: [u16; 16],
    wram: Vec<u16>,
    state: State,
    mp3: Option<Box<Decoder>>,
    rate: u32,
    phase: f64,
    now: [f32; 2],
    next: [f32; 2],
    second: u32,
    warned: bool,
}

impl Default for Vs1053 {
    fn default() -> Self {
        let mut chip = Self {
            control: 0,
            address: 0,
            data: [0; 2],
            result: [0; 2],
            busy: 0,
            credit: 0,
            fifo: VecDeque::new(),
            stream: VecDeque::new(),
            pcm: VecDeque::new(),
            regs: [0; 16],
            wram: Vec::new(),
            state: State::Idle,
            mp3: None,
            rate: 8000,
            phase: 0.0,
            now: [0.0; 2],
            next: [0.0; 2],
            second: 0,
            warned: false,
        };
        chip.reset();
        chip
    }
}

impl Vs1053 {
    /// SCI_VOL survives a software reset (VS1053b datasheet, 9.6.11).
    /// Power-on starts at full volume. The FPGA FIFO is outside the chip.
    fn reset(&mut self) {
        let volume = self.regs[VOL];
        self.regs = [0; 16];
        self.regs[VOL] = volume;
        self.regs[MODE] = 0x0800; // SM_SDINEW
        self.regs[STATUS] = 0x0040; // chip version 4
        self.stop();
        self.pcm.clear();
        self.now = [0.0; 2];
        self.next = [0.0; 2];
        self.phase = 0.0;
        self.second = 0;
        self.set_rate(8000, false);
    }

    fn stop(&mut self) {
        self.stream.clear();
        self.state = State::Idle;
        self.mp3 = None;
        self.regs[HDAT0] = 0;
        self.regs[HDAT1] = 0;
    }

    fn set_rate(&mut self, rate: u32, stereo: bool) {
        let rate = rate.min(48000);
        if rate != self.rate {
            // DECODE_TIME continues across files. Keep the fraction of a
            // second in units of the new sample clock.
            self.second = self.second * rate / self.rate.max(1);
            self.rate = rate;
        }
        self.regs[AUDATA] = (self.rate & 0xfffe) as u16 | u16::from(stereo);
    }

    // Only change the output clock once the preceding file's samples have
    // played. A guest can still intentionally retune the clock via AUDATA.
    fn waiting_for_rate_change(&self, rate: u32) -> bool {
        self.rate != rate.min(48000) && !self.pcm.is_empty()
    }

    pub(super) fn read(&self, addr: u16) -> u8 {
        match addr {
            0xd700 => (self.control & 0x7f) | if self.busy > 0 { 0x80 } else { 0 },
            0xd701 => self.address,
            0xd702 | 0xd703 => self.result[(addr & 1) as usize],
            // A full FIFO reads as zero in the eleven count bits.
            0xd704 => self.fifo.len() as u8,
            0xd705 => {
                (u8::from(self.fifo.is_empty()) << 7)
                    | (u8::from(self.fifo.len() == FIFO) << 6)
                    | ((self.fifo.len() >> 8) as u8 & 7)
            }
            _ => 0,
        }
    }

    pub(super) fn write(&mut self, addr: u16, val: u8) {
        match addr {
            0xd700 => {
                let start = val & 1 != 0 && self.control & 1 == 0;
                self.control = val & 0x7f;
                if start && self.busy == 0 {
                    self.busy = COMMAND_CYCLES;
                    if val & 2 != 0 {
                        self.result = self.read_register().to_le_bytes();
                    } else {
                        self.write_register(u16::from_le_bytes(self.data));
                    }
                }
            }
            0xd701 => self.address = val & 15,
            0xd702 | 0xd703 => self.data[(addr & 1) as usize] = val,
            0xd707 if self.fifo.len() < FIFO => self.fifo.push_back(val),
            _ => {}
        }
    }

    fn read_register(&mut self) -> u16 {
        let i = self.address as usize;
        if i == WRAM {
            let at = self.regs[WRAMADDR];
            self.regs[WRAMADDR] = at.wrapping_add(1);
            return self.wram.get(at as usize).copied().unwrap_or(0);
        }
        self.regs[i]
    }

    fn write_register(&mut self, value: u16) {
        let i = self.address as usize;
        match i {
            MODE => {
                if value & SM_RESET != 0 {
                    self.reset();
                    return;
                }
                self.regs[MODE] = value & !SM_CANCEL;
                if value & SM_CANCEL != 0 {
                    self.stop();
                }
            }
            WRAM => {
                if self.wram.is_empty() {
                    self.wram = vec![0; 0x10000];
                }
                let at = self.regs[WRAMADDR];
                self.wram[at as usize] = value;
                self.regs[WRAMADDR] = at.wrapping_add(1);
            }
            // Bit zero reports the stream's channels, even on a rate write.
            AUDATA => self.set_rate(u32::from(value & 0xfffe), self.regs[AUDATA] & 1 != 0),
            DECODE_TIME => {
                self.regs[DECODE_TIME] = value;
                self.second = 0;
            }
            HDAT0 | HDAT1 => {}
            _ => self.regs[i] = value,
        }
    }

    /// The playback clock scales with a wrong crystal setting. The K2 has
    /// the standard 12.288 MHz crystal, so SC_FREQ is zero in practice.
    fn output_rate(&self) -> f64 {
        let freq = self.regs[CLOCKF] & 0x7ff;
        if freq == 0 {
            f64::from(self.rate)
        } else {
            f64::from(self.rate) * 12_288_000.0 / (8_000_000.0 + 4000.0 * f64::from(freq))
        }
    }

    /// Finish register commands, move stream data and decode it.
    pub(super) fn advance(&mut self, cycles: u32) {
        self.busy = self.busy.saturating_sub(cycles);
        if self.fifo.is_empty() && self.stream.is_empty() {
            self.credit = 0;
            return;
        }
        self.credit += cycles;
        while self.credit >= CYCLES_PER_BYTE {
            self.credit -= CYCLES_PER_BYTE;
            if self.stream.len() < STREAM {
                if let Some(byte) = self.fifo.pop_front() {
                    self.stream.push_back(byte);
                }
            }
        }
        while self.decode() {}
    }

    fn peek<const N: usize>(&self) -> Option<[u8; N]> {
        if self.stream.len() < N {
            return None;
        }
        Some(std::array::from_fn(|i| self.stream[i]))
    }

    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let bytes = self.peek()?;
        self.stream.drain(..N);
        Some(bytes)
    }

    fn push(&mut self, pair: [f32; 2]) {
        self.pcm.push_back(pair);
        self.second += 1;
        if self.second >= self.rate {
            self.second = 0;
            self.regs[DECODE_TIME] = self.regs[DECODE_TIME].wrapping_add(1);
        }
    }

    /// Do one step. False means waiting for data or for room.
    fn decode(&mut self) -> bool {
        match self.state {
            State::Idle => self.find_file(),
            State::Chunks(format) => self.read_chunk(format),
            State::Skip(left, format) => {
                let n = self.stream.len().min(left as usize);
                self.stream.drain(..n);
                let left = left - n as u32;
                self.state = if left == 0 {
                    State::Chunks(format)
                } else {
                    State::Skip(left, format)
                };
                left == 0
            }
            State::Samples(pcm) => self.play_pcm(pcm),
            State::Mp3 => self.play_mp3(),
            State::Ignored => {
                self.stream.clear();
                false
            }
        }
    }

    fn find_file(&mut self) -> bool {
        let Some(head) = self.peek::<12>() else {
            return false;
        };
        if &head[..4] == b"RIFF" && &head[8..] == b"WAVE" {
            self.stream.drain(..12);
            self.state = State::Chunks(None);
        } else if mp3_frame(&head[..4].try_into().unwrap()).is_some() {
            self.state = State::Mp3;
            self.mp3 = Some(Box::new(Decoder::new()));
        } else if &head[..3] == b"ID3" {
            // Tag length in four 7-bit digits, after the ten-byte header.
            let size = head[6..10]
                .iter()
                .fold(0u32, |n, &b| (n << 7) | u32::from(b & 127));
            self.stream.drain(..10);
            // Reuse the skipping state. No chunk header parses as MP3 sync,
            // so read_chunk returns such a stream to this function.
            self.state = State::Skip(size, None);
            if size == 0 {
                self.state = State::Idle;
            }
        } else if [&b"OggS"[..], b"fLaC", b"MThd", b"ADIF", b"\x30\x26\xb2\x75"]
            .contains(&&head[..4])
        {
            self.ignore("this file format");
        } else {
            self.stream.pop_front();
        }
        true
    }

    fn ignore(&mut self, what: &str) {
        if !self.warned {
            eprintln!("k2emu: the VS1053 model cannot play {what}. It stays silent.");
            self.warned = true;
        }
        self.state = State::Ignored;
    }

    fn read_chunk(&mut self, format: Option<Pcm>) -> bool {
        let Some(head) = self.peek::<8>() else {
            return false;
        };
        if format.is_none() && mp3_frame(&head[..4].try_into().unwrap()).is_some() {
            self.state = State::Idle; // after an ID3 tag
            return true;
        }
        let size = u32::from_le_bytes(head[4..].try_into().unwrap());
        match (&head[..4], format) {
            (b"fmt ", _) if size >= 16 => {
                let Some(f) = self.peek::<24>() else {
                    return false;
                };
                self.stream.drain(..24);
                let word = |i: usize| u16::from_le_bytes([f[8 + i], f[9 + i]]);
                let pcm = Pcm {
                    rate: u32::from_le_bytes(f[12..16].try_into().unwrap()),
                    stereo: word(2) == 2,
                    bits: word(14),
                    block: if word(0) == 0x11 {
                        word(12) as usize
                    } else {
                        0
                    },
                    left: None,
                };
                let linear = word(0) == 1 && matches!(pcm.bits, 8 | 16);
                let header = if pcm.stereo { 8 } else { 4 };
                let adpcm = word(0) == 0x11
                    && pcm.bits == 4
                    && pcm.block > header
                    && pcm.block <= STREAM
                    && pcm.block.is_multiple_of(header);
                if !matches!(word(2), 1 | 2) || pcm.rate == 0 || !(linear || adpcm) {
                    self.ignore("this WAV encoding");
                    return true;
                }
                // HDAT0 is the byte rate for WAV files.
                self.regs[HDAT1] = 0x7665;
                self.regs[HDAT0] = u32::from_le_bytes(f[16..20].try_into().unwrap()) as u16;
                self.state = skip(size - 16, Some(pcm));
            }
            (b"data", Some(mut pcm)) => {
                if self.waiting_for_rate_change(pcm.rate) {
                    return false;
                }
                self.stream.drain(..8);
                pcm.left = (size != u32::MAX).then_some(size);
                self.set_rate(pcm.rate, pcm.stereo);
                self.state = State::Samples(pcm);
            }
            (id, _) if id.iter().all(|b| (32..127).contains(b)) => {
                self.stream.drain(..8);
                self.state = skip(size, format);
            }
            _ => {
                self.stop_file();
            }
        }
        true
    }

    /// The file ended. Look for another one in the following data.
    fn stop_file(&mut self) {
        self.state = State::Idle;
        self.mp3 = None;
        self.regs[HDAT0] = 0;
        self.regs[HDAT1] = 0;
    }

    fn play_pcm(&mut self, mut pcm: Pcm) -> bool {
        let unit = if pcm.block > 0 {
            pcm.block
        } else {
            usize::from(pcm.bits / 8) << u32::from(pcm.stereo)
        };
        if pcm.left.is_some_and(|left| (left as usize) < unit) {
            self.stop_file();
            return true;
        }
        let samples = if pcm.block > 0 {
            let header = if pcm.stereo { 8 } else { 4 };
            // Two samples a byte, shared by the channels, and one in the header.
            1 + (pcm.block - header) * 2 / (header / 4)
        } else {
            1
        };
        if self.stream.len() < unit || self.pcm.len() + samples > PCM.max(samples) {
            return false;
        }
        if pcm.block > 0 {
            let block: Vec<u8> = self.stream.drain(..unit).collect();
            for pair in ima_block(&block, pcm.stereo) {
                self.push(pair);
            }
        } else {
            let mut channel = || {
                if pcm.bits == 8 {
                    (f32::from(self.stream.pop_front().unwrap()) - 128.0) / 128.0
                } else {
                    let [a, b] = self.take().unwrap();
                    f32::from(i16::from_le_bytes([a, b])) / 32768.0
                }
            };
            let left = channel();
            let right = if pcm.stereo { channel() } else { left };
            self.push([left, right]);
        }
        if let Some(left) = &mut pcm.left {
            *left -= unit as u32;
        }
        self.state = State::Samples(pcm);
        true
    }

    fn play_mp3(&mut self) -> bool {
        let Some(head) = self.peek::<4>() else {
            return false;
        };
        let Some((length, rate)) = mp3_frame(&head) else {
            self.stop_file();
            return true;
        };
        if self.stream.len() < length
            || self.pcm.len() + MAX_SAMPLES_PER_FRAME / 2 > PCM
            || self.waiting_for_rate_change(rate)
        {
            return false;
        }
        let frame: Vec<u8> = self.stream.drain(..length).collect();
        let mut out = [0f32; MAX_SAMPLES_PER_FRAME];
        let decoder = self.mp3.as_mut().expect("created with the MP3 state");
        // The first frames of a stream cut from a longer one yield no audio.
        if let (_, Ok(info)) = decoder.decode(&frame, &mut out) {
            let stereo = info.channels == Channels::Stereo;
            self.regs[HDAT1] = u16::from_be_bytes([head[0], head[1]]);
            self.regs[HDAT0] = u16::from_be_bytes([head[2], head[3]]);
            self.set_rate(info.sample_rate, stereo);
            let step = if stereo { 2 } else { 1 };
            for pair in out[..info.samples_produced * step].chunks_exact(step) {
                self.push([pair[0], pair[step - 1]]);
            }
        }
        true
    }

    /// The next sample at the host's rate. An empty buffer fades to silence.
    pub(super) fn sample(&mut self, rate: u32) -> [f32; 2] {
        if self.pcm.is_empty() && self.now == [0.0; 2] && self.next == [0.0; 2] {
            return [0.0; 2];
        }
        self.phase += self.output_rate() / f64::from(rate);
        while self.phase >= 1.0 {
            self.phase -= 1.0;
            self.now = self.next;
            self.next = self.pcm.pop_front().unwrap_or_else(|| {
                self.now
                    .map(|v| if v.abs() < 1.0e-4 { 0.0 } else { v * 0.9 })
            });
        }
        let volume = self.regs[VOL].to_be_bytes();
        std::array::from_fn(|i| {
            if volume[i] >= 0xfe {
                return 0.0;
            }
            let value = self.now[i] + (self.next[i] - self.now[i]) * self.phase as f32;
            value * GAIN * 10f32.powf(-f32::from(volume[i]) / 40.0)
        })
    }
}

// RIFF chunks are padded to an even length.
fn skip(size: u32, format: Option<Pcm>) -> State {
    match size.saturating_add(size & 1) {
        0 => State::Chunks(format),
        n => State::Skip(n, format),
    }
}

/// Byte length and sample rate of the MPEG layer III frame.
fn mp3_frame(head: &[u8; 4]) -> Option<(usize, u32)> {
    if head[0] != 0xff || head[1] & 0xe6 != 0xe2 {
        return None;
    }
    let version = (head[1] >> 3) & 3;
    let rate = [44100, 48000, 32000, 0][(head[2] as usize >> 2) & 3];
    let index = head[2] as usize >> 4;
    if version == 1 || rate == 0 || index == 0 || index == 15 {
        return None;
    }
    const FIRST: [usize; 14] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
    ];
    const LATER: [usize; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];
    let padding = usize::from((head[2] >> 1) & 1);
    let (factor, rate) = match version {
        3 => (144_000 * FIRST[index - 1], rate),
        2 => (72_000 * LATER[index - 1], rate / 2),
        _ => (72_000 * LATER[index - 1], rate / 4),
    };
    Some((factor / rate + padding, rate as u32))
}

const IMA_STEP: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const IMA_INDEX: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

/// One Microsoft IMA ADPCM block. Stereo interleaves four bytes a channel.
fn ima_block(block: &[u8], stereo: bool) -> Vec<[f32; 2]> {
    let channels = if stereo { 2 } else { 1 };
    let mut out: [Vec<f32>; 2] = Default::default();
    for (c, samples) in out.iter_mut().enumerate().take(channels) {
        let h = &block[c * 4..];
        let mut value = i32::from(i16::from_le_bytes([h[0], h[1]]));
        let mut index = i32::from(h[2]).min(88);
        samples.push(value as f32 / 32768.0);
        for group in block[channels * 4..]
            .chunks_exact(4)
            .skip(c)
            .step_by(channels)
        {
            for nibble in group.iter().flat_map(|b| [b & 15, b >> 4]) {
                let step = IMA_STEP[index as usize];
                let mut diff = step >> 3;
                for bit in 0..3 {
                    if nibble & (4 >> bit) != 0 {
                        diff += step >> bit;
                    }
                }
                value += if nibble & 8 != 0 { -diff } else { diff };
                value = value.clamp(-32768, 32767);
                index = (index + IMA_INDEX[(nibble & 7) as usize]).clamp(0, 88);
                samples.push(value as f32 / 32768.0);
            }
        }
    }
    let right = if stereo { &out[1] } else { &out[0] };
    out[0].iter().zip(right).map(|(&l, &r)| [l, r]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(chip: &mut Vs1053, register: u8, value: u16) {
        chip.write(0xd701, register);
        chip.write(0xd702, value as u8);
        chip.write(0xd703, (value >> 8) as u8);
        chip.write(0xd700, 1);
        assert_eq!(chip.read(0xd700), 0x81);
        chip.write(0xd700, 0);
        assert_eq!(chip.read(0xd700), 0x80);
        chip.advance(200);
        assert_eq!(chip.read(0xd700), 0);
    }

    fn query(chip: &mut Vs1053, register: u8) -> u16 {
        chip.write(0xd701, register);
        chip.write(0xd700, 3);
        chip.write(0xd700, 0);
        chip.advance(200);
        u16::from_le_bytes([chip.read(0xd702), chip.read(0xd703)])
    }

    fn wav(rate: u32, channels: u16, format: u16, bits: u16, block: u16, size: u32) -> Vec<u8> {
        let mut h = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
        h.extend(format.to_le_bytes());
        h.extend(channels.to_le_bytes());
        h.extend(rate.to_le_bytes());
        h.extend((rate * u32::from(block)).to_le_bytes());
        h.extend(block.to_le_bytes());
        h.extend(bits.to_le_bytes());
        h.extend(b"data");
        h.extend(size.to_le_bytes());
        h
    }

    fn free(chip: &Vs1053) -> usize {
        if chip.read(0xd705) & 0x40 != 0 {
            return 0;
        }
        FIFO - (chip.read(0xd704) as usize | (chip.read(0xd705) as usize & 7) << 8)
    }

    // Feed as a guest would, one scanline at a time, and collect 48 kHz output.
    fn play(chip: &mut Vs1053, data: &[u8], lines: usize) -> Vec<[f32; 2]> {
        let (mut at, mut due, mut out) = (0, 0, Vec::new());
        for _ in 0..lines {
            let n = free(chip).min(data.len() - at);
            for &b in &data[at..at + n] {
                chip.write(0xd707, b);
            }
            at += n;
            chip.advance(200);
            due += 200 * 48_000;
            while due >= 6_300_000 {
                due -= 6_300_000;
                out.push(chip.sample(48_000));
            }
        }
        assert_eq!(at, data.len());
        out
    }

    fn rising(out: &[[f32; 2]], channel: usize) -> usize {
        out.windows(2)
            .filter(|w| w[0][channel] < 0.0 && w[1][channel] >= 0.0)
            .count()
    }

    #[test]
    fn registers_have_documented_defaults_and_read_back() {
        let mut chip = Vs1053::default();
        assert_eq!(query(&mut chip, 0), 0x0800);
        assert_eq!((query(&mut chip, 1) >> 4) & 15, 4);
        assert_eq!(query(&mut chip, 11), 0);
        command(&mut chip, 3, 0xe000);
        assert_eq!(query(&mut chip, 3), 0xe000);
        command(&mut chip, 11, 0x0407);
        assert_eq!(query(&mut chip, 11), 0x0407);
        command(&mut chip, 7, 0x8050);
        command(&mut chip, 6, 0x1234);
        command(&mut chip, 6, 0x5678);
        command(&mut chip, 7, 0x8050);
        assert_eq!(query(&mut chip, 6), 0x1234);
        assert_eq!(query(&mut chip, 6), 0x5678);
        command(&mut chip, 4, 15);
        command(&mut chip, 0, 0x0804); // software reset
        assert_eq!(query(&mut chip, 0), 0x0800);
        assert_eq!(query(&mut chip, 4), 0);
        assert_eq!(query(&mut chip, 11), 0x0407);
    }

    #[test]
    fn audata_writes_adjust_rate_but_keep_the_stream_channel_count() {
        let mut chip = Vs1053::default();
        for channels in [1, 2] {
            let mut data = wav(44100, channels, 1, 8, channels, 32);
            data.extend([0x80; 32]);
            play(&mut chip, &data, 100);
            let stereo = channels - 1;
            assert_eq!(query(&mut chip, 5), 44100 | stereo);
            command(&mut chip, 5, 44160 | (stereo ^ 1));
            assert_eq!(query(&mut chip, 5), 44160 | stereo);
        }
    }

    #[test]
    fn consecutive_files_keep_their_own_rates_and_share_elapsed_time() {
        let mut chip = Vs1053::default();
        let mut data = Vec::new();
        // The second header arrives while many samples of the first file
        // are queued. Each half-second must last for 24,000 host samples.
        for (rate, level) in [(8000, 0xc0), (48000, 0x40)] {
            data.extend(wav(rate, 1, 1, 8, 1, rate / 2));
            data.extend(std::iter::repeat_n(level, rate as usize / 2));
        }
        let out = play(&mut chip, &data, 35_000);
        let start = out.iter().position(|p| p[0] > 0.15).unwrap();
        let flip = out.iter().position(|p| p[0] < -0.15).unwrap();
        let end = out.iter().rposition(|p| p[0] < -0.15).unwrap();
        assert!((flip - start).abs_diff(24000) < 10, "{start} to {flip}");
        assert!((end - flip).abs_diff(24000) < 10, "{flip} to {end}");
        assert_eq!(query(&mut chip, 4), 1);
    }

    #[test]
    fn a_tag_larger_than_the_stream_buffer_precedes_real_mp3_frames() {
        let mut chip = Vs1053::default();
        // A 4096-byte ID3v2.4 tag and 10 valid silent Layer III frames.
        // At 32 kHz, 128 kb/s stereo each frame is 576 bytes, 1152 pairs.
        let mut data = b"ID3\x04\0\0\0\0\x20\0".to_vec();
        data.resize(10 + 4096, 0);
        for _ in 0..10 {
            data.extend([0xff, 0xfb, 0x98, 0x00]);
            data.resize(data.len() + 572, 0);
        }
        let out = play(&mut chip, &data, 15_000);
        assert!(out.iter().all(|p| *p == [0.0; 2]));
        assert_eq!(query(&mut chip, 5), 32001);
        assert_eq!(query(&mut chip, 9), 0xfffb);
        assert_eq!(query(&mut chip, 8), 0x9800);
        assert_eq!(chip.second, 10 * 1152);
    }

    #[test]
    fn fifo_count_and_flags_follow_the_fpga_register_file() {
        let mut chip = Vs1053::default();
        assert_eq!(chip.read(0xd705), 0x80);
        for _ in 0..0x123 {
            chip.write(0xd707, 0);
        }
        assert_eq!((chip.read(0xd704), chip.read(0xd705)), (0x23, 1));
        for _ in 0..FIFO {
            chip.write(0xd707, 0); // the excess is lost
        }
        assert_eq!((chip.read(0xd704), chip.read(0xd705)), (0, 0x40));
        chip.advance(CYCLES_PER_BYTE);
        assert_eq!((chip.read(0xd704), chip.read(0xd705)), (0xff, 7));
    }

    #[test]
    fn eight_bit_wav_plays_at_its_rate_with_channel_volume() {
        let mut chip = Vs1053::default();
        command(&mut chip, 11, 0x00fe);
        // 441 Hz square wave at 22050 Hz, streaming length
        let mut data = wav(22050, 1, 1, 8, 1, u32::MAX);
        data.extend((0..22050).map(|i| if i % 50 < 25 { 0x40 } else { 0xc0 }));
        let out = play(&mut chip, &data, 35_000);
        assert!(
            (440..=442).contains(&rising(&out, 0)),
            "{}",
            rising(&out, 0)
        );
        assert!(out
            .iter()
            .all(|p| p[1] == 0.0 && p[0].abs() <= 0.5 * GAIN + 1e-6));
        assert_eq!(query(&mut chip, 5), 22050);
        assert_eq!(query(&mut chip, 9), 0x7665);
        assert_eq!(query(&mut chip, 4), 1);
        assert_eq!(chip.sample(48_000), [0.0; 2]);
    }

    #[test]
    fn a_finite_file_ends_and_the_next_one_plays() {
        let mut chip = Vs1053::default();
        let mut data = wav(8000, 2, 1, 16, 4, 400);
        for _ in 0..100 {
            data.extend([0, 0x40, 0, 0xc0]);
        }
        let first = play(&mut chip, &data, 1500);
        assert!(first.iter().any(|p| p[0] > 0.29 && p[1] < -0.29));
        assert_eq!(query(&mut chip, 9), 0);
        // noise between files is skipped
        let mut next = vec![0; 100];
        next.extend(wav(11025, 1, 1, 8, 1, 300));
        next.extend([0xff; 300]);
        let second = play(&mut chip, &next, 1500);
        assert!(second.iter().any(|p| p[0] > 0.5));
        assert_eq!(query(&mut chip, 5), 11024);
    }

    #[test]
    fn cancel_discards_queued_stream_data() {
        let mut chip = Vs1053::default();
        let mut data = wav(8000, 1, 1, 8, 1, u32::MAX);
        data.extend([0x80; 3000]);
        play(&mut chip, &data, 400);
        assert_ne!(query(&mut chip, 9), 0);
        command(&mut chip, 0, 0x0808);
        assert_eq!(query(&mut chip, 0), 0x0800);
        assert_eq!(query(&mut chip, 9), 0);
    }

    #[test]
    fn ima_blocks_decode_both_layouts() {
        // Code 7 from step 0 adds 7/8+7+3+1 = 11, then 16's table entry.
        let mono = ima_block(&[100, 0, 0, 0, 0x07, 0, 0, 0], false);
        assert_eq!(mono.len(), 9);
        assert_eq!(mono[0][0] * 32768.0, 100.0);
        assert_eq!(mono[1][0] * 32768.0, 111.0);
        assert_eq!(mono[2][0] * 32768.0, 113.0);
        let mut block = vec![100, 0, 0, 0, 200, 0, 0, 0];
        block.extend([0x07, 0, 0, 0, 0x0f, 0, 0, 0]);
        let stereo = ima_block(&block, true);
        assert_eq!(stereo.len(), 9);
        assert_eq!(stereo[1].map(|v| v * 32768.0), [111.0, 189.0]);
    }

    #[test]
    fn mp3_frame_lengths_and_unsupported_files() {
        assert_eq!(mp3_frame(&[0xff, 0xfb, 0x90, 0]), Some((417, 44100)));
        assert_eq!(mp3_frame(&[0xff, 0xfb, 0x92, 0]), Some((418, 44100)));
        assert_eq!(mp3_frame(&[0xff, 0xf3, 0x40, 0]), Some((104, 22050)));
        assert_eq!(mp3_frame(&[0xff, 0xe3, 0x40, 0]), Some((208, 11025)));
        assert_eq!(mp3_frame(&[0xff, 0xfd, 0x90, 0]), None); // layer II
        assert_eq!(mp3_frame(b"RIFF"), None);
        let mut chip = Vs1053::default();
        let mut ogg = b"OggS".to_vec();
        ogg.extend([0x55; 5000]);
        let out = play(&mut chip, &ogg, 2000);
        assert!(out.iter().all(|p| *p == [0.0; 2]));
        assert_eq!(chip.read(0xd705), 0x80); // the guest never stalls
    }
}
