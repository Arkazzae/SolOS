use psp::mpeg::avc::{Assembler, AvcError};
use psp::mpeg::demux::PesPacket;
const FIRST: &[u8] = include_bytes!("fixtures/mpeg/au-0.bin");
const SECOND: &[u8] = include_bytes!("fixtures/mpeg/au-1.bin");
fn packet(bytes: &[u8], start: u64, pts: Option<i64>) -> PesPacket {
    PesPacket {
        stream_id: 0xe0,
        payload: bytes.into(),
        pts,
        dts: None,
        source_start: start,
        source_end: start + bytes.len() as u64,
    }
}
fn trained() -> Assembler {
    let mut a = Assembler::default();
    a.push(packet(FIRST, 0, None)).unwrap();
    a.finish().unwrap();
    assert_eq!(a.pop().unwrap().bytes, FIRST);
    a.reset();
    a
}

#[test]
fn explicit_discontinuity_recovers_a_real_au_after_an_old_tail_at_every_prefix_split() {
    let bytes = [b"old incomplete NAL tail".as_slice(), SECOND, SECOND].concat();
    for split in 0..=bytes.len() {
        let mut a = trained();
        a.push(packet(&bytes[..split], 1000, None)).unwrap();
        a.push(packet(&bytes[split..], 1000 + split as u64, None))
            .unwrap();
        a.finish().unwrap();
        let unit = a.pop().unwrap();
        assert_eq!(unit.bytes, SECOND, "split {split}");
        assert_eq!(unit.pts, None);
        assert_eq!(a.pop().unwrap().bytes, SECOND);
        assert!(a.pop().is_none());
    }
}

#[test]
fn a_stamp_on_a_discarded_pes_does_not_migrate_but_same_pes_new_au_keeps_its_stamp() {
    let mut a = trained();
    a.push(packet(b"old tail without any start", 1000, Some(111)))
        .unwrap();
    a.push(packet(&[SECOND, SECOND].concat(), 2000, None))
        .unwrap();
    a.finish().unwrap();
    assert_eq!(a.pop().unwrap().pts, None);
    assert_eq!(a.pop().unwrap().pts, None);
    let mut a = trained();
    a.push(packet(
        &[b"old tail".as_slice(), SECOND, SECOND].concat(),
        1000,
        Some(222),
    ))
    .unwrap();
    a.finish().unwrap();
    assert_eq!(a.pop().unwrap().pts, Some(222));
    assert_eq!(a.pop().unwrap().pts, None);
}

#[test]
fn fresh_stream_junk_and_corrupted_nal_after_reset_remain_real_errors() {
    let mut strict = Assembler::default();
    assert!(matches!(
        strict.push(packet(&[b"junk".as_slice(), FIRST].concat(), 0, None)),
        Err(AvcError::Invalid("bytes before Annex B"))
    ));
    assert_eq!(strict.buffered_bytes(), 0);
    let mut a = trained();
    assert!(matches!(
        a.push(packet(&[0, 0, 1, 0x89, 0, 0, 0, 1, 9, 0x30], 1000, None)),
        Err(AvcError::Invalid("forbidden NAL bit"))
    ));
    assert_eq!(a.buffered_bytes(), 0);
}

#[test]
fn incomplete_tail_is_bounded_releases_old_ownership_and_never_becomes_an_au() {
    let mut a = trained();
    for n in 0..5000 {
        a.push(packet(b"discardable tail", 1000 + n * 16, Some(n as i64)))
            .unwrap();
        assert!(a.buffered_bytes() <= 3);
        assert!(!a.has_ready());
        assert!(a.release_before().unwrap() >= 1000 + n * 16);
    }
    a.finish().unwrap();
    assert_eq!(a.buffered_bytes(), 0);
    assert_eq!(a.release_before(), None);
    assert!(a.pop().is_none());
}

#[test]
fn a_nonprimary_slice_after_seek_is_skipped_until_the_next_real_primary_slice() {
    let mut a = trained();
    // first_mb=1 (UE 010), slice_type=0 (UE 1), PPS0 (UE1). It is an
    // intentionally incomplete old picture, not an AU or decoded placeholder.
    let fragment = [0, 0, 1, 0x41, 0b0101_1000];
    a.push(packet(
        &[fragment.as_slice(), SECOND, SECOND].concat(),
        1000,
        None,
    ))
    .unwrap();
    a.finish().unwrap();
    assert_eq!(a.pop().unwrap().bytes, SECOND);
    assert_eq!(a.pop().unwrap().bytes, SECOND);
    assert!(a.pop().is_none());
}
