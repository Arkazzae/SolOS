//! Ricoh RF5C164. The playback position has eleven fractional bits.
//! Sample bytes are sign/magnitude with $ff reserved for a loop.
use savestate::state;

#[derive(Clone, Copy, Default)]
struct Channel {
    env: u8,
    pan: u8,
    step: u16,
    loop_at: u16,
    start: u8,
    position: u32,
}

state!(Channel {
    env,
    pan,
    step,
    loop_at,
    start,
    position
});

#[derive(Clone)]
pub struct Pcm {
    wave: Vec<u8>,
    channel: [Channel; 8],
    select: u8,
    bank: u8,
    off: u8,
    enabled: bool,
    phase: u32,
    output: [i16; 2],
}

state!(Pcm {
    wave,
    channel,
    select,
    bank,
    off,
    enabled,
    phase,
    output
});

const DIVISOR: u32 = 384 * md::SAMPLE_HZ;

impl Pcm {
    pub fn new() -> Self {
        Self {
            wave: vec![0; 65536],
            channel: Default::default(),
            select: 0,
            bank: 0,
            off: 255,
            enabled: false,
            phase: 0,
            output: [0; 2],
        }
    }

    pub fn valid(&self) -> bool {
        self.bank < 16
            && self.select < 8
            && self.phase < DIVISOR
            && self.channel.iter().all(|c| c.position < 1 << 27)
    }

    pub fn read(&self, port: usize) -> u8 {
        match port {
            0x10..=0x1f => {
                let pos = self.channel[(port - 0x10) / 2].position >> 11;
                (pos >> (8 * (port & 1))) as u8
            }
            0x1000..=0x1fff => self.wave[self.bank as usize * 4096 + (port & 4095)],
            _ => 0xff,
        }
    }

    pub fn dma(&mut self, addr: usize, v: u8) {
        self.wave[self.bank as usize * 4096 + (addr & 4095)] = v;
    }

    pub fn write(&mut self, port: usize, v: u8) {
        let c = &mut self.channel[self.select as usize];
        match port {
            0 => c.env = v,
            1 => c.pan = v,
            2 => c.step = c.step & 0xff00 | u16::from(v),
            3 => c.step = c.step & 0xff | u16::from(v) << 8,
            4 => c.loop_at = c.loop_at & 0xff00 | u16::from(v),
            5 => c.loop_at = c.loop_at & 0xff | u16::from(v) << 8,
            6 => {
                c.start = v;
                if self.off & (1 << self.select) != 0 {
                    c.position = u32::from(v) << 19;
                }
            }
            7 => {
                self.enabled = v & 0x80 != 0;
                if v & 0x40 != 0 {
                    self.select = v & 7;
                } else {
                    self.bank = v & 15;
                }
            }
            8 => {
                self.off = v;
                for (i, c) in self.channel.iter_mut().enumerate() {
                    if v & (1 << i) != 0 {
                        c.position = u32::from(c.start) << 19;
                    }
                }
            }
            0x1000..=0x1fff => self.dma(port, v),
            _ => {}
        }
    }

    fn clock(&mut self) {
        let mut mix = [0i32; 2];
        if self.enabled {
            for (i, c) in self.channel.iter_mut().enumerate() {
                if self.off & (1 << i) != 0 {
                    continue;
                }
                let mut sample = self.wave[(c.position >> 11) as usize];
                if sample == 0xff {
                    c.position = u32::from(c.loop_at) << 11;
                    sample = self.wave[c.loop_at as usize];
                    if sample == 0xff {
                        continue;
                    }
                }
                let magnitude = i32::from(sample & 0x7f) * i32::from(c.env);
                let amplitude = if sample & 0x80 != 0 {
                    magnitude
                } else {
                    -magnitude
                };
                mix[0] += amplitude * i32::from(c.pan & 15) / 32;
                mix[1] += amplitude * i32::from(c.pan >> 4) / 32;
                c.position = (c.position + u32::from(c.step)) & 0x07ff_ffff;
            }
        }
        self.output = mix.map(|s| s.clamp(-32768, 32767) as i16);
    }

    /// Hold each chip sample until the next RF5C164 tick.
    pub fn sample(&mut self) -> [i16; 2] {
        self.phase += crate::SUB_HZ;
        if self.phase >= DIVISOR {
            self.phase -= DIVISOR;
            self.clock();
        }
        self.output
    }
}
