use super::*;
use crate::Snes;

fn base() -> Vec<u8> {
    let mut bios = vec![0; BASE];
    bios[..14].copy_from_slice(ID);
    bios[16..30].copy_from_slice(b"SFC-ADX BACKUP");
    bios[0x40..0x44].copy_from_slice(&[0x5c, 0x80, 0x80, 0x20]); // JML $208080
    bios[0x7ffc..0x7ffe].copy_from_slice(&0x8040u16.to_le_bytes());
    bios
}

fn game(name: u8, save: u8) -> Vec<u8> {
    let mut image = vec![0; WINDOW / 2];
    image[..14].copy_from_slice(ID);
    image[16] = name;
    image[0x36] = 4;
    image[0x37] = save;
    image
}

#[test]
fn reset_enters_the_base_then_code_in_a_reads_b_and_writes_both_saves() {
    let bios = base();
    let mut a = game(b'A', 1);
    let b = game(b'B', 4);
    let code = [
        0xaf, 0x10, 0x00, 0x40, // LDA $400010 (slot B)
        0x8f, 0x11, 0x80, 0x60, // STA $608011 (slot A)
        0xaf, 0x10, 0x80, 0xb0, // LDA $B08010 (slot A mirror)
        0x8f, 0x03, 0x00, 0xf0, // STA $F00003 (slot B)
        0xdb,
    ];
    a[0x80..0x80 + code.len()].copy_from_slice(&code);
    let mut machine = Snes::sufami_turbo(&bios, &a, Some(&b)).unwrap();
    machine.set_ppu_threads(0);
    assert_eq!(machine.sufami_ram_sizes(), Some([2048, 8192]));
    assert_eq!(machine.registers().pc, 0x8040);
    assert_eq!(machine.cartridge().mapper, Mapper::SufamiTurbo);
    assert_eq!(machine.cartridge().title, "A");
    machine.run_frame([0; 2]);
    assert!(machine.stopped());
    assert_eq!(machine.peek(0xe70811), b'B');
    assert_eq!(machine.peek(0x71a003), b'A');
    let saved = machine.save_data().unwrap();
    assert_eq!(saved[17], b'B');
    assert_eq!(saved[2051], b'A');
    let mut copy = Snes::sufami_turbo(&bios, &a, Some(&b)).unwrap();
    copy.load_save_data(saved).unwrap();
    assert_eq!(copy.peek(0xff8003), b'A');
    assert_eq!(copy.peek(0xe00011), b'B');
}

#[test]
fn combined_and_split_dumps_share_states_but_slot_identity_matters() {
    let bios = base();
    let a = game(b'A', 4);
    let b = game(b'B', 4);
    let mut combined = vec![0; 512];
    combined.extend(bios.repeat(4));
    combined.extend(a.repeat(2));
    combined.extend(b.repeat(2));
    let mut image = Snes::new(&combined).unwrap();
    image.bus.write_raw(0x700055, 9);
    let mut separate = Snes::sufami_turbo(&bios, &a, Some(&b)).unwrap();
    separate.load_state(&image.save_state()).unwrap();
    assert_eq!(separate.peek(0xf08055), 9);
    let mut different = Snes::sufami_turbo(&bios, &b, Some(&a)).unwrap();
    assert_eq!(
        different.load_state(&image.save_state()),
        Err(Error::OtherGame)
    );
}

#[test]
fn empty_slots_and_ramless_games_leave_open_bus() {
    let bios = base();
    let mut a = game(b'A', 0);
    let empty = Snes::new(&bios).unwrap();
    assert_eq!(empty.bus.cart.read(0x208000), None);
    assert_eq!(Snes::new(&a).err(), Some(Error::MissingFirmware("sufami")));
    let mut single = Snes::with_firmware(&a, Some(&bios)).unwrap();
    assert_eq!(single.save_data(), None);
    single.bus.write_raw(0x600000, 0x55);
    for addr in [0x600000, 0xf08000, 0x408000, 0xc00000] {
        assert_eq!(single.bus.read_raw(addr), 0x55);
    }
    assert_eq!(
        Snes::with_firmware(&a, Some(&b""[..])).err(),
        Some(Error::BadFirmware)
    );
    a[0x36] = 8;
    assert_eq!(
        Snes::sufami_turbo(&bios, &a, None).err(),
        Some(Error::InvalidRom)
    );
    a[0x36] = 4;
    a[0x37] = 65;
    assert_eq!(
        Snes::sufami_turbo(&bios, &a, None).err(),
        Some(Error::InvalidRom)
    );
}
