# Wildbits K2 emulator

**k2emu** is a native Rust emulator for the Wildbits K2. It defaults to the
65816 Core2x FPGA. Use it to boot SuperBASIC, run a bare-metal PGZ program
or check a program's screen after an exact number of video frames. The windowed
and headless runners use the same CPU, memory map and peripheral models.

## Boot the K2

Install stable Rust, Git, Make and Python 3. On Linux, the default build
also uses X11 and ALSA development packages. On Debian or Ubuntu install
`build-essential pkg-config libx11-dev libasound2-dev`.

```sh
git clone https://github.com/cc8b/wildbitsk2-emu.git
cd wildbitsk2-emu
make run
```

At the BASIC prompt, type `PRINT 1234` and press Enter. The keyboard follows
physical US key positions. Escape goes to the guest. Close the window to exit.

When a guest enables its [PS/2 mouse](docs/mouse.md), move the pointer over
the bitmap to use the guest cursor. Pointer tracking follows window size
and rotation. Leaving the bitmap or switching windows releases both buttons.

For a 320 × 200 program, add `--crop-200` to show just its 640 × 400
active dots. This removes the 40 scanlines above and below the picture
before rotation. The window, mouse, PNGs and RGB streams use the same
view. The default remains 640 × 480 for full-height programs.

Use `--portrait-240` to preview a program designed for **240 × 320**
graphics on native Core2x. Each bitmap row occupies 240 bytes. The emulator
composes tiles, sprites and bitmaps in those coordinates, then repeats
the first pixel and line of each pair twice and the second once. This
centers a 360 × 480 picture in columns 140–499 of a 640 × 480 display.

```sh
target/release/k2emu demo.pgz --core2x --portrait-240
```

This experimental host option takes effect in pure 60 Hz graphics and
adds no guest register. Text, text overlays and 70 Hz modes use their
normal display. The flag requires native Core2x and is incompatible with
`--compat`. Any requested crop or rotation applies after scaling.

### Choose the FPGA

Both the window and headless runner use **Core2x** by default. Select the
core explicitly for a reproducible run. The same flags work with firmware
and standalone PGZ files.

```sh
target/release/k2emu --core2x
target/release/k2emu --core1x
make run K2_OPTIONS=--core1x
```

| Option | CPU | Machine ID at `$D6A7` | PGZ, DMA and RAM snapshot addresses |
| --- | --- | --- | --- |
| `--core2x` (default) | 12.6 MHz | `$91` | Contiguous `$000000–$1FFFFF` |
| `--core1x` | 6.3 MHz | `$11` | Four 512 KiB windows starting at banks `$00`, `$20`, `$40`, `$60` |
| `--cpu-2x` | 12.6 MHz | `$11` | Same windows and devices as `--core1x` |

For older scripts, `--cpu-2x` implies `--core1x`. Combining either legacy
option with `--core2x` is an error. The CPU gets 400 clocks per scanline
at 12.6 MHz and 200 at 6.3 MHz. Video, timers and audio keep their own rates.

Core2x starts with the bank-zero MMU active. Set bit 3 of `$0000`
(`SRAM_EN`) to address SRAM directly from the CPU. The I/O and flash
overlays move independently using bits 4 and 5 of `$0001`. The
[Core2x register guide](docs/core2x.md) covers these controls and the
extra video, DMA and math features.

For interactive testing, add `--turbo-key RightBracket` to run at four times
normal speed while holding **]**. Audio speeds up with the game
and returns to normal on release. Use any [replay key name](docs/keys.md).
Only the interactive window reserves the selected key. Without this option
all keys go to the guest. Headless replays always use normal timing.

`make run` builds the release executable and runs [firmware.py](firmware.py).
The first boot downloads only the MMU flash and font from
[Foenijs](https://www.white-flame.com/foenijs/?model=f256k2). The installer
checks the size and SHA-256 of each file, reuses verified copies in
`build/firmware/` and leaves existing files intact if they differ. No
firmware, fonts or disk images are included in this repository.

To use your own 512 KiB flash image and 2 KiB font, skip the installer.

```sh
cargo build --release --locked
target/release/k2emu --flash path/to/flash2.bin --font path/to/f256jr_std-charset.fnt
```

If you move the binary, set `K2EMU_FIRMWARE` to a directory containing
`flash2.bin` and `f256jr_std-charset.fnt`. Explicit paths take precedence.
Build with `--no-default-features` to omit the audio device dependency.

## Run a program

```sh
target/release/k2emu demo.pgz
target/release/k2emu demo.pgz --frames 120 --text --png screen.png
target/release/k2emu demo.pgz --rotate right
target/release/k2emu --sd card.img
```

A positional PGZ file starts a **cold load**. This path needs no flash or
font. The program owns the machine and must supply any required font data,
display setup, interrupt vectors and native-mode startup. To preload a font,
add `--font FILE`. Programs that depend on an operating system should boot
the firmware and load from an SD image instead.

The loader accepts `Z` (24-bit) and `z` (32-bit) address and length fields.
It checks every SRAM segment before changing RAM. A single zero-length
record selects an entry inside the loaded data in CPU bank zero. The entry
must be visible at reset, outside the MMU registers at $0000–$0001 and
the I/O window at $C000–$DFFF. The CPU starts in its reset emulation mode.

`--sd` mounts a **private in-memory copy** of a raw image made of 512-byte
sectors. Guest writes disappear at exit by default. To keep a session,
pass `--sd-out` and a **new file name**. Close the window normally or
complete a successful headless run to save the full image. Existing paths
are refused. The input image stays intact. Only complete sector writes
reach the saved image.

```sh
target/release/k2emu demo.pgz --sd card.img --sd-out session.img
target/release/k2emu demo.pgz --sd session.img --sd-out next-session.img
```

## Reproduce a run

```sh
make test
make check
make test-basic
target/release/k2emu --frames 150 --expect SuperBASIC --text --png build/ready.png
```

- `make test` runs the board, CPU integration, device, loader and installer
  tests with synthetic inputs. It needs no firmware.
- `make check` runs rustfmt, Clippy and the silent build's tests.
- `make test-basic` boots the verified firmware on both cores, checks the
  hardware banner and sends `PRINT 1234` through the PS/2 keyboard.
  Inspect `build/boot.png` and `build/boot-core1x.png` for the final screens.
- `--frames N` runs headless with no window or audio device. `--expect`
  searches the text plane and returns a failing exit status if the string
  is absent. `--png` captures the composited video output. `--check-basic`
  runs the keyboard check first, then any extra frames requested.
- [Keyboard replays](docs/keys.md) send a sequence of key presses and
  releases at fixed refreshes with `--frames N --keys input.keys`.
- [Mouse replays](docs/mouse.md) use `--frames N --mouse input.mouse`.
  Combine them with `--keys` to test keyboard shortcuts during a drag.
- [Portrait monitors](docs/rotate.md) use `--rotate right` or
  `--rotate left` for the window, PNG and video stream.
- [Frame comparisons](docs/frames.md) use `--frames N --rgb-frames` to
  stream every completed screen to a test program as packed RGB24.
  Use [RAM snapshots](docs/frames.md#measure-game-updates-independently-of-drawing)
  with `--frames N --ram-frames START:LEN` to measure how often game state
  advances during a replay.

### Live sound

The interactive runner schedules 60 or 70 guest refreshes per second from
a monotonic clock. If a window update takes too long, it runs the elapsed
refreshes before presenting the latest picture. Timers, game code and
audio all advance during catch-up, including when sound is disabled.
The audio queue holds about 100 ms in reserve. After a longer stall,
the synth continues from its current position and expired audio is skipped.
Headless replay still executes the exact requested number of refreshes.

`make build` enables the following synths when available. A plain Cargo
build keeps the PSG, piezo and VS1053b. Use Cargo features `midi` and `opl3`
to select the optional backends explicitly.

- MIDI OUT at $DDA1 feeds a local General MIDI instrument at the serial
  port rate. The macOS build uses the Apple DLS synth. Other hosts need
  FluidSynth 2.2 or later, its development files and a GM SoundFont.
  Set `K2_SOUNDFONT` to a local bank to override the default. The monitor
  approximates the SAM2695. Device-specific effects can differ and no
  messages are sent to external devices.
- The OPL3 backend builds the YMF262 from the sibling X16 emulator's
  vendored ymfm sources. For a separate checkout, set `YMFM_SRC` to
  the directory containing `ymfm_opl.cpp` and pass `--features opl3`
  to Cargo. Both register banks feed the same stereo mixer as the PSGs.

### VS1053b streams

Write a WAV or MP3 file, including its header, to `$D707`. Check the FIFO
at `$D704–$D705` for space. The decoder runs on both cores and keeps
consuming data during silent replays. See the [VS1053b notes](docs/vs1053.md)
for the supported formats, registers and hardware assumptions.

### Record audio during a replay

```sh
target/release/k2emu demo.pgz --frames 600 --keys input.keys --wav replay.wav
```

`--wav FILE` records the enabled voices at 48 kHz as signed 16-bit
stereo PCM. It uses the same mixer as the live window and works in a
`--no-default-features` build. Each 60 Hz refresh produces 800 stereo
sample pairs. A change to 70 Hz preserves fractional samples between
refreshes. The mixer advances to each PSG or piezo write, so even a pulse
that starts and ends on the same scanline contributes to the recording.
Writes use the instruction's start time. The exact bus cycle within that
instruction is still approximate.

Use `--frames N` to set the recording length. If `--check-basic` is also
present, recording begins after the firmware check. Add `--rgb-frames`
to capture the same interval on the video pipe. Use separate paths for
the WAV, PNG, SD export and all input files. Existing WAV and PNG files
are replaced.

## Hardware coverage

| Component | Current model |
| --- | --- |
| CPU and bus | [m65c816](https://crates.io/crates/m65c816), four MMU tables, 2 MiB of SRAM, flash reads, paged I/O and Core2x flat addressing |
| Video | Text, fonts, palettes, cursor, borders, bitmaps, tilemaps and 64 sprites. Core2x adds memory text, flips, 128 sprites and line drawing. The output is 640 × 480 with the 400-line mode centered. |
| Timing | 6.3 or 12.6 MHz, 200 or 400 clocks per scanline, 525 or 450 lines, frame and line IRQs, interval timers and an emulated RTC |
| Devices | PS/2 keyboard and two-button mouse, SDHC over SPI, DMA fill and copy, arithmetic registers and deterministic random data. Core2x adds word DMA and floating-point math. |
| Sound | Stereo SN76489 pair, mono routing, piezo, VS1053b WAV and MP3 playback, optional YMF262 and MIDI OUT monitor |

This is a development emulator. It samples video at frame end, so mid-frame
palette and layer changes cannot reproduce raster effects. DMA and SPI transfers
complete synchronously. The real-time clock starts from a fixed date.
Memory wait states, DMA contention, the integrated keyboard matrix, joystick,
SID, OPL timers, MIDI IN and SysEx are outside the current model. Timing-sensitive programs
still need checks on hardware.

The [F256 programming manual](https://github.com/pweingar/C256jrManual/blob/main/tex/f256jr_ref.pdf)
and the [K2 memory map](https://f256wiki.wildbitscomputing.com/index.php/Memory_Management)
describe the register interfaces. Start with [board.rs](src/board.rs) for
address translation, IRQs and the frame loop, and [main.rs](src/main.rs)
for the two boot paths. Each device module includes its own regression tests.
