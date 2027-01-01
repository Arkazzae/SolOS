//! Decodes a raw H.264 stream (Annex B, as `ffmpeg -i movie.pmf -map 0:v -c copy -f h264` writes it) with the
//! core's decoder into raw planar YUV 4:2:0 at the coded size, one picture after another, for comparing with
//! another decoder:
//!
//! `cargo run --release -p psp --example h264-decode -- movie.264 out.yuv [pictures]`
//! `ffmpeg -i movie.264 -f rawvideo -pix_fmt yuv420p reference.yuv`

use psp::h264::{H264, access_units};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let stream = std::fs::read(&args[1]).expect("an H.264 stream");
    let limit = args.get(3).map_or(usize::MAX, |n| n.parse().expect("a picture count"));
    let mut decoder = H264::new();
    // "-" streams the pictures to standard output as they are decoded.
    let mut stdout = (args[2] == "-").then(std::io::stdout);
    let mut out = Vec::new();
    let (mut pictures, mut errors) = (0, 0);
    let started = std::time::Instant::now();
    let mut write = |picture: psp::h264::Picture, out: &mut Vec<u8>| {
        for plane in &picture.planes {
            match &mut stdout {
                Some(stdout) => std::io::Write::write_all(stdout, plane).expect("writing a picture"),
                None => out.extend_from_slice(plane),
            }
        }
    };
    for unit in access_units(&stream).iter().take(limit) {
        match decoder.decode(unit) {
            Ok(decoded) => {
                for picture in decoded {
                    write(picture, &mut out);
                    pictures += 1;
                }
            }
            Err(error) => {
                errors += 1;
                if errors <= 5 {
                    eprintln!("access unit {pictures}: {error}");
                }
            }
        }
    }
    for picture in decoder.flush() {
        write(picture, &mut out);
        pictures += 1;
    }
    let elapsed = started.elapsed();
    if args[2] != "-" {
        std::fs::write(&args[2], &out).expect("writing the pictures");
    }
    eprintln!("{pictures} pictures, {errors} errors, {:.1} ms a picture", elapsed.as_secs_f64() * 1000.0 / pictures.max(1) as f64);
}
