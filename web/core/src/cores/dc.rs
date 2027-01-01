//! Single-threaded Dreamcast interpreter and PowerVR renderer.
use super::{Core, buttons, rgb565};
use crate::pad::*;
use dreamcast::{Dreamcast, Stop, maple};
use std::io::{Read, Seek};

#[path = "../../../../cores/dreamcast/chd.rs"]
mod chd;

pub struct Dc {
    machine: Dreamcast,
    picture: Vec<u16>,
    size: (usize, usize),
    audio: Vec<i16>,
    error: Option<String>,
}

impl Dc {
    pub fn new(source: impl Read + Seek + Send + 'static) -> Result<Self, String> {
        let image = disc::cd_image(source).map_err(|e| e.to_string())?;
        let mut machine = Dreamcast::new();
        machine.slice = 512;
        machine.m.trace_io = false;
        machine.m.pvr.threads = 1;
        machine.m.pads[0].connected = true;
        machine.m.vmus[0] = Some(maple::Vmu::formatted());
        machine.boot(Box::new(chd::Chd(image))).map_err(|e| e.to_string())?;
        Ok(Self {
            machine, picture: vec![0; 640 * 480], size: (640, 480), audio: Vec::new(), error: None,
        })
    }

    fn scanout(&mut self) {
        if let Some(size) = self.machine.m.scan_rgb565(&mut self.picture) {
            self.size = size;
        }
    }
}

impl Core for Dc {
    fn size(&self) -> (usize, usize) {
        self.size
    }

    fn pixel_aspect(&self) -> f64 {
        4.0 * self.size.1 as f64 / (3.0 * self.size.0 as f64)
    }

    fn frame_hz(&self) -> f64 {
        self.machine.m.holly.frame_hz() as f64
    }

    fn pad_axes(&mut self, players: u32, axes: [u32; 4]) {
        for (i, (pad, packed)) in self.machine.m.pads.iter_mut().zip(axes).enumerate() {
            pad.connected = i == 0 || i < players as usize;
            pad.left_trigger = (packed >> 16) as u8;
            pad.right_trigger = (packed >> 24) as u8;
        }
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        let map = [
            (SOUTH, maple::A), (EAST, maple::B), (WEST, maple::X), (NORTH, maple::Y),
            (START, maple::START), (UP, maple::UP), (DOWN, maple::DOWN),
            (LEFT, maple::LEFT), (RIGHT, maple::RIGHT),
        ];
        for (pad, held) in self.machine.m.pads.iter_mut().zip(pads) {
            pad.buttons = buttons(held, &map);
            let y = (held >> 24) as i8;
            pad.stick = [((held >> 16) as u8) ^ 128, (y.saturating_neg() as u8) ^ 128];
        }
        let frame = self.machine.m.holly.frames;
        match self.machine.run_until_refresh(5_000_000) {
            Stop::Budget if self.machine.m.holly.frames != frame => {}
            Stop::Budget => self.error = Some("Dreamcast video refresh timed out".into()),
            stop => self.error = Some(format!("Dreamcast stopped: {stop:?}")),
        }
        self.scanout();
        self.audio = self.machine.take_audio();
    }

    fn picture(&self, out: &mut [u8]) {
        for (dst, &pixel) in out.chunks_exact_mut(4).zip(&self.picture) {
            dst.copy_from_slice(&rgb565(pixel));
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (&self.audio, true)
    }

    fn sample_hz(&self) -> u32 {
        44_100
    }

    fn save_state(&self) -> Vec<u8> {
        self.machine.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.machine.load_state(data).map_err(|_| "invalid Dreamcast save state")?;
        self.picture.clear();
        self.picture.resize(640 * 480, 0);
        self.size = (640, 480);
        self.scanout();
        self.audio.clear();
        self.error = None;
        Ok(())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.machine.m.vmus[0].as_ref().map(|card| card.data.clone())
    }

    fn load_sram(&mut self, data: &[u8]) {
        if let Some(card) = &mut self.machine.m.vmus[0] && card.data.len() == data.len() {
            card.data.copy_from_slice(data);
        } else {
            self.error = Some("expected a 128 KiB Dreamcast VMU".into());
        }
    }

    fn fault(&self) -> Option<String> {
        self.error.clone()
    }
}
