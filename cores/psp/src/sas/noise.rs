//! Deterministic functional noise source, clocked once per mixed output sample.
//!
//! The PSP SDK/hardware tests establish the 0..63 control and API errors, not
//! the sample sequence. This model uses the documented Sony SPU 16-bit feedback
//! taps and 4..7 / power-of-two clock as an explicit approximation for SAS.
//! PSP seed, phase, exact clock, pitch interaction and cross-voice correlation
//! have NOT been measured. This is real generated PCM, not a hardware golden.
//! https://psx-spx.consoledev.net/soundprocessingunitspu/#spu-noise-generator
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct Noise {
    level: u16,
    timer: i32,
}

impl Noise {
    pub(super) fn sample(&mut self, frequency: u8) -> i16 {
        debug_assert!(frequency < 64);
        let step = 4 + i32::from(frequency & 3);
        let period = 0x20000 >> (frequency >> 2);
        self.timer -= step;
        if self.timer < 0 {
            let feedback =
                (self.level >> 15 ^ self.level >> 12 ^ self.level >> 11 ^ self.level >> 10 ^ 1) & 1;
            self.level = self.level.wrapping_shl(1) | feedback;
            self.timer += period;
            if self.timer < 0 {
                self.timer += period;
            }
        }
        self.level as i16
    }
}
