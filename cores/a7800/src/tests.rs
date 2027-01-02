use super::*;

fn image(size: usize) -> Vec<u8> {
    let mut image = vec![0; 128 + size];
    image[0] = 4;
    image[1..10].copy_from_slice(b"ATARI7800");
    image[49..53].copy_from_slice(&(size as u32).to_be_bytes());
    image[55..57].fill(1);
    image
}

fn gray(level: u16) -> u16 {
    let luma = level * 17;
    (luma >> 3) << 11 | (luma >> 2) << 5 | (luma >> 3)
}

// A standalone 6502 cartridge with a two-line object followed by a DLI
// zone. The left stick moves the object. P1 left fire lights the backdrop
// and P2 right fire sounds a tone. The NMI counts frames in zero page.
fn diagnostic() -> Vec<u8> {
    let mut cart = image(0x4000);
    let rom = &mut cart[128..];
    let mut code = vec![
        0x78, 0xd8, 0xa2, 0xff, 0x9a, // SEI, CLD, LDX #$ff, TXS
        0xa9, 7, 0x85, 1, // cartridge mode
        0xa9, 0x14, 0x8d, 0x83, 2, 0xa9, 0, 0x8d, 0x82, 2, // dual fire
        0xa2, 0x49, 0xbd, 0, 0xc1, 0x9d, 0, 0x18, 0xca, 0x10, 0xf7, // copy DLL and DLs
    ];
    for (reg, value) in [
        (0x2c, 0x18),
        (0x30, 0),
        (0x21, 5),
        (0x22, 10),
        (0x23, 15),
        (0x15, 4),
        (0x17, 18),
        (0x3c, 0x40),
    ] {
        code.extend([0xa9, value, 0x85, reg]);
    }
    let frame = code.len() as u8;
    code.extend([
        0xa9, 3, 0x24, 9, 0x10, 2, 0xa9, 11, 0x85, 0x20, // INPT1
        0xa9, 0, 0x24, 10, 0x10, 2, 0xa9, 8, 0x85, 0x19, // INPT2
        0xad, 0x80, 2, 0x29, 0x80, 0xd0, 3, 0xee, 0x44, 0x18, // SWCHA
        0x24, 0x28, 0x30, 0xfc, 0x24, 0x28, 0x10, 0xfc, // wait for VBLANK
        0x85, 0x24, 0x85, 0x24, 0x85, 0x24, 0x85, 0x24, // WSYNC to line zero
        0x4c, frame, 0xc0,
    ]);
    rom[..code.len()].copy_from_slice(&code);
    rom[0xf0..0xf3].copy_from_slice(&[0xe6, 0x40, 0x40]); // INC $40, RTI
    rom[0x100..0x103].copy_from_slice(&[1, 0x18, 0x40]);
    for entry in rom[0x103..0x133].chunks_exact_mut(3) {
        entry.copy_from_slice(&[15, 0x18, 0x48]);
    }
    rom[0x103] |= 0x80;
    rom[0x140..0x145].copy_from_slice(&[0, 0x40, 0xd0, 31, 8]);
    rom[0x1100] = 0x6c;
    rom[0x1000] = 0x93;
    rom[0x3ffa..].copy_from_slice(&[0xf0, 0xc0, 0, 0xc0, 0xf0, 0xc0]);
    cart
}

#[test]
fn interactive_rom_drives_display_nmi_sound_and_two_controllers() {
    let mut m = A7800::new(&diagnostic()).unwrap();
    assert_eq!(m.cpu.pc, 0xc000);
    m.run_frame([0; 4]);
    assert_eq!(m.fault(), None);
    assert_eq!(m.size(), (320, 240));
    assert_eq!(m.pixels()[0], gray(3));
    assert_eq!(&m.pixels()[16..24], &[5, 5, 10, 10, 15, 15, 3, 3].map(gray));
    assert_eq!(&m.pixels()[336..344], &[10, 10, 5, 5, 3, 3, 15, 15].map(gray));
    assert!(m.pixels()[640..].iter().all(|&p| p == gray(3)));
    assert_eq!(m.cpu.s, 0xff);
    assert_eq!(m.mem.read(0x40), 1);
    assert!(m.audio().iter().all(|&s| s == 0));

    m.run_frame([pad::SOUTH | pad::RIGHT, pad::EAST, 0, 0]);
    assert_eq!(m.mem.read(0x40), 2);
    assert_eq!(m.pixels()[16], gray(11));
    assert_eq!(m.pixels()[18], gray(5));
    assert!((1600..=1602).contains(&m.audio().len()));
    assert!(m.audio().chunks_exact(2).all(|s| s[0] == s[1]));
    assert!(m.audio().iter().any(|&s| s > 0));
    assert!(m.audio().iter().any(|&s| s < 0));
}

#[test]
fn quick_resume_restores_audio_phase_interrupts_and_picture_across_instances() {
    let cart = diagnostic();
    let mut m = A7800::new(&cart).unwrap();
    m.run_frame([pad::SOUTH, pad::EAST, 0, 0]);
    let snapshot = m.save_state();
    let mut fresh = A7800::new(&cart).unwrap();
    fresh.load_state(&snapshot).unwrap();
    assert_eq!(m.pixels(), fresh.pixels());
    assert!(fresh.audio().is_empty());
    for inputs in [[pad::RIGHT, pad::EAST, 0, 0], [pad::SOUTH, 0, 0, 0], [0; 4]] {
        m.run_frame(inputs);
        fresh.run_frame(inputs);
        assert_eq!(m.pixels(), fresh.pixels());
        assert_eq!(m.audio(), fresh.audio());
        assert_eq!(m.save_state(), fresh.save_state());
    }
}

#[test]
fn damaged_foreign_and_out_of_range_snapshots_leave_play_untouched() {
    let mut cart = diagnostic();
    let mut m = A7800::new(&cart).unwrap();
    m.run_frame([0; 4]);
    let before = m.save_state();
    let mut torn = before.clone();
    torn[100] ^= 0x80;
    let mut invalid = m.clone();
    invalid.slow_phase = 12;
    cart[0x200] ^= 1;
    let other = A7800::new(&cart).unwrap();
    for bad in [
        &[][..],
        &before[..42],
        &torn,
        &invalid.save_state(),
        &other.save_state(),
    ] {
        assert!(m.load_state(bad).is_err());
        assert_eq!(m.save_state(), before);
    }
}

#[test]
fn rejects_broken_headers_unsupported_audio_regions_and_inconsistent_banking() {
    let cart = diagnostic();
    for len in [0, 10, 127, 128, cart.len() - 1] {
        assert!(A7800::new(&cart[..len]).is_err());
    }
    for (at, value) in [(0, 9), (1, 0), (57, 1), (64, 1), (64, 3), (65, 128), (67, 1)] {
        let mut bad = cart.clone();
        bad[at] = value;
        assert!(A7800::new(&bad).is_err());
    }
    let mut legacy = cart;
    legacy[0] = 3;
    legacy[54] = 1;
    assert!(A7800::new(&legacy).is_err());
    legacy[0] = 4; // v4 supersedes legacy mapper flags
    assert!(A7800::new(&legacy).is_ok());
}

#[test]
fn supergame_switches_only_the_middle_window_and_restores_extra_ram() {
    for (v3, v4, banks, base) in [(6, 1, 4, 0), (10, 4, 9, 1), (18, 5, 8, 0)] {
        let mut cart = image(banks * 0x4000);
        for (i, bank) in cart[128..].chunks_exact_mut(0x4000).enumerate() {
            bank.fill(i as u8 + 1);
        }
        cart[54] = v3;
        cart[64] = 1;
        cart[65] = v4;
        for version in [3, 4] {
            cart[0] = version;
            let mut m = A7800::new(&cart).unwrap();
            assert_eq!(m.read(0x8000), 1 + base);
            m.write(0x8ffc, 2);
            m.write(0x4444, 0xba);
            let low = match v4 {
                1 => 0xba,
                4 => 1,
                _ => 7,
            };
            assert_eq!(m.read(0x4444), low);
            assert_eq!(m.read(0x8001), 3 + base);
            assert_eq!(m.read(0xffff), banks as u8);
            let saved = m.save_state();
            m.write(0xbfff, 0xff);
            assert_eq!(m.read(0x8000), banks as u8);
            m.write(0x4444, 0);
            m.load_state(&saved).unwrap();
            assert_eq!(m.read(0x4444), low);
            assert_eq!(m.read(0x8000), 3 + base);
        }
    }
}

#[test]
fn ram_shadows_riot_ports_and_button_modes_are_independent() {
    let mut m = A7800::new(&diagnostic()).unwrap();
    for (i, (a, b)) in [
        (0x0040, 0x2040),
        (0x01ff, 0x21ff),
        (0x2601, 0x2e01),
        (0x04ff, 0x05ff),
    ]
    .into_iter()
    .enumerate()
    {
        m.write(a, 123 + i as u8);
        assert_eq!(m.read(b), 123 + i as u8);
    }
    m.write(0x1800, 7);
    m.write(0x2800, 12);
    assert_eq!(m.read(0x1800), 7);
    m.pads = [
        joystick(pad::UP | pad::EAST | pad::WEST),
        joystick(pad::LEFT | pad::SOUTH | pad::START | pad::SELECT),
    ];
    assert_eq!(m.read(0x280), 0xeb);
    assert_eq!(m.read(0x282) & 11, 0);
    assert_eq!(m.read(0x0c) | m.read(0x0d), 0);
    m.write(0x283, 0x14);
    m.write(0x282, 0x10); // enable independent buttons on P1 only
    assert_eq!(m.read(8), 0x80);
    assert_eq!(m.read(9), 0);
    assert_eq!(m.read(0x0c), 0x80);
    assert_eq!(m.read(0x0d), 0);
    m.write(0x282, 0);
    assert_eq!(m.read(0x0a), 0);
    assert_eq!(m.read(0x0b), 0x80);
    assert_eq!(m.read(0x0d), 0x80);
    m.write(0x294, 10);
    assert_eq!(m.read(0x284), 9);
    m.write(0x24, 0);
    assert_eq!(m.read(0x285) & 0x80, 0x80);
    assert_eq!(m.line, 1);
}

#[test]
fn jammed_cpu_and_unterminated_display_lists_cannot_stall_a_frame() {
    let mut cart = diagnostic();
    cart[128] = 0x02;
    let mut m = A7800::new(&cart).unwrap();
    m.maria.write(0x2c, 0x18);
    m.maria.write(0x3c, 0x40);
    for a in 0x1800..0x1900 {
        m.mem.write(a, 0xff);
    }
    for a in 0x1801..0x1803 {
        m.mem.write(a, 0x18);
    }
    assert_eq!(m.maria.dma(&m.mem, 16).0, LINE - DMA_START);
    m.run_frame([0; 4]);
    assert!(m.fault().is_some());
    assert_eq!(m.line, 0);
    assert!(m.audio().len() >= 1600);
}

// Set palette entries to their low nibbles on a grey ramp so that a row
// of expected pixel indices can be compared after actual RGB conversion.
fn display(ctrl: u8, zone: u8, objects: &[u8]) -> A7800 {
    let mut m = A7800::new(&diagnostic()).unwrap();
    m.maria.write(0x2c, 0x18);
    m.maria.write(0x30, 0);
    m.maria.write(0x3c, 0x40 | ctrl);
    for reg in 1..32 {
        if reg & 3 != 0 {
            m.maria.write(0x20 + reg, reg & 15);
        }
    }
    for (i, value) in [zone, 0x18, 0x40, 0x80, 0x18, 0x80].into_iter().enumerate() {
        m.mem.write(0x1800 + i as u16, value);
    }
    for (i, &v) in objects.iter().enumerate() {
        m.mem.write(0x1840 + i as u16, v);
    }
    m
}

#[test]
fn all_six_maria_modes_have_distinct_bit_and_palette_wiring() {
    // At zone offset 1, the graphic is the diagnostic byte $6c = 0110 1100.
    for (mode, wide, palette, expected) in [
        (0, false, 0, [1, 1, 2, 2, 3, 3, 0, 0]),  // 160A
        (0, true, 0, [13, 13, 2, 2, 0, 0, 0, 0]), // 160B
        (3, false, 0, [0, 2, 2, 0, 2, 2, 0, 0]),  // 320A
        (2, true, 0, [1, 3, 2, 0, 0, 0, 0, 0]),   // 320B
        (3, true, 0, [0, 14, 2, 0, 0, 0, 0, 0]),  // 320C
        (2, false, 3, [1, 3, 3, 1, 3, 3, 0, 0]),  // 320D
    ] {
        let flags = if wide { 0xc0 } else { 0x40 };
        let mut m = display(mode, 1, &[0, flags, 0xd0, palette << 5 | 31, 0]);
        assert_eq!(m.maria.dma(&m.mem, 16), (37, false));
        let mut pixels = [0; 8];
        m.maria.paint(17, 0, &mut pixels);
        assert_eq!(pixels, expected.map(gray));
        assert_eq!(m.maria.dma(&m.mem, 17), (37, true)); // DLI on next zone
    }
}

#[test]
fn indirect_double_width_map_crosses_a_page_and_wraps_the_x_position() {
    let mut m = display(0x10, 0, &[0xff, 0x60, 0x19, 30, 254]);
    m.maria.write(0x34, 0x20);
    m.mem.write(0x19ff, 0xff);
    m.mem.write(0x1a00, 0x40);
    m.mem.write(0x20ff, 0x55);
    m.mem.write(0x2100, 0xaa);
    m.mem.write(0x2040, 0xff);
    m.mem.write(0x2041, 0x55);
    assert_eq!(m.maria.dma(&m.mem, 16), (32 + 10 + 2 * 9, true));
    let mut pixels = [0; 30];
    m.maria.paint(17, 0, &mut pixels);
    assert_eq!(&pixels[..4], &[gray(1); 4]);
    assert_eq!(&pixels[4..12], &[gray(2); 8]);
    assert_eq!(&pixels[12..20], &[gray(3); 8]);
    assert_eq!(&pixels[20..28], &[gray(1); 8]);
    assert_eq!(&pixels[28..], &[0; 2]);
}

#[test]
fn transparency_kangaroo_and_holey_dma_resolve_overlapping_objects() {
    // First object sets every pixel to color 1, then $93 = 10 01 00 11.
    let objects = [0x80, 31, 0x20, 0, 0, 31, 0xd0, 0];
    for (ctrl, flags, expected) in [
        (0, 0, [2, 1, 1, 3]),
        (4, 0, [2, 1, 0, 3]),
        (0, 0x40, [1, 1, 1, 1]), // $d000 falls in the 4 KiB hole
        (0, 0x20, [2, 1, 1, 3]), // outside the 2 KiB hole
    ] {
        let mut m = display(ctrl, flags, &objects);
        m.mem.write(0x2080, 0x55);
        assert_eq!(m.maria.dma(&m.mem, 16), (54, true));
        let mut pixels = [0; 8];
        m.maria.paint(17, 0, &mut pixels);
        assert_eq!([0, 2, 4, 6].map(|i| pixels[i]), expected.map(gray));
    }
}

#[test]
fn switched_bank_is_visible_to_both_cpu_fetches_and_maria() {
    let mut cart = image(4 * 0x4000);
    cart[64] = 1;
    let rom = &mut cart[128..];
    rom[0xfffc..0xfffe].copy_from_slice(&0x8000u16.to_le_bytes());
    rom[..5].copy_from_slice(&[0xa9, 2, 0x8d, 0, 0x80]); // STA $8000 in bank 0
    rom[0x8005..0x8007].copy_from_slice(&[0xa9, 0xaa]); // LDA #$aa in bank 2
    let mut m = A7800::new(&cart).unwrap();
    for _ in 0..3 {
        m.step();
    }
    assert_eq!(m.cpu.a, 0xaa);
    m.maria.write(0x2c, 0x18);
    m.maria.write(0x3c, 0x40);
    m.maria.write(0x22, 0x0f);
    for (i, data) in [0, 0x18, 3, 6, 31, 0x80, 0].into_iter().enumerate() {
        m.mem.write(0x1800 + i as u16, data);
    }
    m.maria.dma(&m.mem, 16);
    let mut pixels = [0; 10];
    m.maria.paint(17, 0, &mut pixels);
    assert_eq!(&pixels[..8], &[0xffff; 8]);
    assert_eq!(&pixels[8..], &[0; 2]);
}

#[test]
fn backdrop_writes_affect_only_the_remainder_of_the_scanline() {
    let mut m = A7800::new(&diagnostic()).unwrap();
    m.write(0x20, 3);
    while m.line < TOP || m.x < LEFT + 40 {
        m.tick();
    }
    m.write(0x20, 8);
    let split = usize::from(m.x - LEFT);
    m.write(0x24, 0);
    m.wait_for_bus();
    assert!(m.pixels()[..split].iter().all(|&p| p == gray(3)));
    assert!(m.pixels()[split..WIDTH].iter().all(|&p| p == gray(8)));
}
