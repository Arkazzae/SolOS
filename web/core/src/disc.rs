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

/// Inspect just the first sector of a CD on library import.
#[unsafe(no_mangle)]
pub extern "C" fn is_saturn_disc(len: u32) -> i32 {
    ::disc::is_saturn(WorkerDisc::new(len)) as i32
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
