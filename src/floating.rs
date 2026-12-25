//! Core2x single-precision math block at $DE80. Inputs and outputs
//! overlap on the bus. Reads evaluate the selected paths from the last
//! control and input bytes. Pipeline latency is not modeled.
const BASE: usize = 0x1e80;

#[derive(Clone, Copy)]
struct Signal {
    value: f32,
    valid: bool,
    flags: u8,
}

impl Signal {
    fn input(regs: &[u8], n: usize) -> Self {
        let at = 8 + 4 * n;
        let bits = u32::from_le_bytes(regs[at..at + 4].try_into().unwrap());
        let fixed = regs[0] & (1 << n) != 0;
        let value = if fixed {
            (bits as i32) as f32 / 4096.0
        } else {
            f32::from_bits(bits)
        };
        let enable = if fixed { 1 } else { 2 };
        Self {
            value,
            valid: regs[2] & (enable << (2 * n)) != 0,
            flags: 0,
        }
    }

    fn binary(self, other: Self, op: fn(f64, f64) -> f64, zero_divisor: bool) -> Self {
        let wide = op(f64::from(self.value), f64::from(other.value));
        let value = wide as f32;
        let finite = self.value.is_finite() && other.value.is_finite();
        let rounded_to_zero = value == 0.0 && wide != 0.0;
        let mut flags = u8::from(value.is_nan());
        if value.is_infinite() && finite && !zero_divisor {
            flags |= 2;
        }
        if value.is_subnormal() || rounded_to_zero {
            flags |= 4;
        }
        if value == 0.0 {
            flags |= 8;
        }
        if zero_divisor {
            flags |= 16;
        }
        Self {
            value,
            valid: self.valid && other.valid,
            flags,
        }
    }

    fn status(self, valid_bit: u8) -> u8 {
        if self.valid {
            self.flags | valid_bit
        } else {
            0
        }
    }

    fn fixed(self) -> (i32, u8) {
        if !self.valid {
            return (0, 0);
        }
        let scaled = self.value * 4096.0;
        let mut status = 8;
        if !(-2147483648.0..2147483648.0).contains(&scaled) {
            status |= 2;
        }
        if scaled != 0.0 && scaled.abs() < 1.0 {
            status |= 4;
        }
        (scaled as i32, status)
    }
}

pub fn read(io: &[u8], port: usize) -> u8 {
    let regs = &io[BASE..BASE + 16];
    let a = Signal::input(regs, 0);
    let b = Signal::input(regs, 1);
    let product = a.binary(b, |x, y| x * y, false);
    let quotient = a.binary(b, |x, y| x / y, b.value == 0.0);
    let sources = [a, b, product, quotient];
    let lhs = sources[((regs[0] >> 4) & 3) as usize];
    let rhs = sources[(regs[0] >> 6) as usize];
    let sum = if regs[0] & 8 == 0 {
        lhs.binary(rhs, |x, y| x + y, false)
    } else {
        lhs.binary(rhs, |x, y| x - y, false)
    };
    let output = match regs[1] & 3 {
        0 => product,
        1 => quotient,
        2 => sum,
        _ => Signal {
            value: 1.0,
            valid: true,
            flags: 0,
        },
    };
    match port - BASE {
        4 => product.status(0x10),
        5 => quotient.status(0x20),
        6 => sum.status(0x10),
        7 => output.fixed().1,
        8..=11 if output.valid => output.value.to_le_bytes()[port & 3],
        12..=15 => output.fixed().0.to_le_bytes()[port & 3],
        _ => 0,
    }
}
