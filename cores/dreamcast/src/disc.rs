//! What the core needs of a disc: data sectors by LBA. The host reads the GD-ROM image (a CHD, through the
//! `disc` crate) and implements [`Disc`]; the ISO 9660 volume and IP.BIN are read here.

pub const SECTOR: usize = 2048;

/// A GD-ROM or CD as the console sees it, by absolute LBA (the 150-sector lead-in is not counted: LBA 0 is
/// FAD 150).
pub trait Disc {
    /// The 2048 bytes of data in a Mode 1 sector (or Mode 2 Form 1); false past the end or on an audio track.
    fn read_data(&mut self, lba: u32, out: &mut [u8; SECTOR]) -> bool;
    /// The first sector of the disc's last data track: IP.BIN, where the volume starts (LBA 45000 on a GD-ROM).
    fn boot_lba(&self) -> u32;
    /// The tracks, in order, with the LBA each starts at.
    fn tracks(&self) -> Vec<Track>;
    /// The LBA past the last sector.
    fn end(&self) -> u32;
}

/// A track of the disc: where it starts, and whether it is sound.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Track {
    pub start: u32,
    pub audio: bool,
}

/// The fields of IP.BIN's first sector that say what the disc is and what to boot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IpBin {
    pub hardware_id: String,
    pub maker: String,
    pub device: String,
    /// The regions it runs in: J, U, E.
    pub areas: String,
    pub peripherals: String,
    pub product: String,
    pub version: String,
    pub date: String,
    /// The file the boot ROM loads and runs.
    pub boot_file: String,
    pub title: String,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).trim_matches(|c: char| c == ' ' || c == '\0').to_string()
}

impl IpBin {
    pub fn parse(sector: &[u8; SECTOR]) -> Option<IpBin> {
        if &sector[..16] != b"SEGA SEGAKATANA " {
            return None;
        }
        Some(IpBin {
            hardware_id: text(&sector[0x00..0x10]),
            maker: text(&sector[0x10..0x20]),
            device: text(&sector[0x20..0x30]),
            areas: text(&sector[0x30..0x38]),
            peripherals: text(&sector[0x38..0x40]),
            product: text(&sector[0x40..0x4A]),
            version: text(&sector[0x4A..0x50]),
            date: text(&sector[0x50..0x60]),
            boot_file: text(&sector[0x60..0x70]),
            title: text(&sector[0x80..0x100]),
        })
    }
}
