//! Atari 2600 joysticks. Start resets the console and View selects a game variant.
use super::{Core, buttons};
use solui::input::Action::*;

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

    fn aspect(&self) -> f64 {
        // A 160-pixel scanline fills the width of the TV.
        4.0 * a2600::HEIGHT as f64 / (3.0 * a2600::WIDTH as f64)
    }

    fn square_aspect(&self) -> f64 {
        1.0
    }

    fn lettered(&self) -> bool {
        false
    }

    fn run_frame(&mut self, pad: u32) {
        self.run_frame_players([pad, 0, 0, 0]);
    }

    fn run_frame_players(&mut self, pads: [u32; solui::input::PLAYERS]) {
        let map = [
            (Up, a2600::UP),
            (Down, a2600::DOWN),
            (Left, a2600::LEFT),
            (Right, a2600::RIGHT),
            (Accept, a2600::FIRE),
            (Menu, a2600::RESET),
            (View, a2600::SELECT),
        ];
        self.0.run_frame(buttons(pads[0], &map), buttons(pads[1], &map));
    }

    fn picture(&self, out: &mut [u16]) {
        let pixels = self.0.pixels();
        let n = pixels.len().min(out.len());
        out[..n].copy_from_slice(&pixels[..n]);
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
