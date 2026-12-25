//! Frame-indexed input. Both devices share the guest-visible PS/2
//! controller with the interactive window.
use crate::{keyboard::Keyboard, mouse::Mouse};
use minifb::Key;
use std::{collections::VecDeque, fs, path::Path};

#[derive(Default)]
pub struct Replay(VecDeque<(u64, KeyEvent)>);

struct KeyEvent {
    key: Key,
    pressed: bool,
}

#[derive(Default)]
pub struct MouseReplay(VecDeque<(u64, MouseEvent)>);

struct MouseEvent {
    x: i16,
    y: i16,
    buttons: u8,
}

fn load<T>(path: &Path, parse: fn(&str) -> Result<T, String>) -> Result<T, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse(&text).map_err(|e| format!("{}:{e}", path.display()))
}

fn events<T>(
    text: &str,
    parse: impl Fn(&[&str]) -> Result<T, &'static str>,
) -> Result<VecDeque<(u64, T)>, String> {
    let mut events = VecDeque::new();
    let mut previous = 0;
    for (line, source) in text.lines().enumerate() {
        let source = source.split_once('#').map_or(source, |(s, _)| s).trim();
        if source.is_empty() {
            continue;
        }
        let error = |reason: &str| format!("{}: {reason} in {source:?}", line + 1);
        let mut fields = source.split_ascii_whitespace();
        let frame = fields
            .next()
            .unwrap_or_default()
            .parse::<u64>()
            .map_err(|_| error("invalid frame"))?;
        if frame < previous {
            return Err(error("frames must be in chronological order"));
        }
        previous = frame;
        let event = parse(&fields.collect::<Vec<_>>()).map_err(error)?;
        events.push_back((frame, event));
    }
    Ok(events)
}

impl Replay {
    pub fn load(path: &Path) -> Result<Self, String> {
        load(path, Self::parse)
    }

    fn parse(text: &str) -> Result<Self, String> {
        events(text, |fields| {
            let &[name, action] = fields else {
                return Err("expected FRAME KEY down|up");
            };
            let key = key(name).ok_or("unknown key")?;
            let pressed = match action {
                "down" => true,
                "up" => false,
                _ => return Err("expected down or up"),
            };
            Ok(KeyEvent { key, pressed })
        })
        .map(Self)
    }

    pub fn inject(&mut self, frame: u64, keyboard: &mut Keyboard) {
        while let Some((_, event)) = self.0.pop_front_if(|(when, _)| *when == frame) {
            keyboard.key(event.key, event.pressed);
        }
    }
}

impl MouseReplay {
    pub fn load(path: &Path) -> Result<Self, String> {
        load(path, Self::parse)
    }

    fn parse(text: &str) -> Result<Self, String> {
        events(text, |fields| {
            let &[x, y, buttons] = fields else {
                return Err("expected FRAME X Y BUTTONS");
            };
            let x = x
                .parse::<i16>()
                .ok()
                .filter(|v| (0..320).contains(v))
                .ok_or("expected X in 0..319")?;
            let y = y
                .parse::<i16>()
                .ok()
                .filter(|v| (0..200).contains(v))
                .ok_or("expected Y in 0..199")?;
            let buttons = buttons
                .parse::<u8>()
                .ok()
                .filter(|v| *v < 4)
                .ok_or("expected BUTTONS in 0..3")?;
            Ok(MouseEvent { x, y, buttons })
        })
        .map(Self)
    }

    pub fn inject(&mut self, frame: u64, mouse: &mut Mouse, margin: i16) {
        while let Some((_, event)) = self.0.pop_front_if(|(when, _)| *when == frame) {
            mouse.point(event.x, event.y + margin, event.buttons);
        }
    }
}

pub(crate) fn key(name: &str) -> Option<Key> {
    use Key::*;
    const DIGITS: [Key; 10] = [Key0, Key1, Key2, Key3, Key4, Key5, Key6, Key7, Key8, Key9];
    const LETTERS: [Key; 26] = [
        A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    ];
    Some(match name.to_ascii_lowercase().as_bytes() {
        [c @ b'0'..=b'9'] => DIGITS[(c - b'0') as usize],
        [c @ b'a'..=b'z'] => LETTERS[(c - b'a') as usize],
        b"left" => Left,
        b"right" => Right,
        b"up" => Up,
        b"down" => Down,
        b"space" => Space,
        b"enter" => Enter,
        b"escape" => Escape,
        b"backspace" => Backspace,
        b"[" | b"leftbracket" => LeftBracket,
        b"]" | b"rightbracket" => RightBracket,
        b"tab" => Tab,
        b"leftshift" => LeftShift,
        b"rightshift" => RightShift,
        b"leftctrl" => LeftCtrl,
        b"rightctrl" => RightCtrl,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expect_bytes(keyboard: &mut Keyboard, bytes: &[u8]) {
        for &byte in bytes {
            assert_eq!(keyboard.read(0xd642), Some(byte));
        }
        assert!(!keyboard.irq_pending());
    }

    #[test]
    fn bracket_shortcuts_send_make_and_break_codes() {
        let mut replay =
            Replay::parse("1 [ down\n1 LeftBracket up\n2 RightBracket down\n2 ] up").unwrap();
        let mut keyboard = Keyboard::default();
        replay.inject(1, &mut keyboard);
        expect_bytes(&mut keyboard, &[0x54, 0xf0, 0x54]);
        replay.inject(2, &mut keyboard);
        expect_bytes(&mut keyboard, &[0x5b, 0xf0, 0x5b]);
    }

    #[test]
    fn holds_and_releases_use_the_guest_ps2_queue() {
        let mut replay = Replay::parse(
            "# Start\r\n0 5 down\n1 5 up\n1 1 down\n2 1 up\n\n\
             3 RIGHT down  # Hold direction\n3 Space down\n5 Space up\n6 Right up",
        )
        .unwrap();
        let mut k = Keyboard::default();
        let expected: &[&[u8]] = &[
            &[0x2e],
            &[0xf0, 0x2e, 0x16],
            &[0xf0, 0x16],
            &[0xe0, 0x74, 0x29],
            &[], // Held keys do not generate automatic repeats.
            &[0xf0, 0x29],
            &[0xe0, 0xf0, 0x74],
            &[],
        ];
        for (frame, bytes) in expected.iter().enumerate() {
            replay.inject(frame as u64, &mut k);
            expect_bytes(&mut k, bytes);
        }
    }

    #[test]
    fn invalid_input_includes_the_source_line() {
        for invalid in [
            "1 5 down", // Time would go backwards.
            "3 space tap",
            "3 missing down",
            "3 1",
            "3 up down extra",
            "-1 2 up",
            "18446744073709551616 2 up",
        ] {
            let result = Replay::parse(&format!("\n2 R down\n{invalid}"));
            let Err(message) = result else {
                panic!("accepted {invalid:?}");
            };
            assert!(message.starts_with("3: "), "{message}");
            assert!(message.contains(invalid), "{message}");
        }
    }
}
