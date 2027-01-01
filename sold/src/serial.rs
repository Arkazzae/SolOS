//! A PlayStation disc's serial (SCUS-94154), by which Redump and
//! libretro-database know it whatever its file is called: the name of the
//! program SYSTEM.CNF boots (`BOOT = cdrom:\SCUS_941.54;1`), in the disc's
//! ISO 9660 file system. The disc is a CHD (emu/disc), the first file of a
//! .cue (raw 2352-byte sectors, as PlayStation discs are dumped), a plain
//! image or an EBOOT.PBP (emu/disc), or the first disc of an .m3u.
//! PSP discs carry their serial in UMD_DATA.BIN.
//! A GameCube disc has the game code, disc number and revision in its first eight bytes.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use cheevos::disc::listed;

const SECTOR: usize = 2352;

/// IP.BIN is the first sector of the last data track. A GD-ROM can share
/// the CHD extension with a PlayStation disc, but has its own hardware ID.
pub fn dreamcast(path: &Path) -> Option<String> {
    let mut disc = disc::ChdDisc::open(path).ok()?;
    let lba = disc.tracks().iter().rev().find(|t| !t.audio)?.start;
    let mut raw = [0; SECTOR];
    if !disc.read(lba, &mut raw) || raw[15] != 1 || &raw[16..32] != b"SEGA SEGAKATANA " {
        return None;
    }
    Some(String::from_utf8_lossy(&raw[0x50..0x5a]).trim_matches([' ', '\0']).to_owned())
}

/// A disc's raw sectors, by LBA.
trait Sectors {
    fn read(&mut self, lba: u32, sector: &mut [u8; SECTOR]) -> bool;
}

impl Sectors for disc::ChdDisc {
    fn read(&mut self, lba: u32, sector: &mut [u8; SECTOR]) -> bool {
        disc::ChdDisc::read(self, lba, sector)
    }
}

impl Sectors for Box<dyn disc::Image> {
    fn read(&mut self, lba: u32, sector: &mut [u8; SECTOR]) -> bool {
        (**self).read(lba, sector)
    }
}

/// A .cue's first file, its first track's sectors from the start.
struct Bin(File);

impl Sectors for Bin {
    fn read(&mut self, lba: u32, sector: &mut [u8; SECTOR]) -> bool {
        self.0.seek(SeekFrom::Start(u64::from(lba) * SECTOR as u64)).is_ok() && self.0.read_exact(sector).is_ok()
    }
}

/// The serial of a PlayStation game's disc, None when the file is not one
/// or has no SYSTEM.CNF naming its program by serial.
pub fn ps1(path: &Path) -> Option<String> {
    ps1_with(path, 16)
}

/// BOOT2 identifies PS2 uploads even when a homebrew program has no serial.
pub fn ps2_program(path: &Path) -> Option<String> {
    let cnf = match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "chd" => file(&mut disc::ChdDisc::open_cd_or_dvd(path).ok()?, "SYSTEM.CNF")?,
        "iso" => file(&mut disc::image(path).ok()?, "SYSTEM.CNF")?,
        _ => return None,
    };
    boot_program(&String::from_utf8_lossy(&cnf), "BOOT2").map(str::to_owned)
}

pub fn ps2(path: &Path) -> Option<String> {
    serial_of(&ps2_program(path)?)
}

/// XDVDFS brackets its sector-32 volume descriptor with two signatures.
/// Probe only the game partition offsets supported by the Xbox loader.
pub fn xbox(path: &Path) -> bool {
    let Ok(mut file) = File::open(path) else { return false };
    let mut descriptor = [0; 2048];
    let magic = b"MICROSOFT*XBOX*MEDIA";
    [0, 0x0fd9_0000, 0x0208_0000, 0x1830_0000].into_iter().any(|base| {
        file.seek(SeekFrom::Start(base + 0x10000)).is_ok()
            && file.read_exact(&mut descriptor).is_ok()
            && descriptor.starts_with(magic) && descriptor.ends_with(magic)
    })
}

/// A UMD's first field is its Redump serial, e.g. `ULUS-10080|...`.
pub fn psp(path: &Path) -> Option<String> {
    let data = file(&mut disc::image(path).ok()?, "UMD_DATA.BIN")?;
    let id = data.split(|&b| b == b'|' || b == 0).next()?;
    disc_serial(std::str::from_utf8(id).ok()?.trim().to_ascii_uppercase())
}

/// GameCube header fields also present in the Redump table. Bytes 4 and 5 are the maker code.
pub struct GameCube {
    pub code: [u8; 4],
    pub disc: u8,
    pub revision: u8,
}

pub fn gamecube(path: &Path) -> Option<GameCube> {
    let mut disc = disc::gamecube::Disc::open(path).ok()?;
    let mut header = [0; 8];
    disc.read_at(0, &mut header).ok()?;
    let mut code: [u8; 4] = header[..4].try_into().ok()?;
    code.make_ascii_uppercase();
    code.iter().all(u8::is_ascii_alphanumeric).then_some(GameCube { code, disc: header[6], revision: header[7] })
}

/// Bound nested playlists, including cycles, before they can exhaust the process's stack.
fn ps1_with(path: &Path, playlists: usize) -> Option<String> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    let mut disc: Box<dyn Sectors> = match extension.as_str() {
        "chd" => Box::new(disc::ChdDisc::open(path).ok()?),
        "iso" | "img" | "mdf" | "bin" | "pbp" => Box::new(disc::image(path).ok()?),
        "cue" => Box::new(Bin(File::open(listed(path, "FILE")?).ok()?)),
        "m3u" if playlists > 0 => return ps1_with(&listed(path, "")?, playlists - 1),
        _ => return None,
    };
    boot_serial(&String::from_utf8_lossy(&file(&mut *disc, "SYSTEM.CNF")?))
}

/// A sector's 2048 bytes of data: after the header in Mode 1, after the
/// subheader too in Mode 2 Form 1, which files are in.
fn data(disc: &mut dyn Sectors, lba: u32) -> Option<[u8; 2048]> {
    let mut raw = [0; SECTOR];
    if !disc.read(lba, &mut raw) {
        return None;
    }
    let at = if raw[15] == 2 { 24 } else { 16 };
    raw[at..at + 2048].try_into().ok()
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// A file in the root directory, by name (without its `;1`), its first 8 KB
/// at most: SYSTEM.CNF is a few lines.
fn file(disc: &mut dyn Sectors, name: &str) -> Option<Vec<u8>> {
    let volume = data(disc, 16)?;
    if volume[0] != 1 || &volume[1..6] != b"CD001" {
        return None;
    }
    let (root, size) = (le32(&volume, 156 + 2), le32(&volume, 156 + 10));
    let end = root.checked_add(size.div_ceil(2048).min(16))?;
    for lba in root..end {
        let sector = data(disc, lba)?;
        let mut at = 0;
        // A record does not cross a sector; a zero length pads to the next.
        while at < 2048 && sector[at] != 0 {
            let record = &sector[at..(at + usize::from(sector[at])).min(2048)];
            at += record.len();
            if record.len() < 33 || 33 + usize::from(record[32]) > record.len() {
                continue;
            }
            let found = &record[33..33 + usize::from(record[32])];
            let found = found.split(|&b| b == b';').next().unwrap_or(found);
            if found.eq_ignore_ascii_case(name.as_bytes()) {
                let (start, size) = (le32(record, 2), le32(record, 10).min(8192));
                let mut out = Vec::new();
                let end = start.checked_add(size.div_ceil(2048))?;
                for lba in start..end {
                    out.extend_from_slice(&data(disc, lba)?);
                }
                out.truncate(size as usize);
                return Some(out);
            }
        }
    }
    None
}

/// The serial in SYSTEM.CNF's BOOT line: its program's name, `SCUS_941.54`,
/// written as the tables have it, `SCUS-94154`.
fn boot_serial(cnf: &str) -> Option<String> {
    serial_of(boot_program(cnf, "BOOT")?)
}

fn boot_program<'a>(cnf: &'a str, key: &str) -> Option<&'a str> {
    cnf.lines().find_map(|line| {
        let (k, path) = line.split_once('=')?;
        if !k.trim().eq_ignore_ascii_case(key) {
            return None;
        }
        path.split_whitespace().next()
    })
}

fn serial_of(program: &str) -> Option<String> {
    let program = program.rsplit(['\\', '/', ':']).next()?.split(';').next()?;
    let serial: String = program.chars().filter(|&c| c != '.').map(|c| if c == '_' { '-' } else { c }).collect();
    disc_serial(serial.to_ascii_uppercase())
}

fn disc_serial(serial: String) -> Option<String> {
    let (letters, digits) = serial.split_once('-')?;
    (letters.len() == 4
        && letters.chars().all(|c| c.is_ascii_alphabetic())
        && digits.len() == 5
        && digits.chars().all(|c| c.is_ascii_digit()))
    .then_some(serial)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;

    /// One uncompressed CHD v5 hunk with two four-sector GD-ROM tracks.
    /// Only the second starts with IP.BIN.
    pub(crate) fn dreamcast_image() -> Vec<u8> {
        const FRAME: usize = 2448;
        const HUNK: usize = 8 * FRAME;
        let mut bytes = vec![0; 128];
        bytes[..8].copy_from_slice(b"MComprHD");
        bytes[8..12].copy_from_slice(&124u32.to_be_bytes());
        bytes[12..16].copy_from_slice(&5u32.to_be_bytes());
        bytes[32..40].copy_from_slice(&(HUNK as u64).to_be_bytes());
        bytes[40..48].copy_from_slice(&124u64.to_be_bytes());
        bytes[48..56].copy_from_slice(&128u64.to_be_bytes());
        bytes[56..60].copy_from_slice(&(HUNK as u32).to_be_bytes());
        bytes[60..64].copy_from_slice(&(FRAME as u32).to_be_bytes());
        bytes[124..128].copy_from_slice(&1u32.to_be_bytes());
        for track in 1..=2 {
            let text = format!("TRACK:{track} TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:4 PREGAP:0 PGTYPE:MODE1_RAW\0");
            let next = if track == 1 { (bytes.len() + 16 + text.len()) as u64 } else { 0 };
            bytes.extend_from_slice(b"CHGD");
            bytes.extend_from_slice(&(text.len() as u32).to_be_bytes());
            bytes.extend_from_slice(&next.to_be_bytes());
            bytes.extend_from_slice(text.as_bytes());
        }
        bytes.resize(2 * HUNK, 0);
        let sector = &mut bytes[HUNK + 4 * FRAME..];
        sector[15] = 1;
        sector[16..32].copy_from_slice(b"SEGA SEGAKATANA ");
        sector[0x50..0x5a].copy_from_slice(b"MK-51035  ");
        bytes
    }

    pub(crate) fn gamecube_image(code: &[u8; 4], disc: u8, revision: u8) -> Vec<u8> {
        let mut image = vec![0; 0x440];
        image[..4].copy_from_slice(code);
        image[6] = disc;
        image[7] = revision;
        image[0x1c..0x20].copy_from_slice(&0xc233_9f3du32.to_be_bytes());
        image
    }

    #[test]
    fn cyclic_playlists_are_not_discs() {
        let dir = crate::data::scratch("serial-cycle");
        fs::write(dir.join("one.m3u"), "./two.m3u\n").unwrap();
        fs::write(dir.join("two.m3u"), "./one.m3u\n").unwrap();
        assert_eq!(ps1(&dir.join("one.m3u")), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn overflowing_iso_extents_are_rejected() {
        struct Image(Vec<(u32, [u8; 2048])>);
        impl Sectors for Image {
            fn read(&mut self, lba: u32, raw: &mut [u8; SECTOR]) -> bool {
                let Some((_, data)) = self.0.iter().find(|(at, _)| *at == lba) else { return false };
                raw.fill(0);
                raw[15] = 2;
                raw[24..24 + data.len()].copy_from_slice(data);
                true
            }
        }
        let mut volume = [0; 2048];
        volume[0] = 1;
        volume[1..6].copy_from_slice(b"CD001");
        volume[158..162].copy_from_slice(&u32::MAX.to_le_bytes());
        volume[166..170].copy_from_slice(&2048u32.to_le_bytes());
        assert_eq!(file(&mut Image(vec![(16, volume)]), "SYSTEM.CNF"), None);

        volume[158..162].copy_from_slice(&20u32.to_le_bytes());
        let mut root = [0; 2048];
        let name = b"SYSTEM.CNF;1";
        root[0] = (33 + name.len()) as u8;
        root[2..6].copy_from_slice(&u32::MAX.to_le_bytes());
        root[10..14].copy_from_slice(&2048u32.to_le_bytes());
        root[32] = name.len() as u8;
        root[33..33 + name.len()].copy_from_slice(name);
        assert_eq!(file(&mut Image(vec![(16, volume), (20, root)]), "SYSTEM.CNF"), None);
    }

    #[test]
    fn serials_from_boot_lines() {
        assert_eq!(boot_serial("BOOT = cdrom:\\SCUS_941.54;1\r\nTCB = 4\r\n").as_deref(), Some("SCUS-94154"));
        assert_eq!(boot_serial("BOOT=cdrom:\\DATA\\SLPS_012.34;1").as_deref(), Some("SLPS-01234"));
        assert_eq!(boot_serial("boot = cdrom:sles_005.24;1 arg").as_deref(), Some("SLES-00524"));
        // A program not named by serial.
        assert_eq!(boot_serial("BOOT = cdrom:\\PSX.EXE;1"), None);
        assert_eq!(boot_serial("TCB = 4"), None);
    }

    /// A disc of raw Mode 2 sectors with SYSTEM.CNF in its root directory (SCUS-94154).
    fn disc() -> Vec<u8> {
        raw_disc(b"SYSTEM.CNF;1", b"BOOT = cdrom:\\SCUS_941.54;1\r\n")
    }

    pub(crate) fn iso(name: &[u8], contents: &[u8]) -> Vec<u8> {
        raw_disc(name, contents).chunks_exact(SECTOR).flat_map(|sector| &sector[24..24 + 2048]).copied().collect()
    }

    fn raw_disc(name: &[u8], contents: &[u8]) -> Vec<u8> {
        let mut bin = vec![0u8; SECTOR * 24];
        let mut sector = |lba: usize, data: &[u8]| {
            let raw = &mut bin[lba * SECTOR..(lba + 1) * SECTOR];
            raw[15] = 2;
            raw[24..24 + data.len()].copy_from_slice(data);
        };
        let mut volume = vec![0u8; 2048];
        volume[0] = 1;
        volume[1..6].copy_from_slice(b"CD001");
        volume[156 + 2..156 + 6].copy_from_slice(&20u32.to_le_bytes());
        volume[156 + 10..156 + 14].copy_from_slice(&2048u32.to_le_bytes());
        sector(16, &volume);
        let mut record = vec![0u8; 33 + name.len() + 1];
        record[0] = record.len() as u8;
        record[2..6].copy_from_slice(&21u32.to_le_bytes());
        record[10..14].copy_from_slice(&(contents.len() as u32).to_le_bytes());
        record[32] = name.len() as u8;
        record[33..33 + name.len()].copy_from_slice(name);
        // The . and .. records before it.
        let mut root = vec![34u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0];
        root.extend_from_slice(&root.clone());
        root.extend_from_slice(&record);
        sector(20, &root);
        sector(21, contents);
        bin
    }

    /// A disc as a .cue and its .bin.
    #[test]
    fn a_cue_and_its_bin() {
        let dir = std::env::temp_dir().join(format!("sold-serial-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let bin = disc();
        fs::write(dir.join("Crash 2 (Track 1).bin"), &bin).unwrap();
        fs::write(dir.join("crash2.cue"), "FILE \"Crash 2 (Track 1).bin\" BINARY\n  TRACK 01 MODE2/2352\n").unwrap();
        fs::write(dir.join("crash2.m3u"), "# disc 1\ncrash2.cue\n").unwrap();
        fs::write(dir.join("nested.m3u"), "crash2.m3u\n").unwrap();
        assert_eq!(ps1(&dir.join("crash2.cue")).as_deref(), Some("SCUS-94154"));
        // The same disc as one plain image.
        fs::write(dir.join("crash2.img"), &bin).unwrap();
        assert_eq!(ps1(&dir.join("crash2.img")).as_deref(), Some("SCUS-94154"));
        assert_eq!(ps1(&dir.join("crash2.m3u")).as_deref(), Some("SCUS-94154"));
        assert_eq!(ps1(&dir.join("nested.m3u")).as_deref(), Some("SCUS-94154"));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// What a list names is looked for under the list's own folder, and only a regular file is opened.
    #[test]
    fn a_list_names_files_in_its_own_folder_or_below_it_only() {
        use std::os::unix::ffi::OsStrExt;
        let dir = crate::data::scratch("serial-names");
        let games = dir.join("games");
        fs::create_dir_all(games.join("folder.bin")).unwrap();
        fs::create_dir_all(games.join("Disc 1")).unwrap();
        // A real disc outside the folder, one in it and one below it.
        fs::write(dir.join("outside.bin"), disc()).unwrap();
        fs::write(games.join("inside.bin"), disc()).unwrap();
        fs::write(games.join("Disc 1/below.bin"), disc()).unwrap();
        let outside = dir.join("outside.bin").display().to_string();
        let names = [outside.as_str(), "../outside.bin", "..\\outside.bin", "/etc/outside.bin", "C:\\dumps\\outside.bin"];
        let more = ["C:outside.bin", "..", ".", "./", "", "sub/", "folder.bin", "Disc 1/../inside.bin", "Disc 1//below.bin"];
        for name in names.into_iter().chain(more) {
            fs::write(games.join("a.cue"), format!("FILE \"{name}\" BINARY\n")).unwrap();
            assert_eq!(ps1(&games.join("a.cue")), None, "{name}");
            fs::write(games.join("a.m3u"), format!("{name}\n")).unwrap();
            assert_eq!(ps1(&games.join("a.m3u")), None, "{name}");
        }
        // A file beside the list, or in a folder below it, with either separator.
        for name in ["inside.bin", "Disc 1/below.bin", "Disc 1\\below.bin", "./inside.bin", "Disc 1/./below.bin"] {
            fs::write(games.join("a.cue"), format!("FILE \"{name}\" BINARY\n")).unwrap();
            assert_eq!(ps1(&games.join("a.cue")).as_deref(), Some("SCUS-94154"), "{name}");
        }
        // The keyword in any case, as the host reads it.
        fs::write(games.join("a.cue"), "file \"inside.bin\" binary\n").unwrap();
        assert_eq!(ps1(&games.join("a.cue")).as_deref(), Some("SCUS-94154"));
        // A multi-disc game: the playlist beside a folder of discs, each cue naming its bin by its own folder.
        fs::write(games.join("Disc 1/Game (Disc 1).cue"), "FILE \"below.bin\" BINARY\n").unwrap();
        for name in ["Disc 1/Game (Disc 1).cue", "Disc 1\\Game (Disc 1).cue"] {
            fs::write(games.join("Game.m3u"), format!("# discs\n{name}\n")).unwrap();
            assert_eq!(ps1(&games.join("Game.m3u")).as_deref(), Some("SCUS-94154"), "{name}");
        }
        // A pipe is not opened: it would wait for a writer.
        for pipe in ["pipe.bin", "pipe.cue"] {
            let name = std::ffi::CString::new(games.join(pipe).as_os_str().as_bytes()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        }
        fs::write(games.join("a.cue"), "FILE \"pipe.bin\" BINARY\n").unwrap();
        fs::write(games.join("a.m3u"), "pipe.cue\n").unwrap();
        let (told, heard) = std::sync::mpsc::channel();
        for list in ["a.cue", "a.m3u"] {
            let (told, path) = (told.clone(), games.join(list));
            std::thread::spawn(move || told.send(ps1(&path)).unwrap());
            assert_eq!(heard.recv_timeout(std::time::Duration::from_secs(10)).unwrap(), None, "{list}");
        }
        fs::remove_dir_all(dir).unwrap();
    }
}
