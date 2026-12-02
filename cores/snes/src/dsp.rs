//! S-DSP: eight voices, echo and the mix, run as the chip runs them, in 32
//! steps per 32 kHz sample, one step per SPC700 clock. Each step reads the
//! registers and sound RAM that fullsnes' timing chart (SNES APU Low Level
//! Timings, T0..T31) has the chip read in it, so a write takes effect in the
//! sample, and the part of it, it does on the console. A voice's work is
//! spread over seven steps: its directory entry, pitch and envelope settings,
//! the BRR header and two data bytes (four samples decoded at a time into a
//! 12-sample ring), interpolation and the envelope, left, right, ENVX, OUTX.
//! Voice 0's steps wrap around the echo's: the echo buffer is read at T23-24
//! and written at T30-31, the sample leaves the mixer at T27-28, KON and
//! KOFF are polled at T30 every other sample.
use savestate::state;

#[path = "gaussian.rs"]
mod gaussian;
use gaussian::GAUSS;

pub const SAMPLE_HZ: u32 = 32_000;
const RATES: [u16; 32] = [
    0, 2048, 1536, 1280, 1024, 768, 640, 512, 384, 320, 256, 192, 160, 128, 96, 80, 64, 48, 40, 32,
    24, 20, 16, 12, 10, 8, 6, 5, 4, 3, 2, 1,
];
// Phases of the shared hardware rate counter, rather than independent
// counters restarted at every envelope transition.
const OFFSETS: [u16; 32] = [
    1, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 536, 0, 1040,
    536, 0, 1040, 536, 0, 1040, 536, 0, 1040, 0, 0,
];
const RELEASE: u8 = 0;
const ATTACK: u8 = 1;
const DECAY: u8 = 2;
const SUSTAIN: u8 = 3;

#[derive(Clone, Default)]
struct Voice {
    /// Decoded BRR samples (15-bit), three groups of four, held twice (entry
    /// i+12 mirrors i) so four in a row never wrap; `pos` is the oldest
    /// group's first, the next to be decoded over.
    buf: [i32; 24],
    pos: u8,
    /// Pitch counter: bits 12-14 the sample after `pos` being played, bits
    /// 4-11 the interpolation index.
    interp: u16,
    /// The BRR block and the data byte in it (1, 3, 5 or 7).
    addr: u16,
    offset: u8,
    /// Samples left before a keyed-on voice plays.
    kon_delay: u8,
    stage: u8,
    env: i32,
    hidden_env: i32,
    // Values a step leaves for the voice's later steps.
    entry: u16,
    next: u16,
    pitch: u16,
    adsr1: u8,
    header: u8,
    data: u16,
    step: i32,
    output: i32,
    envx: u8,
    outx: u8,
    looped: bool,
}
state!(Voice {
    buf,
    pos,
    interp,
    addr,
    offset,
    kon_delay,
    stage,
    env,
    hidden_env,
    entry,
    next,
    pitch,
    adsr1,
    header,
    data,
    step,
    output,
    envx,
    outx,
    looped
});

#[derive(Clone)]
pub(crate) struct Dsp {
    regs: [u8; 128],
    voices: [Voice; 8],
    /// The step the next clock runs, T0..T31.
    step: u8,
    counter: u16,
    /// KON and KOFF are polled on every other sample.
    every_other: bool,
    /// KON as written, and as last polled.
    new_kon: u8,
    kon: u8,
    koff: u8,
    // Registers the chip reads once a sample, as last read.
    non: u8,
    eon: u8,
    pmon: u8,
    dir: u8,
    esa: u8,
    echo_write: bool,
    noise: u16,
    /// The last voice's output, which pitch-modulates the next.
    output: i32,
    main: [i32; 2],
    echo_in: [i32; 2],
    echo_out: [i32; 2],
    echo_feedback: [i32; 2],
    left: i16,
    echo_history: [[i32; 2]; 8],
    echo_pos: u8,
    echo_addr: u16,
    echo_offset: u16,
    echo_len: u16,
    pub samples: Vec<i16>, // interleaved L,R; output, not machine state
}
state!(Dsp {
    regs,
    voices,
    step,
    counter,
    every_other,
    new_kon,
    kon,
    koff,
    non,
    eon,
    pmon,
    dir,
    esa,
    echo_write,
    noise,
    output,
    main,
    echo_in,
    echo_out,
    echo_feedback,
    left,
    echo_history,
    echo_pos,
    echo_addr,
    echo_offset,
    echo_len
});

fn clamp16(value: i32) -> i32 {
    value.clamp(-32768, 32767)
}
fn signed(value: u8) -> i32 {
    i32::from(value as i8)
}
type Ram = [u8; 0x10000];

/// Each step as a small function of its own, which a batch calls in turn: a
/// loop with all 32 bodies inlined set up dozens of addresses on every batch
/// (a quarter more time for the sound CPU and DSP on the Cortex-A53).
macro_rules! steps {
    ($($t:literal)*) => { [$(|d: &mut Dsp, r: &mut Ram, w: bool| d.body($t, r, w)),*] };
}
const STEPS: [fn(&mut Dsp, &mut Ram, bool); 32] =
    steps!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31);

fn ram_word(ram: &Ram, addr: u16) -> u16 {
    u16::from(ram[usize::from(addr)]) | u16::from(ram[usize::from(addr.wrapping_add(1))]) << 8
}
/// 2^32 / rate rounded up, so (n * INVERSE) >> 32 is n / rate for every n
/// the counter and its offsets reach (under 2^15): no division at run time.
const INVERSE: [u64; 32] = {
    let mut t = [0u64; 32];
    let mut i = 1;
    while i < 32 {
        t[i] = (1u64 << 32).div_ceil(RATES[i] as u64);
        i += 1;
    }
    t
};

fn rate_fires(counter: u16, rate: u8) -> bool {
    let rate = usize::from(rate & 31);
    let n = u64::from(counter) + u64::from(OFFSETS[rate]);
    rate != 0 && (n * INVERSE[rate] >> 32) * u64::from(RATES[rate]) == n
}

fn in15(v: i32) -> bool {
    (-16384..=16383).contains(&v)
}

impl Dsp {
    pub fn new() -> Self {
        let mut regs = [0; 128];
        regs[0x6c] = 0xe0;
        Self {
            regs,
            voices: std::array::from_fn(|_| Voice { offset: 1, ..Voice::default() }),
            // The SPC700's timers count in T1 and T17 (fullsnes): with them
            // counting on the 16th clock, the chip starts two steps in.
            step: 2,
            counter: 0,
            every_other: true,
            new_kon: 0,
            kon: 0,
            koff: 0,
            non: 0,
            eon: 0,
            pmon: 0,
            dir: 0,
            esa: 0,
            echo_write: false,
            noise: 0x4000,
            output: 0,
            main: [0; 2],
            echo_in: [0; 2],
            echo_out: [0; 2],
            echo_feedback: [0; 2],
            left: 0,
            echo_history: [[0; 2]; 8],
            echo_pos: 0,
            echo_addr: 0,
            echo_offset: 0,
            echo_len: 0,
            samples: Vec::new(),
        }
    }
    pub fn valid_state(&self) -> bool {
        self.step < 32
            && self.counter < 30720
            && self.noise < 0x8000
            && self.echo_pos < 8
            && self.echo_len <= 0x7800
            && self.echo_len.is_multiple_of(0x800)
            && self.echo_offset <= 0x7800
            && self.echo_offset.is_multiple_of(4)
            && self.echo_history.iter().flatten().all(|&v| in15(v))
            && self.voices.iter().all(|v| {
                v.pos % 4 == 0
                    && v.pos < 12
                    && v.interp <= 0x7fff
                    && matches!(v.offset, 1 | 3 | 5 | 7)
                    && v.kon_delay <= 5
                    && v.stage <= SUSTAIN
                    && (0..=2047).contains(&v.env)
                    && (-32..=3071).contains(&v.hidden_env)
                    && (0..=0x7fff).contains(&v.step)
                    && v.buf.iter().all(|&s| in15(s))
                    && v.buf[..12] == v.buf[12..]
            })
    }
    pub fn read(&self, addr: u8) -> u8 {
        self.regs[usize::from(addr & 127)]
    }
    pub fn registers(&self) -> &[u8; 128] {
        &self.regs
    }
    /// Registers from an SPC file, as snes_spc loads them: the voices idle,
    /// KON's voices keyed on when it is next polled; the chip at `step`.
    pub fn load_registers(&mut self, regs: &[u8], step: u8) {
        self.regs.copy_from_slice(&regs[..128]);
        self.new_kon = self.regs[0x4c];
        (self.dir, self.esa) = (self.regs[0x5d], self.regs[0x6d]);
        self.step = step & 31;
    }
    pub fn write(&mut self, addr: u8, value: u8) {
        if addr >= 128 {
            return;
        }
        self.regs[usize::from(addr)] = if addr == 0x7c { 0 } else { value };
        if addr == 0x4c {
            self.new_kon = value;
        }
    }

    /// A whole sample: 32 steps from wherever the chip is.
    #[cfg(test)]
    pub fn tick(&mut self, ram: &mut [u8], ram_write: bool) {
        for _ in 0..32 {
            self.run(ram, ram_write);
        }
    }

    /// The step the next clock runs.
    pub fn step(&self) -> u8 {
        self.step
    }

    /// `steps` steps in a row.
    pub fn run_steps(&mut self, ram: &mut [u8], ram_write: bool, steps: u32) {
        let ram: &mut Ram = ram.try_into().expect("64 KiB of sound RAM");
        let mut t = self.step;
        for _ in 0..steps {
            STEPS[usize::from(t)](self, ram, ram_write);
            t = (t + 1) & 31;
        }
        self.step = t;
    }

    /// One step (one SPC700 clock).
    #[cfg(test)]
    pub fn run(&mut self, ram: &mut [u8], ram_write: bool) {
        self.run_steps(ram, ram_write, 1);
    }

    /// Step `t`. T1..T22: the voices one after another, three steps apart;
    /// voice 0's steps wrap around the echo's.
    #[inline(always)]
    fn body(&mut self, t: u8, ram: &mut Ram, ram_write: bool) {
        match t {
            0 => {
                self.left(0, ram);
                self.srcn(2);
            }
            1 => {
                self.right(0);
                self.directory(1, ram);
            }
            2 => {
                self.write_envx(0);
                self.voice(1, ram);
            }
            3 => {
                self.write_outx(0);
                self.left(1, ram);
                self.srcn(3);
            }
            4 => {
                self.right(1);
                self.directory(2, ram);
            }
            5 => {
                self.write_envx(1);
                self.voice(2, ram);
            }
            6 => {
                self.write_outx(1);
                self.left(2, ram);
                self.srcn(4);
            }
            7 => {
                self.right(2);
                self.directory(3, ram);
            }
            8 => {
                self.write_envx(2);
                self.voice(3, ram);
            }
            9 => {
                self.write_outx(2);
                self.left(3, ram);
                self.srcn(5);
            }
            10 => {
                self.right(3);
                self.directory(4, ram);
            }
            11 => {
                self.write_envx(3);
                self.voice(4, ram);
            }
            12 => {
                self.write_outx(3);
                self.left(4, ram);
                self.srcn(6);
            }
            13 => {
                self.right(4);
                self.directory(5, ram);
            }
            14 => {
                self.write_envx(4);
                self.voice(5, ram);
            }
            15 => {
                self.write_outx(4);
                self.left(5, ram);
                self.srcn(7);
            }
            16 => {
                self.right(5);
                self.directory(6, ram);
            }
            17 => {
                self.write_envx(5);
                self.voice(6, ram);
            }
            18 => {
                self.write_outx(5);
                self.left(6, ram);
                self.srcn(0);
            }
            19 => {
                self.right(6);
                self.directory(7, ram);
            }
            20 => {
                self.write_envx(6);
                self.voice(7, ram);
            }
            21 => {
                self.write_outx(6);
                self.left(7, ram);
                self.srcn(1);
            }
            22 => {
                self.right(7);
                self.directory(0, ram);
            }
            23 => {
                self.write_envx(7);
                self.pitch_high(0);
                self.echo_read(ram, 0);
            }
            24 => {
                self.write_outx(7);
                self.echo_read(ram, 1);
            }
            26 => {
                self.brr_header(0, ram);
                self.fir();
            }
            27 => self.mix(0),
            28 => {
                self.mix(1);
                self.pmon = self.regs[0x2d] & 0xfe;
            }
            29 => {
                (self.non, self.eon, self.dir) = (self.regs[0x3d], self.regs[0x4d], self.regs[0x5d]);
                self.echo_write = self.regs[0x6c] & 0x20 == 0;
                self.every_other = !self.every_other;
                if self.every_other {
                    // A KON already polled is not polled again.
                    self.new_kon &= !self.kon;
                }
            }
            30 => {
                self.counter = if self.counter == 0 { 30719 } else { self.counter - 1 };
                if rate_fires(self.counter, self.regs[0x6c] & 31) {
                    self.noise = (self.noise >> 1) | ((self.noise ^ (self.noise >> 1)) & 1) << 14;
                }
                if self.echo_offset == 0 {
                    self.echo_len = u16::from(self.regs[0x7d] & 15) * 0x800;
                }
                self.echo_offset += 4;
                if self.echo_offset >= self.echo_len {
                    self.echo_offset = 0;
                }
                self.esa = self.regs[0x6d];
                self.echo_store(ram, ram_write, 0);
            }
            31 => {
                if self.every_other {
                    self.kon = self.new_kon;
                    self.koff = self.regs[0x5c];
                }
                self.echo_store(ram, ram_write, 1);
                self.compute(0);
            }
            _ => {}
        }
    }

    /// A voice's middle step: PITCHH, the BRR header, then the sample.
    #[inline(always)]
    fn voice(&mut self, k: usize, ram: &Ram) {
        self.pitch_high(k);
        self.brr_header(k, ram);
        self.compute(k);
    }

    /// SRCN: where the voice's directory entry is.
    #[inline(always)]
    fn srcn(&mut self, k: usize) {
        let entry = (u16::from(self.dir) << 8).wrapping_add(u16::from(self.regs[k * 16 + 4]) * 4);
        self.voices[k].entry = entry;
    }

    /// The directory entry (the start address while keying on, else the loop
    /// address), PITCHL and ADSR1.
    #[inline(always)]
    fn directory(&mut self, k: usize, ram: &Ram) {
        let v = &mut self.voices[k & 7];
        let at = if v.kon_delay != 0 { v.entry } else { v.entry.wrapping_add(2) };
        v.next = ram_word(ram, at);
        v.pitch = u16::from(self.regs[(k & 7) * 16 + 2]);
        v.adsr1 = self.regs[(k & 7) * 16 + 5];
    }

    #[inline(always)]
    fn pitch_high(&mut self, k: usize) {
        let v = &mut self.voices[k];
        v.pitch = v.pitch & 0xff | u16::from(self.regs[k * 16 + 3] & 0x3f) << 8;
    }

    /// The BRR block's header and first data byte.
    #[inline(always)]
    fn brr_header(&mut self, k: usize, ram: &Ram) {
        let v = &mut self.voices[k];
        v.header = ram[usize::from(v.addr)];
        v.data = u16::from(ram[usize::from(v.addr.wrapping_add(u16::from(v.offset)))]) << 8;
    }

    /// Pitch modulation, key-on, interpolation, the output level, then the
    /// envelope for the next sample (with ADSR2 or GAIN read now).
    fn compute(&mut self, k: usize) {
        let bit = 1u8 << k;
        let (adsr2, gain, flg) = (self.regs[k * 16 + 6], self.regs[k * 16 + 7], self.regs[0x6c]);
        let v = &mut self.voices[k];
        let mut step = i32::from(v.pitch);
        if self.pmon & bit != 0 {
            step += ((self.output >> 5) * step) >> 10;
        }
        if v.kon_delay != 0 {
            if v.kon_delay == 5 {
                v.addr = v.next;
                v.offset = 1;
                v.pos = 0;
                // This sample's header is not used.
                v.header = 0;
            }
            v.env = 0;
            v.hidden_env = 0;
            v.kon_delay -= 1;
            // The last three samples of the delay decode the first groups.
            v.interp = if v.kon_delay & 3 != 0 { 0x4000 } else { 0 };
            step = 0;
        }
        let sample = if self.non & bit != 0 {
            i32::from((self.noise << 1) as i16)
        } else {
            v.interpolate()
        };
        let output = ((sample * v.env) >> 11) & !1;
        v.output = output;
        v.step = step;
        v.envx = (v.env >> 4) as u8;
        v.outx = (output >> 8) as u8;
        self.output = output;
        // A block ending without a loop, or a soft reset, silences at once.
        if flg & 0x80 != 0 || v.header & 3 == 1 {
            v.stage = RELEASE;
            v.env = 0;
        }
        if self.every_other {
            if self.koff & bit != 0 {
                v.stage = RELEASE;
            }
            if self.kon & bit != 0 {
                v.kon_delay = 5;
                v.stage = ATTACK;
            }
        }
        if v.kon_delay == 0 {
            v.envelope(v.adsr1, adsr2, gain, self.counter);
        }
    }

    /// The second data byte; four samples decoded when the counter has passed
    /// the oldest group; the pitch added; the left output.
    #[inline(always)]
    fn left(&mut self, k: usize, ram: &Ram) {
        let bit = 1u8 << k;
        let volume = signed(self.regs[k * 16]);
        let v = &mut self.voices[k];
        v.data |= u16::from(ram[usize::from(v.addr.wrapping_add(u16::from(v.offset) + 1))]);
        v.looped = false;
        if v.interp >= 0x4000 {
            v.decode();
            v.offset += 2;
            if v.offset >= 9 {
                if v.header & 1 != 0 {
                    v.addr = v.next;
                    v.looped = true;
                } else {
                    v.addr = v.addr.wrapping_add(9);
                }
                v.offset = 1;
            }
        }
        v.interp = ((i32::from(v.interp & 0x3fff) + v.step).min(0x7fff)) as u16;
        let amplitude = (v.output * volume) >> 7;
        self.main[0] = clamp16(self.main[0] + amplitude);
        if self.eon & bit != 0 {
            self.echo_in[0] = clamp16(self.echo_in[0] + amplitude);
        }
    }

    /// The right output, and ENDX.
    #[inline(always)]
    fn right(&mut self, k: usize) {
        let bit = 1u8 << k;
        let v = &self.voices[k];
        let amplitude = (v.output * signed(self.regs[k * 16 + 1])) >> 7;
        self.main[1] = clamp16(self.main[1] + amplitude);
        if self.eon & bit != 0 {
            self.echo_in[1] = clamp16(self.echo_in[1] + amplitude);
        }
        let mut endx = self.regs[0x7c] | if v.looped { bit } else { 0 };
        if v.kon_delay == 5 {
            endx &= !bit;
        }
        self.regs[0x7c] = endx;
    }

    #[inline(always)]
    fn write_envx(&mut self, k: usize) {
        self.regs[k * 16 + 8] = self.voices[k].envx;
    }

    #[inline(always)]
    fn write_outx(&mut self, k: usize) {
        self.regs[k * 16 + 9] = self.voices[k].outx;
    }

    /// One channel of the echo buffer into the FIR's history.
    #[inline(always)]
    fn echo_read(&mut self, ram: &Ram, ch: usize) {
        if ch == 0 {
            self.echo_pos = (self.echo_pos + 1) & 7;
            self.echo_addr = (u16::from(self.esa) << 8).wrapping_add(self.echo_offset);
        }
        let word = ram_word(ram, self.echo_addr.wrapping_add(ch as u16 * 2));
        self.echo_history[usize::from(self.echo_pos)][ch] = i32::from(word as i16) >> 1;
    }

    /// The FIR over the last eight echo samples, newest last.
    fn fir(&mut self) {
        let pos = usize::from(self.echo_pos);
        for ch in 0..2 {
            let mut sum = 0;
            for tap in 0..7 {
                sum += (self.echo_history[(pos + tap + 1) & 7][ch] * signed(self.regs[tap * 16 + 15])) >> 6;
            }
            // The first seven additions wrap as signed 16-bit; only the
            // final addition is saturated. Echo samples have an even LSB.
            self.echo_out[ch] =
                clamp16(i32::from(sum as i16) + ((self.echo_history[pos][ch] * signed(self.regs[0x7f])) >> 6))
                    & !1;
        }
    }

    /// One channel of the sample out of the mixer, and of the echo to write.
    fn mix(&mut self, ch: usize) {
        let out = clamp16(
            ((self.main[ch] * signed(self.regs[0x0c + ch * 16])) >> 7)
                + ((self.echo_out[ch] * signed(self.regs[0x2c + ch * 16])) >> 7),
        );
        let out = if self.regs[0x6c] & 0x40 != 0 { 0 } else { out as i16 };
        self.echo_feedback[ch] =
            clamp16(self.echo_in[ch] + ((self.echo_out[ch] * signed(self.regs[0x0d])) >> 7)) & !1;
        self.main[ch] = 0;
        self.echo_in[ch] = 0;
        if ch == 0 {
            self.left = out;
        } else {
            self.samples.push(self.left);
            self.samples.push(out);
        }
    }

    #[inline(always)]
    fn echo_store(&mut self, ram: &mut Ram, ram_write: bool, ch: usize) {
        if self.echo_write && ram_write {
            let [lo, hi] = (self.echo_feedback[ch] as i16).to_le_bytes();
            let a = self.echo_addr.wrapping_add(ch as u16 * 2);
            ram[usize::from(a)] = lo;
            ram[usize::from(a.wrapping_add(1))] = hi;
        }
    }
}

impl Voice {
    /// Four nibbles of `data` into the ring at `pos`, as the chip's signed
    /// 15-bit samples. Saturating to 16 bits and THEN discarding bit 15
    /// reproduces BRR overflow.
    fn decode(&mut self) {
        let shift = self.header >> 4;
        let pos = usize::from(self.pos);
        for n in 0..4 {
            let nibble = i32::from((((self.data >> (12 - 4 * n)) as u8) << 4) as i8) >> 4;
            let sample = if shift <= 12 { (nibble << shift) >> 1 } else { (nibble >> 3) << 11 };
            let old = self.buf[pos + n + 11];
            let older = self.buf[pos + n + 10];
            let prediction = match self.header >> 2 & 3 {
                0 => 0,
                1 => old + ((-old) >> 4),
                2 => old * 2 + ((-old * 3) >> 5) - older + (older >> 4),
                _ => old * 2 + ((-old * 13) >> 6) - older + ((older * 3) >> 4),
            };
            let value = i32::from((clamp16(sample + prediction) << 1) as i16) >> 1;
            (self.buf[pos + n], self.buf[pos + n + 12]) = (value, value);
        }
        self.pos = ((pos + 4) % 12) as u8;
    }

    fn interpolate(&self) -> i32 {
        let i = usize::from(self.interp >> 4 & 0xff);
        let base = usize::from(self.pos) + usize::from(self.interp >> 12);
        let s: &[i32; 4] = self.buf[base..base + 4].try_into().unwrap();
        let s = |n: usize| s[n];
        let sum = ((GAUSS[255 - i] * s(0)) >> 10) + ((GAUSS[511 - i] * s(1)) >> 10) + ((GAUSS[256 + i] * s(2)) >> 10);
        clamp16(i32::from(sum as i16) + ((GAUSS[i] * s(3)) >> 10)) & !1
    }

    fn envelope(&mut self, adsr1: u8, adsr2: u8, gain: u8, counter: u16) {
        if self.stage == RELEASE {
            self.env = (self.env - 8).max(0);
            return;
        }
        let (candidate, rate, boundary) = if adsr1 & 0x80 != 0 {
            if self.stage == ATTACK {
                let rate = (adsr1 & 15) * 2 + 1;
                (self.env + if rate == 31 { 1024 } else { 32 }, rate, adsr2 >> 5)
            } else {
                let value = self.env - 1 - ((self.env - 1) >> 8);
                let rate = if self.stage == DECAY { 16 + ((adsr1 >> 3) & 14) } else { adsr2 & 31 };
                (value, rate, adsr2 >> 5)
            }
        } else {
            let mode = gain >> 5;
            let value = match mode {
                0..=3 => i32::from(gain) * 16,
                4 => self.env - 32,
                5 => self.env - 1 - ((self.env - 1) >> 8),
                6 => self.env + 32,
                _ => self.env + if self.hidden_env < 0 || self.hidden_env >= 0x600 { 8 } else { 32 },
            };
            (value, if mode < 4 { 31 } else { gain & 31 }, gain >> 5)
        };
        if self.stage == DECAY && candidate >> 8 == i32::from(boundary) {
            self.stage = SUSTAIN;
        }
        if self.stage == ATTACK && !(0..=2047).contains(&candidate) {
            self.stage = DECAY;
        }
        self.hidden_env = candidate;
        if rate_fires(counter, rate) {
            self.env = candidate.clamp(0, 2047);
        }
    }
}

#[cfg(test)]
#[path = "dsp_tests.rs"]
mod tests;
