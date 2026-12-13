//! I/O page 0 interval counters and clock. All time comes from the emulated
//! CPU and video, so pausing or single stepping cannot lose a second.
//! F256 manual, chapter 10, tables 10.1–10.3
//! https://raw.githubusercontent.com/pweingar/C256jrManual/main/tex/f256jr_ref.pdf#page=64
//! External clock transfer registers, alarm masks and read-to-clear flags
//! https://www.ti.com/lit/ds/symlink/bq4802ly.pdf

const CPU_HZ: u64 = 6_300_000;
const MASK: u32 = 0x00ff_ffff;
const ENABLE: u8 = 1;
const CLEAR: u8 = 2;
const LOAD: u8 = 4;
const UP: u8 = 8;
const FRAME_IRQ: u8 = 0x80;
const RECLEAR: u8 = 1;
const RELOAD: u8 = 2;

#[derive(Default)]
pub struct Timers {
    counters: [Counter; 2],
    rtc: Rtc,
}

impl Timers {
    pub fn read(&mut self, addr: u16) -> u8 {
        match addr {
            0xd650..=0xd65f => self.counters[usize::from(addr >> 3 & 1)].read(addr & 7),
            0xd690..=0xd69f => self.rtc.read(usize::from(addr & 15)),
            _ => 0xff,
        }
    }

    pub fn write(&mut self, addr: u16, value: u8) {
        match addr {
            0xd650..=0xd65f => self.counters[usize::from(addr >> 3 & 1)].write(addr & 7, value),
            0xd690..=0xd69f => self.rtc.write(usize::from(addr & 15), value),
            _ => {}
        }
    }

    /// Return group 0 in the low byte and group 1 in the high byte. The
    /// board latches these sources and applies the interrupt masks.
    pub fn advance(&mut self, clocks: u32, sof: bool) -> u16 {
        let mut pending = 0;
        // Four dots per CPU clock, 800 per line in the board's video model.
        if self.counters[0].advance(u64::from(clocks) * 4) {
            pending |= 0x10;
        }
        if sof && self.counters[1].advance(1) && self.counters[1].control & FRAME_IRQ != 0 {
            pending |= 0x20;
        }
        if self.rtc.advance(u64::from(clocks)) {
            pending |= 0x1000;
        }
        pending
    }
}

#[derive(Default)]
struct Counter {
    control: u8,
    compare_control: u8,
    count: u32,
    preset: u32,
    target: u32,
}

impl Counter {
    fn read(&self, reg: u16) -> u8 {
        match reg {
            0 => u8::from(self.count == self.target),
            1..=3 => (self.count >> (8 * (reg - 1))) as u8,
            4 => self.compare_control,
            _ => (self.target >> (8 * (reg - 5))) as u8,
        }
    }

    fn write(&mut self, reg: u16, byte: u8) {
        match reg {
            0 => {
                self.control = byte;
                if byte & CLEAR != 0 {
                    self.count = 0;
                } else if byte & LOAD != 0 {
                    self.count = self.preset;
                }
            }
            4 => self.compare_control = byte & (RECLEAR | RELOAD),
            _ => {
                // Writes stage a new reload value. Reading the same bytes
                // still returns the live count until LD takes effect.
                let word = if reg < 4 {
                    &mut self.preset
                } else {
                    &mut self.target
                };
                let shift = 8 * ((reg & 3) - 1);
                *word = (*word & !(0xff << shift)) | (u32::from(byte) << shift);
            }
        }
    }

    // An equal counter has to wrap once to reach the target again.
    fn distance(&self, from: u32) -> u64 {
        let delta = if self.control & UP != 0 {
            self.target.wrapping_sub(from)
        } else {
            from.wrapping_sub(self.target)
        } & MASK;
        if delta == 0 {
            1 << 24
        } else {
            u64::from(delta)
        }
    }

    fn advance(&mut self, mut ticks: u64) -> bool {
        if self.control & ENABLE == 0 || ticks == 0 {
            return false;
        }
        let first = self.distance(self.count);
        let matched = ticks >= first;
        if matched {
            self.count = if self.compare_control & RECLEAR != 0 {
                0
            } else if self.compare_control & RELOAD != 0 {
                self.preset
            } else {
                self.target
            };
            // Multiple periods in one line still set one pending bit.
            ticks = (ticks - first) % self.distance(self.count);
        }
        self.count = if self.control & UP != 0 {
            self.count.wrapping_add(ticks as u32)
        } else {
            self.count.wrapping_sub(ticks as u32)
        } & MASK;
        matched
    }
}

const SECOND: usize = 0;
const MINUTE: usize = 2;
const HOUR: usize = 4;
const DAY: usize = 6;
const WEEKDAY: usize = 8;
const MONTH: usize = 9;
const YEAR: usize = 10;
const RATES: usize = 11;
const ENABLES: usize = 12;
const FLAGS: usize = 13;
const CONTROL: usize = 14;
const CENTURY: usize = 15;
const CALENDAR: [usize; 8] = [SECOND, MINUTE, HOUR, DAY, WEEKDAY, MONTH, YEAR, CENTURY];
const BATTERY_OK: u8 = 1;
const PERIODIC: u8 = 4;
const ALARM: u8 = 8;
const HOURS_24: u8 = 2;
const INHIBIT: u8 = 8;

struct Rtc {
    registers: [u8; 16],
    snapshot: [u8; 16],
    written: u16,
    fraction: u64,
}

impl Default for Rtc {
    fn default() -> Self {
        // Deterministic epoch, Saturday 1 January 2000, midnight.
        let mut registers = [0; 16];
        registers[DAY] = 1;
        registers[WEEKDAY] = 7;
        registers[MONTH] = 1;
        registers[CENTURY] = 0x20;
        registers[CONTROL] = HOURS_24;
        registers[FLAGS] = BATTERY_OK;
        Self {
            registers,
            snapshot: registers,
            written: 0,
            fraction: 0,
        }
    }
}

fn decimal(bcd: u8) -> u8 {
    (bcd >> 4) * 10 + (bcd & 15)
}

fn packed(value: u8) -> u8 {
    (value / 10) << 4 | (value % 10)
}

fn decode_hour(hour: u8, control: u8) -> u8 {
    if control & HOURS_24 != 0 {
        decimal(hour) % 24
    } else {
        decimal(hour & 0x7f) % 12 + if hour & 0x80 != 0 { 12 } else { 0 }
    }
}

fn encode_hour(hour: u8, control: u8) -> u8 {
    if control & HOURS_24 != 0 {
        packed(hour)
    } else {
        packed((hour + 11) % 12 + 1) | if hour >= 12 { 0x80 } else { 0 }
    }
}

impl Rtc {
    fn read(&mut self, reg: usize) -> u8 {
        if reg == FLAGS {
            let flags = self.registers[FLAGS];
            self.registers[FLAGS] = BATTERY_OK;
            return flags;
        }
        if self.registers[CONTROL] & INHIBIT != 0 && CALENDAR.contains(&reg) {
            self.snapshot[reg]
        } else {
            self.registers[reg]
        }
    }

    fn write(&mut self, reg: usize, value: u8) {
        let old = self.registers[CONTROL];
        match reg {
            CONTROL => {
                let hour = decode_hour(self.registers[HOUR], old);
                self.registers[HOUR] = encode_hour(hour, value);
                // UTI freezes only the transfer registers. An unmodified
                // snapshot must never turn back the running clock.
                if old & INHIBIT == 0 && value & INHIBIT != 0 {
                    self.snapshot = self.registers;
                    self.written = 0;
                } else if old & INHIBIT != 0 && value & INHIBIT == 0 {
                    for field in CALENDAR {
                        if self.written & (1 << field) != 0 {
                            self.registers[field] = self.snapshot[field];
                        }
                    }
                }
                // STOP only affects oscillator power on battery backup.
                self.registers[CONTROL] = value & 15;
            }
            FLAGS => {}
            ENABLES => self.registers[ENABLES] = value & 15,
            RATES => self.registers[RATES] = value & 0x7f,
            _ if old & INHIBIT != 0 && CALENDAR.contains(&reg) => {
                self.snapshot[reg] = value;
                self.written |= 1 << reg;
            }
            _ => self.registers[reg] = value,
        }
    }

    fn advance(&mut self, clocks: u64) -> bool {
        let mut elapsed = self.fraction + clocks;
        let rate = self.registers[RATES] & 15;
        if rate != 0 {
            // RS=1 gives 32768 Hz, RS=15 gives 2 Hz. Compare exact
            // boundaries so fractional CPU clocks accumulate without drift.
            let shift = 16 - rate;
            if (elapsed << shift) / CPU_HZ != (self.fraction << shift) / CPU_HZ {
                self.registers[FLAGS] |= PERIODIC;
            }
        }
        while elapsed >= CPU_HZ {
            elapsed -= CPU_HZ;
            self.tick();
            let matches = [SECOND, MINUTE, HOUR, DAY].iter().all(|&field| {
                let alarm = self.registers[field + 1];
                alarm & 0xc0 == 0xc0 || self.registers[field] == alarm
            });
            if matches {
                self.registers[FLAGS] |= ALARM;
            }
        }
        self.fraction = elapsed;
        self.registers[FLAGS] & self.registers[ENABLES] & (PERIODIC | ALARM) != 0
    }

    fn tick(&mut self) {
        let r = &mut self.registers;
        for field in [SECOND, MINUTE] {
            let next = decimal(r[field]) + 1;
            if next < 60 {
                r[field] = packed(next);
                return;
            }
            r[field] = 0;
        }
        let hour = (decode_hour(r[HOUR], r[CONTROL]) + 1) % 24;
        r[HOUR] = encode_hour(hour, r[CONTROL]);
        if hour != 0 {
            return;
        }
        r[WEEKDAY] = r[WEEKDAY] % 7 + 1;
        let year = u16::from(decimal(r[CENTURY])) * 100 + u16::from(decimal(r[YEAR]));
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let month = decimal(r[MONTH]);
        let days = match month {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        let day = decimal(r[DAY]) + 1;
        if day <= days {
            r[DAY] = packed(day);
            return;
        }
        r[DAY] = 1;
        if month < 12 {
            r[MONTH] = packed(month + 1);
            return;
        }
        r[MONTH] = 1;
        let year = (year + 1) % 10000;
        r[YEAR] = packed((year % 100) as u8);
        r[CENTURY] = packed((year / 100) as u8);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND_CLOCKS: u32 = CPU_HZ as u32;

    #[test]
    fn counter_writes_stage_a_value_and_load_all_three_bytes() {
        let mut t = Timers::default();
        for (i, byte) in [0xfe, 0xff, 0xff].into_iter().enumerate() {
            t.write(0xd651 + i as u16, byte);
        }
        assert_eq!(t.read(0xd651), 0);
        t.write(0xd650, ENABLE | LOAD | UP);
        assert_eq!(t.read(0xd651), 0xfe);
        assert_eq!(t.read(0xd652), 0xff);
        assert_eq!(t.read(0xd653), 0xff);
        assert_eq!(t.advance(1, false), 0x10);
        assert_eq!(t.read(0xd651), 2);
        t.write(0xd650, CLEAR);
        t.advance(1, true);
        assert_eq!(t.read(0xd651), 0);
    }

    #[test]
    fn scanline_handles_multiple_matches_and_frame_irq_gate() {
        let mut t = Timers::default();
        t.write(0xd655, 30);
        t.write(0xd654, RECLEAR);
        t.write(0xd650, ENABLE | UP);
        t.write(0xd659, 2);
        t.write(0xd65c, RELOAD);
        t.write(0xd658, ENABLE | LOAD);
        assert_eq!(t.advance(200, false), 0x10);
        assert_eq!(t.read(0xd651), 20);
        assert_eq!(t.read(0xd659), 2);
        assert_eq!(t.advance(200, true), 0x10);
        assert_eq!(t.read(0xd659), 1);
        assert_eq!(t.advance(200, true), 0x10);
        assert_eq!(t.read(0xd659), 2);
        t.write(0xd658, ENABLE | FRAME_IRQ);
        assert_eq!(t.advance(200, true), 0x10);
        assert_eq!(t.advance(200, true), 0x30);
    }

    #[test]
    fn large_batches_agree_with_individual_dot_ticks() {
        for count in [0, 1, 2, MASK - 1, MASK] {
            for target in [0, 1, 4, MASK - 2, MASK] {
                for direction in [UP, 0] {
                    for action in [0, RECLEAR, RELOAD] {
                        let mut t = Counter {
                            count,
                            target,
                            preset: 3,
                            control: ENABLE | direction,
                            compare_control: action,
                        };
                        let mut reference = count;
                        let mut irq = false;
                        for _ in 0..800 {
                            reference = if direction == UP {
                                reference + 1
                            } else {
                                reference.wrapping_sub(1)
                            } & MASK;
                            if reference == target {
                                irq = true;
                                match action {
                                    RECLEAR => reference = 0,
                                    RELOAD => reference = 3,
                                    _ => {}
                                }
                            }
                        }
                        assert_eq!(t.advance(800), irq);
                        assert_eq!(t.count, reference);
                        assert_eq!(t.read(0), u8::from(reference == target));
                    }
                }
            }
        }
    }

    #[test]
    fn periodic_rate_has_no_drift_and_flags_clear_on_read() {
        let mut t = Timers::default();
        t.write(0xd69b, 1); // 32768 Hz
        t.write(0xd69c, PERIODIC);
        assert_eq!(t.advance(192, false), 0);
        assert_eq!(t.advance(1, false), 0x1000);
        assert_eq!(t.advance(0, false), 0x1000);
        assert_eq!(t.read(0xd69d), 5);
        assert_eq!(t.read(0xd69d), 1);
        let mut ticks = 1;
        for _ in 193..SECOND_CLOCKS {
            if t.advance(1, false) == 0x1000 {
                ticks += 1;
                t.read(0xd69d);
            }
        }
        assert_eq!(ticks, 32768);
        assert_eq!(t.read(0xd690), 1);
        t.write(0xd69b, 15);
        assert_eq!(t.advance(SECOND_CLOCKS / 2 - 1, false), 0);
        assert_eq!(t.advance(1, false), 0x1000);
    }

    #[test]
    fn update_inhibit_freezes_reads_without_stopping_the_alarm() {
        let mut t = Timers::default();
        t.write(0xd691, 0x02);
        for reg in [0xd693, 0xd695, 0xd697] {
            t.write(reg, 0xc0);
        }
        t.write(0xd69c, ALARM);
        t.write(0xd69e, INHIBIT | HOURS_24);
        assert_eq!(t.advance(SECOND_CLOCKS, false), 0);
        assert_eq!(t.advance(SECOND_CLOCKS, false), 0x1000);
        assert_eq!(t.read(0xd690), 0);
        assert_eq!(t.read(0xd69d), 9);
        t.write(0xd69e, HOURS_24);
        assert_eq!(t.read(0xd690), 2);
        assert_eq!(t.advance(SECOND_CLOCKS, false), 0);
    }

    #[test]
    fn set_clock_in_bcd_across_leap_days_and_century_rollover() {
        let mut t = Timers::default();
        for (century, month, day, next_century, next_month, next_day) in [
            (0x19, 0x12, 0x31, 0x20, 1, 1),
            (0x20, 2, 0x28, 0x20, 2, 0x29),
            (0x21, 2, 0x28, 0x21, 3, 1),
        ] {
            t.write(0xd69e, INHIBIT | HOURS_24);
            t.write(0xd690, 0x59);
            t.write(0xd692, 0x59);
            t.write(0xd694, 0x23);
            t.write(0xd696, day);
            t.write(0xd698, 7);
            t.write(0xd699, month);
            t.write(0xd69a, if century == 0x19 { 0x99 } else { 0 });
            t.write(0xd69f, century);
            t.write(0xd69e, HOURS_24);
            t.advance(SECOND_CLOCKS, false);
            assert_eq!(t.read(0xd690), 0);
            assert_eq!(t.read(0xd692), 0);
            assert_eq!(t.read(0xd694), 0);
            assert_eq!(t.read(0xd696), next_day);
            assert_eq!(t.read(0xd698), 1);
            assert_eq!(t.read(0xd699), next_month);
            assert_eq!(t.read(0xd69a), 0);
            assert_eq!(t.read(0xd69f), next_century);
        }
    }

    #[test]
    fn twelve_hour_clock_distinguishes_noon_and_midnight() {
        let mut t = Timers::default();
        t.write(0xd69e, 0);
        assert_eq!(t.read(0xd694), 0x12);
        for hour in [0x11, 0x91] {
            t.write(0xd690, 0x59);
            t.write(0xd692, 0x59);
            t.write(0xd694, hour);
            t.advance(SECOND_CLOCKS, false);
            assert_eq!(t.read(0xd694), (hour ^ 0x80) + 1);
            assert_eq!(t.read(0xd696), if hour == 0x11 { 1 } else { 2 });
        }
    }
}
