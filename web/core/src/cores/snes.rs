//! SNES and Super Game Boy share the TV output. A browser worker draws
//! locally and receives optional firmware from the player's library.
use super::{Clock, Core, buttons, gb::CartridgeClock, rgb555};
use crate::pad::*;
use ::snes::{Error, Region, Snes, SuperGameBoy};
use std::collections::BTreeMap;

pub(crate) type Media = BTreeMap<String, Vec<u8>>;

enum Machine {
    Console(Box<Snes>),
    Adapter(SuperGameBoy),
}

pub struct Nintendo {
    machine: Machine,
    clock: CartridgeClock,
}

pub fn open(system: &str, rom: &[u8], files: &Media) -> Result<Box<dyn Core>, String> {
    let file = |name: &str| files.get(name).map(Vec::as_slice);
    let machine = if system == "sgb" && file("sgb.rom").is_none() {
        Machine::Adapter(SuperGameBoy::new(rom).map_err(|e| e.to_string())?)
    } else {
        let console = if system == "sgb" {
            Snes::super_game_boy(file("sgb.rom").unwrap(), rom)
        } else {
            match Snes::new(rom) {
                Err(Error::MissingFirmware(name)) => {
                    let path = format!("{name}.rom");
                    let firmware = file(&path)
                        .ok_or_else(|| format!("Select the game and {path} together"))?;
                    if name == "sufami" {
                        Snes::sufami_turbo(firmware, rom, file("slot-b"))
                    } else {
                        Snes::with_firmware(rom, Some(firmware))
                    }
                }
                Ok(m) => match m
                    .cartridge()
                    .firmware
                    .and_then(|name| file(&format!("{name}.rom")))
                {
                    Some(image) => Snes::with_firmware(rom, Some(image)),
                    None => Ok(m),
                },
                Err(e) => Err(e),
            }
        };
        let mut console = console.map_err(|e| e.to_string())?;
        console.set_ppu_threads(0);
        Machine::Console(Box::new(console))
    };
    let clock = CartridgeClock::new(system == "sgb" && gb::has_rtc(rom));
    Ok(Box::new(Nintendo { machine, clock }))
}

const PAD: [(u32, u16); 12] = [
    (EAST, snes::A),
    (SOUTH, snes::B),
    (NORTH, snes::X),
    (WEST, snes::Y),
    (L1, snes::L),
    (R1, snes::R),
    (START, snes::START),
    (SELECT, snes::SELECT),
    (UP, snes::UP),
    (DOWN, snes::DOWN),
    (LEFT, snes::LEFT),
    (RIGHT, snes::RIGHT),
];

impl Core for Nintendo {
    fn size(&self) -> (usize, usize) {
        match &self.machine {
            Machine::Console(m) => (m.width(), m.height()),
            Machine::Adapter(_) => (snes::WIDTH, snes::HEIGHT),
        }
    }

    fn pixel_aspect(&self) -> f64 {
        let (w, h) = self.size();
        8.0 / 7.0 * 256.0 / w as f64 * if h > 239 { 2.0 } else { 1.0 }
    }

    fn frame_hz(&self) -> f64 {
        match &self.machine {
            Machine::Console(m) if m.cartridge().region == Region::Pal => {
                21_281_370.0 / (1364.0 * 312.0)
            }
            Machine::Console(_) => 21_477_272.0 / (1364.0 * 262.0 - 2.0),
            Machine::Adapter(_) => 4_194_304.0 / 70_224.0,
        }
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        match &mut self.machine {
            Machine::Console(m) => {
                let [a, b, c, d] = pads.map(|p| buttons(p, &PAD));
                // Keep the tap plugged once selected, including on idle frames.
                if c | d != 0 {
                    m.set_multitap(true);
                }
                m.run_frame_players([a, b, c, d, 0]);
            }
            Machine::Adapter(m) => m.run_frame(pads.map(|p| buttons(p, &super::gb::MAP))),
        }
    }

    fn picture(&self, out: &mut [u8]) {
        let frame = match &self.machine {
            Machine::Console(m) => m.frame(),
            Machine::Adapter(m) => m.frame(),
        };
        for (dst, &p) in out.chunks_exact_mut(4).zip(frame) {
            dst.copy_from_slice(&rgb555(p));
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (
            match &self.machine {
                Machine::Console(m) => m.audio(),
                Machine::Adapter(m) => m.game().audio(),
            },
            true,
        )
    }

    fn sample_hz(&self) -> u32 {
        match &self.machine {
            Machine::Console(_) => snes::SAMPLE_HZ,
            Machine::Adapter(_) => gb::SAMPLE_HZ,
        }
    }

    fn save_state(&self) -> Vec<u8> {
        match &self.machine {
            Machine::Console(m) => m.save_state(),
            Machine::Adapter(m) => m.save_state(),
        }
    }

    fn save_checkpoint(&self) -> Vec<u8> {
        self.clock.checkpoint(self.save_state())
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.clock.restore(data, |raw| match &mut self.machine {
            Machine::Console(m) => m.load_state(raw).map_err(|e| e.to_string()),
            Machine::Adapter(m) => m.load_state(raw).map_err(|e| e.to_string()),
        })
    }

    fn sram(&self) -> Option<Vec<u8>> {
        let now = self.clock.utc.unwrap_or_default();
        match &self.machine {
            Machine::Console(m) => m.save_data_at(now),
            Machine::Adapter(m) => m.game().save_data(now),
        }
    }

    fn load_sram(&mut self, data: &[u8]) {
        let now = self.clock.utc.unwrap_or_default();
        match &mut self.machine {
            Machine::Console(m) => {
                let _ = m.load_save_data_at(data, now);
            }
            Machine::Adapter(m) => m.load_save_data(data, now),
        }
    }

    fn set_clock(&mut self, now: Clock) {
        if self.clock.utc.is_none()
            && let Machine::Console(m) = &mut self.machine
        {
            m.set_clock(now.local);
        }
        let seconds = self.clock.update(now.utc);
        if seconds != 0 {
            match &mut self.machine {
                Machine::Console(m) => m.pass_time(seconds),
                Machine::Adapter(m) => m.pass_time(seconds),
            }
        }
    }
}
