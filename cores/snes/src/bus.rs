use crate::{
    apu::Apu,
    cart::{Cart, Region},
    cpu,
    gun::Gun,
    ppu::Ppu,
};
use savestate::state;

const LINE_CLOCKS: u16 = 1364;
const HBLANK: u16 = 1096;
const REFRESH: u16 = 538;
const DMA_OFFSETS: [&[u8]; 8] = [
    &[0],
    &[0, 1],
    &[0, 0],
    &[0, 0, 1, 1],
    &[0, 1, 2, 3],
    &[0, 1, 0, 1],
    &[0, 0],
    &[0, 0, 1, 1],
];

#[derive(Clone)]
pub(crate) struct Bus {
    pub cart: Cart,
    /// The PPU's drawing thread, when it has one: no part of the state.
    /// Before the PPU, so that it is dropped (and has drawn what it was
    /// sent) while the canvas it draws into still exists.
    pub video: crate::video::VideoSlot,
    pub ppu: Ppu,
    pub wram: Vec<u8>,
    waddr: u32,
    open: u8,
    pub clocks: u64,
    pub frames: u64,
    h: u16,
    v: u16,
    // Derived deadline for the next video, IRQ, math or joypad event.
    // Rebuilt after loading a state; ordinary bus cycles only compare h.
    event_h: u16,
    nmitimen: u8,
    nmi_flag: bool,
    pub nmi_pending: bool,
    pub irq: bool,
    htime: u16,
    vtime: u16,
    wrio: u8,
    fast: bool,
    multiplicand: u8,
    dividend: u16,
    quotient: u16,
    product: u16,
    math_until: u64,
    math_quotient: u16,
    math_product: u16,
    pub buttons: [u16; 2],
    joy_strobe: bool,
    joy_shift: [u16; 2],
    joy_result: [u16; 2],
    joy_pending: [u16; 2],
    joy_until: u64,
    /// A Super Multitap in port 2, while plugged in. Saved after the rest of
    /// a state (Snes::save_state), so states from before it still load.
    pub tap: Multitap,
    /// A mouse in port 1 or 2, while plugged in; saved after the multitap.
    pub mouse: Mouse,
    /// Optional port 2 receiver, saved as a named record after the mouse.
    pub gun: Gun,
    dma: [[u8; 16]; 8],
    pub dma_pending: u8,
    dma_active: u8,
    dma_phase: u8,    // 0 = idle, 1 = channel setup, 2 = data byte
    dma_channel: u8,  // 8 when no channel has begun
    dma_index: u8,    // B-bus pattern position, modulo four
    hdma_pending: u8, // setup/transfer deferred to the next DMA byte boundary
    hdma_enable: u8,
    // End-of-table flags are independent of HDMAEN: a channel can be
    // enabled after frame setup using software-initialized A2A/NTRL.
    hdma_completed: u8,
    hdma_transfer: [bool; 8],
    pub apu: Apu,
    pub msu: Option<Box<crate::Msu1>>,
}

/// A Super Multitap (Multiplayer 5) in port 2: pads 2 to 5, two at a time
/// on the port's two data lines, the pair chosen by WRIO bit 7 (IOBit): set,
/// pads 2 and 3; clear, pads 4 and 5 (fullsnes, SNES Controllers
/// Multiplayer 5). The latch reaches all four pads, the clock only the pair
/// chosen. While the latch is high the second line reads 1, which is how a
/// game finds it; the automatic read puts pad 3 in JOY4.
#[derive(Clone, Default)]
pub struct Multitap {
    pub plugged: bool,
    /// Pads 3, 4 and 5's buttons; pad 2's are Bus::buttons[1].
    pub buttons: [u16; 3],
    /// The four pads' shift registers, pads 2 to 5.
    shift: [u16; 4],
    /// JOY3 and JOY4 as the automatic read left them, and as it will.
    result: [u16; 2],
    pending: [u16; 2],
}

state!(Multitap { plugged, buttons, shift, result, pending });

impl Multitap {
    /// As plugged in, the pads held as they are, nothing latched or read.
    pub fn emptied(&self) -> Multitap {
        Multitap { plugged: self.plugged, buttons: self.buttons, ..Default::default() }
    }
}

/// A Super NES Mouse in port 1 or 2 (fullsnes, SNES Controllers Mouse): 32
/// bits, the first 16 a pad's report with the right and left buttons, the
/// sensitivity and ID 0001, then each axis as a direction bit (up, left) and
/// a 7-bit count. The latch's rising edge takes the motion so far and resets
/// it; a clock while the latch is high steps the sensitivity 0, 1, 2, which
/// scales the counts by 1, 1.5 and 2 up to 127, as bsnes does.
#[derive(Clone, Default)]
pub struct Mouse {
    /// The port, 0 or 1, while plugged in.
    pub port: Option<u8>,
    pub left: bool,
    pub right: bool,
    /// Motion since the last latch, right and down positive.
    pub x: i32,
    pub y: i32,
    speed: u8,
    /// The 32 bits as latched, and as left to read (1s after them).
    report: u32,
    shift: u32,
}

state!(Mouse { port, left, right, x, y, speed, report, shift });

impl Mouse {
    /// As plugged in, its buttons as they are, nothing moved or latched.
    pub fn emptied(&self) -> Mouse {
        Mouse { port: self.port, left: self.left, right: self.right, ..Default::default() }
    }

    fn latch(&mut self) {
        let count = |v: i32| {
            let v = v.unsigned_abs();
            match self.speed {
                1 => v * 3 / 2,
                2 => v * 2,
                _ => v,
            }
            .min(127)
        };
        self.report = u32::from(self.right) << 23
            | u32::from(self.left) << 22
            | 1 << 16
            | u32::from(self.y < 0) << 15
            | count(self.y) << 8
            | u32::from(self.x < 0) << 7
            | count(self.x);
        (self.x, self.y) = (0, 0);
        self.release();
    }

    /// The latch's falling edge: the bits read from the first, with the
    /// sensitivity as it is now.
    fn release(&mut self) {
        self.report = self.report & !(3 << 20) | u32::from(self.speed) << 20;
        self.shift = self.report;
    }

    fn read(&mut self, latched: bool) -> u8 {
        if latched {
            self.speed = (self.speed + 1) % 3;
            return 0;
        }
        let bit = (self.shift >> 31) as u8;
        self.shift = self.shift << 1 | 1;
        bit
    }
}

state!(Bus {
    cart,
    ppu,
    wram,
    waddr,
    open,
    clocks,
    frames,
    h,
    v,
    nmitimen,
    nmi_flag,
    nmi_pending,
    irq,
    htime,
    vtime,
    wrio,
    fast,
    multiplicand,
    dividend,
    quotient,
    product,
    math_until,
    math_quotient,
    math_product,
    buttons,
    joy_strobe,
    joy_shift,
    joy_result,
    joy_pending,
    joy_until,
    dma,
    dma_pending,
    dma_active,
    dma_phase,
    dma_channel,
    dma_index,
    hdma_pending,
    hdma_enable,
    hdma_completed,
    hdma_transfer,
    apu
});

impl Bus {
    pub fn new(cart: Cart) -> Self {
        Self {
            cart,
            ppu: Ppu::new(),
            video: Default::default(),
            wram: vec![0; 0x20000],
            waddr: 0,
            open: 0,
            clocks: 0,
            frames: 0,
            h: 0,
            v: 0,
            event_h: 4,
            nmitimen: 0,
            nmi_flag: false,
            nmi_pending: false,
            irq: false,
            htime: 0x1ff,
            vtime: 0x1ff,
            wrio: 0xff,
            fast: false,
            multiplicand: 0xff,
            dividend: 0xffff,
            quotient: 0,
            product: 0,
            math_until: 0,
            math_quotient: 0,
            math_product: 0,
            buttons: [0; 2],
            tap: Multitap::default(),
            mouse: Mouse::default(),
            gun: Gun::None,
            joy_strobe: false,
            joy_shift: [0; 2],
            joy_result: [0; 2],
            joy_pending: [0; 2],
            joy_until: 0,
            dma: [[0xff; 16]; 8],
            dma_pending: 0,
            dma_active: 0,
            dma_phase: 0,
            dma_channel: 8,
            dma_index: 0,
            hdma_pending: 0,
            hdma_enable: 0,
            hdma_completed: 0,
            hdma_transfer: [false; 8],
            apu: Apu::new(),
            msu: None,
        }
    }

    pub fn pal(&self) -> bool {
        self.cart.info.region == Region::Pal
    }
    /// Pads 2 to 5, on the multitap's sockets.
    fn tap_pads(&self) -> [u16; 4] {
        let [p3, p4, p5] = self.tap.buttons;
        [self.buttons[1], p3, p4, p5]
    }

    /// The multitap's pair on port 2's lines: 0 for pads 2 and 3, 2 for 4 and 5.
    fn tap_pair(&self) -> usize {
        if self.wrio & 0x80 != 0 { 0 } else { 2 }
    }

    /// The automatic read through a multitap: all four pads latched, the pair
    /// chosen read out, its second line's pad in JOY4 (and nothing on port
    /// 1's in JOY3); the other pair waits to be read by hand.
    fn auto_read_tap(&mut self) {
        if !self.tap.plugged {
            self.tap.pending = [0; 2];
            return;
        }
        let (pads, pair) = (self.tap_pads(), self.tap_pair());
        self.joy_pending[1] = pads[pair];
        self.tap.pending = [0, pads[pair + 1]];
        self.tap.shift = pads;
        self.tap.shift[pair] = 0xffff;
        self.tap.shift[pair + 1] = 0xffff;
    }

    pub fn valid_state(&self) -> bool {
        self.h < self.line_clocks()
            && self.v < self.lines()
            && self.waddr < 0x20000
            && self.htime < 512
            && self.vtime < 512
            && (self.math_until == 0 || self.math_until > self.clocks)
            && (self.joy_until == 0 || self.joy_until > self.clocks)
            && self.valid_dma()
            && self.cart.valid_state()
            && self.ppu.valid_state()
            && self.apu.valid_state()
            && self.mouse.port.is_none_or(|port| port < 2)
            && self.mouse.speed < 3
            && !(self.gun.connected() && (self.tap.plugged || self.mouse.port == Some(1)))
    }
    fn valid_dma(&self) -> bool {
        if self.hdma_pending != 0 || self.dma_index >= 4 {
            return false;
        }
        match self.dma_phase {
            0 => self.dma_active == 0 && self.dma_channel == 8 && self.dma_index == 0,
            1 => {
                self.dma_active != 0
                    && self.dma_pending == 0
                    && self.dma_channel == 8
                    && self.dma_index == 0
            }
            2 => {
                self.dma_active != 0
                    && self.dma_pending == 0
                    && u32::from(self.dma_channel) == self.dma_active.trailing_zeros()
            }
            _ => false,
        }
    }
    fn lines(&self) -> u16 {
        (if self.pal() { 312 } else { 262 }) + u16::from(self.ppu.interlace() && !self.ppu.field())
    }
    fn line_clocks(&self) -> u16 {
        if !self.pal() && !self.ppu.interlace() && self.ppu.field() && self.v == 240 {
            1360
        } else if self.pal() && self.ppu.interlace() && self.ppu.field() && self.v == 311 {
            1368
        } else {
            LINE_CLOCKS
        }
    }
    pub fn sync_apu(&mut self) {
        let hz = if self.pal() { 21_281_370 } else { 21_477_272 };
        // Split quotient/remainder to avoid overflow in long sessions.
        let half_hz = crate::apu::CLOCK_HZ * 2;
        let target = (self.clocks / hz) * half_hz
            + (self.clocks % hz) * half_hz / hz;
        let start = self.apu.bus.dsp.samples.len();
        self.apu.sync(target);
        if let Some(msu) = &mut self.msu {
            msu.mix(&mut self.apu.bus.dsp.samples[start..]);
        }
    }
    fn blank_line(&self) -> u16 {
        if self.ppu.regs[0x33] & 4 != 0 {
            240
        } else {
            225
        }
    }

    fn speed(&self, addr: u32) -> u32 {
        if addr & 0x408000 == 0 {
            match addr & 0xffff {
                0..=0x1fff | 0x6000..=0x7fff => 8,
                0x4000..=0x41ff => 12,
                _ => 6,
            }
        } else if self.fast && addr & 0x800000 != 0 {
            6
        } else {
            8
        }
    }

    fn wram_index(addr: u32) -> Option<usize> {
        if (0x7e0000..=0x7fffff).contains(&addr) {
            Some(addr as usize & 0x1ffff)
        } else if addr & 0x40e000 == 0 {
            Some(addr as usize & 0x1fff)
        } else {
            None
        }
    }

    /// The clock of the next event, if until then advancing time only moves
    /// the clock and nothing is under way that could interrupt the CPU.
    /// Without H/V IRQs, or HDMA that could write WRAM, the line's events
    /// before its end change nothing either: none touches WRAM or interrupts.
    /// They run where they fall, and take at most the refresh's 40 clocks and
    /// each HDMA channel's 64 (8, four bytes, a reload and an indirect address).
    /// Also the next event's clock: a turn measured between two events has
    /// no clocks taken from it.
    pub(crate) fn quiet_until(&self) -> Option<(u64, u64)> {
        if self.dma_pending != 0
            || self.dma_phase != 0
            || self.hdma_pending != 0
            || self.nmi_pending
            || self.irq
            || self.cart.irq()
            || self.cart.may_interrupt()
        {
            return None;
        }
        let event = self.event_h - self.h;
        let wram = (0..8).any(|c| {
            self.hdma_enable & (1 << c) != 0 && (self.dma[c][0] & 0x80 != 0 || (0x7d..=0x83).contains(&self.dma[c][1]))
        });
        let stolen = 40 + 64 * (self.hdma_enable & !self.hdma_completed).count_ones() as u16;
        let line = if self.nmitimen & 0x30 == 0 && !wram {
            (self.line_clocks() - self.h).saturating_sub(stolen)
        } else {
            0
        };
        Some((self.clocks + u64::from(event), self.clocks + u64::from(event.max(line))))
    }

    /// Time that `quiet_until` says passes quietly, within the line.
    pub(crate) fn pass(&mut self, clocks: u32) {
        let line = self.v;
        self.advance(clocks);
        debug_assert_eq!(self.v, line);
    }

    pub(crate) fn is_wram(addr: u32) -> bool {
        Self::wram_index(addr & 0xffffff).is_some()
    }

    pub fn peek(&self, addr: u32) -> u8 {
        let addr = addr & 0xffffff;
        if let Some(i) = Self::wram_index(addr) {
            self.wram[i]
        } else if addr & 0x40fff8 == 0x2000 && let Some(msu) = &self.msu {
            msu.peek(addr as u16)
        } else {
            self.cart.read(addr).unwrap_or(self.open)
        }
    }

    /// WRAM inline at the caller, the rest in `read_other`'s larger frame.
    #[inline(always)]
    pub fn read_raw(&mut self, addr: u32) -> u8 {
        let addr = addr & 0xffffff;
        let value = if let Some(i) = Self::wram_index(addr) {
            self.wram[i]
        } else {
            self.read_other(addr)
        };
        self.open = value;
        value
    }

    #[inline(never)]
    fn read_other(&mut self, addr: u32) -> u8 {
        if addr & 0x400000 == 0 && addr & 0xffff < 0x6000 {
            // The BS-X selects its MCC bits and SRAM pages by bank.
            if matches!(addr as u16, 0x2188..=0x2199 | 0x5000..=0x5fff) {
                return self.cart.satellite_io(addr, self.open, self.clocks);
            }
            self.sync_cart_io(addr as u16, false);
            self.io_read(addr as u16)
        } else {
            self.cart.read_cpu_synced(addr, self.clocks).unwrap_or(self.open)
        }
    }

    /// WRAM inline at the caller, the rest in `write_other`.
    #[inline(always)]
    pub fn write_raw(&mut self, addr: u32, value: u8) {
        let addr = addr & 0xffffff;
        self.open = value;
        if let Some(i) = Self::wram_index(addr) {
            self.wram[i] = value;
        } else {
            self.write_other(addr, value);
        }
    }

    #[inline(never)]
    fn write_other(&mut self, addr: u32, value: u8) {
        if addr & 0x400000 == 0 && addr & 0xffff < 0x6000 {
            if matches!(addr as u16, 0x2188..=0x2199 | 0x5000..=0x5fff)
                && self.cart.info.mapper == crate::Mapper::Satellaview
            {
                self.cart.sync(self.clocks);
                self.cart.write(addr, value);
                return;
            }
            self.sync_cart_io(addr as u16, true);
            self.io_write(addr as u16, value);
        } else {
            self.cart.sync(self.clocks);
            self.cart.write(addr, value);
        }
    }

    /// The cartridge's chip catches up before an I/O access that reaches it.
    #[inline]
    fn sync_cart_io(&mut self, addr: u16, write: bool) {
        if matches!(addr, 0x2200..=0x23ff | 0x3000..=0x38ff | 0x4300..=0x437f | 0x4800..=0x483f) {
            if write {
                self.cart.sync(self.clocks);
            } else {
                self.cart.sync_read(self.clocks);
            }
        }
    }

    /// The gun pulls the second controller's I/O line low at the beam
    /// position. Approximate the pulse width as one low-resolution dot.
    fn rdio(&self) -> u8 {
        if self.gun.beam(self.v) == Some(self.h & !3) && self.v < self.blank_line() {
            self.wrio & 0x7f
        } else {
            self.wrio
        }
    }

    fn latch_counters(&mut self) {
        self.ppu.latch_counters(self.h / 4, self.v);
        if let Some(video) = &self.video.0 {
            video.push(crate::video::Op::Latch(self.h / 4, self.v));
        }
    }

    fn io_read(&mut self, addr: u16) -> u8 {
        match addr {
            0x2000..=0x2007 => {
                if addr == 0x2000 && self.msu.is_some() {
                    self.sync_apu();
                }
                self.msu.as_mut().map_or(self.open, |msu| msu.read(addr))
            }
            0x2200..=0x23ff | 0x3000..=0x38ff | 0x4800..=0x483f => {
                self.cart.read_cpu(u32::from(addr)).unwrap_or(self.open)
            }
            // SLHV also uses port 2's I/O line. No new edge while low.
            0x2137 if self.rdio() & 0x80 == 0 => self.open,
            0x2100..=0x213f => {
                if let Some(video) = &self.video.0 {
                    // Drawing sets STAT77's sprite flags.
                    if addr & 0x3f == 0x3e {
                        self.ppu.set_sprite_flags(video.sprite_flags());
                    }
                    video.push(crate::video::Op::Read(addr as u8, self.h / 4, self.v, self.pal()));
                }
                self.ppu.read(addr as u8, self.h / 4, self.v, self.pal())
            }
            0x2140..=0x217f => {
                self.sync_apu();
                self.apu.bus.ports[usize::from(addr & 3)]
            }
            0x2180 => {
                let v = self.wram[self.waddr as usize];
                self.waddr = (self.waddr + 1) & 0x1ffff;
                v
            }
            0x4016 | 0x4017 if self.mouse.port == Some((addr & 1) as u8) => {
                (self.open & 0xfc) | self.mouse.read(self.joy_strobe) | if addr & 1 != 0 { 0x1c } else { 0 }
            }
            0x4017 if self.gun.connected() => {
                (self.open & 0xfc) | self.gun.read(self.joy_strobe) | 0x1c
            }
            0x4017 if self.tap.plugged => {
                let pair = self.tap_pair();
                let (d0, d1) = if self.joy_strobe {
                    (self.tap_pads()[pair] >> 15, 1)
                } else {
                    let shift = &mut self.tap.shift;
                    let bits = (shift[pair] >> 15, shift[pair + 1] >> 15);
                    shift[pair] = shift[pair] << 1 | 1;
                    shift[pair + 1] = shift[pair + 1] << 1 | 1;
                    bits
                };
                (self.open & 0xfc) | d0 as u8 | (d1 as u8) << 1 | 0x1c
            }
            0x4016 | 0x4017 => {
                let i = usize::from(addr & 1);
                let v = if self.joy_strobe {
                    self.buttons[i] >> 15
                } else {
                    self.joy_shift[i] >> 15
                };
                if !self.joy_strobe {
                    self.joy_shift[i] = self.joy_shift[i] << 1 | 1;
                }
                (self.open & 0xfc) | v as u8 | if i == 1 { 0x1c } else { 0 }
            }
            0x4210 => {
                let v = (self.open & 0x70) | 2 | if self.nmi_flag { 0x80 } else { 0 };
                self.nmi_flag = false;
                v
            }
            0x4211 => {
                let v = (self.open & 0x7f) | if self.irq { 0x80 } else { 0 };
                self.irq = false;
                v
            }
            0x4212 => {
                (self.open & 0x3e)
                    | if self.v >= self.blank_line() { 0x80 } else { 0 }
                    | if self.h < HBLANK && self.h >= 4 {
                        0
                    } else {
                        0x40
                    }
                    | u8::from(self.joy_until != 0)
            }
            0x4213 => self.rdio(),
            0x4214 => self.quotient as u8,
            0x4215 => (self.quotient >> 8) as u8,
            0x4216 => self.product as u8,
            0x4217 => (self.product >> 8) as u8,
            0x4218..=0x421b => {
                (self.joy_result[usize::from(addr - 0x4218) / 2] >> ((addr & 1) * 8)) as u8
            }
            0x421c..=0x421f => (self.tap.result[usize::from(addr - 0x421c) / 2] >> ((addr & 1) * 8)) as u8,
            0x4300..=0x437f => {
                let reg = usize::from(addr & 15);
                let reg = if reg == 15 { 11 } else { reg };
                if reg <= 11 {
                    self.dma[usize::from((addr >> 4) & 7)][reg]
                } else {
                    self.open
                }
            }
            0x2800 | 0x4840..=0x4842 => self.cart.rtc.as_mut()
                .and_then(|rtc| rtc.read(addr, self.clocks)).unwrap_or(self.open),
            _ => self.open,
        }
    }

    #[inline]
    fn write_ppu(&mut self, addr: u8, value: u8) {
        if addr == 0 && (value ^ self.ppu.regs[0]) & 0x8f != 0
            && self.h < HBLANK && self.v != 0 && self.v < self.blank_line()
        {
            self.ppu.display_change(self.h);
            if let Some(video) = &self.video.0 {
                video.push(crate::video::Op::DisplayChange(self.h));
            }
        }
        self.ppu.write(addr, value);
        if let Some(video) = &self.video.0 {
            video.push(crate::video::Op::Write(addr, value));
        }
    }

    fn write_wram_port(&mut self, value: u8) {
        self.wram[self.waddr as usize] = value;
        self.waddr = (self.waddr + 1) & 0x1ffff;
    }

    fn io_write(&mut self, addr: u16, value: u8) {
        match addr {
            0x2000..=0x2007 => {
                if addr >= 0x2005 && self.msu.is_some() {
                    self.sync_apu();
                }
                if let Some(msu) = &mut self.msu {
                    msu.write(addr, value);
                }
            }
            0x2200..=0x23ff | 0x3000..=0x38ff | 0x4800..=0x483f => self.cart.write(u32::from(addr), value),
            0x2100..=0x2133 => self.write_ppu(addr as u8, value),
            0x2140..=0x217f => {
                self.sync_apu();
                self.apu.bus.input[usize::from(addr & 3)] = value;
            }
            0x2180 => self.write_wram_port(value),
            0x2181..=0x2183 => {
                let shift = (addr - 0x2181) * 8;
                self.waddr =
                    ((self.waddr & !(0xff << shift)) | (u32::from(value) << shift)) & 0x1ffff;
            }
            0x4016 => {
                let strobe = value & 1 != 0;
                if strobe && !self.joy_strobe && self.gun.connected() {
                    self.gun.latch();
                    self.schedule_event();
                }
                if self.mouse.port.is_some() && strobe != self.joy_strobe {
                    if strobe {
                        self.mouse.latch();
                    } else {
                        self.mouse.release();
                    }
                }
                if strobe || self.joy_strobe {
                    self.joy_shift = self.buttons;
                    self.tap.shift = self.tap_pads();
                }
                self.joy_strobe = strobe;
            }
            0x4200 => {
                if self.nmi_flag && value & 0x80 != 0 && self.nmitimen & 0x80 == 0 {
                    self.nmi_pending = true;
                }
                if value & 0x30 == 0 {
                    self.irq = false;
                }
                self.nmitimen = value;
            }
            0x4201 => {
                if self.rdio() & 0x80 != 0 && value & 0x80 == 0 {
                    self.latch_counters();
                }
                self.wrio = value;
            }
            0x4202 => self.multiplicand = value,
            0x4203 => {
                self.math_product = u16::from(self.multiplicand) * u16::from(value);
                // The multiplier shifts through RDDIV, which is left holding
                // WRMPYB (fullsnes: RDDIVL=WRMPYB, RDDIVH=00h).
                self.math_quotient = u16::from(value);
                self.math_until = self.clocks + 48;
            }
            0x4204 => self.dividend = self.dividend & 0xff00 | u16::from(value),
            0x4205 => self.dividend = self.dividend & 0xff | u16::from(value) << 8,
            0x4206 => {
                (self.math_quotient, self.math_product) = if value == 0 {
                    (0xffff, self.dividend)
                } else {
                    (
                        self.dividend / u16::from(value),
                        self.dividend % u16::from(value),
                    )
                };
                self.math_until = self.clocks + 96;
            }
            0x4207 => self.htime = self.htime & 0x100 | u16::from(value),
            0x4208 => self.htime = self.htime & 0xff | u16::from(value & 1) << 8,
            0x4209 => self.vtime = self.vtime & 0x100 | u16::from(value),
            0x420a => self.vtime = self.vtime & 0xff | u16::from(value & 1) << 8,
            0x420b => self.dma_pending = value,
            0x420c => self.hdma_enable = value,
            0x420d => self.fast = value & 1 != 0,
            0x2801 | 0x4840..=0x4842 => {
                if let Some(rtc) = &mut self.cart.rtc {
                    rtc.write(addr, value, self.clocks);
                }
            }
            0x4300..=0x437f => {
                self.cart.write(u32::from(addr), value);
                let reg = usize::from(addr & 15);
                let reg = if reg == 15 { 11 } else { reg };
                if reg <= 11 {
                    self.dma[usize::from((addr >> 4) & 7)][reg] = value;
                }
            }
            _ => {}
        }
        if matches!(addr, 0x4200 | 0x4203 | 0x4206..=0x420a) || addr == 0x2133 && self.gun.connected() {
            self.schedule_event();
        }
    }

    pub fn schedule_event(&mut self) {
        let length = self.line_clocks();
        let mut next = length;
        for event in [4, REFRESH, HBLANK] {
            if event > self.h {
                next = next.min(event);
            }
        }
        let irq_h = if self.nmitimen & 0x10 != 0 {
            self.htime * 4 + 14
        } else {
            14
        };
        if self.nmitimen & 0x30 != 0 && irq_h > self.h {
            next = next.min(irq_h);
        }
        if let Some(h) = self.gun.beam(self.v)
            && h > self.h && self.v < self.blank_line()
        {
            next = next.min(h);
        }
        for until in [self.math_until, self.joy_until] {
            if until != 0 {
                let distance = until.saturating_sub(self.clocks);
                if distance < u64::from(next - self.h) {
                    next = self.h + distance as u16;
                }
            }
        }
        self.event_h = next;
    }

    /// Advance to events rather than ticking the entire SNES at 21 MHz.
    /// Refresh and HDMA add their stolen clocks to this same timeline.
    #[inline]
    pub fn advance(&mut self, clocks: u32) {
        let end = u32::from(self.h) + clocks;
        if end < u32::from(self.event_h) {
            self.h = end as u16;
            self.clocks += u64::from(clocks);
        } else {
            self.advance_events(clocks);
        }
    }

    #[inline(never)]
    fn advance_events(&mut self, mut clocks: u32) {
        while clocks > 0 {
            let length = self.line_clocks();
            let irq_h = if self.nmitimen & 0x10 != 0 {
                self.htime.saturating_mul(4).saturating_add(14)
            } else {
                14
            };
            let n = clocks.min(u32::from(self.event_h - self.h));
            self.h += n as u16;
            self.clocks += u64::from(n);
            clocks -= n;
            if self.math_until != 0 && self.clocks >= self.math_until {
                self.product = self.math_product;
                self.quotient = self.math_quotient;
                self.math_until = 0;
            }
            if self.joy_until != 0 && self.clocks >= self.joy_until {
                self.joy_result = self.joy_pending;
                self.tap.result = self.tap.pending;
                self.joy_until = 0;
            }
            if self.h == irq_h && self.nmitimen & 0x30 != 0 {
                let mode = self.nmitimen & 0x30;
                if mode == 0x10 || self.v == self.vtime {
                    self.irq = true;
                }
            }
            if self.h == REFRESH {
                clocks += 40;
            }
            if self.gun.beam(self.v) == Some(self.h) && self.v < self.blank_line() {
                self.gun.flash();
                if self.wrio & 0x80 != 0 {
                    self.latch_counters();
                }
            }
            // HDMA runs on lines 0 to the last shown one: line 0's transfer
            // is in place for the first line drawn (bsnes' hdmaPosition).
            if self.h == HBLANK && self.v < self.blank_line() {
                if self.v > 0 {
                    let row = usize::from(self.v - 1);
                    if let Some(video) = &self.video.0 {
                        self.ppu.note_line(row);
                        video.line(row, self.ppu.canvas_mut().as_mut_ptr());
                    } else {
                        self.ppu.render_line(row);
                    }
                }
                if self.dma_phase != 0 {
                    self.hdma_pending |= 2;
                } else {
                    clocks += self.hdma_line();
                }
            }
            if self.h == length {
                self.h = 0;
                self.v += 1;
                if self.v == self.blank_line() {
                    self.ppu.begin_vblank();
                    if let Some(video) = &self.video.0 {
                        video.push(crate::video::Op::BeginVblank);
                    }
                    self.nmi_flag = true;
                    if self.nmitimen & 0x80 != 0 {
                        self.nmi_pending = true;
                    }
                    if self.nmitimen & 1 != 0 {
                        self.joy_pending = self.buttons;
                        self.joy_until = self.clocks + 4224;
                        // The read clocks all 16 bits out of both pads, so
                        // a read by hand after it gets a standard pad's 1s:
                        // how games find a pad in a port (SMAS gives the
                        // first player the second port when its pad reads 0).
                        self.joy_shift = [0xffff; 2];
                        if let Some(port) = self.mouse.port {
                            self.mouse.latch();
                            self.joy_pending[usize::from(port)] = (self.mouse.report >> 16) as u16;
                            self.mouse.shift = self.mouse.report << 16 | 0xffff;
                        }
                        self.auto_read_tap();
                        if self.gun.connected() {
                            self.joy_pending[1] = self.gun.auto_read();
                        }
                    }
                }
                if self.v == self.lines() {
                    self.v = 0;
                    self.frames += 1;
                    self.nmi_flag = false;
                    self.ppu.vblank = false;
                    if let Some(video) = &self.video.0 {
                        // The picture is made from the whole canvas.
                        video.push(crate::video::Op::EndVblank);
                        video.sync();
                    }
                    self.ppu.finish_frame();
                    self.ppu.begin_frame();
                    if let Some(video) = &self.video.0 {
                        video.push(crate::video::Op::BeginFrame);
                    }
                    if self.dma_phase != 0 {
                        self.hdma_pending |= 1;
                    } else {
                        clocks += self.hdma_init();
                    }
                }
            }
            self.schedule_event();
        }
    }

    /// One setup phase or one byte. True means DMA owned this CPU step,
    /// including its final byte; interrupts are sampled after bus release.
    #[inline]
    #[cfg(test)]
    pub fn step_dma(&mut self) -> bool {
        self.step_dmas::<false>()
    }

    /// `step_dma`, with a channel's following bytes in the same step while
    /// none meets an event (see `run_dma_phase`).
    #[inline]
    pub fn step_dmas<const BATCH: bool>(&mut self) -> bool {
        if self.dma_phase == 0 && self.dma_pending == 0 {
            return false;
        }
        self.run_dma_phase::<BATCH>();
        true
    }

    // The idle engine must not prepare the transfer's stack frame on
    // every CPU instruction.
    #[inline(never)]
    fn run_dma_phase<const BATCH: bool>(&mut self) {
        if self.dma_phase == 0 {
            self.dma_active = std::mem::take(&mut self.dma_pending);
            self.dma_phase = 1;
            self.advance(8 + ((8 - self.clocks % 8) % 8) as u32);
        } else if self.dma_phase == 1 {
            self.dma_channel = self.dma_active.trailing_zeros() as u8;
            self.dma_phase = 2;
            self.advance(8);
        } else {
            let frame = self.frames;
            loop {
                let channel = usize::from(self.dma_channel);
                let d = self.dma[channel];
                let mode = d[0];
                let offsets = DMA_OFFSETS[usize::from(mode & 7)];
                let addr = u16::from_le_bytes([d[2], d[3]]);
                let a = u32::from(d[4]) << 16 | u32::from(addr);
                let b = 0x2100
                    | u32::from(
                        d[1].wrapping_add(offsets[usize::from(self.dma_index) % offsets.len()]),
                    );
                self.dma_byte::<true>(a, b, mode & 0x80 != 0);
                if mode & 8 == 0 {
                    let next = addr.wrapping_add(if mode & 0x10 != 0 { 0xffff } else { 1 });
                    [self.dma[channel][2], self.dma[channel][3]] = next.to_le_bytes();
                }
                self.dma_index = (self.dma_index + 1) & 3;
                // HDMA gets the bus after the complete read/write byte. It
                // can cancel this channel or replace its shared DAS registers.
                self.service_hdma();
                if self.dma_active & (1 << channel) != 0 {
                    let count = u16::from_le_bytes([self.dma[channel][5], self.dma[channel][6]])
                        .wrapping_sub(1);
                    [self.dma[channel][5], self.dma[channel][6]] = count.to_le_bytes();
                    if count == 0 {
                        self.cancel_dma(channel);
                    }
                }
                // The channel's next byte at once while it meets no event:
                // between bytes the machine's step does nothing else, and a
                // frame that has ended is the frame's last step.
                if !BATCH
                    || self.frames != frame
                    || self.dma_phase != 2
                    || self.dma_active & (1 << channel) == 0
                    || self.hdma_pending != 0
                    || u32::from(self.h) + 8 >= u32::from(self.event_h)
                {
                    break;
                }
                if self.dma_to_memory(channel) {
                    break;
                }
            }
        }
        self.service_hdma();
        if self.dma_active == 0 {
            self.dma_phase = 0;
            self.dma_channel = 8;
            self.dma_index = 0;
        }
    }

    /// Send the rest of a sequential upload up to, but excluding, the next
    /// event. These ports neither reschedule events nor inspect the channel.
    /// Keep each cartridge read at its own clock for coprocessors, preserve
    /// the open bus, and use the same PPU writes as the CPU and drawing thread.
    fn dma_to_memory(&mut self, channel: usize) -> bool {
        let d = self.dma[channel];
        let port = d[1];
        // Mode 0 to OAM, CGRAM or WRAM, or mode 1 to both VRAM ports.
        if !matches!((d[0], port), (0, 4 | 0x22 | 0x80) | (1, 0x18)) {
            return false;
        }
        let addr = u16::from_le_bytes([d[2], d[3]]);
        let a = u32::from(d[4]) << 16 | u32::from(addr);
        // Stay in one 8 KiB page so the whole run has the same A-bus
        // classification. Leave I/O sources and WRAM collisions to dma_byte.
        if a & 0x400000 == 0 && (0x2000..0x6000).contains(&addr)
            || port == 0x80 && Self::wram_index(a).is_some()
        {
            return false;
        }
        // The first byte already ran, so even a 64 KiB transfer has a
        // nonzero 16-bit count here.
        let count = u16::from_le_bytes([d[5], d[6]]);
        let n = count
            .min((self.event_h - self.h - 1) / 8)
            .min(0x2000 - (addr & 0x1fff));
        let index = self.dma_index;
        for i in 0..n {
            self.clocks += 4;
            self.h += 4;
            let value = self.read_raw(a + u32::from(i));
            self.clocks += 4;
            self.h += 4;
            if port == 0x80 {
                self.write_wram_port(value);
            } else {
                let offset = index.wrapping_add(i as u8) & d[0];
                self.write_ppu(port + offset, value);
            }
        }
        [self.dma[channel][2], self.dma[channel][3]] = addr.wrapping_add(n).to_le_bytes();
        [self.dma[channel][5], self.dma[channel][6]] = (count - n).to_le_bytes();
        self.dma_index = index.wrapping_add(n as u8) & 3;
        if count == n {
            self.cancel_dma(channel);
        }
        true
    }

    fn cancel_dma(&mut self, channel: usize) {
        self.dma_active &= !(1 << channel);
        if self.dma_channel == channel as u8 {
            self.dma_channel = 8;
            self.dma_phase = 1;
            self.dma_index = 0;
        }
    }

    fn service_hdma(&mut self) {
        while self.hdma_pending != 0 {
            let pending = std::mem::take(&mut self.hdma_pending);
            if pending & 1 != 0 {
                let clocks = self.hdma_init();
                self.advance(clocks);
            }
            if pending & 2 != 0 {
                let clocks = self.hdma_line();
                self.advance(clocks);
            }
        }
    }

    fn dma_byte<const TIMED: bool>(&mut self, a: u32, b: u32, reverse: bool) {
        // The WRAM chip cannot serve both buses at once. DMA cannot touch
        // CPU control registers on its A-bus side either.
        let collision = b == 0x2180 && Self::wram_index(a).is_some();
        let invalid = a & 0x400000 == 0
            && matches!(a&0xffff,0x2100..=0x21ff|0x4000..=0x41ff|0x4200..=0x421f|0x4300..=0x437f);
        if TIMED {
            self.advance(4);
        }
        let value = if collision || !reverse && invalid {
            0
        } else {
            self.read_raw(if reverse { b } else { a })
        };
        if TIMED {
            self.advance(4);
        }
        if !(collision || reverse && invalid) {
            self.write_raw(if reverse { a } else { b }, value);
        }
    }

    fn hdma_table_byte(&mut self, c: usize) -> u8 {
        let ptr = u16::from_le_bytes([self.dma[c][8], self.dma[c][9]]);
        let value = self.read_raw(u32::from(self.dma[c][4]) << 16 | u32::from(ptr));
        [self.dma[c][8], self.dma[c][9]] = ptr.wrapping_add(1).to_le_bytes();
        value
    }

    fn hdma_reload(&mut self, c: usize) -> u32 {
        let count = self.hdma_table_byte(c);
        self.dma[c][10] = count;
        self.hdma_transfer[c] = count != 0;
        let mut clocks = 8;
        if count == 0 {
            self.hdma_completed |= 1 << c;
        }
        if self.dma[c][0] & 0x40 != 0 {
            self.dma[c][5] = self.hdma_table_byte(c);
            self.dma[c][6] = self.hdma_table_byte(c);
            clocks += 16;
        }
        clocks
    }

    fn hdma_init(&mut self) -> u32 {
        self.hdma_completed = 0;
        self.hdma_transfer.fill(false);
        let mut clocks = 0;
        for c in 0..8 {
            if self.hdma_enable & (1 << c) == 0 {
                continue;
            }
            self.cancel_dma(c);
            self.dma[c][8] = self.dma[c][2];
            self.dma[c][9] = self.dma[c][3];
            clocks += self.hdma_reload(c) + 8;
        }
        clocks
    }

    fn hdma_line(&mut self) -> u32 {
        let mut clocks = 0;
        for c in 0..8 {
            if self.hdma_enable & !self.hdma_completed & (1 << c) == 0 {
                continue;
            }
            self.cancel_dma(c);
            clocks += 8;
            let mode = self.dma[c][0];
            if self.hdma_transfer[c] {
                let offsets = DMA_OFFSETS[usize::from(mode & 7)];
                for &offset in offsets {
                    let (bank, ptr) = if mode & 0x40 != 0 {
                        (self.dma[c][7], 5)
                    } else {
                        (self.dma[c][4], 8)
                    };
                    let addr = u16::from_le_bytes([self.dma[c][ptr], self.dma[c][ptr + 1]]);
                    let b = 0x2100 | u32::from(self.dma[c][1].wrapping_add(offset));
                    self.dma_byte::<false>(
                        u32::from(bank) << 16 | u32::from(addr),
                        b,
                        mode & 0x80 != 0,
                    );
                    [self.dma[c][ptr], self.dma[c][ptr + 1]] = addr.wrapping_add(1).to_le_bytes();
                    clocks += 8;
                }
            }
            self.dma[c][10] = self.dma[c][10].wrapping_sub(1);
            self.hdma_transfer[c] = self.dma[c][10] & 0x80 != 0;
            if self.dma[c][10] & 0x7f == 0 {
                clocks += self.hdma_reload(c);
            }
        }
        clocks
    }
}

impl cpu::Bus for Bus {
    fn read(&mut self, addr: u32) -> u8 {
        self.advance(self.speed(addr));
        self.read_raw(addr)
    }
    fn write(&mut self, addr: u32, value: u8) {
        self.advance(self.speed(addr));
        self.write_raw(addr, value);
    }
    fn idle(&mut self) {
        self.advance(6);
    }
}

#[cfg(test)]
#[path = "bus_tests.rs"]
mod tests;
