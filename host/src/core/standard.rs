//! Frame-driven machines using the standard gamepad layout.
use super::{Core, buttons};
use solui::input::Action::*;
use retro::pad::*;

pub struct Console(pub Box<dyn retro::Machine>);

impl Core for Console {
    fn size(&self) -> (usize, usize) {
        self.0.size()
    }

    fn aspect(&self) -> f64 {
        self.0.pixel_aspect()
    }

    fn frame_hz(&self) -> u32 {
        self.0.frame_hz().round() as u32
    }

    fn frame_rate(&self) -> f64 {
        self.0.frame_hz()
    }

    fn square_aspect(&self) -> f64 {
        1.0
    }

    fn run_frame(&mut self, pad: u32) {
        self.run_frame_players([pad, 0, 0, 0]);
    }

    fn run_frame_players(&mut self, pads: [u32; solui::input::PLAYERS]) {
        let map = [
            (Up, UP), (Down, DOWN), (Left, LEFT), (Right, RIGHT),
            (Accept, SOUTH), (Back, EAST), (X, WEST), (Y, NORTH),
            (PrevTab, L1), (NextTab, R1), (PrevPage, L2), (NextPage, R2),
            (View, SELECT), (Menu, START),
        ];
        self.0.run_frame(pads.map(|p| buttons(p, &map)));
    }

    fn outcome(&self) -> Option<Result<(), String>> {
        self.0.fault().map(Err)
    }

    fn picture(&self, out: &mut [u16]) {
        let frame = self.0.pixels();
        let n = frame.len().min(out.len());
        out[..n].copy_from_slice(&frame[..n]);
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
            eprintln!("solhost: save data: {e}");
        }
    }

    fn try_load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        self.0.load_sram(data)
    }
}
