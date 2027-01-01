mod common;
use common::*;
use psp::Memory;
use psp::mpeg::decoder::*;
use psp::mpeg::{Au, Mpeg, MpegCall, MpegError};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

const FIRST: &[u8] = include_bytes!("fixtures/mpeg/au-0.bin");
const SECOND: &[u8] = include_bytes!("fixtures/mpeg/au-1.bin");
const BUFFER: u32 = 0x0910_0000;
const HOLDER: u32 = 0x0908_0000;
const STATUS: u32 = HOLDER + 4;
const RANGE: u32 = HOLDER + 16;
const OUTPUT: u32 = 0x0920_0000;
const DECODE: u32 = 0xf0eb1125;
const STOP: u32 = 0xf2930c9c;
const CSC: u32 = 0x31bd0272;
const POINTER: u32 = 0x80610103;

#[derive(Debug, Default)]
struct Counts {
    opens: usize,
    submits: usize,
    drains: usize,
    resets: usize,
    drops: usize,
}
#[derive(Debug)]
struct Factory {
    counts: Arc<Mutex<Counts>>,
    fail: bool,
    pressure: bool,
}
impl DecoderFactory for Factory {
    fn capabilities(&self) -> CodecCapabilities {
        CodecCapabilities {
            h264: true,
            ..Default::default()
        }
    }
    fn open(&mut self, config: DecoderConfig) -> Result<Box<dyn Decoder>, DecoderError> {
        assert_eq!(config.codec, Codec::H264);
        self.counts.lock().unwrap().opens += 1;
        Ok(Box::new(Samples {
            counts: self.counts.clone(),
            queue: VecDeque::new(),
            fail: self.fail,
            pressure: self.pressure,
            released: false,
            draining: false,
            accepted: 0,
        }))
    }
}
#[derive(Debug)]
struct Samples {
    counts: Arc<Mutex<Counts>>,
    queue: VecDeque<VideoFrame>,
    fail: bool,
    pressure: bool,
    released: bool,
    draining: bool,
    accepted: u32,
}
fn sample(plane: usize, x: u32, y: u32, frame: u32) -> u8 {
    match plane {
        0 => (16 + (x * 3 + y * 5 + frame * 17) % 220) as u8,
        1 => (72 + (x * 5 + y * 3 + frame * 7) % 112) as u8,
        _ => (64 + (x * 7 + y * 11 + frame * 9) % 128) as u8,
    }
}
fn frame(number: u32) -> VideoFrame {
    let mut planes: [Vec<u8>; 3] =
        std::array::from_fn(|i| vec![0xa5; if i == 0 { 84 * 64 } else { 44 * 32 }]);
    for y in 0..64 {
        for x in 0..80 {
            planes[0][(y * 84 + x) as usize] = sample(0, x, y, number);
        }
    }
    for (p, plane) in planes.iter_mut().enumerate().skip(1) {
        for y in 0..32 {
            for x in 0..40 {
                plane[(y * 44 + x) as usize] = sample(p, x, y, number);
            }
        }
    }
    VideoFrame {
        width: 80,
        height: 64,
        planes,
        strides: [84, 44, 44],
        crop: Crop {
            right: 14,
            bottom: 14,
            ..Default::default()
        },
        matrix: ColorMatrix::Bt601,
        range: ColorRange::Limited,
        pts: None,
    }
}
impl Decoder for Samples {
    fn submit(&mut self, au: EncodedAu<'_>) -> Result<SubmitStatus, DecoderError> {
        assert!(!au.bytes.is_empty());
        let mut counts = self.counts.lock().unwrap();
        counts.submits += 1;
        if self.pressure && counts.submits == 2 {
            self.released = true;
            return Ok(SubmitStatus::NeedOutput);
        }
        self.queue.push_back(frame(self.accepted));
        self.accepted += 1;
        Ok(SubmitStatus::Accepted)
    }
    fn receive(&mut self) -> Result<Receive, DecoderError> {
        if self.fail && !self.queue.is_empty() {
            return Err(DecoderError::Failure(
                "authored failure after accepted real samples".into(),
            ));
        }
        if (!self.pressure || self.released || self.draining)
            && let Some(frame) = self.queue.pop_front()
        {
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
        self.counts.lock().unwrap().resets += 1;
        self.queue.clear();
        self.fail = false;
        self.draining = false;
        self.accepted = 0;
        Ok(())
    }
}
impl Drop for Samples {
    fn drop(&mut self) {
        self.counts.lock().unwrap().drops += 1;
    }
}
fn prepare(fail: bool, pressure: bool) -> (Mpeg, Memory, u32, Arc<Mutex<Counts>>) {
    let (mut m, mut mem) = setup(8);
    let counts = Arc::new(Mutex::new(Counts::default()));
    m.attach_decoder(Box::new(Factory {
        counts: counts.clone(),
        fail,
        pressure,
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
    mem.fill(BUFFER, 128 + 80 * 64 * 3 / 2 + 64, 0xa5).unwrap();
    assert_eq!(
        call(&mut m, &mut mem, 0x67179b1b, &[HANDLE, 1, 80, 64, BUFFER]),
        0
    );
    mem.write_u32(HOLDER, BUFFER).unwrap();
    (m, mem, stream, counts)
}
fn next(m: &mut Mpeg, mem: &mut Memory, stream: u32) {
    assert_eq!(call(m, mem, 0xfe246728, &[HANDLE, stream, AU, 0]), 0);
}
fn decode(m: &mut Mpeg, mem: &mut Memory) {
    assert_eq!(call(m, mem, DECODE, &[HANDLE, AU, HOLDER, STATUS]), 0);
}
fn render_two(m: &mut Mpeg, mem: &mut Memory, stream: u32) {
    next(m, mem, stream);
    decode(m, mem);
    assert_eq!(mem.read_u32(STATUS).unwrap(), 0);
    next(m, mem, stream);
    decode(m, mem);
    assert_eq!(mem.read_u32(STATUS).unwrap(), 1);
}
fn rectangle(mem: &mut Memory, r: [u32; 4]) {
    for (i, v) in r.into_iter().enumerate() {
        mem.write_u32(RANGE + i as u32 * 4, v).unwrap();
    }
}
fn pointer(mem: &Memory, i: usize) -> u32 {
    mem.read_u32(BUFFER + 16 + i as u32 * 4).unwrap()
}
fn rgba(y: u8, cb: u8, cr: u8) -> [u8; 4] {
    let c = i32::from(y) - 16;
    let u = i32::from(cb) - 128;
    let v = i32::from(cr) - 128;
    [
        (298 * c + 409 * v + 128) >> 8,
        (298 * c - 100 * u - 208 * v + 128) >> 8,
        (298 * c + 516 * u + 128) >> 8,
        0,
    ]
    .map(|v| v.clamp(0, 255) as u8)
}
fn expected(x: u32, y: u32, number: u32, mode: u32) -> Vec<u8> {
    let [r, g, b, _] = rgba(
        sample(0, x, y, number),
        sample(1, x / 2, y / 2, number),
        sample(2, x / 2, y / 2, number),
    );
    if mode == 3 {
        return vec![r, g, b, 0];
    }
    let p = match mode {
        0 => (u16::from(r) >> 3) | ((u16::from(g) >> 2) << 5) | ((u16::from(b) >> 3) << 11),
        1 => (u16::from(r) >> 3) | ((u16::from(g) >> 3) << 5) | ((u16::from(b) >> 3) << 10),
        _ => (u16::from(r) >> 4) | ((u16::from(g) >> 4) << 4) | ((u16::from(b) >> 4) << 8),
    };
    p.to_le_bytes().to_vec()
}
#[test]
fn decoded_varied_samples_live_in_all_eight_banks_and_csc_reads_their_guest_edits() {
    let (mut m, mut mem, stream, c) = prepare(false, false);
    render_two(&mut m, &mut mem, stream);
    assert_eq!(mem.read_u32(BUFFER).unwrap(), 4);
    assert_eq!(mem.read_u32(BUFFER + 4).unwrap(), 5);
    // Odd macroblock width gives unequal even/odd column capacities.
    let lengths = [1536, 1024, 1536, 1024, 768, 512, 768, 512];
    for (i, len) in lengths.into_iter().enumerate() {
        let bytes = mem.read_copy(pointer(&mem, i), len).unwrap();
        assert!(bytes.iter().any(|&b| b != 0xa5));
        assert!(bytes.iter().any(|&b| b != bytes[0]));
    }
    assert_eq!(mem.read_copy(BUFFER + 128 + 7680, 64).unwrap(), [0xa5; 64]);
    rectangle(&mut mem, [0, 0, 80, 64]);
    assert_eq!(
        call(&mut m, &mut mem, CSC, &[HANDLE, BUFFER, RANGE, 80, OUTPUT]),
        0
    );
    for (x, y) in [(0, 0), (16, 0), (0, 1), (16, 1), (32, 17), (79, 63)] {
        assert_eq!(
            mem.read_copy(OUTPUT + (y * 80 + x) * 4, 4).unwrap(),
            expected(x, y, 0, 3)
        );
    }
    // Editing actual Y/Cb/Cr storage changes CSC, even through RAM aliases.
    for (i, value) in [(0, 81u8), (4, 90), (6, 240)] {
        let p = pointer(&mem, i) | 0x40000000;
        mem.load(p, &[value]).unwrap();
    }
    assert_eq!(
        call(
            &mut m,
            &mut mem,
            CSC,
            &[HANDLE, BUFFER | 0x40000000, RANGE, 80, OUTPUT]
        ),
        0
    );
    assert_eq!(mem.read_copy(OUTPUT, 4).unwrap(), [255, 0, 0, 0]);
    assert_eq!(c.lock().unwrap().submits, 2);
    assert_eq!(m.stats().ycbcr_frames_written, 1);
    assert_eq!(m.stats().csc_calls, 2);
}
#[test]
fn manually_authored_guest_banks_match_the_primary_constant_bank_vector_without_decode() {
    let (mut m, mut mem) = setup(8);
    assert_eq!(
        call(&mut m, &mut mem, 0x67179b1b, &[HANDLE, 1, 32, 32, BUFFER]),
        0
    );
    mem.write_u32(BUFFER, 2).unwrap();
    mem.write_u32(BUFFER + 4, 2).unwrap();
    for (i, value) in [48, 96, 144, 192, 128, 128, 128, 128]
        .into_iter()
        .enumerate()
    {
        mem.fill(pointer(&mem, i), if i < 4 { 256 } else { 128 }, value)
            .unwrap();
    }
    rectangle(&mut mem, [0, 0, 32, 32]);
    assert_eq!(
        call(&mut m, &mut mem, CSC, &[HANDLE, BUFFER, RANGE, 32, OUTPUT]),
        0
    );
    for y in 0..32 {
        for x in 0..32 {
            let grey = match (y & 1, x / 16) {
                (0, 0) => 0x25,
                (0, _) => 0x5d,
                (_, 0) => 0x95,
                _ => 0xcd,
            };
            assert_eq!(
                mem.read_copy(OUTPUT + (y * 32 + x) * 4, 4).unwrap(),
                [grey, grey, grey, 0]
            );
        }
    }
    assert_eq!(m.stats().frames_written, 0);
    assert_eq!(m.stats().csc_calls, 1);
}
#[test]
fn cropped_csc_supports_four_formats_default_stride_and_preserves_every_padding_byte() {
    let (mut m, mut mem, stream, _) = prepare(false, false);
    render_two(&mut m, &mut mem, stream);
    rectangle(&mut mem, [16, 16, 48, 32]);
    for mode in 0..4 {
        mem.write_u32(RANGE + 20, 0).unwrap();
        mem.write_u32(RANGE + 24, mode).unwrap();
        assert_eq!(call(&mut m, &mut mem, 0xa11c7026, &[HANDLE, RANGE + 20]), 0);
        let bpp = if mode == 3 { 4 } else { 2 };
        mem.fill(OUTPUT, 512 * 32 * bpp as usize + 4, 0xa5).unwrap();
        assert_eq!(
            call(&mut m, &mut mem, CSC, &[HANDLE, BUFFER, RANGE, 0, OUTPUT]),
            0
        );
        for y in 0..32 {
            for x in 0..48 {
                assert_eq!(
                    mem.read_copy(OUTPUT + (y * 512 + x) * bpp as u32, bpp as usize)
                        .unwrap(),
                    expected(x + 16, y + 16, 0, mode)
                );
            }
            assert!(
                mem.read_copy(
                    OUTPUT + (y * 512 + 48) * bpp as u32,
                    (512 - 48) * bpp as usize
                )
                .unwrap()
                .iter()
                .all(|&v| v == 0xa5)
            );
        }
        assert_eq!(
            mem.read_copy(OUTPUT + 512 * 32 * bpp as u32, 4).unwrap(),
            [0xa5; 4]
        );
    }
}
#[test]
fn invalid_bank_or_control_addresses_are_atomic_before_decoder_open_or_submission() {
    let (mut m, mut mem, stream, c) = prepare(false, false);
    next(&mut m, &mut mem, stream);
    let original = mem.read_copy(BUFFER, 128).unwrap();
    let au = Au::read(&mem, AU).unwrap();
    let context = mem.read_u32(HANDLE).unwrap();
    for invalid in [
        0,
        0x09fffffc,
        BUFFER,
        AU,
        HOLDER,
        STATUS,
        HANDLE,
        context,
        pointer(&mem, 0) | 0x40000000,
    ] {
        mem.load(BUFFER, &original).unwrap();
        mem.write_u32(BUFFER + 16 + 7 * 4, invalid).unwrap();
        let generation = mem.write_generation();
        let stats = m.stats();
        assert_eq!(
            call(&mut m, &mut mem, DECODE, &[HANDLE, AU, HOLDER, STATUS]),
            POINTER,
            "{invalid:08x}"
        );
        assert_eq!(mem.write_generation(), generation);
        assert_eq!(m.stats(), stats);
        assert_eq!(Au::read(&mem, AU).unwrap(), au);
    }
    mem.load(BUFFER, &original).unwrap();
    for (holder, status) in [
        (HOLDER, HANDLE),
        (HOLDER, context + 4),
        (HANDLE, STATUS),
        (HOLDER, AU),
        (HOLDER, HOLDER),
    ] {
        let generation = mem.write_generation();
        assert_eq!(
            call(&mut m, &mut mem, DECODE, &[HANDLE, AU, holder, status]),
            POINTER
        );
        assert_eq!(mem.write_generation(), generation);
    }
    assert_eq!(c.lock().unwrap().opens, 0);
    assert_eq!(c.lock().unwrap().submits, 0);
    decode(&mut m, &mut mem);
    assert_eq!(c.lock().unwrap().submits, 1);
}
#[test]
fn mode_two_flags_and_non_ram_are_explicit_unsupported_without_backend_mutation() {
    let (mut m, mut mem, stream, c) = prepare(false, false);
    next(&mut m, &mut mem, stream);
    let original = mem.read_copy(BUFFER, 128).unwrap();
    assert_eq!(
        call(&mut m, &mut mem, 0x67179b1b, &[HANDLE, 2, 80, 64, BUFFER]),
        0
    );
    assert!(matches!(
        invoke(&mut m, &mut mem, DECODE, &[HANDLE, AU, HOLDER, STATUS], 1),
        Err(MpegError::Unsupported(_))
    ));
    mem.load(BUFFER, &original).unwrap();
    mem.write_u32(BUFFER + 8, 1).unwrap();
    assert!(matches!(
        invoke(&mut m, &mut mem, DECODE, &[HANDLE, AU, HOLDER, STATUS], 1),
        Err(MpegError::Unsupported(_))
    ));
    mem.load(BUFFER, &original).unwrap();
    mem.write_u32(BUFFER + 16 + 7 * 4, 0x04000000).unwrap();
    assert!(matches!(
        invoke(&mut m, &mut mem, DECODE, &[HANDLE, AU, HOLDER, STATUS], 1),
        Err(MpegError::Unsupported(_))
    ));
    assert_eq!(c.lock().unwrap().opens, 0);
    assert_eq!(m.stats().aus_submitted, 0);
}
#[test]
fn csc_prevalidates_all_banks_rectangle_output_and_aliases_before_any_write() {
    let (mut m, mut mem, stream, _) = prepare(false, false);
    render_two(&mut m, &mut mem, stream);
    rectangle(&mut mem, [0, 0, 80, 64]);
    let original = mem.read_copy(BUFFER, 128).unwrap();
    for bad in [0, 0x09fffffc, pointer(&mem, 0), RANGE | 0x40000000] {
        mem.load(BUFFER, &original).unwrap();
        mem.write_u32(BUFFER + 16 + 7 * 4, bad).unwrap();
        let generation = mem.write_generation();
        let stats = m.stats();
        assert_eq!(
            call(&mut m, &mut mem, CSC, &[HANDLE, BUFFER, RANGE, 80, OUTPUT]),
            POINTER
        );
        assert_eq!(mem.write_generation(), generation);
        assert_eq!(m.stats(), stats);
    }
    mem.load(BUFFER, &original).unwrap();
    for dest in [
        0,
        0x09fffffc,
        BUFFER,
        pointer(&mem, 0) | 0x40000000,
        HANDLE,
        mem.read_u32(HANDLE).unwrap(),
        RANGE,
    ] {
        let generation = mem.write_generation();
        assert_eq!(
            call(&mut m, &mut mem, CSC, &[HANDLE, BUFFER, RANGE, 80, dest]),
            POINTER
        );
        assert_eq!(mem.write_generation(), generation);
    }
    for rect in [
        [1, 0, 16, 16],
        [0, 0, 0, 16],
        [64, 0, 32, 16],
        [0, 0, 80, u32::MAX],
    ] {
        rectangle(&mut mem, rect);
        let generation = mem.write_generation();
        assert_eq!(
            call(&mut m, &mut mem, CSC, &[HANDLE, BUFFER, RANGE, 80, OUTPUT]),
            0x806101fe
        );
        assert_eq!(mem.write_generation(), generation);
    }
}
#[test]
fn stop_drains_last_real_picture_once_and_unregister_does_not_erase_guest_samples() {
    let (mut m, mut mem, stream, c) = prepare(false, false);
    render_two(&mut m, &mut mem, stream);
    assert_eq!(call(&mut m, &mut mem, STOP, &[HANDLE, HOLDER, STATUS]), 0);
    assert_eq!(mem.read_u32(STATUS).unwrap(), 1);
    rectangle(&mut mem, [0, 0, 80, 64]);
    assert_eq!(
        call(&mut m, &mut mem, CSC, &[HANDLE, BUFFER, RANGE, 80, OUTPUT]),
        0
    );
    assert_eq!(mem.read_copy(OUTPUT, 4).unwrap(), expected(0, 0, 1, 3));
    let bytes = mem.read_copy(BUFFER, 7808).unwrap();
    assert_eq!(call(&mut m, &mut mem, STOP, &[HANDLE, HOLDER, STATUS]), 0);
    assert_eq!(mem.read_u32(STATUS).unwrap(), 0);
    assert_eq!(mem.read_copy(BUFFER, 7808).unwrap(), bytes);
    assert_eq!(c.lock().unwrap().drains, 1);
    assert_eq!(m.stats().ycbcr_frames_written, 2);
    assert_eq!(call(&mut m, &mut mem, 0x591a4aa2, &[HANDLE, stream]), 0);
    assert_eq!(c.lock().unwrap().drops, 1);
    assert_eq!(mem.read_copy(BUFFER, 7808).unwrap(), bytes);
    assert_eq!(
        call(&mut m, &mut mem, CSC, &[HANDLE, BUFFER, RANGE, 80, OUTPUT]),
        0
    );
    assert_eq!(mem.read_copy(OUTPUT, 4).unwrap(), expected(0, 0, 1, 3));
}
#[test]
fn accepted_backend_failure_is_not_resubmitted_and_backpressure_never_fabricates_a_picture() {
    let (mut m, mut mem, stream, c) = prepare(true, false);
    next(&mut m, &mut mem, stream);
    let au = Au::read(&mem, AU).unwrap();
    let before = mem.read_copy(BUFFER, 7808).unwrap();
    assert!(matches!(
        invoke(&mut m, &mut mem, DECODE, &[HANDLE, AU, HOLDER, STATUS], 1),
        Err(MpegError::Decoder(_))
    ));
    assert_eq!(Au::read(&mem, AU).unwrap(), au);
    assert_eq!(mem.read_copy(BUFFER, 7808).unwrap(), before);
    assert!(invoke(&mut m, &mut mem, DECODE, &[HANDLE, AU, HOLDER, STATUS], 1).is_err());
    assert_eq!(c.lock().unwrap().submits, 1);
    assert_eq!(call(&mut m, &mut mem, 0x4571cc64, &[HANDLE]), 0);
    assert_eq!(c.lock().unwrap().resets, 1);
    assert_eq!(
        call(&mut m, &mut mem, DECODE, &[HANDLE, AU, HOLDER, STATUS]),
        0x806101fe
    );
    let (mut m, mut mem, stream, c) = prepare(false, true);
    render_two(&mut m, &mut mem, stream);
    assert_eq!(c.lock().unwrap().submits, 3);
    assert_eq!(m.stats().aus_submitted, 2);
    assert_eq!(m.stats().ycbcr_frames_written, 1);
}

const COPY_DEST: u32 = 0x09300000;
#[test]
fn copying_ycbcr_copies_real_samples_and_geometry_preserves_dest_pointers_and_reserved_header() {
    let (mut m, mut mem, stream, _) = prepare(false, false);
    render_two(&mut m, &mut mem, stream);
    mem.fill(COPY_DEST, 7808 + 64, 0xa5).unwrap();
    assert_eq!(
        call(
            &mut m,
            &mut mem,
            0x67179b1b,
            &[HANDLE, 1, 80, 64, COPY_DEST]
        ),
        0
    );
    mem.fill(COPY_DEST + 48, 80, 0x5a).unwrap();
    let pointers = mem.read_copy(COPY_DEST + 16, 32).unwrap();
    assert_eq!(
        call(&mut m, &mut mem, 0x0558b075, &[HANDLE, COPY_DEST, BUFFER]),
        0
    );
    assert_eq!(
        mem.read_copy(COPY_DEST, 16).unwrap(),
        mem.read_copy(BUFFER, 16).unwrap()
    );
    assert_eq!(mem.read_copy(COPY_DEST + 16, 32).unwrap(), pointers);
    assert_eq!(mem.read_copy(COPY_DEST + 48, 80).unwrap(), [0x5a; 80]);
    assert_eq!(
        mem.read_copy(COPY_DEST + 128, 7680).unwrap(),
        mem.read_copy(BUFFER + 128, 7680).unwrap()
    );
    assert_eq!(mem.read_copy(COPY_DEST + 7808, 64).unwrap(), [0xa5; 64]);
    rectangle(&mut mem, [0, 0, 80, 64]);
    assert_eq!(
        call(
            &mut m,
            &mut mem,
            CSC,
            &[HANDLE, COPY_DEST, RANGE, 80, OUTPUT]
        ),
        0
    );
    assert_eq!(mem.read_copy(OUTPUT, 4).unwrap(), expected(0, 0, 0, 3));
    let bytes = mem.read_copy(OUTPUT, 80 * 64 * 4).unwrap();
    let p = pointer(&mem, 0);
    mem.load(p, &[235]).unwrap();
    assert_eq!(
        call(
            &mut m,
            &mut mem,
            CSC,
            &[HANDLE, COPY_DEST, RANGE, 80, OUTPUT]
        ),
        0
    );
    assert_eq!(mem.read_copy(OUTPUT, 80 * 64 * 4).unwrap(), bytes);
}
#[test]
fn copy_prevalidates_the_last_bank_and_rejects_hazardous_source_dest_aliases_atomically() {
    let (mut m, mut mem, stream, _) = prepare(false, false);
    render_two(&mut m, &mut mem, stream);
    assert_eq!(
        call(
            &mut m,
            &mut mem,
            0x67179b1b,
            &[HANDLE, 1, 80, 64, COPY_DEST]
        ),
        0
    );
    let dst = mem.read_copy(COPY_DEST, 7808).unwrap();
    let src = mem.read_copy(BUFFER, 7808).unwrap();
    for bad in [0x09fffffc, BUFFER, pointer(&mem, 7) | 0x40000000] {
        mem.load(COPY_DEST, &dst).unwrap();
        mem.write_u32(COPY_DEST + 44, bad).unwrap();
        let before = mem.read_copy(COPY_DEST, 7808).unwrap();
        let generation = mem.write_generation();
        assert_eq!(
            call(&mut m, &mut mem, 0x0558b075, &[HANDLE, COPY_DEST, BUFFER]),
            POINTER
        );
        assert_eq!(mem.write_generation(), generation);
        assert_eq!(mem.read_copy(COPY_DEST, 7808).unwrap(), before);
        assert_eq!(mem.read_copy(BUFFER, 7808).unwrap(), src);
    }
    mem.load(COPY_DEST, &dst).unwrap();
    mem.write_u32(BUFFER + 44, 0x09fffffc).unwrap();
    let generation = mem.write_generation();
    assert_eq!(
        call(&mut m, &mut mem, 0x0558b075, &[HANDLE, COPY_DEST, BUFFER]),
        POINTER
    );
    assert_eq!(mem.write_generation(), generation);
    assert_eq!(mem.read_copy(COPY_DEST, 7808).unwrap(), dst);
}
#[test]
fn a_valid_self_copy_through_a_ram_alias_preserves_every_sample_and_header_byte() {
    let (mut m, mut mem, stream, _) = prepare(false, false);
    render_two(&mut m, &mut mem, stream);
    let before = mem.read_copy(BUFFER, 7808).unwrap();
    let generation = mem.write_generation();
    assert_eq!(
        call(
            &mut m,
            &mut mem,
            0x0558b075,
            &[HANDLE, BUFFER | 0x40000000, BUFFER]
        ),
        0
    );
    assert_eq!(mem.read_copy(BUFFER, 7808).unwrap(), before);
    assert_eq!(mem.write_generation(), generation);
}
#[test]
fn copy_mode_two_without_physical_banks_is_explicit_and_cannot_overwrite_a_valid_picture() {
    let (mut m, mut mem, stream, _) = prepare(false, false);
    render_two(&mut m, &mut mem, stream);
    assert_eq!(
        call(
            &mut m,
            &mut mem,
            0x67179b1b,
            &[HANDLE, 2, 80, 64, COPY_DEST]
        ),
        0
    );
    let generation = mem.write_generation();
    let source = mem.read_copy(BUFFER, 7808).unwrap();
    assert!(matches!(
        invoke(
            &mut m,
            &mut mem,
            0x0558b075,
            &[HANDLE, COPY_DEST, BUFFER],
            1
        ),
        Err(MpegError::Unsupported(_))
    ));
    assert_eq!(mem.write_generation(), generation);
    assert_eq!(mem.read_copy(BUFFER, 7808).unwrap(), source);
}
