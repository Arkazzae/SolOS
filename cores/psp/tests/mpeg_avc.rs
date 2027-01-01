use psp::mpeg::avc::{Assembler, AvcError};
use psp::mpeg::demux::PesPacket;
const FIRST: &[u8] = include_bytes!("fixtures/mpeg/au-0.bin");
const SECOND: &[u8] = include_bytes!("fixtures/mpeg/au-1.bin");
fn packet(bytes: &[u8], start: u64, pts: Option<i64>) -> PesPacket {
    PesPacket {
        stream_id: 0xe0,
        payload: bytes.to_vec(),
        pts,
        dts: None,
        source_start: start,
        source_end: start + bytes.len() as u64,
    }
}
fn collect(mut a: Assembler) -> Vec<psp::mpeg::avc::AccessUnit> {
    a.finish().unwrap();
    std::iter::from_fn(|| a.pop()).collect()
}
fn no_aud(bytes: &[u8]) -> Vec<u8> {
    let mut out = vec![];
    let mut starts = vec![];
    let mut at = 0;
    while at + 3 < bytes.len() {
        let prefix = if bytes[at..].starts_with(&[0, 0, 0, 1]) {
            4
        } else if bytes[at..].starts_with(&[0, 0, 1]) {
            3
        } else {
            at += 1;
            continue;
        };
        starts.push((at, prefix));
        at += prefix;
    }
    for (i, &(start, prefix)) in starts.iter().enumerate() {
        let end = starts.get(i + 1).map_or(bytes.len(), |v| v.0);
        if bytes[start + prefix] & 31 != 9 {
            out.extend(&bytes[start..end]);
        }
    }
    out
}
#[test]
fn annex_b_assembly_survives_every_pes_split_including_start_codes_and_slice_data() {
    let bytes = [FIRST, SECOND].concat();
    for split in 0..=bytes.len() {
        let mut a = Assembler::default();
        a.push(packet(&bytes[..split], 0, None)).unwrap();
        a.push(packet(&bytes[split..], split as u64, None)).unwrap();
        let units = collect(a);
        assert_eq!(units.len(), 2, "split {split}");
        assert_eq!(units[0].bytes, FIRST);
        assert_eq!(units[1].bytes, SECOND);
        assert_eq!((units[0].info.width, units[0].info.height), (80, 64));
        assert_eq!(
            (
                units[0].info.visible_width(),
                units[0].info.visible_height()
            ),
            (66, 50)
        );
    }
}
#[test]
fn a_pes_stamp_after_an_old_nal_start_belongs_only_to_the_first_new_au() {
    let split = FIRST.len() - 50;
    let mut a = Assembler::default();
    a.push(packet(&FIRST[..split], 0, None)).unwrap();
    a.push(packet(
        &[&FIRST[split..], SECOND, SECOND].concat(),
        split as u64,
        Some(12345),
    ))
    .unwrap();
    let units = collect(a);
    assert_eq!(units.len(), 3);
    assert_eq!(
        units.iter().map(|u| u.pts).collect::<Vec<_>>(),
        [None, Some(12345), None]
    );
}
#[test]
fn no_aud_primary_picture_fields_split_aus_and_multiple_slices_stay_together() {
    let first = no_aud(FIRST);
    let second = no_aud(SECOND);
    let mut a = Assembler::default();
    a.push(packet(&[&first[..], &second[..]].concat(), 0, None))
        .unwrap();
    let units = collect(a);
    assert_eq!(units.len(), 2);
    assert_eq!(units[0].bytes, first);
    assert_eq!(units[1].bytes, second);
    // Repeating the complete VCL NAL represents a second slice header for the
    // same primary picture. This assembler only needs header identity, not pixels.
    let slice = first
        .windows(4)
        .position(|w| w[..3] == [0, 0, 1] && w[3] & 31 == 5)
        .unwrap();
    let mut a = Assembler::default();
    a.push(packet(
        &[&first[..], &first[slice..], &second[..]].concat(),
        0,
        None,
    ))
    .unwrap();
    let units = collect(a);
    assert_eq!(units.len(), 2);
    assert_eq!(units[0].bytes.len(), first.len() + first.len() - slice);
}
#[test]
fn malformed_append_and_capacity_errors_leave_previous_au_and_ownership_intact() {
    let mut a = Assembler::default();
    a.push(packet(FIRST, 17, Some(7))).unwrap();
    let bytes = a.buffered_bytes();
    let release = a.release_before();
    assert!(matches!(
        a.push(packet(&[0, 0, 1, 0xff, 1, 0, 0, 1, 9, 0x10], 999, None)),
        Err(AvcError::Invalid(_))
    ));
    assert_eq!(a.buffered_bytes(), bytes);
    assert_eq!(a.release_before(), release);
    assert_eq!(
        a.push(packet(&vec![0; 4 * 1024 * 1024 + 1], 999, None)),
        Err(AvcError::Capacity)
    );
    a.push(packet(SECOND, 9000, None)).unwrap();
    let units = collect(a);
    assert_eq!(units.len(), 2);
    assert_eq!(units[0].bytes, FIRST);
    assert_eq!(units[0].pts, Some(7));
}
#[test]
fn reset_discards_pending_units_but_keeps_parameter_sets_for_following_pictures() {
    let mut a = Assembler::default();
    a.push(packet(FIRST, 0, None)).unwrap();
    a.finish().unwrap();
    assert!(a.pop().is_some());
    a.reset();
    assert_eq!(a.buffered_bytes(), 0);
    assert_eq!(a.release_before(), None);
    a.push(packet(&no_aud(SECOND), 9000, None)).unwrap();
    let units = collect(a);
    assert_eq!(units.len(), 1);
    assert_eq!(units[0].info.visible_width(), 66);
}

#[test]
fn an_escape_before_a_byte_above_three_is_still_an_escape() {
    // Soulcalibur: Broken Destiny's movies carry 00 00 03 04 inside a slice; the SPS still parses.
    let mut a = Assembler::default();
    let mut au = FIRST.to_vec();
    let slice = au.windows(4).rposition(|w| w[..3] == [0, 0, 1] && w[3] & 31 == 5).unwrap();
    au.splice(slice + 10..slice + 10, [0, 0, 3, 4]);
    a.push(packet(&au, 0, Some(0))).unwrap();
    a.finish().unwrap();
    assert_eq!(a.pop().unwrap().bytes, au);
}

#[test]
fn a_stream_in_display_order_is_low_delay_and_a_reordering_one_is_not() {
    // Main profile, level 3.0, SPS 0, POC type 2, one reference frame, 80×64, no cropping, no VUI.
    let display_order = [0, 0, 0, 1, 0x67, 77, 0x40, 30, 0xda, 0x14, 0x99];
    assert_eq!(psp::mpeg::avc::sps_low_delay(&display_order), Some(true));
    let info = psp::mpeg::avc::sps_info(&display_order).unwrap();
    assert_eq!((info.width, info.height), (80, 64));
    assert_eq!(psp::mpeg::avc::sps_low_delay(FIRST), Some(false), "the fixture reorders B-frames");
    assert_eq!(psp::mpeg::avc::sps_low_delay(SECOND), None, "no SPS in the second unit");
}
