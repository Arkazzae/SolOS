mod common;
use common::{padded, pes};
use psp::mpeg::demux::{Demux, DemuxError};

#[test]
fn mpeg_pes_parser_preserves_private_payload_and_sparse_pts_dts_at_every_split() {
    let mut bytes = vec![0, 0, 1, 0xba, 0x44, 0, 4, 0, 4, 1, 0, 0, 3, 0xf8];
    bytes.extend(pes(
        0xe0,
        b"\0\0\0\x01\x09\x10\0\0\x01\x65avc bytes",
        Some(90000),
        Some(86997),
    ));
    bytes.extend(pes(
        0xbd,
        b"private stream audio framing preserved",
        None,
        None,
    ));
    bytes.extend_from_slice(&[0, 0, 1, 0xb9]);
    for split in 0..=bytes.len() {
        let mut demux = Demux::new();
        demux.push(&bytes[..split]).unwrap();
        demux.push(&bytes[split..]).unwrap();
        assert!(demux.ended());
        let video = demux.take(0xe0).unwrap();
        assert_eq!((video.pts, video.dts), (Some(90000), Some(86997)));
        assert!(video.payload.ends_with(b"avc bytes"));
        let audio = demux.take(0xbd).unwrap();
        assert_eq!(audio.payload, b"private stream audio framing preserved");
        assert_eq!((audio.pts, audio.dts), (None, None));
        assert_eq!(demux.release_before(), bytes.len() as u64);
    }
}

#[test]
fn malformed_later_packet_does_not_partially_commit_an_earlier_valid_pes() {
    let first = pes(0xe0, b"valid", Some(4), None);
    let mut invalid = pes(0xe1, b"bad timestamp", Some(8), None);
    invalid[11] &= !1;
    let mut demux = Demux::new();
    let before = demux.clone();
    assert!(matches!(
        demux.push(&[first, invalid].concat()),
        Err(DemuxError::Invalid(_))
    ));
    assert_eq!(demux, before);
    assert!(matches!(demux.push(&[0; 32]), Err(DemuxError::Invalid(_))));
    assert_eq!(demux, before);
}

#[test]
fn bounded_queues_and_unsupported_transport_leave_existing_data_unchanged() {
    let mut demux = Demux::new();
    demux.push(&pes(0xe0, b"held", None, None)).unwrap();
    let before = demux.clone();
    assert_eq!(
        demux.push(&vec![0; 4 * 1024 * 1024]),
        Err(DemuxError::Capacity)
    );
    assert_eq!(demux, before);
    assert!(matches!(
        demux.push(&[0, 0, 1, 0xe0, 0, 0, 0x80, 0, 0]),
        Err(DemuxError::Unsupported(_))
    ));
    assert_eq!(demux, before);
    let mut bounded = Demux::new();
    bounded
        .push(&pes(0xe0, b"x", None, None).repeat(1024))
        .unwrap();
    let before = bounded.clone();
    assert_eq!(
        bounded.push(&pes(0xe0, b"x", None, None)),
        Err(DemuxError::Capacity)
    );
    assert_eq!(bounded, before);
}

#[test]
fn interleaved_pes_ownership_does_not_release_another_streams_ring_bytes() {
    let mut demux = Demux::new();
    let bytes = padded(
        [pes(0xe0, b"v", None, None), pes(0xbd, b"a", None, None)].concat(),
        2048,
    );
    demux.push(&bytes).unwrap();
    demux.take(0xe0).unwrap();
    assert!(demux.release_before() < 2048);
    demux.flush_stream(0xbd);
    assert_eq!(demux.release_before(), 2048);
}

#[test]
fn invalid_pack_markers_and_scrambled_pes_are_explicit_atomic_errors() {
    let mut demux = Demux::new();
    let pack = [0, 0, 1, 0xba, 0x44, 0, 4, 0, 4, 1, 0, 0, 3, 0xf8];
    for offset in [4, 6, 8, 9, 12, 13] {
        let mut bad = pack;
        bad[offset] = 0;
        assert!(demux.push(&bad).is_err());
        assert_eq!(demux, Demux::new());
    }
    let mut scrambled = pes(0xe0, b"encrypted is not decoded", None, None);
    scrambled[6] |= 0x10;
    assert!(matches!(
        demux.push(&scrambled),
        Err(DemuxError::Unsupported(_))
    ));
    assert_eq!(demux, Demux::new());
}
