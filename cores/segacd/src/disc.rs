//! Single data track with a Mega-CD system area. Only the data portion
//! of a sector is visible to the high-level CD-ROM services.
use std::ops::Deref;
use std::sync::Arc;

pub const BLOCK: usize = 2048;

#[derive(Clone)]
pub struct Disc {
    bytes: Arc<dyn Deref<Target = [u8]> + Send + Sync>,
    stride: usize,
    offset: usize,
    pub sectors: u32,
    pub id: u64,
}

pub fn fingerprint(data: &[u8]) -> u64 {
    data.iter().fold(0xcbf29ce484222325, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}

impl Disc {
    pub fn parse(track: impl Deref<Target = [u8]> + Send + Sync + 'static) -> Result<Self, String> {
        let image = &*track;
        let offset = [0, 16, 24]
            .into_iter()
            .find(|&n| image.get(n..n + 14) == Some(b"SEGADISCSYSTEM"))
            .ok_or("missing Sega CD system ID in sector zero")?;
        let stride = if offset == 0 { BLOCK } else { 2352 };
        let sectors = image.len() / stride;
        if !image.len().is_multiple_of(stride) || !(1..=450_000).contains(&sectors) {
            return Err("invalid length for a Sega CD data track".into());
        }
        Ok(Self {
            stride,
            offset,
            sectors: sectors as u32,
            id: fingerprint(image),
            bytes: Arc::new(track),
        })
    }

    pub fn sector(&self, lba: u32) -> Option<&[u8]> {
        if lba >= self.sectors {
            return None;
        }
        let first = lba as usize * self.stride + self.offset;
        Some(&self.bytes[first..first + BLOCK])
    }

    pub fn header(&self, lba: u32) -> [u8; 4] {
        let bcd = |n: u32| ((n / 10) * 16 + n % 10) as u8;
        let f = lba + 150;
        [
            bcd(f / 4500),
            bcd(f / 75 % 60),
            bcd(f % 75),
            if self.offset == 24 { 2 } else { 1 },
        ]
    }

    pub fn boot_area(&self) -> Vec<u8> {
        let mut area = Vec::with_capacity(16 * BLOCK);
        for lba in 0..self.sectors.min(16) {
            area.extend_from_slice(self.sector(lba).unwrap());
        }
        area
    }
}
