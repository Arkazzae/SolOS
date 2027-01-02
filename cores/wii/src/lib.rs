//! Experimental direct-boot Wii homebrew. No host files, firmware or IOS.
//! The software PowerPC interpreter is shared with the GameCube crate,
//! instantiated against Wii RAM and device mappings. No native JIT here.

mod audio;
#[allow(dead_code)]
#[path = "../../gamecube/src/cpu.rs"]
mod cpu;
mod devices;
mod dol;
#[allow(dead_code)]
#[path = "../../gamecube/src/fpu.rs"]
mod fpu;
mod memory;
mod si;
mod state;
mod video;

use cpu::{Cpu, CpuError, MSR_EE, MSR_FP, SPR_DEC};
use fpu::Fpu;
use memory::{Memory, MemoryError};
use retro::Machine;
use video::{DEFAULT_SIZE, LINES};

// Fixed instruction budget for slower targets. Scale elapsed Broadway
// clocks independently of the host to maintain 60.75 MHz TB and DEC.
const CLOCKS_PER_STEP: u64 = 60;
const STEPS: u32 = (729_000_000 / 60 / CLOCKS_PER_STEP) as u32;
const SAMPLES: u32 = 48_000 / 60;
const PVR: u32 = 0x0008_7200;

pub struct Wii {
    image_crc: u32,
    cpu: Cpu,
    fpu: Fpu,
    memory: Memory,
    fault: Option<String>,
    size: (usize, usize),
    pixels: Vec<u16>,
    audio: Vec<i16>,
}

impl Wii {
    pub fn new(image: &[u8]) -> Result<Self, String> {
        let mut memory = Memory::default();
        let pc = dol::load(image, &mut memory.ram)?;
        let mut cpu = Cpu {
            pc,
            msr: MSR_FP | 0x32,
            ..Cpu::default()
        };
        cpu.gpr[1] = 0x817f_ffe0;
        cpu.spr[SPR_DEC] = u32::MAX;
        Ok(Self {
            image_crc: crc32fast::hash(image),
            cpu,
            fpu: Fpu::default(),
            memory,
            fault: None,
            size: DEFAULT_SIZE,
            pixels: vec![0; DEFAULT_SIZE.0 * DEFAULT_SIZE.1],
            audio: Vec::with_capacity(SAMPLES as usize * 2),
        })
    }

    fn execute(&mut self, word: u32) -> Result<(), CpuError> {
        let op = word >> 26;
        let xo = (word >> 1) & 1023;
        let fp = matches!(op, 4 | 48..=57 | 59..=61 | 63)
            || op == 31 && matches!(xo, 535 | 567 | 599 | 631 | 663 | 695 | 727 | 759 | 983);
        if fp {
            if self.cpu.msr & MSR_FP == 0 && !(op == 4 && xo == 1014) {
                self.cpu.exception(0x800, self.cpu.pc, 0);
                return Ok(());
            }
            self.fpu.execute(&mut self.cpu, &mut self.memory, word)?;
            self.cpu.pc = self.cpu.pc.wrapping_add(4);
            return Ok(());
        }
        // mfspr rD,PVR identifies Broadway. All remaining system registers
        // are handled by the shared interpreter.
        if word & !0x03e0_0000 == 0x7c1f_42a6 {
            self.cpu.gpr[((word >> 21) & 31) as usize] = PVR;
            self.cpu.pc = self.cpu.pc.wrapping_add(4);
            return Ok(());
        }
        self.cpu.execute(&mut self.memory, word)
    }

    fn run_steps(&mut self, mut count: u32) -> Result<(), CpuError> {
        while count != 0 {
            let interrupts = self.cpu.msr & MSR_EE != 0;
            if interrupts {
                if self.memory.devices.interrupt() {
                    self.cpu.exception(0x500, self.cpu.pc, 0);
                } else if self.cpu.decrementer_pending {
                    self.cpu.decrementer_pending = false;
                    self.cpu.exception(0x900, self.cpu.pc, 0);
                }
            }
            let pc = self.cpu.pc;
            if pc & 3 != 0 {
                return Err(CpuError::Memory {
                    pc,
                    source: MemoryError::Unaligned {
                        address: pc,
                        alignment: 4,
                    },
                });
            }
            let word = self
                .memory
                .read_u32(pc)
                .map_err(|source| CpuError::Memory { pc, source })?;
            let steps = if word == 0x4800_0000 {
                // Branch to self until the next event, including a DEC edge.
                if interrupts {
                    count.min(self.cpu.spr[SPR_DEC] / (CLOCKS_PER_STEP as u32 / 12) + 1)
                } else {
                    count
                }
            } else {
                self.execute(word)?;
                1
            };
            let clocks = u64::from(steps) * CLOCKS_PER_STEP;
            self.cpu.tick(clocks);
            self.memory.devices.clocks = self.memory.devices.clocks.wrapping_add(clocks);
            count -= steps;
        }
        Ok(())
    }

    fn advance(&mut self, pads: [u32; 4]) -> Result<(), CpuError> {
        self.memory.devices.si.input(pads);
        let mut at = 0;
        let mut line = 0;
        // Interleave beam and DMA events. Each deadline is relative to the
        // frame origin so rounding never accumulates across samples.
        for pair in 1..=SAMPLES {
            let deadline = pair * STEPS / SAMPLES;
            while line < LINES && line * STEPS / LINES < deadline {
                let next = line * STEPS / LINES;
                self.run_steps(next - at)?;
                self.memory.devices.vi.line(line);
                at = next;
                line += 1;
            }
            self.run_steps(deadline - at)?;
            at = deadline;
            let sample = self.memory.devices.audio.sample(&self.memory.ram);
            self.audio.extend_from_slice(&sample);
        }
        Ok(())
    }

    fn scanout(&mut self) {
        self.size = self.memory.devices.vi.scanout(&self.memory.ram, &mut self.pixels);
    }
}

impl Machine for Wii {
    fn size(&self) -> (usize, usize) {
        self.size
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        self.audio.clear();
        if self.fault.is_none() {
            if let Err(error) = self.advance(pads) {
                self.fault = Some(error.to_string());
            }
            self.scanout();
        }
        self.audio.resize(SAMPLES as usize * 2, 0);
    }

    fn pixels(&self) -> &[u16] {
        &self.pixels
    }
    fn audio(&self) -> &[i16] {
        &self.audio
    }
    fn fault(&self) -> Option<String> {
        self.fault.clone()
    }
    fn save_state(&self) -> Vec<u8> {
        self.snapshot()
    }
    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.restore(data)
            .map_err(|_| "invalid Wii state or different DOL".into())
    }
}

#[cfg(test)]
mod tests;
