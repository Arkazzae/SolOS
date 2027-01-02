//! Atari 2600 (NTSC). Each 6507 bus cycle clocks the RIOT and three TIA
//! color clocks. The cartridge chooses when to synchronize the display.

mod audio;
mod cpu;
mod riot;
mod tia;

use audio::Sound;
use cpu::Cpu;
use riot::Riot;
use savestate::{BadState, State, state, take};
use std::fmt;
use tia::Tia;

pub const WIDTH: usize = 160;
pub const HEIGHT: usize = 192;

pub const UP: u16 = 1;
pub const DOWN: u16 = 2;
pub const LEFT: u16 = 4;
pub const RIGHT: u16 = 8;
pub const FIRE: u16 = 16;
pub const RESET: u16 = 32;
pub const SELECT: u16 = 64;

const MAGIC: &[u8] = b"SOLA26\x01";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    UnsupportedSize,
    BadState,
    OtherGame,
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::UnsupportedSize => "expected a 2, 4, 8, 16 or 32 KiB Atari 2600 cartridge",
            Self::BadState => "invalid Atari 2600 state",
            Self::OtherGame => "Atari 2600 state belongs to another cartridge",
        })
    }
}

impl std::error::Error for Error {}

impl From<BadState> for Error {
    fn from(_: BadState) -> Self {
        Self::BadState
    }
}

#[derive(Clone)]
pub struct A2600 {
    cpu: Cpu,
    riot: Riot,
    tia: Tia,
    sound: Sound,
    ram: [u8; 128],
    rom: Box<[u8]>,
    rom_id: u64,
    bank: usize,
    bus: u8,
    pads: [u16; 2],
    pixels: Vec<u16>,
    audio: Vec<i16>,
}

state!(A2600 { cpu, riot, tia, sound, ram, bank, bus, pads, pixels });

fn checksum(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf29ce484222325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3))
}

impl A2600 {
    /// Selects the standard board for the ROM size. Banked boards start
    /// in their last bank, where the reset vector normally lives.
    pub fn new(rom: &[u8]) -> Result<Self, Error> {
        if !matches!(rom.len(), 2048 | 4096 | 8192 | 16384 | 32768) {
            return Err(Error::UnsupportedSize);
        }
        let mut machine = Self {
            cpu: Cpu::default(),
            riot: Riot::default(),
            tia: Tia::default(),
            sound: Sound::default(),
            ram: [0; 128],
            rom: rom.into(),
            rom_id: checksum(rom),
            bank: (rom.len() - 1) >> 12,
            bus: 0,
            pads: [0; 2],
            pixels: vec![0; WIDTH * HEIGHT],
            audio: Vec::with_capacity(2048),
        };
        machine.reset_cpu();
        Ok(machine)
    }

    /// The two ports each take a joystick and a fire button. Either pad
    /// may operate the console's RESET and SELECT switches.
    pub fn run_frame(&mut self, pad1: u16, pad2: u16) {
        self.pads = [pad1, pad2];
        self.riot.update_pins(self.pads);
        self.audio.clear();
        self.tia.begin_frame(self.pads);
        while !self.tia.completed {
            self.step();
        }
    }

    /// Top-to-bottom RGB565 picture.
    pub fn pixels(&self) -> &[u16] {
        &self.pixels
    }

    /// Interleaved 48 kHz stereo. The VCS mixes both voices to mono.
    pub fn audio(&self) -> &[i16] {
        &self.audio
    }

    pub fn save_state(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.pixels.len() * 2 + 512);
        bytes.extend_from_slice(MAGIC);
        self.rom_id.save(&mut bytes);
        self.save(&mut bytes);
        checksum(&bytes).save(&mut bytes);
        bytes
    }

    /// Validate in a separate machine so failed loads leave play untouched.
    pub fn load_state(&mut self, bytes: &[u8]) -> Result<(), Error> {
        let (mut data, mut sum) = bytes.split_at(bytes.len().checked_sub(8).ok_or(BadState)?);
        let mut expected = 0u64;
        expected.load(&mut sum)?;
        if data.len() > WIDTH * HEIGHT * 2 + 1024
            || checksum(data) != expected
            || take(&mut data, MAGIC.len())? != MAGIC
        {
            return Err(Error::BadState);
        }
        let mut game = 0u64;
        game.load(&mut data)?;
        if game != self.rom_id {
            return Err(Error::OtherGame);
        }
        let mut next = self.clone();
        next.load(&mut data)?;
        if !data.is_empty()
            || next.bank > (next.rom.len() - 1) >> 12
            || !next.riot.valid()
            || !next.tia.valid()
            || !next.sound.valid()
        {
            return Err(Error::BadState);
        }
        next.audio.clear();
        *self = next;
        Ok(())
    }

    fn tick(&mut self) {
        self.riot.tick();
        self.tia.tick(&mut self.pixels);
        self.sound.tick(&mut self.audio);
    }

    /// Hotspots on F8/F6/F4 select a bank on either a read or a write.
    /// A read of the hotspot itself already sees the new bank.
    fn cartridge(&mut self, addr: u16) -> u8 {
        let offset = usize::from(addr & 0x0fff);
        let banks = self.rom.len() >> 12;
        let first = match banks {
            2 => 0xff8,
            4 => 0xff6,
            8 => 0xff4,
            _ => 0x1000,
        };
        if (first..first + banks).contains(&offset) {
            self.bank = offset - first;
        }
        self.rom[(self.bank << 12 | offset) & (self.rom.len() - 1)]
    }

    // Only thirteen address pins reach the board. A12 selects the cartridge,
    // A7 distinguishes TIA from RIOT and A9 selects RAM or I/O on the RIOT.
    fn read(&mut self, addr: u16) -> u8 {
        // WSYNC holds RDY low. Writes are never stalled by RDY.
        while self.tia.wait {
            self.tick();
        }
        self.tick();
        let data = if addr & 0x1000 != 0 {
            self.cartridge(addr)
        } else if addr & 0x80 == 0 {
            self.tia.read(addr as u8 & 15, self.bus, self.pads)
        } else if addr & 0x200 == 0 {
            self.ram[usize::from(addr & 127)]
        } else {
            self.riot.read(addr as u8 & 7, self.pads)
        };
        self.bus = data;
        data
    }

    fn write(&mut self, addr: u16, data: u8) {
        self.tick();
        self.bus = data;
        if addr & 0x1000 != 0 {
            self.cartridge(addr);
        } else if addr & 0x80 == 0 {
            let reg = addr as u8 & 63;
            if (0x15..=0x1a).contains(&reg) {
                self.sound.write(reg, data);
            } else {
                self.tia.write(reg, data, self.pads);
            }
        } else if addr & 0x200 == 0 {
            self.ram[usize::from(addr & 127)] = data;
        } else {
            self.riot.write(addr as u8 & 31, data);
            self.riot.update_pins(self.pads);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_rom_ram_and_stack_are_mirrored_on_the_13_bit_bus() {
        let mut rom = vec![0; 2048];
        rom[0x7fc..0x7fe].copy_from_slice(&0xf800u16.to_le_bytes());
        rom[..7].copy_from_slice(&[0xa9, 0x42, 0x48, 0xa9, 0x83, 0x68, 0xea]);
        let mut vcs = A2600::new(&rom).unwrap();
        assert_eq!(vcs.cpu.pc, 0xf800);
        assert_eq!(vcs.read(0x1001), 0x42);
        assert_eq!(vcs.read(0x1801), 0x42);
        for _ in 0..4 {
            vcs.step();
        }
        assert_eq!(vcs.cpu.a, 0x42);
        assert_eq!(vcs.read(0xfd), 0x42);
        vcs.write(0xe4fd, 0x73);
        assert_eq!(vcs.read(0x1fd), 0x73);
    }

    #[test]
    fn bank_switches_take_effect_during_the_activating_bus_cycle() {
        for (banks, first) in [(2, 0xfff8), (4, 0xfff6), (8, 0xfff4)] {
            let mut rom = Vec::new();
            for bank in 0..banks {
                rom.extend([bank; 4096]);
            }
            let mut vcs = A2600::new(&rom).unwrap();
            assert_eq!(vcs.read(0x1000), banks - 1);
            for bank in 0..banks {
                assert_eq!(vcs.read(first + u16::from(bank)), bank);
                assert_eq!(vcs.read(0x1ffc), bank);
                vcs.write(first, 0xff);
                assert_eq!(vcs.read(0xf001), 0);
            }
            vcs.write(first + 1, 0);
            let state = vcs.save_state();
            vcs.write(first, 0);
            vcs.load_state(&state).unwrap();
            assert_eq!(vcs.read(0x1fff), 1);
        }
    }

    #[test]
    fn an_instruction_can_switch_the_bank_of_the_next_opcode() {
        let mut rom = vec![0xea; 8192];
        rom[8188..8190].copy_from_slice(&0xf000u16.to_le_bytes());
        rom[4096..4099].copy_from_slice(&[0xad, 0xf8, 0x1f]); // LDA $1ff8
        rom[3..5].copy_from_slice(&[0xa9, 0x45]); // LDA #$45 in bank zero
        let mut vcs = A2600::new(&rom).unwrap();
        vcs.step();
        vcs.step();
        assert_eq!(vcs.cpu.a, 0x45);
    }

    #[test]
    fn riot_timer_underflows_at_prescaled_intervals_and_keeps_counting() {
        for (reg, stride) in [(0x294, 1), (0x295, 8), (0x296, 64), (0x297, 1024)] {
            let mut vcs = A2600::new(&[0; 4096]).unwrap();
            vcs.write(reg, 2);
            assert_eq!(vcs.read(0x284), 1);
            for _ in 1..stride {
                vcs.tick();
            }
            assert_eq!(vcs.read(0x284), 0);
            for _ in 1..stride {
                vcs.tick();
            }
            assert_eq!(vcs.read(0x285) & 0x80, 0x80);
            assert_eq!(vcs.read(0x284), 0xfe);
            assert_eq!(vcs.read(0x285) & 0x80, 0);
        }
    }

    #[test]
    fn riot_outputs_and_pa7_edge_selection_share_the_joystick_pins() {
        let mut vcs = A2600::new(&[0; 4096]).unwrap();
        vcs.riot.update_pins([0; 2]);
        vcs.write(0x284, 0); // falling edge
        vcs.pads = [RIGHT, LEFT];
        vcs.riot.update_pins(vcs.pads);
        assert_eq!(vcs.read(0x280), 0x7b);
        assert_eq!(vcs.read(0x285), 0x40);
        assert_eq!(vcs.read(0x285), 0);
        vcs.write(0x280, 0xa5);
        vcs.write(0x281, 0xf0);
        assert_eq!(vcs.read(0x280), 0xab);
        assert_eq!(vcs.read(0x281), 0xf0);
    }

    #[test]
    fn wsync_stalls_a_read_while_the_timer_and_beam_continue() {
        let mut vcs = A2600::new(&[0; 4096]).unwrap();
        // Seven reset cycles and two writes leave 67 clocks in this line.
        vcs.write(0x294, 100);
        vcs.write(2, 0);
        assert_eq!(vcs.read(0x284), 31);
    }

    #[test]
    fn out_of_range_bank_with_a_valid_checksum_is_rejected() {
        let mut vcs = A2600::new(&[0; 4096]).unwrap();
        let original = vcs.save_state();
        let mut invalid = vcs.clone();
        invalid.bank = 1;
        assert_eq!(vcs.load_state(&invalid.save_state()), Err(Error::BadState));
        assert_eq!(vcs.save_state(), original);
    }
}
