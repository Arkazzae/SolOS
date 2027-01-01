mod common;
use common::*;
use psp::Memory;
use psp::mpeg::{Au, Mpeg, MpegCall, MpegError, decoder::*};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
const ES: u32 = 0x08990000;
const PCM: u32 = 0x089a0000;
const ATTR: u32 = AU + 64;
#[derive(Debug, Default)]
struct Counts {
    open: u32,
    submit: u32,
    reset: u32,
    drain: u32,
}
#[derive(Debug)]
struct Factory {
    counts: Arc<Mutex<Counts>>,
    fail: bool,
}
impl DecoderFactory for Factory {
    fn capabilities(&self) -> CodecCapabilities {
        CodecCapabilities {
            h264: false,
            atrac3: false,
            atrac3_plus: true,
        }
    }
    fn open(&mut self, c: DecoderConfig) -> Result<Box<dyn Decoder>, DecoderError> {
        assert_eq!(
            (c.codec, c.channels, c.sample_rate, c.block_align),
            (Codec::Atrac3Plus, Some(2), Some(44100), Some(376))
        );
        assert_eq!(c.extradata, [1, 0, 0x28, 0x2e, 0, 0, 0, 0, 0, 0, 0, 0]);
        self.counts.lock().unwrap().open += 1;
        Ok(Box::new(Mock {
            counts: self.counts.clone(),
            fail: self.fail,
            phase: 0,
            queue: VecDeque::new(),
            drain: false,
        }))
    }
}
#[derive(Debug)]
struct Mock {
    counts: Arc<Mutex<Counts>>,
    fail: bool,
    phase: i16,
    queue: VecDeque<AudioFrame>,
    drain: bool,
}
impl Decoder for Mock {
    fn submit(&mut self, au: EncodedAu<'_>) -> Result<SubmitStatus, DecoderError> {
        assert_eq!(au.bytes.len(), 376);
        self.counts.lock().unwrap().submit += 1;
        self.phase += 100;
        self.queue.push_back(AudioFrame {
            samples: vec![self.phase; 4096],
            channels: 2,
            sample_rate: 44100,
            pts: au.pts,
        });
        Ok(SubmitStatus::Accepted)
    }
    fn receive(&mut self) -> Result<Receive, DecoderError> {
        if self.fail && !self.queue.is_empty() {
            return Err(DecoderError::InvalidData(
                "authored accepted-input failure".into(),
            ));
        }
        if let Some(frame) = self.queue.pop_front() {
            Ok(Receive::Audio(frame))
        } else {
            Ok(if self.drain {
                Receive::Drained
            } else {
                Receive::NeedInput
            })
        }
    }
    fn reset(&mut self) -> Result<(), DecoderError> {
        self.counts.lock().unwrap().reset += 1;
        self.phase = 0;
        self.queue.clear();
        self.fail = false;
        self.drain = false;
        Ok(())
    }
    fn begin_drain(&mut self) -> Result<(), DecoderError> {
        self.counts.lock().unwrap().drain += 1;
        self.drain = true;
        Ok(())
    }
}
fn source(channels: &[u8]) -> Vec<u8> {
    let mut ps = vec![];
    for (i, &channel) in channels.iter().enumerate() {
        let mut payload = vec![channel, 0, 0, 0, 0x0f, 0xd0, 0x28, 0x2e, 0, 0, 0, 0];
        payload.resize(388, i as u8);
        ps.extend(pes(0xbd, &payload, Some(100 + i as i64), None));
    }
    let total = (ps.len() + 6).div_ceil(2048) * 2048;
    padded(ps, total)
}
fn put(m: &mut Mpeg, mem: &mut Memory, ps: &[u8]) {
    let cb = action(invoke(m, mem, 0xb240a59e, &[RING, (ps.len() / 2048) as u32, 8], 1).unwrap());
    mem.load(cb.args[0], ps).unwrap();
    assert!(matches!(
        m.complete_callback(cb.token, 1, (ps.len() / 2048) as i32, mem)
            .unwrap(),
        MpegCall::Return { .. }
    ));
}
fn setup_audio(channels: &[u8], fail: bool) -> (Mpeg, Memory, u32, Arc<Mutex<Counts>>) {
    let (mut m, mut mem) = setup(8);
    let counts = Arc::new(Mutex::new(Counts::default()));
    m.attach_decoder(Box::new(Factory {
        counts: counts.clone(),
        fail,
    }));
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 1, 0]);
    assert_eq!(call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, ES, AU]), 0);
    mem.write_u32(ATTR, 0x13579bdf).unwrap();
    mem.load(PCM, &[0xa5; 8192]).unwrap();
    put(&mut m, &mut mem, &source(channels));
    (m, mem, stream, counts)
}
fn get(m: &mut Mpeg, mem: &mut Memory, stream: u32) -> u32 {
    call(m, mem, 0xe1ce83a7, &[HANDLE, stream, AU, ATTR])
}
fn decode(m: &mut Mpeg, mem: &mut Memory) -> Result<MpegCall, MpegError> {
    invoke(m, mem, 0x800c44df, &[HANDLE, AU, PCM, 1], 1)
}
#[test]
fn paired_opaque_es_model_preserves_unknown_metadata_and_validates_before_submission() {
    let (mut m, mut mem, s, c) = setup_audio(&[0], false);
    let before = m.stats();
    mem.write_u32(AU + 16, 0).unwrap();
    let au = mem.read_copy(AU, 24).unwrap();
    assert_eq!(get(&mut m, &mut mem, s), 0x80610103);
    assert_eq!(m.stats(), before);
    assert_eq!(mem.read_copy(AU, 24).unwrap(), au);
    mem.write_u32(AU + 16, ES).unwrap();
    assert_eq!(get(&mut m, &mut mem, s), 0);
    assert_eq!(mem.read_u32(ATTR).unwrap(), 0x13579bdf);
    let record = Au::read(&mem, AU).unwrap();
    assert_eq!(
        (record.size, record.pts, record.dts),
        (384, Some(100), None)
    );
    assert_eq!(
        mem.read_copy(ES, 8).unwrap(),
        [0x0f, 0xd0, 0x28, 0x2e, 0, 0, 0, 0]
    );
    assert_eq!(get(&mut m, &mut mem, s), 0x80618005);
    let before = m.stats();
    for args in [[HANDLE, AU, 0, 1], [HANDLE, AU, PCM, 2]] {
        assert!(
            matches!(invoke(&mut m,&mut mem,0x800c44df,&args,1).unwrap(),MpegCall::Return{value}if value&0x80000000!=0)
        );
    }
    assert_eq!(m.stats(), before);
    assert_eq!(c.lock().unwrap().open, 0);
    assert_eq!(Au::read(&mem, AU).unwrap(), record);
    mem.write_u8(ES + 8, 0xff).unwrap();
    assert!(matches!(
        decode(&mut m, &mut mem).unwrap(),
        MpegCall::Return { value: 0x806101fe }
    ));
    assert_eq!(c.lock().unwrap().submit, 0);
}
#[test]
fn repeated_init_one_preserves_transform_history_and_pcm_then_eof_is_actual_drained_state() {
    let (mut m, mut mem, s, c) = setup_audio(&[0, 0], false);
    for value in [100i16, 200] {
        assert_eq!(get(&mut m, &mut mem, s), 0);
        decode(&mut m, &mut mem).unwrap();
        assert_eq!(
            mem.read_copy(PCM, 8192).unwrap(),
            value.to_le_bytes().repeat(4096)
        );
        assert_eq!(Au::read(&mem, AU).unwrap().size, 0);
    }
    assert_eq!(c.lock().unwrap().reset, 0);
    assert_eq!(get(&mut m, &mut mem, s), 0x80618001);
    assert_eq!(m.drain_atrac(HANDLE, 0, PCM, &mut mem).unwrap(), None);
    assert_eq!(m.drain_atrac(HANDLE, 0, PCM, &mut mem).unwrap(), None);
    assert_eq!(c.lock().unwrap().drain, 1);
    assert_eq!(m.stats().audio_frames_written, 2);
    assert_eq!(call(&mut m, &mut mem, 0xb5f6dc87, &[RING]), 8);
}
#[test]
fn accepted_audio_is_not_replayed_after_backend_failure_and_explicit_flush_recovers() {
    let (mut m, mut mem, s, c) = setup_audio(&[0], true);
    assert_eq!(get(&mut m, &mut mem, s), 0);
    let au = Au::read(&mem, AU).unwrap();
    assert!(decode(&mut m, &mut mem).is_err());
    assert!(decode(&mut m, &mut mem).is_err());
    assert_eq!(c.lock().unwrap().submit, 1);
    assert_eq!(m.stats().audio_aus_submitted, 1);
    assert_eq!(Au::read(&mem, AU).unwrap(), au);
    assert_eq!(mem.read_copy(PCM, 8192).unwrap(), [0xa5; 8192]);
    assert!(m.drain_atrac(HANDLE, 0, PCM, &mut mem).is_err());
    assert_eq!(call(&mut m, &mut mem, 0x500f0429, &[HANDLE, s]), 0);
    assert_eq!(c.lock().unwrap().reset, 1);
    put(&mut m, &mut mem, &source(&[0]));
    assert_eq!(get(&mut m, &mut mem, s), 0);
    decode(&mut m, &mut mem).unwrap();
    assert_eq!(mem.read_u16(PCM).unwrap(), 100);
}
#[test]
fn unregister_one_audio_channel_keeps_the_other_channels_pes_and_ring_reference() {
    let (mut m, mut mem, s, _) = setup_audio(&[0, 1], false);
    let other = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 1, 1]);
    assert_eq!(get(&mut m, &mut mem, s), 0);
    assert_eq!(call(&mut m, &mut mem, 0x591a4aa2, &[HANDLE, s]), 0);
    assert_eq!(call(&mut m, &mut mem, 0xb5f6dc87, &[RING]), 7);
    assert_eq!(get(&mut m, &mut mem, other), 0);
    assert_eq!(Au::read(&mem, AU).unwrap().pts, Some(101));
    decode(&mut m, &mut mem).unwrap();
    assert_eq!(call(&mut m, &mut mem, 0xb5f6dc87, &[RING]), 8);
}

#[test]
fn many_guest_es_addresses_cannot_create_an_unbounded_outstanding_audio_queue() {
    let (mut m, mut mem, stream, c) = setup_audio(&[0; 33], false);
    for id in 0..32 {
        call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, ES + id * 4096, AU]);
        assert_eq!(get(&mut m, &mut mem, stream), 0);
    }
    call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, ES + 32 * 4096, AU]);
    let stats = m.stats();
    let au = Au::read(&mem, AU).unwrap();
    assert_eq!(get(&mut m, &mut mem, stream), 0x80610022);
    assert_eq!(m.stats(), stats);
    assert_eq!(Au::read(&mem, AU).unwrap(), au);
    assert_eq!(stats.audio_aus_extracted, 32);
    assert_eq!(c.lock().unwrap().open, 0);
}

#[test]
fn a_stream_that_ends_inside_a_frame_plays_its_whole_frames_and_drops_the_rest() {
    let (mut m, mut mem) = setup(8);
    let counts = Arc::new(Mutex::new(Counts::default()));
    m.attach_decoder(Box::new(Factory { counts: counts.clone(), fail: false }));
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 1, 0]);
    assert_eq!(call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, ES, AU]), 0);
    // A whole frame and the first 100 bytes of another, then the program's end code (as Patapon's movies).
    let mut payload = vec![0, 0, 0, 0, 0x0f, 0xd0, 0x28, 0x2e, 0, 0, 0, 0];
    payload.resize(4 + 384, 1);
    payload.extend_from_slice(&[0x0f, 0xd0, 0x28, 0x2e, 0, 0, 0, 0]);
    payload.resize(4 + 384 + 100, 2);
    let mut ps = pes(0xbd, &payload, Some(100), None);
    ps.extend_from_slice(&[0, 0, 1, 0xb9]);
    ps.resize(ps.len().div_ceil(2048) * 2048, 0xff);
    put(&mut m, &mut mem, &ps);
    assert_eq!(get(&mut m, &mut mem, stream), 0);
    assert_eq!(Au::read(&mem, AU).unwrap().size, 384);
    assert!(matches!(decode(&mut m, &mut mem), Ok(MpegCall::Return { value: 0 })));
    assert_eq!(counts.lock().unwrap().submit, 1);
    for _ in 0..3 {
        assert_eq!(get(&mut m, &mut mem, stream), 0x80618001, "the tail is no frame");
    }
    assert_eq!(counts.lock().unwrap().submit, 1);
}
#[test]
fn an_es_buffer_straight_after_the_area_given_to_create_is_not_the_contexts() {
    // LEGO Star Wars II gives sceMpegCreate 0x10000 bytes at an address that is not 64-byte aligned and puts
    // its ATRAC ES buffer straight after them: the context, aligned up, ends where that area ends.
    let (mut m, mut mem, stream, _) = setup_audio(&[0], false);
    assert_ne!(WORK % 64, 0, "the setup's area starts unaligned");
    let after = WORK + 0x10000;
    assert_eq!(call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, after, AU]), 0);
    assert_eq!(get(&mut m, &mut mem, stream), 0, "an audio AU");
    // A buffer that does start inside the area is still refused.
    assert_eq!(call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, after - 4, AU]), 0);
    assert_eq!(get(&mut m, &mut mem, stream), 0x8061_0103);
}
