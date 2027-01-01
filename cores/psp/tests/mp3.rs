use psp::kernel::Kernel;
use psp::mp3::Header;
use psp::mpeg::decoder::{
    AudioFrame, CodecCapabilities, Decoder, DecoderConfig, DecoderError, DecoderFactory, EncodedAu, Receive,
    SubmitStatus,
};
use psp::{Cpu, Import, Memory};
use std::cell::RefCell;
use std::rc::Rc;

const ARGS: u32 = 0x0881_0000;
const STREAM: u32 = 0x0882_0000;
const PCM: u32 = 0x0883_0000;
const OUT: u32 = 0x0884_0000;
const WORK_AREA: u32 = 0x5c0;
const HALF: u32 = (8192 - WORK_AREA) / 2;
const INIT_RESOURCE: u32 = 0x3575_0070;
const RESERVE: u32 = 0x07ec_321a;
const RELEASE: u32 = 0xf547_8233;
const INIT: u32 = 0x44e0_7129;
const DECODE: u32 = 0xd021_c0fb;
const CHECK_NEEDED: u32 = 0xd0a5_6296;
const INFO_TO_ADD: u32 = 0xa703_fe0f;
const NOTIFY_ADD: u32 = 0x0db1_49f4;
const SET_LOOP: u32 = 0x3cef_484f;
const GET_LOOP: u32 = 0xd8f5_4a51;
const SUM_DECODED: u32 = 0x354d_27ea;
const NO_RESOURCE: u32 = 0x8067_1201;
/// MPEG-1 layer III, 128 kbit/s, 44.1 kHz, stereo: 417-byte frames of 1152 samples.
const FRAME: [u8; 4] = [0xff, 0xfb, 0x90, 0x00];
const FRAME_BYTES: usize = 417;

/// The packets the decoders were given.
type Packets = Rc<RefCell<Vec<Vec<u8>>>>;

#[derive(Debug)]
struct MockFactory(Packets);
#[derive(Debug)]
struct MockDecoder {
    packets: Packets,
    channels: u16,
    pending: Option<AudioFrame>,
}
impl DecoderFactory for MockFactory {
    fn capabilities(&self) -> CodecCapabilities {
        CodecCapabilities { h264: false, atrac3: false, atrac3_plus: false }
    }
    fn open(&mut self, config: DecoderConfig) -> Result<Box<dyn Decoder>, DecoderError> {
        Ok(Box::new(MockDecoder { packets: self.0.clone(), channels: config.channels.unwrap(), pending: None }))
    }
}
impl Decoder for MockDecoder {
    /// Each frame decodes to its number (from 1) in every sample.
    fn submit(&mut self, au: EncodedAu<'_>) -> Result<SubmitStatus, DecoderError> {
        self.packets.borrow_mut().push(au.bytes.to_vec());
        let value = self.packets.borrow().len() as i16;
        let samples = vec![value; 1152 * self.channels as usize];
        self.pending = Some(AudioFrame { samples, channels: self.channels, sample_rate: 44100, pts: None });
        Ok(SubmitStatus::Accepted)
    }
    fn receive(&mut self) -> Result<Receive, DecoderError> {
        Ok(self.pending.take().map_or(Receive::NeedInput, Receive::Audio))
    }
    fn begin_drain(&mut self) -> Result<(), DecoderError> {
        Ok(())
    }
    fn reset(&mut self) -> Result<(), DecoderError> {
        self.pending = None;
        Ok(())
    }
}

fn runtime() -> (Kernel, Cpu, Memory, Packets) {
    let mut cpu = Cpu::new(0x0880_4000);
    let mut memory = Memory::new();
    let mut kernel = Kernel::boot(&mut cpu, &mut memory, &[], 0).unwrap();
    let packets = Rc::new(RefCell::new(Vec::new()));
    kernel.mp3.attach_decoder(Box::new(MockFactory(packets.clone())));
    (kernel, cpu, memory, packets)
}

fn call(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, nid: u32, args: &[u32]) -> u32 {
    c.r[4..8].fill(0);
    c.r[4..4 + args.len()].copy_from_slice(args);
    let import = Import { library: "sceMp3".into(), nid, stub: 0x0880_1000 };
    assert!(Kernel::supports(&import), "{nid:08x}");
    k.invoke(&import, c, m).unwrap();
    c.r[2]
}

/// sceMp3ReserveMp3Handle's argument block.
fn reserve(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, end: u32, sizes: (u32, u32), buffers: (u32, u32)) -> u32 {
    let words = [0, 0, end, 0, buffers.0, sizes.0, buffers.1, sizes.1];
    for (index, word) in words.iter().enumerate() {
        m.write_u32(ARGS + index as u32 * 4, *word).unwrap();
    }
    call(k, c, m, RESERVE, &[ARGS])
}

/// A file of `frames` frames after `junk` bytes that are no frame header.
fn file(junk: usize, frames: usize) -> Vec<u8> {
    let mut bytes = vec![0x11; junk];
    for n in 0..frames {
        let mut frame = vec![n as u8 & 0x7f; FRAME_BYTES];
        frame[..4].copy_from_slice(&FRAME);
        bytes.extend(frame);
    }
    bytes
}

/// Adds what GetInfoToAddStreamData asks for, as a game does: (bytes added, file offset).
fn feed(k: &mut Kernel, c: &mut Cpu, m: &mut Memory, file: &[u8]) -> (u32, u32) {
    assert_eq!(call(k, c, m, INFO_TO_ADD, &[0, OUT, OUT + 4, OUT + 8]), 0);
    let (to, size, from) = (m.read_u32(OUT).unwrap(), m.read_u32(OUT + 4).unwrap(), m.read_u32(OUT + 8).unwrap());
    let count = (size as usize).min(file.len() - from as usize);
    m.load(to, &file[from as usize..from as usize + count]).unwrap();
    assert_eq!(call(k, c, m, NOTIFY_ADD, &[0, count as u32]), 0);
    (count as u32, from)
}

#[test]
fn frame_headers_give_the_format_length_and_samples() {
    let stereo = Header::parse(FRAME).unwrap();
    assert_eq!((stereo.version, stereo.layer, stereo.bitrate, stereo.rate, stereo.channels), (3, 1, 128, 44100, 2));
    assert_eq!((stereo.frame_bytes(), stereo.samples()), (417, 1152));
    assert_eq!(Header::parse([0xff, 0xfb, 0x92, 0x00]).unwrap().frame_bytes(), 418, "padded");
    let mono = Header::parse([0xff, 0xf3, 0x80, 0xc0]).unwrap();
    assert_eq!((mono.version, mono.bitrate, mono.rate, mono.channels), (2, 64, 22050, 1));
    assert_eq!((mono.frame_bytes(), mono.samples()), (208, 576), "MPEG-2 layer III");
    for bad in [[0xff, 0xfb, 0xf0, 0x00], [0xff, 0xfb, 0x00, 0x00], [0xff, 0xfb, 0x9c, 0x00], [0xff, 0xeb, 0x90, 0x00]] {
        assert_eq!(Header::parse(bad), None, "{bad:02x?}");
    }
}

#[test]
fn handles_need_the_resource_valid_buffers_and_there_are_two() {
    let (mut k, mut c, mut m, _) = runtime();
    let good = ((8192, 9216), (STREAM, PCM));
    assert_eq!(reserve(&mut k, &mut c, &mut m, 1000, good.0, good.1), NO_RESOURCE, "before InitResource");
    assert_eq!(call(&mut k, &mut c, &mut m, INIT_RESOURCE, &[]), 0);
    assert_eq!(reserve(&mut k, &mut c, &mut m, 1000, (8191, 9216), good.1), 0x8067_1003);
    assert_eq!(reserve(&mut k, &mut c, &mut m, 1000, (8192, 9215), good.1), 0x8067_1003);
    assert_eq!(reserve(&mut k, &mut c, &mut m, 0, good.0, good.1), 0x8067_1003, "the end before the start");
    assert_eq!(reserve(&mut k, &mut c, &mut m, 1000, good.0, (0, PCM)), 0x8067_1002);
    assert_eq!(reserve(&mut k, &mut c, &mut m, 1000, good.0, good.1), 0);
    assert_eq!(reserve(&mut k, &mut c, &mut m, 1000, good.0, good.1), 1);
    assert_eq!(reserve(&mut k, &mut c, &mut m, 1000, good.0, good.1), NO_RESOURCE, "two handles");
    assert_eq!(call(&mut k, &mut c, &mut m, RELEASE, &[1]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, RELEASE, &[1]), 0, "a second release is ignored");
    assert_eq!(call(&mut k, &mut c, &mut m, RELEASE, &[2]), 0x8067_1001);
    assert_eq!(call(&mut k, &mut c, &mut m, DECODE, &[0, OUT]), 0x8067_1103, "not initialized");
    assert_eq!(call(&mut k, &mut c, &mut m, DECODE, &[7, OUT]), 0x8067_1001);
    assert_eq!(call(&mut k, &mut c, &mut m, INIT, &[1]), 0x8067_1102, "not reserved");
    assert_eq!(call(&mut k, &mut c, &mut m, INIT, &[0]), 0x807f_00fd, "no frame header in the stream yet");
    assert_eq!(call(&mut k, &mut c, &mut m, GET_LOOP, &[0]) as i32, -1, "a handle loops for ever");
}

#[test]
fn a_stream_fills_the_buffers_halves_in_turn_and_decodes_a_frame_a_call_to_its_end() {
    let (mut k, mut c, mut m, packets) = runtime();
    let bytes = file(10, 20);
    call(&mut k, &mut c, &mut m, INIT_RESOURCE, &[]);
    assert_eq!(reserve(&mut k, &mut c, &mut m, bytes.len() as u32, (8192, 9216), (STREAM, PCM)), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, CHECK_NEEDED, &[0]), 1);
    assert_eq!(feed(&mut k, &mut c, &mut m, &bytes), (2 * HALF, 0), "both halves at first");
    assert_eq!(m.read_u32(OUT).unwrap(), STREAM + WORK_AREA);
    assert_eq!(call(&mut k, &mut c, &mut m, CHECK_NEEDED, &[0]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, INIT, &[0]), 0);
    let info: Vec<_> = [0x8f45_0998, 0x7f69_6782, 0x8767_7e40, 0x87c2_63d1, 0xae6d_2027, 0x3548_aec8]
        .into_iter()
        .map(|nid| call(&mut k, &mut c, &mut m, nid, &[0]))
        .collect();
    assert_eq!(info, [44100, 2, 128, 1152, 3, 19], "rate, channels, bitrate, samples, version, frames as the PSP estimates");
    assert_eq!(call(&mut k, &mut c, &mut m, SET_LOOP, &[0, 0]), 0);
    let mut added = 2 * HALF;
    for n in 1..=20u32 {
        if call(&mut k, &mut c, &mut m, CHECK_NEEDED, &[0]) == 1 {
            let (count, from) = feed(&mut k, &mut c, &mut m, &bytes);
            assert_eq!(from, added);
            assert_eq!(m.read_u32(OUT).unwrap(), STREAM + WORK_AREA, "the first half again");
            added += count;
            // A half opens only once decoding is past it: the first after the ninth frame (10 + 9 × 417).
            assert_eq!(n, 10);
        }
        assert_eq!(call(&mut k, &mut c, &mut m, DECODE, &[0, OUT + 16]), 4608, "frame {n}");
        let out = m.read_u32(OUT + 16).unwrap();
        assert_eq!(out, PCM + (n - 1) % 2 * 4608, "the PCM buffer's halves in turn");
        assert_eq!(m.read_u16(out).unwrap(), n as u16);
    }
    assert_eq!(added as usize, bytes.len());
    assert_eq!(call(&mut k, &mut c, &mut m, SUM_DECODED, &[0]), 20 * 1152);
    assert_eq!(call(&mut k, &mut c, &mut m, DECODE, &[0, OUT + 16]), 0, "the end");
    assert_eq!(packets.borrow().len(), 20);
    assert!(packets.borrow().iter().enumerate().all(|(n, p)| p.len() == FRAME_BYTES && p[4] == n as u8));
}

#[test]
fn a_loop_rewinds_in_the_call_that_decodes_the_last_frame_and_late_data_is_silence() {
    let (mut k, mut c, mut m, packets) = runtime();
    let bytes = file(0, 3);
    call(&mut k, &mut c, &mut m, INIT_RESOURCE, &[]);
    reserve(&mut k, &mut c, &mut m, bytes.len() as u32, (8192, 9216), (STREAM, PCM));
    // One frame and a part of the next.
    m.load(STREAM + WORK_AREA, &bytes[..600]).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, NOTIFY_ADD, &[0, 600]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, INIT, &[0]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, SET_LOOP, &[0, 1]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, DECODE, &[0, 0]), 4608);
    m.load(PCM + 4608, &[0x55; 4608]).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, DECODE, &[0, 0]), 4608, "the next frame is not all there");
    assert_eq!(m.read_copy(PCM + 4608, 4608).unwrap(), vec![0; 4608], "silence instead");
    assert_eq!(call(&mut k, &mut c, &mut m, SUM_DECODED, &[0]), 1152);
    m.load(STREAM + WORK_AREA + 600, &bytes[600..]).unwrap();
    assert_eq!(call(&mut k, &mut c, &mut m, NOTIFY_ADD, &[0, bytes.len() as u32 - 600]), 0);
    assert_eq!(call(&mut k, &mut c, &mut m, DECODE, &[0, 0]), 4608);
    assert_eq!(call(&mut k, &mut c, &mut m, DECODE, &[0, 0]), 4608, "the last frame, and the loop");
    assert_eq!(call(&mut k, &mut c, &mut m, SUM_DECODED, &[0]), 0, "the sum starts again");
    assert_eq!(call(&mut k, &mut c, &mut m, GET_LOOP, &[0]), 0);
    assert_eq!(feed(&mut k, &mut c, &mut m, &bytes).1, 0, "loading starts from the file's start");
    for _ in 0..3 {
        assert_eq!(call(&mut k, &mut c, &mut m, DECODE, &[0, 0]), 4608);
    }
    assert_eq!(call(&mut k, &mut c, &mut m, DECODE, &[0, 0]), 0);
    assert_eq!(packets.borrow().len(), 6);
}

#[test]
fn the_cores_own_decoder_plays_a_lame_stream_through_scemp3_as_ffmpeg_decodes_it() {
    // tools/generate-mp3-fixture.py's MPEG-1 stereo stream (CC0) and FFmpeg's samples of it.
    let bytes = include_bytes!("fixtures/mp3/stereo.mp3");
    let expected: Vec<i16> =
        include_bytes!("fixtures/mp3/stereo.s16").chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    let mut cpu = Cpu::new(0x0880_4000);
    let mut memory = Memory::new();
    let mut kernel = Kernel::boot(&mut cpu, &mut memory, &[], 0).unwrap();
    kernel.mp3.attach_decoder(Box::new(psp::codecs::Codecs));
    let (k, c, m) = (&mut kernel, &mut cpu, &mut memory);
    call(k, c, m, INIT_RESOURCE, &[]);
    assert_eq!(reserve(k, c, m, bytes.len() as u32, (8192, 9216), (STREAM, PCM)), 0);
    feed(k, c, m, bytes);
    assert_eq!(call(k, c, m, INIT, &[0]), 0);
    assert_eq!(call(k, c, m, SET_LOOP, &[0, 0]), 0);
    let mut decoded = Vec::new();
    loop {
        if call(k, c, m, CHECK_NEEDED, &[0]) == 1 {
            feed(k, c, m, bytes);
        }
        let length = call(k, c, m, DECODE, &[0, OUT + 16]);
        if length == 0 {
            break;
        }
        let out = m.read_u32(OUT + 16).unwrap();
        decoded.extend((0..length / 2).map(|i| m.read_u16(out + i * 2).unwrap() as i16));
    }
    assert_eq!(decoded.len(), expected.len(), "every frame, 1152 stereo samples each");
    assert!(decoded.iter().zip(&expected).all(|(a, b)| (i32::from(*a) - i32::from(*b)).abs() <= 1));
    assert!(decoded.iter().any(|&v| v.unsigned_abs() > 10000), "music, not silence");
}
