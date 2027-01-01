//! A game's saves on the card, as docs/host.md lays them out, in the current
//! profile's folder (docs/ui.md):
//! /data/users/<id>/saves/<console>/<game>/sram, the cartridge's own save; qr,
//! Quick Resume: the machine as the game was left; state-<n>, the states saved
//! in its menu; time, the seconds it has been played. Quick Resume and each
//! state have their frame beside them (qr.ppm, state-<n>.ppm), at the
//! game's own size, with the time played then in the header. Each file is
//! written whole or not at all (solui::store::write_atomic), so a power cut
//! keeps the one before; the cloud leaves the temporary ones (a leading dot)
//! alone, and so it does .qr-sram, which says what cartridge save Quick
//! Resume was taken with: a machine state carries the cartridge's RAM, and
//! one older than the save on the card would put old RAM back over it. While
//! a game is loaded the host also keeps a marker file (/run/sol-playing)
//! that tells the cloud sync which folder not to touch.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::core::Core;

/// A changed cartridge save, and the time played, wait at most this long for
/// the card.
const EVERY: Duration = Duration::from_secs(60);

/// A clock before this (2026-01-01, earlier than any build) is surely wrong:
/// the board has none and starts in 1970 until the network sets it. A
/// session ended then goes into the activity log with no date.
const SANE: u64 = 1_767_225_600;

/// Beside Quick Resume: the `mark` of the cartridge save it was taken with.
const QR_SRAM: &str = ".qr-sram";

/// Names a cartridge save in QR_SRAM: "none" for a game without one, else its
/// FNV-1a 64 hash and its length. It goes to the card and must read the same
/// after an update, so it is spelled out here and not taken from std's
/// hasher, which may change between Rust releases.
fn mark(sram: Option<&[u8]>) -> String {
    let Some(bytes) = sram else {
        return "none".into();
    };
    let hash = bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    format!("{hash:016x}-{}", bytes.len())
}

pub struct Saves {
    dir: PathBuf,
    /// The cartridge save as the card has it.
    kept: Option<Vec<u8>>,
    /// The card has a cartridge save the core refused, which could not be put aside: nothing is
    /// written over it.
    held: bool,
    since: Instant,
    /// The seconds played before this time.
    played: u64,
    /// This time's play by the clock, not by frames (a game the board runs
    /// slower than its console counts whole): what ran while the game ran,
    /// not in its menu nor asleep; since when it runs now; and what ran
    /// since the last session went into the activity log.
    ran: Duration,
    running: Option<Instant>,
    session: Duration,
    /// The profile's activity log (activity beside the saves, in the profile's
    /// folder; the mockup's and spruceOS's play time by period), and how the
    /// game is named there: its console and its file's name, as its saves are.
    activity: Option<PathBuf>,
    /// The player's RetroAchievements state (the account, the unlocks earned, the queue of unlocks to send):
    /// ra beside the saves, in the profile's folder.
    ra: Option<PathBuf>,
    name: (String, String),
    /// The marker file that says this game is loaded, when it could be written: taken down when the
    /// host lets go of the game.
    playing: Option<PathBuf>,
}

/// Where the marker of the game that is loaded is (SOL_PLAYING puts it elsewhere, for tests): one line,
/// the host's process id and the game's folder under the saves root, apart by a tab. `sold cloud sync`
/// leaves that folder alone while the process is alive, so that it does not move a save the game is
/// about to write, or a Quick Resume it is still reading.
const PLAYING: &str = "/run/sol-playing";

/// Writes the marker of a game that is loaded, whole or not at all; the path when it is there. A game
/// does not wait for it: a marker that cannot be written is said and the game starts.
fn announce(marker: &Path, name: &(String, String)) -> Option<PathBuf> {
    let line = format!("{}\t{}/{}\n", std::process::id(), name.0, name.1);
    match solui::store::write_atomic(marker, line.as_bytes()) {
        Ok(()) => Some(marker.to_owned()),
        Err(e) => {
            eprintln!("solhost: {}: {e}", marker.display());
            None
        }
    }
}

/// Takes the marker down, unless another host has put its own there since.
fn withdraw(marker: &Path) {
    let ours = format!("{}\t", std::process::id());
    match fs::read_to_string(marker) {
        Ok(line) if line.starts_with(&ours) => {
            if let Err(e) = fs::remove_file(marker)
                && e.kind() != io::ErrorKind::NotFound
            {
                eprintln!("solhost: {}: {e}", marker.display());
            }
        }
        Err(e) if e.kind() != io::ErrorKind::NotFound => eprintln!("solhost: {}: {e}", marker.display()),
        _ => {}
    }
}

impl Drop for Saves {
    fn drop(&mut self) {
        if let Some(marker) = &self.playing {
            withdraw(marker);
        }
    }
}

/// A frame as the saves keep it: RGB565 pixels, row after row, and its
/// width and height.
pub struct Frame<'a> {
    pub pixels: &'a [u16],
    pub size: (usize, usize),
}

/// The root of the saves this host works on: SOLHOST_SAVES when the frontend gives it (the profile's saves
/// folder, or a test's), else the current profile's under SOLHOST_DATA (/data).
pub fn root() -> PathBuf {
    let saves = std::env::var_os("SOLHOST_SAVES");
    let data = std::env::var_os("SOLHOST_DATA");
    root_of(saves.as_deref(), data.as_deref(), std::env::var("SOL_USER").ok().as_deref())
}

/// `root` for what the environment gave. The profile is found as `sold` finds it (data::user): `user` when it
/// is a number above 0 (SOL_USER), else the number in `<data>/user`, which the frontend writes when it
/// switches, else 1.
fn root_of(saves: Option<&OsStr>, data: Option<&OsStr>, user: Option<&str>) -> PathBuf {
    if let Some(saves) = saves {
        return PathBuf::from(saves);
    }
    let data = data.map_or_else(|| PathBuf::from("/data"), PathBuf::from);
    let number = |text: &str| text.trim().parse::<u32>().ok().filter(|&id| id > 0);
    let current = || fs::read_to_string(data.join("user")).ok().as_deref().and_then(number);
    let id = user.and_then(number).or_else(current).unwrap_or(1);
    data.join("users").join(id.to_string()).join("saves")
}

impl Saves {
    /// A console's game's saves, by its file's name without the extension, in the folder `root` names.
    pub fn of(sys: &str, game: &Path) -> Saves {
        let root = root();
        let marker = std::env::var_os("SOL_PLAYING").filter(|p| !p.is_empty());
        let marker = marker.map_or_else(|| PathBuf::from(PLAYING), PathBuf::from);
        Saves::open(&root, &marker, sys, game)
    }

    /// The game's saves under `root`, with its marker at `marker` from here on: before anything is
    /// read from the card, so that the cloud sync leaves the folder alone while the game uses it.
    fn open(root: &Path, marker: &Path, sys: &str, game: &Path) -> Saves {
        let name = game.file_stem().map_or_else(|| "game".into(), |s| s.to_string_lossy().into_owned());
        let name = (sys.to_owned(), name);
        let playing = announce(marker, &name);
        let dir = root.join(&name.0).join(&name.1);
        let played = fs::read_to_string(dir.join("time")).ok().and_then(|t| t.trim().parse().ok()).unwrap_or(0);
        let activity = root.parent().map(|profile| profile.join("activity"));
        let mut saves = Saves::at(dir, played, activity, name);
        saves.ra = root.parent().map(|profile| profile.join("ra"));
        saves.playing = playing;
        saves
    }

    fn at(dir: PathBuf, played: u64, activity: Option<PathBuf>, name: (String, String)) -> Saves {
        let ran = Duration::ZERO;
        let (kept, held, since, running, session) = (None, false, Instant::now(), None, ran);
        Saves { dir, kept, held, since, played, ran, running, session, activity, ra: None, name, playing: None }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The folder of the player's RetroAchievements state, beside the saves; none when the root has no parent.
    pub fn ra(&self) -> Option<&Path> {
        self.ra.as_deref()
    }

    /// The game runs: its clock counts, from now if it stood.
    pub fn run(&mut self) {
        self.running.get_or_insert_with(Instant::now);
    }

    /// The game stands, in its menu or asleep: its clock stops.
    pub fn pause(&mut self) {
        if let Some(at) = self.running.take() {
            let ran = at.elapsed();
            self.ran += ran;
            self.session += ran;
        }
    }

    /// The seconds played, with this time's as the clock has them.
    pub fn played(&self) -> u64 {
        self.played + (self.ran + self.running.map_or(Duration::ZERO, |at| at.elapsed())).as_secs()
    }

    /// A session ends, falling asleep or leaving the game: its seconds go
    /// into the activity log, a line of its end in Unix time (0 when the
    /// clock cannot tell), its seconds, the console and the file's name,
    /// apart by tabs.
    pub fn end_session(&mut self) {
        self.pause();
        let secs = std::mem::take(&mut self.session).as_secs();
        let Some(log) = self.activity.as_ref().filter(|_| secs > 0) else {
            return;
        };
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let end = if now >= SANE { now } else { 0 };
        let line = format!("{end}\t{secs}\t{}\t{}\n", self.name.0, self.name.1);
        // The profile's folder may not be there yet: a session ends here before the game's own files are written.
        let folder = log.parent().map_or(Ok(()), fs::create_dir_all);
        let written = folder
            .and_then(|()| fs::OpenOptions::new().create(true).append(true).open(log))
            .and_then(|mut f| f.write_all(line.as_bytes()));
        if let Err(e) = written {
            eprintln!("solhost: {}: {e}", log.display());
        }
    }

    /// Saves a new state of the game, numbered after the last one, with its
    /// frame: the number.
    pub fn save_state(&self, core: &dyn Core, frame: &Frame, played: u64) -> Result<u32, String> {
        if !core.supports_states() {
            return Err("this core has no save states".into());
        }
        let n = self.states().into_iter().max().unwrap_or(0).checked_add(1).ok_or("no available state number")?;
        let bytes = core.save_state();
        if bytes.is_empty() {
            return Err("could not encode the current game state".into());
        }
        self.write(&format!("state-{n}.ppm"), &ppm(frame, played))?;
        self.write(&format!("state-{n}"), &bytes)?;
        Ok(n)
    }

    /// Puts the game back as state n left it.
    pub fn load_state(&self, core: &mut dyn Core, n: u32) -> Result<(), String> {
        if !core.supports_states() {
            return Err("this core has no save states".into());
        }
        let path = self.dir.join(format!("state-{n}"));
        let data = fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        core.load_state(&data)?;
        if let Ok(meta) = fs::metadata(&path)
            && let Ok(modified) = meta.modified()
            && let Ok(since_epoch) = modified.duration_since(UNIX_EPOCH)
            && since_epoch.as_secs() >= SANE
            && let Ok(elapsed) = SystemTime::now().duration_since(modified)
        {
            core.pass_time(elapsed.as_secs());
        }
        Ok(())
    }

    /// The numbers of the states saved.
    fn states(&self) -> Vec<u32> {
        let Ok(files) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        files.filter_map(|f| f.ok()?.file_name().to_str()?.strip_prefix("state-")?.parse().ok()).collect()
    }

    /// Puts the game where it starts: its cartridge save, then as start
    /// says (SOLHOST_START): Quick Resume when there is one (anything else
    /// but these two), a state saved by hand ("state-N"), or nothing more
    /// ("fresh": the game anew, with its own save). A state another version
    /// of the core cannot read is left aside: the game starts from its save.
    /// Returns true only if the core accepted the requested snapshot.
    pub fn restore(&mut self, core: &mut dyn Core, start: &str) -> bool {
        if let Ok(sram) = fs::read(self.dir.join("sram")) {
            match core.try_load_sram(&sram) {
                Ok(()) => self.kept = Some(sram),
                Err(why) => self.set_sram_aside(&why),
            }
        }
        if !core.supports_states() {
            return false;
        }
        let state = match start {
            "fresh" => return false,
            _ if start.starts_with("state-") => start,
            _ => "qr",
        };
        if state == "qr" && core.state_has_sram() && !self.qr_fits_sram() {
            eprintln!("solhost: Quick Resume is older than the cartridge save: starting from the save");
            return false;
        }
        let path = self.dir.join(state);
        if let Ok(data) = fs::read(&path) {
            if let Err(e) = core.load_state(&data) {
                eprintln!("solhost: {}: {e}", path.display());
                return false;
            }
            if let Ok(meta) = fs::metadata(&path)
                && let Ok(modified) = meta.modified()
                && let Ok(since_epoch) = modified.duration_since(UNIX_EPOCH)
                && since_epoch.as_secs() >= SANE
                && let Ok(elapsed) = SystemTime::now().duration_since(modified)
            {
                core.pass_time(elapsed.as_secs());
            }
            return true;
        }
        false
    }

    /// The core refused the cartridge save on the card (a size it does not expect: the ROM replaced
    /// under the same file name, a core that sizes its save differently since an update, someone
    /// else's save) and starts with an empty one, which the next write would put over the file.
    /// The file goes aside first, under a dot name in the same folder so that nothing lists or
    /// syncs it as a save, and a copy put aside before is left as it is.
    fn set_sram_aside(&mut self, why: &str) {
        let from = self.dir.join("sram");
        let free = |path: &PathBuf| {
            matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound)
        };
        let named = |n: u32| if n == 1 { ".sram-refused".to_owned() } else { format!(".sram-refused-{n}") };
        let mut names = (1..1000).map(|n| self.dir.join(named(n)));
        let moved = names
            .find(free)
            .ok_or_else(|| "no free name".to_owned())
            .and_then(|to| fs::rename(&from, &to).map(|()| to).map_err(|e| e.to_string()));
        match moved {
            Ok(to) => eprintln!("solhost: {}: {why}; put aside as {}", from.display(), to.display()),
            Err(e) => {
                eprintln!("solhost: {}: {why}; cannot be put aside ({e}): nothing is written over it", from.display());
                self.held = true;
            }
        }
    }

    /// Whether Quick Resume was taken with the cartridge save the card has now. A Quick Resume with no
    /// record beside it (from before they were kept) counts as it always did.
    fn qr_fits_sram(&self) -> bool {
        match fs::read_to_string(self.dir.join(QR_SRAM)) {
            Ok(record) => record.trim() == mark(self.kept.as_deref()),
            Err(e) => e.kind() == io::ErrorKind::NotFound,
        }
    }

    /// Writes the cartridge save when it changed, and the time played, at
    /// most once a minute: a power cut loses a minute of them at most.
    pub fn keep(&mut self, core: &dyn Core) {
        if self.since.elapsed() >= EVERY {
            self.since = Instant::now();
            self.write_sram(core);
            self.keep_time(self.played());
        }
    }

    /// On the way out: Quick Resume and its frame (none in hardcore: keep
    /// is false), the cartridge save, the time played, the session ended.
    pub fn leave(&mut self, core: &dyn Core, frame: &Frame, keep: bool) {
        self.end_session();
        self.checkpoint(core, frame, keep);
    }

    /// Before handing the display to a power menu: its shutdown may kill the waiting host.
    /// Preserve game progress without ending the player's session merely for opening a menu.
    pub fn checkpoint(&mut self, core: &dyn Core, frame: &Frame, keep: bool) {
        let keep = keep && core.supports_states();
        let played = self.played();
        // Resuming a faulted CPU would immediately trigger the same error.
        if keep && matches!(core.outcome(), Some(Err(_))) {
            self.write_sram(core);
            self.keep_time(played);
            return;
        }
        let sram = core.sram();
        // The record goes last, once the state and the save it carries are both on the card: it
        // names the save the state was taken with. A failed write leaves the record before, and
        // the state is resumed only if the card still has the save that one names.
        let record = (keep && core.state_has_sram()).then(|| mark(sram.as_deref()));
        let state_kept = keep && {
            let bytes = core.save_state();
            !bytes.is_empty() && self.write("qr", &bytes).is_ok()
        };
        if state_kept {
            let _ = self.write("qr.ppm", &ppm(frame, played));
        } else if !keep {
            self.drop_quick_resume();
        }
        let on_card = self.store_sram(sram);
        if let Some(record) = record.filter(|_| state_kept && on_card) {
            let _ = self.write(QR_SRAM, record.as_bytes());
        }
        self.keep_time(played);
    }

    /// Quick Resume is off: the one left from before must not come back when it is turned on
    /// again, with a cartridge save that has moved on since. The record goes last, so that a
    /// state is never left with none.
    fn drop_quick_resume(&self) {
        for file in ["qr", "qr.ppm", QR_SRAM] {
            let path = self.dir.join(file);
            if let Err(e) = fs::remove_file(&path)
                && e.kind() != io::ErrorKind::NotFound
            {
                eprintln!("solhost: {}: {e}", path.display());
            }
        }
    }

    /// The time played, as it is now.
    pub fn keep_time(&self, played: u64) {
        let _ = self.write("time", format!("{played}\n").as_bytes());
    }

    fn write_sram(&mut self, core: &dyn Core) {
        self.store_sram(core.sram());
    }

    /// Writes the cartridge save when it differs from the card's; whether the card has it now.
    fn store_sram(&mut self, sram: Option<Vec<u8>>) -> bool {
        if sram == self.kept {
            return true;
        }
        if self.held {
            return false;
        }
        if let Some(data) = &sram
            && self.write("sram", data).is_ok()
        {
            self.kept = sram;
            return true;
        }
        false
    }

    fn write(&self, file: &str, data: &[u8]) -> Result<(), String> {
        let path = self.dir.join(file);
        fs::create_dir_all(&self.dir).and_then(|()| solui::store::write_atomic(&path, data))
            .map_err(|e| format!("{}: {e}", path.display()))
            .inspect_err(|e| eprintln!("solhost: {e}"))
    }
}

/// A frame as a binary PPM, with the time played in a comment of its header
/// ("# played 11520"): what solui shows a save by.
pub fn ppm(frame: &Frame, played: u64) -> Vec<u8> {
    let (w, h) = frame.size;
    let mut out = format!("P6\n# played {played}\n{w} {h}\n255\n").into_bytes();
    out.reserve(w * h * 3);
    for &p in &frame.pixels[..w * h] {
        let (r, g, b) = ((p >> 11) & 31, (p >> 5) & 63, p & 31);
        out.extend_from_slice(&[(r << 3 | r >> 2) as u8, (g << 2 | g >> 4) as u8, (b << 3 | b >> 2) as u8]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A core that is all state.
    struct Fake {
        state: Vec<u8>,
        sram: Option<Vec<u8>>,
    }

    impl Core for Fake {
        fn size(&self) -> (usize, usize) {
            (1, 1)
        }
        fn run_frame(&mut self, _: u32) {}
        fn picture(&self, _: &mut [u16]) {}
        fn audio(&self) -> (&[i16], bool) {
            (&[], false)
        }
        fn save_state(&self) -> Vec<u8> {
            self.state.clone()
        }
        fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
            self.state = data.to_vec();
            Ok(())
        }
        fn sram(&self) -> Option<Vec<u8>> {
            self.sram.clone()
        }
        fn load_sram(&mut self, data: &[u8]) {
            self.sram = Some(data.to_vec());
        }
    }

    #[test]
    fn a_game_comes_back_where_it_was_left() {
        let root = std::env::temp_dir().join(format!("solhost-saves-{}", std::process::id()));
        let game = Path::new("/games/nes/Super Mario Bros. 3 (USA).nes");
        let dir = root.join("nes").join("Super Mario Bros. 3 (USA)");
        let name = ("nes".to_owned(), "Super Mario Bros. 3 (USA)".to_owned());
        let mut saves = Saves::at(dir.clone(), 120, None, name.clone());
        let frame = Frame { pixels: &[0xffff, 0xf800], size: (2, 1) };
        saves.leave(&Fake { state: vec![1, 2, 3], sram: Some(vec![9; 8]) }, &frame, true);
        assert_eq!(fs::read(dir.join("qr")).unwrap(), [1, 2, 3]);
        assert_eq!(fs::read(dir.join("qr.ppm")).unwrap(), b"P6\n# played 120\n2 1\n255\n\xff\xff\xff\xff\x00\x00");

        let mut core = Fake { state: Vec::new(), sram: None };
        let mut again = Saves::at(dir.clone(), 0, None, name);
        assert!(again.restore(&mut core, "resume"));
        assert_eq!((core.state, core.sram), (vec![1, 2, 3], Some(vec![9; 8])));
        // Anew: the cartridge's save, no Quick Resume.
        let mut fresh = Fake { state: Vec::new(), sram: None };
        assert!(!again.restore(&mut fresh, "fresh"));
        assert_eq!((fresh.state, fresh.sram), (vec![], Some(vec![9; 8])));
        let game_saves = Saves::open(&root, &root.join("playing"), "nes", game);
        assert_eq!(game_saves.dir.file_name().unwrap(), "Super Mario Bros. 3 (USA)");

        // States: numbered on from the last, each with its frame.
        let core = Fake { state: vec![7], sram: None };
        assert_eq!((again.save_state(&core, &frame, 130).unwrap(), again.save_state(&core, &frame, 140).unwrap()), (1, 2));
        let mut back = Fake { state: Vec::new(), sram: None };
        again.load_state(&mut back, 2).unwrap();
        assert_eq!(back.state, [7]);
        let mut picked = Fake { state: Vec::new(), sram: None };
        assert!(!again.restore(&mut picked, "state-3"));
        assert!(again.restore(&mut picked, "state-1"));
        assert_eq!(picked.state, [7]);
        assert!(dir.join("state-2.ppm").exists());
        assert_eq!(fs::read_to_string(dir.join("time")).unwrap(), "120\n");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failed_cartridge_write_is_retried() {
        let root = std::env::temp_dir().join(format!("solhost-save-retry-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let dir = root.join("blocked");
        fs::write(&dir, b"not a directory").unwrap();
        let mut saves = Saves::at(dir.clone(), 0, None, ("gb".into(), "test".into()));
        let core = Fake { state: vec![], sram: Some(vec![9; 8]) };
        saves.write_sram(&core);
        assert!(saves.kept.is_none(), "failed bytes have not reached the card");
        fs::remove_file(&dir).unwrap();
        saves.write_sram(&core);
        assert_eq!(fs::read(dir.join("sram")).unwrap(), [9; 8]);
        fs::remove_dir_all(root).unwrap();
    }

    /// Play time by the clock, stopped in the menu and asleep; each session
    /// into the console's activity log, dated when the clock can tell, none
    /// for a session that ran no whole second.
    #[test]
    fn sessions_go_into_the_activity_log() {
        let root = std::env::temp_dir().join(format!("solhost-activity-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let log = root.join("activity");
        let name = ("snes".to_owned(), "Super Mario World (USA)".to_owned());
        let mut saves = Saves::at(root.join("saves"), 100, Some(log.clone()), name);
        saves.run();
        saves.pause();
        saves.end_session();
        assert!(!log.exists(), "under a second: no session");
        saves.session = Duration::from_secs(90);
        saves.ran = Duration::from_secs(90);
        saves.end_session();
        assert_eq!(saves.played(), 190);
        let line = fs::read_to_string(&log).unwrap();
        let fields: Vec<&str> = line.trim_end().split('\t').collect();
        let end: u64 = fields[0].parse().unwrap();
        assert!(end == 0 || end >= SANE, "a date only from a clock that can tell");
        assert_eq!(fields[1..], ["90", "snes", "Super Mario World (USA)"]);
        fs::remove_dir_all(root).unwrap();
    }

    /// A core whose machine state carries its cartridge RAM, as most cores' do: loading a state puts
    /// that RAM back. `at` stands for where the game is.
    struct Ram {
        at: u8,
        ram: Vec<u8>,
        /// False for a state that leaves the RAM out (the PlayStation's memory card).
        carries: bool,
    }

    impl Ram {
        fn new(at: u8, ram: &[u8]) -> Ram {
            Ram { at, ram: ram.to_vec(), carries: true }
        }
    }

    impl Core for Ram {
        fn size(&self) -> (usize, usize) {
            (1, 1)
        }
        fn run_frame(&mut self, _: u32) {}
        fn picture(&self, _: &mut [u16]) {}
        fn audio(&self) -> (&[i16], bool) {
            (&[], false)
        }
        fn save_state(&self) -> Vec<u8> {
            let mut out = vec![self.at];
            if self.carries {
                out.extend_from_slice(&self.ram);
            }
            out
        }
        fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
            let (at, ram) = data.split_first().ok_or("no state")?;
            self.at = *at;
            if self.carries {
                self.ram = ram.to_vec();
            }
            Ok(())
        }
        fn sram(&self) -> Option<Vec<u8>> {
            Some(self.ram.clone())
        }
        fn load_sram(&mut self, data: &[u8]) {
            self.ram = data.to_vec();
        }
        fn state_has_sram(&self) -> bool {
            self.carries
        }
    }

    /// A game's saves on a card of its own, started as the host starts them.
    fn card(name: &str) -> (PathBuf, PathBuf) {
        let root = std::env::temp_dir().join(format!("solhost-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("gb").join("Game");
        (root, dir)
    }

    fn start(dir: &Path) -> Saves {
        Saves::at(dir.to_owned(), 0, None, ("gb".into(), "Game".into()))
    }

    fn pixel() -> Frame<'static> {
        Frame { pixels: &[0xffff], size: (1, 1) }
    }

    /// A core started anew and put where a start leaves it, as `how` says (SOLHOST_START).
    fn restored(dir: &Path, how: &str) -> Ram {
        let mut core = Ram::new(0, &[]);
        start(dir).restore(&mut core, how);
        core
    }

    /// The session ended without leaving (the plug pulled, the OOM killer) after the game saved
    /// itself: the cartridge save the minute's write kept is newer than Quick Resume, and the next
    /// start does not put the old RAM back over it, now or at the next write.
    #[test]
    fn a_session_cut_off_after_an_in_game_save_keeps_that_save() {
        let (root, dir) = card("qr-cut-off");
        start(&dir).leave(&Ram::new(7, &[1; 4]), &pixel(), true);

        let mut cut = start(&dir);
        let mut core = Ram::new(0, &[]);
        cut.restore(&mut core, "resume");
        assert_eq!((core.at, core.ram.clone()), (7, vec![1; 4]), "the game comes back");
        core.ram = vec![2; 4];
        cut.write_sram(&core);
        drop(cut);

        let mut next = start(&dir);
        let mut core = Ram::new(0, &[]);
        next.restore(&mut core, "resume");
        assert_eq!((core.at, core.ram.clone()), (0, vec![2; 4]), "the save, not the machine from before it");
        next.checkpoint(&core, &pixel(), true);
        assert_eq!(fs::read(dir.join("sram")).unwrap(), [2; 4]);
        // The next Quick Resume goes with the new save and resumes.
        let core = restored(&dir, "resume");
        assert_eq!((core.at, core.ram), (0, vec![2; 4]));
        fs::remove_dir_all(root).unwrap();
    }

    /// The same when the Quick Resume write is what failed (a full card): the old state stays on the
    /// card, its record names the save before.
    #[test]
    fn a_quick_resume_that_could_not_be_written_is_not_loaded_over_a_newer_save() {
        let (root, dir) = card("qr-not-written");
        let mut saves = start(&dir);
        saves.leave(&Ram::new(7, &[1; 4]), &pixel(), true);
        // The next leave cannot write the state (a directory is in its way) but can write the
        // save; the state from before is what the card has.
        let old = fs::read(dir.join("qr")).unwrap();
        fs::remove_file(dir.join("qr")).unwrap();
        fs::create_dir(dir.join("qr")).unwrap();
        saves.leave(&Ram::new(8, &[2; 4]), &pixel(), true);
        assert_eq!(fs::read(dir.join("sram")).unwrap(), [2; 4]);
        fs::remove_dir(dir.join("qr")).unwrap();
        fs::write(dir.join("qr"), old).unwrap();
        let core = restored(&dir, "resume");
        assert_eq!((core.at, core.ram), (0, vec![2; 4]));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_quick_resume_taken_with_the_save_on_the_card_resumes() {
        let (root, dir) = card("qr-resumes");
        let mut saves = start(&dir);
        saves.leave(&Ram::new(7, &[1; 4]), &pixel(), true);
        // Played on, saved in the game, left cleanly: Quick Resume and the save are one pair again.
        saves.leave(&Ram::new(9, &[3; 4]), &pixel(), true);
        let core = restored(&dir, "resume");
        assert_eq!((core.at, core.ram), (9, vec![3; 4]));
        // A game without a cartridge save pairs with none.
        let mut bare = start(&root.join("gb").join("Bare"));
        bare.leave(&Fake { state: vec![4, 2], sram: None }, &pixel(), true);
        let mut core = Fake { state: Vec::new(), sram: None };
        start(&root.join("gb").join("Bare")).restore(&mut core, "resume");
        assert_eq!(core.state, [4, 2]);
        fs::remove_dir_all(root).unwrap();
    }

    /// A Quick Resume from before the records were kept resumes as it did.
    #[test]
    fn a_quick_resume_with_no_record_still_loads() {
        let (root, dir) = card("qr-no-record");
        start(&dir).leave(&Ram::new(7, &[1; 4]), &pixel(), true);
        fs::remove_file(dir.join(QR_SRAM)).unwrap();
        fs::write(dir.join("sram"), [5; 4]).unwrap();
        let core = restored(&dir, "resume");
        assert_eq!((core.at, core.ram), (7, vec![1; 4]));
        fs::remove_dir_all(root).unwrap();
    }

    /// A state the player chose is their choice, whatever the cartridge save has moved on to.
    #[test]
    fn a_state_the_player_chose_loads_over_the_cartridge_save() {
        let (root, dir) = card("qr-chosen");
        let saves = start(&dir);
        saves.save_state(&Ram::new(5, &[1; 4]), &pixel(), 10).unwrap();
        fs::write(dir.join("sram"), [2; 4]).unwrap();
        let core = restored(&dir, "state-1");
        assert_eq!((core.at, core.ram), (5, vec![1; 4]));
        fs::remove_dir_all(root).unwrap();
    }

    /// Quick Resume turned off removes the one left; on again, it does not bring back a game from
    /// before the saves in between.
    #[test]
    fn quick_resume_turned_off_and_on_again_does_not_bring_back_an_old_one() {
        let (root, dir) = card("qr-off-on");
        let mut saves = start(&dir);
        saves.leave(&Ram::new(7, &[1; 4]), &pixel(), true);
        assert!(dir.join("qr").exists() && dir.join("qr.ppm").exists() && dir.join(QR_SRAM).exists());
        saves.leave(&Ram::new(8, &[2; 4]), &pixel(), false);
        assert!(!dir.join("qr").exists() && !dir.join("qr.ppm").exists() && !dir.join(QR_SRAM).exists());
        let core = restored(&dir, "resume");
        assert_eq!((core.at, core.ram), (0, vec![2; 4]));
        // On again: this session's Quick Resume is the one that comes back.
        start(&dir).leave(&Ram::new(9, &[3; 4]), &pixel(), true);
        let core = restored(&dir, "resume");
        assert_eq!((core.at, core.ram), (9, vec![3; 4]));
        // The menu's checkpoint does the same.
        saves.checkpoint(&Ram::new(1, &[4; 4]), &pixel(), false);
        assert!(!dir.join("qr").exists());
        fs::remove_dir_all(root).unwrap();
    }

    /// The PlayStation's memory card is outside its state: an older state cannot put old RAM back,
    /// so it resumes whatever the card holds.
    #[test]
    fn a_state_that_leaves_the_cartridge_save_out_resumes_whatever_the_card_holds() {
        let (root, dir) = card("qr-outside");
        let outside = |at, ram: &[u8]| Ram { at, ram: ram.to_vec(), carries: false };
        start(&dir).leave(&outside(7, &[1; 4]), &pixel(), true);
        assert!(!dir.join(QR_SRAM).exists());
        fs::write(dir.join("sram"), [2; 4]).unwrap();
        let mut core = outside(0, &[]);
        start(&dir).restore(&mut core, "resume");
        assert_eq!((core.at, core.ram), (7, vec![2; 4]));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_mark_of_a_cartridge_save_is_fixed() {
        assert_eq!(mark(None), "none");
        assert_eq!(mark(Some(&[])), "cbf29ce484222325-0");
        assert_eq!(mark(Some(b"a")), "af63dc4c8601ec8c-1");
        assert_ne!(mark(Some(&[0; 4])), mark(Some(&[0; 5])));
    }

    /// A core with no machine states whose cartridge save has a size of its own.
    struct Slot {
        ram: Vec<u8>,
    }

    impl Core for Slot {
        fn size(&self) -> (usize, usize) {
            (1, 1)
        }
        fn run_frame(&mut self, _: u32) {}
        fn picture(&self, _: &mut [u16]) {}
        fn audio(&self) -> (&[i16], bool) {
            (&[], false)
        }
        fn supports_states(&self) -> bool {
            false
        }
        fn save_state(&self) -> Vec<u8> {
            panic!("cannot snapshot this core")
        }
        fn load_state(&mut self, _: &[u8]) -> Result<(), String> {
            panic!("cannot restore a snapshot on this core")
        }
        fn sram(&self) -> Option<Vec<u8>> {
            Some(self.ram.clone())
        }
        fn load_sram(&mut self, data: &[u8]) {
            let _ = self.try_load_sram(data);
        }
        fn try_load_sram(&mut self, data: &[u8]) -> Result<(), String> {
            if data.len() != self.ram.len() {
                return Err(format!("{} bytes, where the save memory has {}", data.len(), self.ram.len()));
            }
            self.ram.copy_from_slice(data);
            Ok(())
        }
    }

    #[test]
    fn a_core_without_states_keeps_play_time_and_in_game_saves() {
        let (root, dir) = card("no-states");
        fs::create_dir_all(&dir).unwrap();
        for file in ["qr", "qr.ppm", "state-1"] {
            fs::write(dir.join(file), b"stale").unwrap();
        }
        fs::write(dir.join("sram"), [1; 4]).unwrap();
        let mut saves = start(&dir);
        let mut core = Slot { ram: vec![0; 4] };
        saves.restore(&mut core, "resume");
        saves.restore(&mut core, "state-1");
        assert_eq!(core.ram, [1; 4]);
        assert!(saves.load_state(&mut core, 1).is_err());
        assert!(saves.save_state(&core, &pixel(), 3).is_err());
        saves.checkpoint(&core, &pixel(), true);
        assert!(!dir.join("qr").exists());
        saves.ran = Duration::from_secs(8);
        core.ram[0] = 2;
        saves.leave(&core, &pixel(), true);
        assert_eq!(fs::read_to_string(dir.join("time")).unwrap(), "8\n");
        assert_eq!(fs::read(dir.join("sram")).unwrap(), [2, 1, 1, 1]);
        assert_eq!(fs::read(dir.join("state-1")).unwrap(), b"stale");
        for file in ["qr", "qr.ppm", QR_SRAM, "state-2", "state-2.ppm"] {
            assert!(!dir.join(file).exists(), "{file}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    /// A save the core does not take (a ROM replaced under the same name, a core that sizes its save
    /// differently since an update) goes aside before the game's empty one is written, and one put
    /// aside before stays.
    #[test]
    fn a_cartridge_save_the_core_refuses_is_put_aside_not_written_over() {
        let (root, dir) = card("sram-refused");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("sram"), [7; 3]).unwrap();
        let mut saves = start(&dir);
        let mut core = Slot { ram: vec![0; 4] };
        saves.restore(&mut core, "resume");
        assert_eq!(core.ram, [0; 4]);
        assert!(saves.kept.is_none() && !dir.join("sram").exists());
        assert_eq!(fs::read(dir.join(".sram-refused")).unwrap(), [7; 3]);
        // The game plays on and leaves: its own save is the file now, the refused one is as it was.
        core.ram = vec![1; 4];
        saves.leave(&core, &pixel(), false);
        assert_eq!(fs::read(dir.join("sram")).unwrap(), [1; 4]);
        assert_eq!(fs::read(dir.join(".sram-refused")).unwrap(), [7; 3]);

        // Another refused file later does not take the place of the first.
        fs::write(dir.join("sram"), [8; 5]).unwrap();
        start(&dir).restore(&mut Slot { ram: vec![0; 4] }, "resume");
        assert_eq!(fs::read(dir.join(".sram-refused")).unwrap(), [7; 3]);
        assert_eq!(fs::read(dir.join(".sram-refused-2")).unwrap(), [8; 5]);

        // A save the core takes is loaded and stays where it is.
        fs::write(dir.join("sram"), [9; 4]).unwrap();
        let mut core = Slot { ram: vec![0; 4] };
        start(&dir).restore(&mut core, "resume");
        assert_eq!((core.ram, fs::read(dir.join("sram")).unwrap()), (vec![9; 4], vec![9; 4]));
        assert!(!dir.join(".sram-refused-3").exists());
        fs::remove_dir_all(root).unwrap();
    }

    /// A refused save that cannot be put aside is not written over either.
    #[test]
    fn a_refused_cartridge_save_that_cannot_be_put_aside_is_left_alone() {
        let (root, dir) = card("sram-held");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("sram"), [7; 3]).unwrap();
        let mut saves = start(&dir);
        saves.held = true;
        saves.leave(&Slot { ram: vec![1; 4] }, &pixel(), false);
        assert_eq!(fs::read(dir.join("sram")).unwrap(), [7; 3]);
        fs::remove_dir_all(root).unwrap();
    }

    /// The cloud sync is told which folder a game has loaded, from before the card is read until the
    /// host lets go of it: its process id and the folder under the saves root.
    #[test]
    fn a_loaded_game_leaves_a_marker_until_the_host_lets_go() {
        let (root, _) = card("playing");
        let marker = root.join("run").join("sol-playing");
        fs::create_dir_all(marker.parent().unwrap()).unwrap();
        // A marker of a host that died is replaced.
        fs::write(&marker, "999999\tgb/Old\n").unwrap();
        let mut saves = Saves::open(&root.join("saves"), &marker, "gb", Path::new("/games/gb/Game.gb"));
        let line = fs::read_to_string(&marker).unwrap();
        assert_eq!(line, format!("{}\tgb/Game\n", std::process::id()));
        // The folder it names is the game's, relative to the saves root.
        assert_eq!(saves.dir(), root.join("saves").join("gb").join("Game"));
        let mut core = Ram::new(0, &[]);
        saves.restore(&mut core, "resume");
        saves.leave(&Ram::new(1, &[1; 4]), &pixel(), true);
        assert!(marker.exists(), "leaving is not letting go: a sleeping game is still loaded");
        drop(saves);
        assert!(!marker.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_marker_another_host_put_there_is_left_alone() {
        let (root, _) = card("playing-other");
        fs::create_dir_all(&root).unwrap();
        let marker = root.join("sol-playing");
        let saves = Saves::open(&root.join("saves"), &marker, "gb", Path::new("Game.gb"));
        fs::write(&marker, "4294967295\tnes/Other\n").unwrap();
        drop(saves);
        assert_eq!(fs::read_to_string(&marker).unwrap(), "4294967295\tnes/Other\n");
        fs::remove_dir_all(root).unwrap();
    }

    /// A marker that cannot be written (no /run, a read-only one) is said and the game goes on.
    #[test]
    fn a_marker_that_cannot_be_written_stops_no_game() {
        let (root, _) = card("playing-blocked");
        fs::create_dir_all(&root).unwrap();
        let file = root.join("not-a-directory");
        fs::write(&file, "x").unwrap();
        let mut saves = Saves::open(&root.join("saves"), &file.join("sol-playing"), "gb", Path::new("Game.gb"));
        assert!(saves.playing.is_none());
        assert_eq!(saves.dir(), root.join("saves").join("gb").join("Game"));
        fs::create_dir_all(saves.dir()).unwrap();
        fs::write(saves.dir().join("sram"), [3; 4]).unwrap();
        let mut core = Ram::new(0, &[]);
        saves.restore(&mut core, "resume");
        assert_eq!(core.ram, [3; 4]);
        drop(saves);
        assert_eq!(fs::read_to_string(&file).unwrap(), "x");
        fs::remove_dir_all(root).unwrap();
    }

    /// With no SOLHOST_SAVES the root is the current profile's: SOL_USER when it is a number above 0, else the
    /// number in /data/user, else 1 (as sold's data::user); SOLHOST_SAVES, when the frontend gives it, wins.
    #[test]
    fn the_saves_are_the_current_profiles_unless_the_frontend_names_them() {
        let (data, _) = card("profile-root");
        fs::create_dir_all(&data).unwrap();
        let of = |saves: Option<&str>, user: Option<&str>| root_of(saves.map(OsStr::new), Some(data.as_os_str()), user);
        let profile = |id: &str| data.join("users").join(id).join("saves");
        assert_eq!(of(None, None), profile("1"), "no file, no variable");
        assert_eq!(of(None, Some("3")), profile("3"));
        assert_eq!(of(Some("/tmp/elsewhere"), Some("3")), Path::new("/tmp/elsewhere"));

        fs::write(data.join("user"), "2\n").unwrap();
        assert_eq!(of(None, None), profile("2"));
        assert_eq!(of(None, Some(" 4\n")), profile("4"), "SOL_USER wins over the file");
        for given in ["0", "-1", "x", "", "1.5", "99999999999"] {
            assert_eq!(of(None, Some(given)), profile("2"), "{given:?} is no profile");
        }
        assert_eq!(of(Some("/tmp/elsewhere"), None), Path::new("/tmp/elsewhere"));

        for text in ["0\n", "two\n", "", "-3\n"] {
            fs::write(data.join("user"), text).unwrap();
            assert_eq!(of(None, None), profile("1"), "{text:?} names no profile");
        }
        assert_eq!(root_of(None, None, Some("5")), Path::new("/data/users/5/saves"), "/data when none is given");
        fs::remove_dir_all(data).unwrap();
    }

    /// Everything a game keeps is derived from the root as before: its folder is <console>/<game> under it, its
    /// play time is read from there, and the journal is the activity file beside it, in the profile's folder.
    #[test]
    fn a_games_saves_and_the_journal_are_in_the_profiles_folder() {
        let (data, _) = card("profile-folders");
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("user"), "2\n").unwrap();
        let root = root_of(None, Some(data.as_os_str()), None);
        let marker = data.join("playing");
        let game = Path::new("/games/nes/Red (World).nes");
        fs::create_dir_all(root.join("nes").join("Red (World)")).unwrap();
        fs::write(root.join("nes").join("Red (World)").join("time"), "41\n").unwrap();
        let mut saves = Saves::open(&root, &marker, "nes", game);
        assert_eq!(saves.dir(), data.join("users/2/saves/nes/Red (World)"));
        assert_eq!(saves.played(), 41);
        assert_eq!(saves.activity.as_deref(), Some(data.join("users/2/activity").as_path()));
        assert_eq!(saves.ra(), Some(data.join("users/2/ra").as_path()));
        assert_eq!(fs::read_to_string(&marker).unwrap(), format!("{}\tnes/Red (World)\n", std::process::id()));
        saves.session = Duration::from_secs(5);
        saves.end_session();
        let line = fs::read_to_string(data.join("users/2/activity")).unwrap();
        assert!(line.ends_with("\t5\tnes\tRed (World)\n"), "{line:?}");
        let before = Ram::new(1, &[1; 4]);
        saves.leave(&before, &pixel(), true);
        assert!(saves.dir().join("qr").is_file() && saves.dir().join(".qr-sram").is_file());
        assert!(!data.join("activity").exists() && !data.join("saves").exists(), "nothing at the old places");
        drop(saves);
        fs::remove_dir_all(data).unwrap();
    }

    /// A profile's folder does not exist before its first write, and a session that ends before the game has
    /// written anything (the journal comes first) makes it rather than losing the session.
    #[test]
    fn the_journal_makes_the_profiles_folder_when_it_is_not_there() {
        let (root, _) = card("journal-folder");
        let log = root.join("users/2/activity");
        let name = ("gb".to_owned(), "Game".to_owned());
        let mut saves = Saves::at(root.join("users/2/saves/gb/Game"), 0, Some(log.clone()), name);
        saves.session = Duration::from_secs(7);
        saves.end_session();
        let line = fs::read_to_string(&log).unwrap();
        assert!(line.ends_with("\t7\tgb\tGame\n"), "{line:?}");
        fs::remove_dir_all(root).unwrap();
    }
}
