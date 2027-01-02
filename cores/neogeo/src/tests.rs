use super::*;
use m68k::Bus;
use retro::pad;

fn image(sizes: [usize; 6]) -> Vec<u8> {
    let mut cart = vec![0; 4096 + sizes.iter().sum::<usize>()];
    cart[..4].copy_from_slice(b"NEO\x01");
    for (field, n) in cart[4..28].chunks_exact_mut(4).zip(sizes) {
        field.copy_from_slice(&(n as u32).to_le_bytes());
    }
    words(&mut cart[4096..], 0, &[0x0010, 0xf300, 0, 0x100]);
    cart
}

fn words(program: &mut [u8], at: usize, code: &[u16]) {
    for (dst, word) in program[at..].chunks_exact_mut(2).zip(code) {
        dst.copy_from_slice(&word.to_be_bytes());
    }
}

fn diagnostic() -> Vec<u8> {
    let mut cart = image([1024, 32, 256, 0, 0, 128]);
    let program = &mut cart[4096..];
    words(program, 0x64, &[0, 0x200]);
    words(
        program,
        0x200,
        &[
            0x33fc, 4, 0x3c, 12, // acknowledge VBlank
            0x5239, 0x10, 0x11, // increment rolling frame counter
            0x4e73,
        ],
    );
    words(
        program,
        0x100,
        &[
            0x33fc, 0x4f00, 0x40, 2, // pen 1 = red
            0x33fc, 0x100f, 0x40, 4, // pen 2 = blue
            0x33fc, 0x7002, 0x3c, 0, 0x33fc, 0, 0x3c, 2, // FIX tile 0
            0x33fc, 0x8201, 0x3c, 0, 0x33fc, 0xf801, 0x3c, 2, // sprite y=0
            0x33fc, 0x8401, 0x3c, 0, 0x33fc, 0, 0x3c, 2, // x=0
            0x4eb9, 0xc0, 0x44a, // SYSTEM_IO
            0x323c, 0x4f00, 0x1039, 0x30, 0, 0x0200, 16, // active low A
            0x6604, 0x323c, 0x20f0, 0x33c1, 0x40, 2, // select red or green
            0x1039, 0x34, 0, 0x13c0, 0x32, 0, // P2 to sound latch
            0x4e72, 0x2000, // stop until IRQ1
            0x60ce, // restart at SYSTEM_IO
        ],
    );
    let fix = &mut program[1024..];
    fix[16] = 2;
    let m = &mut fix[32..];
    m[..8].copy_from_slice(&[0x31, 0xfe, 0xff, 0xd3, 8, 0x76, 0x18, 0xfd]);
    // NMI echoes the command and sets the tone period from the P2 inputs.
    let mut handler = vec![0xdb, 0, 0xd3, 12, 0x47];
    for (reg, value) in [(7, 62), (8, 11), (1, 1)] {
        handler.extend([0x3e, reg, 0xd3, 4, 0x3e, value, 0xd3, 5]);
    }
    handler.extend([0xaf, 0xd3, 4, 0x78, 0xd3, 5, 0xed, 0x45]);
    m[0x66..0x66 + handler.len()].copy_from_slice(&handler);
    m[256..]
        .chunks_exact_mut(4)
        .for_each(|plane| plane[0] = 255);
    cart
}

#[test]
fn interactive_cartridge_drives_video_irq_both_controllers_and_sound_cpu() {
    let mut ng = NeoGeo::new(&diagnostic()).unwrap();
    ng.run_frame([0; 4]);
    assert_eq!(ng.size(), (320, 224));
    assert_eq!(ng.fault(), None);
    assert_eq!(ng.board.sound.reply(), 255);
    assert_eq!(ng.pixels()[0], 0x001f); // FIX overlaps sprite
    assert_eq!(ng.pixels()[1], 0xf800);
    assert_eq!(ng.pixels()[16], 0);
    let transitions = |audio: &[i16]| audio.windows(2).filter(|p| p[0] < 0 && p[1] > 0).count();
    let before = transitions(ng.audio());
    assert!(before > 5);
    ng.run_frame([pad::SOUTH | pad::START, pad::NORTH | pad::SELECT, 0, 0]);
    assert_eq!(ng.fault(), None);
    assert_eq!(ng.board.read8(0x100011), 1);
    assert_eq!(ng.board.read8(0x10fd97), 16);
    assert_eq!(ng.board.read8(0x10fd9d), 128);
    assert_eq!(ng.board.read8(0x10fdad), 9);
    assert_eq!(ng.board.read8(0x380000), 6);
    assert_eq!(ng.board.read8(0x320000), 127);
    assert_eq!(ng.pixels()[1], 0x07e0);
    assert!(transitions(ng.audio()) > before);
    ng.run_frame([pad::SOUTH, 0, 0, 0]);
    assert_eq!(ng.board.read8(0x10fd97), 0);
    ng.run_frame([0; 4]);
    assert_eq!(ng.pixels()[1], 0xf800);
}

#[test]
fn resume_keeps_scanout_sound_phase_and_cycle_debt_across_instances() {
    let rom = diagnostic();
    let mut a = NeoGeo::new(&rom).unwrap();
    a.run_frame([pad::SOUTH, 0, 0, 0]);
    let state = a.save_state();
    let mut b = NeoGeo::new(&rom).unwrap();
    b.load_state(&state).unwrap();
    assert_eq!(a.pixels(), b.pixels());
    let mut samples = a.audio().len() / 2;
    for frame in 1..=15 {
        let input = [frame, frame << 1, 0, 0];
        a.run_frame(input);
        b.run_frame(input);
        assert!(a.pixels() == b.pixels());
        assert_eq!(a.audio(), b.audio());
        samples += a.audio().len() / 2;
    }
    assert!(a.save_state() == b.save_state());
    assert_eq!(
        samples as u64,
        16 * 1536 * 264 * 48_000u64 / u64::from(MASTER)
    );
}

#[test]
fn damaged_or_mismatched_states_do_not_replace_the_current_machine() {
    let mut rom = diagnostic();
    let mut ng = NeoGeo::new(&rom).unwrap();
    ng.run_frame([0; 4]);
    let saved = ng.save_state();
    rom[4104] ^= 1;
    let alien = NeoGeo::new(&rom).unwrap().save_state();
    assert!(ng.load_state(&alien).is_err());
    let mut damaged = saved.clone();
    damaged[99] ^= 1;
    for data in [&damaged[..], &saved[..saved.len() - 1], &saved[..8]] {
        assert!(ng.load_state(data).is_err());
    }
    // A valid checksum is insufficient for out-of-range device state.
    let mut invalid = ng.clone();
    invalid.sample_phase = MASTER;
    assert!(ng.load_state(&invalid.save_state()).is_err());
    assert!(ng.save_state() == saved);
}

#[test]
fn card_strobes_and_program_banks_are_independent() {
    let mut rom = image([3 << 20, 0, 0, 0, 0, 0]);
    rom[4096 + (1 << 20)] = 0x21;
    rom[4096 + (2 << 20)] = 0x43;
    let mut ng = NeoGeo::new(&rom).unwrap();
    let bus = &mut ng.board;
    assert_eq!(bus.read8(0x200000), 0x21);
    bus.write16(0x2ffff0, 1);
    assert_eq!(bus.read8(0x200000), 0x43);
    bus.write16(0x800002, 0x34);
    assert_eq!(bus.read16(0x800002), 0xffff);
    bus.write8(0x3a0005, 0);
    bus.write8(0x3a0017, 0);
    bus.write16(0x800002, 0x42);
    bus.write8(0x3a0015, 0);
    bus.write16(0x800002, 0x10);
    assert_eq!(bus.read16(0x800002), 0xff42);
    let card = ng.sram().unwrap();
    assert_eq!(card.len(), 2048);
    assert_eq!(card[1], 0x42);
    assert!(ng.load_sram(&card[1..]).is_err());
    ng.load_sram(&vec![9; 2048]).unwrap();
    assert_eq!(ng.board.read16(0x800002), 0xff09);
}

#[test]
fn malformed_header_size_or_entry_is_rejected() {
    let mut rom = diagnostic();
    for cut in [0, 10, 4095, 4096, rom.len() - 1] {
        assert!(NeoGeo::new(&rom[..cut]).is_err());
    }
    rom[4096] = 0xaa;
    assert!(NeoGeo::new(&rom).is_err());
    rom[4096] = 0;
    rom[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(NeoGeo::new(&rom).is_err());
    let mut rom = diagnostic();
    rom[0] = 0;
    assert!(NeoGeo::new(&rom).is_err());
}

#[test]
fn word_swapped_user_program_enters_init_then_demo_and_uses_system_services() {
    let mut rom = image([1024, 0, 0, 0, 0, 0]);
    let p = &mut rom[4096..];
    words(p, 4, &[0xc0, 0x402]);
    p[0x100..0x107].copy_from_slice(b"NEO-GEO");
    words(p, 0x122, &[0x4ef9, 0, 0x200]);
    words(
        p,
        0x200,
        &[
            0x5239, 0x10, 1, 0x4a39, 0x10, 0xfdae, 0x6606, 0x4ef9, 0xc0, 0x444, 0x4eb9, 0xc0,
            0x4c2, 0x4eb9, 0xc0, 0x4c8, 0x4e72, 0x2700,
        ],
    );
    for pair in p.chunks_exact_mut(2) {
        pair.swap(0, 1);
    }
    let mut ng = NeoGeo::new(&rom).unwrap();
    ng.run_frame([0; 4]);
    assert_eq!(ng.fault(), None);
    assert_eq!(ng.board.read8(0x10fdae), 2);
    assert_eq!(ng.board.read8(0x100001), 2);
    assert!(ng.cpu.stopped);
}

#[test]
fn continuous_prefix_and_branch_streams_return_to_host() {
    let mut rom = image([512, 0, 65536, 0, 0, 0]);
    rom[4096 + 512..].fill(0xdd);
    words(&mut rom[4096..], 0x100, &[0x60fe]);
    let mut ng = NeoGeo::new(&rom).unwrap();
    ng.run_frame([0; 4]);
    assert!(ng.cpu.instructions > 10_000);
    assert_eq!(ng.cpu.pc, 0x100);
    assert_eq!(ng.audio().len(), 1610);
}

#[test]
fn vram_zones_signed_modulo_and_palette_mirrors() {
    let mut board = NeoGeo::new(&diagnostic()).unwrap().board;
    board.write16(0x3c0004, 0xffff);
    board.write16(0x3c0000, 0x8000);
    board.write16(0x3c0002, 0x1234);
    board.write16(0x3c0002, 0xabcd);
    board.write16(0x3c0000, 0x87ff);
    assert_eq!(board.read16(0x3c0000), 0xabcd);
    assert_eq!(board.read16(0x3c0002), 0xabcd);
    board.write16(0x3c0000, 0);
    board.write8(0x3c0002, 0x42);
    board.write16(0x3c0002, 0x4567);
    board.write16(0x3c0000, 0x7fff);
    assert_eq!(board.read16(0x3c0002), 0x4567);
    board.write16(0x3c0000, 0);
    assert_eq!(board.read16(0x3c0002), 0x4242);
    board.write16(0x400008, 0x9000);
    board.write8(0x3a001f, 0);
    assert_eq!(board.read16(0x400008), 0);
    board.write8(0x3a000f, 0);
    assert_eq!(board.read16(0x7fe008), 0x9000);
}

#[test]
fn raster_interrupt_reload_ack_and_priority() {
    let mut v = video::Video::new();
    v.write(6, 0xb0);
    v.write(10, 47);
    v.tick(47);
    assert_eq!(v.irq(), 0);
    v.tick(1);
    v.vblank();
    assert_eq!(v.irq(), 2);
    v.write(12, 2);
    assert_eq!(v.irq(), 1);
    v.write(12, 4);
    assert_eq!(v.irq(), 0);
    v.tick(96);
    assert_eq!(v.irq(), 2);
    v.write(12, 2);
    v.write(10, 0);
    v.tick(24);
    assert_eq!(v.irq(), 2);
}

#[test]
fn sprite_planes_wrapping_shrink_chain_flip_and_auto_animation() {
    let mut rom = image([512, 0, 0, 0, 0, 256]);
    let c = &mut rom[4096 + 512..];
    c[0] = 1; // tile 0, x=8 pen 1
    c[64 + 1] = 1; // x=0 pen 4
    c[64 + 2] = 2; // x=1 pen 2
    c[128 + 64 + 3] = 1; // tile 1, x=0 pen 8
    let cart = Cart::parse(&rom).unwrap();
    let mut v = video::Video::new();
    v.palette[1] = 0x4f00;
    v.palette[2] = 0x20f0;
    v.palette[4] = 0x100f;
    v.palette[8] = 0x7fff;
    let mut line = [0; WIDTH];
    let write = |v: &mut video::Video, addr, data| {
        v.write(0, addr);
        v.write(2, data);
    };
    write(&mut v, 0x8201, 0xf801);
    write(&mut v, 0x8401, 0xff80); // x=511
    write(&mut v, 0x8202, 64); // sticky
    write(&mut v, 0x81, 1); // horizontal flip of sprite 2
    v.render(0, &cart, &mut line);
    assert_eq!(line[0], 0x07e0);
    assert_eq!(line[7], 0xf800);
    assert_eq!(line[30], 0x001f);
    write(&mut v, 0x8401, 0);
    write(&mut v, 0x8001, 0xff); // width 1 selects source column 8
    write(&mut v, 0x81, 4); // 4-frame mode
    v.render(0, &cart, &mut line);
    assert_eq!(line[0], 0xf800);
    assert_eq!(line[1], 0x001f);
    v.vblank();
    v.render(0, &cart, &mut line);
    assert_eq!(line[1], 0xffff);
    v.write(6, 8);
    v.render(0, &cart, &mut line);
    assert_eq!(line[1], 0x001f);
}

#[test]
fn queued_system_text_writes_vram_and_bounds_recursive_lists() {
    let mut board = NeoGeo::new(&diagnostic()).unwrap().board;
    let queue = [
        0, 0, 0x2002, 3, 0x7002, 1, 0x12ff, 7, 0x4142, 0xff00, 0x020d, 0x34ff, 0,
    ];
    for (i, &word) in queue.iter().enumerate() {
        board.write16(0x10ff00 + 2 * i as u32, word);
    }
    board.write32(0x10fdbe, 0x10ff00 + queue.len() as u32 * 2);
    board.fetch16(0xc004ce);
    assert_eq!(board.fault, None);
    assert_eq!(board.read32(0x10fdbe), 0x10ff00);
    for (index, word) in [0x1241, 0x1242, 0x34ff, 0x3400].into_iter().enumerate() {
        board.video.write(0, 0x7002 + index as u16 * 32);
        assert_eq!(board.video.read(2), word);
    }
    board.write32(0x10fdbe, 0x10ff04);
    board.write32(0x10ff00, 0x100100);
    board.write16(0x100100, 10);
    board.write32(0x100102, 0x100100);
    board.fetch16(0xc004ce);
    assert_eq!(board.fault, Some(0xc004ce));
}

#[test]
fn hardware_sprite_list_uses_slots_one_to_381_and_stops_after_96() {
    let mut ng = NeoGeo::new(&diagnostic()).unwrap();
    let v = &mut ng.board.video;
    let mut line = [0; WIDTH];
    v.write(0, 0x8200 + 381);
    v.write(2, 0xf801);
    v.render(0, &ng.board.cart, &mut line);
    v.write(0, 0x8600);
    assert_eq!(v.read(2), 381);
    v.write(0, 0x8200);
    for _ in 0..100 {
        v.write(2, 0xf801);
    }
    v.render(1, &ng.board.cart, &mut line);
    v.write(0, 0x8680);
    assert_eq!(v.read(2), 1);
    v.write(0, 0x8680 + 95);
    assert_eq!(v.read(2), 96);
    v.write(0, 0x8680 + 96);
    assert_eq!(v.read(2), 0);
}
