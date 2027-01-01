//! The synthesis: the inverse MDCT of each subband with its windows, gain compensation and overlap, the
//! power-compensation noise, the sine-wave tones, and the 16-band inverse PQF that joins the subbands.

use super::tables::*;
use super::unit::{Envelope, Gain, POWER_COMPENSATION_OFF, Tones, Unit, WaveSynth};
use super::{FRAME_SAMPLES, SUBBAND_SAMPLES, SUBBANDS};
use std::f64::consts::PI;
use std::sync::OnceLock;

/// Tables computed once: the inverse MDCTs' cosines, the windows, the wave table and the amplitudes.
struct Constants {
    /// Half-length inverse MDCT of 128 coefficients: 64 + 64 rows of 128.
    imdct_down: Vec<[f32; 128]>,
    imdct_up: Vec<[f32; 128]>,
    /// Half-length inverse MDCT of 16 values for the inverse PQF, scaled by 32 / 32768.
    pqf_down: [[f32; 16]; 8],
    pqf_up: [[f32; 16]; 8],
    sine_128: [f32; 128],
    sine_64: [f32; 64],
    sine: [f32; 2048],
    hann: [f32; 256],
    amplitude: [f32; 64],
    gain_level: [f32; 16],
    gain_step: [f32; 31],
}

/// FFmpeg's half-length inverse MDCT of `n` coefficients: rows giving its first and second `n / 2` outputs.
pub(crate) fn half_imdct(n: usize, scale: f64) -> (Vec<Vec<f32>>, Vec<Vec<f32>>) {
    let half = n / 2;
    let phase = PI / (4.0 * n as f64);
    let mut down = Vec::new();
    let mut up = Vec::new();
    for i in 0..half {
        let i_down = phase * (4 * half - 2 * i - 1) as f64;
        let i_up = phase * (3 * n + 2 * i + 1) as f64;
        down.push((0..n).map(|j| ((2 * j + 1) as f64 * i_down).cos() * scale).map(|v| v as f32).collect());
        up.push((0..n).map(|j| -((2 * j + 1) as f64 * i_up).cos() * scale).map(|v| v as f32).collect());
    }
    (down, up)
}

fn constants() -> &'static Constants {
    static CONSTANTS: OnceLock<Constants> = OnceLock::new();
    CONSTANTS.get_or_init(|| {
        let (down, up) = half_imdct(128, -1.0);
        let row = |r: &Vec<f32>| -> [f32; 128] { r.as_slice().try_into().unwrap() };
        let (pqf_d, pqf_u) = half_imdct(16, 32.0 / 32768.0);
        let row16 = |r: &Vec<f32>| -> [f32; 16] { r.as_slice().try_into().unwrap() };
        Constants {
            imdct_down: down.iter().map(row).collect(),
            imdct_up: up.iter().map(row).collect(),
            pqf_down: std::array::from_fn(|i| row16(&pqf_d[i])),
            pqf_up: std::array::from_fn(|i| row16(&pqf_u[i])),
            sine_128: std::array::from_fn(|i| ((i as f64 + 0.5) * PI / 256.0).sin() as f32),
            sine_64: std::array::from_fn(|i| ((i as f64 + 0.5) * PI / 128.0).sin() as f32),
            sine: std::array::from_fn(|i| (2.0 * PI * i as f64 / 2048.0).sin() as f32),
            hann: std::array::from_fn(|i| ((1.0 - (2.0 * PI * i as f64 / 256.0).cos()) * 0.5) as f32),
            amplitude: std::array::from_fn(|i| ((i as f32 - 3.0) / 4.0).exp2()),
            gain_level: std::array::from_fn(|i| 2f32.powi(6 - i as i32)),
            gain_step: std::array::from_fn(|i| 2f32.powf(-(i as f32 - 15.0) / 4.0)),
        }
    })
}

/// One subband's inverse MDCT: 128 coefficients to 256 windowed samples. Odd subbands have their
/// coefficients reversed. The window is the 256-point sine, or per half the steep one: 32 zeros, a 128-point
/// sine's 64 values, 32 ones.
pub(super) fn imdct(input: &mut [f32], output: &mut [f32; 256], window: u8, subband: usize) {
    let c = constants();
    if subband & 1 == 1 {
        input.reverse();
    }
    let mut half = [0f32; 128];
    for i in 0..64 {
        let (mut down, mut up) = (0f32, 0f32);
        for (j, &value) in input.iter().enumerate() {
            down += c.imdct_down[i][j] * value;
            up += c.imdct_up[i][j] * value;
        }
        half[i] = down;
        half[i + 64] = up;
    }
    // The full output around the half one.
    output[64..192].copy_from_slice(&half);
    for i in 0..64 {
        output[i] = -output[127 - i];
        output[255 - i] = output[128 + i];
    }
    if window & 2 != 0 {
        output[..32].fill(0.0);
        for i in 0..64 {
            output[32 + i] *= c.sine_64[i];
        }
    } else {
        for i in 0..128 {
            output[i] *= c.sine_128[i];
        }
    }
    if window & 1 != 0 {
        for i in 0..64 {
            output[160 + i] *= c.sine_64[63 - i];
        }
        output[224..].fill(0.0);
    } else {
        for i in 0..128 {
            output[128 + i] *= c.sine_128[127 - i];
        }
    }
}

/// Gain compensation of a subband's first half, overlapped with the previous frame's second half; the
/// second half becomes the next overlap. Locations count 4 samples, levels are 2^(6 - code), and the gain
/// moves to the next point's level over the 4 samples after each location.
pub(super) fn gain_compensation(input: &[f32; 256], previous: &mut [f32], now: &Gain, next: &Gain, out: &mut [f32]) {
    let c = constants();
    let scale = if next.points > 0 { c.gain_level[next.level[0] as usize] } else { 1.0 };
    let mut position = 0usize;
    for i in 0..now.points {
        let last = (now.location[i] as usize) << 2;
        let mut level = c.gain_level[now.level[i] as usize];
        let next_level = if i + 1 < now.points { now.level[i + 1] } else { 6 };
        let step = c.gain_step[(next_level - now.level[i] + 15) as usize];
        while position < last {
            out[position] = (input[position] * scale + previous[position]) * level;
            position += 1;
        }
        while position < last + 4 {
            out[position] = (input[position] * scale + previous[position]) * level;
            level *= step;
            position += 1;
        }
    }
    while position < SUBBAND_SAMPLES {
        out[position] = input[position] * scale + previous[position];
        position += 1;
    }
    previous.copy_from_slice(&input[SUBBAND_SAMPLES..]);
}

/// Adds noise to the coded quant units of one subband whose power group asks for it, at a level from the
/// unit's word length and scale factor, lowered by the gain control.
pub(super) fn power_compensation(unit: &Unit, ch: usize, spectrum: &mut [f32], rng: usize, subband: usize) {
    let swap = usize::from(unit.stereo && unit.swap_channels[subband]);
    let source = &unit.channels[ch ^ swap];
    let group = source.power_levels[usize::from(SUBBAND_TO_POWGRP[subband])];
    if group == POWER_COMPENSATION_OFF {
        return;
    }
    let noise: Vec<f32> = (0..SUBBAND_SAMPLES).map(|i| NOISE_TAB[(rng + i) & 0x3ff]).collect();
    let (g1, g2) = (&source.gain[subband], &source.gain_prev[subband]);
    let gain_level = if g1.points > 0 { 6 - g1.level[0] } else { 0 };
    let mut control = 0;
    for i in 0..g2.points {
        control = control.max(gain_level - (g2.level[i] - 6));
    }
    for i in 0..g1.points {
        control = control.max(6 - g1.level[i]);
    }
    let group_level = PWC_LEVS[usize::from(group)] / (1u32 << control) as f32;
    let channel = &unit.channels[ch];
    let first = usize::from(SUBBAND_TO_QU[subband]) + if subband == 0 { 2 } else { 0 };
    for qu in first..usize::from(SUBBAND_TO_QU[subband + 1]) {
        let wordlen = channel.wordlen[qu];
        if wordlen <= 0 {
            continue;
        }
        let level = SF_TAB[channel.sf_index[qu] as usize] * MANT_TAB[wordlen as usize] / (1u32 << wordlen) as f32
            * group_level;
        let start = usize::from(QU_TO_SPEC_POS[qu]);
        let end = usize::from(QU_TO_SPEC_POS[qu + 1]);
        for (value, n) in spectrum[start..end].iter_mut().zip(&noise) {
            *value += n * level;
        }
    }
}

/// One frame's sine waves of a subband, starting `offset` samples into their 256-sample region, faded in
/// and out by the envelope.
fn waves(synth: &WaveSynth, tones: &Tones, envelope: &Envelope, invert: bool, offset: i32, out: &mut [f32; 128]) {
    let c = constants();
    for wave in &synth.waves[tones.start..tones.start + tones.count] {
        let amplitude = c.amplitude[wave.amplitude_sf as usize]
            * if synth.amplitude_mode { 1.0 } else { (wave.amplitude_index + 1) as f32 / 15.13 };
        let step = wave.frequency;
        let mut position = (((wave.phase & 0x1f) << 6) - (offset ^ 128) * step) & 2047;
        for value in out.iter_mut() {
            *value += c.sine[position as usize] * amplitude;
            position = (position + step) & 2047;
        }
    }
    if invert {
        out.iter_mut().for_each(|v| *v = -*v);
    }
    if envelope.has_start {
        let position = (envelope.start << 2) - offset;
        if position > 0 && position <= 128 {
            let p = position as usize;
            out[..p].fill(0.0);
            if !envelope.has_stop || envelope.start != envelope.stop {
                for (k, &h) in [0usize, 32, 64, 96].iter().enumerate() {
                    if let Some(v) = out.get_mut(p + k) {
                        *v *= c.hann[h];
                    }
                }
            }
        }
    }
    if envelope.has_stop {
        let position = ((envelope.stop + 1) << 2) - offset;
        if position > 0 && position <= 128 {
            let p = position as usize;
            for (k, &h) in [96usize, 64, 32, 0].iter().enumerate() {
                if p + k >= 4 {
                    out[p + k - 4] *= c.hann[h];
                }
            }
            out[p..].fill(0.0);
        }
    }
}

/// Adds the subband's tones of the previous and this frame, overlapped, to its samples. Reads the envelope
/// this frame sent and completes the one in effect from both frames.
pub(super) fn tones(unit: &mut Unit, ch: usize, subband: usize, out: &mut [f32]) {
    let c = constants();
    let now = unit.channels[ch].tones_prev[subband];
    let next = &mut unit.channels[ch].tones[subband];
    let (pending_next, pending_now) = (next.pending, now.pending);
    if pending_next.has_start && pending_next.start < pending_next.stop {
        next.current.has_start = true;
        next.current.start = pending_next.start + 32;
    } else if pending_now.has_start {
        next.current.has_start = true;
        next.current.start = pending_now.start;
    } else {
        next.current.has_start = false;
        next.current.start = 0;
    }
    if pending_now.has_stop && pending_now.stop >= next.current.start {
        next.current.has_stop = true;
        next.current.stop = pending_now.stop;
    } else if pending_next.has_stop {
        next.current.has_stop = true;
        next.current.stop = pending_next.stop + 32;
    } else {
        next.current.has_stop = false;
        next.current.stop = 64;
    }
    let next = *next;
    let region1 = now.current.stop >= 32;
    let region2 = next.current.start < 32;
    let (mut first, mut second) = ([0f32; 128], [0f32; 128]);
    let odd = ch == 1;
    if now.count > 0 && region1 {
        let invert = unit.waves_prev.invert_phase[subband] && odd;
        waves(&unit.waves_prev, &now, &now.current, invert, 128, &mut first);
    }
    if next.count > 0 && region2 {
        let invert = unit.waves.invert_phase[subband] && odd;
        waves(&unit.waves, &next, &next.current, invert, 0, &mut second);
    }
    let fade_out = |v: &mut [f32; 128]| v.iter_mut().zip(&c.hann[128..]).for_each(|(v, h)| *v *= h);
    let fade_in = |v: &mut [f32; 128]| v.iter_mut().zip(&c.hann[..128]).for_each(|(v, h)| *v *= h);
    if now.count > 0 && next.count > 0 && region1 && region2 {
        fade_out(&mut first);
        fade_in(&mut second);
    } else {
        if now.count > 0 && !now.current.has_stop {
            fade_out(&mut first);
        }
        if next.count > 0 && !next.current.has_start {
            fade_in(&mut second);
        }
    }
    for i in 0..SUBBAND_SAMPLES {
        out[i] += first[i] + second[i];
    }
}

/// The inverse PQF's history: 24 rows of the two halves of each sample time's 16-band transform.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub(super) struct Pqf {
    first: [[f32; 8]; 24],
    second: [[f32; 8]; 24],
    position: usize,
}

impl Default for Pqf {
    fn default() -> Self {
        Self { first: [[0.0; 8]; 24], second: [[0.0; 8]; 24], position: 0 }
    }
}

/// The history's positions step with this table (FFmpeg's "mod23_lut"), which is not quite a modulo.
const NEXT: [usize; 26] = [23, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 0];

/// Joins the 16 subbands' 128 samples each into 2048 output samples.
pub(super) fn inverse_pqf(history: &mut Pqf, input: &[f32], out: &mut [f32]) {
    let c = constants();
    out[..FRAME_SAMPLES].fill(0.0);
    for s in 0..SUBBAND_SAMPLES {
        let column: [f32; 16] = std::array::from_fn(|sb| input[sb * SUBBAND_SAMPLES + s]);
        let mut transformed = [0f32; 16];
        for i in 0..8 {
            let (mut down, mut up) = (0f32, 0f32);
            for j in 0..16 {
                down += c.pqf_down[i][j] * column[j];
                up += c.pqf_up[i][j] * column[j];
            }
            transformed[i] = down;
            transformed[i + 8] = up;
        }
        for i in 0..8 {
            history.first[history.position][i] = transformed[i + 8];
            history.second[history.position][i] = transformed[7 - i];
        }
        let mut now = history.position;
        let mut next = NEXT[now + 2];
        for t in 0..12 {
            for i in 0..8 {
                out[s * 16 + i] +=
                    history.first[now][i] * IPQF_COEFFS1[t][i] + history.second[next][i] * IPQF_COEFFS2[t][i];
                out[s * 16 + i + 8] += history.first[now][7 - i] * IPQF_COEFFS1[t][i + 8]
                    + history.second[next][7 - i] * IPQF_COEFFS2[t][i + 8];
            }
            now = NEXT[next + 2];
            next = NEXT[now + 2];
        }
        history.position = NEXT[history.position];
    }
}

#[allow(dead_code)]
pub(super) const SUBBAND_COUNT: usize = SUBBANDS;
