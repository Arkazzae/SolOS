//! EE and IOP with the same direct boot and memory card as the console.
use super::{Core, buttons, rgb565};
use crate::pad::*;
use ps2::{Ps2, StopReason, cdvd_hle, iop_sio2::buttons as pad};
use std::io::{Read, Seek};

pub struct PlayStation2 {
    machine: Ps2,
    size: (usize, usize),
    picture: Vec<u16>,
    sound: Vec<i16>,
    error: Option<String>,
    right: [u32; 2],
    second: bool,
}

impl PlayStation2 {
    pub fn new(source: impl Read + Seek + 'static) -> Result<Self, String> {
        let (program, mut disc) =
            ps2::host::read_source(source, true).map_err(|e| e.to_string())?;
        let mut profile = cdvd_hle::DriveProfile::default();
        let name = if let Some(reader) = &mut disc {
            profile.disc_type =
                Some(cdvd_hle::infer_disc_type(reader.as_mut()).map_err(|e| e.to_string())?);
            format!("cdrom0:\\{}", program.source.replace('/', "\\"))
        } else {
            "host:game.elf".into()
        };
        let mut machine =
            Ps2::boot_elf_with_drive_profile(&program.bytes, name.as_bytes(), profile)
                .map_err(|e| e.to_string())?;
        if let Some(disc) = disc {
            machine.attach_disc(disc).map_err(|e| e.to_string())?;
        }
        machine.connect_memcard(0);
        Ok(Self {
            machine,
            size: (640, 448),
            picture: vec![0; 640 * 448],
            sound: Vec::new(),
            error: None,
            right: [0x8080; 2],
            second: false,
        })
    }

    fn scanout(&mut self) {
        let Ok(frame) = self.machine.frame() else {
            self.picture.fill(0);
            return;
        };
        if !frame.pixels.is_empty() {
            self.size = (frame.width as usize, frame.height as usize);
            self.picture.resize(frame.pixels.len(), 0);
            for (p, value) in self.picture.iter_mut().zip(frame.pixels) {
                *p = ((value & 0xf8) << 8 | (value >> 5) & 0x7e0 | (value >> 19) & 0x1f) as u16;
            }
        }
    }

    fn field(&mut self) -> Result<(), String> {
        let field = self.machine.video_timing().fields();
        let mut budget = 12_000_000;
        while self.machine.video_timing().fields() == field {
            let clocks = self
                .machine
                .video_timing()
                .next_event_clocks()
                .unwrap_or(4096)
                .clamp(1, 4096);
            if clocks > budget {
                return Err("PS2 video field timed out".into());
            }
            budget -= clocks;
            let result = self.machine.run(clocks).map_err(|e| e.to_string())?;
            if !matches!(result.reason, StopReason::BudgetExhausted) {
                return Err(format!(
                    "PS2 stopped at {:#x}: {:?}",
                    self.machine.cpu().pc,
                    result.reason
                ));
            }
        }
        Ok(())
    }
}

impl Core for PlayStation2 {
    fn size(&self) -> (usize, usize) {
        self.size
    }

    fn pixel_aspect(&self) -> f64 {
        4.0 * self.size.1 as f64 / (3.0 * self.size.0 as f64)
    }

    fn frame_hz(&self) -> f64 {
        match self.machine.video_timing().mode().map(|mode| mode.standard) {
            Some(ps2::video_timing::VideoStandard::Pal) => 50.0,
            _ => 60.0,
        }
    }

    fn pad_axes(&mut self, players: u32, axes: [u32; 4]) {
        self.right.copy_from_slice(&axes[..2]);
        if self.second != (players > 1) {
            self.second = players > 1;
            if self.second {
                self.machine.connect_pad(1);
            } else {
                self.machine.disconnect_pad(1);
            }
        }
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        let map = [
            (SOUTH, pad::CROSS),
            (EAST, pad::CIRCLE),
            (WEST, pad::SQUARE),
            (NORTH, pad::TRIANGLE),
            (L1, pad::L1),
            (R1, pad::R1),
            (L2, pad::L2),
            (R2, pad::R2),
            (START, pad::START),
            (SELECT, pad::SELECT),
            (UP, pad::UP),
            (DOWN, pad::DOWN),
            (LEFT, pad::LEFT),
            (RIGHT, pad::RIGHT),
        ];
        for (port, (&held, &right)) in pads.iter().zip(&self.right).enumerate() {
            let stick = |v: u32| (v as u8, (256u16 - (v >> 8) as u8 as u16).min(255) as u8);
            self.machine
                .set_pad_buttons(port as u8, !buttons::<u16>(held, &map));
            self.machine
                .set_pad_sticks(port as u8, stick((held >> 16) ^ 0x8080), stick(right));
        }
        if let Err(e) = self.field() {
            self.error = Some(e);
            return;
        }
        self.sound.clear();
        self.sound
            .extend(self.machine.drain_audio().into_iter().flatten());
        self.scanout();
    }

    fn picture(&self, out: &mut [u8]) {
        for (dst, &pixel) in out.chunks_exact_mut(4).zip(&self.picture) {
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
        self.scanout();
        Ok(())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        Some(
            self.machine
                .memory()
                .iop_hardware
                .sio2
                .card(0)?
                .image()?
                .to_vec(),
        )
    }

    fn load_sram(&mut self, data: &[u8]) {
        if data.len() != ps2::mc::CARD_BYTES
            || !self.machine.connect_memcard_image(0, data.to_vec())
        {
            self.error = Some("invalid PS2 memory card".into());
        }
    }
}
