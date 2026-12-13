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
    let mut bytes = vec![if width == 3 { b'Z' } else { b'z' }];
    for segment in [code.as_slice(), &[]] {
        bytes.extend(&0x2000u32.to_le_bytes()[..width]);
        bytes.extend(&(segment.len() as u32).to_le_bytes()[..width]);
        bytes.extend(segment);
    }
    bytes
}

#[test]
fn cold_boot_prints_the_guest_text_and_writes_an_rgb_screenshot() {
    let dir = WorkDir::new();
    fs::write(dir.0.join("boot.pgz"), program(3)).unwrap();
    let output = dir.run(&[
        "boot.pgz",
        "--frames",
        "1",
        "--text",
        "--expect",
        "K2\n OK",
        "--png",
        "screen.png",
    ]);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.lines().next().unwrap().contains("105000 cycles"),
        "{text}"
    );
    assert_eq!(text.lines().skip(1).collect::<Vec<_>>(), ["K2", " OK"]);

    let png = fs::File::open(dir.0.join("screen.png")).unwrap();
    let mut reader = png::Decoder::new(png).read_info().unwrap();
    let mut rgb = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut rgb).unwrap();
    assert_eq!((frame.width, frame.height), (640, 480));
    assert_eq!(frame.color_type, png::ColorType::Rgb);
    assert_eq!(frame.bit_depth, png::BitDepth::Eight);
    for (i, pixel) in rgb[..frame.buffer_size()].chunks_exact(3).enumerate() {
        let lit = i % 640 < 2 && i / 640 < 2;
        assert_eq!(
            pixel,
            if lit { [0xa7, 0x55, 0x11] } else { [0; 3] },
            "pixel {i}"
        );
    }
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
    dir.reject(&["--frames", "-1"], "invalid frame count");
    dir.reject(&["--frames", "1", "--png"], "--png requires a value");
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
