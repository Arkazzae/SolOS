//! A seekable view of the worker's disc. Only the bytes the CD reader
//! requests cross into wasm memory, even on a restart.
use std::io::{self, Read, Seek, SeekFrom};

#[link(wasm_import_module = "sol")]
unsafe extern "C" {
    fn read_disc(offset: u32, dest: *mut u8, len: usize);
}

pub struct WorkerDisc {
    len: u32,
    at: u64,
}

/// Saturn identifies itself on the first sector. A GD-ROM boots from
/// the last data track. Keep the existing PS1 fallback for other images.
#[unsafe(no_mangle)]
pub extern "C" fn cd_system(len: u32) -> i32 {
    let Ok(mut disc) = ::disc::cd_image(WorkerDisc::new(len)) else { return 0 };
    let boot = disc.tracks().iter().rev().find(|t| !t.audio).map_or(0, |t| t.start);
    let mut sector = [0; 2352];
    let mut signature = |lba, magic: &[u8]| {
        if !disc.read(lba, &mut sector) {
            return false;
        }
        let start = if sector[15] == 2 { 24 } else { 16 };
        sector[start..].starts_with(magic)
    };
    if signature(0, b"SEGA SEGASATURN ") {
        return 1;
    }
    i32::from(signature(boot, b"SEGA SEGAKATANA ")) * 2
}

impl WorkerDisc {
    pub fn new(len: u32) -> Self {
        Self { len, at: 0 }
    }
}

impl Read for WorkerDisc {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (u64::from(self.len).saturating_sub(self.at) as usize).min(buf.len());
        if n != 0 {
            // The import writes exactly this slice, synchronously, without re-entering the core.
            unsafe { read_disc(self.at as u32, buf.as_mut_ptr(), n) };
            self.at += n as u64;
        }
        Ok(n)
    }
}

impl Seek for WorkerDisc {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.at = match pos {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::Current(delta) => self.at.checked_add_signed(delta),
            SeekFrom::End(delta) => u64::from(self.len).checked_add_signed(delta),
        }.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}
