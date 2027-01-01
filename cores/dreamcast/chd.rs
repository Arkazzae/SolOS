//! Host-side GD-ROM reader shared by Sol, the diagnostic runners and tests.
use disc::Image;
use dreamcast::disc::{Disc, SECTOR, Track};

pub struct Chd(pub Box<dyn Image>);

impl Disc for Chd {
    fn read_data(&mut self, lba: u32, out: &mut [u8; SECTOR]) -> bool {
        let mut raw = [0u8; 2352];
        if !self.0.read(lba, &mut raw) {
            return false;
        }
        let offset = match raw[15] {
            1 => 16,
            2 if raw[18] & 0x20 == 0 => 24, // Mode 2 Form 1, including cooked ISO sectors.
            _ => return false,
        };
        out.copy_from_slice(&raw[offset..offset + SECTOR]);
        true
    }

    fn boot_lba(&self) -> u32 {
        self.0.tracks().iter().rev().find(|t| !t.audio).map(|t| t.start).unwrap_or(0)
    }

    fn tracks(&self) -> Vec<Track> {
        self.0.tracks().iter().map(|t| Track { start: t.start, audio: t.audio }).collect()
    }

    fn end(&self) -> u32 {
        self.0.end()
    }
}
