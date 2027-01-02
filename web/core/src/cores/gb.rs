//! The Game Boy and the Game Boy Color, one core: the cartridge's header says
//! which console it runs on. The original's picture is four shades, drawn in
//! its green; the Color's is RGB555.

use super::{Clock, Core, buttons, rgb555, rgba};
use crate::pad::*;

pub struct Gb {
    // Keep the handheld's inline frame buffers off the wasm stack while
    // constructing the browser's core (including unoptimized builds).
    gb: Box<gb::Gb>,
    clock: CartridgeClock,
}

/// Shared by the handheld and both Super Game Boy adapters. Keep the UTC
/// time with each persistent snapshot, independently of newer battery saves.
pub(super) struct CartridgeClock {
    timed: bool,
    pub(super) utc: Option<u64>,
    resume_from: Option<u64>,
}

impl CartridgeClock {
    const TAG: &[u8; 8] = b"SOLRTC01";

    pub(super) fn new(timed: bool) -> Self {
        Self { timed, utc: None, resume_from: None }
    }

    pub(super) fn checkpoint(&self, mut raw: Vec<u8>) -> Vec<u8> {
        if self.timed && let Some(utc) = self.utc {
            raw.extend_from_slice(Self::TAG);
            raw.extend_from_slice(&utc.to_le_bytes());
        }
        raw
    }

    pub(super) fn restore(
        &mut self,
        data: &[u8],
        load: impl FnOnce(&[u8]) -> Result<(), String>,
    ) -> Result<(), String> {
        // Old snapshots and netplay states contain only the machine.
        self.resume_from = if self.timed
            && let Some((raw, tail)) = data.split_last_chunk::<16>()
            && &tail[..8] == Self::TAG
        {
            load(raw)?;
            Some(u64::from_le_bytes(tail[8..].try_into().unwrap()))
        } else {
            load(data)?;
            None
        };
        Ok(())
    }

    pub(super) fn update(&mut self, utc: u64) -> u64 {
        self.utc = Some(utc);
        self.resume_from.take().map_or(0, |saved| utc.saturating_sub(saved))
    }
}

/// The original Game Boy's four shades, lightest first: its green.
const SHADES: [u32; 4] = [0xe0f8d0, 0x88c070, 0x346856, 0x081820];

pub(super) const MAP: [(u32, u8); 8] = [
    (EAST, gb::A),
    (SOUTH, gb::B),
    (SELECT, gb::SELECT),
    (START, gb::START),
    (UP, gb::UP),
    (DOWN, gb::DOWN),
    (LEFT, gb::LEFT),
    (RIGHT, gb::RIGHT),
];

impl Gb {
    pub fn new(rom: &[u8]) -> Result<Gb, String> {
        let gb = gb::Gb::new(rom, gb::Model::detect(rom)).map_err(|e| e.to_string())?;
        Ok(Gb { gb: Box::new(gb), clock: CartridgeClock::new(gb::has_rtc(rom)) })
    }
}

impl Core for Gb {
    fn size(&self) -> (usize, usize) {
        (gb::WIDTH, gb::HEIGHT)
    }

    /// 4 194 304 Hz over the 70 224 clocks of a frame.
    fn frame_hz(&self) -> f64 {
        4_194_304.0 / 70_224.0
    }

    fn run_frame(&mut self, pads: [u32; 4]) {
        self.gb.run_frame(buttons(pads[0], &MAP));
    }

    fn picture(&self, out: &mut [u8]) {
        let colour = self.gb.color();
        let shades = SHADES.map(rgba);
        for (o, &p) in out.chunks_exact_mut(4).zip(self.gb.frame().iter()) {
            o.copy_from_slice(&if colour { rgb555(p) } else { shades[usize::from(p & 3)] });
        }
    }

    fn audio(&self) -> (&[i16], bool) {
        (self.gb.audio(), true)
    }

    fn sample_hz(&self) -> u32 {
        gb::SAMPLE_HZ
    }

    fn save_state(&self) -> Vec<u8> {
        self.gb.save_state()
    }

    fn save_checkpoint(&self) -> Vec<u8> {
        self.clock.checkpoint(self.save_state())
    }

    fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        self.clock.restore(data, |raw| self.gb.load_state(raw).map_err(|e| e.to_string()))
    }

    fn sram(&self) -> Option<Vec<u8>> {
        self.gb.save_data(self.clock.utc.unwrap_or_default())
    }

    fn load_sram(&mut self, data: &[u8]) {
        self.gb.load_save_data(data, self.clock.utc.unwrap_or_default());
    }

    fn set_clock(&mut self, now: Clock) {
        self.gb.pass_time(self.clock.update(now.utc));
    }
}
