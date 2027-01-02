//! A seekable view of the worker's disc. Only the bytes the CD reader
//! requests cross into wasm memory, even on a restart.
use std::io::{self, Read, Seek, SeekFrom};

#[link(wasm_import_module = "sol")]
unsafe extern "C" {
    fn read_disc(offset: f64, dest: *mut u8, len: usize);
}

#[derive(Debug)]
pub struct WorkerDisc {
    len: u64,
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
        // Reuse the decompressed sector for the browser's offline catalogue.
        crate::put_out(::disc::saturn_products(&sector).join("\n").as_bytes());
        return 1;
    }
    if signature(boot, b"SEGA SEGAKATANA ") {
        return 2;
    }
    if ps2::host::read_source(WorkerDisc::new(len), false).is_ok() { 3 } else { 0 }
}

impl WorkerDisc {
    pub fn new(len: impl Into<u64>) -> Self {
        Self { len: len.into(), at: 0 }
    }
}

impl Read for WorkerDisc {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.len.saturating_sub(self.at).min(buf.len() as u64) as usize;
        if n != 0 {
            // The import writes exactly this slice, synchronously, without re-entering the core.
            unsafe { read_disc(self.at as f64, buf.as_mut_ptr(), n) };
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
            SeekFrom::End(delta) => self.len.checked_add_signed(delta),
        }.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}
