//! Nintendo 64. Keep the RDP on the worker thread so native and browser
//! checks take the same field, without requiring shared WebAssembly memory.
use super::{Core, buttons, rgba};
use crate::pad::*;

pub struct N64 {
    machine: n64::N64,
    size: (usize, usize),
}

impl N64 {
    pub fn new(rom: &[u8]) -> Result<Self, String> {
        let mut machine = n64::N64::new(rom).map_err(|error| error.to_string())?;
        machine.set_controllers(4);
        machine.set_rdp_thread(false);
        machine.set_rsp_acceleration(true);
        machine.set_rdp_acceleration(true);
        machine.set_gfx_hle(true);
        machine.set_audio_hle(true);
        Ok(Self { machine, size: (320, 240) })
    }
}

impl Core for N64 {
    fn size(&self) -> (usize, usize) {
        self.size
    }

    fn pixel_aspect(&self) -> f64 {
        4.0 * self.size.1 as f64 / (3.0 * self.size.0 as f64)
    }

    fn frame_hz(&self) -> f64 {
        if self.machine.region() == n64::Region::Pal { 50.0 } else { 60.0 }
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        let map = [
            (SOUTH, n64::A), (WEST, n64::B), (L2, n64::Z), (START, n64::START),
            (UP, n64::UP), (DOWN, n64::DOWN), (LEFT, n64::LEFT), (RIGHT, n64::RIGHT),
            (L1, n64::L), (R1, n64::R), (SELECT, n64::C_UP), (EAST, n64::C_DOWN),
            (NORTH, n64::C_LEFT), (R2, n64::C_RIGHT),
        ];
        let held = pads.map(|pad| buttons(pad, &map));
        for (port, pad) in pads.into_iter().enumerate() {
            // The input layer packs the two signed stick axes above the button bits.
            let stick = ((pad >> 16) as i8, (pad >> 24) as i8);
            self.machine.set_controller(port, held[port], stick);
        }
        self.machine.run_frame(held[0]);
        let (_, width, height) = self.machine.frame();
        if width != 0 && height != 0 {
            self.size = (width, height);
        }
    }

    fn picture(&self, out: &mut [u8]) {
        let (pixels, width, height) = self.machine.frame();
        if (width, height) == self.size {
            for (pixel, &color) in out.chunks_exact_mut(4).zip(pixels) {
                pixel.copy_from_slice(&rgba(color));
            }
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.machine.audio(), true)
    }

    fn sample_hz(&self) -> u32 {
        n64::SAMPLE_HZ
    }

    fn save_state(&self) -> Vec<u8> {
        self.machine.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.machine.load_state(data).map_err(|e| e.to_string())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.machine.save_data()
    }

    fn load_sram(&mut self, data: &[u8]) {
        self.machine.load_save_data(data);
    }
}
