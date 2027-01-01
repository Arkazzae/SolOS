//! The Zelda microcode's audio renderer, as Luigi's Mansion's light protocol uses it: each 5 ms frame
//! (0x50 samples at 16 kHz) mixes every voice into the microcode's mixing buffers and writes the front
//! left and right ones to main RAM. A voice's samples come from ARAM (AFC, PCM8 or PCM16), from main
//! RAM (PCM16), from a square or saw wave or from one of four short patterns; they are resampled,
//! filtered (a low-pass and a biquad) and mixed into up to six buffers with ramped volumes. Four
//! reverb blocks feed delayed, filtered copies of buffers back in through circular buffers in main RAM.
//!
//! Ported from Dolphin's ZeldaAudioRenderer (Core/HW/DSPHLE/UCodes/Zelda.cpp); no microcode bytes are
//! included. The light protocol loads no sine table, so voices mixed by their Dolby position stay
//! silent, as they are in Dolphin.

use savestate::state;

use super::{Error, range};

/// Samples in a frame.
pub const SAMPLES: usize = 0x50;
type Buffer = [i16; SAMPLES];

/// A voice parameter block's words; the game reads them back after the first 0x80.
const VPB_WORDS: usize = 0xc0;
const VPB_STORED: usize = 0x80;
pub const VPB_SIZE: usize = VPB_WORDS * 2;

// The words of a voice parameter block.
const ENABLED: usize = 0x00;
const DONE: usize = 0x01;
const RATIO: usize = 0x02;
const RESET: usize = 0x04;
const END_REACHED: usize = 0x05;
const USE_CONSTANT: usize = 0x06;
/// Six channels of four words: buffer, target volume, current volume, unknown.
const CHANNELS: usize = 0x08;
const DOLBY_CURRENT: usize = 0x2a;
const DOLBY_TARGET: usize = 0x2b;
const USE_DOLBY: usize = 0x2c;
const POSITION_FRACTION: usize = 0x30;
const AFC_LEFT: usize = 0x32;
const CONSTANT: usize = 0x33;
const POSITION: usize = 0x34;
const BEFORE_LOOP: usize = 0x36;
const ARAM_ADDRESS: usize = 0x38;
const REMAINING: usize = 0x3a;
const RESAMPLE_HISTORY: usize = 0x3c;
const BIQUAD_HISTORY: usize = 0x54;
const AFC_SAMPLES: usize = 0x58;
const AFC_YN2: usize = 0x66;
const AFC_YN1: usize = 0x67;
const LOW_PASS_YN1: usize = 0x68;
const LOW_PASS_XN1: usize = 0x69;
const SOURCE: usize = 0x80;
const LOOPING: usize = 0x81;
const LOOP_YN1: usize = 0x82;
const LOOP_YN2: usize = 0x83;
const FILTERS: usize = 0x84;
const END_REQUESTED: usize = 0x85;
const LOOP_ADDRESS: usize = 0x88;
const LOOP_START: usize = 0x8a;
const BASE_ADDRESS: usize = 0x8c;
const BIQUAD: usize = 0xa4;
const LOW_PASS: usize = 0xa8;

// Where a voice's samples come from.
const SQUARE: u16 = 0;
const SAW: u16 = 1;
const SQUARE_QUARTER: u16 = 3;
const PATTERN_1: u16 = 4;
const AFC_LOW: u16 = 5;
const PATTERN_0: u16 = 7;
const PCM8_ARAM: u16 = 8;
const AFC_HIGH: u16 = 9;
const PATTERN_0_VARIABLE: u16 = 10;
const PATTERN_2: u16 = 11;
const PATTERN_3: u16 = 12;
const PCM16_ARAM: u16 = 16;
const PCM16_MRAM: u16 = 33;

// The mixing buffers, by the microcode's addresses of them.
const FRONT_LEFT: usize = 0;
const FRONT_RIGHT: usize = 1;
const BACK_LEFT: usize = 2;
const BACK_RIGHT: usize = 3;
const FRONT_LEFT_REVERB: usize = 4;
const FRONT_RIGHT_REVERB: usize = 5;
const BACK_LEFT_REVERB: usize = 6;
const BACK_RIGHT_REVERB: usize = 7;
const UNKNOWN_0_REVERB: usize = 8;
const UNKNOWN_1_REVERB: usize = 9;
const BUFFERS: usize = 13;
/// The buffers the four reverb blocks keep, in their order.
const REVERB_BUFFERS: [usize; 4] = [UNKNOWN_0_REVERB, UNKNOWN_1_REVERB, FRONT_LEFT_REVERB, FRONT_RIGHT_REVERB];
/// A reverb parameter block: enabled, circular buffer size (in frames), its address, two
/// destinations (buffer, 1.15 volume), eight filter coefficients.
const REVERB_WORDS: usize = 16;

fn buffer_for(id: u16) -> Option<usize> {
    Some(match id {
        0x0d00 => FRONT_LEFT,
        0x0d60 => FRONT_RIGHT,
        0x0f40 => BACK_LEFT,
        0x0ca0 => BACK_RIGHT,
        0x0e80 => FRONT_LEFT_REVERB,
        0x0ee0 => FRONT_RIGHT_REVERB,
        0x0c00 => BACK_LEFT_REVERB,
        0x0c50 => BACK_RIGHT_REVERB,
        0x0dc0 => UNKNOWN_0_REVERB,
        0x0e20 => UNKNOWN_1_REVERB,
        0x09a0 => 10,
        0x0fa0 => 11,
        0x0b00 => 12,
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Renderer {
    pub resampling: [i16; 256],
    /// Four 0x40-sample patterns; the third and fourth change every frame.
    pub patterns: [i16; 256],
    pub afc: [i16; 32],
    pub vpb_base: u32,
    pub reverb_base: u32,
    pub output_left: u32,
    pub output_right: u32,
    pub output_volume: u16,
    buffers: [Buffer; BUFFERS],
    /// The last eight samples of each reverb block's circular buffer, for its filter.
    reverb_last: [[i16; 8]; 4],
    reverb_frames: [u16; 4],
    prepared: bool,
    /// Voice frames of a sample source not rendered: a diagnostic, not guest state.
    pub silent_voices: u64,
}

impl Default for Renderer {
    fn default() -> Self {
        Renderer {
            resampling: [0; 256],
            patterns: [0; 256],
            afc: [0; 32],
            vpb_base: 0,
            reverb_base: 0,
            output_left: 0,
            output_right: 0,
            output_volume: 0,
            buffers: [[0; SAMPLES]; BUFFERS],
            reverb_last: [[0; 8]; 4],
            reverb_frames: [0; 4],
            prepared: false,
            silent_voices: 0,
        }
    }
}

state!(Renderer { resampling, patterns, afc, vpb_base, reverb_base, output_left, output_right, output_volume,
    buffers, reverb_last, reverb_frames, prepared });

/// A voice parameter block's words, as read from main RAM.
struct Vpb([u16; VPB_WORDS]);

impl Vpb {
    fn get(&self, word: usize) -> u16 {
        self.0[word]
    }

    fn signed(&self, word: usize) -> i16 {
        self.0[word] as i16
    }

    fn set(&mut self, word: usize, value: u16) {
        self.0[word] = value;
    }

    fn long(&self, word: usize) -> u32 {
        u32::from(self.0[word]) << 16 | u32::from(self.0[word + 1])
    }

    fn set_long(&mut self, word: usize, value: u32) {
        self.0[word] = (value >> 16) as u16;
        self.0[word + 1] = value as u16;
    }
}

/// A buffer times a volume (1.15 with `integer` 1, 4.12 with 4), clamped.
fn volume_in_place(buffer: &mut Buffer, volume: u16, integer: u32) {
    for sample in buffer.iter_mut() {
        let product = i32::from(*sample) * i32::from(volume);
        *sample = (product >> (16 - integer)).clamp(-0x8000, 0x7fff) as i16;
    }
}

/// Adds `source` times a 1.15 volume to `destination`, each product clamped and the sum wrapping. The
/// volume is unsigned, as in Dolphin: 0xb820 is about 1.44.
fn add_with_volume(destination: &mut [i16], source: &[i16], volume: u16) {
    for (out, &sample) in destination.iter_mut().zip(source) {
        let product = (i32::from(sample) * i32::from(volume)) >> 15;
        *out = out.wrapping_add(product.clamp(-0x8000, 0x7fff) as i16);
    }
}

/// Adds `source` to `destination` with a volume (16.16) stepping each sample; the volume after.
fn add_with_ramp(destination: &mut Buffer, source: &Buffer, mut volume: i32, step: i32) -> i32 {
    if volume == 0 && step == 0 {
        return volume;
    }
    for (out, &sample) in destination.iter_mut().zip(source) {
        *out = out.wrapping_add((((volume >> 16) * i32::from(sample)) >> 16) as i16);
        volume = volume.wrapping_add(step);
    }
    volume
}

/// Main RAM's big-endian samples at an address; zeros past its end.
fn read_ram_samples(ram: &[u8], address: u32, out: &mut [i16]) {
    let start = (address & 0x1fff_ffff) as usize;
    for (index, sample) in out.iter_mut().enumerate() {
        let at = start + index * 2;
        *sample = ram.get(at..at + 2).map_or(0, |b| i16::from_be_bytes([b[0], b[1]]));
    }
}

impl Renderer {
    /// Renders one frame of every voice to the output buffers, which move on by a frame.
    pub fn render_frame(&mut self, voices: u16, ram: &mut [u8], aram: &[u8]) -> Result<(), Error> {
        self.prepare_frame(ram)?;
        for voice in 0..voices.min(4096) {
            self.add_voice(voice, ram, aram)?;
        }
        self.finalize_frame(ram)
    }

    /// Clears the front buffers, decays the back ones and brings the reverb's delayed samples in.
    fn prepare_frame(&mut self, ram: &mut [u8]) -> Result<(), Error> {
        if self.prepared {
            return Ok(());
        }
        self.buffers[FRONT_LEFT].fill(0);
        self.buffers[FRONT_RIGHT].fill(0);
        volume_in_place(&mut self.buffers[BACK_LEFT], 0x6784, 1);
        volume_in_place(&mut self.buffers[BACK_RIGHT], 0x6784, 1);
        self.apply_reverb(ram, false)?;
        let back_left = self.buffers[BACK_LEFT_REVERB];
        let back_right = self.buffers[BACK_RIGHT_REVERB];
        add_with_volume(&mut self.buffers[FRONT_LEFT_REVERB], &back_left, 0x7fff);
        add_with_volume(&mut self.buffers[FRONT_RIGHT_REVERB], &back_left, 0xb820);
        add_with_volume(&mut self.buffers[FRONT_LEFT_REVERB], &back_right[0x28..], 0xb820);
        add_with_volume(&mut self.buffers[FRONT_RIGHT_REVERB], &back_right[0x28..], 0x7fff);
        self.buffers[BACK_LEFT_REVERB].fill(0);
        self.buffers[BACK_RIGHT_REVERB].fill(0);

        // The third pattern is filtered by itself and the fourth becomes a ramp, every frame.
        let pattern = &mut self.patterns[0x80..0xc0];
        let (mut yn2, mut yn1) = (i32::from(pattern[0x3e]), i32::from(pattern[0x3f]));
        for i in (0..0x40).step_by(2) {
            let v = yn2.wrapping_mul(yn1).wrapping_sub(i32::from(pattern[i]) << 16);
            yn2 = yn1;
            yn1 = i32::from(pattern[i]);
            pattern[i] = (v >> 16) as i16;
            let v = yn2.wrapping_mul(yn1).wrapping_add(i32::from(pattern[i + 1]) << 16).wrapping_mul(2);
            yn2 = yn1;
            yn1 = i32::from(pattern[i + 1]);
            pattern[i + 1] = (v >> 16) as i16;
        }
        let pattern = &mut self.patterns[0xc0..];
        let (yn2, yn1) = (i32::from(pattern[0x3e]), i32::from(pattern[0x3f]));
        let start = yn1;
        let mixed = yn1.wrapping_mul(yn2).wrapping_add((yn2 << 16).wrapping_add(yn1)) >> 16;
        let step = i32::from(i32::from(pattern[0]).wrapping_add(mixed) as i16);
        let step = (step & 0x1ff) | 0x2000;
        for (i, sample) in pattern.iter_mut().enumerate() {
            *sample = start.wrapping_add((i as i32 + 1) * step) as i16;
        }
        self.prepared = true;
        Ok(())
    }

    /// Before the voices, each enabled reverb block reads its oldest frame back from its circular
    /// buffer, filters it, mixes it into its destinations and keeps it as its buffer; after them, it
    /// writes its buffer to the circular buffer and moves on a frame.
    fn apply_reverb(&mut self, ram: &mut [u8], after: bool) -> Result<(), Error> {
        if self.reverb_base == 0 {
            return Ok(());
        }
        for (block, &kept) in REVERB_BUFFERS.iter().enumerate() {
            let mut words = [0i16; REVERB_WORDS];
            read_ram_samples(ram, self.reverb_base.wrapping_add(block as u32 * REVERB_WORDS as u32 * 2), &mut words);
            let enabled = words[0] as u16;
            if enabled == 0 {
                continue;
            }
            let size = words[1] as u16;
            let base = (words[2] as u16 as u32) << 16 | words[3] as u16 as u32;
            let frame = self.reverb_frames[block];
            let address = base.wrapping_add(u32::from(frame) * SAMPLES as u32 * 2);
            if !after {
                let mut buffer = [0i16; SAMPLES + 8];
                buffer[..8].copy_from_slice(&self.reverb_last[block]);
                read_ram_samples(ram, address, &mut buffer[8..]);
                self.reverb_last[block].copy_from_slice(&buffer[SAMPLES..]);
                let coefficients: [i16; 8] = words[8..16].try_into().unwrap();
                let filter = |buffer: &mut [i16; SAMPLES + 8]| {
                    for i in 0..SAMPLES {
                        let sum = (0..8).fold(0i32, |sum, j| {
                            sum.wrapping_add(i32::from(buffer[i + j]) * i32::from(coefficients[j]))
                        });
                        buffer[i] = (sum >> 15).clamp(-0x8000, 0x7fff) as i16;
                    }
                };
                if enabled & 1 != 0 {
                    filter(&mut buffer);
                }
                for destination in 0..2 {
                    let id = words[4 + destination * 2] as u16;
                    let volume = words[5 + destination * 2] as u16;
                    if let Some(target) = (id != 0).then(|| buffer_for(id)).flatten() {
                        add_with_volume(&mut self.buffers[target], &buffer[..SAMPLES], volume);
                    }
                }
                if enabled & 2 != 0 {
                    filter(&mut buffer);
                }
                self.buffers[kept].copy_from_slice(&buffer[..SAMPLES]);
            } else {
                let area = range(address, SAMPLES * 2, ram.len())?;
                for (bytes, sample) in ram[area].chunks_exact_mut(2).zip(self.buffers[kept]) {
                    bytes.copy_from_slice(&sample.to_be_bytes());
                }
                self.reverb_frames[block] = if size == 0 { 0 } else { (frame + 1) % size };
            }
        }
        Ok(())
    }

    /// Scales the front buffers by the output volume (4.12), writes them out and keeps the reverb.
    fn finalize_frame(&mut self, ram: &mut [u8]) -> Result<(), Error> {
        let volume = self.output_volume;
        volume_in_place(&mut self.buffers[FRONT_LEFT], volume, 4);
        volume_in_place(&mut self.buffers[FRONT_RIGHT], volume, 4);
        for (address, buffer) in [(self.output_left, FRONT_LEFT), (self.output_right, FRONT_RIGHT)] {
            let area = range(address, SAMPLES * 2, ram.len())?;
            for (bytes, sample) in ram[area].chunks_exact_mut(2).zip(self.buffers[buffer]) {
                bytes.copy_from_slice(&sample.to_be_bytes());
            }
        }
        self.output_left = self.output_left.wrapping_add(SAMPLES as u32 * 2);
        self.output_right = self.output_right.wrapping_add(SAMPLES as u32 * 2);
        self.apply_reverb(ram, true)?;
        self.prepared = false;
        Ok(())
    }

    /// Mixes one voice into its buffers and writes its changing words back.
    fn add_voice(&mut self, voice: u16, ram: &mut [u8], aram: &[u8]) -> Result<(), Error> {
        let address = self.vpb_base.wrapping_add(u32::from(voice) * VPB_SIZE as u32);
        let area = range(address, VPB_SIZE, ram.len())?;
        let mut vpb = Vpb([0; VPB_WORDS]);
        for (word, bytes) in vpb.0.iter_mut().zip(ram[area.clone()].chunks_exact(2)) {
            *word = u16::from_be_bytes([bytes[0], bytes[1]]);
        }
        if vpb.get(ENABLED) == 0 || vpb.get(DONE) != 0 {
            return Ok(());
        }
        let mut input = [0i16; SAMPLES];
        self.load_input(&mut input, &mut vpb, ram, aram);
        if vpb.get(LOW_PASS) != 0 {
            low_pass(&mut input, &mut vpb);
        }
        let biquad = [vpb.signed(BIQUAD), vpb.signed(BIQUAD + 1), vpb.signed(BIQUAD + 2), vpb.signed(BIQUAD + 3)];
        if vpb.get(FILTERS) & 0x20 != 0 && biquad != [0x7fff, 0, 0, 0] {
            biquad_filter(&mut input, &mut vpb, biquad);
        }
        if vpb.get(USE_DOLBY) != 0 {
            // Without a sine table every quadrant's volume is zero: only the ramp moves on.
            if vpb.get(END_REQUESTED) != 0 {
                let target = vpb.signed(DOLBY_CURRENT) / 2;
                vpb.set(DOLBY_TARGET, target as u16);
                if target == 0 {
                    vpb.set(DONE, 1);
                }
            }
            vpb.set(DOLBY_CURRENT, vpb.get(DOLBY_TARGET));
        } else {
            if vpb.get(END_REQUESTED) != 0 {
                let mut all_mute = true;
                for channel in 0..6 {
                    let target = vpb.signed(CHANNELS + channel * 4 + 2) / 2;
                    vpb.set(CHANNELS + channel * 4 + 1, target as u16);
                    all_mute &= target == 0;
                }
                if all_mute {
                    vpb.set(DONE, 1);
                }
            }
            for channel in 0..6 {
                let word = CHANNELS + channel * 4;
                let Some(buffer) = (vpb.get(word) != 0).then(|| buffer_for(vpb.get(word))).flatten() else {
                    continue;
                };
                let current = vpb.signed(word + 2);
                let delta = vpb.signed(word + 1).wrapping_sub(current);
                let step = (i32::from(delta) << 16) / SAMPLES as i32;
                if current == 0 && step == 0 {
                    continue;
                }
                let volume = add_with_ramp(&mut self.buffers[buffer], &input, i32::from(current) << 16, step);
                vpb.set(word + 2, (volume >> 16) as u16);
            }
        }
        if vpb.get(USE_CONSTANT) == 0 {
            vpb.set(RESET, 0);
        }
        for (bytes, word) in ram[area].chunks_exact_mut(2).zip(&vpb.0[..VPB_STORED]) {
            bytes.copy_from_slice(&word.to_be_bytes());
        }
        Ok(())
    }

    /// A frame of the voice's samples, resampled.
    fn load_input(&mut self, buffer: &mut Buffer, vpb: &mut Vpb, ram: &[u8], aram: &[u8]) {
        if vpb.get(USE_CONSTANT) != 0 {
            buffer.fill(vpb.signed(CONSTANT));
            return;
        }
        let ratio = u32::from(vpb.get(RATIO));
        match vpb.get(SOURCE) {
            source @ (SQUARE | SQUARE_QUARTER) => {
                let shift = if source == SQUARE { 1 } else { 2 };
                let mask = (1 << shift) - 1;
                let step = ratio << (shift - 1);
                let mut position = u32::from(vpb.get(POSITION_FRACTION)) << shift;
                for sample in buffer.iter_mut() {
                    *sample = if (position >> 16) & mask != 0 { 0xc000u16 as i16 } else { 0x4000 };
                    position = position.wrapping_add(step);
                }
                vpb.set(POSITION_FRACTION, (position >> shift) as u16);
            }
            SAW => {
                let mut position = u32::from(vpb.get(POSITION_FRACTION));
                for sample in buffer.iter_mut() {
                    *sample = position as u16 as i16;
                    position = position.wrapping_add(ratio >> 1);
                }
                vpb.set(POSITION_FRACTION, position as u16);
            }
            source @ (PATTERN_0 | PATTERN_0_VARIABLE | PATTERN_1 | PATTERN_2 | PATTERN_3) => {
                let index = match source {
                    PATTERN_1 => 1,
                    PATTERN_2 => 2,
                    PATTERN_3 => 3,
                    _ => 0,
                };
                let pattern = &self.patterns[index * 0x40..index * 0x40 + 0x40];
                let mut position = u32::from(vpb.get(POSITION_FRACTION)) << 6;
                let step = ratio << 5;
                for (i, sample) in buffer.iter_mut().enumerate() {
                    *sample = pattern[(position >> 16) as usize & 0x3f];
                    position = position.wrapping_add(step) % (0x40 << 16);
                    if source == PATTERN_0_VARIABLE {
                        let wobble = i32::from(self.buffers[BACK_RIGHT][i]) * ratio as i32;
                        position = (position << 10).wrapping_add(wobble as u32) >> 10;
                    }
                }
                vpb.set(POSITION_FRACTION, (position >> 6) as u16);
            }
            source @ (PCM8_ARAM | PCM16_ARAM | AFC_LOW | AFC_HIGH | PCM16_MRAM) => {
                // Four samples of history, then as many as the ratio needs (0x500 at most, and 0x10
                // more for a whole AFC block and a bad fraction).
                let mut raw = [0i16; 4 + 0x500 + 0x10];
                for (i, sample) in raw[..4].iter_mut().enumerate() {
                    *sample = vpb.signed(RESAMPLE_HISTORY + i);
                }
                let needed = ((u32::from(vpb.get(POSITION_FRACTION)) + SAMPLES as u32 * ratio) >> 12) as usize;
                let out = &mut raw[4..4 + needed];
                match source {
                    PCM8_ARAM => pcm_from_aram(out, vpb, aram, 1),
                    PCM16_ARAM => pcm_from_aram(out, vpb, aram, 2),
                    PCM16_MRAM => pcm_from_ram(out, vpb, ram),
                    _ => self.afc_from_aram(out, vpb, aram),
                }
                self.resample(vpb, &raw, buffer);
            }
            _ => {
                self.silent_voices = self.silent_voices.saturating_add(1);
                buffer.fill(0);
            }
        }
    }

    /// Resamples raw samples (history first) by the voice's 4.12 ratio through four-tap coefficients
    /// chosen by the fraction, or picks samples when the ratio is 4 or more.
    fn resample(&self, vpb: &mut Vpb, source: &[i16], out: &mut Buffer) {
        let at = |index: usize| source.get(index).copied().unwrap_or(0);
        let ratio = u32::from(vpb.get(RATIO));
        let mut position = u32::from(vpb.get(POSITION_FRACTION));
        if ratio >> 12 >= 4 {
            for sample in out.iter_mut() {
                position = position.wrapping_add(ratio);
                *sample = at((position >> 12) as usize);
            }
        } else {
            for sample in out.iter_mut() {
                let coefficients = &self.resampling[((position & 0xfff) >> 6) as usize * 4..][..4];
                let first = (position >> 12) as usize;
                let sum: i64 = (0..4).map(|i| 2 * i64::from(coefficients[i]) * i64::from(at(first + i))).sum();
                *sample = (sum >> 16).clamp(-0x8000, 0x7fff) as i16;
                position = position.wrapping_add(ratio);
            }
        }
        for i in 0..4 {
            vpb.set(RESAMPLE_HISTORY + i, at((position >> 12) as usize + i) as u16);
        }
        vpb.set(CONSTANT, out[SAMPLES - 1] as u16);
        vpb.set(POSITION_FRACTION, (position & 0xfff) as u16);
    }

    /// AFC samples from ARAM: blocks of 16 samples in 9 bytes (4-bit) or 5 bytes (2-bit), the unused
    /// rest of the last block kept in the voice; at the end the voice stops or loops, picking up the
    /// two samples before its loop point.
    fn afc_from_aram(&self, out: &mut [i16], vpb: &mut Vpb, aram: &[u8]) {
        if vpb.get(RESET) != 0 {
            vpb.set(AFC_YN1, 0);
            vpb.set(AFC_YN2, 0);
            vpb.set(AFC_LEFT, 0);
            vpb.set_long(REMAINING, vpb.long(LOOP_START));
            vpb.set_long(ARAM_ADDRESS, vpb.long(BASE_ADDRESS));
        }
        if vpb.get(DONE) != 0 {
            out.fill(0);
            return;
        }
        if vpb.get(AFC_LEFT) > 0x10 {
            vpb.set(AFC_LEFT, 0x10);
        }
        let mut at = 0;
        let mut requested = out.len() as u32;
        // A loop that plays nothing would never end.
        for _ in 0..64 {
            let left = u32::from(vpb.get(AFC_LEFT));
            let ready = left.min(requested);
            for i in 0..ready {
                out[at] = vpb.signed(AFC_SAMPLES + (0x10 - left + i) as usize);
                at += 1;
            }
            vpb.set(AFC_LEFT, (left - ready) as u16);
            requested -= ready;
            let remaining = vpb.long(REMAINING);
            if requested == 0 {
                return;
            } else if requested <= remaining {
                let blocks = (requested + 15) >> 4;
                let decoded = blocks << 4;
                if decoded < remaining {
                    vpb.set(AFC_LEFT, (decoded - requested) as u16);
                    vpb.set_long(REMAINING, remaining - decoded);
                } else {
                    vpb.set(AFC_LEFT, (remaining - requested) as u16);
                    vpb.set_long(REMAINING, 0);
                }
                let mut decoded_samples = [0i16; 0x510];
                let decoded_samples = &mut decoded_samples[..decoded as usize];
                self.decode_afc(vpb, aram, decoded_samples, blocks);
                let fits = out.len() - at;
                out[at..].copy_from_slice(&decoded_samples[..fits]);
                if vpb.get(AFC_LEFT) != 0 {
                    for (i, &sample) in decoded_samples[decoded as usize - 0x10..].iter().enumerate() {
                        vpb.set(AFC_SAMPLES + i, sample as u16);
                    }
                    let loop_start = vpb.long(LOOP_START);
                    if vpb.long(REMAINING) == 0 && loop_start != 0 {
                        // The samples left over are realigned for the loop to come.
                        let base = ((loop_start + 0xf) & 0xf) as usize;
                        for i in 0..usize::from(vpb.get(AFC_LEFT)) {
                            let sample = vpb.get(AFC_SAMPLES + base - i);
                            vpb.set(AFC_SAMPLES + 0xf - i, sample);
                        }
                    }
                }
                return;
            } else {
                if remaining != 0 {
                    requested -= remaining;
                    let blocks = (remaining + 15) >> 4;
                    let mut decoded_samples = [0i16; 0x510];
                    let decoded_samples = &mut decoded_samples[..(blocks << 4) as usize];
                    self.decode_afc(vpb, aram, decoded_samples, blocks);
                    out[at..at + remaining as usize].copy_from_slice(&decoded_samples[..remaining as usize]);
                    at += remaining as usize;
                }
                if vpb.get(LOOPING) == 0 {
                    vpb.set(DONE, 1);
                    out[at..].fill(0);
                    return;
                }
                // The sample source's number is also its bytes per 16 samples.
                let loop_address = vpb.long(LOOP_ADDRESS);
                let offset = (loop_address >> 4) * u32::from(vpb.get(SOURCE));
                vpb.set_long(ARAM_ADDRESS, vpb.long(BASE_ADDRESS).wrapping_add(offset));
                vpb.set(AFC_YN2, vpb.get(LOOP_YN2));
                vpb.set(AFC_YN1, vpb.get(LOOP_YN1));
                let mut block = [0i16; 16];
                self.decode_afc(vpb, aram, &mut block, 1);
                for (i, &sample) in block.iter().enumerate() {
                    vpb.set(AFC_SAMPLES + i, sample as u16);
                }
                let left = 0x10 - (loop_address & 0xf);
                vpb.set(AFC_LEFT, left as u16);
                vpb.set_long(REMAINING, vpb.long(LOOP_START).wrapping_sub(left).wrapping_sub(loop_address));
            }
        }
        out[at..].fill(0);
    }

    /// Decodes AFC blocks at the voice's ARAM address, which moves past them: each starts with a
    /// byte of scale (high nibble) and predictor (low nibble).
    fn decode_afc(&self, vpb: &mut Vpb, aram: &[u8], out: &mut [i16], blocks: u32) {
        let block_size = u32::from(vpb.get(SOURCE));
        let mut address = vpb.long(ARAM_ADDRESS) as usize;
        vpb.set_long(ARAM_ADDRESS, vpb.long(ARAM_ADDRESS).wrapping_add(blocks * block_size));
        let (mut yn1, mut yn2) = (i32::from(vpb.signed(AFC_YN1)), i32::from(vpb.signed(AFC_YN2)));
        for block in out.chunks_exact_mut(16).take(blocks as usize) {
            let byte = |offset: usize| aram.get(address + offset).copied().unwrap_or(0);
            let header = byte(0);
            let delta = i32::from((1i32 << (header >> 4)) as i16);
            let predictor = usize::from(header & 15);
            let mut nibbles = [0i16; 16];
            if block_size == u32::from(AFC_HIGH) {
                for (i, nibble) in nibbles.iter_mut().enumerate() {
                    let bits = byte(1 + i / 2) >> (4 - (i & 1) * 4) & 15;
                    *nibble = (u16::from(bits) << 12) as i16 >> 1;
                }
            } else {
                for (i, nibble) in nibbles.iter_mut().enumerate() {
                    let bits = byte(1 + i / 4) >> (6 - (i & 3) * 2) & 3;
                    *nibble = (u16::from(bits) << 14) as i16 >> 1;
                }
            }
            for (sample, &nibble) in block.iter_mut().zip(&nibbles) {
                let value = (delta * i32::from(nibble))
                    .wrapping_add(yn1 * i32::from(self.afc[predictor * 2]))
                    .wrapping_add(yn2 * i32::from(self.afc[predictor * 2 + 1]))
                    >> 11;
                let value = value.clamp(-0x8000, 0x7fff);
                *sample = value as i16;
                yn2 = yn1;
                yn1 = value;
            }
            address += block_size as usize;
        }
        vpb.set(AFC_YN2, yn2 as u16);
        vpb.set(AFC_YN1, yn1 as u16);
    }
}

/// PCM8 or PCM16 samples from ARAM, looping to the voice's loop address at its end or stopping.
fn pcm_from_aram(out: &mut [i16], vpb: &mut Vpb, aram: &[u8], size: u32) {
    if vpb.get(DONE) != 0 {
        out.fill(0);
        return;
    }
    if vpb.get(RESET) != 0 {
        let position = vpb.long(POSITION);
        vpb.set_long(REMAINING, vpb.long(LOOP_START).wrapping_sub(position));
        vpb.set_long(ARAM_ADDRESS, vpb.long(BASE_ADDRESS).wrapping_add(position * size));
    }
    vpb.set(END_REACHED, 0);
    let mut at = 0;
    let mut stalled = 0;
    while at < out.len() {
        if vpb.get(END_REACHED) != 0 {
            vpb.set(END_REACHED, 0);
            // A loop of no samples would never end.
            if vpb.get(LOOPING) == 0 || stalled > 1 {
                out[at..].fill(0);
                vpb.set(DONE, 1);
                return;
            }
            let position = vpb.long(LOOP_ADDRESS);
            vpb.set_long(POSITION, position);
            vpb.set_long(REMAINING, vpb.long(LOOP_START).wrapping_sub(position));
            vpb.set_long(ARAM_ADDRESS, vpb.long(BASE_ADDRESS).wrapping_add(position * size));
        }
        let count = vpb.long(REMAINING).min((out.len() - at) as u32);
        stalled = if count == 0 { stalled + 1 } else { 0 };
        let address = vpb.long(ARAM_ADDRESS) as usize;
        for i in 0..count as usize {
            let byte = |offset: usize| aram.get(address + offset).copied().unwrap_or(0);
            out[at + i] = if size == 1 {
                i16::from(byte(i) as i8) << 8
            } else {
                i16::from_be_bytes([byte(i * 2), byte(i * 2 + 1)])
            };
        }
        at += count as usize;
        vpb.set_long(REMAINING, vpb.long(REMAINING) - count);
        vpb.set_long(ARAM_ADDRESS, vpb.long(ARAM_ADDRESS).wrapping_add(count * size));
        if vpb.long(REMAINING) == 0 {
            vpb.set(END_REACHED, 1);
        }
    }
}

/// PCM16 samples from main RAM: the position counts samples from the base address, which becomes the
/// loop address at the loop point; at the end the last sample holds and the voice is done.
fn pcm_from_ram(out: &mut [i16], vpb: &mut Vpb, ram: &[u8]) {
    let position = vpb.get(POSITION);
    let address = vpb.long(BASE_ADDRESS).wrapping_add(u32::from(position) * 2);
    let remaining = vpb.long(REMAINING);
    let requested = out.len() as u32;
    if requested > remaining {
        let count = remaining as usize;
        read_ram_samples(ram, address, &mut out[..count]);
        let last = if count == 0 { 0 } else { out[count - 1] };
        out[count..].fill(last);
        vpb.set(POSITION, position.wrapping_add(remaining as u16));
        vpb.set_long(REMAINING, 0);
        vpb.set(DONE, 1);
    } else {
        vpb.set_long(REMAINING, remaining - requested);
        let before = vpb.get(LOOP_START).wrapping_sub(position);
        vpb.set(BEFORE_LOOP, before);
        if requested <= u32::from(before) {
            read_ram_samples(ram, address, out);
            vpb.set(POSITION, position.wrapping_add(requested as u16));
        } else {
            let before = usize::from(before);
            read_ram_samples(ram, address, &mut out[..before]);
            let loop_address = vpb.long(LOOP_ADDRESS);
            vpb.set_long(BASE_ADDRESS, loop_address);
            vpb.set(POSITION, (requested as usize - before) as u16);
            read_ram_samples(ram, loop_address, &mut out[before..]);
        }
    }
}

/// A one-pole low-pass filter with the voice's coefficient (0.7), its history reset with the voice.
fn low_pass(buffer: &mut Buffer, vpb: &mut Vpb) {
    let reset = vpb.get(RESET) != 0;
    let mut yn1 = if reset { 0 } else { i64::from(vpb.signed(LOW_PASS_YN1)) };
    let mut xn1 = if reset { 0 } else { i64::from(vpb.signed(LOW_PASS_XN1)) };
    let coefficient = i64::from(vpb.get(LOW_PASS));
    for sample in buffer.iter_mut() {
        let xn0 = i64::from(*sample);
        let yn0 = ((((xn0 - xn1) * coefficient) >> 7) + yn1).clamp(-0x8000, 0x7fff);
        *sample = yn0 as i16;
        yn1 = yn0;
        xn1 = xn0;
    }
    vpb.set(LOW_PASS_YN1, yn1 as u16);
    vpb.set(LOW_PASS_XN1, xn1 as u16);
}

/// The voice's biquad filter, with its coefficients (bn1, bn2, an1, an2) in 1.15.
fn biquad_filter(buffer: &mut Buffer, vpb: &mut Vpb, [bn1, bn2, an1, an2]: [i16; 4]) {
    let mut history = [0i64; 4];
    for (i, value) in history.iter_mut().enumerate() {
        *value = i64::from(vpb.signed(BIQUAD_HISTORY + i));
    }
    let [mut xn1, mut xn2, mut yn1, mut yn2] = history;
    for sample in buffer.iter_mut() {
        let xn0 = i64::from(*sample);
        let sum = i64::from(bn1) * xn1 + i64::from(bn2) * xn2 + i64::from(an1) * yn1 + i64::from(an2) * yn2;
        let yn0 = (sum >> 15).clamp(-0x8000, 0x7fff);
        *sample = yn0 as i16;
        xn2 = xn1;
        xn1 = xn0;
        yn2 = yn1;
        yn1 = yn0;
    }
    for (i, value) in [xn1, xn2, yn1, yn2].into_iter().enumerate() {
        vpb.set(BIQUAD_HISTORY + i, value as u16);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sets words of a voice parameter block in RAM.
    fn voice(ram: &mut [u8], address: usize, words: &[(usize, u16)]) {
        for &(word, value) in words {
            ram[address + word * 2..address + word * 2 + 2].copy_from_slice(&value.to_be_bytes());
        }
    }

    fn output(ram: &[u8], address: usize) -> Vec<i16> {
        ram[address..address + SAMPLES * 2].chunks_exact(2).map(|b| i16::from_be_bytes([b[0], b[1]])).collect()
    }

    #[test]
    fn a_pcm16_voice_from_aram_plays_at_its_volume() {
        let mut ram = vec![0u8; 0x10000];
        let mut aram = vec![0u8; 0x1000];
        for i in 0..0x100 {
            aram[i * 2..i * 2 + 2].copy_from_slice(&(i as i16 * 64).to_be_bytes());
        }
        // Ratio 1.0: the resampler's coefficients pick the second of the four samples (times 0.99997).
        // A channel at full volume halves the samples; an output volume of 2.0 makes up for it.
        let mut renderer = Renderer { vpb_base: 0x1000, output_left: 0x2000, output_right: 0x3000, output_volume: 0x2000,
            ..Renderer::default() };
        for i in 0..64 {
            renderer.resampling[i * 4 + 1] = 0x7fff;
        }
        voice(&mut ram, 0x1000, &[(ENABLED, 1), (RATIO, 0x1000), (RESET, 1), (CHANNELS, 0x0d00), (CHANNELS + 1, 0x7fff),
            (CHANNELS + 2, 0x7fff), (SOURCE, PCM16_ARAM), (LOOP_START + 1, 0x100)]);
        renderer.render_frame(1, &mut ram, &aram).unwrap();
        let left = output(&ram, 0x2000);
        // Three samples of the (empty) history first, then the voice's samples nearly unchanged.
        assert_eq!(&left[..4], &[0, 0, 0, 0]);
        assert!((i32::from(left[10]) - 7 * 64).abs() <= 4, "{left:?}");
        assert!(output(&ram, 0x3000).iter().all(|&s| s == 0));
        assert_eq!(renderer.output_left, 0x20a0);
        // The voice moved on: its reset flag cleared, its ARAM address and length advanced.
        let word = |w: usize| u16::from_be_bytes([ram[0x1000 + w * 2], ram[0x1000 + w * 2 + 1]]);
        assert_eq!(word(RESET), 0);
        assert_eq!(word(ARAM_ADDRESS + 1), 0x50 * 2);
        assert_eq!(word(REMAINING + 1), 0x100 - 0x50);
    }

    #[test]
    fn afc_blocks_decode_with_their_scale_and_predictor() {
        let mut renderer = Renderer::default();
        renderer.afc[2] = 0x800; // predictor 1: yn1 times 1.0
        let mut vpb = Vpb([0; VPB_WORDS]);
        vpb.set(SOURCE, AFC_HIGH);
        // Scale 2^11 (one nibble step is 1 after the shift by 11), predictor 1, nibbles 1 then 0s.
        let mut aram = vec![0u8; 9];
        aram[0] = 0xb1;
        aram[1] = 0x10;
        let mut out = [0i16; 16];
        renderer.decode_afc(&mut vpb, &aram, &mut out, 1);
        // Each nibble is scaled to 1.15 and halved: 1 is 0x800, times 2^11 >> 11 = 0x800.
        assert_eq!(out[0], 0x800);
        assert!(out[1..].iter().all(|&s| s == 0x800), "{out:?}");
        assert_eq!(vpb.long(ARAM_ADDRESS), 9);
        assert_eq!(vpb.get(AFC_YN1), 0x800);
    }

    #[test]
    fn a_square_wave_alternates_at_its_ratio() {
        let renderer = &mut Renderer::default();
        let mut vpb = Vpb([0; VPB_WORDS]);
        vpb.set(SOURCE, SQUARE);
        vpb.set(RATIO, 0x2000);
        let mut buffer = [0i16; SAMPLES];
        renderer.load_input(&mut buffer, &mut vpb, &[], &[]);
        // Half a period is 0x10000 / 0x2000 = 8 samples.
        assert!(buffer[..8].iter().all(|&s| s == 0x4000));
        assert!(buffer[8..16].iter().all(|&s| s == 0xc000u16 as i16));
    }
}
