mod common;
use common::*;
use psp::mpeg::{
    MpegCall,
    demux::{Demux, DemuxError},
};
#[test]
fn configured_ring_admits_its_2048_real_pes_records_and_keeps_the_checked_ceiling() {
    let mut d = Demux::for_ring(2048).unwrap();
    let packet = pes(0xe0, b"real payload", None, None);
    d.push(&packet.repeat(2048)).unwrap();
    assert_eq!(d.queued_packets(), 2048);
    assert_eq!(d.buffered_bytes(), 2048 * 12);
    let before = d.clone();
    assert_eq!(d.push(&packet), Err(DemuxError::Capacity));
    assert_eq!(d, before);
    for _ in 0..2048 {
        assert_eq!(d.take(0xe0).unwrap().payload, b"real payload");
    }
    assert_eq!(d.buffered_bytes(), 0);
    d.push(&packet).unwrap();
    assert!(Demux::for_ring(0).is_none());
    assert!(Demux::for_ring(4097).is_none());
    assert!(Demux::for_ring(u32::MAX).is_none());
}
#[test]
fn large_ring_byte_budget_exceeds_four_mib_but_still_rolls_back_on_full_budget() {
    let mut d = Demux::for_ring(4096).unwrap();
    let packet = pes(0xe0, &vec![0x55; 60000], None, None);
    d.push(&packet.repeat(80)).unwrap();
    assert_eq!(d.queued_packets(), 80);
    assert_eq!(d.buffered_bytes(), 4_800_000);
    let before = d.clone();
    assert_eq!(d.push(&vec![0; 8 * 1024 * 1024]), Err(DemuxError::Capacity));
    assert_eq!(d, before);
    for _ in 0..80 {
        assert_eq!(d.take(0xe0).unwrap().payload, vec![0x55; 60000]);
    }
}
#[test]
fn malformed_later_packet_and_reset_cannot_remove_configured_bounds_or_partially_commit() {
    let packet = pes(0xe0, b"x", None, None);
    let mut d = Demux::for_ring(1536).unwrap();
    d.push(&packet).unwrap();
    let before = d.clone();
    let malformed = [packet.as_slice(), &[0, 0, 1, 0xe0, 0, 4, 0x40, 0, 0, 0]].concat();
    assert!(d.push(&malformed).is_err());
    assert_eq!(d, before);
    d.reset_at(4096);
    assert_eq!(d.queued_packets(), 0);
    d.push(&packet.repeat(1536)).unwrap();
    let before = d.clone();
    assert_eq!(d.push(&packet), Err(DemuxError::Capacity));
    assert_eq!(d, before);
}
#[test]
fn public_mpeg_callback_can_prefill_a_legal_large_ring_then_flush_returns_real_ownership() {
    let (mut m, mut mem) = setup(1536);
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    let packet = padded(pes(0xe0, b"actual PES bytes", None, None), 2048);
    let ps = packet.repeat(1536);
    let cb = action(invoke(&mut m, &mut mem, 0xb240a59e, &[RING, 1536, 1536], 1).unwrap());
    assert_eq!(cb.args[1], 1536);
    mem.load(cb.args[0], &ps).unwrap();
    assert!(matches!(
        m.complete_callback(cb.token, 1, 1536, &mut mem).unwrap(),
        MpegCall::Return { value: 1536 }
    ));
    assert_eq!(m.stats().pes_parsed, 1536);
    assert_eq!(call(&mut m, &mut mem, 0xb5f6dc87, &[RING]), 0);
    assert_eq!(call(&mut m, &mut mem, 0x500f0429, &[HANDLE, stream]), 0);
    assert_eq!(call(&mut m, &mut mem, 0xb5f6dc87, &[RING]), 1536);
    assert_eq!(m.stats().buffered_bytes, 0);
}
#[test]
fn malformed_large_callback_does_not_commit_some_packets_or_change_guest_ring_words() {
    let (mut m, mut mem) = setup(1536);
    let cb = action(invoke(&mut m, &mut mem, 0xb240a59e, &[RING, 1536, 1536], 1).unwrap());
    let packet = padded(pes(0xe0, b"actual PES bytes", None, None), 2048);
    let mut ps = packet.repeat(1536);
    ps[(1535 * 2048) + 6] = 0x40;
    mem.load(cb.args[0], &ps).unwrap();
    let words = mem.read_copy(RING, 48).unwrap();
    let stats = m.stats();
    assert!(m.complete_callback(cb.token, 1, 1536, &mut mem).is_err());
    assert_eq!(mem.read_copy(RING, 48).unwrap(), words);
    assert_eq!(m.stats(), stats);
}
