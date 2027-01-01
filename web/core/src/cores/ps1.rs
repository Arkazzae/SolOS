//! PlayStation. The worker keeps the disc and the core asks for sectors.
use super::{Core, buttons};
use crate::pad::*;
use psx::buttons as ps;
use std::cell::RefCell;
use std::io::{Read, Seek};

struct Disc(Box<dyn disc::Image>);

impl psx::Disc for Disc {
    fn read(&mut self, lba: u32, sector: &mut [u8; 2352]) -> bool {
        self.0.read(lba, sector)
    }

    fn tracks(&self) -> Vec<psx::Track> {
        self.0.tracks().iter().map(|t| psx::Track { start: t.start, audio: t.audio }).collect()
    }

    fn end(&self) -> u32 {
        self.0.end()
    }
}

pub struct Ps1 {
    machine: RefCell<psx::Psx>,
    size: (usize, usize),
    audio: Vec<i16>,
    error: Option<String>,
}

impl Ps1 {
    pub fn new(source: impl Read + Seek + Send + 'static) -> Result<Self, String> {
        let disc = disc::cd_image(source).map_err(|e| e.to_string())?;
        let mut machine = psx::Psx::with_disc(Disc(disc)).map_err(|e| e.to_string())?;
        machine.set_gpu_thread(false);
        machine.set_second_pad(true);
        Ok(Self { machine: RefCell::new(machine), size: (320, 240), audio: Vec::new(), error: None })
    }
}

impl Core for Ps1 {
    fn size(&self) -> (usize, usize) {
        self.size
    }

    fn pixel_aspect(&self) -> f64 {
        4.0 * self.size.1 as f64 / (3.0 * self.size.0 as f64)
    }

    fn frame_hz(&self) -> f64 {
        60.0
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        let map = [
            (SOUTH, ps::CROSS), (EAST, ps::CIRCLE), (WEST, ps::SQUARE), (NORTH, ps::TRIANGLE),
            (L1, ps::L1), (R1, ps::R1), (L2, ps::L2), (R2, ps::R2),
            (SELECT, ps::SELECT), (START, ps::START),
            (UP, ps::UP), (DOWN, ps::DOWN), (LEFT, ps::LEFT), (RIGHT, ps::RIGHT),
        ];
        let machine = self.machine.get_mut();
        for (port, &pad) in pads[..2].iter().enumerate() {
            machine.set_pad(port, buttons(pad, &map));
        }
        machine.run_frame();
        self.audio.clear();
        self.audio.extend_from_slice(machine.audio());
        let (w, h, _) = machine.picture();
        self.size = (w, h);
    }

    fn picture(&self, out: &mut [u8]) {
        let mut machine = self.machine.borrow_mut();
        let (_, _, rgb) = machine.picture();
        for (pixel, color) in out.chunks_exact_mut(4).zip(rgb.chunks_exact(3)) {
            pixel.copy_from_slice(&[color[0], color[1], color[2], 255]);
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (&self.audio, true)
    }

    fn sample_hz(&self) -> u32 {
        44_100
    }

    fn save_state(&self) -> Vec<u8> {
        self.machine.borrow_mut().save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let machine = self.machine.get_mut();
        machine.load_state(data).map_err(|e| e.to_string())?;
        let (w, h, _) = machine.picture();
        self.size = (w, h);
        self.audio.clear();
        Ok(())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.machine.borrow().memory_card(0).map(<[u8]>::to_vec)
    }

    fn load_sram(&mut self, data: &[u8]) {
        self.error = self.machine.get_mut().insert_memory_card(0, Some(data)).err().map(|e| e.to_string());
    }

    fn fault(&self) -> Option<String> {
        self.error.clone()
    }
}
