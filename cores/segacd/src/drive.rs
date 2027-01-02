//! One-speed data drive and the LC8951 interface. The BIOS queue consists
//! of consecutive sector numbers, so snapshots don't duplicate disc data.
//! Direct register transfers and BIOS reads share the same 16 KiB buffer.
use crate::disc::{BLOCK, Disc};
use savestate::state;

const RING: usize = 16 * 1024;
const DTE: u8 = 0x40;
const DEC: u8 = 0x20;

#[derive(Clone, Default)]
pub struct Drive {
    pub dest: u8,
    pub dma: u16,
    pub index: u8,
    pub irq: bool,
    buffer: Vec<u8>,
    source: u16,
    pending: u16,
    done: bool,
    header: [u8; 4],
    ptr: u16,
    write_ptr: u16,
    count: u16,
    if_ctrl: u8,
    if_stat: u8,
    decoder: u8,
    next: u32,
    end: u32,
    queued: u8,
    paused: bool,
    selected: bool,
    phase: u32,
    pub status: [u8; 10],
    pub command: [u8; 10],
    pub hock: bool,
}

state!(Drive {
    dest,
    dma,
    index,
    irq,
    buffer,
    source,
    pending,
    done,
    header,
    ptr,
    write_ptr,
    count,
    if_ctrl,
    if_stat,
    decoder,
    next,
    end,
    queued,
    paused,
    selected,
    phase,
    status,
    command,
    hock
});

impl Drive {
    pub fn new() -> Self {
        Self {
            buffer: vec![0; RING],
            if_stat: 0xff,
            ..Default::default()
        }
    }

    pub fn valid(&self, sectors: u32) -> bool {
        self.dest <= 7
            && self.index <= 15
            && self.pending <= 4096
            && self.count <= 4095
            && self.next <= self.end
            && self.end <= sectors
            && self.queued <= 5
            && (!self.selected || self.queued != 0)
            && self.next + u32::from(self.queued) <= self.end
            && self.phase < crate::SUB_HZ
    }

    pub fn mode(&self) -> u8 {
        self.dest
            | if self.done {
                0x80
            } else if self.pending != 0 && matches!(self.dest, 2 | 3) {
                0x40
            } else {
                0
            }
    }

    pub fn destination(&mut self, v: u8) {
        self.dest = v & 7;
        self.dma = 0;
        self.pending = 0;
        self.done = false;
    }

    fn request(&mut self, flag: u8) {
        self.if_stat &= !flag;
        if self.if_ctrl & flag != 0 {
            self.irq = true;
        }
    }

    fn trigger(&mut self) {
        self.pending = self.count + 1;
        self.done = false;
        self.if_stat &= !0x0a;
    }

    pub fn data(&mut self) -> u8 {
        if self.pending == 0 {
            return 0xff;
        }
        let v = self.buffer[self.source as usize & (RING - 1)];
        self.source = self.source.wrapping_add(1);
        self.pending -= 1;
        self.count = self.pending.wrapping_sub(1) & 0xfff;
        if self.pending == 0 {
            self.done = true;
            self.if_stat |= 0x0a;
            self.request(DTE);
        }
        v
    }

    pub fn host(&mut self, side: u8) -> u16 {
        if self.dest != side {
            return 0xffff;
        }
        u16::from_be_bytes([self.data(), self.data()])
    }

    /// The DMA address latch counts eight-byte units, or four wave
    /// samples on the 8-bit PCM bus. One unit per time slice.
    pub fn dma_chunk(&mut self) -> Option<(usize, usize)> {
        if self.pending == 0 || !matches!(self.dest, 4 | 5 | 7) {
            return None;
        }
        let unit = if self.dest == 4 { 4 } else { 8 };
        let first = unit * self.dma as usize;
        self.dma = self.dma.wrapping_add(1);
        Some((first, unit.min(self.pending as usize)))
    }

    fn reg(&mut self) -> u8 {
        let reg = self.index;
        if reg != 0 {
            self.index = (reg + 1) & 15;
        }
        reg
    }

    pub fn read_reg(&mut self) -> u8 {
        match self.reg() {
            1 => self.if_stat,
            2 => self.count as u8,
            3 => (self.count >> 8) as u8 | if self.done { 0xf0 } else { 0 },
            r @ 4..=7 => self.header[(r - 4) as usize],
            8 => self.ptr as u8,
            9 => (self.ptr >> 8) as u8,
            10 => self.write_ptr as u8,
            11 => (self.write_ptr >> 8) as u8,
            12 => 0x80, // CRC OK
            15 => {
                self.if_stat |= DEC;
                0
            }
            _ => 0,
        }
    }

    pub fn write_reg(&mut self, v: u8) {
        match self.reg() {
            1 => self.if_ctrl = v,
            2 => self.count = self.count & 0xf00 | u16::from(v),
            3 => self.count = self.count & 255 | (u16::from(v & 15) << 8),
            4 => self.source = self.source & 0xff00 | u16::from(v),
            5 => self.source = self.source & 255 | (u16::from(v) << 8),
            6 if self.if_ctrl & 2 != 0 => self.trigger(),
            7 => self.if_stat |= DTE,
            8 => self.write_ptr = self.write_ptr & 0xff00 | u16::from(v),
            9 => self.write_ptr = self.write_ptr & 255 | (u16::from(v) << 8),
            10 => self.decoder = v,
            12 => self.ptr = self.ptr & 0xff00 | u16::from(v),
            13 => self.ptr = self.ptr & 255 | (u16::from(v) << 8),
            15 => {
                self.if_stat = 0xff;
                self.if_ctrl = 0;
                self.decoder = 0;
                self.pending = 0;
                self.count = 0;
                self.done = false;
                self.irq = false;
            }
            _ => {}
        }
    }

    pub fn read(&mut self, start: u32, end: u32) {
        self.next = start.min(end);
        self.end = end;
        self.queued = 0;
        self.paused = false;
        self.selected = false;
        self.phase = 0;
        self.pending = 0;
        self.done = false;
    }

    pub fn position(&self) -> u32 {
        self.next
    }
    pub fn pause(&mut self, on: bool) {
        self.paused = on;
    }
    pub fn ready(&self) -> bool {
        self.queued > 0 && !self.selected
    }

    pub fn ack(&mut self) {
        if self.selected {
            self.next += 1;
            self.queued -= 1;
            self.selected = false;
            self.pending = 0;
        }
    }

    fn decode(&mut self, disc: &Disc, lba: u32) {
        let Some(sector) = disc.sector(lba) else {
            return;
        };
        self.header = disc.header(lba);
        self.ptr = self.write_ptr;
        let mut at = self.ptr as usize;
        // A data frame in the CDC's circular RAM starts with MSF and mode.
        for &v in self.header.iter().chain(sector) {
            self.buffer[at & (RING - 1)] = v;
            at += 1;
        }
        self.write_ptr = self.write_ptr.wrapping_add(2352);
        self.request(DEC);
    }

    /// CDCREAD selects the oldest prepared frame. The 68000 host port
    /// sees the four header bytes first. DMA sends just the user data.
    pub fn select(&mut self, disc: &Disc) -> Option<u32> {
        if !self.ready() || !matches!(self.dest, 2..=5 | 7) {
            return None;
        }
        self.decode(disc, self.next);
        self.selected = true;
        let host = matches!(self.dest, 2 | 3);
        self.source = if host {
            self.ptr
        } else {
            self.ptr.wrapping_add(4)
        };
        self.count = BLOCK as u16 - 1 + if host { 4 } else { 0 };
        self.trigger();
        Some(u32::from_be_bytes(self.header))
    }

    pub fn can_transfer(&self) -> bool {
        self.dest == 3 && self.selected && self.pending == BLOCK as u16 + 4
    }

    pub fn advance(&mut self, disc: &Disc, cycles: u32) -> bool {
        self.phase += cycles * 75;
        if self.phase < crate::SUB_HZ {
            return false;
        }
        self.phase -= crate::SUB_HZ;
        if !self.paused && self.next + u32::from(self.queued) < self.end {
            if self.decoder & 0x80 != 0 && self.queued == 0 {
                self.decode(disc, self.next);
                self.next += 1;
            } else if self.queued < 5 {
                self.queued += 1;
            }
        }
        self.hock
    }

    /// Single-track CDD status, TOC, play, seek, stop, pause and resume.
    /// Each decimal digit has a separate byte, including the checksum.
    pub fn submit(&mut self, sectors: u32) {
        let cmd = self.command;
        let pair = |i: usize| u32::from(cmd[i]) * 10 + u32::from(cmd[i + 1]);
        match cmd[0] {
            1 => self.read(0, 0),
            3 | 4 => {
                let frames = (pair(2) * 60 + pair(4)) * 75 + pair(6);
                self.read(frames.saturating_sub(150), sectors);
                self.paused = cmd[0] == 4;
            }
            6 => self.paused = true,
            7 => self.paused = false,
            _ => {}
        }
        let status = if self.paused {
            4
        } else if self.next < self.end {
            1
        } else {
            0
        };
        let kind = if cmd[0] == 2 { cmd[3] } else { 0 };
        let mut r = [status, kind, 0, 0, 0, 0, 0, 0, 4, 0];
        match kind {
            2 => r[3] = 1, // track
            4 => {
                r[3] = 1;
                r[5] = 1;
            } // first, last
            _ => {
                let f = match kind {
                    1 => self.next,
                    3 => sectors + 150,
                    5 => 150,
                    _ => self.next + 150,
                };
                for (i, n) in [f / 4500, f / 75 % 60, f % 75].into_iter().enumerate() {
                    r[i * 2 + 2] = (n / 10 % 10) as u8;
                    r[i * 2 + 3] = (n % 10) as u8;
                }
                if kind == 5 {
                    r[6] |= 8;
                    r[8] = 1;
                }
            }
        }
        r[9] = !r[..9].iter().fold(0u8, |a, b| a.wrapping_add(*b)) & 15;
        self.status = r;
    }
}
