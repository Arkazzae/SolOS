//! Super Nintendo core for Sol OS, without host I/O: 65C816, LoROM/HiROM/ExHiROM,
//! DMA/HDMA, pads and a scanline PPU (modes 0..7, up to 512x478).
//! S-SMP runs its own SPC700, IPL and timers; S-DSP generates stereo sound.
//! Cartridge chips include S-DD1, SA-1, Super FX, Cx4 and DSP-n (with firmware). Raster/DSP pipeline accuracy,
//! shared-bus contention and other enhancement chips are pending.

mod apu;
mod bus;
mod cart;
mod cx4;
mod cpu;
mod dsp;
mod dsp1;
mod dsp2;
mod gsu;
mod ppu;
mod sa1;
mod sdd1;
mod spc;
mod upd7725;
mod video;
mod wait;

pub use cart::{CartridgeInfo, Error, Mapper, Region};
pub use cpu::Registers;
pub use dsp::SAMPLE_HZ;
pub use ppu::{HEIGHT, WIDTH};
pub use ppu::{MAX_HEIGHT, MAX_WIDTH};
use savestate::{State, state, take};

// Hardware JOY1/JOY2 bit positions, also used by run_frame.
pub const B: u16 = 0x8000;
pub const Y: u16 = 0x4000;
pub const SELECT: u16 = 0x2000;
pub const START: u16 = 0x1000;
pub const UP: u16 = 0x0800;
pub const DOWN: u16 = 0x0400;
pub const LEFT: u16 = 0x0200;
pub const RIGHT: u16 = 0x0100;
pub const A: u16 = 0x0080;
pub const X: u16 = 0x0040;
pub const L: u16 = 0x0020;
pub const R: u16 = 0x0010;

/// Plays an SPC file on this core's sound CPU and DSP: `pairs` stereo
/// samples at SAMPLE_HZ, loaded as snes_spc loads one (apu::Apu::from_spc).
/// For comparisons with other players; None for a file that is not one.
pub fn render_spc(file: &[u8], pairs: usize) -> Option<Vec<i16>> {
    render_spc_with_writes(file, pairs, false).map(|(samples, _)| samples)
}

/// render_spc, with (when `log`) the sound CPU's writes as they happened: 8
/// bytes each, the APU clock since the load (32 bits, little-endian), 0 for a
/// DSP register or 1 for a RAM byte, the address (16 bits) and the value. For
/// replaying them into another emulator's DSP and comparing sample for sample.
pub fn render_spc_with_writes(file: &[u8], pairs: usize, log: bool) -> Option<(Vec<i16>, Vec<u8>)> {
    let mut apu = apu::Apu::from_spc(file)?;
    if log {
        apu.bus.writes = Some(Vec::new());
    }
    let mut out = Vec::with_capacity(pairs * 2);
    while out.len() < pairs * 2 {
        apu.bus.dsp.samples.clear();
        let clock = apu.bus.clocks + 32 * 64;
        apu.run_until(clock);
        out.extend_from_slice(&apu.bus.dsp.samples);
    }
    out.truncate(pairs * 2);
    let end = (pairs * 32) as u32;
    let writes = apu.bus.writes.take().unwrap_or_default();
    let writes = writes.into_iter().filter(|r| u32::from_le_bytes([r[0], r[1], r[2], r[3]]) <= end).flatten().collect();
    Some((out, writes))
}

pub struct Snes {
    cpu: cpu::Cpu,
    bus: bus::Bus,
    /// Not saved: found again as the CPU runs.
    wait: wait::Wait,
}

/// A copy draws on the machine's own thread; the drawing so far is waited
/// for first, so the copy has the whole canvas and STAT77.
impl Clone for Snes {
    fn clone(&self) -> Self {
        let flags = self.bus.video.0.as_ref().map(|video| video.sprite_flags());
        let mut bus = self.bus.clone();
        if let Some(flags) = flags {
            bus.ppu.set_sprite_flags(flags);
        }
        Self { cpu: self.cpu.clone(), bus, wait: self.wait }
    }
}

state!(Snes { cpu, bus });
const STATE_MAGIC: &[u8] = b"SOLSNES";
// v8 includes the in-flight DMA engine and its B-bus pattern position; v9
// the DSP's 32 steps (its step, BRR rings and the values passed between steps).
const STATE_VERSION: u8 = 9;

impl Snes {
    pub fn new(rom: &[u8]) -> Result<Self, Error> {
        Self::with_firmware(rom, None)
    }

    /// As `new`, for a cartridge with a DSP-n: `Error::MissingFirmware` from
    /// `new` names the µPD77C25 image (8 KiB, `dsp1b.rom` and the like) to
    /// give here. Other cartridges ignore it.
    pub fn with_firmware(rom: &[u8], firmware: Option<&[u8]>) -> Result<Self, Error> {
        let cart = cart::Cart::parse_with(rom, firmware)?;
        let mut snes = Self {
            cpu: cpu::Cpu::new(),
            bus: bus::Bus::new(cart),
            wait: wait::Wait::new(),
        };
        snes.cpu.r.pc = u16::from(snes.bus.peek(0xfffc)) | u16::from(snes.bus.peek(0xfffd)) << 8;
        // The PPU draws on two other cores; set_ppu_threads(0) keeps it here.
        snes.set_ppu_threads(2);
        Ok(snes)
    }

    /// One instruction, MVN/MVP byte, or DMA setup/data phase. WAI/STP
    /// advance the PPU. A masked IRQ wakes WAI without entering its handler.
    pub fn step(&mut self) {
        self.steps::<false>();
    }

    /// `step`, or with BATCH a DMA channel's bytes until one would meet an
    /// event: the machine does nothing else between them.
    #[inline]
    fn steps<const BATCH: bool>(&mut self) {
        // A DMA step samples no IRQ, so a chip runs only at the next check.
        if self.bus.step_dmas::<BATCH>() {
            return;
        }
        self.bus.cart.sync_irq(self.bus.clocks);
        if !self.cpu.stopped {
            if self.bus.nmi_pending {
                self.bus.nmi_pending = false;
                self.cpu
                    .interrupt(&mut self.bus, if self.cpu.r.e { 0xfffa } else { 0xffea });
                return;
            }
            if self.bus.irq || self.bus.cart.irq() {
                self.cpu.waiting = false;
                if self.cpu.r.p & cpu::I == 0 {
                    self.cpu
                        .interrupt(&mut self.bus, if self.cpu.r.e { 0xfffe } else { 0xffee });
                    return;
                }
            }
        }
        let skip = self.wait.before_step(&self.cpu, &self.bus);
        if skip != 0 {
            self.bus.pass(skip);
        }
        self.cpu.step(&mut self.bus);
    }

    /// Run to the next frame boundary with two standard controllers held.
    /// The initial frame starts at scanline zero; later calls preserve
    /// instruction overshoot instead of accumulating timing drift.
    pub fn run_frame(&mut self, buttons: [u16; 2]) {
        self.run_frame_players([buttons[0], buttons[1], 0, 0, 0]);
    }

    /// Plugs a Super Multitap into port 2, or takes it out: pads 2 to 5 on
    /// its sockets (bus::Multitap).
    pub fn set_multitap(&mut self, plugged: bool) {
        self.bus.tap.plugged = plugged;
    }

    /// Plugs a Super NES Mouse into port 1 (0) or 2 (1) in place of that
    /// port's pad, or takes it out (bus::Mouse). Mario Paint wants port 1.
    pub fn set_mouse(&mut self, port: Option<usize>) {
        assert!(port.is_none_or(|p| p < 2), "a mouse goes in port 1 or 2");
        self.bus.mouse.port = port.map(|p| p as u8);
    }

    /// Moves the mouse by (dx, dy), right and down positive, and sets its
    /// buttons; the motion adds up until the game reads it.
    pub fn move_mouse(&mut self, dx: i32, dy: i32, left: bool, right: bool) {
        let mouse = &mut self.bus.mouse;
        mouse.x = mouse.x.saturating_add(dx);
        mouse.y = mouse.y.saturating_add(dy);
        (mouse.left, mouse.right) = (left, right);
    }

    /// As run_frame, with five players: the first on port 1, the rest on the
    /// multitap in port 2 while it is plugged in (else only the second plays).
    pub fn run_frame_players(&mut self, buttons: [u16; 5]) {
        self.bus.apu.bus.dsp.samples.clear();
        let buttons = buttons.map(|v| v & 0xfff0);
        self.bus.buttons = [buttons[0], buttons[1]];
        self.bus.tap.buttons = [buttons[2], buttons[3], buttons[4]];
        let frame = self.bus.frames;
        while self.bus.frames == frame {
            self.steps::<true>();
        }
        self.bus.sync_apu();
        self.bus.cart.sync(self.bus.clocks);
        if let Some(video) = &self.bus.video.0 {
            self.bus.ppu.set_sprite_flags(video.sprite_flags());
        }
    }

    /// Draws the PPU's lines on `count` threads of their own (other cores),
    /// taking turns line by line, or with 0 on the machine's; the result is
    /// the same either way.
    pub fn set_ppu_threads(&mut self, count: usize) {
        if let Some(video) = &self.bus.video.0 {
            video.sync();
            self.bus.ppu.set_sprite_flags(video.sprite_flags());
        }
        self.bus.video.0 = None;
        self.bus.video.0 = video::Video::start(&self.bus.ppu, count);
    }

    /// Packed RGB555, red in bits 0..4, with width()*height() pixels.
    /// Hires rows use 512 pixels; interlaced fields are woven. Brightness,
    /// windows and color math have already been applied.
    pub fn frame(&self) -> &[u16] {
        &self.bus.ppu.picture
    }
    pub fn width(&self) -> usize {
        self.bus.ppu.output_width
    }
    pub fn height(&self) -> usize {
        self.bus.ppu.output_height
    }
    /// Stereo signed PCM, interleaved L,R at 32000 Hz, since the start of
    /// the last run_frame call. The independent APU clock determines the
    /// sample count, so hosts must not assume a fixed count per video frame.
    pub fn audio(&self) -> &[i16] {
        &self.bus.apu.bus.dsp.samples
    }
    pub fn registers(&self) -> Registers {
        self.cpu.r
    }
    pub fn cartridge(&self) -> &CartridgeInfo {
        &self.bus.cart.info
    }
    pub fn clocks(&self) -> u64 {
        self.bus.clocks
    }
    pub fn stopped(&self) -> bool {
        self.cpu.stopped
    }

    /// The sound CPU's state as an SPC file, for comparing the DSP with
    /// other players (run-snes --spc).
    pub fn spc_snapshot(&mut self) -> Vec<u8> {
        self.bus.sync_apu();
        self.bus.apu.spc_file()
    }

    /// Read RAM or ROM without advancing time or changing register latches.
    pub fn peek(&self, addr: u32) -> u8 {
        self.bus.peek(addr)
    }

    pub fn save_data(&self) -> Option<&[u8]> {
        if self.bus.cart.info.battery {
            Some(&self.bus.cart.ram)
        } else {
            None
        }
    }

    /// Strict size checking prevents a save from being partially applied.
    pub fn load_save_data(&mut self, data: &[u8]) -> Result<(), Error> {
        if data.len() != self.bus.cart.ram.len() {
            return Err(Error::BadSave);
        }
        self.bus.cart.ram.copy_from_slice(data);
        Ok(())
    }

    /// Whole-machine snapshot tied to this ROM and format version. ROM
    /// bytes and compact output buffers are omitted. The interlace canvas
    /// is retained because the other field is needed to resume the image.
    pub fn save_state(&self) -> Vec<u8> {
        if self.bus.video.0.is_some() {
            // The canvas and STAT77 as drawn so far.
            return self.clone().save_state();
        }
        let mut out = STATE_MAGIC.to_vec();
        out.push(STATE_VERSION);
        self.bus.cart.hash.save(&mut out);
        self.save(&mut out);
        // The multitap and the mouse last: a state from before them has none.
        self.bus.tap.save(&mut out);
        self.bus.mouse.save(&mut out);
        out
    }

    pub fn load_state(&mut self, data: &[u8]) -> Result<(), Error> {
        let mut input = data;
        if take(&mut input, STATE_MAGIC.len())? != STATE_MAGIC
            || take(&mut input, 1)?[0] != STATE_VERSION
        {
            return Err(Error::BadState);
        }
        let mut hash = 0u64;
        hash.load(&mut input)?;
        if hash != self.bus.cart.hash {
            return Err(Error::OtherGame);
        }
        let mut next = self.clone();
        next.load(&mut input)?;
        next.bus.tap = self.bus.tap.emptied();
        if !input.is_empty() {
            next.bus.tap.load(&mut input)?;
        }
        next.bus.mouse = self.bus.mouse.emptied();
        if !input.is_empty() {
            next.bus.mouse.load(&mut input)?;
        }
        if !input.is_empty() || !next.bus.valid_state() || !next.cpu.valid_state() {
            return Err(Error::BadState);
        }
        next.bus.apu.bus.dsp.samples.clear();
        next.bus.ppu.rebuild_picture();
        next.bus.schedule_event();
        next.bus.video = std::mem::take(&mut self.bus.video);
        next.wait = wait::Wait::new();
        if let Some(video) = &next.bus.video.0 {
            video.replace(&next.bus.ppu);
        }
        *self = next;
        Ok(())
    }
}
