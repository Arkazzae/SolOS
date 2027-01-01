//! The handheld side of the Super Game Boy. See Pan Docs, "Command
//! Packet Transfers", "Multiplayer Command" and "Power-Up Sequence".
//! The SNES side supplies pads and consumes complete 16-byte packets.
use crate::{Error, Gb, Model};
use savestate::{BadState, State, state};

#[derive(Default, Clone)]
pub(super) struct Link {
    pub player: u8,
    mask: u8,
    pub pads: [u8; 4],
    receiving: bool,
    bits: u8,
    packet: [u8; 16],
    ready: Option<[u8; 16]>,
}

state!(Link {
    player,
    mask,
    pads,
    receiving,
    bits,
    packet,
    ready
});

impl Link {
    fn players(&mut self, mask: u8) {
        self.mask = mask & 3;
        self.player &= self.mask;
    }

    pub fn write(&mut self, old: u8, next: u8) {
        // The pad counter is driven by P15 rising, even during a packet.
        if old & 0x20 == 0 && next & 0x20 != 0 {
            self.player = (self.player + 1) & self.mask;
        }
        if next == 0 {
            self.receiving = true;
            self.bits = 0;
            self.packet.fill(0);
        } else if self.receiving && old & 0x30 == 0x30 && next != 0x30 {
            if self.bits < 128 {
                if next == 0x10 {
                    self.packet[usize::from(self.bits / 8)] |= 1 << (self.bits % 8);
                }
                self.bits += 1;
            } else {
                self.receiving = false;
                if next == 0x20 {
                    self.ready = Some(self.packet);
                }
            }
        }
    }
}

/// A monochrome Game Boy on an adapter. Its serial link belongs only to
/// adapter snapshots, so ordinary GB and CGB snapshots keep their format.
#[derive(Clone)]
pub struct Sgb {
    gb: Box<Gb>,
    second: bool,
}

impl Sgb {
    pub fn new(rom: &[u8], second: bool) -> Result<Self, Error> {
        let mut gb = Box::new(Gb::new(rom, Model::Dmg)?);
        gb.cpu = crate::cpu::Cpu::after_sgb_boot(second);
        gb.link = Some(Box::default());
        gb.p1 = 0x30;
        Ok(Self { gb, second })
    }

    /// Reset the handheld while keeping cartridge RAM and the clock.
    pub fn reset(&mut self) {
        let save = self.gb.save_data(0);
        *self = Self::new(&self.gb.cart.rom, self.second).expect("already loaded cartridge");
        if let Some(data) = save {
            self.load_save_data(&data, 0);
        }
    }

    pub fn game(&self) -> &Gb {
        &self.gb
    }

    pub fn load_save_data(&mut self, bytes: &[u8], now: u64) {
        self.gb.load_save_data(bytes, now);
    }

    pub fn pass_time(&mut self, seconds: u64) {
        self.gb.pass_time(seconds);
    }

    pub fn set_pads(&mut self, pads: [u8; 4], mask: u8) {
        let link = self.gb.link.as_mut().unwrap();
        link.players(mask);
        link.pads = pads;
        let active = pads[usize::from(link.player)];
        self.gb.update_buttons(active);
    }

    /// Run until the next handheld frame. A completed command can switch
    /// the number of controllers before the game next reads JOYP.
    pub fn run_frame(&mut self, pads: [u8; 4], mut packet: impl FnMut([u8; 16]) -> Option<u8>) {
        self.set_pads(pads, self.gb.link.as_ref().unwrap().mask);
        self.gb.run_field(|gb| {
            let link = gb.link.as_mut().unwrap();
            if let Some(bytes) = link.ready.take()
                && let Some(mask) = packet(bytes)
            {
                // SameSuite command_mlt_req observes an extra advance on
                // entering the undocumented mask 2. Only bit 1 survives.
                if mask == 2 {
                    link.player += 1;
                }
                link.players(mask);
                gb.buttons = pads[usize::from(link.player)];
            }
        });
    }

    /// For an adapter driven by the SNES clock. Returns handheld dot clocks.
    pub fn step(&mut self) -> u64 {
        let before = self.gb.clocks;
        self.gb.step();
        self.gb.clocks - before
    }

    pub fn line(&self) -> u8 {
        self.gb.ppu.line()
    }
    pub fn packet(&mut self) -> Option<[u8; 16]> {
        self.gb.link.as_mut().unwrap().ready.take()
    }
    pub fn clear_audio(&mut self) {
        self.gb.apu.samples.clear();
    }
}

impl State for Sgb {
    fn save(&self, out: &mut Vec<u8>) {
        self.second.save(out);
        self.gb.cart.hash.save(out);
        self.gb.save(out);
        self.gb.link.as_ref().unwrap().save(out);
    }

    fn load(&mut self, input: &mut &[u8]) -> Result<(), BadState> {
        let mut second = false;
        let mut hash = 0u64;
        second.load(input)?;
        hash.load(input)?;
        if second != self.second || hash != self.gb.cart.hash {
            return Err(BadState);
        }
        self.gb.load(input)?;
        let link = self.gb.link.as_mut().unwrap();
        link.load(input)?;
        if link.mask > 3
            || link.player & !link.mask != 0
            || link.bits > 128
            || self.gb.double_speed
            || self.gb.wram_bank != 1
            || self.gb.ppu.vram_bank != 0
        {
            return Err(BadState);
        }
        self.clear_audio();
        Ok(())
    }
}
