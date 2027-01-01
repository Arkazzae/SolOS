mod common;
use common::*;
use psp::Memory;
use psp::mpeg::decoder::*;
use psp::mpeg::{Au, Mpeg, MpegCall, MpegError};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
const FIRST: &[u8] = include_bytes!("fixtures/mpeg/au-0.bin");
const SECOND: &[u8] = include_bytes!("fixtures/mpeg/au-1.bin");
const HOLDER: u32 = 0x08980000;
const STATUS: u32 = HOLDER + 4;
const OUTPUT: u32 = 0x09000000;
#[derive(Debug, Default)]
struct Counts {
    open: usize,
    submit: usize,
    reset: usize,
    drain: usize,
}
#[derive(Debug)]
struct Factory {
    counts: Arc<Mutex<Counts>>,
    fail: bool,
    backpressure: bool,
}
impl DecoderFactory for Factory {
    fn capabilities(&self) -> CodecCapabilities {
        CodecCapabilities {
            h264: true,
            atrac3: false,
            atrac3_plus: false,
        }
    }
    fn open(&mut self, c: DecoderConfig) -> Result<Box<dyn Decoder>, DecoderError> {
        assert_eq!(c.codec, Codec::H264);
        self.counts.lock().unwrap().open += 1;
        Ok(Box::new(Mock {
            counts: self.counts.clone(),
            frames: VecDeque::new(),
            fail: self.fail,
            drain: false,
            backpressure: self.backpressure,
            release: false,
        }))
    }
}
#[derive(Debug)]
struct Mock {
    counts: Arc<Mutex<Counts>>,
    frames: VecDeque<VideoFrame>,
    fail: bool,
    drain: bool,
    backpressure: bool,
    release: bool,
}
impl Decoder for Mock {
    fn submit(&mut self, au: EncodedAu<'_>) -> Result<SubmitStatus, DecoderError> {
        assert!(!au.bytes.is_empty());
        let mut count = self.counts.lock().unwrap();
        count.submit += 1;
        if self.backpressure && count.submit == 2 {
            self.release = true;
            return Ok(SubmitStatus::NeedOutput);
        }
        self.frames.push_back(VideoFrame {
            width: 80,
            height: 64,
            planes: [vec![81; 80 * 64], vec![90; 40 * 32], vec![240; 40 * 32]],
            strides: [80, 40, 40],
            crop: Crop {
                left: 0,
                top: 0,
                right: 14,
                bottom: 14,
            },
            matrix: ColorMatrix::Bt601,
            range: ColorRange::Limited,
            pts: au.pts,
        });
        Ok(SubmitStatus::Accepted)
    }
    fn receive(&mut self) -> Result<Receive, DecoderError> {
        if self.fail && !self.frames.is_empty() {
            return Err(DecoderError::Failure(
                "authored failure after acceptance".into(),
            ));
        }
        if (!self.backpressure || self.release || self.drain)
            && let Some(f) = self.frames.pop_front()
        {
            return Ok(Receive::Video(f));
        }
        Ok(if self.drain {
            Receive::Drained
        } else {
            Receive::NeedInput
        })
    }
    fn begin_drain(&mut self) -> Result<(), DecoderError> {
        self.counts.lock().unwrap().drain += 1;
        self.drain = true;
        Ok(())
    }
    fn reset(&mut self) -> Result<(), DecoderError> {
        self.counts.lock().unwrap().reset += 1;
        self.frames.clear();
        self.fail = false;
        self.drain = false;
        Ok(())
    }
}
fn prepared(fail: bool, backpressure: bool) -> (Mpeg, Memory, u32, Arc<Mutex<Counts>>) {
    let (mut m, mut mem) = setup(8);
    let counts = Arc::new(Mutex::new(Counts::default()));
    m.attach_decoder(Box::new(Factory {
        counts: counts.clone(),
        fail,
        backpressure,
    }));
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    assert_eq!(call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]), 1);
    assert_eq!(call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]), 0);
    let ps = [
        pes(0xe0, FIRST, Some(0), None),
        pes(0xe0, SECOND, Some(18000), None),
    ]
    .concat();
    let total = (ps.len() + 6).div_ceil(2048) * 2048;
    let ps = padded(ps, total);
    let mut header = b"PSMF0012".to_vec();
    header.extend(2048u32.to_be_bytes());
    header.extend((ps.len() as u32).to_be_bytes());
    mem.load(SOURCE, &header).unwrap();
    assert_eq!(
        call(&mut m, &mut mem, 0x21ff80e4, &[HANDLE, SOURCE, STATUS]),
        0
    );
    let cb = action(invoke(&mut m, &mut mem, 0xb240a59e, &[RING, 8, 8], 1).unwrap());
    mem.load(cb.args[0], &ps).unwrap();
    let cb = action(
        m.complete_callback(cb.token, 1, (total / 2048) as i32, &mut mem)
            .unwrap(),
    );
    assert!(matches!(
        m.complete_callback(cb.token, 1, 0, &mut mem).unwrap(),
        MpegCall::Return { value: 2 }
    ));
    mem.write_u32(HOLDER, OUTPUT).unwrap();
    mem.load(OUTPUT, &vec![0xa5; 72 * 50 * 4]).unwrap();
    (m, mem, stream, counts)
}
fn next(m: &mut Mpeg, mem: &mut Memory, stream: u32) {
    assert_eq!(call(m, mem, 0xfe246728, &[HANDLE, stream, AU, 0]), 0);
}
fn decode(m: &mut Mpeg, mem: &mut Memory) -> Result<MpegCall, MpegError> {
    invoke(m, mem, 0x0e3c2e9d, &[HANDLE, AU, 72, HOLDER, STATUS], 1)
}
#[test]
fn invalid_controls_do_not_open_submit_or_mutate_bound_au_and_real_rgb_keeps_row_padding() {
    let (mut m, mut mem, stream, c) = prepared(false, false);
    next(&mut m, &mut mem, stream);
    let au = Au::read(&mem, AU).unwrap();
    for (holder, status) in [(HOLDER, AU), (HOLDER, HOLDER), (0, STATUS)] {
        let before = m.stats();
        let bytes = mem.read_copy(AU, 24).unwrap();
        assert!(matches!(
            invoke(
                &mut m,
                &mut mem,
                0x0e3c2e9d,
                &[HANDLE, AU, 72, holder, status],
                1
            )
            .unwrap(),
            MpegCall::Return { value: 0x80610103 }
        ));
        assert_eq!(m.stats(), before);
        assert_eq!(mem.read_copy(AU, 24).unwrap(), bytes);
    }
    assert_eq!(c.lock().unwrap().open, 0);
    decode(&mut m, &mut mem).unwrap();
    assert_eq!(mem.read_u32(STATUS).unwrap(), 0);
    assert_eq!(mem.read_copy(OUTPUT, 4).unwrap(), [0xa5; 4]);
    assert_eq!(Au::read(&mem, AU).unwrap().size, 0);
    next(&mut m, &mut mem, stream);
    assert_ne!(Au::read(&mem, AU).unwrap().pts, au.pts);
    decode(&mut m, &mut mem).unwrap();
    assert_eq!(mem.read_u32(STATUS).unwrap(), 1);
    for row in 0..50 {
        assert_eq!(
            mem.read_copy(OUTPUT + row * 72 * 4, 4).unwrap(),
            [255, 0, 0, 0]
        );
        assert_eq!(
            mem.read_copy(OUTPUT + (row * 72 + 66) * 4, 24).unwrap(),
            [0xa5; 24]
        );
    }
    assert_eq!(c.lock().unwrap().submit, 2);
}
#[test]
fn accepted_au_is_never_submitted_twice_after_backend_error_and_flush_resets_session() {
    let (mut m, mut mem, stream, c) = prepared(true, false);
    next(&mut m, &mut mem, stream);
    let au = Au::read(&mem, AU).unwrap();
    assert!(matches!(
        decode(&mut m, &mut mem),
        Err(MpegError::Decoder(DecoderError::Failure(_)))
    ));
    assert_eq!(m.stats().aus_submitted, 1);
    assert_eq!(Au::read(&mem, AU).unwrap(), au);
    assert!(decode(&mut m, &mut mem).is_err());
    assert_eq!(c.lock().unwrap().submit, 1);
    assert_eq!(call(&mut m, &mut mem, 0x4571cc64, &[HANDLE]), 0);
    assert_eq!(c.lock().unwrap().reset, 1);
    assert_eq!(mem.read_copy(OUTPUT, 4).unwrap(), [0xa5; 4]);
}
#[test]
fn decoder_backpressure_pumps_previous_picture_and_retries_only_unaccepted_au() {
    let (mut m, mut mem, stream, c) = prepared(false, true);
    next(&mut m, &mut mem, stream);
    decode(&mut m, &mut mem).unwrap();
    next(&mut m, &mut mem, stream);
    decode(&mut m, &mut mem).unwrap();
    assert_eq!(m.stats().aus_submitted, 2);
    assert_eq!(c.lock().unwrap().submit, 3);
    let mut pictures = usize::from(mem.read_u32(STATUS).unwrap() == 1);
    for _ in 0..3 {
        call(&mut m, &mut mem, 0x740fccd1, &[HANDLE, 72, HOLDER, STATUS]);
        pictures += usize::from(mem.read_u32(STATUS).unwrap() == 1);
    }
    assert_eq!(pictures, 2);
    assert_eq!(c.lock().unwrap().drain, 1);
    assert_eq!(m.stats().frames_written, 2);
}
#[test]
fn unregister_drops_bound_au_and_decoder_then_releases_ring_ownership() {
    let (mut m, mut mem, stream, c) = prepared(false, false);
    next(&mut m, &mut mem, stream);
    decode(&mut m, &mut mem).unwrap();
    next(&mut m, &mut mem, stream);
    assert_eq!(call(&mut m, &mut mem, 0x591a4aa2, &[HANDLE, stream]), 0);
    assert_eq!(call(&mut m, &mut mem, 0xb5f6dc87, &[RING]), 8);
    assert_eq!(
        call(&mut m, &mut mem, 0x740fccd1, &[HANDLE, 72, HOLDER, STATUS]),
        0x80618009
    );
    assert_eq!(c.lock().unwrap().submit, 1);
}

#[test]
fn a_zero_callback_is_starvation_and_never_finishes_an_unterminated_nal() {
    let (mut m, mut mem) = setup(8);
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    assert_eq!(call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]), 1);
    assert_eq!(call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]), 0);
    let ps = [pes(0xe0, FIRST, None, None), pes(0xe0, SECOND, None, None)].concat();
    let total = (ps.len() + 6).div_ceil(2048) * 2048;
    let ps = padded(ps, total);
    let cb = action(invoke(&mut m, &mut mem, 0xb240a59e, &[RING, 8, 8], 1).unwrap());
    mem.load(cb.args[0], &ps).unwrap();
    let cb = action(
        m.complete_callback(cb.token, 1, (total / 2048) as i32, &mut mem)
            .unwrap(),
    );
    m.complete_callback(cb.token, 1, 0, &mut mem).unwrap();
    next(&mut m, &mut mem, stream);
    assert_eq!(call(&mut m, &mut mem, 0xceb870b1, &[HANDLE, 1]), 0);
    assert_eq!(call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]), 1);
    call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]);
    let before = mem.read_copy(AU, 24).unwrap();
    assert_eq!(
        call(&mut m, &mut mem, 0xfe246728, &[HANDLE, stream, AU, 0]),
        0x80618001
    );
    assert_eq!(mem.read_copy(AU, 24).unwrap(), before);
    assert!(call(&mut m, &mut mem, 0xb5f6dc87, &[RING]) < 8);
    let cb = action(invoke(&mut m, &mut mem, 0xb240a59e, &[RING, 1, 1], 1).unwrap());
    let mut end = vec![0xff; 2048];
    end[..4].copy_from_slice(&[0, 0, 1, 0xb9]);
    mem.load(cb.args[0], &end).unwrap();
    assert!(matches!(
        m.complete_callback(cb.token, 1, 1, &mut mem).unwrap(),
        MpegCall::Return { value: 1 }
    ));
    next(&mut m, &mut mem, stream);
    assert_eq!(Au::read(&mem, AU).unwrap().size as usize, SECOND.len());
}

#[test]
fn a_stream_whose_length_was_never_given_ends_after_sixty_requests_and_a_second_without_new_data() {
    let (mut m, mut mem) = setup(8);
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    assert_eq!(call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]), 1);
    assert_eq!(call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]), 0);
    let put = |m: &mut Mpeg, mem: &mut Memory, bytes: &[u8]| {
        let packets = (bytes.len() / 2048) as i32;
        let cb = action(invoke(m, mem, 0xb240a59e, &[RING, packets as u32, packets as u32], 1).unwrap());
        mem.load(cb.args[0], bytes).unwrap();
        let done = m.complete_callback(cb.token, 1, packets, mem).unwrap();
        if let MpegCall::GuestCallback(cb) = done {
            m.complete_callback(cb.token, 1, 0, mem).unwrap();
        }
    };
    // No QueryStreamOffset and no program end code: a PSMF player that put its whole file.
    m.set_clock(1_000_000);
    let ps = [pes(0xe0, FIRST, None, None), pes(0xe0, SECOND, None, None)].concat();
    let total = (ps.len() + 6).div_ceil(2048) * 2048;
    put(&mut m, &mut mem, &padded(ps, total));
    next(&mut m, &mut mem, stream);
    // The first unit's ES buffer goes back and a new one is taken, as a player does after decoding it.
    assert_eq!(call(&mut m, &mut mem, 0xceb870b1, &[HANDLE, 1]), 0);
    assert_eq!(call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]), 1);
    call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]);
    let get = |m: &mut Mpeg, mem: &mut Memory| call(m, mem, 0xfe246728, &[HANDLE, stream, AU, 0]);
    // Many requests within the second are a player waiting for its next put, as Silent Hill's.
    for _ in 0..1000 {
        assert_eq!(get(&mut m, &mut mem), 0x80618001);
    }
    // More data, even padding, means the player is still putting: the count and the second start again.
    m.set_clock(1_900_000);
    let mut padding = vec![0xff; 2048];
    padding[..6].copy_from_slice(&[0, 0, 1, 0xbe, 0x07, 0xfa]);
    put(&mut m, &mut mem, &padding);
    m.set_clock(2_000_000);
    for _ in 0..60 {
        assert_eq!(get(&mut m, &mut mem), 0x80618001);
    }
    assert_eq!(get(&mut m, &mut mem), 0x80618001, "sixty requests, but a tenth of a second");
    m.set_clock(2_900_000);
    assert_eq!(get(&mut m, &mut mem), 0, "sixty requests and a second: the last unit comes out");
    assert_eq!(Au::read(&mem, AU).unwrap().size as usize, SECOND.len());
}

#[test]
fn a_stream_whose_file_ends_short_of_its_headers_length_ends_after_sixty_requests_and_a_second() {
    // Patapon 2's movies are a packet shorter than their PSMF headers say: the game puts its whole file,
    // then waits for the ring to empty, which takes the last unit out of the splitter.
    let (mut m, mut mem) = setup(8);
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    assert_eq!(call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]), 1);
    assert_eq!(call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]), 0);
    let ps = [pes(0xe0, FIRST, None, None), pes(0xe0, SECOND, None, None)].concat();
    let total = (ps.len() + 6).div_ceil(2048) * 2048;
    let header_address = OUTPUT;
    let mut header = b"PSMF0012".to_vec();
    header.extend(2048u32.to_be_bytes());
    header.extend((total as u32 + 2048).to_be_bytes());
    mem.load(header_address, &header).unwrap();
    call(&mut m, &mut mem, 0x21ff80e4, &[HANDLE, header_address, STATUS]);
    m.set_clock(1_000_000);
    let cb = action(invoke(&mut m, &mut mem, 0xb240a59e, &[RING, 8, 8], 1).unwrap());
    mem.load(cb.args[0], &padded(ps, total)).unwrap();
    if let MpegCall::GuestCallback(cb) = m.complete_callback(cb.token, 1, (total / 2048) as i32, &mut mem).unwrap() {
        m.complete_callback(cb.token, 1, 0, &mut mem).unwrap();
    }
    next(&mut m, &mut mem, stream);
    assert_eq!(call(&mut m, &mut mem, 0xceb870b1, &[HANDLE, 1]), 0);
    assert_eq!(call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]), 1);
    call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]);
    let get = |m: &mut Mpeg, mem: &mut Memory| call(m, mem, 0xfe246728, &[HANDLE, stream, AU, 0]);
    for _ in 0..60 {
        assert_eq!(get(&mut m, &mut mem), 0x80618001, "waiting for the header's last packet");
    }
    assert!(call(&mut m, &mut mem, 0xb5f6dc87, &[RING]) < 8, "the last unit still holds its packets");
    m.set_clock(2_100_000);
    assert_eq!(get(&mut m, &mut mem), 0, "a second without data: the last unit comes out");
    assert_eq!(Au::read(&mem, AU).unwrap().size as usize, SECOND.len());
}

#[test]
fn decoding_after_decode_stop_starts_the_decoder_again() {
    // Silent Hill: Shattered Memories stops decoding when its audio runs short, then decodes on.
    let (mut m, mut mem, stream, c) = prepared(false, false);
    next(&mut m, &mut mem, stream);
    decode(&mut m, &mut mem).unwrap();
    call(&mut m, &mut mem, 0x740fccd1, &[HANDLE, 72, HOLDER, STATUS]);
    assert_eq!(c.lock().unwrap().drain, 1);
    let resets = c.lock().unwrap().reset;
    next(&mut m, &mut mem, stream);
    assert!(decode(&mut m, &mut mem).is_ok(), "new input after the drain is taken");
    assert_eq!(c.lock().unwrap().reset, resets + 1, "as after a flush");
    assert_eq!(m.stats().aus_submitted, 2);
}
