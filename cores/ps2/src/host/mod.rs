//! File adapters shared by solhost and the diagnostic runner. The machine
//! only sees the boot program and a sector reader.
use std::{
    error::Error,
    fs,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

#[cfg(feature = "chd")]
mod chd;
pub mod iso;
pub mod runtime_disc;

pub type RuntimeInput = (iso::Program, Option<Box<dyn crate::disc_fs::Disc>>);

pub fn read_input(path: &Path, runtime: bool) -> Result<RuntimeInput, Box<dyn Error>> {
    read_source(std::io::BufReader::new(fs::File::open(path)?), runtime)
}

/// Boot a seekable host or worker image without copying the entire disc.
pub fn read_source<R: Read + Seek + 'static>(
    mut file: R,
    runtime: bool,
) -> Result<RuntimeInput, Box<dyn Error>> {
    let mut header = [0; 8];
    let length = file.read(&mut header)?;
    file.seek(SeekFrom::Start(0))?;
    if length == 8 && &header == b"MComprHD" {
        #[cfg(feature = "chd")]
        {
            let mut source = chd::ChdInput::new(file)?;
            let program = iso::read_program(&mut source)?;
            let disc = if runtime {
                Some(Box::new(runtime_disc::SectorInput::new(source)?)
                    as Box<dyn crate::disc_fs::Disc>)
            } else {
                None
            };
            return Ok((program, disc));
        }
        #[cfg(not(feature = "chd"))]
        {
            return Err("CHD input requires a runner built with --features chd".into());
        }
    }
    let program = iso::read_program(&mut file)?;
    let disc = if runtime && !(length >= 4 && &header[..4] == b"\x7fELF") {
        Some(Box::new(runtime_disc::SectorInput::new(file)?) as Box<dyn crate::disc_fs::Disc>)
    } else {
        None
    };
    Ok((program, disc))
}
