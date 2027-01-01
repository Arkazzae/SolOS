//! DS ARM7 sound: sixteen independent PCM/IMA-ADPCM channels, six PSG
//! squares and two 15-bit noise generators, volume, panning and mixing.
//!
//! A host sampling point spans 1024 ARM7 clocks. Each channel has its own
//! 16.756991 MHz timer, so its sample period is twice (65536-SOUNDxTMR)
//! ARM7 clocks. The mixer keeps the most recent hardware sample at the
//! output point. Sound capture records mixer or channel output to RAM.

use savestate::state;

pub const SAMPLE_HZ: u32 = 32768;
const OUTPUT_CLOCKS: u32 = 1024;
const STEP: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];
const INDEX: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

#[derive(Clone, Default)]
struct Channel {
    active: bool,
    started: bool,
    /// Time until the next source sample, measured in ARM7 clocks.
    remaining: u32,
    delay: u8,
    /// Byte position in PCM modes, nibble position in ADPCM mode.
    position: u32,
    current: i32,
    predictor: i32,
    index: i32,
    loop_predictor: i32,
    loop_index: i32,
    loop_saved: bool,
    noise: u16,
    duty_phase: u8,
    /// The busy bit clears at the beginning of the last sample period;
    /// that final sample continues to play until this period finishes.
    last: bool,
}
state!(Channel {
    active,
    started,
    remaining,
    delay,
    position,
    current,
    predictor,
    index,
    loop_predictor,
    loop_index,
    loop_saved,
    noise,
    duty_phase,
    last
});

#[derive(Clone, Default)]
struct Capture {
    active: bool,
    remaining: u32,
    current_addr: u32,
    start_addr: u32,
    len_bytes: u32,
}
state!(Capture {
    active,
    remaining,
    current_addr,
    start_addr,
    len_bytes
});

#[derive(Clone)]
pub struct Apu {
    registers: Vec<u8>,
    channels: [Channel; 16],
    captures: [Capture; 2],
    /// Interleaved signed stereo, drained by the machine once a frame.
    /// Output already delivered to a host is not part of a saved state.
    pub samples: Vec<i16>,
}
state!(Apu {
    registers,
    channels,
    captures
});

impl Apu {
    pub fn new() -> Self {
        let mut registers = vec![0; 0x120];
        registers[0x105] = 2; // The normal 10-bit PWM midpoint, 0x200.
        Self {
            registers,
            channels: std::array::from_fn(|_| Channel::default()),
            captures: std::array::from_fn(|_| Capture::default()),
            samples: Vec::new(),
        }
    }

    /// Accepts either full ARM7 I/O addresses or offsets 0x400..0x51f.
    pub fn read_register(&self, reg: u32) -> u8 {
        let reg = (reg & 0xfff) as usize;
        if !(0x400..0x520).contains(&reg) {
            return 0;
        }
        let offset = reg - 0x400;
        if offset < 0x100 {
            return if offset & 15 < 4 {
                self.registers[offset]
            } else {
                0
            };
        }
        match offset {
            0x100..=0x101 | 0x104..=0x105 | 0x108..=0x109 | 0x110..=0x113 | 0x118..=0x11b => {
                self.registers[offset]
            }
            _ => 0,
        }
    }

    pub fn write_register(&mut self, reg: u32, value: u8) {
        let reg = (reg & 0xfff) as usize;
        if !(0x400..0x520).contains(&reg) {
            return;
        }
        let offset = reg - 0x400;
        let old = self.registers[offset];
        let value = match offset {
            0x000..=0x0ff => match offset & 15 {
                0 | 2 => value & 0x7f,
                1 => value & 0x83,
                4 => value & !3,
                7 => value & 7,
                14 => value & 0x3f,
                15 => 0,
                _ => value,
            },
            0x100 => value & 0x7f,
            0x101 => value & 0xbf,
            0x104 => value,
            0x105 => value & 3,
            0x108 | 0x109 => value & 0x8f,
            0x110 | 0x118 => value & !3,
            0x113 | 0x11b => value & 7,
            0x111..=0x112 | 0x114..=0x115 | 0x119..=0x11a | 0x11c..=0x11d => value,
            _ => 0,
        };
        self.registers[offset] = value;
        if offset < 0x100 && offset & 15 == 3 {
            let channel = &mut self.channels[offset / 16];
            if value & 0x80 != 0 && old & 0x80 == 0 {
                let hold = channel.current;
                *channel = Channel::default();
                channel.active = true;
                if self.registers[offset - 2] & 0x80 != 0 {
                    channel.current = hold;
                }
            } else if value & 0x80 == 0 && old & 0x80 != 0 {
                channel.active = false;
                channel.current = 0;
                channel.last = false;
            }
        } else if offset == 0x108 || offset == 0x109 {
            let cap = offset - 0x108;
            if value & 0x80 != 0 && old & 0x80 == 0 {
                let dad_offset = 0x110 + cap * 8;
                let len_offset = 0x114 + cap * 8;
                let dad = u32::from_le_bytes(
                    self.registers[dad_offset..dad_offset + 4].try_into().unwrap(),
                ) & 0x07ff_fffc;
                let len_words = u16::from_le_bytes(
                    self.registers[len_offset..len_offset + 2].try_into().unwrap(),
                );
                let len_words = if len_words == 0 { 1 } else { u32::from(len_words) };
                let timer_reg = if cap == 0 { 0x18 } else { 0x38 };
                let timer = u16::from_le_bytes(
                    self.registers[timer_reg..timer_reg + 2].try_into().unwrap(),
                );
                let period = (0x10000 - u32::from(timer)) * 2;
                self.captures[cap] = Capture {
                    active: true,
                    remaining: period,
                    current_addr: dad,
                    start_addr: dad,
                    len_bytes: len_words * 4,
                };
            } else if value & 0x80 == 0 && old & 0x80 != 0 {
                self.captures[cap].active = false;
            }
        }
    }

    /// Emits one stereo point after 1024 ARM7 clocks. Source reads happen
    /// as each channel consumes bytes, never when an inactive channel's
    /// address register is written. Captured samples are written to RAM.
    pub fn sample(&mut self, mut mem: impl FnMut(u32, Option<u8>) -> u8) {
        for index in 0..16 {
            self.advance(index, OUTPUT_CLOCKS, &mut |a| mem(a, None));
        }
        let control = u16::from_le_bytes(self.registers[0x100..0x102].try_into().unwrap());
        let mut stereo = [[0i64; 2]; 16];
        for (i, channel) in self.channels.iter().enumerate() {
            if channel.current == 0 {
                continue; // silent: every product below is zero
            }
            let at = i * 16;
            // (A sample is 16 bits, so with eight fractional bits and a gain of up to 128 each of
            // these products fits 32 bits, the cheap size on the 32-bit boards.)
            let volume = gain(self.registers[at] & 127) as i32;
            // The divider is 1, 2, 4 or 16: a shift that truncates towards zero, as a division does.
            let shift = [0, 1, 2, 4][self.registers[at + 1] as usize & 3];
            // Keep eight fractional bits until the mixer sum.
            let value = channel.current * 256 * volume / 128;
            let value = (value + ((value >> 31) & ((1 << shift) - 1))) >> shift;
            let pan = gain(self.registers[at + 2] & 127) as i32;
            stereo[i] = [i64::from(value * (128 - pan) / 128), i64::from(value * pan / 128)];
        }
        let cap0_add = (self.registers[0x108] & 0x81) == 0x81;
        let cap1_add = (self.registers[0x109] & 0x81) == 0x81;
        if cap0_add && self.channels[0].active {
            stereo[0][0] += stereo[1][0];
            stereo[0][1] += stereo[1][1];
        }
        if cap1_add && self.channels[2].active {
            stereo[2][0] += stereo[3][0];
            stereo[2][1] += stereo[3][1];
        }
        let master = gain((control & 127) as u8);
        let bias = u16::from_le_bytes(self.registers[0x104..0x106].try_into().unwrap()) as i64;
        let mut mixer_out = [0i64; 2];
        for side in 0..2 {
            let mut mixer = 0;
            for (i, pair) in stereo.iter().enumerate() {
                if (i == 1 && (control & 0x1000 != 0 || cap0_add))
                    || (i == 3 && (control & 0x2000 != 0 || cap1_add))
                {
                    continue;
                }
                mixer += pair[side];
            }
            mixer_out[side] = mixer;
            let route = control >> (8 + side * 2) & 3;
            let selected = match route {
                0 => mixer,
                1 => stereo[1][side],
                2 => stereo[3][side],
                _ => stereo[1][side] + stereo[3][side],
            };
            let sample = if control & 0x8000 != 0 {
                (selected * master / 128) >> 14
            } else {
                0
            };
            let pwm = (sample + bias).clamp(0, 1023);
            self.samples.push(((pwm - 512) * 64) as i16);
        }
        for (cap, &mixed) in mixer_out.iter().enumerate() {
            let cap_cnt = self.registers[0x108 + cap];
            if !self.captures[cap].active || cap_cnt & 0x80 == 0 {
                continue;
            }
            let timer_reg = if cap == 0 { 0x18 } else { 0x38 };
            let timer = u16::from_le_bytes(
                self.registers[timer_reg..timer_reg + 2].try_into().unwrap(),
            );
            let period = (0x10000 - u32::from(timer)) * 2;
            let mut left = OUTPUT_CLOCKS;
            let add_mode = (cap_cnt & 0x81) == 0x81;
            let format_pcm8 = cap_cnt & 0x08 != 0;
            let one_shot = cap_cnt & 0x04 != 0;
            let use_channel = cap_cnt & 0x02 != 0;
            while left >= self.captures[cap].remaining {
                left -= self.captures[cap].remaining;
                self.captures[cap].remaining = period;
                let sample_val: i16 = if use_channel {
                    // Capture 0 records channel 0, capture 1 channel 2, each with the next
                    // channel added in add mode.
                    let mut value = self.channels[cap * 2].current;
                    if add_mode {
                        value += self.channels[cap * 2 + 1].current;
                    }
                    value.clamp(-32768, 32767) as i16
                } else {
                    (mixed >> 8).clamp(-32768, 32767) as i16
                };
                let addr = self.captures[cap].current_addr;
                if format_pcm8 {
                    let byte = (sample_val >> 8) as u8;
                    mem(addr, Some(byte));
                    self.captures[cap].current_addr = self.captures[cap].current_addr.wrapping_add(1);
                } else {
                    let bytes = sample_val.to_le_bytes();
                    mem(addr, Some(bytes[0]));
                    mem(addr.wrapping_add(1), Some(bytes[1]));
                    self.captures[cap].current_addr = self.captures[cap].current_addr.wrapping_add(2);
                }
                if self.captures[cap].current_addr.wrapping_sub(self.captures[cap].start_addr)
                    >= self.captures[cap].len_bytes
                {
                    if one_shot {
                        self.captures[cap].active = false;
                        self.registers[0x108 + cap] &= 0x7f;
                        break;
                    } else {
                        self.captures[cap].current_addr = self.captures[cap].start_addr;
                    }
                }
            }
            if self.captures[cap].active {
                self.captures[cap].remaining -= left;
            }
        }
    }

    fn advance(&mut self, index: usize, clocks: u32, read: &mut impl FnMut(u32) -> u8) {
        let at = index * 16;
        let control = u32::from_le_bytes(self.registers[at..at + 4].try_into().unwrap());
        if !self.channels[index].active {
            // (Most channels are idle: nothing else about them is looked at.)
            if control & 0x8000 == 0 {
                self.channels[index].current = 0;
            }
            return;
        }
        let format = control >> 29 & 3;
        let source =
            u32::from_le_bytes(self.registers[at + 4..at + 8].try_into().unwrap()) & 0x07ff_fffc;
        let timer = u16::from_le_bytes(self.registers[at + 8..at + 10].try_into().unwrap());
        let period = (0x10000 - u32::from(timer)) * 2;
        let loop_words =
            u16::from_le_bytes(self.registers[at + 10..at + 12].try_into().unwrap()) as u32;
        let length_words =
            u32::from_le_bytes(self.registers[at + 12..at + 16].try_into().unwrap()) & 0x3f_ffff;
        let channel = &mut self.channels[index];
        if !channel.started {
            channel.started = true;
            channel.remaining = period;
            channel.delay = match format {
                0 | 1 => 3,
                2 => 11,
                _ => 1,
            };
            channel.noise = 0x7fff;
            if format == 2 {
                channel.predictor = i32::from(i16::from_le_bytes([
                    read(source),
                    read(source.wrapping_add(1)),
                ]));
                channel.index = i32::from(read(source.wrapping_add(2)) & 127).min(88);
                channel.position = 8; // Skip the ADPCM header, in nibbles.
            }
        }
        if format != 3 && loop_words + length_words < 4 {
            channel.current = 0; // Documented too-short FIFO hang.
            return;
        }
        let mut left = clocks;
        while left >= channel.remaining {
            left -= channel.remaining;
            channel.remaining = period;
            if channel.last {
                channel.active = false;
                if control & 0x8000 == 0 {
                    channel.current = 0;
                }
                break;
            }
            if channel.delay != 0 {
                channel.delay -= 1;
                // Real hardware retains a held sample only in the first
                // dummy period; subsequent startup samples are zero.
                if channel.delay <= 1 {
                    channel.current = 0;
                }
                continue;
            }
            if format == 3 {
                channel.current = if index >= 14 {
                    let carry = channel.noise & 1 != 0;
                    channel.noise >>= 1;
                    if carry {
                        channel.noise ^= 0x6000;
                        -32767
                    } else {
                        32767
                    }
                } else if index >= 8 {
                    let duty = (control >> 24 & 7) as u8;
                    let high = duty != 7 && channel.duty_phase >= 7 - duty;
                    channel.duty_phase = (channel.duty_phase + 1) & 7;
                    if high { 32767 } else { -32767 }
                } else {
                    0
                };
                continue;
            }
            let unit = if format == 2 { 8 } else { 4 };
            let loop_start = loop_words * unit;
            if format == 2 && channel.position == loop_start && !channel.loop_saved {
                channel.loop_saved = true;
                channel.loop_predictor = channel.predictor;
                channel.loop_index = channel.index;
            }
            channel.current = match format {
                0 => {
                    let byte = read(source.wrapping_add(channel.position));
                    channel.position = channel.position.wrapping_add(1);
                    i32::from(byte as i8) << 8
                }
                1 => {
                    let addr = source.wrapping_add(channel.position);
                    let sample = i16::from_le_bytes([read(addr), read(addr.wrapping_add(1))]);
                    channel.position = channel.position.wrapping_add(2);
                    i32::from(sample)
                }
                2 => {
                    let nibble = read(source.wrapping_add(channel.position / 2))
                        >> ((channel.position & 1) * 4)
                        & 15;
                    channel.position = channel.position.wrapping_add(1);
                    adpcm(channel, nibble)
                }
                _ => unreachable!(),
            };
            let end = (loop_words + length_words) * unit;
            if channel.position >= end {
                match control >> 27 & 3 {
                    1 => {
                        channel.position = if format == 2 {
                            loop_start.max(8)
                        } else {
                            loop_start
                        };
                        if format == 2 && channel.loop_saved {
                            channel.predictor = channel.loop_predictor;
                            channel.index = channel.loop_index;
                        }
                    }
                    2 => {
                        channel.last = true;
                        self.registers[at + 3] &= 0x7f;
                    }
                    // Manual mode keeps reading until software stops it.
                    _ => (),
                }
            }
        }
        if channel.active {
            channel.remaining -= left;
        }
    }
}

impl Default for Apu {
    fn default() -> Self {
        Self::new()
    }
}
fn gain(value: u8) -> i64 {
    if value == 127 { 128 } else { i64::from(value) }
}
fn adpcm(channel: &mut Channel, nibble: u8) -> i32 {
    let step = STEP[channel.index as usize];
    let mut diff = step >> 3;
    if nibble & 1 != 0 {
        diff += step >> 2;
    }
    if nibble & 2 != 0 {
        diff += step >> 1;
    }
    if nibble & 4 != 0 {
        diff += step;
    }
    channel.predictor = if nibble & 8 != 0 {
        (channel.predictor - diff).max(-32767)
    } else {
        (channel.predictor + diff).min(32767)
    };
    channel.index = (channel.index + INDEX[(nibble & 7) as usize]).clamp(0, 88);
    channel.predictor
}

#[cfg(test)]
mod tests {
    use super::*;
    use savestate::State;

    fn write16(apu: &mut Apu, reg: u32, value: u16) {
        for (i, byte) in value.to_le_bytes().into_iter().enumerate() {
            apu.write_register(reg + i as u32, byte);
        }
    }
    fn write32(apu: &mut Apu, reg: u32, value: u32) {
        for (i, byte) in value.to_le_bytes().into_iter().enumerate() {
            apu.write_register(reg + i as u32, byte);
        }
    }
    fn setup(apu: &mut Apu, channel: usize, control: u32, timer: u16) {
        let base = 0x400 + channel as u32 * 16;
        write16(apu, 0x500, 0x807f);
        write16(apu, base + 8, timer);
        write32(apu, base + 12, 4);
        write32(apu, base, 0x8000_007f | control);
    }
    fn step(apu: &mut Apu, mut read: impl FnMut(u32) -> u8) {
        apu.sample(|addr, write| match write {
            None => read(addr),
            Some(_) => 0,
        });
    }

    #[test]
    fn pcm8_pans_signed_samples_and_preserves_final_period() {
        let mut apu = Apu::new();
        setup(&mut apu, 0, 2 << 27, 0xfe00); // One sample per output point.
        for _ in 0..3 {
            step(&mut apu, |_| 0x7f);
        }
        assert_eq!(apu.samples, vec![0; 6]);
        step(&mut apu, |_| 0x7f);
        assert_eq!(&apu.samples[6..8], &[32512, 0]);
        for _ in 0..15 {
            step(&mut apu, |_| 0x80);
        }
        assert_eq!(apu.read_register(0x403) & 0x80, 0);
        assert_eq!(&apu.samples[36..38], &[-32768, 0]);
        step(&mut apu, |_| panic!("one-shot already ended"));
        assert_eq!(&apu.samples[38..40], &[0, 0]);
    }

    #[test]
    fn pcm16_loop_repeats_from_word_offset_and_right_pan() {
        let mut apu = Apu::new();
        write16(&mut apu, 0x40a, 1);
        setup(&mut apu, 0, 1 << 29 | 1 << 27 | 127 << 16, 0xfe00);
        write32(&mut apu, 0x40c, 3);
        let memory: [u8; 16] = [0, 0x40, 0, 0, 0, 0x20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        for _ in 0..12 {
            step(&mut apu, |a| memory[a as usize]);
        }
        assert_eq!(&apu.samples[6..8], &[0, 16384]);
        assert_eq!(&apu.samples[10..12], &[0, 8192]);
        assert_eq!(&apu.samples[22..24], &[0, 8192]);
        assert_ne!(apu.read_register(0x403) & 0x80, 0);
    }

    #[test]
    fn adpcm_uses_low_nibble_first_and_restores_loop_predictor() {
        let mut apu = Apu::new();
        setup(&mut apu, 0, 2 << 29 | 1 << 27, 0xfe00);
        write16(&mut apu, 0x40a, 1);
        write32(&mut apu, 0x40c, 3);
        let mut memory = [0; 16];
        memory[0..4].copy_from_slice(&[0, 0, 0, 0]);
        memory[4] = 0x77;
        for _ in 0..12 {
            step(&mut apu, |a| memory[a as usize]);
        }
        assert_eq!(apu.channels[0].current, 11);
        step(&mut apu, |a| memory[a as usize]);
        assert_eq!(apu.channels[0].current, 41);
        for _ in 0..22 {
            step(&mut apu, |a| memory[a as usize]);
        }
        assert_eq!(apu.channels[0].position, 8);
        step(&mut apu, |a| memory[a as usize]);
        assert_eq!(apu.channels[0].current, 11);
    }

    #[test]
    fn psg_duty_and_noise_are_independent_of_source_memory() {
        let mut apu = Apu::new();
        setup(&mut apu, 8, 3 << 29 | 3 << 24, 0xfe00);
        for _ in 0..9 {
            step(&mut apu, |_| panic!("PSG must not read memory"));
        }
        let left: Vec<_> = apu.samples.chunks_exact(2).map(|p| p[0]).collect();
        assert_eq!(
            left,
            [
                0, -32768, -32768, -32768, -32768, 32704, 32704, 32704, 32704
            ]
        );
        let mut apu = Apu::new();
        setup(&mut apu, 14, 3 << 29, 0xfe00);
        step(&mut apu, |_| 0);
        step(&mut apu, |_| 0);
        assert_eq!(apu.channels[14].noise, 0x5fff);
        assert_eq!(apu.channels[14].current, -32767);
    }

    #[test]
    fn save_restore_preserves_timer_adpcm_and_noise_but_not_host_audio() {
        let mut apu = Apu::new();
        setup(&mut apu, 14, 3 << 29, 0xfff1);
        step(&mut apu, |_| 0);
        let mut state = Vec::new();
        apu.save(&mut state);
        let mut restored = Apu::new();
        restored.load(&mut state.as_slice()).unwrap();
        assert!(restored.samples.is_empty());
        apu.samples.clear();
        for _ in 0..10 {
            step(&mut apu, |_| 0);
            step(&mut restored, |_| 0);
        }
        assert_eq!(apu.samples, restored.samples);
    }

    #[test]
    fn register_masks_and_master_disable() {
        let mut apu = Apu::new();
        write32(&mut apu, 0x400, 0x7fff_ffff);
        assert_eq!(
            (0..4)
                .map(|i| apu.read_register(0x400 + i))
                .collect::<Vec<_>>(),
            [127, 0x83, 127, 127]
        );
        write32(&mut apu, 0x404, u32::MAX);
        assert_eq!(apu.read_register(0x404), 0);
        setup(&mut apu, 8, 3 << 29, 0xfe00);
        write16(&mut apu, 0x500, 127);
        for _ in 0..10 {
            step(&mut apu, |_| 0);
        }
        assert!(apu.samples.iter().all(|&s| s == 0));
    }

    #[test]
    fn sound_capture_pcm16_one_shot_left_mixer() {
        let mut apu = Apu::new();
        // Setup channel 0 with PCM16 (format=1), pan=0 (100% left).
        write16(&mut apu, 0x40a, 0);
        write16(&mut apu, 0x418, 0xfe00); // Channel 1 timer: 1 capture sample per 1024 clocks
        setup(&mut apu, 0, 1 << 29 | 1 << 27, 0xfe00);
        write32(&mut apu, 0x40c, 8);
        // Destination: 0x0200_1000, length: 2 words (8 bytes = 4 PCM16 samples).
        write32(&mut apu, 0x510, 0x0200_1000);
        write16(&mut apu, 0x514, 2);
        // Start capture 0: bit 7 = 1 (start), bit 2 = 1 (one-shot), bit 3 = 0 (PCM16), bit 1 = 0 (left mixer)
        apu.write_register(0x508, 0x84);
        assert_eq!(apu.read_register(0x508) & 0x80, 0x80);

        let mut ram = std::collections::BTreeMap::new();
        let sample_data: [u8; 8] = [0x00, 0x40, 0x00, 0x40, 0x00, 0x40, 0x00, 0x40];
        for _ in 0..4 {
            apu.sample(|addr, write| match write {
                None => sample_data[addr as usize % 8],
                Some(val) => {
                    ram.insert(addr, val);
                    0
                }
            });
        }
        // One-shot of 4 samples should have filled 8 bytes and stopped (bit 7 cleared).
        assert_eq!(apu.read_register(0x508) & 0x80, 0);
        assert_eq!(ram.len(), 8);
        for i in 0..8u32 {
            assert!(ram.contains_key(&(0x0200_1000 + i)));
        }
        // A 5th tick should not write anything new because capture stopped.
        let before_len = ram.len();
        apu.sample(|_, write| match write {
            None => 0,
            Some(val) => {
                ram.insert(0, val);
                0
            }
        });
        assert_eq!(ram.len(), before_len);
    }

    #[test]
    fn sound_capture_pcm8_loop_right_mixer() {
        let mut apu = Apu::new();
        // Setup channel 3 timer for capture 1.
        write16(&mut apu, 0x438, 0xfe00);
        // Setup channel 2 with PCM8, pan = 127 (100% right).
        setup(&mut apu, 2, 2 << 27 | 127 << 16, 0xfe00);
        // Destination: 0x0200_2000, length: 1 word (4 bytes = 4 PCM8 samples).
        write32(&mut apu, 0x518, 0x0200_2000);
        write16(&mut apu, 0x51c, 1);
        // Start capture 1: bit 7 (start) | bit 3 (PCM8) | bit 2 = 0 (loop) | bit 1 = 0 (right mixer)
        apu.write_register(0x509, 0x88);
        assert_eq!(apu.read_register(0x509) & 0x80, 0x80);

        let mut writes = Vec::new();
        for _ in 0..6 {
            apu.sample(|_, write| match write {
                None => 0x7f,
                Some(val) => {
                    writes.push(val);
                    0
                }
            });
        }
        // Loop mode keeps running: bit 7 remains 1.
        assert_eq!(apu.read_register(0x509) & 0x80, 0x80);
        assert_eq!(writes.len(), 6);
    }

    #[test]
    fn sound_capture_channel_source_and_add_mode() {
        let mut apu = Apu::new();
        // Setup channels 0 and 1 with PCM16.
        write16(&mut apu, 0x408, 0xfe00);
        write16(&mut apu, 0x418, 0xfe00);
        write32(&mut apu, 0x404, 0x1000);
        write32(&mut apu, 0x414, 0x2000);
        setup(&mut apu, 0, 1 << 29 | 1 << 27, 0xfe00);
        setup(&mut apu, 1, 1 << 29 | 1 << 27, 0xfe00);

        let ch0_data = 0x2222i16.to_le_bytes();
        let ch1_data = 0x1234i16.to_le_bytes();
        let mut mem = |a: u32| {
            if (0x1000..0x1020).contains(&a) {
                ch0_data[(a - 0x1000) as usize % 2]
            } else if (0x2000..0x2020).contains(&a) {
                ch1_data[(a - 0x2000) as usize % 2]
            } else {
                0
            }
        };

        // Advance 4 steps for startup delay to finish.
        for _ in 0..4 {
            step(&mut apu, &mut mem);
        }
        assert_eq!(apu.channels[0].current, 0x2222);
        assert_eq!(apu.channels[1].current, 0x1234);

        // Capture 0: source = channel (bit 1 = 1), one-shot (bit 2 = 1), PCM16 (bit 3 = 0), no add mode (bit 0 = 0).
        // 1 word = 4 bytes = 2 PCM16 samples.
        write32(&mut apu, 0x510, 0x0200_3000);
        write16(&mut apu, 0x514, 1);
        apu.write_register(0x508, 0x86);

        let mut written = [0u8; 4];
        for _ in 0..2 {
            apu.sample(|addr, write| match write {
                None => mem(addr),
                Some(val) => {
                    if (0x0200_3000..0x0200_3004).contains(&addr) {
                        written[(addr - 0x0200_3000) as usize] = val;
                    }
                    0
                }
            });
        }
        assert_eq!(apu.read_register(0x508) & 0x80, 0);
        // GBATEK: capture 0's channel source is channel 0 (0x2222).
        assert_eq!(i16::from_le_bytes([written[0], written[1]]), 0x2222);
        assert_eq!(i16::from_le_bytes([written[2], written[3]]), 0x2222);

        // Now test Add mode: bit 0 = 1, bit 1 = 1, bit 2 = 1, bit 7 = 1 (0x87).
        written = [0; 4];
        write32(&mut apu, 0x510, 0x0200_3000);
        write16(&mut apu, 0x514, 1);
        apu.write_register(0x508, 0x87);

        for _ in 0..2 {
            apu.sample(|addr, write| match write {
                None => mem(addr),
                Some(val) => {
                    if (0x0200_3000..0x0200_3004).contains(&addr) {
                        written[(addr - 0x0200_3000) as usize] = val;
                    }
                    0
                }
            });
        }
        assert_eq!(apu.read_register(0x508) & 0x80, 0);
        // In Add mode, Channel 0 (0x2222) + Channel 1 (0x1234) = 0x3456.
        assert_eq!(i16::from_le_bytes([written[0], written[1]]), 0x3456);
        assert_eq!(i16::from_le_bytes([written[2], written[3]]), 0x3456);
    }
}
