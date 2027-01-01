//! VI scanout from the external YUYV framebuffer in main RAM.
//! This is independent of the EFB used by the GX rasterizer.

use crate::{GameCube, MemoryError};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideoFrame {
    pub width: usize,
    pub height: usize,
    /// Packed RGB, 0x00RRGGBB.
    pub pixels: Vec<u32>,
}

impl GameCube {
    /// Decode the VI's current field. `None` means display is disabled or the
    /// guest has not configured a framebuffer geometry yet.
    pub fn frame_rgb(&self) -> Result<Option<VideoFrame>, MemoryError> {
        let mut pixels = Vec::new();
        let size = self.scanout(&mut pixels, |row, out| {
            decode(row, out, |r, g, b| (r << 16) | (g << 8) | b);
        })?;
        Ok(size.map(|(width, height)| VideoFrame { width, height, pixels }))
    }

    /// Decode directly into the host's reusable RGB565 picture. If the VI is
    /// disabled, unconfigured or invalid, the previous picture is untouched.
    pub fn frame_rgb565(&self, out: &mut Vec<u16>) -> Result<Option<(usize, usize)>, MemoryError> {
        #[cfg(target_arch = "x86_64")]
        if is_x86_feature_detected!("avx2") {
            // Safety: the CPU supports the vector instructions used in this row loop.
            return self.scanout(out, |row, dst| unsafe { avx2_row(row, dst) });
        }
        self.scanout(out, rgb565_row)
    }

    fn scanout<T: Copy + Default>(
        &self,
        pixels: &mut Vec<T>,
        decode_row: impl Fn(&[u8], &mut [T]),
    ) -> Result<Option<(usize, usize)>, MemoryError> {
        let devices = &self.memory.devices;
        if self.memory.read_u16(0xcc00_2002)? & 1 == 0 {
            return Ok(None);
        }
        let width = devices.xfb_width();
        let height = devices.xfb_height();
        let stride = devices.xfb_stride();
        if width == 0 || height == 0 || stride == 0 {
            return Ok(None);
        }
        let mut address = devices.xfb_address();
        if width > 1024 || height > 1024 || stride < width * 2 || width & 1 != 0 {
            return Err(MemoryError::Device {
                address: 0xcc00_2048,
                message: "invalid VI framebuffer geometry".into(),
            });
        }
        // Interlaced, with the bottom field one line below the top one: a
        // whole frame of twice the lines, as most games keep their picture.
        let (top, bottom) = devices.xfb_fields();
        let (mut stride, mut height) = (stride, height);
        if devices.interlaced() && stride % 2 == 0 && bottom == top + stride as u32 / 2 && stride / 2 >= width * 2 {
            (address, stride, height) = (top, stride / 2, height * 2);
        }
        devices.gx.wait_for_copy(address, stride * height);
        let bytes = self.memory.read_bytes(address, stride * height)?;
        pixels.resize(width * height, T::default());
        for (row, out) in bytes.chunks_exact(stride).zip(pixels.chunks_exact_mut(width)) {
            decode_row(&row[..width * 2], out);
        }
        Ok(Some((width, height)))
    }
}

#[inline(always)]
fn decode<T>(row: &[u8], out: &mut [T], pack: impl Fn(u32, u32, u32) -> T) {
    for (pair, dst) in row.chunks_exact(4).zip(out.chunks_exact_mut(2)) {
        // Both luminance samples share the same chroma.
        let d = i32::from(pair[1]) - 128;
        let e = i32::from(pair[3]) - 128;
        let (r, g, b) = (409 * e, -100 * d - 208 * e, 516 * d);
        let pixel = |y: u8| {
            let c = 298 * (i32::from(y) - 16) + 128;
            let channel = |chroma: i32| ((c + chroma) >> 8).clamp(0, 255) as u32;
            pack(channel(r), channel(g), channel(b))
        };
        dst[0] = pixel(pair[0]);
        dst[1] = pixel(pair[2]);
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn avx2_row(row: &[u8], out: &mut [u16]) {
    use std::arch::x86_64::*;
    let mut groups = row.chunks_exact(32);
    let mut dst = out.chunks_exact_mut(16);
    let splat = _mm256_set1_epi32;
    let mask = splat(255);
    let zero = splat(0);
    for (src, pixels) in groups.by_ref().zip(dst.by_ref()) {
        // Eight little-endian Y0 U Y1 V words, one pixel pair per lane.
        // Safety: the chunks each contain exactly 32 bytes. Neither load
        // nor store requires alignment.
        let input = unsafe { _mm256_loadu_si256(src.as_ptr().cast()) };
        let byte = |v| _mm256_and_si256(v, mask);
        let d = _mm256_sub_epi32(byte(_mm256_srli_epi32::<8>(input)), splat(128));
        let e = _mm256_sub_epi32(_mm256_srli_epi32::<24>(input), splat(128));
        let r = _mm256_mullo_epi32(e, splat(409));
        let g = _mm256_add_epi32(_mm256_mullo_epi32(d, splat(-100)), _mm256_mullo_epi32(e, splat(-208)));
        let b = _mm256_mullo_epi32(d, splat(516));
        let pixel = |y| {
            let c = _mm256_add_epi32(_mm256_mullo_epi32(byte(y), splat(298)), splat(128 - 16 * 298));
            let scaled = |chroma| _mm256_max_epi32(zero, _mm256_add_epi32(c, chroma));
            let five = |chroma| _mm256_min_epi32(_mm256_srli_epi32::<11>(scaled(chroma)), splat(31));
            let green = _mm256_min_epi32(_mm256_srli_epi32::<10>(scaled(g)), splat(63));
            _mm256_or_si256(
                _mm256_slli_epi32::<11>(five(r)),
                _mm256_or_si256(_mm256_slli_epi32::<5>(green), five(b)),
            )
        };
        let pair = _mm256_or_si256(
            pixel(input),
            _mm256_slli_epi32::<16>(pixel(_mm256_srli_epi32::<16>(input))),
        );
        unsafe { _mm256_storeu_si256(pixels.as_mut_ptr().cast(), pair) };
    }
    rgb565_row(groups.remainder(), dst.into_remainder());
}

fn rgb565_row(row: &[u8], out: &mut [u16]) {
    decode(row, out, |r, g, b| ((r >> 3) << 11 | (g >> 2) << 5 | (b >> 3)) as u16);
}

#[cfg(all(test, target_arch = "x86_64"))]
#[test]
fn avx2_matches_every_scalar_yuv_triple_and_short_rows() {
    if !is_x86_feature_detected!("avx2") {
        return;
    }
    let mut row = [0; 512];
    let mut pixels = [0; 256];
    let mut expected = [0; 256];
    for u in 0..=255u8 {
        for v in 0..=255u8 {
            for (i, pair) in row.chunks_exact_mut(4).enumerate() {
                let y = (2 * i) as u8;
                pair.copy_from_slice(&[y, u, y + 1, v]);
            }
            rgb565_row(&row, &mut expected);
            // Safety: the runtime AVX2 check above covers both calls.
            unsafe { avx2_row(&row, &mut pixels) };
            assert_eq!(pixels, expected, "u={u}, v={v}");
        }
    }
    for width in [2, 14, 16, 30, 254] {
        pixels.fill(0);
        unsafe { avx2_row(&row[..2 * width], &mut pixels[..width]) };
        assert_eq!(&pixels[..width], &expected[..width]);
        assert!(pixels[width..].iter().all(|&p| p == 0));
    }
}
