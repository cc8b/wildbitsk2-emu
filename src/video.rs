//! Frame-at-a-time K2 video in the F256-compatible register layout.
//! Register reference, chapters 3–7 of the F256 programming manual:
//! https://github.com/pweingar/C256jrManual/blob/main/tex/f256jr_ref.pdf
//! Addresses below are offsets in the board's linear I/O pages.
use crate::board::Fpga;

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

fn flash_phase(mode: u8, selector: u8, frame: u64) -> bool {
    let refresh = if mode & 1 == 0 { 60 } else { 70 };
    let rate = [1, 2, 4, 5][(selector & 3) as usize];
    (frame % refresh) * rate % refresh < refresh / 2
}

fn cursor_visible(mode: u8, control: u8, frame: u64) -> bool {
    control & 1 != 0 && (control & 8 != 0 || flash_phase(mode, control >> 1, frame))
}

const MEM_TEXT: usize = 0x1300;
// I/O page 4 holds FG0, FG1, BG0 and BG1 at $C000, $C400, $C800 and $CC00.
const LUT_BYTES: usize = 256 * 4;
const MEM_FG: usize = 0x8000;
const MEM_BG: usize = MEM_FG + 2 * LUT_BYTES;
const MEM_FONT: usize = 0xa000;

fn memory_text_height(fpga: Fpga, io: &[u8]) -> Option<usize> {
    (fpga == Fpga::Core2x && io[MODE] & 0x40 != 0 && io[MEM_TEXT] & 1 != 0)
        .then_some(if io[MEM_TEXT] & 2 != 0 { 16 } else { 8 })
}

// --text and --expect follow the active character plane, including
// a hardware scroll that advances the text base by whole cells.
pub fn text_plane(fpga: Fpga, io: &[u8], ram: &[u8]) -> String {
    let mode = io[MODE];
    let columns = if mode & 2 == 0 { 80 } else { 40 };
    let lines = if mode & 1 == 0 { HEIGHT } else { 400 };
    let height = memory_text_height(fpga, io);
    let rows = (lines / height.unwrap_or(8)) >> ((mode >> 2) & 1);
    let start = address(io, MEM_TEXT + 4) & !1;
    let mut text = String::new();
    for y in 0..rows {
        let mut line = String::with_capacity(columns);
        for x in 0..columns {
            let n = y * columns + x;
            let c = if height.is_some() {
                fetch(ram, start + 2 * n)
            } else {
                io[CHARS + n]
            };
            line.push(if (32..127).contains(&c) {
                c as char
            } else {
                ' '
            });
        }
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text.truncate(text.trim_end().len());
    text
}

fn draw_memory_text(
    io: &[u8],
    ram: &[u8],
    frame: u64,
    screen: &mut [u32],
    left: usize,
    top: usize,
    height: usize,
) {
    let mode = io[MODE];
    let x_scale = 1 + usize::from(mode & 2 != 0);
    let y_scale = 1 + usize::from(mode & 4 != 0);
    let columns = WIDTH / (8 * x_scale);
    let chars = address(io, MEM_TEXT + 4) & !1;
    let colors = address(io, MEM_TEXT + 8) & !1;
    let ctrl = io[MEM_TEXT + 1];
    let cursor = cursor_visible(mode, ctrl, frame);
    let cx = io[MEM_TEXT + 2] as usize;
    let cy = io[MEM_TEXT + 3] as usize;
    let cursor_height = if ctrl & 0x40 != 0 { 16 } else { 8 };
    let cursor_ink = rgb(io, MEM_TEXT + 13);
    let visible = flash_phase(mode, ctrl >> 4, frame);
    let overlay = io[MASTER] & 2 != 0;
    for (y, row) in screen.chunks_exact_mut(WIDTH).skip(top).enumerate() {
        let scan = y / y_scale;
        let first = (scan / height) * columns;
        let glyph_row = scan % height;
        let mask = if cursor && scan / cursor_height == cy {
            io[MEM_TEXT + 16 + scan % cursor_height]
        } else {
            0
        };
        for (x, cell) in row[left..].chunks_mut(8 * x_scale).enumerate() {
            let offset = (first + x) * 2;
            let code = fetch(ram, chars + offset) as usize;
            let attr = fetch(ram, chars + offset + 1) as usize;
            let bank = attr & if height == 16 { 2 } else { 3 };
            let mut bits = io[MEM_FONT + bank * 2048 + code * height + glyph_row];
            if attr & 16 != 0 {
                bits = !bits;
            }
            if attr & 32 != 0 && !visible {
                bits = 0;
            }
            let fg = fetch(ram, colors + offset + 1) as usize;
            let bg = fetch(ram, colors + offset) as usize;
            let ink = rgb(io, MEM_FG + ((attr >> 2) & 1) * LUT_BYTES + fg * 4);
            let paper = rgb(io, MEM_BG + ((attr >> 3) & 1) * LUT_BYTES + bg * 4);
            let opaque = !overlay || bg != 0 || mode & 0x80 != 0;
            for (bit, dot) in cell.chunks_mut(x_scale).enumerate() {
                let flag = 0x80 >> bit;
                if x == cx && mask & flag != 0 {
                    dot.fill(cursor_ink);
                } else if bits & flag != 0 {
                    dot.fill(ink);
                } else if opaque {
                    dot.fill(paper);
                }
            }
        }
    }
}

fn text(io: &[u8], frame: u64, screen: &mut [u32], left: usize, top: usize) {
    let mode = io[MODE];
    let x_scale = 1 + usize::from(mode & 2 != 0);
    let y_scale = 1 + usize::from(mode & 4 != 0);
    let columns = WIDTH / (8 * x_scale);
    let font = FONT + if mode & 0x20 != 0 { 2048 } else { 0 };
    let cursor_x = word(io, CURSOR + 4);
    let cursor_y = word(io, CURSOR + 6);
    let cursor = cursor_visible(mode, io[CURSOR], frame);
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

/// The host preview only replaces pure 60 Hz graphics. Respect Core2x
/// blanking and leave both kinds of text overlay on their normal scanout.
pub fn portrait_graphics(fpga: Fpga, io: &[u8]) -> bool {
    fpga == Fpga::Core2x
        && io[MODE] & 9 == 0
        && io[MASTER] & 0x85 == 4
        && memory_text_height(fpga, io).is_none()
}

/// Draw a 640 × 480 image in 0x00RRGGBB. Center the 70 Hz, 400-line
/// mode between two black bars. The caller owns the frame buffer.
pub fn render(fpga: Fpga, io: &[u8], ram: &[u8], frame: u64, pixels: &mut [u32]) {
    let pixels = &mut pixels[..WIDTH * HEIGHT];
    let mode = io[MODE];
    let master = io[MASTER];
    if mode & 8 != 0 || (fpga == Fpga::Core2x && master & 0x80 != 0) {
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
        graphics(fpga, io, ram, screen, false);
    } else {
        screen.fill(0);
    }
    if let Some(height) = memory_text_height(fpga, io) {
        draw_memory_text(io, ram, frame, screen, left, top, height);
    } else if master & 1 != 0 {
        text(io, frame, screen, left, top);
    }

    if io[BORDER] & 1 != 0 {
        // $D004 bits 6..4 move the clipping window, not the text
        // origin. A narrow right border can scroll completely off screen.
        let scroll = usize::from((io[BORDER] >> 4) & 7);
        let right = WIDTH - left.saturating_sub(scroll);
        let color = rgb(io, BORDER + 1);
        for (y, row) in screen.chunks_exact_mut(WIDTH).enumerate() {
            if y < top || y >= lines - top {
                row.fill(color);
            } else {
                row[..left + scroll].fill(color);
                row[right..].fill(color);
            }
        }
    }
}

const GRAPHICS_LUT: usize = 0x3000;
const BM: usize = 0x1100;
const MAP: usize = 0x1200;
const SET: usize = 0x1280;
pub const SPRITE: usize = 0x1900;
pub const SPRITE_BYTES: usize = 64 * 8;
// The second sprite file has no linear I/O address. Store it beyond
// the mapped pages so $DB00 and the following devices remain independent.
pub const UPPER_SPRITES: usize = 0x10000;
pub const IO_BYTES: usize = UPPER_SPRITES + SPRITE_BYTES;
pub const LINE_MASTER: usize = 0x100a;
const DOTS: usize = WIDTH / 2;

pub fn address(io: &[u8], offset: usize) -> usize {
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
    fn dot(&self, io: &[u8], ram: &[u8], x: usize, y: usize, pitch: usize) -> usize {
        let (palette, position) = match *self {
            Self::Off => return 0,
            Self::Bitmap { base, palette } => (palette, base + y * pitch + x),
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
fn sprite_line(fpga: Fpga, io: &[u8], ram: &[u8], y: usize, line: &mut [u16]) {
    // On Core2x the line engine borrows the second sprite engine's
    // time. SPR_SEL only controls CPU access to the register window.
    if fpga == Fpga::Core2x && io[LINE_MASTER] & 1 == 0 {
        sprite_bank(fpga, io, ram, UPPER_SPRITES, y, line);
    }
    sprite_bank(fpga, io, ram, SPRITE, y, line);
}

fn sprite_bank(fpga: Fpga, io: &[u8], ram: &[u8], bank: usize, y: usize, line: &mut [u16]) {
    // In the original core the entire word is a position.
    let flip = if fpga == Fpga::Core2x { 0x8000 } else { 0 };
    for slot in (0..64).rev() {
        let r = bank + slot * 8;
        let control = io[r];
        if control & 1 == 0 {
            continue;
        }
        let size = 32 - ((control >> 5) & 3) as usize * 8;
        let ypos = word(io, r + 6);
        let top = ypos & !flip;
        if !(top..top + size).contains(&(y + 32)) {
            continue;
        }
        let xpos = word(io, r + 4);
        let left = xpos & !flip;
        let v = y + 32 - top;
        let row = if ypos & flip == 0 { v } else { size - 1 - v };
        let base = address(io, r + 1) + row * size;
        // Bits 11..10 store depth, 9..8 select a graphics palette.
        let tag = u16::from((control >> 1) & 15) << 8;
        for x in left.max(32)..(left + size).min(line.len() + 32) {
            let u = x - left;
            let col = if xpos & flip == 0 { u } else { size - 1 - u };
            let color = fetch(ram, base + col);
            if color != 0 {
                line[x - 32] = tag | u16::from(color);
            }
        }
    }
}

pub fn graphics(fpga: Fpga, io: &[u8], ram: &[u8], screen: &mut [u32], portrait: bool) {
    let bg = rgb(io, BACKGROUND);
    let colors: [u32; 1024] = std::array::from_fn(|i| rgb(io, GRAPHICS_LUT + i * 4));
    let planes = [
        Plane::select(io, io[MASTER + 2]),
        Plane::select(io, io[MASTER + 2] >> 4),
        Plane::select(io, io[MASTER + 3]),
    ];
    let (pitch, rows, margin) = if portrait {
        (240, 320, (WIDTH - 360) / 2)
    } else {
        (DOTS, screen.len() / (WIDTH * 2), 0)
    };
    let mut lines = screen.chunks_exact_mut(WIDTH);
    for y in 0..rows {
        let mut sprites = [0u16; DOTS];
        if io[MASTER] & 0x20 != 0 {
            sprite_line(fpga, io, ram, y, &mut sprites[..pitch]);
        }
        let first = lines.next().unwrap();
        first[..margin].fill(0);
        first[WIDTH - margin..].fill(0);
        let mut dst = margin;
        for (x, &sprite) in sprites[..pitch].iter().enumerate() {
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
                let index = layer.dot(io, ram, x, y, pitch);
                if index != 0 {
                    color = colors[index];
                    break;
                }
            }
            // Compose first, then repeat the first dot and line of each
            // pair twice and the second once in the 3:2 portrait raster.
            first[dst] = color;
            dst += 1;
            if !portrait || x % 2 == 0 {
                first[dst] = color;
                dst += 1;
            }
        }
        if !portrait || y % 2 == 0 {
            lines.next().unwrap().copy_from_slice(first);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Vec<u8>, Vec<u32>) {
        (vec![0; IO_BYTES], vec![0xff00ff00; WIDTH * HEIGHT])
    }

    #[test]
    fn portrait_reads_240_bytes_per_row_and_repeats_the_first_dot_of_each_pair() {
        let (mut io, mut pixels) = fixture();
        io[MASTER] = 0x0c;
        io[BM] = 1;
        for i in 1..=251 {
            io[GRAPHICS_LUT + 4 * i] = i as u8;
        }
        let ram: Vec<u8> = (0..240 * 320).map(|i| (1 + i % 251) as u8).collect();
        graphics(Fpga::Core2x, &io, &ram, &mut pixels, true);
        for (y, row) in pixels.chunks_exact(WIDTH).enumerate() {
            for (x, &actual) in row.iter().enumerate() {
                let expected = if (140..500).contains(&x) {
                    ram[(y * 2 / 3) * 240 + (x - 140) * 2 / 3] as u32
                } else {
                    0
                };
                assert_eq!(actual, expected, "at {x},{y}");
            }
        }
    }

    #[test]
    fn portrait_composes_tiles_bitmap_and_clipped_sprites_on_the_last_row() {
        let (mut io, mut pixels) = fixture();
        let mut ram = vec![0; 0x20000];
        io[MASTER] = 0x3c;
        io[MASTER + 2] = 4; // tile map 0 in front of bitmap 0
        io[MAP] = 0x11;
        io[MAP + 3] = 1;
        io[MAP + 4] = 30;
        io[MAP + 6] = 40;
        io[SET + 1] = 0x20;
        io[SET + 2] = 1;
        io[BM] = 1;
        ram[240 * 320 - 3..240 * 320].fill(1);
        ram[0x12000 + 7 * 8 + 6] = 2;
        let s = UPPER_SPRITES;
        io[s..s + 8].copy_from_slice(&[0x61, 0, 0x40, 1, 15, 1, 95, 1]);
        ram[0x14000..0x14040].fill(3);
        for i in 1..=3 {
            io[GRAPHICS_LUT + 4 * i] = i as u8;
        }
        graphics(Fpga::Core2x, &io, &ram, &mut pixels, true);
        let row = &pixels[479 * WIDTH..];
        assert_eq!(&row[496..501], &[1, 2, 2, 3, 0]);
        assert_eq!(pixels.iter().filter(|&&p| p == 3).count(), 1);
    }

    #[test]
    fn portrait_only_applies_to_unblanked_core2x_graphics_at_60_hz() {
        let (mut io, _) = fixture();
        io[MASTER] = 4;
        assert!(portrait_graphics(Fpga::Core2x, &io));
        assert!(!portrait_graphics(Fpga::Core1x, &io));
        for (master, mode) in [(1, 0), (7, 0), (4, 1), (4, 8), (0x84, 0), (4, 0x40)] {
            io[MASTER] = master;
            io[MODE] = mode;
            io[MEM_TEXT] = 1;
            assert!(!portrait_graphics(Fpga::Core2x, &io));
        }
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
        render(Fpga::Core2x, &io, &[], 0, &mut pixels);
        let start = WIDTH * 15 + 8;
        assert_eq!(&pixels[start..start + 3], &[0x070605, 0x030201, 0x070605]);
        assert_eq!(pixels[start - WIDTH + 1], 0x070605);
        assert_eq!(pixels[start + 6], 0x030201);
        assert!(pixels.iter().all(|&p| p <= 0xffffff));
    }

    #[test]
    fn memory_text_handles_two_planes_fonts_attributes_and_scroll() {
        let (mut io, mut screen) = fixture();
        let mut ram = vec![0; 2 << 20];
        io[MASTER] = 1;
        io[MODE] = 0x40;
        io[MEM_TEXT] = 1;
        io[MEM_TEXT + 4..MEM_TEXT + 7].copy_from_slice(&[0xff, 0xff, 0x1f]);
        io[MEM_TEXT + 8..MEM_TEXT + 11].copy_from_slice(&[1, 0, 0x11]);
        io[CHARS] = b'Z';
        ram[0x1ffffe] = b'A';
        ram[0x1fffff] = 3;
        ram[..4].copy_from_slice(&[b'B', 0x1c, b'C', 0x20]);
        ram[158] = b'D';
        ram[0x110000..0x110006].copy_from_slice(&[18, 250, 18, 250, 18, 250]);
        io[MEM_FONT + 3 * 2048 + 65 * 8] = 0x80;
        io[MEM_FONT + 66 * 8] = 0x80;
        io[MEM_FONT + 67 * 8] = 0x80;
        io[MEM_FG + 250 * 4] = 9;
        io[MEM_BG + 18 * 4] = 3;
        io[0x8400 + 250 * 4] = 7;
        io[0x8c00 + 18 * 4] = 2;
        assert_eq!(text_plane(Fpga::Core1x, &io, &ram), "Z");
        render(Fpga::Core1x, &io, &ram, 0, &mut screen);
        assert_eq!(&screen[..2], &[0, 0]);
        assert_eq!(text_plane(Fpga::Core2x, &io, &ram), "ABC\nD");
        render(Fpga::Core2x, &io, &ram, 0, &mut screen);
        assert_eq!(
            [screen[0], screen[1], screen[8], screen[9], screen[16]],
            [9, 3, 2, 7, 9]
        );
        render(Fpga::Core2x, &io, &ram, 30, &mut screen);
        assert_eq!(screen[16], 3);
        io[MEM_TEXT + 1] = 0x10;
        render(Fpga::Core2x, &io, &ram, 30, &mut screen);
        assert_eq!(screen[16], 9);
        io[MEM_TEXT] = 0;
        assert_eq!(text_plane(Fpga::Core2x, &io, &ram), "Z");
    }

    #[test]
    fn tall_memory_text_cursor_doubling_and_bitmap_overlay() {
        let (mut io, mut screen) = fixture();
        let mut ram = vec![0; 16384];
        io[MASTER] = 0x0e;
        io[MODE] = 0x46;
        io[MEM_TEXT] = 3;
        io[MEM_TEXT + 1] = 0x41;
        io[MEM_TEXT + 9] = 0x10;
        io[MEM_TEXT + 13] = 6;
        io[MEM_TEXT + 31] = 0x20;
        io[BACKGROUND] = 4;
        io[MEM_FG + 4] = 3;
        io[MEM_BG] = 8;
        io[MEM_FONT + 4096 + 65 * 16 + 15] = 0x40;
        ram[0..2].copy_from_slice(&[65, 3]);
        ram[80] = 66;
        ram[4097] = 1;
        assert_eq!(text_plane(Fpga::Core2x, &io, &ram), "A\nB");
        let last = 31 * WIDTH;
        render(Fpga::Core2x, &io, &ram, 0, &mut screen);
        assert_eq!(&screen[last..last + 6], &[4, 4, 3, 3, 6, 6]);
        io[MODE] |= 0x80;
        render(Fpga::Core2x, &io, &ram, 30, &mut screen);
        assert_eq!(&screen[last..last + 6], &[8, 8, 3, 3, 8, 8]);
        io[MEM_TEXT + 1] |= 8;
        render(Fpga::Core2x, &io, &ram, 30, &mut screen);
        assert_eq!(screen[last + 4], 6);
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
            render(Fpga::Core2x, &io, &[], 0, &mut pixels);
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
        render(Fpga::Core2x, &io, &[], 0, &mut pixels);
        assert_eq!(pixels[last], 0x81);
        assert_eq!(pixels[last - 7], 0);
        render(Fpga::Core2x, &io, &[], 30, &mut pixels);
        assert_eq!(pixels[last], 0);
        io[CURSOR] |= 8;
        render(Fpga::Core2x, &io, &[], 30, &mut pixels);
        assert_eq!(pixels[last], 0x81);
        io[CURSOR + 5] = 1;
        render(Fpga::Core2x, &io, &[], 0, &mut pixels);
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
        render(Fpga::Core2x, &io, &[], 0, &mut pixels);
        let row = 11 * WIDTH;
        assert_eq!(pixels[row + 4], 13);
        assert_eq!(pixels[row + 5], 27);
        assert_eq!(pixels[row + WIDTH - 5], 13);
        assert_eq!(pixels[row + WIDTH - 6], 0);
        assert_eq!(pixels[WIDTH * HEIGHT - WIDTH], 13);
    }

    #[test]
    fn horizontal_border_scroll_moves_the_clip_window_over_text() {
        let (mut io, mut pixels) = fixture();
        io[MASTER] = 1;
        io[BORDER] = 0x31; // Five-pixel border shifted right by three.
        io[BORDER + 1] = 13;
        io[BORDER + 4] = 5;
        io[CHARS] = 1;
        io[FONT + 8] = 0x10;
        io[FOREGROUND_LUT] = 27;
        for fpga in [Fpga::Core1x, Fpga::Core2x] {
            render(fpga, &io, &[], 0, &mut pixels);
            assert_eq!(&pixels[7..10], &[13, 27, 0]);
            assert_eq!(&pixels[WIDTH - 3..WIDTH], &[0, 13, 13]);
        }
        // A shift larger than the thickness clips the right border away.
        io[BORDER] = 0x71;
        render(Fpga::Core1x, &io, &[], 0, &mut pixels);
        assert_eq!(&pixels[11..13], &[13, 0]);
        assert_eq!(pixels[WIDTH - 1], 0);
    }

    #[test]
    fn blanking_and_gamma_transform_all_channels() {
        let (mut io, mut pixels) = fixture();
        io[MASTER] = 0x44;
        io[BACKGROUND..BACKGROUND + 3].copy_from_slice(&[3, 5, 7]);
        io[3] = 9;
        io[0x405] = 10;
        io[0x807] = 11;
        render(Fpga::Core2x, &io, &[], 0, &mut pixels);
        assert!(pixels.iter().all(|&p| p == 0x0b0a09));
        io[MASTER] |= 0x80;
        render(Fpga::Core2x, &io, &[], 0, &mut pixels);
        assert!(pixels.iter().all(|&p| p == 0));
        io[MASTER] &= !0x80;
        io[MODE] = 8;
        render(Fpga::Core2x, &io, &[], 0, &mut pixels);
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
        render(Fpga::Core2x, &io, &ram, 0, &mut pixels);
        assert_eq!(&pixels[..4], &[6, 4, 5, 5]);
        assert_eq!(&pixels[WIDTH..WIDTH + 4], &[4, 4, 5, 5]);
        io[MODE] = 0x10;
        render(Fpga::Core2x, &io, &ram, 0, &mut pixels);
        assert_eq!(&pixels[..4], &[6, 7, 7, 7]);
        io[COLORS] = 0;
        render(Fpga::Core2x, &io, &ram, 0, &mut pixels);
        assert_eq!(&pixels[..4], &[6, 4, 5, 5]);
    }

    #[test]
    fn sprite_flips_use_source_coordinates_after_clipping_and_keep_priority() {
        let (mut io, mut screen) = fixture();
        let mut ram = vec![0; 2048];
        io[MASTER] = 0x24;
        for i in 1..=4 {
            io[GRAPHICS_LUT + 4 * i] = i as u8;
        }
        // Slot 127 touches the top left corner. Each flip should expose
        // the corresponding source pixel one dot inside the edge.
        let s = UPPER_SPRITES + 63 * 8;
        for n in 0..4 {
            let side = 32 - n * 8;
            ram.fill(0);
            io[s] = 1 | ((n as u8) << 5);
            io[s + 4] = 31;
            io[s + 6] = 31;
            for flip in 0..4 {
                let u = if flip & 1 != 0 { side - 2 } else { 1 };
                let v = if flip & 2 != 0 { side - 2 } else { 1 };
                ram[v * side + u] = flip + 1;
            }
            for flip in 0..4 {
                io[s + 5] = (flip & 1) << 7;
                io[s + 7] = (flip & 2) << 6;
                render(Fpga::Core2x, &io, &ram, 0, &mut screen);
                assert_eq!(screen[0], u32::from(flip + 1));
                assert_eq!(screen[(side - 1) * 2], 0);
            }
        }
        for (reg, offset, value) in [
            (UPPER_SPRITES, 4, 3),
            (SPRITE + 63 * 8, 5, 2),
            (SPRITE, 6, 1),
        ] {
            io[reg..reg + 8].copy_from_slice(&[0x79, 0, offset, 0, 32, 0, 32, 0]);
            ram[offset as usize * 256] = value;
            render(Fpga::Core2x, &io, &ram, 0, &mut screen);
            assert_eq!(screen[0], u32::from(value));
        }
        ram[6 * 256] = 0;
        render(Fpga::Core2x, &io, &ram, 0, &mut screen);
        assert_eq!(screen[0], 2);
    }

    #[test]
    fn legacy_sprites_use_full_coordinates_and_only_the_first_bank() {
        let (mut io, mut pixels) = fixture();
        let mut ram = vec![0; 128];
        io[MASTER] = 0x24;
        io[GRAPHICS_LUT + 4] = 0xf1;
        io[GRAPHICS_LUT + 8] = 0xf2;
        ram[7] = 1;
        ram[64] = 2;
        io[SPRITE..SPRITE + 8].copy_from_slice(&[0x61, 0, 0, 0, 32, 0x80, 32, 0]);
        io[UPPER_SPRITES..UPPER_SPRITES + 8].copy_from_slice(&[0x61, 64, 0, 0, 40, 0, 32, 0]);
        render(Fpga::Core2x, &io, &ram, 0, &mut pixels);
        assert_eq!([pixels[0], pixels[16]], [0xf1, 0xf2]);
        render(Fpga::Core1x, &io, &ram, 0, &mut pixels);
        assert_eq!([pixels[0], pixels[16]], [0, 0]);
        io[SPRITE + 5] = 0;
        render(Fpga::Core1x, &io, &ram, 0, &mut pixels);
        assert_eq!(pixels[14], 0xf1);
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
        render(Fpga::Core2x, &io, &ram, 0, &mut pixels);
        assert_eq!(&pixels[..4], &[1, 1, 2, 2]);
        io[SPRITE] &= !8;
        render(Fpga::Core2x, &io, &ram, 0, &mut pixels);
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
        render(Fpga::Core2x, &io, &ram, 0, &mut pixels);
        assert_eq!(&pixels[..3], &[91, 91, 0]);
        io[SET + 4 + 3] = 8;
        render(Fpga::Core2x, &io, &ram, 0, &mut pixels);
        assert_eq!(&pixels[..3], &[92, 92, 0]);
    }
}
