//! The games on the card (/games, exFAT, filled from any computer): each
//! console's folder, as the setup's tree names it, its game files by their
//! extension, titles from their No-Intro or Redump names, the newest for
//! Start. Names only: no checksums or game database yet (docs/core.md); the
//! host's PlayStation has a BIOS of its own. With the game host's saves
//! (/data/saves, docs/ui.md) it knows the games played, last first, how
//! long, and their Quick Resume frames.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

use crate::fixture::Game;
use crate::model::{self, Catalog, SYSTEMS};

/// Each console's folder (the setup's tree, first) and the other names
/// people give it: the emulators' Pi has psx.
const FOLDERS: [(&str, &[&str]); 32] = [
    ("nes", &["nes", "famicom"]),
    ("snes", &["snes", "sfc", "superfamicom"]),
    ("md", &["md", "megadrive", "genesis"]),
    ("sms", &["sms", "mastersystem", "master-system"]),
    ("gb", &["gb", "gameboy"]),
    ("gbc", &["gbc", "gameboycolor"]),
    ("gba", &["gba", "gameboyadvance"]),
    ("gg", &["gg", "gamegear", "game-gear"]),
    ("nds", &["nds"]),
    ("ps1", &["ps1", "psx", "playstation"]),
    ("ps2", &["ps2", "playstation2", "playstation 2"]),
    ("psp", &["psp"]),
    ("n64", &["n64"]),
    ("pce", &["pce", "pcengine", "tg16"]),
    ("saturn", &["saturn", "segasaturn"]),
    ("gamecube", &["gamecube", "gc", "ngc"]),
    ("xbox", &["xbox"]),
    ("dc", &["dc", "dreamcast"]),
    ("sg1000", &["sg1000", "sg-1000"]),
    ("sgx", &["sgx", "supergrafx"]),
    ("a2600", &["a2600", "atari2600", "atari-2600"]),
    ("segacd", &["segacd", "mega-cd", "megacd", "sega-cd"]),
    ("mars", &["mars", "32x", "sega32x"]),
    ("pcecd", &["pcecd", "pcenginecd", "tgcd", "pce-cd"]),
    ("neogeo", &["neogeo", "neo-geo", "aes"]),
    ("a7800", &["a7800", "atari7800", "atari-7800"]),
    ("lynx", &["lynx", "atarilynx", "atari-lynx"]),
    ("ws", &["ws", "wsc", "wonderswan", "wonderswancolor"]),
    ("vb", &["vb", "virtualboy", "virtual-boy"]),
    ("n3ds", &["n3ds", "3ds", "nintendo3ds"]),
    ("wii", &["wii", "nintendowii", "nintendo-wii"]),
    ("pico8", &["pico8", "pico-8", "p8"]),
];

/// A console's folder on the card, as the setup's tree names it.
pub fn folder(sys: &str) -> Option<&'static str> {
    FOLDERS.iter().find(|(id, _)| *id == sys).map(|(_, names)| names[0])
}

/// The consoles' folders as the card has them, on a console's run (psx
/// where the card has that rather than ps1), else as the setup names them;
/// and whether a card is open.
pub fn card_folders() -> (Vec<String>, bool) {
    let dir = DIR.lock().unwrap().clone();
    let on_card = |names: &[&str]| {
        let dir = dir.as_ref()?;
        names.iter().find(|n| dir.join(n).is_dir()).map(|n| n.to_string())
    };
    let folders = FOLDERS.iter().map(|(_, names)| on_card(names).unwrap_or_else(|| names[0].to_owned())).collect();
    (folders, dir.is_some())
}

/// The files a console's games come in, its own first; a disc's .bin tracks
/// are not games, its .cue is. A cartridge's game may also be in an archive
/// (is_archive).
const EXTENSIONS: [(&str, &[&str]); 32] = [
    ("nes", &["nes"]),
    ("snes", &["sfc", "smc", "swc", "fig", "st", "bs"]),
    ("md", &["md", "gen", "smd", "bin"]),
    ("sms", &["sms"]),
    ("gb", &["gb", "sgb", "gbc"]),
    ("gbc", &["gbc", "cgb", "gb"]),
    ("gba", &["gba", "agb"]),
    ("gg", &["gg"]),
    ("nds", &["nds", "srl"]),
    ("ps1", &["chd", "cue", "pbp", "m3u", "iso", "img", "mdf"]),
    ("ps2", &["iso", "chd", "elf"]),
    ("psp", &["iso"]),
    ("n64", &["z64", "n64", "v64", "u64"]),
    ("pce", &["pce"]),
    ("saturn", &["iso", "bin", "chd"]),
    ("gamecube", &["gcm", "rvz", "iso"]),
    ("xbox", &["xbe", "iso", "xiso"]),
    ("dc", &["chd"]),
    ("sg1000", &["sg"]),
    ("sgx", &["sgx"]),
    ("a2600", &["a26"]),
    ("segacd", &["scd", "iso", "bin", "img"]),
    ("mars", &["32x", "bin"]),
    ("pcecd", &["pcecd", "iso"]),
    ("neogeo", &["neo"]),
    ("a7800", &["a78"]),
    ("lynx", &["lyx", "o"]),
    ("ws", &["ws", "wsc"]),
    ("vb", &["vb", "vboy"]),
    ("n3ds", &["3dsx"]),
    ("wii", &["dol"]),
    // A cartridge has two extensions: Celeste.p8.png (a plain .png is none).
    ("pico8", &["p8.png", "p8"]),
];

/// Whether a file is a game with one of these extensions: by the end of its
/// name, as sold's games::is_game.
fn is_game(exts: &[&str], file: &str) -> bool {
    let file = file.to_lowercase();
    exts.iter().any(|e| file.len() > e.len() + 1 && file.ends_with(e) && file.as_bytes()[file.len() - e.len() - 1] == b'.')
}

/// The files a console's games come in, for the game host's test that they
/// are those it can take out of an archive.
pub fn extensions(sys: &str) -> Option<&'static [&'static str]> {
    EXTENSIONS.iter().find(|(s, _)| *s == sys).map(|(_, exts)| *exts)
}

/// These names in saves/psp are shared by all the profile's PSP games. They cannot also
/// name the folder the game host creates for an individual disc's play time.
pub fn reserved_psp_stem(stem: &str) -> bool {
    stem.eq_ignore_ascii_case("memory-stick") || stem.eq_ignore_ascii_case("console-key")
}

/// Slot A is one file in saves/gamecube, beside the individual games' directories.
pub fn reserved_gamecube_stem(stem: &str) -> bool {
    stem.eq_ignore_ascii_case("card-a.raw")
}

/// Discs are read directly from the image. Systems with metadata tables use the disc serial.
pub(crate) fn disc_system(sys: &str) -> bool {
    matches!(sys, "ps1" | "ps2" | "xbox" | "psp" | "saturn" | "gamecube" | "dc" | "segacd" | "pcecd")
}

/// Whether a file is an archive a cartridge may be in, by its name: as
/// emu/archive's is_archive, which the game host opens it with. A later part
/// of a set (x.part2.rar) is not one.
pub fn is_archive(file: &str) -> bool {
    let file = file.to_lowercase();
    let part = file.strip_suffix(".rar").and_then(|stem| stem.rsplit_once(".part"));
    is_game(&["zip", "rar", "7z"], &file) && !part.is_some_and(|(_, part)| part.parse::<u32>().is_ok_and(|n| n > 1))
}

/// The .bin files a folder's .cue files name, its discs' tracks: as sold's
/// games::named_tracks.
fn cue_tracks(dir: &Path) -> Vec<String> {
    let cue = |entry: fs::DirEntry| Some(entry.path()).filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("cue")));
    let sheets = fs::read_dir(dir).into_iter().flatten().flatten().filter_map(cue).filter_map(|path| fs::read(path).ok());
    let names = |sheet: Vec<u8>| -> Vec<String> {
        let sheet = String::from_utf8_lossy(&sheet[..sheet.len().min(64 << 10)]).into_owned();
        sheet.lines().filter_map(|l| l.trim().strip_prefix("FILE ")?.split('"').nth(1).map(str::to_owned)).collect()
    };
    sheets.flat_map(names).collect()
}

/// Whether a file in the PlayStation's folder is a disc all by itself, a .bin
/// that no .cue names and whose name does not say it is a track. The card does
/// not tell GAME.BIN from Game.bin, and a .cue may name a track by a path.
fn lone_bin(file: &str, named: &[String]) -> bool {
    let low = file.to_lowercase();
    low.ends_with(".bin") && !low.contains("(track ") && !named.iter().any(|t| last_part(t).eq_ignore_ascii_case(file))
}

/// The file a path names: what follows its last / or \.
fn last_part(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// Start shows this many of the games added last.
const NEW: usize = 7;

/// The card's games folder, once a console's run has one: a rescan reads it
/// again.
static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The game host's saves, once a console's run has them.
static SAVES: Mutex<Option<PathBuf>> = Mutex::new(None);

/// The games hidden from the library (/data/hidden, which the web panel
/// writes: console and file name a line), once a console's run has it.
static HIDDEN: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Leaves out the games the file lists from now on.
pub fn use_hidden(path: &Path) {
    *HIDDEN.lock().unwrap() = Some(path.to_owned());
}

/// Start shows this many of the games played.
const RECENT: usize = 8;

/// Knows the games played from the game host's saves under root (the
/// console's /data/saves) from now on.
pub fn use_saves(root: &Path) {
    *SAVES.lock().unwrap() = Some(root.to_owned());
    played();
}

/// A game of the card's saves' directory, as the host names it: the
/// console, then the file's name without its extension.
pub fn saves_dir(sys: &str, title: &str) -> Option<PathBuf> {
    let root = SAVES.lock().unwrap().clone()?;
    let file = model::file_of(sys, title)?;
    Some(root.join(sys).join(file.file_stem()?))
}

/// A card's game's saves in conflict with the cloud's (sold cloud sync
/// keeps the cloud's version beside its own as <file>.cloud): their paths
/// as sold names them, console/game/file.
pub fn conflicts(sys: &str, title: &str) -> Vec<String> {
    let Some(dir) = saves_dir(sys, title) else { return Vec::new() };
    let game = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut paths: Vec<String> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_suffix(".cloud").map(|f| format!("{sys}/{game}/{f}")))
        .collect();
    paths.sort();
    paths
}

/// The games played again, after a game (or once the saves are known).
pub fn played() {
    let mut catalog = Catalog::clone(&model::catalog());
    if catalog.files.is_empty() {
        return;
    }
    catalog.recent = kept_recent(recent(&catalog.files), catalog.recent);
    (catalog.played, catalog.activity) = (played_all(&catalog.files), activity(&catalog.files));
    show(catalog);
}

/// Shows a catalog, unless it is the one shown: a scan that finds the card as it was costs nothing.
fn show(catalog: Catalog) {
    if !same_catalog(&model::catalog(), &catalog) {
        model::set_catalog(catalog);
    }
}

/// Whether two catalogs tell the screens the same.
fn same_catalog(a: &Catalog, b: &Catalog) -> bool {
    let same_list = |(ida, a): &(&str, &[Game]), (idb, b): &(&str, &[Game])| {
        ida == idb && (std::ptr::eq(*a, *b) || a.len() == b.len() && a.iter().zip(*b).all(|(a, b)| same_game(a, b)))
    };
    a.systems.len() == b.systems.len()
        && a.systems.iter().zip(&b.systems).all(|(a, b)| same_list(a, b))
        && a.new == b.new
        && a.files == b.files
        && same_recents(a.recent, b.recent)
        && a.space == b.space
        && a.played == b.played
        && a.activity == b.activity
}

fn same_recents(a: &[model::Recent], b: &[model::Recent]) -> bool {
    let same = |a: &model::Recent, b: &model::Recent| {
        (a.title, a.sys, a.qr, a.ram, a.play, a.load, a.ms, a.seed, a.frame) == (b.title, b.sys, b.qr, b.ram, b.play, b.load, b.ms, b.seed, b.frame)
    };
    std::ptr::eq(a, b) || a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same(a, b))
}

/// The list of the games played for the catalog: the one the catalog has when it tells the same, else this
/// one, which stays for the run (Start holds its cards by reference), so a scan that finds nothing new leaks
/// nothing.
fn kept_recent(fresh: Vec<model::Recent>, old: &'static [model::Recent]) -> &'static [model::Recent] {
    if same_recents(&fresh, old) { old } else { Box::leak(fresh.into_boxed_slice()) }
}

fn same_game(a: &Game, b: &Game) -> bool {
    let key = |g: &Game| (g.title, g.name, g.img, g.year, g.dev, g.publisher, g.genre, g.players, g.snap, g.rank, g.about);
    key(a) == key(b)
}

/// A string for the rest of the run, the same one for the same text: the screens hold the games' texts as
/// &'static str, and a scan follows every upload and every game, so each scan taking its own copies would
/// grow without end.
pub(crate) fn intern(text: &str) -> &'static str {
    static STRINGS: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    if text.is_empty() {
        return "";
    }
    let mut strings = STRINGS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&seen) = strings.get(text) {
        return seen;
    }
    let leaked: &'static str = Box::leak(text.to_owned().into_boxed_str());
    strings.insert(leaked);
    leaked
}

/// Every game on the card the host keeps a play time of, and its seconds.
fn played_all(files: &[(&'static str, &'static str, PathBuf)]) -> Vec<(&'static str, &'static str, u64)> {
    let Some(root) = SAVES.lock().unwrap().clone() else {
        return Vec::new();
    };
    let secs = |sys: &str, file: &Path| -> Option<u64> {
        fs::read_to_string(root.join(sys).join(file.file_stem()?).join("time")).ok()?.trim().parse().ok()
    };
    files.iter().filter_map(|&(sys, title, ref file)| Some((sys, title, secs(sys, file)?))).collect()
}

/// The sessions of the console's activity log (/data/activity, beside the
/// saves, the game host's) of games on the card; a line a power cut left
/// half written, or of a game gone, is skipped.
fn activity(files: &[(&'static str, &'static str, PathBuf)]) -> Vec<model::Session> {
    let Some(root) = SAVES.lock().unwrap().clone() else {
        return Vec::new();
    };
    let Some(log) = root.parent().and_then(|data| fs::read_to_string(data.join("activity")).ok()) else {
        return Vec::new();
    };
    let by_file: HashMap<(String, String), (&'static str, &'static str)> = files
        .iter()
        .filter_map(|&(sys, title, ref file)| Some(((sys.to_owned(), file.file_stem()?.to_string_lossy().into_owned()), (sys, title))))
        .collect();
    let session = |line: &str| -> Option<model::Session> {
        let mut f = line.split('\t');
        let (end, secs) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?);
        let key = (f.next()?.to_owned(), f.next()?.to_owned());
        let &(sys, title) = by_file.get(&key)?;
        Some(model::Session { sys, title, end, secs })
    };
    log.lines().filter_map(session).collect()
}

/// The card's games the host keeps saves of, the last played first: how
/// long each was played, and its Quick Resume with its frame.
fn recent(files: &[(&'static str, &'static str, PathBuf)]) -> Vec<model::Recent> {
    let Some(root) = SAVES.lock().unwrap().clone() else {
        return Vec::new();
    };
    let mut played: Vec<(SystemTime, model::Recent)> = files
        .iter()
        .filter_map(|&(sys, title, ref file)| {
            let dir = root.join(sys).join(file.file_stem()?);
            let time = dir.join("time");
            let secs: u64 = fs::read_to_string(&time).ok()?.trim().parse().ok()?;
            let when = fs::metadata(&time).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
            let supported = model::supports_states(sys);
            let qr = supported && dir.join("qr").exists();
            let frame = if supported {
                let shot = dir.join("qr.ppm");
                model::ppm_head(&shot).map(|(size, _)| (intern(&shot.display().to_string()), size))
            } else {
                None
            };
            let play = intern(&model::played(secs));
            let (load, ms, seed) = ("poniżej 1 s", 600, 0);
            let recent = model::Recent { title, sys, qr, ram: false, play, load, ms, seed, frame };
            Some((when, recent))
        })
        .collect();
    played.sort_by(|a, b| b.0.cmp(&a.0));
    played.into_iter().take(RECENT).map(|(_, r)| r).collect()
}

/// Reads the games in dir and shows them from now on (instead of the
/// mockup's).
pub fn open(dir: &Path) {
    *DIR.lock().unwrap() = Some(dir.to_owned());
    show(scan(dir));
}

/// Reads the card's games again (the disk or the card came back), when a
/// console's run has opened them: whether it did. The mockup's stay as
/// they are.
pub fn rescan() -> bool {
    let dir = DIR.lock().unwrap().clone();
    dir.map(|dir| show(scan(&dir))).is_some()
}

/// The games in a games folder; none when it cannot be read.
pub fn scan(dir: &Path) -> Catalog {
    scan_after(dir, &model::catalog())
}

/// The games in a games folder, a console's list the one before's when it is the same games.
fn scan_after(dir: &Path, before: &Catalog) -> Catalog {
    let hidden = HIDDEN.lock().unwrap().as_ref().and_then(|p| fs::read_to_string(p).ok()).unwrap_or_default();
    let hidden: Vec<(&str, &str)> = hidden.lines().filter_map(|l| l.split_once('\t')).collect();
    let mut found: Vec<(&'static str, String, String, SystemTime, PathBuf)> = Vec::new();
    let mut metas: Vec<Meta> = Vec::new();
    // Where each game's box art is: its console folder's media/boxart.
    let mut arts: Vec<PathBuf> = Vec::new();
    for folder in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = folder.file_name().to_string_lossy().to_lowercase();
        if !folder.path().is_dir() {
            continue;
        }
        let Some(&(sys, _)) = FOLDERS.iter().find(|(_, names)| names.contains(&name.as_str())) else {
            continue;
        };
        let extensions = EXTENSIONS.iter().find(|(s, _)| *s == sys).map_or(&[][..], |(_, e)| e);
        let known = known(&folder.path());
        let named = if sys == "ps1" { cue_tracks(&folder.path()) } else { Vec::new() };
        for (file, added) in files(&folder.path()) {
            let Some((stem, _)) = file.rsplit_once('.') else {
                continue;
            };
            if sys == "psp" && reserved_psp_stem(stem) {
                continue;
            }
            if sys == "gamecube" && reserved_gamecube_stem(stem) {
                continue;
            }
            // Discs and large DS cards are read directly from the file.
            let archived = sys != "nds" && !disc_system(sys) && is_archive(&file);
            let lone = sys == "ps1" && lone_bin(&file, &named);
            if (is_game(extensions, &file) || archived || lone) && !hidden.contains(&(sys, stem)) {
                // The title from the name the tables know it by, else from the file's
                // (a PICO-8 cartridge's without its .p8).
                let meta = known.get(&file).cloned().unwrap_or_default();
                let plain = stem.strip_suffix(".p8").or_else(|| stem.strip_suffix(".P8")).unwrap_or(stem);
                let title = title_or(&meta, plain);
                found.push((sys, title, stem.to_owned(), added, folder.path().join(&file)));
                metas.push(meta);
                arts.push(folder.path().join("media/boxart"));
            }
        }
        // A PlayStation game in a folder of its own (its discs): known in the console folder's
        // games.tsv as Folder/File, its pictures in the console folder's media, else the folder's name.
        if sys == "ps1" {
            for (dir, file, added) in disc_folders(&folder.path()) {
                let stem = file.rsplit_once('.').map_or(&file[..], |(stem, _)| stem);
                if !hidden.contains(&(sys, stem)) {
                    let meta = known.get(&format!("{dir}/{file}")).cloned().unwrap_or_default();
                    let title = title_or(&meta, &dir);
                    found.push((sys, title, stem.to_owned(), added, folder.path().join(&dir).join(&file)));
                    metas.push(meta);
                    arts.push(folder.path().join("media/boxart"));
                }
            }
        }
    }

    // A title two files of one console share (two regions) is told apart by
    // the whole name: the screens find a game by its console and title.
    let shared: Vec<(&str, String)> = found
        .iter()
        .filter(|(sys, title, ..)| found.iter().filter(|(s, t, ..)| s == sys && t == title).count() > 1)
        .map(|(sys, title, ..)| (*sys, title.clone()))
        .collect();
    for (sys, title, name, ..) in &mut found {
        if shared.contains(&(*sys, title.clone())) {
            title.clone_from(name);
        }
    }

    let mut order: Vec<usize> = (0..found.len()).collect();
    order.sort_by(|&a, &b| polish(&found[a].1).cmp(&polish(&found[b].1)));
    let mut rank = vec![0u16; found.len()];
    for (place, &i) in order.iter().enumerate() {
        rank[i] = place as u16;
    }
    let mut newest: Vec<usize> = (0..found.len()).collect();
    newest.sort_by(|&a, &b| found[b].3.cmp(&found[a].3).then_with(|| rank[a].cmp(&rank[b])));

    let mut games: Vec<(&'static str, Game, usize)> = Vec::new();
    let mut files = Vec::new();
    let mut known = Vec::new();
    for (i, (sys, title, name, _, file)) in found.iter().enumerate() {
        // Its box art in its console folder, by the file's name: fetched by
        // sold covers, or one's own from a computer.
        let art = ["png", "webp"].iter().map(|ext| arts[i].join(format!("{name}.{ext}"))).find(|a| a.is_file());
        // A PICO-8 cartridge is a picture of itself, its label on it.
        let art = art.or_else(|| (*sys == "pico8" && is_game(&["p8.png"], &file.to_string_lossy())).then(|| file.clone()));
        // What else of it sold covers fetched: its title screen, then a frame of play.
        let shots = ["title", "snap"].iter().filter_map(|kind| {
            let dir = arts[i].with_file_name(kind);
            ["png", "webp"].iter().map(|ext| dir.join(format!("{name}.{ext}"))).find(|p| p.is_file())
        });
        let shots = shots.map(|p| p.to_string_lossy().into_owned()).collect();
        let meta = &metas[i];
        let game = Game {
            title: intern(title),
            name: intern(name),
            img: art.map_or("", |art| intern(&art.to_string_lossy())),
            year: meta.year,
            dev: intern(&meta.dev),
            publisher: intern(&meta.publisher),
            genre: intern(&meta.genre),
            players: meta.players,
            snap: None,
            rank: rank[i],
            about: (!meta.about.is_empty()).then(|| intern(&meta.about)),
        };
        let facts = Known { known: !meta.name.is_empty(), about_source: meta.about_source.clone(), chosen: meta.chosen, shots };
        known.push((*sys, game.title, facts));
        files.push((*sys, game.title, file.clone()));
        games.push((sys, game, i));
    }
    let new = newest.iter().take(NEW).map(|&i| (games[i].1.title, games[i].0)).collect();
    let mut lists: Vec<Vec<Game>> = SYSTEMS.iter().map(|_| Vec::new()).collect();
    for (sys, game, _) in games {
        lists[SYSTEMS.iter().position(|s| s.id == sys).unwrap()].push(game);
    }
    let systems = SYSTEMS
        .iter()
        .zip(lists)
        .map(|(s, list)| {
            let old = before.systems.iter().find(|(id, _)| *id == s.id).map(|(_, games)| *games);
            let games = match old {
                Some(old) if old.len() == list.len() && old.iter().zip(&list).all(|(a, b)| same_game(a, b)) => old,
                _ => &*Box::leak(list.into_boxed_slice()),
            };
            (s.id, games)
        })
        .collect();
    let recent = kept_recent(recent(&files), before.recent);
    let space = rustix::fs::statvfs(dir).ok().map(|st| (st.f_bavail * st.f_frsize, st.f_blocks * st.f_frsize));
    *KNOWN.lock().unwrap() = known;
    let (played, activity) = (played_all(&files), activity(&files));
    Catalog { systems, new, files, recent, space, played, activity }
}

/// What the console's game tables know of a game (sold games, in its
/// folder's media/games.tsv): the name it is known by, and its facts.
#[derive(Clone, Debug, Default, PartialEq)]
struct Meta {
    name: String,
    year: u16,
    dev: String,
    publisher: String,
    genre: String,
    players: u8,
    about: String,
    about_source: String,
    chosen: bool,
    /// What the owner titled it, over what its name gives.
    title: String,
}

/// A game's title: the owner's, else from the name the tables know it by, else from its file's.
fn title_or(meta: &Meta, plain: &str) -> String {
    if !meta.title.is_empty() {
        return meta.title.clone();
    }
    title_of(if meta.name.is_empty() { plain } else { &meta.name })
}

/// What the screens tell of a card's game besides its facts: whether the
/// tables know it, and where its description came from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Known {
    pub known: bool,
    /// libretro, gametdb or launchbox; "" in a games.tsv from before it said.
    pub about_source: String,
    /// Matched by hand (sold games choose): to a game of the tables, or to none.
    pub chosen: bool,
    /// Its title screen and a frame of play, those it has: files on the card.
    pub shots: Vec<String>,
}

/// The card's games' Known, by console and title, from the last scan.
static KNOWN: Mutex<Vec<(&'static str, &'static str, Known)>> = Mutex::new(Vec::new());

/// What the tables know of a card's game; None for the mockup's.
pub fn known_of(sys: &str, title: &str) -> Option<Known> {
    KNOWN.lock().unwrap().iter().find(|(s, t, _)| *s == sys && *t == title).map(|(.., k)| k.clone())
}

/// A console folder's media/games.tsv, by file: read by the columns' names
/// on its first line, those it does not know left out. Only the lines before
/// that line are comments (# starts one): a game's file name may start with #,
/// and it is the first column, as in sold's gamedb::tsv.
fn known(folder: &Path) -> HashMap<String, Meta> {
    let text = fs::read_to_string(folder.join("media/games.tsv")).unwrap_or_default();
    let mut lines = text.lines().skip_while(|l| l.starts_with('#') || l.trim().is_empty());
    let Some(head) = lines.next() else { return HashMap::new() };
    let columns: Vec<&str> = head.split('\t').collect();
    let mut games = HashMap::new();
    for line in lines.filter(|l| !l.trim().is_empty()) {
        let fields: Vec<&str> = line.split('\t').collect();
        let get = |column: &str| columns.iter().position(|c| *c == column).and_then(|i| fields.get(i)).map_or("", |f| f.trim());
        let meta = Meta {
            name: get("name").into(),
            year: get("year").parse().unwrap_or(0),
            dev: get("developer").into(),
            publisher: get("publisher").into(),
            genre: get("genre").into(),
            players: get("players").parse().unwrap_or(0),
            about: get("about").into(),
            about_source: get("about_source").into(),
            chosen: get("chosen") == "1",
            title: get("title").into(),
        };
        games.insert(get("file").to_owned(), meta);
    }
    games
}

/// The PlayStation's games kept a folder each, as multi-disc games are:
/// the folder's name, the file the game starts from (its .m3u, else its
/// first .cue or .chd) and when it came.
fn disc_folders(console: &Path) -> Vec<(String, String, SystemTime)> {
    let mut games = Vec::new();
    for entry in fs::read_dir(console).into_iter().flatten().flatten() {
        let Ok(dir) = entry.file_name().into_string() else { continue };
        if dir.starts_with('.') || dir == "media" || !entry.path().is_dir() {
            continue;
        }
        let mut discs: Vec<(String, SystemTime)> = files(&entry.path()).collect();
        discs.sort();
        let of = |ext: &str| discs.iter().find(|(f, _)| f.to_lowercase().ends_with(ext)).cloned();
        let plain = || [".pbp", ".iso", ".img", ".mdf"].iter().find_map(|ext| of(ext));
        if let Some((file, added)) = of(".m3u").or_else(|| of(".cue")).or_else(|| of(".chd")).or_else(plain) {
            games.push((dir, file, added));
        }
    }
    games
}

/// A folder's files, but what an operating system leaves on a stick: dot
/// files (._ from a Mac), Thumbs.db, desktop.ini.
fn files(dir: &Path) -> impl Iterator<Item = (String, SystemTime)> {
    fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        let meta = entry.metadata().ok().filter(|m| m.is_file())?;
        let junk = name.starts_with('.') || ["thumbs.db", "desktop.ini"].contains(&name.to_lowercase().as_str());
        (!junk).then(|| (name, meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)))
    })
}

/// A game's title from its No-Intro or Redump name: without the region,
/// revision and dump tags, ", The" put back in front, and the colon the
/// names spell " - ".
pub fn title_of(name: &str) -> String {
    let cut = [" (", " ["].iter().filter_map(|tag| name.find(tag)).min().unwrap_or(name.len());
    let mut title = name[..cut].trim().to_owned();
    // "Legend of Zelda, The - Ocarina of Time": the article goes back before
    // the part it belongs to.
    let (main, rest) = match title.split_once(" - ") {
        Some((main, rest)) => (main.to_owned(), Some(rest.to_owned())),
        None => (title.clone(), None),
    };
    let main = match main.strip_suffix(", The") {
        Some(base) => format!("The {base}"),
        None => main,
    };
    title = match rest {
        Some(rest) => format!("{main}: {rest}"),
        None => main,
    };
    title
}

/// A title's key in Polish alphabetical order: each Polish letter after its
/// base (ą after a, ł after l), case aside, digits before letters, spaces
/// and marks before digits.
fn polish(title: &str) -> Vec<(u32, u32)> {
    const ALPHABET: &str = "aąbcćdeęfghijklłmnńoópqrsśtuvwxyzźż";
    title
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| match ALPHABET.chars().position(|a| a == c) {
            Some(at) => (1000 + at as u32, 0),
            None if c.is_ascii_digit() => (500 + c as u32, 0),
            None if c.is_alphabetic() => (2000 + c as u32, 0),
            None => (c as u32, 0),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // A scan replaces KNOWN; keep each scan and its assertions together.
    static SCANNING: Mutex<()> = Mutex::new(());

    #[test]
    fn all_systems_have_folders_and_extensions_in_display_order() {
        let ids = SYSTEMS.each_ref().map(|s| s.id);
        assert_eq!(ids, FOLDERS.map(|(sys, _)| sys));
        assert_eq!(ids, EXTENSIONS.map(|(sys, _)| sys));
    }

    /// The games played come from the game host's saves, the last first:
    /// how long, Quick Resume and its frame; a game never played is not
    /// there.
    #[test]
    fn played_games_come_from_the_saves() {
        let _scanning = SCANNING.lock().unwrap();
        let root = std::env::temp_dir().join(format!("solui-recent-{}", std::process::id()));
        let aw = root.join("gba/Advance Wars (USA)");
        let smb = root.join("nes/Super Mario Bros. 3 (USA)");
        fs::create_dir_all(&aw).unwrap();
        fs::create_dir_all(&smb).unwrap();
        fs::write(aw.join("time"), "4500\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(smb.join("time"), "150\n").unwrap();
        fs::write(smb.join("qr"), "state").unwrap();
        fs::write(smb.join("qr.ppm"), "P6\n# played 150\n240 224\n255\n").unwrap();
        let files = vec![
            ("nes", "Super Mario Bros. 3", PathBuf::from("/games/nes/Super Mario Bros. 3 (USA).nes")),
            ("gba", "Advance Wars", PathBuf::from("/games/gba/Advance Wars (USA).gba")),
            ("gb", "Tetris", PathBuf::from("/games/gb/Tetris (World).gb")),
        ];
        *SAVES.lock().unwrap() = Some(root.clone());
        let played = recent(&files);
        *SAVES.lock().unwrap() = None;
        fs::remove_dir_all(&root).unwrap();
        let seen: Vec<_> = played.iter().map(|r| (r.title, r.qr, r.play, r.frame.map(|f| f.1))).collect();
        let smb = ("Super Mario Bros. 3", true, "2 min", Some((240, 224)));
        assert_eq!(seen, [smb, ("Advance Wars", false, "1 h 15 min", None)]);
    }

    #[test]
    fn titles_from_no_intro_names() {
        assert_eq!(title_of("Advance Wars (USA) (Rev 1)"), "Advance Wars");
        assert_eq!(title_of("Advance Wars 2 - Black Hole Rising (USA)"), "Advance Wars 2: Black Hole Rising");
        assert_eq!(title_of("Legend of Zelda, The - Ocarina of Time (USA)"), "The Legend of Zelda: Ocarina of Time");
        assert_eq!(
            title_of("Fire Emblem - The Binding Blade (Japan) [T-En by Dark Twilkitri] [n]"),
            "Fire Emblem: The Binding Blade"
        );
        assert_eq!(title_of("dk64"), "dk64");
        assert_eq!(title_of("Super Mario Bros. 3 (USA)"), "Super Mario Bros. 3");
    }

    #[test]
    fn polish_order() {
        let mut titles = vec!["Żółw", "Zelda", "Łowca", "Lot", "Ćma", "Car", "10 Yard Fight", "abc"];
        titles.sort_by_key(|t| polish(t));
        assert_eq!(titles, ["10 Yard Fight", "abc", "Car", "Ćma", "Lot", "Łowca", "Zelda", "Żółw"]);
    }

    #[test]
    fn the_tables_name_the_games() {
        let _scanning = SCANNING.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("solui-tsv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("snes/media")).unwrap();
        let file = "Super Mario World 2 - Yoshi's Island (U) (V1.1) [!].smc";
        fs::write(dir.join("snes").join(file), b"").unwrap();
        fs::write(dir.join("snes/Moja Gra.sfc"), b"").unwrap();
        let tsv = format!(
            "# sold games\nfile\tsize\tmtime\tcrc\tname\tyear\tdeveloper\tpublisher\tgenre\tplayers\tnew\tabout\tabout_source\n\
             {file}\t2097664\t1735260460\tCF98DDAA\tSuper Mario World 2 - Yoshi's Island (USA) (Rev 1)\t1995\tNintendo EAD\tNintendo\tPlatformówka\t1\tx\tBaby Mario rides Yoshi.\tYoshi's Island\n\
             Moja Gra.sfc\t0\t0\t00000000\t\t\t\t\t\t\n"
        );
        fs::write(dir.join("snes/media/games.tsv"), tsv).unwrap();
        let c = scan(&dir);
        let snes = c.systems.iter().find(|(s, _)| *s == "snes").unwrap().1;
        let yoshi = snes.iter().find(|g| g.name.starts_with("Super Mario World 2")).unwrap();
        assert_eq!(yoshi.title, "Super Mario World 2: Yoshi's Island");
        assert_eq!((yoshi.year, yoshi.dev, yoshi.publisher, yoshi.genre, yoshi.players), (1995, "Nintendo EAD", "Nintendo", "Platformówka", 1));
        assert_eq!(yoshi.about, Some("Baby Mario rides Yoshi."));
        let mine = snes.iter().find(|g| g.name == "Moja Gra").unwrap();
        assert_eq!((mine.title, mine.year, mine.genre), ("Moja Gra", 0, ""));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_games_title_screen_and_frame_of_play_found() {
        let _scanning = SCANNING.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("solui-shots-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for path in ["snes/Both (USA).sfc", "snes/One (USA).sfc", "snes/None (USA).sfc", "snes/media/boxart/Both (USA).png",
                     "snes/media/snap/Both (USA).webp", "snes/media/title/Both (USA).png", "snes/media/snap/One (USA).png"] {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"").unwrap();
        }
        scan(&dir);
        let shots = |title| known_of("snes", title).unwrap().shots;
        let at = |path: &str| dir.join(path).to_string_lossy().into_owned();
        assert_eq!(shots("Both"), [at("snes/media/title/Both (USA).png"), at("snes/media/snap/Both (USA).webp")]);
        assert_eq!(shots("One"), [at("snes/media/snap/One (USA).png")]);
        assert!(shots("None").is_empty());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_card_scanned() {
        let _scanning = SCANNING.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("solui-games-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let put = |path: &str| {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"").unwrap();
        };
        put("gba/Golden Sun (USA, Europe).gba");
        put("gba/Advance Wars (USA) (Rev 1).gba");
        put("gba/._Advance Wars (USA) (Rev 1).gba");
        put("gba/notes.txt");
        put("psx/Crash Bandicoot (USA).cue");
        put("psx/Crash Bandicoot (USA) (Track 1).bin");
        put("psx/Final Fantasy VII (Europe)/Final Fantasy VII (Europe) (Disc 1).cue");
        put("psx/Final Fantasy VII (Europe)/Final Fantasy VII (Europe) (Disc 2).cue");
        put("psx/Final Fantasy VII (Europe)/Final Fantasy VII (Europe).m3u");
        put("psx/media/games.tsv");
        put("snes/Tetris (USA).sfc");
        put("snes/Tetris (Japan).sfc");
        put("n64/Mario 64 (USA).zip");
        put("n64/Zelda (USA).part1.rar");
        put("n64/Zelda (USA).part2.rar");
        put("nes/Contra (USA).7z");
        put("gbc/Tetris (World).gb");
        put("psx/Tekken (USA).zip");
        put("psx/Doom (USA).pbp");
        put("psx/Alone (USA).bin");
        put("psx/Demo.iso");
        put("tg16/Diagnostic.PCE");
        put("psp/Demo.iso");
        put("saturn/Demo.iso");
        put("saturn/Archive.zip");
        put("dc/Demo.chd");
        put("gamecube/Demo.iso");
        put("gamecube/Card-A.RAW.iso");
        put("psp/Memory-Stick.iso");
        put("psp/Console-Key.iso");
        put("bios/SCPH1001.BIN");
        put("Thumbs.db");
        let c = scan(&dir);
        let of = |sys: &str| c.systems.iter().find(|(s, _)| *s == sys).unwrap().1;
        assert_eq!(of("gba").iter().map(|g| g.title).collect::<Vec<_>>().len(), 2);
        assert!(of("gba").iter().any(|g| g.title == "Advance Wars" && g.name == "Advance Wars (USA) (Rev 1)"));
        let mut ps1: Vec<&str> = of("ps1").iter().map(|g| g.title).collect();
        ps1.sort();
        assert_eq!(ps1, ["Alone", "Crash Bandicoot", "Demo", "Doom", "Final Fantasy VII"]);
        assert_eq!(of("pce")[0].title, "Diagnostic");
        assert_eq!(of("saturn")[0].title, "Demo");
        assert_eq!(of("dc")[0].title, "Demo");
        // Several platforms read ISO images. The console folder selects the core.
        assert!(c.files.iter().any(|(sys, _, file)| *sys == "ps1" && file.ends_with("psx/Demo.iso")));
        for platform in ["psp", "saturn", "gamecube"] {
            assert_eq!(of(platform).len(), 1);
            let name = format!("{platform}/Demo.iso");
            assert!(c.files.iter().any(|(sys, _, file)| *sys == platform && file.ends_with(&name)));
        }
        let ff7 = c.files.iter().find(|(_, t, _)| *t == "Final Fantasy VII").unwrap();
        assert!(ff7.2.ends_with("Final Fantasy VII (Europe)/Final Fantasy VII (Europe).m3u"), "{:?}", ff7.2);
        // Two regions of one game keep their whole names.
        let mut tetris: Vec<&str> = of("snes").iter().map(|g| g.title).collect();
        tetris.sort();
        assert_eq!(tetris, ["Tetris (Japan)", "Tetris (USA)"]);
        // A cartridge in an archive is a game, under the archive's name; a later part of a set, or
        // a disc in one, is not. A Game Boy file in the Game Boy Color's folder plays there too.
        let mut n64: Vec<&str> = of("n64").iter().map(|g| g.name).collect();
        n64.sort();
        assert_eq!(n64, ["Mario 64 (USA)", "Zelda (USA).part1"]);
        assert_eq!(of("nes")[0].title, "Contra");
        assert_eq!(of("gbc")[0].title, "Tetris");
        assert!(!of("ps1").iter().any(|g| g.title == "Tekken"));
        assert!(c.files.iter().any(|(_, _, f)| f.ends_with("n64/Mario 64 (USA).zip")));
        assert_eq!(c.new.len(), 7);
        fs::remove_dir_all(&dir).unwrap();
    }

    /// Only the lines before the column names are comments: a game whose file name starts with # is the
    /// first column of its line, and keeps its facts.
    #[test]
    fn a_game_whose_file_name_starts_with_a_hash_keeps_its_facts() {
        let _scanning = SCANNING.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("solui-hash-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("snes/media")).unwrap();
        for file in ["#1 Hit (USA).sfc", "Plain (USA).sfc"] {
            fs::write(dir.join("snes").join(file), b"").unwrap();
        }
        let tsv = "# sold games\n\nfile\tname\tyear\tdeveloper\n\
                   #1 Hit (USA).sfc\t#1 Hit (USA)\t1994\tHash Soft\n\
                   \n\
                   Plain (USA).sfc\tPlain (USA)\t1995\tPlain Soft\n";
        fs::write(dir.join("snes/media/games.tsv"), tsv).unwrap();
        let games = known(&dir.join("snes"));
        let facts = |file: &str| games.get(file).map(|m| (m.name.as_str(), m.year, m.dev.as_str()));
        assert_eq!(facts("#1 Hit (USA).sfc"), Some(("#1 Hit (USA)", 1994, "Hash Soft")));
        assert_eq!(facts("Plain (USA).sfc"), Some(("Plain (USA)", 1995, "Plain Soft")));
        assert_eq!(games.len(), 2, "the comment and the blank lines are not games");
        let c = scan(&dir);
        let snes = c.systems.iter().find(|(s, _)| *s == "snes").unwrap().1;
        assert_eq!(snes.iter().find(|g| g.name == "#1 Hit (USA)").map(|g| (g.year, g.dev)), Some((1994, "Hash Soft")));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A scan follows every upload and every game, and the games' texts are kept for the run: a scan that
    /// finds the card as it was takes no new text and no new list, one that finds a game more takes only
    /// that game's, and the lists of the consoles it is not in are the ones before.
    #[test]
    fn a_second_scan_keeps_what_the_first_took() {
        let _scanning = SCANNING.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("solui-again-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let put = |path: &str| {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"").unwrap();
        };
        put("gba/Advance Wars (USA) (Rev 1).gba");
        put("snes/Chrono Trigger (USA).sfc");
        put("snes/media/boxart/Chrono Trigger (USA).png");
        fs::write(
            dir.join("snes/media/games.tsv"),
            "file\tname\tyear\tdeveloper\tpublisher\tgenre\tabout\nChrono Trigger (USA).sfc\tChrono Trigger (USA)\t1995\tSquare\tNintendo\tRPG\tTime travel.\n",
        )
        .unwrap();
        let of = |c: &Catalog, sys: &str| c.systems.iter().find(|(s, _)| *s == sys).unwrap().1;
        let first = scan_after(&dir, &Catalog { systems: Vec::new(), ..Catalog::clone(&model::catalog()) });
        let again = scan_after(&dir, &first);
        let (a, b) = (&of(&first, "snes")[0], &of(&again, "snes")[0]);
        for (x, y) in [(a.title, b.title), (a.name, b.name), (a.dev, b.dev), (a.publisher, b.publisher), (a.genre, b.genre), (a.img, b.img)] {
            assert!(std::ptr::eq(x, y), "{x:?} was taken twice");
        }
        assert!(std::ptr::eq(a.about.unwrap(), b.about.unwrap()));
        for sys in ["snes", "gba"] {
            assert!(std::ptr::eq(of(&first, sys), of(&again, sys)), "{sys}'s list was made twice");
        }
        // The disk's free room is the disk's, whoever else is writing to it now.
        let again = Catalog { space: first.space, ..again };
        assert!(same_catalog(&first, &again), "an unchanged card is no new catalog");

        // A game more in the SNES's folder: its list is new, the others stay. The list is in
        // readdir order, so the games are found by their text, not their place.
        put("snes/Zzz (USA).sfc");
        let more = scan_after(&dir, &again);
        assert_eq!(of(&more, "snes").len(), 2);
        assert!(!std::ptr::eq(of(&more, "snes"), of(&again, "snes")));
        assert!(std::ptr::eq(of(&more, "gba"), of(&again, "gba")));
        let kept = of(&more, "snes").iter().find(|g| g.title == a.title).unwrap();
        assert!(std::ptr::eq(kept.title, a.title), "the game that was there keeps its text");
        assert!(!same_catalog(&again, &more));
        assert!(!a.img.is_empty() && a.img.ends_with("snes/media/boxart/Chrono Trigger (USA).png"));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// The same text is the same string.
    #[test]
    fn a_text_is_kept_once() {
        let (a, b) = (intern("Yoshi's Island"), intern(&format!("Yoshi's {}", "Island")));
        assert!(std::ptr::eq(a, b) && a == "Yoshi's Island");
        assert_eq!(intern(""), "");
        assert!(!std::ptr::eq(intern("Chrono Trigger"), a));
    }

    /// A disc's .bin is not a game of its own when its .cue names it, in whatever case the card has it
    /// in and whether the .cue gives its folder or not.
    #[test]
    fn a_cues_track_is_found_by_any_spelling() {
        let named = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert!(!lone_bin("Game.bin", &named(&["GAME.BIN"])));
        assert!(!lone_bin("GAME.BIN", &named(&["Game.bin"])));
        assert!(!lone_bin("Game.bin", &named(&["disc/Game.bin"])));
        assert!(!lone_bin("Game.bin", &named(&["disc\\GAME.BIN"])));
        assert!(lone_bin("Game.bin", &named(&["Other.bin", "disc/Game.bin.bak"])));
        assert!(lone_bin("Game.bin", &[]));
        assert!(!lone_bin("Game (Track 1).bin", &[]));

        let _scanning = SCANNING.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("solui-cue-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("psx")).unwrap();
        for (file, text) in [
            ("Game.cue", "FILE \"GAME.BIN\" BINARY\n  TRACK 01 MODE2/2352\n"),
            ("Game.bin", ""),
            ("Back.cue", "FILE \"disc\\BACK.bin\" BINARY\n"),
            ("Back.bin", ""),
            ("Alone.bin", ""),
        ] {
            fs::write(dir.join("psx").join(file), text).unwrap();
        }
        let c = scan(&dir);
        let mut ps1: Vec<(&str, String)> = c.files.iter().filter(|f| f.0 == "ps1").map(|f| (f.1, f.2.display().to_string())).collect();
        ps1.sort();
        assert_eq!(ps1.iter().map(|g| g.0).collect::<Vec<_>>(), ["Alone", "Back", "Game"], "{ps1:?}");
        assert!(ps1[1].1.ends_with("Back.cue") && ps1[2].1.ends_with("Game.cue"), "{ps1:?}");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A PICO-8 cartridge is a .p8.png or a .p8, titled without them; the
    /// .p8.png is its own box art, and a plain picture in the folder is no game.
    #[test]
    fn pico8_cartridges_scanned() {
        let _scanning = SCANNING.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("solui-pico8-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("pico8")).unwrap();
        for f in ["Celeste Classic.p8.png", "Dank Tomb.p8", "cover.png"] {
            fs::write(dir.join("pico8").join(f), b"").unwrap();
        }
        let c = scan(&dir);
        let games = c.systems.iter().find(|(s, _)| *s == "pico8").unwrap().1;
        let mut titles: Vec<&str> = games.iter().map(|g| g.title).collect();
        titles.sort();
        assert_eq!(titles, ["Celeste Classic", "Dank Tomb"]);
        let celeste = games.iter().find(|g| g.title == "Celeste Classic").unwrap();
        assert_eq!(celeste.name, "Celeste Classic.p8");
        assert!(celeste.img.ends_with("pico8/Celeste Classic.p8.png"), "{}", celeste.img);
        assert_eq!(games.iter().find(|g| g.title == "Dank Tomb").unwrap().img, "");
        fs::remove_dir_all(&dir).unwrap();
    }
}
