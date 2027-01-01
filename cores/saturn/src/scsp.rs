//! The SCSP, the Saturn's sound chip: 32 slots that each play a PCM sample from the 512 KB of sound RAM or take part in
//! FM synthesis (a slot's output can modulate another's phase), each with its own envelope, LFOs, level and pan, an
//! effect DSP ([`crate::scspdsp`]), a mixer, three timers and the interrupt logic towards the 68000 sound CPU and the main
//! CPUs. It makes one stereo sample 44,100 times a second.
//!
//! The registers (16-bit, at `0x05B00000` for the main CPU and `0x100000` for the 68000) are laid out as the chip's manual
//! has them: 16 words for each slot, then the common block at `0x400`, the ring buffer at `0x600`, and the DSP's
//! coefficients, addresses, program and work memory from `0x700`. The algorithms (envelope rates from measured times,
//! pan and level tables in decibels, LFO tables, the order in which slots write the modulation ring) follow the
//! behaviour the BSD-licensed `scsp` of MAME records (copyright ElSemi, R. Belmont and kingshriek); this is an
//! independent implementation.
use crate::scspdsp::Dsp;
use savestate::state;
use std::sync::OnceLock;

pub const RAM_SIZE: usize = 0x8_0000;
const SHIFT: u32 = 12;
const LFO_SHIFT: u32 = 8;
const EG_SHIFT: u32 = 16;
/// CPU cycles per CPU clock of the machine for one output sample: 28,636,360 / 44,100.
const CLOCK: u64 = 28_636_360;
const RATE: u64 = 44_100;

const AR_TIMES: [f64; 64] = [
    100000.0, 100000.0, 8100.0, 6900.0, 6000.0, 4800.0, 4000.0, 3400.0, 3000.0, 2400.0, 2000.0, 1700.0, 1500.0, 1200.0,
    1000.0, 860.0, 760.0, 600.0, 500.0, 430.0, 380.0, 300.0, 250.0, 220.0, 190.0, 150.0, 130.0, 110.0, 95.0, 76.0, 63.0,
    55.0, 47.0, 38.0, 31.0, 27.0, 24.0, 19.0, 15.0, 13.0, 12.0, 9.4, 7.9, 6.8, 6.0, 4.7, 3.8, 3.4, 3.0, 2.4, 2.0, 1.8, 1.6,
    1.3, 1.1, 0.93, 0.85, 0.65, 0.53, 0.44, 0.40, 0.35, 0.0, 0.0,
];
const DR_TIMES: [f64; 64] = [
    100000.0, 100000.0, 118200.0, 101300.0, 88600.0, 70900.0, 59100.0, 50700.0, 44300.0, 35500.0, 29600.0, 25300.0,
    22200.0, 17700.0, 14800.0, 12700.0, 11100.0, 8900.0, 7400.0, 6300.0, 5500.0, 4400.0, 3700.0, 3200.0, 2800.0, 2200.0,
    1800.0, 1600.0, 1400.0, 1100.0, 920.0, 790.0, 690.0, 550.0, 460.0, 390.0, 340.0, 270.0, 230.0, 200.0, 170.0, 140.0,
    110.0, 98.0, 85.0, 68.0, 57.0, 49.0, 43.0, 34.0, 28.0, 25.0, 22.0, 18.0, 14.0, 12.0, 11.0, 8.5, 7.1, 6.1, 5.4, 4.3,
    3.6, 3.1,
];
const LFO_FREQ: [f64; 32] = [
    0.17, 0.19, 0.23, 0.27, 0.34, 0.39, 0.45, 0.55, 0.68, 0.78, 0.92, 1.10, 1.39, 1.60, 1.87, 2.27, 2.87, 3.31, 3.92, 4.79,
    6.15, 7.18, 8.60, 10.8, 14.4, 17.2, 21.5, 28.7, 43.1, 57.4, 86.1, 172.3,
];
const A_SCALE: [f64; 8] = [0.0, 0.4, 0.8, 1.5, 3.0, 6.0, 12.0, 24.0];
const P_SCALE: [f64; 8] = [0.0, 7.0, 13.5, 27.0, 55.0, 112.0, 230.0, 494.0];
/// The direct-send level in dB for DISDL, EFSDL and IMXL.
const SDL_DB: [f64; 8] = [-1_000_000.0, -36.0, -30.0, -24.0, -18.0, -12.0, -6.0, 0.0];

struct Tables {
    eg: Vec<i32>,
    left: Vec<i32>,
    right: Vec<i32>,
    ar: [i32; 64],
    dr: [i32; 64],
    /// LFO waveforms for pitch (signed) and amplitude, by waveform: saw, square, triangle, noise.
    plfo: [[i32; 256]; 4],
    alfo: [[i32; 256]; 4],
    pscale: [[i32; 256]; 8],
    ascale: [[i32; 256]; 8],
}

fn tables() -> &'static Tables {
    static T: OnceLock<Tables> = OnceLock::new();
    T.get_or_init(|| {
        let scale = f64::from(1u32 << SHIFT);
        let eg = (0..0x400)
            .map(|i| {
                let db = 3.0 * f64::from(i - 0x3ff) / 32.0;
                (10f64.powf(db / 20.0) * scale) as i32
            })
            .collect();
        let mut left = Vec::with_capacity(0x10000);
        let mut right = Vec::with_capacity(0x10000);
        for i in 0..0x10000u32 {
            let (tl, pan, sdl) = ((i & 0xff) as usize, ((i >> 8) & 0x1f) as usize, ((i >> 13) & 7) as usize);
            let mut db = 0.0;
            for (bit, v) in [(0x01, 0.4), (0x02, 0.8), (0x04, 1.5), (0x08, 3.0), (0x10, 6.0), (0x20, 12.0), (0x40, 24.0), (0x80, 48.0)] {
                if tl & bit != 0 {
                    db -= v;
                }
            }
            let tl_gain = 10f64.powf(db / 20.0);
            let mut pdb = 0.0;
            for (bit, v) in [(1, 3.0), (2, 6.0), (4, 12.0), (8, 24.0)] {
                if pan & bit != 0 {
                    pdb -= v;
                }
            }
            let pan_gain = if pan & 0xf == 0xf { 0.0 } else { 10f64.powf(pdb / 20.0) };
            let (l, r) = if pan < 0x10 { (pan_gain, 1.0) } else { (1.0, pan_gain) };
            let sdl_gain = if sdl != 0 { 10f64.powf(SDL_DB[sdl] / 20.0) } else { 0.0 };
            left.push((scale * 4.0 * l * tl_gain * sdl_gain) as i32);
            right.push((scale * 4.0 * r * tl_gain * sdl_gain) as i32);
        }
        let mut ar = [0i32; 64];
        let mut dr = [0i32; 64];
        for i in 2..64 {
            let eg_scale = f64::from(1u32 << EG_SHIFT);
            let t = AR_TIMES[i];
            ar[i] = if t != 0.0 { ((1023.0 * 1000.0) / (44100.0 * t) * eg_scale) as i32 } else { 1024 << EG_SHIFT };
            dr[i] = ((1023.0 * 1000.0) / (44100.0 * DR_TIMES[i]) * eg_scale) as i32;
        }
        let mut plfo = [[0i32; 256]; 4];
        let mut alfo = [[0i32; 256]; 4];
        let mut noise = 0x1234_5678u32;
        for i in 0..256i32 {
            let u = i as usize;
            // saw
            alfo[0][u] = 255 - i;
            plfo[0][u] = if i < 128 { i } else { i - 256 };
            // square
            alfo[1][u] = if i < 128 { 255 } else { 0 };
            plfo[1][u] = if i < 128 { 127 } else { -128 };
            // triangle
            alfo[2][u] = if i < 128 { 255 - i * 2 } else { i * 2 - 256 };
            plfo[2][u] = if i < 64 {
                i * 2
            } else if i < 128 {
                255 - i * 2
            } else if i < 192 {
                256 - i * 2
            } else {
                i * 2 - 511
            };
            // noise
            noise = noise.wrapping_mul(1_103_515_245).wrapping_add(12345);
            let a = ((noise >> 16) & 0xff) as i32;
            alfo[3][u] = a;
            plfo[3][u] = 128 - a;
        }
        let lfix = f64::from(1u32 << LFO_SHIFT);
        let mut pscale = [[0i32; 256]; 8];
        let mut ascale = [[0i32; 256]; 8];
        for s in 0..8 {
            for i in -128i32..128 {
                let cents = P_SCALE[s] * f64::from(i) / 128.0;
                pscale[s][(i + 128) as usize] = (lfix * 2f64.powf(cents / 1200.0)) as i32;
            }
            #[allow(clippy::needless_range_loop)]
            for i in 0..256 {
                let db = -A_SCALE[s] * (i as f64) / 256.0;
                ascale[s][i] = (lfix * 10f64.powf(db / 20.0)) as i32;
            }
        }
        Tables { eg, left, right, ar, dr, plfo, alfo, pscale, ascale }
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Eg {
    Attack = 0,
    Decay1 = 1,
    Decay2 = 2,
    Release = 3,
}

impl Eg {
    fn from_u8(v: u8) -> Eg {
        match v {
            0 => Eg::Attack,
            1 => Eg::Decay1,
            2 => Eg::Decay2,
            _ => Eg::Release,
        }
    }
}

#[derive(Clone)]
struct Slot {
    active: bool,
    cur: u32,
    nxt: u32,
    step: u32,
    backwards: bool,
    eg: u8,
    volume: i32,
    ar: i32,
    d1r: i32,
    d2r: i32,
    rr: i32,
    dl: i32,
    eg_hold: bool,
    plfo_phase: u32,
    plfo_step: u32,
    plfo_wave: u8,
    plfo_scale: u8,
    alfo_phase: u32,
    alfo_step: u32,
    alfo_wave: u8,
    alfo_scale: u8,
}

state!(Slot {
    active, cur, nxt, step, backwards, eg, volume, ar, d1r, d2r, rr, dl, eg_hold, plfo_phase, plfo_step, plfo_wave,
    plfo_scale, alfo_phase, alfo_step, alfo_wave, alfo_scale
});

impl Slot {
    fn new() -> Self {
        Slot {
            active: false,
            cur: 0,
            nxt: 0,
            step: 0,
            backwards: false,
            eg: Eg::Release as u8,
            volume: 0,
            ar: 0,
            d1r: 0,
            d2r: 0,
            rr: 0,
            dl: 0,
            eg_hold: false,
            plfo_phase: 0,
            plfo_step: 0,
            plfo_wave: 0,
            plfo_scale: 0,
            alfo_phase: 0,
            alfo_step: 0,
            alfo_wave: 0,
            alfo_scale: 0,
        }
    }
}

/// The fields of a slot's 16 registers.
struct R<'a>(&'a [u16; 16]);

impl R<'_> {
    fn kyonb(&self) -> bool {
        self.0[0] & 0x0800 != 0
    }
    fn sbctl(&self) -> u16 {
        self.0[0] >> 9 & 3
    }
    fn ssctl(&self) -> u16 {
        self.0[0] >> 7 & 3
    }
    fn lpctl(&self) -> u16 {
        self.0[0] >> 5 & 3
    }
    fn pcm8b(&self) -> bool {
        self.0[0] & 0x10 != 0
    }
    fn sa(&self) -> u32 {
        u32::from(self.0[0] & 0xf) << 16 | u32::from(self.0[1])
    }
    fn lsa(&self) -> u32 {
        u32::from(self.0[2])
    }
    fn lea(&self) -> u32 {
        u32::from(self.0[3])
    }
    fn d2r(&self) -> i32 {
        i32::from(self.0[4] >> 11 & 31)
    }
    fn d1r(&self) -> i32 {
        i32::from(self.0[4] >> 6 & 31)
    }
    fn eghold(&self) -> bool {
        self.0[4] & 0x20 != 0
    }
    fn ar(&self) -> i32 {
        i32::from(self.0[4] & 31)
    }
    fn lpslnk(&self) -> bool {
        self.0[5] & 0x4000 != 0
    }
    fn krs(&self) -> i32 {
        i32::from(self.0[5] >> 10 & 15)
    }
    fn dl(&self) -> i32 {
        i32::from(self.0[5] >> 5 & 31)
    }
    fn rr(&self) -> i32 {
        i32::from(self.0[5] & 31)
    }
    fn stwinh(&self) -> bool {
        self.0[6] & 0x200 != 0
    }
    fn sdir(&self) -> bool {
        self.0[6] & 0x100 != 0
    }
    fn tl(&self) -> usize {
        usize::from(self.0[6] & 0xff)
    }
    fn mdl(&self) -> u32 {
        u32::from(self.0[7] >> 12 & 15)
    }
    fn mdxsl(&self) -> usize {
        usize::from(self.0[7] >> 6 & 63)
    }
    fn mdysl(&self) -> usize {
        usize::from(self.0[7] & 63)
    }
    fn oct(&self) -> i32 {
        i32::from(((self.0[8] >> 11 & 15) ^ 8) as i16 - 8)
    }
    fn fns(&self) -> i32 {
        i32::from(self.0[8] & 0x3ff)
    }
    fn lfof(&self) -> usize {
        usize::from(self.0[9] >> 10 & 31)
    }
    fn plfows(&self) -> u8 {
        (self.0[9] >> 8 & 3) as u8
    }
    fn plfos(&self) -> u8 {
        (self.0[9] >> 5 & 7) as u8
    }
    fn alfows(&self) -> u8 {
        (self.0[9] >> 3 & 3) as u8
    }
    fn alfos(&self) -> u8 {
        (self.0[9] & 7) as u8
    }
    fn isel(&self) -> usize {
        usize::from(self.0[10] >> 3 & 15)
    }
    fn imxl(&self) -> usize {
        usize::from(self.0[10] & 7)
    }
    fn disdl(&self) -> usize {
        usize::from(self.0[11] >> 13 & 7)
    }
    fn dipan(&self) -> usize {
        usize::from(self.0[11] >> 8 & 31)
    }
    fn efsdl(&self) -> usize {
        usize::from(self.0[11] >> 5 & 7)
    }
    fn efpan(&self) -> usize {
        usize::from(self.0[11] & 31)
    }
}

// Interrupt sources of the sound CPU, as bits of SCIEB and SCIPD.
const SCI_MIDI: u16 = 0x08;
const SCI_DMA: u16 = 0x10;
const SCI_CPU: u16 = 0x20;
const SCI_TIMER_A: u16 = 0x40;
const SCI_TIMER_B: u16 = 0x80;
const SCI_TIMER_C: u16 = 0x100;

pub struct Scsp {
    pub ram: Box<[u8; RAM_SIZE]>,
    regs: [[u16; 16]; 32],
    slots: [Slot; 32],
    /// The common registers `0x400..0x430`.
    common: [u16; 24],
    ring: [i32; 64],
    bufptr: usize,
    pub dsp: Dsp,
    timer_count: [u32; 3],
    timer_prescale: [u32; 3],
    mslc: usize,
    mslc_data: u16,
    dma: [u32; 5],
    /// Main CPU side: the sound request interrupt's enable and pending bits.
    mcieb: u16,
    mcipd: u16,
    noise: u32,
    /// CPU clock accumulated towards the next output sample, scaled by 44,100.
    frac: u64,
    /// The mixed output since the host last took it: 44.1 kHz stereo.
    pub out: Vec<[i16; 2]>,
    /// External (CD audio) samples waiting to be mixed in.
    pub exts: std::collections::VecDeque<[i16; 2]>,
}

state!(Scsp {
    ram, regs, slots, common, ring, bufptr, dsp, timer_count, timer_prescale, mslc, mslc_data, dma, mcieb, mcipd, noise,
    frac
});

impl Default for Scsp {
    fn default() -> Self {
        Self::new()
    }
}

fn ram_box() -> Box<[u8; RAM_SIZE]> {
    vec![0u8; RAM_SIZE].into_boxed_slice().try_into().unwrap()
}

impl Scsp {
    pub fn new() -> Self {
        let _ = tables();
        Self {
            ram: ram_box(),
            regs: [[0; 16]; 32],
            slots: std::array::from_fn(|_| Slot::new()),
            common: [0; 24],
            ring: [0; 64],
            bufptr: 0,
            dsp: Dsp::new(),
            timer_count: [0; 3],
            timer_prescale: [0; 3],
            mslc: 0,
            mslc_data: 0,
            dma: [0; 5],
            mcieb: 0,
            mcipd: 0,
            noise: 1,
            frac: 0,
            out: Vec::new(),
            exts: Default::default(),
        }
    }

    // ---- sound RAM ------------------------------------------------------------------------------------------

    pub fn ram_read(&self, addr: u32, size: u32) -> u32 {
        let a = addr as usize & (RAM_SIZE - 1);
        crate::machine::load(&self.ram[..], a, size)
    }

    pub fn ram_write(&mut self, addr: u32, size: u32, v: u32) {
        let a = addr as usize & (RAM_SIZE - 1);
        crate::machine::store(&mut self.ram[..], a, size, v);
    }

    fn word(&self, addr: u32) -> i32 {
        let a = addr as usize & (RAM_SIZE - 2);
        i32::from(i16::from_be_bytes([self.ram[a], self.ram[a + 1]]))
    }

    fn byte(&self, addr: u32) -> i32 {
        i32::from(self.ram[addr as usize & (RAM_SIZE - 1)] as i8)
    }

    // ---- registers ------------------------------------------------------------------------------------------

    pub fn read16(&self, off: u32) -> u16 {
        let a = off & 0xffff;
        match a {
            0..0x400 => self.regs[(a / 0x20) as usize][(a as usize & 0x1f) / 2],
            0x400..0x430 => {
                let i = ((a & 0x3f) / 2) as usize;
                match i {
                    2 => 0, // MIDI is not connected
                    4 => self.mslc_data,
                    12..=14 => {
                        let n = i - 12;
                        (self.common[i] & 0xff00) | (self.timer_count[n] & 0xff) as u16
                    }
                    21 => self.mcieb,
                    22 => self.mcipd,
                    _ => self.common[i],
                }
            }
            0x600..0x680 => self.ring[((a - 0x600) / 2) as usize] as u16,
            0x700..0x780 => self.dsp.coef[((a - 0x700) / 2) as usize],
            0x780..0x7c0 => self.dsp.madrs[((a - 0x780) / 2) as usize],
            0x7c0..0x800 => self.dsp.madrs[((a - 0x7c0) / 2) as usize],
            0x800..0xc00 => self.dsp.mpro[((a - 0x800) / 2) as usize],
            0xc00..0xe00 => dword_half(self.dsp.temp[((a >> 2) & 0x7f) as usize], a),
            0xe00..0xe80 => dword_half(self.dsp.mems[((a >> 2) & 0x1f) as usize], a),
            0xe80..0xec0 => dword_half(self.dsp.mixs[((a >> 2) & 0xf) as usize], a),
            0xec0..0xee0 => self.dsp.efreg[((a - 0xec0) / 2) as usize] as u16,
            0xee0..0xee4 => self.dsp.exts[((a - 0xee0) / 2) as usize] as u16,
            _ => 0,
        }
    }

    pub fn write16(&mut self, off: u32, v: u16) {
        let a = off & 0xffff;
        match a {
            0..0x400 => {
                let (slot, idx) = ((a / 0x20) as usize, (a as usize & 0x1f) / 2);
                self.regs[slot][idx] = v;
                self.slot_reg_written(slot, idx);
            }
            0x400..0x430 => {
                let i = ((a & 0x3f) / 2) as usize;
                // SCIPD and MCIPD are read only but for bit 5, the request from the CPU
                if i == 0x20 / 2 {
                    self.common[i] |= v & 0x20;
                } else if i == 0x2c / 2 {
                    self.mcipd |= v & 0x20;
                } else {
                    self.common[i] = v;
                }
                self.common_reg_written(i);
            }
            0x600..0x680 => self.ring[((a - 0x600) / 2) as usize] = i32::from(v as i16),
            0x700..0x780 => self.dsp.coef[((a - 0x700) / 2) as usize] = v,
            0x780..0x7c0 => self.dsp.madrs[((a - 0x780) / 2) as usize] = v,
            0x7c0..0x800 => {}
            0x800..0xc00 => {
                self.dsp.mpro[((a - 0x800) / 2) as usize] = v;
                if a == 0xbf0 {
                    self.dsp.start();
                }
            }
            0xc00..0xe00 => set_dword_half(&mut self.dsp.temp[((a >> 2) & 0x7f) as usize], a, v),
            0xe00..0xe80 => set_dword_half(&mut self.dsp.mems[((a >> 2) & 0x1f) as usize], a, v),
            _ => {}
        }
    }

    fn slot_reg_written(&mut self, slot: usize, idx: usize) {
        match idx {
            0 => {
                if self.regs[slot][0] & 0x1000 != 0 {
                    for s in 0..32 {
                        let on = R(&self.regs[s]).kyonb();
                        if on && Eg::from_u8(self.slots[s].eg) == Eg::Release {
                            self.start_slot(s);
                        }
                        if !on {
                            self.stop_slot(s, true);
                        }
                    }
                    self.regs[slot][0] &= !0x1000;
                }
            }
            8 => self.slots[slot].step = step_of(&R(&self.regs[slot])),
            5 => {
                let r = R(&self.regs[slot]);
                let (rr, dl) = (tables().dr[((r.rr() << 1).clamp(0, 63)) as usize], 0x1f - r.dl());
                self.slots[slot].rr = rr;
                self.slots[slot].dl = dl;
            }
            9 => self.compute_lfo(slot),
            _ => {}
        }
    }

    fn common_reg_written(&mut self, i: usize) {
        match i {
            1 => {
                self.dsp.rbl = (8 * 1024) << (self.common[1] >> 7 & 3);
                self.dsp.rbp = u32::from(self.common[1] & 0x3f);
            }
            4 => self.mslc = usize::from(self.common[4] >> 11 & 31),
            9 => {
                self.dma[0] = u32::from(self.common[9] & 0xfffe) | (self.dma[0] & 0xf0000);
            }
            10 => {
                self.dma[0] = u32::from(self.common[10] & 0xf000) << 4 | (self.dma[0] & 0xfffe);
                self.dma[1] = u32::from(self.common[10] & 0x0ffe);
            }
            11 => {
                self.dma[2] = u32::from(self.common[11] & 0x0ffe);
                self.dma[3] = u32::from(self.common[11] >> 13 & 1);
                self.dma[4] = u32::from(self.common[11] >> 14 & 1);
                if self.common[11] & 0x1000 != 0 {
                    self.exec_dma();
                }
            }
            0x0c => {
                self.timer_prescale[0] = 0;
                self.timer_count[0] = u32::from(self.common[0x0c] & 0xff);
            }
            0x0d => {
                self.timer_prescale[1] = 0;
                self.timer_count[1] = u32::from(self.common[0x0d] & 0xff);
            }
            0x0e => {
                self.timer_prescale[2] = 0;
                self.timer_count[2] = u32::from(self.common[0x0e] & 0xff);
            }
            0x11 => {
                // SCIRE: clears pending bits (a timer that is already expired pops up again at the next tick)
                self.common[0x10] &= !self.common[0x11];
            }
            0x15 => self.mcieb = self.common[0x15],
            0x17 => self.mcipd &= !self.common[0x17],
            _ => {}
        }
    }

    /// The SCSP's own DMA between sound RAM and its registers.
    fn exec_dma(&mut self) {
        let (mut mem, mut reg, len, dir, gate) = (self.dma[0], self.dma[1], self.dma[2], self.dma[3], self.dma[4]);
        let saved = [self.common[9], self.common[10], self.common[11]];
        let mut i = 0;
        while i < len {
            if dir != 0 {
                let v = if gate != 0 { 0 } else { self.read16(reg) };
                self.ram_write(mem, 2, u32::from(v));
                reg += 2;
            } else {
                let v = if gate != 0 { 0 } else { self.ram_read(mem, 2) as u16 };
                self.write16(reg, v);
                reg += 2;
            }
            mem += 2;
            i += 2;
        }
        if dir == 0 {
            self.common[9..12].copy_from_slice(&saved);
        }
        self.common[11] &= !0x1000;
        if self.common[0x0f] & SCI_DMA != 0 {
            self.common[0x10] |= SCI_DMA;
        }
    }

    // ---- slots ----------------------------------------------------------------------------------------------

    fn start_slot(&mut self, s: usize) {
        let r = R(&self.regs[s]);
        let rate = if r.krs() != 0xf { r.oct() + 2 * r.krs() + ((r.fns() >> 9) & 1) } else { 0 };
        let t = tables();
        let rate_of = |base: i32, v: i32| t.ar[((base + (v << 1)).clamp(0, 63)) as usize];
        let rate_dr = |base: i32, v: i32| t.dr[((base + (v << 1)).clamp(0, 63)) as usize];
        let (ar, d1r, d2r, rr, dl, hold) =
            (rate_of(rate, r.ar()), rate_dr(rate, r.d1r()), rate_dr(rate, r.d2r()), rate_dr(rate, r.rr()), 0x1f - r.dl(), r.eghold());
        let step = step_of(&r);
        let slot = &mut self.slots[s];
        slot.active = true;
        slot.cur = 0;
        slot.nxt = 1 << SHIFT;
        slot.step = step;
        slot.ar = ar;
        slot.d1r = d1r;
        slot.d2r = d2r;
        slot.rr = rr;
        slot.dl = dl;
        slot.eg_hold = hold;
        slot.eg = Eg::Attack as u8;
        slot.volume = 0x17f << EG_SHIFT;
        slot.backwards = false;
        self.compute_lfo(s);
    }

    fn stop_slot(&mut self, s: usize, keyoff: bool) {
        if keyoff {
            self.slots[s].eg = Eg::Release as u8;
        } else {
            self.slots[s].active = false;
        }
        self.regs[s][0] &= !0x800;
    }

    fn compute_lfo(&mut self, s: usize) {
        let r = R(&self.regs[s]);
        let step = (LFO_FREQ[r.lfof()] * 256.0 / 44100.0 * f64::from(1u32 << LFO_SHIFT)) as u32;
        let (pw, ps, aw, asc) = (r.plfows(), r.plfos(), r.alfows(), r.alfos());
        let slot = &mut self.slots[s];
        slot.plfo_step = step;
        slot.alfo_step = step;
        slot.plfo_wave = pw;
        slot.plfo_scale = ps;
        slot.alfo_wave = aw;
        slot.alfo_scale = asc;
    }

    fn eg_update(&mut self, s: usize) -> i32 {
        let d2r_zero = R(&self.regs[s]).d2r() == 0;
        let lpslnk = R(&self.regs[s]).lpslnk();
        let slot = &mut self.slots[s];
        match Eg::from_u8(slot.eg) {
            Eg::Attack => {
                slot.volume = slot.volume.saturating_add(slot.ar);
                if slot.volume >= 0x3ff << EG_SHIFT {
                    if !lpslnk {
                        slot.eg = Eg::Decay1 as u8;
                        if slot.d1r >= 1024 << EG_SHIFT {
                            slot.eg = Eg::Decay2 as u8;
                        }
                    }
                    slot.volume = 0x3ff << EG_SHIFT;
                }
                if slot.eg_hold {
                    return 0x3ff << (SHIFT - 10);
                }
            }
            Eg::Decay1 => {
                slot.volume -= slot.d1r;
                if slot.volume <= 0 {
                    slot.volume = 0;
                }
                if slot.volume >> (EG_SHIFT + 5) <= slot.dl {
                    slot.eg = Eg::Decay2 as u8;
                }
            }
            Eg::Decay2 => {
                if d2r_zero {
                    return (slot.volume >> EG_SHIFT) << (SHIFT - 10);
                }
                slot.volume -= slot.d2r;
                if slot.volume <= 0 {
                    slot.volume = 0;
                }
            }
            Eg::Release => {
                slot.volume -= slot.rr;
                if slot.volume <= 0 {
                    slot.volume = 0;
                    self.stop_slot(s, false);
                }
            }
        }
        (self.slots[s].volume >> EG_SHIFT) << (SHIFT - 10)
    }

    /// One sample of one slot, with the envelope and LFOs applied (before level and pan).
    fn update_slot(&mut self, s: usize) -> i32 {
        let t = tables();
        let r = R(&self.regs[s]);
        if r.ssctl() == 3 {
            return 0;
        }
        let (pcm8, sa, lsa, lea, lpctl) = (r.pcm8b(), r.sa(), r.lsa(), r.lea(), r.lpctl());
        let (mdl, mdx, mdy) = (r.mdl(), r.mdxsl(), r.mdysl());
        let (ssctl, sbctl, sdir, stwinh, tl) = (r.ssctl(), r.sbctl(), r.sdir(), r.stwinh(), r.tl());
        let (plfos, alfos) = (r.plfos(), r.alfos());
        let slot = &self.slots[s];
        let mut step = slot.step as i64;
        if plfos != 0 {
            let phase = slot.plfo_phase.wrapping_add(slot.plfo_step);
            let idx = ((phase >> LFO_SHIFT) & 0xff) as usize;
            let p = t.plfo[slot.plfo_wave as usize][idx];
            let scale = t.pscale[slot.plfo_scale as usize][(p + 128).clamp(0, 255) as usize];
            step = (step * i64::from(scale << (SHIFT - LFO_SHIFT))) >> SHIFT;
            self.slots[s].plfo_phase = phase;
        }
        let slot = &self.slots[s];
        let (cur, nxt) = (slot.cur, slot.nxt);
        let (mut a1, mut a2): (i64, i64) = if pcm8 {
            (i64::from(cur >> SHIFT), i64::from(nxt >> SHIFT))
        } else {
            (i64::from((cur >> (SHIFT - 1)) & !1), i64::from((nxt >> (SHIFT - 1)) & !1))
        };
        if mdl != 0 || mdx != 0 || mdy != 0 {
            let mut smp = (self.ring[(self.bufptr + mdx) & 63] + self.ring[(self.bufptr + mdy) & 63]) / 2;
            smp <<= 0xa;
            smp >>= 0x1a - mdl;
            if !pcm8 {
                smp <<= 1;
            }
            a1 += i64::from(smp);
            a2 += i64::from(smp);
        }
        let fpart = (cur & ((1 << SHIFT) - 1)) as i32;
        let mut sample: i32 = match ssctl {
            0 => {
                let (p1, p2) = if pcm8 {
                    (self.byte(sa.wrapping_add(a1 as u32)) << 8, self.byte(sa.wrapping_add(a2 as u32)) << 8)
                } else {
                    (self.word(sa.wrapping_add(a1 as u32)), self.word(sa.wrapping_add(a2 as u32)))
                };
                (p1 * ((1 << SHIFT) - fpart) + p2 * fpart) >> SHIFT
            }
            1 => {
                self.noise = self.noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                i32::from((self.noise >> 16) as i16)
            }
            _ => 0,
        };
        if sbctl & 1 != 0 {
            sample ^= 0x7fff;
        }
        if sbctl & 2 != 0 {
            sample = i32::from((sample ^ 0x8000) as i16);
        }
        // advance and loop
        {
            let slot = &mut self.slots[s];
            if slot.backwards {
                slot.cur = slot.cur.wrapping_sub(step as u32);
            } else {
                slot.cur = slot.cur.wrapping_add(step as u32);
            }
            slot.nxt = slot.cur.wrapping_add(1 << SHIFT);
        }
        let (c1, c2) = (self.slots[s].cur >> SHIFT, self.slots[s].nxt >> SHIFT);
        if c1 >= lsa && !self.slots[s].backwards && lpslnk_attack(&R(&self.regs[s]), &self.slots[s]) {
            self.slots[s].eg = Eg::Decay1 as u8;
        }
        {
            let (mut cur, mut nxt, mut backwards) = (self.slots[s].cur, self.slots[s].nxt, self.slots[s].backwards);
            let mut stop = false;
            for which in 0..2 {
                let (addr, pos) = if which == 0 { (c1, &mut cur) } else { (c2, &mut nxt) };
                match lpctl {
                    0 => {
                        if addr >= lsa && addr >= lea {
                            stop = true;
                        }
                    }
                    1 => {
                        if addr >= lea {
                            let rem = pos.wrapping_sub(lea << SHIFT);
                            *pos = (lsa << SHIFT).wrapping_add(rem);
                        }
                    }
                    2 => {
                        if addr >= lsa && !backwards {
                            let rem = pos.wrapping_sub(lsa << SHIFT);
                            *pos = (lea << SHIFT).wrapping_sub(rem);
                            backwards = true;
                        } else if (addr < lsa || *pos & 0x8000_0000 != 0) && backwards {
                            let rem = (lsa << SHIFT).wrapping_sub(*pos);
                            *pos = (lea << SHIFT).wrapping_sub(rem);
                        }
                    }
                    _ => {
                        if addr >= lea {
                            let rem = pos.wrapping_sub(lea << SHIFT);
                            *pos = (lea << SHIFT).wrapping_sub(rem);
                            backwards = true;
                        } else if (addr < lsa || *pos & 0x8000_0000 != 0) && backwards {
                            let rem = (lsa << SHIFT).wrapping_sub(*pos);
                            *pos = (lsa << SHIFT).wrapping_add(rem);
                            backwards = false;
                        }
                    }
                }
            }
            let slot = &mut self.slots[s];
            slot.cur = cur;
            slot.nxt = nxt;
            slot.backwards = backwards;
            if stop {
                self.stop_slot(s, false);
            }
        }
        if !sdir {
            if alfos != 0 {
                let slot = &mut self.slots[s];
                slot.alfo_phase = slot.alfo_phase.wrapping_add(slot.alfo_step);
                let idx = ((slot.alfo_phase >> LFO_SHIFT) & 0xff) as usize;
                let a = t.alfo[slot.alfo_wave as usize][idx];
                let scale = t.ascale[slot.alfo_scale as usize][a.clamp(0, 255) as usize];
                sample = (sample * (scale << (SHIFT - LFO_SHIFT))) >> SHIFT;
            }
            let attack = Eg::from_u8(self.slots[s].eg) == Eg::Attack;
            let level = self.eg_update(s);
            sample = if attack {
                (sample * level) >> SHIFT
            } else {
                (sample * t.eg[(level >> (SHIFT - 10)).clamp(0, 0x3ff) as usize]) >> SHIFT
            };
        }
        if !stwinh {
            let enc = (if sdir { 0 } else { tl }) | 0x7 << 13;
            self.ring[self.bufptr] = (sample * t.left[enc]) >> (SHIFT + 1);
        }
        sample
    }

    /// One output sample: every slot, the DSP, the mix.
    fn sample(&mut self) -> [i16; 2] {
        let t = tables();
        let (mut l, mut r) = (0i32, 0i32);
        for s in 0..32 {
            if self.slots[s].active {
                let sample = self.update_slot(s);
                let reg = R(&self.regs[s]);
                let eff_tl = if reg.sdir() { 0 } else { reg.tl() };
                let (imxl, isel, dipan, disdl) = (reg.imxl(), reg.isel(), reg.dipan(), reg.disdl());
                self.dsp.set_sample((sample * t.left[eff_tl | imxl << 13]) >> (SHIFT - 2), isel);
                let enc = eff_tl | dipan << 8 | disdl << 13;
                l += (sample * t.left[enc]) >> SHIFT;
                r += (sample * t.right[enc]) >> SHIFT;
            }
            self.bufptr = (self.bufptr + 1) & 63;
        }
        self.dsp.step(&mut self.ram[..]);
        for i in 0..16 {
            let reg = R(&self.regs[i]);
            let efsdl = reg.efsdl();
            if efsdl != 0 {
                let enc = reg.efpan() << 8 | efsdl << 13;
                l += (self.dsp.efreg[i] * t.left[enc]) >> SHIFT;
                r += (self.dsp.efreg[i] * t.right[enc]) >> SHIFT;
            }
        }
        // the two external inputs (CD audio), mixed by the effect send of slots 16 and 17, or their direct send
        let ext = self.exts.pop_front().unwrap_or([0, 0]);
        #[allow(clippy::needless_range_loop)]
        for i in 0..2 {
            let reg = R(&self.regs[16 + i]);
            let enc = if reg.efsdl() != 0 {
                reg.efpan() << 8 | reg.efsdl() << 13
            } else {
                reg.dipan() << 8 | reg.disdl() << 13
            };
            self.dsp.exts[i] = i32::from(ext[i]);
            l += (i32::from(ext[i]) * t.left[enc]) >> SHIFT;
            r += (i32::from(ext[i]) * t.right[enc]) >> SHIFT;
        }
        let mvol = i32::from(self.common[0] & 15);
        let out = |v: i32| -> i16 {
            let v = if self.common[0] & 0x100 != 0 { v >> 4 } else { v >> 2 };
            ((v * mvol) / 15).clamp(-32768, 32767) as i16
        };
        let sample = [out(l), out(r)];
        // latch the monitor of the selected slot
        let slot = &self.slots[self.mslc];
        let ca = ((slot.cur >> (SHIFT + 12)) & 0xf) as u16;
        let sgc = u16::from(slot.eg & 3);
        let eg = ((0x1f - (slot.volume >> (EG_SHIFT + 5))) & 0x1f) as u16;
        self.mslc_data = ca << 7 | sgc << 5 | eg;
        sample
    }

    // ---- timers and interrupts ---------------------------------------------------------------------------------

    fn tick_timers(&mut self) {
        for n in 0..3 {
            let prescale = 1u32 << (self.common[0x0c + n] >> 8 & 7);
            self.timer_prescale[n] += 1;
            if self.timer_prescale[n] >= prescale {
                self.timer_prescale[n] = 0;
                self.timer_count[n] += 1;
                if self.timer_count[n] > 0xff {
                    self.timer_count[n] = 0;
                    let bit = [SCI_TIMER_A, SCI_TIMER_B, SCI_TIMER_C][n];
                    self.common[0x10] |= bit;
                    if n == 0 {
                        self.mcipd |= 0x40;
                    }
                }
            }
        }
    }

    /// The level of the highest-priority interrupt pending for the 68000, or 0.
    pub fn cpu_irq_level(&self) -> u8 {
        let pend = self.common[0x10] & self.common[0x0f];
        let level_of = |bit: u16| -> u8 {
            // The three SCILV registers hold one bit of each source's level.
            let bitno = match bit {
                SCI_TIMER_C => 7,
                b => b.trailing_zeros(),
            };
            let lv = |reg: usize| (self.common[reg] >> bitno & 1) as u8;
            lv(0x12) | lv(0x13) << 1 | lv(0x14) << 2
        };
        let mut best = 0;
        for bit in [SCI_CPU, SCI_TIMER_A, SCI_TIMER_B, SCI_TIMER_C, SCI_MIDI, SCI_DMA] {
            if pend & bit != 0 {
                best = best.max(level_of(bit));
            }
        }
        best
    }

    /// Whether the line to the SCU (the sound request interrupt) is high.
    pub fn main_irq(&self) -> bool {
        self.mcipd & self.mcieb != 0
    }

    // ---- time -------------------------------------------------------------------------------------------------

    /// Time passes: whole samples are made as the clock allows.
    pub fn run(&mut self, cycles: u32) {
        self.frac += u64::from(cycles) * RATE;
        while self.frac >= CLOCK {
            self.frac -= CLOCK;
            let s = self.sample();
            self.tick_timers();
            self.out.push(s);
        }
    }
}

fn lpslnk_attack(r: &R, slot: &Slot) -> bool {
    r.lpslnk() && Eg::from_u8(slot.eg) == Eg::Attack
}

/// The phase step of a slot per output sample, 12 fractional bits.
fn step_of(r: &R) -> u32 {
    let octave = r.oct() + SHIFT as i32 - 10;
    let fn_ = (r.fns() + (1 << 10)) as u32;
    if octave >= 0 { fn_ << octave } else { fn_ >> -octave }
}

fn dword_half(v: i32, addr: u32) -> u16 {
    if addr & 2 != 0 { v as u16 } else { (v >> 16) as u16 }
}

fn set_dword_half(v: &mut i32, addr: u32, w: u16) {
    if addr & 2 != 0 {
        *v = (*v & !0xffff) | i32::from(w);
    } else {
        *v = (*v & 0xffff) | i32::from(w) << 16;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A slot playing a looped sine from sound RAM at the given FNS/OCT.
    fn sine_slot(s: &mut Scsp, slot: u32, fns: u16, oct: u16, tl: u16) {
        // 64 samples of a sine at 16 bits, at 0x1000
        for i in 0..64u32 {
            let v = ((i as f64 / 64.0 * std::f64::consts::TAU).sin() * 20000.0) as i16;
            s.ram_write(0x1000 + i * 2, 2, v as u16 as u32);
        }
        let base = slot * 0x20;
        s.write16(base + 0x02, 0x1000); // SA low
        s.write16(base + 0x04, 0); // LSA
        s.write16(base + 0x06, 64); // LEA
        s.write16(base + 0x08, 31); // AR 31, D1R 0, D2R 0
        s.write16(base + 0x0a, 0); // RR 0, DL 0
        s.write16(base + 0x0c, tl); // TL
        s.write16(base + 0x10, (oct & 15) << 11 | fns); // OCT, FNS
        s.write16(base + 0x16, 7 << 13); // DISDL 7, DIPAN 0
        s.write16(0x400, 15); // master volume
        // key on: KYONB and KYONEX, loop forward (LPCTL 1), 16-bit PCM
        s.write16(base, 0x1000 | 0x0800 | 1 << 5);
    }

    fn run_samples(s: &mut Scsp, n: usize) -> Vec<[i16; 2]> {
        s.out.clear();
        let mut guard = 0;
        while s.out.len() < n && guard < 1_000_000 {
            s.run(650);
            guard += 1;
        }
        std::mem::take(&mut s.out)
    }

    #[test]
    fn a_keyed_slot_plays_its_looped_wave_at_the_pitch_the_registers_give() {
        let mut s = Scsp::new();
        // OCT 0, FNS 0: one sample of the table per output sample: 64 samples a cycle = 689 Hz
        sine_slot(&mut s, 0, 0, 0, 0);
        let out = run_samples(&mut s, 400);
        let peak = out.iter().map(|x| x[0].unsigned_abs()).max().unwrap();
        assert!(peak > 10000, "the slot is audible (peak {peak})");
        // zero crossings of the left channel give the period
        let crossings: Vec<usize> =
            (1..out.len()).filter(|&i| out[i - 1][0] < 0 && out[i][0] >= 0).collect();
        assert!(crossings.len() >= 4, "{crossings:?}");
        let period = (crossings[3] - crossings[1]) as f64 / 2.0;
        assert!((period - 64.0).abs() < 2.0, "period {period}");
        // pan 0 and DISDL 7: the right channel carries the same
        assert!((i32::from(out[100][0]) - i32::from(out[100][1])).abs() < 4);
        // an octave up halves the period
        let mut s2 = Scsp::new();
        sine_slot(&mut s2, 0, 0, 1, 0);
        let out2 = run_samples(&mut s2, 400);
        let c2: Vec<usize> = (1..out2.len()).filter(|&i| out2[i - 1][0] < 0 && out2[i][0] >= 0).collect();
        let period2 = (c2[3] - c2[1]) as f64 / 2.0;
        assert!((period2 - 32.0).abs() < 2.0, "period {period2}");
    }

    #[test]
    fn total_level_attenuates_and_master_volume_scales() {
        let mut loud = Scsp::new();
        sine_slot(&mut loud, 0, 0, 0, 0);
        let a = run_samples(&mut loud, 300);
        let mut quiet = Scsp::new();
        sine_slot(&mut quiet, 0, 0, 0, 0x40); // TL bit 6 = -24 dB
        let b = run_samples(&mut quiet, 300);
        let peak = |v: &[[i16; 2]]| v.iter().map(|x| i32::from(x[0]).abs()).max().unwrap() as f64;
        let ratio = peak(&b) / peak(&a);
        assert!((ratio - 0.063).abs() < 0.02, "ratio {ratio}");
        let mut half = Scsp::new();
        sine_slot(&mut half, 0, 0, 0, 0);
        half.write16(0x400, 8);
        let c = run_samples(&mut half, 300);
        assert!((peak(&c) / peak(&a) - 8.0 / 15.0).abs() < 0.05);
    }

    #[test]
    fn key_off_releases_the_slot_and_it_falls_silent() {
        let mut s = Scsp::new();
        sine_slot(&mut s, 0, 0, 0, 0);
        run_samples(&mut s, 200);
        // RR 31 is the fastest release; key off
        s.write16(0x0a, 31);
        s.write16(0x00, 0x1000 | 1 << 5);
        let out = run_samples(&mut s, 3000);
        let tail = &out[2000..];
        assert!(tail.iter().all(|x| x[0] == 0 && x[1] == 0), "silent after the release");
        assert!(!s.slots[0].active);
    }

    #[test]
    fn a_non_looping_slot_stops_at_the_end_of_its_sample() {
        let mut s = Scsp::new();
        sine_slot(&mut s, 0, 0, 0, 0);
        s.write16(0x00, 0x1000 | 0x0800); // no loop
        let out = run_samples(&mut s, 400);
        assert!(!s.slots[0].active);
        assert!(out[300..].iter().all(|x| x[0] == 0));
    }

    #[test]
    fn timer_a_raises_the_sound_cpus_interrupt_at_the_level_its_registers_give() {
        let mut s = Scsp::new();
        s.write16(0x418, 0xf0); // timer A: counts up from 0xF0, prescale 1
        s.write16(0x41e, SCI_TIMER_A); // SCIEB
        // level 5 for source 6 (timer A): SCILV0 bit 6 and SCILV2 bit 6
        s.write16(0x424, 1 << 6);
        s.write16(0x428, 1 << 6);
        assert_eq!(s.cpu_irq_level(), 0);
        run_samples(&mut s, 20);
        assert_eq!(s.cpu_irq_level(), 5);
        s.write16(0x422, SCI_TIMER_A); // SCIRE
        assert_eq!(s.cpu_irq_level(), 0);
    }

    #[test]
    fn the_main_cpu_request_interrupt_follows_mcipd_and_mcieb() {
        let mut s = Scsp::new();
        assert!(!s.main_irq());
        s.write16(0x42a, 0x20); // MCIEB
        s.write16(0x42c, 0x20); // MCIPD bit 5: the sound CPU asks the main CPU
        assert!(s.main_irq());
        s.write16(0x42e, 0x20); // MCIRE
        assert!(!s.main_irq());
    }

    #[test]
    fn the_registers_read_back_and_the_monitor_shows_the_selected_slot() {
        let mut s = Scsp::new();
        s.write16(0x20 * 3 + 0x0c, 0x1234);
        assert_eq!(s.read16(0x20 * 3 + 0x0c), 0x1234);
        sine_slot(&mut s, 5, 0, 0, 0);
        s.write16(0x408, 5 << 11); // MSLC = 5
        run_samples(&mut s, 50);
        let m = s.read16(0x408);
        assert_eq!((m >> 5) & 3, Eg::Decay2 as u16, "the envelope has left the attack (DL 0 goes straight on to decay 2)");
        // the DSP's memories
        s.write16(0xe00, 0x1234);
        s.write16(0xe02, 0x5678);
        assert_eq!(s.dsp.mems[0], 0x12345678);
        assert_eq!(s.read16(0xe00), 0x1234);
    }

    #[test]
    fn external_audio_is_mixed_through_the_slot_16_and_17_sends() {
        let mut s = Scsp::new();
        s.write16(0x400, 15);
        // slot 16 (the left input) panned hard left, slot 17 (the right input) hard right: DISDL 7
        s.write16(0x20 * 16 + 0x16, 7 << 13 | 0x1f << 8);
        s.write16(0x20 * 17 + 0x16, 7 << 13 | 0x0f << 8);
        for _ in 0..4 {
            s.exts.push_back([8000, -8000]);
        }
        let out = run_samples(&mut s, 3);
        assert!(out[0][0] > 4000 && out[0][1] < -4000, "{:?}", out[0]);
    }

    #[test]
    fn the_sample_rate_is_44100() {
        let mut s = Scsp::new();
        s.run(28_636_360);
        assert!((s.out.len() as i64 - 44_100).abs() <= 1, "{}", s.out.len());
    }
}
