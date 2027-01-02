use super::{WonderSwan, word};
use savestate::state;

#[derive(Clone, Default)]
pub(super) struct Sound {
    cycles: [u16; 4],
    index: [u8; 4],
    pub(super) sweep: u16,
    dma_reload: [u8; 7],
    dma_phase: u8,
}
state!(Sound {
    cycles,
    index,
    sweep,
    dma_reload,
    dma_phase
});

fn voice(sample: u8, volume: u8) -> (u16, i16) {
    let n = u16::from(sample);
    match volume & 3 {
        0 => (0, 0),
        2 => (n / 2, n as i16 / 2 - 64),
        _ => (n, n as i16 - 128),
    }
}

impl Sound {
    pub(super) fn valid(&self) -> bool {
        self.cycles.iter().all(|n| *n < 2048)
            && self.index.iter().all(|n| *n < 32)
            && self.sweep < 4096
            && self.dma_phase < 12
    }

    /// One stereo pair per 64 CPU clocks. Keep unsigned channel sums
    /// available on the hardware ports and center the host mix at zero.
    pub(super) fn sample(&mut self, io: &mut [u8; 256], ram: &[u8]) -> [i16; 2] {
        let control = io[0x90];
        if control & 0x44 == 0x44 {
            self.sweep += 1;
            if self.sweep >= 128 * (u16::from(io[0x8d] & 31) + 1) {
                self.sweep = 0;
                let next = word(io, 0x84).wrapping_add_signed(io[0x8c] as i8 as i16) & 2047;
                io[0x84..0x86].copy_from_slice(&next.to_le_bytes());
            }
        }

        let mut raw = [0u16; 2];
        let mut mix = [0i16; 2];
        for ch in 0..4 {
            let volume = io[0x88 + ch];
            let pcm = ch == 1 && control & 0x20 != 0;
            if control & (1 << ch) != 0 {
                let period = 2048 - (word(io, 0x80 + 2 * ch) & 2047);
                self.cycles[ch] += 64;
                let steps = self.cycles[ch] / period;
                self.cycles[ch] %= period;
                self.index[ch] = self.index[ch].wrapping_add(steps as u8) & 31;
                if ch == 3 && io[0x8e] & 0x10 != 0 {
                    let tap = [14, 10, 13, 4, 8, 6, 9, 11][usize::from(io[0x8e] & 7)];
                    let mut lfsr = word(io, 0x92);
                    for _ in 0..steps {
                        let bit = 1 ^ (((lfsr >> tap) ^ (lfsr >> 7)) & 1);
                        lfsr = ((lfsr << 1) | bit) & 0x7fff;
                    }
                    io[0x92..0x94].copy_from_slice(&lfsr.to_le_bytes());
                }
            } else if !pcm {
                continue;
            }

            let sample = if ch == 3 && control & 0x80 != 0 {
                (io[0x92] & 1) * 15
            } else {
                let index = usize::from(self.index[ch]);
                let base = (usize::from(io[0x8f]) << 6) + ch * 16;
                (ram[base + index / 2] >> (4 * (index & 1))) & 15
            };
            for side in 0..2 {
                let shift = 1 - side;
                let (value, centered) = if pcm {
                    voice(volume, io[0x94] >> (shift * 2))
                } else {
                    let gain = (volume >> (shift * 4)) & 15;
                    (
                        u16::from(sample * gain),
                        (i16::from(sample) - 8) * i16::from(gain),
                    )
                };
                raw[side] += value;
                mix[side] += centered * 64;
            }
        }
        io[0x96..0x98].copy_from_slice(&raw[1].to_le_bytes());
        io[0x98..0x9a].copy_from_slice(&raw[0].to_le_bytes());
        io[0x9a..0x9c].copy_from_slice(&(raw[0] + raw[1]).to_le_bytes());
        if io[0x91] & 8 != 0 {
            mix
        } else if io[0x91] & 1 != 0 {
            [((i32::from(mix[0]) + i32::from(mix[1])) / 2) as i16; 2]
        } else {
            [0; 2]
        }
    }
}

impl WonderSwan {
    fn sound_counter(&self, port: usize) -> u32 {
        u32::from(word(&self.io, port)) | (u32::from(self.io[port + 2] & 15) << 16)
    }

    pub(super) fn set_sound_dma(&mut self, port: usize, mut value: u8) {
        if port == 0x52 {
            // Support the channel 2 target. Hyper Voice is a separate unit.
            if value & 0x10 != 0 || self.sound_counter(0x4e) == 0 {
                value &= !0x80;
            }
        } else {
            if matches!(port, 0x4c | 0x50) {
                value &= 15;
            }
            // The repeat reload registers track software writes only.
            self.sound.dma_reload[port - 0x4a] = value;
        }
        self.io[port] = value;
    }

    pub(super) fn sound_dma(&mut self) {
        let control = self.io[0x52];
        if control & 0x80 == 0 || !self.color() {
            return;
        }
        self.sound.dma_phase += 1;
        if self.sound.dma_phase < [12, 8, 4, 2][usize::from(control & 3)] {
            return;
        }
        self.sound.dma_phase = 0;
        if control & 4 != 0 {
            self.io[0x89] = 0;
            return;
        }
        let count = self.sound_counter(0x4e);
        if count == 0 {
            self.io[0x52] &= !0x80;
            return;
        }
        let src = self.sound_counter(0x4a);
        self.io[0x89] = self.read(src as usize);
        self.delay += 7;
        let delta = if control & 0x40 != 0 { -1 } else { 1 };
        let next = src.wrapping_add_signed(delta) & 0xfffff;
        self.io[0x4a..0x4d].copy_from_slice(&next.to_le_bytes()[..3]);
        self.io[0x4e..0x51].copy_from_slice(&(count - 1).to_le_bytes()[..3]);
        if count == 1 {
            if control & 8 != 0 {
                self.io[0x4a..0x4d].copy_from_slice(&self.sound.dma_reload[..3]);
                self.io[0x4e..0x51].copy_from_slice(&self.sound.dma_reload[4..]);
            } else {
                self.io[0x52] &= !0x80;
            }
        }
    }
}
