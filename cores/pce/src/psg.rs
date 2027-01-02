//! The HuC6280's sound generator: six channels of 32 five-bit samples at a 12-bit period (the master clock over 6),
//! a direct D/A mode, noise on the last two channels and a low-frequency oscillator from channel 1 to channel 0.
//!
//! Only what changes the sound takes time here: each channel runs from one step of its wave to the next and adds
//! its level for the clocks it held, and a 48 kHz sample is the mean of those, so a high tone does not alias.
//! Volumes as Charles MacDonald set them out (MAME's c6280, BSD): 1.5 dB a step, the channel's five bits and the
//! channel's and the chip's four-bit balances adding up as attenuation.

use savestate::state;

pub const SAMPLE_HZ: u32 = 48_000;
/// The master clock over 6.
pub const CLOCK: u32 = 3_579_545;

const VOLUME: [i32; 32] = [
    341, 287, 241, 203, 171, 143, 121, 101, 85, 72, 60, 51, 42, 36, 30, 25, 21, 18, 15, 12, 10, 9, 7, 6, 5, 4, 3, 3, 2,
    2, 1, 0,
];
const BALANCE: [i32; 16] = [0x00, 0x03, 0x05, 0x07, 0x09, 0x0b, 0x0d, 0x0f, 0x10, 0x13, 0x15, 0x17, 0x19, 0x1b, 0x1d, 0x1f];

#[derive(Clone, Default)]
struct Channel {
    frequency: u16,
    control: u8,
    balance: u8,
    waveform: [u8; 32],
    index: u8,
    dda: u8,
    noise_control: u8,
    noise_counter: i32,
    noise_seed: u32,
    tick: i32,
    /// The channel's level at full wave: left, right.
    left: i32,
    right: i32,
}

state!(Channel { frequency, control, balance, waveform, index, dda, noise_control, noise_counter, noise_seed, tick, left, right });

#[derive(Clone)]
pub struct Psg {
    select: u8,
    balance: u8,
    lfo_frequency: u8,
    lfo_control: u8,
    channels: [Channel; 6],
    /// How far the 48 kHz clock is into the next sample: a sample is due when it reaches `CLOCK`.
    phase: u32,
    /// Level x clocks of the current sample, left and right, and the clocks so far.
    sum: [i32; 2],
    clocks: i32,
    // Output belongs to the current frame.
    samples: Vec<i16>,
}

state!(Psg { select, balance, lfo_frequency, lfo_control, channels, phase, sum, clocks });

fn noise_period(control: u8) -> i32 {
    match (control & 0x1f) ^ 0x1f {
        0 => 32,
        step => i32::from(step) << 6,
    }
}

/// The period of a channel: its 12 bits, zero being the longest.
fn period(frequency: u16) -> i32 {
    if frequency == 0 { 0x1000 } else { i32::from(frequency) }
}

impl Psg {
    pub fn new() -> Self {
        let mut channels: [Channel; 6] = Default::default();
        for channel in &mut channels {
            channel.noise_seed = 1;
            channel.noise_counter = 1;
            channel.tick = 1;
        }
        Self {
            select: 0,
            balance: 0,
            lfo_frequency: 0,
            lfo_control: 0,
            channels,
            phase: 0,
            sum: [0; 2],
            clocks: 0,
            samples: Vec::with_capacity(2000),
        }
    }

    pub fn begin_frame(&mut self) {
        self.samples.clear();
    }

    pub fn audio(&self) -> &[i16] {
        &self.samples
    }

    pub fn validate(&self) -> bool {
        self.phase < CLOCK
            && (0..=i32::try_from(CLOCK / SAMPLE_HZ + 1).unwrap_or(0)).contains(&self.clocks)
            && self.channels.iter().all(|c| c.index < 32 && c.dda < 32 && c.frequency < 0x1000)
    }

    fn update_volumes(&mut self) {
        let (global_left, global_right) = (self.balance >> 4, self.balance & 15);
        for channel in &mut self.channels {
            let level = i32::from(channel.control & 0x1f);
            let side = |global: u8, own: u8| {
                let attenuation = (0x1f - BALANCE[usize::from(global)]) + (0x1f - level) + (0x1f - BALANCE[usize::from(own)]);
                VOLUME[attenuation.min(0x1f) as usize]
            };
            channel.left = side(global_left, channel.balance >> 4);
            channel.right = side(global_right, channel.balance & 15);
        }
    }

    pub fn write(&mut self, register: u16, value: u8) {
        let register = register & 15;
        match register {
            0 => self.select = value & 7,
            1 => {
                self.balance = value;
                self.update_volumes();
            }
            8 => self.lfo_frequency = value,
            9 => self.lfo_control = value,
            _ => {
                // Channels 6 and 7 can be selected, and do not exist.
                if self.select < 6 {
                    self.write_channel(usize::from(self.select), register, value);
                }
            }
        }
    }

    fn write_channel(&mut self, n: usize, register: u16, value: u8) {
        let channel = &mut self.channels[n];
        match register {
            2 => channel.frequency = (channel.frequency & 0x0f00) | u16::from(value),
            3 => channel.frequency = (channel.frequency & 0x00ff) | (u16::from(value & 15) << 8),
            4 => {
                // The D/A bit going from one to zero rewinds the wave for the program to write it.
                if channel.control & 0x40 != 0 && value & 0x40 == 0 {
                    channel.index = 0;
                }
                if channel.control & 0x80 == 0 && value & 0x80 != 0 {
                    channel.tick = period(channel.frequency);
                }
                channel.control = value;
                self.update_volumes();
            }
            5 => {
                channel.balance = value;
                self.update_volumes();
            }
            6 => {
                if channel.control & 0x40 != 0 {
                    channel.dda = value & 0x1f;
                } else {
                    channel.waveform[usize::from(channel.index & 0x1f)] = value & 0x1f;
                    if channel.control & 0x80 == 0 {
                        channel.index = (channel.index + 1) & 0x1f;
                    }
                }
            }
            7 => channel.noise_control = value,
            _ => {}
        }
    }

    /// Runs the chip through this many of its clocks.
    #[cfg(test)]
    pub fn advance(&mut self, clocks: u32) {
        self.advance_with_input(clocks, 0)
    }

    /// The CD unit's mono ADPCM output shares the PSG sample clock.
    pub fn advance_with_input(&mut self, mut clocks: u32, mono: i32) {
        while clocks > 0 {
            let to_sample = (CLOCK - self.phase).div_ceil(SAMPLE_HZ);
            let run = clocks.min(to_sample);
            self.run(run as i32);
            for sum in &mut self.sum {
                *sum += mono * run as i32;
            }
            clocks -= run;
            self.phase += run * SAMPLE_HZ;
            if self.phase >= CLOCK {
                self.phase -= CLOCK;
                let n = self.clocks.max(1);
                self.samples.push((self.sum[0] / n).clamp(-32768, 32767) as i16);
                self.samples.push((self.sum[1] / n).clamp(-32768, 32767) as i16);
                self.sum = [0; 2];
                self.clocks = 0;
            }
        }
    }

    fn run(&mut self, clocks: i32) {
        self.clocks += clocks;
        for n in 0..6 {
            if self.channels[n].control & 0x80 != 0 {
                self.run_channel(n, clocks);
            }
        }
    }

    fn run_channel(&mut self, n: usize, clocks: i32) {
        let lfo = self.lfo_control & 3 != 0;
        let channel = &self.channels[n];
        let (left, right) = (channel.left, channel.right);
        if n >= 4 && channel.noise_control & 0x80 != 0 {
            self.run_noise(n, clocks);
        } else if channel.control & 0x40 != 0 {
            let level = i32::from(channel.dda) - 16;
            self.sum[0] += level * left * clocks;
            self.sum[1] += level * right * clocks;
        } else if lfo && n == 0 {
            self.run_modulated(clocks);
        } else if lfo && n == 1 {
            // The modulator is stepped with channel 0; its own output keeps playing its current sample.
            let level = i32::from(channel.waveform[usize::from(channel.index)]) - 16;
            self.sum[0] += level * left * clocks;
            self.sum[1] += level * right * clocks;
        } else {
            self.run_wave(n, clocks);
        }
    }

    fn run_wave(&mut self, n: usize, mut clocks: i32) {
        let channel = &mut self.channels[n];
        let step = period(channel.frequency);
        while clocks > 0 {
            if channel.tick <= 0 {
                channel.tick = step;
                channel.index = (channel.index + 1) & 0x1f;
            }
            let run = clocks.min(channel.tick);
            let level = i32::from(channel.waveform[usize::from(channel.index)]) - 16;
            self.sum[0] += level * channel.left * run;
            self.sum[1] += level * channel.right * run;
            channel.tick -= run;
            clocks -= run;
        }
    }

    fn run_noise(&mut self, n: usize, mut clocks: i32) {
        let channel = &mut self.channels[n];
        while clocks > 0 {
            if channel.noise_counter <= 0 {
                channel.noise_counter = noise_period(channel.noise_control);
                let seed = channel.noise_seed;
                let feedback = (seed ^ (seed >> 1) ^ (seed >> 11) ^ (seed >> 12) ^ (seed >> 17)) & 1;
                channel.noise_seed = (seed >> 1) | (feedback << 17);
            }
            let run = clocks.min(channel.noise_counter);
            let level = if channel.noise_seed & 1 != 0 { 0x1f - 16 } else { -16 };
            self.sum[0] += level * channel.left * run;
            self.sum[1] += level * channel.right * run;
            channel.noise_counter -= run;
            clocks -= run;
        }
    }

    /// Channel 0, its period moved by the sample channel 1 is on.
    fn run_modulated(&mut self, mut clocks: i32) {
        let lfo_step = period(self.channels[1].frequency) * i32::from(self.lfo_frequency);
        let reset = self.lfo_control & 0x80 != 0;
        let shift = (u32::from(self.lfo_control & 3) - 1) * 2;
        if reset {
            self.channels[1].tick = lfo_step;
            self.channels[1].index = 0;
        }
        while clocks > 0 {
            if !reset && self.channels[1].tick <= 0 {
                self.channels[1].tick = lfo_step.max(1);
                self.channels[1].index = (self.channels[1].index + 1) & 0x1f;
            }
            let [first, second, ..] = &mut self.channels;
            if first.tick <= 0 {
                let moved = if reset { 0 } else { (i32::from(second.waveform[usize::from(second.index)]) - 16) << shift };
                first.tick = (period(first.frequency) + moved).max(1);
                first.index = (first.index + 1) & 0x1f;
            }
            let mut run = clocks.min(first.tick);
            if !reset {
                run = run.min(second.tick);
                second.tick -= run;
            }
            let level = i32::from(first.waveform[usize::from(first.index)]) - 16;
            self.sum[0] += level * first.left * run;
            self.sum[1] += level * first.right * run;
            first.tick -= run;
            clocks -= run;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes a square wave to a channel with full volumes, and turns it on.
    fn play(psg: &mut Psg, channel: u8, frequency: u16) {
        psg.write(0, channel);
        psg.write(1, 0xff);
        psg.write(4, 0x40);
        psg.write(4, 0x00);
        for i in 0..32 {
            psg.write(6, if i < 16 { 0x1f } else { 0 });
        }
        psg.write(2, frequency as u8);
        psg.write(3, (frequency >> 8) as u8);
        psg.write(5, 0xff);
        psg.write(4, 0x9f);
    }

    #[test]
    fn a_second_is_48000_samples_and_silence_is_zero() {
        let mut psg = Psg::new();
        psg.advance(CLOCK);
        assert!((47_999..=48_001).contains(&(psg.audio().len() / 2)), "{}", psg.audio().len());
        assert!(psg.audio().iter().all(|&s| s == 0));
    }

    #[test]
    fn the_pitch_is_the_clock_over_32_periods() {
        let mut psg = Psg::new();
        play(&mut psg, 0, 254);
        psg.advance(CLOCK);
        let left: Vec<i16> = psg.audio().iter().step_by(2).copied().collect();
        let rises = left.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        // 3,579,545 / (32 x 254) is 440.4 Hz.
        assert!((439..=442).contains(&rises), "{rises} rises in a second");
        assert!(left.iter().any(|&s| s > 3000) && left.iter().any(|&s| s < -3000));
    }

    #[test]
    fn balance_sends_a_channel_to_one_side() {
        let mut psg = Psg::new();
        play(&mut psg, 2, 254);
        psg.write(5, 0xf0);
        psg.advance(CLOCK / 50);
        let audio = psg.audio();
        assert!(audio.chunks(2).any(|f| f[0] != 0));
        assert!(audio.chunks(2).all(|f| f[1] == 0));
    }

    #[test]
    fn the_wave_rewinds_when_the_da_bit_falls() {
        let mut psg = Psg::new();
        psg.write(0, 1);
        psg.write(4, 0);
        psg.write(6, 5);
        psg.write(6, 6);
        assert_eq!(psg.channels[1].index, 2);
        assert_eq!(&psg.channels[1].waveform[..2], &[5, 6]);
        psg.write(4, 0x40);
        psg.write(4, 0);
        assert_eq!(psg.channels[1].index, 0);
    }

    #[test]
    fn direct_da_plays_what_is_written() {
        let mut psg = Psg::new();
        psg.write(0, 0);
        psg.write(1, 0xff);
        psg.write(5, 0xff);
        psg.write(4, 0xdf);
        psg.write(6, 0x1f);
        psg.advance(CLOCK / 1000);
        assert!(psg.audio().iter().all(|&s| s > 3000));
        psg.begin_frame();
        psg.write(6, 0);
        psg.advance(1000);
        psg.begin_frame();
        psg.advance(CLOCK / 1000);
        assert!(psg.audio().iter().all(|&s| s < -3000));
    }

    #[test]
    fn noise_only_on_the_last_two_channels() {
        let mut psg = Psg::new();
        psg.write(1, 0xff);
        psg.write(0, 4);
        psg.write(5, 0xff);
        psg.write(4, 0x9f);
        psg.write(7, 0x80 | 0x10);
        psg.advance(CLOCK / 100);
        let audio = psg.audio();
        assert!(audio.iter().any(|&s| s > 0) && audio.iter().any(|&s| s < 0));
        assert_ne!(psg.channels[4].noise_seed, 1);

        let mut psg = Psg::new();
        psg.write(1, 0xff);
        psg.write(0, 3);
        psg.write(5, 0xff);
        psg.write(4, 0x9f);
        psg.write(7, 0x80 | 0x10);
        psg.advance(CLOCK / 100);
        assert_eq!(psg.channels[3].noise_seed, 1);
    }

    #[test]
    fn a_period_of_one_runs_and_stays_in_range() {
        let mut psg = Psg::new();
        play(&mut psg, 0, 1);
        psg.advance(CLOCK / 100);
        // The wave is far above the output's band: it averages out.
        assert!(psg.audio().iter().all(|&s| s.abs() < 1000));
    }
}
