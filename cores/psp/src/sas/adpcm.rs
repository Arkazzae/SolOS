//! Independent decoder for the standard 16-byte, 28-sample Sony VAG block.
//!
//! Format facts and coefficient table:
//! https://psx-spx.consoledev.net/soundprocessingunitspu/#spu-adpcm-samples
//! PSP hardware vectors:
//! https://github.com/hrydgard/pspautotests/blob/master/tests/audio/sascore/vag.cpp
//! https://github.com/hrydgard/pspautotests/blob/master/tests/audio/sascore/vag.expected
//!
//! This functional integer model rounds prediction with +32 before division
//! by 64 and retains saturated 16-bit history. The PSP vectors below establish
//! the supported predictor prefixes; they do not establish every rounding or
//! clipping edge of the PSP software decoder. No bit-exact claim is made for
//! those unmeasured cases. Reserved predictor/shift values fail explicitly.
//!
//! Flags belong to the stream controller, not the mathematical block decoder:
//! byte 1 bit 0 marks the end, bit 1 requests repeat, and bit 2 records the loop
//! address. Changing addresses for a loop does not automatically reset this
//! decoder. Only a new key-on should reset history; exact PSP loop-history
//! behavior beyond the standard continuous predictor remains to be measured.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    UnsupportedPredictor(u8),
    UnsupportedShift(u8),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedPredictor(value) => write!(f, "unsupported VAG predictor {value}"),
            Self::UnsupportedShift(value) => write!(f, "unsupported VAG shift {value}"),
        }
    }
}

impl std::error::Error for DecodeError {}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Decoder {
    // Most recent sample first. Keeping these bounded makes every valid
    // predictor calculation fit i32 regardless of stream length.
    history: [i16; 2],
}

impl Decoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Decodes all 28 nibbles, low nibble first. The caller applies byte-1
    /// loop/end flags. Validation finishes before any predictor state changes.
    pub fn decode_block(&mut self, block: &[u8; 16]) -> Result<[i16; 28], DecodeError> {
        let predictor = block[0] >> 4;
        let shift = block[0] & 15;
        let coefficients = match predictor {
            0 => [0, 0],
            1 => [60, 0],
            2 => [115, -52],
            3 => [98, -55],
            4 => [122, -60],
            _ => return Err(DecodeError::UnsupportedPredictor(predictor)),
        };
        if shift > 12 {
            return Err(DecodeError::UnsupportedShift(shift));
        }
        let mut samples = [0; 28];
        for (index, output) in samples.iter_mut().enumerate() {
            let nibble = (block[2 + index / 2] >> ((index & 1) * 4)) & 15;
            let residual = (i32::from((nibble << 4) as i8) << 8) >> shift;
            let prediction = (i32::from(self.history[0]) * coefficients[0]
                + i32::from(self.history[1]) * coefficients[1]
                + 32)
                >> 6;
            *output = (residual + prediction).clamp(i16::MIN.into(), i16::MAX.into()) as i16;
            self.history = [*output, self.history[0]];
        }
        Ok(samples)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(header: u8, payload: u8) -> [u8; 16] {
        let mut bytes = [payload; 16];
        bytes[0] = header;
        bytes[1] = 0;
        bytes
    }

    #[test]
    fn zero_block_decodes_exact_silence_without_changing_history() {
        let mut decoder = Decoder::new();
        assert_eq!(decoder.decode_block(&[0; 16]).unwrap(), [0; 28]);
        assert_eq!(decoder.history, [0, 0]);
    }

    #[test]
    fn signed_nibbles_are_low_first_and_all_standard_shifts_work() {
        let mut bytes = block(0, 0);
        bytes[2..5].copy_from_slice(&[0x87, 0xf1, 0x9e]);
        let mut decoder = Decoder::new();
        assert_eq!(
            &decoder.decode_block(&bytes).unwrap()[..6],
            &[28672, -32768, 4096, -4096, -8192, -28672]
        );
        for shift in 0..=12 {
            let output = Decoder::new().decode_block(&block(shift, 0xf8)).unwrap();
            for pair in output.chunks_exact(2) {
                assert_eq!(
                    pair,
                    &[(-32768i32 >> shift) as i16, (-4096i32 >> shift) as i16]
                );
            }
        }
    }

    #[test]
    fn standard_predictor_prefixes_match_psp_hardware_vag_vectors() {
        // PSP test builds each payload byte as (byte_offset << 4) | 3.
        // Its printed sample 0x20 is pipeline silence, and 0x21 is this
        // decoder's first sample. These are the following seven raw values.
        let expected = [
            [0x3000, 0x2000, 0x3000, 0x3000, 0x3000, 0x4000, 0x3000],
            [0x3000, 0x4d00, 0x7830, 0x7fff, 0x7fff, 0x7fff, 0x7fff],
            [0x3000, 0x7640, 0x7fff, 0x7fff, 0x7fff, 0x7fff, 0x7fff],
            [0x3000, 0x6980, 0x7fff, 0x7fff, 0x7fff, 0x7fff, 0x7fff],
            [0x3000, 0x7b80, 0x7fff, 0x7fff, 0x7fff, 0x7fff, 0x7fff],
        ];
        for predictor in 0..=4 {
            let mut data = block(predictor << 4, 0);
            for (index, byte) in data.iter_mut().enumerate().skip(2) {
                *byte = (index as u8) << 4 | 3;
            }
            let output = Decoder::new().decode_block(&data).unwrap();
            assert_eq!(&output[..7], &expected[predictor as usize]);
        }
    }

    #[test]
    fn predictor_history_continues_across_blocks_and_reset_clears_it() {
        let mut decoder = Decoder::new();
        assert_eq!(decoder.decode_block(&block(0, 0x11)).unwrap(), [4096; 28]);
        let output = decoder.decode_block(&block(0x1c, 0)).unwrap();
        assert_eq!(&output[..6], &[3840, 3600, 3375, 3164, 2966, 2781]);
        let continued = decoder.clone().decode_block(&block(0x1c, 0)).unwrap();
        assert!(continued[0] > 0);
        assert!(continued[0] < output[27]);
        decoder.reset();
        assert_eq!(decoder.decode_block(&block(0x1c, 0)).unwrap(), [0; 28]);
    }

    #[test]
    fn prediction_rounding_is_explicit_for_positive_and_negative_values() {
        let mut positive = Decoder { history: [1, 0] };
        let mut negative = Decoder { history: [-1, 0] };
        assert_eq!(positive.decode_block(&block(0x1c, 0)).unwrap(), [1; 28]);
        assert_eq!(negative.decode_block(&block(0x1c, 0)).unwrap(), [-1; 28]);
    }

    #[test]
    fn saturated_prediction_is_retained_as_bounded_history() {
        let mut positive = Decoder {
            history: [i16::MAX, i16::MIN],
        };
        let mut negative = Decoder {
            history: [i16::MIN, i16::MAX],
        };
        assert_eq!(
            positive.decode_block(&block(0x20, 0x77)).unwrap(),
            [i16::MAX; 28]
        );
        assert_eq!(
            negative.decode_block(&block(0x20, 0x88)).unwrap(),
            [i16::MIN; 28]
        );
        assert_eq!(positive.history, [i16::MAX; 2]);
        assert_eq!(negative.history, [i16::MIN; 2]);
    }

    #[test]
    fn malformed_headers_leave_history_unchanged() {
        let mut decoder = Decoder::new();
        decoder.decode_block(&block(0, 0x11)).unwrap();
        let before = decoder.clone();
        for predictor in 5..=15 {
            assert_eq!(
                decoder.decode_block(&block(predictor << 4, 0xff)),
                Err(DecodeError::UnsupportedPredictor(predictor))
            );
            assert_eq!(decoder, before);
        }
        for shift in 13..=15 {
            assert_eq!(
                decoder.decode_block(&block(shift, 0xff)),
                Err(DecodeError::UnsupportedShift(shift))
            );
            assert_eq!(decoder, before);
        }
    }

    #[test]
    fn flags_are_exposed_to_stream_controller_without_resetting_prediction() {
        let source = block(0x18, 0x11);
        let mut reference = Decoder::new();
        let first = reference.decode_block(&source).unwrap();
        let second = reference.decode_block(&source).unwrap();
        assert!(second[0] > first[0]);
        for flag in [0x01, 0x03, 0x04, 0x07, 0x41, 0x87] {
            let mut flagged = source;
            flagged[1] = flag;
            let mut decoder = Decoder::new();
            assert_eq!(decoder.decode_block(&flagged).unwrap(), first);
            assert_eq!(decoder.decode_block(&flagged).unwrap(), second);
        }
    }
}
