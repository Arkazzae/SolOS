//! A PlayStation disc's hash as RetroAchievements knows it (rc_hash_psx and the ISO 9660 reading under it,
//! rcheevos's src/hash/rc_hash_disc.c): the MD5 of the name of the program SYSTEM.CNF boots (`BOOT =
//! cdrom:\SLUS_007.45;1` gives `SLUS_007.45`, a program in a folder keeps its path), then of that program's
//! file, as far as its PS-X EXE header says it goes plus the header's 2048 bytes (the whole file for a program
//! with no header, PSX.EXE when SYSTEM.CNF names none that is there). The name is in so that games on one
//! engine, which differ in their data files, differ in their hash.
//!
//! The disc is read as 2048-byte data sectors by [`Sectors`]; [`open`] gives them for a CHD (emu/disc), the
//! first file of a .cue (raw 2352-byte sectors, as PlayStation discs are dumped) or the first disc of an .m3u.
//! Sector 0 is the file's first: a .cue whose first track keeps an INDEX 00 pregap in its .bin would miss the
//! volume, where rcheevos starts at the track's first sector (Redump's cues keep none; the serial
//! reader has the same limit).

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use crate::md5::Md5;

/// A sector's user data.
pub const DATA: usize = 2048;

/// The most of a file hashed, as rcheevos hashes it.
const MOST: u32 = 64 << 20;

/// A disc's data sectors, by LBA from the start of the data track.
pub trait Sectors {
    /// The 2048 bytes of user data of a sector; None past the disc's end or where it cannot be read.
    fn data(&mut self, lba: u32) -> Option<[u8; DATA]>;
}

/// The hash of a PlayStation disc; None for one that is not (no ISO 9660 volume, no program to hash).
pub fn psx(disc: &mut dyn Sectors) -> Option<String> {
    let mut volume = Volume::open(disc)?;
    let boot = boot_program(&mut volume);
    let (name, sector, size) = match boot {
        Some(found) => found,
        None => {
            let (sector, size) = volume.find("PSX.EXE")?;
            ("PSX.EXE".to_owned(), sector, size)
        }
    };
    let first = volume.disc.data(sector)?;
    // The header's size leaves out the header itself, which is hashed too.
    let size = if &first[..7] == b"PS-X EX" {
        u32::from_le_bytes([first[28], first[29], first[30], first[31]]).wrapping_add(2048)
    } else {
        size
    };
    let mut md5 = Md5::new();
    md5.update(name.as_bytes());
    let mut left = size.min(MOST) as usize;
    let (mut sector, mut data) = (sector, Some(first));
    while let Some(bytes) = data.filter(|_| left > 0) {
        let take = left.min(DATA);
        md5.update(&bytes[..take]);
        left -= take;
        sector += 1;
        data = if left > 0 { volume.disc.data(sector) } else { None };
    }
    Some(md5.hex())
}

/// The program SYSTEM.CNF names after BOOT (a line starting with it, then `=`; `cdrom:` and the slashes
/// before the name left out, the name ending at a space or `;`): its name, its sector and its size.
fn boot_program(volume: &mut Volume) -> Option<(String, u32, u32)> {
    let (cnf, _) = volume.find("SYSTEM.CNF")?;
    let text = volume.disc.data(cnf)?;
    // A C string: up to its first NUL, and one byte short of the sector.
    let text = &text[..DATA - 1];
    let text = &text[..text.iter().position(|&b| b == 0).unwrap_or(text.len())];
    for line in text.split(|&b| b == b'\n') {
        let Some(rest) = line.strip_prefix(b"BOOT") else { continue };
        let rest = rest.trim_ascii_start();
        let Some(rest) = rest.strip_prefix(b"=") else { continue };
        let rest = rest.trim_ascii_start();
        let rest = rest.strip_prefix(b"cdrom:").unwrap_or(rest);
        let start = rest.iter().position(|&b| b != b'\\').unwrap_or(rest.len());
        let rest = &rest[start..];
        let end = rest.iter().position(|&b| b.is_ascii_whitespace() || b == b';').unwrap_or(rest.len());
        // The name is kept to 63 bytes.
        let name = String::from_utf8_lossy(&rest[..end.min(63)]).into_owned();
        // The first BOOT line decides, whether or not its program is on the disc.
        return volume.find(&name).map(|(sector, size)| (name, sector, size));
    }
    None
}

/// What a directory record says of one file.
struct Entry {
    name: Vec<u8>,
    sector: u32,
    size: u32,
}

/// The ISO 9660 volume of a disc: its root directory, read as rc_cd_find_file_sector reads it.
struct Volume<'a> {
    disc: &'a mut dyn Sectors,
    /// The logical block size, by which a directory longer than one is read on.
    block: u32,
    root: (u32, u32),
}

impl<'a> Volume<'a> {
    fn open(disc: &'a mut dyn Sectors) -> Option<Volume<'a>> {
        let descriptor = disc.data(16)?;
        if &descriptor[..6] != b"\x01CD001" {
            return None;
        }
        let block = u32::from(u16::from_le_bytes([descriptor[128], descriptor[129]]));
        // The root's record is at 156: its sector 24 bits from 2 on, its length 32 bits from 10.
        let sector = u32::from_le_bytes([descriptor[158], descriptor[159], descriptor[160], 0]);
        let size = u32::from_le_bytes([descriptor[166], descriptor[167], descriptor[168], descriptor[169]]);
        Some(Volume { disc, block, root: (sector, size) })
    }

    /// A file by its path from the root (folders apart by `\`, names matched whatever their case, a file's
    /// `;1` left out): its sector and size.
    fn find(&mut self, path: &str) -> Option<(u32, u32)> {
        let path = path.strip_prefix('\\').unwrap_or(path);
        let mut scan = Scan::new(self.block, self.root);
        let mut rest = path;
        while let Some((folder, after)) = rest.split_once('\\') {
            let found = scan.find(self.disc, |e| e.name.eq_ignore_ascii_case(folder.as_bytes()))?;
            // As rcheevos goes down: into the folder's sector, with what is left of the size it was
            // reading, which is the parent's.
            scan.enter(found.sector);
            rest = after;
        }
        let name = rest.as_bytes();
        let file = scan.find(self.disc, |e| {
            (e.name.len() == name.len() || e.name.get(name.len()) == Some(&b';'))
                && e.name.len() >= name.len()
                && e.name[..name.len()].eq_ignore_ascii_case(name)
        })?;
        Some((file.sector, file.size))
    }
}

/// A walk through a directory's records, sector by sector.
struct Scan {
    block: u32,
    sector: u32,
    remaining: u32,
    buffer: Option<[u8; DATA]>,
    at: usize,
}

impl Scan {
    fn new(block: u32, (sector, size): (u32, u32)) -> Scan {
        Scan { block, sector, remaining: size, buffer: None, at: 0 }
    }

    /// Goes on in another directory's first sector, with the size still to read as it is.
    fn enter(&mut self, sector: u32) {
        self.sector = sector;
        self.buffer = None;
    }

    /// The next record, None at the directory's end (or where a sector cannot be read).
    fn next(&mut self, disc: &mut dyn Sectors) -> Option<Entry> {
        let mut buffer = match self.buffer {
            Some(buffer) => buffer,
            None => {
                let buffer = disc.data(self.sector)?;
                (self.buffer, self.at) = (Some(buffer), 0);
                buffer
            }
        };
        loop {
            // The end of this sector's records: the directory goes on if it is longer than a block.
            if self.at >= DATA - 34 || buffer[self.at] == 0 {
                if self.remaining > self.block && self.block > 0 {
                    self.remaining -= self.block;
                    self.sector += 1;
                    if let Some(next) = disc.data(self.sector) {
                        (buffer, self.buffer, self.at) = (next, Some(next), 0);
                        continue;
                    }
                }
                return None;
            }
            let record = self.at;
            // The first byte is the record's length, the name's 32 bytes in at 33.
            self.at += usize::from(buffer[record]);
            let name_len = usize::from(buffer[record + 32]);
            // A record that runs past the sector is ignored.
            if self.at > DATA || record + 33 + name_len > DATA {
                continue;
            }
            let at = |i: usize| u32::from(buffer[record + i]);
            return Some(Entry {
                name: buffer[record + 33..record + 33 + name_len].to_vec(),
                sector: at(2) | at(3) << 8 | at(4) << 16,
                size: at(10) | at(11) << 8 | at(12) << 16 | at(13) << 24,
            });
        }
    }

    fn find(&mut self, disc: &mut dyn Sectors, mut wanted: impl FnMut(&Entry) -> bool) -> Option<Entry> {
        while let Some(entry) = self.next(disc) {
            if wanted(&entry) {
                return Some(entry);
            }
        }
        None
    }
}

/// A disc's raw sectors, by LBA: 2352 bytes, a header before the data (16 bytes in Mode 1, 24 in Mode 2
/// Form 1, which files are in).
trait Raw {
    fn read(&mut self, lba: u32, sector: &mut [u8; 2352]) -> bool;
}

impl Raw for disc::ChdDisc {
    fn read(&mut self, lba: u32, sector: &mut [u8; 2352]) -> bool {
        disc::ChdDisc::read(self, lba, sector)
    }
}

impl Raw for Box<dyn disc::Image> {
    fn read(&mut self, lba: u32, sector: &mut [u8; 2352]) -> bool {
        (**self).read(lba, sector)
    }
}

/// A .cue's first file, its first track's sectors from the start.
impl Raw for File {
    fn read(&mut self, lba: u32, sector: &mut [u8; 2352]) -> bool {
        self.seek(SeekFrom::Start(u64::from(lba) * 2352)).is_ok() && self.read_exact(sector).is_ok()
    }
}

impl Sectors for Box<dyn Raw> {
    fn data(&mut self, lba: u32) -> Option<[u8; DATA]> {
        let mut raw = [0; 2352];
        if !self.read(lba, &mut raw) {
            return None;
        }
        let at = if raw[15] == 2 { 24 } else { 16 };
        raw[at..at + DATA].try_into().ok()
    }
}

/// The hash of the PlayStation disc a file is: a CHD, a .cue (its first file) or an .m3u (its first disc).
/// None for a file that is none.
pub fn file(path: &Path) -> Option<String> {
    file_with(path, 16)
}

/// A cache key for the files actually used by [`file`], without reading the disc's contents.
/// Includes the size and full modification time of the CHD, or of every descriptor and the BIN
/// reached through the first entry of each playlist/CUE. None for missing files or playlist cycles.
pub fn fingerprint(path: &Path) -> Option<String> {
    fn record(path: &Path, md5: &mut Md5) -> Option<()> {
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let time = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
        let name = path.as_os_str().as_encoded_bytes();
        md5.update(&(name.len() as u64).to_le_bytes());
        md5.update(name);
        md5.update(&meta.len().to_le_bytes());
        md5.update(&time.as_nanos().to_le_bytes());
        Some(())
    }

    fn follow(path: &Path, md5: &mut Md5, playlists: usize) -> Option<()> {
        record(path, md5)?;
        match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
            "chd" | "iso" | "img" | "mdf" | "bin" | "pbp" => Some(()),
            "cue" => record(&listed(path, "FILE")?, md5),
            "m3u" if playlists > 0 => follow(&listed(path, "")?, md5, playlists - 1),
            _ => None,
        }
    }

    let mut md5 = Md5::new();
    follow(path, &mut md5, 16)?;
    Some(md5.hex())
}

/// Bound nested playlists, cycles too.
fn file_with(path: &Path, playlists: usize) -> Option<String> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    let mut disc: Box<dyn Raw> = match extension.as_str() {
        "chd" => Box::new(disc::ChdDisc::open(path).ok()?),
        "iso" | "img" | "mdf" | "bin" | "pbp" => Box::new(disc::image(path).ok()?),
        "cue" => Box::new(File::open(listed(path, "FILE")?).ok()?),
        "m3u" if playlists > 0 => return file_with(&listed(path, "")?, playlists - 1),
        _ => return None,
    };
    psx(&mut disc)
}

/// The first file a .cue (its FILE lines, the name quoted) or an .m3u (a file a line, # for comments) lists,
/// as a path under the list's own folder: an entry may name a subfolder (`Disc 1/Game (Disc 1).cue`, or with
/// backslashes as a computer wrote it) but not leave the folder, so it is none when it is absolute, has a drive
/// or has an empty or `..` part (a `.` part is nothing). Only a regular file is one: a pipe or a device would be
/// waited for when opened, and a link is not followed. The keyword is read in any case, as the game host does
/// (`file "x.bin" binary`).
pub fn listed(path: &Path, keyword: &str) -> Option<PathBuf> {
    let text = fs::read_to_string(path).ok()?;
    let name = text.trim_start_matches('\u{feff}').lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).find_map(|line| {
        line.get(..keyword.len()).filter(|k| k.eq_ignore_ascii_case(keyword))?;
        let rest = line[keyword.len()..].trim();
        match rest.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next(),
            None if keyword.is_empty() => Some(rest),
            None => rest.split_whitespace().next(),
        }
    })?;
    listed_file(path, name)
}

/// One reference relative to its playlist or cue. Resolve only on use:
/// the first disc can start even when a later one is missing.
pub fn listed_file(path: &Path, name: &str) -> Option<PathBuf> {
    let bytes = name.as_bytes();
    if bytes.first().is_some_and(u8::is_ascii_alphabetic) && bytes.get(1) == Some(&b':') {
        return None;
    }
    let mut inside = path.parent()?.to_owned();
    for part in name.split(['/', '\\']) {
        match part {
            "" | ".." => return None,
            "." => {}
            _ => {
                inside.push(part);
                if fs::symlink_metadata(&inside).ok()?.is_symlink() {
                    return None;
                }
            }
        }
    }
    inside.is_file().then_some(inside)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::tests::fill_image;

    /// An image of 2048-byte sectors, with rcheevos's way of laying files out (test/hash/hash_data.c).
    struct Image(Vec<u8>);

    impl Sectors for Image {
        fn data(&mut self, lba: u32) -> Option<[u8; DATA]> {
            self.0.get(lba as usize * DATA..(lba as usize + 1) * DATA)?.try_into().ok()
        }
    }

    /// generate_iso9660_bin: a volume of `sectors`, its root directory at 17, the next free sector kept in the
    /// three bytes before it.
    fn iso(sectors: usize) -> Vec<u8> {
        let mut image = vec![0; sectors * DATA];
        image[16 * DATA..16 * DATA + 8].copy_from_slice(&[1, b'C', b'D', b'0', b'0', b'1', 1, 0]);
        image[16 * DATA + 40..16 * DATA + 44].copy_from_slice(b"TEST");
        image[16 * DATA + 128..16 * DATA + 130].copy_from_slice(&2048u16.to_le_bytes());
        image[16 * DATA + 158] = 17;
        image[17 * DATA - 4] = 18;
        image
    }

    /// generate_iso9660_file: a file (in folders, `\` apart, made as needed) in the root directory, `contents`
    /// or pseudo-random bytes; where its contents start.
    fn add(image: &mut [u8], filename: &str, contents: Option<&[u8]>, size: usize) -> usize {
        let root = 17 * DATA;
        let mut next =
            usize::from(image[root - 4]) | usize::from(image[root - 3]) << 8 | usize::from(image[root - 2]) << 16;
        let mut entry = root;
        let mut rest = filename.strip_prefix('\\').unwrap_or(filename);
        while let Some((folder, after)) = rest.split_once('\\') {
            let mut found = false;
            while image[entry] != 0 {
                if image[entry + 25] != 0
                    && image[entry + 33 + folder.len()] == 0
                    && &image[entry + 33..entry + 33 + folder.len()] == folder.as_bytes()
                {
                    entry = usize::from(image[entry + 2]) * DATA;
                    found = true;
                    break;
                }
                entry += usize::from(image[entry]);
            }
            if !found {
                image[entry] = folder.len() as u8 + 48;
                image[entry + 2] = next as u8;
                image[entry + 3] = (next >> 8) as u8;
                image[entry + 25] = 2;
                image[entry + 32] = folder.len() as u8;
                image[entry + 33..entry + 33 + folder.len()].copy_from_slice(folder.as_bytes());
                entry = next * DATA;
                next += 1;
            }
            rest = after;
        }
        while image[entry] != 0 {
            entry += usize::from(image[entry]);
        }
        image[entry] = rest.len() as u8 + 48;
        image[entry + 2] = next as u8;
        image[entry + 3] = (next >> 8) as u8;
        image[entry + 10] = size as u8;
        image[entry + 11] = (size >> 8) as u8;
        image[entry + 12] = (size >> 16) as u8;
        image[entry + 32] = rest.len() as u8 + 2;
        image[entry + 33..entry + 33 + rest.len()].copy_from_slice(rest.as_bytes());
        image[entry + 33 + rest.len()] = b';';
        image[entry + 34 + rest.len()] = b'1';
        let start = next * DATA;
        match contents {
            Some(bytes) => image[start..start + bytes.len()].copy_from_slice(bytes),
            None => image[start..start + size].copy_from_slice(&fill_image(size)),
        }
        next += size.div_ceil(DATA);
        image[root - 4] = next as u8;
        image[root - 3] = (next >> 8) as u8;
        image[root - 2] = (next >> 16) as u8;
        start
    }

    /// The header's size field of a PS-X EXE, the file's less its header.
    fn header(image: &mut [u8], at: usize, size: usize) {
        image[at..at + 8].copy_from_slice(b"PS-X EXE");
        image[at + 28..at + 32].copy_from_slice(&((size - 2048) as u32).to_le_bytes());
    }

    /// generate_psx_bin: SYSTEM.CNF booting the program, and the program.
    fn psx_bin(program: &str, size: usize) -> Vec<u8> {
        let mut image = iso((size + 2047) / 2048 + 20);
        let cnf = format!("BOOT=cdrom:\\{program};1\nTCB=4\nEVENT=10\nSTACK=801FFFF0\n");
        add(&mut image, "SYSTEM.CNF", Some(cnf.as_bytes()), cnf.len());
        let at = add(&mut image, program, None, size);
        header(&mut image, at, size);
        image
    }

    fn hash(image: Vec<u8>) -> Option<String> {
        psx(&mut Image(image))
    }

    // rcheevos's test_rc_hash_disc.c, case for case.

    #[test]
    fn psx_cd() {
        assert_eq!(hash(psx_bin("SLUS_007.45", 0x07D800)).as_deref(), Some("db433fb038cde4fb15c144e8c7dea6e3"));
    }

    #[test]
    fn psx_cd_without_system_cnf() {
        let size = 0x12000;
        let mut image = iso((size + 2047) / 2048 + 20);
        let at = add(&mut image, "PSX.EXE", None, size);
        header(&mut image, at, size);
        assert_eq!(hash(image).as_deref(), Some("e494c79a7315be0dc3e8571c45df162c"));
    }

    #[test]
    fn psx_cd_exe_in_a_folder() {
        assert_eq!(hash(psx_bin("bin\\SCES_012.37", 0x07D800)).as_deref(), Some("674018e23a4052113665dfb264e9c2fc"));
    }

    #[test]
    fn psx_cd_extra_slash() {
        assert_eq!(hash(psx_bin("\\SLUS_007.45", 0x07D800)).as_deref(), Some("db433fb038cde4fb15c144e8c7dea6e3"));
    }

    // Ours: what is not a PlayStation disc, and how the file is told from the disc.

    #[test]
    fn what_is_not_a_playstation_disc() {
        assert_eq!(hash(vec![0; 40 * DATA]), None);
        // A volume with no program at all.
        assert_eq!(hash(iso(30)), None);
        // A program that is no PS-X EXE is hashed whole, as its directory record says.
        let mut image = iso(40);
        add(&mut image, "PSX.EXE", None, 5000);
        let whole = {
            let mut md5 = Md5::new();
            md5.update(b"PSX.EXE");
            md5.update(&fill_image(5000));
            md5.hex()
        };
        assert_eq!(hash(image), Some(whole));
    }

    #[test]
    fn a_cue_and_a_playlist_lead_to_the_first_disc() {
        let dir = std::env::temp_dir().join(format!("cheevos-disc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        // Raw sectors: Mode 1's 16-byte header, then the data (and the rest of the 2352 bytes).
        let raw: Vec<u8> = psx_bin("SLUS_007.45", 0x07D800)
            .chunks(DATA)
            .flat_map(|data| [&[0u8; 16][..], data, &[0u8; 288][..]].concat())
            .collect();
        fs::write(dir.join("game.bin"), raw).unwrap();
        fs::write(dir.join("game.cue"), "FILE \"game.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n")
            .unwrap();
        fs::write(dir.join("game.m3u"), "# discs\ngame.cue\nother.cue\n").unwrap();
        let want = Some("db433fb038cde4fb15c144e8c7dea6e3".to_owned());
        assert_eq!(file(&dir.join("game.cue")), want);
        assert_eq!(file(&dir.join("game.m3u")), want);
        // A playlist naming itself is no disc.
        fs::write(dir.join("loop.m3u"), "loop.m3u\n").unwrap();
        assert_eq!(file(&dir.join("loop.m3u")), None);
        assert_eq!(fingerprint(&dir.join("loop.m3u")), None);
        // The same disc as a lone .bin, its sectors read from the file itself.
        assert_eq!(file(&dir.join("game.bin")), want);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The raw sectors of a Mode 1 disc with a PlayStation program, as a .bin has them.
    fn raw_disc() -> Vec<u8> {
        psx_bin("SLUS_007.45", 0x07D800)
            .chunks(DATA)
            .flat_map(|data| [&[0u8; 16][..], data, &[0u8; 288][..]].concat())
            .collect()
    }

    #[test]
    fn a_list_names_files_in_its_own_folder_or_below_it_and_only_regular_ones() {
        let dir = std::env::temp_dir().join(format!("cheevos-disc-names-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let game = dir.join("games/Game");
        fs::create_dir_all(game.join("Disc 1")).unwrap();
        fs::create_dir_all(game.join("dir.bin")).unwrap();
        // A disc outside the folder, one beside the lists and one in a folder below.
        fs::write(dir.join("outside.bin"), raw_disc()).unwrap();
        fs::write(game.join("inside.bin"), raw_disc()).unwrap();
        fs::write(game.join("Disc 1/Game (Disc 1).bin"), raw_disc()).unwrap();
        let cue = "FILE \"Game (Disc 1).bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";
        fs::write(game.join("Disc 1/Game (Disc 1).cue"), cue).unwrap();
        let want = Some("db433fb038cde4fb15c144e8c7dea6e3".to_owned());
        let outside = dir.join("outside.bin").display().to_string();
        let names = [outside.as_str(), "../outside.bin", "../../outside.bin", "..\\outside.bin", "/etc/outside.bin"];
        let more = ["C:\\dumps\\outside.bin", "C:outside.bin", "..", ".", "./", "Disc 1/../inside.bin", "Disc 1//x.bin"];
        for name in names.into_iter().chain(more).chain(["", "Disc 1/", "dir.bin", "missing.bin"]) {
            fs::write(game.join("a.cue"), format!("FILE \"{name}\" BINARY\n")).unwrap();
            fs::write(game.join("a.m3u"), format!("{name}\n")).unwrap();
            for list in ["a.cue", "a.m3u"] {
                assert_eq!(file(&game.join(list)), None, "{list}: {name}");
                assert_eq!(fingerprint(&game.join(list)), None, "{list}: {name}");
            }
        }
        // A file beside the list, and in a folder below it, written with either separator.
        let names = ["inside.bin", "Disc 1/Game (Disc 1).bin", "Disc 1\\Game (Disc 1).bin"];
        for name in names.into_iter().chain(["./inside.bin", ".\\inside.bin", "Disc 1/./Game (Disc 1).bin"]) {
            fs::write(game.join("a.cue"), format!("FILE \"{name}\" BINARY\n")).unwrap();
            assert_eq!(file(&game.join("a.cue")), want, "{name}");
            assert!(fingerprint(&game.join("a.cue")).is_some(), "{name}");
        }
        // The keyword in any case, as the host reads it.
        for line in ["file \"inside.bin\" binary", "File \"inside.bin\" BINARY", "fIlE inside.bin binary"] {
            fs::write(game.join("a.cue"), format!("{line}\n")).unwrap();
            assert_eq!(file(&game.join("a.cue")), want, "{line}");
            assert!(fingerprint(&game.join("a.cue")).is_some(), "{line}");
        }
        // A multi-disc game: the playlist beside a folder of discs, whose cue names its bin by its own folder.
        for name in ["Disc 1/Game (Disc 1).cue", "Disc 1\\Game (Disc 1).cue", "./Disc 1/Game (Disc 1).cue"] {
            fs::write(game.join("Game.m3u"), format!("# discs\n{name}\n")).unwrap();
            assert_eq!(file(&game.join("Game.m3u")), want, "{name}");
            assert!(fingerprint(&game.join("Game.m3u")).is_some(), "{name}");
        }
        // A pipe is not opened: it would wait for a writer.
        for pipe in ["pipe.bin", "pipe.cue"] {
            let made = std::process::Command::new("mkfifo").arg(game.join(pipe)).status().unwrap();
            assert!(made.success());
        }
        fs::write(game.join("a.cue"), "FILE \"pipe.bin\" BINARY\n").unwrap();
        fs::write(game.join("a.m3u"), "pipe.cue\n").unwrap();
        let (told, heard) = std::sync::mpsc::channel();
        for list in ["a.cue", "a.m3u"] {
            let (told, path) = (told.clone(), game.join(list));
            std::thread::spawn(move || told.send((file(&path), fingerprint(&path))).unwrap());
            let seen = heard.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
            assert_eq!(seen, (None, None), "{list}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn disc_cache_keys_track_subsecond_changes_and_missing_targets() {
        let dir = std::env::temp_dir().join(format!("cheevos-disc-key-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let chd = dir.join("disc.chd");
        let list = dir.join("disc.m3u");
        fs::write(&chd, b"no need to open a CHD to check its metadata").unwrap();
        fs::write(&list, "disc.chd\n").unwrap();
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        let set_time = |nanos| {
            File::options()
                .write(true)
                .open(&chd)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(time + std::time::Duration::from_nanos(nanos)))
                .unwrap()
        };
        set_time(0);
        let before = fingerprint(&list).unwrap();
        assert_eq!(fingerprint(&list), Some(before.clone()));
        set_time(1);
        assert_ne!(fingerprint(&list), Some(before));
        fs::remove_file(chd).unwrap();
        assert_eq!(fingerprint(&list), None);
        fs::remove_dir_all(dir).unwrap();
    }
}
