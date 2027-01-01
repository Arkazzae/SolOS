//! Sega Saturn. The CD block reads sectors on demand. The 32 KiB of internal
//! backup RAM travels with each game's saves and its machine states.

use std::path::Path;

use ::saturn::{Saturn as Machine, bios::Trap, disc, machine::BACKUP_SIZE, smpc::pad};
use solui::input::{Action, PLAYERS};

use super::{Core, buttons};

pub struct Saturn {
    machine: Machine,
}

impl Saturn {
    pub fn new(path: &Path) -> Result<Self, String> {
        let mut machine = Machine::new();
        machine.insert_disc(Some(disc::open(path)?));
        machine.boot()?;
        Ok(Self { machine })
    }
}

impl Core for Saturn {
    fn size(&self) -> (usize, usize) {
        let (_, w, h) = self.machine.frame();
        // The frame buffer is allocated on the first scanline after boot or restore.
        if w == 0 || h == 0 {
            let video = &self.machine.hw.vdp2;
            return (video.width() as usize, video.visible_lines() as usize);
        }
        (w as usize, h as usize)
    }

    fn aspect(&self) -> f64 {
        let (w, h) = self.size();
        4.0 * h as f64 / (3.0 * w as f64)
    }

    fn frame_hz(&self) -> u32 {
        if self.machine.hw.vdp2.pal { 50 } else { 60 }
    }

    // The two rows match the Mega Drive layout, with L and R on the triggers.
    fn lettered(&self) -> bool {
        false
    }

    fn run_frame(&mut self, pad: u32) {
        self.run_frame_players([pad, 0, 0, 0]);
    }

    fn run_frame_players(&mut self, pads: [u32; PLAYERS]) {
        use Action::*;
        let map = [
            (Up, pad::UP),
            (Down, pad::DOWN),
            (Left, pad::LEFT),
            (Right, pad::RIGHT),
            (X, pad::A),
            (Accept, pad::B),
            (Back, pad::C),
            (PrevTab, pad::X),
            (Y, pad::Y),
            (NextTab, pad::Z),
            (PrevPage, pad::L),
            (NextPage, pad::R),
            (Menu, pad::START),
        ];
        for (port, &held) in pads[..2].iter().enumerate() {
            self.machine.set_pad(port, buttons(held, &map));
        }
        self.machine.hw.scsp.out.clear();
        self.machine.run_frame();
    }

    fn outcome(&self) -> Option<Result<(), String>> {
        match self.machine.last_trap {
            Some(Trap::Fault(vector)) => Some(Err(format!("Saturn CPU exception {vector}"))),
            Some(Trap::Exit) => Some(Err("the game returned to the Saturn BIOS".into())),
            _ => None,
        }
    }

    fn picture(&self, out: &mut [u16]) {
        let (pixels, _, _) = self.machine.frame();
        if pixels.is_empty() {
            out.fill(0);
            return;
        }
        for (pixel, &rgb) in out.iter_mut().zip(pixels) {
            *pixel = ((rgb >> 8 & 0xf800) | (rgb >> 5 & 0x07e0) | (rgb >> 3 & 0x001f)) as u16;
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.machine.hw.scsp.out.as_flattened(), true)
    }

    fn save_state(&self) -> Vec<u8> {
        self.machine.save_state()
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        // Decode separately so a truncated slot cannot overwrite the running game.
        let mut restored = Machine::new();
        restored.load_state(data).map_err(|_| "invalid Saturn state")?;
        // Inserting through the tray would reset the CD block we just restored.
        restored.hw.cd.disc = self.machine.hw.cd.disc.take();
        self.machine = restored;
        Ok(())
    }

    fn sram(&self) -> Option<Vec<u8>> {
        Some(self.machine.backup_ram().to_vec())
    }

    fn load_sram(&mut self, data: &[u8]) {
        if let Err(e) = self.try_load_sram(data) {
            eprintln!("solhost: {e}");
        }
    }

    fn try_load_sram(&mut self, data: &[u8]) -> Result<(), String> {
        if data.len() != BACKUP_SIZE {
            return Err(format!("expected {BACKUP_SIZE} bytes of Saturn backup RAM, got {}", data.len()));
        }
        self.machine.load_backup_ram(data);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saturn_pads_sound_and_bad_saves() {
        let mut game = Saturn { machine: Machine::new() };
        game.machine.cpu[0].sleeping = true;
        let one = Action::X.bit() | Action::PrevPage.bit() | Action::Menu.bit();
        let two = Action::NextTab.bit() | Action::NextPage.bit() | Action::Right.bit();
        game.run_frame_players([one, two, 0, 0]);
        assert_eq!(game.machine.hw.smpc.pads, [pad::A | pad::L | pad::START, pad::Z | pad::R | pad::RIGHT]);
        let (samples, stereo) = game.audio();
        assert!(stereo && !samples.is_empty() && samples.len() % 2 == 0);

        let state = game.save_state();
        let ram = vec![0x5a; BACKUP_SIZE];
        game.try_load_sram(&ram).unwrap();
        assert!(game.try_load_sram(&[0; 10]).is_err());
        assert!(game.load_state(&state[..state.len() - 1]).is_err());
        assert_eq!(game.machine.backup_ram(), ram);
        game.load_state(&state).unwrap();
        assert!(game.audio().0.is_empty());
        assert_eq!(game.machine.backup_ram()[0], 0xff);
    }
}
