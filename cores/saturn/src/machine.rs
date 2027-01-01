//! The Saturn's main bus and its two SH-2s on one clock.
//!
//! [`Hw`] is everything the processors reach: the memories, the on-chip modules of each CPU and the devices
//! (added as they are written). [`Saturn`] owns it with the two [`Sh2`]s and runs them in short alternating
//! slices, so the master and the slave see each other's writes within a few dozen cycles, as they would on the
//! shared bus. The big-endian byte order lives here: RAM is kept as bytes in bus order.
//!
//! Wait states are approximate: a read through the cached mirror of RAM counts as a cache hit, the uncached
//! mirror and the other buses pay what the buses cost, and the CPU is stalled by the sum after each instruction.
use crate::sh2::{Bus, Sh2};
use crate::vdp1;
use crate::cdblock::CdBlock;
use crate::scsp::Scsp;
use crate::scu::Scu;
use crate::smpc::{self, Smpc};
use crate::vdp1::Vdp1;
use crate::vdp2::{self, Vdp2};
use crate::sh7604::OnChip;
use savestate::state;

pub const WRAM_L_SIZE: usize = 0x10_0000;
pub const WRAM_H_SIZE: usize = 0x10_0000;
pub const BACKUP_SIZE: usize = 0x8000;
/// The BIOS region; the code that lives there is Rust (see `bios`).
pub const BIOS_SIZE: usize = 0x8_0000;

/// Cycles per slice of one CPU before the other gets its turn.
pub const SLICE: u32 = 24;

/// Requests the devices make of the machine, which owns the CPUs.
pub const REQ_SLAVE_RESET: u8 = 1;
pub const REQ_SLAVE_HALT: u8 = 2;
pub const REQ_SYSTEM_RESET: u8 = 4;

/// A zeroed block of RAM on the heap.
fn ram<const N: usize>(fill: u8) -> Box<[u8; N]> {
    vec![fill; N].into_boxed_slice().try_into().unwrap()
}

pub struct Hw {
    pub wram_l: Box<[u8; WRAM_L_SIZE]>,
    pub wram_h: Box<[u8; WRAM_H_SIZE]>,
    pub backup: Box<[u8; BACKUP_SIZE]>,
    pub bios: Box<[u8; BIOS_SIZE]>,
    pub chip: [OnChip; 2],
    pub scu: Scu,
    pub smpc: Smpc,
    pub cd: CdBlock,
    pub vdp1: Vdp1,
    pub vdp2: Vdp2,
    pub scsp: Scsp,
    pub m68k: m68k::Cpu,
    /// 68000 cycles owed (scaled by the CPU clock) while it runs.
    pub m68k_debt: i64,
    pub sound_irq_line: bool,
    /// The SMPC asked for a non-maskable interrupt of the master.
    pub nmi: bool,
    /// What the SMPC last switched: the sound CPU and the CD drive.
    pub sound_on: bool,
    pub cd_on: bool,
    /// Wait cycles the current instruction's bus accesses have cost (the third slot is for DMA, which stalls
    /// nobody).
    pub waits: [u32; 3],
    /// Something that may change an interrupt line has happened: look again before the next instruction.
    pub irq_dirty: [bool; 2],
    irq_cache: [Option<Irq>; 2],
    pub requests: u8,
    pub slave_on: bool,
    /// Accesses to addresses nothing answers: (physical address, is a write) and how often, for finding what a program
    /// needs next.
    pub unmapped: std::collections::BTreeMap<(u32, bool), u32>,
    /// Stop `Saturn::run` at the first unanswered access (set `unmapped_hit` when one happens and this is set).
    pub stop_on_unmapped: Option<u32>,
    pub unmapped_hit: bool,
    /// Stop `Saturn::run` when this physical address is written (for finding who writes a flag).
    pub watch_write: Option<u32>,
    /// How often each SCU vector (0x40 + index) was taken by the master.
    pub irq_counts: [u32; 32],
    /// How often each unanswered BIOS pointer (0x06000200 + 4 * index) was called.
    pub bios_unknown: [u32; 128],
    /// Writes to VDP1's registers with the VDP2 frame count, when the host wants them: (frame, offset, value).
    pub vdp1_log: Option<Vec<(u32, u32, u16)>>,
    /// Profiling, when the host wants it (x86 time stamp ticks): VDP2 lines, VDP1 drawing, sound, the rest of the
    /// devices, the master, the slave.
    pub prof: Option<[u64; 6]>,
    /// Writes to MINIT (by the master) and SINIT (by the slave).
    pub init_writes: [u32; 2],
    /// Who wrote MINIT or SINIT: (the register, the CPU).
    pub init_writers: Vec<(usize, usize)>,
    /// When set, how often each device or register address is read (for finding what a program polls).
    pub device_reads: Option<std::collections::BTreeMap<u32, u32>>,
}

state!(Hw { wram_l, wram_h, backup, chip, scu, smpc, cd, scsp, m68k, m68k_debt, sound_irq_line, vdp1, vdp2, nmi, sound_on, cd_on, waits, irq_dirty, requests, slave_on });

/// An interrupt on its way to a CPU.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Irq {
    pub level: u32,
    pub vector: u32,
    /// It comes from the SCU (through the IRL lines), not from the CPU's own modules.
    pub scu: bool,
}

impl Default for Hw {
    fn default() -> Self {
        Self::new()
    }
}

/// The bus's cost of an access in CPU cycles, by region.
/// The processor's time stamp counter, for the profile (zero elsewhere).
#[inline(always)]
pub fn tsc() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: reading the time stamp counter has no side effects.
        unsafe { core::arch::x86_64::_rdtsc() }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

mod cost {
    pub const WRAM_H_HIT: u32 = 1;
    pub const WRAM_H: u32 = 7;
    pub const WRAM_L_HIT: u32 = 1;
    pub const WRAM_L: u32 = 6;
    pub const B_BUS: u32 = 9;
    pub const A_BUS: u32 = 8;
    pub const SCU: u32 = 4;
    pub const SMPC: u32 = 12;
    pub const ROM: u32 = 8;
    pub const CHIP: u32 = 1;
}

impl Hw {
    pub fn new() -> Self {
        Self {
            wram_l: ram(0),
            wram_h: ram(0),
            backup: ram(0xff),
            bios: ram(0),
            chip: [OnChip::new(), OnChip::new()],
            scu: Scu::new(),
            smpc: Smpc::new(),
            cd: CdBlock::new(),
            vdp1: Vdp1::new(),
            vdp2: Vdp2::new(),
            scsp: Scsp::new(),
            m68k: m68k::Cpu::new(),
            m68k_debt: 0,
            sound_irq_line: false,
            nmi: false,
            sound_on: false,
            cd_on: true,
            waits: [0; 3],
            irq_dirty: [true; 2],
            irq_cache: [None; 2],
            requests: 0,
            slave_on: false,
            unmapped: Default::default(),
            stop_on_unmapped: None,
            unmapped_hit: false,
            watch_write: None,
            irq_counts: [0; 32],
            bios_unknown: [0; 128],
            vdp1_log: None,
            prof: None,
            init_writes: [0; 2],
            init_writers: Vec::new(),
            device_reads: None,
        }
    }

    // ---- the bus --------------------------------------------------------------------------------------------

    /// A read by CPU `id`, `size` bytes (1, 2 or 4) at `addr`.
    pub fn read(&mut self, id: usize, addr: u32, size: u32) -> u32 {
        match addr >> 29 {
            0 | 1 => {
                let cached = addr >> 29 == 0;
                self.read_phys(id, addr & 0x07ff_ffff, size, cached)
            }
            7 if addr >= 0xffff_fe00 => {
                self.waits[id] += cost::CHIP;
                self.chip[id].read(addr, size)
            }
            _ => 0,
        }
    }

    pub fn write(&mut self, id: usize, addr: u32, size: u32, value: u32) {
        if let Some(w) = self.watch_write
            && (addr & 0x07ff_ffff) & !3 == w & !3
            && id < 2
        {
            self.unmapped_hit = true;
        }
        match addr >> 29 {
            0 | 1 => self.write_phys(id, addr & 0x07ff_ffff, size, value),
            7 if addr >= 0xffff_fe00 => {
                self.waits[id] += cost::CHIP;
                self.chip[id].write(addr, size, value);
                self.irq_dirty[id] = true;
                if self.chip[id].dma_started {
                    self.chip[id].dma_started = false;
                    self.run_dmac(id);
                }
            }
            _ => {}
        }
    }

    fn read_phys(&mut self, id: usize, a: u32, size: u32, cached: bool) -> u32 {
        match a >> 20 {
            0x60..=0x7f => {
                self.waits[id] += if cached { cost::WRAM_H_HIT } else { cost::WRAM_H };
                load(&self.wram_h[..], a as usize & (WRAM_H_SIZE - 1), size)
            }
            0x00 => {
                self.waits[id] += cost::ROM;
                if a < BIOS_SIZE as u32 { load(&self.bios[..], a as usize, size) } else { 0 }
            }
            0x01 => {
                self.waits[id] += cost::SMPC;
                self.read_low(id, a, size)
            }
            0x02..=0x0f => {
                self.waits[id] += if cached { cost::WRAM_L_HIT } else { cost::WRAM_L };
                load(&self.wram_l[..], a as usize & (WRAM_L_SIZE - 1), size)
            }
            0x10..=0x1f => {
                self.waits[id] += cost::A_BUS;
                self.fill(size)
            }
            _ => {
                self.waits[id] += cost::B_BUS;
                self.read_device(id, a, size)
            }
        }
    }

    fn write_phys(&mut self, id: usize, a: u32, size: u32, value: u32) {
        match a >> 20 {
            0x60..=0x7f => {
                self.waits[id] += cost::WRAM_H_HIT;
                store(&mut self.wram_h[..], a as usize & (WRAM_H_SIZE - 1), size, value);
            }
            0x02..=0x0f => {
                self.waits[id] += cost::WRAM_L_HIT;
                store(&mut self.wram_l[..], a as usize & (WRAM_L_SIZE - 1), size, value);
            }
            0x00 => {}
            0x01 => {
                self.waits[id] += cost::SMPC;
                self.write_low(id, a, size, value);
            }
            0x10..=0x1f => {
                // MINIT (0x01000000) is written by the master and triggers the slave's FRT input capture;
                // SINIT (0x01800000) is written by the slave and triggers the master's.
                self.waits[id] += cost::A_BUS;
                let which = if a & 0x0080_0000 == 0 { 0 } else { 1 };
                self.init_writes[which] += 1;
                if self.init_writers.len() < 20 {
                    self.init_writers.push((which, id));
                }
                let target = 1 - which;
                self.chip[target].input_capture();
                self.irq_dirty[target] = true;
            }
            _ => {
                self.waits[id] += cost::B_BUS;
                self.write_device(id, a, size, value);
            }
        }
    }

    /// What an unmapped read returns.
    fn fill(&self, size: u32) -> u32 {
        match size {
            1 => 0xff,
            2 => 0xffff,
            _ => 0xffff_ffff,
        }
    }

    /// 0x00100000..=0x001FFFFF: the SMPC's registers and the backup RAM.
    fn read_low(&mut self, _id: usize, a: u32, size: u32) -> u32 {
        if a & 0x0008_0000 != 0 {
            // Backup RAM: one byte in every two, on the odd addresses.
            return backup_load(&self.backup[..], a, size);
        }
        if let Some(m) = self.device_reads.as_mut() {
            *m.entry(a).or_default() += 1;
        }
        // The SMPC's registers are bytes on the odd addresses; a wider access sees them in its low bytes.
        let base = a & !(size - 1);
        let mut v = 0;
        for i in 0..size {
            let at = base + i;
            let byte = if at & 1 == 1 { self.smpc.read((at >> 1) & 0x3f) } else { 0 };
            v = (v << 8) | u32::from(byte);
        }
        v
    }

    fn write_low(&mut self, _id: usize, a: u32, size: u32, value: u32) {
        if a & 0x0008_0000 != 0 {
            backup_store(&mut self.backup[..], a, size, value);
            return;
        }
        let base = a & !(size - 1);
        for i in 0..size {
            let at = base + i;
            if at & 1 == 1 {
                self.smpc.write((at >> 1) & 0x3f, (value >> (8 * (size - 1 - i))) as u8);
            }
        }
    }

    /// 0x04000000.. and the B-bus: devices added as they are written.
    fn read_device(&mut self, id: usize, a: u32, size: u32) -> u32 {
        if let Some(m) = self.device_reads.as_mut() {
            *m.entry(a).or_default() += 1;
        }
        match a >> 16 {
            0x0581 | 0x0589 => {
                self.waits[id] += cost::A_BUS - cost::B_BUS.min(cost::A_BUS);
                let off = a & 0xffff;
                if a >> 16 == 0x0581 && off & 0x8000 != 0 && size == 4 {
                    return self.cd.read_dtr32();
                }
                let v = u32::from(self.cd.read16(off));
                match size {
                    1 => if a & 1 == 0 { v >> 8 } else { v & 0xff },
                    _ => v,
                }
            }
            0x05fe => {
                self.waits[id] += cost::SCU - cost::B_BUS.min(cost::SCU);
                self.scu_read(size, a)
            }
            0x05c0..=0x05c7 => load(&self.vdp1.vram[..], a as usize & (vdp1::VRAM_SIZE - 1), size),
            0x05c8..=0x05cf => self.vdp1.fb_read(a as usize, size),
            0x05d0..=0x05d7 => reg16(size, a, |o| self.vdp1.read_reg(o)),
            0x05a0..=0x05af => self.scsp.ram_read(a, size),
            0x05b0 => reg16(size, a, |o| self.scsp.read16(o)),
            0x05e0..=0x05ef => load(&self.vdp2.vram[..], a as usize & (vdp2::VRAM_SIZE - 1), size),
            0x05f0..=0x05f7 => load(&self.vdp2.cram[..], a as usize & (vdp2::CRAM_SIZE - 1), size),
            0x05f8..=0x05fb => reg16(size, a, |o| self.vdp2.read_reg(o)),
            _ => {
                self.note_unmapped(a, false);
                self.fill(size)
            }
        }
    }

    fn write_device(&mut self, id: usize, a: u32, size: u32, value: u32) {
        match a >> 16 {
            0x05fe => {
                self.waits[id] += cost::SCU - cost::B_BUS.min(cost::SCU);
                self.scu_write(size, a, value);
            }
            0x05c0..=0x05c7 => store(&mut self.vdp1.vram[..], a as usize & (vdp1::VRAM_SIZE - 1), size, value),
            0x05c8..=0x05cf => self.vdp1.fb_write(a as usize, size, value),
            0x05d0..=0x05d7 => {
                let mut start = false;
                let cur = self.vdp1.read_reg(a & !1);
                let vdp1 = &mut self.vdp1;
                let (frames, log) = (self.vdp2.frames as u32, &mut self.vdp1_log);
                reg16_write(size, a, value, |_| cur, |o, v| {
                    if let Some(l) = log.as_mut() {
                        l.push((frames, o & 0x1e, v));
                    }
                    start |= vdp1.write_reg(o, v)
                });
                if start {
                    self.vdp1_draw();
                }
            }
            0x05a0..=0x05af => self.scsp.ram_write(a, size, value),
            0x05b0 => {
                let cur = self.scsp.read16(a & 0xffe);
                let scsp = &mut self.scsp;
                reg16_write(size, a, value, |_| cur, |o, v| scsp.write16(o, v));
            }
            0x05e0..=0x05ef => store(&mut self.vdp2.vram[..], a as usize & (vdp2::VRAM_SIZE - 1), size, value),
            0x05f0..=0x05f7 => store(&mut self.vdp2.cram[..], a as usize & (vdp2::CRAM_SIZE - 1), size, value),
            0x05f8..=0x05fb => {
                let cur = self.vdp2.read_reg(a & !1);
                let vdp2 = &mut self.vdp2;
                reg16_write(size, a, value, |_| cur, |o, v| vdp2.write_reg(o, v));
            }
            0x0589 | 0x0581 => {
                self.waits[id] += cost::A_BUS - cost::B_BUS.min(cost::A_BUS);
                if size == 4 {
                    self.cd.write16(a & 0xffff, (value >> 16) as u16);
                    self.cd.write16((a + 2) & 0xffff, value as u16);
                } else {
                    self.cd.write16(a & 0xffff, value as u16);
                }
            }
            _ => self.note_unmapped(a, true),
        }
    }

    fn note_unmapped(&mut self, a: u32, write: bool) {
        *self.unmapped.entry((a, write)).or_default() += 1;
        if self.stop_on_unmapped.is_some_and(|only| only == a || only == 0) {
            self.unmapped_hit = true;
        }
    }

    // ---- the on-chip DMA controller ------------------------------------------------------------------------

    /// Runs the channels of CPU `id` that are ready, to completion. A transfer takes the bus for its length, so
    /// the CPU that owns the DMAC is stalled by it.
    fn run_dmac(&mut self, id: usize) {
        for ch in 0..2 {
            if !self.chip[id].dma_ready(ch) {
                continue;
            }
            let chcr = self.chip[id].chcr[ch];
            let mut sar = self.chip[id].sar[ch];
            let mut dar = self.chip[id].dar[ch];
            let mut count = self.chip[id].tcr_dma[ch];
            if count == 0 {
                count = 0x0100_0000;
            }
            let ts = (chcr >> 10) & 3;
            let (sm, dm) = ((chcr >> 12) & 3, (chcr >> 14) & 3);
            let unit = [1u32, 2, 4, 4][ts as usize];
            let step = |mode: u32, a: u32| match mode {
                1 => a.wrapping_add(unit),
                2 => a.wrapping_sub(unit),
                _ => a,
            };
            let mut cycles = 0u32;
            while count > 0 {
                if ts == 3 {
                    // 16 bytes: four longwords read, then four written.
                    let mut buf = [0u32; 4];
                    for v in &mut buf {
                        *v = self.read(id, sar, 4);
                        sar = step(sm, sar);
                    }
                    for v in buf {
                        self.write(id, dar, 4, v);
                        dar = step(dm, dar);
                    }
                } else {
                    let v = self.read(id, sar, unit);
                    self.write(id, dar, unit, v);
                    sar = step(sm, sar);
                    dar = step(dm, dar);
                }
                count -= 1;
                cycles += 2;
            }
            let chip = &mut self.chip[id];
            chip.sar[ch] = sar;
            chip.dar[ch] = dar;
            chip.tcr_dma[ch] = 0;
            chip.chcr[ch] |= 2; // TE
            self.waits[id] += cycles;
        }
    }

    /// The SMPC changed the clock (320 or 352 pixels): the video restarts its timing.
    pub fn clock_changed(&mut self) {
        let dot352 = self.smpc.dot352;
        self.vdp2.clock_changed(dot352);
    }

    /// VDP1 draws the command list; this core's drawing is [`crate::vdp1_draw`].
    pub fn vdp1_draw(&mut self) {
        let t = self.prof.is_some().then(tsc);
        self.vdp1.edsr = (self.vdp1.edsr & 2) >> 1;
        let cost = crate::vdp1_draw::draw(&mut self.vdp1);
        self.vdp1.busy = Some(cost.max(1));
        if let (Some(t), Some(p)) = (t, self.prof.as_mut()) {
            p[1] += tsc() - t;
        }
    }

    /// VDP2 makes one visible line of the picture.
    pub fn vdp2_draw_line(&mut self, line: u32) {
        let t = self.prof.is_some().then(tsc);
        crate::vdp2_render::render_line(&mut self.vdp2, &self.vdp1, line);
        if let (Some(t), Some(p)) = (t, self.prof.as_mut()) {
            p[0] += tsc() - t;
        }
    }

    // ---- interrupts -----------------------------------------------------------------------------------------

    /// The highest-priority interrupt asked of CPU `id`: its level and vector.
    fn compute_irq(&mut self, id: usize) -> Option<Irq> {
        let own = self.chip[id].pending().map(|(level, vector)| Irq { level, vector, scu: false });
        // The SCU's interrupt lines go to the master only; at equal levels they come first.
        let scu = if id == 0 {
            self.scu.pending().map(|(level, vector)| Irq { level, vector, scu: true })
        } else {
            None
        };
        if id == 0 && self.nmi {
            return Some(Irq { level: 16, vector: crate::sh2::VECTOR_NMI, scu: false });
        }
        match (scu, own) {
            (Some(s), Some(o)) => Some(if o.level > s.level { o } else { s }),
            (s, o) => s.or(o),
        }
    }

    /// The interrupt CPU `id` should take now if its mask allows, from a cache that is refreshed when something
    /// changed.
    pub fn irq(&mut self, id: usize) -> Option<Irq> {
        if self.irq_dirty[id] {
            self.irq_cache[id] = self.compute_irq(id);
            self.irq_dirty[id] = false;
        }
        self.irq_cache[id]
    }

    /// CPU `id` took the interrupt `level`/`vector`: whatever raised it is told.
    pub fn irq_taken(&mut self, id: usize, irq: Irq) {
        if irq.level == 16 {
            self.nmi = false;
        }
        if irq.scu {
            self.scu.accepted(irq.vector);
            if (0x40..0x60).contains(&irq.vector) {
                self.irq_counts[(irq.vector - 0x40) as usize] += 1;
            }
        }
        self.irq_dirty[id] = true;
    }

    /// Time has passed on CPU `id`'s clock: its on-chip timers count.
    /// The master's time: the SCU's timers and DSP and the SMPC's commands, whose finished effects are carried out.
    pub fn tick_master(&mut self, cycles: u32) {
        let t0 = self.prof.is_some().then(tsc);
        self.scu_tick(cycles);
        self.smpc.tick(cycles);
        let t1 = self.prof.is_some().then(tsc);
        self.sound_tick(cycles);
        let t2 = self.prof.is_some().then(tsc);
        if let (Some(t0), Some(t1), Some(t2), Some(p)) = (t0, t1, t2, self.prof.as_mut()) {
            p[3] += t1 - t0;
            p[2] += t2 - t1;
        }
        self.cd.tick(cycles);
        if self.cd.take_irq() {
            self.scu_raise(crate::scu::INT_EXTERNAL_0);
        }
        self.vdp1.tick(cycles);
        if std::mem::take(&mut self.vdp1.end_irq) {
            self.scu_raise(crate::scu::INT_SPRITE_END);
            self.scu_factor(crate::scu::Factor::SpriteEnd);
        }
        self.vdp2.advance(cycles);
        if !self.vdp2.events.is_empty() {
            let events = std::mem::take(&mut self.vdp2.events);
            for &(ev, line) in &events {
                match ev {
                    vdp2::EV_LINE => self.vdp2_draw_line(line),
                    vdp2::EV_HBLANK_IN => self.scu_hblank_in(),
                    vdp2::EV_VBLANK_IN => {
                        self.scu_raise(crate::scu::INT_VBLANK_IN);
                        self.scu_factor(crate::scu::Factor::VblankIn);
                    }
                    _ => {
                        self.scu_raise(crate::scu::INT_VBLANK_OUT);
                        self.scu_factor(crate::scu::Factor::VblankOut);
                        self.scu_frame_start();
                        if self.vdp1.frame_change() {
                            self.vdp1_draw();
                        }
                    }
                }
            }
            self.vdp2.events = events;
            self.vdp2.events.clear();
        }
        let fx = std::mem::take(&mut self.smpc.effects);
        if fx == 0 {
            return;
        }
        if fx & smpc::FX_INTERRUPT != 0 {
            self.scu_raise(crate::scu::INT_SYSTEM_MANAGER);
        }
        if fx & smpc::FX_SLAVE_ON != 0 {
            self.requests |= REQ_SLAVE_RESET;
        }
        if fx & smpc::FX_SLAVE_OFF != 0 {
            self.requests |= REQ_SLAVE_HALT;
        }
        if fx & smpc::FX_SYSTEM_RESET != 0 {
            self.requests |= REQ_SYSTEM_RESET;
        }
        if fx & smpc::FX_NMI != 0 {
            self.nmi = true;
            self.irq_dirty[0] = true;
        }
        if fx & smpc::FX_SOUND_ON != 0 {
            self.sound_cpu_on();
        }
        if fx & smpc::FX_SOUND_OFF != 0 {
            self.sound_on = false;
        }
        if fx & smpc::FX_CD_ON != 0 {
            self.cd_on = true;
        }
        if fx & smpc::FX_CD_OFF != 0 {
            self.cd_on = false;
        }
    }

    pub fn tick_chip(&mut self, id: usize, cycles: u32) {
        self.chip[id].run_timers(cycles);
        self.irq_dirty[id] = true;
    }
}

/// A read of a block of 16-bit registers at any width.
fn reg16(size: u32, a: u32, read: impl Fn(u32) -> u16) -> u32 {
    match size {
        1 => {
            let w = u32::from(read(a & !1));
            if a & 1 == 0 { w >> 8 } else { w & 0xff }
        }
        2 => u32::from(read(a)),
        _ => u32::from(read(a)) << 16 | u32::from(read(a + 2)),
    }
}

/// A write to a block of 16-bit registers at any width (a byte write sets that byte of the register and keeps the
/// other).
fn reg16_write(size: u32, a: u32, v: u32, read: impl Fn(u32) -> u16, mut write: impl FnMut(u32, u16)) {
    match size {
        1 => {
            let old = read(a & !1);
            let new = if a & 1 == 0 { (old & 0x00ff) | (v as u16) << 8 } else { (old & 0xff00) | (v as u16 & 0xff) };
            write(a & !1, new);
        }
        2 => write(a, v as u16),
        _ => {
            write(a, (v >> 16) as u16);
            write(a + 2, v as u16);
        }
    }
}

/// A read of `size` bytes from big-endian memory.
#[inline]
pub(crate) fn load(mem: &[u8], off: usize, size: u32) -> u32 {
    match size {
        1 => u32::from(mem[off]),
        2 => u32::from(u16::from_be_bytes([mem[off & !1], mem[(off & !1) + 1]])),
        _ => {
            let o = off & !3;
            u32::from_be_bytes([mem[o], mem[o + 1], mem[o + 2], mem[o + 3]])
        }
    }
}

#[inline]
pub(crate) fn store(mem: &mut [u8], off: usize, size: u32, value: u32) {
    match size {
        1 => mem[off] = value as u8,
        2 => {
            let o = off & !1;
            mem[o..o + 2].copy_from_slice(&(value as u16).to_be_bytes());
        }
        _ => {
            let o = off & !3;
            mem[o..o + 4].copy_from_slice(&value.to_be_bytes());
        }
    }
}

/// The backup RAM answers on odd addresses only: byte `n` of the RAM is at `0x00180001 + 2n`.
fn backup_load(mem: &[u8], a: u32, size: u32) -> u32 {
    let at = |a: u32| mem[((a >> 1) as usize) & (BACKUP_SIZE - 1)];
    let mut v = 0u32;
    let base = a & !(size - 1);
    for i in 0..size {
        let addr = base + i;
        v = (v << 8) | if addr & 1 == 1 { u32::from(at(addr)) } else { 0xff };
    }
    v
}

fn backup_store(mem: &mut [u8], a: u32, size: u32, value: u32) {
    let base = a & !(size - 1);
    for i in 0..size {
        let addr = base + i;
        if addr & 1 == 1 {
            mem[((addr >> 1) as usize) & (BACKUP_SIZE - 1)] = (value >> (8 * (size - 1 - i))) as u8;
        }
    }
}

/// The bus as one CPU sees it.
pub struct CpuBus<'a> {
    pub hw: &'a mut Hw,
    pub id: usize,
}

impl Bus for CpuBus<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        self.hw.read(self.id, addr, 1) as u8
    }
    fn read16(&mut self, addr: u32) -> u16 {
        self.hw.read(self.id, addr, 2) as u16
    }
    fn read32(&mut self, addr: u32) -> u32 {
        self.hw.read(self.id, addr, 4)
    }
    fn write8(&mut self, addr: u32, value: u8) {
        self.hw.write(self.id, addr, 1, u32::from(value));
    }
    fn write16(&mut self, addr: u32, value: u16) {
        self.hw.write(self.id, addr, 2, u32::from(value));
    }
    fn write32(&mut self, addr: u32, value: u32) {
        self.hw.write(self.id, addr, 4, value);
    }
}

pub struct Saturn {
    pub cpu: [Sh2; 2],
    pub hw: Hw,
    /// Cycles each CPU has run, for keeping the two on one clock.
    pub clock: [u64; 2],
    /// The stack the disc's header gives the slave.
    pub slave_stack: u32,
    /// How the last BIOS trap ended, when it was not a plain return.
    pub last_trap: Option<crate::bios::Trap>,
    /// When set, how often the master executed each program counter (for seeing what a loop does).
    pub trace_pcs: Option<std::collections::BTreeMap<u32, u32>>,
    /// The last program counters of the master, oldest first once full: (ring, next slot).
    pub pc_ring: Option<(Vec<u32>, usize)>,
    /// Stop when an instruction of the master first puts this value in a register: (value, hit).
    pub watch_reg: Option<u32>,
    /// The hit: the instruction's address, the registers before and after.
    pub reg_hit: Option<(u32, [u32; 16], [u32; 16])>,
}

impl Default for Saturn {
    fn default() -> Self {
        Self::new()
    }
}

impl Saturn {
    pub fn new() -> Self {
        Self { cpu: [Sh2::new(), Sh2::new()], hw: Hw::new(), clock: [0; 2], slave_stack: 0x0600_1e00, last_trap: None, trace_pcs: None, pc_ring: None, watch_reg: None, reg_hit: None }
    }

    /// Bytes into memory, for loaders and tests; it costs the CPUs no time.
    pub fn poke(&mut self, addr: u32, bytes: &[u8]) {
        let waits = self.hw.waits;
        for (i, b) in bytes.iter().enumerate() {
            self.hw.write(0, addr + i as u32, 1, u32::from(*b));
        }
        self.hw.waits = waits;
    }

    pub fn peek32(&mut self, addr: u32) -> u32 {
        let waits = self.hw.waits;
        let v = self.hw.read(0, addr, 4);
        self.hw.waits = waits;
        v
    }

    /// Runs CPU `id` for at least `budget` cycles (an instruction is never split) and returns the cycles spent.
    fn run_cpu(&mut self, id: usize, budget: u32) -> u32 {
        let mut spent = 0u32;
        // the debugging aids look at every instruction: one test a slice says whether any is on
        let debug = id == 0 && (self.trace_pcs.is_some() || self.pc_ring.is_some() || self.watch_reg.is_some());
        while spent < budget {
            let mut cycles = 0;
            {
                let (cpu, hw) = (&mut self.cpu[id], &mut self.hw);
                if let Some(irq) = hw.irq(id)
                    && irq.level > cpu.mask()
                {
                    let mut bus = CpuBus { hw, id };
                    if let Some(c) = cpu.interrupt(&mut bus, irq.level, irq.vector) {
                        cycles += c;
                        hw.irq_taken(id, irq);
                    }
                }
            }
            let pc = self.cpu[id].pc;
            if debug {
                if let Some(t) = self.trace_pcs.as_mut() {
                    *t.entry(pc).or_default() += 1;
                }
                if let Some((ring, at)) = self.pc_ring.as_mut() {
                    ring[*at] = pc;
                    *at = (*at + 1) % ring.len();
                }
            }
            let rom = pc & 0xdff8_0000 == 0;
            if rom && !self.cpu[id].sleeping && (crate::bios::TRAP_BASE..crate::bios::TRAP_END).contains(&(pc & 0x7_ffff)) {
                let (c, r) = self.trap(id, ((pc & 0x7_ffff) - crate::bios::TRAP_BASE) / 4);
                if r != crate::bios::Trap::Handled {
                    self.last_trap = Some(r);
                }
                cycles += c;
            } else {
                let (cpu, hw) = (&mut self.cpu[id], &mut self.hw);
                let mut bus = CpuBus { hw, id };
                if let (true, Some(v)) = (debug, self.watch_reg) {
                    let before = cpu.r;
                    cycles += cpu.step(&mut bus);
                    if cpu.r.contains(&v) && !before.contains(&v) {
                        self.reg_hit = Some((pc, before, cpu.r));
                        self.watch_reg = None;
                        hw.unmapped_hit = true;
                    }
                } else {
                    cycles += cpu.step(&mut bus);
                }
            }
            let hw = &mut self.hw;
            cycles += std::mem::take(&mut hw.waits[id]);
            cycles += std::mem::take(&mut hw.chip[id].stall);
            hw.chip[id].cycle += u64::from(cycles);
            spent += cycles;
        }
        let hw = &mut self.hw;
        hw.tick_chip(id, spent);
        if id == 0 {
            hw.tick_master(spent);
        }
        spent
    }

    // ---- what a host uses ---------------------------------------------------------------------------------------

    /// Runs until the picture of one more frame is complete (the next VBlank-IN).
    pub fn run_frame(&mut self) {
        let frames = self.hw.vdp2.frames;
        let mut guard = 0;
        while self.hw.vdp2.frames == frames && guard < 4000 {
            self.run(512);
            guard += 1;
            if self.hw.unmapped_hit {
                self.hw.unmapped_hit = false;
            }
        }
    }

    /// The picture: 0x00RRGGBB pixels, width and height.
    pub fn frame(&self) -> (&[u32], u32, u32) {
        let (w, h) = self.hw.vdp2.frame_size;
        (&self.hw.vdp2.frame, w, h)
    }

    /// The sound made since the last call, 44.1 kHz stereo.
    pub fn take_audio(&mut self) -> Vec<[i16; 2]> {
        std::mem::take(&mut self.hw.scsp.out)
    }

    /// A pad's pressed buttons (`smpc::pad` bits) on port 0 or 1.
    pub fn set_pad(&mut self, port: usize, buttons: u16) {
        self.hw.smpc.pads[port & 1] = buttons;
    }

    /// The disc in the drive (the machine is not restarted: call [`Saturn::boot`] to start it).
    pub fn insert_disc(&mut self, disc: Option<Box<dyn crate::disc::Disc>>) {
        self.hw.cd.insert(disc);
    }

    /// The internal backup RAM, 32 KB of one byte in two, for the host to keep between runs.
    pub fn backup_ram(&self) -> &[u8] {
        &self.hw.backup[..]
    }

    pub fn load_backup_ram(&mut self, bytes: &[u8]) {
        let n = bytes.len().min(self.hw.backup.len());
        self.hw.backup[..n].copy_from_slice(&bytes[..n]);
    }

    /// The whole machine as bytes (not the disc, which the host puts back, nor the picture and sound made so far).
    pub fn save_state(&self) -> Vec<u8> {
        use savestate::State;
        let mut out = Vec::new();
        self.cpu[0].save(&mut out);
        self.cpu[1].save(&mut out);
        self.hw.save(&mut out);
        self.clock.save(&mut out);
        self.slave_stack.save(&mut out);
        out
    }

    /// Loads a state saved by [`Saturn::save_state`] over a machine that has the same disc in (the BIOS region is
    /// laid out again first: it is code, not state).
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), savestate::BadState> {
        use savestate::State;
        self.hw.bios_init();
        let mut input = bytes;
        self.cpu[0].load(&mut input)?;
        self.cpu[1].load(&mut input)?;
        self.hw.load(&mut input)?;
        self.clock.load(&mut input)?;
        self.slave_stack.load(&mut input)?;
        self.hw.irq_dirty = [true; 2];
        Ok(())
    }

    /// Both CPUs for `cycles` of the machine's clock, in alternating slices. The slave runs only while the SMPC
    /// has it switched on.
    pub fn run(&mut self, cycles: u64) {
        let end = self.clock[0] + cycles;
        while self.clock[0] < end {
            let t = self.hw.prof.is_some().then(tsc);
            let spent = self.run_cpu(0, SLICE);
            if let (Some(t), Some(p)) = (t, self.hw.prof.as_mut()) {
                p[4] += tsc() - t;
            }
            self.clock[0] += u64::from(spent);
            self.service_requests();
            if self.hw.unmapped_hit {
                break;
            }
            if self.hw.slave_on {
                self.start_waiting_slave();
                while self.clock[1] < self.clock[0] {
                    let t = self.hw.prof.is_some().then(tsc);
                    let spent = self.run_cpu(1, SLICE);
                    if let (Some(t), Some(p)) = (t, self.hw.prof.as_mut()) {
                        p[5] += tsc() - t;
                    }
                    self.clock[1] += u64::from(spent);
                }
            } else {
                self.clock[1] = self.clock[0];
            }
        }
    }

    fn service_requests(&mut self) {
        let req = std::mem::take(&mut self.hw.requests);
        if req & REQ_SLAVE_RESET != 0 {
            self.reset_slave();
            self.hw.slave_on = true;
            self.clock[1] = self.clock[0];
        }
        if req & REQ_SLAVE_HALT != 0 {
            self.hw.slave_on = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tiny assembler for the test programs: just what they need.
    mod asm {
        pub fn movi(n: u16, i: i8) -> u16 {
            0xe000 | n << 8 | u16::from(i as u8)
        }
        /// MOV.L @(disp,PC),Rn: `disp` is in longwords from the (4-aligned) PC + 4.
        pub fn movl_pc(n: u16, disp: u16) -> u16 {
            0xd000 | n << 8 | disp
        }
        pub fn movl_store(n: u16, m: u16) -> u16 {
            0x2002 | n << 8 | m << 4 // MOV.L Rm,@Rn
        }
        pub fn movb_store(n: u16, m: u16) -> u16 {
            0x2000 | n << 8 | m << 4
        }
        pub fn movl_load(n: u16, m: u16) -> u16 {
            0x6002 | n << 8 | m << 4 // MOV.L @Rm,Rn
        }
        pub fn addi(n: u16, i: i8) -> u16 {
            0x7000 | n << 8 | u16::from(i as u8)
        }
        pub fn dt(n: u16) -> u16 {
            0x4010 | n << 8
        }
        pub fn bf(d: i8) -> u16 {
            0x8b00 | u16::from(d as u8)
        }
        pub const NOP: u16 = 0x0009;
        pub const RTE: u16 = 0x002b;
        pub const SLEEP: u16 = 0x001b;
        pub fn bra(d: i16) -> u16 {
            0xa000 | (d as u16 & 0xfff)
        }
    }
    use asm::*;

    fn words(ws: &[u16]) -> Vec<u8> {
        ws.iter().flat_map(|w| w.to_be_bytes()).collect()
    }

    #[test]
    fn ram_is_big_endian_and_mirrored() {
        let mut s = Saturn::new();
        s.hw.write(0, 0x0600_0010, 4, 0x1122_3344);
        assert_eq!(s.hw.read(0, 0x0600_0010, 1), 0x11);
        assert_eq!(s.hw.read(0, 0x0600_0013, 1), 0x44);
        assert_eq!(s.hw.read(0, 0x0600_0012, 2), 0x3344);
        // the uncached mirror, and the 1 MB mirrors through the 32 MB window
        assert_eq!(s.hw.read(0, 0x2600_0010, 4), 0x1122_3344);
        assert_eq!(s.hw.read(0, 0x0610_0010, 4), 0x1122_3344);
        s.hw.write(0, 0x0020_0000, 2, 0xabcd);
        assert_eq!(s.hw.read(0, 0x0030_0000, 2), 0xabcd);
    }

    #[test]
    fn backup_ram_uses_the_odd_bytes() {
        let mut s = Saturn::new();
        s.hw.write(0, 0x0018_0001, 1, 0x5a);
        s.hw.write(0, 0x0018_0003, 1, 0xa5);
        assert_eq!(s.hw.read(0, 0x0018_0001, 1), 0x5a);
        assert_eq!(s.hw.read(0, 0x0018_0003, 1), 0xa5);
        assert_eq!(s.hw.read(0, 0x0018_0002, 1), 0xff, "even bytes are not there");
        assert_eq!(s.hw.read(0, 0x0018_0000, 2), 0xff5a, "a word shows the odd byte in its low half");
        assert_eq!(s.hw.backup[0], 0x5a);
    }

    #[test]
    fn a_program_runs_from_work_ram() {
        // r1 = 10; r0 = 0; loop: r0 += 3; dt r1; bf loop; store r0 at 0x06001000
        let mut s = Saturn::new();
        let prog = [
            movi(1, 10),
            movi(0, 0),
            addi(0, 3),
            dt(1),
            bf(-4),
            movl_pc(2, 1), // r2 = 0x06001000 (the literal two words after the SLEEP... aligned)
            movl_store(2, 0),
            SLEEP,
            0x0600,
            0x1000,
        ];
        s.poke(0x0600_0000, &words(&prog));
        s.cpu[0].pc = 0x0600_0000;
        s.run(400);
        assert_eq!(s.peek32(0x0600_1000), 30);
        assert!(s.cpu[0].sleeping);
    }

    #[test]
    fn the_free_running_timer_interrupts_the_cpu() {
        let mut s = Saturn::new();
        // vector 0x45 at VBR 0x06000000 -> handler at 0x06000400
        s.hw.write(0, 0x0600_0000 + 0x45 * 4, 4, 0x0600_0400);
        // The handler counts at 0x06001000 and clears the compare flag (reads FTCSR, writes it back with only
        // CCLRA set), then returns.
        let handler = [
            movl_pc(1, 5), // r1 = 0x06001000
            movl_load(2, 1),
            addi(2, 1),
            movl_store(1, 2),
            movl_pc(3, 4), // r3 = 0xFFFFFE11, the FTCSR
            0x6030,        // MOV.B @r3,r0
            movi(0, 1),
            movb_store(3, 0),
            RTE,
            NOP,
        ];
        let mut bytes = words(&handler);
        bytes.resize(24, 0);
        bytes.extend_from_slice(&0x0600_1000u32.to_be_bytes());
        bytes.extend_from_slice(&0xffff_fe11u32.to_be_bytes());
        s.poke(0x0600_0400, &bytes);
        // OCRA = 4 with CCLRA, OCIAE, FOCV = 0x45, FRT at level 3.
        s.hw.chip[0].write(0x14, 2, 4);
        s.hw.chip[0].write(0x11, 1, 1);
        s.hw.chip[0].write(0x10, 1, 0x08);
        s.hw.chip[0].write(0x66, 2, 0x0045);
        s.hw.chip[0].write(0x60, 2, 0x0300);
        s.cpu[0].vbr = 0x0600_0000;
        s.cpu[0].sr = 0;
        s.cpu[0].r[15] = 0x0600_8000;
        s.poke(0x0600_0100, &words(&[bra(-2), NOP]));
        s.cpu[0].pc = 0x0600_0100;
        s.run(2000);
        let n = s.peek32(0x0600_1000);
        assert!((10..=60).contains(&n), "the handler ran {n} times");
        assert_eq!(s.cpu[0].mask(), 0, "back at the main loop's mask");
    }

    #[test]
    fn the_masters_minit_triggers_the_slaves_input_capture_and_the_slaves_sinit_the_masters() {
        let mut s = Saturn::new();
        s.hw.write(0, 0x2100_0000, 2, 0);
        assert_eq!(s.hw.chip[1].ftcsr & 0x80, 0x80);
        assert_eq!(s.hw.chip[0].ftcsr & 0x80, 0);
        s.hw.write(1, 0x2180_0000, 2, 0);
        assert_eq!(s.hw.chip[0].ftcsr & 0x80, 0x80);
    }

    #[test]
    fn the_dmac_copies_memory() {
        let mut s = Saturn::new();
        for i in 0..8u32 {
            s.hw.write(0, 0x0600_2000 + i * 4, 4, 0x100 + i);
        }
        let chip = &mut s.hw.chip[0];
        chip.write(0x180, 4, 0x0600_2000);
        chip.write(0x184, 4, 0x0020_0000);
        chip.write(0x188, 4, 8);
        chip.write(0x1b0, 4, 1);
        // long transfers, both addresses incrementing, auto request, enabled
        s.hw.write(0, 0xffff_ff8c, 4, 1 | 0x200 | 2 << 10 | 1 << 12 | 1 << 14);
        for i in 0..8u32 {
            assert_eq!(s.hw.read(0, 0x0020_0000 + i * 4, 4), 0x100 + i);
        }
        assert_eq!(s.hw.chip[0].chcr[0] & 2, 2, "TE");
        assert_eq!(s.hw.chip[0].tcr_dma[0], 0);
    }

    #[test]
    fn the_smpc_switches_the_slave_on_and_interrupts_through_the_scu() {
        let mut s = Saturn::new();
        s.cpu[0].pc = 0x0600_0100;
        s.poke(0x0600_0100, &words(&[bra(-2), NOP]));
        s.cpu[0].sr = 0xf0; // masked: the interrupt stays pending in the SCU
        s.hw.write(0, 0x2010_0063, 1, 1); // SF = 1
        s.hw.write(0, 0x2010_001f, 1, 0x02); // COMREG = SSHON
        assert_eq!(s.hw.read(0, 0x2010_0063, 1), 1);
        s.run(3000);
        assert!(s.hw.slave_on);
        assert_eq!(s.hw.read(0, 0x2010_0063, 1), 0, "SF is clear again");
        assert_ne!(s.hw.scu.ist & (1 << crate::scu::INT_SYSTEM_MANAGER), 0);
        // a halfword read at the even address of a register sees it in its low byte
        assert_eq!(s.hw.read(0, 0x2010_0060, 2), u32::from(s.hw.smpc.read(48)));
    }

    #[test]
    fn the_smpc_nmi_reaches_the_master_even_when_masked() {
        let mut s = Saturn::new();
        s.hw.write(0, 0x0600_0000 + 11 * 4, 4, 0x0600_0400);
        s.poke(0x0600_0400, &words(&[SLEEP]));
        s.cpu[0].vbr = 0x0600_0000;
        s.cpu[0].sr = 0xf0;
        s.cpu[0].r[15] = 0x0600_8000;
        s.poke(0x0600_0100, &words(&[bra(-2), NOP]));
        s.cpu[0].pc = 0x0600_0100;
        s.hw.write(0, 0x2010_0063, 1, 1);
        s.hw.write(0, 0x2010_001f, 1, 0x18); // NMIREQ
        s.run(3000);
        assert!(s.cpu[0].sleeping, "the handler ran");
    }

    #[test]
    fn a_saved_state_resumes_exactly_where_it_was() {
        use crate::disc::{MemDisc, tests::test_iso};
        let build = || {
            let mut s = Saturn::new();
            s.hw.cd.insert(Some(Box::new(MemDisc::new(test_iso()))));
            // a counter loop in work RAM-H
            s.poke(0x0600_0100, &words(&[movi(1, 0), addi(1, 1), 0xaffd, NOP]));
            s.cpu[0].pc = 0x0600_0100;
            s.cpu[0].sr = 0xf0;
            s
        };
        let mut a = build();
        // some CD, SCSP and SCU state to carry
        a.hw.cd.write16(0x18, 0x3000);
        a.hw.cd.write16(0x24, 0);
        a.hw.scsp.write16(0x400, 9);
        a.hw.scsp.ram_write(0x100, 4, 0xdead_beef);
        a.hw.scu.ims = 0x1234;
        a.run(5000);
        let state = a.save_state();
        let mut b = build();
        b.load_state(&state).unwrap();
        assert_eq!(b.cpu[0].r[1], a.cpu[0].r[1]);
        assert_eq!(b.cpu[0].pc, a.cpu[0].pc);
        assert_eq!(b.hw.scsp.ram_read(0x100, 4), 0xdead_beef);
        assert_eq!(b.hw.scu.ims, 0x1234);
        assert_eq!(b.hw.scsp.read16(0x400), 9);
        // both go on the same way
        a.run(3000);
        b.run(3000);
        assert_eq!(b.cpu[0].r[1], a.cpu[0].r[1]);
        assert_eq!(b.save_state(), a.save_state());
        // a cut-short state is refused
        assert!(build().load_state(&state[..state.len() / 2]).is_err());
    }

    #[test]
    fn the_cd_blocks_buffers_survive_a_state() {
        use crate::disc::{MemDisc, tests::test_iso};
        use savestate::State;
        let mut cd = crate::cdblock::CdBlock::new();
        cd.insert(Some(Box::new(MemDisc::new(test_iso()))));
        cd.write16(0x0c, 0xffff);
        let cmd = |cd: &mut crate::cdblock::CdBlock, c: [u16; 4]| {
            for (i, v) in c.iter().enumerate() {
                cd.write16(0x18 + 4 * i as u32, *v);
            }
            cd.tick(10_000);
        };
        cmd(&mut cd, [0x3000, 0, 0, 0]);
        cmd(&mut cd, [0x1080, 169, 0x0080, 2]);
        cd.tick(1_000_000);
        cmd(&mut cd, [0x5100, 0, 0, 0]);
        assert_eq!(cd.read16(0x24), 2);
        let mut bytes = Vec::new();
        cd.save(&mut bytes);
        let mut other = crate::cdblock::CdBlock::new();
        other.insert(Some(Box::new(MemDisc::new(test_iso()))));
        other.load(&mut &bytes[..]).unwrap();
        cmd(&mut other, [0x5100, 0, 0, 0]);
        assert_eq!(other.read16(0x24), 2);
        cmd(&mut other, [0x6100, 0, 0, 2]);
        assert_eq!(other.read_dtr32() >> 24, 19, "the sector data came back");
    }

    #[test]
    fn the_slave_runs_only_when_it_is_switched_on() {
        let mut s = Saturn::new();
        s.poke(0x0600_0000, &words(&[movi(0, 7), SLEEP, NOP]));
        s.cpu[1].pc = 0x0600_0000;
        s.run(200);
        assert_eq!(s.cpu[1].r[0], 0);
        s.hw.requests |= REQ_SLAVE_RESET;
        s.run(24);
        // the reset starts the slave at its vector, which here is address 0 of an empty BIOS: it stays idle
        assert!(s.hw.slave_on);
    }
}
