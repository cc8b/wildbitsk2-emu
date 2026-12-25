//! F256-compatible stereo SN76489 pair. Chapter 8 describes the PSG
//! ports, chapter 17 the mono/stereo switch and piezo speaker.
//! https://github.com/pweingar/C256jrManual/blob/main/tex/f256jr_ref.pdf
//! Only interactive sessions open the host device. A headless replay
//! renders the full mix only if the caller explicitly requests a WAV.
//! The VS1053b always drains its buffers on guest time.
#[cfg(any(feature = "midi", feature = "opl3"))]
mod chips;
mod midi;
mod vs1053;
mod wav;

#[derive(Default)]
pub struct Audio {
    mixer: synth::Mixer,
    midi: midi::Port,
    #[cfg(feature = "midi")]
    rendering: bool,
    recorder: Option<wav::Recorder>,
    unheard: u64,
    #[cfg(feature = "sound")]
    device: Option<playback::Output>,
}

impl Audio {
    #[cfg(feature = "sound")]
    pub fn start(&mut self) -> Result<(), String> {
        if self.device.is_none() {
            self.device = Some(playback::Output::open()?);
            #[cfg(feature = "midi")]
            {
                self.rendering = true;
            }
        }
        Ok(())
    }

    #[cfg(not(feature = "sound"))]
    pub fn start(&mut self) -> Result<(), String> {
        Err("k2emu was built without the sound feature".into())
    }

    /// Clock all guest devices even while catching up after a window stall.
    pub fn begin_refresh(&mut self, speed: u8, late: std::time::Duration) {
        #[cfg(feature = "sound")]
        if let Some(device) = &mut self.device {
            device.begin_refresh(speed, late);
        }
        #[cfg(not(feature = "sound"))]
        let _ = (speed, late);
    }

    pub fn midi_read(&self, addr: u16) -> u8 {
        self.midi.read(addr)
    }

    pub fn decoder_read(&self, addr: u16) -> u8 {
        self.mixer.decoder.read(addr)
    }

    pub fn write(&mut self, addr: u16, data: u8) {
        if addr == 0xdda1 {
            self.midi.write(data);
        } else {
            self.mixer.write(addr, data);
        }
    }

    pub fn advance(&mut self, cycles: u32) {
        self.mixer.decoder.advance(cycles);
        if !self.has_output() {
            // A guest polling FIFO space must progress even without a sink.
            self.unheard += u64::from(cycles) * 48_000;
            while self.unheard >= synth::CPU_HZ {
                self.unheard -= synth::CPU_HZ;
                self.mixer.decoder.sample(48_000);
            }
        }
        #[cfg(feature = "sound")]
        if let Some(output) = &mut self.device {
            output.advance(&mut self.mixer, cycles);
        }
        if let Some(output) = &mut self.recorder {
            output.advance(&mut self.mixer, cycles);
        }
        if let Some(_byte) = self.midi.advance(cycles) {
            #[cfg(feature = "midi")]
            if self.rendering {
                self.mixer.chips.write_midi(_byte);
            }
        }
    }

    fn has_output(&self) -> bool {
        #[cfg(feature = "sound")]
        if self.device.is_some() {
            return true;
        }
        self.recorder.is_some()
    }

    pub fn record(&mut self, path: &std::path::Path) -> std::io::Result<()> {
        self.recorder = Some(wav::Recorder::new(path)?);
        #[cfg(feature = "midi")]
        {
            self.rendering = true;
        }
        Ok(())
    }

    pub fn end_frame(&mut self) -> std::io::Result<()> {
        if let Some(output) = &mut self.recorder {
            output.end_frame()?;
        }
        Ok(())
    }

    pub fn finish(&mut self) -> std::io::Result<()> {
        if let Some(output) = self.recorder.take() {
            output.finish()?;
        }
        Ok(())
    }
}

mod synth {
    #[cfg(any(feature = "midi", feature = "opl3"))]
    use super::chips;
    use super::vs1053::Vs1053;

    // Two decibels of attenuation per step, with 15 reserved for mute.
    const LEVEL: [f32; 16] = [
        1.0, 0.794328, 0.630957, 0.501187, 0.398107, 0.316228, 0.251189, 0.199526, 0.158489,
        0.125893, 0.1, 0.079433, 0.063096, 0.050119, 0.039811, 0.0,
    ];

    struct Chip {
        latch: u8,
        period: [u16; 3],
        count: [u16; 3],
        high: [bool; 3],
        volume: [f32; 4],
        noise: u8,
        noise_count: u8,
        shift: u16,
    }

    impl Default for Chip {
        fn default() -> Self {
            Self {
                latch: 0,
                period: [0; 3],
                count: [1; 3],
                high: [false; 3],
                volume: [0.0; 4],
                noise: 0,
                noise_count: 32,
                shift: 0x4000,
            }
        }
    }

    impl Chip {
        fn write(&mut self, data: u8) {
            let latch = data & 0x80 != 0;
            if latch {
                self.latch = (data >> 4) & 7;
            }
            let voice = (self.latch >> 1) as usize;
            if self.latch & 1 != 0 {
                self.volume[voice] = LEVEL[(data & 15) as usize];
            } else if voice == 3 {
                self.noise = data & 7;
                self.noise_count = 32u8 << (data & 3).min(2);
                self.shift = 0x4000;
            } else if latch {
                self.period[voice] = (self.period[voice] & 0x3f0) | u16::from(data & 15);
            } else {
                self.period[voice] = (self.period[voice] & 15) | (u16::from(data & 63) << 4);
            }
        }

        // One clock after the PSG's divide-by-16 prescaler. Each reload
        // toggles the pin, so a full cycle takes 32 × period input clocks.
        fn tick(&mut self) {
            let mut rising = false;
            for i in 0..3 {
                self.count[i] -= 1;
                if self.count[i] == 0 {
                    self.count[i] = if self.period[i] == 0 {
                        1024
                    } else {
                        self.period[i]
                    };
                    self.high[i] = !self.high[i];
                    if i == 2 {
                        rising = self.high[i];
                    }
                }
            }

            let rate = self.noise & 3;
            if rate == 3 {
                if !rising {
                    return;
                }
            } else {
                self.noise_count -= 1;
                if self.noise_count != 0 {
                    return;
                }
                self.noise_count = 32 << rate;
            }

            // TI 15-bit noise register. Periodic mode recirculates bit
            // zero, white noise feeds back the exclusive OR of bits 0/1.
            let mut feedback = self.shift;
            if self.noise & 4 != 0 {
                feedback ^= self.shift >> 1;
            }
            self.shift = (self.shift >> 1) | ((feedback & 1) << 14);
        }

        fn level(&self) -> f32 {
            let mut sum = 0.0;
            for i in 0..3 {
                sum += if self.high[i] {
                    self.volume[i]
                } else {
                    -self.volume[i]
                };
            }
            sum += if self.shift & 1 != 0 {
                self.volume[3]
            } else {
                -self.volume[3]
            };
            sum * 0.18
        }
    }

    #[derive(Default)]
    pub(super) struct Mixer {
        left: Chip,
        right: Chip,
        stereo: bool,
        buzzer: bool,
        pub(super) decoder: Vs1053,
        #[cfg(any(feature = "midi", feature = "opl3"))]
        pub(super) chips: chips::Chips,
    }

    impl Mixer {
        pub(super) fn write(&mut self, addr: u16, data: u8) {
            match addr {
                #[cfg(feature = "opl3")]
                0xd580..=0xd583 => self.chips.write_opl((addr - 0xd580) as u8, data),
                0xd600 => self.left.write(data),
                0xd608 => {
                    self.left.write(data);
                    self.right.write(data);
                }
                0xd610 => self.right.write(data),
                0xd6a0 => self.buzzer = data & 16 != 0,
                0xd6a1 => self.stereo = data & 4 != 0,
                0xd700..=0xd707 => self.decoder.write(addr, data),
                _ => {}
            }
        }

        fn levels(&self) -> [f32; 2] {
            let left = self.left.level();
            let right = self.right.level();
            let buzz = if self.buzzer { 0.12 } else { 0.0 };
            if self.stereo {
                [left + buzz, right + buzz]
            } else {
                [(left + right) * 0.5 + buzz; 2]
            }
        }
    }

    // Integer time units put CPU writes, PSG edges and host samples on
    // one timeline. Divide both clocks by their GCD to keep counters small.
    pub(super) const CPU_HZ: u64 = 6_300_000;
    const PSG_HZ: u64 = 3_579_500;
    const GCD: u64 = 500;
    const SAMPLE: u64 = CPU_HZ * (PSG_HZ / GCD);

    #[cfg(any(feature = "midi", feature = "opl3"))]
    struct RenderClock {
        left: u64,
        period: u64,
        remainder: u64,
        phase: u64,
    }

    #[cfg(any(feature = "midi", feature = "opl3"))]
    impl RenderClock {
        fn new(rate: u32) -> Self {
            let units = SAMPLE * u64::from(rate) * chips::DIVIDER;
            let period = units / chips::CRYSTAL;
            let remainder = units % chips::CRYSTAL;
            Self {
                period,
                remainder,
                left: period,
                phase: remainder,
            }
        }

        fn advance(&mut self, span: u64, chips: &mut chips::Chips) {
            self.left -= span;
            if self.left == 0 {
                chips.tick();
                self.phase += self.remainder;
                self.left = self.period + self.phase / chips::CRYSTAL;
                self.phase %= chips::CRYSTAL;
            }
        }
    }

    pub(super) struct Clock {
        #[cfg(any(feature = "midi", feature = "opl3"))]
        render: RenderClock,
        cpu_cycle: u64,
        chip_tick: u64,
        chip_left: u64,
        sample_left: u64,
        sample_period: u64,
        next_period: u64,
        area: [f64; 2],
        dc: [f32; 2],
        filter: f32,
        rate: u32,
    }

    impl Clock {
        pub(super) fn new(rate: u32) -> Self {
            let chip_tick = (CPU_HZ / GCD) * 16 * u64::from(rate);
            Self {
                cpu_cycle: (PSG_HZ / GCD) * u64::from(rate),
                #[cfg(any(feature = "midi", feature = "opl3"))]
                render: RenderClock::new(rate),
                chip_tick,
                chip_left: chip_tick,
                sample_left: SAMPLE,
                sample_period: SAMPLE,
                next_period: SAMPLE,
                area: [0.0; 2],
                dc: [0.0; 2],
                filter: 1.0 - (-std::f32::consts::TAU * 12.0 / rate as f32).exp(),
                rate,
            }
        }

        // Integrate a longer stretch of guest time into each output
        // sample. Finish a partial sample at its original scale first.
        #[cfg(any(feature = "sound", test))]
        pub(super) fn set_speed(&mut self, speed: u8) {
            self.next_period = SAMPLE * u64::from(speed.max(1));
            if self.sample_left == self.sample_period {
                self.sample_period = self.next_period;
                self.sample_left = self.next_period;
            }
        }

        // Integrate the actual high and low times within each sample.
        // Preserve fractions at scanline boundaries and after port writes.
        pub(super) fn advance(
            &mut self,
            mixer: &mut Mixer,
            cycles: u32,
            mut emit: impl FnMut([f32; 2]),
        ) {
            let mut left = u64::from(cycles) * self.cpu_cycle;
            while left > 0 {
                let span = left.min(self.chip_left).min(self.sample_left);
                let levels = mixer.levels();
                #[cfg(any(feature = "midi", feature = "opl3"))]
                let (span, levels) = {
                    let span = span.min(self.render.left);
                    let [l, r] = mixer.chips.level;
                    self.render.advance(span, &mut mixer.chips);
                    (span, [levels[0] + l, levels[1] + r])
                };
                for (value, area) in levels.into_iter().zip(&mut self.area) {
                    *area += f64::from(value) * span as f64;
                }
                left -= span;
                self.chip_left -= span;
                self.sample_left -= span;
                if self.chip_left == 0 {
                    mixer.left.tick();
                    mixer.right.tick();
                    self.chip_left = self.chip_tick;
                }
                if self.sample_left == 0 {
                    // Each fast-forward output spans several guest samples.
                    // Keep FIFO backpressure and pitch in step with the CPU.
                    let speed = self.sample_period / SAMPLE;
                    let mut sample = mixer.decoder.sample(self.rate);
                    for _ in 1..speed {
                        let pair = mixer.decoder.sample(self.rate);
                        sample[0] += pair[0];
                        sample[1] += pair[1];
                    }
                    for (i, channel) in sample.iter_mut().enumerate() {
                        // AC coupling removes the steady offset of periodic
                        // noise and lets the one-bit buzzer settle to silence.
                        let value = (self.area[i] / self.sample_period as f64) as f32;
                        self.dc[i] += self.filter * (value - self.dc[i]);
                        *channel =
                            (*channel / speed as f32 + (value - self.dc[i])).clamp(-1.0, 1.0);
                    }
                    emit(sample);
                    self.area = [0.0; 2];
                    self.sample_period = self.next_period;
                    self.sample_left = self.sample_period;
                }
            }
        }
    }
    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn broadcast_writes_obey_each_chips_own_latch() {
            let mut mixer = Mixer::default();
            assert_eq!(mixer.levels(), [0.0; 2]);
            mixer.write(0xd600, 0x8a);
            mixer.write(0xd610, 0xc5);
            mixer.write(0xd608, 0x35);
            assert_eq!(mixer.left.period, [0x35a, 0, 0]);
            assert_eq!(mixer.right.period, [0, 0, 0x355]);
            mixer.write(0xd608, 0xb0);
            assert_eq!(mixer.levels(), [-0.18; 2]);
            mixer.write(0xd608, 0xbf);
            assert_eq!(mixer.levels(), [0.0; 2]);
        }

        #[test]
        fn stereo_switch_volume_and_buzzer() {
            let mut mixer = Mixer::default();
            mixer.write(0xd600, 0x90);
            assert_eq!(mixer.levels(), [-0.09; 2]);
            mixer.write(0xd6a1, 4);
            assert_eq!(mixer.levels(), [-0.18, 0.0]);
            mixer.write(0xd600, 0x9a);
            assert!((mixer.levels()[0] + 0.018).abs() < 1.0e-6);
            mixer.write(0xd600, 0x9f);
            mixer.write(0xd6a0, 0x10);
            assert_eq!(mixer.levels(), [0.12; 2]);
            mixer.write(0xd6a0, 0x80);
            assert_eq!(mixer.levels(), [0.0; 2]);
        }

        #[test]
        fn ten_bit_tone_divider_reloads_at_the_toggle() {
            for period in 0u16..1024 {
                let mut psg = Chip::default();
                psg.write(0x80 | (period as u8 & 15));
                psg.write((period >> 4) as u8);
                psg.tick();
                let length = if period == 0 { 1024 } else { period };
                for _ in 1..length {
                    psg.tick();
                    assert!(psg.high[0]);
                }
                psg.tick();
                assert!(!psg.high[0]);
            }
        }

        #[test]
        fn fixed_and_tone_clocked_noise_shift_at_the_expected_edges() {
            for rate in 0u8..3 {
                let mut psg = Chip::default();
                psg.write(0xe0 | rate);
                let ticks = 32 << rate;
                for _ in 1..ticks {
                    psg.tick();
                    assert_eq!(psg.shift, 0x4000);
                }
                psg.tick();
                assert_eq!(psg.shift, 0x2000);
                for _ in 0..14 * ticks {
                    psg.tick();
                }
                assert_eq!(psg.shift, 0x4000);
                psg.write(0xe4 | rate);
                for _ in 0..15 * ticks {
                    psg.tick();
                }
                assert_ne!(psg.shift, 0x4000);
            }
            let mut psg = Chip::default();
            psg.write(0xc4);
            psg.write(0xe3);
            psg.tick();
            for _ in 0..7 {
                psg.tick();
                assert_eq!(psg.shift, 0x2000);
            }
            psg.tick();
            assert_eq!(psg.shift, 0x1000);
        }

        #[test]
        fn one_second_at_both_host_rates_preserves_pitch_and_stereo() {
            for rate in [44100, 48000] {
                let mut mixer = Mixer::default();
                let mut clock = Clock::new(rate);
                mixer.write(0xd6a1, 4);
                // Period 254 gives about 440.39 Hz.
                for byte in [0x8e, 0x0f, 0x90] {
                    mixer.write(0xd600, byte);
                }
                let mut count = 0;
                let mut edges = 0;
                let mut previous = 0.0;
                for _ in 0..60 * 525 {
                    clock.advance(&mut mixer, 200, |[left, right]| {
                        assert_eq!(right, 0.0);
                        assert!(left.abs() < 0.25);
                        count += 1;
                        if previous < 0.0 && left >= 0.0 {
                            edges += 1;
                        }
                        previous = left;
                    });
                }
                assert_eq!(count, rate);
                assert_eq!(edges, 440);
            }
        }

        #[test]
        fn fast_forward_preserves_chip_ticks_and_output_queue_rate() {
            let mut clock = Clock::new(48_000);
            let mut mixer = Mixer::default();
            mixer.write(0xd608, 0x90);
            for speed in [1u8, 4, 4, 1] {
                clock.set_speed(speed);
                let mut count = 0;
                for _ in 0..525 * usize::from(speed) {
                    clock.advance(&mut mixer, 200, |pair| {
                        count += 1;
                        assert!(pair[0].abs() < 0.4);
                    });
                }
                assert_eq!(count, 800);
            }
            // Do not change the denominator of a partially collected sample.
            clock.advance(&mut mixer, 100, |_| unreachable!());
            clock.set_speed(4);
            assert_eq!(clock.sample_period, SAMPLE);
            clock.advance(&mut mixer, 100, |_| {});
            assert_eq!(clock.sample_period, SAMPLE * 4);
        }

        #[test]
        fn decoder_fast_forward_consumes_four_guest_samples_per_output() {
            fn render(rate: u32, speed: u8) -> Vec<f32> {
                let mut mixer = Mixer::default();
                let mut clock = Clock::new(rate);
                clock.set_speed(speed);
                // A short 8 kHz mono buffer, followed by an underrun.
                let header = b"RIFF\xff\xff\xff\xffWAVEfmt \x10\0\0\0\x01\0\x01\0\
                    \x40\x1f\0\0\x40\x1f\0\0\x01\0\x08\0data\xff\xff\xff\xff";
                for byte in header.iter().copied().chain(0..=255) {
                    mixer.write(0xd707, byte);
                }
                mixer.decoder.advance(4000);
                let mut output = Vec::new();
                clock.advance(&mut mixer, 420_000, |p| output.push(p[0]));
                output
            }
            for rate in [44100, 48000] {
                let normal = render(rate, 1);
                let fast = render(rate, 4);
                assert!(normal.iter().any(|v| *v > 0.5));
                assert_eq!(fast.len() * 4, normal.len());
                for (chunk, sample) in normal.chunks_exact(4).zip(fast) {
                    assert!((chunk.iter().sum::<f32>() * 0.25 - sample).abs() < 1e-6);
                }
            }
        }

        #[test]
        fn scanline_boundaries_preserve_incomplete_samples() {
            fn render(chunk: u32) -> Vec<[f32; 2]> {
                let mut clock = Clock::new(48_000);
                let mut mixer = Mixer::default();
                let mut samples = Vec::new();
                for byte in [0x86, 0x02, 0x90, 0xe4, 0xf0] {
                    mixer.write(0xd608, byte);
                }
                for _ in 0..105000 / chunk {
                    clock.advance(&mut mixer, chunk, |pair| samples.push(pair));
                }
                samples
            }
            let frame = render(105000);
            let lines = render(200);
            assert_eq!(lines.len(), 800);
            for (a, b) in frame.iter().zip(lines) {
                assert!((a[0] - b[0]).abs() < 1.0e-6);
                assert_eq!(b[0], b[1]);
            }
        }
    }
}

#[cfg(feature = "sound")]
mod playback {
    use super::synth::{Clock, Mixer};
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    use cpal::{Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
    use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    // Single producer, single consumer. Never wait for the device or
    // allocate on the audio thread. Publish both channels together.
    struct Queue {
        data: Vec<[AtomicU32; 2]>,
        read: AtomicUsize,
        write: AtomicUsize,
    }

    impl Queue {
        fn new(capacity: usize) -> Self {
            Self {
                data: (0..=capacity)
                    .map(|_| [AtomicU32::new(0), AtomicU32::new(0)])
                    .collect(),
                read: AtomicUsize::new(0),
                write: AtomicUsize::new(0),
            }
        }

        #[cfg(test)]
        fn queued(&self) -> usize {
            let write = self.write.load(Ordering::Relaxed);
            let read = self.read.load(Ordering::Acquire);
            (write + self.data.len() - read) % self.data.len()
        }

        fn push(&self, sample: [f32; 2]) {
            let i = self.write.load(Ordering::Relaxed);
            let next = (i + 1) % self.data.len();
            if next == self.read.load(Ordering::Acquire) {
                return;
            }
            for (cell, value) in self.data[i].iter().zip(sample) {
                cell.store(value.to_bits(), Ordering::Relaxed);
            }
            self.write.store(next, Ordering::Release);
        }

        fn pop(&self) -> Option<[f32; 2]> {
            let i = self.read.load(Ordering::Relaxed);
            if i == self.write.load(Ordering::Acquire) {
                return None;
            }
            let pair =
                std::array::from_fn(|ch| f32::from_bits(self.data[i][ch].load(Ordering::Relaxed)));
            self.read
                .store((i + 1) % self.data.len(), Ordering::Release);
            Some(pair)
        }
    }

    const RESERVE: Duration = Duration::from_millis(100);

    pub(super) struct Output {
        _stream: Stream,
        expired: bool,
        queue: Arc<Queue>,
        clock: Clock,
    }

    impl Output {
        pub(super) fn open() -> Result<Self, String> {
            let device = cpal::default_host()
                .default_output_device()
                .ok_or("no default audio output")?;
            let supported = device.default_output_config().map_err(|e| e.to_string())?;
            let config = supported.config();
            let rate = config.sample_rate.0;
            if config.channels == 0 || rate == 0 {
                return Err("invalid audio output configuration".into());
            }
            let reserve = (RESERVE.as_secs_f64() * f64::from(rate)).round() as usize;
            let queue = Arc::new(Queue::new(reserve * 2));
            for _ in 0..reserve {
                queue.push([0.0; 2]);
            }
            let sink = queue.clone();
            let stream = match supported.sample_format() {
                SampleFormat::F32 => stream::<f32>(&device, &config, sink),
                SampleFormat::I16 => stream::<i16>(&device, &config, sink),
                SampleFormat::I24 => stream::<cpal::I24>(&device, &config, sink),
                SampleFormat::I32 => stream::<i32>(&device, &config, sink),
                SampleFormat::U16 => stream::<u16>(&device, &config, sink),
                SampleFormat::F64 => stream::<f64>(&device, &config, sink),
                format => return Err(format!("unsupported audio sample format {format}")),
            }
            .map_err(|e| e.to_string())?;
            stream.play().map_err(|e| e.to_string())?;
            Ok(Self {
                _stream: stream,
                expired: false,
                queue,
                clock: Clock::new(rate),
            })
        }

        pub(super) fn begin_refresh(&mut self, speed: u8, late: Duration) {
            self.clock.set_speed(speed);
            // Avoid queuing audio whose playback deadline already passed.
            // Note commands, envelopes and effects still advance normally.
            self.expired = late >= RESERVE;
        }

        pub(super) fn advance(&mut self, mixer: &mut Mixer, cycles: u32) {
            self.clock.advance(mixer, cycles, |pair| {
                if !self.expired {
                    self.queue.push(pair);
                }
            });
        }
    }

    fn stream<T: SizedSample + FromSample<f32>>(
        device: &Device,
        config: &StreamConfig,
        queue: Arc<Queue>,
    ) -> Result<Stream, cpal::BuildStreamError> {
        let channels = config.channels as usize;
        let mut last = [0.0f32; 2];
        device.build_output_stream(
            config,
            move |buffer: &mut [T], _| {
                for frame in buffer.chunks_exact_mut(channels) {
                    // Fade a missed block to silence rather than holding
                    // a nonzero sample when the host window is dragged.
                    last = queue.pop().unwrap_or_else(|| last.map(|v| v * 0.95));
                    if channels == 1 {
                        frame[0] = T::from_sample((last[0] + last[1]) * 0.5);
                    } else {
                        frame[0] = T::from_sample(last[0]);
                        frame[1] = T::from_sample(last[1]);
                        frame[2..].fill(T::from_sample(0.0));
                    }
                }
            },
            |e| eprintln!("k2emu audio output failed: {e}"),
            None,
        )
    }

    #[test]
    fn queue_wraps_without_tearing_or_blocking_on_overrun() {
        let queue = Queue::new(2);
        assert_eq!(queue.pop(), None);
        queue.push([0.25, 0.75]);
        queue.push([0.5, 0.125]);
        queue.push([1.0, 1.0]); // Queue full
        assert_eq!(queue.queued(), 2);
        assert_eq!(queue.pop(), Some([0.25, 0.75]));
        queue.push([-0.75, 0.25]);
        assert_eq!(queue.queued(), 2);
        assert_eq!(queue.pop(), Some([0.5, 0.125]));
        assert_eq!(queue.pop(), Some([-0.75, 0.25]));
        assert_eq!(queue.pop(), None);
    }
}
