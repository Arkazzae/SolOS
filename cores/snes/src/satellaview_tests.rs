use super::*;
use crate::{Snes, bus::Bus};

fn bios() -> Vec<u8> {
    let mut image = vec![0; MIB];
    image[0] = 0xdb;
    image[0x7fd5..0x7fd7].copy_from_slice(&[0x30, 0xe5]);
    image[0x7ffd] = 0x80;
    image
}

fn machine(data: Option<&[u8]>) -> Snes {
    let mut snes = Snes::satellaview(&bios(), data).unwrap();
    snes.set_ppu_threads(0);
    snes
}

fn bit(bus: &mut Bus, n: u32, enabled: bool) {
    bus.write_raw((n << 16) | 0x5fff, u8::from(enabled) << 7);
}

fn commit(bus: &mut Bus) {
    bit(bus, 14, false);
}

#[test]
fn boot_program_replaces_the_fast_bios_window_with_a_hirom_pack() {
    let mut base = bios();
    // LDA #0, STA $085000, STA $0E5000, JML $808000
    base[..14].copy_from_slice(&[
        0xa9, 0, 0x8f, 0, 0x50, 8, 0x8f, 0, 0x50, 14, 0x5c, 0, 0x80, 0x80,
    ]);
    let mut pack = vec![0xff; MIB];
    pack[0x8000..0x8007].copy_from_slice(&[0xa9, 0x76, 0x8f, 0x34, 0x52, 0x16, 0xdb]);
    pack[0xffc0..0xffd0].copy_from_slice(b"LOCAL TEST      ");
    pack[0xffd8..0xffdb].copy_from_slice(&[0x31, 0x90, 0x33]);
    assert_eq!(Snes::new(&pack).err(), Some(Error::MissingFirmware("bsx")));
    let mut snes = Snes::with_firmware(&pack, Some(&base)).unwrap();
    assert_eq!(snes.cartridge().mapper, Mapper::Satellaview);
    assert_eq!(snes.cartridge().title, "LOCAL TEST");
    snes.run_frame([0; 2]);
    assert!(snes.stopped());
    assert_eq!(snes.peek(0x165234), 0x76);
    assert_eq!(snes.save_data().unwrap()[0x6234], 0x76);
    assert_eq!(snes.peek(0x808000), 0xa9);
    assert_eq!(snes.peek(0x808001), 0x76);
    assert_eq!(snes.peek(0x008001), 0);
}

#[test]
fn mcc_readback_and_hidden_page_preserve_the_other_seven_bus_bits() {
    let mut snes = Snes::new(&bios()).unwrap();
    let bus = &mut snes.bus;
    for n in 0..16 {
        bus.write_raw(0x7e0000, 0x55);
        let b = bus.read_raw(n << 16 | 0x5000);
        assert_eq!(b, 0x55 | ((RESET >> n & 1) as u8) << 7);
    }
    bit(bus, 15, true);
    assert_eq!(bus.read_raw(0x0b5000) & 0x80, 0x80);
    bit(bus, 3, false);
    assert_eq!(bus.read_raw(0x0b5000) & 0x80, 0);
    bit(bus, 15, false);
    assert_eq!(bus.read_raw(0x035000) & 0x80, 0x80);
    commit(bus);
    assert_eq!(bus.read_raw(0x035000) & 0x80, 0);
    assert_eq!(bus.cart.read(0x185000), None);
    assert_eq!(bus.cart.read(0x905000), None);
    assert_eq!(bus.cart.read(0xc00000), None);
}

#[test]
fn pending_mapping_psram_and_holes_survive_resume() {
    let pack = vec![0x73; MIB];
    let mut snes = machine(Some(&pack));
    let bus = &mut snes.bus;
    assert_eq!(bus.cart.read(0x608100), None);
    assert_eq!(bus.read_raw(0xe08100), 0x73);
    bus.write_raw(0x716123, 0x55);
    assert_eq!(bus.read_raw(0x296123), 0x55);
    assert_eq!(bus.cart.read(0xa96123), None);
    bit(bus, 2, false);
    bit(bus, 4, true);
    bit(bus, 7, false);
    assert_eq!(bus.read_raw(0x008000), 0xdb);
    let mut copy = machine(Some(&pack));
    copy.load_state(&snes.save_state()).unwrap();
    let bus = &mut copy.bus;
    assert_eq!(bus.read_raw(0x716123), 0x55);
    commit(bus);
    assert_eq!(bus.read_raw(0x008000), 0x73);
    assert_eq!(bus.cart.read(0x296123), None);
    assert_eq!(bus.cart.read(0x508000), None);
    assert_eq!(bus.read_raw(0x62e123), 0x55);
    assert_eq!(bus.read_raw(0x726123), 0x55);
    assert_eq!(bus.read_raw(0xe26123), 0x55);
    assert_eq!(bus.read_raw(0xf26123), 0x55);
    assert_eq!(bus.read_raw(0xf2e123), 0x73);
}

#[test]
fn allocation_flags_restore_the_upper_half_and_match_complete_pack_identity() {
    let mut data = vec![0x7a; MIB / 2];
    data[0x7fd0..0x7fd4].copy_from_slice(&0xf0u32.to_le_bytes());
    data[0x7fd6..0x7fdb].copy_from_slice(&[0x90, 8, 0x20, 0x10, 0x33]);
    let snes = Snes::with_firmware(&data, Some(&bios())).unwrap();
    assert_eq!(snes.peek(0xc00000), 0xff);
    assert_eq!(snes.peek(0xc80000), 0x7a);
    let mut full = vec![0xff; MIB / 2];
    full.extend_from_slice(&data);
    let mut copy = Snes::with_firmware(&full, Some(&bios())).unwrap();
    copy.load_state(&snes.save_state()).unwrap();
    full[42] = 1;
    assert_eq!(
        machine(Some(&full)).load_state(&snes.save_state()),
        Err(Error::OtherGame)
    );
}

#[test]
fn flash_id_write_protection_program_irq_erase_and_battery() {
    let pack = vec![0xff; MIB];
    let mut snes = machine(Some(&pack));
    let bus = &mut snes.bus;
    let cmd = 0xc00000;
    let at = 0xc51234;
    bus.write_raw(cmd, 0x10);
    bus.write_raw(at, 0x42);
    assert_eq!(bus.read_raw(at), 0xff);
    bit(bus, 1, true);
    bit(bus, 12, true);
    commit(bus);
    for value in [0x38, 0xd0, 0x71] {
        bus.write_raw(cmd, value);
    }
    assert_eq!(bus.read_raw(cmd + 2), 0x80);
    bus.write_raw(cmd, 0x72);
    bus.write_raw(cmd, 0x75);
    for (i, v) in [b'M', b'P', 0, 0x1a].into_iter().enumerate() {
        assert_eq!(bus.read_raw(0xc0ff00 + 2 * i as u32), v);
    }
    bus.write_raw(cmd, 0xff);
    bus.write_raw(cmd, 0x10);
    let mut copy = machine(Some(&pack));
    copy.load_state(&snes.save_state()).unwrap();
    let bus = &mut copy.bus;
    bus.write_raw(at, 0x42);
    bus.write_raw(cmd, 0x70);
    assert_eq!(bus.read_raw(cmd), 0);
    bus.advance(215);
    bus.cart.sync_irq(bus.clocks);
    assert!(bus.cart.irq());
    assert_eq!(bus.read_raw(cmd), 0x80);
    bit(bus, 0, false);
    assert!(!bus.cart.irq());
    bus.write_raw(cmd, 0xff);
    assert_eq!(bus.read_raw(at), 0x42);
    let mut fresh = machine(Some(&pack));
    fresh.load_save_data(&bus.cart.ram).unwrap();
    assert_eq!(fresh.peek(at), 0x42);
    assert_eq!(pack[0x51234], 0xff);
    // NOR programming can't restore bits. Errors persist until cleared.
    bus.write_raw(cmd, 0x10);
    bus.write_raw(at, 0x83);
    bus.advance(215);
    assert_eq!(bus.read_raw(cmd), 0x90);
    bus.write_raw(cmd, 0x50);
    bus.write_raw(cmd, 0xff);
    assert_eq!(bus.read_raw(at), 2);
    bus.write_raw(cmd, 0x20);
    bus.write_raw(0xc50000, 0xd0);
    bus.advance(2_147_727);
    bus.write_raw(cmd, 0xff);
    assert_eq!(bus.read_raw(at), 0xff);
}

#[test]
fn stream_status_and_data_cursors_resume_independently_on_both_channels() {
    let mut snes = machine(None);
    for port in [0x2188, 0x218e] {
        snes.bus.write_raw(port, 0x24);
        snes.bus.write_raw(port + 1, 1);
        snes.bus.write_raw(port + 3, 1);
        snes.bus.write_raw(port + 4, 1);
    }
    assert!(!snes.receive_satellaview_frame(0x125, 0x10, [2; 22]));
    assert!(snes.receive_satellaview_frame(0x124, 0x10, [2; 22]));
    assert!(snes.receive_satellaview_frame(0x124, 0x80, [3; 22]));
    assert_eq!(snes.peek(0x218b), 0x10);
    assert_eq!(snes.bus.read_raw(0x80218b), 0x10);
    assert_eq!(snes.bus.read_raw(0x218b), 0x80);
    assert_eq!(snes.bus.read_raw(0x218d), 0x90);
    assert_eq!(snes.bus.read_raw(0x218d), 0);
    assert_eq!(snes.bus.read_raw(0x218c), 2);
    let mut copy = machine(None);
    copy.load_state(&snes.save_state()).unwrap();
    assert_eq!(copy.bus.read_raw(0x218a), 0);
    assert_eq!(copy.bus.read_raw(0x2190), 2);
    for _ in 0..21 {
        assert_eq!(copy.bus.read_raw(0x218c), 2);
    }
    assert_eq!(copy.bus.read_raw(0x218c), 3);
    for i in 2..127 {
        assert!(copy.receive_satellaview_frame(0x124, 0, [i; 22]));
    }
    copy.receive_satellaview_frame(0x124, 0, [1; 22]);
    assert_eq!(copy.bus.read_raw(0x2190), 0xff);
}

#[test]
fn time_channel_is_deterministic_and_emits_a_single_frame_after_midnight() {
    let mut snes = machine(None);
    snes.set_clock(951_782_398);
    snes.pass_time(1);
    snes.bus.write_raw(0x2191, 1);
    snes.bus.write_raw(0x2192, 1);
    snes.bus.clocks += 21_477_272;
    assert_eq!(snes.bus.read_raw(0x2190), 1);
    assert_eq!(snes.bus.read_raw(0x2191), 0x90);
    let frame: [u8; 22] = std::array::from_fn(|_| snes.bus.read_raw(0x2192));
    assert_eq!(&frame[4..7], &[13, 1, 1]);
    assert_eq!(&frame[10..18], &[0, 0, 0, 2, 29, 2, 0xd0, 7]);
}

#[test]
fn psram_location_selects_all_four_megabytes_and_precedes_extmem() {
    let mut snes = machine(Some(&vec![0x5c; MIB]));
    let bus = &mut snes.bus;
    for n in [7, 8] {
        bit(bus, n, false);
    } // unmap both BIOS mirrors
    for n in [4, 10] {
        bit(bus, n, true);
    } // enable both PSRAM and EXTMEM mirrors
    for hirom in [false, true] {
        bit(bus, 2, hirom);
        for location in 0..4 {
            bit(bus, 5, location & 1 != 0);
            bit(bus, 6, location & 2 != 0);
            bit(bus, 11, location & 2 != 0);
            commit(bus);
            let start = if hirom {
                0x408055 + location * MIB as u32
            } else {
                0x008055 + location * 2 * MIB as u32
            };
            let marker = 0x80 + location as u8;
            bus.write_raw(start, marker);
            assert_eq!(bus.read_raw(start | 0x800000), marker);
            if hirom {
                assert_eq!(bus.read_raw(start - 0x400000), marker);
            } else if location >= 2 {
                assert_eq!(bus.read_raw(start - 0x8000), marker);
            }
            // The second 512 KiB is EXTMEM only for even locations.
            let other = start + if hirom { 0x80000 } else { 0x100000 };
            let expected = (location & 1 != 0).then_some(0x5c);
            assert_eq!(bus.cart.read(other), expected);
        }
    }
}

#[test]
fn bad_mcc_state_and_truncated_saves_cannot_replace_the_inserted_pack() {
    let mut snes = machine(Some(&vec![0xa7; MIB]));
    let mut damaged = snes.clone();
    let Chip::Satellaview(board) = &mut damaged.bus.cart.chip else {
        panic!()
    };
    board.active |= 1;
    damaged.bus.cart.ram[SRAM] = 0xaa;
    assert_eq!(snes.load_state(&damaged.save_state()), Err(Error::BadState));
    assert_eq!(
        snes.load_save_data(&damaged.bus.cart.ram[..SRAM + MIB - 1]),
        Err(Error::BadSave)
    );
    assert_eq!(snes.peek(0xc00000), 0xa7);
    assert_eq!(
        Snes::satellaview(&bios()[..0x8000], None).err(),
        Some(Error::BadFirmware)
    );
    assert_eq!(
        Snes::satellaview(&bios(), Some(&[0; 31])).err(),
        Some(Error::InvalidRom)
    );
}
