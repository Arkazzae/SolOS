use super::*;
use savestate::State;

fn send(dsp: &mut Dsp3, word: u16) {
    for b in word.to_le_bytes() {
        dsp.write_data(b);
        assert!(dsp.valid_state());
    }
}

fn read(dsp: &mut Dsp3) -> u16 {
    u16::from_le_bytes([dsp.read_data(), dsp.read_data()])
}

#[test]
fn boot_diagnostics() {
    let mut dsp = Dsp3::new();
    for (command, expected) in [(0x2f, 0x300), (0x0f, 0)] {
        dsp.write_data(command);
        send(&mut dsp, 0xba8f);
        assert_eq!(read(&mut dsp), expected);
        assert_eq!(dsp.peek_data(), 0x80);
    }
    dsp.write_data(0x1f);
    send(&mut dsp, 0);
    let mut hash = 0xcbf29ce484222325u64;
    for _ in 0..2048 {
        hash = (hash ^ u64::from(dsp.read_data())).wrapping_mul(0x100000001b3);
    }
    assert_eq!(hash, 0xd8fc17738f74dc15, "Overload's 1Fh response");
    assert_eq!(dsp.read_status(), 0x84);
}

#[test]
#[ignore = "needs SNES_DSP3_INTRO, Overload's dsp3-intro.txt"]
fn hardware_log() {
    let input = std::fs::read_to_string(std::env::var("SNES_DSP3_INTRO").unwrap()).unwrap();
    let mut dsp = Dsp3::new();
    let mut reads = 0;
    for (i, line) in input.lines().enumerate() {
        let mut fields = line.split_whitespace();
        let kind = fields.nth(1).unwrap();
        let addr = fields.nth(1).unwrap();
        let digits = fields.next().unwrap().trim_matches(['(', ')']).trim_start_matches("0x");
        let value = u8::from_str_radix(digits, 16).unwrap();
        let (cmd, step) = (dsp.command, dsp.step);
        if kind == "W:" {
            dsp.write_data(value);
        } else if addr.starts_with("0x3FC") && value & 0x80 == 0 {
            // HLE implements no busy time.
            continue;
        } else {
            let got = if addr.starts_with("0x3FC") { dsp.read_status() } else { dsp.read_data() };
            assert_eq!(got, value, "line {}, {cmd:02x}/{step}, {line}", i + 1);
            reads += 1;
        }
        assert!(dsp.valid_state(), "line {}, {cmd:02x}/{step}", i + 1);
    }
    eprintln!("{reads} reads");
    assert!(reads > 0);
}

fn resume(dsp: &Dsp3) -> Dsp3 {
    let mut bytes = vec![];
    dsp.save(&mut bytes);
    let mut input = bytes.as_slice();
    let mut next = Dsp3::new();
    next.load(&mut input).unwrap();
    assert!(input.is_empty() && next.valid_state());
    next
}

#[test]
fn coordinates_stream_then_bitplanes() {
    let mut dsp = Dsp3::new();
    dsp.write_data(2);
    send(&mut dsp, 0);
    for id in [0, 0x56b0] {
        for word in [id, 0, 0xfff0, 0x5c] {
            send(&mut dsp, word);
        }
        assert_eq!([read(&mut dsp), read(&mut dsp), read(&mut dsp)], [1, 0xfff0, 0x5c]);
    }
    send(&mut dsp, 0x56c0);
    send(&mut dsp, 0xffff);
    assert_eq!(dsp.read_status(), 0x84);
    dsp.write_data(0x18);
    send(&mut dsp, 2);
    for pixel in [1, 2, 4, 8, 16, 32, 64, 128] {
        dsp.write_data(pixel);
    }
    for plane in 0..8 {
        assert_eq!(dsp.read_data(), 0x80 >> plane);
    }
    for _ in 0..4 {
        send(&mut dsp, 0x0001);
    }
    assert_eq!(read(&mut dsp), 0x00aa);
    for _ in 0..3 {
        assert_eq!(read(&mut dsp), 0);
    }
    assert_eq!(dsp.read_status(), 0x84);
}

#[test]
fn hex_cells_wrap_and_shift_odd_columns() {
    let mut dsp = Dsp3::new();
    dsp.write_data(6);
    send(&mut dsp, 0x080a);
    for (cell, dir, xy, offset) in [(0, 5, 0x0709, 79), (1, 1, 2, 2), (9, 8, 0x0100, 10), (4, 12, 4, 4)] {
        dsp.write_data(7);
        assert_eq!(dsp.read_status(), 0x84);
        dsp.write_data(dir);
        send(&mut dsp, cell);
        assert_eq!(read(&mut dsp), xy);
        assert_eq!(read(&mut dsp), offset);
        dsp.write_data(3);
        send(&mut dsp, xy);
        assert_eq!(read(&mut dsp), offset);
    }
}

#[test]
fn path_ranges_resume_between_terrain_and_cost() {
    let mut dsp = Dsp3::new();
    dsp.write_data(6);
    send(&mut dsp, 0x0808);
    dsp.write_data(0x3e);
    send(&mut dsp, 0x0404);
    assert_eq!(read(&mut dsp), 36);
    dsp.write_data(0x1e);
    send(&mut dsp, 0x0200);
    let mut cells = vec![];
    for _ in 0..18 {
        let cell = read(&mut dsp);
        cells.push(cell);
        assert_eq!(dsp.read_status(), 0x84);
        dsp.write_data(0);
        if cell == 28 {
            dsp = resume(&dsp);
        }
        dsp.write_data(if cell == 28 { 4 } else { 1 });
    }
    assert_eq!(cells[..3], [28, 20, 21]);
    assert_eq!(read(&mut dsp), 0xffff);
    assert_eq!(dsp.read_status(), 0xc0);
    send(&mut dsp, 0x0100);
    for &expected in cells.iter().step_by(3) {
        assert_eq!(read(&mut dsp), expected);
        assert_eq!(dsp.read_data(), if expected == 28 { 4 } else { 1 });
    }
    assert_eq!(read(&mut dsp), 0xffff);
    // No new inputs. Extend the result radius only.
    dsp.write_data(0x1e);
    send(&mut dsp, 0x0200);
    assert_eq!(read(&mut dsp), 0xffff);
    send(&mut dsp, 0x0200);
    for side in cells.chunks_exact(3) {
        for &expected in &side[1..] {
            assert_eq!(read(&mut dsp), expected);
            assert_eq!(dsp.read_data(), if expected == 20 { 5 } else { 2 });
        }
    }
    assert_eq!(read(&mut dsp), 0xffff);
    assert_eq!(dsp.read_status(), 0x84);
}

#[test]
fn decode_delta_alphabet_and_both_lz_offsets_across_word_boundaries() {
    // Alphabet 42h, +1, +3, +8, 100h, +1, +1, +1. Four groups each
    // with one extra bit. Four literals, then two length/offset pairs.
    let mut stream = [0x084d, 0xd080, 0x2a00, 0x0053, 0x856d, 0xabc0].into_iter();
    let mut dsp = Dsp3::new();
    dsp.write_data(0x38);
    send(&mut dsp, 8);
    send(&mut dsp, 6);
    let mut out = vec![];
    loop {
        match dsp.read_status() {
            0xc0 => {
                let [lo, hi] = u16::to_le_bytes(stream.next().unwrap());
                dsp.write_data(lo);
                assert_eq!(dsp.read_status(), 0xd0);
                dsp = resume(&dsp);
                dsp.write_data(hi);
            }
            0x80 => {
                let lo = dsp.peek_data();
                assert_eq!(dsp.read_data(), lo);
                assert_eq!(dsp.read_status(), 0x90);
                dsp = resume(&dsp);
                out.push(u16::from_le_bytes([lo, dsp.read_data()]));
            }
            0x84 => break,
            sr => panic!("unexpected status {sr:02x}"),
        }
    }
    assert_eq!(stream.next(), None);
    assert_eq!(out, [0x42, 0x43, 0x46, 0x4e, 0x8002, 0x56, 0x8004, 0xabc]);
    assert_eq!(dsp.peek_data(), 0x80);
}

#[test]
fn invalid_states_and_lengths() {
    let mut dsp = Dsp3::new();
    for size in [0, 513, 65535] {
        dsp.write_data(0x38);
        send(&mut dsp, size);
        assert_eq!(dsp.read_status(), 0x84);
    }
    dsp.command = 0x1e;
    dsp.step = 3;
    assert!(!dsp.valid_state());
    dsp.board.range(0x1200, false);
    assert!(dsp.valid_state());
    dsp.board.sector = 6;
    assert!(!dsp.valid_state());
    dsp.idle();
    dsp.decoder.available = 255;
    assert!(!dsp.valid_state());
    dsp.decoder.available = 0;
    dsp.decoder.width = 3;
    assert!(!dsp.valid_state());
}
