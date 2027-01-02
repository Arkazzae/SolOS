//! Mega Drive bus with an expansion boot ROM and the CD gate array.
use crate::{disc::Disc, sub_bus::Board};
use m68k::Bus;
use savestate::state;

#[derive(Clone)]
pub struct Main {
    pub vectors: Vec<u8>,
    pub work: Vec<u8>,
    pub cd: Board,
    pub version: u8,
    pub vdp: md::Vdp,
    pub sound: md::Sound,
    pub io: md::Io,
    pub dma_wait: u32,
    zram: Vec<u8>,
    bank: u32,
    pub busreq: bool,
    pub zreset: bool,
    pub zreset_pending: bool,
    // Settled on each scanline, never pending at the frame boundary.
    pub sound_clocks: u32,
}

state!(Main {
    vectors,
    work,
    cd,
    vdp,
    sound,
    io,
    dma_wait,
    zram,
    bank,
    busreq,
    zreset,
    zreset_pending
});

impl Main {
    pub fn new(disc: Disc) -> Self {
        Self {
            vectors: vec![0; 0x200],
            work: vec![0; 0x10000],
            cd: Board::new(disc),
            version: 0x80,
            vdp: md::Vdp::new(),
            sound: md::Sound::new(),
            io: md::Io::new(),
            dma_wait: 0,
            zram: vec![0; 8192],
            bank: 0,
            busreq: false,
            zreset: true,
            zreset_pending: false,
            sound_clocks: 0,
        }
    }

    pub fn valid(&self) -> bool {
        self.bank & !0xff8000 == 0
            && self.dma_wait <= 28_016_640
            && self.sound.validate(self.pal())
            && self.vdp.validate()
            && self.cd.valid()
    }

    pub fn pal(&self) -> bool {
        self.version & 0x40 != 0
    }

    pub fn sound_now(&mut self) -> &mut md::Sound {
        if self.sound_clocks != 0 {
            self.sound.advance(self.sound_clocks, self.pal());
            self.sound_clocks = 0;
        }
        &mut self.sound
    }

    fn vdp_read(&mut self, a: u32) -> u16 {
        match a & 0x1c {
            0 => self.vdp.read_data(),
            4 => self.vdp.read_status(),
            8 | 12 => self.vdp.hv_counter(),
            _ => 0xffff,
        }
    }

    fn vdp_write(&mut self, a: u32, v: u16) {
        match a & 0x1c {
            0 => self.vdp.write_data(v),
            4 => {
                self.vdp.write_control(v);
                if let Some((source, len)) = self.vdp.dma_request() {
                    self.dma_wait = self
                        .dma_wait
                        .saturating_add(self.vdp.dma_clocks(len))
                        .min(28_016_640);
                    for i in 0..len.min(65536) {
                        let addr = source & 0xfe0000 | (source + i * 2) & 0x1ffff;
                        let word = if (0x400000..0xe00000).contains(&addr) {
                            0xffff
                        } else {
                            self.read16(addr)
                        };
                        self.vdp.dma_word(word);
                    }
                }
            }
            0x10 | 0x14 => self.sound_now().write_psg(v as u8),
            _ => {}
        }
    }
}

impl Bus for Main {
    fn read8(&mut self, addr: u32) -> u8 {
        let a = addr & 0xffffff;
        match a {
            0..=0x1ff => self.vectors[a as usize],
            0x020000..=0x03ffff if !self.cd.running() => {
                self.cd.prg[self.cd.prg_window(a as usize)]
            }
            0x200000..=0x23ffff => self
                .cd
                .main_word(a as usize)
                .map_or(0xff, |i| self.cd.word[i]),
            0xa00000..=0xa0ffff if self.busreq || self.zreset => z80::Bus::read(self, a as u16),
            0xa10000..=0xa1001f => self.io.read((a as usize & 31) / 2, self.version),
            0xa11100 => u8::from(!self.busreq && !self.zreset),
            0xa11200 => u8::from(!self.zreset),
            0xa11101 | 0xa11201 => 0,
            0xa12006..=0xa12007 => self.vectors[0x72 + (a as usize & 1)],
            0xa12000..=0xa1202f => self.cd.register(a as usize & 63, true),
            0xe00000..=0xffffff => self.work[a as usize & 65535],
            _ if a & 0xe700e0 == 0xc00000 => self.vdp_read(a).to_be_bytes()[a as usize & 1],
            _ => 0xff,
        }
    }

    fn read16(&mut self, addr: u32) -> u16 {
        let a = addr & 0xfffffe;
        if a & 0xe700e0 == 0xc00000 {
            return self.vdp_read(a);
        }
        if a == 0xa12008 {
            return self.cd.drive.host(2);
        }
        u16::from_be_bytes([self.read8(a), self.read8(a + 1)])
    }

    fn write8(&mut self, addr: u32, v: u8) {
        let a = addr & 0xffffff;
        match a {
            0x020000..=0x03ffff if !self.cd.running() => {
                let i = self.cd.prg_window(a as usize);
                self.cd.prg[i] = v;
            }
            0x200000..=0x23ffff => {
                if let Some(i) = self.cd.main_word(a as usize) {
                    self.cd.word[i] = v;
                }
            }
            0xa00000..=0xa0ffff if self.busreq || self.zreset => z80::Bus::write(self, a as u16, v),
            0xa10000..=0xa1001f => self.io.write((a as usize & 31) / 2, v),
            0xa11100 => self.busreq = v & 1 != 0,
            0xa11200 => {
                if v & 1 == 0 && !self.zreset {
                    self.zreset_pending = true;
                    self.sound_now().reset_fm();
                }
                self.zreset = v & 1 == 0;
            }
            0xa12006..=0xa12007 => self.vectors[0x72 + (a as usize & 1)] = v,
            0xa12000..=0xa1202f => self.cd.main_write(a as usize & 63, v),
            0xe00000..=0xffffff => self.work[a as usize & 65535] = v,
            _ if a & 0xe700e0 == 0xc00000 && (a & 0x10 == 0 || a & 1 != 0) => {
                self.vdp_write(a, u16::from(v) * 0x101)
            }
            _ => {}
        }
    }

    fn write16(&mut self, addr: u32, v: u16) {
        let a = addr & 0xfffffe;
        if a & 0xe700e0 == 0xc00000 {
            self.vdp_write(a, v);
        } else {
            self.write8(a, (v >> 8) as u8);
            self.write8(a + 1, v as u8);
        }
    }

    fn reset_devices(&mut self) {
        self.sound_now().reset();
        self.zreset = true;
        self.zreset_pending = true;
        self.cd.control = 2;
        self.cd.reset = true;
    }
}

impl z80::Bus for Main {
    fn read(&mut self, addr: u16) -> u8 {
        match addr {
            0..=0x3fff => self.zram[addr as usize & 8191],
            0x4000..=0x5fff => self.sound_now().read_fm(),
            0x7f00..=0x7fff => self.read8(0xc00000 | u32::from(addr & 31)),
            0x8000..=0xffff if self.bank & 0xff0000 != 0xa00000 => {
                self.read8(self.bank | u32::from(addr & 0x7fff))
            }
            _ => 0xff,
        }
    }

    fn write(&mut self, addr: u16, v: u8) {
        match addr {
            0..=0x3fff => self.zram[addr as usize & 8191] = v,
            0x4000..=0x5fff => self.sound_now().write_fm((addr & 3) as u8, v),
            0x6000..=0x60ff => self.bank = (self.bank >> 1 | u32::from(v & 1) << 23) & 0xff8000,
            0x7f00..=0x7fff => self.write8(0xc00000 | u32::from(addr & 31), v),
            0x8000..=0xffff if self.bank & 0xff0000 != 0xa00000 => {
                self.write8(self.bank | u32::from(addr & 0x7fff), v)
            }
            _ => {}
        }
    }
}
