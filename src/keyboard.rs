//! External PS/2 keyboard and shared mouse controller, F256 I/O page 0.
//!
//! Register layout and control pulses follow table 14.1 of the F256 manual.
//! https://raw.githubusercontent.com/pweingar/C256jrManual/main/tex/f256jr_ref.pdf#page=78
//! The host supplies key transitions and repeats. The controller exposes the
//! untranslated PS/2 set 2 byte stream. Firmware handles modifiers and ASCII.
//! https://wiki.osdev.org/PS/2_Keyboard

use crate::mouse::Mouse;
use minifb::Key;
use std::collections::{BTreeSet, VecDeque};

const CTRL: u16 = 0xd640;
const OUT: u16 = 0xd641;
const KBD_IN: u16 = 0xd642;
const MOUSE_IN: u16 = 0xd643;
const STATUS: u16 = 0xd644;

const SEND_KEYBOARD: u8 = 0x02;
const SEND_MOUSE: u8 = 0x08;
const CLEAR_KEYBOARD: u8 = 0x10;
const CLEAR_MOUSE: u8 = 0x20;

const KEYBOARD_EMPTY: u8 = 0x01;
const MOUSE_EMPTY: u8 = 0x02;
const MOUSE_ERROR: u8 = 0x10;
const MOUSE_ACK: u8 = 0x20;
const KEYBOARD_ERROR: u8 = 0x40;
const KEYBOARD_ACK: u8 = 0x80;
const ACK: u8 = 0xfa;
const RESEND: u8 = 0xfe;

#[derive(Debug, Default)]
pub struct Keyboard {
    pub mouse: Mouse,
    held: BTreeSet<Key>,
    matrix_pressed: u16,
    input: VecDeque<u8>,
    control: u8,
    output: u8,
    status: u8,
    parameter: Option<u8>,
    disabled: bool,
    last_byte: Option<u8>,
}

impl Keyboard {
    pub fn read(&mut self, addr: u16) -> Option<u8> {
        Some(match addr {
            CTRL => self.control,
            OUT => self.output,
            KBD_IN => self.input.pop_front().unwrap_or(0),
            MOUSE_IN => self.mouse.read(),
            STATUS => {
                self.status
                    | if self.mouse.irq_pending() {
                        0
                    } else {
                        MOUSE_EMPTY
                    }
                    | if self.input.is_empty() {
                        KEYBOARD_EMPTY
                    } else {
                        0
                    }
            }
            _ => return None,
        })
    }

    pub fn write(&mut self, addr: u16, value: u8) -> bool {
        match addr {
            CTRL => {
                // A complete high-to-low pulse transfers one byte from OUT.
                let falling = self.control & !value;
                self.control = value;
                if falling & CLEAR_KEYBOARD != 0 {
                    self.input.clear();
                }
                if falling & CLEAR_MOUSE != 0 {
                    self.mouse.clear();
                }
                if value & SEND_MOUSE != 0 {
                    self.status &= !(MOUSE_ACK | MOUSE_ERROR);
                }
                if falling & SEND_MOUSE != 0 {
                    self.status |= if self.mouse.command(self.output) {
                        MOUSE_ACK
                    } else {
                        MOUSE_ERROR
                    };
                }
                if value & SEND_KEYBOARD != 0 {
                    self.status &= !(KEYBOARD_ACK | KEYBOARD_ERROR);
                }
                if falling & SEND_KEYBOARD != 0 {
                    self.command(self.output);
                }
            }
            OUT => self.output = value,
            KBD_IN..=STATUS => {} // Read only.
            _ => return false,
        }
        true
    }

    /// The board latches group 0, bit 2. Reading one byte can leave more
    /// bytes waiting, including the remainder of a multi-byte release.
    pub fn irq_pending(&self) -> bool {
        !self.input.is_empty()
    }

    fn receive(&mut self, bytes: &[u8]) {
        // Bound a stalled guest's backlog. Never drop half a break sequence.
        const MAX_BACKLOG: usize = 256;
        if self.input.len() + bytes.len() <= MAX_BACKLOG {
            self.input.extend(bytes);
            self.last_byte = bytes.last().copied();
        }
    }

    fn command(&mut self, byte: u8) {
        // The controller's status bit and the device's protocol reply are
        // separate. Complete transmission synchronously at the control edge.
        self.status |= KEYBOARD_ACK;
        match (self.parameter.take(), byte) {
            (Some(0xf0), 0) => self.receive(&[ACK, 2]), // Read native set.
            (Some(0xf0), 2) => self.receive(&[ACK]),
            (Some(0xed | 0xf3), _) => self.receive(&[ACK]), // LEDs or repeat rate.
            (None, 0xed | 0xf0 | 0xf3) => {
                self.parameter = Some(byte);
                self.receive(&[ACK]);
            }
            (None, 0xee) => self.receive(&[0xee]),
            (None, 0xf2) => self.receive(&[ACK, 0xab, 0x83]), // MF2 keyboard.
            (None, 0xf4..=0xf6) => {
                self.disabled = byte == 0xf5;
                self.receive(&[ACK]);
            }
            (None, 0xfe) => self.receive(&[self.last_byte.unwrap_or(RESEND)]),
            (None, 0xff) => {
                self.disabled = false;
                self.receive(&[ACK, 0xaa]); // Reset and successful self-test.
            }
            _ => {
                self.status = (self.status & !KEYBOARD_ACK) | KEYBOARD_ERROR;
                self.receive(&[RESEND]);
            }
        }
    }

    /// MAME r9's F256K2X samples all active-low rows on a VIA1 port A write.
    /// Columns 0..7 feed VIA1 port B. Column 8 shares VIA0 PB7 with joystick 1.
    pub fn scan_matrix(&mut self, rows: u8) {
        use Key::*;
        #[rustfmt::skip]
        const MATRIX: [[Key; 8]; 8] = [
            [Delete, Enter, Left, F7, F1, F3, F5, Up],
            [Key3, W, A, Key4, Z, S, E, LeftShift],
            [Key5, R, D, Key6, C, F, T, X],
            [Key7, Y, G, Key8, B, H, U, V],
            [Key9, I, J, Key0, M, K, O, N],
            [Minus, P, L, CapsLock, Period, Semicolon, LeftBracket, Comma],
            [Equal, RightBracket, Apostrophe, Home, RightShift, LeftAlt, Tab, Slash],
            [Key1, Backspace, LeftCtrl, Key2, Space, LeftSuper, Q, Escape],
        ];
        self.matrix_pressed = 0;
        for (row, keys) in MATRIX.iter().enumerate() {
            if rows & (1 << row) != 0 {
                continue;
            }
            for (column, key) in keys.iter().enumerate() {
                if self.held.contains(key) {
                    self.matrix_pressed |= 1 << column;
                }
            }
        }
        if rows & 1 == 0 && self.held.contains(&Down)
            || rows & 0x40 == 0 && self.held.contains(&Right)
        {
            self.matrix_pressed |= 0x100;
        }
        if rows & 0x40 == 0 && self.held.contains(&RightAlt) {
            self.matrix_pressed |= 0x20;
        }
        if rows & 0x80 == 0 && self.held.contains(&RightCtrl) {
            self.matrix_pressed |= 4;
        }
    }

    pub fn matrix_port_b(&self, addr: u16) -> u8 {
        match addr {
            0xdb00 => !self.matrix_pressed as u8,
            0xdc00 => 0x7f | ((!self.matrix_pressed >> 1) as u8 & 0x80),
            _ => unreachable!(),
        }
    }

    pub fn key(&mut self, key: Key, pressed: bool) {
        if pressed {
            self.held.insert(key);
        } else {
            self.held.remove(&key);
        }
        if self.disabled {
            return;
        }
        if key == Key::Pause {
            if pressed {
                self.receive(&[0xe1, 0x14, 0x77, 0xe1, 0xf0, 0x14, 0xf0, 0x77]);
            }
            return;
        }
        let Some(code) = scan_code(key) else { return };
        let low = code as u8;
        match (code > 0xff, pressed) {
            (false, true) => self.receive(&[low]),
            (false, false) => self.receive(&[0xf0, low]),
            (true, true) => self.receive(&[0xe0, low]),
            (true, false) => self.receive(&[0xe0, 0xf0, low]),
        }
    }
}

/// Physical US keyboard positions. Extended make codes carry their E0 prefix.
fn scan_code(key: Key) -> Option<u16> {
    use Key::*;
    Some(match key {
        A => 0x1c,
        B => 0x32,
        C => 0x21,
        D => 0x23,
        E => 0x24,
        F => 0x2b,
        G => 0x34,
        H => 0x33,
        I => 0x43,
        J => 0x3b,
        K => 0x42,
        L => 0x4b,
        M => 0x3a,
        N => 0x31,
        O => 0x44,
        P => 0x4d,
        Q => 0x15,
        R => 0x2d,
        S => 0x1b,
        T => 0x2c,
        U => 0x3c,
        V => 0x2a,
        W => 0x1d,
        X => 0x22,
        Y => 0x35,
        Z => 0x1a,
        Key0 => 0x45,
        Key1 => 0x16,
        Key2 => 0x1e,
        Key3 => 0x26,
        Key4 => 0x25,
        Key5 => 0x2e,
        Key6 => 0x36,
        Key7 => 0x3d,
        Key8 => 0x3e,
        Key9 => 0x46,
        F1 => 0x05,
        F2 => 0x06,
        F3 => 0x04,
        F4 => 0x0c,
        F5 => 0x03,
        F6 => 0x0b,
        F7 => 0x83,
        F8 => 0x0a,
        F9 => 0x01,
        F10 => 0x09,
        F11 => 0x78,
        F12 => 0x07,
        Down => 0xe072,
        Up => 0xe075,
        Left => 0xe06b,
        Right => 0xe074,
        PageUp => 0xe07d,
        PageDown => 0xe07a,
        Insert => 0xe070,
        Delete => 0xe071,
        End => 0xe069,
        Home => 0xe06c,
        Menu => 0xe02f,
        LeftAlt => 0x11,
        RightAlt => 0xe011,
        LeftCtrl => 0x14,
        RightCtrl => 0xe014,
        LeftShift => 0x12,
        RightShift => 0x59,
        LeftSuper => 0xe01f,
        RightSuper => 0xe027,
        Backquote => 0x0e,
        Minus => 0x4e,
        Equal => 0x55,
        Backspace => 0x66,
        LeftBracket => 0x54,
        RightBracket => 0x5b,
        Backslash => 0x5d,
        Semicolon => 0x4c,
        Apostrophe => 0x52,
        Comma => 0x41,
        Period => 0x49,
        Slash => 0x4a,
        Escape => 0x76,
        Tab => 0x0d,
        Space => 0x29,
        Enter => 0x5a,
        CapsLock => 0x58,
        ScrollLock => 0x7e,
        NumLock => 0x77,
        NumPad0 => 0x70,
        NumPad1 => 0x69,
        NumPad2 => 0x72,
        NumPad3 => 0x7a,
        NumPad4 => 0x6b,
        NumPad5 => 0x73,
        NumPad6 => 0x74,
        NumPad7 => 0x6c,
        NumPad8 => 0x75,
        NumPad9 => 0x7d,
        NumPadDot => 0x71,
        NumPadSlash => 0xe04a,
        NumPadAsterisk => 0x7c,
        NumPadPlus => 0x79,
        NumPadMinus => 0x7b,
        NumPadEnter => 0xe05a,
        Pause | F13 | F14 | F15 | Unknown | Count => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(k: &mut Keyboard, byte: u8) {
        assert!(k.write(OUT, byte));
        assert!(k.write(CTRL, 2));
        assert!(k.write(CTRL, 0));
    }

    fn check_bytes(k: &mut Keyboard, expected: &[u8]) {
        for &byte in expected {
            assert!(k.irq_pending());
            assert_eq!(k.read(STATUS).unwrap() & 3, 2);
            assert_eq!(k.read(KBD_IN), Some(byte));
        }
        assert!(!k.irq_pending());
        assert_eq!(k.read(STATUS).unwrap() & 3, 3);
    }

    #[test]
    fn keyboard_and_mouse_have_separate_status() {
        let mut k = Keyboard::default();
        assert_eq!(k.read(STATUS), Some(3));
        assert_eq!(k.read(0xd645), None);
        assert!(!k.write(0xd63f, 0));
        k.key(Key::A, true);
        k.key(Key::A, false);
        assert_eq!(k.read(MOUSE_IN), Some(0));
        k.write(CTRL, 0x20);
        k.write(CTRL, 0);
        check_bytes(&mut k, &[0x1c, 0xf0, 0x1c]);
    }

    #[test]
    fn mouse_status_and_fifo_pulses_leave_keyboard_data_intact() {
        let mut k = Keyboard::default();
        k.key(Key::A, true);
        k.write(OUT, 0xf4);
        k.write(CTRL, SEND_MOUSE);
        assert_eq!(k.read(STATUS), Some(MOUSE_EMPTY));
        k.write(CTRL, 0);
        assert_eq!(k.read(STATUS), Some(MOUSE_ACK));
        assert_eq!(k.read(MOUSE_IN), Some(ACK));
        k.mouse.point(159, 101, 2);
        assert_eq!(k.read(MOUSE_IN), Some(0x3a));
        k.write(CTRL, CLEAR_MOUSE);
        assert_eq!(k.read(STATUS), Some(MOUSE_ACK));
        k.write(CTRL, 0);
        assert_eq!(k.read(STATUS), Some(MOUSE_ACK | MOUSE_EMPTY));
        k.write(OUT, 0);
        k.write(CTRL, SEND_MOUSE);
        k.write(CTRL, 0);
        assert_eq!(k.read(STATUS), Some(MOUSE_ERROR));
        assert_eq!(k.read(MOUSE_IN), Some(RESEND));
        check_bytes(&mut k, &[0x1c]);
    }

    #[test]
    fn release_prefixes_distinguish_keypad_and_cursor() {
        let mut k = Keyboard::default();
        for key in [Key::Left, Key::NumPad4, Key::RightCtrl] {
            k.key(key, true);
            k.key(key, false);
        }
        check_bytes(
            &mut k,
            &[
                0xe0, 0x6b, 0xe0, 0xf0, 0x6b, 0x6b, 0xf0, 0x6b, 0xe0, 0x14, 0xe0, 0xf0, 0x14,
            ],
        );
    }

    #[test]
    fn controls_are_pulses_and_reads_drain_the_queue() {
        let mut k = Keyboard::default();
        k.key(Key::Space, true);
        k.write(CTRL, 0x10);
        k.write(CTRL, 0);
        assert!(!k.irq_pending());
        k.write(OUT, 0xff);
        k.write(CTRL, 2);
        k.write(CTRL, 2);
        assert!(!k.irq_pending());
        k.write(CTRL, 0);
        k.write(CTRL, 0);
        assert_eq!(k.read(STATUS), Some(0x82));
        check_bytes(&mut k, &[0xfa, 0xaa]);
        send(&mut k, 0xf2);
        check_bytes(&mut k, &[0xfa, 0xab, 0x83]);
    }

    #[test]
    fn configuration_bytes_do_not_become_commands() {
        let mut k = Keyboard::default();
        send(&mut k, 0xf5);
        k.key(Key::A, true);
        send(&mut k, 0xf0);
        send(&mut k, 0);
        send(&mut k, 0xed);
        send(&mut k, 2);
        send(&mut k, 0xf4);
        k.key(Key::Enter, true);
        check_bytes(&mut k, &[0xfa, 0xfa, 0xfa, 2, 0xfa, 0xfa, 0xfa, 0x5a]);
    }

    #[test]
    fn unknown_keys_are_ignored_and_pause_has_no_break() {
        let mut k = Keyboard::default();
        for key in [Key::Unknown, Key::Pause] {
            k.key(key, true);
            k.key(key, false);
        }
        check_bytes(&mut k, &[0xe1, 0x14, 0x77, 0xe1, 0xf0, 0x14, 0xf0, 0x77]);
    }
}
