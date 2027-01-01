//! PSP block compression. Unlike PC S3TC, the four index bytes precede the
//! RGB565 endpoints, and DXT3/5 alpha data follows the color block. The GE
//! expands compressed RGB by shifting and DXT3 alpha by four bits.
//! Layout cross-check: PPSSPP GPU/Common/TextureDecoder.h (format facts only).

pub(super) fn texel(block: &[u8], format: u32, x: usize, y: usize) -> [u8; 4] {
    let endpoint = |offset| u16::from_le_bytes([block[offset], block[offset + 1]]);
    let expand = |value: u16| {
        [
            ((value >> 11) as u8 & 31) << 3,
            ((value >> 5) as u8 & 63) << 2,
            (value as u8 & 31) << 3,
            255,
        ]
    };
    let low = endpoint(4);
    let high = endpoint(6);
    let first = expand(low);
    let second = expand(high);
    let index = (block[y] >> (x * 2)) & 3;
    let mut color = match index {
        0 => first,
        1 => second,
        2 if low <= high => std::array::from_fn(|channel| {
            ((u16::from(first[channel]) + u16::from(second[channel])) / 2) as u8
        }),
        3 if low <= high => [0; 4],
        _ => {
            let weight = if index == 2 { 2 } else { 1 };
            std::array::from_fn(|channel| {
                ((u16::from(first[channel]) * weight + u16::from(second[channel]) * (3 - weight))
                    / 3) as u8
            })
        }
    };
    if format == 9 {
        let row = endpoint(8 + y * 2);
        color[3] = (((row >> (x * 4)) & 15) << 4) as u8;
    } else if format == 10 {
        let bits = block[8..14]
            .iter()
            .enumerate()
            .fold(0u64, |value, (byte, &part)| {
                value | (u64::from(part) << (byte * 8))
            });
        let index = ((bits >> ((y * 4 + x) * 3)) & 7) as u16;
        let first = u16::from(block[14]);
        let second = u16::from(block[15]);
        color[3] = match index {
            0 => first,
            1 => second,
            6 if first <= second => 0,
            7 if first <= second => 255,
            _ => {
                let denominator = if first > second { 7 } else { 5 };
                let weight = index - 1;
                (first * (denominator - weight) + second * weight) / denominator
            }
        } as u8;
    }
    color
}

#[cfg(test)]
mod tests {
    use super::texel;

    #[test]
    fn psp_dxt1_indices_precede_endpoints_and_use_bgr565() {
        let block = [0xe4, 0xe4, 0xe4, 0xe4, 0x00, 0xf8, 0x1f, 0x00];
        assert_eq!(texel(&block, 8, 0, 0), [248, 0, 0, 255]);
        assert_eq!(texel(&block, 8, 1, 0), [0, 0, 248, 255]);
        assert_eq!(texel(&block, 8, 2, 0), [165, 0, 82, 255]);
        assert_eq!(texel(&block, 8, 3, 0), [82, 0, 165, 255]);
        let transparent = [0xff, 0xff, 0xff, 0xff, 0, 0, 0xff, 0xff];
        assert_eq!(texel(&transparent, 8, 2, 3), [0, 0, 0, 0]);
    }

    #[test]
    fn psp_dxt3_alpha_follows_color_and_expands_to_high_nibble() {
        let block = [0, 0, 0, 0, 0, 0xf8, 0x1f, 0, 0x10, 0xf2, 0, 0, 0, 0, 0, 0];
        assert_eq!(
            (0..4)
                .map(|x| texel(&block, 9, x, 0)[3])
                .collect::<Vec<_>>(),
            [0, 16, 32, 240]
        );
        assert_eq!(texel(&block, 9, 3, 0)[0], 248);
    }

    #[test]
    fn psp_dxt5_reads_48_bit_indices_before_alpha_endpoints() {
        let mut block = [0u8; 16];
        block[4..8].copy_from_slice(&[0, 0xf8, 0x1f, 0]);
        let indices = (1u64 << 3) | (2 << 6) | (7 << 9);
        block[8..14].copy_from_slice(&indices.to_le_bytes()[..6]);
        block[14] = 200;
        block[15] = 100;
        assert_eq!(
            (0..4)
                .map(|x| texel(&block, 10, x, 0)[3])
                .collect::<Vec<_>>(),
            [200, 100, 185, 114]
        );
        block[14] = 0;
        block[15] = 255;
        block[8] = 6 | (7 << 3);
        assert_eq!(texel(&block, 10, 0, 0)[3], 0);
        assert_eq!(texel(&block, 10, 1, 0)[3], 255);
    }
}
