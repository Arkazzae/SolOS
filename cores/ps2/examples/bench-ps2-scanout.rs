//! Isolate GS display cost from the CPU, rasterizer, disc and host display.
//! cargo run --release -p ps2 --example bench-ps2-scanout
use ps2::gs::{Gs, GsError};
use std::{hint::black_box, time::Instant};

fn main() -> Result<(), GsError> {
    const FIELDS: usize = 240;
    let mut gs = Gs::new();
    // Two independent 640x448 images at a 704-pixel pitch. The second
    // circuit starts three pixels into the row to exercise cropped ends.
    for y in 0..448u32 {
        for x in 0..704u32 {
            let colour = (x + 704 * y).wrapping_mul(0x9e37_79b9);
            gs.write_pixel(0, 704, 0, x, y, colour)?;
            gs.write_pixel(2 << 20, 704, 0, x, y, !colour)?;
        }
    }
    gs.write_hw(0x20, 1)?;
    gs.write_hw(0x90, 256 | (11 << 9) | (3 << 32))?;
    for reg in [0x80, 0xa0] {
        gs.write_hw(reg, (639 << 32) | (447 << 44))?;
    }
    println!("mode\tus/field\teven+odd checksum");
    for (mode, format, circuits) in [
        ("CT32", 0, 1),
        ("CT24", 1, 1),
        ("CT16", 2, 1),
        ("CT16S", 10, 1),
        ("merge", 0, 3),
    ] {
        gs.write_hw(0, circuits)?;
        gs.write_hw(0x70, (11 << 9) | (format << 15))?;
        let mut checksum = 0u32;
        for _ in 0..2 {
            let frame = gs.display_frame()?;
            assert_eq!((frame.width, frame.height), (640, 224));
            for pixel in frame.pixels {
                checksum = (checksum ^ pixel).wrapping_mul(0x0100_0193);
            }
            gs.vblank();
        }
        let start = Instant::now();
        for _ in 0..FIELDS {
            black_box(gs.display_frame()?);
            gs.vblank();
        }
        let micros = start.elapsed().as_secs_f64() * 1e6 / FIELDS as f64;
        println!("{mode}\t{micros:.2}\t{checksum:08x}");
    }
    Ok(())
}
