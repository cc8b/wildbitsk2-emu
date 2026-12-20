//! Wildbits K2, 65816 MMU configuration. CPU bank zero goes through
//! four selectable lookup tables. DMA uses physical addresses instead.
use crate::{audio::Audio, keyboard::Keyboard, sd::SdCard, time::Timers};
use m65c816::{Bus, Cpu};

const WINDOW: usize = 0x2000;
const IO: usize = 0xf00000;
const FLASH: usize = 0x80000;
const LINE_CLOCKS: u64 = 200;
const PENDING: usize = 0x1660;
const MASK: usize = 0x166c;

pub struct Board {
    pub ram: Vec<u8>,
    pub io: Vec<u8>,
    pub keyboard: Keyboard,
    pub card: SdCard,
    pub audio: Audio,
    timers: Timers,
    flash: Vec<u8>,
    control: u8,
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
    pub fn new(flash: Vec<u8>, font: &[u8]) -> Result<Self, String> {
        if !flash.is_empty() && flash.len() != FLASH {
            return Err("expected a 512 KiB MMU flash image".into());
        }
        if !font.is_empty() && font.len() != 2048 {
            return Err("expected 256 eight-row characters".into());
        }
        let mut io = vec![0; 65536];
        io[WINDOW..WINDOW + font.len()].copy_from_slice(font);
        for base in [0, 0x400, 0x800] {
            for i in 0..256 {
                io[base + i] = i as u8;
            }
        }
        io[0x1000] = 1;
        io[MASK..MASK + 3].fill(255);
        io[0x1670] = 255;
        // In direct-load mode use ordinary RAM for the top 8 KiB.
        let top = if flash.is_empty() { 7 } else { 0x7f };
        Ok(Self {
            ram: vec![0; 2 << 20],
            io,
            flash,
            control: 0,
            page: 0,
            lut: [[0, 1, 2, 3, 4, 5, 6, top]; 4],
            audio: Audio::default(),
            timers: Timers::default(),
            keyboard: Keyboard::default(),
            card: SdCard::default(),
            column: 0,
            audio_clocks: 0,
            line: 0,
            frames: 0,
            next_line: LINE_CLOCKS,
            cpu_scale: 1,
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

    fn physical(&self, addr: usize) -> usize {
        if addr >= 0x10000 {
            return addr;
        }
        let slot = addr >> 13;
        if slot == 6 && self.page & 4 == 0 {
            // K2 IO_PAGE_EXT is bit 3, separated from IO_PAGE by
            // IO_DISABLE. Packing those bits preserves pages 4 and 5.
            let page = (self.page & 3) | ((self.page & 8) >> 1);
            return IO + page as usize * WINDOW + (addr & (WINDOW - 1));
        }
        let block = self.lut[(self.control & 3) as usize][slot];
        block as usize * WINDOW + (addr & (WINDOW - 1))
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

    pub fn ram_range(start: usize, len: usize) -> Option<std::ops::Range<usize>> {
        let first = Self::sram(start)?;
        if (start & 0x7ffff).checked_add(len)? > 0x80000 {
            return None;
        }
        Some(first..first + len)
    }

    fn read_memory(&self, addr: usize) -> u8 {
        if let Some(i) = Self::sram(addr) {
            self.ram[i]
        } else if (FLASH..2 * FLASH).contains(&addr) {
            self.flash.get(addr - FLASH).copied().unwrap_or(0xff)
        } else if (IO..IO + 65536).contains(&addr) {
            self.io[addr - IO]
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
        let (src, dst, fill) = (long(4), long(8), r[1]);
        let (width, height) = if ctrl & 2 == 0 {
            (long(12), 1)
        } else {
            (word(12), word(14))
        };
        let (from_pitch, to_pitch) = (word(16), word(18));
        // Bound even a corrupt guest descriptor to one full address space.
        if width.saturating_mul(height) > 0x100_0000 {
            return;
        }
        for y in 0..height {
            for x in 0..width {
                let data = if ctrl & 4 != 0 {
                    fill
                } else {
                    self.read_memory(src.wrapping_add(from_pitch * y + x) & 0xff_ffff)
                };
                let dest = dst.wrapping_add(to_pitch * y + x) & 0xff_ffff;
                if let Some(i) = Self::sram(dest) {
                    self.ram[i] = data;
                } else if (IO + WINDOW..IO + 65536).contains(&dest) {
                    self.io[dest - IO] = data;
                }
            }
        }
    }

    fn read_port(&mut self, port: usize) -> u8 {
        let addr = 0xc000 + port as u16;
        if let Some(value) = self.keyboard.read(addr) {
            return value;
        }
        match port {
            0x1018 => self.column as u8,
            0x1019 => (self.column >> 8) as u8,
            0x101a => self.line as u8,
            0x101b => (self.line >> 8) as u8,
            0x1650..=0x165f | 0x1690..=0x169f => self.timers.read(addr),
            0x1622 | 0x1f01 => 0,
            0x16a0 => (self.io[port] & 0x1f) | (u8::from(self.card.is_present()) << 5),
            0x16a4..=0x16a5 => {
                self.rng ^= self.rng << 7;
                self.rng ^= self.rng >> 9;
                self.rng ^= self.rng << 8;
                self.rng.to_le_bytes()[port & 1]
            }
            0x16a7 => 0x11, // K2 board ID, distinct from the original K
            0x1d00..=0x1d01 => self.card.read(addr),
            0x1da0..=0x1da5 => self.audio.midi_read(addr),
            0x1e10..=0x1e1b => self.math(port),
            _ => self.io[port],
        }
    }

    fn write_port(&mut self, port: usize, val: u8) {
        let addr = 0xc000 + port as u16;
        if self.keyboard.write(addr, val) {
            return;
        }
        match port {
            0x1580..=0x1583 | 0x1600 | 0x1608 | 0x1610 | 0x16a0 | 0x16a1 | 0x1da1 => {
                // Finish the preceding level before changing audio ports.
                // Two writes in one line can be an entire pulse.
                // As for raster reads, column marks the instruction start.
                let elapsed = u32::from(self.column) / 4;
                self.audio.advance(elapsed - self.audio_clocks);
                self.audio_clocks = elapsed;
                self.io[port] = val;
                self.audio.write(addr, val);
            }
            0x1650..=0x165f | 0x1690..=0x169f => self.timers.write(addr, val),
            PENDING..=0x1662 => self.io[port] &= !val,
            0x1d00..=0x1d01 => self.card.write(addr, val),
            0x1f00 if val & 0x81 == 0x81 => {
                self.io[port] = val;
                self.dma(val);
            }
            _ => self.io[port] = val,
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
                cpu.step(self);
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
        match addr {
            0 => self.control = val & 0xb3,
            1 => self.page = val & 0x0f,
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
        Board::new(Vec::new(), &[]).unwrap()
    }

    fn store(b: &mut Board, address: u32, bytes: &[u8]) {
        for (i, &byte) in bytes.iter().enumerate() {
            b.write(address + i as u32, byte);
        }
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
        let mut b = Board::new(flash, &[]).unwrap();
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
        let mut b = board();
        for bank in 0..4usize {
            let base = bank * 0x20_0000;
            let first = bank * FLASH;
            assert_eq!(Board::ram_range(base, FLASH), Some(first..first + FLASH));
            assert_eq!(Board::ram_range(base + FLASH - 1, 2), None);
            assert_eq!(Board::ram_range(base + FLASH, 1), None);
            assert_eq!(Board::ram_range(base + 1, usize::MAX), None);
            b.write((base + FLASH - 1) as u32, 0x41 + bank as u8);
            b.write((base + FLASH) as u32, 0xa5);
        }
        for bank in 0..4usize {
            let last = bank * 0x20_0000 + FLASH - 1;
            assert_eq!(b.read(last as u32), 0x41 + bank as u8);
            assert_eq!(b.read(last as u32 + 1), 0xff);
        }
        assert_eq!(Board::ram_range(0x80_0000, 1), None);
        assert_eq!(Board::ram_range(usize::MAX, 1), None);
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
        let mut b = board();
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
            assert_eq!(cpu.cycles, clocks);
            assert!(cpu.is_waiting());
        }
        b.write(0xd018, 0);
        b.ram[0x30..=0x31].fill(0);
        b.frame(&mut cpu);
        assert_eq!(b.ram[0x30..=0x31], [1, 1]);
    }

    #[test]
    fn cpu_rate_does_not_change_the_timer_or_scanline_timebase() {
        for scale in [1, 2] {
            let mut b = board();
            if scale == 2 {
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
