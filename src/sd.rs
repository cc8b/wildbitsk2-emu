//! F256/K2 SPI byte transfers and a memory-backed SDHC card.
//!
//! Register layout: F256 reference manual, table 13.1
//! <https://raw.githubusercontent.com/pweingar/C256jrManual/main/tex/f256jr_ref.pdf#page=77>
//! SD Physical Layer Simplified Specification, sections 5 and 7
//! <https://www.sdcard.org/downloads/pls/>.
//!
//! A DATA write clocks one byte in both directions. Transfers complete
//! synchronously, so both clock settings read back with SPI_BUSY clear.
//! The host retains ownership of any file. Writes only modify this Vec.

use std::collections::VecDeque;

const CONTROL: u16 = 0xdd00;
const DATA: u16 = 0xdd01;
const SELECT: u8 = 1;
const SLOW_CLOCK: u8 = 2;
const BLOCK: usize = 512;
const START_BLOCK: u8 = 0xfe;
const NEXT_WRITE: u8 = 0xfc;
const STOP_WRITE: u8 = 0xfd;

const ILLEGAL_COMMAND: u8 = 0x04;
const CRC_ERROR: u8 = 0x08;
const ADDRESS_ERROR: u8 = 0x20;
const PARAMETER_ERROR: u8 = 0x40;

#[derive(Clone, Copy)]
enum Transfer {
    Command,
    ReadMany(usize),
    Write { sector: usize, multi: bool },
}

pub struct SdCard {
    image: Vec<u8>,
    control: u8,
    received: u8,
    idle: bool,
    app_command: bool,
    check_crc: bool,
    command: [u8; 6],
    used: usize,
    mode: Transfer,
    reply: VecDeque<u8>,
    // Stage a token, payload and CRC. A deselected or rejected packet
    // must leave the last complete version of the sector intact.
    packet: Vec<u8>,
}

impl Default for SdCard {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl SdCard {
    pub fn new(data: Vec<u8>) -> Self {
        Self {
            image: data,
            control: 0,
            received: 0xff,
            idle: true,
            app_command: false,
            check_crc: false,
            command: [0; 6],
            used: 0,
            mode: Transfer::Command,
            reply: VecDeque::new(),
            packet: Vec::new(),
        }
    }

    /// Includes completed SPI writes only. A partial sector stays staged.
    pub fn image(&self) -> &[u8] {
        &self.image
    }

    pub fn is_present(&self) -> bool {
        self.image.len() >= BLOCK
    }

    pub fn read(&mut self, addr: u16) -> u8 {
        match addr {
            CONTROL => self.control,
            DATA => self.received,
            _ => 0xff,
        }
    }

    pub fn write(&mut self, addr: u16, value: u8) {
        match addr {
            CONTROL => {
                self.control = value & (SELECT | SLOW_CLOCK);
                if self.control & SELECT == 0 {
                    self.used = 0;
                    self.mode = Transfer::Command;
                    self.packet.clear();
                    self.reply.clear();
                    // CMD55 may be separated from its ACMD by a CS edge.
                }
            }
            DATA => {
                self.received = if self.control & SELECT != 0 && self.is_present() {
                    self.exchange(value)
                } else {
                    0xff
                };
            }
            _ => {}
        }
    }

    fn exchange(&mut self, value: u8) -> u8 {
        // CMD12 can interrupt an open-ended read, even during a packet.
        if matches!(self.mode, Transfer::ReadMany(_)) && value == 0x4c {
            self.mode = Transfer::Command;
            self.reply.clear();
        }
        if let Some(next) = self.reply.pop_front() {
            return next;
        }
        match self.mode {
            Transfer::ReadMany(sector) => {
                if self.queue_sector(sector) {
                    self.mode = Transfer::ReadMany(sector + 1);
                } else {
                    self.mode = Transfer::Command;
                    return 0x08; // Read error token, sector out of range.
                }
            }
            Transfer::Write { sector, multi } => self.accept_write(sector, multi, value),
            Transfer::Command => {
                if self.used == 0 && value & 0xc0 != 0x40 {
                    return 0xff;
                }
                self.command[self.used] = value;
                self.used += 1;
                if self.used == self.command.len() {
                    self.used = 0;
                    self.execute();
                }
            }
        }
        0xff
    }

    fn execute(&mut self) {
        let [command, a, b, c, d, crc] = self.command;
        let cmd = command & 63;
        let argument = u32::from_be_bytes([a, b, c, d]);
        let idle = u8::from(self.idle);
        let app = std::mem::take(&mut self.app_command);
        if (self.check_crc || cmd == 0 || cmd == 8) && crc != crc7_end(&self.command[..5]) {
            self.reply.push_back(idle | CRC_ERROR);
            return;
        }
        match cmd {
            0 => {
                self.idle = true;
                self.check_crc = false;
                self.reply.push_back(1);
            }
            8 => {
                // R7 echoes the accepted voltage range and check pattern.
                if c & 15 == 1 {
                    self.reply.extend([idle, 0, 0, 1, d]);
                } else {
                    self.reply.push_back(idle | PARAMETER_ERROR);
                }
            }
            55 => {
                self.app_command = true;
                self.reply.push_back(idle);
            }
            41 if app => {
                self.idle = false;
                self.reply.push_back(0);
            }
            58 => {
                // OCR advertises the 2.7–3.6 V range and block addressing
                // once power-up has completed.
                let flags = if self.idle { 0 } else { 0xc0 };
                self.reply.extend([idle, flags, 0xff, 0x80, 0]);
            }
            59 => {
                self.check_crc = argument & 1 != 0;
                self.reply.push_back(idle);
            }
            _ if self.idle => self.reply.push_back(idle | ILLEGAL_COMMAND),
            9 | 10 => {
                self.reply.push_back(0);
                let register = if cmd == 9 {
                    self.csd()
                } else {
                    // A stable, synthetic card identifier.
                    let mut cid = *b"\x01K2VIRTD\x10\x00\x00\x00\x01\x01\x91\x00";
                    cid[15] = crc7_end(&cid[..15]);
                    cid
                };
                queue_packet(&mut self.reply, &register);
            }
            12 => {
                // CMD12 is the only response preceded by a stuff byte.
                self.reply.extend([0xff, 0]);
            }
            13 => self.reply.extend([0, 0]),
            16 => self.reply.push_back(if argument == BLOCK as u32 {
                0
            } else {
                PARAMETER_ERROR
            }),
            23 if app => self.reply.push_back(0), // Pre-erase hint.
            17 | 18 | 24 | 25 => {
                let sector = argument as usize;
                if sector >= self.image.len() / BLOCK {
                    self.reply.push_back(ADDRESS_ERROR);
                    return;
                }
                self.reply.push_back(0);
                match cmd {
                    17 => {
                        self.queue_sector(sector);
                    }
                    18 => self.mode = Transfer::ReadMany(sector),
                    _ => {
                        self.mode = Transfer::Write {
                            sector,
                            multi: cmd == 25,
                        }
                    }
                }
            }
            _ => self.reply.push_back(ILLEGAL_COMMAND),
        }
    }

    fn csd(&self) -> [u8; 16] {
        // CSD v2 counts 512 KiB units. Small test images report the
        // minimum encodable unit. Actual access always checks image size.
        let units = (self.image.len() / (1024 * BLOCK)).clamp(1, 1 << 22);
        let mut csd = [
            0x40, 0x0e, 0, 0x32, 0x5b, 0x59, 0, 0, 0, 0, 0x7f, 0x80, 0x0a, 0x40, 0, 0,
        ];
        csd[7..10].copy_from_slice(&((units - 1) as u32).to_be_bytes()[1..]);
        csd[15] = crc7_end(&csd[..15]);
        csd
    }

    fn queue_sector(&mut self, sector: usize) -> bool {
        if sector >= self.image.len() / BLOCK {
            return false;
        }
        let start = sector * BLOCK;
        queue_packet(&mut self.reply, &self.image[start..start + BLOCK]);
        true
    }

    fn accept_write(&mut self, sector: usize, multi: bool, byte: u8) {
        if self.packet.is_empty() {
            if multi && byte == STOP_WRITE {
                self.mode = Transfer::Command;
                return;
            }
            let token = if multi { NEXT_WRITE } else { START_BLOCK };
            if byte != token {
                return;
            }
        }
        self.packet.push(byte);
        if self.packet.len() != BLOCK + 3 {
            return;
        }
        let payload = &self.packet[1..=BLOCK];
        let crc = &self.packet[BLOCK + 1..];
        self.mode = Transfer::Command;
        if sector >= self.image.len() / BLOCK {
            self.reply.push_back(0x0d);
        } else if self.check_crc && crc16(payload).to_be_bytes() != crc {
            self.reply.push_back(0x0b);
        } else {
            let start = sector * BLOCK;
            self.image[start..start + BLOCK].copy_from_slice(payload);
            self.reply.extend([0x05, 0]); // Accepted, then one busy byte.
            if multi {
                self.mode = Transfer::Write {
                    sector: sector + 1,
                    multi,
                };
            }
        }
        self.packet.clear();
    }
}

fn queue_packet(reply: &mut VecDeque<u8>, data: &[u8]) {
    reply.push_back(START_BLOCK);
    reply.extend(data);
    reply.extend(crc16(data).to_be_bytes());
}

// SD command/register CRC7, x^7 + x^3 + 1, with the final stop bit.
fn crc7_end(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &byte in bytes {
        crc ^= byte;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x80 != 0 { 0x12 } else { 0 };
        }
    }
    crc | 1
}

// Data CRC16, x^16 + x^12 + x^5 + 1, with a zero initial state.
fn crc16(bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &byte in bytes {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = (crc << 1) ^ if crc & 0x8000 != 0 { 0x1021 } else { 0 };
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exchange(card: &mut SdCard, tx: u8) -> u8 {
        card.write(DATA, tx);
        assert_eq!(card.read(CONTROL) & 0x80, 0);
        let received = card.read(DATA);
        assert_eq!(
            card.read(DATA),
            received,
            "reading DATA must not clock the SPI bus"
        );
        received
    }

    fn receive<const N: usize>(card: &mut SdCard) -> [u8; N] {
        std::array::from_fn(|_| exchange(card, 0xff))
    }

    fn send(card: &mut SdCard, bytes: &[u8]) {
        for &byte in bytes {
            assert_eq!(exchange(card, byte), 0xff);
        }
    }

    fn command(card: &mut SdCard, cmd: u8, argument: u32) -> u8 {
        let [a, b, c, d] = argument.to_be_bytes();
        let header = [0x40 | cmd, a, b, c, d];
        send(card, &header);
        send(card, &[crc7_end(&header)]);
        exchange(card, 0xff)
    }

    fn init(data: Vec<u8>) -> SdCard {
        let mut card = SdCard::new(data);
        assert!(card.is_present());
        card.write(CONTROL, SELECT | SLOW_CLOCK);
        send(&mut card, &[0x40, 0, 0, 0, 0, 0x95]);
        assert_eq!(receive::<1>(&mut card), [1]);
        send(&mut card, &[0x48, 0, 0, 1, 0xaa, 0x87]);
        assert_eq!(receive::<5>(&mut card), [1, 0, 0, 1, 0xaa]);
        assert_eq!(command(&mut card, 58, 0), 1);
        assert_eq!(receive::<4>(&mut card), [0, 0xff, 0x80, 0]);
        assert_eq!(command(&mut card, 41, 0x4000_0000), 5);
        assert_eq!(command(&mut card, 17, 0), 5);
        assert_eq!(command(&mut card, 55, 0), 1);
        card.write(CONTROL, SLOW_CLOCK);
        send(&mut card, &[0xff]);
        card.write(CONTROL, SELECT | SLOW_CLOCK);
        assert_eq!(command(&mut card, 41, 0x4000_0000), 0);
        assert_eq!(command(&mut card, 58, 0), 0);
        assert_eq!(receive::<4>(&mut card), [0xc0, 0xff, 0x80, 0]);
        card.write(CONTROL, SELECT);
        card
    }

    fn packet<const N: usize>(card: &mut SdCard) -> [u8; N] {
        let mut token = exchange(card, 0xff);
        if token == 0xff {
            token = exchange(card, 0xff);
        }
        assert_eq!(token, START_BLOCK);
        let body = receive::<N>(card);
        assert_eq!(receive::<2>(card), crc16(&body).to_be_bytes());
        body
    }

    fn write_packet(card: &mut SdCard, token: u8, block: &[u8; BLOCK]) {
        send(card, &[0xff, token]);
        send(card, block);
        send(card, &crc16(block).to_be_bytes());
        assert_eq!(receive::<3>(card), [0x05, 0, 0xff]);
    }

    #[test]
    fn no_media_and_deselection_leave_miso_high() {
        let mut empty = SdCard::default();
        assert!(!empty.is_present());
        assert!(!SdCard::new(vec![0; 511]).is_present());
        empty.write(CONTROL, 255);
        assert_eq!(empty.read(CONTROL), SELECT | SLOW_CLOCK);
        assert_eq!(command(&mut empty, 0, 0), 0xff);
        let mut card = SdCard::new(vec![0; BLOCK]);
        assert_eq!(command(&mut card, 0, 0), 0xff);
        card.write(CONTROL, SELECT);
        send(&mut card, &[0x40, 0, 0]);
        card.write(CONTROL, 0);
        card.write(CONTROL, SELECT);
        send(&mut card, &[0, 0, 0x95, 0xff]);
        assert_eq!(command(&mut card, 0, 0), 1);
    }

    #[test]
    fn reset_crc_and_registers() {
        assert_eq!(crc16(b"123456789"), 0x31c3);
        assert_eq!(crc16(&[255; BLOCK]), 0x7fa1);
        let mut card = init(vec![0; 3 * 1024 * BLOCK]);
        assert_eq!(command(&mut card, 9, 0), 0);
        let csd = packet::<16>(&mut card);
        assert_eq!(csd[0], 0x40);
        assert_eq!(&csd[7..10], &[0, 0, 2]);
        assert_eq!(csd[15], crc7_end(&csd[..15]));
        assert_eq!(command(&mut card, 10, 0), 0);
        let cid = packet::<16>(&mut card);
        assert_eq!(cid[15], crc7_end(&cid[..15]));
        assert_eq!(command(&mut card, 13, 0), 0);
        assert_eq!(receive::<1>(&mut card), [0]);
        assert_eq!(command(&mut card, 16, 256), PARAMETER_ERROR);
        assert_eq!(command(&mut card, 16, 512), 0);
        assert_eq!(command(&mut card, 63, 0), ILLEGAL_COMMAND);
        send(&mut card, &[0x40, 0, 0, 0, 0, 0xff]);
        assert_eq!(receive::<1>(&mut card), [CRC_ERROR]);
        assert_eq!(command(&mut card, 0, 0), 1);
        assert_eq!(command(&mut card, 17, 0), 5);
    }

    #[test]
    fn block_addresses_and_bounds() {
        let mut image = vec![1; 2 * BLOCK + 42];
        image[BLOCK..2 * BLOCK].fill(2);
        let mut card = init(image);
        assert_eq!(command(&mut card, 17, 1), 0);
        assert_eq!(packet::<BLOCK>(&mut card), [2; BLOCK]);
        for command_id in [17, 18, 24, 25] {
            for invalid in [2, u32::MAX] {
                assert_eq!(command(&mut card, command_id, invalid), ADDRESS_ERROR);
            }
        }
        assert_eq!(command(&mut card, 18, 1), 0);
        assert_eq!(packet::<BLOCK>(&mut card), [2; BLOCK]);
        assert_eq!(receive::<1>(&mut card), [8]);
    }

    #[test]
    fn aborted_and_bad_crc_writes_are_atomic() {
        let input = vec![0x33; BLOCK];
        let mut card = init(input.clone());
        assert_eq!(command(&mut card, 24, 0), 0);
        send(&mut card, &[0xfe, 0x42, 0x41]);
        card.write(CONTROL, 0);
        card.write(CONTROL, SELECT);
        assert_eq!(command(&mut card, 59, 1), 0);
        assert_eq!(command(&mut card, 24, 0), 0);
        send(&mut card, &[0xfe]);
        send(&mut card, &[0; BLOCK]);
        send(&mut card, &[1, 2]);
        assert_eq!(receive::<1>(&mut card), [0x0b]);
        assert_eq!(command(&mut card, 17, 0), 0);
        assert_eq!(packet::<BLOCK>(&mut card), [0x33; BLOCK]);
        assert_eq!(command(&mut card, 24, 0), 0);
        let block = std::array::from_fn(|i| i as u8);
        write_packet(&mut card, START_BLOCK, &block);
        assert_eq!(command(&mut card, 17, 0), 0);
        assert_eq!(packet::<BLOCK>(&mut card), block);
        assert_eq!(input, vec![0x33; BLOCK]);
    }

    #[test]
    fn consecutive_blocks_and_stop_tokens() {
        let mut card = init(vec![0; 3 * BLOCK]);
        assert_eq!(command(&mut card, 55, 0), 0);
        assert_eq!(command(&mut card, 23, 2), 0);
        assert_eq!(command(&mut card, 25, 1), 0);
        write_packet(&mut card, NEXT_WRITE, &[0xfd; BLOCK]);
        write_packet(&mut card, NEXT_WRITE, &[0x4c; BLOCK]);
        send(&mut card, &[STOP_WRITE]);
        assert_eq!(command(&mut card, 18, 0), 0);
        for value in [0, 0xfd, 0x4c] {
            assert_eq!(packet::<BLOCK>(&mut card), [value; BLOCK]);
        }
        assert_eq!(command(&mut card, 12, 0), 0xff);
        assert_eq!(receive::<2>(&mut card), [0, 0xff]);
        assert_eq!(command(&mut card, 17, 2), 0);
        assert_eq!(packet::<BLOCK>(&mut card), [0x4c; BLOCK]);
    }
}
