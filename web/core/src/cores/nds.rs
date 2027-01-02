//! Nintendo DS. The lower half of the picture is the touch screen.

use super::{Clock, Core, buttons, rgb555};
use crate::pad::*;

pub struct Nds {
    ds: nds::Nds,
    clock_set: bool,
    position: (u16, u16),
    down: bool,
    // Preserve taps shorter than the interval between worker frames.
    pending: bool,
    cursor: u8,
    save_error: Option<String>,
}

const MAP: [(u32, u16); 12] = [
    (EAST, nds::A),
    (SOUTH, nds::B),
    (NORTH, nds::X),
    (WEST, nds::Y),
    (L1, nds::L),
    (R1, nds::R),
    (SELECT, nds::SELECT),
    (START, nds::START),
    (UP, nds::UP),
    (DOWN, nds::DOWN),
    (LEFT, nds::LEFT),
    (RIGHT, nds::RIGHT),
];

impl Nds {
    pub fn new(rom: Vec<u8>) -> Result<Self, String> {
        let mut ds = nds::Nds::with_rom(std::sync::Arc::new(rom)).map_err(|e| e.to_string())?;
        // Run the same interpreter and inline renderer on wasm and in the native check.
        ds.enable_jit(false);
        ds.set_render_threads(false);
        Ok(Self {
            ds,
            clock_set: false,
            position: (128, 96),
            down: false,
            pending: false,
            cursor: 0,
            save_error: None,
        })
    }
}

impl Core for Nds {
    fn size(&self) -> (usize, usize) {
        (nds::WIDTH, nds::STACKED_HEIGHT)
    }

    fn frame_hz(&self) -> f64 {
        67_027_964.0 / nds::FRAME_CYCLES as f64
    }

    fn stylus(&mut self, at: Option<(u16, u16)>) {
        let at = at.filter(|&(x, y)| (x as usize) < nds::WIDTH && (y as usize) < nds::HEIGHT);
        self.down = at.is_some();
        if let Some(position) = at {
            self.position = position;
            self.pending = true;
            self.cursor = 0;
        }
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        let mut pad = pads[0];
        let pointer = self.down || self.pending;
        self.pending = false;
        // Hold LT to steer the stylus instead of sending d-pad input to the game.
        if pad & L2 != 0 {
            if !pointer {
                let step = |at: u16, dec, inc, max| {
                    let held = |bit: u32| i32::from(pad & bit != 0);
                    (i32::from(at) + 2 * (held(inc) - held(dec))).clamp(0, max) as u16
                };
                self.position.0 = step(self.position.0, LEFT, RIGHT, nds::WIDTH as i32 - 1);
                self.position.1 = step(self.position.1, UP, DOWN, nds::HEIGHT as i32 - 1);
            }
            pad &= !(UP | DOWN | LEFT | RIGHT);
        }
        if !pointer && pad & (L2 | R2) != 0 {
            self.cursor = 180;
        } else {
            self.cursor = self.cursor.saturating_sub(1);
        }
        self.ds.set_touch((pointer || pad & R2 != 0).then_some(self.position));
        self.ds.run_frame(buttons(pad, &MAP));
    }

    fn fault(&self) -> Option<String> {
        self.save_error.clone().or_else(|| self.ds.fault().map(|fault| format!("nds: {fault}")))
    }

    fn picture(&self, out: &mut [u8]) {
        for (pixel, &color) in out.chunks_exact_mut(4).zip(self.ds.frame()) {
            pixel.copy_from_slice(&rgb555(color));
        }
        if self.cursor != 0 {
            let (cx, cy) = self.position;
            let mut draw = |x: i32, y: i32, color: [u8; 4]| {
                if (0..nds::WIDTH as i32).contains(&x) && (0..nds::HEIGHT as i32).contains(&y) {
                    let at = ((y as usize + nds::HEIGHT) * nds::WIDTH + x as usize) * 4;
                    out[at..at + 4].copy_from_slice(&color);
                }
            };
            for d in -5..=5 {
                for w in -1..=1 {
                    draw(i32::from(cx) + d, i32::from(cy) + w, [0, 0, 0, 255]);
                    draw(i32::from(cx) + w, i32::from(cy) + d, [0, 0, 0, 255]);
                }
            }
            for d in -4..=4 {
                draw(i32::from(cx) + d, i32::from(cy), [255; 4]);
                draw(i32::from(cx), i32::from(cy) + d, [255; 4]);
            }
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.ds.audio(), true)
    }

    fn sample_hz(&self) -> u32 {
        nds::SAMPLE_HZ
    }

    fn save_state(&self) -> Vec<u8> {
        self.ds.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.ds.load_state(data).map_err(|e| e.to_string())?;
        self.clock_set = false;
        self.down = false;
        self.pending = false;
        self.cursor = 0;
        Ok(())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        Some(self.ds.save_data().to_vec())
    }

    fn load_sram(&mut self, data: &[u8]) {
        self.save_error = self.ds.load_save_data(data).err().map(|e| e.to_string());
    }

    fn set_clock(&mut self, now: Clock) {
        if !self.clock_set {
            self.ds.set_clock(now.local);
            self.clock_set = true;
        }
    }
}
