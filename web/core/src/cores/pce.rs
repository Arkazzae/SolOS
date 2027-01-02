//! HuCards use the same four multitap ports as the native host.
use super::{Core, buttons, rgb565};
use crate::pad::*;

pub struct Pce(pce::Pce);

impl Pce {
    pub fn with_track(rom: Vec<u8>) -> Result<Self, String> {
        pce::Pce::with_cd_track(rom).map(Self)
    }

    pub fn new_cd(rom: &[u8]) -> Result<Self, String> {
        pce::Pce::new_cd(rom).map(Self).map_err(|e| e.to_string())
    }

    pub fn new_sgx(rom: &[u8]) -> Result<Self, String> {
        pce::Pce::new_sgx(rom).map(Self).map_err(|e| e.to_string())
    }

    pub fn new(rom: &[u8]) -> Result<Self, String> {
        pce::Pce::new(rom).map(Self).map_err(|e| e.to_string())
    }
}

impl Core for Pce {
    fn size(&self) -> (usize, usize) {
        self.0.dimensions()
    }

    fn pixel_aspect(&self) -> f64 {
        self.0.pixel_aspect()
    }

    fn frame_hz(&self) -> f64 {
        self.0.frame_hz()
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        let map = [
            (UP, pce::UP),
            (DOWN, pce::DOWN),
            (LEFT, pce::LEFT),
            (RIGHT, pce::RIGHT),
            (SOUTH, pce::II),
            (EAST, pce::I),
            (SELECT, pce::SELECT),
            (START, pce::RUN),
        ];
        let [a, b, c, d] = pads.map(|pad| buttons(pad, &map));
        self.0.run_frame([a, b, c, d, 0]);
    }

    fn picture(&self, out: &mut [u8]) {
        for (pixel, &color) in out.chunks_exact_mut(4).zip(self.0.frame()) {
            pixel.copy_from_slice(&rgb565(color));
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.0.audio(), true)
    }

    fn sample_hz(&self) -> u32 {
        pce::SAMPLE_HZ
    }

    fn save_state(&self) -> Vec<u8> {
        self.0.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.0.load_state(data).map_err(|e| e.to_string())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.0.save_data().map(<[u8]>::to_vec)
    }

    fn load_sram(&mut self, data: &[u8]) {
        if let Err(error) = self.0.load_save_data(data) {
            crate::log(&format!("solweb: the card's save: {error}"));
        }
    }
}
