//! The expansion board, mapped in full on the sub 68000 and through
//! the gate array and RAM windows on the main 68000.
use crate::stamp::{self, Stamp};
use crate::{
    disc::{BLOCK, Disc},
    drive::Drive,
    pcm::Pcm,
};
use m68k::{Bus, Cpu};
use savestate::state;

#[derive(Clone)]
pub struct Board {
    pub disc: Disc,
    pub prg: Vec<u8>,
    pub word: Vec<u8>,
    pub backup: Vec<u8>,
    pub pcm: Pcm,
    stamp: Stamp,
    pub drive: Drive,
    pub control: u8,
    pub reset: bool,
    mode: u8,
    protect: u8,
    led: u8,
    comm: [u8; 0x30],
    irq_mask: u8,
    pending: u8,
    timer: u8,
    ticks: u8,
    watch: u16,
    divider: u16,
    dma_clocks: u8,
    colors: u8,
    font: u16,
}

state!(Board {
    prg,
    word,
    backup,
    pcm,
    stamp,
    drive,
    control,
    reset,
    mode,
    protect,
    led,
    comm,
    irq_mask,
    pending,
    timer,
    ticks,
    watch,
    divider,
    dma_clocks,
    colors,
    font
});

impl Board {
    pub fn new(disc: Disc) -> Self {
        Self {
            disc,
            prg: vec![0; 0x80000],
            word: vec![0; 0x40000],
            backup: vec![0; 0x2000],
            pcm: Pcm::new(),
            stamp: Stamp::default(),
            drive: Drive::new(),
            control: 1,
            reset: false,
            mode: 1,
            protect: 1,
            led: 0,
            comm: [0; 0x30],
            irq_mask: 4,
            pending: 0,
            timer: 0,
            ticks: 0,
            watch: 0,
            divider: 0,
            dma_clocks: 0,
            colors: 0,
            font: 0,
        }
    }

    pub fn valid(&self) -> bool {
        self.control < 4
            && self.irq_mask & !0x7e == 0
            && self.divider < 384
            && self.watch < 4096
            && self.dma_clocks < 32
            && self.pcm.valid()
            && self.stamp.valid()
            && self.drive.valid(self.disc.sectors)
    }

    pub fn running(&self) -> bool {
        self.control == 1
    }
    fn split(&self) -> bool {
        self.mode & 4 != 0
    }

    pub fn prg_window(&self, addr: usize) -> usize {
        (self.mode as usize >> 6) * 0x20000 + (addr & 0x1ffff)
    }

    /// The two 1 Mbit banks are even and odd *words* of the combined RAM.
    fn word_index(&self, addr: usize, main: bool) -> usize {
        if !self.split() {
            return addr & 0x3ffff;
        }
        let bank = (self.mode as usize & 1) ^ usize::from(!main);
        ((addr & 0x1fffe) << 1) | (bank << 1) | (addr & 1)
    }

    pub fn main_word(&self, addr: usize) -> Option<usize> {
        if !self.split() && self.mode & 1 == 0 {
            return None;
        }
        let mut a = addr & 0x1ffff;
        if !self.split() {
            a = addr & 0x3ffff;
        } else if addr & 0x20000 != 0 {
            // Cell image. Each region presents a 512-dot wide bitmap
            // as columns of 8x8, four-bit tiles, ready for VDP DMA.
            let (base, height) = match a {
                0..0x10000 => (0, 256),
                0x10000..0x18000 => (0x10000, 128),
                0x18000..0x1c000 => (0x18000, 64),
                0x1c000..0x1e000 => (0x1c000, 32),
                _ => (0x1e000, 32),
            };
            let column = (a - base) / (height * 4);
            let line = (a / 4) % height;
            a = base + line * 256 + column * 4 + (a & 3);
        }
        Some(self.word_index(a, true))
    }

    fn sub_word(&self, addr: usize) -> Option<(usize, bool)> {
        if self.split() {
            let dots = addr < 0xc0000;
            Some((
                self.word_index(if dots { addr / 2 } else { addr }, false),
                dots,
            ))
        } else if addr < 0xc0000 && self.mode & 1 == 0 {
            Some((addr & 0x3ffff, false))
        } else {
            None
        }
    }

    fn write_word_ram(&mut self, addr: usize, v: u8) {
        let Some((i, dots)) = self.sub_word(addr) else {
            return;
        };
        if !dots {
            self.word[i] = v;
            return;
        }
        stamp::plot(&mut self.word[i], addr & 1 != 0, v & 15, self.mode);
    }

    pub fn irq(&self) -> u8 {
        let mask = self.pending & self.irq_mask;
        if mask == 0 {
            0
        } else {
            7 - mask.leading_zeros() as u8
        }
    }

    pub fn ack_irq(&mut self, level: u8) {
        self.pending &= !(1 << level);
    }

    pub fn advance(&mut self, cycles: u32) {
        self.divider += cycles as u16;
        while self.divider >= 384 {
            self.divider -= 384;
            self.watch = (self.watch + 1) & 4095;
            if self.timer != 0 {
                if self.ticks == 0 {
                    self.pending |= 8;
                    self.ticks = self.timer;
                } else {
                    self.ticks -= 1;
                }
            }
        }
        if self.stamp.advance(&mut self.word, self.mode, cycles) {
            self.pending |= 2;
        }
        if self.drive.advance(&self.disc, cycles) {
            self.pending |= 0x10;
        }
        let mut clocks = cycles + u32::from(self.dma_clocks);
        self.dma_clocks = (clocks % 32) as u8;
        while clocks >= 32 {
            clocks -= 32;
            if self.drive.dest == 7 && !self.split() && self.mode & 1 != 0 {
                break;
            }
            let Some((first, n)) = self.drive.dma_chunk() else {
                break;
            };
            for addr in first..first + n {
                let v = self.drive.data();
                match self.drive.dest {
                    4 => self.pcm.dma(addr, v),
                    5 => self.prg[addr & 0x7ffff] = v,
                    7 => {
                        let i = self.word_index(addr, false);
                        self.word[i] = v;
                    }
                    _ => {}
                }
            }
        }
        if self.drive.irq {
            self.pending |= 0x20;
            self.drive.irq = false;
        }
    }

    pub fn main_write(&mut self, reg: usize, v: u8) {
        match reg {
            0 if v & 1 != 0 && self.irq_mask & 4 != 0 => self.pending |= 4,
            1 => {
                self.control = v & 3;
                if v & 1 == 0 {
                    self.reset = true;
                }
            }
            2 => self.protect = v,
            3 => {
                self.mode = (self.mode & 0x1f) | (v & 0xc0);
                if v & 2 != 0 {
                    self.mode |= 2;
                    if !self.split() {
                        self.mode &= !1;
                    }
                }
            }
            0x0e | 0x10..=0x1f => self.comm[reg] = v,
            _ => {}
        }
    }

    pub fn register(&mut self, reg: usize, main: bool) -> u8 {
        match reg {
            0 if main => (self.irq_mask & 4) << 5 | (self.pending & 4) >> 2,
            1 if main => self.control,
            0 => self.led,
            1 => 1,
            2 => self.protect,
            3 => self.mode & if main { 0xc7 } else { 0x1f },
            4 => self.drive.mode(),
            5 => self.drive.index,
            7 => self.drive.read_reg(),
            12 => (self.watch >> 8) as u8,
            13 => self.watch as u8,
            0x0e..=0x2f => self.comm[reg],
            0x31 => self.timer,
            0x33 => self.irq_mask,
            0x37 => u8::from(self.drive.hock) << 2,
            0x38..=0x41 => self.drive.status[reg - 0x38],
            0x42..=0x4b => self.drive.command[reg - 0x42],
            0x4d => self.colors,
            0x4e => (self.font >> 8) as u8,
            0x4f => self.font as u8,
            0x58..=0x67 => self.stamp.read(reg - 0x58),
            0x50..=0x57 => {
                // Each input bit expands to one packed four-bit pixel.
                let at = (reg - 0x50) * 2;
                let color = |n| {
                    if self.font & (0x8000u16 >> n) == 0 {
                        self.colors & 15
                    } else {
                        self.colors >> 4
                    }
                };
                color(at) << 4 | color(at + 1)
            }
            _ => 0,
        }
    }

    fn sub_write(&mut self, reg: usize, v: u8) {
        match reg {
            0 => self.led = v & 3,
            3 => {
                let old = self.mode;
                self.mode = (old & 0xc0) | (v & 0x1c);
                if self.split() {
                    self.mode |= v & 1;
                    if (old ^ v) & 1 == 0 {
                        self.mode |= old & 2;
                    }
                } else if v & 1 != 0 || (old & 5 == 1) {
                    self.mode |= 1;
                } else {
                    self.mode |= 2;
                }
            }
            4 => self.drive.destination(v),
            5 => self.drive.index = v & 15,
            7 => self.drive.write_reg(v),
            10 => self.drive.dma = self.drive.dma & 0xff | u16::from(v) << 8,
            11 => self.drive.dma = self.drive.dma & 0xff00 | u16::from(v),
            12 | 13 => self.watch = 0,
            0x0f | 0x20..=0x2f => self.comm[reg] = v,
            0x31 => {
                self.timer = v;
                self.ticks = v;
            }
            0x33 => {
                self.irq_mask = v & 0x7e;
                self.pending &= self.irq_mask;
            }
            0x37 => self.drive.hock = v & 4 != 0,
            0x42..=0x4b => {
                self.drive.command[reg - 0x42] = v & 15;
                if reg == 0x4b {
                    self.drive.submit(self.disc.sectors);
                }
            }
            0x4d => self.colors = v,
            0x58..=0x67 => self.stamp.write(reg - 0x58, v),
            0x4e => self.font = self.font & 0xff | u16::from(v) << 8,
            0x4f => self.font = self.font & 0xff00 | u16::from(v),
            _ => {}
        }
    }

    /// Handle a call through the CD-BIOS jump table. Return through the
    /// actual RTS in PRG RAM, retaining the caller's stack and carry.
    pub fn bios(&mut self, cpu: &mut Cpu) -> u32 {
        let a = cpu.a[0];
        let op = cpu.d[0] as u16;
        let mut cycles = 64;
        let ok = match op {
            0x08 | 0x09 => {
                self.drive.pause(op == 8);
                true
            }
            0x10 => {
                self.drive.read(0, 0);
                true
            }
            0x17 | 0x18 | 0x20 | 0x21 => {
                let first = self.read32(a);
                let limit = match op {
                    0x20 => first.saturating_add(self.read32(a.wrapping_add(4))),
                    0x21 => self.read32(a.wrapping_add(4)).saturating_add(1),
                    _ => self.disc.sectors,
                };
                self.drive.read(first, limit.min(self.disc.sectors));
                self.drive.pause(op == 0x18);
                first < self.disc.sectors
            }
            0x80 => true, // CDBCHK
            0x87 | 0x88 => {
                self.drive.read(self.drive.position(), self.disc.sectors);
                true
            }
            0x89 => {
                let pos = self.drive.position();
                self.drive.read(pos, pos);
                true
            }
            0x8a => self.drive.ready(),
            0x8b => {
                if let Some(header) = self.drive.select(&self.disc) {
                    cpu.d[0] = header;
                    true
                } else {
                    false
                }
            }
            0x8c if self.drive.can_transfer() => {
                let h = cpu.a[1];
                for i in 0..4 {
                    let b = self.drive.data();
                    self.write8(h.wrapping_add(i), b);
                }
                for i in 0..BLOCK {
                    let b = self.drive.data();
                    self.write8(a.wrapping_add(i as u32), b);
                }
                cpu.a[1] = h.wrapping_add(4);
                cpu.a[0] = a.wrapping_add(BLOCK as u32);
                cycles += 8192;
                true
            }
            0x8d => {
                self.drive.ack();
                true
            }
            _ => false,
        };
        cpu.sr = (cpu.sr & !1) | u16::from(!ok);
        cycles
    }
}

impl Bus for Board {
    fn read8(&mut self, addr: u32) -> u8 {
        let a = addr as usize & 0xffffff;
        match a {
            0..=0x7ffff => self.prg[a],
            0x80000..=0xdffff => {
                if let Some((i, dots)) = self.sub_word(a) {
                    if dots {
                        self.word[i] >> (if a & 1 == 0 { 4 } else { 0 }) & 15
                    } else {
                        self.word[i]
                    }
                } else {
                    0xff
                }
            }
            0xfe0000..=0xfeffff if a & 1 != 0 => self.backup[(a >> 1) & 8191],
            0xff0000..=0xff3fff if a & 1 != 0 => self.pcm.read((a & 0x3fff) / 2),
            0xff8000..=0xff81ff => self.register(a & 0x1ff, false),
            _ => 0xff,
        }
    }

    fn read16(&mut self, addr: u32) -> u16 {
        if addr & 0xffffff == 0xff8008 {
            return self.drive.host(3);
        }
        u16::from_be_bytes([self.read8(addr), self.read8(addr.wrapping_add(1))])
    }

    fn write8(&mut self, addr: u32, v: u8) {
        let a = addr as usize & 0xffffff;
        match a {
            0..=0x7ffff if a >= self.protect as usize * 512 => self.prg[a] = v,
            0x80000..=0xdffff => self.write_word_ram(a, v),
            0xfe0000..=0xfeffff if a & 1 != 0 => self.backup[(a >> 1) & 8191] = v,
            0xff0000..=0xff3fff if a & 1 != 0 => self.pcm.write((a & 0x3fff) / 2, v),
            0xff8000..=0xff81ff => self.sub_write(a & 0x1ff, v),
            _ => {}
        }
    }
}
