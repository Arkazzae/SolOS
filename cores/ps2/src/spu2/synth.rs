//! Pure DSP adapted from our own `emu/psx/src/spu.rs`, without its bus or
//! savestate coupling. The PS2 uses the same SPU-ADPCM and ADSR format;
//! address units, core routing, RAM captures and clocking live in SPU2.

const GAUSS: [i32; 512] = [
    -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1,
    1, 2, 2, 2, 3, 3, 3, 4, 4, 5, 5, 6, 7, 7, 8, 9, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 21,
    22, 24, 25, 27, 28, 30, 32, 33, 35, 37, 39, 41, 44, 46, 48, 51, 53, 56, 58, 61, 64, 67, 70, 73,
    77, 80, 84, 87, 91, 95, 99, 103, 107, 111, 116, 120, 125, 130, 135, 140, 145, 150, 156, 161,
    167, 173, 179, 186, 192, 199, 205, 212, 219, 227, 234, 242, 250, 257, 266, 274, 283, 291, 300,
    309, 319, 328, 338, 348, 358, 369, 379, 390, 401, 412, 424, 436, 448, 460, 473, 485, 498, 512,
    525, 539, 553, 567, 582, 597, 612, 627, 643, 659, 675, 692, 708, 726, 743, 761, 779, 797, 816,
    835, 854, 874, 894, 914, 935, 956, 977, 999, 1020, 1043, 1066, 1089, 1112, 1136, 1160, 1184,
    1209, 1234, 1260, 1286, 1312, 1339, 1366, 1394, 1422, 1450, 1479, 1508, 1537, 1567, 1597, 1628,
    1659, 1691, 1723, 1756, 1789, 1822, 1856, 1890, 1924, 1959, 1995, 2031, 2067, 2104, 2141, 2179,
    2217, 2256, 2295, 2334, 2374, 2415, 2456, 2497, 2539, 2582, 2624, 2668, 2712, 2756, 2801, 2846,
    2892, 2938, 2985, 3032, 3079, 3128, 3176, 3225, 3275, 3325, 3376, 3427, 3479, 3531, 3584, 3637,
    3691, 3745, 3799, 3855, 3910, 3967, 4023, 4081, 4138, 4197, 4255, 4315, 4374, 4435, 4495, 4557,
    4619, 4681, 4744, 4807, 4871, 4935, 5000, 5065, 5131, 5197, 5264, 5332, 5399, 5468, 5536, 5606,
    5676, 5746, 5817, 5888, 5959, 6032, 6104, 6177, 6251, 6325, 6400, 6475, 6550, 6626, 6702, 6779,
    6856, 6934, 7012, 7091, 7170, 7249, 7329, 7409, 7490, 7571, 7653, 7735, 7817, 7900, 7983, 8066,
    8150, 8234, 8319, 8404, 8489, 8575, 8661, 8748, 8834, 8922, 9009, 9097, 9185, 9273, 9362, 9451,
    9541, 9630, 9720, 9811, 9901, 9992, 10083, 10174, 10266, 10358, 10450, 10542, 10635, 10727,
    10820, 10913, 11007, 11100, 11194, 11288, 11382, 11477, 11571, 11666, 11761, 11856, 11951,
    12046, 12141, 12237, 12332, 12428, 12524, 12620, 12716, 12812, 12908, 13004, 13100, 13196,
    13292, 13388, 13484, 13580, 13676, 13772, 13868, 13964, 14060, 14156, 14252, 14348, 14443,
    14539, 14634, 14729, 14824, 14919, 15014, 15108, 15203, 15297, 15391, 15485, 15578, 15671,
    15764, 15857, 15948, 16041, 16133, 16226, 16317, 16409, 16500, 16592, 16682, 16773, 16863,
    16953, 17042, 17131, 17220, 17308, 17396, 17484, 17571, 17658, 17744, 17830, 17916, 18001,
    18086, 18170, 18254, 18337, 18420, 18502, 18584, 18665, 18746, 18826, 18905, 18985, 19063,
    19141, 19219, 19295, 19372, 19447, 19522, 19597, 19671, 19744, 19816, 19888, 19959, 20030,
    20100, 20169, 20238, 20306, 20373, 20439, 20505, 20570, 20634, 20698, 20760, 20822, 20884,
    20944, 21004, 21063, 21121, 21178, 21235, 21290, 21345, 21399, 21452, 21505, 21556, 21607,
    21657, 21706, 21754, 21801, 21848, 21893, 21938, 21982, 22025, 22066, 22107, 22148, 22187,
    22225, 22262, 22299, 22334, 22369, 22402, 22435, 22467, 22498, 22527, 22556, 22584, 22611,
    22637, 22662, 22686, 22709, 22731, 22752, 22772, 22791, 22809, 22826, 22842, 22857, 22872,
    22885, 22897, 22908, 22918, 22927, 22935, 22942, 22948, 22953, 22957, 22960, 22962, 22963,
];

/// An envelope's step: the volume level and the counter that decides
/// when it moves, by psx-spx's formula.
#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Envelope {
    pub(super) level: i16,
    pub(super) counter: u32,
}

impl Envelope {
    /// One tick of a rate (shift and step), linear or exponential,
    /// increasing or decreasing (phase-inverted for negative volumes).
    pub(super) fn tick(
        &mut self,
        shift: u32,
        step: u32,
        exponential: bool,
        decreasing: bool,
        negative: bool,
    ) {
        // A rate of all ones never steps.
        if step | shift << 2 == 0x7f {
            return;
        }
        let level = i32::from(self.level);
        // Exponential increase slows down above 0x6000: the step is cut at
        // fast rates, the counter's increment at slow ones, both at 10.
        let slowed = exponential && !decreasing && level > 0x6000;
        let mut increment = 0x8000u32 >> shift.saturating_sub(11);
        if slowed && shift >= 10 {
            increment >>= if shift == 10 { 1 } else { 2 };
        }
        // Most ticks only count: the step is worked out when one is taken.
        self.counter += increment.max(1);
        if self.counter & 0x8000 == 0 {
            return;
        }
        self.counter = 0;
        let mut adsr_step = 7 - step as i32;
        if decreasing != negative {
            adsr_step = !adsr_step;
        }
        adsr_step <<= 11u32.saturating_sub(shift);
        if slowed && shift <= 10 {
            adsr_step >>= if shift == 10 { 1 } else { 2 };
        } else if exponential && decreasing {
            adsr_step = (adsr_step * level) >> 15;
        }
        let new = level + adsr_step;
        self.level = if !decreasing {
            new.clamp(-0x8000, 0x7fff)
        } else if negative {
            new.clamp(-0x8000, 0)
        } else {
            new.max(0)
        } as i16;
    }
}

/// A voice's volume on one side: direct, or sweeping.
#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Volume {
    register: u16,
    envelope: Envelope,
}

impl Volume {
    pub(super) fn set(&mut self, value: u16) {
        self.register = value;
        if value & 0x8000 == 0 {
            self.envelope.level = (value << 1) as i16;
        }
    }

    pub(super) fn tick(&mut self) {
        let r = u32::from(self.register);
        if r & 0x8000 == 0 {
            return;
        }
        let (exponential, decreasing, negative) =
            (r & 0x4000 != 0, r & 0x2000 != 0, r & 0x1000 != 0);
        self.envelope
            .tick(r >> 2 & 0x1f, r & 3, exponential, decreasing, negative);
    }

    pub(super) fn level(&self) -> i32 {
        i32::from(self.envelope.level)
    }
}

const FILTERS: [(i32, i32); 5] = [(0, 0), (60, 0), (115, -52), (98, -55), (122, -60)];

#[derive(Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
enum Phase {
    #[default]
    Off,
    Attack,
    Decay,
    Sustain,
    Release,
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub(super) struct Voice {
    pub(super) volume: [Volume; 2],
    pub(super) pitch: u16,
    pub(super) adsr: u32,
    pub(super) start: u32,
    pub(super) repeat: u32,
    pub(super) address: u32,
    pub(super) envelope: Envelope,
    pub(super) out: i16,
    counter: u32,
    samples: [i16; 31],
    history: [i16; 2],
    flags: u8,
    keep_repeat: bool,
    phase: Phase,
    decoded: bool,
}

pub(super) fn clamp16(sample: i32) -> i32 {
    sample.clamp(-32768, 32767)
}

impl Voice {
    pub(super) fn set_repeat(&mut self, address: u32) {
        self.repeat = address & 0xffff8;
        self.keep_repeat = true;
    }

    pub(super) fn set_next(&mut self, address: u32) {
        self.address = address & 0xffff8;
        self.decoded = false;
    }

    pub(super) fn key_on(&mut self) {
        self.address = self.start & 0xffff8;
        self.counter = 0;
        self.samples = [0; 31];
        self.history = [0; 2];
        self.keep_repeat = false;
        self.decoded = false;
        self.envelope = Envelope::default();
        self.phase = Phase::Attack;
        self.out = 0;
    }

    pub(super) fn key_off(&mut self) {
        if self.phase != Phase::Off {
            self.phase = Phase::Release;
            self.envelope.counter = 0;
        }
    }

    pub(super) fn active(&self) -> bool {
        self.phase != Phase::Off
    }

    /// Address of the block that needs decoding. Addresses count 16-bit words.
    pub(super) fn fetch(&self) -> Option<u32> {
        (self.active() && !self.decoded).then_some(self.address & 0xffff8)
    }

    pub(super) fn decode(&mut self, words: [u16; 8]) {
        let bytes: [u8; 16] = std::array::from_fn(|i| (words[i / 2] >> (8 * (i & 1))) as u8);
        let shift = match bytes[0] & 15 {
            shift @ 0..=12 => u32::from(shift),
            _ => 9,
        };
        let (f0, f1) = FILTERS[usize::from(bytes[0] >> 4 & 7).min(4)];
        self.flags = bytes[1];
        self.samples.copy_within(28..31, 0);
        let [mut old, mut older] = self.history.map(i32::from);
        for i in 0..28 {
            let nibble = (bytes[2 + i / 2] >> (4 * (i & 1))) & 15;
            let sample = (i32::from((nibble << 4) as i8) << 8) >> shift;
            let sample = clamp16(sample + ((old * f0 + older * f1 + 32) >> 6));
            self.samples[3 + i] = sample as i16;
            older = old;
            old = sample;
        }
        self.history = [old as i16, older as i16];
        if self.flags & 4 != 0 && !self.keep_repeat {
            self.repeat = self.address;
        }
        self.decoded = true;
    }

    /// One sample and ENDX event; block reads are performed by the owning RAM bus.
    pub(super) fn sample(&mut self, noise: Option<i16>, modulator: Option<i16>) -> (i32, bool) {
        if !self.active() {
            self.out = 0;
            return (0, false);
        }
        let sample = if self.envelope.level == 0 {
            0
        } else if let Some(noise) = noise {
            i32::from(noise)
        } else {
            let fraction = (self.counter >> 4 & 255) as usize;
            let at = (self.counter >> 12) as usize;
            let s = &self.samples[at..at + 4];
            let a = (GAUSS[255 - fraction] * i32::from(s[0])) >> 15;
            let b = (GAUSS[511 - fraction] * i32::from(s[1])) >> 15;
            let c = (GAUSS[256 + fraction] * i32::from(s[2])) >> 15;
            let d = (GAUSS[fraction] * i32::from(s[3])) >> 15;
            clamp16(a + b + c + d)
        };
        let out = (sample * i32::from(self.envelope.level)) >> 15;
        self.out = out as i16;
        let mut pitch = u32::from(self.pitch);
        if let Some(modulator) = modulator {
            let factor = i32::from(modulator) + 0x8000;
            pitch = ((i32::from(self.pitch as i16) * factor) >> 15) as u32 & 0xffff;
        }
        self.counter += pitch.min(0x4000);
        let mut ended = false;
        if self.counter >= 28 << 12 {
            self.counter -= 28 << 12;
            if self.flags & 1 != 0 {
                ended = true;
                self.address = self.repeat & 0xffff8;
                if self.flags & 2 == 0 && noise.is_none() {
                    self.phase = Phase::Off;
                    self.envelope.level = 0;
                }
            } else {
                self.address = (self.address + 8) & 0xffff8;
            }
            self.decoded = false;
        }
        self.envelope_tick();
        (out, ended)
    }

    fn envelope_tick(&mut self) {
        let (a1, a2) = (self.adsr & 0xffff, self.adsr >> 16);
        let e = &mut self.envelope;
        match self.phase {
            Phase::Off => {}
            Phase::Attack => {
                e.tick(a1 >> 10 & 31, a1 >> 8 & 3, a1 & 0x8000 != 0, false, false);
                if e.level == 0x7fff {
                    self.phase = Phase::Decay;
                    e.counter = 0;
                }
            }
            Phase::Decay => {
                e.tick(a1 >> 4 & 15, 0, true, true, false);
                if i32::from(e.level) <= (((a1 & 15) + 1) * 0x800) as i32 {
                    self.phase = Phase::Sustain;
                    e.counter = 0;
                }
            }
            Phase::Sustain => e.tick(
                a2 >> 8 & 31,
                a2 >> 6 & 3,
                a2 & 0x8000 != 0,
                a2 & 0x4000 != 0,
                false,
            ),
            Phase::Release => {
                e.tick(a2 & 31, 0, a2 & 32 != 0, true, false);
                if e.level == 0 {
                    self.phase = Phase::Off;
                }
            }
        }
    }
}
