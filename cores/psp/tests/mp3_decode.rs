use psp::codecs::Codecs;
use psp::mp3::Header;
use psp::mp3dec::{Mp3, frame_length};
use psp::mpeg::decoder::{Codec, DecoderConfig, DecoderFactory, EncodedAu, Receive, SubmitStatus};

/// Synthetic streams LAME encoded (tools/generate-mp3-fixture.py, CC0) and FFmpeg's samples of them.
const STEREO: &[u8] = include_bytes!("fixtures/mp3/stereo.mp3");
const STEREO_EXPECTED: &[u8] = include_bytes!("fixtures/mp3/stereo.s16");
const MONO: &[u8] = include_bytes!("fixtures/mp3/mono.mp3");
const MONO_EXPECTED: &[u8] = include_bytes!("fixtures/mp3/mono.s16");

fn frames(stream: &[u8]) -> Vec<&[u8]> {
    let mut frames = Vec::new();
    let mut at = 0;
    while at < stream.len() {
        let length = frame_length(&stream[at..]).expect("a frame header");
        frames.push(&stream[at..at + length]);
        at += length;
    }
    frames
}

fn samples(bytes: &[u8]) -> Vec<i16> {
    bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
}

fn to_i16(samples: &[f32]) -> impl Iterator<Item = i16> + '_ {
    samples.iter().map(|v| (v * 32768.0).round().clamp(-32768.0, 32767.0) as i16)
}

fn worst_difference(ours: &[i16], expected: &[i16]) -> i32 {
    assert_eq!(ours.len(), expected.len());
    ours.iter().zip(expected).map(|(a, b)| (i32::from(*a) - i32::from(*b)).abs()).max().unwrap()
}

#[test]
fn mpeg1_mid_side_stereo_with_short_blocks_and_crcs_decodes_to_ffmpegs_samples() {
    let mut decoder = Mp3::new();
    let mut ours = Vec::new();
    for frame in frames(STEREO) {
        let (samples, channels, rate) = decoder.decode_frame(frame).unwrap();
        assert_eq!((samples.len(), channels, rate), (1152 * 2, 2, 44100));
        ours.extend(to_i16(&samples));
    }
    let expected = samples(STEREO_EXPECTED);
    assert!(worst_difference(&ours, &expected) <= 1);
    assert!(expected.iter().any(|&v| v.unsigned_abs() > 10000), "the fixture is not silent");
}

#[test]
fn mpeg2_mono_decodes_to_ffmpegs_samples_in_576_sample_frames() {
    let mut decoder = Mp3::new();
    let mut ours = Vec::new();
    for frame in frames(MONO) {
        let (samples, channels, rate) = decoder.decode_frame(frame).unwrap();
        assert_eq!((samples.len(), channels, rate), (576, 1, 22050));
        ours.extend(to_i16(&samples));
    }
    let expected = samples(MONO_EXPECTED);
    assert!(worst_difference(&ours, &expected) <= 1);
    assert!(expected.iter().any(|&v| v.unsigned_abs() > 5000), "the fixture is not silent");
}

#[test]
fn a_frame_whose_main_data_starts_in_a_frame_never_seen_is_silent_and_later_frames_play() {
    let all = frames(STEREO);
    // Start in the middle: the frame's main data begins in the reservoir it does not have.
    let start = (1..all.len())
        .find(|&i| all[i][4 + 2] != 0 || all[i][4 + 2 + 1] & 0x80 != 0)
        .expect("a frame using the bit reservoir");
    let mut decoder = Mp3::new();
    let (first, _, _) = decoder.decode_frame(all[start]).unwrap();
    assert!(first.iter().all(|&v| v == 0.0), "no main data yet");
    let mut audible = false;
    for frame in &all[start + 1..] {
        let (samples, _, _) = decoder.decode_frame(frame).unwrap();
        audible |= samples.iter().any(|v| v.abs() > 0.1);
    }
    assert!(audible);
}

#[test]
fn the_codec_factory_opens_mp3_and_gives_16_bit_frames_with_timestamps() {
    let config = DecoderConfig {
        codec: Codec::Mp3,
        extradata: Vec::new(),
        channels: Some(2),
        sample_rate: Some(44100),
        block_align: None,
        max_width: 0,
        max_height: 0,
    };
    let mut decoder = Codecs.open(config).unwrap();
    let frame = frames(STEREO)[0];
    assert_eq!(decoder.submit(EncodedAu { bytes: frame, id: 1, pts: Some(3000), dts: None }).unwrap(), SubmitStatus::Accepted);
    let Receive::Audio(audio) = decoder.receive().unwrap() else { panic!("a frame of samples") };
    assert_eq!((audio.channels, audio.sample_rate, audio.pts, audio.samples.len()), (2, 44100, Some(3000), 2304));
    let expected = samples(STEREO_EXPECTED);
    assert!(worst_difference(&audio.samples, &expected[..2304]) <= 1);
    assert_eq!(decoder.receive().unwrap(), Receive::NeedInput);
}

#[test]
fn a_damaged_frame_plays_as_silence_of_its_length_and_one_without_a_header_as_a_stream_frame_of_it() {
    let mut decoder = Codecs.open(DecoderConfig {
        codec: Codec::Mp3,
        extradata: Vec::new(),
        channels: Some(1),
        sample_rate: Some(22050),
        block_align: None,
        max_width: 0,
        max_height: 0,
    })
    .unwrap();
    let mut damaged = frames(MONO)[3].to_vec();
    // big_values past 288: its top three bits are the low bits of the side info's third byte, after
    // main_data_begin (8 bits), the private bit and part2_3_length (12 bits).
    damaged[4 + 2] |= 0x07;
    assert_eq!(decoder.submit(EncodedAu { bytes: &damaged, id: 1, pts: None, dts: None }).unwrap(), SubmitStatus::Accepted);
    let Receive::Audio(audio) = decoder.receive().unwrap() else { panic!("a frame of samples") };
    assert_eq!((audio.channels, audio.samples.len()), (1, 576));
    assert!(audio.samples.iter().all(|&v| v == 0));
    assert_eq!(decoder.submit(EncodedAu { bytes: &[0; 64], id: 2, pts: None, dts: None }).unwrap(), SubmitStatus::Accepted);
    let Receive::Audio(audio) = decoder.receive().unwrap() else { panic!("a frame of samples") };
    assert_eq!((audio.channels, audio.sample_rate, audio.samples.len()), (1, 22050, 1152));
}

#[test]
fn scemp3s_headers_give_every_fixture_frame_the_length_the_decoder_reads() {
    for stream in [STEREO, MONO] {
        for frame in frames(stream) {
            let header = Header::parse(frame[..4].try_into().unwrap()).expect("a header sceMp3 takes");
            assert_eq!(header.frame_bytes() as usize, frame.len());
        }
    }
}
