//! Frame-driven machines using the standard gamepad layout.
use super::{Core, rgb565};

pub struct Console(pub Box<dyn retro::Machine>);

impl Core for Console {
    fn size(&self) -> (usize, usize) {
        self.0.size()
    }

    fn pixel_aspect(&self) -> f64 {
        self.0.pixel_aspect()
    }

    fn frame_hz(&self) -> f64 {
        self.0.frame_hz()
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        self.0.run_frame(pads);
    }

    fn stylus(&mut self, at: Option<(u16, u16)>) {
        self.0.stylus(at);
    }

    fn fault(&self) -> Option<String> {
        self.0.fault()
    }

    fn picture(&self, out: &mut [u8]) {
        for (pixel, &color) in out.chunks_exact_mut(4).zip(self.0.pixels()) {
            pixel.copy_from_slice(&rgb565(color));
        }
    }

    fn sample_hz(&self) -> u32 {
        48_000
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.0.audio(), true)
    }

    fn save_state(&self) -> Vec<u8> {
        self.0.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.0.load_state(data)
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.0.sram()
    }

    fn load_sram(&mut self, data: &[u8]) {
        if let Err(e) = self.0.load_sram(data) {
            crate::log(&format!("solweb: save data: {e}"));
        }
    }
}
