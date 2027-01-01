//! GameCube interpreter and software GX. The worker serves the disc by offset.
//! The slot A card stays outside snapshots, so loading a slot keeps later saves.
use super::{Core, buttons, rgb565};
use crate::pad::*;
use ::gamecube::{GameCube as Machine, card, devices::*};
use disc::gamecube::Disc;
use std::io::{Read, Seek};

pub struct GameCube<R> {
    machine: Machine,
    disc: Disc<R>,
    picture: Vec<u16>,
    size: (usize, usize),
    audio: Vec<i16>,
    pads: [PadInput; 4],
    error: Option<String>,
}

impl<R: Read + Seek> GameCube<R> {
    pub fn new(source: R) -> Result<Self, String> {
        let mut disc = Disc::from_reader(source).map_err(|e| e.to_string())?;
        let mut machine = Machine::boot_disc(&mut |offset, out| disc.read_at(offset, out).map_err(|_| ()))
            .map_err(|e| e.to_string())?;
        machine.memory_mut().devices.gx.set_fill_threads(1);
        machine.set_memory_card(0, Some(card::format(card::MBIT_251, 0))).map_err(|e| e.to_string())?;
        Ok(Self {
            machine, disc, picture: vec![0; 640 * 480], size: (640, 480), audio: Vec::new(),
            pads: std::array::from_fn(|i| PadInput { connected: i == 0, ..PadInput::default() }),
            error: None,
        })
    }

    fn field(&mut self) -> Result<(), String> {
        let machine = &mut self.machine;
        let field = machine.memory().devices.fields;
        let mut remaining = 40_000_000;
        while machine.memory().devices.fields == field {
            if remaining == 0 {
                return Err("GameCube video field timed out".into());
            }
            let (ran, result) = machine.run_slice(remaining.min(128_000));
            result.map_err(|e| e.to_string())?;
            remaining -= ran;
            if let Some(request) = machine.memory_mut().devices.take_disc_request() {
                let mut data = vec![0; request.length];
                let read = self.disc.read_at(request.offset, &mut data);
                machine.cpu_mut().reservation = None;
                machine.memory_mut().complete_disc_read(&request, read.map(|()| data.as_slice()).map_err(|_| ()))
                    .map_err(|e| e.to_string())?;
            }
            let devices = &mut machine.memory_mut().devices;
            if let Some((offset, length)) = devices.take_stream_request() {
                let mut data = vec![0; length];
                let read = self.disc.read_at(offset, &mut data).is_ok();
                devices.complete_stream_read(offset, if read { &data } else { &[] });
            }
            devices.take_debug_output();
        }
        Ok(())
    }

    fn scanout(&mut self) {
        if let Ok(Some(size)) = self.machine.frame_rgb565(&mut self.picture) {
            self.size = size;
        }
    }
}

impl<R: Read + Seek> Core for GameCube<R> {
    fn size(&self) -> (usize, usize) {
        self.size
    }

    fn pixel_aspect(&self) -> f64 {
        4.0 * self.size.1 as f64 / (3.0 * self.size.0 as f64)
    }

    fn frame_hz(&self) -> f64 {
        60.0
    }

    fn gamecube_axes(&mut self, players: u32, axes: [u32; 4]) {
        for (i, (pad, packed)) in self.pads.iter_mut().zip(axes).enumerate() {
            pad.connected = i == 0 || i < players as usize;
            [pad.c_stick_x, pad.c_stick_y, pad.trigger_l, pad.trigger_r] = packed.to_le_bytes();
        }
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        let map = [
            (SOUTH, PAD_A), (WEST, PAD_B), (EAST, PAD_X), (NORTH, PAD_Y),
            (R1, PAD_Z), (START, PAD_START), (UP, PAD_UP), (DOWN, PAD_DOWN),
            (LEFT, PAD_LEFT), (RIGHT, PAD_RIGHT),
        ];
        for (pad, held) in self.pads.iter_mut().zip(pads) {
            // Signed stick axes above the button bits, positive up.
            pad.stick_x = ((held >> 16) as u8) ^ 128;
            pad.stick_y = ((held >> 24) as u8) ^ 128;
            pad.buttons = buttons(held, &map)
                | (u16::from(pad.trigger_l >= 240) * PAD_L)
                | (u16::from(pad.trigger_r >= 240) * PAD_R);
        }
        self.machine.memory_mut().devices.set_pads(self.pads);
        if let Err(e) = self.field() {
            self.error = Some(e);
            return;
        }
        self.scanout();
        self.audio = self.machine.memory_mut().devices.take_audio();
        for pair in self.audio.chunks_exact_mut(2) {
            pair.swap(0, 1); // The audio DMA sends the right channel first.
        }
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
        32_000
    }

    fn save_state(&self) -> Vec<u8> {
        self.machine.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.machine.load_state(data).map_err(|e| e.to_string())?;
        self.machine.memory_mut().devices.gx.set_fill_threads(1);
        self.picture.fill(0);
        self.scanout();
        self.audio.clear();
        self.error = None;
        Ok(())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.machine.memory_card(0).map(<[u8]>::to_vec)
    }

    fn load_sram(&mut self, data: &[u8]) {
        self.error = self.machine.set_memory_card(0, Some(data.to_vec())).err().map(|e| e.to_string());
    }

    fn fault(&self) -> Option<String> {
        self.error.clone()
    }
}
