//! Native K2 test runner. Boot the MMU firmware, or give a bare-metal
//! PGZ program control of bank zero without an installed OS.
mod audio;
mod board;
mod drawline;
mod floating;
mod keyboard;
mod monitor;
mod mouse;
mod pacing;
mod pgz;
mod replay;
mod sd;
mod time;
mod video;

use board::{Board, Compatibility, Fpga};
use m65c816::Cpu;
use minifb::{Key, KeyRepeat, MouseButton, MouseMode, ScaleMode, Window, WindowOptions};
use monitor::{Monitor, Rotation};
use std::{
    env, fs,
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

const HELP: &str = "k2emu [PROGRAM.pgz] [--core2x | --core1x [--cpu-2x] | --compat mame|foenijs] [--flash FILE] [--font FILE] [--sd IMAGE [--sd-out NEW]]
       [--turbo-key KEY] [--frames N] [--keys FILE] [--mouse FILE] [--text] [--png FILE] [--crop-200] [--portrait-240] [--rotate right|left]
       [--expect TEXT] [--check-basic] [--rgb-frames | --ram-frames START:LEN] [--wav FILE]

Boot the Wildbits K2 MMU firmware, or cold-load a standalone PGZ.
--flash FILE    Boot a local 512 KiB MMU flash image
--font FILE     Use a local 2 KiB 8x8 text font
--core2x        Core2x FPGA (default), 12.6 MHz, extended MMU and flat 2 MiB SRAM
--core1x        Legacy FPGA, 6.3 MHz, four separate 512 KiB SRAM windows
--cpu-2x        Run the legacy FPGA with a 12.6 MHz CPU (implies --core1x)
--compat mame   MAME f256k2x r9 MMU and identification registers (Core2x)
--compat foenijs Foenijs F256K2 MMU and identification registers (legacy)
--frames N      Run headless and stop after N screen refreshes
--turbo-key KEY Hold this key in the window to run at four times normal speed
--keys FILE     Before each frame, replay PS/2 events (e.g. 0 Left down)
--mouse FILE    With --frames, replay PS/2 mouse samples (FRAME X Y BUTTONS)
--text          Print the final text plane
--png FILE      Save the final screen
--wav FILE      With --frames, record the guest mixer at 48 kHz, PCM16 stereo
--rgb-frames    With --frames, stream every frame as RGB24 to stdout
--ram-frames START:LEN   Stream a physical RAM range per refresh (decimal bytes)
--crop-200      Show the center 640 by 400 dots for a 320 by 200 program
--portrait-240  Preview 240 by 320 graphics on native Core2x at 60 Hz
--rotate DIR    Turn the display and image outputs 90 degrees right or left
--expect TEXT   Check a substring of the text plane
--check-basic   Boot, type PRINT 1234 via PS/2 and check the output
--sd IMAGE      Mount a private in-memory copy of a raw SD card
--sd-out NEW    Save the final --sd image to a new file on successful exit
K2EMU_FIRMWARE sets the directory for the default flash and font files.
Close the window to exit. All keys except the optional turbo key go to the emulated K2.";

#[derive(Default)]
struct Options {
    program: Option<PathBuf>,
    flash: Option<PathBuf>,
    font: Option<PathBuf>,
    sd: Option<PathBuf>,
    sd_out: Option<PathBuf>,
    mouse: Option<PathBuf>,
    frames: Option<u64>,
    cpu_2x: bool,
    fpga: Fpga,
    compatibility: Compatibility,
    keys: Option<PathBuf>,
    png: Option<PathBuf>,
    wav: Option<PathBuf>,
    rgb_frames: bool,
    ram_frames: Option<std::ops::Range<usize>>,
    rotation: Rotation,
    crop_200: bool,
    portrait_240: bool,
    expect: Option<String>,
    text: bool,
    check_basic: bool,
    turbo_key: Option<Key>,
}

fn options() -> Result<Options, String> {
    let mut args = env::args().skip(1);
    let mut opt = Options::default();
    let mut selected = None;
    let mut ram_request = None;
    while let Some(arg) = args.next() {
        let mut next = || args.next().ok_or_else(|| format!("{arg} requires a value"));
        match arg.as_str() {
            "--crop-200" => opt.crop_200 = true,
            "--portrait-240" => opt.portrait_240 = true,
            "--compat" => {
                if opt.compatibility != Compatibility::Native {
                    return Err("select --compat only once".into());
                }
                opt.compatibility = match next()?.as_str() {
                    "mame" => Compatibility::MameR9,
                    "foenijs" => Compatibility::Foenijs,
                    _ => return Err("--compat expects mame or foenijs".into()),
                };
            }
            "--core1x" | "--core2x" | "--cpu-2x" => {
                // Existing --cpu-2x callers expect the original memory map.
                let fpga = if arg == "--core2x" {
                    Fpga::Core2x
                } else {
                    Fpga::Core1x
                };
                if selected.replace(fpga).is_some_and(|old| old != fpga) {
                    return Err("--core2x cannot be combined with --core1x or --cpu-2x".into());
                }
                opt.cpu_2x |= arg == "--cpu-2x";
            }
            "--flash" => opt.flash = Some(next()?.into()),
            "--font" => opt.font = Some(next()?.into()),
            "--sd" => opt.sd = Some(next()?.into()),
            "--sd-out" => opt.sd_out = Some(next()?.into()),
            "--mouse" => opt.mouse = Some(next()?.into()),
            "--png" => opt.png = Some(next()?.into()),
            "--wav" => opt.wav = Some(next()?.into()),
            "--rgb-frames" => opt.rgb_frames = true,
            "--ram-frames" => {
                let range = next()?;
                let invalid = "--ram-frames expects decimal START:LEN with a positive length";
                let (start, len) = range.split_once(':').ok_or(invalid)?;
                let start = start.parse::<usize>().map_err(|_| invalid)?;
                let len = len.parse::<usize>().map_err(|_| invalid)?;
                if len == 0 {
                    return Err(invalid.into());
                }
                ram_request = Some((start, len));
            }
            "--rotate" => {
                opt.rotation = match next()?.as_str() {
                    "right" => Rotation::Right,
                    "left" => Rotation::Left,
                    _ => return Err("--rotate expects right or left".into()),
                }
            }
            "--frames" => opt.frames = Some(next()?.parse().map_err(|_| "invalid frame count")?),
            "--keys" => opt.keys = Some(next()?.into()),
            "--turbo-key" => {
                opt.turbo_key = Some(replay::key(&next()?).ok_or("unknown turbo key")?);
            }
            "--text" => opt.text = true,
            "--expect" => opt.expect = Some(next()?),
            "--check-basic" => opt.check_basic = true,
            _ if !arg.starts_with('-') && opt.program.is_none() => opt.program = Some(arg.into()),
            _ => return Err(format!("unexpected argument {arg}")),
        }
    }
    if selected.is_some() && opt.compatibility != Compatibility::Native {
        return Err("--compat selects the core and cannot be combined with --core1x, --core2x or --cpu-2x".into());
    }
    opt.fpga = match opt.compatibility {
        Compatibility::Native => selected.unwrap_or_default(),
        Compatibility::MameR9 => Fpga::Core2x,
        Compatibility::Foenijs => Fpga::Core1x,
    };
    if opt.portrait_240 && (opt.fpga != Fpga::Core2x || opt.compatibility != Compatibility::Native)
    {
        return Err("--portrait-240 requires native Core2x".into());
    }
    if let Some((start, len)) = ram_request {
        opt.ram_frames = Some(
            opt.fpga
                .image_range(start, len)
                .ok_or("--ram-frames range exceeds physical RAM window")?,
        );
        if opt.frames.is_none() {
            return Err("--ram-frames requires --frames N".into());
        }
        if opt.rgb_frames || opt.text || opt.check_basic {
            return Err(
                "--ram-frames cannot be combined with --rgb-frames, --text or --check-basic".into(),
            );
        }
    }
    if opt.rgb_frames && opt.frames.is_none() {
        return Err("--rgb-frames requires --frames N".into());
    }
    if opt.rgb_frames && (opt.text || opt.check_basic) {
        return Err("--rgb-frames cannot be combined with --text or --check-basic".into());
    }
    if opt.program.is_some() && (opt.flash.is_some() || opt.check_basic) {
        return Err("PGZ cold load and firmware boot are separate modes".into());
    }
    if opt.keys.is_some() && opt.frames.is_none() {
        return Err("--keys requires --frames N".into());
    }
    if opt.mouse.is_some() && opt.frames.is_none() {
        return Err("--mouse requires --frames N".into());
    }
    if opt.sd_out.is_some() && opt.sd.is_none() {
        return Err("--sd-out requires --sd IMAGE".into());
    }
    if opt.wav.is_some() && opt.frames.is_none() {
        return Err("--wav requires --frames N".into());
    }
    Ok(opt)
}

// Treat aliases (including symbolic links) as the same file. A newly
// requested output may not exist yet, so also resolve its parent.
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    if let (Ok(x), Ok(y)) = (a.metadata(), b.metadata()) {
        use std::os::unix::fs::MetadataExt;
        return x.dev() == y.dev() && x.ino() == y.ino();
    }
    let resolve = |p: &Path| {
        p.canonicalize().ok().or_else(|| {
            let path = std::path::absolute(p).ok()?;
            Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?))
        })
    };
    a == b || matches!((resolve(a), resolve(b)), (Some(x), Some(y)) if x == y)
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn boot(opt: &Options) -> Result<(Board, Cpu), String> {
    let dir = env::var_os("K2EMU_FIRMWARE")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("build/firmware"));
    let flash_path = opt.flash.clone().unwrap_or_else(|| dir.join("flash2.bin"));
    let font_path = opt
        .font
        .clone()
        .unwrap_or_else(|| dir.join("f256jr_std-charset.fnt"));
    let firmware = opt.program.is_none();
    let inputs = [
        opt.program.as_ref(),
        opt.keys.as_ref(),
        opt.mouse.as_ref(),
        opt.sd.as_ref(),
        firmware.then_some(&flash_path),
        (firmware || opt.font.is_some()).then_some(&font_path),
    ];
    let outputs = [
        ("--wav", &opt.wav),
        ("--png", &opt.png),
        ("--sd-out", &opt.sd_out),
    ];
    for (index, (flag, output)) in outputs.into_iter().enumerate() {
        if let Some(path) = output {
            if inputs.into_iter().flatten().any(|p| same_file(path, p)) {
                return Err(format!("{flag} must differ from all input paths"));
            }
            for (other, candidate) in &outputs[index + 1..] {
                if candidate.as_ref().is_some_and(|p| same_file(path, p)) {
                    return Err(format!("{flag} and {other} must use different paths"));
                }
            }
        }
    }
    if let Some(path) = &opt.sd_out {
        match path.symlink_metadata() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
            Ok(_) => return Err(format!("--sd-out requires a new file: {}", path.display())),
        }
    }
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
        (load(&flash_path, 524288)?, load(&font_path, 2048)?)
    };
    let mut board = Board::new(opt.fpga, flash, &font)?;
    board.compatibility = opt.compatibility;
    if opt.cpu_2x {
        board.double_cpu_at_boot();
    }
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
    video::text_plane(board.fpga, &board.io, &board.ram)
}

fn screenshot(path: &Path, (width, height): (usize, usize), rgb: &[u8]) -> Result<(), String> {
    let file = fs::File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut enc = png::Encoder::new(BufWriter::new(file), width as u32, height as u32);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut png = enc.write_header().map_err(|e| e.to_string())?;
    png.write_image_data(rgb).map_err(|e| e.to_string())?;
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

#[cfg(not(target_os = "macos"))]
fn accepts_mouse(window: &mut Window) -> bool {
    window.is_active()
}

#[cfg(target_os = "macos")]
fn accepts_mouse(window: &mut Window) -> bool {
    // minifb 0.28's Cocoa focus flag is inverted and can stay set after
    // switching apps. Ask the actual key window before hiding the cursor.
    let native = window
        .get_window_handle()
        .cast::<objc2::runtime::AnyObject>();
    // SAFETY: minifb's macOS handle is the live NSWindow. The display loop
    // runs on the main thread. isKeyWindow takes no arguments and returns BOOL.
    unsafe { objc2::msg_send![native, isKeyWindow] }
}

fn play(
    board: &mut Board,
    cpu: &mut Cpu,
    monitor: &mut Monitor,
    turbo_key: Option<Key>,
) -> Result<(), String> {
    let (width, height) = monitor.dimensions();
    let mut window = Window::new(
        match board.fpga {
            Fpga::Core2x => "Wildbits K2  |  65816 Core2x",
            Fpga::Core1x => "Wildbits K2  |  65816 Core1x",
        },
        width,
        height,
        WindowOptions {
            resize: true,
            scale_mode: ScaleMode::AspectRatioStretch,
            ..WindowOptions::default()
        },
    )
    .map_err(|e| e.to_string())?;
    window.set_target_fps(0);
    if let Err(error) = board.audio.start() {
        eprintln!("Playing without sound ({error})");
    }
    let epoch = std::time::Instant::now();
    let mut clock = pacing::Pacer::default();
    let mut cursor_hidden = false;
    while window.is_open() {
        if let Some(wait) = clock.deadline().checked_sub(epoch.elapsed()) {
            std::thread::sleep(wait);
        }
        let high_rate = board.io[0x1001] & 1 != 0;
        let speed = if turbo_key.is_some_and(|key| window.is_key_down(key)) {
            4
        } else {
            1
        };
        for key in window.get_keys_pressed(KeyRepeat::No) {
            if Some(key) != turbo_key {
                board.keyboard.key(key, true);
            }
        }
        for key in window.get_keys_released() {
            if Some(key) != turbo_key {
                board.keyboard.key(key, false);
            }
        }
        let mouse = &mut board.keyboard.mouse;
        let point = if mouse.enabled() && accepts_mouse(&mut window) {
            window
                .get_unscaled_mouse_pos(MouseMode::Discard)
                .and_then(|p| monitor.bitmap_point(window.get_size(), p, high_rate))
        } else {
            None
        };
        if let Some((x, y)) = point {
            let buttons = u8::from(window.get_mouse_down(MouseButton::Left))
                | (u8::from(window.get_mouse_down(MouseButton::Right)) << 1);
            mouse.point(x, y, buttons);
        } else {
            mouse.release();
        }
        // macOS counts each hide, so only call it on transitions.
        if cursor_hidden != point.is_some() {
            cursor_hidden = point.is_some();
            window.set_cursor_visibility(!cursor_hidden);
        }
        // Run every overdue refresh, including timers, keyboard and audio.
        // Take one time sample so the batch is finite even under load.
        let now = epoch.elapsed();
        while let Some(late) = clock.take_due(now, board.io[0x1001] & 1 != 0) {
            board.audio.begin_refresh(speed, late);
            for _ in 0..speed {
                board.frame(cpu);
            }
        }
        monitor.render(board);
        if let Err(e) = window.update_with_buffer(monitor.pixels(), width, height) {
            if cursor_hidden {
                window.set_cursor_visibility(true);
            }
            return Err(e.to_string());
        }
    }
    if cursor_hidden {
        window.set_cursor_visibility(true);
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let opt = options()?;
    let mut replay = opt
        .keys
        .as_deref()
        .map(replay::Replay::load)
        .transpose()?
        .unwrap_or_default();
    let mut pointer = opt
        .mouse
        .as_deref()
        .map(replay::MouseReplay::load)
        .transpose()?
        .unwrap_or_default();
    let (mut board, mut cpu) = boot(&opt)?;
    let mut monitor = Monitor::new(opt.rotation, opt.crop_200, opt.portrait_240);
    let mut rgb = Vec::new();
    if opt.check_basic {
        check_basic(&mut board, &mut cpu)?;
    }
    if opt.frames.is_some() || opt.check_basic {
        if let Some(path) = &opt.wav {
            board
                .audio
                .record(path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        let binary = opt.rgb_frames || opt.ram_frames.is_some();
        let mut stream = binary.then(|| io::stdout().lock());
        for frame in 0..opt.frames.unwrap_or(0) {
            replay.inject(frame, &mut board.keyboard);
            let margin = monitor.replay_margin(board.io[0x1001] & 1 != 0);
            pointer.inject(frame, &mut board.keyboard.mouse, margin);
            board.frame(&mut cpu);
            board
                .audio
                .end_frame()
                .map_err(|e| format!("writing WAV frame {frame}: {e}"))?;
            if let Some(out) = &mut stream {
                let bytes = if let Some(range) = &opt.ram_frames {
                    // Physical memory only. Reading a mapped peripheral here
                    // could change the program under observation.
                    &board.ram[range.clone()]
                } else {
                    monitor.render(&board);
                    monitor.encode_rgb(&mut rgb);
                    rgb.as_slice()
                };
                // Make each whole frame available to a waiting pipe reader.
                out.write_all(bytes)
                    .and_then(|()| out.flush())
                    .map_err(|e| format!("writing RGB frame {frame}: {e}"))?;
            }
        }
        board
            .audio
            .finish()
            .map_err(|e| format!("finishing WAV: {e}"))?;
        let summary = format!(
            "K2: {} frames, {} cycles, PC=${:06X}",
            board.frames,
            cpu.cycles,
            cpu.regs.pc24()
        );
        if binary {
            eprintln!("{summary}");
        } else {
            println!("{summary}");
        }
        if rgb.is_empty() && opt.png.is_some() {
            monitor.render(&board);
        }
    } else {
        play(&mut board, &mut cpu, &mut monitor, opt.turbo_key)?;
    }
    if opt.text {
        println!("{}", screen(&board));
    }
    if let Some(path) = &opt.png {
        if rgb.is_empty() {
            monitor.encode_rgb(&mut rgb);
        }
        screenshot(path, monitor.dimensions(), &rgb)?;
    }
    if let Some(expected) = &opt.expect {
        if !screen(&board).contains(expected) {
            return Err(format!("missing screen text {expected:?}"));
        }
    }
    if let Some(path) = &opt.sd_out {
        // Recheck exclusivity atomically at shutdown. Another process may
        // have created a file here during the interactive session.
        let mut file =
            fs::File::create_new(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if let Err(e) = file
            .write_all(board.card.image())
            .and_then(|()| file.sync_all())
        {
            drop(file);
            let _ = fs::remove_file(path);
            return Err(format!("{}: {e}", path.display()));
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
