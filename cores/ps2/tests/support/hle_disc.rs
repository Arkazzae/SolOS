//! Independent minimal ISO9660 fixture for the RPC-to-filesystem integration.
use ps2::disc_fs::{Disc, DiscError, Sector};
use std::{cell::RefCell, rc::Rc};

pub struct Image {
    bytes: Vec<u8>,
    pub reads: Rc<RefCell<Vec<u32>>>,
}
fn both16(out: &mut [u8], v: u16) {
    out[..2].copy_from_slice(&v.to_le_bytes());
    out[2..4].copy_from_slice(&v.to_be_bytes());
}
fn both32(out: &mut [u8], v: u32) {
    out[..4].copy_from_slice(&v.to_le_bytes());
    out[4..8].copy_from_slice(&v.to_be_bytes());
}
fn record(name: &[u8], extent: u32, size: u32, directory: bool) -> Vec<u8> {
    let mut r = vec![0; 33 + name.len() + usize::from(name.len().is_multiple_of(2))];
    r[0] = r.len() as u8;
    both32(&mut r[2..10], extent);
    both32(&mut r[10..18], size);
    r[25] = if directory { 2 } else { 0 };
    both16(&mut r[28..32], 1);
    r[32] = name.len() as u8;
    r[33..33 + name.len()].copy_from_slice(name);
    r
}
pub fn payload() -> Vec<u8> {
    (0..3000).map(|i| ((i * 7) % 251) as u8).collect()
}
impl Image {
    pub fn new() -> Self {
        let mut bytes = vec![0; 32 * 2048];
        let pvd = &mut bytes[16 * 2048..17 * 2048];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        pvd[6] = 1;
        pvd[881] = 1;
        both32(&mut pvd[80..88], 32);
        both16(&mut pvd[120..124], 1);
        both16(&mut pvd[124..128], 1);
        both16(&mut pvd[128..132], 2048);
        both32(&mut pvd[132..140], 10);
        pvd[140..144].copy_from_slice(&18u32.to_le_bytes());
        pvd[148..152].copy_from_slice(&19u32.to_be_bytes());
        pvd[156..190].copy_from_slice(&record(&[0], 20, 2048, true));
        bytes[17 * 2048] = 255;
        bytes[17 * 2048 + 1..17 * 2048 + 6].copy_from_slice(b"CD001");
        bytes[17 * 2048 + 6] = 1;
        for (sector, big) in [(18, false), (19, true)] {
            let table = &mut bytes[sector * 2048..sector * 2048 + 10];
            table[0] = 1;
            table[2..6].copy_from_slice(&if big {
                20u32.to_be_bytes()
            } else {
                20u32.to_le_bytes()
            });
            table[6..8].copy_from_slice(&if big {
                1u16.to_be_bytes()
            } else {
                1u16.to_le_bytes()
            });
        }
        let mut at = 20 * 2048;
        for r in [
            record(&[0], 20, 2048, true),
            record(&[1], 20, 2048, true),
            record(b"DATA.BIN;1", 22, 3000, false),
        ] {
            bytes[at..at + r.len()].copy_from_slice(&r);
            at += r.len();
        }
        bytes[22 * 2048..22 * 2048 + 3000].copy_from_slice(&payload());
        Self {
            bytes,
            reads: Rc::new(RefCell::new(Vec::new())),
        }
    }
}
impl Disc for Image {
    fn read_sector(&mut self, lba: u32, out: &mut Sector) -> Result<(), DiscError> {
        let start = lba as usize * 2048;
        let source = self
            .bytes
            .get(start..start + 2048)
            .ok_or_else(|| DiscError::Backend("fixture LBA outside image".into()))?;
        self.reads.borrow_mut().push(lba);
        out.copy_from_slice(source);
        Ok(())
    }
    fn sector_count(&self) -> Option<u64> {
        Some(32)
    }
}
