//! Luigi's Mansion's Zelda light mailbox protocol (HashEctor 42f64ac4): the commands that set the
//! renderer up and start it, and the zero mails that make it render. Facts checked against Dolphin's
//! UCodes/Zelda.cpp; no game microcode bytes are included. The renderer itself is in `renderer`.

use crate::memory::MemoryError;
use savestate::state;

mod renderer;

use renderer::{Renderer, SAMPLES, VPB_SIZE};

pub const LUIGI_HASH: u32 = 0x42f6_4ac4;
pub const LUIGI_LENGTH: u32 = 6112;
pub const HANDSHAKE: u32 = 0x8888_1111;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    Memory(MemoryError),
    InvalidMail(u32),
    UnsupportedCommand(u32),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reply {
    pub mail: Option<u32>,
    pub interrupt: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ZeldaLight {
    command: [u32; 5],
    received: u8,
    expected: u8,
    rendering: bool,
    halted: bool,
    voices: u16,
    frames: u16,
    frames_requested: u16,
    renderer: Renderer,
}

impl ZeldaLight {
    pub fn handle_mail(&mut self, mail: u32, ram: &mut [u8], aram: &[u8]) -> Result<Reply, Error> {
        if self.halted { return Err(Error::InvalidMail(mail)); }
        // A zero mail is the sync that renders the frames the last render
        // command asked for, ending with a DSP interrupt. Luigi's Mansion
        // sends another one after the first render too; it renders the
        // next frames into the buffers the command gave.
        if self.rendering || (mail == 0 && self.frames_requested != 0 && self.expected == 0) {
            if mail != 0 { self.halted = true; return Err(Error::InvalidMail(mail)); }
            if !self.rendering {
                self.frames = self.frames_requested;
            }
            if let Err(error) = self.render(ram, aram) { self.halted = true; return Err(error); }
            self.rendering = false;
            return Ok(Reply { mail: None, interrupt: true });
        }
        if self.expected == 0 {
            if mail & 0x8000_0000 == 0 { return Err(Error::InvalidMail(mail)); }
            self.command[0] = mail;
            self.received = 1;
            self.expected = match (mail >> 24) & 127 {
                0 => 1,
                1 => 5,
                2 => 3,
                3 => { self.received = 0; return Ok(Reply::default()); }
                // Luigi's Mansion's "weird" 0C takes two words (Dolphin's
                // WEIRD_CMD_0C); it is acknowledged and otherwise unknown.
                12 => 3,
                _ => { self.halted = true; return Err(Error::UnsupportedCommand(mail)); }
            };
        } else {
            self.command[self.received as usize] = mail;
            self.received += 1;
        }
        if self.received != self.expected { return Ok(Reply::default()); }
        self.expected = 0;
        self.received = 0;
        let header = self.command[0];
        match (header >> 24) & 127 {
            0 => Ok(ack(0)),
            1 => {
                let voices = header as u16;
                range(self.command[1], usize::from(voices) * VPB_SIZE, ram.len())?;
                let coefficients = range(self.command[2], 1024, ram.len())?;
                let afc = range(self.command[3], 64, ram.len())?;
                let coefficients = &ram[coefficients];
                let renderer = &mut self.renderer;
                for (index, pair) in coefficients[..512].chunks_exact(2).enumerate() { renderer.resampling[index] = i16::from_be_bytes([pair[0], pair[1]]); }
                for (index, pair) in coefficients[512..].chunks_exact(2).enumerate() { renderer.patterns[index] = i16::from_be_bytes([pair[0], pair[1]]); }
                for (index, pair) in ram[afc].chunks_exact(2).enumerate() { renderer.afc[index] = i16::from_be_bytes([pair[0], pair[1]]); }
                self.voices = voices;
                renderer.vpb_base = self.command[1];
                renderer.reverb_base = self.command[4];
                Ok(ack(1))
            }
            2 => {
                self.frames = ((header >> 16) & 255) as u16;
                self.frames_requested = self.frames;
                self.renderer.output_volume = header as u16;
                self.renderer.output_left = self.command[1];
                self.renderer.output_right = self.command[2];
                range(self.command[1], usize::from(self.frames) * SAMPLES * 2, ram.len())?;
                range(self.command[2], usize::from(self.frames) * SAMPLES * 2, ram.len())?;
                self.rendering = true;
                // Light protocol acknowledges acceptance separately from the
                // zero-mail synchronization and the resulting DSP interrupt.
                Ok(ack(0))
            }
            12 => Ok(ack(12)),
            _ => { self.halted = true; Err(Error::UnsupportedCommand(header)) }
        }
    }

    fn render(&mut self, ram: &mut [u8], aram: &[u8]) -> Result<(), Error> {
        for _ in 0..self.frames {
            self.renderer.render_frame(self.voices, ram, aram)?;
        }
        self.frames = 0;
        Ok(())
    }

    /// Voice frames of a sample source the renderer does not know, left silent.
    pub fn silent_voices(&self) -> u64 {
        self.renderer.silent_voices
    }
}

fn ack(command: u32) -> Reply { Reply { mail: Some(0x8000_0062 + command * 2), interrupt: false } }
fn range(address: u32, count: usize, length: usize) -> Result<std::ops::Range<usize>, Error> {
    let start = (address & 0x1fff_ffff) as usize;
    let end = start.checked_add(count).filter(|&end| end <= length)
        .ok_or(Error::Memory(MemoryError::Unmapped { address, size: count }))?;
    Ok(start..end)
}

state!(ZeldaLight { command, received, expected, rendering, halted, voices, frames, frames_requested, renderer });
