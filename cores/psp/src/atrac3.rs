//! ATRAC3 (sceAtrac's older codec, Killzone: Liberation's music): our decoder, of a frame of `block_align`
//! bytes into 1024 samples a channel. The bitstream and the synthesis follow the format as FFmpeg's decoder
//! (libavcodec/atrac3.c, atrac.c) documents it; the small tables below are the format's.
//!
//! Each channel's sound unit holds gain control points and tonal components for up to four QMF bands and
//! the spectrum of 32 subbands. Each band's 256 spectral lines go through an inverse MDCT with a window, gain
//! compensation and overlap, and three QMF stages join the bands into the output. In joint stereo the second
//! unit is stored byte-reversed after the first and the pair is dematrixed and weighted.

#![allow(clippy::needless_range_loop, clippy::excessive_precision)]

use crate::atrac3plus::bits::{Bits, Vlc};
use crate::atrac3plus::dsp::half_imdct;
use crate::mpeg::decoder::{AudioFrame, Decoder, DecoderError, EncodedAu, Receive, SubmitStatus};
use std::collections::VecDeque;
use std::sync::OnceLock;

pub const FRAME_SAMPLES: usize = 1024;

/// The spectral coefficients' Huffman codes, seven tables of (symbol + 31, length) in code order.
const HUFFMAN: [&[(u8, u8)]; 7] = [
    &[(31, 1), (32, 3), (33, 3), (34, 4), (35, 4), (36, 5), (37, 5), (38, 5), (39, 5)],
    &[(31, 1), (32, 3), (30, 3), (33, 3), (29, 3)],
    &[(31, 1), (32, 3), (30, 3), (33, 4), (29, 4), (34, 4), (28, 4)],
    &[(31, 1), (32, 3), (30, 3), (33, 4), (29, 4), (34, 5), (28, 5), (35, 5), (27, 5)],
    &[
        (31, 2), (32, 3), (30, 3), (33, 4), (29, 4), (34, 4), (28, 4), (38, 4), (24, 4), (35, 5), (27, 5),
        (36, 6), (26, 6), (37, 6), (25, 6),
    ],
    &[
        (31, 3), (32, 4), (30, 4), (33, 4), (29, 4), (34, 4), (28, 4), (46, 4), (16, 4), (35, 5), (27, 5),
        (36, 5), (26, 5), (37, 5), (25, 5), (38, 6), (24, 6), (39, 6), (23, 6), (40, 6), (22, 6), (41, 6),
        (21, 6), (42, 7), (20, 7), (43, 7), (19, 7), (44, 7), (18, 7), (45, 7), (17, 7),
    ],
    &[
        (31, 3), (62, 4), (0, 4), (32, 5), (30, 5), (33, 5), (29, 5), (34, 5), (28, 5), (35, 5), (27, 5),
        (36, 5), (26, 5), (37, 6), (25, 6), (38, 6), (24, 6), (39, 6), (23, 6), (40, 6), (22, 6), (41, 6),
        (21, 6), (42, 6), (20, 6), (43, 6), (19, 6), (44, 6), (18, 6), (45, 7), (17, 7), (46, 7), (16, 7),
        (47, 7), (15, 7), (48, 7), (14, 7), (49, 7), (13, 7), (50, 7), (12, 7), (51, 7), (11, 7), (52, 8),
        (10, 8), (53, 8), (9, 8), (54, 8), (8, 8), (55, 8), (7, 8), (56, 8), (6, 8), (57, 8), (5, 8), (58, 8),
        (4, 8), (59, 8), (3, 8), (60, 8), (2, 8), (61, 8), (1, 8),
    ],
];
/// Bits of a constant-length coded value by selector.
const CLC_LENGTH: [u32; 8] = [0, 4, 3, 3, 4, 4, 5, 6];
const MANTISSA_CLC: [i32; 4] = [0, 1, -2, -1];
const MANTISSA_VLC: [i32; 18] = [0, 0, 0, 1, 0, -1, 1, 0, -1, 0, 1, 1, 1, -1, -1, 1, -1, -1];
const INV_MAX_QUANT: [f32; 8] =
    [0.0, 1.0 / 1.5, 1.0 / 2.5, 1.0 / 3.5, 1.0 / 4.5, 1.0 / 7.5, 1.0 / 15.5, 1.0 / 31.5];
const SUBBANDS: [usize; 33] = [
    0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256, 288, 320, 352, 384, 416,
    448, 480, 512, 576, 640, 704, 768, 896, 1024,
];
const MATRIX: [f32; 8] = [0.0, 2.0, 2.0, 2.0, 0.0, 0.0, 1.0, 1.0];
/// Half of the 48-tap QMF prototype.
const QMF_HALF: [f32; 24] = [
    -0.00001461907, -0.00009205479, -0.000056157569, 0.00030117269, 0.0002422519, -0.00085293897,
    -0.0005205574, 0.0020340169, 0.00078333891, -0.0042153862, -0.00075614988, 0.0078402944,
    -0.000061169922, -0.01344162, 0.0024626821, 0.021736089, -0.007801671, -0.034090221, 0.01880949,
    0.054326009, -0.043596379, -0.099384367, 0.13207909, 0.46424159,
];

struct Constants {
    codes: Vec<Vlc>,
    scale_factor: [f32; 64],
    window: [f32; 512],
    qmf: [f32; 48],
    /// Half-length inverse MDCT of 256 lines, scaled by 1 / 32768.
    imdct_down: Vec<Vec<f32>>,
    imdct_up: Vec<Vec<f32>>,
    gain_level: [f32; 16],
    gain_step: [f32; 31],
}

fn constants() -> &'static Constants {
    static CONSTANTS: OnceLock<Constants> = OnceLock::new();
    CONSTANTS.get_or_init(|| {
        let codes = HUFFMAN
            .iter()
            .map(|table| {
                let lengths: Vec<u8> = table.iter().map(|&(_, l)| l).collect();
                let symbols: Vec<i16> = table.iter().map(|&(s, _)| i16::from(s) - 31).collect();
                Vlc::from_lengths(&lengths, &symbols)
            })
            .collect();
        let mut window = [0f32; 512];
        for i in 0..128 {
            let j = 255 - i;
            let wi = (((i as f64 + 0.5) / 256.0 - 0.5) * std::f64::consts::PI).sin() + 1.0;
            let wj = (((j as f64 + 0.5) / 256.0 - 0.5) * std::f64::consts::PI).sin() + 1.0;
            let w = 0.5 * (wi * wi + wj * wj);
            window[i] = (wi / w) as f32;
            window[511 - i] = (wi / w) as f32;
            window[j] = (wj / w) as f32;
            window[511 - j] = (wj / w) as f32;
        }
        let mut qmf = [0f32; 48];
        for i in 0..24 {
            qmf[i] = QMF_HALF[i] * 2.0;
            qmf[47 - i] = QMF_HALF[i] * 2.0;
        }
        let (imdct_down, imdct_up) = half_imdct(256, 1.0 / 32768.0);
        Constants {
            codes,
            scale_factor: std::array::from_fn(|i| 2f64.powf((i as f64 - 15.0) / 3.0) as f32),
            window,
            qmf,
            imdct_down,
            imdct_up,
            gain_level: std::array::from_fn(|i| 2f32.powi(4 - i as i32)),
            gain_step: std::array::from_fn(|i| 2f32.powf(-(i as f32 - 15.0) / 8.0)),
        }
    })
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Gain {
    points: usize,
    level: [i32; 8],
    location: [i32; 8],
}

#[derive(Clone, Copy, Debug, Default)]
struct Tonal {
    position: usize,
    count: usize,
    coefficients: [f32; 8],
}

/// One channel's sound unit and what it keeps from frame to frame.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Unit {
    overlap: Vec<f32>,
    gain: [[Gain; 4]; 2],
    /// Which of `gain` this frame's points go to (the other holds the previous frame's).
    switch: usize,
    #[serde(with = "crate::snapshot::rows")]
    qmf: [[f32; 46]; 3],
}

impl Unit {
    fn new() -> Self {
        Self { overlap: vec![0.0; FRAME_SAMPLES], gain: [[Gain::default(); 4]; 2], switch: 0, qmf: [[0.0; 46]; 3] }
    }
}

fn invalid(what: &str) -> DecoderError {
    DecoderError::InvalidData(format!("ATRAC3: {what}"))
}

/// Mantissas coded with a selector's constant length or its Huffman code; selector 1 packs two in each code.
fn mantissas(bits: &mut Bits, selector: usize, constant: bool, out: &mut [i32], count: usize) {
    let c = constants();
    let codes = if selector == 1 { count / 2 } else { count };
    for i in 0..codes {
        if constant {
            let width = CLC_LENGTH[selector];
            if selector > 1 {
                out[i] = bits.signed(width);
            } else {
                let code = bits.read(width) as usize;
                out[i * 2] = MANTISSA_CLC[code >> 2];
                out[i * 2 + 1] = MANTISSA_CLC[code & 3];
            }
        } else if selector != 1 {
            out[i] = bits.vlc(&c.codes[selector - 1]);
        } else {
            let symbol = bits.vlc(&c.codes[0]) as usize;
            out[i * 2] = MANTISSA_VLC[symbol * 2];
            out[i * 2 + 1] = MANTISSA_VLC[symbol * 2 + 1];
        }
    }
}

/// The 32 subbands' spectrum, inverse-quantised; returns the number of coded subbands minus one.
fn spectrum(bits: &mut Bits, out: &mut [f32]) -> usize {
    let c = constants();
    let subbands = bits.read(5) as usize;
    let constant = bits.bit();
    let mut selector = [0usize; 32];
    let mut sf = [0usize; 32];
    for s in &mut selector[..=subbands] {
        *s = bits.read(3) as usize;
    }
    for i in 0..=subbands {
        if selector[i] != 0 {
            sf[i] = bits.read(6) as usize;
        }
    }
    let mut values = [0i32; 128];
    for i in 0..=subbands {
        let (first, last) = (SUBBANDS[i], SUBBANDS[i + 1]);
        if selector[i] != 0 {
            mantissas(bits, selector[i], constant, &mut values, last - first);
            let scale = c.scale_factor[sf[i]] * INV_MAX_QUANT[selector[i]];
            for (j, slot) in out[first..last].iter_mut().enumerate() {
                *slot = values[j] as f32 * scale;
            }
        } else {
            out[first..last].fill(0.0);
        }
    }
    out[SUBBANDS[subbands + 1]..].fill(0.0);
    subbands
}

fn tonal_components(bits: &mut Bits, bands: usize, out: &mut Vec<Tonal>) -> Result<(), DecoderError> {
    let c = constants();
    out.clear();
    let components = bits.read(5);
    if components == 0 {
        return Ok(());
    }
    let mode_selector = bits.read(2);
    if mode_selector == 2 {
        return Err(invalid("tonal coding mode"));
    }
    let mut constant = mode_selector & 1 == 1;
    for _ in 0..components {
        let mut band_flags = [false; 4];
        for flag in &mut band_flags[..=bands] {
            *flag = bits.bit();
        }
        let values_per_component = bits.read(3) as usize;
        let step = bits.read(3) as usize;
        if step <= 1 {
            return Err(invalid("tonal quantisation step"));
        }
        if mode_selector == 3 {
            constant = bits.bit();
        }
        for b in 0..(bands + 1) * 4 {
            if !band_flags[b >> 2] {
                continue;
            }
            let coded = bits.read(3);
            for _ in 0..coded {
                let sf = bits.read(6) as usize;
                if out.len() >= 64 {
                    return Err(invalid("too many tonal components"));
                }
                let position = b * 64 + bits.read(6) as usize;
                let count = (values_per_component + 1).min(FRAME_SAMPLES - position);
                let scale = c.scale_factor[sf] * INV_MAX_QUANT[step];
                let mut values = [0i32; 8];
                mantissas(bits, step, constant, &mut values, count);
                let mut component = Tonal { position, count, coefficients: [0.0; 8] };
                for m in 0..count {
                    component.coefficients[m] = values[m] as f32 * scale;
                }
                out.push(component);
            }
        }
    }
    Ok(())
}

fn gain_control(bits: &mut Bits, gain: &mut [Gain; 4], bands: usize) -> Result<(), DecoderError> {
    for (b, g) in gain.iter_mut().enumerate() {
        if b > bands {
            g.points = 0;
            continue;
        }
        g.points = bits.read(3) as usize;
        for j in 0..g.points {
            g.level[j] = bits.read(4);
            g.location[j] = bits.read(5);
            if j > 0 && g.location[j] <= g.location[j - 1] {
                return Err(invalid("gain location"));
            }
        }
    }
    Ok(())
}

/// One band's gain compensation over 256 samples with the previous frame's overlap: locations count 8
/// samples, levels are 2^(4 - code), moved to the next level over the 8 samples after a location.
fn gain_compensation(input: &[f32; 512], previous: &mut [f32], now: &Gain, next: &Gain, out: &mut [f32]) {
    let c = constants();
    let scale = if next.points > 0 { c.gain_level[next.level[0] as usize] } else { 1.0 };
    let mut position = 0;
    for i in 0..now.points {
        let last = (now.location[i] as usize) << 3;
        let mut level = c.gain_level[now.level[i] as usize];
        let next_level = if i + 1 < now.points { now.level[i + 1] } else { 4 };
        let step = c.gain_step[(next_level - now.level[i] + 15) as usize];
        while position < last {
            out[position] = (input[position] * scale + previous[position]) * level;
            position += 1;
        }
        while position < last + 8 {
            out[position] = (input[position] * scale + previous[position]) * level;
            level *= step;
            position += 1;
        }
    }
    while position < 256 {
        out[position] = input[position] * scale + previous[position];
        position += 1;
    }
    previous.copy_from_slice(&input[256..]);
}

/// A band's 256 lines through the inverse MDCT (odd bands reversed first) and the window.
fn imlt(input: &mut [f32], odd: bool) -> [f32; 512] {
    let c = constants();
    if odd {
        input.reverse();
    }
    let mut half = [0f32; 256];
    for i in 0..128 {
        let (mut down, mut up) = (0f32, 0f32);
        for (j, &value) in input.iter().enumerate() {
            down += c.imdct_down[i][j] * value;
            up += c.imdct_up[i][j] * value;
        }
        half[i] = down;
        half[i + 128] = up;
    }
    let mut out = [0f32; 512];
    out[128..384].copy_from_slice(&half);
    for i in 0..128 {
        out[i] = -out[255 - i];
        out[511 - i] = out[256 + i];
    }
    for (v, w) in out.iter_mut().zip(&c.window) {
        *v *= w;
    }
    out
}

/// One QMF stage: `low` and `high` bands of `n` samples each into `2n` output samples.
fn qmf(low: &[f32], high: &[f32], n: usize, delay: &mut [f32; 46]) -> Vec<f32> {
    let c = constants();
    let mut temp = vec![0f32; 46 + n * 2];
    temp[..46].copy_from_slice(delay);
    for i in 0..n {
        temp[46 + 2 * i] = low[i] + high[i];
        temp[46 + 2 * i + 1] = low[i] - high[i];
    }
    let mut out = vec![0f32; n * 2];
    for j in 0..n {
        let window = &temp[2 * j..2 * j + 48];
        let (mut s1, mut s2) = (0f32, 0f32);
        for i in (0..48).step_by(2) {
            s1 += window[i] * c.qmf[i];
            s2 += window[i + 1] * c.qmf[i + 1];
        }
        out[2 * j] = s2;
        out[2 * j + 1] = s1;
    }
    delay.copy_from_slice(&temp[n * 2..n * 2 + 46]);
    out
}

/// The decoder of one stream.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Atrac3 {
    channels: usize,
    block: usize,
    joint_stereo: bool,
    units: Vec<Unit>,
    matrix_prev: [i32; 4],
    matrix_now: [i32; 4],
    matrix_next: [i32; 4],
    weighting: [i32; 6],
}

impl Atrac3 {
    /// A decoder for `channels` channels of `block`-byte frames; the WAVE header's extra bytes say whether
    /// they are joint stereo.
    pub fn new(channels: u16, block: usize, extradata: &[u8]) -> Result<Self, DecoderError> {
        let channels = usize::from(channels);
        if !(1..=2).contains(&channels) {
            return Err(DecoderError::Unsupported("ATRAC3 channel count"));
        }
        let joint_stereo = extradata.len() >= 8 && u16::from_le_bytes([extradata[6], extradata[7]]) != 0;
        if (joint_stereo && channels != 2) || block == 0 || block > 4096 {
            return Err(DecoderError::Unsupported("ATRAC3 configuration"));
        }
        Ok(Self {
            channels,
            block,
            joint_stereo,
            units: vec![Unit::new(); channels],
            matrix_prev: [3; 4],
            matrix_now: [3; 4],
            matrix_next: [3; 4],
            weighting: [0, 7, 0, 7, 0, 7],
        })
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    fn sound_unit(&mut self, bits: &mut Bits, ch: usize, out: &mut [f32]) -> Result<(), DecoderError> {
        if self.joint_stereo && ch == 1 {
            if bits.read(2) != 3 {
                return Err(invalid("second unit's sync"));
            }
        } else if bits.read(6) != 0x28 {
            return Err(invalid("unit sync"));
        }
        let unit = &mut self.units[ch];
        let bands = bits.read(2) as usize;
        let (now, next) = (unit.switch, 1 - unit.switch);
        gain_control(bits, &mut unit.gain[next], bands)?;
        let mut tonal = Vec::new();
        tonal_components(bits, bands, &mut tonal)?;
        let mut spectrum = vec![0f32; FRAME_SAMPLES];
        let subbands = self::spectrum(bits, &mut spectrum);
        let mut last_tonal = -1i32;
        for component in &tonal {
            last_tonal = last_tonal.max((component.position + component.count) as i32);
            for j in 0..component.count {
                spectrum[component.position + j] += component.coefficients[j];
            }
        }
        let mut used_bands = (SUBBANDS[subbands + 1] - 1) >> 8;
        if last_tonal >= 0 {
            used_bands = used_bands.max(((last_tonal + 256) >> 8) as usize);
        }
        for band in 0..4 {
            let transformed = if band <= used_bands {
                imlt(&mut spectrum[band * 256..(band + 1) * 256], band & 1 == 1)
            } else {
                [0f32; 512]
            };
            let (gain_now, gain_next) = (unit.gain[now][band], unit.gain[next][band]);
            gain_compensation(
                &transformed,
                &mut unit.overlap[band * 256..(band + 1) * 256],
                &gain_now,
                &gain_next,
                &mut out[band * 256..(band + 1) * 256],
            );
        }
        unit.switch ^= 1;
        Ok(())
    }

    /// Decodes one frame into each channel's 1024 samples, in [-1, 1].
    pub fn decode_frame(&mut self, frame: &[u8]) -> Result<Vec<Vec<f32>>, DecoderError> {
        if frame.len() < self.block {
            return Err(invalid("frame shorter than its block"));
        }
        let frame = &frame[..self.block];
        let mut out = vec![vec![0f32; FRAME_SAMPLES]; self.channels];
        if self.joint_stereo {
            let mut bits = Bits::new(frame);
            self.sound_unit(&mut bits, 0, &mut out[0])?;
            // The second unit is stored byte-reversed, after sync bytes 0xF8.
            let reversed: Vec<u8> = frame.iter().rev().copied().collect();
            let skip = reversed.iter().take_while(|&&b| b == 0xf8).count();
            if skip + 4 > self.block {
                return Err(invalid("second unit missing"));
            }
            let mut bits = Bits::new(&reversed[skip..]);
            self.weighting.copy_within(2.., 0);
            self.weighting[4] = i32::from(bits.bit());
            self.weighting[5] = bits.read(3);
            for i in 0..4 {
                self.matrix_prev[i] = self.matrix_now[i];
                self.matrix_now[i] = self.matrix_next[i];
                self.matrix_next[i] = bits.read(2);
            }
            let mut second = vec![0f32; FRAME_SAMPLES];
            self.sound_unit(&mut bits, 1, &mut second)?;
            out[1] = second;
            let (first, second) = out.split_at_mut(1);
            reverse_matrixing(&mut first[0], &mut second[0], &self.matrix_prev, &self.matrix_now);
            channel_weighting(&mut first[0], &mut second[0], &self.weighting);
        } else {
            let share = self.block / self.channels;
            for ch in 0..self.channels {
                let mut bits = Bits::new(&frame[ch * share..(ch + 1) * share]);
                let mut samples = vec![0f32; FRAME_SAMPLES];
                self.sound_unit(&mut bits, ch, &mut samples)?;
                out[ch] = samples;
            }
        }
        for (ch, samples) in out.iter_mut().enumerate() {
            let delay = &mut self.units[ch].qmf;
            let low = qmf(&samples[0..256], &samples[256..512], 256, &mut delay[0]);
            let high = qmf(&samples[768..1024], &samples[512..768], 256, &mut delay[1]);
            *samples = qmf(&low, &high, 512, &mut delay[2]);
        }
        Ok(out)
    }
}

fn interpolate(old: f32, new: f32, step: usize) -> f32 {
    old + step as f32 * 0.125 * (new - old)
}

/// Joint stereo's dematrixing of each of the four bands, from the previous frame's matrix to this one's over
/// the band's first eight lines when it changes.
fn reverse_matrixing(first: &mut [f32], second: &mut [f32], previous: &[i32; 4], current: &[i32; 4]) {
    for band in 0..4 {
        let start = band * 256;
        let (s1, s2) = (previous[band] as usize, current[band] as usize);
        let mut n = start;
        if s1 != s2 {
            let (l1, r1, l2, r2) = (MATRIX[s1 * 2], MATRIX[s1 * 2 + 1], MATRIX[s2 * 2], MATRIX[s2 * 2 + 1]);
            while n < start + 8 {
                let (c1, c2) = (first[n], second[n]);
                let mixed = c1 * interpolate(l1, l2, n - start) + c2 * interpolate(r1, r2, n - start);
                first[n] = mixed;
                second[n] = c1 * 2.0 - mixed;
                n += 1;
            }
        }
        while n < start + 256 {
            let (c1, c2) = (first[n], second[n]);
            match s2 {
                0 => {
                    first[n] = c2 * 2.0;
                    second[n] = (c1 - c2) * 2.0;
                }
                1 => {
                    first[n] = (c1 + c2) * 2.0;
                    second[n] = c2 * -2.0;
                }
                _ => {
                    first[n] = c1 + c2;
                    second[n] = c1 - c2;
                }
            }
            n += 1;
        }
    }
}

fn channel_weights(index: i32, flag: i32) -> [f32; 2] {
    if index == 7 {
        return [1.0, 1.0];
    }
    let first = (index & 7) as f32 / 7.0;
    let second = (2.0 - first * first).sqrt();
    if flag != 0 { [second, first] } else { [first, second] }
}

/// Joint stereo's channel weighting of the upper three bands, as FFmpeg applies it.
fn channel_weighting(first: &mut [f32], second: &mut [f32], delay: &[i32; 6]) {
    if delay[1] == 7 && delay[3] == 7 {
        return;
    }
    let w = [channel_weights(delay[1], delay[0]), channel_weights(delay[3], delay[2])];
    for band in 1..4 {
        let start = band * 256;
        for n in start..start + 8 {
            first[n] *= interpolate(w[0][0], w[0][1], n - start);
            second[n] *= interpolate(w[1][0], w[1][1], n - start);
        }
        for n in start + 8..start + 256 {
            first[n] *= w[1][0];
            second[n] *= w[1][1];
        }
    }
}

/// [`Atrac3`] behind the host codec interface: one frame in, its 1024 samples a channel out, as signed
/// 16-bit interleaved samples.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Atrac3Decoder {
    decoder: Atrac3,
    config: (u16, usize, Vec<u8>),
    rate: u32,
    ready: VecDeque<AudioFrame>,
    draining: bool,
}

impl Atrac3Decoder {
    pub fn new(channels: u16, block: usize, extradata: &[u8], rate: u32) -> Result<Self, DecoderError> {
        Ok(Self {
            decoder: Atrac3::new(channels, block, extradata)?,
            config: (channels, block, extradata.to_vec()),
            rate,
            ready: VecDeque::new(),
            draining: false,
        })
    }
}

impl Decoder for Atrac3Decoder {
    fn checkpoint(&self) -> Option<crate::codecs::Checkpoint<'_>> {
        Some(crate::codecs::Checkpoint::Atrac3(self))
    }

    fn submit(&mut self, au: EncodedAu<'_>) -> Result<SubmitStatus, DecoderError> {
        if self.ready.len() >= 8 {
            return Ok(SubmitStatus::NeedOutput);
        }
        let planes = self.decoder.decode_frame(au.bytes)?;
        let channels = self.decoder.channels();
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
        let (channels, block, extradata) = self.config.clone();
        *self = Self::new(channels, block, &extradata, self.rate)?;
        Ok(())
    }
}
