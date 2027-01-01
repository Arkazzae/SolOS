//! The GL renderer's own clear-and-take round trip. It runs only where an OpenGL ES
//! context opens (a board, or a server with Mesa); elsewhere it says so and passes.

use psp::ge::{Renderer, Surface};
use psp_gl::context::Kind;

fn surface() -> Surface {
    Surface {
        frame: 0x0400_0000,
        stride: 512 * 4,
        depth: 0x0420_1000,
        depth_stride: 512 * 2,
    }
}

#[test]
fn clears_round_trip_through_the_gpu() {
    let renderer = match psp_gl::GlRenderer::open(Kind::Surfaceless) {
        Ok(renderer) => renderer,
        Err(error) => {
            println!("no OpenGL ES context: {error}");
            return;
        }
    };
    let mut renderer = renderer;
    let surface = surface();

    // A colour-and-depth clear: the pixels and the stored depth come back unchanged.
    renderer.clear(surface, [0, 0, 2, 2], [18, 52, 86, 171], 0x701, 16);
    let mut pixels = vec![0u8; 2 * 2 * 4];
    let mut depths = vec![0u16; 2 * 2];
    renderer.take(surface, [0, 0, 2, 2], &mut pixels, Some(&mut depths));
    assert_eq!(pixels, [18, 52, 86, 171].repeat(4));
    assert_eq!(depths, [16, 16, 16, 16]);

    // Two rows of another colour and depth: the flip must keep the GE's top-down rows.
    renderer.clear(surface, [0, 0, 4, 2], [1, 2, 3, 4], 0x701, 100);
    renderer.clear(surface, [0, 2, 4, 4], [5, 6, 7, 8], 0x701, 200);
    let mut pixels = vec![0u8; 4 * 4 * 4];
    let mut depths = vec![0u16; 4 * 4];
    renderer.take(surface, [0, 0, 4, 4], &mut pixels, Some(&mut depths));
    assert!(pixels[..4 * 4 * 2].iter().all(|byte| *byte == 1 || *byte == 2 || *byte == 3 || *byte == 4));
    assert!(pixels[4 * 4 * 2..].iter().all(|byte| *byte == 5 || *byte == 6 || *byte == 7 || *byte == 8));
    assert!(depths[..8].iter().all(|value| *value == 100));
    assert!(depths[8..].iter().all(|value| *value == 200));

    // A depth-only clear keeps the colours: the masks must not let the colour out.
    renderer.clear(surface, [1, 1, 3, 3], [255, 255, 255, 255], 0x401, 4321);
    let mut pixels = vec![0u8; 4 * 4 * 4];
    let mut depths = vec![0u16; 4 * 4];
    renderer.take(surface, [0, 0, 4, 4], &mut pixels, Some(&mut depths));
    assert!(pixels[4 * 4 + 4..4 * 4 + 12].iter().all(|byte| *byte != 255), "the colour of a depth-only clear leaked");
    assert_eq!(&depths[5..6], &[4321]);
    assert_eq!(&depths[6..7], &[4321]);
    assert_eq!(&depths[9..10], &[4321]);
    assert_eq!(&depths[10..11], &[4321]);

    // The whole screen at the GE's own stride, as a game clears it.
    let (width, height) = (512, 272);
    let mut data = vec![0u8; (width * height) as usize * 4];
    let mut depths = vec![0u16; (width * height) as usize];
    renderer.clear(
        surface,
        [0, 0, width, height],
        [9, 8, 7, 6],
        0x701,
        1234,
    );
    renderer.take(surface, [0, 0, width, height], &mut data, Some(&mut depths));
    assert!(data.chunks_exact(4).all(|pixel| pixel == [9, 8, 7, 6]));
    assert!(depths.iter().all(|value| *value == 1234));

    // The depths of every 16th step survive the round trip through 16-bit precision.
    renderer.clear(surface, [0, 0, 256, 16], [0, 0, 0, 0], 0x401, 0);
    let mut exact = true;
    let mut pixels = vec![0u8; 256 * 16 * 4];
    let mut depths = vec![0u16; 256 * 16];
    for step in 0..16u16 {
        renderer.clear(surface, [0, 0, 256, 16], [0, 0, 0, 0], 0x401, step * 4096 + 3);
        renderer.take(surface, [0, 0, 256, 16], &mut pixels, Some(&mut depths));
        exact &= depths.iter().all(|value| *value == step * 4096 + 3);
    }
    assert!(exact, "a 16-bit depth did not survive the GPU round trip");
}

/// The combine and the blend as the rows do them, worked out on the CPU for the round
/// trip's expectation: the shader must answer the very same integers.
fn reference(draw: &psp::ge::SpriteDraw, x: i32, y: i32) -> [u8; 4] {
    let [left, top, _, _] = draw.rect;
    let texel = &draw.texture.rgba
        [(usize::from(draw.rows[(y - top) as usize]) * usize::from(draw.texture.width)
            + usize::from(draw.columns[(x - left) as usize]))
            * 4..][..4];
    let mode = draw.combine;
    let alpha_bit = mode & 0x100 != 0;
    let mut color = [0u8; 4];
    for channel in 0..3 {
        let f = u32::from(draw.color[channel]);
        let t = u32::from(texel[channel]);
        let mut value = match mode & 7 {
            0 => f * t / 255,
            1 if alpha_bit => (f * (255 - u32::from(texel[3])) + t * u32::from(texel[3])) / 255,
            1 | 3 => t,
            2 => (f * (255 - t) + u32::from(draw.constant[channel]) * t) / 255,
            _ => (f + t).min(255),
        } as u8;
        if mode & 0x1_0000 != 0 {
            value = value.saturating_mul(2);
        }
        color[channel] = value;
    }
    color[3] = if !alpha_bit {
        draw.color[3]
    } else {
        match mode & 7 {
            1 => draw.color[3],
            3 => texel[3],
            _ => (u32::from(draw.color[3]) * u32::from(texel[3]) / 255) as u8,
        }
    };
    if let Some(blend) = &draw.blend {
        let width = (draw.rect[2] - draw.rect[0]) as usize;
        let dest = &blend.dest[((y - top) as usize * width + (x - left) as usize) * 4..][..4];
        let a = u32::from(color[3]);
        for channel in 0..3 {
            let factor = if blend.fixed {
                u32::from(blend.fixed_rgb[channel])
            } else {
                255 - a
            };
            let source = u32::from(color[channel]) * a / 255;
            let previous = u32::from(dest[channel]) * factor / 255;
            color[channel] = (source + previous).min(255) as u8;
        }
    }
    color
}

fn image(width: u16, height: u16, rgba: Vec<u8>) -> std::sync::Arc<psp::ge::TextureImage> {
    std::sync::Arc::new(psp::ge::TextureImage { rgba, width, height })
}

#[test]
fn textured_sprites_round_trip_through_the_gpu() {
    let renderer = match psp_gl::GlRenderer::open(Kind::Surfaceless) {
        Ok(renderer) => renderer,
        Err(error) => {
            println!("no OpenGL ES context: {error}");
            return;
        }
    };
    let mut renderer = renderer;
    let surface = surface();

    // A 4x4 texture whose every texel differs in all four channels.
    let rgba: Vec<u8> = (0..16u32)
        .flat_map(|i| [(i * 13 + 5) as u8, (i * 61 + 9) as u8, (i * 97 + 200) as u8, (i * 31 + 40) as u8])
        .collect();
    let texture = image(4, 4, rgba);

    for (name, draw) in [
        (
            "replace",
            psp::ge::SpriteDraw {
                rect: [0, 0, 5, 5],
                columns: vec![0, 1, 2, 3, 0],
                rows: vec![0, 2, 1, 3, 0],
                texture: std::sync::Arc::clone(&texture),
                color: [0xff, 0x80, 0x40, 0x20],
                combine: 0x103,
                constant: [0; 4],
                blend: None,
            },
        ),
        (
            "modulate doubled",
            psp::ge::SpriteDraw {
                rect: [1, 1, 6, 6],
                columns: vec![3, 2, 1, 0, 3],
                rows: vec![3, 1, 2, 0, 3],
                texture: std::sync::Arc::clone(&texture),
                color: [0x90, 0x77, 0x3c, 0xff],
                combine: 0x0001_0000,
                constant: [0; 4],
                blend: None,
            },
        ),
        (
            "decal over a destination",
            psp::ge::SpriteDraw {
                rect: [2, 0, 7, 4],
                columns: vec![1, 0, 3, 2, 1],
                rows: vec![2, 3, 0, 1],
                texture: std::sync::Arc::clone(&texture),
                color: [0x50, 0x60, 0x70, 0xff],
                combine: 0x101,
                constant: [0; 4],
                blend: Some(psp::ge::SpriteBlend {
                    fixed: false,
                    fixed_rgb: [0; 3],
                    dest: (0..20u32)
                        .flat_map(|i| [(i * 47 + 11) as u8, (i * 13 + 3) as u8, (i * 71) as u8, 255])
                        .collect(),
                }),
            },
        ),
        (
            "blend to the fixed colour",
            psp::ge::SpriteDraw {
                rect: [0, 4, 4, 8],
                columns: vec![2, 3, 0, 1],
                rows: vec![1, 0, 3, 2],
                texture: std::sync::Arc::clone(&texture),
                color: [0x21, 0x43, 0x65, 0x87],
                combine: 0x102,
                constant: [0xc0, 0x40, 0x80, 0],
                blend: Some(psp::ge::SpriteBlend {
                    fixed: true,
                    fixed_rgb: [0x30, 0x50, 0x60],
                    dest: (0..16u32)
                        .flat_map(|i| [(i * 29) as u8, (i * 53 + 9) as u8, (i * 11 + 200) as u8, 128])
                        .collect(),
                }),
            },
        ),
    ] {
        renderer.sprite(surface, &draw);
        let [left, top, right, bottom] = draw.rect;
        let (width, height) = ((right - left) as usize, (bottom - top) as usize);
        let mut pixels = vec![0u8; width * height * 4];
        renderer.take(surface, draw.rect, &mut pixels, None);
        for y in top..bottom {
            for x in left..right {
                let want = reference(&draw, x, y);
                let at = ((y - top) as usize * width + (x - left) as usize) * 4;
                assert_eq!(
                    &pixels[at..at + 3],
                    &want[..3],
                    "{name}: pixel ({x}, {y}) differs beyond its alpha"
                );
            }
        }
    }
}
