//! Integer ADSR derived from measured PSP envelope-height vectors, without
//! adopting emulator implementation code. See pspautotests audio/sascore.

pub(super) const MAX_HEIGHT: u32 = 0x4000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Phase {
    Off,
    Attack,
    Decay,
    Sustain,
    Release,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Envelope {
    pub rates: [u32; 4],
    pub modes: [u32; 4],
    pub level: u32,
    pub height: u32,
    phase: Phase,
}

impl Default for Envelope {
    fn default() -> Self {
        Self {
            rates: [0; 4],
            modes: [0, 1, 0, 1],
            level: 0x100,
            height: 0,
            phase: Phase::Off,
        }
    }
}

impl Envelope {
    pub fn key_on(&mut self) {
        self.phase = Phase::Attack;
        self.height = 0;
    }
    pub fn key_off(&mut self) {
        self.phase = Phase::Release;
    }
    pub fn stop(&mut self) {
        self.phase = Phase::Off;
        self.height = 0;
    }

    pub fn set_rates(&mut self, mask: u32, values: [u32; 4]) -> bool {
        if values
            .iter()
            .enumerate()
            .any(|(i, v)| mask & (1 << i) != 0 && *v > i32::MAX as u32)
        {
            return false;
        }
        for (i, value) in values.into_iter().enumerate() {
            if mask & (1 << i) != 0 {
                self.rates[i] = value;
            }
        }
        true
    }

    pub fn set_modes(&mut self, mask: u32, values: [u32; 4]) -> bool {
        let values = values.map(|v| v & 0x7fff_ffff);
        for (i, value) in values.iter().enumerate() {
            if mask & (1 << i) == 0 {
                continue;
            }
            let valid = match i {
                0 => matches!(value, 0 | 2 | 4),
                2 => *value <= 5,
                _ => matches!(value, 1 | 3 | 5),
            };
            if !valid {
                return false;
            }
        }
        for (i, value) in values.into_iter().enumerate() {
            if mask & (1 << i) != 0 {
                self.modes[i] = value;
            }
        }
        true
    }

    pub fn set_simple(&mut self, first: u32, second: u32) -> bool {
        if second & (1 << 13) != 0 {
            return false;
        }
        let rate = |encoded: u32, exponent: bool| {
            if encoded == 127 {
                return 0;
            }
            let scale = if exponent { 24 } else { 26 };
            (((7 - (encoded & 3)) << scale) >> (encoded >> 2)).max(1)
        };
        let attack = (first >> 8) & 127;
        let decay = (first >> 4) & 15;
        let sustain = (second >> 6) & 127;
        let sustain_mode = (second >> 14) & 3;
        let release = second & 31;
        let exponential_release = second & 32 != 0;
        let release_rate = if release == 31 {
            0
        } else if exponential_release {
            (0x8000_0000u32 >> release).min(i32::MAX as u32)
        } else if release == 30 {
            MAX_HEIGHT
        } else {
            (0x1000_0000u32 >> release).max(1)
        };
        self.rates = [
            rate(attack, false),
            (0x8000_0000u32 >> decay).min(i32::MAX as u32),
            rate(sustain, sustain_mode == 3),
            release_rate,
        ];
        self.modes = [
            if first & 0x8000 != 0 { 2 } else { 0 },
            3,
            sustain_mode,
            if exponential_release { 3 } else { 1 },
        ];
        self.level = ((first & 15) + 1) << 26;
        true
    }

    /// Advance after sampling with the previous height. Key-on's 32-frame
    /// pipeline delay is maintained by the voice, not by this envelope.
    pub fn step(&mut self) -> bool {
        let index = match self.phase {
            Phase::Off => return true,
            Phase::Attack => 0,
            Phase::Decay => 1,
            Phase::Sustain => 2,
            Phase::Release => 3,
        };
        let h = u64::from(self.height);
        let r = u64::from(self.rates[index]);
        let maximum = u64::from(MAX_HEIGHT);
        let next = match self.modes[index] {
            0 => h + r,
            1 => h.saturating_sub(r),
            2 => h + if h > maximum * 3 / 4 { r >> 2 } else { r },
            3 => h.saturating_sub((h * r).div_ceil(1u64 << 32)),
            4 => h + (((maximum - h) * r) >> 32) + 0x4000,
            _ => r,
        };
        self.height = next.min(maximum) as u32;
        match self.phase {
            Phase::Attack if self.height == MAX_HEIGHT => self.phase = Phase::Decay,
            Phase::Decay if self.height <= self.level => self.phase = Phase::Sustain,
            Phase::Sustain | Phase::Release if self.height == 0 => self.phase = Phase::Off,
            _ => (),
        }
        self.phase == Phase::Off
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn measured_exponential_decrease_vectors_match_each_sample_recurrence() {
        for (rate, expected) in [
            (1, 0x3fff_ffc0),
            (5, 0x3fff_ff80),
            (0x10000, 0x3ff0_01d2),
            (0x100000, 0x3f01_f557),
            (0x1000000, 0x31d1_a05c),
            (0x40000000, 9),
        ] {
            let mut env = Envelope {
                height: MAX_HEIGHT,
                phase: Phase::Release,
                ..Envelope::default()
            };
            env.modes[3] = 3;
            env.rates[3] = rate;
            for _ in 0..64 {
                env.step();
            }
            assert_eq!(env.height, expected);
        }
    }
    #[test]
    fn measured_exponential_attack_and_bent_threshold_match() {
        for (rate, expected) in [
            (0, 0x80000),
            (1, 0x80000),
            (5, 0x80020),
            (0x10, 0x80061),
            (0x100, 0x807e1),
            (0x1000, 0x87fe1),
        ] {
            let mut env = Envelope::default();
            env.key_on();
            env.modes[0] = 4;
            env.rates[0] = rate;
            for _ in 0..32 {
                env.step();
            }
            assert_eq!(env.height, expected);
        }
        let mut env = Envelope::default();
        env.key_on();
        env.modes[0] = 2;
        env.rates[0] = 0x100000;
        for _ in 0..800 {
            env.step();
        }
        assert_eq!(env.height, 0x308c_0000);
    }
    #[test]
    fn simple_adsr_decodes_hardware_parameter_vectors_atomically() {
        let mut env = Envelope::default();
        assert!(env.set_simple(0, 0));
        assert_eq!(env.rates, [0x1c000000, 0x7fffffff, 0x1c000000, 0x10000000]);
        assert_eq!(env.modes, [0, 3, 0, 1]);
        assert_eq!(env.level, 0x4000000);
        assert!(env.set_simple(0x800f, 0x9fe0));
        assert_eq!(env.rates, [0x1c000000, 0x7fffffff, 0, 0x7fffffff]);
        assert_eq!(env.modes, [2, 3, 2, 3]);
        assert_eq!(env.level, MAX_HEIGHT);
        let saved = env.clone();
        assert!(!env.set_simple(0, 1 << 13));
        assert_eq!(env, saved);
    }
}
