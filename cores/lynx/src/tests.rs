use super::*;
use retro::pad;

fn image(program: &[u8]) -> Vec<u8> {
    let [hi, lo] = ((program.len() + 10) as u16).to_be_bytes();
    let mut image = vec![0x80, 8, 2, 0, hi, lo, b'B', b'S', b'9', b'3'];
    image.extend(program);
    image
}

fn machine(program: &[u8]) -> Lynx {
    Lynx::new(&image(program)).unwrap()
}

#[test]
fn accepts_bll_only_and_checks_the_whole_address_range() {
    let mut valid = image(&[0x80, 0xfe]);
    assert!(Lynx::new(&valid).is_ok());
    for end in 0..valid.len() {
        assert!(Lynx::new(&valid[..end]).is_err());
    }
    for i in [0, 1, 4, 5, 6, 7, 8, 9] {
        let mut bad = valid.clone();
        bad[i] ^= 1;
        assert!(Lynx::new(&bad).is_err());
    }
    valid[2] = 0xff;
    valid[3] = 0xff;
    assert!(Lynx::new(&valid).is_err());
    let mut overflow = image(&[0; 2048]);
    overflow[2] = 0xf9;
    assert!(Lynx::new(&overflow).is_err());
    assert!(Lynx::new(b"LYNX cartridge").is_err());
}

// Writes a two-pen test pattern into RAM, drives a timer-clocked oscillator
// and polls A and Pause. No host code writes to the emulated hardware here.
#[rustfmt::skip]
fn diagnostic() -> Vec<u8> {
    let mut code = vec![
        0x78, 0xd8,                         // SEI, CLD
        0xa9, 0x80, 0x8d, 0x95, 0xfd,       // display $8000
        0xa9, 0x0d, 0x8d, 0x92, 0xfd,
        0xa9, 0x12, 0x8d, 0x00, 0x80,       // pens 1, 2
        0xa9, 0xf0, 0x8d, 0xb2, 0xfd,       // blue
        0xa9, 1, 0x8d, 0x21, 0xfd,          // feedback bit 0
        0xa9, 0x1b, 0x8d, 0x25, 0xfd,       // reload, 8 us ticks
        0xa9, 99, 0x8d, 0x24, 0xfd,         // 800 us per edge
        0xa9, 32, 0x8d, 0x20, 0xfd,         // volume
    ];
    let poll = code.len() as u8;
    code.extend([
        0xad, 0xb0, 0xfc, 0x29, 1,          // joystick A
        0xf0, 4, 0xa9, 15, 0x80, 2, 0xa9, 0xf0,
        0x8d, 0xb1, 0xfd,                   // red if pressed, blue if released
        0xad, 0xb1, 0xfc, 0x29, 1,          // Pause
        0xf0, 4, 0xa9, 0x10, 0x80, 2, 0xa9, 0,
        0x8d, 0x50, 0xfd,                   // mute left when pressed
        0xe6, 0x10,                         // progress counter
        0x4c, poll, 2,
    ]);
    image(&code)
}

#[test]
fn interactive_program_and_resume_match_across_machines() {
    let rom = diagnostic();
    let mut first = Lynx::new(&rom).unwrap();
    first.run_frame([0; 4]);
    assert_eq!(first.size(), (160, 102));
    assert_eq!(&first.pixels()[..2], &[0x001f, 0x001f]);
    assert_eq!(first.audio().len(), 1600);
    assert!(first.audio().contains(&2048));
    assert!(first.audio().contains(&-2048));
    assert!(first.audio().chunks_exact(2).all(|s| s[0] == s[1]));

    first.run_frame([pad::SOUTH | pad::START, 0, 0, 0]);
    assert_eq!(&first.pixels()[..2], &[0xf800, 0x001f]);
    assert!(
        first.audio()[32..]
            .chunks_exact(2)
            .all(|s| s[0] == 0 && s[1].abs() == 2048)
    );
    let state = first.save_state();
    let mut second = Lynx::new(&rom).unwrap();
    second.load_state(&state).unwrap();
    assert!(second.audio().is_empty());
    assert_eq!(first.pixels(), second.pixels());
    for key in [0, pad::SOUTH, pad::START, pad::RIGHT, 0] {
        for machine in [&mut first, &mut second] {
            machine.run_frame([key, 0, 0, 0]);
        }
        assert_eq!(first.audio(), second.audio());
        assert_eq!(first.pixels(), second.pixels());
        assert_eq!(first.save_state(), second.save_state());
    }
}

#[test]
fn wrong_program_corruption_and_trailing_data_are_atomic() {
    let mut m = machine(&[0x80, 0xfe]);
    let original = m.save_state();
    let other = machine(&[0xea, 0x80, 0xfe]).save_state();
    assert!(m.load_state(&other).is_err());
    let mut changed = original.clone();
    changed[5000] ^= 0x80;
    assert!(m.load_state(&changed).is_err());
    assert!(m.load_state(&original[..original.len() - 1]).is_err());
    let mut extra = original[..original.len() - 8].to_vec();
    extra.push(0);
    extra.extend(checksum(&extra).to_le_bytes());
    assert!(m.load_state(&extra).is_err());
    assert_eq!(m.save_state(), original);
}

#[test]
fn decimal_arithmetic_stack_branches_and_cmos_memory_instructions() {
    let mut m = machine(&[
        0xf8, 0x18, 0xa9, 0x76, 0x69, 0x24, // BCD 76 + 24
        0x85, 0, 0x08, 0x68, 0x85, 1, // save sum and flags
        0xa9, 0, 0xe9, 1, 0x85, 2, // 00 - 01
        0xd8, 0x64, 3, 0xa9, 0xc3, 0x04, 3, // STZ, TSB
        0xa9, 3, 0x14, 3, 0x24, 3, // TRB, BIT
        0x10, 4, 0x50, 2, 0xf0, 2, 0x64, 3, // BMI, BVS, BEQ expected
        0xa2, 0x2a, 0xda, 0x7a, 0xc8, 0x84, 4, 0x80, 0xfe,
    ]);
    for _ in 0..40 {
        m.step();
    }
    assert_eq!(m.ram[0], 0);
    assert_eq!(m.ram[1] & 0x8b, 0x0b); // N clear, D, Z, C set
    assert_eq!(&m.ram[2..5], &[0x99, 0xc0, 43]);
}

#[test]
fn zero_page_wrap_and_indirect_jump_crossing_a_page() {
    let mut m = machine(&[
        0xa9, 0xab, 0x92, 0xff, 0x64, 0x10, 0xb2, 0xff, 0x6c, 0xff, 0x30,
    ]);
    m.ram[0xff] = 0x10;
    m.ram[0] = 0x45;
    m.ram[0x30ff] = 0x80;
    m.ram[0x3100] = 0x21;
    m.ram[0x2180..0x2184].copy_from_slice(&[0x85, 0x10, 0x80, 0xfe]);
    for _ in 0..8 {
        m.step();
    }
    assert_eq!(m.ram[0x4510], 0xab);
    assert_eq!(m.ram[0x10], 0xab);
}

#[test]
fn timer_interrupt_pushes_return_address_and_rti_restores_decimal() {
    let mut m = machine(&[0xf8, 0x58, 0x80, 0xfe]);
    m.ram[0xfffe..].copy_from_slice(&[0, 3]);
    m.ram[0x300..0x30b]
        .copy_from_slice(&[0x08, 0x68, 0x85, 0, 0xa9, 2, 0x8d, 0x80, 0xfd, 0x40, 0xea]);
    m.step();
    m.step();
    m.write(0xfd06, 1); // timer 1 expires after 2 microseconds
    m.write(0xfd05, 0x88);
    m.mikey.tick();
    assert_eq!(m.read(0xfd80), 0);
    m.mikey.tick();
    assert_eq!(m.read(0xfd80), 2);
    assert_eq!(m.step(), 7);
    assert_eq!(&m.ram[0x1fe..0x200], &[2, 2]);
    assert_eq!(m.ram[0x1fd] & 0x1c, 8); // saved D, real IRQ
    for _ in 0..6 {
        m.step();
    }
    assert_eq!(m.ram[0] & 12, 4); // interrupt handler saw D clear, I set
    assert_eq!(m.read(0xfd81), 0);
    assert_eq!(m.step(), 3); // back to BRA
    m.write(0xfd81, 1);
    m.step();
    assert_eq!(m.ram[0x1fd] & 0x0c, 8);
}

#[test]
fn horizontal_borrows_clock_vertical_and_latch_scanline_palette() {
    let mut m = machine(&[0x80, 0xfe]);
    m.write(0xfd00, 3);
    m.write(0xfd02, 3);
    m.write(0xfd01, 0x18);
    m.write(0xfd08, 104);
    m.write(0xfd0a, 101);
    m.write(0xfd09, 0x9f);
    m.write(0xfd92, 0x0d);
    for _ in 0..3 {
        assert_eq!(m.mikey.tick(), None);
    }
    assert_eq!(m.mikey.tick(), Some(0));
    assert_eq!(m.read(0xfd0a), 100);
    m.write(0xfdb0, 15);
    m.mikey.line(0, &m.ram, &mut m.pixels);
    m.write(0xfdb0, 0xf0);
    m.mikey.line(1, &m.ram, &mut m.pixels);
    assert_eq!(m.pixels[0], 0xf800);
    assert_eq!(m.pixels[WIDTH], 0x001f);
    for _ in 0..(101 * 4) {
        m.mikey.tick();
    }
    assert_eq!(m.read(0xfd0a), 104);
    assert_eq!(m.read(0xfd80), 4);
}

#[test]
fn display_dma_sees_under_register_overlay_and_flips_nibbles() {
    let mut m = machine(&[0x80, 0xfe]);
    m.write(0xfff9, 15);
    m.write(0xfc00, 0x12);
    m.write(0xfc03, 0x21);
    m.write(0xfff9, 12);
    assert_eq!(m.read(0xfc00), 0);
    m.write(0xfd95, 0xfc);
    m.write(0xfd92, 0x0d);
    m.write(0xfdb1, 0x0f);
    m.write(0xfda2, 0x0f);
    m.run_frame([0; 4]);
    assert_eq!(&m.pixels()[..2], &[0xf800, 0x07e0]);
    m.write(0xfd92, 0x0f);
    m.run_frame([0; 4]);
    assert_eq!(&m.pixels()[..2], &[0xf800, 0x07e0]);
}

#[test]
fn joystick_options_pause_and_handedness() {
    let mut s = Suzy::new();
    s.set_pad(pad::UP | pad::RIGHT | pad::EAST | pad::L1 | pad::START);
    assert_eq!(s.read(0xb0), 0x9a);
    assert_eq!(s.read(0xb1), 1);
    s.write(0x92, 0);
    assert_eq!(s.read(0xb0), 0x6a);
    s.set_pad(pad::SOUTH | pad::SELECT | pad::R1);
    assert_eq!(s.read(0xb0), 13);
    assert_eq!(s.read(0xb1), 0);
}

#[test]
fn audio_chain_integrates_clips_and_routes_dacs() {
    let mut m = Mikey::new();
    m.write(0x20, 10);
    m.write(0x22, 124);
    m.write(0x25, 0x38); // integrate every microsecond, no taps
    m.write(0x28, 12);
    m.write(0x29, 1);
    m.write(0x2d, 0x1f); // clocked by channel 0
    m.tick();
    assert_eq!(m.read(0x22), 127);
    assert_eq!(m.read(0x2a), 12);
    m.tick();
    assert_eq!(m.read(0x2a) as i8, -12);
    m.write(0x50, 0x21); // ch0 left only, ch1 right only
    assert_eq!(m.sample(), [127 * 64, -12 * 64]);
    m.write(0x44, 0x10);
    m.write(0x40, 0x80);
    assert_eq!(m.sample(), [127 * 32, -12 * 64]);
}

#[test]
fn suzy_signed_product_accumulator_and_division() {
    let mut m = machine(&[0x80, 0xfe]);
    m.write(0xfc92, 0xc8);
    m.write(0xfc52, 4);
    m.write(0xfc54, 0xfe);
    m.write(0xfc55, 0xff);
    assert_eq!(m.read(0xfc92) & 0x80, 0x80);
    assert_eq!(&m.suzy_bytes(0xfc60), &(-8i32).to_le_bytes());
    assert_eq!(&m.suzy_bytes(0xfc6c), &(-8i32).to_le_bytes());
    m.write(0xfc56, 7);
    m.write(0xfc60, 200);
    m.write(0xfc62, 0);
    m.write(0xfc63, 0);
    assert_eq!(m.suzy_bytes(0xfc52), 28u32.to_le_bytes());
    assert_eq!(m.suzy_bytes(0xfc6c), 4u32.to_le_bytes());
    m.write(0xfc56, 0);
    m.write(0xfc63, 0);
    assert_eq!(m.read(0xfc92) & 0x40, 0x40);
    assert_eq!(m.suzy_bytes(0xfc52), [255; 4]);
}

impl Lynx {
    fn suzy_bytes(&self, addr: u16) -> [u8; 4] {
        std::array::from_fn(|i| self.read(addr + i as u16))
    }

    fn draw_test_list(&mut self) {
        self.write(0xfc09, 0x80);
        self.write(0xfc0b, 0xa0);
        self.write(0xfc24, 31);
        self.write(0xfc11, 3);
        self.write(0xfc90, 1);
        self.write(0xfc91, 5);
        self.write(0xfd91, 0);
    }
}

#[test]
fn linked_sprites_scale_clip_reuse_palette_and_record_max_collision() {
    let mut m = machine(&[0x80, 0xfe]);
    // Literal pens [1,2], doubled at (-1,0), followed by an RLE run
    // of three white pens whose collision result belongs to SCB 2.
    m.ram[0x300..0x317].copy_from_slice(&[
        0xc4, 0x90, 7, 0x20, 3, 0, 4, 0xff, 0xff, 0, 0, 0, 2, 0, 2, 0x0f, 0x23, 0x45, 0x67, 0x89,
        0xab, 0xcd, 0xef,
    ]);
    m.ram[0x320..0x32f].copy_from_slice(&[0x04, 0x18, 3, 0, 0, 0x10, 4, 1, 0, 1, 0, 0, 1, 0, 1]);
    m.ram[0x400..0x403].copy_from_slice(&[2, 0x12, 0]);
    m.ram[0x410..0x413].copy_from_slice(&[2, 0b0001_0100, 0]);
    m.draw_test_list();
    assert_eq!(&m.ram[0x8000..0x8002], &[0xf2, 0x20]);
    assert_eq!(&m.ram[0x8050..0x8052], &[0xff, 0xff]);
    assert_eq!(&m.ram[0xa050..0xa052], &[0x73, 0x33]);
    assert_eq!(m.ram[0x33f], 7);
    assert_eq!(m.read(0xfc92) & 1, 0);
    assert_eq!(m.fault(), None);
}

#[test]
fn circular_sprite_lists_and_stalled_cpu_return_control() {
    let mut m = machine(&[0x80, 0xfe]);
    m.ram[0x300..0x305].copy_from_slice(&[0, 4, 0, 0, 3]);
    m.draw_test_list();
    assert!(m.fault().is_some());
    m.run_frame([0; 4]);
    assert_eq!(m.audio().len(), 1600);
}

#[test]
fn rejects_an_impossible_sample_phase_even_if_the_checksum_matches() {
    let mut m = machine(&[0x80, 0xfe]);
    let original = m.save_state();
    let mut impossible = m.clone();
    impossible.sample_phase = u32::MAX;
    impossible.ram[0x200] = 0xff;
    assert!(m.load_state(&impossible.save_state()).is_err());
    assert_eq!(m.save_state(), original);
    assert_eq!(m.ram[0x200], 0x80);
}

#[test]
fn mixed_packets_flip_and_stop_at_a_truncated_literal() {
    let mut m = machine(&[0x80, 0xfe]);
    // 2-bit pen indices, first line from (4,1) to the left. Second
    // line switches quadrant to draw from (4,0). Source wraps at $ffff.
    m.ram[0x300..0x317].copy_from_slice(&[
        0x65, 0x10, 0, 0, 0, 0xfe, 0xff, 4, 0, 1, 0, 0, 1, 0, 1, 0x01, 0x23, 0x45, 0x67, 0x89,
        0xab, 0xcd, 0xef,
    ]);
    // 00010 01 10001 10 11 = three 1s, one 2 and one 3.
    m.ram[0xfffe] = 3;
    m.ram[0xffff] = 0b0001_0011;
    // The last packet declares 16 indices, with space for only one.
    m.ram[..5].copy_from_slice(&[0b0001_1011, 1, 2, 0b1111_1110, 0]);
    m.draw_test_list();
    assert_eq!(&m.ram[0x8050..0x8053], &[0x32, 0x11, 0x10]);
    assert_eq!(&m.ram[0x8000..0x8003], &[0, 0, 0x30]);
    assert_eq!(m.fault(), None);
}

#[test]
fn giant_unterminated_sprite_has_bounded_cost() {
    let mut m = machine(&[0x80, 0xfe]);
    m.ram.fill(0xff);
    m.ram[0x300..0x30f].copy_from_slice(&[
        0xc5, 0x98, 0, 0, 0, 0, 4, 0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff,
    ]);
    m.draw_test_list();
    assert_eq!(m.delay, suzy::BUDGET);
    assert!(m.fault().is_some());
}
