use super::*;
use crate::{Error, Snes};

fn cartridge() -> Vec<u8> {
    let mut rom = vec![0; 0x8000];
    rom[0x100..0x103].copy_from_slice(&[0xc3, 0x50, 1]);
    rom[0x146] = 3;
    rom[0x14b] = 0x33;
    rom[0x150] = 0x76;
    rom
}

fn machine() -> SuperGameBoy {
    SuperGameBoy::new(&cartridge()).unwrap()
}

fn packet(data: &[u8]) -> [u8; 16] {
    let mut p = [0; 16];
    p[..data.len()].copy_from_slice(data);
    p
}

// A handheld program sends the packet on the two JOYP select lines.
fn send(code: &mut Vec<u8>, p: [u8; 16]) {
    let mut set = |v| code.extend([0x3e, v, 0xe0, 0x00]); // LD A,v / LDH [JOYP],A
    set(0);
    set(0x30);
    for v in p {
        for bit in 0..8 {
            set(if v & (1 << bit) == 0 { 0x20 } else { 0x10 });
            set(0x30);
        }
    }
    set(0x20);
    set(0x30);
}

#[test]
fn handheld_program_sets_shared_backdrop_and_reads_four_pads() {
    let mut rom = cartridge();
    let mut code = vec![];
    send(&mut code, packet(&[1, 0x34, 0x12]));
    send(&mut code, packet(&[0x89, 3]));
    for n in 0..4 {
        code.extend([0xf0, 0, 0xea, 2 * n, 0xc0]); // read player ID
        code.extend([0x3e, 0x10, 0xe0, 0, 0xf0, 0, 0xea, 2 * n + 1, 0xc0]);
        code.extend([0x3e, 0x30, 0xe0, 0]);
    }
    code.push(0x76);
    rom[0x150..0x150 + code.len()].copy_from_slice(&code);
    let mut m = SuperGameBoy::new(&rom).unwrap();
    m.run_frame([gb::A, gb::B, gb::SELECT, gb::START]);
    assert_eq!(m.frame()[TOP * WIDTH + LEFT], 0x1234);
    assert_eq!(
        &m.game().work_ram()[..8],
        &[0xff, 0xde, 0xfe, 0xdd, 0xfd, 0xdb, 0xfc, 0xd7]
    );
    rom[0x146] = 0;
    let mut dmg = SuperGameBoy::new(&rom).unwrap();
    dmg.run_frame([0; 4]);
    assert_eq!(dmg.frame()[TOP * WIDTH + LEFT], 0x7fff);
    assert_eq!(dmg.game().peek(0xc006), 0xff);
}

#[test]
fn attributes_and_palettes_survive_partial_commands_and_masks() {
    let mut m = machine();
    m.display.packet(packet(&[0x21, 1, 7, 0x39, 1, 1, 3, 3]));
    assert_eq!(
        [m.display.cells[0], m.display.cells[21], m.display.cells[42]],
        [3, 2, 1]
    );
    m.display.packet(packet(&[0x31, 0x40 | 0x1b, 5]));
    assert_eq!(
        [
            m.display.cells[0],
            m.display.cells[100],
            m.display.cells[120]
        ],
        [2, 1, 3]
    );
    m.display.packet(packet(&[0x29, 2, 0xa0, 0x41]));
    assert_eq!(&m.display.cells[..3], &[1, 2, 1]);
    let mut p = packet(&[0x3a, 19, 17, 44, 0, 0]);
    p[6..].fill(0xff);
    m.display.packet(p);
    let mut resumed = machine();
    resumed.load_state(&m.save_state()).unwrap();
    for x in [&mut m, &mut resumed] {
        x.display.packet(packet(&[0x1b]));
        assert_eq!(x.display.cells[359], 3);
        assert_eq!(&x.display.cells[39..43], &[0, 1, 2, 3]);
        x.display.packet(packet(&[0xb9, 1]));
        x.display.packet(packet(&[1, 0x1f, 0]));
        x.run_frame([0; 4]);
        assert_eq!(x.frame()[TOP * WIDTH + LEFT], 0x7fff);
        x.display.packet(packet(&[0xb9, 3]));
        x.run_frame([0; 4]);
        assert_eq!(x.frame()[TOP * WIDTH + LEFT], 0x1f);
    }
    assert!(m.save_state() == resumed.save_state());
    let before = m.save_state();
    let mut bad = before.clone();
    bad.push(0);
    assert!(m.load_state(&bad).is_err());
    assert!(before == m.save_state());
}

// Turn an arbitrary data block into the shades the LCD would send.
fn lcd(bytes: &[u8; 4096]) -> Vec<u16> {
    let mut shades = vec![0; SCREEN];
    for (i, p) in bytes.chunks_exact(2).enumerate() {
        let start = (i / 8 / 20 * 8 + i % 8) * gb::WIDTH + i / 8 % 20 * 8;
        for x in 0..8 {
            shades[start + x] = u16::from((p[0] >> (7 - x) & 1) | ((p[1] >> (7 - x) & 1) << 1));
        }
    }
    shades
}

#[test]
fn lcd_transfers_restore_tiles_palette_files_and_flipped_priority_border() {
    let mut m = machine();
    let d = &mut m.display;
    let mut data = [0; 4096];
    data[4088..4096].copy_from_slice(&[1, 0, 2, 0, 3, 0, 4, 0]);
    d.capture(0xb, 0, &lcd(&data));
    data.fill(0);
    data[44 * 90] = 0xe4;
    d.capture(0x15, 0, &lcd(&data));
    d.mask = 2;
    d.packet(packet(&[0x51, 255, 1, 0, 0, 0, 0, 0, 0, 0xec]));
    assert_eq!(d.palettes[0], [1, 2, 3, 4]);
    assert_eq!(&d.cells[..4], &[3, 2, 1, 0]);
    assert_eq!(d.mask, 0);
    data.fill(0);
    data[127 * 32 + 15] = 0x80;
    data[127 * 32 + 30] = 0x80;
    d.capture(0x13, 1, &lcd(&data));
    data.fill(0);
    for cell in [0, 5 * 32 + 6] {
        data[cell * 2..cell * 2 + 2].copy_from_slice(&0xf4ffu16.to_le_bytes());
    }
    data[0x820 + 6 * 2..0x820 + 6 * 2 + 2].copy_from_slice(&0x03e0u16.to_le_bytes());
    d.capture(0x14, 0, &lcd(&data));
    d.draw(&mut m.pixels);
    assert_eq!(m.frame()[7], 0x3e0);
    assert_eq!(m.frame()[0], 1);
    assert_eq!(m.frame()[TOP * WIDTH + LEFT + 7], 0x3e0);
    assert_eq!(m.frame()[TOP * WIDTH + LEFT], 0x7fff);
}

fn bios() -> Vec<u8> {
    let mut b = vec![0; 0x8000];
    b[0x7fd5..0x7fd7].copy_from_slice(&[0x20, 0xe3]);
    b[0x7ffd] = 0x80;
    b[0] = 0xdb;
    b
}

#[test]
fn two_cpus_exchange_header_and_joyp_packets_and_resume_in_rom() {
    let mut b = bios();
    // SNES starts the handheld, waits for each header, saves its ID,
    // then reads the game's packet into work RAM.
    let mut code = vec![0xa9, 0x81, 0x8d, 3, 0x60];
    for i in 0..7 {
        code.extend([0xad, 2, 0x60, 0xf0, 0xfb, 0xad, 0, 0x70, 0x8d, i, 0x01]);
    }
    code.extend([0xad, 1, 0x70, 0x8d, 7, 1, 0xdb]);
    b[..code.len()].copy_from_slice(&code);
    let mut rom = cartridge();
    rom[0x147] = 9;
    rom[0x149] = 2;
    let mut program = vec![0x3e, 0x39, 0xea, 0x23, 0xa1];
    send(&mut program, packet(&[0xb9, 2]));
    program.push(0x76);
    rom[0x150..0x150 + program.len()].copy_from_slice(&program);
    let mut a = Snes::super_game_boy(&b, &rom).unwrap();
    a.set_ppu_threads(0);
    for _ in 0..10 {
        a.run_frame([0; 2]);
    }
    let state = a.save_state();
    let mut copy = Snes::super_game_boy(&b, &rom).unwrap();
    copy.load_state(&state).unwrap();
    for x in [&mut a, &mut copy] {
        for _ in 0..20 {
            x.run_frame([0; 2]);
        }
        let result: Vec<_> = (0..8).map(|i| x.peek(0x7e0100 + i)).collect();
        assert_eq!(result, [0xf1, 0xf3, 0xf5, 0xf7, 0xf9, 0xfb, 0xb9, 2]);
        assert_eq!(x.save_data().unwrap()[0x123], 0x39);
        assert_eq!(x.peek(0x806002), 0);
    }
    assert!(a.save_state() == copy.save_state());
    rom[0x120] ^= 1;
    let mut other = Snes::super_game_boy(&b, &rom).unwrap();
    assert_eq!(other.load_state(&state), Err(Error::OtherGame));
}

#[test]
fn icd_row_port_wraps_at_512_and_peeks_do_not_advance_it() {
    let mut m = Snes::super_game_boy(&bios(), &cartridge()).unwrap();
    m.bus.write_raw(0x806001, 3);
    for _ in 0..320 {
        assert_eq!(m.bus.read_raw(0x7800), 0);
    }
    assert_eq!(m.peek(0xbf7fff), 255);
    for _ in 320..512 {
        assert_eq!(m.bus.read_raw(0x7801), 255);
    }
    assert_eq!(m.bus.read_raw(0x7800), 0);
}

#[test]
#[ignore = "set SGB_TEST_ROMS to a directory with Mooneye and SameSuite SGB probes"]
fn public_sgb_probes() {
    let path = std::path::PathBuf::from(std::env::var_os("SGB_TEST_ROMS").unwrap());
    for (name, second) in [("boot_regs-sgb", false), ("boot_regs-sgb2", true)] {
        let rom = std::fs::read(path.join(format!("{name}.gb"))).unwrap();
        let mut m = gb::Sgb::new(&rom, second).unwrap();
        for _ in 0..120 {
            m.run_frame([0; 4], |_| None);
            if m.game().breakpoint() {
                break;
            }
        }
        let r = m.game().registers();
        assert!(m.game().breakpoint());
        assert_eq!(
            [r.b, r.c, r.d, r.e, r.h, r.l],
            [3, 5, 8, 13, 21, 34],
            "{name}"
        );
    }
    for (name, expected) in [
        (
            "command_mlt_req",
            &[
                0xff, 0xfe, 0xff, 0xff, 0xff, 0xff, 0xfe, 0xfd, 0xfc, 0xfe, 0xff, 0xfe, 0xff, 0xff,
                0xfd, 0xfd, 0xfd, 0xff, 0xff, 0xfd, 0xfd, 0xfd, 0xfd, 0xff,
            ][..],
        ),
        (
            "command_mlt_req_1_incrementing",
            &[0xfe, 0xfe, 0xff, 0xff, 0xfe, 0xff, 0xfe, 0xff][..],
        ),
    ] {
        let rom = std::fs::read(path.join(format!("{name}.gb"))).unwrap();
        let mut m = SuperGameBoy::new(&rom).unwrap();
        for _ in 0..500 {
            m.run_frame([0; 4]);
        }
        assert_eq!(&m.game().work_ram()[..expected.len()], expected, "{name}");
    }
}
