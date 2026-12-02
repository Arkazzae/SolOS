use super::*;
use savestate::State;

fn run(dsp: &mut Dsp2, bytes: &[u8], count: usize) -> Vec<u8> {
    bytes.iter().for_each(|&b| dsp.write_data(b));
    (0..count).map(|_| dsp.read_data()).collect()
}

/// A row of pixels, each its own index (mod 16), packed two to a byte.
fn indices(width: usize) -> Vec<u8> {
    (0..width.div_ceil(2)).map(|k| (((2 * k) & 15) << 4 | (2 * k + 1) & 15) as u8).collect()
}

fn unpack(bytes: &[u8], count: usize) -> Vec<u8> {
    bytes.iter().flat_map(|&b| [b >> 4, b & 15]).take(count).collect()
}

#[test]
fn bitmap_to_tile_puts_each_pixel_bit_in_its_plane() {
    let mut dsp = Dsp2::new();
    // Row r: pixels r, 15, 0, 1, 2, 4, 8, 3.
    let mut bitmap = Vec::new();
    for r in 0..8u8 {
        bitmap.extend([r << 4 | 15, 0x01, 0x24, 0x83]);
    }
    let out = run(&mut dsp, &[[0x01].as_slice(), &bitmap].concat(), 32);
    for r in 0..8 {
        let plane = |p: usize| out[p / 2 * 16 + r * 2 + p % 2];
        // Pixel 0 (r) and pixel 1 (15) set their bits; then 1, 2, 4, 8 one plane each, 3 two.
        assert_eq!(plane(0), (r as u8 & 1) << 7 | 0x40 | 0x10 | 0x01, "row {r} plane 0");
        assert_eq!(plane(1), (r as u8 >> 1 & 1) << 7 | 0x40 | 0x08 | 0x01, "row {r} plane 1");
        assert_eq!(plane(2), (r as u8 >> 2 & 1) << 7 | 0x40 | 0x04, "row {r} plane 2");
        assert_eq!(plane(3), 0x40 | 0x02, "row {r} plane 3");
    }
    assert_eq!(dsp.read_data(), IDLE, "after the results");
}

#[test]
fn replace_keeps_the_background_where_the_overlay_is_transparent() {
    let mut dsp = Dsp2::new();
    assert!(run(&mut dsp, &[0x03, 0x1a], 0).is_empty(), "only the low nibble counts");
    let out = run(&mut dsp, &[0x05, 3, 0x12, 0x34, 0x56, 0xa7, 0x8a, 0xaa], 3);
    assert_eq!(out, [0x17, 0x84, 0x56]);
    // The colour stays until set again.
    assert_eq!(run(&mut dsp, &[0x05, 1, 0x5b, 0xa0], 1), [0x50]);
}

#[test]
fn reverse_turns_the_row_around_pixel_by_pixel() {
    let mut dsp = Dsp2::new();
    assert_eq!(run(&mut dsp, &[0x06, 1, 0xb1], 1), [0x1b]);
    assert_eq!(run(&mut dsp, &[0x06, 3, 0xb5, 0x56, 0x3b], 3), [0xb3, 0x65, 0x5b]);
}

#[test]
fn multiply_gives_the_unsigned_32_bit_product_low_byte_first() {
    let mut dsp = Dsp2::new();
    assert_eq!(run(&mut dsp, &[0x09, 0xff, 0xff, 0xff, 0xff], 4), [0x01, 0x00, 0xfe, 0xff]);
    assert_eq!(run(&mut dsp, &[0x09, 0x34, 0x12, 0x10, 0x00], 4), [0x40, 0x23, 0x01, 0x00]);
}

#[test]
fn scale_samples_the_row_at_two_widths_over_twice_the_scaled_plus_one() {
    // Source pixels for chosen widths, as the reference gave them.
    let cases: [(u8, u8, &[u8]); 4] = [
        (18, 12, &[0, 1, 2, 4, 5, 7, 8, 10, 11, 12, 14, 15]),
        (8, 4, &[0, 1, 3, 5]),
        (31, 7, &[0, 4, 8, 12, 16 & 15, 20 & 15, 24 & 15]),
        (32, 2, &[0, 12]),
    ];
    let mut dsp = Dsp2::new();
    for (width, scaled, want) in cases {
        let input = [[0x0d, width, scaled].as_slice(), &indices(width.into())].concat();
        let out = run(&mut dsp, &input, usize::from(scaled).div_ceil(2));
        assert_eq!(unpack(&out, scaled.into()), want, "{width} to {scaled}");
    }
    // An odd width's last nibble is the next pixel by the same step: 3 to 1
    // steps by exactly 2.
    assert_eq!(run(&mut dsp, &[0x0d, 3, 1, 0x01, 0x20], 1), [0x02]);
    // As wide: the row unchanged; wider: then colour 0.
    assert_eq!(run(&mut dsp, &[0x0d, 4, 4, 0x12, 0x34], 2), [0x12, 0x34]);
    assert_eq!(run(&mut dsp, &[0x0d, 2, 5, 0x12], 3), [0x12, 0x00, 0x00]);
}

#[test]
fn commands_mirror_every_16_and_unknown_ones_take_nothing() {
    let mut dsp = Dsp2::new();
    assert_eq!(dsp.read_status(), RQM | DRC);
    assert_eq!(run(&mut dsp, &[0x19, 2, 0, 3, 0], 4), [6, 0, 0, 0], "19h is 09h");
    // 07h, 08h and 0Fh take no parameters: the next byte is a command.
    assert_eq!(run(&mut dsp, &[0x07, 0x08, 0x0f, 0x06, 1, 0x12], 1), [0x21]);
    assert_eq!(dsp.read_data(), IDLE);
}

#[test]
fn a_command_drops_results_left_unread() {
    let mut dsp = Dsp2::new();
    assert_eq!(run(&mut dsp, &[0x06, 2, 0x12, 0x34], 1), [0x43]);
    assert_eq!(run(&mut dsp, &[0x06, 1, 0x56], 2), [0x65, IDLE]);
}

#[test]
fn state_resumes_mid_command_and_refuses_what_cannot_be() {
    let mut dsp = Dsp2::new();
    run(&mut dsp, &[0x03, 0x0c, 0x05, 2, 0x11, 0x22, 0xc3], 0);
    let mut saved = Vec::new();
    dsp.save(&mut saved);
    let mut copy = Dsp2::new();
    copy.load(&mut saved.as_slice()).unwrap();
    assert!(copy.valid_state());
    assert_eq!(run(&mut copy, &[0x4c], 2), [0x13, 0x42]);

    let bad = Dsp2 { command: Some(0x09), received: 4, ..Dsp2::new() };
    assert!(!bad.valid_state(), "all its parameters in but not run");
    let bad = Dsp2 { produced: 2, sent: 3, ..Dsp2::new() };
    assert!(!bad.valid_state(), "read past its results");
    let bad = Dsp2 { command: Some(0x10), ..Dsp2::new() };
    assert!(!bad.valid_state(), "not a command");
    let bad = Dsp2 { produced: MOST_OUT + 1, ..Dsp2::new() };
    assert!(!bad.valid_state(), "past the results");
    let bad = Dsp2 { command: Some(0x05), received: MOST_IN + 1, ..Dsp2::new() };
    assert!(!bad.valid_state(), "past the parameters");
}

/// A bus log of Dungeon Master on the reference emulator, replayed: every
/// byte the game read from DR must come out the same here. The log has a
/// line per access, "W 8003 cc" or "R 8000 0c" (offset and byte in hex),
/// and "F n" frame marks; SNES_DSP_LOG names the file.
#[test]
#[ignore = "needs SNES_DSP_LOG: a DSP-2 bus log recorded on the reference emulator"]
fn recorded_bus_log() {
    let path = std::env::var("SNES_DSP_LOG").expect("SNES_DSP_LOG");
    let log = std::fs::read_to_string(path).unwrap();
    let mut dsp = Dsp2::new();
    let (mut reads, mut wrong, mut frame) = (0, 0, "0");
    for line in log.lines() {
        let mut fields = line.split_whitespace();
        let (kind, at, value) = (fields.next(), fields.next(), fields.next());
        let byte = || u8::from_str_radix(value.unwrap(), 16).unwrap();
        let sr = at.is_some_and(|a| u16::from_str_radix(a, 16).unwrap() & 0x4000 != 0);
        match kind {
            Some("F") => frame = at.unwrap(),
            Some("W") if !sr => dsp.write_data(byte()),
            Some("R") => {
                let got = if sr { dsp.read_status() } else { dsp.read_data() };
                reads += 1;
                if got != byte() {
                    wrong += 1;
                    if wrong <= 10 {
                        eprintln!("frame {frame}: read {got:02x}, the reference {:02x} ({line})", byte());
                    }
                }
            }
            _ => {}
        }
    }
    eprintln!("{reads} reads, {wrong} different");
    assert!(reads > 0 && wrong == 0);
}
