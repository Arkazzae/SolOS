//! PC Engine (TurboGrafx-16): a native Rust core with no host I/O. A host supplies the HuCard's bytes and the pads,
//! then takes RGB565 frames, interleaved stereo PCM and portable Quick Resume states.
//!
//! One HuC6280 (a 65C02 with an MMU, a timer, a PSG and an I/O port) at 1.79 or 7.16 MHz, 8 KiB of RAM, a HuC6270
//! video controller with 64 KiB of video memory, and a HuC6260 colour encoder. A HuCard needs no BIOS: it starts from
//! its own reset vector. There is no SuperGrafx or CD-ROM yet (docs/pce.md).
//!
//! All the chips hang off one clock, the 21.47727 MHz master. A line is 1365 of its ticks and a frame 262 or 263
//! lines. The processor is the master clock over 3, or over 12 after a reset until the game calls CSH.
pub mod cpu;

mod cart;
mod psg;
mod vce;
mod vdc;

use cpu::{Bus, Cpu};
use savestate::{BadState, State, state};

pub use psg::SAMPLE_HZ;
pub use vdc::{MAX_HEIGHT, MAX_WIDTH};

pub const UP: u16 = 1;
pub const RIGHT: u16 = 2;
pub const DOWN: u16 = 4;
pub const LEFT: u16 = 8;
pub const I: u16 = 16;
pub const II: u16 = 32;
pub const SELECT: u16 = 64;
pub const RUN: u16 = 128;

/// The ports of the five-player multitap.
pub const PLAYERS: usize = 5;

/// Master clocks in a line.
pub const LINE_CLOCKS: u32 = 1365;
/// Where the VCE's sync pulse changes, in a line of the frame's last few.
const VSYNC_AT: u32 = 1158;
/// Master clocks for each step of the timer's counter.
const TIMER_CLOCKS: i32 = 3072;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    Japan,
    Usa,
}

#[derive(Debug, PartialEq)]
pub enum Error {
    NotRom,
    BadState,
    OtherGame,
    SaveSize,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRom => f.write_str("not a supported PC Engine HuCard image"),
            Self::BadState => f.write_str("damaged or incompatible PC Engine save state"),
            Self::OtherGame => f.write_str("save state belongs to another HuCard"),
            Self::SaveSize => f.write_str("save RAM size does not match the HuCard"),
        }
    }
}
impl std::error::Error for Error {}
impl From<BadState> for Error {
    fn from(_: BadState) -> Self {
        Self::BadState
    }
}

#[derive(Clone)]
struct Hardware {
    cart: cart::Cart,
    ram: Box<[u8; 0x2000]>,
    vdc: vdc::Vdc,
    vce: vce::Vce,
    psg: psg::Psg,
    /// What the last access to the chip's own registers left on its internal bus, which the bits a register does not
    /// drive read back.
    io_latch: u8,
    timer_reload: u8,
    timer_counter: u8,
    timer_on: bool,
    /// Master clocks to the counter's next step.
    timer_left: i32,
    timer_fired: bool,
    /// $1402: the interrupts switched off.
    irq_mask: u8,
    /// The lines the program last wrote to the pad port: bit 0 SEL, bit 1 CLR.
    pad_lines: u8,
    /// Which multitap port the pad lines are on.
    pad_port: u8,
    /// Master clocks into the current line. Between frames it is what the last instruction ran over.
    clock: u32,
    /// Master clocks the PSG has yet to run.
    sound_debt: u32,
    /// Master clocks per processor cycle.
    speed: u32,
    region: Region,
    pads: [u16; PLAYERS],
}

state!(Hardware {
    cart, ram, vdc, vce, psg, io_latch, timer_reload, timer_counter, timer_on, timer_left, timer_fired, irq_mask,
    pad_lines, pad_port, clock, sound_debt, speed
});

impl Hardware {
    fn new(cart: cart::Cart, region: Region) -> Self {
        Self {
            cart,
            ram: vec![0; 0x2000].into_boxed_slice().try_into().unwrap(),
            vdc: vdc::Vdc::new(),
            vce: vce::Vce::new(),
            psg: psg::Psg::new(),
            io_latch: 0,
            timer_reload: 0,
            timer_counter: 0,
            timer_on: false,
            timer_left: TIMER_CLOCKS,
            timer_fired: false,
            irq_mask: 0,
            pad_lines: 0,
            pad_port: 0,
            clock: 0,
            sound_debt: 0,
            speed: 12,
            region,
            pads: [0; PLAYERS],
        }
    }

    /// Time passing, one processor cycle's worth at a time.
    #[inline(always)]
    fn tick(&mut self, clocks: u32) {
        self.clock += clocks;
        self.sound_debt += clocks;
        if self.timer_on {
            self.timer_left -= clocks as i32;
            if self.timer_left <= 0 {
                self.timer_left += TIMER_CLOCKS;
                self.step_timer();
            }
        }
        if self.vdc.dma_left != 0 {
            if self.vdc.dma_left <= clocks {
                self.vdc.finish_dma();
            } else {
                self.vdc.dma_left -= clocks;
            }
        }
    }

    fn step_timer(&mut self) {
        if self.timer_counter == 0 {
            self.timer_counter = self.timer_reload;
            self.timer_fired = true;
        } else {
            self.timer_counter -= 1;
        }
    }

    /// Runs the PSG up to the present, which it only needs when something changes it and at the end of a line.
    fn sound_now(&mut self) -> &mut psg::Psg {
        let clocks = self.sound_debt / 6;
        self.sound_debt -= clocks * 6;
        if clocks != 0 {
            self.psg.advance(clocks);
        }
        &mut self.psg
    }

    /// A pad, or a multitap's fifth port and beyond: nothing, which reads as every line low.
    fn read_pad(&self) -> u8 {
        if self.pad_lines & 2 != 0 || usize::from(self.pad_port) >= PLAYERS {
            return 0;
        }
        let pad = self.pads[usize::from(self.pad_port)];
        let nibble = if self.pad_lines & 1 != 0 { pad & 0x0f } else { (pad >> 4) & 0x0f };
        !nibble as u8 & 0x0f
    }

    /// $1000: the pad, and the console's type. Bit 6 is set on a PC Engine, bits 4, 5 and 7 are pulled high when no
    /// CD-ROM is attached.
    fn io_port(&self) -> u8 {
        0xb0 | if self.region == Region::Japan { 0x40 } else { 0 } | self.read_pad()
    }

    fn write_pad_lines(&mut self, value: u8) {
        let before = self.pad_lines;
        let value = value & 3;
        // The multitap restarts on a pulse of CLR, and moves to its next port as SEL rises.
        if value & 2 != 0 && before & 2 == 0 {
            self.pad_port = 0;
        } else if value & 1 != 0 && before & 1 == 0 && value & 2 == 0 {
            self.pad_port = self.pad_port.saturating_add(1);
        }
        self.pad_lines = value;
    }

    fn io_read(&mut self, offset: u16) -> u8 {
        match offset {
            0x0000..=0x03ff => self.vdc.read(offset),
            0x0400..=0x07ff => self.vce.read(offset),
            0x0800..=0x0bff => self.io_latch,
            0x0c00..=0x0fff => {
                self.io_latch = (self.io_latch & 0x80) | (self.timer_counter & 0x7f);
                self.io_latch
            }
            0x1000..=0x13ff => {
                self.io_latch = self.io_port();
                self.io_latch
            }
            0x1400..=0x17ff => {
                self.io_latch = match offset & 3 {
                    2 => (self.io_latch & 0xf8) | self.irq_mask,
                    3 => (self.io_latch & 0xf8) | self.irq_status(),
                    _ => self.io_latch,
                };
                self.io_latch
            }
            _ => 0xff,
        }
    }

    fn io_write(&mut self, offset: u16, value: u8) {
        match offset {
            0x0000..=0x03ff => self.vdc.write(offset, value),
            0x0400..=0x07ff => self.vce.write(offset, value),
            0x0800..=0x0bff => {
                self.io_latch = value;
                self.sound_now().write(offset, value);
            }
            0x0c00..=0x0fff => {
                self.io_latch = value;
                if offset & 1 == 0 {
                    self.timer_reload = value & 0x7f;
                } else {
                    let on = value & 1 != 0;
                    if on && !self.timer_on {
                        self.timer_counter = self.timer_reload;
                        self.timer_left = TIMER_CLOCKS;
                    }
                    self.timer_on = on;
                }
            }
            0x1000..=0x13ff => {
                self.io_latch = value;
                self.write_pad_lines(value);
            }
            0x1400..=0x17ff => {
                self.io_latch = value;
                match offset & 3 {
                    2 => self.irq_mask = value & 7,
                    3 => self.timer_fired = false,
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn irq_status(&self) -> u8 {
        (u8::from(self.vdc.irq()) << 1) | (u8::from(self.timer_fired) << 2)
    }
}

impl Bus for Hardware {
    #[inline]
    fn read(&mut self, addr: u32) -> u8 {
        self.tick(self.speed);
        match addr >> 13 {
            0x00..=0x7f => self.cart.read(addr),
            0xf8..=0xfb => self.ram[(addr & 0x1fff) as usize],
            0xff => {
                let offset = (addr & 0x1fff) as u16;
                // The VDC and VCE hold the processor for a cycle when it runs fast.
                if offset < 0x0800 && self.speed == 3 {
                    self.tick(3);
                }
                self.io_read(offset)
            }
            _ => 0xff,
        }
    }

    #[inline]
    fn write(&mut self, addr: u32, value: u8) {
        self.tick(self.speed);
        match addr >> 13 {
            0x00..=0x7f => self.cart.write(addr, value),
            0xf8..=0xfb => self.ram[(addr & 0x1fff) as usize] = value,
            0xff => {
                let offset = (addr & 0x1fff) as u16;
                if offset < 0x0800 && self.speed == 3 {
                    self.tick(3);
                }
                self.io_write(offset, value);
            }
            _ => {}
        }
    }

    #[inline(always)]
    fn idle(&mut self) {
        self.tick(self.speed);
    }

    #[inline(always)]
    fn interrupts(&self) -> u8 {
        self.irq_status() & !self.irq_mask & 7
    }

    fn set_high_speed(&mut self, high: bool) {
        self.speed = if high { 3 } else { 12 };
    }
}

#[derive(Clone)]
pub struct Pce {
    cpu: Cpu,
    hw: Hardware,
    frames: u64,
}

state!(Pce { cpu, hw, frames });

impl Pce {
    /// A HuCard, in the console it was made for as far as the dump can say.
    pub fn new(rom: &[u8]) -> Result<Self, Error> {
        let cart = cart::Cart::parse(rom)?;
        let region = if cart.reversed { Region::Usa } else { Region::Japan };
        Ok(Self::from_cart(cart, region))
    }

    pub fn with_region(rom: &[u8], region: Region) -> Result<Self, Error> {
        Ok(Self::from_cart(cart::Cart::parse(rom)?, region))
    }

    fn from_cart(cart: cart::Cart, region: Region) -> Self {
        let mut pce = Self { cpu: Cpu::new(), hw: Hardware::new(cart, region), frames: 0 };
        pce.cpu.reset(&mut pce.hw);
        pce.hw.clock = 0;
        pce.hw.sound_debt = 0;
        pce
    }

    pub fn reset(&mut self) {
        let region = self.hw.region;
        let cart = self.hw.cart.clone();
        self.hw = Hardware::new(cart, region);
        self.hw.cart.reset();
        self.cpu = Cpu::new();
        self.cpu.reset(&mut self.hw);
        self.hw.clock = 0;
        self.hw.sound_debt = 0;
    }

    pub fn region(&self) -> Region {
        self.hw.region
    }

    /// The picture of the last frame, as wide as the VDC draws it and with the lines it displays.
    pub fn dimensions(&self) -> (usize, usize) {
        self.hw.vdc.dimensions()
    }

    /// The VCE selects 262 or 263 lines per frame.
    pub fn frame_hz(&self) -> f64 {
        f64::from(psg::CLOCK * 6) / f64::from(LINE_CLOCKS * self.hw.vce.lines())
    }

    /// The active picture, tightly packed, in RGB565 format.
    pub fn frame(&self) -> &[u16] {
        self.hw.vdc.frame()
    }

    /// The shape of a pixel on the TV: width over height. A wider picture is the same time on the screen cut finer.
    pub fn pixel_aspect(&self) -> f64 {
        match self.hw.vce.divider() {
            4 => 8.0 / 7.0,
            3 => 6.0 / 7.0,
            _ => 4.0 / 7.0,
        }
    }

    /// Interleaved left/right signed 16-bit PCM at SAMPLE_HZ.
    pub fn audio(&self) -> &[i16] {
        self.hw.psg.audio()
    }

    fn run_cpu(&mut self, until: u32) {
        while self.hw.clock < until {
            self.cpu.step(&mut self.hw);
        }
    }

    fn run_line(&mut self, line: u32, lines: u32) {
        self.hw.vdc.start_line(&self.hw.vce);
        if self.hw.vdc.take_vblank_due() {
            let at = self.hw.vdc.vblank_time();
            self.run_cpu(at);
            self.hw.vdc.vertical_blank();
        }
        let raster_at = self.hw.vdc.raster_time();
        let sync = line == lines - 4 || line == lines - 1;
        if raster_at <= VSYNC_AT {
            self.run_cpu(raster_at);
            self.hw.vdc.compare_raster();
            self.run_cpu(VSYNC_AT);
            self.sync_edge(sync, line, lines);
        } else {
            self.run_cpu(VSYNC_AT);
            self.sync_edge(sync, line, lines);
            self.run_cpu(raster_at);
            self.hw.vdc.compare_raster();
        }
        self.run_cpu(LINE_CLOCKS);
        self.hw.clock -= LINE_CLOCKS;
        self.hw.sound_now();
    }

    fn sync_edge(&mut self, sync: bool, line: u32, lines: u32) {
        if sync {
            if line == lines - 4 {
                self.hw.vdc.vsync_start();
            } else {
                self.hw.vdc.vsync_end();
            }
        }
    }

    pub fn run_frame(&mut self, pads: [u16; PLAYERS]) {
        self.hw.pads = pads;
        self.hw.psg.begin_frame();
        let lines = self.hw.vce.lines();
        for line in 0..lines {
            self.run_line(line, lines);
        }
        self.frames = self.frames.wrapping_add(1);
    }

    /// Cartridge RAM, Populous's only.
    pub fn save_data(&self) -> Option<&[u8]> {
        self.hw.cart.has_ram().then_some(self.hw.cart.ram.as_slice())
    }

    pub fn load_save_data(&mut self, data: &[u8]) -> Result<(), Error> {
        if data.len() != self.hw.cart.ram.len() {
            return Err(Error::SaveSize);
        }
        self.hw.cart.ram.copy_from_slice(data);
        Ok(())
    }

    pub fn save_state(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(160 * 1024);
        out.extend_from_slice(b"SOLPC\x01");
        out.push(self.hw.region as u8);
        self.hw.cart.hash.save(&mut out);
        self.save(&mut out);
        out
    }

    /// Loading is transactional: corrupt or foreign states leave us intact.
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), Error> {
        let mut input = data;
        if savestate::take(&mut input, 6)? != b"SOLPC\x01" {
            return Err(Error::BadState);
        }
        if savestate::take(&mut input, 1)?[0] != self.hw.region as u8 {
            return Err(Error::BadState);
        }
        let mut hash = 0u64;
        hash.load(&mut input)?;
        if hash != self.hw.cart.hash {
            return Err(Error::OtherGame);
        }
        let mut candidate = self.clone();
        candidate.load(&mut input)?;
        if !input.is_empty()
            || candidate.hw.clock >= LINE_CLOCKS
            || !matches!(candidate.hw.speed, 3 | 12)
            || candidate.hw.timer_left > TIMER_CLOCKS
            || candidate.hw.timer_reload > 0x7f
            || candidate.hw.timer_counter > 0x7f
            || candidate.hw.irq_mask > 7
            || !candidate.hw.vdc.validate()
            || !candidate.hw.vce.validate()
            || !candidate.hw.psg.validate()
            || !candidate.hw.cart.validate()
        {
            return Err(Error::BadState);
        }
        candidate.hw.vce.refresh();
        candidate.hw.psg.begin_frame();
        *self = candidate;
        Ok(())
    }

    /// The 8 KiB of work RAM, for tools that read a program's results.
    pub fn ram(&self) -> &[u8] {
        &self.hw.ram[..]
    }

    /// The video memory, for tools.
    pub fn vram(&self) -> &[u16] {
        self.hw.vdc.vram()
    }

    pub fn debug(&self) -> String {
        let (w, h) = self.dimensions();
        format!("PC:{:04X} S:{:02X} MPR:{:02X?} frame:{} {w}x{h}", self.cpu.pc, self.cpu.s, self.cpu.mpr, self.frames)
    }
}

#[cfg(test)]
mod sst;

#[cfg(test)]
mod tests {
    use super::*;

    /// A card of `size` bytes whose reset vector is $E000, with `program` there.
    fn card(size: usize, program: &[u8]) -> Vec<u8> {
        let mut rom = vec![0xea; size];
        rom[..program.len()].copy_from_slice(program);
        rom[0x1ffe] = 0x00;
        rom[0x1fff] = 0xe0;
        rom
    }

    #[test]
    fn a_program_starts_at_the_reset_vector_on_the_slow_clock() {
        // SEI, CSH, LDA #$F8, TAM #2, LDA #$42, STA $2000, then JMP to itself.
        let program = [0x78, 0xd4, 0xa9, 0xf8, 0x53, 0x02, 0xa9, 0x42, 0x8d, 0x00, 0x20, 0x4c, 0x0b, 0xe0];
        let mut pce = Pce::new(&card(0x8000, &program)).unwrap();
        assert_eq!(pce.hw.speed, 12);
        pce.run_frame([0; PLAYERS]);
        assert_eq!(pce.hw.speed, 3);
        assert_eq!(pce.ram()[0], 0x42);
    }

    #[test]
    fn a_frame_is_262_lines_of_1365_clocks() {
        let mut pce = Pce::new(&card(0x8000, &[0x4c, 0x00, 0xe0])).unwrap();
        pce.run_frame([0; PLAYERS]);
        // Everything spent in a frame comes to the PSG's clock: 262 x 1365 / 6, as 48 kHz samples.
        let samples = pce.audio().len() / 2;
        assert!((798..=801).contains(&samples), "{samples} samples in a frame");
    }

    #[test]
    fn the_pad_is_two_nibbles_active_low() {
        let mut hw = Hardware::new(cart::Cart::parse(&card(0x8000, &[])).unwrap(), Region::Japan);
        hw.pads[0] = UP | RUN;
        hw.write_pad_lines(3);
        hw.write_pad_lines(1);
        assert_eq!(hw.read_pad(), !1 & 0x0f);
        hw.write_pad_lines(0);
        assert_eq!(hw.read_pad(), !8 & 0x0f);
        hw.write_pad_lines(3);
        assert_eq!(hw.read_pad(), 0, "CLR high pulls all the lines low");
    }

    #[test]
    fn the_multitap_steps_through_its_ports() {
        let mut hw = Hardware::new(cart::Cart::parse(&card(0x8000, &[])).unwrap(), Region::Japan);
        hw.pads = [UP, RIGHT, DOWN, LEFT, UP | LEFT];
        // A scan: SEL high, a CLR pulse, then SEL toggled for each port.
        hw.write_pad_lines(1);
        hw.write_pad_lines(3);
        hw.write_pad_lines(1);
        for n in 0..5 {
            assert_eq!(!hw.read_pad() & 0x0f, hw.pads[n] as u8 & 0x0f);
            hw.write_pad_lines(0);
            hw.write_pad_lines(1);
        }
        assert_eq!(hw.read_pad(), 0, "past the fifth port there is nothing");
    }

    #[test]
    fn the_country_bit_is_set_on_a_japanese_console() {
        let cart = cart::Cart::parse(&card(0x8000, &[])).unwrap();
        assert_eq!(Hardware::new(cart.clone(), Region::Japan).io_port() & 0x40, 0x40);
        assert_eq!(Hardware::new(cart, Region::Usa).io_port() & 0x40, 0);
    }

    #[test]
    fn the_timer_counts_and_interrupts() {
        let mut hw = Hardware::new(cart::Cart::parse(&card(0x8000, &[])).unwrap(), Region::Japan);
        hw.speed = 3;
        hw.io_write(0x0c00, 2);
        hw.io_write(0x0c01, 1);
        assert_eq!(hw.timer_counter, 2);
        for _ in 0..(3 * TIMER_CLOCKS / 3) {
            hw.tick(3);
        }
        assert_eq!(hw.interrupts() & 4, 4);
        hw.io_write(0x1403, 0);
        assert_eq!(hw.interrupts() & 4, 0);
        hw.io_write(0x0c00, 5);
        assert_eq!(hw.timer_reload, 5);
    }

    #[test]
    fn the_irq_mask_turns_an_interrupt_off() {
        let mut hw = Hardware::new(cart::Cart::parse(&card(0x8000, &[])).unwrap(), Region::Japan);
        hw.timer_fired = true;
        assert_eq!(hw.interrupts(), 4);
        hw.io_write(0x1402, 4);
        assert_eq!(hw.interrupts(), 0);
        assert_eq!(hw.irq_status(), 4, "the status register still shows it");
    }

    #[test]
    fn the_vdc_and_vce_cost_a_cycle_at_high_speed() {
        let mut hw = Hardware::new(cart::Cart::parse(&card(0x8000, &[])).unwrap(), Region::Japan);
        let vdc = 0x1f_e000;
        hw.read(vdc);
        assert_eq!(hw.clock, 12, "no wait on the slow clock");
        hw.clock = 0;
        hw.set_high_speed(true);
        hw.read(vdc);
        assert_eq!(hw.clock, 6);
        hw.clock = 0;
        hw.read(0x1f_0000);
        assert_eq!(hw.clock, 3, "memory has no wait");
    }

    #[test]
    fn a_save_state_returns_the_machine_exactly() {
        let program = [0xd4, 0xe8, 0x8a, 0x8d, 0x00, 0x20, 0x4c, 0x01, 0xe0];
        let mut pce = Pce::new(&card(0x8000, &program)).unwrap();
        pce.cpu.mpr[1] = 0xf8;
        for _ in 0..5 {
            pce.run_frame([0; PLAYERS]);
        }
        let state = pce.save_state();
        let mut later = pce.clone();
        for _ in 0..3 {
            later.run_frame([0; PLAYERS]);
        }
        assert_ne!(later.cpu, pce.cpu);
        later.load_state(&state).unwrap();
        assert_eq!(later.save_state(), state);
        assert_eq!(later.cpu, pce.cpu);
        assert_eq!(later.load_state(&state[..state.len() - 1]), Err(Error::BadState));
        let mut bad = state.clone();
        bad[0] = 0;
        assert_eq!(later.load_state(&bad), Err(Error::BadState));
        let other = Pce::new(&card(0x4000, &program)).unwrap();
        assert_eq!(later.load_state(&other.save_state()), Err(Error::OtherGame));
    }

    #[test]
    fn a_reset_goes_back_to_the_start() {
        let program = [0xd4, 0x4c, 0x01, 0xe0];
        let mut pce = Pce::new(&card(0x8000, &program)).unwrap();
        pce.run_frame([0; PLAYERS]);
        assert_eq!(pce.hw.speed, 3);
        pce.reset();
        assert_eq!(pce.hw.speed, 12);
        assert_eq!(pce.cpu.pc, 0xe000);
        assert_eq!(pce.hw.clock, 0);
    }
}
