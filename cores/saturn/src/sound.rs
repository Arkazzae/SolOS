//! The sound side of the machine: the 68000 that runs the game's sound driver out of sound RAM, the SCSP's bus as it
//! sees it, and the glue to the main CPUs (the SMPC switches the 68000 on and off, the SCSP interrupts the SCU).
//!
//! The 68000's map: the 512 KB of sound RAM from address 0, mirrored through the first megabyte, and the SCSP's registers
//! at `0x100000`. It runs at 11.29 MHz, 0.394 of the machine's CPU clock.
use crate::machine::Hw;
use crate::scsp::Scsp;

const CPU_CLOCK: i64 = 28_636_360;
const SOUND_CLOCK: i64 = 11_289_600;

/// The 68000's bus.
pub struct SoundBus<'a>(pub &'a mut Scsp);

impl m68k::Bus for SoundBus<'_> {
    fn read8(&mut self, addr: u32) -> u8 {
        let a = addr & 0xff_ffff;
        if a < 0x10_0000 {
            self.0.ram[a as usize & (crate::scsp::RAM_SIZE - 1)]
        } else if a < 0x10_1000 {
            let w = self.0.read16(a & 0xffe);
            if a & 1 == 0 { (w >> 8) as u8 } else { w as u8 }
        } else {
            0
        }
    }

    fn write8(&mut self, addr: u32, value: u8) {
        let a = addr & 0xff_ffff;
        if a < 0x10_0000 {
            self.0.ram[a as usize & (crate::scsp::RAM_SIZE - 1)] = value;
        } else if a < 0x10_1000 {
            let reg = a & 0xffe;
            let old = self.0.read16(reg);
            let new = if a & 1 == 0 { (old & 0x00ff) | u16::from(value) << 8 } else { (old & 0xff00) | u16::from(value) };
            self.0.write16(reg, new);
        }
    }

    fn read16(&mut self, addr: u32) -> u16 {
        let a = addr & 0xff_ffff;
        if a < 0x10_0000 {
            self.0.ram_read(a, 2) as u16
        } else if a < 0x10_1000 {
            self.0.read16(a & 0xffe)
        } else {
            0
        }
    }

    fn write16(&mut self, addr: u32, value: u16) {
        let a = addr & 0xff_ffff;
        if a < 0x10_0000 {
            self.0.ram_write(a, 2, u32::from(value));
        } else if a < 0x10_1000 {
            self.0.write16(a & 0xffe, value);
        }
    }
}

impl Hw {
    /// The SMPC switched the sound CPU on: it starts from the vectors the driver left at the start of sound RAM.
    pub fn sound_cpu_on(&mut self) {
        self.sound_on = true;
        let mut bus = SoundBus(&mut self.scsp);
        self.m68k.reset(&mut bus);
        self.m68k_debt = 0;
    }

    /// Time passes (the master's cycles): the SCSP makes its samples and the sound CPU runs.
    pub fn sound_tick(&mut self, cycles: u32) {
        // CD audio goes to the SCSP's external inputs.
        if !self.cd.cdda.is_empty() {
            self.scsp.exts.extend(self.cd.cdda.drain(..));
            let excess = self.scsp.exts.len().saturating_sub(4096);
            self.scsp.exts.drain(..excess);
        }
        if self.sound_on {
            self.m68k_debt += i64::from(cycles) * SOUND_CLOCK;
            let mut bus = SoundBus(&mut self.scsp);
            while self.m68k_debt > 0 {
                let mut c = 0;
                let level = bus.0.cpu_irq_level();
                if level > 0 {
                    c += self.m68k.interrupt(&mut bus, level);
                }
                c += self.m68k.step(&mut bus);
                self.m68k_debt -= i64::from(c.max(1)) * CPU_CLOCK;
            }
        }
        self.scsp.run(cycles);
        if self.scsp.out.len() > 1 << 17 {
            self.scsp.out.drain(..1 << 16);
        }
        let line = self.scsp.main_irq();
        if line && !self.sound_irq_line {
            self.scu_raise(crate::scu::INT_SOUND_REQUEST);
        }
        self.sound_irq_line = line;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(ws: &[u16]) -> Vec<u8> {
        ws.iter().flat_map(|w| w.to_be_bytes()).collect()
    }

    /// Sound RAM as the main CPU loads it before switching the 68000 on.
    fn load(hw: &mut Hw, at: u32, bytes: &[u8]) {
        for (i, b) in bytes.iter().enumerate() {
            hw.write(0, 0x25a0_0000 + at + i as u32, 1, u32::from(*b));
        }
    }

    #[test]
    fn the_sound_cpu_runs_its_driver_and_writes_scsp_registers() {
        let mut hw = Hw::new();
        load(&mut hw, 0, &[0, 0, 0x10, 0, 0, 0, 0x04, 0]); // SP = 0x1000, PC = 0x400
        // move.w #$1234,$100030 ; bra.s *
        load(&mut hw, 0x400, &words(&[0x33fc, 0x1234, 0x0010, 0x0030, 0x60fe]));
        assert_eq!(hw.scsp.read16(0x30), 0);
        hw.sound_cpu_on();
        hw.sound_tick(2000);
        assert_eq!(hw.scsp.read16(0x30), 0x1234);
        // the main CPU sees the same registers at 0x05B00000
        assert_eq!(hw.read(0, 0x25b0_0030, 2), 0x1234);
        // and writes them: a byte at an odd address is the register's low byte
        hw.write(0, 0x25b0_0031, 1, 0x56);
        assert_eq!(hw.scsp.read16(0x30), 0x1256);
    }

    #[test]
    fn the_sound_cpu_takes_the_scsps_interrupt_and_asks_the_main_cpu() {
        let mut hw = Hw::new();
        // vectors: SP, PC, and the level 5 autovector (29) at 0x74 -> handler at 0x500
        let mut vec = vec![0u8; 0x80];
        vec[0..8].copy_from_slice(&[0, 0, 0x10, 0, 0, 0, 0x04, 0]);
        vec[0x74..0x78].copy_from_slice(&[0, 0, 0x05, 0]);
        load(&mut hw, 0, &vec);
        // main: move #$2000,sr (interrupts open); bra.s *
        load(&mut hw, 0x400, &words(&[0x46fc, 0x2000, 0x60fe]));
        // handler: move.w #$0020,$10042c (MCIPD bit 5: ask the main CPU); move.w #$0040,$100422 (SCIRE timer A); rte
        load(&mut hw, 0x500, &words(&[0x33fc, 0x0020, 0x0010, 0x042c, 0x33fc, 0x0040, 0x0010, 0x0422, 0x4e73]));
        hw.scsp.write16(0x418, 0xfc); // timer A overflows after 4 samples
        hw.scsp.write16(0x41e, 0x40); // SCIEB: timer A
        hw.scsp.write16(0x424, 1 << 6); // SCILV0 bit 6
        hw.scsp.write16(0x428, 1 << 6); // SCILV2 bit 6: level 5
        hw.scsp.write16(0x42a, 0x20); // MCIEB: the sound request
        hw.sound_cpu_on();
        for _ in 0..400 {
            hw.sound_tick(100);
        }
        assert_ne!(hw.scu.ist & (1 << crate::scu::INT_SOUND_REQUEST), 0, "the SCU heard the sound request");
        assert_eq!(hw.scsp.read16(0x420) & 0x40, 0, "the handler acknowledged the timer");
    }

    #[test]
    fn cd_audio_reaches_the_scsps_external_input() {
        let mut hw = Hw::new();
        hw.cd.cdda.extend([[1000, -1000]; 10]);
        hw.sound_tick(1000);
        assert!(hw.cd.cdda.is_empty());
        assert!(hw.scsp.exts.len() <= 10);
    }
}
