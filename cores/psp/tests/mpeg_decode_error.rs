mod common;
use common::*;
use psp::{
    Memory,
    mpeg::{Au, Mpeg, MpegCall, MpegError, decoder::*},
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
const FIRST: &[u8] = include_bytes!("fixtures/mpeg/au-0.bin");
const SECOND: &[u8] = include_bytes!("fixtures/mpeg/au-1.bin");
const HOLDER: u32 = 0x09000000;
const STATUS: u32 = HOLDER + 4;
const OUTPUT: u32 = 0x09100000;
const VIDEO_ERROR: u32 = 0x80628001;
#[derive(Clone, Copy, Debug)]
enum Defect {
    Submit,
    Receive,
    Drain,
    PrePump,
    Flood,
    Failure,
    Unavailable,
    Unsupported,
}
#[derive(Default, Debug)]
struct Counts {
    attempts: usize,
    accepted: usize,
    drains: usize,
    receives: usize,
}
#[derive(Debug)]
struct Factory {
    counts: Arc<Mutex<Counts>>,
    defect: Defect,
}
impl DecoderFactory for Factory {
    fn capabilities(&self) -> CodecCapabilities {
        CodecCapabilities {
            h264: true,
            ..Default::default()
        }
    }
    fn open(&mut self, _: DecoderConfig) -> Result<Box<dyn Decoder>, DecoderError> {
        match self.defect {
            Defect::Unavailable => return Err(DecoderError::Unavailable(Codec::H264)),
            Defect::Unsupported => {
                return Err(DecoderError::Unsupported(
                    "authored unsupported codec feature",
                ));
            }
            _ => {}
        }
        Ok(Box::new(Samples {
            counts: self.counts.clone(),
            defect: self.defect,
            fired: false,
            queue: VecDeque::new(),
            draining: false,
        }))
    }
}
#[derive(Debug)]
struct Samples {
    counts: Arc<Mutex<Counts>>,
    defect: Defect,
    fired: bool,
    queue: VecDeque<VideoFrame>,
    draining: bool,
}
impl Decoder for Samples {
    fn submit(&mut self, au: EncodedAu<'_>) -> Result<SubmitStatus, DecoderError> {
        assert!(!au.bytes.is_empty());
        let mut counts = self.counts.lock().unwrap();
        counts.attempts += 1;
        if matches!(self.defect, Defect::Submit) && !self.fired {
            self.fired = true;
            return Err(DecoderError::InvalidData(
                "authored rejected encoded unit".into(),
            ));
        }
        counts.accepted += 1;
        self.queue.push_back(VideoFrame {
            width: 80,
            height: 64,
            planes: [vec![81; 80 * 64], vec![90; 40 * 32], vec![240; 40 * 32]],
            strides: [80, 40, 40],
            crop: Crop {
                right: 14,
                bottom: 14,
                ..Default::default()
            },
            matrix: ColorMatrix::Bt601,
            range: ColorRange::Limited,
            pts: au.pts,
        });
        Ok(SubmitStatus::Accepted)
    }
    fn receive(&mut self) -> Result<Receive, DecoderError> {
        self.counts.lock().unwrap().receives += 1;
        if matches!(self.defect, Defect::Flood)
            || (!self.fired && matches!(self.defect, Defect::PrePump))
        {
            self.fired = true;
            return Err(DecoderError::InvalidData(
                "authored earlier delayed picture".into(),
            ));
        }
        if !self.fired
            && !self.queue.is_empty()
            && matches!(self.defect, Defect::Receive | Defect::Failure)
        {
            self.fired = true;
            self.queue.clear();
            return Err(if matches!(self.defect, Defect::Failure) {
                DecoderError::Failure("authored codec process failure".into())
            } else {
                DecoderError::InvalidData("authored corrupt accepted picture".into())
            });
        }
        if !self.fired && self.draining && matches!(self.defect, Defect::Drain) {
            self.fired = true;
            return Err(DecoderError::InvalidData(
                "authored drain picture error".into(),
            ));
        }
        if let Some(frame) = self.queue.pop_front() {
            return Ok(Receive::Video(frame));
        }
        Ok(if self.draining {
            Receive::Drained
        } else {
            Receive::NeedInput
        })
    }
    fn begin_drain(&mut self) -> Result<(), DecoderError> {
        self.counts.lock().unwrap().drains += 1;
        self.draining = true;
        Ok(())
    }
    fn reset(&mut self) -> Result<(), DecoderError> {
        self.queue.clear();
        self.draining = false;
        Ok(())
    }
}
#[test]
fn earlier_invalid_frame_during_pre_pump_cannot_discard_a_new_unattempted_au() {
    let (mut m, mut mem, stream, counts) = prepare(Defect::PrePump);
    next(&mut m, &mut mem, stream);
    assert!(matches!(
        decode(&mut m, &mut mem),
        Ok(MpegCall::Return { value: VIDEO_ERROR })
    ));
    assert_eq!(counts.lock().unwrap().attempts, 1);
    assert_eq!(counts.lock().unwrap().accepted, 1);
    assert_eq!(Au::read(&mem, AU).unwrap().size, 0);
    assert_eq!(mem.read_u32(STATUS).unwrap(), 0xa5a5a5a5);
    assert_eq!(mem.read_copy(OUTPUT, 4).unwrap(), [0xa5; 4]);
    assert_eq!(m.stats().aus_submitted, 1);
    assert_eq!(
        call(&mut m, &mut mem, 0x740fccd1, &[HANDLE, 72, HOLDER, STATUS]),
        0
    );
    assert_eq!(mem.read_u32(STATUS).unwrap(), 1);
    assert_eq!(mem.read_copy(OUTPUT, 4).unwrap(), [255, 0, 0, 0]);
    assert_eq!(counts.lock().unwrap().attempts, 1);
}
#[test]
fn an_unbounded_invalid_frame_flood_stops_explicitly_without_attempting_or_losing_input() {
    let (mut m, mut mem, stream, counts) = prepare(Defect::Flood);
    next(&mut m, &mut mem, stream);
    let record = Au::read(&mem, AU).unwrap();
    let generation = mem.write_generation();
    assert!(matches!(
        decode(&mut m, &mut mem),
        Err(MpegError::Unsupported(
            "AVC invalid-data recovery made no bounded progress"
        ))
    ));
    assert_eq!(mem.write_generation(), generation);
    assert_eq!(Au::read(&mem, AU).unwrap(), record);
    assert_eq!(counts.lock().unwrap().attempts, 0);
    assert_eq!(counts.lock().unwrap().receives, 16);
}
fn prepare(defect: Defect) -> (Mpeg, Memory, u32, Arc<Mutex<Counts>>) {
    let (mut m, mut mem) = setup(8);
    let counts = Arc::new(Mutex::new(Counts::default()));
    m.attach_decoder(Box::new(Factory {
        counts: counts.clone(),
        defect,
    }));
    let stream = call(&mut m, &mut mem, 0x42560f23, &[HANDLE, 0, 0]);
    assert_eq!(call(&mut m, &mut mem, 0xa780cf7e, &[HANDLE]), 1);
    call(&mut m, &mut mem, 0x167afd9e, &[HANDLE, 1, AU]);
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
    call(&mut m, &mut mem, 0x21ff80e4, &[HANDLE, SOURCE, STATUS]);
    let cb = action(
        invoke(
            &mut m,
            &mut mem,
            0xb240a59e,
            &[RING, (total / 2048) as u32, (total / 2048) as u32],
            1,
        )
        .unwrap(),
    );
    mem.load(cb.args[0], &ps).unwrap();
    assert!(matches!(
        m.complete_callback(cb.token, 1, (total / 2048) as i32, &mut mem)
            .unwrap(),
        MpegCall::Return { .. }
    ));
    mem.write_u32(HOLDER, OUTPUT).unwrap();
    mem.write_u32(STATUS, 0xa5a5a5a5).unwrap();
    mem.fill(OUTPUT, 72 * 50 * 4, 0xa5).unwrap();
    (m, mem, stream, counts)
}
fn next(m: &mut Mpeg, mem: &mut Memory, stream: u32) {
    assert_eq!(call(m, mem, 0xfe246728, &[HANDLE, stream, AU, 0]), 0);
}
fn decode(m: &mut Mpeg, mem: &mut Memory) -> Result<MpegCall, MpegError> {
    invoke(m, mem, 0x0e3c2e9d, &[HANDLE, AU, 72, HOLDER, STATUS], 1)
}
fn assert_bad_au_retired(defect: Defect) {
    let (mut m, mut mem, stream, c) = prepare(defect);
    next(&mut m, &mut mem, stream);
    let record = Au::read(&mem, AU).unwrap();
    let output = mem.read_copy(OUTPUT, 72 * 50 * 4).unwrap();
    assert!(matches!(
        decode(&mut m, &mut mem),
        Ok(MpegCall::Return { value: VIDEO_ERROR })
    ));
    let mut retired = record;
    retired.size = 0;
    assert_eq!(Au::read(&mem, AU).unwrap(), retired);
    assert_eq!(mem.read_u32(STATUS).unwrap(), 0xa5a5a5a5);
    assert_eq!(mem.read_copy(OUTPUT, 72 * 50 * 4).unwrap(), output);
    assert_eq!(m.stats().frames_written, 0);
    assert!(matches!(
        decode(&mut m, &mut mem),
        Ok(MpegCall::Return { value: 0x806101fe })
    ));
    assert_eq!(c.lock().unwrap().attempts, 1);
    next(&mut m, &mut mem, stream);
    assert!(matches!(
        decode(&mut m, &mut mem),
        Ok(MpegCall::Return { value: 0 })
    ));
    assert_eq!(c.lock().unwrap().attempts, 2);
    assert_eq!(mem.read_u32(STATUS).unwrap(), 0);
    assert_eq!(mem.read_copy(OUTPUT, 4).unwrap(), [0xa5; 4]);
    assert_eq!(
        call(&mut m, &mut mem, 0x740fccd1, &[HANDLE, 72, HOLDER, STATUS]),
        0
    );
    assert_eq!(mem.read_u32(STATUS).unwrap(), 1);
    assert_eq!(mem.read_copy(OUTPUT, 4).unwrap(), [255, 0, 0, 0]);
    assert_eq!(m.stats().frames_written, 1);
    assert_eq!(call(&mut m, &mut mem, 0xb5f6dc87, &[RING]), 8);
}
#[test]
fn rejected_corrupt_input_returns_guest_error_retires_au_without_resubmit_or_poison() {
    assert_bad_au_retired(Defect::Submit)
}
#[test]
fn accepted_corrupt_input_returns_guest_error_retires_au_without_resubmit_or_poison() {
    assert_bad_au_retired(Defect::Receive)
}
#[test]
fn invalid_data_while_draining_keeps_status_and_real_queued_picture_until_next_stop() {
    let (mut m, mut mem, stream, c) = prepare(Defect::Drain);
    next(&mut m, &mut mem, stream);
    decode(&mut m, &mut mem).unwrap();
    mem.write_u32(STATUS, 0xa5a5a5a5).unwrap();
    assert_eq!(
        call(&mut m, &mut mem, 0x740fccd1, &[HANDLE, 72, HOLDER, STATUS]),
        VIDEO_ERROR
    );
    assert_eq!(mem.read_u32(STATUS).unwrap(), 0xa5a5a5a5);
    assert_eq!(mem.read_copy(OUTPUT, 4).unwrap(), [0xa5; 4]);
    assert_eq!(m.stats().frames_written, 0);
    assert_eq!(
        call(&mut m, &mut mem, 0x740fccd1, &[HANDLE, 72, HOLDER, STATUS]),
        0
    );
    assert_eq!(mem.read_u32(STATUS).unwrap(), 1);
    assert_eq!(mem.read_copy(OUTPUT, 4).unwrap(), [255, 0, 0, 0]);
    assert_eq!(c.lock().unwrap().drains, 1);
}
#[test]
fn codec_process_failure_remains_explicit_host_error_and_never_becomes_guest_success() {
    let (mut m, mut mem, stream, c) = prepare(Defect::Failure);
    next(&mut m, &mut mem, stream);
    let au = Au::read(&mem, AU).unwrap();
    assert!(matches!(
        decode(&mut m, &mut mem),
        Err(MpegError::Decoder(DecoderError::Failure(_)))
    ));
    assert_eq!(Au::read(&mem, AU).unwrap(), au);
    assert_eq!(mem.read_u32(STATUS).unwrap(), 0xa5a5a5a5);
    assert_eq!(mem.read_copy(OUTPUT, 4).unwrap(), [0xa5; 4]);
    assert!(decode(&mut m, &mut mem).is_err());
    assert_eq!(c.lock().unwrap().attempts, 1);
}
#[test]
fn unavailable_and_unsupported_codecs_remain_host_errors_without_consuming_input() {
    for defect in [Defect::Unavailable, Defect::Unsupported] {
        let (mut m, mut mem, stream, c) = prepare(defect);
        next(&mut m, &mut mem, stream);
        let au = Au::read(&mem, AU).unwrap();
        let generation = mem.write_generation();
        assert!(matches!(
            decode(&mut m, &mut mem),
            Err(MpegError::Decoder(
                DecoderError::Unavailable(_) | DecoderError::Unsupported(_)
            ))
        ));
        assert_eq!(mem.write_generation(), generation);
        assert_eq!(Au::read(&mem, AU).unwrap(), au);
        assert_eq!(c.lock().unwrap().attempts, 0);
    }
}
