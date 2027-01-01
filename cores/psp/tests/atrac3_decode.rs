use psp::atrac3::{Atrac3, Atrac3Decoder, FRAME_SAMPLES};
use psp::mpeg::decoder::{Decoder, EncodedAu, Receive, SubmitStatus};

/// The synthetic ATRAC3 stream (tools/generate-atrac-fixture.py, CC0) and FFmpeg's samples of its first frames.
const STREAM: &[u8] = include_bytes!("fixtures/atrac-own.at3");
const EXPECTED: &[u8] = include_bytes!("fixtures/atrac-own.s16");
const BLOCK: usize = 384;

fn frames() -> Vec<&'static [u8]> {
    let data = STREAM.windows(4).position(|w| w == b"data").expect("a data chunk") + 8;
    STREAM[data..].chunks_exact(BLOCK).collect()
}

/// The fmt chunk's bytes after its 18-byte base: ATRAC3's settings (one channel pair, not joint stereo).
fn extradata() -> &'static [u8] {
    let fmt = STREAM.windows(4).position(|w| w == b"fmt ").unwrap() + 8;
    let size = u16::from_le_bytes([STREAM[fmt + 16], STREAM[fmt + 17]]) as usize;
    &STREAM[fmt + 18..fmt + 18 + size]
}

#[test]
fn the_synthetic_stream_decodes_to_ffmpegs_samples_within_one_step() {
    let mut decoder = Atrac3::new(2, BLOCK, extradata()).unwrap();
    let expected: Vec<i16> = EXPECTED.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
    let mut samples = Vec::new();
    for frame in &frames()[..expected.len() / (FRAME_SAMPLES * 2)] {
        let planes = decoder.decode_frame(frame).unwrap();
        for i in 0..FRAME_SAMPLES {
            for plane in &planes {
                samples.push((plane[i] * 32768.0).round().clamp(-32768.0, 32767.0) as i16);
            }
        }
    }
    assert_eq!(samples.len(), expected.len());
    let worst = samples.iter().zip(&expected).map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs()).max().unwrap();
    assert!(worst <= 1, "worst difference {worst}");
    assert!(expected.iter().any(|&v| v.unsigned_abs() > 100), "the fixture is not silent");
}

#[test]
fn the_codec_interface_gives_interleaved_samples_and_a_bad_unit_is_invalid() {
    let mut decoder = Atrac3Decoder::new(2, BLOCK, extradata(), 44100).unwrap();
    let au = EncodedAu { bytes: frames()[0], id: 1, pts: Some(3000), dts: None };
    assert_eq!(decoder.submit(au).unwrap(), SubmitStatus::Accepted);
    let Receive::Audio(audio) = decoder.receive().unwrap() else { panic!("a frame of samples") };
    assert_eq!((audio.channels, audio.samples.len(), audio.pts), (2, FRAME_SAMPLES * 2, Some(3000)));
    let mut broken = frames()[0].to_vec();
    broken[0] ^= 0xff;
    let mut plain = Atrac3::new(2, BLOCK, extradata()).unwrap();
    assert!(plain.decode_frame(&broken).is_err(), "a sound unit starts with its sync 0x28");
    assert!(Atrac3::new(1, BLOCK, &[1, 0, 0, 16, 0, 0, 1, 0, 1, 0, 1, 0, 0, 0]).is_err(), "joint stereo needs two");
}
