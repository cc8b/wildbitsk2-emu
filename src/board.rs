//! Wildbits K2, 65816 MMU configuration. CPU bank zero goes through
//! four selectable lookup tables. DMA uses physical addresses instead.
use crate::drawline::{self, DrawLine};
use crate::video::{self, SPRITE, SPRITE_BYTES, UPPER_SPRITES};
use crate::{audio::Audio, keyboard::Keyboard, sd::SdCard, time::Timers};
use m65c816::{Bus, Cpu};

const WINDOW: usize = 0x2000;
const IO: usize = 0xf00000;
const FLASH: usize = 0x80000;
const LINE_CLOCKS: u64 = 200;
const PENDING: usize = 0x1660;
const MASK: usize = 0x166c;
const SRAM_BYTES: usize = 2 << 20;
const UNMAPPED: usize = usize::MAX;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fpga {
    #[default]
    Core2x,
    Core1x,
}

impl Fpga {
    /// PGZ records and RAM snapshots name physical SRAM, independently of
    /// the CPU's current MMU settings. Only Core2x can cross a 512 KiB edge.
    pub fn image_range(self, start: usize, len: usize) -> Option<std::ops::Range<usize>> {
        let first = match self {
            Self::Core2x => start,
            Self::Core1x => {
                let offset = Board::sram(start)?;
                if len > 0x80000 - (start & 0x7ffff) {
                    return None;
                }
                offset
            }
        };
        let end = first.checked_add(len)?;
        (end <= SRAM_BYTES).then_some(first..end)
    }
}

/// Select externally observed bus behaviour separately from the hardware model.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Compatibility {
    #[default]
    Native,
    Foenijs,
    MameR9,
}

pub struct Board {
    pub ram: Vec<u8>,
    pub io: Vec<u8>,
    pub keyboard: Keyboard,
    pub card: SdCard,
    pub audio: Audio,
    timers: Timers,
    drawer: DrawLine,
    flash: Vec<u8>,
    pub fpga: Fpga,
    pub compatibility: Compatibility,
    control: u8,
    extensions: [u8; 2],
    page: u8,
    lut: [[u8; 8]; 4],
    line: u16,
    column: u16,
    audio_clocks: u32,
    pub frames: u64,
    next_line: u64,
    cpu_scale: u64,
    rng: u16,
}

impl Board {
    pub fn new(fpga: Fpga, flash: Vec<u8>, font: &[u8]) -> Result<Self, String> {
        if !flash.is_empty() && flash.len() != FLASH {
            return Err("expected a 512 KiB MMU flash image".into());
        }
        if !font.is_empty() && font.len() != 2048 {
            return Err("expected 256 eight-row characters".into());
        }
        let mut io = vec![0; video::IO_BYTES];
        io[WINDOW..WINDOW + font.len()].copy_from_slice(font);
        for base in [0, 0x400, 0x800] {
            for i in 0..256 {
                io[base + i] = i as u8;
            }
        }
        io[0x1000] = 1;
        let cpu_scale = match fpga {
            Fpga::Core1x => 1,
            Fpga::Core2x => {
                io[0x1307] = 0x0a; // Memory text precharge
                2
            }
        };
        io[MASK..MASK + 3].fill(255);
        io[0x1670] = 255;
        // In direct-load mode use ordinary RAM for the top 8 KiB.
        let top = if flash.is_empty() { 7 } else { 0x7f };
        Ok(Self {
            ram: vec![0; SRAM_BYTES],
            io,
            flash,
            fpga,
            compatibility: Compatibility::Native,
            control: 0,
            extensions: [0; 2],
            page: 0,
            lut: [[0, 1, 2, 3, 4, 5, 6, top]; 4],
            audio: Audio::default(),
            timers: Timers::default(),
            drawer: DrawLine::default(),
            keyboard: Keyboard::default(),
            card: SdCard::default(),
            column: 0,
            audio_clocks: 0,
            line: 0,
            frames: 0,
            next_line: LINE_CLOCKS * cpu_scale,
            cpu_scale,
            rng: 1,
        })
    }

    /// Select the CPU budget before the first scanline. Timer zero,
    /// raster position, the RTC and PSG keep their own oscillator rates.
    pub fn double_cpu_at_boot(&mut self) {
        assert_eq!(self.frames, 0);
        self.cpu_scale = 2;
        self.next_line = LINE_CLOCKS * self.cpu_scale;
    }

    // Use the existing sparse physical bus internally. Extended CPU
    // addresses and VDMA descriptors can instead name contiguous SRAM.
    fn system_address(&self, addr: usize, dma: bool) -> usize {
        if self.fpga == Fpga::Core1x {
            return addr;
        }
        if addr < SRAM_BYTES && (dma || self.control & 8 != 0) {
            return ((addr & 0x18_0000) << 2) | (addr & 0x07_ffff);
        }
        if self.page & 0x20 != 0 && (0xf8_0000..=0xff_ffff).contains(&addr) {
            return FLASH + (addr & 0x07_ffff);
        }
        if (IO..IO + 0xc000).contains(&addr) && (dma || self.page & 0x10 != 0) {
            return addr;
        }
        UNMAPPED
    }

    fn physical(&self, addr: usize) -> usize {
        if self.compatibility == Compatibility::MameR9 {
            return self.mame_address(addr);
        }
        if self.compatibility == Compatibility::Foenijs && (IO..IO + 4 * WINDOW).contains(&addr) {
            return addr;
        }
        if addr >= 0x10000 {
            return self.system_address(addr, false);
        }
        let slot = addr >> 13;
        if slot == 6 && self.page & 0x14 == 0 {
            // K2 IO_PAGE_EXT is bit 3, separated from IO_PAGE by
            // IO_DISABLE. Packing those bits preserves pages 4 and 5.
            let page = (self.page & 3) | ((self.page & 8) >> 1);
            if self.fpga == Fpga::Core2x && page >= 6 {
                return UNMAPPED;
            }
            return IO + page as usize * WINDOW + (addr & (WINDOW - 1));
        }
        let table = (self.control & 3) as usize;
        let block = self.lut[table][slot] as usize;
        if block < 0x40 {
            if self.control & 8 != 0 {
                return addr;
            }
            self.slot_address(table, slot, block, addr & (WINDOW - 1))
        } else if block < 0xa0 && self.page & 0x20 != 0 {
            // MOVE_FLASH relocates flash and cartridge only. Reserved
            // blocks $A0..$FF still have no device behind them.
            addr
        } else {
            block * WINDOW + (addr & (WINDOW - 1))
        }
    }

    // The r9 driver decodes the bank only in flat mode. Long accesses
    // in banked mode use the same slots and overlay as bank zero.
    fn mame_address(&self, addr: usize) -> usize {
        let flat = self.control & 8 != 0;
        if flat && addr >= 0x10000 {
            return self.system_address(addr, false);
        }
        let low = addr & 0xffff;
        let slot = low / WINDOW;
        let offset = low % WINDOW;
        if slot == 6 && self.page & 4 == 0 && (!flat || self.page & 0x10 == 0) {
            let page = ((self.page & 3) | ((self.page & 8) >> 1)) as usize;
            if page < 6 {
                return IO + page * WINDOW + offset;
            }
            return if flat { UNMAPPED } else { low };
        }
        let table = (self.control & 3) as usize;
        let block = self.lut[table][slot] as usize;
        if flat {
            if self.page & 0x20 == 0 {
                match block {
                    0x40..=0x7f => return block * WINDOW + offset,
                    0x80..=0x9f => return UNMAPPED,
                    _ => {}
                }
            }
            return low;
        }
        match block {
            0..=0x3f => self.slot_address(table, slot, block, offset),
            0x40..=0x7f => block * WINDOW + offset,
            _ => UNMAPPED,
        }
    }

    fn slot_address(&self, table: usize, slot: usize, block: usize, offset: usize) -> usize {
        // Only LUT zero has extension bits.
        let pair = (self.extensions[slot / 4] >> ((slot % 4) * 2)) & 3;
        let quarter = if table == 0 { pair as usize } else { 0 };
        quarter * 0x20_0000 + block * WINDOW + offset
    }

    // The four 512 KiB SRAM windows start at banks 00, 20, 40 and 60.
    // Keep them contiguous on the host for the video system.
    fn sram(addr: usize) -> Option<usize> {
        if addr < 0x80_0000 && addr & 0x18_0000 == 0 {
            Some(((addr >> 2) & 0x18_0000) | (addr & 0x07_ffff))
        } else {
            None
        }
    }

    fn extension_registers_visible(&self) -> bool {
        self.fpga == Fpga::Core2x
            && (self.control & 0x80 != 0 || self.compatibility == Compatibility::MameR9)
    }

    fn io_index(&self, port: usize) -> usize {
        if self.page & 0x40 != 0 && (SPRITE..SPRITE + SPRITE_BYTES).contains(&port) {
            UPPER_SPRITES + (port - SPRITE)
        } else {
            port
        }
    }

    fn read_memory(&self, addr: usize) -> u8 {
        if let Some(i) = Self::sram(addr) {
            self.ram[i]
        } else if (FLASH..2 * FLASH).contains(&addr) {
            self.flash.get(addr - FLASH).copied().unwrap_or(0xff)
        } else if (IO..IO + 65536).contains(&addr) {
            self.io[self.io_index(addr - IO)]
        } else if self.compatibility != Compatibility::Native {
            0
        } else {
            0xff
        }
    }

    fn math(&self, port: usize) -> u8 {
        let args = &self.io[0x1e00..0x1e10];
        let word = |n: usize| u16::from_le_bytes([args[n], args[n + 1]]) as u32;
        let result = match port & 12 {
            0 => word(0) * word(2),
            4 if word(4) != 0 => (word(6) / word(4)) | ((word(6) % word(4)) << 16),
            8 => (word(8) | word(10) << 16).wrapping_add(word(12) | word(14) << 16),
            _ => 0,
        };
        result.to_le_bytes()[port & 3]
    }

    fn dma(&mut self, ctrl: u8) {
        let r = &self.io[0x1f00..0x1f14];
        let word = |i: usize| u16::from_le_bytes([r[i], r[i + 1]]) as usize;
        let long = |i: usize| word(i) | (r[i + 2] as usize) << 16;
        let (src, dst) = (long(4), long(8));
        let words = self.fpga == Fpga::Core2x && ctrl & 0x40 != 0;
        let filling = ctrl & 4 != 0;
        let fill = if words { [r[2], r[3]] } else { [r[1]; 2] };
        let (width, height) = if ctrl & 2 == 0 {
            (long(12), 1)
        } else {
            (word(12), word(14))
        };
        let (from_pitch, to_pitch) = (word(16), word(18));
        // Lengths and pitches are byte counts. A word transfer needs
        // aligned rows. Never change the byte beyond a partial last word.
        if words
            && (dst & 1 != 0
                || (!filling && src & 1 != 0)
                || (height > 1 && (to_pitch & 1 != 0 || (!filling && from_pitch & 1 != 0))))
        {
            return;
        }
        let width = if words { width & !1 } else { width };
        // Bound even a corrupt guest descriptor to one full address space.
        if width.saturating_mul(height) > 0x100_0000 {
            return;
        }
        for y in 0..height {
            for x in 0..width {
                let lane = x & 1;
                if words && ctrl & (0x10 << lane) != 0 {
                    continue;
                }
                let data = if filling {
                    fill[lane]
                } else {
                    let from = src.wrapping_add((from_pitch * y).wrapping_add(x)) & 0xff_ffff;
                    self.read_memory(self.system_address(from, true))
                };
                let to = dst.wrapping_add((to_pitch * y).wrapping_add(x)) & 0xff_ffff;
                let dest = self.system_address(to, true);
                if let Some(i) = Self::sram(dest) {
                    self.ram[i] = data;
                } else if (IO + WINDOW..IO + 65536).contains(&dest) {
                    self.io[dest - IO] = data;
                }
            }
        }
    }

    // Use the instruction start, just like raster reads. The audio devices
    // keep their 6.3 MHz clock on both cores, at four video dots per clock.
    fn sync_audio(&mut self) {
        let elapsed = u32::from(self.column) / 4;
        self.audio.advance(elapsed - self.audio_clocks);
        self.audio_clocks = elapsed;
    }

    fn read_port(&mut self, port: usize) -> u8 {
        let addr = 0xc000 + port as u16;
        if let Some(value) = self.keyboard.read(addr) {
            return value;
        }
        let core2x = self.fpga == Fpga::Core2x;
        match port {
            drawline::CONTROL if core2x => self.io[port] | (u8::from(self.drawer.busy()) << 7),
            drawline::COUNT_LO if core2x => self.drawer.count() as u8,
            drawline::COUNT_HI if core2x => (self.drawer.count() >> 8) as u8,
            0x1018 => self.column as u8,
            0x1019 => (self.column >> 8) as u8,
            0x101a => self.line as u8,
            0x101b => (self.line >> 8) as u8,
            0x1650..=0x165f | 0x1690..=0x169f => self.timers.read(addr),
            0x1622 | 0x1f01 => 0,
            0x16a0 if self.compatibility == Compatibility::MameR9 => {
                u8::from(self.card.is_present()) << 4
            }
            0x16a0 if self.compatibility == Compatibility::Foenijs => self.io[port] | 0x20,
            0x16a0 => (self.io[port] & 0x1f) | (u8::from(self.card.is_present()) << 5),
            0x16a4..=0x16a5 => {
                self.rng ^= self.rng << 7;
                self.rng ^= self.rng >> 9;
                self.rng ^= self.rng << 8;
                self.rng.to_le_bytes()[port & 1]
            }
            // MAME r9's f256k2x reports the F256K ID, PCB and FPGA versions.
            0x16a7..=0x16af if self.compatibility == Compatibility::MameR9 => {
                const ID: [u8; 9] = [0x12, b'A', b'0', 1, 1, 0, 0x14, 0, 0];
                ID[port - 0x16a7]
            }
            // The firmware tests bit 7 of the K2 machine ID for Core2x.
            0x16a8..=0x16af if self.compatibility == Compatibility::Foenijs => 0,
            0x16a7 => {
                if core2x {
                    0x91
                } else {
                    0x11
                }
            }
            0x1700..=0x1707 => {
                self.sync_audio();
                self.audio.decoder_read(addr)
            }
            0x1b00 | 0x1c00 if self.compatibility == Compatibility::MameR9 => {
                let outputs = self.io[port + 2];
                (self.io[port] & outputs) | (self.keyboard.matrix_port_b(addr) & !outputs)
            }
            0x1b0f if self.compatibility == Compatibility::MameR9 => self.io[0x1b01],
            0x1d00..=0x1d01 => self.card.read(addr),
            0x1da0..=0x1da5 => self.audio.midi_read(addr),
            0x1e10..=0x1e1b => self.math(port),
            0x1e84..=0x1e8f if core2x => crate::floating::read(&self.io, port),
            _ => self.io[self.io_index(port)],
        }
    }

    fn write_port(&mut self, port: usize, val: u8) {
        let addr = 0xc000 + port as u16;
        if self.keyboard.write(addr, val) {
            return;
        }
        let core2x = self.fpga == Fpga::Core2x;
        match port {
            drawline::CONTROL if core2x => {
                self.io[port] = val & 0x1f;
                self.drawer.command(&self.io);
            }
            video::LINE_MASTER if core2x => {
                self.io[port] = val & 1;
                // Finish accepted writes when the second sprite file
                // reclaims the bus. RESET cancels them explicitly.
                if val & 1 == 0 {
                    self.drawer.advance(&mut self.ram, 8192, 1);
                }
            }
            0x1580..=0x1583
            | 0x1600
            | 0x1608
            | 0x1610
            | 0x16a0
            | 0x16a1
            | 0x1700..=0x1707
            | 0x1da1 => {
                // Finish the preceding level before changing audio ports.
                // Two writes in one line can be an entire pulse.
                self.sync_audio();
                self.io[port] = val;
                self.audio.write(addr, val);
            }
            0x1650..=0x165f | 0x1690..=0x169f => self.timers.write(addr, val),
            0x16a7..=0x16af if self.compatibility != Compatibility::Native => {}
            PENDING..=0x1662 => self.io[port] &= !val,
            0x1b01 | 0x1b03 | 0x1b0f if self.compatibility == Compatibility::MameR9 => {
                // Port A and its no-handshake alias share one output latch.
                self.io[if port == 0x1b0f { 0x1b01 } else { port }] = val;
                let rows = self.io[0x1b01] | !self.io[0x1b03];
                self.keyboard.scan_matrix(rows);
            }
            0x1d00..=0x1d01 => self.card.write(addr, val),
            0x1e80 if core2x => self.io[port] = val & 0xfb,
            0x1e81 if core2x => self.io[port] = val & 3,
            0x1e82 if core2x => self.io[port] = val & 0xf,
            0x1e83..=0x1e87 if core2x => {}
            0x1f00 if val & 0x81 == 0x81 => {
                self.io[port] = val;
                self.dma(val);
            }
            _ => {
                let index = self.io_index(port);
                self.io[index] = val;
            }
        }
    }

    /// Accumulate instruction overshoot so that clocks per line stay exact.
    pub fn frame(&mut self, cpu: &mut Cpu) {
        let cpu_clocks = LINE_CLOCKS * self.cpu_scale;
        let dots_per_clock = 4 / self.cpu_scale;
        let lines = if self.io[0x1001] & 1 != 0 { 450 } else { 525 };
        let visible = if lines == 450 { 400 } else { 480 };
        loop {
            let target = self.next_line;
            while cpu.cycles < target {
                self.column = ((cpu_clocks - (target - cpu.cycles)) * dots_per_clock) as u16;
                let before = cpu.cycles;
                cpu.step(self);
                if self.drawer.busy() {
                    self.drawer
                        .advance(&mut self.ram, cpu.cycles - before, self.cpu_scale);
                }
            }
            self.next_line += cpu_clocks;
            self.line += 1;
            self.audio.advance(LINE_CLOCKS as u32 - self.audio_clocks);
            self.audio_clocks = 0;
            let irq = self
                .timers
                .advance(LINE_CLOCKS as u32, self.line == visible);
            self.io[PENDING] |= irq as u8;
            self.io[PENDING + 1] |= (irq >> 8) as u8;
            if self.line == visible {
                self.io[PENDING] |= 1;
            }
            if self.line == lines {
                self.line = 0;
            }
            let compare = u16::from_le_bytes([self.io[0x1019], self.io[0x101a] & 15]);
            if self.io[0x1018] & 1 != 0 && self.line == compare {
                self.io[PENDING] |= 2;
            }
            if self.line == 0 {
                self.frames += 1;
                break;
            }
        }
    }
}

impl Bus for Board {
    fn read(&mut self, addr: u32) -> u8 {
        match addr {
            0 => self.control,
            1 => self.page,
            2..=3 if self.extension_registers_visible() => {
                self.extensions[addr as usize - 2]
            }
            8..=15 if self.control & 0x80 != 0 => {
                self.lut[(self.control as usize >> 4) & 3][addr as usize - 8]
            }
            _ => {
                let p = self.physical(addr as usize);
                if (IO..IO + WINDOW).contains(&p) {
                    self.read_port(p - IO)
                } else {
                    self.read_memory(p)
                }
            }
        }
    }
    fn write(&mut self, addr: u32, val: u8) {
        let core2x = self.fpga == Fpga::Core2x;
        match addr {
            0 if self.compatibility == Compatibility::MameR9 => self.control = val,
            1 if self.compatibility == Compatibility::MameR9 => self.page = val,
            1 if self.compatibility == Compatibility::Foenijs => self.page = val & 7,
            0 => self.control = val & if core2x { 0xbb } else { 0xb3 },
            1 => self.page = val & if core2x { 0x7f } else { 0x0f },
            2..=3 if self.extension_registers_visible() => self.extensions[addr as usize - 2] = val,
            8..=15 if self.control & 0x80 != 0 => {
                self.lut[(self.control as usize >> 4) & 3][addr as usize - 8] = val
            }
            _ => {
                let p = self.physical(addr as usize);
                if let Some(i) = Self::sram(p) {
                    self.ram[i] = val;
                } else if (IO..IO + WINDOW).contains(&p) {
                    self.write_port(p - IO, val);
                } else if (IO..IO + 65536).contains(&p) {
                    self.io[p - IO] = val;
                }
            }
        }
    }
    fn irq_asserted(&mut self) -> bool {
        if self.keyboard.irq_pending() {
            self.io[PENDING] |= 4;
        }
        if self.keyboard.mouse.irq_pending() {
            self.io[PENDING] |= 8;
        }
        (0..3).any(|i| self.io[PENDING + i] & !self.io[MASK + i] != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board() -> Board {
        Board::new(Fpga::Core2x, Vec::new(), &[]).unwrap()
    }

    fn store(b: &mut Board, address: u32, bytes: &[u8]) {
        for (i, &byte) in bytes.iter().enumerate() {
            b.write(address + i as u32, byte);
        }
    }

    #[test]
    fn sprite_register_window_does_not_alias_the_next_device_or_another_page() {
        let mut b = board();
        b.write(0xdb00, 0x94);
        for bank in [0, 0x40] {
            b.write(1, bank);
            b.write(0xd900, 1 + bank);
            assert_eq!(b.read(0xdb00), 0x94);
            b.write(1, bank | 0x10);
            b.write(0xf01aff, 2 + bank);
            assert_eq!(b.read(0xf01b00), 0x94);
            b.write(1, bank | 1);
            b.write(0xd900, 0x9a);
            b.write(1, bank | 4);
            b.write(0xd900, 0x93);
        }
        for bank in [0, 0x40] {
            b.write(1, bank | 0x10);
            assert_eq!(b.read(0xf01900), 1 + bank);
            b.write(1, bank);
            assert_eq!(b.read(0xdaff), 2 + bank);
            b.write(1, bank | 1);
            assert_eq!(b.read(0xd900), 0x9a);
            b.write(1, bank | 4);
            assert_eq!(b.read(0xd900), 0x93);
        }
    }

    #[test]
    fn all_128_sprites_share_the_screen_until_the_line_master_claims_the_second_bank() {
        let mut b = board();
        let mut pixels = vec![0; video::WIDTH * video::HEIGHT];
        b.write(0xd000, 0x24);
        for i in 0..128u32 {
            let value = i as u8 + 1;
            let data = 0x2000 + i * 64;
            b.ram[data as usize..data as usize + 64].fill(value);
            b.write(1, 1);
            b.write(0xd000 + 4 * u32::from(value), value);
            b.write(1, i as u8 & 64);
            let x = (i % 16 * 20 + 32) as u16;
            let y = (i / 16 * 30 + 32) as u16;
            store(
                &mut b,
                0xd900 + (i % 64) * 8,
                &[
                    0x61,
                    data as u8,
                    (data >> 8) as u8,
                    0,
                    x as u8,
                    (x >> 8) as u8,
                    y as u8,
                    (y >> 8) as u8,
                ],
            );
        }
        for (bank, line_master) in [(64, 0), (0, 0), (64, 1), (0, 1), (0, 0)] {
            b.write(1, bank);
            b.write(0xd00a, line_master);
            video::render(b.fpga, &b.io, &b.ram, 0, &mut pixels);
            for slot in 0..128 {
                let x = slot % 16 * 40;
                let y = slot / 16 * 60;
                let expected = if line_master != 0 && slot >= 64 {
                    0
                } else {
                    slot + 1
                };
                assert_eq!(pixels[y * video::WIDTH + x], expected as u32, "slot {slot}");
                assert_eq!(pixels[(y + 15) * video::WIDTH + x + 15], expected as u32);
                assert_eq!(pixels[y * video::WIDTH + x + 16], 0);
            }
        }
    }

    #[test]
    fn line_fifo_latches_parameters_and_reset_cancels_pending_pixels() {
        let mut b = board();
        store(&mut b, 0xd111, &[0x00, 0x20, 0x10]);
        store(&mut b, 0xd181, &[0x5a, 0x3f, 1, 0x40, 1, 239, 239]);
        b.write(0xd180, 11);
        assert_eq!(b.read(0xd180), 11);
        b.write(0xd00a, 1);
        for ctrl in [1, 2, 15, 0x80] {
            b.write(0xd180, ctrl);
            assert_eq!(b.read(0xd180) & 0x80, 0);
        }
        b.write(0xd180, 11);
        assert_eq!(b.read(0xd180), 0x8b);
        assert_eq!(b.read(0xd182), 1); // 319 visible, 320 clipped
        store(&mut b, 0xd181, &[0x42, 0, 0, 0x3f, 1, 0, 0]);
        b.write(0xd180, 11);
        assert_eq!((b.read(0xd183), b.read(0xd182)), (1, 65));
        let base = 0x102000;
        b.drawer.advance(&mut b.ram, 6, 2);
        assert_eq!(b.ram[base + 320 * 240 - 1], 0x5a);
        assert_eq!(b.ram[base + 320 * 240], 0);
        assert_eq!(&b.ram[base..base + 3], &[0x42, 0x42, 0]);
        assert_eq!(b.read(0xd182), 62);
        b.write(0xd180, 0x10);
        assert_eq!(b.read(0xd180), 0x10);
        assert_eq!((b.read(0xd183), b.read(0xd182)), (0, 0));
        b.write(0xd180, 11);
        b.write(0xd00a, 0);
        assert!(b.ram[base..base + 320].iter().all(|&dot| dot == 0x42));
        assert_eq!(b.read(0xd180) & 0x80, 0);
    }

    #[test]
    fn line_octants_reversed_clipping_and_single_dot() {
        let mut b = board();
        b.write(0xd00a, 1);
        for (dx, dy) in [(0, 0), (0, 4), (4, 0), (4, 4), (4, 3), (3, 4)] {
            for sx in [-1, 1] {
                for sy in [-1, 1] {
                    b.ram[..320 * 9].fill(0);
                    let (x, y) = ((4 + dx * sx) as u8, (4 + dy * sy) as u8);
                    store(&mut b, 0xd181, &[5, 4, 0, x, 0, 4, y]);
                    b.write(0xd180, 3);
                    assert_eq!(b.read(0xd182), dx.max(dy) as u8 + 1);
                    b.drawer.advance(&mut b.ram, 16, 1);
                    assert_eq!(b.ram[4 * 320 + 4], 5);
                    assert_eq!(b.ram[y as usize * 320 + x as usize], 5);
                    assert_eq!(b.read(0xd180), 3);
                }
            }
        }
        store(&mut b, 0xd181, &[9, 255, 255, 0, 0, 0, 199]);
        b.write(0xd180, 3);
        b.drawer.advance(&mut b.ram, 320, 1);
        assert_eq!(b.ram[199 * 320], 9);
        assert_eq!(b.ram[198 * 320 + 319], 9);
        assert_eq!(b.ram[199 * 320 + 319], 0);
    }

    #[test]
    fn legacy_mmu_keeps_zero_page_ram_and_sparse_addresses_with_cpu_boost() {
        let mut b = Board::new(Fpga::Core1x, vec![], &[]).unwrap();
        b.double_cpu_at_boot();
        b.write(0, 0xff);
        b.write(1, 0xff);
        assert_eq!([b.read(0), b.read(1)], [0xb3, 0x0f]);
        b.write(0, 0x88);
        store(&mut b, 2, &[0xe4, 0x5a]);
        b.write(9, 5);
        b.write(0, 8);
        assert_eq!([b.read(2), b.read(3)], [0xe4, 0x5a]);
        b.write(0x2040, 0x41);
        assert_eq!(b.ram[5 * WINDOW + 64], 0x41);
        b.write(0x20_0040, 0x42);
        assert_eq!(b.ram[FLASH + 64], 0x42);
        assert_eq!(b.read(0x08_0040), 0xff);
        b.write(1, 0x70);
        assert_eq!(b.read(1), 0);
        b.write(0xf01900, 0x61);
        assert_eq!(b.read(0xd900), 0x61);
        assert_eq!(b.read(0xf016a7), 0x11);
    }

    #[test]
    fn mame_r9_identity_is_read_only_and_keeps_the_core2x_memory_map() {
        let mut b = board();
        assert_eq!(b.read(0xd6a7), 0x91);
        b.compatibility = Compatibility::MameR9;
        let expected = [0x12, b'A', b'0', 1, 1, 0, 0x14, 0, 0];
        for (i, byte) in expected.into_iter().enumerate() {
            let addr = 0xd6a7 + i as u32;
            b.write(addr, !byte);
            assert_eq!(b.read(addr), byte);
        }
        b.write(0, 8);
        b.write(1, 0x10);
        assert_eq!(b.read(0xf016a7), 0x12);
        b.write(0x08_c242, 0x4b);
        assert_eq!(b.ram[0x08_c242], 0x4b);
    }

    #[test]
    fn mame_r9_keyboard_scans_credit_start_and_turns_on_both_vias() {
        use minifb::Key::*;
        let mut b = board();
        b.compatibility = Compatibility::MameR9;
        b.write(0xdb03, 0xff);
        b.write(0xdb02, 0);
        for (key, row, columns, joystick) in [
            (Key5, 0xfb, 0xfe, 0xff),
            (Key1, 0x7f, 0xfe, 0xff),
            (Key2, 0x7f, 0xf7, 0xff),
            (Left, 0xfe, 0xfb, 0xff),
            (Up, 0xfe, 0x7f, 0xff),
            (Down, 0xfe, 0xff, 0x7f),
            (Right, 0xbf, 0xff, 0x7f),
            (W, 0xfd, 0xfd, 0xff),
            (A, 0xfd, 0xfb, 0xff),
            (S, 0xfd, 0xdf, 0xff),
            (D, 0xfb, 0xfb, 0xff),
        ] {
            b.keyboard.key(key, true);
            b.write(0xdb01, row);
            assert_eq!(b.read(0xdb00), columns, "{key:?}");
            assert_eq!(b.read(0xdc00), joystick, "{key:?}");
            b.keyboard.key(key, false);
            b.write(0xdb01, row);
            assert_eq!([b.read(0xdb00), b.read(0xdc00)], [0xff; 2]);
        }
        b.keyboard.key(W, true);
        b.keyboard.key(D, true);
        b.write(0xdb01, 0xf9);
        assert_eq!(b.read(0xdb00), 0xf9);
        b.write(0xdb01, 0xff);
        assert_eq!(b.read(0xdb00), 0xff);
    }

    #[test]
    fn core2x_slot_extensions_select_all_quarters_and_leave_other_tables_alone() {
        let mut b = board();
        b.write(1, 4);
        b.write(2, 0xac);
        b.write(3, 0xdc);
        b.write(0, 0x80);
        b.write(2, 0xe4);
        b.write(3, 0xe4);
        assert_eq!([b.read(2), b.read(3)], [0xe4; 2]);
        b.write(0, 0);
        assert_eq!([b.read(2), b.read(3)], [0xac, 0xdc]);
        for i in 0..8usize {
            b.write((i * WINDOW + 64) as u32, 64 + i as u8);
            assert_eq!(b.ram[(i % 4) * FLASH + i * WINDOW + 64], 64 + i as u8);
        }
        b.write(0, 1);
        assert_eq!(b.read(0x2040), 0);
        assert_eq!(b.read(0x08_2040), 0xff);
        b.write(0x08_2040, 0xff); // Disabled flat mapping cannot change the banked byte.
        b.write(0, 8);
        assert_eq!(b.read(0x2040), 0);
        assert_eq!(b.read(0x8240), 0);
        for i in 0..8usize {
            assert_eq!(
                b.read(((i % 4) * FLASH + i * WINDOW + 64) as u32),
                64 + i as u8
            );
        }
        assert_eq!(b.read(0x20_0040), 255);
        b.write(0, 0);
        assert_eq!(b.read(0x2040), 65);
        assert_eq!(Fpga::Core2x.image_range(0x7ffff, 2), Some(0x7ffff..0x80001));
        assert_eq!(Fpga::Core2x.image_range(0x1fffff, 2), None);
        assert_eq!(Fpga::Core2x.image_range(usize::MAX, 1), None);
    }

    #[test]
    fn core2x_maps_six_io_pages_and_leaves_unused_addresses_open() {
        let mut b = board();
        for (page, selector) in [0, 1, 2, 3, 8, 9].into_iter().enumerate() {
            let flat = (IO + page * WINDOW + 0x123) as u32;
            b.write(1, selector);
            b.write(0xc123, page as u8);
            assert_eq!(b.read(flat), 0xff);
            b.write(1, selector | 0x10);
            assert_eq!(b.read(flat), page as u8);
            b.write(flat, 0x80 | page as u8);
            b.write(1, selector);
            assert_eq!(b.read(0xc123), 0x80 | page as u8);
        }
        for selector in [10, 11] {
            b.write(1, selector);
            b.write(0xc123, 1);
            assert_eq!(b.read(0xc123), 0xff);
        }
        b.write(1, 0x30);
        b.write(0xf0bfff, 0x42);
        b.write(0xf0c000, 0x43);
        assert_eq!(b.read(0xf0bfff), 0x42);
        assert_eq!(b.read(0xf0c000), 0xff);
        assert_eq!(b.read(0xf016a7), 0x91);
        b.write(0, 0x80);
        b.write(9, 0xa0);
        b.write(0, 0);
        b.write(0x2000, 0x55);
        assert_eq!(b.read(0x2000), 0xff);
        assert_eq!(b.ram[0x2000], 0);
    }

    #[test]
    fn core2x_long_io_and_flash_follow_separate_move_bits() {
        let mut image = vec![0; FLASH];
        image[FLASH - WINDOW] = 0x8c;
        let mut b = Board::new(Fpga::Core2x, image, &[]).unwrap();
        b.write(0xd900, 0x41);
        assert_eq!(b.read(0xf01900), 255);
        assert_eq!(b.read(0xffe000), 255);
        assert_eq!(b.read(0xe000), 0x8c);
        b.write(0, 0x80);
        b.write(3, 0xc0);
        b.write(0, 0);
        assert_eq!(b.read(0xe000), 0x8c);
        b.write(1, 0x10);
        b.write(0xd900, 0x22);
        assert_eq!(b.ram[0xd900], 0x22);
        assert_eq!(b.read(0xf01900), 0x41);
        b.write(1, 0x50);
        b.write(0xf01900, 0x43);
        assert_eq!(b.read(0xf01900), 0x43);
        assert_eq!(b.read(0xffe000), 255);
        b.write(1, 0x20);
        assert_eq!(b.read(0xd900), 0x41);
        assert_eq!(b.read(0xffe000), 0x8c);
        b.write(0xe000, 0x2a);
        assert_eq!(b.ram[0xe000], 0x2a);
        b.write(0xffe000, 0x55);
        assert_eq!(b.read(0xffe000), 0x8c);
        b.write(0, 8);
        b.write(0x08_0000, 0x47);
        assert_eq!(b.ram[FLASH], 0x47);
        assert_eq!(b.read(0xf8_0000), 0);
    }

    #[test]
    fn word_dma_fill_copy_strides_masks_and_alignment() {
        let mut b = board();
        store(&mut b, 0xdf01, &[0xab, 0x34, 0x12]);
        store(&mut b, 0xdf08, &[0xfe, 0xff, 7]);
        store(&mut b, 0xdf0c, &[5, 0, 0]);
        b.write(0xdf00, 0xc5);
        assert_eq!(&b.ram[FLASH - 2..FLASH + 3], &[0x34, 0x12, 0x34, 0x12, 0]);
        b.write(0xdf02, 0xdb);
        b.write(0xdf03, 0xac);
        b.write(0xdf00, 0xd5);
        assert_eq!(&b.ram[FLASH..FLASH + 2], &[0x34, 0xac]);
        b.write(0xdf00, 0xe5);
        assert_eq!(&b.ram[FLASH..FLASH + 2], &[0xdb, 0xac]);
        store(&mut b, 0xdf04, &[0, 0, 0x1f]);
        store(&mut b, 0xdf08, &[0, 0x20, 8]);
        store(&mut b, 0xdf0c, &[4, 0, 2, 0, 6, 0, 8, 0]);
        b.ram[0x1f0000..0x1f000a].copy_from_slice(&[1, 2, 3, 4, 9, 9, 5, 6, 7, 8]);
        let dst = FLASH + WINDOW;
        b.write(0xdf00, 0xe3);
        assert_eq!(&b.ram[dst..dst + 12], &[1, 0, 3, 0, 0, 0, 0, 0, 5, 0, 7, 0]);
        b.write(0xdf00, 0xd3);
        assert_eq!(&b.ram[dst..dst + 12], &[1, 2, 3, 4, 0, 0, 0, 0, 5, 6, 7, 8]);
        b.write(0xdf08, 1);
        b.write(0xdf00, 0xc7);
        assert_eq!(&b.ram[dst..dst + 5], &[1, 2, 3, 4, 0]);
        // Byte mode ignores both masks and still supports odd widths.
        b.write(0xdf00, 0xb5);
        assert_eq!(&b.ram[dst..dst + 5], &[1, 0xab, 0xab, 0xab, 0xab]);
    }

    #[test]
    fn floating_point_routes_direct_and_fixed_inputs_to_all_units() {
        let mut b = board();
        let float = |board: &mut Board| {
            f32::from_le_bytes(std::array::from_fn(|i| board.read(0xde88 + i as u32)))
        };
        let fixed = |board: &mut Board| {
            i32::from_le_bytes(std::array::from_fn(|i| board.read(0xde8c + i as u32)))
        };
        store(&mut b, 0xde88, &(-3.0f32).to_le_bytes());
        store(&mut b, 0xde8c, &6144i32.to_le_bytes());
        store(&mut b, 0xde80, &[0x42, 0, 2]);
        assert_eq!(b.read(0xde84), 0);
        b.write(0xde82, 6);
        assert_eq!(b.read(0xde84), 0x10);
        assert_eq!(b.read(0xde85), 0x20);
        assert_eq!(b.read(0xde86), 0x10);
        assert_eq!(b.read(0xde87), 8);
        assert_eq!(float(&mut b), -4.5);
        assert_eq!(fixed(&mut b), -18432);
        b.write(0xde81, 1);
        assert_eq!(float(&mut b), -2.0);
        b.write(0xde81, 2);
        assert_eq!(float(&mut b), -1.5);
        b.write(0xde80, 0xea); // product minus quotient
        assert_eq!(float(&mut b), -2.5);
        b.write(0xde81, 3);
        b.write(0xde82, 0);
        assert_eq!(float(&mut b), 1.0);
        assert_eq!(fixed(&mut b), 4096);
        store(&mut b, 0xde80, &[0x43, 2, 5]);
        store(&mut b, 0xde88, &(-6144i32).to_le_bytes());
        assert_eq!(float(&mut b), 0.0);
        assert_eq!(b.read(0xde86), 0x18);
    }

    #[test]
    fn floating_point_status_distinguishes_division_zero_nan_and_range() {
        let mut b = board();
        store(&mut b, 0xde80, &[0x40, 0, 10]);
        store(&mut b, 0xde88, &1.0f32.to_le_bytes());
        assert_eq!(b.read(0xde85), 0x30);
        assert_eq!(b.read(0xde84), 0x18);
        store(&mut b, 0xde8c, &2.0f32.to_le_bytes());
        store(&mut b, 0xde88, &f32::MAX.to_le_bytes());
        assert_eq!(b.read(0xde84), 0x12);
        assert_eq!(b.read(0xde87), 10);
        store(&mut b, 0xde88, &0.00001f32.to_le_bytes());
        assert_eq!(b.read(0xde87), 12);
        store(&mut b, 0xde88, &f32::MIN_POSITIVE.to_le_bytes());
        assert_eq!(b.read(0xde85), 0x24);
        store(&mut b, 0xde88, &f32::NAN.to_le_bytes());
        assert_eq!(b.read(0xde86), 0x11);
    }

    #[test]
    fn edit_and_active_tables_are_independent_of_slot_zero_ram() {
        let mut b = board();
        for table in 0..4u8 {
            b.write(0, 0x80 | (table << 4)); // still running through table zero
            b.write(9, 12 + table);
            assert_eq!(b.read(9), 12 + table);
            b.write(0x2111, table);
            assert_eq!(b.ram[12 * WINDOW + 0x111], table);
        }
        for table in 0..4u8 {
            b.write(0, table);
            b.write(0x2111, 0x40 + table);
            assert_eq!(b.ram[(12 + table as usize) * WINDOW + 0x111], 0x40 + table);
        }
        for slot in 0..8 {
            b.write(8 + slot, 0xa0 + slot as u8);
        }
        b.write(0, 0x93); // edit table 1, run through table 3
        assert_eq!(b.read(9), 13);
        assert_eq!(b.read(0x2111), 0x43);
        b.write(0, 3);
        for slot in 0..8 {
            assert_eq!(b.read(8 + slot), 0xa0 + slot as u8);
        }
    }

    #[test]
    fn io_page_selector_preserves_underlying_slot_mapping() {
        let mut b = board();
        b.write(0, 0x80);
        b.write(14, 27);
        b.write(0, 0);
        // IO_PAGE_EXT lives above the disable bit. Pages four and five
        // are the K2 memory text palette and font respectively.
        for (page, selector) in [0, 1, 2, 3, 8, 9].into_iter().enumerate() {
            b.write(1, selector);
            b.write(0xc345, page as u8 + 10);
            assert_eq!(b.io[page * WINDOW + 0x345], page as u8 + 10);
            b.write(1, selector | 4);
            b.write(0xc345, page as u8 + 20);
            assert_eq!(b.ram[27 * WINDOW + 0x345], page as u8 + 20);
        }
        for (page, selector) in [0, 1, 2, 3, 8, 9].into_iter().enumerate() {
            b.write(1, selector);
            assert_eq!(b.read(1), selector);
            assert_eq!(b.read(0xc345), page as u8 + 10);
        }
    }

    #[test]
    fn reset_vector_uses_the_top_flash_block_until_slot_seven_is_remapped() {
        let mut flash = vec![0; FLASH];
        flash[0] = 0x7a;
        flash[FLASH - 4..FLASH - 2].copy_from_slice(&0xe123u16.to_le_bytes());
        let mut b = Board::new(Fpga::Core1x, flash, &[]).unwrap();
        let mut cpu = Cpu::new();
        b.write(0xfffc, 0xff);
        b.write(0x0f_fffd, 0xff);
        cpu.reset(&mut b);
        assert_eq!(cpu.regs.pc, 0xe123);
        b.write(0, 0x80);
        b.write(15, 0x40);
        assert_eq!(b.read(0xe000), 0x7a);
        b.write(15, 7);
        b.write(0, 0);
        store(&mut b, 0xfffc, &[0x34, 0x12]);
        cpu.reset(&mut b);
        assert_eq!(cpu.regs.pc, 0x1234);
        assert_eq!(b.read(0x0f_fffc), 0x23);
    }

    #[test]
    fn sram_windows_have_distinct_storage_and_checked_range_ends() {
        let mut b = Board::new(Fpga::Core1x, vec![], &[]).unwrap();
        for bank in 0..4usize {
            let base = bank * 0x20_0000;
            let first = bank * FLASH;
            assert_eq!(
                Fpga::Core1x.image_range(base, FLASH),
                Some(first..first + FLASH)
            );
            assert_eq!(Fpga::Core1x.image_range(base + FLASH - 1, 2), None);
            assert_eq!(Fpga::Core1x.image_range(base + FLASH, 1), None);
            assert_eq!(Fpga::Core1x.image_range(base + 1, usize::MAX), None);
            b.write((base + FLASH - 1) as u32, 0x41 + bank as u8);
            b.write((base + FLASH) as u32, 0xa5);
        }
        for bank in 0..4usize {
            let last = bank * 0x20_0000 + FLASH - 1;
            assert_eq!(b.read(last as u32), 0x41 + bank as u8);
            assert_eq!(b.read(last as u32 + 1), 0xff);
        }
        assert_eq!(Fpga::Core1x.image_range(0x80_0000, 1), None);
        assert_eq!(Fpga::Core1x.image_range(usize::MAX, 1), None);
    }

    #[test]
    fn masking_preserves_pending_requests_and_acknowledges_only_written_ones() {
        let mut b = board();
        for group in 0..3u32 {
            b.io[PENDING + group as usize] = 0xa5;
            assert!(!b.irq_asserted());
            b.write(0xd66c + group, 0xfb);
            assert!(b.irq_asserted());
            b.write(0xd660 + group, 0xa1);
            assert_eq!(b.read(0xd660 + group), 4);
            assert!(b.irq_asserted());
            b.write(0xd660 + group, 4);
            assert!(!b.irq_asserted());
        }
    }

    #[test]
    fn each_unread_mouse_byte_reasserts_group_zero_bit_three() {
        let mut b = board();
        b.write(0xd641, 0xf4);
        b.write(0xd640, 8);
        b.write(0xd640, 0);
        assert!(!b.irq_asserted()); // Masked but latched.
        assert_eq!(b.read(0xd660), 8);
        b.write(0xd66c, 0xf7);
        assert!(b.irq_asserted());
        assert_eq!(b.read(0xd643), 0xfa);
        b.write(0xd660, 8);
        assert!(!b.irq_asserted());
        b.keyboard.mouse.point(161, 99, 1);
        for byte in [9, 1, 1] {
            assert!(b.irq_asserted());
            assert_eq!(b.read(0xd643), byte);
            b.write(0xd660, 8);
        }
        assert!(!b.irq_asserted());
    }

    #[test]
    fn cpu_services_line_and_blank_interrupts_in_both_refresh_modes() {
        for (fpga, scale) in [(Fpga::Core1x, 1), (Fpga::Core2x, 2)] {
            let mut b = Board::new(fpga, vec![], &[]).unwrap();
            let mut cpu = Cpu::new();
            store(&mut b, 0xfffc, &[0, 0x20, 0, 0x21]);
            // CLI, WAI, BRA back to WAI.
            store(&mut b, 0x2000, &[0x58, 0xcb, 0x80, 0xfd]);
            // Acknowledge the sources observed, OR them into $30 and count
            // IRQ entries in $31. The line and blank events must be separate.
            store(
                &mut b,
                0x2100,
                &[
                    0xad, 0x60, 0xd6, 0x8d, 0x60, 0xd6, 0x05, 0x30, 0x85, 0x30, 0xe6, 0x31, 0x40,
                ],
            );
            cpu.reset(&mut b);
            b.write(0xd66c, 0xfc);
            store(&mut b, 0xd018, &[1, 44, 1]); // line 300
            for (mode, clocks) in [(0, 105000), (1, 195000)] {
                b.write(0xd001, mode);
                b.ram[0x30..=0x31].fill(0);
                b.frame(&mut cpu);
                assert_eq!(b.ram[0x30..=0x31], [3, 2]);
                assert_eq!(b.read(0xd660) & 3, 0);
                assert_eq!(cpu.cycles, clocks * scale);
                assert!(cpu.is_waiting());
            }
            b.write(0xd018, 0);
            b.ram[0x30..=0x31].fill(0);
            b.frame(&mut cpu);
            assert_eq!(b.ram[0x30..=0x31], [1, 1]);
        }
    }

    #[test]
    fn decoder_commands_and_fifo_reads_advance_within_a_scanline() {
        for fpga in [Fpga::Core1x, Fpga::Core2x] {
            let mut b = Board::new(fpga, vec![], &[]).unwrap();
            assert_eq!(b.read(0xd705), 0x80);
            b.write(0xd707, 0);
            b.write(0xd701, 1); // SCI_STATUS
            b.write(0xd700, 3);
            b.write(0xd700, 0);
            assert_eq!(b.read(0xd704), 1);
            assert_eq!(b.read(0xd700), 0x80);
            b.column = 4 * 12;
            assert_eq!(b.read(0xd705), 0x80);
            assert_eq!(b.read(0xd700), 0x80);
            b.column = 4 * 100;
            assert_eq!(b.read(0xd700), 0);
            assert_eq!(b.read(0xd702), 0x40);
            if fpga == Fpga::Core2x {
                b.write(1, 0x10);
                b.write(0xf01707, 0);
                assert_eq!(b.read(0xf01704), 1);
                b.write(1, 0);
                assert_eq!(b.read(0xd704), 1);
            }
        }
    }

    #[test]
    fn cpu_rate_does_not_change_the_timer_or_scanline_timebase() {
        for (fpga, scale) in [(Fpga::Core1x, 1), (Fpga::Core1x, 2), (Fpga::Core2x, 2)] {
            let mut b = Board::new(fpga, vec![], &[]).unwrap();
            if fpga == Fpga::Core1x && scale == 2 {
                b.double_cpu_at_boot();
            }
            let mut cpu = Cpu::new();
            store(&mut b, 0xfffc, &[0, 0x20]);
            store(&mut b, 0x2000, &[0xdb]); // STP permits exact cycle checks.
            cpu.reset(&mut b);
            b.write(0xd650, 11); // enable, clear and count up
            for (mode, ticks) in [(0, 105_000u64), (1, 195_000)] {
                b.write(0xd001, mode);
                b.frame(&mut cpu);
                assert_eq!(cpu.cycles, ticks * scale);
                let clocks = (0..3).fold(0, |value, i| {
                    value | (u64::from(b.read(0xd651 + i)) << (8 * i))
                });
                assert_eq!(clocks, ticks * 4);
                assert_eq!(b.column, 800 - 4 / scale as u16);
            }
        }
    }

    #[test]
    fn dma_fill_needs_start_and_enable_and_crosses_a_cpu_bank() {
        let mut b = board();
        b.write(0xdf01, 0xc7);
        store(&mut b, 0xdf08, &[0xfe, 0xff, 0]);
        store(&mut b, 0xdf0c, &[5, 0, 0]);
        for control in [0x05, 0x84] {
            b.write(0xdf00, control);
            assert_eq!(b.ram[0xfffe], 0);
        }
        b.write(0xdf00, 0x85);
        assert_eq!(b.read(0xdf01), 0);
        assert_eq!(b.ram[0xfffd..0x10004], [0, 0xc7, 0xc7, 0xc7, 0xc7, 0xc7, 0]);
    }

    #[test]
    fn dma_rectangles_use_physical_addresses_and_independent_pitches() {
        let mut b = board();
        b.write(0, 0x80);
        b.write(11, 10);
        b.write(0, 0);
        b.ram[0x6000..0x6008].copy_from_slice(&[1, 2, 3, 0xff, 0xff, 4, 5, 6]);
        assert_eq!(b.read(0x6000), 0); // slot 3 points elsewhere
        store(&mut b, 0xdf04, &[0, 0x60, 0]);
        store(&mut b, 0xdf08, &[0, 0, 2]);
        store(&mut b, 0xdf0c, &[3, 0, 2, 0]);
        store(&mut b, 0xdf10, &[5, 0, 7, 0]);
        b.write(0xdf00, 0x83);
        assert_eq!(b.ram[0x20000..0x2000b], [1, 2, 3, 0, 0, 0, 0, 4, 5, 6, 0]);
        b.write(0xdf01, 0x5a);
        b.write(0xdf00, 0x87);
        assert_eq!(
            b.ram[0x20000..0x2000b],
            [90, 90, 90, 0, 0, 0, 0, 90, 90, 90, 0]
        );
    }

    #[test]
    fn math_results_are_little_endian_independent_and_wrapping() {
        fn result(b: &mut Board, port: u32) -> u32 {
            u32::from_le_bytes(std::array::from_fn(|i| b.read(port + i as u32)))
        }
        let mut b = board();
        store(&mut b, 0xde00, &[0xff, 0xff, 0xff, 0xff]);
        store(&mut b, 0xde04, &[0x05, 0x02, 0x98, 0xff]);
        store(&mut b, 0xde08, &0xffff_ffffu32.to_le_bytes());
        store(&mut b, 0xde0c, &0xfedc_ba98u32.to_le_bytes());
        assert_eq!(result(&mut b, 0xde18), 0xfedc_ba97);
        assert_eq!(result(&mut b, 0xde14), (290 << 16) | 126);
        assert_eq!(result(&mut b, 0xde10), 0xfffe_0001);
        store(&mut b, 0xde04, &[0, 0]);
        assert_eq!(result(&mut b, 0xde14), 0); // emulator fallback for zero divisor
    }
}
