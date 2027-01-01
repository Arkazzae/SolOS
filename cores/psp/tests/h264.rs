use psp::codecs::Codecs;
use psp::h264::{H264, Picture, access_units};
use psp::mpeg::decoder::{Codec, DecoderConfig, DecoderError, DecoderFactory, EncodedAu, Receive, SubmitStatus};

/// Synthetic streams x264 encoded (tools/generate-h264-fixture.py, CC0) and hashes of FFmpeg's pictures.
const DEBLOCKED: &[u8] = include_bytes!("fixtures/h264/deblocked.264");
const DEBLOCKED_HASHES: &str = include_str!("fixtures/h264/deblocked.fnv");
const SLICED: &[u8] = include_bytes!("fixtures/h264/sliced.264");
const SLICED_HASHES: &str = include_str!("fixtures/h264/sliced.fnv");

fn fnv1a(data: impl IntoIterator<Item = u8>) -> u64 {
    data.into_iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3))
}

/// The hash of a picture's visible part, its planes one after another as yuv420p.
fn hash(picture: &Picture) -> u64 {
    let [left, right, top, bottom] = picture.crop.map(|v| v as usize);
    let mut bytes = Vec::new();
    for (index, plane) in picture.planes.iter().enumerate() {
        let shift = usize::from(index > 0);
        let stride = picture.width >> shift;
        for y in (top >> shift)..((picture.height - bottom) >> shift) {
            bytes.extend_from_slice(&plane[y * stride + (left >> shift)..y * stride + ((picture.width - right) >> shift)]);
        }
    }
    fnv1a(bytes)
}

fn expected(hashes: &str) -> Vec<u64> {
    hashes.lines().map(|line| u64::from_str_radix(line, 16).unwrap()).collect()
}

fn decode_all(stream: &[u8]) -> Vec<Picture> {
    let mut decoder = H264::new();
    let mut pictures: Vec<Picture> = access_units(stream).iter().flat_map(|au| decoder.decode(au).unwrap()).collect();
    pictures.extend(decoder.flush());
    pictures
}

#[test]
fn a_deblocked_stream_with_weighted_prediction_decodes_to_ffmpegs_pictures() {
    let pictures = decode_all(DEBLOCKED);
    assert_eq!((pictures[0].width, pictures[0].height), (96, 64));
    assert_eq!(pictures.iter().map(hash).collect::<Vec<_>>(), expected(DEBLOCKED_HASHES));
}

#[test]
fn two_slices_a_picture_and_a_cropped_size_decode_to_ffmpegs_pictures() {
    let pictures = decode_all(SLICED);
    assert_eq!((pictures[0].width, pictures[0].height, pictures[0].crop), (96, 64, [0, 8, 0, 8]));
    assert_eq!(pictures.iter().map(hash).collect::<Vec<_>>(), expected(SLICED_HASHES));
}

#[test]
fn b_frames_in_a_pyramid_with_three_references_decode_to_ffmpegs_pictures_in_display_order() {
    let stream: &[u8] = include_bytes!("fixtures/h264/bframes.264");
    let pictures = decode_all(stream);
    assert_eq!(pictures.len(), 40);
    assert_eq!(pictures.iter().map(hash).collect::<Vec<_>>(), expected(include_str!("fixtures/h264/bframes.fnv")));
}

#[test]
fn the_codec_factory_opens_h264_and_gives_each_access_unit_its_picture_with_its_timestamp() {
    let config = DecoderConfig {
        codec: Codec::H264,
        extradata: Vec::new(),
        channels: None,
        sample_rate: None,
        block_align: None,
        max_width: 720,
        max_height: 576,
    };
    let mut decoder = Codecs.open(config).unwrap();
    let units = access_units(DEBLOCKED);
    for (index, unit) in units.iter().take(3).enumerate() {
        let au = EncodedAu { bytes: unit, id: index as u64, pts: Some(3003 * index as i64), dts: None };
        assert_eq!(decoder.submit(au).unwrap(), SubmitStatus::Accepted);
        let Receive::Video(frame) = decoder.receive().unwrap() else { panic!("a picture") };
        assert_eq!((frame.width, frame.height, frame.strides, frame.pts), (96, 64, [96, 48, 48], Some(3003 * index as i64)));
        assert_eq!(frame.planes[0].len(), 96 * 64);
        let picture = Picture { width: 96, height: 64, planes: frame.planes, crop: [0; 4] };
        assert_eq!(hash(&picture), expected(DEBLOCKED_HASHES)[index], "picture {index}");
    }
    assert_eq!(decoder.receive().unwrap(), Receive::NeedInput);
}

#[test]
fn a_slice_before_its_parameter_sets_is_an_error_and_a_p_picture_with_no_reference_still_gives_a_picture() {
    let units = access_units(DEBLOCKED);
    let mut decoder = H264::new();
    // The second access unit is a P picture; its parameter sets came with the first.
    assert!(decoder.decode(&units[1]).is_err(), "no parameter sets yet");
    assert_eq!(decoder.decode(&units[0]).unwrap().len(), 1);
    let mut fresh = H264::new();
    let mut headers = units[0].clone();
    // The first NAL units are the SPS and PPS; keep them and add the P picture: no reference picture.
    let slice_at = headers.windows(5).position(|w| w[..4] == [0, 0, 0, 1] && w[4] & 31 == 5).unwrap();
    headers.truncate(slice_at);
    headers.extend_from_slice(&units[1]);
    // As after a seek into a stream: the picture is concealed, not dropped.
    let pictures = fresh.decode(&headers).unwrap();
    assert_eq!((pictures[0].width, pictures[0].height), (96, 64));
}

#[test]
fn a_stream_the_decoder_does_not_support_gives_stand_in_pictures_instead_of_errors() {
    // CAVLC, which none of the PSP's movies use: the game goes on with black pictures at the stream's size.
    let stream: &[u8] = include_bytes!("fixtures/h264/cavlc.264");
    let mut decoder = H264::new();
    assert!(matches!(decoder.decode(&access_units(stream)[0]), Err(DecoderError::Unsupported(_))));
    let mut codec = Codecs
        .open(DecoderConfig {
            codec: Codec::H264,
            extradata: Vec::new(),
            channels: None,
            sample_rate: None,
            block_align: None,
            max_width: 720,
            max_height: 576,
        })
        .unwrap();
    for (index, unit) in access_units(stream).iter().enumerate() {
        let au = EncodedAu { bytes: unit, id: index as u64, pts: Some(index as i64), dts: None };
        assert_eq!(codec.submit(au).unwrap(), SubmitStatus::Accepted);
        let Receive::Video(frame) = codec.receive().unwrap() else { panic!("a picture") };
        assert_eq!((frame.width, frame.height, frame.pts), (32, 32, Some(index as i64)));
        assert!(frame.planes[0].iter().all(|&y| y == 16), "black");
    }
}
