//! The Dreamcast's address map and its devices, as the SH-4 sees them: a [`Bus`] over the main RAM, the
//! PowerVR2's video RAM, the sound RAM, the system registers and the CPU's own peripherals.
//!
//! Addresses are the CPU's virtual ones. With the MMU off, P0-P3 and the physical map are the same 29 bits
//! (P1 cached, P2 not; the caches are not modelled). The registers of devices not modelled yet are plain
//! memory that reads back what was written, and every such access is counted in [`Machine::unmodeled`], which
//! is how a game shows what it needs next.

use crate::aica::{Aica, SAMPLE_CYCLES};
use crate::bios::Bios;
use crate::cpu::{Bus, Fault};
use crate::disc::Disc;
use crate::holly::{Holly, YUV_BASE, YUV_CTRL};
use crate::maple::{Pad, SB_MDST, SB_MDTSEL, Vmu};
use crate::onchip::{Hit, OnChip, extract, merge};
use crate::pvr::{Picture, Pvr};
use crate::ta::Ta;
use std::collections::{BTreeMap, HashMap};

mod yuv;

pub const RAM_SIZE: usize = 16 << 20;
pub const VRAM_SIZE: usize = 8 << 20;
pub const ARAM_SIZE: usize = 2 << 20;
pub const FLASH_SIZE: usize = 128 << 10;
pub const ROM_SIZE: usize = 2 << 20;

/// Seconds from 1950-01-01 to 2000-01-01, the clock of a console nobody set.
const RTC_DEFAULT: u32 = 1_577_836_800;

/// How often a register nothing models was read and written, and the last value written.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Access {
    pub reads: u32,
    pub writes: u32,
    pub last_write: u32,
    /// The instruction that first touched it.
    pub first_pc: u32,
}

/// CPU-side video memory. The renderer retains the previous frame's copy,
/// so only pages touched by the CPU or DMA need uploading at STARTRENDER.
pub struct VideoRam {
    bytes: Vec<u8>,
    dirty: [u64; VRAM_SIZE / 4096 / 64],
}

impl std::ops::Deref for VideoRam {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.bytes
    }
}

impl std::ops::DerefMut for VideoRam {
    fn deref_mut(&mut self) -> &mut [u8] {
        // Synchronous rendering and callers editing a slice can write anywhere.
        self.dirty.fill(u64::MAX);
        &mut self.bytes
    }
}

impl VideoRam {
    fn write(&mut self, at: usize, size: u32, value: u64) {
        store(&mut self.bytes, at, size, value);
        let page = at >> 12;
        self.dirty[page / 64] |= 1 << (page % 64);
        if at & 4095 > 4096 - size as usize {
            let next = page + 1;
            self.dirty[next / 64] |= 1 << (next % 64);
        }
    }

    fn snapshot(&mut self, dst: &mut Vec<u8>) {
        if dst.is_empty() {
            dst.extend_from_slice(&self.bytes);
        } else {
            for (group, &mask) in self.dirty.iter().enumerate() {
                let mut bits = mask;
                while bits != 0 {
                    let at = (group * 64 + bits.trailing_zeros() as usize) * 4096;
                    dst[at..at + 4096].copy_from_slice(&self.bytes[at..at + 4096]);
                    bits &= bits - 1;
                }
            }
        }
        self.dirty.fill(0);
    }
}

pub struct Machine {
    pub ram: Vec<u8>,
    /// Which 4 KiB pages of main RAM translated code was made from (set by the recompiler), and the writes into
    /// them since it last looked (RAM offset, with the size of the write in bits 24 and up): a write over what a
    /// block was made from makes it stale.
    pub code_pages: Vec<u8>,
    pub code_dirty: Vec<u32>,
    pub vram: VideoRam,
    pub aram: Vec<u8>,
    /// The 128 KB flash chip with the console's settings.
    pub flash: Vec<u8>,
    /// What the boot ROM's address range holds that games read: here, the font.
    pub rom: Vec<u8>,
    pub onchip: OnChip,
    pub holly: Holly,
    /// The cycle the CPU is at.
    pub cycles: u64,
    /// The instruction being executed, for the log of unmodeled accesses.
    pub pc: u32,
    pub unmodeled: BTreeMap<u32, Access>,
    /// Debugging: count every access to the system registers (Holly, the PowerVR2), modeled or not.
    pub trace_io: bool,
    pub touched: BTreeMap<u32, Access>,
    pub disc: Option<Box<dyn Disc>>,
    pub rtc: u32,
    pub bios: Bios,
    /// The sound chip's control side and its ARM7.
    pub aica: Aica,
    aica_next: u64,
    /// The four controller ports.
    pub pads: [Pad; 4],
    /// The first few command lists the Maple DMA ran, raw (debugging).
    pub maple_lists: Vec<Vec<u32>>,
    /// A VMU in slot 1 of each port, if there is one.
    pub vmus: [Option<Vmu>; 4],
    /// Maple commands seen, by (port, command, recipient).
    pub maple_commands: BTreeMap<(usize, u8, u8), u32>,
    /// Debugging: log the writes into this range of video RAM (first 60): (pc, offset, size, first word, cycle).
    pub vram_watch: Option<(u32, u32)>,
    /// A range of main RAM (offsets from 0x0C000000): the last writes into it go to `vram_watch_log`.
    pub ram_watch: Option<(u32, u32)>,
    /// The same for sound RAM, by offset.
    pub aram_watch: Option<(u32, u32)>,
    pub aram_watch_from: u64,
    pub vram_watch_log: Vec<(u32, u32, u32, u32, u64)>,
    /// The last reply to a get-condition on port A.
    pub maple_last: Vec<u32>,
    /// Wall time spent drawing and in the sound chip (the AICA and its ARM7), for finding what is slow.
    pub time_render: std::time::Duration,
    pub time_aica: std::time::Duration,
    /// Draw each picture on another thread while the CPU goes on (see `start_render`).
    pub async_render: bool,
    render_job: Option<RenderJob>,
    /// The video RAM copy a drawing thread works in, kept so that a frame does not allocate 8 MB.
    render_vram: Vec<u8>,
    /// Wall time the drawing threads spent, whether or not the CPU waited for it.
    pub time_render_work: std::time::Duration,
    /// The first 24 and then the last 12 frames sent to a card: (command, parameters, reply).
    pub maple_card_log: Vec<(u8, Vec<u32>, Vec<u32>, u32)>,
    /// The tile accelerator's command stream, cut into display lists.
    pub ta: Ta,
    /// Bytes of a partially received PowerVR2 YUV macroblock.
    yuv: Vec<u8>,
    /// The renderer.
    pub pvr: Pvr,
    /// Things that happen later: (cycle, ISTNRM bits to raise).
    events: Vec<(u64, u32)>,
    /// Renders started, and DMAs run on channel 2.
    pub renders: u64,
    pub ch2_dmas: u64,
    /// A Maple DMA wait for the next VBlank to run.
    maple_armed: bool,
    last_vblank: u64,
    /// The two store queues: eight words each.
    sq: [[u32; 8]; 2],
    /// Registers of devices not modelled, by physical address of the word.
    plain: HashMap<u32, u32>,
}

impl Default for Machine {
    fn default() -> Self {
        Machine::new()
    }
}

fn load(buf: &[u8], at: usize, size: u32) -> u64 {
    match size {
        1 => buf[at] as u64,
        2 => u16::from_le_bytes([buf[at], buf[at + 1]]) as u64,
        4 => u32::from_le_bytes(buf[at..at + 4].try_into().unwrap()) as u64,
        _ => u64::from_le_bytes(buf[at..at + 8].try_into().unwrap()),
    }
}

fn store(buf: &mut [u8], at: usize, size: u32, value: u64) {
    buf[at..at + size as usize].copy_from_slice(&value.to_le_bytes()[..size as usize]);
}

/// The 32-bit window of video RAM interleaves its two 4 MB banks every word to make the 64-bit bus.
pub(crate) fn vram32(offset: u32) -> usize {
    let offset = offset & (VRAM_SIZE as u32 - 1);
    ((offset & 3) | ((offset & 0x3F_FFFC) << 1) | ((offset & 0x40_0000) >> 20)) as usize
}

/// A picture being drawn on another thread: what it returns (the renderer with its buffers, the video RAM it drew
/// in, the time it took) and where in video RAM the picture goes.
struct RenderJob {
    handle: std::thread::JoinHandle<(Pvr, Vec<u8>, std::time::Duration)>,
    framebuffer: (usize, usize, usize, usize),
}

impl Machine {
    pub fn new() -> Machine {
        Machine {
            ram: vec![0; RAM_SIZE],
            code_pages: vec![0; RAM_SIZE >> 12],
            code_dirty: Vec::new(),
            vram: VideoRam { bytes: vec![0; VRAM_SIZE], dirty: [0; VRAM_SIZE / 4096 / 64] },
            aram: vec![0; ARAM_SIZE],
            flash: vec![0xFF; FLASH_SIZE],
            rom: vec![0; ROM_SIZE],
            onchip: OnChip::new(),
            holly: Holly::new(),
            cycles: 0,
            pc: 0,
            unmodeled: BTreeMap::new(),
            trace_io: false,
            touched: BTreeMap::new(),
            disc: None,
            rtc: RTC_DEFAULT,
            bios: Bios::default(),
            aica: Aica::new(),
            aica_next: SAMPLE_CYCLES,
            pads: [Pad::default(); 4],
            maple_lists: Vec::new(),
            vmus: [None, None, None, None],
            maple_commands: BTreeMap::new(),
            maple_last: Vec::new(),
            time_render: std::time::Duration::ZERO,
            time_aica: std::time::Duration::ZERO,
            async_render: false,
            render_job: None,
            render_vram: Vec::new(),
            time_render_work: std::time::Duration::ZERO,
            maple_card_log: Vec::new(),
            vram_watch: None,
            ram_watch: None,
            aram_watch: None,
            aram_watch_from: 0,
            vram_watch_log: Vec::new(),
            ta: Ta::default(),
            yuv: Vec::with_capacity(512),
            pvr: Pvr::default(),
            events: Vec::new(),
            renders: 0,
            ch2_dmas: 0,
            maple_armed: false,
            last_vblank: 0,
            sq: [[0; 8]; 2],
            plain: HashMap::new(),
        }
    }

    fn note(&mut self, addr: u32, write: bool, value: u32) {
        let pc = self.pc;
        let a = self.unmodeled.entry(addr).or_insert_with(|| Access { first_pc: pc, ..Access::default() });
        if write {
            a.writes += 1;
            a.last_write = value;
        } else {
            a.reads += 1;
        }
    }

    fn touch(&mut self, addr: u32, write: bool, value: u32) {
        let pc = self.pc;
        let a = self.touched.entry(addr).or_insert_with(|| Access { first_pc: pc, ..Access::default() });
        if write {
            a.writes += 1;
            a.last_write = value;
        } else {
            a.reads += 1;
        }
    }

    /// A register in a block nothing models: read back what was written, and count the access.
    fn plain_read(&mut self, p: u32, size: u32) -> u32 {
        self.note(p & !3, false, 0);
        extract(self.plain.get(&(p & !3)).copied().unwrap_or(0), p, size)
    }

    fn plain_write(&mut self, p: u32, size: u32, value: u32) {
        let at = p & !3;
        let old = self.plain.get(&at).copied().unwrap_or(0);
        let new = merge(old, p, size, value);
        self.plain.insert(at, new);
        self.note(at, true, new);
    }

    /// The highest interrupt waiting for the CPU: (level, INTEVT).
    pub fn irq(&self) -> Option<(u32, u32)> {
        self.onchip.pending_timers().chain(self.holly.irq()).max_by_key(|&(level, _)| level).filter(|&(l, _)| l > 0)
    }

    /// Brings the timers and the raster up to the CPU's cycle.
    pub fn tick(&mut self) {
        self.onchip.sync(self.cycles);
        self.holly.tick(self.cycles);
        if self.cycles >= self.aica_next {
            let started = profile_start();
            while self.cycles >= self.aica_next {
                self.aica_next += SAMPLE_CYCLES;
                self.aica.sample(&mut self.aram);
            }
            self.sync_aica_irq();
            self.time_aica += started.map_or(std::time::Duration::ZERO, |t| t.elapsed());
        }
        if !self.events.is_empty() {
            let now = self.cycles;
            let mut raised = 0;
            self.events.retain(|&(at, bits)| {
                if at <= now {
                    raised |= bits;
                }
                at > now
            });
            if raised & 0b111 != 0 {
                self.finish_render();
            }
            self.holly.istnrm |= raised;
        }
        if self.holly.vblank_ins != self.last_vblank {
            self.last_vblank = self.holly.vblank_ins;
            if self.maple_armed {
                self.maple_armed = false;
                self.maple_dma();
            }
        }
    }

    /// The AICA's interrupt to the SH-4 is ISTEXT bit 1, up while something enabled is pending.
    fn sync_aica_irq(&mut self) {
        if self.aica.sh4_pending() {
            self.holly.istext |= 1 << 1;
        } else {
            self.holly.istext &= !(1 << 1);
        }
    }

    /// The picture the video output shows now: the frame buffer the video registers point to.
    pub fn picture(&mut self) -> Picture {
        self.finish_render();
        Pvr::scan_out(&self.vram, &self.holly)
    }

    /// The front buffer at a refresh. A pending render becomes visible only
    /// when its completion event copies the result to VRAM. Don't stall the
    /// CPU here waiting for a back buffer the game has yet to display.
    pub fn scan_rgb565(&self, out: &mut Vec<u16>) -> Option<(usize, usize)> {
        Pvr::scan_rgb565(&self.vram, &self.holly, out)
    }

    /// Makes ISTNRM bits happen `delay` cycles from now.
    pub fn schedule(&mut self, delay: u64, bits: u32) {
        self.events.push((self.cycles + delay, bits));
    }

    /// Holly's channel 2 DMA: SB_C2DLEN bytes from SAR2 (the SH-4 DMAC's channel 2) to SB_C2DSTAT.
    fn ch2_dma(&mut self) {
        self.ch2_dmas += 1;
        let now = self.cycles;
        let src = self.onchip.read(0xFFA0_0020, 4, now).0 & 0x1FFF_FFFF;
        let mut dst = self.holly.reg(0x005F_6800) & 0x1FFF_FFFF;
        let len = match self.holly.reg(0x005F_6804) {
            0 => 0x0100_0000,
            n => n,
        };
        for i in (0..len).step_by(4) {
            let word = self.read_phys(src.wrapping_add(i) & 0x1FFF_FFFF, 4);
            self.write_phys(dst.wrapping_add(i), 4, word);
        }
        dst = dst.wrapping_add(len);
        // The DMAC says the count ran out; Holly says it is idle and where the transfer ended.
        self.onchip.write(0xFFA0_0020, 4, src.wrapping_add(len), now);
        self.onchip.write(0xFFA0_0028, 4, 0, now);
        let chcr = self.onchip.read(0xFFA0_002C, 4, now).0;
        self.onchip.write(0xFFA0_002C, 4, chcr | 2, now);
        self.holly.set_reg(0x005F_6800, dst);
        self.holly.set_reg(0x005F_6804, 0);
        self.holly.set_reg(0x005F_6808, 0);
        self.schedule(len as u64 / 4 + 100, 1 << 19);
    }

    /// STARTRENDER: the PowerVR2 draws the lists; it says so when it has.
    /// STARTRENDER. Drawn at once on this thread, or (`async_render`) on another one from copies of everything the
    /// picture reads, while the CPU goes on: then the render-done interrupts come as late as the chip would take
    /// (a rough count of the pixels), the picture is copied back into video RAM when the first of them is due or the
    /// host asks for it, and the result is the same whatever the speed of the threads.
    fn start_render(&mut self) {
        self.finish_render();
        self.renders += 1;
        let started = profile_start();
        let mut late = 0;
        if self.async_render {
            let mut pvr = std::mem::take(&mut self.pvr);
            pvr.threads = pvr.threads.max(1);
            let framebuffer = Pvr::framebuffer_layout(&self.holly);
            late = Pvr::estimate_pixels(&self.holly, &self.ta.strips) * 2;
            if self.holly.frames > 2180 && std::env::var_os("TIME_PVR").is_some() {
                eprintln!("PVR {} {} {} {} {} {} {}", self.holly.frames, self.holly.line, late, pvr.pixels, self.aica.s.sgc.playing(), self.aica.arm.r[15], self.cycles);
            }
            let mut vram = std::mem::take(&mut self.render_vram);
            self.vram.snapshot(&mut vram);
            let holly = self.holly.clone();
            let (strips, volumes) = (self.ta.strips.clone(), self.ta.volumes[0].clone());
            let handle = std::thread::spawn(move || {
                let started = profile_start();
                pvr.render(&mut vram, &holly, &strips, &volumes);
                (pvr, vram, started.map_or(std::time::Duration::ZERO, |t| t.elapsed()))
            });
            self.render_job = Some(RenderJob { handle, framebuffer });
        } else {
            let Machine { pvr, vram, holly, ta, .. } = self;
            pvr.render(vram, holly, &ta.strips, &ta.volumes[0]);
            self.time_render_work += started.map_or(std::time::Duration::ZERO, |t| t.elapsed());
        }
        self.time_render += started.map_or(std::time::Duration::ZERO, |t| t.elapsed());
        // The ISP, then the TSP, then the video end of the render.
        self.schedule(20_000 + late, 1 << 1);
        self.schedule(40_000 + late, 1 << 2);
        self.schedule(40_100 + late, 1 << 0);
    }

    /// Waits for the picture being drawn on another thread, if there is one, and puts it in video RAM.
    pub fn finish_render(&mut self) {
        let Some(job) = self.render_job.take() else { return };
        let started = profile_start();
        let (pvr, drawn, work) = job.handle.join().expect("the drawing thread panicked");
        self.pvr = pvr;
        let (base, stride, row_bytes, height) = job.framebuffer;
        // Commit just the pixels. Padding can hold CPU writes made while
        // drawing. The renderer already has these pixels, so leave the
        // dirty bits (including concurrent writes to other bytes) alone.
        let dst = &mut self.vram.bytes;
        for y in 0..height {
            let row = base + y * stride;
            if (row | row_bytes) & 3 == 0 {
                for a in (row..row + row_bytes).step_by(4) {
                    let i = vram32(a as u32);
                    dst[i..i + 4].copy_from_slice(&drawn[i..i + 4]);
                }
            } else {
                for a in row..row + row_bytes {
                    let i = vram32(a as u32);
                    dst[i] = drawn[i];
                }
            }
        }
        self.render_vram = drawn;
        self.time_render_work += work;
        self.time_render += started.map_or(std::time::Duration::ZERO, |t| t.elapsed());
    }

    fn read_phys(&mut self, p: u32, size: u32) -> u64 {
        match p >> 24 {
            0x0C..=0x0F => load(&self.ram, (p & 0xFF_FFFF) as usize, size),
            0x04 | 0x06 | 0x11 => load(&self.vram, (p & (VRAM_SIZE as u32 - 1)) as usize, size),
            0x05 | 0x07 | 0x13 => {
                // 32-bit window: a 64-bit access is two words, each in its own place.
                if size == 8 {
                    load(&self.vram, vram32(p), 4) | load(&self.vram, vram32(p + 4), 4) << 32
                } else {
                    load(&self.vram, vram32(p), size)
                }
            }
            0x00..=0x03 => self.read_low(p & 0x03FF_FFFF, size),
            0x1C..=0x1F => {
                self.onchip.sync(self.cycles);
                let (v, hit) = self.onchip.read(p, size, self.cycles);
                if let Hit::Plain = hit {
                    self.note(p | 0xE000_0000, false, 0);
                }
                v as u64
            }
            _ => {
                if size == 8 {
                    self.plain_read(p, 4) as u64 | (self.plain_read(p + 4, 4) as u64) << 32
                } else {
                    self.plain_read(p, size) as u64
                }
            }
        }
    }

    /// Area 0: the boot ROM's range, the flash, the system and PowerVR2 registers, the sound chip.
    fn read_low(&mut self, p: u32, size: u32) -> u64 {
        match p {
            0..=0x1F_FFFF => load(&self.rom, p as usize, size),
            0x20_0000..=0x21_FFFF => load(&self.flash, (p - 0x20_0000) as usize, size),
            0x5F_6800..=0x5F_9FFF => {
                if size == 8 {
                    return self.read_low(p, 4) | self.read_low(p + 4, 4) << 32;
                }
                let (v, modeled) = self.holly.read(p, size);
                if self.trace_io {
                    self.touch(p & !3, false, 0);
                }
                if !modeled {
                    self.note(p & !3, false, 0);
                }
                v as u64
            }
            0x70_0000..=0x70_7FFF => {
                if size == 8 {
                    return self.read_low(p, 4) | self.read_low(p + 4, 4) << 32;
                }
                if self.trace_io {
                    self.touch(p & !3, false, 0);
                }
                self.aica.read(p - 0x70_0000, size) as u64
            }
            0x71_0000 => (self.rtc >> 16) as u64,
            0x71_0004 => (self.rtc & 0xFFFF) as u64,
            0x80_0000..=0x9F_FFFF => load(&self.aram, (p - 0x80_0000) as usize, size),
            _ => {
                if size == 8 {
                    self.plain_read(p, 4) as u64 | (self.plain_read(p + 4, 4) as u64) << 32
                } else {
                    self.plain_read(p, size) as u64
                }
            }
        }
    }

    fn write_phys(&mut self, p: u32, size: u32, value: u64) {
        if let Some((lo, hi)) = self.ram_watch
            && matches!(p >> 24, 0x0C..=0x0F)
            && (lo..hi).contains(&(p & 0xFF_FFFF))
            && self.cycles >= self.aram_watch_from
        {
            if self.vram_watch_log.len() >= 40 {
                self.vram_watch_log.remove(0);
            }
            self.vram_watch_log.push((self.pc, p, size, value as u32, self.cycles));
        }
        if let Some((lo, hi)) = self.vram_watch
            && matches!(p >> 24, 4 | 5 | 6 | 7 | 0x11 | 0x13)
            && (lo..hi).contains(&(if matches!(p >> 24, 5 | 7 | 0x13) { vram32(p) as u32 } else { p & (VRAM_SIZE as u32 - 1) }))
            && self.vram_watch_log.len() < 60
            && self.cycles >= self.aram_watch_from
        {
            self.vram_watch_log.push((self.pc, p, size, value as u32, self.cycles));
        }
        match p >> 24 {
            0x0C..=0x0F => {
                let at = (p & 0xFF_FFFF) as usize;
                store(&mut self.ram, at, size, value);
                if self.code_pages[at >> 12] != 0 {
                    self.code_dirty.push(at as u32 | size << 24);
                }
            }
            0x04 | 0x06 | 0x11 => self.vram.write((p & (VRAM_SIZE as u32 - 1)) as usize, size, value),
            0x10 => {
                // Bit 23 selects the YUV converter instead of the polygon FIFO.
                if p & 0x0080_0000 == 0 {
                    let mut raised = self.ta.write(value as u32);
                    if size == 8 {
                        raised |= self.ta.write((value >> 32) as u32);
                    }
                    if raised != 0 {
                        self.schedule(200, raised);
                    }
                } else {
                    self.write_yuv(&value.to_le_bytes()[..size as usize]);
                }
            }
            0x05 | 0x07 | 0x13 => {
                if size == 8 {
                    self.vram.write(vram32(p), 4, value & 0xFFFF_FFFF);
                    self.vram.write(vram32(p + 4), 4, value >> 32);
                } else {
                    self.vram.write(vram32(p), size, value);
                }
            }
            0x00..=0x03 => self.write_low(p & 0x03FF_FFFF, size, value),
            0x1C..=0x1F => {
                if let Hit::Plain = self.onchip.write(p, size, value as u32, self.cycles) {
                    self.note(p | 0xE000_0000, true, value as u32);
                }
            }
            _ => {
                if size == 8 {
                    self.plain_write(p, 4, value as u32);
                    self.plain_write(p + 4, 4, (value >> 32) as u32);
                } else {
                    self.plain_write(p, size, value as u32);
                }
            }
        }
    }

    fn write_low(&mut self, p: u32, size: u32, value: u64) {
        match p {
            0..=0x21_FFFF => {} // ROM and flash ignore writes; the BIOS's flash calls change the flash
            0x5F_6800..=0x5F_9FFF => {
                if size == 8 {
                    self.write_low(p, 4, value & 0xFFFF_FFFF);
                    self.write_low(p + 4, 4, value >> 32);
                    return;
                }
                if self.trace_io {
                    self.touch(p & !3, true, value as u32);
                }
                if !self.holly.write(p, size, value as u32) {
                    self.note(p & !3, true, value as u32);
                }
                match p & !3 {
                    // SB_C2DST: channel 2 DMA, from the address SAR2 holds to the TA or video RAM.
                    0x005F_6808 if value & 1 != 0 => self.ch2_dma(),
                    // TA_LIST_INIT: a new set of lists.
                    0x005F_8144 if value & 0x8000_0000 != 0 => self.ta.reset(),
                    YUV_BASE | YUV_CTRL => self.yuv.clear(),
                    // STARTRENDER: draw what the TA has collected.
                    0x005F_8014 => self.start_render(),
                    _ => {}
                }
                // Starting the Maple DMA: at once, or at the next VBlank when the trigger select says so.
                if p & !3 == SB_MDST && value & 1 != 0 {
                    if self.holly.reg(SB_MDTSEL) & 1 == 0 {
                        self.maple_dma();
                    } else {
                        self.maple_armed = true;
                    }
                }
            }
            0x70_0000..=0x70_7FFF => {
                if size == 8 {
                    self.write_low(p, 4, value & 0xFFFF_FFFF);
                    self.write_low(p + 4, 4, value >> 32);
                    return;
                }
                if self.trace_io {
                    self.touch(p & !3, true, value as u32);
                }
                self.aica.write(p - 0x70_0000, size, value as u32);
                self.sync_aica_irq();
            }
            0x80_0000..=0x9F_FFFF => {
                if let Some((lo, hi)) = self.aram_watch
                    && (lo..hi).contains(&(p - 0x80_0000))
                    && self.vram_watch_log.len() < 80
                    && self.cycles >= self.aram_watch_from
                {
                    self.vram_watch_log.push((self.pc, p, size, value as u32, self.cycles));
                }
                store(&mut self.aram, (p - 0x80_0000) as usize, size, value)
            }
            _ => {
                if size == 8 {
                    self.plain_write(p, 4, value as u32);
                    self.plain_write(p + 4, 4, (value >> 32) as u32);
                } else {
                    self.plain_write(p, size, value as u32);
                }
            }
        }
    }

    fn read_virtual(&mut self, addr: u32, size: u32) -> Result<u64, Fault> {
        if size > 1 && addr & (size - 1) != 0 {
            return Err(Fault::address_error_read(addr));
        }
        if addr >> 29 == 7 {
            return Ok(match addr >> 24 {
                0xFC..=0xFF => {
                    let (v, hit) = self.onchip.read(addr, size, self.cycles);
                    if let Hit::Plain = hit {
                        self.note(addr, false, 0);
                    }
                    v as u64
                }
                0xE0..=0xE3 => {
                    let (q, i) = ((addr >> 5) as usize & 1, (addr >> 2) as usize & 7);
                    self.sq[q][i] as u64
                }
                _ => {
                    self.note(addr, false, 0);
                    0
                }
            });
        }
        Ok(self.read_phys(addr & 0x1FFF_FFFF, size))
    }

    fn write_virtual(&mut self, addr: u32, size: u32, value: u64) -> Result<(), Fault> {
        if size > 1 && addr & (size - 1) != 0 {
            return Err(Fault::address_error_write(addr));
        }
        if addr >> 29 == 7 {
            match addr >> 24 {
                0xFC..=0xFF => {
                    if let Hit::Plain = self.onchip.write(addr, size, value as u32, self.cycles) {
                        self.note(addr, true, value as u32);
                    }
                }
                0xE0..=0xE3 => {
                    let (q, i) = ((addr >> 5) as usize & 1, (addr >> 2) as usize & 7);
                    if size == 8 {
                        self.sq[q][i] = value as u32;
                        self.sq[q][i + 1] = (value >> 32) as u32;
                    } else {
                        self.sq[q][i] = value as u32;
                    }
                }
                _ => self.note(addr, true, value as u32),
            }
            return Ok(());
        }
        self.write_phys(addr & 0x1FFF_FFFF, size, value);
        Ok(())
    }

    /// Flushes a store queue to the address its QACR and the PREF address give: 32 bytes.
    fn flush_store_queue(&mut self, addr: u32) {
        let q = (addr >> 5) as usize & 1;
        let target = (addr & 0x03FF_FFE0) | ((self.onchip.qacr[q] & 0x1C) << 24);
        for i in 0..8 {
            let word = self.sq[q][i];
            self.write_phys(target + 4 * i as u32, 4, word as u64);
        }
    }
}

impl Bus for Machine {
    fn fetch(&mut self, addr: u32) -> Result<u16, Fault> {
        if addr & 1 != 0 {
            return Err(Fault::address_error_read(addr));
        }
        // The usual case: code in main RAM, through P1 or P2.
        if addr >> 29 != 7 && addr >> 24 & 0x1F == 0x0C {
            return Ok(load(&self.ram, (addr & 0xFF_FFFF) as usize, 2) as u16);
        }
        Ok(self.read_virtual(addr, 2)? as u16)
    }
    fn read8(&mut self, addr: u32) -> Result<u8, Fault> {
        Ok(self.read_virtual(addr, 1)? as u8)
    }
    fn read16(&mut self, addr: u32) -> Result<u16, Fault> {
        Ok(self.read_virtual(addr, 2)? as u16)
    }
    fn read32(&mut self, addr: u32) -> Result<u32, Fault> {
        Ok(self.read_virtual(addr, 4)? as u32)
    }
    fn read64(&mut self, addr: u32) -> Result<u64, Fault> {
        self.read_virtual(addr, 8)
    }
    fn write8(&mut self, addr: u32, value: u8) -> Result<(), Fault> {
        self.write_virtual(addr, 1, value as u64)
    }
    fn write16(&mut self, addr: u32, value: u16) -> Result<(), Fault> {
        self.write_virtual(addr, 2, value as u64)
    }
    fn write32(&mut self, addr: u32, value: u32) -> Result<(), Fault> {
        self.write_virtual(addr, 4, value as u64)
    }
    fn write64(&mut self, addr: u32, value: u64) -> Result<(), Fault> {
        self.write_virtual(addr, 8, value)
    }
    fn events(&mut self, tra: u32, expevt: u32, intevt: u32, tea: u32) {
        self.onchip.tra = tra;
        self.onchip.expevt = expevt;
        self.onchip.intevt = intevt;
        self.onchip.tea = tea;
    }
    fn pref(&mut self, addr: u32) {
        if addr >> 26 == 0x38 {
            self.flush_store_queue(addr);
        }
    }
}

impl savestate::State for Machine {
    fn save(&self, out: &mut Vec<u8>) {
        self.ram.save(out);
        self.vram.bytes.save(out);
        self.aram.save(out);
        self.flash.save(out);
        self.rom.save(out);
        self.onchip.save(out);
        self.holly.save(out);
        self.cycles.save(out);
        self.pc.save(out);
        self.rtc.save(out);
        self.bios.save(out);
        self.aica.save(out);
        // A native host can suspend partway through mixing a video frame.
        crate::state::save_list(&self.aica.s.audio, out);
        self.aica_next.save(out);
        self.pads.save(out);
        self.vmus.save(out);
        self.ta.save(out);
        crate::state::save_list(&self.events, out);
        self.renders.save(out);
        self.ch2_dmas.save(out);
        self.maple_armed.save(out);
        self.last_vblank.save(out);
        self.sq.save(out);
        crate::state::save_map(&self.plain, out);
        self.save_yuv(out);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), savestate::BadState> {
        self.ram.load(input)?;
        self.vram.bytes.load(input)?;
        self.aram.load(input)?;
        self.flash.load(input)?;
        self.rom.load(input)?;
        self.onchip.load(input)?;
        self.holly.load(input)?;
        self.cycles.load(input)?;
        self.pc.load(input)?;
        self.rtc.load(input)?;
        self.bios.load(input)?;
        self.aica.load(input)?;
        crate::state::load_list(&mut self.aica.s.audio, input)?;
        self.aica_next.load(input)?;
        self.pads.load(input)?;
        self.vmus.load(input)?;
        self.ta.load(input)?;
        crate::state::load_list(&mut self.events, input)?;
        self.renders.load(input)?;
        self.ch2_dmas.load(input)?;
        self.maple_armed.load(input)?;
        self.last_vblank.load(input)?;
        self.sq.load(input)?;
        crate::state::load_map(&mut self.plain, input)?;
        self.load_yuv(input)?;
        self.vram.dirty.fill(u64::MAX);
        if self.cycles > u64::MAX >> 16 || self.aica_next.abs_diff(self.cycles) > 200_000_000
            || !self.onchip.valid_at(self.cycles) || !self.aica.valid_timers()
            || self.holly.next_event().abs_diff(self.cycles) > 200_000_000
        {
            return Err(savestate::BadState);
        }
        Ok(())
    }
}

// wasm32-unknown-unknown has no wall clock. Profiling never drives the guest.
fn profile_start() -> Option<std::time::Instant> {
    (!cfg!(target_arch = "wasm32")).then(std::time::Instant::now)
}
