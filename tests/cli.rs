//! Exercise the installed command interface without firmware, an external
//! assembler, a display server or an audio device.
use std::{
    env, fs,
    io::ErrorKind,
    path::PathBuf,
    process::{self, Command, Output},
    sync::atomic::{AtomicUsize, Ordering},
};

struct WorkDir(PathBuf);

impl WorkDir {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        loop {
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = env::temp_dir().join(format!("k2emu-cli-{}-{id}", process::id()));
            match fs::create_dir(&dir) {
                Ok(()) => return Self(dir),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("cannot create {}: {e}", dir.display()),
            }
        }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_k2emu"))
            .current_dir(&self.0)
            .env("K2EMU_FIRMWARE", self.0.join("absent-firmware"))
            .args(args)
            .output()
            .expect("launch k2emu")
    }

    fn reject(&self, args: &[&str], reason: &str) {
        let output = self.run(args);
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(1), "{args:?}: {diagnostic}");
        assert!(diagnostic.contains(reason), "{args:?}: {diagnostic}");
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            eprintln!("could not clean {}: {error}", self.0.display());
        }
    }
}

// A tiny program at $2000 creates its own palette entry and one-dot
// glyph. Double width and height make the dot 2 × 2 and set a 40-cell
// row stride. STP leaves the screen unchanged until the end of the frame.
fn program(width: usize) -> Vec<u8> {
    let mut code = Vec::new();
    for (addr, byte) in [
        (0xd001u16, 6), // 40 × 30 text
        (0xd804, 0x11), // foreground 1 in BGR order
        (0xd805, 0x55),
        (0xd806, 0xa7),
        (1, 1), // font
        (0xc000 + u16::from(b'K') * 8, 0x80),
        (1, 3), // color
        (0xc000, 0x10),
        (1, 2), // character matrix
        (0xc000, b'K'),
        (0xc001, b'2'),
        (0xc029, b'O'),
        (0xc02a, b'K'),
    ] {
        code.extend([0xa9, byte, 0x8d]); // LDA #byte, STA addr
        code.extend(addr.to_le_bytes());
    }
    code.push(0xdb);
    pgz(width, &code)
}

fn pgz(width: usize, code: &[u8]) -> Vec<u8> {
    let mut bytes = vec![if width == 3 { b'Z' } else { b'z' }];
    for segment in [code, &[]] {
        bytes.extend(&0x2000u32.to_le_bytes()[..width]);
        bytes.extend(&(segment.len() as u32).to_le_bytes()[..width]);
        bytes.extend(segment);
    }
    bytes
}

#[test]
fn cold_boot_prints_the_guest_text_and_writes_an_rgb_screenshot() {
    check_screen(&[], 640, 480, 0, 0);
}

#[test]
fn turning_the_monitor_moves_the_top_left_dot_but_preserves_guest_text_and_time() {
    check_screen(&["--rotate", "right"], 480, 640, 478, 0);
    check_screen(&["--rotate", "left"], 480, 640, 0, 638);
}

#[test]
fn portrait_is_opt_in_and_only_changes_graphics() {
    let dir = WorkDir::new();
    let code = [
        0xa9, 4, 0x8d, 0, 0xd0, // pure graphics
        0xa9, 23, 0x8d, 0x0d, 0xd0, // blue background
        0xdb,
    ];
    fs::write(dir.0.join("graphics.pgz"), pgz(3, &code)).unwrap();
    fs::write(dir.0.join("text.pgz"), program(3)).unwrap();
    let frame = |name, flags: &[&str]| {
        let mut args = vec![name, "--frames", "1", "--rgb-frames"];
        args.extend_from_slice(flags);
        let out = dir.run(&args);
        assert!(out.status.success(), "{:?}", out.stderr);
        assert_eq!(out.stdout.len(), 640 * 480 * 3);
        out.stdout
    };
    let normal = frame("graphics.pgz", &[]);
    assert!(normal.chunks_exact(3).all(|p| p == [0, 0, 23]));
    let portrait = frame("graphics.pgz", &["--core2x", "--portrait-240"]);
    for row in portrait.chunks_exact(640 * 3) {
        assert!(row[..140 * 3].iter().all(|&b| b == 0));
        assert_eq!(&row[140 * 3..500 * 3], &normal[..360 * 3]);
        assert!(row[500 * 3..].iter().all(|&b| b == 0));
    }
    assert_eq!(
        frame("text.pgz", &[]),
        frame("text.pgz", &["--portrait-240"])
    );
}

#[test]
fn crop_200_outputs_the_center_rows_without_changing_the_default_raster() {
    let dir = WorkDir::new();
    fs::write(dir.0.join("demo.pgz"), program(3)).unwrap();
    let args = ["demo.pgz", "--frames", "1", "--rgb-frames"];
    let full = dir.run(&args);
    let mut cropped = args.to_vec();
    cropped.extend(["--crop-200", "--png", "crop.png"]);
    let active = dir.run(&cropped);
    assert!(full.status.success() && active.status.success());
    assert_eq!(active.stdout.len(), 640 * 400 * 3);
    assert_eq!(active.stdout, &full.stdout[40 * 640 * 3..440 * 640 * 3]);
    let png = fs::read(dir.0.join("crop.png")).unwrap();
    assert_eq!(&png[16..20], &640u32.to_be_bytes());
    assert_eq!(&png[20..24], &400u32.to_be_bytes());
}

fn check_screen(rotation: &[&str], width: usize, height: usize, x: usize, y: usize) {
    let dir = WorkDir::new();
    fs::write(dir.0.join("boot.pgz"), program(3)).unwrap();
    let mut args = vec![
        "boot.pgz",
        "--frames",
        "1",
        "--text",
        "--expect",
        "K2\n OK",
        "--png",
        "screen.png",
    ];
    args.extend_from_slice(rotation);
    let output = dir.run(&args);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.lines().next().unwrap().contains("210000 cycles"),
        "{text}"
    );
    assert_eq!(text.lines().skip(1).collect::<Vec<_>>(), ["K2", " OK"]);

    let png = fs::File::open(dir.0.join("screen.png")).unwrap();
    let mut reader = png::Decoder::new(png).read_info().unwrap();
    let mut rgb = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut rgb).unwrap();
    assert_eq!(
        (frame.width as usize, frame.height as usize),
        (width, height)
    );
    assert_eq!(frame.color_type, png::ColorType::Rgb);
    assert_eq!(frame.bit_depth, png::BitDepth::Eight);
    for (i, pixel) in rgb[..frame.buffer_size()].chunks_exact(3).enumerate() {
        let lit = (x..x + 2).contains(&(i % width)) && (y..y + 2).contains(&(i / width));
        assert_eq!(
            pixel,
            if lit { [0xa7, 0x55, 0x11] } else { [0; 3] },
            "pixel {i}"
        );
    }

    // Compare the pipe to the independently decoded, pixel-checked PNG.
    let mut args = vec![
        "boot.pgz",
        "--frames",
        "1",
        "--rgb-frames",
        "--expect",
        "K2",
    ];
    args.extend_from_slice(rotation);
    let stream = dir.run(&args);
    let status = String::from_utf8(stream.stderr).unwrap();
    assert!(stream.status.success(), "{status}");
    assert!(status.contains("210000 cycles"));
    assert!(stream.stdout == rgb, "RGB stream differs from PNG");
}

#[test]
fn rgb_stream_tracks_each_refresh_and_leaves_the_last_frame_for_png() {
    let dir = WorkDir::new();
    // Enable the graphics background. Copy each PS/2 byte to its red channel.
    let code = [
        0xa9, 4, 0x8d, 0, 0xd0, // enable graphics
        0xad, 0x44, 0xd6, 0x29, 1, 0xd0, 0xf9, // poll until ready
        0xad, 0x42, 0xd6, 0x8d, 0x0f, 0xd0, 0x80, 0xf1, // read, store and repeat
    ];
    let mut image = vec![b'Z', 0, 0x20, 0, code.len() as u8, 0, 0];
    image.extend(code);
    image.extend([0, 0x20, 0, 0, 0, 0]);
    fs::write(dir.0.join("color.pgz"), image).unwrap();
    fs::write(dir.0.join("input.keys"), "1 5 down\n2 Space down\n").unwrap();
    let stream = dir.run(&[
        "color.pgz",
        "--frames",
        "3",
        "--keys",
        "input.keys",
        "--rgb-frames",
        "--png",
        "last.png",
    ]);
    let status = String::from_utf8(stream.stderr).unwrap();
    assert!(stream.status.success(), "{status}");
    assert!(status.contains("3 frames"));
    const SIZE: usize = 640 * 480 * 3;
    assert_eq!(stream.stdout.len(), 3 * SIZE);
    for (frame, red) in stream.stdout.chunks_exact(SIZE).zip([0, 0x2e, 0x29]) {
        assert!(frame.chunks_exact(3).all(|pixel| pixel == [red, 0, 0]));
    }
    let png = fs::File::open(dir.0.join("last.png")).unwrap();
    let mut reader = png::Decoder::new(png).read_info().unwrap();
    let mut rgb = vec![0; SIZE];
    reader.next_frame(&mut rgb).unwrap();
    assert!(rgb == stream.stdout[2 * SIZE..]);
}

#[test]
fn zero_refreshes_produce_an_empty_rgb_stream() {
    let dir = WorkDir::new();
    fs::write(dir.0.join("boot.pgz"), program(3)).unwrap();
    let output = dir.run(&["boot.pgz", "--frames", "0", "--rgb-frames"]);
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8(output.stderr)
        .unwrap()
        .contains("0 frames"));
}

#[test]
fn expect_checks_the_screen_after_the_requested_number_of_frames() {
    let dir = WorkDir::new();
    fs::write(dir.0.join("wide.pgz"), program(4)).unwrap();
    dir.reject(
        &["wide.pgz", "--frames", "0", "--expect", "K2"],
        "missing screen text \"K2\"",
    );
    let output = dir.run(&["wide.pgz", "--frames", "1", "--expect", "K2"]);
    assert!(output.status.success(), "{output:?}");
    dir.reject(
        &["wide.pgz", "--frames", "1", "--expect", "absent"],
        "missing screen text \"absent\"",
    );
}

#[test]
fn broken_programs_report_loader_errors_before_creating_a_screenshot() {
    let dir = WorkDir::new();
    let mut pgz = program(3);
    let args = ["bad.pgz", "--frames", "1", "--png", "bad.png"];
    for (end, reason) in [
        (0, "empty PGZ"),
        (3, "truncated PGZ header"),
        (8, "truncated PGZ segment"),
        (pgz.len() - 6, "missing PGZ entry point"),
    ] {
        fs::write(dir.0.join("bad.pgz"), &pgz[..end]).unwrap();
        dir.reject(&args, reason);
    }
    pgz[0] = b'?';
    fs::write(dir.0.join("bad.pgz"), pgz).unwrap();
    dir.reject(&args, "expected a PGZ");
    assert!(!dir.0.join("bad.png").exists());
}

#[test]
fn option_errors_are_reported_before_boot() {
    let dir = WorkDir::new();
    for legacy in ["--core1x", "--cpu-2x"] {
        dir.reject(&[legacy, "--core2x"], "cannot be combined");
        dir.reject(&["--core2x", legacy], "cannot be combined");
    }
    for legacy in ["--core1x", "--cpu-2x"] {
        dir.reject(&[legacy, "--portrait-240"], "requires native Core2x");
    }
    for profile in ["mame", "foenijs"] {
        dir.reject(
            &["--portrait-240", "--compat", profile],
            "requires native Core2x",
        );
    }
    dir.reject(&["--frames", "-1"], "invalid frame count");
    dir.reject(&["--frames", "1", "--png"], "--png requires a value");
    dir.reject(&["--rotate"], "--rotate requires a value");
    dir.reject(&["--rotate", "up"], "--rotate expects right or left");
    dir.reject(&["--rgb-frames"], "--rgb-frames requires --frames");
    for conflict in ["--text", "--check-basic"] {
        dir.reject(
            &["--frames", "1", "--rgb-frames", conflict],
            "--rgb-frames cannot be combined",
        );
    }
    dir.reject(
        &["--frames", "1", "--unknown"],
        "unexpected argument --unknown",
    );
    dir.reject(
        &["a.pgz", "b.pgz", "--frames", "1"],
        "unexpected argument b.pgz",
    );
    for conflict in [&["--check-basic"][..], &["--flash", "missing.bin"]] {
        let mut args = vec!["a.pgz", "--frames", "1"];
        args.extend_from_slice(conflict);
        dir.reject(&args, "separate modes");
    }
}

#[test]
fn key_replay_drives_the_guest_before_each_requested_frame() {
    let dir = WorkDir::new();
    // Poll the PS/2 queue. Echo the low seven bits of each scan byte to
    // text RAM so even the release and extended prefixes are printable.
    let code = [
        0xa2, 0, // LDX #0
        0xad, 0x44, 0xd6, 0x29, 1, 0xd0, 0xf9, // wait for a byte
        0xad, 0x42, 0xd6, 0x29, 0x7f, 0x48, // read, mask and save
        0xa9, 2, 0x85, 1, 0x68, 0x9d, 0, 0xc0, // select text, write to $C000,X
        0x64, 1, 0xe8, 0x80, 0xe6, // restore I/O, increment X, loop
    ];
    let mut image = vec![b'Z', 0, 0x20, 0, code.len() as u8, 0, 0];
    image.extend(code);
    image.extend([0, 0x20, 0, 0, 0, 0]);
    fs::write(dir.0.join("echo.pgz"), image).unwrap();
    fs::write(
        dir.0.join("input.keys"),
        "0 5 down\n1 left down\n1 Space down\n3 Space up\n4 Left up\n",
    )
    .unwrap();
    for (frames, expected) in [
        ("1", "."),
        ("3", ".`k)"),
        ("4", ".`k)p)"),
        ("5", ".`k)p)`pk"),
    ] {
        let output = dir.run(&[
            "echo.pgz",
            "--frames",
            frames,
            "--keys",
            "input.keys",
            "--text",
        ]);
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(text.lines().nth(1), Some(expected), "frame count {frames}");
    }
}

#[test]
fn bad_key_files_are_reported_before_boot() {
    let dir = WorkDir::new();
    dir.reject(&["--keys", "trace"], "--keys requires --frames");
    let args = ["--frames", "1", "--keys", "trace"];
    dir.reject(&args, "trace");
    fs::write(dir.0.join("trace"), "0 5 down\n3 BadKey up\n").unwrap();
    dir.reject(&args, "trace:2: unknown key");
}

#[test]
fn sd_image_must_exist_and_contain_complete_sectors() {
    let dir = WorkDir::new();
    fs::write(dir.0.join("boot.pgz"), program(3)).unwrap();
    let args = ["boot.pgz", "--frames", "1", "--sd", "test card.img"];
    let path = dir.0.join("test card.img");
    dir.reject(&args, "test card.img");
    for size in [0, 511, 513] {
        fs::write(&path, vec![0; size]).unwrap();
        dir.reject(&args, "512-byte SD sectors");
    }
    fs::write(&path, [0x5a; 512]).unwrap();
    let output = dir.run(&args);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(fs::read(path).unwrap(), [0x5a; 512]);
}

#[test]
fn wav_preserves_pulses_shorter_than_a_scanline() {
    let dir = WorkDir::new();
    // Between writes, STA and LDA take 6 CPU clocks and each NOP takes 2.
    // Keep the pulse at 66 peripheral clocks in both FPGA modes.
    for (core, nops) in [("--core1x", 30), ("--core2x", 63)] {
        for (port, on, off, sign) in [(0xa0, 0x10, 0x00, 1), (0x08, 0xf0, 0xff, -1)] {
            let mut code = vec![0xa9, on, 0x8d, port, 0xd6]; // piezo or both noise volumes
            code.extend(std::iter::repeat_n(0xea, nops));
            code.extend([0xa9, off, 0x8d, port, 0xd6, 0xdb]);
            fs::write(dir.0.join("pulse.pgz"), pgz(3, &code)).unwrap();
            let result = dir.run(&["pulse.pgz", core, "--frames", "1", "--wav", "pulse.wav"]);
            assert!(result.status.success(), "{result:?}");
            let wav = fs::read(dir.0.join("pulse.wav")).unwrap();
            assert_eq!(wav.len(), 44 + 800 * 4);
            let sample = |at| i16::from_le_bytes([wav[at], wav[at + 1]]);
            // First sample spans 131.25 peripheral clocks. Both edges must fit
            // within it, leaving only a small AC-coupling tail afterwards.
            let first = sign * sample(44);
            assert!(
                (1800..3100).contains(&first),
                "{core}, port {port:x}, first {first}"
            );
            assert_eq!(sample(44), sample(46));
            assert!(sample(48).abs() < 10);
        }
    }
}

#[test]
fn wav_records_psg_samples_at_the_guest_rate_without_a_device() {
    let dir = WorkDir::new();
    // Route the two chips separately and turn on only the left chip,
    // with tone divider 254 (about 440 Hz). STP leaves the tone running.
    let code = [
        0xa9, 4, 0x8d, 0xa1, 0xd6, // stereo
        0xa9, 0x8e, 0x8d, 0x00, 0xd6, // low four bits
        0xa9, 0x0f, 0x8d, 0x00, 0xd6, // six high bits
        0xa9, 0x90, 0x8d, 0x00, 0xd6, 0xdb, // max volume
    ];
    let mut image = vec![b'Z', 0, 0x20, 0, code.len() as u8, 0, 0];
    image.extend(code);
    image.extend([0, 0x20, 0, 0, 0, 0]);
    fs::write(dir.0.join("tone.pgz"), image).unwrap();
    fs::write(dir.0.join("input.keys"), "0 Space down\n1 Space up\n").unwrap();
    let args = [
        "tone.pgz",
        "--frames",
        "60",
        "--keys",
        "input.keys",
        "--wav",
        "tone.wav",
    ];
    let result = dir.run(&args);
    assert!(result.status.success(), "{result:?}");
    let wav = fs::read(dir.0.join("tone.wav")).unwrap();
    let field = |i| u32::from_le_bytes(wav[i..i + 4].try_into().unwrap());
    assert_eq!(wav.len(), 44 + 48000 * 4);
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(field(4), wav.len() as u32 - 8);
    assert_eq!(&wav[8..16], b"WAVEfmt ");
    assert_eq!(field(16), 16);
    assert_eq!(&wav[20..24], &[1, 0, 2, 0]);
    assert_eq!(field(24), 48000);
    assert_eq!(field(28), 192000);
    assert_eq!(&wav[32..40], b"\x04\x00\x10\x00data");
    assert_eq!(field(40), 192000);
    let mut rising = 0;
    let mut prev = 0;
    for pair in wav[44..].chunks_exact(4) {
        let left = i16::from_le_bytes([pair[0], pair[1]]);
        assert_eq!(&pair[2..], &[0, 0]);
        if prev <= 0 && left > 0 {
            rising += 1;
        }
        prev = left;
    }
    assert!((439..=442).contains(&rising), "observed {rising} Hz");

    // The video pipe must remain byte-clean. The same guest run produces
    // the same PCM prefix regardless of whether images are captured.
    let mut args = args.to_vec();
    args[2] = "2";
    args.push("--rgb-frames");
    let result = dir.run(&args);
    assert!(result.status.success());
    assert_eq!(result.stdout.len(), 2 * 640 * 480 * 3);
    let short = fs::read(dir.0.join("tone.wav")).unwrap();
    assert_eq!(short.len(), 44 + 2 * 800 * 4);
    assert_eq!(&short[44..], &wav[44..short.len()]);
}

// Mono unsigned 8-bit PCM at 8 kHz, open-ended data chunk.
const STREAM_HEADER: &[u8; 44] = b"RIFF\xff\xff\xff\xffWAVEfmt \x10\0\0\0\x01\0\x01\0\
    \x40\x1f\0\0\x40\x1f\0\0\x01\0\x08\0data\xff\xff\xff\xff";

#[test]
fn wav_records_a_guest_stream_through_the_vs1053_ports() {
    let dir = WorkDir::new();
    let mut code = vec![
        0xa2, 0, // LDX #0
        0xbd, 0x0c, 0x20, // LDA $200C,X
        0x8d, 0x07, 0xd7, // STA $D707
        0xe8, 0xd0, 0xf7, 0xdb, // INX, BNE, STP
    ];
    code.extend(STREAM_HEADER);
    code.extend((0..212).map(|i| if i % 8 < 4 { 0x40 } else { 0xc0 }));
    fs::write(dir.0.join("stream.pgz"), pgz(3, &code)).unwrap();
    let output = dir.run(&["stream.pgz", "--frames", "6", "--wav", "out.wav"]);
    assert!(output.status.success(), "{output:?}");
    let wav = fs::read(dir.0.join("out.wav")).unwrap();
    let left: Vec<i16> = wav[44..]
        .chunks_exact(4)
        .map(|p| i16::from_le_bytes([p[0], p[1]]))
        .collect();
    let rising = left.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
    assert!((25..=27).contains(&rising), "{rising} cycles in 26.5 ms");
    assert!(
        left[4000..].iter().all(|v| v.abs() < 8),
        "silent at the end"
    );
}

#[test]
fn decoder_fifo_backpressure_is_the_same_with_and_without_recording() {
    let dir = WorkDir::new();
    // First send the header, then poll FULL before each byte. Count every
    // 256 accepted bytes at $0300. This stream exceeds all three buffers.
    let mut code = vec![
        0xa2, 0, // LDX #0
        0xbd, 0x20, 0x20, 0x8d, 0x07, 0xd7, // LDA $2020,X / STA $D707
        0xe8, 0xe0, 44, 0xd0, 0xf5, // INX / CPX #44 / BNE
        0xa0, 0x80, // LDY #128
        0x2c, 0x05, 0xd7, 0x70, 0xfb, // BIT $D705 / BVS
        0x8c, 0x07, 0xd7, 0xe8, 0xd0, 0xf5, // STY $D707 / INX / BNE
        0xee, 0x00, 0x03, 0x80, 0xf0, // INC $0300 / BRA
    ];
    code.resize(32, 0);
    code.extend(STREAM_HEADER);
    fs::write(dir.0.join("fifo.pgz"), pgz(3, &code)).unwrap();
    for core in ["--core1x", "--core2x"] {
        let mut args = vec![core, "fifo.pgz", "--frames", "60", "--ram-frames", "768:1"];
        let silent = dir.run(&args);
        args.extend(["--wav", "fifo.wav"]);
        let recorded = dir.run(&args);
        assert!(silent.status.success() && recorded.status.success());
        assert_eq!(silent.stdout, recorded.stdout);
        // About 8,000 played samples plus 6 KiB queued after one second.
        assert_eq!(silent.stdout.len(), 60);
        assert_eq!(silent.stdout[59], 55, "{core}");
    }
}

#[test]
fn wav_uses_actual_scanline_counts_and_keeps_partial_samples() {
    let dir = WorkDir::new();
    let mut pgz = program(3);
    pgz[8] = 7; // Select 70 Hz from the second refresh onward.
    fs::write(dir.0.join("mode.pgz"), pgz).unwrap();
    for (frames, pairs) in [("0", 0), ("1", 800), ("2", 1485), ("8", 5600)] {
        let output = dir.run(&["mode.pgz", "--frames", frames, "--wav", "mode.wav"]);
        assert!(output.status.success(), "{output:?}");
        let recording = fs::read(dir.0.join("mode.wav")).unwrap();
        assert_eq!(recording.len(), 44 + pairs * 4);
        assert!(recording[44..].iter().all(|&b| b == 0));
    }
}

#[test]
fn wav_paths_cannot_destroy_replay_inputs() {
    let dir = WorkDir::new();
    let pgz = program(3);
    fs::write(dir.0.join("boot.pgz"), &pgz).unwrap();
    fs::write(dir.0.join("replay.keys"), "0 5 down\n").unwrap();
    dir.reject(&["--wav", "test.wav"], "--wav requires --frames");
    let mut args = vec![
        "boot.pgz",
        "--frames",
        "2",
        "--keys",
        "replay.keys",
        "--wav",
        "./boot.pgz",
    ];
    dir.reject(&args, "--wav must differ");
    args[6] = "replay.keys";
    dir.reject(&args, "--wav must differ");
    #[cfg(unix)]
    {
        fs::hard_link(dir.0.join("boot.pgz"), dir.0.join("boot.wav")).unwrap();
        args[6] = "boot.wav";
        dir.reject(&args, "--wav must differ");
    }
    args[6] = "out";
    args.extend(["--png", "./out"]);
    dir.reject(&args, "different paths");
    assert_eq!(fs::read(dir.0.join("boot.pgz")).unwrap(), pgz);
    assert_eq!(fs::read(dir.0.join("replay.keys")).unwrap(), b"0 5 down\n");
}

#[test]
fn ram_stream_tracks_the_guest_across_refreshes_with_audio() {
    let dir = WorkDir::new();
    // Poll the keyboard and store the last byte at $0300.
    let code = [
        0xad, 0x44, 0xd6, 0x29, 1, 0xd0, 0xf9, // wait for input
        0xad, 0x42, 0xd6, 0x8d, 0x00, 0x03, 0x80, 0xf1, // store and repeat
    ];
    let mut image = vec![b'Z', 0, 0x20, 0, code.len() as u8, 0, 0];
    image.extend(code);
    image.extend([0, 0x20, 0, 0, 0, 0]);
    fs::write(dir.0.join("keys.pgz"), image).unwrap();
    fs::write(dir.0.join("input.keys"), "1 5 down\n3 Space down\n").unwrap();
    let output = dir.run(&[
        "keys.pgz",
        "--frames",
        "4",
        "--keys",
        "input.keys",
        "--ram-frames",
        "767:3",
        "--wav",
        "keys.wav",
    ]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, [0, 0, 0, 0, 0x2e, 0, 0, 0x2e, 0, 0, 0x29, 0]);
    assert!(String::from_utf8_lossy(&output.stderr).contains("4 frames"));
    assert_eq!(
        fs::metadata(dir.0.join("keys.wav")).unwrap().len(),
        44 + 4 * 800 * 4
    );
    let empty = dir.run(&["keys.pgz", "--frames", "0", "--ram-frames", "2097151:1"]);
    assert!(empty.status.success() && empty.stdout.is_empty());
}

#[test]
fn ram_stream_rejects_invalid_ranges_and_mixed_output() {
    let dir = WorkDir::new();
    dir.reject(&["--ram-frames", "0:1"], "requires --frames");
    for mode in ["--text", "--rgb-frames", "--check-basic"] {
        dir.reject(
            &["--ram-frames", "0:1", "--frames", "1", mode],
            "--ram-frames cannot be combined",
        );
    }
    for invalid in ["1", ":2", "0:0", "-1:3", "0:1:2", "1:invalid"] {
        dir.reject(
            &["--ram-frames", invalid, "--frames", "1"],
            "--ram-frames expects",
        );
    }
    fs::write(dir.0.join("boot.pgz"), program(3)).unwrap();
    dir.reject(
        &[
            "boot.pgz",
            "--frames",
            "0",
            "--ram-frames",
            "2097151:2",
            "--wav",
            "bad.wav",
        ],
        "exceeds physical RAM",
    );
    assert!(!dir.0.join("bad.wav").exists());
}

#[test]
fn core1x_ram_stream_uses_physical_sram_windows() {
    let dir = WorkDir::new();
    let mut pgz = program(3);
    let entry = pgz.split_off(pgz.len() - 6);
    for bank in [0, 0x20, 0x40, 0x60] {
        pgz.extend([0, 3, bank, 2, 0, 0, bank, 0xff]);
    }
    pgz.extend(entry);
    fs::write(dir.0.join("banks.pgz"), pgz).unwrap();
    // Sparse records must not silently alias flat RAM on the default core.
    dir.reject(&["banks.pgz", "--frames", "1"], "valid with --core1x");
    for bank in [0u8, 0x20, 0x40, 0x60] {
        let start = (usize::from(bank) << 16) + 0x300;
        let stream = dir.run(&[
            "banks.pgz",
            "--frames",
            "1",
            "--ram-frames",
            &format!("{start}:2"),
            "--core1x",
        ]);
        assert!(stream.status.success(), "{stream:?}");
        assert_eq!(stream.stdout, [bank, 0xff]);
    }
    for hole in [
        "524287:2",
        "524288:1",
        "15728640:1",
        &format!("1:{}", usize::MAX),
        &format!("{}:1", usize::MAX),
    ] {
        dir.reject(
            &[
                "--core1x",
                "banks.pgz",
                "--frames",
                "1",
                "--ram-frames",
                hole,
            ],
            "exceeds physical RAM window",
        );
    }
}

#[test]
fn turbo_key_is_validated_and_never_changes_headless_timing() {
    let work = WorkDir::new();
    work.reject(&["--turbo-key", "NoSuchKey"], "unknown turbo key");
    fs::write(work.0.join("test.pgz"), program(3)).unwrap();
    fs::write(work.0.join("test.keys"), "0 ] down\n1 ] up\n").unwrap();
    let args = [
        "test.pgz",
        "--frames",
        "3",
        "--keys",
        "test.keys",
        "--ram-frames",
        "8192:32",
    ];
    let normal = work.run(&args);
    let turbo = work.run(&[&args[..], &["--turbo-key", "RightBracket"]].concat());
    assert!(normal.status.success() && turbo.status.success());
    assert_eq!(normal.stdout.len(), 96);
    assert_eq!(normal.stdout, turbo.stdout);
    assert_eq!(normal.stderr, turbo.stderr);
}

#[test]
fn fpga_selection_sets_the_machine_id_and_cpu_budget_but_preserves_sound_duration() {
    let dir = WorkDir::new();
    // Run the same guest on each core. Read the machine ID the way BASIC
    // does, then stop so that there is no instruction overshoot.
    let code = [0xad, 0xa7, 0xd6, 0x85, 0x30, 0xdb];
    fs::write(dir.0.join("id.pgz"), pgz(3, &code)).unwrap();
    for (flags, id, cycles) in [
        (&[][..], 0x91, 420000),
        (&["--core2x"], 0x91, 420000),
        (&["--core1x"], 0x11, 210000),
        (&["--cpu-2x"], 0x11, 420000),
        (&["--core1x", "--cpu-2x"], 0x11, 420000),
    ] {
        let mut args = vec![
            "id.pgz",
            "--frames",
            "2",
            "--ram-frames",
            "48:1",
            "--wav",
            "two.wav",
        ];
        args.extend_from_slice(flags);
        let result = dir.run(&args);
        let summary = String::from_utf8(result.stderr).unwrap();
        assert!(result.status.success(), "{flags:?}: {summary}");
        assert_eq!(result.stdout, [id, id], "{flags:?}");
        assert!(
            summary.contains(&format!("2 frames, {cycles} cycles,")),
            "{flags:?}: {summary}"
        );
        assert_eq!(
            fs::metadata(dir.0.join("two.wav")).unwrap().len(),
            44 + 1600 * 4
        );
    }
}

#[test]
fn mouse_and_keys_reach_separate_ps2_fifos_on_the_same_refresh() {
    let dir = WorkDir::new();
    let code = [
        0xa9, 0xf4, 0x8d, 0x41, 0xd6, // enable mouse reports
        0xa9, 8, 0x8d, 0x40, 0xd6, 0x9c, 0x40, 0xd6, 0xad, 0x43, 0xd6, 0x8d, 0x00,
        0x03, // response at $0300
        0xad, 0x44, 0xd6, 0x29, 1, 0xd0, 6, // keyboard empty?
        0xad, 0x42, 0xd6, 0x8d, 0x01, 0x03, // key at $0301
        0xad, 0x44, 0xd6, 0x29, 2, 0xd0, 0xec, // mouse empty?
        0xad, 0x43, 0xd6, 0x8d, 0x02, 0x03, // packet at $0302
        0xad, 0x43, 0xd6, 0x8d, 0x03, 0x03, 0xad, 0x43, 0xd6, 0x8d, 0x04, 0x03, 0x80, 0xd8,
    ];
    fs::write(dir.0.join("input.pgz"), pgz(3, &code)).unwrap();
    fs::write(dir.0.join("keys"), "1 A down\n3 Space down\n").unwrap();
    fs::write(
        dir.0.join("mouse"),
        "0 162 99 0\n1 159 104 1 # Drag\n\n2 159 104 2\n3 159 104 0\n",
    )
    .unwrap();
    let out = dir.run(&[
        "input.pgz",
        "--frames",
        "4",
        "--mouse",
        "mouse",
        "--keys",
        "keys",
        "--ram-frames",
        "768:5",
    ]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        out.stdout,
        [
            0xfa, 0, 8, 2, 1, 0xfa, 0x1c, 0x39, 0xfd, 0xfb, 0xfa, 0x1c, 10, 0, 0, 0xfa, 0x29, 8, 0,
            0,
        ]
    );
}

#[test]
fn mouse_replays_are_validated_before_boot_and_protected_from_overwrite() {
    let dir = WorkDir::new();
    dir.reject(&["--mouse", "points"], "--mouse requires --frames");
    let args = ["--frames", "1", "--mouse", "points"];
    dir.reject(&args, "points");
    for invalid in [
        "2 0 0 1",
        "3 320 0 2",
        "4 -1 0 0",
        "4 0 200 0",
        "5 0 -1 2",
        "5 0 0 4",
        "5 0 0 -1",
        "5 0 0",
        "5 0 0 0 extra",
    ] {
        fs::write(dir.0.join("points"), format!("3 319 199 3\n{invalid}")).unwrap();
        dir.reject(&args, "points:2:");
    }
    fs::write(dir.0.join("points"), "0 0 0 0").unwrap();
    dir.reject(
        &[&args[..], &["--png", "./points"]].concat(),
        "must differ from all input paths",
    );
}

#[test]
fn sd_out_exports_guest_sector_writes_and_preserves_the_original() {
    let dir = WorkDir::new();
    // Select card, leave idle via CMD55/ACMD41, write sector 1 with CMD24.
    let mut code = vec![0xa9, 1, 0x8d, 0, 0xdd];
    let mut spi = vec![
        0x77, 0, 0, 0, 0, 1, 0xff, 0x69, 0x40, 0, 0, 0, 1, 0xff, 0x58, 0, 0, 0, 1, 1, 0xff, 0xfe,
    ];
    let payload: Vec<_> = (0u8..=255).cycle().take(512).collect();
    spi.extend(&payload);
    spi.extend([0xff, 0xff, 0xff, 0xff]); // CRC and response
    for byte in spi {
        code.extend([0xa9, byte, 0x8d, 1, 0xdd]);
    }
    code.push(0xdb);
    fs::write(dir.0.join("write.pgz"), pgz(3, &code)).unwrap();
    fs::write(dir.0.join("card.img"), [0x5a; 1024]).unwrap();
    let args = ["write.pgz", "--frames", "1", "--sd", "card.img"];
    let run = dir.run(&args);
    assert!(run.status.success(), "{run:?}");
    assert_eq!(fs::read(dir.0.join("card.img")).unwrap(), [0x5a; 1024]);
    let export = [&args[..], &["--sd-out", "saved.img"]].concat();
    dir.reject(
        &[&export[..], &["--expect", "missing"]].concat(),
        "missing screen text",
    );
    assert!(!dir.0.join("saved.img").exists());
    let run = dir.run(&export);
    assert!(run.status.success(), "{run:?}");
    assert_eq!(fs::read(dir.0.join("card.img")).unwrap(), [0x5a; 1024]);
    let saved = fs::read(dir.0.join("saved.img")).unwrap();
    assert_eq!(&saved[..512], &[0x5a; 512]);
    assert_eq!(saved[512..], payload);
}

#[test]
fn sd_out_never_overwrites_an_existing_path_or_shares_an_output() {
    let dir = WorkDir::new();
    dir.reject(&["--sd-out", "saved.img"], "--sd-out requires --sd");
    fs::write(dir.0.join("boot.pgz"), program(3)).unwrap();
    fs::write(dir.0.join("card.img"), [0; 512]).unwrap();
    fs::write(dir.0.join("other.img"), b"keep").unwrap();
    let args = ["boot.pgz", "--frames", "1", "--sd", "card.img", "--sd-out"];
    dir.reject(
        &[&args[..], &["./card.img"]].concat(),
        "must differ from all input paths",
    );
    dir.reject(&[&args[..], &["other.img"]].concat(), "requires a new file");
    assert_eq!(fs::read(dir.0.join("other.img")).unwrap(), b"keep");
    for flag in ["--png", "--wav"] {
        dir.reject(
            &[&args[..], &["saved.img", flag, "./saved.img"]].concat(),
            "must use different paths",
        );
        assert!(!dir.0.join("saved.img").exists());
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("missing", dir.0.join("link.img")).unwrap();
        dir.reject(&[&args[..], &["link.img"]].concat(), "requires a new file");
        assert!(!dir.0.join("missing").exists());
    }
}

fn add_segment(image: &mut Vec<u8>, address: u32, bytes: &[u8]) {
    let entry = image.split_off(image.len() - 6);
    image.extend(&address.to_le_bytes()[..3]);
    image.extend(&(bytes.len() as u32).to_le_bytes()[..3]);
    image.extend(bytes);
    image.extend(entry);
}

fn write8(code: &mut Vec<u8>, address: u16, value: u8) {
    code.extend([0xa9, value, 0x8d]);
    code.extend(address.to_le_bytes());
}

#[test]
fn fpga_features_follow_the_selected_core_even_at_the_same_cpu_speed() {
    let dir = WorkDir::new();
    let mut code = Vec::new();
    // Put the results in one snapshot at $0300. The 1x core treats the
    // word flag as reserved, sees one sprite bank and has no line engine.
    for (address, value) in [
        (0xdf01, 0xaa),
        (0xdf02, 0x34),
        (0xdf03, 0x12),
        (0xdf09, 3),
        (0xdf0c, 2),
        (0xdf00, 0xc5),
        (0xd101, 2),
        (0xd102, 3),
        (0xd00a, 1),
        (0xd181, 0x55),
        (0xd180, 3),
        (0xd00a, 0),
        (0xd900, 7),
        (1, 0x40),
        (0xd900, 9),
        (1, 0),
        // Select the floating-point unit's constant 1.0 output.
        (0xde81, 3),
        // Set SRAM_EN and try to select the other sprite bank again.
        (0, 8),
        (1, 0x40),
    ] {
        write8(&mut code, address, value);
    }
    for (i, address) in [0u16, 1, 0xde8b, 0xd307].into_iter().enumerate() {
        code.push(0xad); // LDA absolute
        code.extend(address.to_le_bytes());
        code.extend([0x8d, 3 + i as u8, 3]); // STA $0303+i
    }
    write8(&mut code, 1, 0);
    code.extend([0xad, 0x00, 0xd9, 0x8d, 7, 3, 0xdb]);
    fs::write(dir.0.join("features.pgz"), pgz(3, &code)).unwrap();
    let snapshot = |flags: &[&str]| {
        let mut args = vec!["features.pgz", "--frames", "1", "--ram-frames", "768:8"];
        args.extend_from_slice(flags);
        let result = dir.run(&args);
        assert!(result.status.success(), "{flags:?}: {result:?}");
        result.stdout
    };
    let enhanced = [0x34, 0x12, 0x55, 8, 0x40, 0x3f, 0x0a, 7];
    let legacy = [0xaa, 0xaa, 0, 0, 0, 0, 0, 9];
    assert_eq!(snapshot(&[]), enhanced);
    assert_eq!(snapshot(&["--core2x"]), enhanced);
    assert_eq!(snapshot(&["--core1x"]), legacy);
    assert_eq!(snapshot(&["--cpu-2x"]), legacy);
}

#[test]
fn core2x_pgz_and_ram_stream_can_cross_an_sram_quarter() {
    let dir = WorkDir::new();
    let mut image = pgz(3, &[0xdb]);
    add_segment(&mut image, 0x07_ffff, &[0x5a, 0xa5]);
    fs::write(dir.0.join("edge.pgz"), image).unwrap();
    let args = ["edge.pgz", "--ram-frames", "524287:2", "--frames", "1"];
    let default = dir.run(&args);
    assert!(default.status.success(), "{default:?}");
    assert_eq!(default.stdout, [0x5a, 0xa5]);
    let explicit = dir.run(&[&args[..], &["--core2x"]].concat());
    assert!(explicit.status.success(), "{explicit:?}");
    assert_eq!(explicit.stdout, default.stdout);
    assert_eq!(explicit.stderr, default.stderr);
    dir.reject(&[&args[..], &["--core1x"]].concat(), "exceeds physical RAM");
    dir.reject(
        &["edge.pgz", "--core1x", "--frames", "1"],
        "outside a K2 SRAM window",
    );
}

#[test]
fn core2x_pgz_displays_128_colors_and_pollable_hardware_lines() {
    let dir = WorkDir::new();
    let mut code = Vec::new();
    let mut art = Vec::new();
    write8(&mut code, 0, 8);
    write8(&mut code, 0xd000, 0x2c);
    write8(&mut code, 0xd100, 1);
    write8(&mut code, 0xd103, 8);
    write8(&mut code, 1, 1);
    write8(&mut code, 0xd000 + 4 * 225 + 1, 255);
    for n in 1..=128 {
        write8(&mut code, 0xd002 + 4 * n, n as u8);
        art.extend([n as u8; 64]);
    }
    for n in 0..128u16 {
        if n % 64 == 0 {
            write8(&mut code, 1, n as u8);
        }
        let base = 0xd900 + (n % 64) * 8;
        let [lo, hi] = (n * 64).to_le_bytes();
        let [x, xh] = (32 + n % 16 * 20).to_le_bytes();
        let [y, yh] = (32 + n / 16 * 30).to_le_bytes();
        for (i, v) in [0x61, lo, hi, 16, x, xh, y, yh].into_iter().enumerate() {
            write8(&mut code, base + i as u16, v);
        }
    }
    for enable in [0, 1] {
        let mut part = code.clone();
        write8(&mut part, 0xd00a, enable);
        for (i, v) in [225, 0, 0, 63, 1, 239, 239].into_iter().enumerate() {
            write8(&mut part, 0xd181 + i as u16, v);
        }
        write8(&mut part, 0xd180, 3);
        part.extend([0xad, 0x80, 0xd1, 0x30, 0xfb]); // BMI while busy
        write8(&mut part, 0xd00d, 7); // visible only if polling finishes
        part.push(0xdb); // STP keeps the cycle count exact.
        let mut image = pgz(3, &part);
        add_segment(&mut image, 0x10_0000, &art);
        fs::write(dir.0.join("banks.pgz"), image).unwrap();
        let run = dir.run(&["banks.pgz", "--core2x", "--frames", "1", "--rgb-frames"]);
        let status = String::from_utf8(run.stderr).unwrap();
        assert!(run.status.success(), "{status}");
        assert!(status.contains("1 frames, 210000 cycles,"), "{status}");
        assert_eq!(run.stdout.len(), 640 * 480 * 3);
        let pixel = |x: usize, y: usize| {
            let at = 3 * (y * 640 + x);
            &run.stdout[at..at + 3]
        };
        for n in 0..128 {
            let value = if enable == 1 && n >= 64 {
                [0, 0, 7]
            } else {
                [n as u8 + 1, 0, 0]
            };
            assert_eq!(pixel(n % 16 * 40, n / 16 * 60), &value, "slot {n}");
        }
        for x in 0..640 {
            let value = if enable == 1 { [0, 255, 0] } else { [0, 0, 7] };
            assert_eq!(pixel(x, 479), &value);
        }
    }
}

#[test]
fn core2x_text_and_ram_streams_use_the_contiguous_memory_map() {
    let dir = WorkDir::new();
    let mut code = Vec::new();
    for (port, value) in [
        (0, 8),
        (0xd001, 0x40),
        (0xd300, 1),
        (0xd306, 0x10),
        (0xd30a, 0x11),
    ] {
        write8(&mut code, port, value);
    }
    // Put a character into the second cell with a long CPU store.
    code.extend([0xa9, b'2', 0x8f, 2, 0, 0x10, 0x80, 0xfe]);
    let mut image = pgz(3, &code);
    add_segment(&mut image, 0x10_0000, &[b'K', 0, b'?', 0]);
    fs::write(dir.0.join("flat.pgz"), image).unwrap();
    let run = dir.run(&[
        "--core2x", "flat.pgz", "--frames", "1", "--expect", "K2", "--text",
    ]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(
        String::from_utf8(run.stdout).unwrap().lines().nth(1),
        Some("K2")
    );
    let run = dir.run(&[
        "flat.pgz",
        "--ram-frames",
        "1048576:4",
        "--core2x",
        "--frames",
        "1",
    ]);
    assert_eq!(run.stdout, [b'K', 0, b'2', 0]);
    dir.reject(
        &["flat.pgz", "--core1x", "--frames", "1"],
        "valid with --core2x",
    );
}
