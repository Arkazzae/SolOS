//! Shared by solhost and run-snes. Keep file access here so other users of
//! the SNES library can supply their own read-only media.

use snes::{Msu1, MsuMedia, MsuReader};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

struct Stream {
    file: Mutex<File>,
    len: u64,
}

impl Stream {
    fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a regular MSU file",
            ));
        }
        Ok(Self {
            file: Mutex::new(file),
            len: metadata.len(),
        })
    }
}

impl MsuReader for Stream {
    fn byte_len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, out: &mut [u8]) -> bool {
        let Ok(mut file) = self.file.lock() else {
            return false;
        };
        file.seek(SeekFrom::Start(offset)).is_ok() && file.read_exact(out).is_ok()
    }
}

struct Files {
    data: Stream,
    path: PathBuf,
}

impl MsuMedia for Files {
    fn data(&self) -> &dyn MsuReader {
        &self.data
    }

    fn track(&self, number: u16) -> Option<Arc<dyn MsuReader>> {
        let mut name = self.path.file_stem()?.to_os_string();
        name.push(format!("-{number}.pcm"));
        let stream = Stream::open(&self.path.with_file_name(name)).ok()?;
        Some(Arc::new(stream))
    }
}

/// A matching .msu file enables the device. It may be empty for audio-only
/// games. Read each matching -N.pcm lazily when the game selects track N.
pub fn open(game: &Path) -> io::Result<Option<Msu1>> {
    let path = game.with_extension("msu");
    match Stream::open(&path) {
        Ok(data) => Ok(Some(Msu1::new(Files { data, path }))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io::Error::new(e.kind(), format!("{}: {e}", path.display()))),
    }
}
