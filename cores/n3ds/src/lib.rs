//! Nintendo 3DS homebrew interpreter. See docs/n3ds.md for the supported
//! user-mode environment. No file I/O, system firmware or host clock.

mod arm11;
mod csnd;
mod gsp;
mod hid;
mod kernel;
mod loader;
mod memory;
mod vfp;

use arm11::Arm11;
use kernel::{CLOCK, Kernel};
use loader::Program;
use memory::Memory;
use nds::cpu::Bus;
use retro::Machine;
use savestate::{BadState, State, state, take};
use std::sync::Arc;

const TAG: &[u8; 8] = b"SOL3DSX1";
const STEPS: u64 = 200_000;
pub const WIDTH: usize = 400;
pub const HEIGHT: usize = 480;

pub struct ThreeDs {
    cpu: Arm11,
    kernel: Kernel,
    mem: Memory,
    pixels: Vec<u16>,
    sound: [i16; 1600],
    fault: Option<String>,
}

state!(ThreeDs {
    cpu,
    kernel,
    mem,
    sound
});

impl ThreeDs {
    pub fn new(image: &[u8]) -> Result<Self, String> {
        let mut machine = Self::blank(Arc::new(Program::parse(image)?));
        // Configuration memory: user-mode kernel version and application RAM.
        machine.mem.write32(0x1ff8_0000, 0x0223_0000);
        machine.mem.write32(0x1ff8_0040, 64 << 20);
        Ok(machine)
    }

    fn blank(program: Arc<Program>) -> Self {
        Self {
            cpu: Arm11::new(),
            kernel: Kernel::new(),
            mem: Memory::new(program),
            pixels: vec![0; WIDTH * HEIGHT],
            sound: [0; 1600],
            fault: None,
        }
    }

    fn execute(&mut self) -> Result<(), String> {
        let mut budget = 8 << 20;
        let mut spent = 0;
        let start = self.kernel.ticks();
        while spent < STEPS {
            let svc = self.cpu.step(&mut self.mem)?;
            spent += 1;
            if let Some(n) = svc {
                let tick = start.wrapping_add(spent * CLOCK / (STEPS * 60));
                if self
                    .kernel
                    .svc(n, &mut self.cpu.core, &mut self.mem, tick, &mut budget)?
                {
                    break;
                }
                spent += 256;
            }
            if let Some(a) = self.mem.abort {
                return Err(format!("invalid ARM11 write at {a:#010x}"));
            }
        }
        Ok(())
    }

    fn draw(&mut self) {
        self.kernel.gsp.draw(&self.mem, &mut self.pixels);
        let hid = &self.kernel.hid;
        if hid.aim {
            let (x, y) = hid.cursor;
            for d in -5..=5 {
                for (u, v) in [(x as i32 + d, y as i32), (x as i32, y as i32 + d)] {
                    if (0..320).contains(&u) && (0..240).contains(&v) {
                        let p = (240 + v as usize) * WIDTH + 40 + u as usize;
                        self.pixels[p] = if d == 0 { 0 } else { 0xffff };
                    }
                }
            }
        }
    }

    fn restore(&mut self, mut input: &[u8]) -> Result<(), BadState> {
        let mut id = 0u32;
        id.load(&mut input)?;
        if id != self.mem.program.id {
            return Err(BadState);
        }
        self.load(&mut input)?;
        let mut len = 0usize;
        len.load(&mut input)?;
        if len > 512 || len != input.len() || !self.cpu.valid() || !self.kernel.valid() {
            return Err(BadState);
        }
        if len != 0 {
            self.fault = Some(
                std::str::from_utf8(take(&mut input, len)?)
                    .map_err(|_| BadState)?
                    .into(),
            );
        }
        self.draw();
        Ok(())
    }
}

impl Machine for ThreeDs {
    fn size(&self) -> (usize, usize) {
        (WIDTH, HEIGHT)
    }
    fn pixels(&self) -> &[u16] {
        &self.pixels
    }
    fn audio(&self) -> &[i16] {
        &self.sound
    }
    fn fault(&self) -> Option<String> {
        self.fault.clone()
    }
    fn stylus(&mut self, at: Option<(u16, u16)>) {
        self.kernel.hid.pointer = at.filter(|&(x, y)| x < 320 && y < 240);
    }
    fn run_frame(&mut self, pads: [u32; 4]) {
        if self.fault.is_some() {
            self.sound.fill(0);
            return;
        }
        if self.kernel.begin(&mut self.mem, pads[0])
            && let Err(e) = self.execute()
        {
            self.fault = Some(e);
        }
        self.kernel.finish(&mut self.mem);
        self.kernel.csnd.mix(&self.mem, &mut self.sound);
        self.draw();
    }
    fn save_state(&self) -> Vec<u8> {
        let mut data = TAG.to_vec();
        self.mem.program.id.save(&mut data);
        self.save(&mut data);
        let fault = self.fault.as_deref().unwrap_or("").as_bytes();
        fault.len().save(&mut data);
        data.extend_from_slice(fault);
        crc32fast::hash(&data).save(&mut data);
        data
    }
    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        if data.len() < 16 || !data.starts_with(TAG) {
            return Err("unsupported 3DSX state".into());
        }
        let (body, crc) = data.split_at(data.len() - 4);
        if crc32fast::hash(body).to_le_bytes() != crc {
            return Err("corrupt 3DSX state".into());
        }
        let mut next = Self::blank(self.mem.program.clone());
        next.restore(&body[8..])
            .map_err(|_| "invalid or mismatched 3DSX state")?;
        *self = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
