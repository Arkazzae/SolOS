//! A disc's image as a .cue sheet and its .bin files (Redump's: raw
//! 2352-byte sectors, a file a track or one for all), for the PlayStation,
//! with the LBAs and tracks a CHD of it has (shared/disc): the first track's
//! index 1 is LBA 0, each track starts at its own index 1, a pregap kept in
//! a file is that file's sectors before it. A multi-disc game's .m3u starts
//! at the first disc. Open the others only as the player asks for them.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const SECTOR: u64 = 2352;

pub struct CueDisc {
    /// The .bin files, each with the LBA of its first sector and how many it has.
    files: Vec<(File, u32, u32)>,
    tracks: Vec<psx::Track>,
    end: u32,
}

pub struct Playlist {
    path: PathBuf,
    entries: Vec<String>,
}

impl Playlist {
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut entries = Vec::new();
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("m3u")) {
            let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            for line in text.trim_start_matches('\u{feff}').lines().map(str::trim) {
                if !line.is_empty() && !line.starts_with('#') {
                    entries.push(line.trim_matches('"').to_owned());
                }
            }
            if entries.is_empty() {
                return Err(format!("{}: no disc in it", path.display()));
            }
        }
        Ok(Self { path: path.to_owned(), entries })
    }

    pub fn count(&self) -> usize {
        self.entries.len().max(1)
    }

    /// One-based, as on the discs and in the menu.
    pub fn disc(&self, n: usize) -> Result<PathBuf, String> {
        if self.entries.is_empty() && n == 1 {
            return Ok(self.path.clone());
        }
        let name = n.checked_sub(1).and_then(|i| self.entries.get(i)).ok_or_else(|| format!("no disc {n}"))?;
        cheevos::disc::listed_file(&self.path, name).ok_or_else(|| format!("disc {n}: cannot open {name}"))
    }
}

impl CueDisc {
    pub fn open(path: &Path) -> Result<CueDisc, String> {
        let fail = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        let text = std::fs::read_to_string(path).map_err(|e| fail(&e))?;
        let (mut files, mut tracks) = (Vec::new(), Vec::new());
        let (mut next, mut audio) = (0u32, false);
        for line in text.lines().map(str::trim) {
            let mut words = line.split_whitespace();
            match words.next().map(str::to_ascii_uppercase).as_deref() {
                Some("FILE") => {
                    // The name between quotes (it may have spaces), else the word after FILE.
                    let name = line.split('"').nth(1).or_else(|| line.split_whitespace().nth(1)).ok_or_else(|| fail(&"FILE without a name"))?;
                    let track = cheevos::disc::listed_file(path, name).ok_or_else(|| fail(&format!("cannot open {name}")))?;
                    let file = File::open(track).map_err(|e| fail(&format!("{name}: {e}")))?;
                    let sectors = (file.metadata().map_err(|e| fail(&e))?.len() / SECTOR) as u32;
                    files.push((file, next, sectors));
                    next += sectors;
                }
                Some("TRACK") => {
                    let kind = words.nth(1).unwrap_or("").to_ascii_uppercase();
                    if kind.ends_with("/2048") {
                        return Err(fail(&format!("{kind} tracks (2048 bytes a sector) are not read yet")));
                    }
                    audio = kind == "AUDIO";
                }
                Some("INDEX") if words.next() == Some("01") => {
                    let msf: Vec<u32> = words.next().unwrap_or("").split(':').filter_map(|n| n.parse().ok()).collect();
                    let [m, s, f] = msf[..] else { return Err(fail(&format!("bad INDEX: {line}"))) };
                    let (_, base, _) = files.last().ok_or_else(|| fail(&"INDEX before FILE"))?;
                    tracks.push(psx::Track { start: base + (m * 60 + s) * 75 + f, audio });
                }
                _ => {}
            }
        }
        if tracks.is_empty() {
            return Err(fail(&"no tracks"));
        }
        Ok(CueDisc { files, tracks, end: next })
    }
}

impl psx::Disc for CueDisc {
    fn read(&mut self, lba: u32, sector: &mut [u8; 2352]) -> bool {
        let Some((file, base, _)) = self.files.iter_mut().find(|(_, base, n)| (*base..*base + *n).contains(&lba)) else {
            sector.fill(0);
            return false;
        };
        let at = u64::from(lba - *base) * SECTOR;
        file.seek(SeekFrom::Start(at)).and_then(|_| file.read_exact(sector)).is_ok()
    }

    fn tracks(&self) -> Vec<psx::Track> {
        self.tracks.clone()
    }

    fn end(&self) -> u32 {
        self.end
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use psx::Disc;

    #[test]
    fn a_cue_with_a_data_and_an_audio_file() {
        let dir = std::env::temp_dir().join(format!("solhost-cue-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Ten data sectors, each its number in its first byte; five audio, two of them pregap.
        let data: Vec<u8> = (0..10u8).flat_map(|n| std::iter::once(n).chain(std::iter::repeat_n(0, 2351))).collect();
        std::fs::write(dir.join("Game (Track 1).bin"), data).unwrap();
        std::fs::write(dir.join("Game (Track 2).bin"), vec![7u8; 5 * 2352]).unwrap();
        let cue = "FILE \"Game (Track 1).bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n\
                   FILE \"Game (Track 2).bin\" BINARY\n  TRACK 02 AUDIO\n    INDEX 00 00:00:00\n    INDEX 01 00:00:02\n";
        std::fs::write(dir.join("Game.cue"), cue).unwrap();
        std::fs::write(dir.join("Game.m3u"), "\u{feff}# discs\r\n\"Game.cue\"\r\n\n# next\nDisc 2.chd\n../bad.chd\n").unwrap();
        let list = Playlist::open(&dir.join("Game.m3u")).unwrap();
        assert_eq!(list.count(), 3);
        assert!(list.disc(0).is_err() && list.disc(2).is_err() && list.disc(3).is_err() && list.disc(4).is_err());
        let mut disc = CueDisc::open(&list.disc(1).unwrap()).unwrap();
        let starts: Vec<(u32, bool)> = disc.tracks().iter().map(|t| (t.start, t.audio)).collect();
        assert_eq!(starts, [(0, false), (12, true)]);
        assert_eq!(disc.end(), 15);
        let mut sector = [0u8; 2352];
        assert!(disc.read(3, &mut sector));
        assert_eq!(sector[0], 3);
        assert!(disc.read(14, &mut sector));
        assert_eq!(sector[0], 7);
        assert!(!disc.read(15, &mut sector));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
