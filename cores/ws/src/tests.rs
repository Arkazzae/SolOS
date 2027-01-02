use super::*;

fn cartridge(code: &[u8], color: bool, save: u8) -> Vec<u8> {
    let mut image = vec![0; 0x20000];
    image[0x10000..0x10000 + code.len()].copy_from_slice(code);
    image[0x1fff0..0x1fffe].copy_from_slice(&[
        0xea,
        0,
        0,
        0,
        0xf0,
        0,
        0,
        u8::from(color),
        0,
        0,
        0,
        save,
        4,
        0,
    ]);
    let sum = image
        .iter()
        .fold(0u16, |n, &x| n.wrapping_add(u16::from(x)));
    image[0x1fffe..].copy_from_slice(&sum.to_le_bytes());
    image
}

fn machine(code: &[u8]) -> WonderSwan {
    WonderSwan::new(&cartridge(code, false, 0)).unwrap()
}

fn run(ws: &mut WonderSwan, keys: u32) {
    ws.run_frame([keys, 0, 0, 0]);
    assert_eq!(ws.fault(), None);
}

// Native cartridge instructions create stripes and a left-panned square
// wave, then poll the buttons and choose one of two palettes.
fn diagnostic() -> WonderSwan {
    machine(&[
        0xfa, 0xfc, // CLI, CLD
        0x31, 0xc0, 0x8e, 0xc0, // ES = 0
        0xbf, 0, 4, 0xb9, 4, 0, 0x48, 0xf3, 0xab, // 8 bytes of $ff, 8 of $00
        0xb0, 0x10, 0xe6, 0x8f, // wave at $400
        0xb8, 0x26, 7, 0xe7, 0x80, // frequency
        0xb0, 0xf0, 0xe6, 0x88, // left only
        0xbf, 0, 0x20, 0xb8, 0xaa, 0, 0xb9, 8, 0, 0xf3, 0xab, // tile 0
        0xb0, 0xf0, 0xe6, 0x1c, // shades
        0xb0, 1, 0xe6, 7, 0xe6, 0x14, 0xe6, 0, 0xe6, 0x90, // enable
        0xb0, 0x40, 0xe6, 0xb5, // button row
        0xe4, 0xb5, 0xa8, 6, 0xb0, 1, 0x74, 2, 0xb0, 0x10, 0xe6, 0x20, 0xeb, 0xf2,
    ])
}

#[test]
fn interactive_cartridge_drives_picture_and_sound() {
    let mut ws = diagnostic();
    assert_eq!(ws.size(), (224, 144));
    assert!((ws.frame_hz() - 75.471698).abs() < 0.00001);
    for keys in [0, pad::SOUTH, pad::START, pad::EAST, 0] {
        run(&mut ws, keys);
        run(&mut ws, keys);
        let first = if keys & (pad::SOUTH | pad::START) != 0 {
            0
        } else {
            0xffff
        };
        assert!(ws.pixels().chunks_exact(2).all(|p| p == [first, !first]));
        assert_eq!(ws.audio().len(), 1272);
        assert!(ws.audio().iter().any(|&v| v < 0));
        assert!(ws.audio().iter().any(|&v| v > 0));
        assert!(ws.audio().chunks_exact(2).all(|pair| pair[1] == 0));
    }
}

#[test]
fn quick_resume_restores_execution_and_rejects_bad_data_atomically() {
    let mut ws = diagnostic();
    run(&mut ws, 0);
    let state = ws.save_state();
    let picture = ws.pixels().to_vec();
    run(&mut ws, pad::START);
    let expected = ws.save_state();
    let sound = ws.audio().to_vec();
    run(&mut ws, 0);
    ws.load_state(&state).unwrap();
    assert_eq!(ws.pixels(), picture);
    run(&mut ws, pad::START);
    assert_eq!(ws.save_state(), expected);
    assert_eq!(ws.audio(), sound);

    let mut bad = state.clone();
    bad[100] ^= 0x80;
    assert!(ws.load_state(&bad).is_err());
    assert!(ws.load_state(&state[..state.len() - 1]).is_err());
    assert!(ws.load_state(&machine(&[0xf4]).save_state()).is_err());
    assert_eq!(ws.save_state(), expected);
}

#[test]
fn segmented_memory_strings_signed_math_and_calls() {
    let mut ws = machine(&[
        0xb8, 0, 1, 0x8e, 0xd8, // DS = 0100
        0xbd, 0x10, 4, 0xbe, 2, 0, // BP = 0410, SI = 2
        0xc7, 0x42, 0xfe, 0x34, 0x12, // SS:[BP+SI-2] = 1234
        0x3e, 0xc7, 0x46, 0, 0x78, 0x56, // DS:[BP] = 5678
        0xbe, 0x10, 4, 0xbf, 0, 6, 0xb9, 1, 0, 0xf3, 0xa5, // REP MOVSW
        0x6b, 0x46, 0, 0xfd, 0x99, // IMUL AX,[BP],-3 and CWD
        0xb9, 7, 0, 0xf7, 0xf9, // IDIV CX
        0xa3, 0, 0, 0x89, 0x16, 2, 0, // save quotient and remainder
        0xe8, 1, 0, 0xf4, // CALL sub, HLT
        0xc8, 8, 0, 0, 0x60, 0x31, 0xc0, 0x61, 0xc9, // ENTER, PUSHA, XOR, POPA, LEAVE
        0xc1, 0xc0, 4, 0xa3, 4, 0, 0xc3, // ROL AX,4 and RET
    ]);
    run(&mut ws, 0);
    assert_eq!(ws.read16(0x410), 0x1234);
    assert_eq!(ws.read16(0x600), 0x5678);
    let numerator: i16 = -3 * 0x1234;
    assert_eq!(ws.read16(0x1000) as i16, numerator / 7);
    assert_eq!(ws.read16(0x1002) as i16, numerator % 7);
    assert_eq!(ws.read16(0x1004), ((numerator / 7) as u16).rotate_left(4));
}

#[test]
fn carry_overflow_and_repne_stop_on_equal() {
    let mut ws = machine(&[
        0xb0, 0x7f, 0xf9, 0x14, 0, 0x9c, 0x8f, 6, 0, 4, // ADC 7f + 0 + CF
        0xf9, 0x1c, 0x80, 0x9c, 0x8f, 6, 2, 4, // SBB 80 - 80 - CF
        0xbf, 8, 4, 0xb9, 6, 0, 0xf2, 0xae, // REPNE SCASB
        0x89, 0x0e, 4, 4, 0x89, 0x3e, 6, 4, 0xf4,
    ]);
    ws.write(0x40a, 255);
    run(&mut ws, 0);
    assert_eq!(ws.read16(0x400) & 0x8d5, 0x890);
    assert_eq!(ws.read16(0x402) & 0x8d5, 0x095);
    assert_eq!(ws.read16(0x404), 3);
    assert_eq!(ws.read16(0x406), 0x40b);
}

#[test]
fn vblank_wakes_halt_acknowledges_irq_and_returns() {
    let mut code = vec![
        0xfa, 0xbc, 0, 8, // CLI, stack at 0800
        0xc7, 6, 0x58, 0, 0, 1, // vector 16h = f000:0100
        0xc7, 6, 0x5a, 0, 0, 0xf0, 0xb0, 0x10, 0xe6, 0xb0, 0xb0, 0x40, 0xe6, 0xb2, 0xfb, 0xf4,
        0xeb, 0xfd,
    ];
    code.resize(0x100, 0);
    code.extend([0xff, 6, 0, 4, 0xb0, 0x40, 0xe6, 0xb6, 0xcf]);
    let mut ws = machine(&code);
    for n in 1..=4 {
        run(&mut ws, 0);
        assert_eq!(ws.read16(0x400), n);
        assert_eq!(ws.input(0xb4), 0);
        assert_eq!(ws.read16(0x7fc), 0xf000);
    }
}

#[test]
fn keypad_matrix_timer_reload_and_irq_priority() {
    let mut ws = machine(&[0xf4]);
    ws.output(0xb2, 0xa2);
    ws.output(0xb0, 0x18);
    run(&mut ws, pad::DOWN | pad::R1 | pad::START | pad::EAST);
    assert_eq!(ws.input(0xb0), 0x19);
    for (row, expected) in [(0x10, 2), (0x20, 4), (0x40, 10), (0x70, 14)] {
        ws.output(0xb5, row);
        assert_eq!(ws.input(0xb5), row | expected);
    }
    ws.output(0xa4, 2);
    ws.output(0xa6, 1);
    ws.output(0xa2, 7); // repeat horizontal, one-shot vertical
    run(&mut ws, 0);
    assert_eq!(ws.input(0xb4), 0xa2);
    assert_eq!(ws.input(0xb0), 0x1f);
    assert_eq!(ws.input(0xa8), 1);
    assert_eq!(ws.input(0xaa), 0);
    ws.output(0xb6, 0x80);
    assert_eq!(ws.input(0xb0), 0x1d);
}

#[test]
fn rom_is_top_aligned_and_sram_is_banked_and_persistent() {
    let mut image = cartridge(&[0xf4], false, 3);
    image[0] = 0x33;
    let mut full = vec![0x11; 65536];
    full.extend(image);
    let mut ws = WonderSwan::new(&full).unwrap();
    assert_eq!(ws.read(0xf0000), 0xf4);
    for (bank, expected) in [(0, 0xff), (1, 0x11), (2, 0x33), (3, 0xf4)] {
        ws.output(0xc2, bank);
        assert_eq!(ws.read(0x20000), expected);
    }
    ws.write(0x12345, 0x41);
    ws.output(0xc1, 1);
    ws.write(0x12345, 0x42);
    let data = ws.sram().unwrap();
    assert_eq!(data.len(), 131072);
    assert_eq!((data[0x2345], data[0x12345]), (0x41, 0x42));
    let state = ws.save_state();
    ws.load_sram(&vec![0; data.len()]).unwrap();
    assert_eq!(ws.read(0x12345), 0);
    assert!(ws.load_sram(&data[1..]).is_err());
    ws.load_state(&state).unwrap();
    assert_eq!(ws.read(0x12345), 0x42);
    assert_eq!(ws.sram().unwrap(), data);
}

#[test]
fn color_dma_copies_tiles_and_displays_all_three_color_formats() {
    let image = cartridge(&[0xf4], true, 0);
    let mut ws = WonderSwan::new(&image).unwrap();
    assert_eq!(ws.input(0xa0) & 2, 2);
    ws.write(0x5000, 7);
    assert_eq!(ws.read(0x5000), 255);
    ws.output(0x60, 0xe0);
    assert_eq!(ws.read(0x5000), 0);
    ws.write16(0x400, 0x0012);
    for (port, value) in [(0x41, 4), (0x45, 0x80), (0x46, 2), (0x48, 0x80)] {
        ws.output(port, value);
    }
    assert_eq!(ws.read16(0x8000), 0x0012);
    assert_eq!(ws.input(0x46), 0);
    assert_eq!(ws.delay, 7);
    ws.output(0, 1);
    ws.output(7, 1);
    ws.write16(0x800, 0x2000); // bank 1
    ws.write16(0xfe00, 0x00f);
    ws.write16(0xfe02, 0xf00);
    ws.write16(0xfe04, 0x0f0);
    ws.render_line(0);
    assert_eq!(&ws.pixels()[..3], &[0xf800, 0x07e0, 0x001f]);
    ws.output(0x60, 0xc0);
    ws.write16(0x8000, 0x4080);
    ws.render_line(0);
    assert_eq!(&ws.pixels()[..3], &[0xf800, 0x07e0, 0x001f]);
    ws.output(0x60, 0x80);
    ws.write16(0x4000, 0x4080);
    ws.render_line(0);
    assert_eq!(&ws.pixels()[..3], &[0xf800, 0x07e0, 0x001f]);
}

#[test]
fn foreground_window_sprite_priority_flips_and_line_limit() {
    let mut ws = machine(&[0xf4]);
    ws.output(0, 0x23); // Screen 2 inside window
    ws.output(7, 0x21);
    ws.output(0x1c, 0xf0);
    ws.output(0x1d, 0xa5);
    ws.output(0x20, 0x10); // tile pen 1 black
    ws.output(0x28, 0x20); // transparent pen 0, light gray pen 1
    ws.output(0x38, 0x30); // sprite pen 1 dark gray
    ws.output(8, 2);
    ws.output(10, 4);
    ws.write16(0x800, 0xc001); // flipped tile 1
    ws.write(0x201e, 1);
    ws.write16(0x1000, 0x0802); // tile 2 palette 4
    ws.write(0x2020, 0xff);
    ws.output(4, 12);
    ws.output(6, 1);
    ws.write16(0x1800, 0x0802); // sprite behind Screen 2
    ws.write(0x1803, 1);
    run(&mut ws, 0);
    assert_eq!(
        &ws.pixels()[..6],
        &[0, 0xffff, 0xad55, 0xad55, 0xad55, 0xffff]
    );
    ws.output(0, 0x27); // enable sprites after first table capture
    run(&mut ws, 0);
    assert_eq!(
        &ws.pixels()[..6],
        &[0, 0x52aa, 0xad55, 0xad55, 0xad55, 0x52aa]
    );
    ws.write16(0x1800, 0x2802);
    run(&mut ws, 0); // latch changed priority
    assert_eq!(ws.pixels()[2], 0xad55);
    run(&mut ws, 0);
    assert_eq!(ws.pixels()[2], 0x52aa);
    ws.output(0, 0x2f);
    ws.output(12, 3);
    ws.output(14, 3);
    ws.render_line(0);
    assert_eq!(&ws.pixels()[2..5], &[0xad55, 0x52aa, 0xad55]);
    ws.output(6, 33);
    ws.sprites.fill(0);
    for i in 0..32 {
        ws.sprites[i * 4 + 3] = 230; // offscreen X still counts
    }
    ws.sprites[128..132].copy_from_slice(&[2, 0x28, 0, 1]);
    ws.render_line(0);
    assert_eq!(ws.pixels()[3], 0xad55);
}

#[test]
fn pcm_signed_sweep_and_noise_generator() {
    let mut ws = machine(&[0xf4]);
    ws.output(0x89, 192);
    ws.output(0x94, 6); // left full, right half
    ws.output(0x90, 0x20);
    run(&mut ws, 0);
    assert_eq!(&ws.audio()[..2], &[4096, 2048]);
    assert_eq!(word(&ws.io, 0x9a), 288);
    ws.output(0x90, 0xcc);
    ws.output(0x8c, 0xff);
    ws.output(0x8d, 0);
    ws.output(0x8b, 0x88);
    ws.output(0x8e, 0x18);
    ws.output(0x86, 0xc0);
    ws.output(0x87, 7);
    run(&mut ws, 0);
    assert_eq!(word(&ws.io, 0x84), 2044);
    assert_ne!(word(&ws.io, 0x92), 0);
    assert!(ws.audio().iter().any(|&v| v > 0));
    assert!(ws.audio().iter().any(|&v| v < 0));
}

#[test]
fn invalid_images_and_stalled_programs_are_bounded() {
    assert!(WonderSwan::new(&[]).is_err());
    assert!(WonderSwan::new(&vec![0; 65536]).is_err());
    assert!(WonderSwan::new(&cartridge(&[0xf4], false, 0x10)).is_err());
    let mut bad = machine(&[0x26; 20]);
    bad.run_frame([0; 4]);
    assert!(bad.fault().is_some());
    let mut spin = machine(&[0xeb, 0xfe]);
    run(&mut spin, 0);
    assert_eq!(spin.audio().len(), 1272);
    let mut repeat = machine(&[0xb9, 0xff, 0xff, 0xf3, 0xab, 0xf4]);
    run(&mut repeat, 0);
    let state = repeat.save_state();
    run(&mut repeat, 0);
    let expected = repeat.save_state();
    repeat.load_state(&state).unwrap();
    run(&mut repeat, 0);
    assert_eq!(repeat.save_state(), expected);
}

#[test]
fn color_cartridge_programs_repeating_pcm_dma() {
    let code = [
        0xb0, 0x80, 0xe6, 0x60, // color mode
        0xc7, 6, 0, 4, 0xc0, 0x40, // 192, 64
        0xb8, 0, 4, 0xe7, 0x4a, // source $400
        0xb8, 2, 0, 0xe7, 0x4e, // length 2
        0xb0, 5, 0xe6, 0x94, 0xb0, 0x20, 0xe6, 0x90, // PCM to both sides
        0xb0, 0x8b, 0xe6, 0x52, 0xf4, // 24 kHz repeat, halt
    ];
    let mut ws = WonderSwan::new(&cartridge(&code, true, 0)).unwrap();
    run(&mut ws, 0);
    assert_eq!(
        &ws.audio()[2..10],
        &[4096, 4096, 4096, 4096, -4096, -4096, -4096, -4096]
    );
    assert_eq!(ws.input(0x4e), 2);
    ws.output(0x52, 0x83);
    run(&mut ws, 0);
    assert_eq!(ws.input(0x52), 3);
    assert_eq!(ws.input(0x4e), 0);
}
