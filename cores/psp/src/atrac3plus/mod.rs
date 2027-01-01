//! ATRAC3plus, the PSP's own audio codec (sceAtrac's music, movies' sound): our decoder, of a frame of
//! `block_align` bytes into 2048 samples a channel. The bitstream and the synthesis follow the format as
//! FFmpeg's decoder (libavcodec/atrac3plus*) documents it; the tables are the format's (tables.rs).
//!
//! A frame holds channel units, a mono or a stereo one for the PSP's one- and two-channel streams. Each
//! unit's spectrum is inverse-quantised per quant unit, given power-compensation noise, swapped or negated
//! per subband in stereo, then each of the 16 subbands goes through an inverse MDCT with gain compensation
//! and overlap, gets its tones, and the inverse PQF joins the subbands into the output.

#![allow(clippy::needless_range_loop)]

pub(crate) mod bits;
pub(crate) mod dsp;
mod tables;
mod unit;

use crate::mpeg::decoder::{AudioFrame, Decoder, DecoderError, EncodedAu, Receive, SubmitStatus};
use std::collections::VecDeque;
use tables::{MANT_TAB, QU_TO_SPEC_POS, SF_TAB};
use unit::Unit;

const SUBBANDS: usize = 16;
const SUBBAND_SAMPLES: usize = 128;
pub const FRAME_SAMPLES: usize = SUBBANDS * SUBBAND_SAMPLES;

/// The decoder of one stream: its channel unit and the inverse PQF's history of each channel.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Atrac3plus {
    unit: Unit,
    pqf: [dsp::Pqf; 2],
    /// Each channel's second halves of the last inverse MDCTs, overlapped with the next frame.
    overlap: [Vec<f32>; 2],
}

impl Atrac3plus {
    /// A decoder for one (mono) or two (stereo) channels.
    pub fn new(channels: u16) -> Result<Self, DecoderError> {
        if !(1..=2).contains(&channels) {
            return Err(DecoderError::Unsupported("ATRAC3plus channel count"));
        }
        Ok(Self {
            unit: Unit::new(channels == 2),
            pqf: Default::default(),
            overlap: [vec![0.0; FRAME_SAMPLES], vec![0.0; FRAME_SAMPLES]],
        })
    }

    pub fn channels(&self) -> usize {
        self.unit.channel_count()
    }

    /// Decodes one frame into each channel's 2048 samples, in [-1, 1].
    pub fn decode_frame(&mut self, frame: &[u8]) -> Result<Vec<Vec<f32>>, DecoderError> {
        let mut bits = bits::Bits::new(frame);
        if bits.bit() {
            return Err(DecoderError::InvalidData("ATRAC3plus frame header".into()));
        }
        let channels = self.channels();
        let mut output = vec![vec![0f32; FRAME_SAMPLES]; channels];
        let mut decoded = false;
        while bits.left() >= 2 {
            let unit_type = bits.read(2);
            if unit_type == 3 {
                break;
            }
            if unit_type == 2 {
                return Err(DecoderError::Unsupported("ATRAC3plus extension unit"));
            }
            if decoded || (unit_type == 1) != self.unit.stereo {
                return Err(DecoderError::InvalidData("ATRAC3plus unit for another channel layout".into()));
            }
            self.unit.decode(&mut bits).map_err(|e| DecoderError::InvalidData(format!("ATRAC3plus: {}", e.0)))?;
            let mut spectrum = self.residual_spectrum();
            self.reconstruct(&mut spectrum, &mut output);
            decoded = true;
        }
        Ok(output)
    }

    /// The unit's spectrum inverse-quantised, with power-compensation noise, swapped and negated per subband.
    fn residual_spectrum(&self) -> Vec<Vec<f32>> {
        let unit = &self.unit;
        let channels = unit.channel_count();
        let mut out = vec![vec![0f32; FRAME_SAMPLES]; channels];
        if unit.mute {
            return out;
        }
        // The noise table's starting index for each subband, from the scale factors.
        let mut rng = 0usize;
        for qu in 0..unit.used_quant_units {
            rng += (unit.channels[0].sf_index[qu] + unit.channels[1].sf_index[qu]) as usize;
        }
        let mut subband_rng = [0usize; SUBBANDS];
        for slot in subband_rng.iter_mut().take(unit.coded_subbands) {
            *slot = rng & 0x3fc;
            rng += 128;
        }
        for (ch, out) in out.iter_mut().enumerate() {
            let channel = &unit.channels[ch];
            for qu in 0..unit.used_quant_units {
                let wordlen = channel.wordlen[qu];
                if wordlen > 0 {
                    let q = SF_TAB[channel.sf_index[qu] as usize] * MANT_TAB[wordlen as usize];
                    let (start, end) = (usize::from(QU_TO_SPEC_POS[qu]), usize::from(QU_TO_SPEC_POS[qu + 1]));
                    for i in start..end {
                        out[i] = f32::from(channel.spectrum[i]) * q;
                    }
                }
            }
            for (sb, &rng) in subband_rng.iter().enumerate().take(unit.coded_subbands) {
                dsp::power_compensation(unit, ch, out, rng, sb);
            }
        }
        if unit.stereo {
            for sb in 0..unit.coded_subbands {
                let range = sb * SUBBAND_SAMPLES..(sb + 1) * SUBBAND_SAMPLES;
                if unit.swap_channels[sb] {
                    let (first, second) = out.split_at_mut(1);
                    first[0][range.clone()].swap_with_slice(&mut second[0][range.clone()]);
                }
                if unit.negate[sb] {
                    out[1][range].iter_mut().for_each(|v| *v = -*v);
                }
            }
        }
        out
    }

    /// Each channel's subbands through the inverse MDCT, gain compensation and tones, joined by the inverse PQF.
    fn reconstruct(&mut self, spectrum: &mut [Vec<f32>], output: &mut [Vec<f32>]) {
        let channels = self.unit.channel_count();
        let subbands = self.unit.subbands;
        let tones = self.unit.waves.present || self.unit.waves_prev.present;
        for ch in 0..channels {
            let mut time = vec![0f32; FRAME_SAMPLES];
            for sb in 0..subbands {
                let range = sb * SUBBAND_SAMPLES..(sb + 1) * SUBBAND_SAMPLES;
                let channel = &self.unit.channels[ch];
                let window = (u8::from(channel.window_prev[sb]) << 1) | u8::from(channel.window[sb]);
                let mut transformed = [0f32; 256];
                dsp::imdct(&mut spectrum[ch][range.clone()], &mut transformed, window, sb);
                dsp::gain_compensation(
                    &transformed,
                    &mut self.overlap[ch][range.clone()],
                    &channel.gain_prev[sb],
                    &channel.gain[sb],
                    &mut time[range],
                );
            }
            self.overlap[ch][subbands * SUBBAND_SAMPLES..].fill(0.0);
            if tones {
                for sb in 0..subbands {
                    let channel = &self.unit.channels[ch];
                    if channel.tones[sb].count > 0 || channel.tones_prev[sb].count > 0 {
                        let range = sb * SUBBAND_SAMPLES..(sb + 1) * SUBBAND_SAMPLES;
                        dsp::tones(&mut self.unit, ch, sb, &mut time[range]);
                    }
                }
            }
            dsp::inverse_pqf(&mut self.pqf[ch], &time, &mut output[ch]);
        }
        self.unit.advance();
    }
}

/// [`Atrac3plus`] behind the host codec interface: one frame in, its 2048 samples a channel out, as signed
/// 16-bit interleaved samples.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Atrac3plusDecoder {
    decoder: Atrac3plus,
    rate: u32,
    ready: VecDeque<AudioFrame>,
    draining: bool,
}

impl Atrac3plusDecoder {
    pub fn new(channels: u16, rate: u32) -> Result<Self, DecoderError> {
        Ok(Self { decoder: Atrac3plus::new(channels)?, rate, ready: VecDeque::new(), draining: false })
    }
}

impl Decoder for Atrac3plusDecoder {
    fn checkpoint(&self) -> Option<crate::codecs::Checkpoint<'_>> {
        Some(crate::codecs::Checkpoint::Atrac3plus(self))
    }

    fn submit(&mut self, au: EncodedAu<'_>) -> Result<SubmitStatus, DecoderError> {
        if self.ready.len() >= 8 {
            return Ok(SubmitStatus::NeedOutput);
        }
        let channels = self.decoder.channels();
        let planes = self.decoder.decode_frame(au.bytes)?;
        let mut samples = Vec::with_capacity(FRAME_SAMPLES * channels);
        for i in 0..FRAME_SAMPLES {
            for plane in &planes {
                samples.push((plane[i] * 32768.0).round().clamp(-32768.0, 32767.0) as i16);
            }
        }
        self.ready.push_back(AudioFrame { samples, channels: channels as u16, sample_rate: self.rate, pts: au.pts });
        Ok(SubmitStatus::Accepted)
    }

    fn receive(&mut self) -> Result<Receive, DecoderError> {
        Ok(match self.ready.pop_front() {
            Some(frame) => Receive::Audio(frame),
            None if self.draining => Receive::Drained,
            None => Receive::NeedInput,
        })
    }

    fn begin_drain(&mut self) -> Result<(), DecoderError> {
        self.draining = true;
        Ok(())
    }

    fn reset(&mut self) -> Result<(), DecoderError> {
        let channels = self.decoder.channels() as u16;
        *self = Self::new(channels, self.rate)?;
        Ok(())
    }
}
