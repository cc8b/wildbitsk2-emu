//! Optional hardware voices. All access is on the emulation thread.
//! The FM chip produces one sample per 288 master clocks. Use that
//! same rendering rate for the GM monitor, even under fast forward.
use std::{ffi::c_void, ptr::NonNull};

pub(super) const CRYSTAL: u64 = 14_318_180;
pub(super) const DIVIDER: u64 = 288;

#[cfg(feature = "opl3")]
extern "C" {
    fn k2_opl_new() -> *mut c_void;
    fn k2_opl_delete(chip: *mut c_void);
    fn k2_opl_write(chip: *mut c_void, port: u8, value: u8);
    fn k2_opl_tick(chip: *mut c_void, stereo: *mut f32);
}

#[cfg(feature = "midi")]
extern "C" {
    fn k2_gm_new(path: *const std::ffi::c_char, rate: f64) -> *mut c_void;
    fn k2_gm_delete(chip: *mut c_void);
    fn k2_gm_message(chip: *mut c_void, status: u8, a: u8, b: u8);
    fn k2_gm_render(chip: *mut c_void, stereo: *mut f32, frames: i32);
}

#[derive(Default)]
pub(super) struct Chips {
    #[cfg(feature = "opl3")]
    opl: Option<NonNull<c_void>>,
    #[cfg(feature = "midi")]
    gm: Option<NonNull<c_void>>,
    #[cfg(feature = "midi")]
    tried_gm: bool,
    #[cfg(feature = "midi")]
    decoder: super::midi::Decoder,
    #[cfg(feature = "midi")]
    buffer: [[f32; 2]; 32],
    #[cfg(feature = "midi")]
    index: usize,
    pub(super) level: [f32; 2],
}

impl Chips {
    #[cfg(feature = "opl3")]
    pub(super) fn write_opl(&mut self, port: u8, value: u8) {
        // SAFETY: this mixer owns the returned chip until Drop.
        let chip = self.opl.get_or_insert_with(|| {
            NonNull::new(unsafe { k2_opl_new() }).expect("YMF262 allocation")
        });
        unsafe { k2_opl_write(chip.as_ptr(), port, value) }
    }

    #[cfg(feature = "midi")]
    pub(super) fn write_midi(&mut self, byte: u8) {
        let Some([status, a, b]) = self.decoder.push(byte) else {
            return;
        };
        if !self.tried_gm {
            self.tried_gm = true;
            let path = std::env::var("K2_SOUNDFONT").unwrap_or_else(|_| {
                if cfg!(target_os = "macos") {
                    String::new() // system GM bank
                } else {
                    "/usr/share/sounds/sf2/default-GM.sf2".into()
                }
            });
            let name = std::ffi::CString::new(path.as_bytes()).unwrap();
            // SAFETY: the loader consumes the filename synchronously.
            self.gm =
                NonNull::new(unsafe { k2_gm_new(name.as_ptr(), CRYSTAL as f64 / DIVIDER as f64) });
            if self.gm.is_none() {
                eprintln!("k2emu: cannot load the MIDI instrument ({path:?}). Check the host synth or K2_SOUNDFONT.");
            }
        }
        if let Some(chip) = self.gm {
            // SAFETY: the synth remains exclusively owned by this mixer.
            unsafe { k2_gm_message(chip.as_ptr(), status, a, b) }
        }
    }

    pub(super) fn tick(&mut self) {
        self.level = [0.0; 2];
        #[cfg(feature = "opl3")]
        if let Some(chip) = self.opl {
            // SAFETY: one stereo pair is written to level.
            unsafe { k2_opl_tick(chip.as_ptr(), self.level.as_mut_ptr()) }
        }
        #[cfg(feature = "midi")]
        if let Some(chip) = self.gm {
            if self.index == 0 {
                // SAFETY: the buffer is a contiguous array of stereo pairs.
                unsafe {
                    k2_gm_render(
                        chip.as_ptr(),
                        self.buffer.as_mut_ptr().cast(),
                        self.buffer.len() as i32,
                    )
                }
            }
            for (out, v) in self.level.iter_mut().zip(self.buffer[self.index]) {
                *out += v;
            }
            self.index = (self.index + 1) % self.buffer.len();
        }
    }
}

impl Drop for Chips {
    fn drop(&mut self) {
        // SAFETY: release each successful allocation exactly once.
        #[cfg(feature = "opl3")]
        if let Some(chip) = self.opl {
            unsafe { k2_opl_delete(chip.as_ptr()) }
        }
        #[cfg(feature = "midi")]
        if let Some(chip) = self.gm {
            unsafe { k2_gm_delete(chip.as_ptr()) }
        }
    }
}

#[cfg(all(test, feature = "opl3"))]
#[test]
fn high_bank_key_routes_to_the_right_output_and_releases() {
    let mut chips = Chips::default();
    let write = |chips: &mut Chips, reg, value| {
        chips.write_opl(2, reg);
        chips.write_opl(1, value);
    };
    // Enable OPL3, program a sustained sine carrier on channel 9 and
    // select the right output only. The K2 uses a shared data port.
    for (reg, value) in [
        (5, 1),
        (0xc0, 0x20),
        (0x40, 0x3f),
        (0x23, 0x21),
        (0x43, 0),
        (0x63, 0xf0),
        (0x83, 0x0f),
        (0xa0, 0x44),
        (0xb0, 0x32),
    ] {
        write(&mut chips, reg, value);
    }
    let mut peak = 0.0f32;
    for _ in 0..2048 {
        chips.tick();
        assert_eq!(chips.level[0], 0.0);
        peak = peak.max(chips.level[1].abs());
    }
    assert!(peak > 0.01);
    write(&mut chips, 0xb0, 0x12);
    for _ in 0..2048 {
        chips.tick();
    }
    assert!(chips.level[1].abs() < 0.001);
}
