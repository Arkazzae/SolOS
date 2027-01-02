//! YM2610 sample formats. End addresses select the final 256-byte block,
//! inclusive. The B channel can share V1 or have its own V2 ROM.
use super::{MASTER, pan};
use savestate::state;

#[derive(Clone, Default)]
pub(super) struct Adpcm {
    channels: [Voice; 7],
    pub ended: u8,
}

state!(Adpcm { channels, ended });

#[derive(Clone, Default)]
struct Voice {
    start: u32,
    end: u32,
    pos: u32,
    active: bool,
    phase: u64,
    signal: i32,
    step: i32,
}

state!(Voice {
    start,
    end,
    pos,
    active,
    phase,
    signal,
    step
});

impl Adpcm {
    pub fn write(&mut self, r: &[[u8; 256]; 2], bank: usize, address: u8, value: u8) {
        if bank == 1 {
            for i in 0..6 {
                if value & (1 << i) == 0 {
                    continue;
                }
                let block = |base| u16::from_le_bytes([r[1][base + i], r[1][base + i + 8]]);
                self.channels[i] = Voice::new(
                    block(0x10),
                    block(0x20),
                    value & 128 == 0 && self.ended & (1 << i) == 0,
                    false,
                );
            }
        } else if address == 0x1c {
            self.ended &= !value;
        } else {
            let block = |i| u16::from_le_bytes([r[0][i], r[0][i + 1]]);
            self.channels[6] = Voice::new(
                block(0x12),
                block(0x14),
                value & 0x81 == 0x80 && self.ended & 128 == 0,
                true,
            );
        }
    }

    pub fn mix(&mut self, mix: &mut [i32; 2], r: &[[u8; 256]; 2], samples: &[Vec<u8>; 2]) {
        for (i, voice) in self.channels.iter_mut().enumerate() {
            if !voice.active {
                continue;
            }
            let b = i == 6;
            let source = if b && !samples[1].is_empty() {
                &samples[1]
            } else {
                &samples[0]
            };
            let delta = u16::from_le_bytes([r[0][0x19], r[0][0x1a]]);
            voice.phase += u64::from(MASTER) * if b { u64::from(delta) } else { 1 };
            let period = 48_000u64 * 3 * if b { 144 * 65536 } else { 432 };
            while voice.phase >= period {
                voice.phase -= period;
                if voice.pos == voice.end && b && r[0][0x10] & 16 != 0 {
                    voice.pos = voice.start;
                    voice.step = 127;
                    voice.signal = 0;
                }
                if voice.pos >= voice.end || voice.pos as usize / 2 >= source.len() {
                    let flag = if b { 128 } else { 1 << i };
                    self.ended |= flag & !r[0][0x1c];
                    voice.active = false;
                    break;
                }
                let byte = source[voice.pos as usize / 2];
                let code = if voice.pos & 1 == 0 {
                    byte >> 4
                } else {
                    byte & 15
                };
                voice.decode(code, b);
                voice.pos += 1;
            }
            if !voice.active {
                continue;
            }
            if b {
                pan(mix, r[0][0x11], voice.signal * i32::from(r[0][0x1b]) / 512);
            } else {
                let ctrl = r[1][8 + i];
                let attenuation = 94 - (r[1][1] & 63) - (ctrl & 31);
                let value =
                    (voice.signal * (16 - i32::from(attenuation & 7))) >> (2 + attenuation / 8);
                pan(mix, ctrl, value);
            }
        }
    }

    pub fn valid(&self) -> bool {
        self.channels.iter().enumerate().all(|(i, v)| {
            v.start < 1 << 25
                && v.end <= 1 << 25
                && v.pos <= 1 << 25
                && (-32768..=32767).contains(&v.signal)
                && (0..=if i == 6 { 24576 } else { 48 }).contains(&v.step)
                && v.phase < 48_000u64 * 3 * if i == 6 { 144 * 65536 } else { 432 }
        })
    }
}

impl Voice {
    fn new(first: u16, last: u16, active: bool, b: bool) -> Self {
        Self {
            start: u32::from(first) * 512,
            end: (u32::from(last) + 1) * 512,
            pos: u32::from(first) * 512,
            active,
            step: if b { 127 } else { 0 },
            ..Self::default()
        }
    }

    fn decode(&mut self, code: u8, b: bool) {
        // A uses floor(16 * 1.1^index). B adapts the step directly.
        const STEPS: [i32; 49] = [
            16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107,
            118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544,
            598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552,
        ];
        let step = if b {
            self.step
        } else {
            STEPS[self.step as usize]
        };
        let magnitude = usize::from(code & 7);
        let change = (2 * magnitude as i32 + 1) * step / 8;
        self.signal += if code & 8 == 0 { change } else { -change };
        if b {
            self.signal = self.signal.clamp(-32768, 32767);
            let scale = [57, 57, 57, 57, 77, 102, 128, 153][magnitude];
            self.step = (step * scale / 64).clamp(127, 24576);
        } else {
            self.signal = (self.signal << 20) >> 20;
            let change = [-1, -1, -1, -1, 2, 5, 7, 9][magnitude];
            self.step = (self.step + change).clamp(0, 48);
        }
    }
}
