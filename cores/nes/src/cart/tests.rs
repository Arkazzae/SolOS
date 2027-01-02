//! Synthetic boards with a distinct byte in every 32 KiB PRG and 4 KiB CHR bank.
use super::*;
use crate::Nes;

fn image(mapper: u8, chr_units: u8) -> Vec<u8> {
    let mut rom = vec![0; 16];
    rom[..4].copy_from_slice(b"NES\x1a");
    rom[4] = 8;
    rom[5] = chr_units;
    rom[6] = mapper << 4 | 1;
    rom[7] = mapper & 0xf0;
    for bank in 0..4 {
        let start = rom.len();
        rom.resize(start + 0x8000, bank);
        // Select all bits, or mask some of them in a bus conflict.
        rom[start + 0x4321] = 0xff;
        rom[start + 0x4322] = if bank == 0 { 0x12 } else { 0x21 };
    }
    for bank in 0..2 * chr_units {
        rom.resize(rom.len() + 0x1000, bank);
    }
    rom
}

fn resume(cart: &Cart, rom: &[u8]) -> Cart {
    let mut bytes = vec![];
    cart.save(&mut bytes);
    let mut restored = Cart::parse(rom).unwrap();
    let mut input = &bytes[..];
    restored.load(&mut input).unwrap();
    assert!(input.is_empty());
    restored
}

#[test]
fn color_dreams_latches_program_and_pattern_banks_on_one_write() {
    let rom = image(11, 16);
    let mut c = Cart::parse(&rom).unwrap();
    c.cpu_write(0xc321, 0xfd, 10);
    assert_eq!((c.cpu_read(0x8000), c.cpu_read(0xffff)), (Some(1), Some(1)));
    assert_eq!((c.chr_read(0), c.chr_read(0x1fff)), (30, 31));
    c.chr_write(0, 0xff);
    let mut c = resume(&c, &rom);
    assert_eq!((c.cpu_read(0x8000), c.chr_read(0)), (Some(1), 30));
    c.cpu_write(0xc322, 0xff, 20); // bank 1 drives $21
    assert_eq!((c.cpu_read(0x8000), c.chr_read(0)), (Some(1), 4));
    assert_eq!(c.cpu_read(0x6000), None);
    assert_eq!(c.mirroring, Mirroring::Vertical);
}

#[test]
fn bnrom_conflicts_use_the_current_bank_and_leave_chr_ram_alone() {
    let rom = image(34, 0);
    let mut c = Cart::parse(&rom).unwrap();
    c.cpu_write(0x7ffd, 3, 10);
    assert_eq!(c.cpu_read(0x7ffd), None);
    assert_eq!(c.cpu_read(0x8000), Some(0));
    c.chr_write(0x1234, 0x7b);
    c.cpu_write(0xc322, 3, 20); // bank 0 drives $12
    assert_eq!(c.cpu_read(0x8000), Some(2));
    let mut c = resume(&c, &rom);
    assert_eq!(c.cpu_read(0xbfff), Some(2));
    c.cpu_write(0xc322, 3, 30); // bank 2 drives $21
    assert_eq!(c.cpu_read(0x8000), Some(1));
    assert_eq!(c.chr_read(0x1234), 0x7b);
}

#[test]
fn nina_registers_overlay_ram_and_page_chr_halves_independently() {
    let rom = image(34, 8);
    let mut c = Cart::parse(&rom).unwrap();
    c.cpu_write(0x7ffc, 0x42, 10);
    c.cpu_write(0x7ffd, 0xff, 20);
    c.cpu_write(0x7ffe, 0xfa, 30);
    c.cpu_write(0x7fff, 0xe7, 40);
    c.cpu_write(0xc321, 0, 50); // no BNROM register
    let c = resume(&c, &rom);
    assert_eq!(c.mirroring, Mirroring::Vertical);
    assert_eq!(c.cpu_read(0x8000), Some(1));
    assert_eq!(c.cpu_read(0x7ffc), Some(0x42));
    assert_eq!(c.cpu_read(0x7ffd), Some(0xff));
    assert_eq!(c.cpu_read(0x7ffe), Some(0xfa));
    assert_eq!(c.cpu_read(0x7fff), Some(0xe7));
    assert_eq!((c.chr_read(0), c.chr_read(0x0fff)), (10, 10));
    assert_eq!((c.chr_read(0x1000), c.chr_read(0x1fff)), (7, 7));
}

#[test]
fn nes2_board_number_takes_priority_over_chr_size() {
    for (submapper, chr_units, expected) in [(1, 1, 1), (2, 8, 3)] {
        let mut rom = image(34, chr_units);
        rom[7] |= 8;
        rom[8] = submapper << 4;
        rom[10] = 7; // Explicit 8 KiB PRG RAM on either board.
        let mut c = Cart::parse(&rom).unwrap();
        c.cpu_write(0x7ffd, 1, 10);
        c.cpu_write(0xc321, 3, 20);
        assert_eq!(c.cpu_read(0x8000), Some(expected));
        assert_eq!(c.cpu_read(0x7ffd), Some(1));
    }
}

#[test]
fn mmc3_disabled_ram_returns_open_bus_and_preserves_the_save() {
    let mut rom = image(4, 1);
    rom[6] |= 2;
    let mut c = Cart::parse(&rom).unwrap();
    c.cpu_write(0x6123, 0x37, 10);
    c.cpu_write(0xa001, 0, 20);
    c.cpu_write(0x6123, 0x42, 30);
    let mut c = resume(&c, &rom);
    assert_eq!(c.cpu_read(0x6123), None);
    assert_eq!(c.battery_ram().unwrap()[0x123], 0x37);
    c.cpu_write(0xbfff, 0xc0, 40);
    c.cpu_write(0x6123, 0x43, 50);
    assert_eq!(c.cpu_read(0x6123), Some(0x37));
    c.cpu_write(0xa001, 0x80, 60);
    c.cpu_write(0x6123, 0x44, 70);
    assert_eq!(c.cpu_read(0x6123), Some(0x44));
}

#[test]
fn resume_keeps_the_executing_bank_and_refuses_the_other_mapper_34_board() {
    let mut rom = image(34, 1);
    rom[7] |= 8;
    rom[8] = 0x10;
    rom[10] = 7;
    // Switch to bank 1, then copy its first byte into RAM every iteration.
    rom[16..21].copy_from_slice(&[0xa9, 1, 0x8d, 0xfd, 0x7f]);
    rom[21 + 0x8000..29 + 0x8000].copy_from_slice(&[0xad, 0, 0x80, 0x85, 0x10, 0x4c, 5, 0x80]);
    rom[16 + 0x7ffc..16 + 0x7ffe].copy_from_slice(&[0, 0x80]);
    let mut first = Nes::new(&rom).unwrap();
    first.run_frame([0; 2]);
    assert_eq!(first.peek(0x10), 1);
    let state = first.save_state();
    let mut second = Nes::new(&rom).unwrap();
    second.load_state(&state).unwrap();
    first.run_frame([0; 2]);
    second.run_frame([0; 2]);
    assert_eq!(first.save_state(), second.save_state());
    assert_eq!(second.peek(0x8000), 1);
    rom[8] = 0x20;
    let mut bn = Nes::new(&rom).unwrap();
    let before = bn.save_state();
    assert_eq!(bn.load_state(&state), Err(Error::BadState));
    assert_eq!(bn.save_state(), before);
}
