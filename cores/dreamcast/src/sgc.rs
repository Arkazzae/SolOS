//! The AICA's 64 voices, mixed: PCM 16-bit, PCM 8-bit and ADPCM from sound RAM, pitch from FNS and OCT, loops,
//! a four-stage envelope, total level, direct send level and pan, and the master volume. The DSP and the effect
//! sends are not here: only what a channel sends straight to the output is heard.
//!
//! The envelope's rates and the decibel steps are approximations in the right shape (a rate is a time constant
//! that halves every third step; a step of level is a fixed number of decibels), not the chip's tables.

pub const CHANNELS: usize = 64;

/// The registers of channel `ch` start at 0x80 * ch.
fn reg(regs: &[u8], ch: usize, offset: usize) -> u32 {
    let at = ch * 0x80 + offset;
    u16::from_le_bytes([regs[at], regs[at + 1]]) as u32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Stage {
    #[default]
    Off,
    Attack,
    Decay1,
    Decay2,
    Release,
}

#[derive(Clone, Copy, Debug, Default)]
struct Voice {
    stage: Stage,
    /// Position in samples, with 10 fractional bits.
    pos: u64,
    /// The sample before and at the integer position (for interpolation), and the ADPCM decoder state.
    prev: i32,
    cur: i32,
    quant: i32,
    /// The integer position `cur` was decoded for.
    decoded: i64,
    /// Attenuation, 0.0 (none) to 1.0 (silent), and how far the attack has come (0.0 to 1.0).
    level: f32,
    attack: f32,
    noise: u32,
}

#[derive(Clone, Debug)]
pub struct Sgc {
    voices: [Voice; CHANNELS],
    /// How many voices have been keyed on.
    pub keyons: u64,
}

impl Default for Sgc {
    fn default() -> Self {
        Sgc::new()
    }
}

/// Samples an envelope stage takes to cover the whole range at `rate` (0-31): never at 0, none at 31.
fn rate_samples(rate: u32, base_seconds: f32) -> f32 {
    match rate {
        0 => f32::INFINITY,
        31.. => 0.0,
        r => base_seconds * 44100.0 * 2f32.powf(-(r as f32) / 3.0),
    }
}

/// A PCM sample: 16-bit or 8-bit signed.
fn pcm_at(ram: &[u8], pcms: u32, sa: usize, i: i64) -> i32 {
    let mask = ram.len() - 1;
    if pcms == 0 {
        let at = (sa + 2 * i as usize) & mask;
        i16::from_le_bytes([ram[at], ram[(at + 1) & mask]]) as i32
    } else {
        (ram[(sa + i as usize) & mask] as i8 as i32) << 8
    }
}

/// The 4-bit code of ADPCM sample `i`: the low nibble of a byte first.
fn adpcm_code(ram: &[u8], sa: usize, i: i64) -> u32 {
    let byte = ram[(sa + (i as usize >> 1)) & (ram.len() - 1)] as u32;
    if i & 1 == 0 { byte & 15 } else { byte >> 4 }
}

const ADPCM_SCALE: [i32; 8] = [1, 3, 5, 7, 9, 11, 13, 15];
const ADPCM_QS: [i32; 8] = [0x39, 0x39, 0x39, 0x39, 0x4C, 0x66, 0x80, 0x99];

fn adpcm_step(code: u32, quant: &mut i32, sample: &mut i32) {
    let magnitude = (code & 7) as usize;
    let delta = (*quant * ADPCM_SCALE[magnitude]) >> 3;
    *sample = (*sample + if code & 8 != 0 { -delta } else { delta }).clamp(-32768, 32767);
    *quant = ((*quant * ADPCM_QS[magnitude]) >> 6).clamp(0x7F, 0x6000);
}

fn db_gain(db: f32) -> f32 {
    10f32.powf(-db / 20.0)
}

impl Sgc {
    pub fn new() -> Sgc {
        Sgc { voices: [Voice::default(); CHANNELS], keyons: 0 }
    }

    pub fn playing(&self) -> usize {
        self.voices.iter().filter(|v| v.stage != Stage::Off).count()
    }

    /// KYONEX: every channel whose KYONB bit says on starts if it was not playing, and one that says off is
    /// released.
    pub fn key_ex(&mut self, regs: &mut [u8]) {
        for ch in 0..CHANNELS {
            let on = reg(regs, ch, 0) >> 14 & 1 == 1;
            let v = &mut self.voices[ch];
            if on && matches!(v.stage, Stage::Off | Stage::Release) {
                self.keyons += 1;
                *v = Voice { stage: Stage::Attack, level: 1.0, quant: 0x7F, decoded: -1, noise: 0x1234_5678 ^ ch as u32, ..Voice::default() };
            } else if !on && v.stage != Stage::Off && v.stage != Stage::Release {
                v.stage = Stage::Release;
            }
            // KYONEX clears itself.
            let at = ch * 0x80 + 1;
            regs[at] &= !0x80;
        }
    }

    /// One sample of the output: the sum of the voices that send straight out, left and right.
    pub fn mix(&mut self, regs: &[u8], ram: &[u8]) -> (i32, i32) {
        let (mut left, mut right) = (0i32, 0i32);
        for ch in 0..CHANNELS {
            if self.voices[ch].stage == Stage::Off {
                continue;
            }
            let (l, r) = self.voice(regs, ram, ch);
            left += l;
            right += r;
        }
        let master = regs[0x2800] as u32 & 15;
        let g = db_gain((15 - master) as f32 * 3.0);
        ((left as f32 * g) as i32, (right as f32 * g) as i32)
    }

    fn voice(&mut self, regs: &[u8], ram: &[u8], ch: usize) -> (i32, i32) {
        let r0 = reg(regs, ch, 0x00);
        let (pcms, lpctl, ssctl) = (r0 >> 7 & 3, r0 >> 9 & 1 == 1, r0 >> 10 & 1 == 1);
        let sa = ((r0 & 0x7F) << 16 | reg(regs, ch, 0x04)) as usize;
        let (lsa, lea) = (reg(regs, ch, 0x08) as i64, reg(regs, ch, 0x0C) as i64);
        let r10 = reg(regs, ch, 0x10);
        let (ar, d1r, d2r) = (r10 & 31, r10 >> 5 & 31, r10 >> 10 & 31);
        let r14 = reg(regs, ch, 0x14);
        let (rr, dl) = (r14 & 31, r14 >> 5 & 31);
        let r18 = reg(regs, ch, 0x18);
        let (fns, oct) = (r18 & 0x3FF, ((r18 >> 11 & 15) as i32) << 28 >> 28);
        let r24 = reg(regs, ch, 0x24);
        let (disdl, dipan) = (r24 >> 8 & 15, r24 & 31);
        let tl = reg(regs, ch, 0x28) >> 8 & 255;

        let v = &mut self.voices[ch];
        // The envelope.
        match v.stage {
            Stage::Attack => {
                // The attack rises faster than it would in decibels: the attenuation falls as (1 - t)^4.
                let n = rate_samples(ar, 8.0);
                v.attack = if n == 0.0 { 1.0 } else { v.attack + 1.0 / n };
                v.level = (1.0 - v.attack).clamp(0.0, 1.0).powi(4);
                if v.attack >= 1.0 {
                    v.level = 0.0;
                    v.stage = Stage::Decay1;
                }
            }
            Stage::Decay1 => {
                let target = dl as f32 / 31.0;
                let n = rate_samples(d1r, 40.0);
                v.level = (v.level + 1.0 / n).min(1.0);
                if v.level >= target {
                    v.stage = Stage::Decay2;
                }
            }
            Stage::Decay2 => {
                let n = rate_samples(d2r, 40.0);
                v.level = (v.level + 1.0 / n).min(1.0);
            }
            Stage::Release => {
                let n = rate_samples(rr, 40.0);
                v.level = (v.level + 1.0 / n).min(1.0);
                if v.level >= 1.0 {
                    v.stage = Stage::Off;
                    return (0, 0);
                }
            }
            Stage::Off => return (0, 0),
        }
        // The sample at the position, interpolated with the next.
        let index = (v.pos >> 10) as i64;
        let frac = (v.pos & 1023) as i32;
        let sample = if ssctl {
            v.noise ^= v.noise << 13;
            v.noise ^= v.noise >> 17;
            v.noise ^= v.noise << 5;
            (v.noise >> 16) as i16 as i32
        } else if pcms >= 2 {
            // ADPCM decodes sequentially: the sample at the position and the next one.
            while v.decoded < index + 1 {
                v.decoded += 1;
                let (mut q, mut s) = (v.quant, v.cur);
                adpcm_step(adpcm_code(ram, sa, v.decoded), &mut q, &mut s);
                v.prev = v.cur;
                v.quant = q;
                v.cur = s;
            }
            v.prev + (((v.cur - v.prev) * frac) >> 10)
        } else {
            let a = pcm_at(ram, pcms, sa, index);
            let b = pcm_at(ram, pcms, sa, index + 1);
            a + (((b - a) * frac) >> 10)
        };
        // Advance: (1024 + FNS) << OCT, in 1/1024 sample.
        let base = 1024 + fns as i64;
        let step = if oct >= 0 { base << oct } else { base >> -oct };
        v.pos += step as u64;
        let end = lea.max(1);
        if (v.pos >> 10) as i64 >= end {
            if lpctl {
                v.pos = (lsa as u64) << 10 | (v.pos & 1023);
                if pcms >= 2 && !ssctl {
                    // The ADPCM decoder's state at the loop start is what decoding from the start gives.
                    let (mut q, mut s) = (0x7F, 0);
                    for i in 0..lsa.max(0) {
                        adpcm_step(adpcm_code(ram, sa, i), &mut q, &mut s);
                    }
                    v.decoded = lsa.max(0) - 1;
                    v.prev = s;
                    v.cur = s;
                    v.quant = q;
                }
            } else {
                v.stage = Stage::Off;
            }
        }
        // Levels: the envelope, the total level, and the direct send with its pan.
        let env_db = v.level * 96.0;
        let tl_db = tl as f32 * 0.375;
        let send = if disdl == 0 { 0.0 } else { db_gain((15 - disdl) as f32 * 3.0) };
        let gain = db_gain(env_db + tl_db) * send;
        let pan = (dipan & 15) as f32;
        let (left_att, right_att) = if dipan == 0 {
            (0.0, 0.0)
        } else if dipan & 16 != 0 {
            (if dipan & 15 == 15 { f32::INFINITY } else { pan * 3.0 }, 0.0)
        } else {
            (0.0, if dipan & 15 == 15 { f32::INFINITY } else { pan * 3.0 })
        };
        let amplitude = sample as f32 * gain;
        ((amplitude * db_gain(left_att)) as i32, (amplitude * db_gain(right_att)) as i32)
    }
}

savestate::state!(Voice { stage, pos, prev, cur, quant, decoded, level, attack, noise });

savestate::state!(Sgc { voices, keyons });

impl savestate::State for Stage {
    fn save(&self, out: &mut Vec<u8>) {
        out.push(*self as u8);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        *self = match savestate::take(input, 1)?[0] {
            0 => Self::Off,
            1 => Self::Attack,
            2 => Self::Decay1,
            3 => Self::Decay2,
            4 => Self::Release,
            _ => return Err(savestate::BadState),
        };
        Ok(())
    }
}
