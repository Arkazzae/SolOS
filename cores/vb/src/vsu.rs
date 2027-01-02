//! Virtual Sound Unit. Frequencies are tracked in CPU clocks to avoid
//! drifting against the timer and VIP over long runs.

use savestate::state;

const SAMPLE: u32 = 480; // 20 MHz / 480 = 41.67 kHz
const INTERVAL: u32 = 76_800; // 3.84 ms

#[derive(Clone, Default)]
struct Channel {
    regs: [u8; 8],
    current: u16,
    phase: u32,
    pos: u8,
    duration: u32,
    envelope: u8,
    env_clock: u32,
    mod_clock: u32,
    mod_pos: u8,
    noise: u16,
}

state!(Channel {
    regs,
    current,
    phase,
    pos,
    duration,
    envelope,
    env_clock,
    mod_clock,
    mod_pos,
    noise
});

impl Channel {
    fn active(&self) -> bool {
        self.regs[0] & 0x80 != 0
    }
    fn stop(&mut self) {
        self.regs[0] &= 0x7f;
    }

    fn write(&mut self, n: usize, value: u8) {
        self.regs[n] = value;
        match n {
            0 => {
                self.phase = 0;
                self.pos = 0;
                self.duration = (u32::from(value & 31) + 1) * INTERVAL;
                self.env_clock = 0;
                self.mod_clock = 0;
                self.mod_pos = 0;
                self.noise = 0;
            }
            2 => self.current = (self.current & 0x700) | u16::from(value),
            3 => self.current = (self.current & 0xff) | (u16::from(value & 7) << 8),
            4 => self.envelope = value >> 4,
            5 => self.noise = 0,
            _ => (),
        }
    }

    fn frequency_effect(&mut self, modulation: &[u8; 32]) {
        let control = self.regs[5];
        let sweep = self.regs[7];
        let period = u32::from((sweep >> 4) & 7) * if sweep & 0x80 == 0 { 19200 } else { 153600 };
        if control & 0x40 == 0 || period == 0 {
            return;
        }
        self.mod_clock += SAMPLE;
        if self.mod_clock < period {
            return;
        }
        self.mod_clock = 0;
        if control & 0x10 != 0 {
            if self.mod_pos < 32 {
                let base = u16::from_le_bytes([self.regs[2], self.regs[3]]);
                let offset = modulation[self.mod_pos as usize] as i8;
                self.current = base.wrapping_add_signed(i16::from(offset)) & 0x7ff;
                self.mod_pos += 1;
                if self.mod_pos == 32 && control & 0x20 != 0 {
                    self.mod_pos = 0;
                }
            }
        } else {
            let delta = self.current >> (sweep & 7);
            if sweep & 8 == 0 {
                self.current -= delta;
            } else if self.current + delta > 2047 {
                self.stop();
            } else {
                self.current += delta;
            }
        }
    }

    fn envelope_step(&mut self) {
        let setting = self.regs[4];
        let period = (u32::from(setting & 7) + 1) * 4 * INTERVAL;
        self.env_clock += SAMPLE;
        if self.env_clock >= period {
            self.env_clock = 0;
            if self.regs[5] & 1 != 0 {
                let grow = setting & 8 != 0;
                if grow && self.envelope < 15 {
                    self.envelope += 1;
                } else if !grow && self.envelope > 0 {
                    self.envelope -= 1;
                } else if self.regs[5] & 2 != 0 {
                    self.envelope = setting >> 4;
                }
            }
        }
    }

    fn mix(&mut self, id: usize, waves: &[[u8; 32]; 6], out: &mut [i32; 2]) {
        if !self.active() {
            return;
        }
        let period = (2048 - u32::from(self.current)) * if id == 5 { 40 } else { 4 };
        self.phase += SAMPLE;
        let steps = self.phase / period;
        self.phase %= period;
        let sample = if id == 5 {
            let tap = [14, 10, 13, 4, 8, 6, 9, 11][((self.regs[5] >> 4) & 7) as usize];
            for _ in 0..steps {
                let bit = 1 ^ ((self.noise >> 7) & 1) ^ ((self.noise >> tap) & 1);
                self.noise = ((self.noise << 1) | bit) & 0x7fff;
            }
            (self.noise & 1) as u8 * 63
        } else {
            self.pos = self.pos.wrapping_add(steps as u8) & 31;
            let table = self.regs[6] & 7;
            if table < 5 {
                waves[table as usize][self.pos as usize]
            } else {
                0
            }
        };
        for (sum, volume) in out.iter_mut().zip([self.regs[1] >> 4, self.regs[1] & 15]) {
            let level = volume * self.envelope;
            let gain = (level >> 3) + u8::from(level != 0);
            *sum += i32::from(sample) * i32::from(gain);
        }
        self.envelope_step();
        if id == 4 {
            self.frequency_effect(&waves[5]);
        }
        if self.regs[0] & 32 != 0 {
            self.duration = self.duration.saturating_sub(SAMPLE);
            if self.duration == 0 {
                self.stop();
            }
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Vsu {
    waves: [[u8; 32]; 6],
    channels: [Channel; 6],
    clock: u32,
    dc: [i32; 2],
    last: [i16; 2],
}

state!(Vsu {
    waves,
    channels,
    clock,
    dc,
    last
});

impl Vsu {
    pub fn valid(&self) -> bool {
        self.clock < SAMPLE
            && self.dc.iter().all(|&d| (0..=50_000_000).contains(&d))
            && self.waves[..5].iter().flatten().all(|&v| v < 64)
            && self.channels.iter().all(|c| {
                c.current <= 2047
                    && c.phase < 81920
                    && c.pos < 32
                    && c.duration <= 32 * INTERVAL
                    && c.envelope <= 15
                    && c.env_clock < 32 * INTERVAL
                    && c.mod_clock < 7 * 153600
                    && c.mod_pos <= 32
                    && c.noise < 32768
            })
    }

    pub fn write(&mut self, addr: u32, value: u8) {
        let n = (addr as usize & 0x7ff) >> 2;
        match n {
            0..=159 if !self.channels.iter().any(Channel::active) => {
                self.waves[n >> 5][n & 31] = value & 63
            }
            160..=191 if !self.channels[4].active() => self.waves[5][n & 31] = value,
            256..=351 if n & 15 < 8 => self.channels[(n - 256) >> 4].write(n & 7, value),
            352 if value & 1 != 0 => {
                for ch in &mut self.channels {
                    ch.stop();
                }
            }
            _ => (),
        }
    }

    pub fn tick(&mut self, cycles: u32) {
        self.clock += cycles;
        if self.clock < SAMPLE {
            return;
        }
        self.clock -= SAMPLE;
        let mut mix = [0, 0];
        for (id, ch) in self.channels.iter_mut().enumerate() {
            ch.mix(id, &self.waves, &mut mix);
        }
        // Approximate the output coupling capacitor with a 22 ms DC filter.
        // Keep 10 fractional bits in its state for quiet signals.
        for (i, sample) in mix.into_iter().enumerate() {
            let input = (sample >> 4) * 48;
            let out = input - (self.dc[i] >> 10);
            self.dc[i] += (input * 1024 - self.dc[i]) / 917;
            self.last[i] = out.clamp(-32768, 32767) as i16;
        }
    }

    pub fn output(&self) -> [i16; 2] {
        self.last
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn advance(vsu: &mut Vsu, samples: usize) {
        for _ in 0..samples {
            vsu.tick(SAMPLE);
        }
    }

    #[test]
    fn waveform_write_protection_and_automatic_stop() {
        let mut v = Vsu::default();
        v.write(0, 0xff);
        v.write(0x400, 0xa0);
        v.write(0, 0);
        assert_eq!(v.waves[0][0], 63);
        advance(&mut v, 159);
        assert!(v.channels[0].active());
        advance(&mut v, 1);
        assert!(!v.channels[0].active());
        v.write(0, 0);
        assert_eq!(v.waves[0][0], 0);
    }

    #[test]
    fn repeating_envelope_and_modulation_use_independent_clocks() {
        let mut v = Vsu::default();
        v.write(0x280, 0xff); // first pitch offset is -1
        v.write(0x284, 5);
        v.write(0x508, 20);
        v.write(0x510, 0x10); // decay from 1
        v.write(0x514, 0x73); // repeat envelope and modulation
        v.write(0x51c, 0x10);
        v.write(0x500, 0x80);
        v.write(0x280, 20); // ignored while channel 5 is active
        advance(&mut v, 40);
        assert_eq!(v.channels[4].current, 19);
        advance(&mut v, 40);
        assert_eq!(v.channels[4].current, 25);
        advance(&mut v, 560);
        assert_eq!(v.channels[4].envelope, 0);
        advance(&mut v, 640);
        assert_eq!(v.channels[4].envelope, 1);
        assert_eq!(v.channels[4].mod_pos, 0);
        v.write(0x50c, 6);
        v.write(0x514, 0x40); // sweep upward
        v.write(0x51c, 0x19);
        advance(&mut v, 40);
        assert!(!v.channels[4].active());
    }
}
