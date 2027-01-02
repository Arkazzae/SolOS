//! Two TIA channels clocked twice per scanline. Each AUDF prescaler
//! feeds the selected tone divider or polynomial noise circuit.

use savestate::state;

const COLOR_HZ: u32 = 3_579_545;

#[derive(Clone, Default)]
pub(super) struct Sound {
    voices: [Voice; 2],
    ticks: u8,
    phase: u32,
    dc: i32,
}

state!(Sound { voices, ticks, phase, dc });

#[derive(Clone)]
struct Voice {
    control: u8,
    pitch: u8,
    volume: u8,
    counter: u8,
    div3: u8,
    div31: u8,
    poly4: u16,
    poly5: u16,
    poly9: u16,
    high: bool,
}

state!(Voice { control, pitch, volume, counter, div3, div31, poly4, poly5, poly9, high });

impl Default for Voice {
    fn default() -> Self {
        Self {
            control: 0,
            pitch: 0,
            volume: 0,
            counter: 0,
            div3: 0,
            div31: 0,
            poly4: 15,
            poly5: 31,
            poly9: 511,
            high: true,
        }
    }
}

fn shift(value: &mut u16, width: u8, tap: u8) -> bool {
    let feedback = (*value ^ (*value >> tap)) & 1;
    *value = (*value >> 1) | (feedback << (width - 1));
    *value & 1 != 0
}

impl Voice {
    fn clock(&mut self) {
        if self.counter < self.pitch {
            self.counter += 1;
            return;
        }
        self.counter = 0;
        if self.control >= 12 {
            self.div3 = (self.div3 + 1) % 3;
            if self.div3 != 0 {
                return;
            }
        }
        self.div31 = (self.div31 + 1) % 31;
        let gate = matches!(self.div31, 0 | 13);
        let noise = shift(&mut self.poly5, 5, 2);
        match self.control {
            0 | 11 => self.high = true,
            1 => self.high = shift(&mut self.poly4, 4, 1),
            2 if gate => self.high = shift(&mut self.poly4, 4, 1),
            3 if noise => self.high = shift(&mut self.poly4, 4, 1),
            4 | 5 | 12 | 13 => self.high = !self.high,
            6 | 10 | 14 => self.high = self.div31 < 13,
            7 | 15 if noise => self.high = !self.high,
            8 => self.high = shift(&mut self.poly9, 9, 4),
            9 => self.high = noise,
            _ => {}
        }
    }
}

impl Sound {
    pub fn valid(&self) -> bool {
        self.ticks < 38
            && self.phase < COLOR_HZ
            && (0..=30_720).contains(&self.dc)
            && self.voices.iter().all(|v| {
                v.control < 16
                    && v.pitch < 32
                    && v.volume < 16
                    && v.counter < 32
                    && v.div3 < 3
                    && v.div31 < 31
                    && v.poly4 < 16
                    && v.poly5 < 32
                    && v.poly9 < 512
            })
    }

    pub fn write(&mut self, reg: u8, data: u8) {
        let v = &mut self.voices[usize::from((reg - 0x15) & 1)];
        match reg {
            0x15 | 0x16 => {
                v.control = data & 15;
                if matches!(v.control, 0 | 11) {
                    v.high = true;
                }
            }
            0x17 | 0x18 => v.pitch = data & 31,
            _ => v.volume = data & 15,
        }
    }

    pub fn tick(&mut self, audio: &mut Vec<i16>) {
        self.ticks += 1;
        if self.ticks == 38 {
            self.ticks = 0;
            for v in &mut self.voices {
                v.clock();
            }
        }
        self.phase += 3 * 48_000;
        if self.phase >= COLOR_HZ {
            self.phase -= COLOR_HZ;
            let mut level = 0;
            for v in &self.voices {
                if v.high {
                    level += i32::from(v.volume) * 1024;
                }
            }
            // AC coupling also lets volume-register writes produce sound.
            let sample = level - self.dc;
            self.dc += sample >> 8;
            audio.extend([sample as i16; 2]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_voices_prescale_pure_tones_and_are_mixed_to_both_ears() {
        let mut a = Sound::default();
        for channel in 0..2 {
            a.write(0x15 + channel, 4);
            a.write(0x17 + channel, 1);
            a.write(0x19 + channel, 15);
        }
        let mut stream = Vec::new();
        for _ in 0..75 {
            a.tick(&mut stream);
        }
        assert!(a.voices.iter().all(|v| v.high));
        a.tick(&mut stream);
        assert!(a.voices.iter().all(|v| !v.high));
        for _ in 0..76 {
            a.tick(&mut stream);
        }
        assert!(a.voices.iter().all(|v| v.high));
        assert_eq!(&stream[..2], &[30720, 30720]);
        assert!(stream.iter().any(|&v| v < 0));
    }

    #[test]
    fn noise_polynomials_have_maximal_periods() {
        for (width, tap) in [(4, 1), (5, 2), (9, 4)] {
            let initial = (1 << width) - 1;
            let mut value = initial;
            for step in 1..=initial {
                shift(&mut value, width, tap);
                assert_ne!(value, 0);
                assert_eq!(value == initial, step == initial);
            }
        }
    }
}
