//! Z80 ports, M1 windows and YM2610. Timer clocks follow the Z80 and
//! synthesis runs at the output rate, independently of instruction length.
mod adpcm;
mod fm;

use super::MASTER;
use adpcm::Adpcm;
use fm::Channel;
use savestate::state;
use z80::{Bus, Z80};

#[derive(Clone)]
pub struct Sound {
    cpu: Z80,
    cycles: u32,
    ports: Ports,
}
state!(Sound { cpu, cycles, ports });

impl Sound {
    pub fn new() -> Self {
        Self {
            cpu: Z80::new(),
            cycles: 0,
            ports: Ports {
                ram: vec![0; 2048],
                banks: [30, 14, 6, 2],
                command: 0,
                reply: 0,
                nmi_enabled: false,
                pending: false,
                chip: Ym::new(),
            },
        }
    }

    pub fn command(&mut self, data: u8) {
        self.ports.command = data;
        self.ports.pending = true;
    }

    pub fn reply(&self) -> u8 {
        self.ports.reply
    }

    pub fn run(&mut self, rom: &[u8]) {
        if rom.is_empty() {
            return;
        }
        let mut bus = SoundBus {
            rom,
            ports: &mut self.ports,
        };
        while self.cycles < 16 {
            if bus.ports.nmi_enabled && bus.ports.pending {
                self.cpu.nmi = true;
                bus.ports.pending = false;
            }
            self.cpu.irq = bus.ports.chip.flags != 0;
            let cost = self.cpu.step(&mut bus);
            bus.ports.chip.tick(cost);
            self.cycles += cost;
        }
        self.cycles -= 16;
    }

    pub fn sample(&mut self, samples: &[Vec<u8>; 2]) -> [i16; 2] {
        self.ports.chip.sample(samples)
    }

    pub fn valid(&self) -> bool {
        self.cycles <= 96 && self.cpu.validate() && self.ports.chip.valid()
    }
}

#[derive(Clone)]
struct Ports {
    ram: Vec<u8>,
    banks: [u8; 4],
    command: u8,
    reply: u8,
    nmi_enabled: bool,
    pending: bool,
    chip: Ym,
}
state!(Ports {
    ram,
    banks,
    command,
    reply,
    nmi_enabled,
    pending,
    chip
});

struct SoundBus<'a> {
    rom: &'a [u8],
    ports: &'a mut Ports,
}

impl Bus for SoundBus<'_> {
    fn read(&mut self, addr: u16) -> u8 {
        let bank = |slot: usize| {
            let size = 0x800 << slot;
            usize::from(self.ports.banks[slot]) * size + (usize::from(addr) & (size - 1))
        };
        let offset = match addr {
            0..=0x7fff => usize::from(addr),
            0x8000..=0xbfff => bank(3),
            0xc000..=0xdfff => bank(2),
            0xe000..=0xefff => bank(1),
            0xf000..=0xf7ff => bank(0),
            _ => return self.ports.ram[usize::from(addr & 2047)],
        };
        self.rom.get(offset).copied().unwrap_or(0xff)
    }

    fn write(&mut self, addr: u16, value: u8) {
        if addr >= 0xf800 {
            self.ports.ram[usize::from(addr & 2047)] = value;
        }
    }

    fn input(&mut self, port: u16) -> u8 {
        match port & 12 {
            0 => {
                self.ports.pending = false;
                self.ports.command
            }
            4 => self.ports.chip.read(port as usize & 3),
            8 => {
                self.ports.banks[port as usize & 3] = (port >> 8) as u8;
                0
            }
            _ => 0xff,
        }
    }

    fn output(&mut self, port: u16, value: u8) {
        match port & 12 {
            0 => self.ports.command = 0,
            4 => self.ports.chip.write(port as usize & 3, value),
            8 => self.ports.nmi_enabled = port & 16 == 0,
            _ => self.ports.reply = value,
        }
    }
}

#[derive(Clone)]
struct Ym {
    reg: [[u8; 256]; 2],
    address: [u8; 2],
    timers: [u32; 2],
    flags: u8,
    ssg: Ssg,
    fm: [Channel; 4],
    adpcm: Adpcm,
}
state!(Ym {
    reg,
    address,
    timers,
    flags,
    ssg,
    fm,
    adpcm
});

impl Ym {
    fn new() -> Self {
        Self {
            reg: [[0; 256]; 2],
            address: [0; 2],
            timers: [0; 2],
            flags: 0,
            ssg: Ssg {
                noise: 1,
                ..Ssg::default()
            },
            fm: [Channel::default(); 4],
            adpcm: Adpcm::default(),
        }
    }

    fn read(&self, port: usize) -> u8 {
        match port {
            0 => self.flags,
            1 if self.address[0] < 14 => self.reg[0][usize::from(self.address[0])],
            2 => self.adpcm.ended,
            _ => 0,
        }
    }

    fn write(&mut self, port: usize, value: u8) {
        let bank = port >> 1;
        if port & 1 == 0 {
            self.address[bank] = value;
            return;
        }
        let address = self.address[bank];
        self.reg[bank][address as usize] = value;
        match (bank, address) {
            (0, 0x0d) => {
                self.ssg.shape = 0;
                self.ssg.envelope = 0;
            }
            (0, 0x10 | 0x1c) | (1, 0x00) => self.adpcm.write(&self.reg, bank, address, value),
            (0, 0x27) => {
                self.flags &= !(value >> 4);
                for i in 0..2 {
                    if value & (1 << i) == 0 {
                        self.timers[i] = 0;
                    } else if self.timers[i] == 0 {
                        self.timers[i] = self.period(i);
                    }
                }
            }
            (0, 0x28) => {
                if let Some(ch) = [1, 2, 5, 6].iter().position(|&id| id == value & 7) {
                    self.fm[ch].key(value >> 4);
                }
            }
            _ => {}
        }
    }

    fn period(&self, timer: usize) -> u32 {
        let r = &self.reg[0];
        if timer == 0 {
            let a = u32::from(r[0x24]) * 4 + u32::from(r[0x25] & 3);
            72 * (1024 - a)
        } else {
            1152 * (256 - u32::from(r[0x26]))
        }
    }

    fn tick(&mut self, clocks: u32) {
        for i in 0..2 {
            let timer = self.timers[i];
            if timer == 0 {
                continue;
            }
            if timer > clocks {
                self.timers[i] -= clocks;
            } else {
                let period = self.period(i);
                self.timers[i] = period - (clocks - timer) % period;
                if self.reg[0][0x27] & (4 << i) != 0 {
                    self.flags |= 1 << i;
                }
            }
        }
    }

    fn sample(&mut self, samples: &[Vec<u8>; 2]) -> [i16; 2] {
        let mut mix = [self.ssg.sample(&self.reg[0]); 2];
        for (i, ch) in self.fm.iter_mut().enumerate() {
            let r = &self.reg[i >> 1];
            let slot = 1 + (i & 1);
            pan(&mut mix, r[0xb4 + slot], ch.sample(r, slot));
        }
        self.adpcm.mix(&mut mix, &self.reg, samples);
        mix.map(|n| n.clamp(-32768, 32767) as i16)
    }

    fn valid(&self) -> bool {
        self.flags < 4
            && self.fm.iter().all(Channel::valid)
            && self.adpcm.valid()
            && self.ssg.phase < 48 * 48_000
            && self.ssg.noise < 1 << 17
            && self.ssg.shape < 64
    }
}

fn pan(mix: &mut [i32; 2], control: u8, sample: i32) {
    if control & 0x80 != 0 {
        mix[0] += sample;
    }
    if control & 0x40 != 0 {
        mix[1] += sample;
    }
}

#[derive(Clone, Default)]
struct Ssg {
    phase: u32,
    timers: [u16; 3],
    levels: u8,
    noise_timer: u8,
    noise: u32,
    envelope: u16,
    shape: u8,
}
state!(Ssg {
    phase,
    timers,
    levels,
    noise_timer,
    noise,
    envelope,
    shape
});

impl Ssg {
    fn sample(&mut self, r: &[u8; 256]) -> i32 {
        // YM clock / 16 counts half-periods. Integrate over the sample
        // interval to smooth the higher harmonics of the square waves.
        const PERIOD: u32 = 48 * 48_000;
        self.phase += MASTER;
        let ticks = self.phase / PERIOD;
        self.phase %= PERIOD;
        let mut sum = 0;
        for _ in 0..ticks {
            self.noise_timer = self.noise_timer.wrapping_add(1);
            if self.noise_timer >= (r[6] & 31).max(1) * 2 {
                self.noise_timer = 0;
                let feedback = (self.noise ^ (self.noise >> 3)) & 1;
                self.noise = (self.noise >> 1) | (feedback << 16);
            }
            self.envelope = self.envelope.saturating_add(1);
            if self.envelope >= u16::from_le_bytes([r[11], r[12]]) {
                self.envelope = 0;
                let hold = r[13] & 9 != 8;
                if !hold || self.shape < 32 {
                    self.shape = (self.shape + 1) & 63;
                }
            }
            for i in 0..3 {
                let period = u16::from_le_bytes([r[i * 2], r[i * 2 + 1] & 15]);
                self.timers[i] = self.timers[i].wrapping_add(1);
                if self.timers[i] >= period {
                    self.levels ^= 1 << i;
                    self.timers[i] = 0;
                }
                let high = (self.levels | r[7]) & (1 << i) != 0;
                let gate = r[7] & (8 << i) != 0 || self.noise & 1 != 0;
                let level = if r[8 + i] & 16 != 0 {
                    self.volume(r[13])
                } else {
                    2 * (r[8 + i] & 15) + 1
                };
                let amp = if level < 2 {
                    0
                } else {
                    [2436, 2896, 3444, 4096][level as usize & 3] >> ((31 - level) / 4)
                };
                sum += if high && gate { amp } else { -amp };
            }
        }
        sum / ticks as i32
    }

    fn volume(&self, control: u8) -> u8 {
        let rising = control & 4 != 0;
        if self.shape >= 32 {
            if control & 8 == 0 {
                return 0;
            }
            if control & 1 != 0 {
                return if rising ^ (control & 2 != 0) { 31 } else { 0 };
            }
        }
        let invert = self.shape >= 32 && control & 2 != 0;
        let n = self.shape & 31;
        if rising ^ invert { n } else { 31 - n }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_port_banks_and_ram_mirror_independently() {
        let mut rom = vec![0; 128 * 1024];
        let mut sound = Sound::new();
        for window in 0..4 {
            rom[(window + 1) * (2048 << window)] = 100 + window as u8;
        }
        let mut bus = SoundBus {
            rom: &rom,
            ports: &mut sound.ports,
        };
        for (window, at) in [0xf000, 0xe000, 0xc000, 0x8000].into_iter().enumerate() {
            bus.input(((window as u16 + 1) << 8) | 8 | window as u16);
            assert_eq!(bus.read(at), 100 + window as u8);
        }
        bus.write(0xf800, 42);
        assert_eq!(bus.read(0xf800), 42);
        assert_eq!(bus.read(0xf000), 100);
    }

    fn set(ym: &mut Ym, reg: u8, value: u8) {
        ym.write(0, reg);
        ym.write(1, value);
    }

    #[test]
    fn timer_a_and_b_reload_and_clear_independently() {
        let mut ym = Ym::new();
        set(&mut ym, 0x24, 255);
        set(&mut ym, 0x25, 3);
        set(&mut ym, 0x26, 255);
        set(&mut ym, 0x27, 15);
        ym.tick(71);
        assert_eq!(ym.read(0), 0);
        ym.tick(1);
        assert_eq!(ym.read(0), 1);
        ym.tick(1080);
        assert_eq!(ym.read(0), 3);
        set(&mut ym, 0x27, 0x1a);
        assert_eq!(ym.read(0), 2);
        set(&mut ym, 0x27, 0x20);
        ym.tick(2000);
        assert_eq!(ym.read(0), 0);
    }

    #[test]
    fn adpcm_a_and_b_have_separate_roms_pan_and_end_flags() {
        let mut ym = Ym::new();
        let data = [vec![0x11; 256], vec![0x99; 256]];
        for (reg, value) in [(1, 63), (8, 0x9f), (0, 1)] {
            ym.write(2, reg);
            ym.write(3, value);
        }
        for (reg, value) in [
            (0x11, 64),
            (0x19, 255),
            (0x1a, 255),
            (0x1b, 255),
            (0x10, 128),
        ] {
            set(&mut ym, reg, value);
        }
        for _ in 0..5 {
            ym.sample(&data);
        }
        let [l, r] = ym.sample(&data);
        assert!(l > 0 && r < 0);
        for _ in 0..500 {
            ym.sample(&data);
        }
        assert_eq!(ym.read(2), 128);
        for _ in 0..1000 {
            ym.sample(&data);
        }
        assert_eq!(ym.read(2), 129);
        set(&mut ym, 0x1c, 1);
        assert_eq!(ym.read(2), 128);
        assert_eq!(ym.sample(&data), [0, 0]);
    }

    #[test]
    fn fm_key_on_and_release_obey_pan_and_slot_select() {
        let mut ym = Ym::new();
        let data = [Vec::new(), Vec::new()];
        for (reg, value) in [
            (0xb1, 7),
            (0xb5, 0x80),
            (0xa5, 0x22),
            (0xa1, 55),
            (0x31, 1),
            (0x51, 31),
            (0x81, 15),
            (0x28, 0x11),
        ] {
            set(&mut ym, reg, value);
        }
        for _ in 0..50 {
            let [l, r] = ym.sample(&data);
            assert_ne!(l, 0);
            assert_eq!(r, 0);
        }
        set(&mut ym, 0x28, 1);
        for _ in 0..100 {
            ym.sample(&data);
        }
        assert_eq!(ym.sample(&data), [0, 0]);
    }

    #[test]
    fn ssg_period_noise_and_envelope_gates() {
        let mut ym = Ym::new();
        let data = [Vec::new(), Vec::new()];
        for (reg, value) in [(6, 3), (7, 0x37), (8, 16), (11, 20), (13, 13)] {
            set(&mut ym, reg, value);
        }
        assert_eq!(ym.read(1), 13);
        assert_eq!(ym.sample(&data), [0; 2]);
        let mut mix = (0..256).map(|_| ym.sample(&data)[0]).collect::<Vec<_>>();
        mix.sort();
        mix.dedup();
        assert!(mix.len() > 15);
        assert!(mix.contains(&4096) && mix.contains(&-4096));
    }
}
