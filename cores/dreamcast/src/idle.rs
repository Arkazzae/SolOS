//! An SH-4 waiting for an interrupt often polls a flag in RAM, sometimes through
//! a callback. Prove one full turn is a fixed point on a private CPU. Only
//! ordinary RAM reads are allowed, and only until the next device update.

use crate::{Bus, Fault, Sh4};

struct Probe<'a> {
    ram: &'a [u8],
    failed: bool,
}

impl Probe<'_> {
    fn read<const N: usize>(&self, addr: u32) -> Result<[u8; N], Fault> {
        if addr >> 29 == 7 || addr & 0x1c00_0000 != 0x0c00_0000 || addr as usize % N != 0 {
            return Err(Fault::address_error_read(addr));
        }
        let at = (addr & 0xff_ffff) as usize;
        Ok(self.ram[at..at + N].try_into().unwrap())
    }
}

impl Bus for Probe<'_> {
    fn fetch(&mut self, addr: u32) -> Result<u16, Fault> {
        // The run loop intercepts BIOS vectors and calls on this page.
        if addr & 0x1fff_f000 == 0x0c00_0000 {
            return Err(Fault::address_error_read(addr));
        }
        self.read16(addr)
    }
    fn read8(&mut self, addr: u32) -> Result<u8, Fault> {
        self.read(addr).map(u8::from_le_bytes)
    }
    fn read16(&mut self, addr: u32) -> Result<u16, Fault> {
        self.read(addr).map(u16::from_le_bytes)
    }
    fn read32(&mut self, addr: u32) -> Result<u32, Fault> {
        self.read(addr).map(u32::from_le_bytes)
    }
    fn read64(&mut self, addr: u32) -> Result<u64, Fault> {
        self.read(addr).map(u64::from_le_bytes)
    }
    fn write8(&mut self, addr: u32, _: u8) -> Result<(), Fault> {
        Err(Fault::address_error_write(addr))
    }
    fn write16(&mut self, addr: u32, _: u16) -> Result<(), Fault> {
        Err(Fault::address_error_write(addr))
    }
    fn write32(&mut self, addr: u32, _: u32) -> Result<(), Fault> {
        Err(Fault::address_error_write(addr))
    }
    fn write64(&mut self, addr: u32, _: u64) -> Result<(), Fault> {
        Err(Fault::address_error_write(addr))
    }
    fn pref(&mut self, _: u32) {
        self.failed = true;
    }
    fn ldtlb(&mut self) {
        self.failed = true;
    }
    fn events(&mut self, _: u32, _: u32, _: u32, _: u32) {
        self.failed = true;
    }
}

/// A whole number of turns. The interpreter still runs any tail, so even an
/// interrupt between two loads sees the right registers and delay slot.
pub fn skip(cpu: &Sh4, ram: &[u8], budget: u64) -> u64 {
    let mut bus = Probe { ram, failed: false };
    let mut next = cpu.clone();
    for period in 1..=48 {
        let Ok(op) = bus.fetch(next.pc) else { break };
        if !next.step_op(&mut bus, op.into()) || bus.failed || next.sleeping {
            break;
        }
        if next.pc == cpu.pc {
            if next == *cpu {
                return budget - budget % period;
            }
            break;
        }
    }
    0
}
