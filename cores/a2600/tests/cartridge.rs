//! Small, self-contained 6507 cartridges and the public frame API.

use a2600::{A2600, DOWN, Error, FIRE, HEIGHT, LEFT, RESET, RIGHT, SELECT, UP, WIDTH};

fn rom(program: &[u8], size: usize) -> Vec<u8> {
    let mut image = vec![0xea; size];
    image[..program.len()].copy_from_slice(program);
    image[size - 4..].copy_from_slice(&[0x00, 0xf0, 0x00, 0xf0]);
    image
}

fn lines(n: u8) -> [u8; 7] {
    // LDX #n / STX WSYNC / DEX / BNE back
    [0xa2, n, 0x86, 2, 0xca, 0xd0, 0xfb]
}

fn kernel(setup: &[u8], size: usize) -> Vec<u8> {
    let mut program = vec![0xa9, 2, 0x85, 0, 0x85, 1]; // VSYNC + VBLANK
    program.extend(lines(3));
    program.extend([0xa9, 0, 0x85, 0]);
    program.extend(lines(37));
    program.extend([0x85, 1]);
    program.extend(setup);
    program.extend(lines(192));
    program.extend([0xa9, 2, 0x85, 1]);
    program.extend(lines(30));
    program.extend([0x4c, 0, 0xf0]);
    rom(&program, size)
}

fn stripes() -> Vec<u8> {
    kernel(
        &[
            0xe6, 0x80, 0xe6, 0x80, 0xa5, 0x80, 0x85, 9, // advance background luminance
            0xa9, 0x4a, 0x85, 8, 0xa9, 0xaa, 0x85, 0x0e, // COLUPF and PF1
            0xa9, 4, 0x85, 0x15, 0x85, 0x17, 0x85, 0x19, // channel 0 tone
        ],
        4096,
    )
}

#[test]
fn a_kernel_drives_the_frame_audio_and_playfield() {
    let mut vcs = A2600::new(&stripes()).unwrap();
    vcs.run_frame(0, 0);
    assert_eq!(vcs.pixels().len(), WIDTH * HEIGHT);
    let at = 32 * WIDTH;
    let background = vcs.pixels()[at];
    let foreground = vcs.pixels()[at + 16];
    assert_ne!(background, 0);
    assert_ne!(foreground, background);
    for x in 0..WIDTH {
        let stripe = matches!((x / 4) % 20, 4 | 6 | 8 | 10);
        assert_eq!(vcs.pixels()[at + x], if stripe { foreground } else { background });
    }
    let mut samples = 0;
    for _ in 0..60 {
        vcs.run_frame(0, 0);
        let audio = vcs.audio();
        samples += audio.len() / 2;
        assert!(audio.iter().any(|&v| v < 0));
        assert!(audio.iter().any(|&v| v > 0));
        assert!(audio.chunks_exact(2).all(|lr| lr[0] == lr[1]));
    }
    // 60 frames x 262 lines x 228 clocks, sampled at 48 kHz.
    let expected = 60u64 * 262 * 228 * 48_000 / 3_579_545;
    assert!((samples as u64).abs_diff(expected) <= 1);
    assert_ne!(vcs.pixels()[at], background);
    assert_eq!(vcs.pixels()[at + 16], foreground);
}

#[test]
fn the_two_joysticks_fire_and_switches_reach_6507_code() {
    let image = kernel(
        &[
            0xad, 0x80, 2, 0x85, 9, // joystick pins -> COLUBK
            0xad, 0x82, 2, 0x0a, 0x85, 8, // switches -> COLUPF
            0xa9, 0xf0, 0x85, 0x0d, // playfield at left
            0xa9, 0x4a, 0x85, 6, 0xa9, 0x8a, 0x85, 7, 0xa5, 0x0c, 0x85, 0x1b, // fire pins -> players
            0xa5, 0x0d, 0x85, 0x1c, 0x85, 0x10, 0x85, 0x11, // horizontal position strobes
        ],
        2048,
    );
    let mut vcs = A2600::new(&image).unwrap();
    vcs.run_frame(0, 0);
    let row = 10 * WIDTH;
    let neutral = vcs.pixels()[row..row + WIDTH].to_vec();
    for (p0, p1) in [(UP, 0), (0, LEFT), (RIGHT, DOWN)] {
        vcs.run_frame(p0, p1);
        assert_ne!(vcs.pixels()[row + 75], neutral[75]);
    }
    for (p0, p1) in [(RESET, 0), (0, SELECT)] {
        vcs.run_frame(p0, p1);
        assert_ne!(vcs.pixels()[row], neutral[0]);
    }
    for (p0, p1) in [(FIRE, 0), (0, FIRE)] {
        vcs.run_frame(p0, p1);
        assert_ne!(&vcs.pixels()[row..row + WIDTH], neutral);
    }
}

#[test]
fn state_is_atomic_rom_specific_and_replays_both_outputs() {
    let cartridge = stripes();
    let mut vcs = A2600::new(&cartridge).unwrap();
    vcs.run_frame(LEFT, RIGHT);
    let snap = vcs.save_state();
    let picture = vcs.pixels().to_vec();
    let mut damaged = snap.clone();
    damaged[200] ^= 0x20;
    for data in [&[][..], &snap[..7], &snap[..snap.len() - 1], &damaged] {
        assert_eq!(vcs.load_state(data), Err(Error::BadState));
        assert_eq!(vcs.save_state(), snap);
    }
    let mut other = cartridge;
    other[512] ^= 1;
    let mut b = A2600::new(&other).unwrap();
    assert_eq!(b.load_state(&snap), Err(Error::OtherGame));
    let frame = |vcs: &mut A2600| {
        vcs.run_frame(FIRE, 0);
        (vcs.pixels().to_vec(), vcs.audio().to_vec(), vcs.save_state())
    };
    let expected = frame(&mut vcs);
    vcs.load_state(&snap).unwrap();
    assert!(vcs.audio().is_empty());
    assert_eq!(vcs.pixels(), picture);
    assert_eq!(vcs.save_state(), snap);
    assert_eq!(frame(&mut vcs), expected);
}

#[test]
fn jammed_cpu_missing_sync_and_constant_rsync_are_bounded() {
    for program in [&[0x02][..], &[0x4c, 0, 0xf0], &[0x85, 3, 0x4c, 0, 0xf0]] {
        let mut vcs = A2600::new(&rom(program, 4096)).unwrap();
        for _ in 0..2 {
            vcs.run_frame(0, 0);
            assert!((1500..=2100).contains(&vcs.audio().len()));
        }
    }
}

#[test]
fn refuses_nonstandard_cartridge_lengths() {
    for bytes in [0, 1, 2047, 2050, 4095, 4097, 12288, 65536] {
        assert!(matches!(A2600::new(&vec![0; bytes]), Err(Error::UnsupportedSize)));
    }
}
