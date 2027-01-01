use psp::mpeg::atrac::{Assembler, AtracError, Config};
use psp::mpeg::demux::PesPacket;
fn frame(value: u8) -> Vec<u8> {
    let mut b = vec![0x0f, 0xd0, 0x28, 0x2e, 0, 0, 0, 0];
    b.resize(384, value);
    b
}
fn packet(data: &[u8], remaining: u16, at: u64, pts: Option<i64>) -> PesPacket {
    let mut b = vec![0, 0];
    b.extend(remaining.to_be_bytes());
    b.extend(data);
    PesPacket {
        stream_id: 0xbd,
        payload: b,
        pts,
        dts: None,
        source_start: at,
        source_end: at + data.len() as u64 + 20,
    }
}
#[test]
fn real_format_config_and_continuation_survive_every_split_including_the_sound_header() {
    let bytes = [frame(7), frame(19)].concat();
    for split in 0..bytes.len() {
        let mut a = Assembler::default();
        a.push(packet(&bytes[..split], 0, 10, Some(90)), 0).unwrap();
        let remaining = if split % 384 == 0 {
            0
        } else {
            384 - split % 384
        };
        a.push(packet(&bytes[split..], remaining as u16, 900, Some(180)), 0)
            .unwrap();
        a.finish().unwrap();
        let first = a.pop().unwrap();
        let second = a.pop().unwrap();
        assert_eq!(first.framed, frame(7));
        assert_eq!(second.framed, frame(19));
        assert_eq!(
            first.config,
            Config {
                sample_rate: 44100,
                channels: 2,
                block_align: 376,
                word: 0x282e
            }
        );
        assert_eq!(
            first.config.extradata(),
            [1, 0, 0x28, 0x2e, 0, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(first.raw(), [7; 376]);
        assert_eq!(first.pts, Some(if split == 0 { 180 } else { 90 }));
        assert_eq!(
            second.pts,
            if split != 0 && split <= 384 {
                Some(180)
            } else {
                None
            },
            "split {split}"
        );
        assert!(a.pop().is_none());
        assert_eq!(a.release_before(), None);
    }
}
#[test]
fn many_frames_in_one_pes_keep_only_the_first_pts_and_hold_ownership_until_consumed() {
    let mut a = Assembler::default();
    a.push(
        packet(&[frame(1), frame(2), frame(3)].concat(), 0, 100, Some(75)),
        0,
    )
    .unwrap();
    assert_eq!(a.buffered_bytes(), 3 * 384);
    for stamp in [Some(75), None, None] {
        assert_eq!(a.release_before(), Some(100));
        assert_eq!(a.pop().unwrap().pts, stamp);
    }
    assert_eq!(a.release_before(), None);
}
#[test]
fn seek_discards_only_declared_unavailable_previous_frame_tail() {
    let mut a = Assembler::default();
    let data = [vec![0xe4; 77], frame(3)].concat();
    a.push(packet(&data, 77, 500, Some(800)), 0).unwrap();
    let unit = a.pop().unwrap();
    assert_eq!(unit.framed, frame(3));
    assert_eq!(unit.pts, Some(800));
    assert!(a.pop().is_none());
    a.finish().unwrap();
}
#[test]
fn malformed_counters_header_end_and_capacity_are_atomic() {
    let mut a = Assembler::default();
    a.push(packet(&frame(7)[..3], 0, 10, Some(9)), 0).unwrap();
    let bytes = a.buffered_bytes();
    assert!(matches!(
        a.push(packet(&frame(7)[3..], 380, 900, None), 0),
        Err(AtracError::Invalid(_))
    ));
    assert_eq!(a.buffered_bytes(), bytes);
    a.push(packet(&frame(7)[3..], 381, 900, None), 0).unwrap();
    assert_eq!(a.pop().unwrap().framed, frame(7));
    let mut invalid = frame(8);
    invalid[0] = 0xff;
    assert!(a.push(packet(&invalid, 0, 2000, None), 0).is_err());
    assert_eq!(a.buffered_bytes(), 0);
    assert!(a.push(packet(&frame(8).repeat(33), 0, 3000, None), 0) == Err(AtracError::Capacity));
    assert_eq!(a.buffered_bytes(), 0);
    a.push(packet(&[], 0xffff, 4000, None), 0).unwrap();
    assert!(a.ended());
    a.reset();
    assert!(!a.ended());
}
#[test]
fn truncated_frames_and_unsupported_configs_never_become_audio_aus() {
    let mut a = Assembler::default();
    a.push(packet(&frame(1)[..100], 0, 0, None), 0).unwrap();
    assert!(a.finish().is_err());
    assert!(!a.has_ready());
    assert!(Config::from_header(&[0x0f, 0xd0, 0, 0, 0, 0, 0, 0]).is_err());
    assert!(matches!(
        Config::from_header(&[0x0f, 0xd0, 0x3c, 0x2e, 0, 0, 0, 0]),
        Err(AtracError::Unsupported(_))
    ));
}

#[test]
fn the_end_marker_after_an_incomplete_frame_drops_it_and_ends_the_segment() {
    let mut a = Assembler::default();
    a.push(packet(&[frame(1), frame(2)[..100].to_vec()].concat(), 0, 0, Some(9)), 0).unwrap();
    assert_eq!(a.pop().unwrap().framed, frame(1));
    a.push(packet(&[], 0xffff, 2000, None), 0).unwrap();
    assert!(a.ended());
    assert!(a.pop().is_none(), "the incomplete frame is no unit");
    assert_eq!(a.buffered_bytes(), 0);
    // Audio after the marker is a new run of frames (Silent Hill: Origins' opening movie).
    a.push(packet(&frame(3), 0, 3000, Some(19)), 0).unwrap();
    assert!(!a.ended());
    assert_eq!(a.pop().unwrap().framed, frame(3));
}
