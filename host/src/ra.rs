//! RetroAchievements in a game (docs/cheevos.md). While one is logged in (sold ra login), the
//! game's set as sold ra fetch keeps it in /data/ra/games (the console's, shared by every profile) is judged
//! over the core's memory after every emulated frame (cheevos::runtime), and each unlock goes to the queue,
//! synced, before it is said in the corner. The queue, the account and the unlocks already earned are the
//! player's own, in ra beside the saves (/data/users/<id>/ra). The host needs no network: sold sends the
//! queue after the game. Softcore only, as RetroAchievements gives hardcore to an approved emulator; the NES,
//! SNES, Game Boys, GBA, N64 and PlayStation, whose cores give their memory as RetroAchievements maps it
//! (Core::peek). An achievement the player has unlocked (the server's list, or one waiting in the queue) is
//! not judged again.
//!
//! Only the reading is the game's: a large set takes milliseconds a frame to judge on the Zero 2 W (Pokémon
//! LeafGreen's 489 achievements, 3 to 4 ms, took the game below full speed), and loading it and syncing an
//! unlock to the card would stall a frame. A thread of its own loads the set and judges every frame's values
//! in order, a few frames behind at most; when it falls further behind, the game waits rather than a frame
//! going unjudged.
//!
//! An achievement that reads memory its core does not give (a region its adapter does not serve, cartridge RAM a
//! cartridge lacks) is not judged: reading it as 0 would let a guard on it (ResetIf, PauseIf) never fire, and the
//! achievement unlock where it should not, as rcheevos's clients disable it. The first frame says which of the
//! addresses the set reads those are, and their ids are logged once.
//!
//! SOLHOST_RA_NOTIFY=0 (RetroAchievements › Powiadomienia off) unlocks without saying so.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, SyncSender, channel, sync_channel};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use cheevos::consoles::{self, Kind};
use cheevos::runtime::{EventKind, Reader, Runtime, Values};
use cheevos::{api, hash, queue};

use solui::model::RA_CONSOLES;

use crate::core::Core;

/// The frames the judging thread may be behind before the game waits for it.
const BEHIND: usize = 8;

/// What the judging thread is given, in the game's order.
enum Job {
    Frame(Values),
    /// The game started again or a state loaded.
    Reset,
    /// The addresses the set reads that the core cannot give, found at the first frame.
    Unreadable(BTreeSet<u32>),
    /// Answers once everything before it is judged, for tests.
    #[cfg(test)]
    Settle(Sender<()>),
}

/// A game's set, judged on its own thread.
pub struct Ra {
    sys: String,
    /// The set's memory reads, once the thread has loaded it (`ready`).
    reader: Option<Reader>,
    ready: Receiver<Reader>,
    to: Option<SyncSender<Job>>,
    /// Values judged, to fill again.
    free: Receiver<Values>,
    /// What unlocked: its title, its points and the game's title.
    unlocked: Receiver<(String, u32, String)>,
    worker: Option<JoinHandle<()>>,
    notify: bool,
    /// The first frame has told the judging thread which addresses the core cannot give.
    checked: bool,
}

impl Ra {
    /// The game's set, when one is logged in and the console has its memory map, being loaded; the game runs
    /// on meanwhile, and without when sold has fetched no set of this dump. The sets are read from `data`
    /// (the console's /data), the account, the unlocks and the queue from `own`, the player's folder.
    pub fn start(sys: &str, game: &Path, data: &Path, own: &Path) -> Option<Ra> {
        if !RA_CONSOLES.contains(&sys) || !own.join("account").is_file() {
            return None;
        }
        let (sets, dir) = (data.join("ra").join("games"), own.to_owned());
        let (to, jobs) = sync_channel(BEHIND);
        let (give_back, free) = channel();
        let (say, unlocked) = channel();
        let (found, ready) = channel();
        let (sys_name, game) = (sys.to_owned(), game.to_owned());
        let thread = std::thread::Builder::new().name("cheevos".into());
        let work = move || {
            let Some(set) = Set::load(&sys_name, &game, &sets, dir) else { return };
            if found.send(set.runtime.reader()).is_ok() {
                set.judge(jobs, give_back, say);
            }
        };
        let worker = thread.spawn(work).map_err(|e| eprintln!("solhost: RetroAchievements: {e}")).ok()?;
        let notify = std::env::var("SOLHOST_RA_NOTIFY").as_deref() != Ok("0");
        Some(Ra { sys: sys.to_owned(), reader: None, ready, to: Some(to), free, unlocked, worker: Some(worker), notify, checked: false })
    }

    /// After an emulated frame: the frame's memory read for the set, and what has unlocked meanwhile added to
    /// what the corner is to say.
    pub fn frame(&mut self, core: &dyn Core, notices: &mut Vec<(String, String)>) {
        if self.reader.is_none() {
            self.reader = self.ready.try_recv().ok();
        }
        let (Some(reader), Some(to)) = (&mut self.reader, &self.to) else { return };
        let sys = &self.sys[..];
        // The set's first frame: the addresses it reads that the core cannot give, for the judging thread to
        // disable what reads them before it judges anything.
        let mut unreadable = (!self.checked).then(BTreeSet::new);
        // Little-endian, as rcheevos reads memory.
        let mut peek = |address: u32, bytes: u32| -> u32 {
            if let Some(unreadable) = &mut unreadable
                && !given(sys, core, address)
            {
                unreadable.insert(address);
            }
            (0..bytes).rev().fold(0, |value, i| value << 8 | u32::from(byte(sys, core, address.wrapping_add(i))))
        };
        let mut values = self.free.try_recv().unwrap_or_default();
        reader.read(&mut peek, &mut values);
        if let Some(unreadable) = unreadable {
            self.checked = true;
            if !unreadable.is_empty() {
                let _ = to.send(Job::Unreadable(unreadable));
            }
        }
        let _ = to.send(Job::Frame(values));
        self.heard(notices);
    }

    fn heard(&mut self, notices: &mut Vec<(String, String)>) {
        while let Ok((title, points, game)) = self.unlocked.try_recv() {
            if self.notify {
                notices.push(notice(&title, points, &game));
            }
        }
    }

    /// The game started again or a state loaded: what was counted towards each achievement starts over,
    /// as rcheevos does with no progress saved in the state.
    pub fn reset(&mut self) {
        if let Some(to) = &self.to {
            let _ = to.send(Job::Reset);
        }
    }
}

/// The frames sent are judged and what unlocked queued before the game ends.
impl Drop for Ra {
    fn drop(&mut self) {
        self.to = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// A set on the judging thread.
struct Set {
    runtime: Runtime,
    /// The player's folder: the account, the unlocks and the queue.
    dir: PathBuf,
    user: String,
    hash: String,
    /// The core as the user agent names it: nes/0.1.0.
    core: String,
    /// The game as RetroAchievements titles it.
    game: String,
    /// Each achievement judged: its title and its points.
    titles: HashMap<u32, (String, u32)>,
    /// The addresses the set reads that the core cannot give, once the first frame has told.
    unreadable: BTreeSet<u32>,
}

impl Set {
    /// The game's set as sold keeps it in `sets` (shared by every profile), its achievements activated but those
    /// not to judge, which the player's folder `dir` says (what the server lists as unlocked, and the queue);
    /// None without a set of this dump.
    fn load(sys: &str, game: &Path, sets: &Path, dir: PathBuf) -> Option<Set> {
        let account = fs::read_to_string(dir.join("account")).ok()?;
        let (user, _) = account.trim_end().split_once('\t')?;
        let hash = hash::file(sys, game).ok()??;
        let Some(text) = fs::read_to_string(sets.join(format!("{hash}.json"))).ok() else {
            eprintln!("solhost: RetroAchievements: no set fetched for {hash}");
            return None;
        };
        let set = api::game(&text).ok().filter(|g| g.id > 0)?;
        let mut done: BTreeSet<u32> = fs::read_to_string(dir.join("unlocks").join(set.id.to_string()))
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.trim().parse().ok())
            .collect();
        if let Ok(held) = queue::lock(&dir)
            && let Ok((waiting, _)) = queue::read(&dir, &held)
        {
            done.extend(waiting.iter().filter(|u| u.user == user && u.hash == hash).map(|u| u.achievement));
        }
        let mut runtime = Runtime::new();
        let mut titles = HashMap::new();
        for a in &set.achievements {
            // An achievement not promoted to the core set cannot be unlocked on the server; the server's
            // warnings (an emulator it does not know: no hardcore, which Sol does not offer) would be said
            // at every game.
            if !a.promoted || a.warning() || done.contains(&a.id) {
                continue;
            }
            match runtime.activate(a.id, &a.memaddr) {
                Ok(()) => drop(titles.insert(a.id, (a.title.clone(), a.points))),
                Err(e) => eprintln!("solhost: RetroAchievements: achievement {} does not parse: {e}", a.id),
            }
        }
        eprintln!("solhost: RetroAchievements: {} ({hash}), {} achievements to unlock", set.title, titles.len());
        let core = format!("{sys}/{}", env!("CARGO_PKG_VERSION"));
        Some(Set { runtime, dir, user: user.to_owned(), hash, core, game: set.title, titles, unreadable: BTreeSet::new() })
    }

    /// Disables now the achievements that read an address the core cannot give: they stay out of judging, and
    /// ids are said when `say` (once: the game starting again brings them back to waiting, and out again).
    fn disable_unreadable(&mut self, say: bool) {
        if self.unreadable.is_empty() {
            return;
        }
        let (mut disabled, unreadable) = (Vec::new(), &self.unreadable);
        let told = |e: cheevos::runtime::Event| if e.kind == EventKind::Disabled { disabled.push(e.id) };
        self.runtime.validate_addresses(|address| !unreadable.contains(&address), told);
        disabled.sort_unstable();
        for id in &disabled {
            self.titles.remove(id);
        }
        if say && !disabled.is_empty() {
            let ids: Vec<String> = disabled.iter().map(u32::to_string).collect();
            eprintln!(
                "solhost: RetroAchievements: {} achievements read memory this core does not give and are not judged: {}",
                ids.len(),
                ids.join(", ")
            );
        }
    }

    /// Judges each frame sent until the game ends.
    fn judge(mut self, jobs: Receiver<Job>, give_back: Sender<Values>, say: Sender<(String, u32, String)>) {
        let mut triggered = Vec::new();
        for job in jobs {
            match job {
                Job::Frame(values) => {
                    self.runtime.judge(&values, |e| {
                        if e.kind == EventKind::Triggered {
                            triggered.push(e.id);
                        }
                    });
                    let _ = give_back.send(values);
                    for id in triggered.drain(..) {
                        self.runtime.deactivate(id);
                        let Some((title, points)) = self.titles.remove(&id) else { continue };
                        queued(&self.dir, &self.user, &self.hash, &self.core, id, &title);
                        let _ = say.send((title, points, self.game.clone()));
                    }
                }
                Job::Reset => {
                    self.runtime.reset();
                    self.disable_unreadable(false);
                }
                Job::Unreadable(addresses) => {
                    self.unreadable = addresses;
                    self.disable_unreadable(true);
                }
                #[cfg(test)]
                Job::Settle(done) => drop(done.send(())),
            }
        }
    }
}

/// An unlock in the queue, on the card.
fn queued(dir: &Path, user: &str, hash: &str, core: &str, id: u32, title: &str) {
    let when = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let unlock = queue::Unlock {
        user: user.to_owned(),
        achievement: id,
        hardcore: false,
        hash: hash.to_owned(),
        when,
        core: core.to_owned(),
    };
    match queue::enqueue(dir, &unlock) {
        Ok(()) => eprintln!("solhost: RetroAchievements: unlocked {id}, {title}"),
        Err(e) => eprintln!("solhost: RetroAchievements: unlocked {id}, not queued: {e}"),
    }
}

/// The notification of an unlock, as the screens' (ra-unlock): Osiągnięcie: TITLE, and N pkt · GAME.
fn notice(title: &str, points: u32, game: &str) -> (String, String) {
    let what = solui::model::trf("Osiągnięcie: {0}", &[title]);
    (what, solui::model::trf("{0} pkt · {1}", &[&points.to_string(), game]))
}

/// Whether the core gives the byte at a RetroAchievements address: the console's map leads to memory, not to
/// registers or nowhere, and the core has a byte there (`byte` reads anything else as 0).
fn given(sys: &str, core: &dyn Core, address: u32) -> bool {
    match consoles::real(sys, address) {
        Some((real, kind)) if !matches!(kind, Kind::HardwareController | Kind::Unused) => core.peek(real).is_some(),
        _ => false,
    }
}

/// A byte of RetroAchievements' address space: the core's memory where the console's map leads, 0 where
/// it leads nowhere or to registers, which are not read.
fn byte(sys: &str, core: &dyn Core, address: u32) -> u8 {
    match consoles::real(sys, address) {
        Some((real, kind)) if !matches!(kind, Kind::HardwareController | Kind::Unused) => core.peek(real).unwrap_or(0),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A core of plain RAM at real addresses 0x0000-0x07FF, as the NES's.
    struct Ram([u8; 0x800]);

    impl Core for Ram {
        fn size(&self) -> (usize, usize) {
            (1, 1)
        }
        fn run_frame(&mut self, _pad: u32) {}
        fn picture(&self, _out: &mut [u16]) {}
        fn audio(&self) -> (&[i16], bool) {
            (&[], false)
        }
        fn save_state(&self) -> Vec<u8> {
            Vec::new()
        }
        fn load_state(&mut self, _data: &[u8]) -> Result<(), String> {
            Ok(())
        }
        fn sram(&self) -> Option<Vec<u8>> {
            None
        }
        fn load_sram(&mut self, _data: &[u8]) {}
        fn peek(&self, real: u32) -> Option<u8> {
            self.0.get(real as usize).copied()
        }
    }

    impl Ra {
        /// Until the set is loaded.
        fn loaded(&mut self) {
            let reader = self.ready.recv_timeout(std::time::Duration::from_secs(10)).expect("the set");
            self.reader = Some(reader);
        }

        /// Until what was sent is judged, then what unlocked.
        fn settle(&mut self, notices: &mut Vec<(String, String)>) {
            let (done, wait) = channel();
            self.to.as_ref().unwrap().send(Job::Settle(done)).unwrap();
            wait.recv().unwrap();
            self.heard(notices);
        }
    }

    /// A logged-in player, a NES game's file and its set as sold keeps them; an achievement already
    /// unlocked on the server is not judged, a new one is queued once and said in the corner.
    #[test]
    fn an_unlock_is_queued_and_said() {
        let data = std::env::temp_dir().join(format!("solhost-ra-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        let (sets, ra) = (data.join("ra/games"), data.join("users/1/ra"));
        fs::create_dir_all(&sets).unwrap();
        fs::create_dir_all(ra.join("unlocks")).unwrap();
        fs::write(ra.join("account"), "Player\tt0k\n").unwrap();
        let game = data.join("game.nes");
        let rom: Vec<u8> = [&b"NES\x1a"[..], &[0; 12], &[1; 64]].concat();
        fs::write(&game, &rom).unwrap();
        let hash = hash::bytes("nes", &rom).unwrap();
        let set = concat!(
            r#"{"Success":true,"GameId":42,"Title":"A Game","Sets":[{"Achievements":["#,
            r#"{"ID":11,"Title":"Five","MemAddr":"0xH0810=5","Points":10,"Flags":3},"#,
            r#"{"ID":12,"Title":"Had it","MemAddr":"0xH0010=5","Points":5,"Flags":3},"#,
            r#"{"ID":13,"Title":"Unofficial","MemAddr":"0xH0010=5","Points":5,"Flags":5},"#,
            r#"{"ID":101000001,"Title":"Warning","MemAddr":"1=1.300.","Points":0,"Flags":3}]}]}"#
        );
        fs::write(sets.join(format!("{hash}.json")), set).unwrap();
        fs::write(ra.join("unlocks/42"), "12\n").unwrap();
        assert_eq!(Set::load("nes", &game, &sets, ra.clone()).unwrap().titles.len(), 1);

        let mut playing = Ra::start("nes", &game, &data, &ra).expect("logged in");
        playing.loaded();
        let mut core = Ram([0; 0x800]);
        let mut notices = Vec::new();
        playing.frame(&core, &mut notices);
        playing.settle(&mut notices);
        assert!(notices.is_empty());
        // $0810 mirrors $0010.
        core.0[0x10] = 5;
        playing.frame(&core, &mut notices);
        playing.frame(&core, &mut notices);
        playing.settle(&mut notices);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].0.contains("Five") && notices[0].1.contains("10") && notices[0].1.contains("A Game"), "{notices:?}");
        drop(playing);
        let held = queue::lock(&ra).unwrap();
        let (waiting, _) = queue::read(&ra, &held).unwrap();
        drop(held);
        assert_eq!(waiting.len(), 1);
        assert_eq!((waiting[0].achievement, &waiting[0].hash[..], &waiting[0].core[..]), (11, &hash[..], "nes/0.1.0"));
        // Started again: the queued one is not judged again.
        assert!(Set::load("nes", &game, &sets, ra.clone()).unwrap().titles.is_empty());
        // Not logged in, or a console without a map: nothing starts.
        fs::remove_file(ra.join("account")).unwrap();
        assert!(Ra::start("nes", &game, &data, &ra).is_none());
        assert!(Ra::start("pico8", &game, &data, &ra).is_none());
        fs::remove_dir_all(&data).unwrap();
    }

    /// An achievement that reads memory the core does not give (here cartridge RAM at $6000, a core of plain RAM
    /// with none) is not judged, before and after the game starts again, or its guard on that read as 0 would
    /// let it unlock; the one beside it unlocks as before.
    #[test]
    fn an_achievement_reading_memory_the_core_lacks_is_not_judged() {
        let data = std::env::temp_dir().join(format!("solhost-ra-unreadable-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        let (sets, ra) = (data.join("ra/games"), data.join("users/1/ra"));
        fs::create_dir_all(&sets).unwrap();
        fs::create_dir_all(&ra).unwrap();
        fs::write(ra.join("account"), "Player\tt0k\n").unwrap();
        let game = data.join("game.nes");
        let rom: Vec<u8> = [&b"NES\x1a"[..], &[0; 12], &[1; 64]].concat();
        fs::write(&game, &rom).unwrap();
        let hash = hash::bytes("nes", &rom).unwrap();
        let set = concat!(
            r#"{"Success":true,"GameId":42,"Title":"A Game","Sets":[{"Achievements":["#,
            r#"{"ID":21,"Title":"Guarded","MemAddr":"0xH0010=5_0xH6000=0","Points":10,"Flags":3},"#,
            r#"{"ID":22,"Title":"Plain","MemAddr":"0xH0010=5","Points":5,"Flags":3}]}]}"#
        );
        fs::write(sets.join(format!("{hash}.json")), set).unwrap();
        let mut playing = Ra::start("nes", &game, &data, &ra).expect("logged in");
        playing.loaded();
        let mut core = Ram([0; 0x800]);
        let mut notices = Vec::new();
        playing.frame(&core, &mut notices);
        // Started again: both wait for a false frame, and only the plain one is judged again.
        playing.reset();
        playing.frame(&core, &mut notices);
        core.0[0x10] = 5;
        playing.frame(&core, &mut notices);
        playing.frame(&core, &mut notices);
        playing.settle(&mut notices);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].0.contains("Plain"), "{notices:?}");
        drop(playing);
        let held = queue::lock(&ra).unwrap();
        let (waiting, _) = queue::read(&ra, &held).unwrap();
        drop(held);
        assert_eq!(waiting.iter().map(|u| u.achievement).collect::<Vec<_>>(), [22]);
        fs::remove_dir_all(&data).unwrap();
    }

    /// Every frame is judged, however far behind the thread falls, and ending the game waits for them: the
    /// unlock on the last frame sent is queued.
    #[test]
    fn no_frame_goes_unjudged() {
        let data = std::env::temp_dir().join(format!("solhost-ra-frames-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        let (sets, ra) = (data.join("ra/games"), data.join("users/1/ra"));
        fs::create_dir_all(&sets).unwrap();
        fs::create_dir_all(&ra).unwrap();
        fs::write(ra.join("account"), "Player\tt0k\n").unwrap();
        let game = data.join("game.gb");
        fs::write(&game, [2u8; 64]).unwrap();
        let hash = hash::bytes("gb", &[2u8; 64]).unwrap();
        // True for 500 frames, counted by the thread frame by frame.
        let set = r#"{"Success":true,"GameId":7,"Sets":[{"Achievements":[{"ID":1,"Title":"T","MemAddr":"0xHc000=1.500.","Points":1,"Flags":3}]}]}"#;
        fs::write(sets.join(format!("{hash}.json")), set).unwrap();

        struct Wram(u8);
        impl Core for Wram {
            fn size(&self) -> (usize, usize) {
                (1, 1)
            }
            fn run_frame(&mut self, _pad: u32) {}
            fn picture(&self, _out: &mut [u16]) {}
            fn audio(&self) -> (&[i16], bool) {
                (&[], false)
            }
            fn save_state(&self) -> Vec<u8> {
                Vec::new()
            }
            fn load_state(&mut self, _data: &[u8]) -> Result<(), String> {
                Ok(())
            }
            fn sram(&self) -> Option<Vec<u8>> {
                None
            }
            fn load_sram(&mut self, _data: &[u8]) {}
            fn peek(&self, real: u32) -> Option<u8> {
                Some(if real == 0xc000 { self.0 } else { 0 })
            }
        }
        let mut playing = Ra::start("gb", &game, &data, &ra).expect("logged in");
        playing.loaded();
        let mut notices = Vec::new();
        // False for a frame first, as an achievement must be, then 500 true.
        playing.frame(&Wram(0), &mut notices);
        for _ in 0..500 {
            playing.frame(&Wram(1), &mut notices);
        }
        drop(playing);
        let held = queue::lock(&ra).unwrap();
        assert_eq!(queue::read(&ra, &held).unwrap().0.len(), 1);
        drop(held);
        fs::remove_dir_all(&data).unwrap();
    }

    /// The cached set is the console's, one for every profile; the account, the unlocks earned and the queue are
    /// one player's. Two profiles judge the same set with their own lists, and an unlock goes to the queue of
    /// the profile that earned it, never to the console's folder. Nothing is read from where the old layout
    /// kept it.
    #[test]
    fn the_set_is_shared_and_the_players_state_is_the_profiles() {
        let data = std::env::temp_dir().join(format!("solhost-ra-profiles-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data);
        let sets = data.join("ra/games");
        let (first, second, third) = (data.join("users/1/ra"), data.join("users/2/ra"), data.join("users/3/ra"));
        for own in [&first, &second] {
            fs::create_dir_all(own.join("unlocks")).unwrap();
        }
        fs::create_dir_all(&sets).unwrap();
        fs::write(first.join("account"), "Ania\tt0k\n").unwrap();
        fs::write(second.join("account"), "Bartek\tt1k\n").unwrap();
        // Each has earned one of the two achievements.
        fs::write(first.join("unlocks/42"), "11\n").unwrap();
        fs::write(second.join("unlocks/42"), "12\n").unwrap();
        let game = data.join("game.nes");
        let rom: Vec<u8> = [&b"NES\x1a"[..], &[0; 12], &[1; 64]].concat();
        fs::write(&game, &rom).unwrap();
        let hash = hash::bytes("nes", &rom).unwrap();
        let set = concat!(
            r#"{"Success":true,"GameId":42,"Title":"A Game","Sets":[{"Achievements":["#,
            r#"{"ID":11,"Title":"Eleven","MemAddr":"0xH0010=5","Points":10,"Flags":3},"#,
            r#"{"ID":12,"Title":"Twelve","MemAddr":"0xH0010=5","Points":5,"Flags":3}]}]}"#
        );
        fs::write(sets.join(format!("{hash}.json")), set).unwrap();
        let judged = |own: &Path| {
            let titles = Set::load("nes", &game, &sets, own.to_owned()).unwrap().titles;
            let mut ids: Vec<u32> = titles.keys().copied().collect();
            ids.sort_unstable();
            ids
        };
        assert_eq!((judged(&first), judged(&second)), (vec![12], vec![11]));

        // The second player earns theirs: it is queued under them, for their account.
        let mut playing = Ra::start("nes", &game, &data, &second).expect("logged in");
        playing.loaded();
        let mut core = Ram([0; 0x800]);
        let mut notices = Vec::new();
        playing.frame(&core, &mut notices);
        core.0[0x10] = 5;
        playing.frame(&core, &mut notices);
        playing.frame(&core, &mut notices);
        playing.settle(&mut notices);
        assert_eq!(notices.len(), 1, "{notices:?}");
        assert!(notices[0].0.contains("Eleven"), "{notices:?}");
        drop(playing);
        let held = queue::lock(&second).unwrap();
        let (waiting, _) = queue::read(&second, &held).unwrap();
        drop(held);
        assert_eq!(waiting.iter().map(|u| (&u.user[..], u.achievement)).collect::<Vec<_>>(), [("Bartek", 11)]);
        assert!(!first.join("queue").exists() && !data.join("ra/queue").exists());
        assert_eq!(judged(&second), Vec::<u32>::new(), "the queue is the second player's own");
        assert_eq!(judged(&first), [12], "and not the first's");

        // The old places hold nothing for a profile: an account or a set where /data/ra kept them is not one.
        fs::write(data.join("ra/account"), "Old\ttok\n").unwrap();
        fs::create_dir_all(third.join("games")).unwrap();
        fs::write(third.join("games").join(format!("{hash}.json")), set).unwrap();
        assert!(Ra::start("nes", &game, &data, &third).is_none(), "no account of its own");
        fs::write(third.join("account"), "Cezary\ttok\n").unwrap();
        assert!(Set::load("nes", &game, &sets.join("none"), third.clone()).is_none(), "the set is the console's");
        fs::remove_dir_all(&data).unwrap();
    }
}
