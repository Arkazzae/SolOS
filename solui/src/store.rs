//! The settings on the card (/data/settings, docs/ui.md): a key=value a
//! line, by the rows' ids and their choices' ids, so the file outlives a new
//! language or a new order of a list. What the file lacks, or holds but means
//! nothing, stays as it was. Also whether the saves' cloud is linked, from
//! /data/cloud/config, which sold writes.
//!
//! The favourites (Galeria Sław) are one person's, in the current profile's directory
//! (/data/users/<id>/favourites, docs/ui.md), a game a line, console and file name apart by a
//! tab, read once the card's games are (load_favourites), so titles that change with a new rule
//! still match. Another profile's are read when the console switches to it (switch_user).
//!
//! Only the console's own run keeps them: the comparisons with the mockup
//! and the window on a PC never read or write the card.
//!
//! The settings' file may come from another build (an A/B rollback runs the older system on the same
//! /data): what this one makes nothing of stays in the file as it was, until the setting is changed here.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::model::{Kind, State, settings};

/// The row whose value is the picture's size (State::cal), not an index.
const EDGES: &str = "video.edges";

/// What the edges calibration allows (screen-cal), in percent.
const EDGES_RANGE: std::ops::RangeInclusive<f32> = 84.0..=100.0;

/// The settings' file under a data directory, and what it last held; the
/// favourites' too, once read.
pub struct Store {
    path: PathBuf,
    kept: String,
    /// The lines of the file this build makes nothing of.
    foreign: Vec<Foreign>,
    favs: PathBuf,
    favs_kept: Option<String>,
}

/// A line of the settings' file this build makes nothing of: a key it does not know, or a value of
/// one it does know that it does not, as a newer build wrote them. It is written back as it was
/// unless its setting is changed here. `shown` is the line this build writes for that key when it
/// has read the file.
struct Foreign {
    key: String,
    line: String,
    shown: Option<String>,
}

impl Store {
    /// The other display owner may have changed hardware settings while this process waited.
    /// Adopt its file and baseline before the next local write, without writing stale values back.
    pub fn reload(&mut self, s: &mut State) -> io::Result<bool> {
        let text = match fs::read(&self.path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        let before = serialize(s);
        self.foreign = read(&text, s);
        let plain = serialize(s);
        self.kept = with_foreign(&mut self.foreign, plain.clone());
        Ok(before != plain)
    }

    /// Reads the settings under dir (the console's /data) into the state,
    /// and whether the cloud is linked; a missing file leaves the defaults.
    pub fn open(dir: &Path, s: &mut State) -> Store {
        let path = dir.join("settings");
        let mut foreign = Vec::new();
        // One byte that is not UTF-8 must not make the whole file count for nothing: the next change
        // would write the defaults over it.
        match fs::read(&path) {
            Ok(bytes) => foreign = read(&String::from_utf8_lossy(&bytes), s),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => eprintln!("solui: {}: {e}", path.display()),
        }
        s.cloud = fs::read_to_string(dir.join("cloud/config")).ok().filter(|c| linked(c)).map(|_| "Cloudflare".into());
        let kept = with_foreign(&mut foreign, serialize(s));
        let favs = crate::users::dir(dir, crate::users::current(dir)).join("favourites");
        Store { path, kept, foreign, favs, favs_kept: None }
    }

    /// Writes the settings, and the favourites once read, when they are not
    /// what their files hold.
    pub fn keep(&mut self, s: &State) {
        let now = with_foreign(&mut self.foreign, serialize(s));
        if now != self.kept {
            match write_atomic(&self.path, now.as_bytes()) {
                Ok(()) => self.kept = now,
                Err(e) => eprintln!("solui: {}: {e}", self.path.display()),
            }
        }
        if let Some(kept) = &self.favs_kept {
            let now = favourites(s);
            if now != *kept {
                match write_atomic(&self.favs, now.as_bytes()) {
                    Ok(()) => self.favs_kept = Some(now),
                    Err(e) => eprintln!("solui: {}: {e}", self.favs.display()),
                }
            }
        }
    }

    /// The console goes on to another profile: the favourites of the one it leaves are written as
    /// they are, and those of the new one read in their place if the old ones were read.
    pub fn switch_user(&mut self, data: &Path, id: u32, s: &mut State) {
        self.keep(s);
        self.favs = crate::users::dir(data, id).join("favourites");
        if self.favs_kept.take().is_some() {
            self.load_favourites(s);
        }
    }

    /// The favourites among the card's games, as their file holds them;
    /// from now on they are kept too.
    pub fn load_favourites(&mut self, s: &mut State) {
        let text = fs::read_to_string(&self.favs).unwrap_or_default();
        (s.favs, s.favs_parked) = (Vec::new(), Vec::new());
        let catalog = crate::model::catalog();
        for (sys, name) in text.lines().filter_map(|l| l.split_once('\t')) {
            let found = catalog.systems.iter().filter(|(id, _)| *id == sys).flat_map(|(id, games)| {
                games.iter().filter(|g| g.name == name).map(move |g| (*id, g.title))
            });
            let before = s.favs.len();
            s.favs.extend(found);
            // A line whose game is not on the card now is not ours to drop.
            if s.favs.len() == before {
                s.favs_parked.push((sys.to_owned(), name.to_owned()));
            }
        }
        self.favs_kept = Some(favourites(s));
    }
}

/// The favourites' file: console and file name, by the catalog's games, and those parked for want
/// of theirs.
fn favourites(s: &State) -> String {
    let mut lines: Vec<String> = s
        .favs
        .iter()
        .filter_map(|&(sys, title)| crate::model::game(sys, title).map(|g| format!("{sys}\t{}\n", g.name)))
        .chain(s.favs_parked.iter().map(|(sys, name)| format!("{sys}\t{name}\n")))
        .collect();
    lines.sort();
    lines.dedup();
    lines.concat()
}

/// The cloud's config has an address.
fn linked(config: &str) -> bool {
    config.lines().any(|l| l.trim().strip_prefix("url=").is_some_and(|url| !url.trim().is_empty()))
}

/// Applies the file's text over the state's values.
pub fn parse(text: &str, s: &mut State) {
    read(text, s);
}

/// Applies the file's text over the state's values, and gives back the lines it makes nothing of.
fn read(text: &str, s: &mut State) -> Vec<Foreign> {
    let (mut applied, mut left) = (Vec::new(), Vec::new());
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if apply(key, value, s) {
            applied.push(key);
        } else {
            left.push((key, line));
        }
    }
    // A key some line of the file did set is not a newer build's: the lines after it that mean nothing
    // are mistakes.
    let plain = serialize(s);
    let shown = |key: &str| plain.lines().find(|l| l.split_once('=').is_some_and(|(k, _)| k == key));
    left.into_iter()
        .filter(|(key, _)| !applied.contains(key))
        .map(|(key, line)| Foreign { key: key.to_owned(), line: line.to_owned(), shown: shown(key).map(String::from) })
        .collect()
}

/// Sets what a line says, if it says something this build has.
fn apply(key: &str, value: &str, s: &mut State) -> bool {
    // Skalowanie's uneven fill and its whole height (smooth) went: Auto is the whole height.
    let value = if key == "video.scaling" && matches!(value, "fill" | "smooth") { "pixel" } else { value };
    if key == EDGES {
        // A handheld has no TV to calibrate for: its file does not keep the line.
        if s.handheld {
            return true;
        }
        return match value.parse::<f32>() {
            Ok(cal) if EDGES_RANGE.contains(&cal) => {
                s.cal = cal;
                s.cal_draft = cal;
                true
            }
            _ => false,
        };
    }
    let mut set = false;
    for (c, cat) in settings(s).iter().enumerate() {
        for (o, opt) in cat.opts.iter().enumerate().filter(|(_, opt)| opt.id == key) {
            let index = match opt.kind {
                Kind::Choice(vals, _) => vals.iter().position(|&(id, _)| id == value),
                Kind::Toggle(_) => ["off", "on"].iter().position(|&v| v == value),
                Kind::Info | Kind::Action => None,
            };
            if let Some(index) = index {
                s.values[c][o] = index;
                set = true;
            }
        }
    }
    set
}

/// The file's text for the state, with the lines this build makes nothing of put back as they were:
/// a key it does not know after the rest, a value it does not know in its key's place. A setting
/// changed here since the file was read is written as changed, and its old line forgotten.
fn with_foreign(foreign: &mut Vec<Foreign>, text: String) -> String {
    if foreign.is_empty() {
        return text;
    }
    let mut lines: Vec<String> = text.lines().map(String::from).collect();
    let mut later = Vec::new();
    foreign.retain(|f| {
        let at = lines.iter().position(|l| l.split_once('=').is_some_and(|(k, _)| k == f.key));
        match at {
            Some(i) if f.shown.as_deref() == Some(lines[i].as_str()) => {
                lines[i] = f.line.clone();
                true
            }
            Some(_) => false,
            None => {
                later.push(f.line.clone());
                true
            }
        }
    });
    lines.extend(later);
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// The whole file for the state: every choice, switch and the edges.
pub fn serialize(s: &State) -> String {
    let mut out = String::from("# Sol OS settings (docs/ui.md)\n");
    for (c, cat) in settings(s).iter().enumerate() {
        for (o, opt) in cat.opts.iter().enumerate() {
            let value = s.values[c][o];
            let text = match opt.kind {
                _ if opt.id == EDGES => format!("{}", s.cal),
                Kind::Choice(vals, _) => vals[value.min(vals.len() - 1)].0.to_owned(),
                Kind::Toggle(_) => if value == 1 { "on" } else { "off" }.to_owned(),
                Kind::Info | Kind::Action => continue,
            };
            out += &format!("{}={text}\n", opt.id);
        }
    }
    out
}

/// Replaces a file so that a power cut leaves the old one or the new, never
/// half of it: a temporary file beside it, flushed, renamed over it, and the
/// directory flushed for the rename.
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path.file_name().ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let (temporary, mut file) = loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let temporary = dir.join(format!(".{}.{}.{n}.tmp", name.to_string_lossy(), std::process::id()));
        match fs::OpenOptions::new().write(true).create_new(true).open(&temporary) {
            Ok(file) => break (temporary, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let written = (|| {
        file.write_all(data)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written?;
    File::open(dir)?.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::model::SETTINGS;

    #[test]
    fn concurrent_atomic_writes_keep_each_replacement_whole() {
        let dir = std::env::temp_dir().join(format!("solui-store-concurrent-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings");
        let start = std::sync::Arc::new(std::sync::Barrier::new(8));
        std::thread::scope(|scope| {
            let writers: Vec<_> = (1..=8).map(|byte| {
                let start = start.clone();
                let path = &path;
                scope.spawn(move || {
                    start.wait();
                    write_atomic(path, &vec![byte; 65536])
                })
            }).collect();
            for writer in writers { writer.join().unwrap().unwrap(); }
        });
        let bytes = fs::read(path).unwrap();
        assert_eq!(bytes.len(), 65536);
        assert!((1..=8).contains(&bytes[0]));
        assert!(bytes.iter().all(|&byte| byte == bytes[0]), "the replacements were mixed");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    fn index(id: &str) -> (usize, usize) {
        SETTINGS
            .iter()
            .enumerate()
            .find_map(|(c, cat)| cat.opts.iter().position(|o| o.id == id).map(|o| (c, o)))
            .unwrap_or_else(|| panic!("no setting {id}"))
    }

    #[test]
    fn ids_are_unique() {
        let ids: Vec<&str> = SETTINGS.iter().flat_map(|c| c.opts.iter().map(|o| o.id)).collect();
        let mut sorted = ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), ids.len());
    }

    #[test]
    fn a_state_comes_back_as_it_was_written() {
        let mut s = State::daily();
        let (c, o) = index("video.scaling");
        s.values[c][o] = 6;
        let (c, o) = index("video.aspect");
        s.values[c][o] = 3;
        let (c, o) = index("pad.rumble");
        s.values[c][o] = 0;
        let (c, o) = index("system.sleep");
        s.values[c][o] = 3;
        s.cal = 97.5;
        let text = serialize(&s);
        assert!(text.contains("video.scaling=6x\n"));
        assert!(text.contains("video.aspect=panorama\n"));
        assert!(text.contains("video.edges=97.5\n"));
        assert!(text.contains("pad.rumble=off\n"));
        assert!(text.contains("system.sleep=never\n"));
        let mut back = State::daily();
        parse(&text, &mut back);
        assert_eq!(back.values, s.values);
        assert_eq!(back.cal, 97.5);
        assert_eq!(serialize(&back), text);
    }

    #[test]
    fn the_defaults_are_written_by_their_ids() {
        let text = serialize(&State::daily());
        assert!(text.contains("video.edges=100\n"));
        assert!(text.contains("saves.upload=after-game\n"));
        assert!(text.contains("system.sleep=30m\n"));
        assert!(!text.contains("saves.cloud"), "an action row has nothing to keep");
    }

    /// Skalowanie's uneven fill and its whole height (smooth), gone, come back as Auto, the
    /// whole height.
    #[test]
    fn the_old_fill_is_the_whole_height() {
        let mut s = State::daily();
        parse("video.scaling=whole\n", &mut s);
        assert_eq!(s.picture(), ("whole", "console", "black"));
        parse("video.scaling=fill\n", &mut s);
        assert_eq!(s.picture(), ("pixel", "console", "black"));
        parse("video.scaling=whole\nvideo.scaling=smooth\n", &mut s);
        assert_eq!(s.picture(), ("pixel", "console", "black"));
        parse("video.scaling=3x\nvideo.aspect=stretch\nvideo.background=blur\n", &mut s);
        assert_eq!(s.picture(), ("3x", "stretch", "blur"));
    }

    #[test]
    fn what_means_nothing_leaves_the_defaults() {
        let mut s = State::daily();
        let garbage = "video.scaling=bogus\nnonsense\n=x\nvideo.edges=12\nvideo.edges=abc\npad.rumble=maybe\n\
                       saves.cloud=on\nunknown.key=on\n# ra.mode=hardcore\n\u{0}\u{1}=\u{2}";
        parse(garbage, &mut s);
        assert_eq!(s.values, State::daily().values);
        assert_eq!(s.cal, 100.0);
        parse("  ra.mode = hardcore  \r\nvideo.edges=90", &mut s);
        let (c, o) = index("ra.mode");
        assert_eq!(s.values[c][o], 1);
        assert_eq!(s.cal, 90.0);
    }

    #[test]
    fn the_store_writes_only_what_changed_and_reads_it_back() {
        let dir = std::env::temp_dir().join(format!("solui-store-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("cloud")).unwrap();
        let mut s = State::daily();
        let mut store = Store::open(&dir, &mut s);
        assert_eq!(s.cloud, None, "no config: no cloud");
        store.keep(&s);
        assert!(!dir.join("settings").exists(), "nothing changed, nothing written");
        let (c, o) = index("video.resolution");
        s.values[c][o] = 1;
        store.keep(&s);
        assert!(fs::read_to_string(dir.join("settings")).unwrap().contains("video.resolution=720p\n"));
        fs::write(dir.join("cloud/config"), "url=https://sol-cloud.konto.workers.dev\ntoken=x\n").unwrap();
        let mut again = State::daily();
        Store::open(&dir, &mut again);
        assert_eq!(again.values[c][o], 1);
        assert_eq!(again.cloud.as_deref(), Some("Cloudflare"));
        fs::write(dir.join("cloud/config"), "url=\n").unwrap();
        Store::open(&dir, &mut again);
        assert_eq!(again.cloud, None);
        let temporary = |e: &fs::DirEntry| e.file_name().to_string_lossy().ends_with(".tmp");
        assert!(!fs::read_dir(&dir).unwrap().flatten().any(|e| temporary(&e)), "no temporary file left behind");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The older system of an A/B rollback reads a file the newer one wrote: a key it does not know,
    /// and a value of a key it does know that it does not, stay in the file through a change it
    /// makes, and go when the setting is changed here.
    #[test]
    fn what_a_newer_build_wrote_stays_in_the_file() {
        let dir = std::env::temp_dir().join(format!("solui-store-newer-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file = "# Sol OS settings\nsound.eq=warm\nvideo.shader=crt-royale\nsystem.sleep=1h\nsound.eq=bright\n\
                    video.resolution=720p\nvideo.resolution=8k\n";
        fs::write(dir.join("settings"), file).unwrap();
        let mut s = State::daily();
        let mut store = Store::open(&dir, &mut s);
        let (sleep, resolution) = (index("system.sleep"), index("video.resolution"));
        assert_eq!((s.values[sleep.0][sleep.1], s.values[resolution.0][resolution.1]), (2, 1));
        store.keep(&s);
        assert_eq!(fs::read_to_string(dir.join("settings")).unwrap(), file, "nothing changed, nothing written");

        s.values[sleep.0][sleep.1] = 0;
        store.keep(&s);
        let lines: Vec<String> = fs::read_to_string(dir.join("settings")).unwrap().lines().map(String::from).collect();
        assert!(lines.contains(&"system.sleep=15m".to_owned()), "the change is written");
        assert!(lines.contains(&"video.shader=crt-royale".to_owned()), "a value this build has no name for");
        let eq: Vec<&String> = lines.iter().filter(|l| l.starts_with("sound.eq=")).collect();
        assert_eq!(eq, ["sound.eq=warm", "sound.eq=bright"], "a key it has no row for, as it was, in order");
        assert!(lines.contains(&"video.resolution=720p".to_owned()), "a mistake after a good line is dropped");
        assert!(!lines.iter().any(|l| l.contains("8k")));

        // The setting changed here, and changed back to what this build shows for the unknown value:
        // the newer build's value does not come back over it.
        let shader = index("video.shader");
        s.values[shader.0][shader.1] = 2;
        store.keep(&s);
        assert!(fs::read_to_string(dir.join("settings")).unwrap().contains("video.shader=crt\n"));
        s.values[shader.0][shader.1] = 0;
        store.keep(&s);
        let text = fs::read_to_string(dir.join("settings")).unwrap();
        assert!(text.contains("video.shader=clean\n") && !text.contains("crt-royale"));
        assert!(text.contains("sound.eq=warm\n"), "the others stay");

        // The other display owner's file is adopted the same way.
        fs::write(dir.join("settings"), "video.shader=lcd\nui.theme=dusk\n").unwrap();
        store.reload(&mut s).unwrap();
        assert_eq!(s.values[shader.0][shader.1], 3);
        s.values[sleep.0][sleep.1] = 1;
        store.keep(&s);
        let text = fs::read_to_string(dir.join("settings")).unwrap();
        assert!(text.contains("ui.theme=dusk\n") && !text.contains("sound.eq") && text.contains("video.shader=lcd\n"));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// One byte that is not UTF-8 in the file does not make it count for nothing: the rest is read, and
    /// the next change does not write the defaults over the lot.
    #[test]
    fn a_byte_that_is_not_text_loses_no_setting() {
        let dir = std::env::temp_dir().join(format!("solui-store-bytes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut file = b"video.resolution=720p\n# \xff\xfe\nsystem.sleep=never\n".to_vec();
        file.extend_from_slice(b"pad.rumble=off\n");
        fs::write(dir.join("settings"), &file).unwrap();
        let mut s = State::daily();
        let mut store = Store::open(&dir, &mut s);
        let (sleep, resolution, rumble) = (index("system.sleep"), index("video.resolution"), index("pad.rumble"));
        assert_eq!((s.values[sleep.0][sleep.1], s.values[resolution.0][resolution.1], s.values[rumble.0][rumble.1]), (3, 1, 0));
        let aspect = index("video.aspect");
        s.values[aspect.0][aspect.1] = 3;
        store.keep(&s);
        let text = fs::read_to_string(dir.join("settings")).unwrap();
        for line in ["video.resolution=720p", "system.sleep=never", "pad.rumble=off", "video.aspect=panorama"] {
            assert!(text.lines().any(|l| l == line), "{line} is kept");
        }
        fs::write(dir.join("settings"), b"video.resolution=720p\nsystem.sleep=\xe9\n").unwrap();
        let mut again = State::daily();
        assert!(Store::open(&dir, &mut again).reload(&mut again).is_ok());
        assert_eq!(again.values[resolution.0][resolution.1], 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The favourites are kept only once read, so the mockup's never reach
    /// the card, and come back by the games' file names.
    #[test]
    fn favourites_come_back() {
        let dir = std::env::temp_dir().join(format!("solui-favs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        // The profile's directory, which the console's start makes (users::open).
        fs::create_dir_all(dir.join("users/1")).unwrap();
        let mut s = State::daily();
        let mut store = Store::open(&dir, &mut s);
        store.keep(&s);
        assert!(!dir.join("users/1/favourites").exists(), "the mockup's favourites stay off the card");
        store.load_favourites(&mut s);
        assert!(s.favs.is_empty());
        let game = &crate::model::catalog().systems[1].1[0];
        s.favs.push((crate::model::catalog().systems[1].0, game.title));
        store.keep(&s);
        let text = fs::read_to_string(dir.join("users/1/favourites")).unwrap();
        assert_eq!(text, format!("{}\t{}\n", crate::model::catalog().systems[1].0, game.name));
        let mut again = State::daily();
        Store::open(&dir, &mut again).load_favourites(&mut again);
        assert_eq!(again.favs, s.favs);
        fs::remove_dir_all(&dir).unwrap();
    }
}
