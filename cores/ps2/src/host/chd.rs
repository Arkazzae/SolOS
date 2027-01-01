//! Random reads of the cooked ISO data in a single data-track CHD.
//! The host decompresses one CHD hunk at a time through the shared disc crate.

use disc::ChdDisc;
use std::{
    io::{self, Read, Seek, SeekFrom},
};

pub struct ChdInput<R: Read + Seek> {
    disc: ChdDisc<R>,
    position: u64,
    length: u64,
    cached_lba: Option<u32>,
    sector: [u8; 2352],
    data_offset: usize,
}

impl<R: Read + Seek> ChdInput<R> {
    pub fn new(file: R) -> Result<Self, Box<dyn std::error::Error>> {
        let disc = ChdDisc::from_cd_or_dvd_reader(file)?;
        let tracks = disc.tracks();
        if tracks.len() != 1 || tracks[0].audio || tracks[0].start != 0 {
            return Err("PS2 CHD input currently requires one data track starting at LBA 0".into());
        }
        let length = u64::from(disc.end()) * 2048;
        Ok(Self {
            disc,
            position: 0,
            length,
            cached_lba: None,
            sector: [0; 2352],
            data_offset: 0,
        })
    }

    fn sector(&mut self, lba: u32) -> io::Result<()> {
        if self.cached_lba == Some(lba) {
            return Ok(());
        }
        self.cached_lba = None;
        if !self.disc.read(lba, &mut self.sector) {
            return Err(io::Error::other("failed to decompress CHD sector"));
        }
        self.data_offset = cooked_offset(&self.sector)?;
        self.cached_lba = Some(lba);
        Ok(())
    }
}

fn cooked_offset(sector: &[u8; 2352]) -> io::Result<usize> {
    if sector[0] != 0 || sector[11] != 0 || sector[1..11] != [0xff; 10] {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid CD sector sync",
        ));
    }
    match sector[15] {
        1 => Ok(16),
        2 if sector[16..20] == sector[20..24] && sector[18] & 0x20 == 0 => Ok(24),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "sector is not Mode 1 / Mode 2 Form 1 data",
        )),
    }
}

impl<R: Read + Seek> Read for ChdInput<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if self.position >= self.length {
            return Ok(0);
        }
        let count = output
            .len()
            .min((self.length - self.position).min(usize::MAX as u64) as usize);
        let mut done = 0;
        while done < count {
            let lba = (self.position / 2048) as u32;
            let offset = (self.position % 2048) as usize;
            self.sector(lba)?;
            let chunk = (2048 - offset).min(count - done);
            let start = self.data_offset + offset;
            output[done..done + chunk].copy_from_slice(&self.sector[start..start + chunk]);
            self.position += chunk as u64;
            done += chunk;
        }
        Ok(done)
    }
}

impl<R: Read + Seek> Seek for ChdInput<R> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        let offset = match position {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::End(delta) => self.length.checked_add_signed(delta),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
        }
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid CHD seek"))?;
        self.position = offset;
        Ok(offset)
    }
}

#[cfg(test)]
mod tests {
    use super::cooked_offset;

    #[test]
    fn only_mode1_and_duplicated_form1_subheaders_are_cooked() {
        let mut sector = [0; 2352];
        sector[1..11].fill(0xff);
        sector[15] = 1;
        assert_eq!(cooked_offset(&sector).unwrap(), 16);
        sector[15] = 2;
        assert_eq!(cooked_offset(&sector).unwrap(), 24);
        sector[18] = 0x20;
        sector[22] = 0x20;
        assert!(cooked_offset(&sector).is_err());
        sector[18] = 0;
        sector[22] = 1;
        assert!(cooked_offset(&sector).is_err());
        sector[0] = 1;
        assert!(cooked_offset(&sector).is_err());
    }
}
