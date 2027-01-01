mod common;
use common::*;
use psp::Memory;
use psp::mpeg::decoder::*;
use psp::mpeg::{Au, Mpeg, MpegCall};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
const FIRST: &[u8] = include_bytes!("fixtures/mpeg/au-0.bin");
const SECOND: &[u8] = include_bytes!("fixtures/mpeg/au-1.bin");
const HOLDER: u32 = 0x0898_0000;
const STATUS: u32 = HOLDER + 4;
const OUTPUT: u32 = 0x0900_0000;

fn put(m: &mut Mpeg, mem: &mut Memory, bytes: Vec<u8>) -> u32 {
    let count = (bytes.len() + 6).div_ceil(2048);
    let bytes = padded(bytes, count * 2048);
    let cb = action(invoke(m, mem, 0xb240a59e, &[RING, count as u32, count as u32], 1).unwrap());
    mem.load(cb.args[0], &bytes).unwrap();
    assert!(
        matches!(m.complete_callback(cb.token,1,count as i32,mem).unwrap(),MpegCall::Return{value} if value==count as u32)
    );
    count as u32
}
fn prepared() -> (Mpeg, Memory, u32) {
    let (mut m, mut mem) = setup(8);
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    assert_eq!(call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]), 1);
    call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]);
    // The first complete picture ends while the next PES-owned NAL is partial.
    let first = pes(0xe0, &[FIRST, &SECOND[..20]].concat(), Some(1000), None);
    let second = pes(0xe0, &[&SECOND[20..], SECOND].concat(), None, None);
    let all = [first, second].concat();
    let packets = (all.len() + 6).div_ceil(2048) as u32;
    let mut header = b"PSMF0012".to_vec();
    header.extend(2048u32.to_be_bytes());
    header.extend((packets * 2048).to_be_bytes());
    mem.load(SOURCE, &header).unwrap();
    call(&mut m, &mut mem, 0x21ff80e4, &[HANDLE, SOURCE, STATUS]);
    put(&mut m, &mut mem, all);
    assert_eq!(
        call(&mut m, &mut mem, 0xfe246728, &[HANDLE, stream, AU, 0]),
        0
    );
    assert_eq!(Au::read(&mem, AU).unwrap().size as usize, FIRST.len());
    (m, mem, stream)
}

#[derive(Debug)]
struct Factory(Arc<AtomicUsize>, bool);
#[derive(Debug)]
struct DecoderMock(Arc<AtomicUsize>, bool);
impl DecoderFactory for Factory {
    fn capabilities(&self) -> CodecCapabilities {
        CodecCapabilities {
            h264: true,
            atrac3: false,
            atrac3_plus: false,
        }
    }
    fn open(&mut self, _: DecoderConfig) -> Result<Box<dyn Decoder>, DecoderError> {
        Ok(Box::new(DecoderMock(self.0.clone(), self.1)))
    }
}
impl Decoder for DecoderMock {
    fn submit(&mut self, au: EncodedAu<'_>) -> Result<SubmitStatus, DecoderError> {
        assert_eq!(au.bytes, FIRST);
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(SubmitStatus::Accepted)
    }
    fn receive(&mut self) -> Result<Receive, DecoderError> {
        if self.1 && self.0.load(Ordering::SeqCst) != 0 {
            Err(DecoderError::Failure(
                "authored accepted-input failure".into(),
            ))
        } else {
            Ok(Receive::NeedInput)
        }
    }
    fn begin_drain(&mut self) -> Result<(), DecoderError> {
        Ok(())
    }
    fn reset(&mut self) -> Result<(), DecoderError> {
        self.1 = false;
        Ok(())
    }
}

#[test]
fn codec_flush_preserves_the_pending_nal_and_prepared_unsubmitted_au() {
    let (mut m, mut mem, stream) = prepared();
    let first = Au::read(&mem, AU).unwrap();
    let before = m.stats();
    assert_eq!(call(&mut m, &mut mem, 0x4571cc64, &[HANDLE]), 0);
    assert_eq!(Au::read(&mem, AU).unwrap(), first);
    assert_eq!(m.stats().buffered_bytes, before.buffered_bytes);
    let submitted = Arc::new(AtomicUsize::new(0));
    m.attach_decoder(Box::new(Factory(submitted.clone(), false)));
    mem.write_u32(HOLDER, OUTPUT).unwrap();
    assert_eq!(
        call(
            &mut m,
            &mut mem,
            0x0e3c2e9d,
            &[HANDLE, AU, 80, HOLDER, STATUS]
        ),
        0
    );
    assert_eq!(submitted.load(Ordering::SeqCst), 1);
    assert_eq!(mem.read_u32(STATUS).unwrap(), 0);
    assert_eq!(m.stats().frames_written, 0);
    assert_eq!(
        call(&mut m, &mut mem, 0xfe246728, &[HANDLE, stream, AU, 0]),
        0
    );
    assert_eq!(Au::read(&mem, AU).unwrap().size as usize, SECOND.len());
}

#[test]
fn flush_all_accepts_a_later_continuation_pes_only_after_a_complete_new_boundary() {
    let (mut m, mut mem) = setup(8);
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]);
    call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]);
    let first = pes(0xe0, &[FIRST, &SECOND[..20]].concat(), Some(111), None);
    let second = pes(
        0xe0,
        &[&SECOND[20..], SECOND, SECOND].concat(),
        Some(222),
        None,
    );
    let total = ((first.len() + 6).div_ceil(2048) + (second.len() + 6).div_ceil(2048)) * 2048;
    let mut header = b"PSMF0012".to_vec();
    header.extend(2048u32.to_be_bytes());
    header.extend((total as u32).to_be_bytes());
    mem.load(SOURCE, &header).unwrap();
    call(&mut m, &mut mem, 0x21ff80e4, &[HANDLE, SOURCE, STATUS]);
    put(&mut m, &mut mem, first);
    assert_eq!(
        call(&mut m, &mut mem, 0xfe246728, &[HANDLE, stream, AU, 0]),
        0
    );
    let old = Au::read(&mem, AU).unwrap();
    assert_eq!(call(&mut m, &mut mem, 0x707b7629, &[HANDLE]), 0);
    assert_eq!(
        call(&mut m, &mut mem, 0xfe246728, &[HANDLE, stream, AU, 0]),
        0x80618001
    );
    assert_eq!(
        Au::read(&mem, AU).unwrap(),
        old,
        "starvation must not zero a caller AU"
    );
    assert_eq!(call(&mut m, &mut mem, 0xb5f6dc87, &[RING]), 8);
    put(&mut m, &mut mem, second);
    assert_eq!(
        call(&mut m, &mut mem, 0xfe246728, &[HANDLE, stream, AU, 0]),
        0
    );
    let fresh = Au::read(&mem, AU).unwrap();
    assert_eq!(fresh.size as usize, SECOND.len());
    assert_eq!(fresh.pts, Some(222));
    assert_eq!(m.stats().aus_extracted, 2);
    assert_eq!(m.stats().aus_submitted, 0);
    assert_eq!(m.stats().frames_written, 0);
}

#[test]
fn flush_before_the_first_get_au_also_declares_transport_discontinuity() {
    let (mut m, mut mem) = setup(8);
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]);
    call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]);
    assert_eq!(call(&mut m, &mut mem, 0x707b7629, &[HANDLE]), 0);
    let bytes = pes(
        0xe0,
        &[b"incomplete old payload".as_slice(), FIRST, SECOND].concat(),
        Some(333),
        None,
    );
    let total = (bytes.len() + 6).div_ceil(2048) * 2048;
    let mut header = b"PSMF0012".to_vec();
    header.extend(2048u32.to_be_bytes());
    header.extend((total as u32).to_be_bytes());
    mem.load(SOURCE, &header).unwrap();
    call(&mut m, &mut mem, 0x21ff80e4, &[HANDLE, SOURCE, STATUS]);
    put(&mut m, &mut mem, bytes);
    assert_eq!(
        call(&mut m, &mut mem, 0xfe246728, &[HANDLE, stream, AU, 0]),
        0
    );
    assert_eq!(Au::read(&mem, AU).unwrap().size as usize, FIRST.len());
    assert_eq!(Au::read(&mem, AU).unwrap().pts, Some(333));
}

#[test]
fn accepted_failed_input_is_retired_without_zeroing_or_silently_replaying_the_guest_au() {
    let (mut m, mut mem, stream) = prepared();
    let submitted = Arc::new(AtomicUsize::new(0));
    m.attach_decoder(Box::new(Factory(submitted.clone(), true)));
    mem.write_u32(HOLDER, OUTPUT).unwrap();
    let before = Au::read(&mem, AU).unwrap();
    assert!(matches!(
        invoke(
            &mut m,
            &mut mem,
            0x0e3c2e9d,
            &[HANDLE, AU, 80, HOLDER, STATUS],
            1
        ),
        Err(psp::mpeg::MpegError::Decoder(_))
    ));
    assert_eq!(submitted.load(Ordering::SeqCst), 1);
    assert_eq!(Au::read(&mem, AU).unwrap(), before);
    assert_eq!(call(&mut m, &mut mem, 0x4571cc64, &[HANDLE]), 0);
    assert_eq!(Au::read(&mem, AU).unwrap(), before);
    assert_eq!(
        call(
            &mut m,
            &mut mem,
            0x0e3c2e9d,
            &[HANDLE, AU, 80, HOLDER, STATUS]
        ),
        0x806101fe
    );
    assert_eq!(
        submitted.load(Ordering::SeqCst),
        1,
        "accepted bytes must not be replayed after a failure"
    );
    assert_eq!(
        call(&mut m, &mut mem, 0xfe246728, &[HANDLE, stream, AU, 0]),
        0
    );
    assert_eq!(Au::read(&mem, AU).unwrap().size as usize, SECOND.len());
}

#[test]
fn flushing_one_channel_does_not_enable_junk_prefix_recovery_on_another_channel() {
    let (mut m, mut mem) = setup(8);
    let video0 = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    let video1 = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 1]);
    call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]);
    call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]);
    assert_eq!(call(&mut m, &mut mem, 0x500f0429, &[HANDLE, video0]), 0);
    put(
        &mut m,
        &mut mem,
        pes(
            0xe1,
            &[b"bad new stream prefix".as_slice(), FIRST, SECOND].concat(),
            None,
            None,
        ),
    );
    assert!(matches!(
        invoke(&mut m, &mut mem, 0xfe246728, &[HANDLE, video1, AU, 0], 1),
        Err(psp::mpeg::MpegError::Avc(
            psp::mpeg::avc::AvcError::Invalid("bytes before Annex B")
        ))
    ));
}

fn new_registration_is_strict_after_flush(created_assembler: bool) {
    let (mut m, mut mem, old) = if created_assembler {
        prepared()
    } else {
        let (mut m, mut mem) = setup(8);
        let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
        call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]);
        call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]);
        (m, mem, stream)
    };
    assert_eq!(call(&mut m, &mut mem, 0x707b7629, &[HANDLE]), 0);
    assert_eq!(call(&mut m, &mut mem, 0x591a4aa2, &[HANDLE, old]), 0);
    let fresh = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    assert_eq!(fresh, old); // Firmware handles are context/channel addresses.
    put(
        &mut m,
        &mut mem,
        pes(
            0xe0,
            &[b"junk on a NEW registration".as_slice(), FIRST, SECOND].concat(),
            None,
            None,
        ),
    );
    let before = mem.read_copy(AU, 24).unwrap();
    assert!(matches!(
        invoke(&mut m, &mut mem, 0xfe246728, &[HANDLE, fresh, AU, 0], 1),
        Err(psp::mpeg::MpegError::Avc(
            psp::mpeg::avc::AvcError::Invalid("bytes before Annex B")
        ))
    ));
    assert_eq!(mem.read_copy(AU, 24).unwrap(), before);
}
#[test]
fn new_registration_after_flush_before_any_get_au_is_strict_again() {
    new_registration_is_strict_after_flush(false);
}
#[test]
fn new_registration_after_flushing_an_existing_assembler_is_strict_again() {
    new_registration_is_strict_after_flush(true);
}
#[test]
fn duplicate_registration_does_not_consume_the_existing_streams_pending_flush() {
    let (mut m, mut mem) = setup(8);
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]);
    call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]);
    assert_eq!(call(&mut m, &mut mem, 0x707b7629, &[HANDLE]), 0);
    assert_eq!(
        call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]),
        0x80618005
    );
    put(
        &mut m,
        &mut mem,
        pes(
            0xe0,
            &[b"old NAL tail".as_slice(), FIRST, SECOND].concat(),
            None,
            None,
        ),
    );
    assert_eq!(
        call(&mut m, &mut mem, 0xfe246728, &[HANDLE, stream, AU, 0]),
        0
    );
    assert_eq!(Au::read(&mem, AU).unwrap().size as usize, FIRST.len());
}
