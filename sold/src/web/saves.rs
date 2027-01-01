//! A game's saves for the web page, as the game host lays them out (host/src/saves.rs,
//! docs/sold.md): <console>/<game>/ under the profile's saves (data::saves(), /data/users/ID/saves) with sram,
//! qr and state-<n>, the frames beside the last two (qr.ppm, state-<n>.ppm) and time, the seconds played. A save
//! deleted here goes from the cloud with the next sync (cloud.rs: on the card no more, in the cloud as last synced).

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, BufWriter, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::{Answer, PARTS, Request, attachment, cached, failed, named_game, q, send_file, unchanged};
use crate::data;
use crate::games::stem;

/// A save from the computer is at most this big: the largest a state of the active consoles is, with room.
const MOST: u64 = 256 << 20;

/// What a game has kept, for the page's table.
#[derive(Default)]
pub(super) struct Kept {
    pub qr: bool,
    pub sram: u64,
    pub states: u32,
    pub played: u64,
    /// Of its saves, how many are newer than the last sync with the cloud.
    pub waiting: u32,
}

/// When a file was written, in Unix time.
fn time_of(meta: &fs::Metadata) -> u64 {
    meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

fn is_state(name: &str) -> bool {
    name.strip_prefix("state-").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The file names (sram, qr, state-<n>) the page may touch, none with a way out of its folder.
fn is_slot(slot: &str) -> bool {
    slot == "sram" || slot == "qr" || is_state(slot)
}

/// What the cloud last synced for the profile (cloud.rs's record, cloud/synced beside its saves), and when: the
/// paths, and the record's time.
fn synced() -> (std::collections::HashSet<String>, u64) {
    synced_in(&data::user_dir())
}

fn synced_in(profile: &Path) -> (std::collections::HashSet<String>, u64) {
    let path = profile.join("cloud/synced");
    let text = fs::read_to_string(&path).unwrap_or_default();
    let paths = text.lines().filter_map(|l| l.split_once('\t')).map(|(_, p)| p.to_owned()).collect();
    (paths, fs::metadata(&path).as_ref().map_or(0, time_of))
}

/// All the saves on the card, by console and game: one read of each game's folder. With no cloud linked
/// nothing waits for it.
pub(super) fn all(cloud: bool) -> HashMap<(String, String), Kept> {
    let mut out = HashMap::new();
    let (known, at) = if cloud { synced() } else { Default::default() };
    let saves = data::saves();
    for sys in fs::read_dir(&saves).into_iter().flatten().flatten() {
        let Ok(console) = sys.file_name().into_string() else { continue };
        for game in fs::read_dir(sys.path()).into_iter().flatten().flatten() {
            let Ok(name) = game.file_name().into_string() else { continue };
            if name.starts_with('.') || data::shared_save(&console, &name) {
                continue;
            }
            let mut kept = Kept::default();
            for file in fs::read_dir(game.path()).into_iter().flatten().flatten() {
                let Ok(f) = file.file_name().into_string() else { continue };
                let Ok(meta) = file.metadata() else { continue };
                if f == "time" {
                    kept.played = fs::read_to_string(file.path()).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
                } else if is_slot(&f) {
                    match &f[..] {
                        "qr" => kept.qr = true,
                        "sram" => kept.sram = meta.len(),
                        _ => kept.states += 1,
                    }
                    if cloud && (time_of(&meta) > at || !known.contains(&format!("{console}/{name}/{f}"))) {
                        kept.waiting += 1;
                    }
                }
            }
            out.insert((console.clone(), name), kept);
        }
    }
    out
}

/// A game named in the request: its folder under the saves.
fn folder_of(req_dir: Option<&String>, req_file: Option<&String>) -> Result<PathBuf, (u16, String)> {
    let (_, sys, file) = named_game(req_dir, req_file).ok_or((400, "Nie ma takiej gry".to_owned()))?;
    if data::shared_save(sys, stem(file)) {
        return Err((400, "wspólna karta pamięci GameCube".into()));
    }
    Ok(data::saves().join(sys).join(stem(file)))
}

/// The time played as the frame beside a save says it ("# played 11520" in its header); 0 with no frame.
fn played_at(frame: &Path) -> u64 {
    let Ok(mut f) = fs::File::open(frame) else { return 0 };
    let mut head = [0; 64];
    let n = f.read(&mut head).unwrap_or(0);
    let text = String::from_utf8_lossy(&head[..n]);
    text.lines().find_map(|l| l.strip_prefix("# played ")?.trim().parse().ok()).unwrap_or(0)
}

/// A game's saves: {"qr":{...},"sram":{...},"states":[...]}, each with its size, whether it waits for the
/// cloud, and for those with one the time played at its frame.
pub(super) fn list(req: &Request) -> Answer {
    let dir = folder_of(req.query.get("dir"), req.query.get("file"))?;
    let cloud = crate::cloud::Config::load().ok().flatten().is_some();
    let (known, at) = if cloud { synced() } else { Default::default() };
    // The game's own path in the cloud's record: console/game/file.
    let rel = dir.strip_prefix(data::saves()).unwrap_or(&dir).to_string_lossy().into_owned();
    let item = |slot: &str| -> Option<String> {
        let meta = fs::metadata(dir.join(slot)).ok()?;
        let wait = cloud && (time_of(&meta) > at || !known.contains(&format!("{rel}/{slot}")));
        let frame = dir.join(format!("{slot}.ppm"));
        Some(format!(
            "{{\"slot\":{},\"size\":{},\"wait\":{wait},\"frame\":{},\"played\":{},\"time\":{}}}",
            q(slot),
            meta.len(),
            frame.is_file(),
            played_at(&frame),
            time_of(&meta)
        ))
    };
    let mut numbers: Vec<u32> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_prefix("state-")?.parse().ok())
        .collect();
    numbers.sort_unstable_by(|a, b| b.cmp(a));
    let states: Vec<String> = numbers.iter().filter_map(|n| item(&format!("state-{n}"))).collect();
    let or_null = |s: Option<String>| s.unwrap_or("null".into());
    Ok(format!("{{\"qr\":{},\"sram\":{},\"states\":[{}]}}", or_null(item("qr")), or_null(item("sram")), states.join(",")))
}

/// A PPM's size and where its pixels start, comments in its header skipped.
fn ppm_head(bytes: &[u8]) -> Option<(usize, usize, usize)> {
    if !bytes.starts_with(b"P6") {
        return None;
    }
    let (mut at, mut numbers) = (2, Vec::new());
    while numbers.len() < 3 {
        while bytes.get(at)?.is_ascii_whitespace() {
            at += 1;
        }
        if bytes[at] == b'#' {
            while *bytes.get(at)? != b'\n' {
                at += 1;
            }
            continue;
        }
        let start = at;
        while bytes.get(at)?.is_ascii_digit() {
            at += 1;
        }
        numbers.push(std::str::from_utf8(&bytes[start..at]).ok()?.parse::<usize>().ok()?);
    }
    Some((numbers[0], numbers[1], at + 1))
}

/// A frame the way a browser can show it: an uncompressed BMP (browsers do not read PPM), top row first.
fn bmp(ppm: &[u8]) -> Option<Vec<u8>> {
    let (w, h, at) = ppm_head(ppm)?;
    // The sizes are the file's to say: none is nothing to show, and a huge one overflows (or panics in chunks_exact).
    if w == 0 || h == 0 {
        return None;
    }
    let line = w.checked_mul(3)?;
    let row = line.checked_add(3)? / 4 * 4;
    let total = row.checked_mul(h)?.checked_add(54)?;
    let pixels = ppm.get(at..at.checked_add(line.checked_mul(h)?)?)?;
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    // Negative: rows from the top.
    out.extend_from_slice(&(-(h as i32)).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&[0; 24]);
    for scan in pixels.chunks_exact(line) {
        out.extend(scan.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0]]));
        out.resize(out.len() + row - line, 0);
    }
    Some(out)
}

/// A save's frame as a picture.
pub(super) fn frame(req: &Request, stream: &mut TcpStream) -> io::Result<()> {
    let Ok(dir) = folder_of(req.query.get("dir"), req.query.get("file")) else { return failed(stream, 400, "Nie ma takiej gry") };
    let Some(slot) = req.query.get("slot").filter(|s| is_slot(s)) else { return failed(stream, 400, "Nie ma takiego zapisu") };
    let path = dir.join(format!("{slot}.ppm"));
    let Ok(meta) = fs::metadata(&path) else { return failed(stream, 404, "Brak klatki") };
    let tag = format!("{:x}-{:x}", meta.len(), time_of(&meta));
    if unchanged(req, &tag) {
        return cached(stream, req, "image/bmp", b"", &tag);
    }
    match fs::read(&path).ok().and_then(|ppm| bmp(&ppm)) {
        Some(bmp) => cached(stream, req, "image/bmp", &bmp, &tag),
        None => failed(stream, 404, "Brak klatki"),
    }
}

/// A save to the computer: one file, or all of the game's as a .tar.
pub(super) fn get(req: &Request, stream: &mut TcpStream) -> io::Result<()> {
    let Ok(dir) = folder_of(req.query.get("dir"), req.query.get("file")) else { return failed(stream, 400, "Nie ma takiej gry") };
    let slot = req.query.get("slot").map_or("", String::as_str);
    let game = dir.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
    if slot == "all" {
        let name = format!("{game}.tar");
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/x-tar\r\n{}Cache-Control: no-store\r\nConnection: close\r\n\r\n",
            attachment(&name)
        );
        stream.write_all(head.as_bytes())?;
        let mut tar = tar::Builder::new(BufWriter::new(stream));
        tar.follow_symlinks(false);
        tar.append_dir_all(&game, &dir)?;
        return tar.into_inner()?.flush();
    }
    if !is_slot(slot) || !dir.join(slot).is_file() {
        return failed(stream, 404, "Nie ma takiego zapisu");
    }
    let name = match slot {
        "sram" if dc_game(&dir) => format!("{game}.vmu"),
        "sram" if dir.parent().is_some_and(|p| p.ends_with("ps2")) => format!("{game}.ps2"),
        _ => format!("{game} ({slot})"),
    };
    send_file(stream, &dir.join(slot), &name)
}

/// A save's slot from a file's name: its own name, or a cartridge's save under another emulator's name.
fn slot_of(name: &str) -> Option<String> {
    if is_slot(name) {
        return Some(name.to_owned());
    }
    let lower = name.to_lowercase();
    ([".srm", ".sav"].iter().any(|e| lower.ends_with(e))).then(|| "sram".to_owned())
}

fn dc_game(dir: &Path) -> bool {
    dir.parent().is_some_and(|p| p.ends_with("dc"))
}

/// Dreamcast has ordinary save states and one complete per-game VMU in sram.
fn dc_slot(slot: Option<&str>, name: &str, length: u64) -> Result<String, (u16, String)> {
    let vmu = name == "sram" || name.to_ascii_lowercase().ends_with(".vmu");
    let target = slot.unwrap_or(if vmu { "sram" } else { name });
    if target == "sram" && (vmu || name.is_empty()) && length == 128 * 1024 {
        return Ok("sram".into());
    }
    if !vmu && (target == "qr" || is_state(target)) {
        return Ok(target.into());
    }
    Err((415, "Wgraj obraz karty VMU (.vmu) o rozmiarze 131 072 bajtów, stan gry lub Quick Resume.".into()))
}

fn ps2_slot(slot: Option<&str>, name: &str, length: u64) -> Result<String, (u16, String)> {
    let card = name.to_ascii_lowercase().ends_with(".ps2");
    let target = slot.map(String::from).or_else(|| if card { Some("sram".into()) } else { slot_of(name) });
    match target.as_deref() {
        Some("sram") if length == 16384 * 528 => Ok("sram".into()),
        Some(s) if !card && (s == "qr" || is_state(s)) => Ok(s.into()),
        _ => Err((415, "Wgraj obraz karty PS2 (.ps2) o rozmiarze 8 650 752 bajtów, stan gry lub Quick Resume.".into())),
    }
}

/// A save from the computer into its slot: named by the page (Zastąp), or by the file's name (Wgraj zapis).
/// Written whole or not at all, as the game host writes them.
pub(super) fn put(req: &Request, stream: &mut TcpStream) -> Answer {
    let dir = folder_of(req.query.get("dir"), req.query.get("file"))?;
    let length = req.header("content-length").and_then(|l| l.parse::<u64>().ok()).ok_or((411, "Brak długości pliku".to_owned()))?;
    let name = req.query.get("name").map_or("", String::as_str);
    let slot = match req.query.get("slot").filter(|s| !s.is_empty()) {
        slot if dir.parent().is_some_and(|p| p.ends_with("ps2")) => ps2_slot(slot.map(String::as_str), name, length)?,
        slot if dc_game(&dir) => dc_slot(slot.map(String::as_str), name, length)?,
        Some(slot) if is_slot(slot) => slot.clone(),
        Some(_) => return Err((400, "Nie ma takiego zapisu".into())),
        None => {
            slot_of(name).ok_or((415, "Konsola nie wie, czym jest ten plik: zapis to sram, qr, state-1 albo .sav lub .srm".to_owned()))?
        }
    };
    if slot == "sram" && dir.parent().is_some_and(|p| p.ends_with("psp")) {
        return Err((415, "PSP używa karty Memory Stick.".into()));
    }
    if slot == "sram" && dir.parent().is_some_and(|p| p.ends_with("gamecube")) {
        return Err((415, "GameCube zapisuje gry na wspólnej karcie pamięci.".into()));
    }
    if length > MOST {
        return Err((413, "Ten plik jest za duży, żeby był zapisem".into()));
    }
    fs::create_dir_all(&dir).map_err(|e| (500, e.to_string()))?;
    let (part, mut out) = PARTS.begin(&dir).map_err(|e| (500, e.to_string()))?;
    let written = io::copy(&mut req.body(stream, length), &mut out).and_then(|_| out.sync_all()).and_then(|_| data::rename(&part.path, &dir.join(&slot)));
    if let Err(e) = written {
        let _ = fs::remove_file(&part.path);
        return Err((500, format!("Nie zapisano: {e}")));
    }
    // The frame was of the save it replaced.
    let _ = fs::remove_file(dir.join(format!("{slot}.ppm")));
    Ok(format!("{{\"slot\":{}}}", q(&slot)))
}

/// A save off the console, with its frame; slot all: the game's folder.
pub(super) fn delete(form: &BTreeMap<String, String>) -> Answer {
    let dir = folder_of(form.get("dir"), form.get("file"))?;
    remove(&dir, form.get("slot").map_or("", String::as_str))?;
    Ok("{}".into())
}

/// A slot of a game's saves folder, or all of it.
pub(super) fn remove(dir: &Path, slot: &str) -> Result<(), (u16, String)> {
    let gone = |e: io::Error| (500, format!("Nie usunięto: {e}"));
    if slot == "all" {
        return match fs::remove_dir_all(dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(gone(e)),
            _ => Ok(()),
        };
    }
    if !is_slot(slot) {
        return Err((400, "Nie ma takiego zapisu".into()));
    }
    fs::remove_file(dir.join(slot)).map_err(gone)?;
    let _ = fs::remove_file(dir.join(format!("{slot}.ppm")));
    // The last save gone, a folder holding nothing else goes too.
    let _ = fs::remove_dir(dir);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ps2_requires_a_complete_card_and_keeps_states_separate() {
        assert_eq!(ps2_slot(None, "Game.PS2", 8650752).unwrap(), "sram");
        assert_eq!(ps2_slot(None, "state-2", 2048).unwrap(), "state-2");
        assert!(ps2_slot(Some("sram"), "Game.ps2", 8650751).is_err());
        assert!(ps2_slot(Some("qr"), "Game.ps2", 8650752).is_err());
    }

    #[test]
    fn per_game_slots_never_target_shared_psp_storage() {
        assert!(folder_of(Some(&"psp".into()), Some(&"Game.iso".into())).unwrap().ends_with("psp/Game"));
        for name in ["memory-stick.iso", "console-key.iso"] {
            assert!(folder_of(Some(&"psp".into()), Some(&name.into())).is_err());
        }
    }

    #[test]
    fn a_frame_becomes_a_picture_a_browser_can_show() {
        let ppm = b"P6\n# played 120\n2 1\n255\n\xff\x00\x00\x00\xff\x00";
        assert_eq!(ppm_head(ppm), Some((2, 1, 24)));
        let bmp = bmp(ppm).unwrap();
        assert_eq!(&bmp[..2], b"BM");
        assert_eq!(bmp.len(), 54 + 8);
        // Red, then green, as blue-green-red, the row padded to four bytes.
        assert_eq!(&bmp[54..], &[0, 0, 0xff, 0, 0xff, 0, 0, 0]);
        // Rows from the top: a negative height.
        assert_eq!(i32::from_le_bytes(bmp[22..26].try_into().unwrap()), -1);
        assert!(super::bmp(b"P5\n1 1\n255\n\0").is_none());
        assert!(super::bmp(b"P6\n2 2\n255\n\0").is_none(), "too few pixels");
    }

    /// A frame is only a file: a size of nothing or of more than a number holds is no picture, and no panic.
    #[test]
    fn a_frame_with_no_size_or_an_impossible_one_is_no_picture() {
        for head in ["0 5", "5 0", "0 0", "99999999999999999999 1", "1 99999999999999999999"] {
            assert!(bmp(format!("P6\n{head}\n255\n\0\0\0").as_bytes()).is_none(), "{head}");
        }
        let half = usize::MAX / 2;
        for head in [format!("{half} 1"), format!("1 {half}"), format!("{half} {half}"), format!("{} 2", usize::MAX / 3 + 1)] {
            assert!(bmp(format!("P6\n{head}\n255\n\0\0\0").as_bytes()).is_none(), "{head}");
        }
        assert!(bmp(b"P6\n1 1\n255\n\x01\x02\x03").is_some());
    }

    #[test]
    fn dreamcast_keeps_the_vmu_and_resume_slots_separate() {
        let dir = folder_of(Some(&"Dreamcast".into()), Some(&"Demo.chd".into())).unwrap();
        assert!(dc_game(&dir) && dir.ends_with("dc/Demo"));
        assert_eq!(dc_slot(None, "Demo.VMU", 131072).unwrap(), "sram");
        assert_eq!(dc_slot(Some("sram"), "sram", 131072).unwrap(), "sram");
        assert!(dc_slot(None, "Demo.vmu", 131071).is_err());
        assert!(dc_slot(Some("sram"), "Demo.vmu", 131073).is_err());
        for slot in ["qr", "state-1"] {
            assert_eq!(dc_slot(None, slot, 123).unwrap(), slot);
            assert_eq!(dc_slot(Some(slot), &format!("Demo ({slot})"), 123).unwrap(), slot);
            assert!(dc_slot(Some(slot), "Demo.vmu", 131072).is_err());
        }
        assert!(dc_slot(None, "../state-1", 123).is_err());
    }

    #[test]
    fn gamecube_slots_cannot_address_the_shared_card() {
        assert!(folder_of(Some(&"GC".into()), Some(&"card-a.raw.iso".into())).is_err());
        assert!(folder_of(Some(&"ngc".into()), Some(&"Game.rvz".into())).unwrap().ends_with("gamecube/Game"));
    }

    #[test]
    fn slots_have_no_way_out_of_their_folder() {
        for good in ["sram", "qr", "state-1", "state-256"] {
            assert!(is_slot(good), "{good}");
        }
        for bad in ["", "state-", "state-x", "../sram", "qr.ppm", "time", "sram/../qr"] {
            assert!(!is_slot(bad), "{bad}");
        }
        assert_eq!(slot_of("state-3").as_deref(), Some("state-3"));
        assert_eq!(slot_of("Metroid.SRM").as_deref(), Some("sram"));
        assert_eq!(slot_of("notes.txt"), None);
    }

    #[test]
    fn a_save_goes_with_its_frame() {
        let dir = data::scratch("web-saves-remove");
        for f in ["qr", "qr.ppm", "state-1", "state-1.ppm", "sram", "time"] {
            fs::write(dir.join(f), b"x").unwrap();
        }
        remove(&dir, "state-1").unwrap();
        assert!(!dir.join("state-1").exists() && !dir.join("state-1.ppm").exists());
        assert!(dir.join("qr").exists() && dir.join("qr.ppm").exists());
        assert_eq!(remove(&dir, "time").unwrap_err().0, 400);
        remove(&dir, "all").unwrap();
        assert!(!dir.exists());
    }

    /// What the cloud last synced is a profile's record: another profile's paths are not this one's to wait for.
    #[test]
    fn the_synced_record_is_the_profiles() {
        let top = data::scratch("web-saves-synced");
        let (first, second) = (top.join("users/1"), top.join("users/2"));
        data::replace(&first.join("cloud/synced"), b"abc\tsnes/Mario/sram\n").unwrap();
        data::replace(&second.join("cloud/synced"), b"def\tgba/Golden Sun/sram\n").unwrap();
        let (paths, at) = synced_in(&first);
        assert_eq!(paths.into_iter().collect::<Vec<_>>(), ["snes/Mario/sram"]);
        assert!(at > 0);
        let (paths, _) = synced_in(&second);
        assert_eq!(paths.into_iter().collect::<Vec<_>>(), ["gba/Golden Sun/sram"]);
        assert_eq!(synced_in(&top.join("users/3")), (Default::default(), 0), "a profile that never synced has no record");
        fs::remove_dir_all(top).unwrap();
    }
}
