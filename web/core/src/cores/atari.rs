//! Atari 2600 joysticks. Start resets the console and View selects a game variant.
use super::{Core, buttons, rgb565};
use crate::pad::*;

pub struct Atari(a2600::A2600);

impl Atari {
    pub fn new(rom: &[u8]) -> Result<Self, String> {
        a2600::A2600::new(rom).map(Self).map_err(|e| e.to_string())
    }
}

impl Core for Atari {
    fn size(&self) -> (usize, usize) {
        (a2600::WIDTH, a2600::HEIGHT)
    }

    fn pixel_aspect(&self) -> f64 {
        // A 160-pixel scanline fills the width of the TV.
        4.0 * a2600::HEIGHT as f64 / (3.0 * a2600::WIDTH as f64)
    }

    fn frame_hz(&self) -> f64 {
        60.0
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        let map = [
            (UP, a2600::UP),
            (DOWN, a2600::DOWN),
            (LEFT, a2600::LEFT),
            (RIGHT, a2600::RIGHT),
            (SOUTH, a2600::FIRE),
            (START, a2600::RESET),
            (SELECT, a2600::SELECT),
        ];
        self.0.run_frame(buttons(pads[0], &map), buttons(pads[1], &map));
    }

    fn picture(&self, out: &mut [u8]) {
        for (pixel, &color) in out.chunks_exact_mut(4).zip(self.0.pixels()) {
            pixel.copy_from_slice(&rgb565(color));
        }
    }

    fn sample_hz(&self) -> u32 {
        48000
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.0.audio(), true)
    }

    fn save_state(&self) -> Vec<u8> {
        self.0.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.0.load_state(data).map_err(|e| e.to_string())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        None
    }

    fn load_sram(&mut self, _data: &[u8]) {}
}
