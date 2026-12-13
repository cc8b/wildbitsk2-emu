//! Native K2 test runner. Boot the MMU firmware, or give a bare-metal
//! PGZ program control of bank zero without an installed OS.
mod audio;
mod board;
mod keyboard;
mod pgz;
mod sd;
mod time;
mod video;

use board::Board;
use m65c816::Cpu;
use minifb::{Key, KeyRepeat, ScaleMode, Window, WindowOptions};
use std::{
    env, fs,
    io::BufWriter,
    path::{Path, PathBuf},
    process::ExitCode,
};
use video::{HEIGHT, WIDTH};

const HELP: &str = "k2emu [PROGRAM.pgz] [--flash FILE] [--font FILE] [--sd IMAGE]
       [--frames N] [--text] [--png FILE] [--expect TEXT] [--check-basic]

Boot the Wildbits K2 MMU firmware, or cold-load a standalone PGZ.
--flash FILE    Boot a local 512 KiB MMU flash image
--font FILE     Use a local 2 KiB 8x8 text font
--frames N      Run headless and stop after N screen refreshes
--text          Print the final text plane
--png FILE      Save the final screen
--expect TEXT   Check a substring of the text plane
--check-basic   Boot, type PRINT 1234 via PS/2 and check the output
--sd IMAGE      Mount a private in-memory copy of a raw SD card
K2EMU_FIRMWARE sets the directory for the default flash and font files.
Close the window to exit. Keyboard events go to the emulated K2.";

#[derive(Default)]
struct Options {
    program: Option<PathBuf>,
    flash: Option<PathBuf>,
    font: Option<PathBuf>,
    sd: Option<PathBuf>,
    frames: Option<u64>,
    png: Option<PathBuf>,
    expect: Option<String>,
    text: bool,
    check_basic: bool,
}

fn options() -> Result<Options, String> {
    let mut args = env::args().skip(1);
    let mut opt = Options::default();
    while let Some(arg) = args.next() {
        let mut next = || args.next().ok_or_else(|| format!("{arg} requires a value"));
        match arg.as_str() {
            "--flash" => opt.flash = Some(next()?.into()),
            "--font" => opt.font = Some(next()?.into()),
            "--sd" => opt.sd = Some(next()?.into()),
            "--png" => opt.png = Some(next()?.into()),
            "--frames" => opt.frames = Some(next()?.parse().map_err(|_| "invalid frame count")?),
            "--text" => opt.text = true,
            "--expect" => opt.expect = Some(next()?),
            "--check-basic" => opt.check_basic = true,
            _ if !arg.starts_with('-') && opt.program.is_none() => opt.program = Some(arg.into()),
            _ => return Err(format!("unexpected argument {arg}")),
        }
    }
    if opt.program.is_some() && (opt.flash.is_some() || opt.check_basic) {
        return Err("PGZ cold load and firmware boot are separate modes".into());
    }
    Ok(opt)
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn boot(opt: &Options) -> Result<(Board, Cpu), String> {
    let dir = env::var_os("K2EMU_FIRMWARE")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("build/firmware"));
    let (flash, font) = if opt.program.is_some() {
        (
            Vec::new(),
            opt.font
                .as_deref()
                .map(read)
                .transpose()?
                .unwrap_or_default(),
        )
    } else {
        let flash = opt.flash.clone().unwrap_or_else(|| dir.join("flash2.bin"));
        let font = opt
            .font
            .clone()
            .unwrap_or_else(|| dir.join("f256jr_std-charset.fnt"));
        let load = |path: &Path, size: usize| -> Result<Vec<u8>, String> {
            let data = read(path)
                .map_err(|e| format!("{e}\nUse make firmware or specify --flash and --font."))?;
            if data.len() != size {
                return Err(format!(
                    "{}: expected {size} bytes, got {}",
                    path.display(),
                    data.len()
                ));
            }
            Ok(data)
        };
        (load(&flash, 524288)?, load(&font, 2048)?)
    };
    let mut board = Board::new(flash, &font)?;
    if let Some(path) = &opt.sd {
        let data = read(path)?;
        if data.is_empty() || data.len() % 512 != 0 {
            return Err("expected a whole number of 512-byte SD sectors".into());
        }
        board.card = sd::SdCard::new(data);
    }
    let mut cpu = Cpu::new();
    cpu.reset(&mut board);
    if let Some(path) = &opt.program {
        pgz::load(&mut board, &mut cpu, &read(path)?)?;
    }
    Ok((board, cpu))
}

fn screen(board: &Board) -> String {
    let mode = board.io[0x1001];
    let columns = if mode & 2 != 0 { 40 } else { 80 };
    let rows = (if mode & 1 != 0 { 50 } else { 60 }) >> ((mode >> 2) & 1);
    let mut text = String::new();
    for row in board.io[0x4000..0x4000 + columns * rows].chunks_exact(columns) {
        let line: String = row
            .iter()
            .map(|&c| {
                if (32..127).contains(&c) {
                    c as char
                } else {
                    ' '
                }
            })
            .collect();
        text.push_str(line.trim_end());
        text.push('\n');
    }
    text.trim_end().to_string()
}

fn screenshot(path: &Path, pixels: &[u32]) -> Result<(), String> {
    let file = fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(BufWriter::new(file), WIDTH as u32, HEIGHT as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut png = enc.write_header().map_err(|e| e.to_string())?;
    let mut rgb = Vec::with_capacity(3 * pixels.len());
    for color in pixels {
        rgb.extend_from_slice(&color.to_be_bytes()[1..]);
    }
    png.write_image_data(&rgb).map_err(|e| e.to_string())?;
    png.finish().map_err(|e| e.to_string())
}

/// Test the keyboard via guest-visible events, with no writes into BASIC's buffers.
fn check_basic(board: &mut Board, cpu: &mut Cpu) -> Result<(), String> {
    for _ in 0..150 {
        board.frame(cpu);
    }
    if !screen(board).contains("SuperBASIC") {
        return Err("firmware did not reach SuperBASIC".into());
    }
    for key in [
        Key::P,
        Key::R,
        Key::I,
        Key::N,
        Key::T,
        Key::Space,
        Key::Key1,
        Key::Key2,
        Key::Key3,
        Key::Key4,
        Key::Enter,
    ] {
        for pressed in [true, false] {
            board.keyboard.key(key, pressed);
            for _ in 0..3 {
                board.frame(cpu);
            }
        }
    }
    for _ in 0..20 {
        board.frame(cpu);
    }
    let text = screen(board);
    if !text.lines().any(|s| s.trim() == "1234") {
        return Err(format!(
            "BASIC did not print the expected result. Screen follows\n{text}"
        ));
    }
    println!("K2 firmware and keyboard passed. BASIC printed 1234.");
    Ok(())
}

fn play(board: &mut Board, cpu: &mut Cpu, pixels: &mut [u32]) -> Result<(), String> {
    let mut window = Window::new(
        "Wildbits K2  |  65816 MMU",
        WIDTH,
        HEIGHT,
        WindowOptions {
            resize: true,
            scale_mode: ScaleMode::AspectRatioStretch,
            ..WindowOptions::default()
        },
    )
    .map_err(|e| e.to_string())?;
    if let Err(error) = board.audio.start() {
        eprintln!("Playing without sound ({error})");
    }
    let mut rate = 0;
    while window.is_open() {
        let hz = if board.io[0x1001] & 1 != 0 { 70 } else { 60 };
        if rate != hz {
            window.set_target_fps(hz);
            rate = hz;
        }
        for key in window.get_keys_pressed(KeyRepeat::No) {
            board.keyboard.key(key, true);
        }
        for key in window.get_keys_released() {
            board.keyboard.key(key, false);
        }
        board.frame(cpu);
        video::render(&board.io, &board.ram, board.frames, pixels);
        window
            .update_with_buffer(pixels, WIDTH, HEIGHT)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let opt = options()?;
    let (mut board, mut cpu) = boot(&opt)?;
    let mut pixels = vec![0u32; WIDTH * HEIGHT];
    if opt.check_basic {
        check_basic(&mut board, &mut cpu)?;
    }
    if opt.frames.is_some() || opt.check_basic {
        for _ in 0..opt.frames.unwrap_or(0) {
            board.frame(&mut cpu);
        }
        video::render(&board.io, &board.ram, board.frames, &mut pixels);
        println!(
            "K2: {} frames, {} cycles, PC=${:06X}",
            board.frames,
            cpu.cycles,
            cpu.regs.pc24()
        );
    } else {
        play(&mut board, &mut cpu, &mut pixels)?;
    }
    if opt.text {
        println!("{}", screen(&board));
    }
    if let Some(path) = &opt.png {
        screenshot(path, &pixels)?;
    }
    if let Some(expected) = &opt.expect {
        if !screen(&board).contains(expected) {
            return Err(format!("missing screen text {expected:?}"));
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    if env::args().skip(1).any(|s| s == "--help" || s == "-h") {
        println!("{HELP}");
        return ExitCode::SUCCESS;
    }
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("k2emu: {e}");
            ExitCode::FAILURE
        }
    }
}
