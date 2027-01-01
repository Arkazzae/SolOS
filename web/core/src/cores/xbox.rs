//! One XID pad and a per-game E: data volume. The worker keeps the DVD mounted.
use super::{Core, buttons, rgb565};
use crate::pad::*;
use std::io::{Read, Seek};
use xbox::{machine::Machine, ohci::Pad};

pub struct Xbox {
    machine: Machine,
    size: (usize, usize),
    pixels: Vec<u16>,
    sound: Vec<i16>,
    pad: Pad,
    error: Option<String>,
}

impl Xbox {
    pub fn new(source: impl Read + Seek + 'static) -> Result<Self, String> {
        Ok(Self {
            machine: xbox::image::open(source)?,
            size: (720, 480),
            pixels: vec![0; 720 * 480],
            sound: Vec::new(),
            pad: Pad::default(),
            error: None,
        })
    }

    fn scanout(&mut self) -> Result<(), String> {
        if let Some(size) = self.machine.scanout(&mut self.pixels)? {
            self.size = size;
        }
        Ok(())
    }

    fn refresh(&mut self) -> Result<(), String> {
        let start = self.machine.refreshes;
        for _ in 0..20_000_000 {
            self.machine
                .step_or_skip()
                .map_err(|e| format!("Xbox stopped at {:#x}: {e}", self.machine.kernel.cpu.eip))?;
            if self.machine.refreshes != start {
                self.machine.drain_audio(&mut self.sound);
                return self.scanout();
            }
        }
        Err("Xbox video refresh timed out".into())
    }
}

impl Core for Xbox {
    fn size(&self) -> (usize, usize) {
        self.size
    }

    fn pixel_aspect(&self) -> f64 {
        4.0 * self.size.1 as f64 / (3.0 * self.size.0 as f64)
    }

    fn frame_hz(&self) -> f64 {
        60.0
    }

    fn pad_axes(&mut self, _: u32, axes: [u32; 4]) {
        let [x, y, l, r] = axes[0].to_le_bytes();
        self.pad.right = [x, y].map(|v| (v as i16 - 128) * 256);
        self.pad.analog[6..].copy_from_slice(&[l, r]);
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        let held = pads[0];
        self.pad.left = [(held >> 16) as i8, (held >> 24) as i8].map(|v| v as i16 * 256);
        self.pad.buttons = buttons(
            held,
            &[
                (UP, 1),
                (DOWN, 2),
                (LEFT, 4),
                (RIGHT, 8),
                (START, 16),
                (SELECT, 32),
                (L3, 64),
                (R3, 128),
            ],
        );
        self.pad.analog[..6].copy_from_slice(
            &[SOUTH, EAST, WEST, NORTH, R1, L1].map(|key| if held & key != 0 { 255 } else { 0 }),
        );
        self.machine.memory.set_pad(Some(self.pad));
        if let Err(e) = self.refresh() {
            self.error = Some(e);
        }
    }

    fn picture(&self, out: &mut [u8]) {
        for (dst, &pixel) in out.chunks_exact_mut(4).zip(&self.pixels) {
            dst.copy_from_slice(&rgb565(pixel));
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (&self.sound, true)
    }
    fn sample_hz(&self) -> u32 {
        48_000
    }
    fn fault(&self) -> Option<String> {
        self.error.clone()
    }
    fn save_state(&self) -> Vec<u8> {
        self.machine.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.machine.load_state(data)?;
        self.error = None;
        self.sound.clear();
        self.pixels.fill(0);
        self.scanout()
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.machine.kernel.filesystem().save_data_volume()
    }

    fn load_sram(&mut self, data: &[u8]) {
        self.error = self
            .machine
            .kernel
            .restore_data_volume(data)
            .err()
            .map(|e| format!("Xbox E: {e}"));
    }
}
