use super::*;
use m68k::Bus;

fn words(image: &mut [u8], at: usize, words: &[u16]) {
    for (i, w) in words.iter().enumerate() {
        image[at + 2 * i..at + 2 * i + 2].copy_from_slice(&w.to_be_bytes());
    }
}

/// A tiny system disc written here in 68000 opcodes. The two backdrop
/// colours are deliberately outside the boot area. The IP has no way of
/// showing them unless the SP, CDC and RAM handoff all work.
fn diagnostic() -> Vec<u8> {
    let mut disc = vec![0; 17 * 2048];
    disc[..16].copy_from_slice(b"SEGADISCSYSTEM  ");
    disc[0x100..0x110].copy_from_slice(b"SEGA MEGA DRIVE ");
    disc[0x1f0] = b'U';
    words(&mut disc, 0x30, &[0, 0x200, 0, 0x600]);
    words(&mut disc, 0x40, &[0, 0x800, 0, 0x800]);
    words(
        &mut disc,
        0x200,
        &[
            0x13fc, 2, 0xa1, 0x2003, // grant the sub CPU Word RAM
            0x0839, 0, 0xa1, 0x2021, 0x67f6, // wait for its status flag
            0x41f9, 0xc0, 4, 0x43f9, 0xc0, 0, 0x30bc, 0x8c81, 0x30bc, 0x8f02, 0x30bc, 0x8174,
            0x46fc, 0x2000, 0x20bc, 0xc000, 0, // set CRAM write address 0
            0x0839, 4, 0xa1, 3, // test B
            0x6708, 0x32b9, 0x20, 0, 0x6006, 0x32b9, 0x20, 2, // display selected word
            0x60e0,
        ],
    );
    disc[0x800..0x80b].copy_from_slice(b"MAIN    SYS");
    words(&mut disc, 0x80c, &[0x100, 0, 0, 0, 0, 0x800, 0, 0x20]);
    words(
        &mut disc,
        0x820,
        &[
            8, 0x28, 0x10, 0, 0x5239, 0xfe, 1, 0x4e75, // count boots in backup RAM
            0x5239, 0xfe, 3, 0x4e75, // count level 2 callbacks
            0, 16, 0, 1, // ROMREADN table
        ],
    );
    words(
        &mut disc,
        0x848,
        &[
            0x0839, 1, 0xff, 0x8003, 0x67f6, 0x13fc, 7, 0xff, 0x8004, // CDC to Word RAM
            0x41f8, 0x6038, 0x7020, 0x4eb8, 0x5f22, 0x303c, 0x8a, 0x4eb8, 0x5f22,
            0x65f6, // CDCSTAT
            0x303c, 0x8b, 0x4eb8, 0x5f22, // CDCREAD
            0x0839, 7, 0xff, 0x8004, 0x67f6, // wait for EDT
            0x303c, 0x8d, 0x4eb8, 0x5f22, // CDCACK
            0x13fc, 1, 0xff, 0x8003, 0x13fc, 1, 0xff, 0x8021, // RAM, status
            0x13fc, 0xa0, 0xff, 0x2001, 0x13fc, 0x20, 0xff, 0x2003, 0x13fc, 0xff, 0xff, 0x2005,
            0x13fc, 0xc0, 0xff, 0x000f, 0x13fc, 0xf0, 0xff, 1, 0x13fc, 0x0f, 0xff, 3, 0x13fc, 0x08,
            0xff, 7, 0x13fc, 0xfe, 0xff, 0x11, // PCM, left only
            0x60fe,
        ],
    );
    words(&mut disc, 0x8000, &[0x000e, 0x00e0]);
    disc
}

fn frame(machine: &mut SegaCd, buttons: u32) {
    machine.run_frame([buttons, 0, 0, 0]);
    assert_eq!(machine.fault(), None);
}

#[test]
fn boot_read_display_pad_audio_interrupts_and_resume() {
    let image = diagnostic();
    let mut cd = SegaCd::new(&image).unwrap();
    let mut ram = vec![0; 8192];
    ram[0] = 6;
    cd.load_sram(&ram).unwrap();
    assert!(cd.load_sram(&[1, 2]).is_err());
    frame(&mut cd, 0);
    frame(&mut cd, 0);
    assert_eq!(cd.size(), (320, 224));
    assert_eq!(&cd.hw.cd.word[..2048], &image[0x8000..]);
    assert_eq!(cd.sram().unwrap()[0], 7);
    assert!(cd.sram().unwrap()[1] > 0);
    assert!(cd.pixels().iter().all(|&p| p == 0xf800));
    assert!((1590..1610).contains(&cd.audio().len()));
    assert!(cd.audio().iter().step_by(2).any(|&v| v > 0));
    assert!(cd.audio().iter().step_by(2).any(|&v| v < 0));
    assert!(cd.audio().iter().skip(1).step_by(2).all(|&v| v == 0));
    let state = cd.save_state();
    frame(&mut cd, pad::SOUTH);
    frame(&mut cd, pad::SOUTH);
    assert!(cd.pixels().iter().all(|&p| p == 0x07e0));
    let expected = (cd.pixels().to_vec(), cd.audio().to_vec(), cd.save_state());
    let mut restored = SegaCd::new(&image).unwrap();
    restored.load_state(&state).unwrap();
    frame(&mut restored, pad::SOUTH);
    frame(&mut restored, pad::SOUTH);
    assert_eq!(restored.pixels(), expected.0);
    assert_eq!(restored.audio(), expected.1);
    assert!(restored.save_state() == expected.2);
}

#[test]
fn raw_modes_pal_and_extended_ip() {
    let mut image = diagnostic();
    image[0x1f0] = b'E';
    for (mode, offset) in [(1, 16), (2, 24)] {
        let mut raw = vec![0; 2352 * 17];
        for (frame, data) in raw.chunks_exact_mut(2352).zip(image.chunks_exact(2048)) {
            frame[1..11].fill(0xff);
            frame[15] = mode;
            frame[offset..offset + 2048].copy_from_slice(data);
        }
        let mut cd = SegaCd::new(&raw).unwrap();
        assert_eq!(cd.hw.cd.disc.header(16), [0, 2, 0x16, mode]);
        assert!((49.0..51.0).contains(&cd.frame_hz()));
        frame(&mut cd, 0);
        frame(&mut cd, 0);
        assert!(cd.pixels().iter().all(|&p| p == 0xf800));
    }
    image.copy_within(0x200..0x800, 0x1000);
    image[0x200..0x800].fill(0);
    words(&mut image, 0x30, &[0, 0x1000]);
    let mut cd = SegaCd::new(&image).unwrap();
    assert_eq!(cd.main.pc, 0xff0600);
    frame(&mut cd, 0);
    frame(&mut cd, 0);
    assert_eq!(cd.pixels()[0], 0xf800);
}

#[test]
fn reject_bad_ranges_and_foreign_or_partial_states() {
    let mut image = diagnostic();
    for at in [0, 16, 2048, 8191] {
        assert!(SegaCd::new(&image[..at]).is_err());
    }
    for at in [0, 0x30, 0x34, 0x38, 0x40, 0x44, 0x48, 0x818, 0x822] {
        let mut bad = image.clone();
        bad[at..at + 4].fill(0xff);
        assert!(SegaCd::new(&bad).is_err(), "accepted {at:x}");
    }
    let mut cd = SegaCd::new(&image).unwrap();
    let initial = cd.save_state();
    let mut corrupt = initial.clone();
    corrupt[90000] ^= 1;
    image[0x8000] ^= 1; // same boot area, different game data
    let foreign = SegaCd::new(&image).unwrap().save_state();
    for data in [&[][..], &corrupt, &initial[..initial.len() - 1], &foreign] {
        assert!(cd.load_state(data).is_err());
        assert!(cd.save_state() == initial);
    }
}

#[test]
fn program_window_reset_bus_request_and_write_protection() {
    let mut image = diagnostic();
    image[0x44..0x48].fill(0);
    words(&mut image, 0x200, &[0x60fe]);
    let mut cd = SegaCd::new(&image).unwrap();
    cd.hw.write8(0xa12003, 0xc0);
    cd.hw.write16(0x20000, 0x1234);
    assert_eq!(cd.hw.cd.read16(0x60000), 0x1234);
    cd.hw.write16(0xa12002, 0x0100);
    cd.hw.write32(0x20000, 0x5e00);
    cd.hw.write32(0x20004, 0x3000);
    cd.hw.write32(0x23000, 0x13fc0042);
    cd.hw.write32(0x23004, 0x00ff8021);
    cd.hw.write16(0x23008, 0x60fe);
    cd.hw.cd.write16(4, 0xffff);
    assert_eq!(cd.hw.cd.read32(4), 0x3000);
    cd.hw.write8(0xa12001, 1);
    frame(&mut cd, 0);
    assert_eq!(cd.hw.read8(0xa12021), 0x42);
    assert_eq!(cd.hw.read16(0x23008), 0xffff);
    let count = cd.sub.instructions;
    cd.hw.write8(0xa12001, 3);
    frame(&mut cd, 0);
    assert_eq!(cd.sub.instructions, count);
    assert_eq!(cd.hw.read16(0x23008), 0x60fe);
}

#[test]
fn split_ram_dot_priority_cell_view_and_mailboxes() {
    let mut hw = SegaCd::new(&diagnostic()).unwrap().hw;
    hw.write16(0x200000, 0xabcd);
    assert_eq!(hw.cd.read16(0x80000), 0xffff);
    hw.write8(0xa12003, 2);
    assert_eq!(hw.cd.read16(0x80000), 0xabcd);
    hw.cd.write8(0xff8003, 4);
    assert_eq!(hw.read16(0x200000), 0xabcd);
    hw.cd.write16(0xc0000, 0x1030);
    assert_eq!(hw.cd.read16(0x80000), 0x0100);
    hw.cd.write8(0xff8003, 0x0c);
    hw.cd.write16(0x80000, 0x0204);
    assert_eq!(hw.cd.read16(0xc0000), 0x1430);
    hw.cd.write8(0xff8003, 0x14);
    hw.cd.write16(0x80000, 0x0008);
    assert_eq!(hw.cd.read16(0xc0000), 0x1830);
    hw.cd.write16(0xc0100, 0x9753);
    hw.cd.write8(0xff8003, 5);
    assert_eq!(hw.read16(0x200000), 0x1830);
    assert_eq!(hw.read16(0x220004), 0x9753);
    hw.write16(0xa12010, 0x1234);
    hw.cd.write16(0xff8010, 0xdead);
    assert_eq!(hw.cd.read16(0xff8010), 0x1234);
    hw.cd.write16(0xff8020, 0xcafe);
    hw.write16(0xa12020, 0xffff);
    assert_eq!(hw.read16(0xa12020), 0xcafe);
}

#[test]
fn timers_font_and_register_interrupts() {
    let mut hw = SegaCd::new(&diagnostic()).unwrap().hw;
    hw.cd.write8(0xff804d, 0xe1);
    hw.cd.write16(0xff804e, 0xa50f);
    assert_eq!(hw.cd.read32(0xff8050), 0xe1e11e1e);
    assert_eq!(hw.cd.read32(0xff8054), 0x1111eeee);
    hw.cd.write8(0xff8033, 12);
    hw.cd.write8(0xff8031, 1);
    hw.write8(0xa12000, 1);
    hw.cd.advance(767);
    assert_eq!(hw.cd.irq(), 2);
    assert_eq!(hw.read16(0xa1200c), 1);
    hw.cd.advance(1);
    assert_eq!(hw.cd.irq(), 3);
    hw.cd.ack_irq(3);
    assert_eq!(hw.cd.irq(), 2);
    hw.cd.write16(0xff800c, 0);
    assert_eq!(hw.read16(0xa1200c), 0);
}

#[test]
fn host_read_and_bios_copy_resume_mid_sector() {
    let mut cd = SegaCd::new(&diagnostic()).unwrap();
    let board = &mut cd.hw.cd;
    board.drive.read(15, 17);
    for _ in 0..340 {
        board.advance(1000);
    }
    board.write8(0xff8004, 2);
    assert_eq!(board.drive.select(&board.disc), Some(0x00021501));
    assert_eq!(cd.hw.read16(0xa12008), 0x0002);
    let state = cd.save_state();
    assert_eq!(cd.hw.read16(0xa12008), 0x1501);
    cd.load_state(&state).unwrap();
    assert_eq!(cd.hw.read16(0xa12008), 0x1501);
    let board = &mut cd.hw.cd;
    board.drive.ack();
    board.write8(0xff8004, 3);
    assert_eq!(board.drive.select(&board.disc), Some(0x00021601));
    cd.sub.a[0] = 0x10000;
    cd.sub.a[1] = 0x9000;
    cd.sub.d[0] = 0x8c;
    board.bios(&mut cd.sub);
    assert_eq!(cd.sub.sr & 1, 0);
    assert_eq!(cd.sub.a[0], 0x10800);
    assert_eq!(cd.sub.a[1], 0x9004);
    assert_eq!(board.read32(0x9000), 0x00021601);
    assert_eq!(board.read32(0x10000), 0x000e00e0);
    board.drive.ack();
    assert!(!board.drive.ready());
}

#[test]
fn direct_cdd_play_and_cdc_program_dma() {
    let mut board = SegaCd::new(&diagnostic()).unwrap().hw.cd;
    board.write16(0xff8004, 0x050a);
    board.write8(0xff8007, 0x84); // decode frames
    board.write8(0xff8033, 0x30);
    board.write8(0xff8037, 4);
    for (i, digit) in [3, 0, 0, 0, 0, 2, 1, 6, 0, 3].into_iter().enumerate() {
        board.write8(0xff8042 + i as u32, digit);
    }
    for _ in 0..167 {
        board.advance(1000);
    }
    assert_eq!(board.irq(), 4);
    board.write8(0xff8005, 4);
    assert_eq!(board.read8(0xff8007), 0);
    assert_eq!(board.read8(0xff8007), 2);
    assert_eq!(board.read8(0xff8007), 0x16);
    board.write16(0xff800a, 0x3000); // address $18000
    board.write8(0xff8005, 1);
    for v in [0x42, 3, 0, 4, 0, 0] {
        board.write8(0xff8007, v);
    }
    board.advance(32);
    assert_eq!(board.read32(0x18000), 0x000e00e0);
    assert_eq!(board.irq(), 5);
    assert_eq!(board.read8(0xff8004), 0x85);
}

#[test]
fn stamp_trace_scale_reverse_and_interrupt_after_restore() {
    let mut cd = SegaCd::new(&diagnostic()).unwrap();
    cd.hw.write8(0xa12003, 2);
    let b = &mut cd.hw.cd;
    b.write8(0xff8033, 2);
    b.write16(0x82000, 1); // stamp 1 at the map origin
    b.write32(0x80080, 0x12345678);
    b.write32(0x80084, 0x9abcdef0);
    b.write32(0x81000, 0);
    b.write32(0x81004, 0x0400_0000); // half-pixel steps
    b.write32(0x81008, 0x0038_0008);
    b.write32(0x8100c, 0xf800_0000); // backwards from (7,1)
    for (i, w) in [0, 0x800, 0, 0xc00, 0, 8, 2, 0x400].into_iter().enumerate() {
        b.write16(0xff8058 + 2 * i as u32, w);
    }
    b.advance(32);
    assert_eq!(b.read32(0x83000), 0x11223344);
    assert_eq!(b.read16(0xff8064), 1);
    assert_eq!(b.read8(0xff8058), 0x80);
    let mid = cd.save_state();
    cd.hw.cd.advance(32);
    assert_eq!(cd.hw.cd.read32(0x83004), 0x0fedcba9);
    cd.load_state(&mid).unwrap();
    let b = &mut cd.hw.cd;
    assert_eq!(b.read32(0x83004), 0);
    b.advance(32);
    assert_eq!(b.read32(0x83004), 0x0fedcba9);
    assert_eq!(b.read16(0xff8064), 0);
    assert_eq!(b.read8(0xff8058), 0);
    assert_eq!(b.irq(), 1);
    b.write16(0x82000, 0x4001); // 180 degrees
    b.write32(0x800fc, 0xdeadbeef);
    b.write32(0x81004, 0x0800_0000);
    b.write16(0xff8064, 1);
    b.write16(0xff8066, 0x400);
    b.advance(32);
    assert_eq!(b.read32(0x83000), 0xfeebdaed);
}

#[test]
fn both_six_button_pads_follow_the_mega_drive_mapping() {
    let mut cd = SegaCd::new(&diagnostic()).unwrap();
    cd.run_frame([
        pad::SOUTH | pad::EAST | pad::WEST | pad::START,
        pad::L1 | pad::NORTH | pad::R1 | pad::SELECT,
        0,
        0,
    ]);
    assert_eq!(
        cd.hw.io.pads,
        [
            md::A | md::B | md::C | md::START,
            md::X | md::Y | md::Z | md::MODE
        ]
    );
}

#[test]
fn reset_in_the_middle_of_a_frame_keeps_audio_already_mixed() {
    let mut image = diagnostic();
    image[0x44..0x48].fill(0);
    // DBRA until a few scanlines elapse, then RESET the peripherals.
    words(
        &mut image,
        0x200,
        &[0x303c, 3000, 0x51c8, 0xfffe, 0x4e70, 0x60fe],
    );
    let mut cd = SegaCd::new(&image).unwrap();
    frame(&mut cd, 0);
    assert_eq!(cd.main.pc, 0xff000a);
    assert!(cd.audio().len() > 1500);
}
