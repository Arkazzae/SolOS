//! Sega Saturn. The worker's seekable CD image stays outside the machine state.
use super::{Core, buttons, rgba};
use crate::pad::*;
use ::saturn::{Saturn as Machine, bios::Trap, disc::Image, machine::BACKUP_SIZE, smpc::pad};
use std::io::{Read, Seek};

// The two rows match the Mega Drive layout. The triggers are the shoulders.
const MAP: [(u32, u16); 13] = [
    (WEST, pad::A),
    (SOUTH, pad::B),
    (EAST, pad::C),
    (L1, pad::X),
    (NORTH, pad::Y),
    (R1, pad::Z),
    (L2, pad::L),
    (R2, pad::R),
    (START, pad::START),
    (UP, pad::UP),
    (DOWN, pad::DOWN),
    (LEFT, pad::LEFT),
    (RIGHT, pad::RIGHT),
];

pub struct Saturn {
    machine: Machine,
    error: Option<String>,
}

impl Saturn {
    pub fn new(source: impl Read + Seek + Send + 'static) -> Result<Self, String> {
        let image = disc::cd_image(source).map_err(|e| e.to_string())?;
        let mut machine = Machine::new();
        machine.insert_disc(Some(Box::new(Image(image))));
        machine.boot()?;
        Ok(Self { machine, error: None })
    }
}

impl Core for Saturn {
    fn size(&self) -> (usize, usize) {
        let v = &self.machine.hw.vdp2;
        // A new machine or restored state has yet to render its first line.
        let (w, h) = match v.frame_size {
            (0, 0) => (v.width(), v.visible_lines()),
            size => size,
        };
        (w as usize, h as usize)
    }

    fn pixel_aspect(&self) -> f64 {
        let (w, h) = self.size();
        4.0 * h as f64 / (3.0 * w as f64)
    }

    fn frame_hz(&self) -> f64 {
        if self.machine.hw.vdp2.pal { 50.0 } else { 60.0 }
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        for (port, &held) in pads[..2].iter().enumerate() {
            self.machine.set_pad(port, buttons(held, &MAP));
        }
        self.machine.hw.scsp.out.clear();
        self.machine.run_frame();
    }

    fn fault(&self) -> Option<String> {
        match self.machine.last_trap {
            Some(Trap::Fault(vector)) => Some(format!("Saturn CPU exception {vector}")),
            Some(Trap::Exit) => Some("The game returned to the Saturn BIOS".into()),
            _ => self.error.clone(),
        }
    }

    fn picture(&self, out: &mut [u8]) {
        let (frame, _, _) = self.machine.frame();
        for (i, pixel) in out.chunks_exact_mut(4).enumerate() {
            pixel.copy_from_slice(&rgba(frame.get(i).copied().unwrap_or(0)));
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.machine.hw.scsp.out.as_flattened(), true)
    }

    fn sample_hz(&self) -> u32 {
        44_100
    }

    fn save_state(&self) -> Vec<u8> {
        self.machine.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        // Decode separately so an invalid slot leaves the running game intact.
        // Transfer the disc without resetting the restored CD buffers.
        let mut restored = Machine::new();
        restored.load_state(data).map_err(|_| "Invalid Saturn save state")?;
        restored.hw.cd.disc = self.machine.hw.cd.disc.take();
        self.machine = restored;
        self.error = None;
        Ok(())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        Some(self.machine.backup_ram().to_vec())
    }

    fn load_sram(&mut self, data: &[u8]) {
        if data.len() == BACKUP_SIZE {
            self.machine.load_backup_ram(data);
            self.error = None;
        } else {
            self.error = Some(format!("Expected 32 KiB of Saturn backup RAM, got {} bytes", data.len()));
        }
    }
}
