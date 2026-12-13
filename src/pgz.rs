//! F256 PGZ files contain address/length/data records. A zero-length
//! record gives the entry address. This is a cold load, with no kernel.
use crate::board::Board;
use m65c816::Cpu;

fn field(data: &mut &[u8], width: usize) -> Result<usize, String> {
    let (value, rest) = data.split_at_checked(width).ok_or("truncated PGZ header")?;
    let mut buf = [0; 4];
    buf[..width].copy_from_slice(value);
    *data = rest;
    Ok(u32::from_le_bytes(buf) as usize)
}

pub fn load(board: &mut Board, cpu: &mut Cpu, program: &[u8]) -> Result<(), String> {
    let (magic, mut data) = program.split_first().ok_or("empty PGZ file")?;
    let width = match magic {
        b'Z' => 3,
        b'z' => 4,
        _ => return Err("expected a PGZ file starting with Z or z".into()),
    };
    let mut entry = None;
    let mut segments = Vec::new();
    while !data.is_empty() {
        let start = field(&mut data, width)?;
        let len = field(&mut data, width)?;
        if len == 0 {
            if entry.replace(start).is_some() {
                return Err("multiple PGZ entry points".into());
            }
            continue;
        }
        let (payload, tail) = data.split_at_checked(len).ok_or("truncated PGZ segment")?;
        let addr = Board::ram_range(start, len).ok_or("PGZ segment outside a K2 SRAM window")?;
        segments.push((addr, payload));
        data = tail;
    }
    let entry = entry.ok_or("missing PGZ entry point")?;
    if !(2..0x10000).contains(&entry) || (0xc000..0xe000).contains(&entry) {
        return Err("entry must be visible in CPU bank zero at startup".into());
    }
    if !segments.iter().any(|(r, _)| r.contains(&entry)) {
        return Err("entry outside PGZ payload".into());
    }
    for (addr, bytes) in segments {
        board.ram[addr].copy_from_slice(bytes);
    }
    cpu.regs.pc = entry as u16;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn machine() -> (Board, Cpu) {
        let mut bus = Board::new(vec![], &[]).unwrap();
        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);
        (bus, cpu)
    }
    #[test]
    fn both_formats_execute_and_load_extra_segments() {
        for width in [3, 4] {
            let mut program = vec![if width == 3 { b'Z' } else { b'z' }];
            for (addr, payload) in [
                (0x2000_u32, &[0xa9, 0x2a, 0x85, 0x30][..]),
                (0x200100, &[42]),
                (0x2000, &[]),
            ] {
                program.extend(&addr.to_le_bytes()[..width]);
                program.extend(&(payload.len() as u32).to_le_bytes()[..width]);
                program.extend(payload);
            }
            let (mut board, mut cpu) = machine();
            load(&mut board, &mut cpu, &program).unwrap();
            cpu.step(&mut board);
            cpu.step(&mut board);
            assert_eq!(board.ram[0x30], 42);
            assert_eq!(board.ram[0x80100], 42);
        }
    }
    #[test]
    fn partial_files_cannot_change_state() {
        let (mut board, mut cpu) = machine();
        let good = [b'Z', 0, 32, 0, 1, 0, 0, 42, 0, 32, 0, 0, 0, 0];
        for end in 0..good.len() {
            assert!(load(&mut board, &mut cpu, &good[..end]).is_err());
        }
        let mut invalid = good;
        invalid[3] = 8; // flash
        assert!(load(&mut board, &mut cpu, &invalid).is_err());
        invalid = good;
        invalid[9] = 33;
        assert!(load(&mut board, &mut cpu, &invalid).is_err());
        assert_eq!(board.ram[0x2000], 0);
    }
}
