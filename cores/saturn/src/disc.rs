//! The disc the CD block reads: tracks and raw 2352-byte sectors by LBA (FAD minus 150).
//!
//! [`Disc`] is what the core wants; [`open`] makes one from a `.cue` (with `.bin`, `.iso` and `.wav` files, pregaps
//! and postgaps counted as the silence between tracks they are), a `.chd`, or a lone `.iso`/`.bin` (one data track).
//! The core takes a `Box<dyn Disc>` from its host and opens no files of its own.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const SECTOR: usize = 2352;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackInfo {
    pub number: u8,
    /// The LBA of index 1.
    pub start: u32,
    /// The LBA past its last sector.
    pub end: u32,
    pub audio: bool,
}

pub trait Disc: Send {
    fn tracks(&self) -> Vec<TrackInfo>;
    /// The LBA past the last sector of the last track (the lead-out).
    fn end(&self) -> u32;
    /// A raw sector; false where there is none.
    fn read(&mut self, lba: u32, out: &mut [u8; SECTOR]) -> bool;
}

/// The 2048 bytes of user data of an LBA, or `None` when it cannot be read or is no data sector.
pub fn user_data(disc: &mut dyn Disc, lba: u32) -> Option<[u8; 2048]> {
    let mut raw = [0u8; SECTOR];
    if !disc.read(lba, &mut raw) {
        return None;
    }
    let at = match raw[15] {
        1 => 16,
        2 => 24,
        _ => return None,
    };
    let mut out = [0u8; 2048];
    out.copy_from_slice(&raw[at..at + 2048]);
    Some(out)
}

/// The header of a data sector made from its 2048 bytes of user data.
fn cooked(lba: u32, data: &[u8], mode: u8, out: &mut [u8; SECTOR]) {
    out.fill(0);
    out[1..11].fill(0xff);
    let f = u64::from(lba) + 150;
    let bcd = |v: u64| (((v / 10) << 4) | (v % 10)) as u8;
    out[12..16].copy_from_slice(&[bcd(f / 4500), bcd(f / 75 % 60), bcd(f % 75), mode]);
    let at = if mode == 1 { 16 } else { 24 };
    if mode == 2 {
        out[18] = 8; // submode: data
        out[22] = 8;
    }
    out[at..at + data.len()].copy_from_slice(data);
}

// ---- cue sheets ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Layout {
    /// 2048 bytes of user data per sector, mode 1.
    Cooked1,
    /// 2048 bytes, mode 2 form 1.
    Cooked2,
    /// 2336 bytes: subheader, data and error codes of a mode 2 sector.
    Mode2Raw2336,
    /// 2352 bytes.
    Raw,
}

impl Layout {
    fn bytes(self) -> u64 {
        match self {
            Layout::Cooked1 | Layout::Cooked2 => 2048,
            Layout::Mode2Raw2336 => 2336,
            Layout::Raw => 2352,
        }
    }
}

struct Extent {
    /// The first LBA the extent covers and how many sectors.
    lba: u32,
    sectors: u32,
    file: usize,
    /// Where in the file the first sector is.
    offset: u64,
    layout: Layout,
    audio: bool,
}

struct CueFile {
    path: PathBuf,
    handle: Option<File>,
}

/// A disc described by a cue sheet.
pub struct CueDisc {
    files: Vec<CueFile>,
    extents: Vec<Extent>,
    tracks: Vec<TrackInfo>,
    end: u32,
}

fn msf(text: &str) -> Option<u32> {
    let mut it = text.split(':').map(|p| p.trim().parse::<u32>().ok());
    let (m, s, f) = (it.next()??, it.next()??, it.next()??);
    Some((m * 60 + s) * 75 + f)
}

/// The offset of the sample data in a WAV file.
fn wav_data_offset(file: &mut File) -> std::io::Result<u64> {
    let mut head = [0u8; 12];
    file.read_exact(&mut head)?;
    loop {
        let mut chunk = [0u8; 8];
        file.read_exact(&mut chunk)?;
        let size = u64::from(u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]));
        let here = file.stream_position()?;
        if &chunk[..4] == b"data" {
            return Ok(here);
        }
        file.seek(SeekFrom::Start(here + size + (size & 1)))?;
    }
}

impl CueDisc {
    pub fn open(cue: &Path) -> std::io::Result<CueDisc> {
        let text = std::fs::read_to_string(cue)?;
        let dir = cue.parent().unwrap_or(Path::new("."));
        Self::parse(&text, dir)
    }

    pub fn parse(text: &str, dir: &Path) -> std::io::Result<CueDisc> {
        struct Pending {
            file: usize,
            number: u8,
            layout: Layout,
            audio: bool,
            pregap: u32,
            index0: Option<u32>,
            index1: Option<u32>,
            postgap: u32,
            /// The byte offset of the file's data (after a WAV header).
            base: u64,
        }
        let bad = |what: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, what.to_string());
        let mut files: Vec<CueFile> = Vec::new();
        let mut file_sizes: Vec<u64> = Vec::new();
        let mut file_bases: Vec<u64> = Vec::new();
        let mut tracks: Vec<Pending> = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            let word = line.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
            let rest = line[word.len().min(line.len())..].trim();
            match word.as_str() {
                "FILE" => {
                    let name = if let Some(stripped) = rest.strip_prefix('"') {
                        stripped.split('"').next().unwrap_or("").to_string()
                    } else {
                        rest.split_whitespace().next().unwrap_or("").to_string()
                    };
                    let path = dir.join(&name);
                    let is_wav = rest.to_ascii_uppercase().contains("WAVE");
                    // A file that is not there (a sound track left out of a download) holds no sectors.
                    let (size, base) = match File::open(&path) {
                        Ok(mut f) => {
                            let size = f.metadata()?.len();
                            let base = if is_wav { wav_data_offset(&mut f)? } else { 0 };
                            (size - base, base)
                        }
                        Err(_) => (0, 0),
                    };
                    files.push(CueFile { path, handle: None });
                    file_sizes.push(size);
                    file_bases.push(base);
                }
                "TRACK" => {
                    let mut it = rest.split_whitespace();
                    let number: u8 = it.next().and_then(|n| n.parse().ok()).ok_or_else(|| bad("track number"))?;
                    let kind = it.next().unwrap_or("").to_ascii_uppercase();
                    let (layout, audio) = match kind.as_str() {
                        "AUDIO" => (Layout::Raw, true),
                        "MODE1/2048" => (Layout::Cooked1, false),
                        "MODE1/2352" | "MODE2/2352" => (Layout::Raw, false),
                        "MODE2/2336" => (Layout::Mode2Raw2336, false),
                        "MODE2/2048" => (Layout::Cooked2, false),
                        _ => return Err(bad("track type")),
                    };
                    let file = files.len().checked_sub(1).ok_or_else(|| bad("track before file"))?;
                    tracks.push(Pending {
                        file,
                        number,
                        layout,
                        audio,
                        pregap: 0,
                        index0: None,
                        index1: None,
                        postgap: 0,
                        base: file_bases[file],
                    });
                }
                "PREGAP" => {
                    if let Some(t) = tracks.last_mut() {
                        t.pregap = msf(rest).ok_or_else(|| bad("pregap"))?;
                    }
                }
                "POSTGAP" => {
                    if let Some(t) = tracks.last_mut() {
                        t.postgap = msf(rest).ok_or_else(|| bad("postgap"))?;
                    }
                }
                "INDEX" => {
                    let mut it = rest.split_whitespace();
                    let n: u32 = it.next().and_then(|n| n.parse().ok()).ok_or_else(|| bad("index"))?;
                    let at = msf(it.next().unwrap_or("")).ok_or_else(|| bad("index time"))?;
                    if let Some(t) = tracks.last_mut() {
                        match n {
                            0 => t.index0 = Some(at),
                            1 => t.index1 = Some(at),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
        if tracks.is_empty() {
            return Err(bad("no tracks"));
        }
        // Lay the tracks out on the disc, one after the other. A track's data in its file runs from where the
        // next track in the same file begins (its index 0, else index 1) back to its own start.
        let mut extents = Vec::new();
        let mut infos = Vec::new();
        let mut lba = 0u32;
        let count = tracks.len();
        for i in 0..count {
            let t = &tracks[i];
            let index1 = t.index1.ok_or_else(|| bad("track without index 1"))?;
            let first = t.index0.unwrap_or(index1);
            let next_start = tracks[i + 1..]
                .iter()
                .find(|n| n.file == t.file)
                .map(|n| n.index0.or(n.index1).unwrap_or(0));
            let bytes = t.layout.bytes();
            let file_sectors = (file_sizes[t.file] / bytes) as u32;
            let last = next_start.unwrap_or(file_sectors).min(file_sectors);
            let sectors = last.saturating_sub(first);
            lba += t.pregap;
            extents.push(Extent {
                lba,
                sectors,
                file: t.file,
                offset: t.base + u64::from(first) * bytes,
                layout: t.layout,
                audio: t.audio,
            });
            let start = lba + (index1 - first);
            lba += sectors;
            infos.push(TrackInfo { number: t.number, start, end: lba, audio: t.audio });
            lba += t.postgap;
        }
        // A track ends where the next one's gap begins; the lead-out follows the last.
        Ok(CueDisc { files, extents, tracks: infos, end: lba })
    }

    fn handle(&mut self, file: usize) -> Option<&mut File> {
        let f = &mut self.files[file];
        if f.handle.is_none() {
            f.handle = File::open(&f.path).ok();
        }
        f.handle.as_mut()
    }
}

impl Disc for CueDisc {
    fn tracks(&self) -> Vec<TrackInfo> {
        self.tracks.clone()
    }

    fn end(&self) -> u32 {
        self.end
    }

    fn read(&mut self, lba: u32, out: &mut [u8; SECTOR]) -> bool {
        out.fill(0);
        let Some(e) = self.extents.iter().find(|e| lba >= e.lba && lba < e.lba + e.sectors) else {
            return lba < self.end; // the silence of a gap
        };
        let (file, layout, audio) = (e.file, e.layout, e.audio);
        let at = e.offset + u64::from(lba - e.lba) * layout.bytes();
        let Some(f) = self.handle(file) else { return false };
        if f.seek(SeekFrom::Start(at)).is_err() {
            return false;
        }
        match layout {
            Layout::Raw => f.read_exact(out).is_ok(),
            Layout::Cooked1 | Layout::Cooked2 => {
                let mut data = [0u8; 2048];
                if f.read_exact(&mut data).is_err() {
                    return false;
                }
                cooked(lba, &data, if layout == Layout::Cooked1 { 1 } else { 2 }, out);
                true
            }
            Layout::Mode2Raw2336 => {
                let mut body = [0u8; 2336];
                if f.read_exact(&mut body).is_err() {
                    return false;
                }
                cooked(lba, &[], 2, out);
                out[16..].copy_from_slice(&body);
                let _ = audio;
                true
            }
        }
    }
}

/// A data disc held in memory as its sectors' 2048 bytes of user data, one data track from LBA 0.
pub struct MemDisc {
    data: Vec<u8>,
}

impl MemDisc {
    pub fn new(data: Vec<u8>) -> Self {
        Self { data }
    }
}

impl Disc for MemDisc {
    fn tracks(&self) -> Vec<TrackInfo> {
        vec![TrackInfo { number: 1, start: 0, end: self.end(), audio: false }]
    }

    fn end(&self) -> u32 {
        (self.data.len() / 2048) as u32
    }

    fn read(&mut self, lba: u32, out: &mut [u8; SECTOR]) -> bool {
        let at = lba as usize * 2048;
        match self.data.get(at..at + 2048) {
            Some(d) => {
                cooked(lba, d, 1, out);
                true
            }
            None => false,
        }
    }
}

// ---- other images -------------------------------------------------------------------------------------------

/// A seekable image with a track table supplied by the shared CD reader.
pub struct Image(pub Box<dyn ::disc::Image>);

impl Disc for Image {
    fn tracks(&self) -> Vec<TrackInfo> {
        let t = self.0.tracks();
        t.iter()
            .enumerate()
            .map(|(i, x)| TrackInfo {
                number: i as u8 + 1,
                start: x.start,
                end: t.get(i + 1).map_or(self.0.end(), |n| n.start),
                audio: x.audio,
            })
            .collect()
    }

    fn end(&self) -> u32 {
        self.0.end()
    }

    fn read(&mut self, lba: u32, out: &mut [u8; SECTOR]) -> bool {
        let ok = self.0.read(lba, out);
        // A plain data file is a Saturn's mode 1; the image gives a mode 2 header back for the PlayStation.
        if ok && out[..12] == [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0] && out[15] == 2 && out[18] == 8 && out[22] == 8 && out[16..18] == [0, 0] {
            out.copy_within(24..24 + 2048, 16);
            out[16 + 2048..].fill(0);
            out[15] = 1;
        }
        ok
    }
}

/// Opens a disc image by its extension.
pub fn open(path: &Path) -> Result<Box<dyn Disc>, String> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "cue" => CueDisc::open(path).map(|d| Box::new(d) as Box<dyn Disc>).map_err(|e| e.to_string()),
        "chd" => ::disc::ChdDisc::open(path).map(|d| Box::new(Image(Box::new(d))) as Box<dyn Disc>).map_err(|e| e.to_string()),
        _ => ::disc::image(path).map(|d| Box::new(Image(d)) as Box<dyn Disc>).map_err(|e| e.to_string()),
    }
}

// ---- ISO 9660 -----------------------------------------------------------------------------------------------

/// One entry of a directory, as the CD block's file system commands show it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    /// The FAD of the first sector (the LBA plus 150).
    pub fad: u32,
    pub size: u32,
    pub unit_size: u8,
    pub gap_size: u8,
    pub number: u8,
    pub directory: bool,
}

fn both32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// The entries of the directory at `lba` with `size` bytes, '.' and '..' included, in the order the disc has them.
pub fn read_directory(disc: &mut dyn Disc, lba: u32, size: u32) -> Vec<FileEntry> {
    let mut out = Vec::new();
    let mut remaining = size as usize;
    let mut sector = lba;
    while remaining > 0 {
        let Some(data) = user_data(disc, sector) else { break };
        let mut at = 0usize;
        while at < 2048 {
            let len = data[at] as usize;
            if len == 0 {
                break;
            }
            if at + len > 2048 || len < 34 {
                break;
            }
            let rec = &data[at..at + len];
            let name_len = rec[32] as usize;
            let raw_name = &rec[33..33 + name_len];
            let name = match raw_name {
                [0] => ".".to_string(),
                [1] => "..".to_string(),
                _ => {
                    let s: String = raw_name.iter().map(|&c| c as char).collect();
                    s.split(';').next().unwrap_or("").to_string()
                }
            };
            out.push(FileEntry {
                name,
                fad: both32(&rec[2..6]) + 150,
                size: both32(&rec[10..14]),
                unit_size: rec[26],
                gap_size: rec[27],
                number: 0,
                directory: rec[25] & 2 != 0,
            });
            at += len;
        }
        sector += 1;
        remaining = remaining.saturating_sub(2048);
    }
    out
}

/// The root directory's entries.
pub fn read_root(disc: &mut dyn Disc) -> Option<Vec<FileEntry>> {
    let pvd = user_data(disc, 16)?;
    if &pvd[1..6] != b"CD001" {
        return None;
    }
    let root = &pvd[156..156 + 34];
    Some(read_directory(disc, both32(&root[2..6]), both32(&root[10..14])))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sol-saturn-disc-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_cue_lays_data_then_audio_with_the_gaps_between() {
        let dir = scratch("cue");
        // 10 sectors of data, 2352 audio bytes * 20
        std::fs::write(dir.join("data.iso"), vec![0x11u8; 2048 * 10]).unwrap();
        let mut audio = vec![0u8; 2352 * 20];
        audio[0] = 0xaa;
        std::fs::write(dir.join("track2.bin"), &audio).unwrap();
        let cue = "FILE \"data.iso\" BINARY\n TRACK 01 MODE1/2048\n  INDEX 01 00:00:00\n  POSTGAP 00:00:05\nFILE \"track2.bin\" BINARY\n TRACK 02 AUDIO\n  PREGAP 00:00:03\n  INDEX 01 00:00:00\n";
        let mut d = CueDisc::parse(cue, &dir).unwrap();
        let t = d.tracks();
        assert_eq!((t[0].start, t[0].end), (0, 10));
        // 5 postgap + 3 pregap sectors of silence between
        assert_eq!((t[1].start, t[1].end), (18, 38));
        assert_eq!(d.end(), 38);
        let mut s = [0u8; SECTOR];
        assert!(d.read(3, &mut s));
        assert_eq!(s[15], 1, "mode 1");
        assert_eq!(s[16], 0x11);
        assert_eq!(&s[12..15], &[0x00, 0x02, 0x03], "MSF 00:02:03 for LBA 3 + 150");
        assert!(d.read(12, &mut s));
        assert!(s.iter().all(|&b| b == 0), "the gap is silent");
        assert!(d.read(18, &mut s));
        assert_eq!(s[0], 0xaa);
        assert!(!d.read(38, &mut s));
    }

    #[test]
    fn a_wav_track_skips_its_header() {
        let dir = scratch("wav");
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&[1, 0, 2, 0, 0x44, 0xac, 0, 0, 0x10, 0xb1, 2, 0, 4, 0, 16, 0]);
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(2352u32 * 2).to_le_bytes());
        let mut body = vec![0u8; 2352 * 2];
        body[0] = 0x7f;
        body[2352] = 0x55;
        wav.extend_from_slice(&body);
        std::fs::File::create(dir.join("t.wav")).unwrap().write_all(&wav).unwrap();
        let cue = "FILE \"t.wav\" WAVE\n TRACK 01 AUDIO\n  INDEX 01 00:00:00\n";
        let mut d = CueDisc::parse(cue, &dir).unwrap();
        let mut s = [0u8; SECTOR];
        assert!(d.read(1, &mut s));
        assert_eq!(s[0], 0x55);
        assert!(d.tracks()[0].audio);
    }

    /// A 20-sector image whose root directory (sector 18) holds A.BIN, 5000 bytes at sector 19.
    pub(crate) fn test_iso() -> Vec<u8> {
        let mut img = vec![0u8; 2048 * 24];
        let pvd = &mut img[16 * 2048..17 * 2048];
        pvd[0] = 1;
        pvd[1..6].copy_from_slice(b"CD001");
        let mut root = [0u8; 34];
        root[0] = 34;
        root[2..6].copy_from_slice(&18u32.to_le_bytes());
        root[10..14].copy_from_slice(&2048u32.to_le_bytes());
        root[25] = 2;
        root[32] = 1;
        pvd[156..190].copy_from_slice(&root);
        let d18 = &mut img[18 * 2048..19 * 2048];
        let mut at = 0;
        for (name, lba, size, flags) in [(&[0u8][..], 18u32, 2048u32, 2u8), (&[1u8][..], 18, 2048, 2), (b"A.BIN;1", 19, 5000, 0)] {
            let len = 33 + name.len() + (name.len() + 1) % 2;
            let rec = &mut d18[at..at + len];
            rec[0] = len as u8;
            rec[2..6].copy_from_slice(&lba.to_le_bytes());
            rec[10..14].copy_from_slice(&size.to_le_bytes());
            rec[25] = flags;
            rec[32] = name.len() as u8;
            rec[33..33 + name.len()].copy_from_slice(name);
            at += len;
        }
        for n in 19..22 {
            img[n * 2048] = n as u8;
        }
        img
    }

    #[test]
    fn iso_9660_directories_list_their_entries() {
        let mut disc = MemDisc::new(test_iso());
        let entries = read_root(&mut disc).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!((entries[0].name.as_str(), entries[0].directory), (".", true));
        assert_eq!(entries[1].name, "..");
        assert_eq!((entries[2].name.as_str(), entries[2].fad, entries[2].size), ("A.BIN", 19 + 150, 5000));
    }
}
