//! Each SH-2 has its own on-chip peripherals and data array. Both ports see
//! the same cartridge, SDRAM, communications registers and drawing buffer.
use crate::adapter::{Adapter, Port, lane};
use saturn::{Bus, Sh2, sh7604::OnChip};
use savestate::state;

#[derive(Clone)]
pub struct Processor {
    pub cpu: Sh2,
    chip: OnChip,
    cache_ram: Vec<u8>,
    debt: u32,
}
state!(Processor {
    cpu,
    chip,
    cache_ram,
    debt
});

impl Processor {
    pub fn new(hw: &Adapter, index: usize) -> Self {
        let mut cpu = Sh2::new();
        cpu.pc = hw.cart.long(0x3e0 + index * 4);
        cpu.vbr = hw.cart.long(0x3e8 + index * 4);
        cpu.gbr = 0x20004000;
        cpu.r[15] = if index == 0 { 0x06040000 } else { 0x0603f000 };
        let mut chip = OnChip::new();
        chip.bcr1 |= (index as u32) << 15;
        Self {
            cpu,
            chip,
            cache_ram: vec![0; 4096],
            debt: 0,
        }
    }

    pub fn valid(&self) -> bool {
        self.debt < 4096
            && self.chip.stall == 0
            && self.chip.cycle <= i64::MAX as u64
            && self.cpu.sr & !saturn::sh2::SR_MASK == 0
    }

    pub fn run(&mut self, hw: &mut Adapter, index: usize, budget: u32) {
        let mut bus = ShBus {
            hw,
            index,
            chip: &mut self.chip,
            cache_ram: &mut self.cache_ram,
            waits: 0,
        };
        let mut elapsed = self.debt;
        while elapsed < budget {
            let cycles = if bus.chip.dmaor & 7 == 1 && (bus.transfer(0) || bus.transfer(1)) {
                2
            } else {
                let irq = if self.cpu.mask() < 15 {
                    let external = bus.hw.interrupt(index);
                    let internal = bus.chip.pending();
                    match (external, internal) {
                        (Some(a), Some(b)) if b.0 > a.0 => Some(b),
                        _ => external.or(internal),
                    }
                } else {
                    None
                };
                if let Some((level, vector)) = irq
                    && let Some(n) = self.cpu.interrupt(&mut bus, level, vector)
                {
                    n
                } else if self.cpu.sleeping {
                    budget - elapsed
                } else {
                    self.cpu.step(&mut bus)
                }
            };
            let stall = std::mem::take(&mut bus.chip.stall).min(39);
            let clocks = cycles + stall + std::mem::take(&mut bus.waits);
            bus.chip.advance(clocks);
            elapsed += clocks;
        }
        self.debt = elapsed - budget;
    }
}

struct ShBus<'a> {
    hw: &'a mut Adapter,
    index: usize,
    chip: &'a mut OnChip,
    cache_ram: &'a mut [u8],
    waits: u32,
}

impl ShBus<'_> {
    // At most a single unit (or four longs in burst mode) per arbitration.
    // Even a zero transfer count, encoding 16 Mi units, cannot stall a frame.
    fn transfer(&mut self, ch: usize) -> bool {
        let control = self.chip.chcr[ch];
        if control & 3 != 1 {
            return false;
        }
        if control & 0x200 == 0 {
            if ch == 0 {
                if !self.hw.dreq.readable() {
                    return false;
                }
            } else if !std::mem::take(&mut self.hw.pwm.request) {
                return false;
            }
        }
        let mut src = self.chip.sar[ch];
        let mut dst = self.chip.dar[ch];
        let size = (control >> 10) & 3;
        let width = 1 << size.min(2);
        let bump = |addr: u32, mode: u32| match mode & 3 {
            1 => addr.wrapping_add(width),
            2 => addr.wrapping_sub(width),
            _ => addr,
        };
        let mut count = self.chip.tcr_dma[ch];
        let mut data = [0; 4];
        let units = if size == 3 { 4 } else { 1 };
        for word in &mut data[..units] {
            *word = match width {
                1 => u32::from(self.read8(src)),
                2 => u32::from(self.read16(src & !1)),
                _ => self.read32(src & !3),
            };
            src = bump(src, control >> 12);
        }
        for word in &data[..units] {
            match width {
                1 => self.write8(dst, *word as u8),
                2 => self.write16(dst & !1, *word as u16),
                _ => self.write32(dst & !3, *word),
            }
            dst = bump(dst, control >> 14);
        }
        count = count.wrapping_sub(1) & 0xffffff;
        self.chip.tcr_dma[ch] = count;
        self.chip.sar[ch] = src;
        self.chip.dar[ch] = dst;
        if count == 0 {
            self.chip.chcr[ch] |= 2;
        }
        true
    }

    fn store(&mut self, addr: u32, data: u16, mask: u16) {
        let port = Port::Sh(self.index);
        match addr & !0x20000000 {
            a @ 0x4000..=0x43ff => {
                self.waits += if a < 0x4100 { 1 } else { 5 };
                self.hw.write(port, a - 0x4000, data, mask);
            }
            0x04000000..=0x0403ffff if self.hw.owns_video(port) => {
                self.waits += 2;
                self.hw.video.store(addr, data, mask);
            }
            0x06000000..=0x0603ffff => {
                let i = addr as usize & 0x3fffe;
                if mask & 0xff00 != 0 {
                    self.hw.sdram[i] = (data >> 8) as u8;
                }
                if mask & 0x00ff != 0 {
                    self.hw.sdram[i + 1] = data as u8;
                }
            }
            0xc0000000..=0xc0000fff => {
                let i = addr as usize & 0xffe;
                if mask & 0xff00 != 0 {
                    self.cache_ram[i] = (data >> 8) as u8;
                }
                if mask & 0x00ff != 0 {
                    self.cache_ram[i + 1] = data as u8;
                }
            }
            _ => {}
        }
    }
}

impl Bus for ShBus<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        if addr >= 0xfffffe00 {
            return self.chip.read(addr, 1) as u8;
        }
        self.read16(addr & !1).to_be_bytes()[addr as usize & 1]
    }

    fn read16(&mut self, addr: u32) -> u16 {
        if addr >= 0xfffffe00 {
            return self.chip.read(addr, 2) as u16;
        }
        let port = Port::Sh(self.index);
        match addr & !0x20000000 {
            a @ 0x4000..=0x43ff => {
                self.waits += if a < 0x4100 { 1 } else { 5 };
                self.hw.read(port, a - 0x4000)
            }
            0x02000000..=0x023fffff => {
                self.waits += 5;
                let i = addr & 0x3ffffe;
                u16::from_be_bytes([self.hw.cart.read(i), self.hw.cart.read(i + 1)])
            }
            0x04000000..=0x0403ffff if self.hw.owns_video(port) => {
                self.waits += 4;
                self.hw.video.word(addr)
            }
            0x06000000..=0x0603ffff => {
                let i = addr as usize & 0x3fffe;
                u16::from_be_bytes([self.hw.sdram[i], self.hw.sdram[i + 1]])
            }
            0xc0000000..=0xc0000fff => {
                let i = addr as usize & 0xffe;
                u16::from_be_bytes([self.cache_ram[i], self.cache_ram[i + 1]])
            }
            _ => 0xffff,
        }
    }

    fn read32(&mut self, addr: u32) -> u32 {
        if addr >= 0xfffffe00 {
            self.chip.read(addr, 4)
        } else {
            (u32::from(self.read16(addr)) << 16) | u32::from(self.read16(addr + 2))
        }
    }

    fn write8(&mut self, addr: u32, value: u8) {
        if addr >= 0xfffffe00 {
            self.chip.write(addr, 1, u32::from(value));
        } else {
            let (data, mask) = lane(addr, value);
            self.store(addr & !1, data, mask);
        }
    }

    fn write16(&mut self, addr: u32, value: u16) {
        if addr >= 0xfffffe00 {
            self.chip.write(addr, 2, u32::from(value));
        } else {
            self.store(addr, value, !0);
        }
    }

    fn write32(&mut self, addr: u32, value: u32) {
        if addr >= 0xfffffe00 {
            self.chip.write(addr, 4, value);
        } else {
            self.store(addr, (value >> 16) as u16, !0);
            self.store(addr + 2, value as u16, !0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Mars, adapter::VINT, tests::diagnostic};
    use m68k::Bus as _;

    #[test]
    fn dreq_dma_moves_only_complete_banks_into_sdram() {
        let mut m = Mars::new(&diagnostic()).unwrap();
        let p = &mut m.sh[0];
        p.cpu.sleeping = true;
        p.chip.dmaor = 1;
        p.chip.sar[0] = 0x20004012;
        p.chip.dar[0] = 0x06002000;
        p.chip.chcr[0] = 0x44e1;
        p.chip.tcr_dma[0] = 8;
        m.base.write16(0xa15110, 8);
        m.base.write16(0xa15106, 4);
        for v in 1..=3 {
            m.base.write16(0xa15112, v);
        }
        p.run(&mut m.base.addon, 0, 40);
        assert_eq!(p.chip.tcr_dma[0], 8);
        for v in 4..=8 {
            m.base.write16(0xa15112, v);
        }
        assert_eq!(m.base.read16(0xa15106), 0x80);
        p.run(&mut m.base.addon, 0, 40);
        assert_eq!(p.chip.tcr_dma[0], 0);
        assert_eq!(p.chip.chcr[0] & 2, 2);
        assert_eq!(m.base.read16(0xa15106), 0);
        assert_eq!(
            m.base.addon.sdram[0x2000..0x2010],
            [0, 1, 0, 2, 0, 3, 0, 4, 0, 5, 0, 6, 0, 7, 0, 8]
        );
    }

    #[test]
    fn zero_length_auto_dma_is_bounded_by_the_cycle_budget() {
        let mut m = Mars::new(&diagnostic()).unwrap();
        let p = &mut m.sh[0];
        p.chip.dmaor = 1;
        p.chip.sar[0] = 0x06001000;
        p.chip.dar[0] = 0x06002000;
        p.chip.chcr[0] = 0x5a01;
        p.chip.tcr_dma[0] = 0;
        p.run(&mut m.base.addon, 0, 20);
        assert_eq!(p.chip.tcr_dma[0], 0x1000000 - 10);
        let sdram = &m.base.addon.sdram;
        assert_eq!(sdram[0x2000..0x2028], sdram[0x1000..0x1028]);
    }

    #[test]
    fn vertical_interrupt_wakes_a_sleeping_sh_and_vectors_to_the_handler() {
        let mut m = Mars::new(&diagnostic()).unwrap();
        let hw = &mut m.base.addon;
        let p = &mut m.sh[0];
        p.cpu.sr = 0;
        p.cpu.sleeping = true;
        hw.write(Port::Sh(0), 0, 8, !0);
        let vector = 70 * 4;
        hw.sdram[vector..vector + 4].copy_from_slice(&0x06000800u32.to_be_bytes());
        // MOV #42,R0 / SLEEP
        hw.sdram[0x800..0x804].copy_from_slice(&[0xe0, 42, 0, 0x1b]);
        hw.signal(VINT);
        p.run(hw, 0, 64);
        assert_eq!(p.cpu.r[0], 42);
        assert_eq!(p.cpu.mask(), 12);
        assert_eq!(p.cpu.r[15], 0x0603fff8);
        assert_eq!(p.cpu.pc, 0x06000804);
    }
}
