use super::*;
use savestate::State;

/// Writes a command and its words (low byte first) to DR.
fn send(dsp: &mut Dsp1, command: u8, words: &[u16]) {
    dsp.write_data(command);
    for &w in words {
        dsp.write_data(w as u8);
        dsp.write_data((w >> 8) as u8);
    }
}

/// Reads `count` words from DR.
fn take(dsp: &mut Dsp1, count: usize) -> Vec<i16> {
    (0..count).map(|_| i16::from_le_bytes([dsp.read_data(), dsp.read_data()])).collect()
}

fn run(dsp: &mut Dsp1, command: u8, words: &[u16], count: usize) -> Vec<i16> {
    send(dsp, command, words);
    take(dsp, count)
}

/// Super Mario Kart's view from behind the kart: base point on the ground,
/// Lfe 256, Les 256, zenith angle 73.1°.
const KART: [u16; 7] = [0x0ee0, 0x0bd0, 0x0000, 0x0100, 0x0100, 0x00c0, 0x3400];

#[test]
fn words_go_low_byte_first_and_dr_holds_80h_after_the_results() {
    let mut dsp = Dsp1::new(true);
    assert_eq!(dsp.read_status(), RQM | DRC, "waiting for a command");
    dsp.write_data(0x00);
    assert_eq!(dsp.read_status(), RQM, "16-bit transfers while a command runs");
    dsp.write_data(0x00);
    assert_eq!(dsp.read_status(), RQM | DRS, "the upper byte next");
    dsp.write_data(0x40);
    dsp.write_data(0x00);
    dsp.write_data(0x40);
    assert_eq!(dsp.peek_data(), 0x00, "peeking takes nothing");
    assert_eq!(take(&mut dsp, 1), [0x2000], "0.5 × 0.5");
    assert_eq!(dsp.read_status(), RQM | DRC);
    assert_eq!([dsp.read_data(), dsp.read_data()], [0x80, 0x80]);
}

#[test]
fn bytes_from_40h_up_are_not_commands_and_unread_results_do_not_block() {
    let mut dsp = Dsp1::new(true);
    for _ in 0..5 {
        dsp.write_data(0x80);
    }
    dsp.write_data(0x45);
    assert_eq!(run(&mut dsp, 0x2f, &[0], 1), [0x0101], "DSP-1B");
    send(&mut dsp, 0x00, &[0x4000, 0x4000]);
    assert_eq!(run(&mut dsp, 0x2f, &[0], 1), [0x0101], "the product left unread");
    assert_eq!(run(&mut Dsp1::new(false), 0x2f, &[0], 1), [0x0100], "DSP-1");
    assert_eq!(run(&mut dsp, 0x0f, &[0], 1), [0], "the memory test passes");
}

#[test]
fn arithmetic_matches_the_chip_on_probed_inputs() {
    // Inputs and results asked of another emulator's DSP-1 from a test cartridge.
    let mut dsp = Dsp1::new(true);
    assert_eq!(run(&mut dsp, 0x00, &[0x7fff, 0x7fff], 1), [0x7ffe]);
    assert_eq!(run(&mut dsp, 0x00, &[0x8000, 0x8000], 1), [-0x8000], "1.0 wraps");
    assert_eq!(run(&mut dsp, 0x00, &[12345, -2222i16 as u16], 1), [-838], "rounded down");
    assert_eq!(run(&mut dsp, 0x10, &[0x4000, 0], 2), [0x7fff, 1], "1 / 0.5 = 1.0 · 2^1");
    assert_eq!(run(&mut dsp, 0x10, &[12345, 3], 2), [0x54f0, -1]);
    assert_eq!(run(&mut dsp, 0x04, &[0x2000, 1000], 2), [707, 707], "1000 at 45°");
    assert_eq!(run(&mut dsp, 0x04, &[0, 0x7fff], 2), [0, 0x7ffe]);
    assert_eq!(run(&mut dsp, 0x08, &[100, 200, 300], 2), [0x45c0, 4], "2 × 140000 (D2)");
    assert_eq!(run(&mut dsp, 0x28, &[100, 200, 300], 1), [374]);
    assert_eq!(run(&mut dsp, 0x0c, &[0x4000, 100, 50], 2), [49, -99], "a quarter turn");
    assert_eq!(run(&mut dsp, 0x18, &[0x4000, 0x4000, 0, 0x4000], 1), [0x2000], "x² + y² + z² − r²");
}

#[test]
fn parameter_sees_the_base_point_at_the_centre() {
    let mut dsp = Dsp1::new(true);
    let [vof, vva, cx, cy] = run(&mut dsp, 0x02, &KART, 4)[..] else { unreachable!() };
    assert_eq!((vof, vva), (0, -78), "the horizon 256·cot 73.1° above the centre");
    // The sight line runs through the base point, which is on the ground.
    assert_eq!((cx, cy), (0x0ee0, 0x0bd0));
    assert_eq!(run(&mut dsp, 0x06, &[0x0ee0, 0x0bd0, 0], 3)[..2], [0, 0], "projected to the centre");
    let [_, _, m] = run(&mut dsp, 0x06, &[0x0ee0, 0x0bd0, 0], 3)[..] else { unreachable!() };
    // 256 Les / 256 Lfe, life size.
    assert!((255..=256).contains(&m), "{m}");
    // Looking straight down from 100 up: the horizon out of reach.
    let down = [0, 0, 100, 0, 256, 0, 0];
    assert_eq!(run(&mut dsp, 0x02, &down, 4), [0, -32767, 0, 0]);
    // Past the tilt the chip allows, the centre shows the farthest ground it
    // allows, Vof rasters below where the sight line asked for would be.
    let level = [0, 0, 100, 0, 256, 0, 0x4000];
    let [vof, vva, cx, cy] = run(&mut dsp, 0x02, &level, 4)[..] else { unreachable!() };
    assert_eq!((vof, vva, cx), (46, -46, 0));
    assert!((-560..=-557).contains(&cy), "{cy}");
}

#[test]
fn raster_gives_matrices_line_after_line_until_8000h() {
    let mut dsp = Dsp1::new(true);
    send(&mut dsp, 0x02, &KART);
    take(&mut dsp, 4);
    send(&mut dsp, 0x0a, &[10]);
    let first = take(&mut dsp, 4);
    let second = take(&mut dsp, 4);
    assert!(second[0].abs() < first[0].abs(), "the next line is nearer, so smaller: {first:?} {second:?}");
    // Across the screen along the right vector, down along the sight line
    // stretched by 1/cos of the tilt.
    let ratio = f64::from(first[3]) / f64::from(first[0]);
    assert!((3.35..3.5).contains(&ratio), "{ratio}");
    take(&mut dsp, 3);
    dsp.write_data(0x00);
    dsp.write_data(0x80);
    assert_eq!(dsp.read_status(), RQM | DRC, "8000h written over D ends the command");
    assert_eq!(run(&mut dsp, 0x2f, &[0], 1), [0x0101]);
}

#[test]
fn raster_lines_next_to_the_horizon_count_whole_rasters() {
    let mut dsp = Dsp1::new(true);
    send(&mut dsp, 0x02, &KART);
    take(&mut dsp, 4);
    // 256 cos and v sin are each rounded down, so -70 and -69 are both 7
    // rasters below the horizon.
    send(&mut dsp, 0x0a, &[-70i16 as u16]);
    let a = take(&mut dsp, 4);
    let b = take(&mut dsp, 4);
    assert_eq!(a, b);
}

#[test]
fn attitude_turns_object_coordinates_into_global_ones_and_back() {
    let mut dsp = Dsp1::new(true);
    // Matrix B: a quarter turn about Z (from Y to X) at scale 1.0.
    send(&mut dsp, 0x11, &[0x7fff, 0x4000, 0, 0]);
    assert_eq!(dsp.read_status(), RQM | DRC, "no results");
    let global = run(&mut dsp, 0x13, &[100, 0, 0], 3);
    assert_eq!(global, [0, 199, 0], "forward 200 (2I) turns to Y");
    assert_eq!(run(&mut dsp, 0x1d, &[0, 200, 0], 3), [99, 0, 0], "and back, halved (2I)");
    assert_eq!(run(&mut dsp, 0x1b, &[0, 200, 0], 1), [199], "the forward row");
    assert_eq!(run(&mut dsp, 0x03, &[100, 0, 0], 3), [0, 0, 0], "matrix A is still zero");
}

#[test]
fn polar_and_gyrate_follow_the_manuals_equations() {
    let mut dsp = Dsp1::new(true);
    // A quarter turn about Z only, (x, y, z) · Rz.
    assert_eq!(run(&mut dsp, 0x1c, &[0x4000, 0, 0, 100, 0, 0], 3), [0, -100, 0]);
    // Level, so the turn about U adds straight to the angle about Z.
    assert_eq!(run(&mut dsp, 0x14, &[0x1000, 0, 0, 0x0100, 0, 0], 3), [0x1100, 0, 0]);
}

#[test]
fn sine_is_exact_at_the_quarters_and_the_same_on_every_machine() {
    assert_eq!(sin_cos(0), (0.0, 1.0));
    assert_eq!(sin_cos(0x4000), (1.0, -0.0));
    assert_eq!(sin_cos(-0x8000), (-0.0, -1.0));
    let (s, c) = sin_cos(0x2000);
    assert!((s - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-15 && (c - s).abs() < 1e-15);
    // Bits of a few values: only IEEE operations, so these hold on ARM too.
    assert_eq!(sin_cos(0x2a00).0.to_bits(), 0x3feb728345196e3e);
    assert_eq!(sin_cos(0x1234).1.to_bits(), 0x3fecdbed3aeea946);
}

#[test]
fn a_raster_in_progress_survives_a_snapshot() {
    let mut dsp = Dsp1::new(true);
    send(&mut dsp, 0x02, &KART);
    take(&mut dsp, 4);
    send(&mut dsp, 0x0a, &[10]);
    take(&mut dsp, 5);
    dsp.read_data();
    let mut bytes = Vec::new();
    dsp.save(&mut bytes);
    let mut copy = Dsp1::new(false);
    copy.load(&mut &bytes[..]).unwrap();
    assert!(copy.valid_state());
    assert_eq!(take(&mut copy, 9), take(&mut dsp, 9));
}

#[test]
fn a_state_past_the_arrays_or_with_an_unknown_command_is_refused() {
    let mut dsp = Dsp1::new(true);
    send(&mut dsp, 0x02, &[1, 2, 3]);
    assert!(dsp.valid_state(), "Parameter waiting for its fourth word");
    let mut bad = dsp.clone();
    bad.received = 8;
    assert!(!bad.valid_state());
    let mut bad = dsp.clone();
    bad.command = Some(0x45);
    assert!(!bad.valid_state());
    let mut bad = dsp.clone();
    (bad.received, bad.sent, bad.produced) = (7, 5, 4);
    assert!(!bad.valid_state());
}
