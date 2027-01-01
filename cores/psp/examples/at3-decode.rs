//! Decodes a RIFF ATRAC3plus or ATRAC3 file (a disc's SND0.AT3 or any .at3) with the core's decoders into raw
//! 32-bit float samples, interleaved, for comparing with another decoder:
//!
//! `cargo run --release -p psp --example at3-decode -- SND0.AT3 out.f32`
//! `ffmpeg -i SND0.AT3 -f f32le reference.f32`

use psp::atrac3::Atrac3;
use psp::atrac3plus::Atrac3plus;
use psp::mpeg::decoder::DecoderError;

/// A decoder's frame function: a frame's bytes to each channel's samples.
type DecodeFrame = Box<dyn FnMut(&[u8]) -> Result<Vec<Vec<f32>>, DecoderError>>;

fn chunk<'a>(file: &'a [u8], id: &[u8; 4]) -> Option<&'a [u8]> {
    let mut at = 12;
    while at + 8 <= file.len() {
        let size = u32::from_le_bytes(file[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = file.get(at + 8..at + 8 + size).unwrap_or(&file[at + 8..]);
        if &file[at..at + 4] == id {
            return Some(body);
        }
        at += 8 + size + (size & 1);
    }
    None
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let file = std::fs::read(&args[1]).expect("an AT3 file");
    assert!(&file[..4] == b"RIFF" && &file[8..12] == b"WAVE", "a RIFF WAVE file");
    let format = chunk(&file, b"fmt ").expect("a fmt chunk");
    let channels = u16::from_le_bytes([format[2], format[3]]);
    let block = u16::from_le_bytes([format[12], format[13]]) as usize;
    let data = chunk(&file, b"data").expect("a data chunk");
    // ATRAC3 has the format tag 0x270 and its settings in the bytes after the base fmt chunk.
    let mut decode: DecodeFrame =
        if u16::from_le_bytes([format[0], format[1]]) == 0x270 {
            let mut decoder = Atrac3::new(channels, block, &format[18..]).expect("an ATRAC3 configuration");
            Box::new(move |frame| decoder.decode_frame(frame))
        } else {
            let mut decoder = Atrac3plus::new(channels).expect("one or two channels");
            Box::new(move |frame| decoder.decode_frame(frame))
        };
    let mut out = Vec::new();
    let (mut frames, mut errors) = (0, 0);
    for frame in data.chunks_exact(block) {
        match decode(frame) {
            Ok(planes) => {
                for i in 0..planes[0].len() {
                    for plane in &planes {
                        out.extend_from_slice(&plane[i].to_le_bytes());
                    }
                }
            }
            Err(error) => {
                errors += 1;
                if errors <= 5 {
                    eprintln!("frame {frames}: {error}");
                }
                out.extend(std::iter::repeat_n(0u8, 1024 * 4 * usize::from(channels)));
            }
        }
        frames += 1;
    }
    std::fs::write(&args[2], &out).expect("writing the samples");
    eprintln!("{frames} frames of {block} bytes, {channels} channels, {errors} errors");
}
