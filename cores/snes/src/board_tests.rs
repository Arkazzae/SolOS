//! Exercise the cartridge through the S-CPU bus, including the low I/O
//! region, which takes a different path from ordinary cartridge accesses.

use super::*;

fn image(map: u8, chip: u8, subtype: u8) -> Vec<u8> {
    let (size, header) = match map {
        0x35 => (0x500000, 0x40ffc0),
        0x3a => (0x200000, 0xffc0),
        _ => (0x80000, 0x7fc0),
    };
    let mut rom = vec![0; size];
    rom[header - 1] = subtype;
    rom[header..header + 21].fill(b' ');
    rom[header + 21..header + 25].copy_from_slice(&[map, chip, 12, 3]);
    rom[header + 60..header + 62].copy_from_slice(&0x8000u16.to_le_bytes());
    rom[header - 0x7fc0] = 0xdb; // STP
    rom
}

fn machine(rom: &[u8], firmware: Option<&[u8]>) -> Snes {
    let mut snes = Snes::with_firmware(rom, firmware).unwrap();
    snes.set_ppu_threads(0);
    snes
}

#[test]
fn obc1_redirects_both_tables_and_merges_two_high_bits_at_a_time() {
    let rom = image(0x30, 0x25, 0);
    let mut snes = machine(&rom, None);
    assert_eq!(snes.cartridge().mapper, Mapper::Obc1);
    let bus = &mut snes.bus;
    for (select, base) in [(0, 0x7c00), (1, 0x7800)] {
        bus.write_raw(0x807ff5, select);
        for i in 0..128 {
            bus.write_raw(0x707ff6, 0x80 | i);
            for j in 0..4 {
                let v = i ^ j ^ select;
                bus.write_raw(0xbf7ff0 + u32::from(j), v);
                assert_eq!(bus.read_raw(base + 4 * u32::from(i) + u32::from(j)), v);
            }
            bus.write_raw(0xf1fff4, 0xfc | i & 3);
            if i % 4 == 3 {
                assert_eq!(bus.read_raw(base + 0x200 + u32::from(i / 4)), 0xe4);
                assert_eq!(bus.read_raw(0x7ff4), 0xe4);
            }
        }
    }
    assert_eq!(bus.read_raw(0x7dfc), 127);
    assert_eq!(bus.read_raw(0x79fc), 126);
    let mut fresh = machine(&rom, None);
    fresh.load_save_data(snes.save_data().unwrap()).unwrap();
    assert_eq!(fresh.peek(0x7ff0), 126);
    assert_eq!(fresh.peek(0x7ff4), 0xe4);
    assert_eq!(fresh.peek(0x808000), 0xdb);
}

#[test]
fn st010_maps_chip_ram_instead_of_lorom_sram_and_runs_multiply() {
    let mut rom = image(0x30, 0xf6, 1);
    rom[0x7fd8] = 0;
    let mut snes = machine(&rom, None);
    assert_eq!(snes.cartridge().mapper, Mapper::St010);
    assert_eq!(snes.save_data().unwrap().len(), 4096);
    let bus = &mut snes.bus;
    bus.write_raw(0x680000, 7);
    bus.write_raw(0xe80002, 6);
    bus.write_raw(0x700000, 99);
    bus.write_raw(0x6f7020, 6);
    bus.write_raw(0x680021, 0x80);
    assert_eq!(bus.read_raw(0xef1010), 84);
    assert_eq!(bus.read_raw(0x680021), 0);
    assert_eq!(bus.read_raw(0x608000), 0xdb);
    assert_eq!(bus.cart.read(0x604000), None);
    assert_eq!(snes.save_data().unwrap()[0], 7);
    rom[0x7fbf] = 2;
    assert_eq!(Snes::new(&rom).err(), Some(Error::UnsupportedChip(0xf6)));
}

#[test]
fn st011_program_writes_the_last_shared_ram_word_and_replies_via_dr() {
    let mut rom = image(0x30, 0xf6, 1);
    rom[0x7fc0..0x7fd2].copy_from_slice(b"2DAN MORITA SHOUGI");
    assert_eq!(Snes::new(&rom).err(), Some(Error::MissingFirmware("st011")));
    let mut fw = vec![0; 52 * 1024];
    let load = |dst: u32, value: u32| 0xc00000u32 | value << 6 | dst;
    for (i, op) in [load(4, 0x7ff), load(15, 0xcafe), load(6, 0x5678), 0x97c00c]
        .into_iter()
        .enumerate()
    {
        fw[3 * i..3 * i + 3].copy_from_slice(&op.to_le_bytes()[..3]);
    }
    let mut snes = machine(&rom, Some(&fw));
    assert_eq!(snes.cartridge().mapper, Mapper::St011);
    snes.run_frame([0; 2]);
    assert_eq!(&snes.save_data().unwrap()[4094..], &[0xfe, 0xca]);
    assert_eq!(snes.bus.read_raw(0xe00000), 0x78);
    let mut copy = machine(&rom, Some(&fw));
    copy.load_state(&snes.save_state()).unwrap();
    assert_eq!(copy.bus.read_raw(0x673ffe), 0x56);
}

#[test]
fn spc7110_registers_are_live_on_cpu_reads_only() {
    let mut rom = image(0x3a, 0xf5, 0);
    rom[0x100000..0x100003].copy_from_slice(&[3, 5, 7]);
    let mut snes = machine(&rom, None);
    assert_eq!(snes.cartridge().mapper, Mapper::Spc7110);
    let bus = &mut snes.bus;
    bus.write_raw(0x804813, 0);
    assert_eq!(bus.peek(0x4810), 3);
    assert_eq!(bus.read_raw(0xbf4810), 3);
    assert_eq!(bus.read_raw(0x4810), 5);
    bus.write_raw(0x4820, 6);
    bus.write_raw(0x4824, 7);
    bus.write_raw(0x4825, 0);
    assert_eq!(bus.read_raw(0x482f) & 0x80, 0x80);
    bus.advance(32);
    assert_eq!(bus.read_raw(0x804828), 42);
    assert_eq!(bus.cart.read(0x4842), None);
}

#[test]
fn sharp_serial_read_resumes_and_battery_tracks_time_offline() {
    let rom = image(0x35, 0x55, 0);
    let mut snes = machine(&rom, None);
    // 1999-12-31 23:59:59, Friday.
    for d in [14, 4, 13, 14, 0, 9, 5, 9, 5, 3, 2, 1, 3, 12, 9, 9, 9, 13] {
        snes.bus.write_raw(0xbf2801, d);
    }
    assert_eq!(snes.peek(0x2800), 15);
    assert_eq!(snes.bus.read_raw(0x2800), 15);
    assert_eq!(snes.bus.read_raw(0x2800), 9);
    let mut copy = machine(&rom, None);
    copy.load_state(&snes.save_state()).unwrap();
    for d in [5, 9, 5, 3, 2, 1, 3, 12, 9, 9, 9, 5, 15] {
        assert_eq!(copy.bus.read_raw(0x802800), d);
    }
    copy.bus.write_raw(0x206321, 0xab);
    let mut battery = copy.save_data_at(100).unwrap();
    let mut fresh = machine(&rom, None);
    fresh.load_save_data_at(&battery, 102).unwrap();
    assert_eq!(fresh.peek(0xa06321), 0xab);
    for d in [15, 1, 0, 0, 0, 0, 0, 1, 0, 1, 0, 0, 10, 6, 15] {
        assert_eq!(fresh.bus.read_raw(0x2800), d);
    }
    let before = fresh.save_state();
    battery[0] = 0xff;
    battery[8192 + 4] = 0xff;
    assert_eq!(fresh.load_save_data_at(&battery, 105), Err(Error::BadSave));
    assert_eq!(before, fresh.save_state());
}

#[test]
fn spc7110_rtc_is_separate_from_the_sharp_protocol_and_resumes_mid_transfer() {
    let rom = image(0x3a, 0xf9, 0);
    let mut snes = machine(&rom, None);
    snes.set_clock(951_782_399); // 2000-02-28 23:59:59
    snes.pass_time(1);
    assert_eq!(snes.bus.cart.read(0x2800), None);
    snes.bus.write_raw(0x4840, 1);
    for d in [12, 6] {
        snes.bus.write_raw(0x804841, d);
        assert_eq!(snes.bus.read_raw(0x4842), 0);
        snes.bus.advance(90);
        assert_eq!(snes.bus.read_raw(0x4842), 0x80);
    }
    assert_eq!(snes.peek(0xbf4841), 9);
    assert_eq!(snes.bus.read_raw(0x4841), 9);
    let mut copy = machine(&rom, None);
    copy.load_state(&snes.save_state()).unwrap();
    for d in [2, 2, 0, 0, 0, 2] {
        copy.bus.advance(90);
        assert_eq!(copy.bus.read_raw(0x4841), d);
    }
}
