//! Decodes an MP3 file (Layer III frames, an ID3v2 tag before them skipped) with the core's decoder into raw
//! 32-bit float samples, interleaved, for comparing with another decoder:
//!
//! `cargo run --release -p psp --example mp3-decode -- music.mp3 out.f32`
//! `ffmpeg -i music.mp3 -f f32le reference.f32`

use psp::mp3dec::{Mp3, frame_length};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let file = std::fs::read(&args[1]).expect("an MP3 file");
    let mut at = 0;
    if file.starts_with(b"ID3") && file.len() >= 10 {
        let size = file[6..10].iter().fold(0usize, |size, &byte| size << 7 | usize::from(byte & 0x7f));
        at = 10 + size;
    }
    let mut decoder = Mp3::new();
    let mut out = Vec::new();
    let (mut frames, mut errors, mut skipped) = (0, 0, 0);
    while at + 4 <= file.len() {
        let Some(length) = frame_length(&file[at..]).filter(|&length| at + length <= file.len()) else {
            at += 1;
            skipped += 1;
            continue;
        };
        match decoder.decode_frame(&file[at..at + length]) {
            Ok((samples, _, _)) => out.extend(samples.iter().flat_map(|sample| sample.to_le_bytes())),
            Err(error) => {
                errors += 1;
                if errors <= 5 {
                    eprintln!("frame {frames}: {error}");
                }
            }
        }
        frames += 1;
        at += length;
    }
    std::fs::write(&args[2], &out).expect("writing the samples");
    eprintln!("{frames} frames, {errors} errors, {skipped} bytes skipped");
}
