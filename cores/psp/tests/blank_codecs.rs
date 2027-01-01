use psp::mpeg::blank::Blank;
use psp::mpeg::decoder::{Codec, DecoderConfig, DecoderError, DecoderFactory, EncodedAu, Receive, SubmitStatus};

const FIRST: &[u8] = include_bytes!("fixtures/mpeg/au-0.bin");
const SECOND: &[u8] = include_bytes!("fixtures/mpeg/au-1.bin");

fn config(codec: Codec, channels: Option<u16>) -> DecoderConfig {
    DecoderConfig {
        codec,
        extradata: Vec::new(),
        channels,
        sample_rate: Some(44100),
        block_align: Some(384),
        max_width: 720,
        max_height: 576,
    }
}

fn au(bytes: &[u8], id: u64) -> EncodedAu<'_> {
    EncodedAu { bytes, id, pts: Some(id as i64 * 3003), dts: None }
}

#[test]
fn atrac_blocks_decode_to_one_silent_frame_each() {
    for (codec, samples) in [(Codec::Atrac3, 1024), (Codec::Atrac3Plus, 2048)] {
        let mut decoder = Blank.open(config(codec, Some(2))).unwrap();
        assert_eq!(decoder.receive().unwrap(), Receive::NeedInput);
        assert_eq!(decoder.submit(au(&[0; 384], 1)).unwrap(), SubmitStatus::Accepted);
        assert_eq!(decoder.submit(au(&[0; 384], 2)).unwrap(), SubmitStatus::Accepted);
        for pts in [3003, 6006] {
            let Receive::Audio(frame) = decoder.receive().unwrap() else { panic!("no audio frame") };
            assert_eq!((frame.channels, frame.sample_rate, frame.pts), (2, 44100, Some(pts)));
            assert_eq!(frame.samples.len(), samples * 2);
            assert!(frame.samples.iter().all(|&sample| sample == 0));
        }
        assert_eq!(decoder.receive().unwrap(), Receive::NeedInput);
        decoder.begin_drain().unwrap();
        assert_eq!(decoder.receive().unwrap(), Receive::Drained);
    }
    assert!(Blank.open(config(Codec::Atrac3Plus, None)).is_err());
}

#[test]
fn h264_access_units_decode_to_black_pictures_at_the_stream_size() {
    let mut decoder = Blank.open(config(Codec::H264, None)).unwrap();
    assert_eq!(decoder.submit(au(SECOND, 0)).unwrap(), SubmitStatus::Accepted);
    assert!(
        matches!(decoder.receive(), Err(DecoderError::InvalidData(_))),
        "a picture before any SPS has no size and is reported as corrupt when received"
    );
    assert_eq!(decoder.submit(au(FIRST, 1)).unwrap(), SubmitStatus::Accepted);
    assert_eq!(decoder.submit(au(SECOND, 2)).unwrap(), SubmitStatus::Accepted);
    for pts in [3003, 6006] {
        let Receive::Video(frame) = decoder.receive().unwrap() else { panic!("no picture") };
        assert_eq!((frame.width, frame.height, frame.pts), (80, 64, Some(pts)));
        assert_eq!((frame.crop.right, frame.crop.bottom), (14, 14));
        assert_eq!(frame.planes[0].len(), 80 * 64);
        assert!(frame.planes[0].iter().all(|&y| y == 16));
        assert!(frame.planes[1].iter().chain(&frame.planes[2]).all(|&c| c == 128));
    }
    decoder.reset().unwrap();
    assert_eq!(decoder.receive().unwrap(), Receive::NeedInput);
}
