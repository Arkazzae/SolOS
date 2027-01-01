use psp::atrac3plus::{Atrac3plus, Atrac3plusDecoder, FRAME_SAMPLES};
use psp::mpeg::decoder::{Decoder, EncodedAu, Receive, SubmitStatus};

/// Synthetic mono ATRAC3plus frames (tools/generate-atrac3plus-fixture.py, CC0) and FFmpeg's samples of them.
const STREAM: &[u8] = include_bytes!("fixtures/atrac3plus/synthetic.at3");
const EXPECTED: &[u8] = include_bytes!("fixtures/atrac3plus/synthetic.s16");
const BLOCK: usize = 0x118;

fn frames() -> Vec<&'static [u8]> {
    let data = STREAM.windows(4).position(|w| w == b"data").expect("a data chunk") + 8;
    STREAM[data..].chunks_exact(BLOCK).collect()
}

fn expected() -> Vec<i16> {
    EXPECTED.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
}

#[test]
fn synthetic_frames_decode_to_ffmpegs_samples_within_one_step() {
    let mut decoder = Atrac3plus::new(1).unwrap();
    let mut samples = Vec::new();
    for frame in frames() {
        let planes = decoder.decode_frame(frame).unwrap();
        assert_eq!(planes.len(), 1);
        samples.extend(planes[0].iter().map(|v| (v * 32768.0).round().clamp(-32768.0, 32767.0) as i16));
    }
    let expected = expected();
    assert_eq!(samples.len(), expected.len());
    let worst = samples.iter().zip(&expected).map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs()).max().unwrap();
    assert!(worst <= 1, "worst difference {worst}");
    assert!(expected.iter().any(|&v| v.unsigned_abs() > 1000), "the fixture is not silent");
}

#[test]
fn the_codec_interface_gives_a_frames_samples_with_its_timestamp() {
    let mut decoder = Atrac3plusDecoder::new(1, 44100).unwrap();
    let frame = frames()[0];
    let au = EncodedAu { bytes: frame, id: 1, pts: Some(9000), dts: None };
    assert_eq!(decoder.submit(au).unwrap(), SubmitStatus::Accepted);
    let Receive::Audio(audio) = decoder.receive().unwrap() else { panic!("a frame of samples") };
    assert_eq!((audio.channels, audio.sample_rate, audio.pts), (1, 44100, Some(9000)));
    assert_eq!(audio.samples.len(), FRAME_SAMPLES);
    let expected = expected();
    assert!(audio.samples.iter().zip(&expected).all(|(a, b)| (i32::from(*a) - i32::from(*b)).abs() <= 1));
    assert_eq!(decoder.receive().unwrap(), Receive::NeedInput);
    decoder.begin_drain().unwrap();
    assert_eq!(decoder.receive().unwrap(), Receive::Drained);
}

#[test]
fn a_frame_with_its_header_bit_set_or_for_another_layout_is_invalid() {
    let mut decoder = Atrac3plus::new(1).unwrap();
    let mut bad = frames()[0].to_vec();
    bad[0] |= 0x80;
    assert!(decoder.decode_frame(&bad).is_err(), "header bit");
    let mut stereo = Atrac3plus::new(2).unwrap();
    assert!(stereo.decode_frame(frames()[0]).is_err(), "a mono unit in a stereo stream");
    assert!(Atrac3plus::new(3).is_err(), "the PSP's streams have one or two channels");
}

#[test]
fn a_decoder_snapshot_keeps_queued_audio_and_overlap_history() {
    let mut source: Box<dyn Decoder> = Box::new(Atrac3plusDecoder::new(1, 44100).unwrap());
    let blocks = frames();
    let packet = |i: usize| EncodedAu { bytes: blocks[i], id: i as u64, pts: Some(i as i64), dts: None };
    source.submit(packet(0)).unwrap();
    let bytes = savestate::snapshot::encode(b"PSPaudio", &source);
    let mut restored: Box<dyn Decoder> = savestate::snapshot::decode(b"PSPaudio", &bytes).unwrap();
    assert_eq!(source.receive().unwrap(), restored.receive().unwrap());
    source.submit(packet(1)).unwrap();
    restored.submit(packet(1)).unwrap();
    assert_eq!(source.receive().unwrap(), restored.receive().unwrap());
}
