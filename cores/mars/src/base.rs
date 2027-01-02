//! 68000 and Z80 side of an enabled adapter. The ROM has a fixed 512 KiB
//! window, a banked 1 MiB window and a low mapping for Mega Drive VDP DMA.
use crate::{
    adapter::{Adapter, Port, lane},
    cart::Cart,
};
use m68k::Bus;
use savestate::state;

#[derive(Clone)]
pub struct Base {
    pub addon: Adapter,
    pub vdp: md::Vdp,
    pub io: md::Io,
    pub sound: md::Sound,
    ram: Vec<u8>,
    zram: Vec<u8>,
    zbank: u32,
    zreset: bool,
    zpending: bool,
    zrequest: bool,
    hold: u32,
    md_debt: u32,
    z_debt: u32,
}
state!(Base {
    addon,
    vdp,
    io,
    sound,
    ram,
    zram,
    zbank,
    zreset,
    zpending,
    zrequest,
    hold,
    md_debt,
    z_debt
});

impl Base {
    pub fn new(cart: Cart) -> Self {
        let mut vdp = md::Vdp::new();
        vdp.regs[12] = 0x81; // H40
        vdp.regs[15] = 2;
        Self {
            addon: Adapter::new(cart),
            vdp,
            io: md::Io::new(),
            sound: md::Sound::new(),
            ram: vec![0; 65536],
            zram: vec![0; 8192],
            zbank: 0,
            zreset: true,
            zpending: false,
            zrequest: false,
            hold: 0,
            md_debt: 0,
            z_debt: 0,
        }
    }

    pub fn valid(&self) -> bool {
        self.addon.valid()
            && self.vdp.validate()
            && self.sound.validate(self.addon.cart.pal())
            && self.zbank & !0xff8000 == 0
            && self.hold <= 28_016_640
            && self.md_debt < 7 * 4096
            && self.z_debt < 15 * 4096
    }

    pub fn run(&mut self, cpu: &mut m68k::Cpu, z80: &mut z80::Z80, clocks: u32, start: u32) {
        while self.md_debt < clocks {
            if self.hold != 0 {
                let elapsed = self.hold.min(clocks - self.md_debt);
                self.hold -= elapsed;
                self.md_debt += elapsed;
                continue;
            }
            self.vdp
                .set_line_cycles(((start + self.md_debt) / 7) as u16);
            let level = self.vdp.irq_level();
            let cycles = cpu.interrupt(self, level);
            let used = if cycles != 0 {
                self.vdp.ack_irq(level);
                cycles
            } else {
                cpu.step(self)
            };
            self.md_debt += 7 * used.clamp(1, 4096);
        }
        self.md_debt -= clocks;
        if std::mem::take(&mut self.zpending) {
            z80.reset();
        }
        if self.zreset || self.zrequest {
            self.z_debt = 0;
        } else {
            while self.z_debt < clocks {
                let used = z80.step(&mut SoundBus(self));
                self.z_debt += 15 * used.clamp(1, 4096);
            }
            self.z_debt -= clocks;
        }
        self.io.advance(clocks);
        self.sound.advance(clocks, self.addon.cart.pal());
    }

    fn vector_byte(&self, addr: u32) -> u8 {
        // The adapter routes exceptions to six-byte slots in the cartridge.
        let vector = match addr >> 2 {
            0 => 0x01000000,
            n => 0x880200 + (n - 1) * 6,
        };
        vector.to_be_bytes()[addr as usize & 3]
    }

    fn vdp_read(&mut self, addr: u32) -> u16 {
        match addr & 0x1c {
            0 => self.vdp.read_data(),
            4 => self.vdp.read_status(),
            8 | 12 => self.vdp.hv_counter(),
            _ => 0xffff,
        }
    }

    fn vdp_write(&mut self, addr: u32, value: u16) {
        match addr & 0x1c {
            0 => self.vdp.write_data(value),
            4 => {
                self.vdp.write_control(value);
                if let Some((source, words)) = self.vdp.dma_request() {
                    self.hold = self.vdp.dma_clocks(words);
                    for i in 0..words {
                        let a = (source & 0xfe0000) | ((source + i * 2) & 0x1ffff);
                        let data = match a {
                            0..=0x3fffff | 0x880000..=0x9fffff | 0xe00000..=0xffffff => {
                                self.read16(a)
                            }
                            _ => 0xffff,
                        };
                        self.vdp.dma_word(data);
                    }
                }
            }
            0x10 | 0x14 => self.sound.write_psg(value as u8),
            _ => {}
        }
    }

    // Convert the two MARS register layouts to one set of offsets.
    fn register(addr: u32) -> u32 {
        match addr {
            0xa15100..=0xa1517f => addr - 0xa15100,
            0xa15180..=0xa151ff => addr - 0xa15180 + 0x100,
            _ => addr - 0xa15200 + 0x200,
        }
    }

    fn addon_write(&mut self, a: u32, data: u16, mask: u16) {
        if a < 0x880000 {
            if self.addon.owns_video(Port::Md) {
                self.addon.video.store(a, data, mask);
            }
        } else {
            self.addon.write(Port::Md, Self::register(a), data, mask);
        }
    }
}

impl Bus for Base {
    fn read8(&mut self, addr: u32) -> u8 {
        let a = addr & 0xffffff;
        match a {
            0..=0xff => self.vector_byte(a),
            0x100..=0x3fffff if self.addon.dreq.mode & 1 != 0 => self.addon.cart.read(a),
            0x840000..=0x87ffff | 0xa15100..=0xa153ff => {
                self.read16(a & !1).to_be_bytes()[a as usize & 1]
            }
            0x880000..=0x8fffff => self.addon.cart.read(a - 0x880000),
            0x900000..=0x9fffff => self
                .addon
                .cart
                .read((a & 0xfffff) | (u32::from(self.addon.bank) << 20)),
            0xa00000..=0xa0ffff if self.zrequest || self.zreset => {
                z80::Bus::read(&mut SoundBus(self), a as u16)
            }
            0xa10000..=0xa1001f => self
                .io
                .read((a as usize & 31) >> 1, self.addon.cart.version),
            0xa11100 => u8::from(!self.zrequest && !self.zreset),
            0xa11200 => u8::from(!self.zreset),
            0xa11101 | 0xa11201 => 0,
            0xa130ec..=0xa130ef => b"MARS"[a as usize & 3],
            0xc00000..=0xdfffff if a & 0xe700e0 == 0xc00000 => {
                self.vdp_read(a).to_be_bytes()[a as usize & 1]
            }
            0xe00000..=0xffffff => self.ram[a as usize & 65535],
            _ => 0xff,
        }
    }

    fn read16(&mut self, addr: u32) -> u16 {
        let a = addr & 0xfffffe;
        match a {
            0x840000..=0x87ffff => {
                if self.addon.owns_video(Port::Md) {
                    self.addon.video.word(a)
                } else {
                    0xffff
                }
            }
            0xa15100..=0xa153ff => self.addon.read(Port::Md, Self::register(a)),
            0xc00000..=0xdfffff if a & 0xe700e0 == 0xc00000 => self.vdp_read(a),
            _ => u16::from_be_bytes([self.read8(a), self.read8(a + 1)]),
        }
    }

    fn write8(&mut self, addr: u32, value: u8) {
        let a = addr & 0xffffff;
        match a {
            0x100..=0x3fffff if self.addon.dreq.mode & 1 != 0 => self.addon.cart.write(a, value),
            0x840000..=0x87ffff | 0xa15100..=0xa153ff => {
                let (data, mask) = lane(a, value);
                self.addon_write(a & !1, data, mask);
            }
            0xa00000..=0xa0ffff if self.zrequest || self.zreset => {
                z80::Bus::write(&mut SoundBus(self), a as u16, value)
            }
            0xa10000..=0xa1001f => self.io.write((a as usize & 31) >> 1, value),
            0xa11100 => self.zrequest = value & 1 != 0,
            0xa11200 => {
                let reset = value & 1 == 0;
                if reset && !self.zreset {
                    self.zpending = true;
                    self.sound.reset_fm();
                }
                self.zreset = reset;
            }
            0xa130f1 => self.addon.cart.control = value & 3,
            0xc00000..=0xdfffff if a & 0xe700e0 == 0xc00000 => {
                if a & 0x10 == 0 || a & 1 != 0 {
                    self.vdp_write(a, u16::from(value) * 0x101);
                }
            }
            0xe00000..=0xffffff => self.ram[a as usize & 65535] = value,
            _ => {}
        }
    }

    fn write16(&mut self, addr: u32, value: u16) {
        let a = addr & 0xfffffe;
        match a {
            0x840000..=0x87ffff | 0xa15100..=0xa153ff => self.addon_write(a, value, !0),
            0xc00000..=0xdfffff if a & 0xe700e0 == 0xc00000 => self.vdp_write(a, value),
            _ => {
                self.write8(a, (value >> 8) as u8);
                self.write8(a + 1, value as u8);
            }
        }
    }

    fn reset_devices(&mut self) {
        self.zpending = true;
        self.zreset = true;
        self.sound.reset_fm();
    }
}

struct SoundBus<'a>(&'a mut Base);

impl z80::Bus for SoundBus<'_> {
    fn read(&mut self, addr: u16) -> u8 {
        match addr {
            0..=0x3fff => self.0.zram[addr as usize & 8191],
            0x4000..=0x5fff => self.0.sound.read_fm(),
            0x7f00..=0x7fff => self.0.read8(0xc00000 | u32::from(addr & 31)),
            0x8000..=0xffff if self.0.zbank & 0xff0000 != 0xa00000 => {
                self.0.read8(self.0.zbank | u32::from(addr & 0x7fff))
            }
            _ => 0xff,
        }
    }

    fn write(&mut self, addr: u16, value: u8) {
        match addr {
            0..=0x3fff => self.0.zram[addr as usize & 8191] = value,
            0x4000..=0x5fff => self.0.sound.write_fm(addr as u8 & 3, value),
            0x6000..=0x60ff => {
                self.0.zbank = ((self.0.zbank >> 1) | (u32::from(value & 1) << 23)) & 0xff8000;
            }
            0x7f00..=0x7fff => self.0.write8(0xc00000 | u32::from(addr & 31), value),
            0x8000..=0xffff if self.0.zbank & 0xff0000 != 0xa00000 => self
                .0
                .write8(self.0.zbank | u32::from(addr & 0x7fff), value),
            _ => {}
        }
    }
}
