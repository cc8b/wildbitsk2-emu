//! Frame-at-a-time K2 video in the F256-compatible register layout.
//! Register reference, chapters 3–7 of the F256 programming manual:
//! https://github.com/pweingar/C256jrManual/blob/main/tex/f256jr_ref.pdf
//! Addresses below are offsets in the board's linear I/O pages.

pub const WIDTH: usize = 640;
pub const HEIGHT: usize = 480;

const MASTER: usize = 0x1000;
const MODE: usize = 0x1001;
const BORDER: usize = 0x1004;
const BACKGROUND: usize = 0x100d;
const CURSOR: usize = 0x1010;
const FOREGROUND_LUT: usize = 0x1800;
const BACKGROUND_LUT: usize = 0x1840;
const FONT: usize = 0x2000;
const CHARS: usize = 0x4000;
const COLORS: usize = 0x6000;

fn word(io: &[u8], index: usize) -> usize {
    u16::from_le_bytes([io[index], io[index + 1]]) as usize
}

// Registers and palette entries store blue first. Ignore the fourth
// byte, since transparency depends on the pixel index, not alpha.
fn rgb(io: &[u8], offset: usize) -> u32 {
    let mut b = io[offset];
    let mut g = io[offset + 1];
    let mut r = io[offset + 2];
    if io[MASTER] & 0x40 != 0 {
        b = io[b as usize];
        g = io[0x400 + g as usize];
        r = io[0x800 + r as usize];
    }
    u32::from_le_bytes([b, g, r, 0])
}

fn cursor_visible(io: &[u8], frame: u64) -> bool {
    let control = io[CURSOR];
    if control & 1 == 0 {
        return false;
    }
    if control & 8 != 0 {
        return true;
    }
    // Blink at 1, 2, 4 or 5 Hz. Use whole refresh counts to keep
    // fractional divisors from accumulating rounding errors.
    let refresh = if io[MODE] & 1 == 0 { 60 } else { 70 };
    let rate = [1, 2, 4, 5][((control >> 1) & 3) as usize];
    (frame % refresh) * rate % refresh < refresh / 2
}

fn text(io: &[u8], frame: u64, screen: &mut [u32], left: usize, top: usize) {
    let mode = io[MODE];
    let x_scale = 1 + usize::from(mode & 2 != 0);
    let y_scale = 1 + usize::from(mode & 4 != 0);
    let columns = WIDTH / (8 * x_scale);
    let font = FONT + if mode & 0x20 != 0 { 2048 } else { 0 };
    let cursor_x = word(io, CURSOR + 4);
    let cursor_y = word(io, CURSOR + 6);
    let cursor = cursor_visible(io, frame);
    let overlay = io[MASTER] & 2 != 0;
    let fg: [u32; 16] = std::array::from_fn(|i| rgb(io, FOREGROUND_LUT + i * 4));
    let bg: [u32; 16] = std::array::from_fn(|i| rgb(io, BACKGROUND_LUT + i * 4));

    // A border shifts the top-left text cell without shrinking the
    // matrix stride. The final border pass clips partially visible cells.
    for (y, row) in screen.chunks_exact_mut(WIDTH).skip(top).enumerate() {
        let scan = y / y_scale;
        let first = (scan / 8) * columns;
        for (x, cell) in row[left..].chunks_mut(8 * x_scale).enumerate() {
            let index = first + x;
            let ch = if cursor && cursor_x == x && cursor_y == scan / 8 {
                io[CURSOR + 2]
            } else {
                io[CHARS + index]
            };
            let bits = io[font + ch as usize * 8 + scan % 8];
            let attr = io[COLORS + index] as usize;
            let paper = attr & 15;
            let opaque = !overlay || (mode & 0x10 != 0 && paper != 0);
            for (bit, dot) in cell.chunks_mut(x_scale).enumerate() {
                if bits & (0x80 >> bit) != 0 {
                    dot.fill(fg[attr >> 4]);
                } else if opaque {
                    dot.fill(bg[paper]);
                }
            }
        }
    }
}

/// Draw a 640 × 480 image in 0x00RRGGBB. Center the 70 Hz, 400-line
/// mode between two black bars. The caller owns the frame buffer.
pub fn render(io: &[u8], ram: &[u8], frame: u64, pixels: &mut [u32]) {
    let pixels = &mut pixels[..WIDTH * HEIGHT];
    let mode = io[MODE];
    let master = io[MASTER];
    if mode & 8 != 0 {
        pixels.fill(0);
        return;
    }
    let lines = if mode & 1 == 0 { HEIGHT } else { 400 };
    let margin = (HEIGHT - lines) / 2 * WIDTH;
    pixels[..margin].fill(0);
    pixels[margin + lines * WIDTH..].fill(0);
    let screen = &mut pixels[margin..margin + lines * WIDTH];
    let (left, top) = if io[BORDER] & 1 != 0 {
        (
            (io[BORDER + 4] & 31) as usize,
            (io[BORDER + 5] & 31) as usize,
        )
    } else {
        (0, 0)
    };

    if master & 4 != 0 && master & 3 != 1 {
        graphics(io, ram, screen);
    } else {
        screen.fill(0);
    }
    if master & 1 != 0 {
        text(io, frame, screen, left, top);
    }

    if left != 0 || top != 0 {
        let color = rgb(io, BORDER + 1);
        for (y, row) in screen.chunks_exact_mut(WIDTH).enumerate() {
            if y < top || y >= lines - top {
                row.fill(color);
            } else {
                row[..left].fill(color);
                row[WIDTH - left..].fill(color);
            }
        }
    }
}

const GRAPHICS_LUT: usize = 0x3000;
const BM: usize = 0x1100;
const MAP: usize = 0x1200;
const SET: usize = 0x1280;
const SPRITE: usize = 0x1900;
const DOTS: usize = WIDTH / 2;

fn address(io: &[u8], offset: usize) -> usize {
    word(io, offset) | (((io[offset + 2] & 31) as usize) << 16)
}

// A 21-bit physical video address selects a byte in 2 MiB of SRAM.
// A small test fixture can omit the other banks.
fn fetch(ram: &[u8], address: usize) -> u8 {
    ram.get(address & 0x1f_ffff).copied().unwrap_or(0)
}

enum Plane {
    Off,
    Bitmap {
        base: usize,
        palette: usize,
    },
    Tiles {
        base: usize,
        columns: usize,
        rows: usize,
        shift: usize,
        scroll_x: usize,
        scroll_y: usize,
    },
}

impl Plane {
    fn select(io: &[u8], code: u8) -> Self {
        match code & 7 {
            n @ 0..=2 if io[MASTER] & 8 != 0 => {
                let r = BM + n as usize * 8;
                if io[r] & 1 == 0 {
                    return Self::Off;
                }
                Self::Bitmap {
                    base: address(io, r + 1),
                    palette: ((io[r] >> 1) & 3) as usize * 256,
                }
            }
            n @ 4..=6 if io[MASTER] & 0x10 != 0 => {
                let r = MAP + (n - 4) as usize * 12;
                if io[r] & 1 == 0 {
                    return Self::Off;
                }
                // The low nibble encodes fine scroll in sixteenths of
                // a tile. Eight-pixel tiles discard its lowest bit.
                let small = usize::from(io[r] & 0x10 != 0);
                Self::Tiles {
                    base: address(io, r + 1),
                    columns: io[r + 4] as usize,
                    rows: io[r + 6] as usize,
                    shift: 4 - small,
                    scroll_x: (word(io, r + 8) & 0x3fff) >> small,
                    scroll_y: (word(io, r + 10) & 0x0fff) >> small,
                }
            }
            _ => Self::Off,
        }
    }

    // Return a combined palette and color index, or zero for transparent.
    fn dot(&self, io: &[u8], ram: &[u8], x: usize, y: usize) -> usize {
        let (palette, position) = match *self {
            Self::Off => return 0,
            Self::Bitmap { base, palette } => (palette, base + y * DOTS + x),
            Self::Tiles {
                base,
                columns,
                rows,
                shift,
                scroll_x,
                scroll_y,
            } => {
                let x = x + scroll_x;
                let y = y + scroll_y;
                let (col, row) = (x >> shift, y >> shift);
                if col >= columns || row >= rows {
                    return 0;
                }
                let entry = base + (row * columns + col) * 2;
                let tile = fetch(ram, entry) as usize;
                let attr = fetch(ram, entry + 1) as usize;
                let set = SET + (attr & 7) * 4;
                let size = 1 << shift;
                let u = x & (size - 1);
                let v = y & (size - 1);
                // A square atlas packs sixteen tiles side by side.
                let offset = if io[set + 3] & 8 != 0 {
                    ((tile / 16 * size + v) * 16 + tile % 16) * size + u
                } else {
                    (tile * size + v) * size + u
                };
                ((attr >> 3 & 3) * 256, address(io, set) + offset)
            }
        };
        let index = fetch(ram, position) as usize;
        if index == 0 {
            0
        } else {
            palette + index
        }
    }
}

// Sprite number decides which sprite wins at a dot. Only that sprite's
// depth participates in the comparison with tile and bitmap planes.
fn sprite_line(io: &[u8], ram: &[u8], y: usize, line: &mut [u16; DOTS]) {
    for slot in (0..64).rev() {
        let r = SPRITE + slot * 8;
        let control = io[r];
        if control & 1 == 0 {
            continue;
        }
        let size = 32 - ((control >> 5) & 3) as usize * 8;
        let top = word(io, r + 6);
        if !(top..top + size).contains(&(y + 32)) {
            continue;
        }
        let left = word(io, r + 4);
        let base = address(io, r + 1) + (y + 32 - top) * size;
        // Bits 11..10 store depth, 9..8 select a graphics palette.
        let tag = u16::from((control >> 1) & 15) << 8;
        for x in left.max(32)..(left + size).min(DOTS + 32) {
            let color = fetch(ram, base + x - left);
            if color != 0 {
                line[x - 32] = tag | u16::from(color);
            }
        }
    }
}

fn graphics(io: &[u8], ram: &[u8], screen: &mut [u32]) {
    let bg = rgb(io, BACKGROUND);
    let colors: [u32; 1024] = std::array::from_fn(|i| rgb(io, GRAPHICS_LUT + i * 4));
    let planes = [
        Plane::select(io, io[MASTER + 2]),
        Plane::select(io, io[MASTER + 2] >> 4),
        Plane::select(io, io[MASTER + 3]),
    ];
    for (y, pair) in screen.chunks_exact_mut(WIDTH * 2).enumerate() {
        let mut sprites = [0u16; DOTS];
        if io[MASTER] & 0x20 != 0 {
            sprite_line(io, ram, y, &mut sprites);
        }
        let (first, second) = pair.split_at_mut(WIDTH);
        for (x, &sprite) in sprites.iter().enumerate() {
            let mut color = if sprite == 0 {
                bg
            } else {
                colors[sprite as usize & 1023]
            };
            let depth = if sprite == 0 {
                3
            } else {
                (sprite >> 10) as usize
            };
            for layer in &planes[..depth] {
                let index = layer.dot(io, ram, x, y);
                if index != 0 {
                    color = colors[index];
                    break;
                }
            }
            first[2 * x] = color;
            first[2 * x + 1] = color;
        }
        second.copy_from_slice(first);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Vec<u8>, Vec<u32>) {
        (vec![0; 65536], vec![0xff00ff00; WIDTH * HEIGHT])
    }

    #[test]
    fn palette_nibbles_and_glyph_direction() {
        let (mut io, mut pixels) = fixture();
        io[MASTER] = 1;
        io[CHARS + 81] = b'A';
        io[COLORS + 81] = 0x5c;
        io[FONT + 8 * b'A' as usize + 7] = 0x42;
        io[FOREGROUND_LUT + 20..FOREGROUND_LUT + 24].copy_from_slice(&[1, 2, 3, 4]);
        io[BACKGROUND_LUT + 48..BACKGROUND_LUT + 52].copy_from_slice(&[5, 6, 7, 8]);
        render(&io, &[], 0, &mut pixels);
        let start = WIDTH * 15 + 8;
        assert_eq!(&pixels[start..start + 3], &[0x070605, 0x030201, 0x070605]);
        assert_eq!(pixels[start - WIDTH + 1], 0x070605);
        assert_eq!(pixels[start + 6], 0x030201);
        assert!(pixels.iter().all(|&p| p <= 0xffffff));
    }

    #[test]
    fn all_text_modes_use_the_selected_font_and_stride() {
        let (mut io, mut pixels) = fixture();
        io[MASTER] = 1;
        io[FOREGROUND_LUT] = 123;
        io[FONT + 2048 + 8] = 0x80;
        for mode in 0..8 {
            let width = if mode & 2 != 0 { 16 } else { 8 };
            let height = if mode & 4 != 0 { 16 } else { 8 };
            let margin = if mode & 1 != 0 { 40 } else { 0 };
            io[MODE] = mode | 0x20;
            io[CHARS..COLORS].fill(0);
            io[CHARS + WIDTH / width + 1] = 1;
            render(&io, &[], 0, &mut pixels);
            let start = (margin + height) * WIDTH + width;
            assert_eq!(pixels[start], 123);
            assert_eq!(pixels[start + 1], if width == 16 { 123 } else { 0 });
            assert_eq!(pixels[start + WIDTH], if height == 16 { 123 } else { 0 });
            assert_eq!(
                pixels.iter().filter(|&&p| p == 123).count(),
                width * height / 64
            );
        }
    }

    #[test]
    fn cursor_replaces_only_the_target_glyph_and_obeys_flash_disable() {
        let (mut io, mut pixels) = fixture();
        io[MASTER] = 1;
        io[CURSOR] = 1;
        io[CURSOR + 2] = 7;
        io[CURSOR + 4] = 5;
        io[CURSOR + 6] = 2;
        io[FONT + 7 * 8] = 0x01;
        io[COLORS + 165] = 0x70;
        io[FOREGROUND_LUT + 7 * 4] = 0x81;
        let last = 16 * WIDTH + 47;
        render(&io, &[], 0, &mut pixels);
        assert_eq!(pixels[last], 0x81);
        assert_eq!(pixels[last - 7], 0);
        render(&io, &[], 30, &mut pixels);
        assert_eq!(pixels[last], 0);
        io[CURSOR] |= 8;
        render(&io, &[], 30, &mut pixels);
        assert_eq!(pixels[last], 0x81);
        io[CURSOR + 5] = 1;
        render(&io, &[], 0, &mut pixels);
        assert_eq!(pixels[last], 0);
    }

    #[test]
    fn border_shifts_text_but_preserves_stride_and_clips_last_cell() {
        let (mut io, mut pixels) = fixture();
        io[MASTER] = 1;
        io[BORDER] = 1;
        io[BORDER + 1] = 13;
        io[BORDER + 4] = 5;
        io[BORDER + 5] = 3;
        io[FONT + 8] = 0x80;
        io[CHARS + 80] = 1;
        io[FOREGROUND_LUT] = 27;
        render(&io, &[], 0, &mut pixels);
        let row = 11 * WIDTH;
        assert_eq!(pixels[row + 4], 13);
        assert_eq!(pixels[row + 5], 27);
        assert_eq!(pixels[row + WIDTH - 5], 13);
        assert_eq!(pixels[row + WIDTH - 6], 0);
        assert_eq!(pixels[WIDTH * HEIGHT - WIDTH], 13);
    }

    #[test]
    fn blanking_and_gamma_transform_all_channels() {
        let (mut io, mut pixels) = fixture();
        io[MASTER] = 0x44;
        io[BACKGROUND..BACKGROUND + 3].copy_from_slice(&[3, 5, 7]);
        io[3] = 9;
        io[0x405] = 10;
        io[0x807] = 11;
        render(&io, &[], 0, &mut pixels);
        assert!(pixels.iter().all(|&p| p == 0x0b0a09));
        io[MODE] = 8;
        render(&io, &[], 0, &mut pixels);
        assert!(pixels.iter().all(|&p| p == 0));
    }

    #[test]
    fn bitmap_layers_and_text_overlay_respect_transparency() {
        let (mut io, mut pixels) = fixture();
        let mut ram = vec![0; 0x20000];
        io[MASTER] = 0x0f;
        io[MASTER + 2] = 0x10;
        io[MASTER + 3] = 2;
        io[BM] = 1;
        io[BM + 8] = 3;
        io[BM + 11] = 1;
        io[GRAPHICS_LUT + 4] = 4;
        io[GRAPHICS_LUT + 1024 + 8] = 5;
        io[FOREGROUND_LUT] = 6;
        io[BACKGROUND_LUT + 4] = 7;
        io[COLORS] = 1;
        io[FONT] = 0x80;
        ram[0] = 1;
        ram[0x10000..0x10002].fill(2);
        render(&io, &ram, 0, &mut pixels);
        assert_eq!(&pixels[..4], &[6, 4, 5, 5]);
        assert_eq!(&pixels[WIDTH..WIDTH + 4], &[4, 4, 5, 5]);
        io[MODE] = 0x10;
        render(&io, &ram, 0, &mut pixels);
        assert_eq!(&pixels[..4], &[6, 7, 7, 7]);
        io[COLORS] = 0;
        render(&io, &ram, 0, &mut pixels);
        assert_eq!(&pixels[..4], &[6, 4, 5, 5]);
    }

    #[test]
    fn sprite_number_wins_before_depth_and_zero_reveals_the_next_sprite() {
        let (mut io, mut pixels) = fixture();
        let mut ram = vec![0; 1024];
        io[MASTER] = 0x2c;
        io[MASTER + 2] = 0x70;
        io[MASTER + 3] = 7;
        io[BM] = 1;
        for i in 1..=3 {
            io[GRAPHICS_LUT + 4 * i] = i as u8;
        }
        for slot in [0, 63] {
            let s = SPRITE + 8 * slot;
            io[s] = 0x61;
            io[s + 1] = if slot == 0 { 32 } else { 64 };
            io[s + 4] = 31;
            io[s + 6] = 31;
        }
        // Each sprite is clipped by one pixel at the top and left.
        ram[..3].fill(1);
        ram[64 + 9..64 + 12].fill(2);
        ram[32 + 9] = 3;
        io[SPRITE] |= 8;
        render(&io, &ram, 0, &mut pixels);
        assert_eq!(&pixels[..4], &[1, 1, 2, 2]);
        io[SPRITE] &= !8;
        render(&io, &ram, 0, &mut pixels);
        assert_eq!(&pixels[..4], &[3, 3, 2, 2]);
    }

    #[test]
    fn fine_scroll_and_both_tile_set_layouts() {
        let (mut io, mut pixels) = fixture();
        let mut ram = vec![0; 4096];
        io[MASTER] = 0x14;
        io[MASTER + 2] = 4;
        io[MAP] = 0x11;
        io[MAP + 4] = 2;
        io[MAP + 6] = 1;
        io[MAP + 8] = 0x13; // One 8-pixel tile plus a pixel
        io[MAP + 10] = 4;
        io[SET + 4 + 1] = 1;
        ram[2] = 17;
        ram[3] = 0x11; // Tile set 1, palette 2
        io[GRAPHICS_LUT + 2048 + 4] = 91;
        io[GRAPHICS_LUT + 2048 + 8] = 92;
        ram[256 + 17 * 64 + 2 * 8 + 1] = 1;
        ram[256 + 10 * 128 + 8 + 1] = 2;
        render(&io, &ram, 0, &mut pixels);
        assert_eq!(&pixels[..3], &[91, 91, 0]);
        io[SET + 4 + 3] = 8;
        render(&io, &ram, 0, &mut pixels);
        assert_eq!(&pixels[..3], &[92, 92, 0]);
    }
}
