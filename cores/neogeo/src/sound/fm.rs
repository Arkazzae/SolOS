//! Four OPN channels. Approximate envelope timing and integer sine curves
//! keep playback deterministic on the browser and the console.
use super::MASTER;
use savestate::state;

#[derive(Clone, Copy, Default)]
pub(super) struct Channel {
    ops: [Operator; 4],
    feedback: i32,
}
state!(Channel { ops, feedback });

#[derive(Clone, Copy, Default)]
struct Operator {
    phase: u32,
    attenuation: u32,
    stage: u8,
}
state!(Operator {
    phase,
    attenuation,
    stage
});

const OFF: u8 = 0;
const ATTACK: u8 = 1;
const DECAY: u8 = 2;
const SUSTAIN: u8 = 3;
const RELEASE: u8 = 4;
const SILENT: u32 = 1024 << 16;

impl Channel {
    pub fn valid(&self) -> bool {
        self.feedback.unsigned_abs() <= 8192
            && self
                .ops
                .iter()
                .all(|op| op.stage <= RELEASE && op.attenuation <= SILENT)
    }

    pub fn key(&mut self, mask: u8) {
        for (i, op) in self.ops.iter_mut().enumerate() {
            if mask & (1 << i) != 0 {
                if matches!(op.stage, OFF | RELEASE) {
                    op.phase = 0;
                    op.attenuation = SILENT;
                    op.stage = ATTACK;
                }
            } else if op.stage != OFF {
                op.stage = RELEASE;
            }
        }
    }

    pub fn sample(&mut self, r: &[u8; 256], slot: usize) -> i32 {
        if self.ops.iter().all(|op| op.stage == OFF) {
            return 0;
        }
        let block = (r[0xa4 + slot] >> 3) & 7;
        let fnum = u16::from_le_bytes([r[0xa0 + slot], r[0xa4 + slot] & 7]);
        let base = ((u64::from(fnum) << block) * u64::from(MASTER) * 1024 / (432 * 48_000)) as u32;
        let control = r[0xb0 + slot];
        let fb = (control >> 3) & 7;
        let routing = control & 7;
        let feedback = if fb == 0 {
            0
        } else {
            self.feedback >> (8 - fb)
        };
        let mut op = |i: usize, modulation| {
            let at = slot + [0, 8, 4, 12][i];
            self.ops[i].sample(r, at, base, modulation)
        };
        let first = op(0, feedback);
        self.feedback = first;
        let second = op(1, if matches!(routing, 1 | 7) { 0 } else { first });
        let third = op(
            2,
            match routing {
                0 | 2 => second,
                1 => first + second,
                5 => first,
                _ => 0,
            },
        );
        let fourth = op(
            3,
            match routing {
                0 | 1 | 4 => third,
                2 => first + third,
                3 => second + third,
                5 => first,
                _ => 0,
            },
        );
        let carriers = match routing {
            0..=3 => fourth,
            4 => second + fourth,
            5 | 6 => second + third + fourth,
            _ => first + second + third + fourth,
        };
        carriers / 2
    }
}

impl Operator {
    fn sample(&mut self, r: &[u8; 256], at: usize, base: u32, modulation: i32) -> i32 {
        let rate = match self.stage {
            ATTACK => r[0x50 + at] & 31,
            DECAY => r[0x60 + at] & 31,
            SUSTAIN => r[0x70 + at] & 31,
            RELEASE => 2 * (r[0x80 + at] & 15) + 1,
            _ => return 0,
        };
        let speed = if rate == 0 {
            0
        } else {
            (64 + 24 * u32::from(rate & 1)) << (rate / 2)
        };
        if self.stage == ATTACK {
            self.attenuation = self.attenuation.saturating_sub(speed * 8);
            if self.attenuation == 0 || rate == 31 {
                self.attenuation = 0;
                self.stage = DECAY;
            }
        } else {
            self.attenuation = (self.attenuation + speed).min(SILENT);
            if self.attenuation == SILENT {
                self.stage = OFF;
                return 0;
            }
            if self.stage == DECAY {
                let sl = r[0x80 + at] >> 4;
                let target = if sl == 15 { 992 } else { u32::from(sl) * 32 };
                if self.attenuation >= target << 16 {
                    self.stage = SUSTAIN;
                }
            }
        }
        let multiple = (2 * u32::from(r[0x30 + at] & 15)).max(1);
        self.phase = self.phase.wrapping_add(base.wrapping_mul(multiple));
        let phase = self.phase.wrapping_add((modulation as u32) << 18);
        let attenuation = (self.attenuation >> 16) + u32::from(r[0x40 + at] & 127) * 8;
        let linear = 128 - (attenuation & 63) as i32;
        (sine(phase) * linear / 128) >> (attenuation >> 6)
    }
}

// Bhaskara's rational sine approximation over a half cycle.
fn sine(phase: u32) -> i32 {
    let x = ((phase >> 21) & 1023) as i64;
    let area = x * (1024 - x);
    let wave = (8192 * 16 * area / (5 * 1024 * 1024 - 4 * area)) as i32;
    if phase >> 31 == 0 { wave } else { -wave }
}
