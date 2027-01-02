//! PC Engine (TurboGrafx-16), CD-ROM² and SuperGrafx. A host supplies a HuCard or CD data track and pads,
//! then takes RGB565 frames, interleaved stereo PCM and portable Quick Resume states.
//!
//! One HuC6280 (a 65C02 with an MMU, a timer, a PSG and an I/O port) at 1.79 or 7.16 MHz, 8 KiB of RAM, a HuC6270
//! video controller with 64 KiB of video memory, and a HuC6260 colour encoder. A HuCard needs no BIOS: it starts from
//! its own reset vector. SuperGrafx has 32 KiB of work RAM and a second HuC6270 behind a HuC6202 priority controller.
//!
//! All the chips hang off one clock, the 21.47727 MHz master. A line is 1365 of its ticks and a frame 262 or 263
//! lines. The processor is the master clock over 3, or over 12 after a reset until the game calls CSH.
pub mod cpu;

mod cart;
mod cd;
mod psg;
mod vce;
mod vdc;
mod vpc;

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
            Self::OtherGame => f.write_str("save state belongs to another game"),
            Self::SaveSize => f.write_str("save RAM size does not match the game"),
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
struct SuperGrafx {
    second: vdc::Vdc,
    vpc: vpc::Vpc,
}

state!(SuperGrafx { second, vpc });

#[derive(Clone)]
struct Board {
    ram: Box<[u8]>,
    sgx: Option<Box<SuperGrafx>>,
    cd: Option<Box<cd::Drive>>,
}

impl Board {
    fn new(supergrafx: bool) -> Self {
        Self {
            ram: vec![0; if supergrafx { 0x8000 } else { 0x2000 }].into_boxed_slice(),
            sgx: supergrafx.then(|| Box::new(SuperGrafx { second: vdc::Vdc::secondary(), vpc: vpc::Vpc::new() })),
            cd: None,
        }
    }

    fn ram_index(&self, addr: u32) -> usize {
        addr as usize & (self.ram.len() - 1)
    }

    fn magic(&self) -> &'static [u8; 6] {
        if self.cd.is_some() {
            b"SOLCD\x01"
        } else if self.sgx.is_some() {
            b"SOLSG\x01"
        } else {
            b"SOLPC\x01"
        }
    }
}

// The header selects the layout. PC Engine saves keep their original 8 KiB
// in this position, with no length or presence tag added.
impl State for Board {
    fn save(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.ram);
        if let Some(sgx) = &self.sgx {
            sgx.save(out);
        }
        if let Some(cd) = &self.cd {
            cd.save(out);
        }
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        let size = self.ram.len();
        self.ram.copy_from_slice(savestate::take(input, size)?);
        if let Some(sgx) = &mut self.sgx {
            sgx.load(input)?;
        }
        if let Some(cd) = &mut self.cd {
            cd.load(input)?;
        }
        Ok(())
    }
}

#[derive(Clone)]
struct Hardware {
    cart: cart::Cart,
    board: Board,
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
    cart, board, vdc, vce, psg, io_latch, timer_reload, timer_counter, timer_on, timer_left, timer_fired, irq_mask,
    pad_lines, pad_port, clock, sound_debt, speed
});

impl Hardware {
    fn new(cart: cart::Cart, region: Region) -> Self {
        Self::on_board(cart, region, Board::new(false))
    }

    fn on_board(cart: cart::Cart, region: Region, board: Board) -> Self {
        Self {
            cart,
            board,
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
        self.vdc.tick_dma(clocks);
        if let Some(previous) = self.board.cd.as_mut().and_then(|cd| cd.tick(clocks)) {
            self.mix_until_now(previous);
        }
        if let Some(sgx) = &mut self.board.sgx {
            sgx.second.tick_dma(clocks);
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
        self.mix_until_now(self.board.cd.as_ref().map_or(0, |cd| cd.sample()));
        &mut self.psg
    }

    fn mix_until_now(&mut self, mono: i32) {
        let clocks = self.sound_debt / 6;
        self.sound_debt -= clocks * 6;
        if clocks != 0 {
            self.psg.advance_with_input(clocks, mono);
        }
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
        let unit = if self.board.cd.is_some() { 0x30 } else { 0xb0 };
        unit | if self.region == Region::Japan { 0x40 } else { 0 } | self.read_pad()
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
            0x0000..=0x03ff => match &mut self.board.sgx {
                None => self.vdc.read(offset),
                Some(sgx) => match offset & 31 {
                    0..=7 => self.vdc.read(offset),
                    port @ 8..=15 => sgx.vpc.read(port),
                    16..=23 => sgx.second.read(offset),
                    _ => 0xff,
                },
            },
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
            0x1800..=0x18ff => self.board.cd.as_mut().map_or(0xff, |cd| cd.read(offset)),
            _ => 0xff,
        }
    }

    fn io_write(&mut self, offset: u16, value: u8) {
        match offset {
            0x0000..=0x03ff => match &mut self.board.sgx {
                None => self.vdc.write(offset, value),
                Some(sgx) => match offset & 31 {
                    0..=7 => self.vdc.write(offset, value),
                    port @ 8..=15 => sgx.vpc.write(port, value),
                    16..=23 => sgx.second.write(offset, value),
                    _ => {}
                },
            },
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
            0x1800..=0x18ff if self.board.cd.is_some() => {
                self.sound_now();
                self.board.cd.as_mut().unwrap().write(offset, value);
            }
            _ => {}
        }
    }

    fn irq_status(&self) -> u8 {
        let video = self.vdc.irq() || self.board.sgx.as_ref().is_some_and(|sgx| sgx.second.irq());
        let cd = self.board.cd.as_ref().is_some_and(|cd| cd.irq());
        u8::from(cd) | (u8::from(video) << 1) | (u8::from(self.timer_fired) << 2)
    }
}

impl Bus for Hardware {
    #[inline]
    fn read(&mut self, addr: u32) -> u8 {
        self.tick(self.speed);
        match addr >> 13 {
            0x68..=0x87 | 0xf7 if self.board.cd.is_some() => self.board.cd.as_ref().unwrap().read_ram(addr),
            0x00..=0x7f => self.cart.read(addr),
            0xf8..=0xfb => self.board.ram[self.board.ram_index(addr)],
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
            0x68..=0x87 | 0xf7 if self.board.cd.is_some() => self.board.cd.as_mut().unwrap().write_ram(addr, value),
            0x00..=0x7f => self.cart.write(addr, value),
            0xf8..=0xfb => {
                let i = self.board.ram_index(addr);
                self.board.ram[i] = value;
            }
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

    fn write_vdc(&mut self, addr: u32, value: u8) {
        let second = self.board.sgx.as_ref().is_some_and(|sgx| sgx.vpc.st_second);
        self.write(if second { addr | 0x10 } else { addr }, value);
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
        Ok(Self::with_hardware(Hardware::new(cart, region)))
    }

    /// A HuCard in a Japanese SuperGrafx. The host chooses the machine
    /// explicitly since some cards can run on both models.
    pub fn new_sgx(rom: &[u8]) -> Result<Self, Error> {
        Ok(Self::with_hardware(Hardware::on_board(cart::Cart::parse(rom)?, Region::Japan, Board::new(true))))
    }

    /// A single MODE1/2048 data track. The original boot code in this core
    /// supports homebrew using the IPL header and direct CD register access.
    pub fn new_cd(image: &[u8]) -> Result<Self, String> {
        Self::with_cd_track(image.to_vec())
    }

    /// Share the immutable host buffer or file mapping with every restored drive.
    pub fn with_cd_track(image: impl std::ops::Deref<Target = [u8]> + Send + Sync + 'static) -> Result<Self, String> {
        let cart = cd::boot_card(&image)?;
        let drive = cd::Drive::new(std::sync::Arc::new(image));
        let board = Board { cd: Some(Box::new(drive)), ..Board::new(false) };
        Ok(Self::with_hardware(Hardware::on_board(cart, Region::Japan, board)))
    }

    pub fn with_region(rom: &[u8], region: Region) -> Result<Self, Error> {
        Ok(Self::with_hardware(Hardware::new(cart::Cart::parse(rom)?, region)))
    }

    fn with_hardware(hw: Hardware) -> Self {
        let mut pce = Self { cpu: Cpu::new(), hw, frames: 0 };
        pce.cpu.reset(&mut pce.hw);
        pce.hw.clock = 0;
        pce.hw.sound_debt = 0;
        pce
    }

    pub fn reset(&mut self) {
        let region = self.hw.region;
        let mut cart = self.hw.cart.clone();
        cart.reset();
        let mut board = Board::new(self.hw.board.sgx.is_some());
        board.cd = self.hw.board.cd.as_ref().map(|cd| Box::new(cd.reset()));
        *self = Self::with_hardware(Hardware::on_board(cart, region, board));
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
        let blank_b = if let Some(sgx) = &mut self.hw.board.sgx {
            self.hw.vdc.start_pair(&mut sgx.second, &sgx.vpc, &self.hw.vce);
            sgx.second.take_vblank_due()
        } else {
            self.hw.vdc.start_line(&self.hw.vce);
            false
        };
        // Both VDCs use the same dot clock but count active lines independently.
        let blank_a = self.hw.vdc.take_vblank_due();
        if blank_a || blank_b {
            let at = self.hw.vdc.vblank_time();
            self.run_cpu(at);
            if blank_a {
                self.hw.vdc.vertical_blank();
            }
            if blank_b {
                self.hw.board.sgx.as_mut().unwrap().second.vertical_blank();
            }
        }
        // Different display widths can place either raster IRQ before or
        // after sync. Equal deadlines must be seen together by the CPU.
        #[derive(PartialEq, Eq, PartialOrd, Ord)]
        enum Event {
            RasterA,
            RasterB,
            Sync,
        }
        let a = self.hw.vdc.raster_time();
        let b = self.hw.board.sgx.as_ref().map_or(u32::MAX, |sgx| sgx.second.raster_time());
        let mut events = [(a, Event::RasterA), (b, Event::RasterB), (VSYNC_AT, Event::Sync)];
        events.sort_unstable();
        for (at, kind) in events {
            if at == u32::MAX {
                break;
            }
            self.run_cpu(at);
            match kind {
                Event::RasterA => self.hw.vdc.compare_raster(),
                Event::RasterB => self.hw.board.sgx.as_mut().unwrap().second.compare_raster(),
                Event::Sync => self.sync_edge(line, lines),
            }
        }
        self.run_cpu(LINE_CLOCKS);
        self.hw.clock -= LINE_CLOCKS;
        self.hw.sound_now();
    }

    fn sync_edge(&mut self, line: u32, lines: u32) {
        if line == lines - 4 || line == lines - 1 {
            let edge = |vdc: &mut vdc::Vdc| {
                if line == lines - 4 {
                    vdc.vsync_start();
                } else {
                    vdc.vsync_end();
                }
            };
            edge(&mut self.hw.vdc);
            if let Some(sgx) = &mut self.hw.board.sgx {
                edge(&mut sgx.second);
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

    /// Battery RAM on a Populous card or the CD unit.
    pub fn save_data(&self) -> Option<&[u8]> {
        if let Some(cd) = &self.hw.board.cd {
            return Some(&cd.backup);
        }
        self.hw.cart.has_ram().then_some(self.hw.cart.ram.as_slice())
    }

    pub fn load_save_data(&mut self, data: &[u8]) -> Result<(), Error> {
        let ram: &mut [u8] = match &mut self.hw.board.cd {
            Some(cd) => &mut cd.backup,
            None => &mut self.hw.cart.ram,
        };
        if data.len() != ram.len() {
            return Err(Error::SaveSize);
        }
        ram.copy_from_slice(data);
        Ok(())
    }

    pub fn save_state(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(match &self.hw.board {
            Board { cd: Some(_), .. } => 416 * 1024,
            Board { sgx: Some(_), .. } => 200 * 1024,
            _ => 160 * 1024,
        });
        out.extend_from_slice(self.hw.board.magic());
        out.push(self.hw.region as u8);
        self.hw.cart.hash.save(&mut out);
        self.save(&mut out);
        out
    }

    /// Loading is transactional: corrupt or foreign states leave us intact.
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), Error> {
        let mut input = data;
        if savestate::take(&mut input, 6)? != self.hw.board.magic() {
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
            || candidate.hw.sound_debt >= LINE_CLOCKS
            || !matches!(candidate.hw.speed, 3 | 12)
            || candidate.hw.timer_left > TIMER_CLOCKS
            || candidate.hw.timer_reload > 0x7f
            || candidate.hw.timer_counter > 0x7f
            || candidate.hw.irq_mask > 7
            || !candidate.hw.vdc.validate()
            || candidate.hw.board.sgx.as_ref().is_some_and(|sgx| !sgx.vpc.validate() || !sgx.second.validate())
            || candidate.hw.board.cd.as_ref().is_some_and(|cd| !cd.validate())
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

    /// Work RAM, 8 KiB on PC Engine or 32 KiB on SuperGrafx.
    pub fn ram(&self) -> &[u8] {
        &self.hw.board.ram
    }

    /// The video memory, for tools.
    pub fn vram(&self) -> &[u16] {
        self.hw.vdc.vram()
    }

    /// The second VDC's video memory is present only on SuperGrafx.
    pub fn vram_b(&self) -> Option<&[u16]> {
        self.hw.board.sgx.as_ref().map(|sgx| sgx.second.vram())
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

    fn video_register(hw: &mut Hardware, port: u16, register: u8, value: u16) {
        hw.io_write(port, register);
        hw.io_write(port + 2, value as u8);
        hw.io_write(port + 3, (value >> 8) as u8);
    }

    #[test]
    fn supergrafx_resumes_two_dmas_and_acknowledges_irq1_one_vdc_at_a_time() {
        let rom = card(0x2000, &[0x80, 0xfe]);
        let mut sgx = Pce::new_sgx(&rom).unwrap();
        for (port, data) in [(0, 0x4321), (16, 0xabcd)] {
            for (reg, value) in [(0, 5), (2, data), (15, 2), (16, 5), (17, 6), (18, 0)] {
                video_register(&mut sgx.hw, port, reg, value);
            }
        }
        sgx.hw.tick(8);
        assert_eq!(sgx.hw.io_read(0x20), 0x40); // busy
        assert_eq!(sgx.hw.io_read(0x30), 0x40);
        assert_eq!(sgx.hw.interrupts(), 0);
        let mut restored = Pce::new_sgx(&rom).unwrap();
        restored.load_state(&sgx.save_state()).unwrap();
        restored.hw.tick(8);
        assert_eq!(restored.vram()[6], 0x4321);
        assert_eq!(restored.vram_b().unwrap()[6], 0xabcd);
        assert_eq!(restored.hw.interrupts(), 2);
        assert_eq!(restored.hw.io_read(0), 0x10); // acknowledge A
        assert_eq!(restored.hw.interrupts(), 2);
        restored.hw.io_write(0x1402, 2);
        assert_eq!(restored.hw.interrupts(), 0);
        assert_eq!(restored.hw.irq_status(), 2);
        restored.hw.io_write(0x1402, 0);
        assert_eq!(restored.hw.interrupts(), 2);
        assert_eq!(restored.hw.io_read(16), 0x10); // acknowledge B
        assert_eq!(restored.hw.interrupts(), 0);
    }

    #[test]
    fn hidden_second_vdc_still_compares_the_raster_and_enters_blank() {
        let mut sgx = Pce::new_sgx(&card(0x2000, &[0x80, 0xfe])).unwrap();
        video_register(&mut sgx.hw, 16, 5, 0x0c);
        video_register(&mut sgx.hw, 16, 6, 0x41);
        sgx.run_frame([0; PLAYERS]);
        assert_eq!(sgx.hw.io_read(0), 0);
        assert_eq!(sgx.hw.interrupts(), 2);
        assert_eq!(sgx.hw.io_read(0x3f8), 0xff);
        assert_eq!(sgx.hw.io_read(0x3f0), 0x24);
        assert_eq!(sgx.hw.interrupts(), 0);
    }

    #[test]
    fn an_inconsistent_dma_on_the_second_vdc_is_rejected_transactionally() {
        let mut sgx = Pce::new_sgx(&card(0x2000, &[0x80, 0xfe])).unwrap();
        let original = sgx.save_state();
        let mut invalid = sgx.clone();
        invalid.hw.board.sgx.as_mut().unwrap().second.dma_left = 123;
        assert_eq!(sgx.load_state(&invalid.save_state()), Err(Error::BadState));
        assert!(sgx.save_state() == original);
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
