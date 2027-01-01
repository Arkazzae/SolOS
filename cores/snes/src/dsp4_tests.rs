use super::*;

fn send(dsp: &mut Dsp4, words: &[u16]) {
    for &w in words {
        for byte in w.to_le_bytes() {
            dsp.write_data(byte);
            assert!(dsp.valid_state());
        }
    }
}

fn expect(dsp: &mut Dsp4, words: &[u16]) {
    for &w in words {
        for byte in w.to_le_bytes() {
            assert_eq!(dsp.peek_data(), byte);
            assert_eq!(dsp.read_data(), byte);
            assert!(dsp.valid_state());
        }
    }
    assert!(dsp.reply.words.is_empty());
}

fn resume(dsp: &Dsp4) -> Dsp4 {
    let mut bytes = vec![];
    dsp.save(&mut bytes);
    let mut copy = Dsp4::new();
    let mut input = &bytes[..];
    copy.load(&mut input).unwrap();
    assert!(copy.valid_state() && input.is_empty());
    copy
}

#[test]
fn signed_multiply_allows_skipping_either_word() {
    let mut dsp = Dsp4::new();
    expect(&mut dsp, &[0xffff; 256]); // boot handshake
    dsp.write_data(0);
    assert_eq!(dsp.read_status(), 0x90);
    let mut dsp = resume(&dsp);
    dsp.write_data(0);
    assert_eq!(dsp.read_status(), 0x80);
    send(&mut dsp, &[0x8000, 3, 0xaaaa]);
    expect(&mut dsp, &[0xfffe]);
    send(&mut dsp, &[0, 0x8000, 0x8000]);
    assert_eq!(dsp.read_data(), 0);
    assert_eq!(dsp.read_status(), 0x90);
    let mut dsp = resume(&dsp);
    assert_eq!(dsp.read_data(), 0);
    send(&mut dsp, &[0x8000, 0, 7, 8]);
    expect(&mut dsp, &[56, 0]);
}

#[test]
fn row_packing_and_interpolation_use_signed_nibbles() {
    let mut dsp = Dsp4::new();
    send(&mut dsp, &[0x11, (-232i16) as u16, 232, 48, 49]);
    expect(&mut dsp, &[0xb401]);
    send(&mut dsp, &[0x0a, 0x4000, 0xb401, 0xd606]);
    expect(&mut dsp, &[0xff40, 240, 0, 168]);
    send(&mut dsp, &[0x0a, 0x7fff, 0x81f1, 0x81f2]);
    expect(&mut dsp, &[0xfe80, 48, 0xffd0, 95]);
}

const CAMERA: [u16; 15] = [0, 4, 4, 0xfff0, 100, 88, 0, 8, 24, 0x300, 6, 0, 0, 0, 0];

#[test]
fn primary_road_draws_then_a_crest_hides_lines() {
    let mut dsp = Dsp4::new();
    send(&mut dsp, &[1]);
    send(&mut dsp, &CAMERA);
    send(&mut dsp, &[0x4000, 0, 0, 0, 0, 0x100, 2]);
    // Start x=8, depth=6. Screen endpoints x=4 and depth=3.
    // The first row uses the power-on rounding of zero.
    expect(&mut dsp, &[8, 4, 4, 2, 2, 0x300, 14, 32, 0x2fc, 13, 30]);
    send(&mut dsp, &[0x7fff, 0, 0, 0]);
    expect(&mut dsp, &[9, 8, 4, 3, 0]);
    // Start at line 3. Line 3 is occluded by the previous crest.
    send(&mut dsp, &[0x2000, 0, 0, 0]);
    expect(&mut dsp, &[10, 2, 4, 1, 1, 0x2f8, 11, 29]);
    send(&mut dsp, &[0x8000]);
    assert_eq!(dsp.command, None);
}

#[test]
fn split_view_has_a_shorter_first_row_and_accepts_forks() {
    let mut dsp = Dsp4::new();
    send(&mut dsp, &[0x0d]);
    send(&mut dsp, &CAMERA);
    send(&mut dsp, &[0x4000, 0, 0xff00, 0, 0, 0]);
    expect(&mut dsp, &[7, 3, 4, 2, 2, 0x300, 12, 32, 0x2fc, 11, 29]);
    send(&mut dsp, &[0x8001, 0x4000, 6, 1, 0x2000, 0, 0, 0]);
    expect(&mut dsp, &[14, 3, 4, 1, 1, 0x2f8, 11, 30]);
}

#[test]
fn secondary_road_can_pause_for_colour_blends_then_finish_the_table() {
    let mut dsp = Dsp4::new();
    send(&mut dsp, &[0x10, 0x001f]);
    send(&mut dsp, &CAMERA[..11]);
    send(&mut dsp, &[0x4000, 1, 2, 4, 4, 1]);
    expect(&mut dsp, &[6, 2, 2]);
    send(&mut dsp, &[0x4000, 0x7c00]);
    expect(&mut dsp, &[0x3c0f]);
    send(&mut dsp, &[0x8000, 0x001f]);
    expect(&mut dsp, &[0x001f]);
    let mut dsp = resume(&dsp);
    send(&mut dsp, &[0x4000, 0xffff]);
    expect(&mut dsp, &[0x3dff]);
    send(&mut dsp, &[0, 0]);
    expect(&mut dsp, &[0x1f, 0x300, 13, 32, 0x2fc, 12, 31]);
    send(&mut dsp, &[0x8000]);
    assert_eq!(dsp.command, None);
}

#[test]
fn windows_interpolate_both_tables_and_clip_to_the_view() {
    let mut dsp = Dsp4::new();
    let mut h = [0; 45];
    h[..4].fill(255);
    h[16..20].copy_from_slice(&[129, 127, 129, 127]);
    h[20..24].copy_from_slice(&[0x34e8, 0x34e8, 0x34ea, 0x34ea]);
    h[24..28].fill(4);
    h[28..32].fill(2);
    h[36..41].copy_from_slice(&[0x7fff, 64, 4, 64, 4]);
    send(&mut dsp, &[8]);
    send(&mut dsp, &h[..39]);
    let mut dsp = resume(&dsp);
    send(&mut dsp, &h[39..]);
    expect(&mut dsp, &[0x3f41]);
    send(&mut dsp, &[0x4000, 0, 0, 32, 0, 0, 0, 16, 0]);
    expect(
        &mut dsp,
        &[
            2, 0x34e8, 0x4749, 0x34e4, 0x4f51, 2, 0x34ea, 0x474b, 0x34e6, 0x4f55,
        ],
    );
    send(&mut dsp, &[0x8000]);
    expect(&mut dsp, &[0]);
}

#[test]
fn malformed_transfers_and_oversized_saved_replies_are_rejected() {
    let mut dsp = Dsp4::new();
    dsp.received = 1;
    assert!(!dsp.valid_state());
    dsp.received = 0;
    dsp.command = Some(0x0f);
    dsp.blends = 5;
    assert!(!dsp.valid_state());
    dsp.blends = 0;
    dsp.reply.words.resize(MAX_WORDS + 1, 0);
    assert!(!dsp.valid_state());
    let mut blob = vec![];
    dsp.save(&mut blob);
    assert_eq!(Dsp4::new().load(&mut &blob[..]), Err(BadState));
}

#[test]
fn lit_road_skips_blends_on_hidden_rows_and_bounds_extreme_projections() {
    let mut dsp = Dsp4::new();
    let mut camera = CAMERA;
    camera[1..4].copy_from_slice(&[0x7fff, 0x7fff, 0x8000]);
    send(&mut dsp, &[0x0f, 0x7fff]);
    send(&mut dsp, &camera);
    send(&mut dsp, &[0, 0, 0, 0, 0, 0, 0]);
    expect(&mut dsp, &[8, 0, 0x7fff, 0, 256]);
    for _ in 0..3 {
        send(&mut dsp, &[0, 0]);
        expect(&mut dsp, &[0x7fff]);
    }
    send(&mut dsp, &[0, 0]);
    assert_eq!(dsp.reply.words.len(), 1 + 3 * 256);
    assert_eq!(dsp.read_data(), 0xff);
    let mut dsp = resume(&dsp);
    for _ in 1..2 * (1 + 3 * 256) {
        dsp.read_data();
    }
    send(&mut dsp, &[0x4000, 0, 0, 0]);
    expect(&mut dsp, &[8, 4, 0x7fff, 0x3fff, 0]);
    send(&mut dsp, &[END, 0, 0, 1]);
    expect(&mut dsp, &[0, 0]);
}
