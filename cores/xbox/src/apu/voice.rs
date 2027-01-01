//! NV1BA0 voice playback. The setup engine consumes 32 output samples per
//! frame, following each voice's source at its own pitch. Buffer offsets count
//! sample frames, not bytes, and EBO is inclusive. See xemu's apu_regs.h and
//! hw/xbox/mcpx/apu/vp/vp.c for the field layout and notifier conventions.

use super::{Apu, Error, Ram, reg};
use crate::fmath;

const ACTIVE: u32 = 1 << 21;
const PAUSED: u32 = 1 << 18;
const STREAM: u32 = 1 << 24;
const LOOP: u32 = 1 << 25;
const PERSIST: u32 = 1 << 23;
const MASK: u32 = 0xff_ffff;
const FRAME: usize = 32;
const MULTIPASS: u32 = 1 << 21;
const CLEAR_MIX: u32 = 1 << 26;

// Use the same portable exponential kernel as the x86 interpreter.
fn gain(power: f64) -> f32 {
    (1.0 + fmath::expm1(power * std::f64::consts::LN_10)) as f32
}

#[derive(Default, Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(super) struct Voice {
    pub locked: bool,
    pub ssl: [u32; 2],
    slot: usize,
    segment: u32,
    fraction: u32,
}

impl Voice {
    pub fn restart(&mut self) {
        self.slot = 0;
        self.segment = 0;
        self.fraction = 0;
    }
}

impl Apu {
    pub(super) fn voice_state(&mut self, handle: u32) -> Result<&mut Voice, Error> {
        if handle >= 256 {
            return Err(Error::Voice {
                handle,
                reason: "invalid handle",
            });
        }
        Ok(self.voices.entry(handle).or_default())
    }

    fn notify(&mut self, v: u32, slot: usize, ram: &mut dyn Ram) -> Result<(), Error> {
        // Two global notifications, then four 16-byte entries per voice.
        let at = self
            .get(reg::FENADDR)
            .wrapping_add(32 + 64 * v + 16 * slot as u32 + 12);
        let old = ram.read32(at)?;
        ram.write32(at, (old & 0xffff) | 0x0101_0000)?;
        self.interrupt_status |= 0x60; // FENINTSTS and FEVINTSTS
        Ok(())
    }

    pub(super) fn voice_off(&mut self, v: u32, ram: &mut dyn Ram) -> Result<(), Error> {
        let slot = self.voice_state(v)?.slot;
        self.voice_set(ram, v, 0x54, ACTIVE, 0)?;
        self.active_voices.remove(&v);
        self.notify(v, slot, ram)
    }

    pub(super) fn voice_release(&mut self, v: u32, ram: &mut dyn Ram) -> Result<(), Error> {
        self.voice_state(v)?;
        let ea = self.voice_get(ram, v, 0x6c, 0xfff)?;
        let ef = self.voice_get(ram, v, 0x18, 0xfff)?;
        self.voice_set(ram, v, 0x34, u32::MAX, (ef << 20) | (ea << 4))?;
        self.voice_set(ram, v, 0x54, 0xff00_0000, 0x66)
    }

    // The delay/attack/hold/decay/release controls count in units of
    // 16 voice frames. Model decay and release as a 60 dB fall over the
    // configured interval. The exact MCPX curve is not known.
    fn envelope(&self, v: u32, filter: bool, ram: &mut dyn Ram) -> Result<u32, Error> {
        let (config, release, level, count_mask, stage_mask) = if filter {
            (0x10, 0x18, 0x5c, 0xffff_0000, 0x0f00_0000)
        } else {
            (0x08, 0x6c, 0x58, 0x0000_ffff, 0xf000_0000)
        };
        let stage = self.voice_get(ram, v, 0x54, stage_mask)?;
        let count = self.voice_get(ram, v, 0x34, count_mask)?;
        let value = self.voice_get(ram, v, level, !MASK)?;
        let scale = |duration: u32, start: u32| {
            if duration == 0 {
                return 0;
            }
            let elapsed = duration.saturating_sub(count);
            (start as f32 * gain(-3.0 * elapsed as f64 / duration as f64)).round() as u32
        };
        let (next, ticks, gain) = match stage {
            0 => (0, 0, 255),
            1 if count > 0 => (1, count - 1, 0),
            1 => (2, 0, 0),
            2 => {
                let attack = self.voice_get(ram, v, config, 0xfff)? * 16;
                if count < attack {
                    (2, count + 1, count * 255 / attack)
                } else {
                    (3, self.voice_get(ram, v, config + 4, 0xfff000)? * 16, 255)
                }
            }
            3 if count > 0 => (3, count - 1, 255),
            3 => (4, self.voice_get(ram, v, config + 4, 0xfff)? * 16, 255),
            4 | 5 => {
                let word = ram.read32(self.voice_address(v, config + 4))?;
                let sustain = word >> 24;
                let gain = scale((word & 0xfff) * 16, 255);
                if stage == 5 || count == 0 || gain <= sustain {
                    (5, 0, sustain)
                } else {
                    (4, count - 1, gain)
                }
            }
            6 if count > 0 => {
                let duration = self.voice_get(ram, v, release, 0xfff)? * 16;
                (6, count - 1, scale(duration, value))
            }
            6 | 7 => (7, 0, 0),
            _ => {
                return Err(Error::Voice {
                    handle: v,
                    reason: "invalid envelope stage",
                });
            }
        };
        if next != stage {
            self.voice_set(ram, v, 0x54, stage_mask, next)?;
        }
        if ticks != count {
            self.voice_set(ram, v, 0x34, count_mask, ticks)?;
        }
        // Keep the release's starting level while the countdown runs.
        if next != 6 && value != gain {
            self.voice_set(ram, v, level, !MASK, gain)?;
        }
        Ok(gain)
    }

    pub(super) fn voice_frame(&mut self, ram: &mut dyn Ram) -> Result<(), Error> {
        let mut mix = [[0f32; FRAME]; 32];
        let mut visited = [false; 256];
        for top in [0x2054, 0x2060, 0x206c] {
            let Some(mut v) = self.regs.get(&top).copied() else {
                continue;
            };
            while v != 0xffff {
                if v >= 256 || visited[v as usize] {
                    return Err(Error::Voice {
                        handle: v,
                        reason: "invalid voice list",
                    });
                }
                visited[v as usize] = true;
                let link = ram.read32(self.voice_address(v, 0x7c))?;
                let state = ram.read32(self.voice_address(v, 0x54))?;
                if self.voice_state(v)?.locked {
                    v = link & 0xffff;
                    continue;
                }
                if state & ACTIVE == 0 {
                    // When requested, present SE2FE_IDLE_VOICE to the driver,
                    // which owns removal of idle voices from these lists.
                    if self.get(0x1504) & 0x8000 != 0 && self.get(reg::FECTL) & 0xe0 == 0 {
                        self.regs.insert(reg::FEDECMETH, 0x8000);
                        self.regs.insert(reg::FEDECPARAM, v);
                        self.regs.insert(reg::FECTL, self.get(reg::FECTL) | 0xfe0);
                        self.interrupt_status |= 0x10; // FETINTSTS
                        return Ok(());
                    }
                } else if state & PAUSED == 0 {
                    if state & (1 << 20) != 0 {
                        self.voice_set(ram, v, 0x54, 1 << 20, 0)?;
                    }
                    self.play(v, (link >> 16) as i16, ram, &mut mix)?;
                }
                v = link & 0xffff;
            }
        }
        for (out, sample) in self.gp.x[0x1400..].iter_mut().zip(mix.iter().flatten()) {
            *out = ((*sample as i32).clamp(-0x800000, 0x7fffff) as u32) & MASK;
        }
        Ok(())
    }

    fn play(
        &mut self,
        v: u32,
        pitch: i16,
        ram: &mut dyn Ram,
        mix: &mut [[f32; FRAME]; 32],
    ) -> Result<(), Error> {
        let filter = self.envelope(v, true, ram)?;
        let amplitude = self.envelope(v, false, ram)?;
        if self.voice_get(ram, v, 0x54, 0xf000_0000)? == 7 {
            return self.voice_off(v, ram);
        }
        let pitch_scale = self.voice_get(ram, v, 0x08, !MASK)? as i8;
        let pitch = pitch as f64 + pitch_scale as f64 * 32.0 * filter as f64 / 255.0;
        let mut voice = self.voices[&v];
        let fmt = ram.read32(self.voice_address(v, 4))?;
        let mut samples = [[0i32; 2]; FRAME];
        let amplitude = amplitude as f32 / 255.0;
        if fmt & MULTIPASS != 0 {
            let bin = &mut mix[((fmt >> 16) & 31) as usize];
            for (dest, &sample) in samples.iter_mut().zip(bin.iter()) {
                *dest = [sample as i32; 2];
            }
            if fmt & CLEAR_MIX != 0 {
                bin.fill(0.0);
            }
            return self.mix(v, fmt, ram, mix, &samples, amplitude);
        }
        let mut pos = self.voice_get(ram, v, 0x58, MASK)?;
        let mut end = self.voice_get(ram, v, 0x5c, MASK)?;
        let mut source = Source::new(
            self.voice_get(ram, v, 0x20, MASK)?,
            self.get(reg::VPSGEADDR),
            fmt,
        );
        let loop_start = self.voice_get(ram, v, 0x24, MASK)?;
        let step = ((1.0 + fmath::exp2m1(pitch / 4096.0)) * 16777216.0).round() as u64;
        // A pitch increment of 4096 doubles the source rate. Retain the
        // Q24 fraction across frames and carry whole samples across segments.
        if fmt & STREAM != 0 {
            if voice.ssl[voice.slot] & 0xff == 0 {
                if fmt & PERSIST == 0 {
                    self.voice_off(v, ram)?;
                }
                return Ok(());
            }
            end = self.segment(v, &voice, ram, &mut source)?;
        }
        'frame: for sample in &mut samples {
            if pos <= end {
                *sample = source.sample(ram, pos)?;
            }
            let phase = voice.fraction as u64 + step;
            voice.fraction = phase as u32 & MASK;
            pos += (phase >> 24) as u32;
            while pos > end {
                if fmt & STREAM != 0 {
                    pos -= end + 1;
                    voice.segment += 1;
                    if voice.segment >= voice.ssl[voice.slot] & 0xff {
                        self.notify(v, voice.slot, ram)?;
                        voice.ssl[voice.slot] = 0;
                        voice.slot ^= 1;
                        voice.segment = 0;
                        if voice.ssl[voice.slot] & 0xff == 0 {
                            pos = 0;
                            if fmt & PERSIST == 0 {
                                self.voice_set(ram, v, 0x54, ACTIVE, 0)?;
                                self.active_voices.remove(&v);
                            }
                            break 'frame;
                        }
                    }
                    end = self.segment(v, &voice, ram, &mut source)?;
                } else if fmt & LOOP != 0 {
                    if loop_start > end {
                        return Err(Error::Voice {
                            handle: v,
                            reason: "loop starts past end of buffer",
                        });
                    }
                    pos = loop_start + (pos - end - 1) % (end + 1 - loop_start);
                } else {
                    pos = end;
                    self.voice_off(v, ram)?;
                    break 'frame;
                }
            }
        }
        self.voices.insert(v, voice);
        self.voice_set(ram, v, 0x58, MASK, pos)?;
        self.mix(v, fmt, ram, mix, &samples, amplitude)
    }

    fn segment(
        &self,
        v: u32,
        voice: &Voice,
        ram: &mut dyn Ram,
        source: &mut Source,
    ) -> Result<u32, Error> {
        let index = (voice.ssl[voice.slot] >> 8) + voice.segment;
        let addr = self.get(reg::VPSSLADDR).wrapping_add(index * 8);
        source.base = ram.read32(addr)?;
        source.block = None;
        let length = ram.read32(addr.wrapping_add(4))?;
        let width = [1, 2, 36, 4][((length >> 16) & 3) as usize];
        let stride = ((length >> 18) & 31) + 1;
        let channels = 1 + ((length >> 23) & 1) as usize;
        if (width, stride, channels) != (source.width, source.stride, source.channels) {
            return Err(Error::Voice {
                handle: v,
                reason: "stream segment format differs from voice",
            });
        }
        (length & 0xffff).checked_sub(1).ok_or(Error::Voice {
            handle: v,
            reason: "empty stream segment",
        })
    }

    fn mix(
        &self,
        v: u32,
        fmt: u32,
        ram: &mut dyn Ram,
        mix: &mut [[f32; FRAME]; 32],
        samples: &[[i32; 2]; FRAME],
        amplitude: f32,
    ) -> Result<(), Error> {
        let bins = ram.read32(self.voice_address(v, 0))?;
        let mut volume = [0; 8];
        for pair in 0..3 {
            let word = ram.read32(self.voice_address(v, 0x60 + 4 * pair as u32))?;
            for c in 0..2 {
                let half = word >> (16 * c);
                volume[pair * 2 + c] = (half >> 4) & 0xfff;
                volume[6 + c] |= (half & 15) << (pair * 4);
            }
        }
        for (i, vol) in volume.into_iter().enumerate() {
            if vol == 0xfff {
                continue;
            }
            let bin = (match i {
                0..=2 => bins >> (i * 5),
                3..=5 => bins >> (16 + (i - 3) * 5),
                _ => fmt >> ((i - 6) * 5),
            } & 31) as usize;
            let (bin, headroom) = if v < 64 && i < 4 {
                (
                    ((self.hrtf_submixes >> (8 * i)) & 31) as usize,
                    self.hrtf_headroom,
                )
            } else {
                (bin, self.headroom[bin])
            };
            let gain = amplitude * gain(-(vol as f64) / 1280.0) / (1 << headroom) as f32;
            let c = i & ((fmt >> 27) as usize & 1);
            for (dest, src) in mix[bin].iter_mut().zip(samples) {
                *dest += gain * src[c] as f32;
            }
        }
        Ok(())
    }
}

/// Buffer voices index a scatter-gather window. SSL segment addresses are
/// already physical. Align reads to the RAM bus, including page crossings.
struct Source {
    base: u32,
    table: Option<u32>,
    width: u32,
    stride: u32,
    channels: usize,
    kind: u32,
    decoded: [[i32; 2]; 64],
    block: Option<u32>,
}

impl Source {
    fn new(base: u32, table: u32, fmt: u32) -> Self {
        Self {
            base,
            table: (fmt & STREAM == 0).then_some(table),
            width: [1, 2, 36, 4][(fmt >> 30) as usize],
            stride: ((fmt >> 16) & 31) + 1,
            channels: 1 + ((fmt >> 27) & 1) as usize,
            kind: (fmt >> 28) & 3,
            decoded: [[0; 2]; 64],
            block: None,
        }
    }

    fn read(&self, ram: &mut dyn Ram, offset: u32, width: u32) -> Result<u32, Error> {
        let address = self.base.wrapping_add(offset);
        let mut word = |at: u32| {
            let at = if let Some(table) = self.table {
                let page = ram.read32(table.wrapping_add((at >> 12) * 8))?;
                (page & !4095) | (at & 4095)
            } else {
                at
            };
            ram.read32(at)
        };
        let byte = address & 3;
        let mut value = word(address & !3)? >> (byte * 8);
        if byte + width > 4 {
            value |= word((address & !3).wrapping_add(4))? << ((4 - byte) * 8);
        }
        Ok(value)
    }

    fn sample(&mut self, ram: &mut dyn Ram, pos: u32) -> Result<[i32; 2], Error> {
        if self.width == 36 {
            if self.block != Some(pos / 64) {
                self.decode_block(ram, pos / 64)?;
            }
            return Ok(self.decoded[pos as usize & 63]);
        }
        let mut channels = [0; 2];
        for (c, sample) in channels.iter_mut().take(self.channels).enumerate() {
            let offset = (pos * self.stride + c as u32) * self.width;
            let word = self.read(ram, offset, self.width)?;
            *sample = match self.kind {
                0 => (word as u8 as i32 - 128) << 16,
                1 => (word as i16 as i32) << 8,
                2 => ((word << 8) as i32) >> 8,
                _ => word as i32 >> 8,
            };
        }
        Ok(channels)
    }

    // Xbox IMA blocks interleave channel DWORDs. Each channel starts
    // with an independent predictor, followed by low-nibble-first codes.
    // Like xemu we use the predictor and 63 deltas per 64-sample block.
    fn decode_block(&mut self, ram: &mut dyn Ram, block: u32) -> Result<(), Error> {
        let start = block * 36 * self.stride;
        for c in 0..self.channels {
            let offset = start + c as u32 * 4;
            let header = self.read(ram, offset, 4)?;
            let mut predictor = header as i16 as i32;
            let mut index = ((header >> 16) & 0xff).min(88) as i32;
            self.decoded[0][c] = predictor << 8;
            let mut codes = 0;
            for n in 0..63 {
                if n % 8 == 0 {
                    codes = self.read(ram, offset + (1 + n / 8) * 4 * self.stride, 4)?;
                }
                let step = STEP[index as usize];
                let code = codes & 15;
                let mut delta = step >> 3;
                for bit in 0..3 {
                    if code & (1 << bit) != 0 {
                        delta += step >> (2 - bit);
                    }
                }
                predictor =
                    (predictor + if code & 8 == 0 { delta } else { -delta }).clamp(-32768, 32767);
                index = (index + INDEX[(code & 7) as usize]).clamp(0, 88);
                self.decoded[n as usize + 1][c] = predictor << 8;
                codes >>= 4;
            }
        }
        self.block = Some(block);
        Ok(())
    }
}
const STEP: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const INDEX: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];
