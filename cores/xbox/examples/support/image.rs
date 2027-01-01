//! Diagnostics can override the default Xbox partition offset and boot executable.
use std::fs::File;
use std::path::Path;
use xbox::image::Disc;
use xbox::machine::Machine;
use xbox::xiso::SectorReader;

fn reader(path: &Path) -> Result<Disc<File>, String> {
    Disc::new(File::open(path).map_err(|e| format!("{}: {e}", path.display()))?)
}

pub fn input(
    path: &Path,
    file: &str,
    partition: Option<u64>,
) -> Result<(Vec<u8>, Option<u64>, u64), String> {
    let mut disc = reader(path)?;
    let (bytes, offset) = disc.program(file, partition)?;
    Ok((bytes, offset, disc.len()))
}

pub fn boot(bytes: &[u8], file: &str, disc: Option<(&Path, u64)>) -> Result<Machine, String> {
    let media = match disc {
        Some((path, offset)) => Some((Box::new(reader(path)?) as Box<dyn SectorReader>, offset)),
        None => None,
    };
    xbox::image::boot(bytes, file, media)
}
