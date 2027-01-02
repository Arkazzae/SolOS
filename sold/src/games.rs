//! The games on the card (/games, or SOL_GAMES for tests on a PC), as solui's
//! games.rs finds them: each console's folder under any of its names, its
//! games' files by their extension (a cartridge's may be in a .zip, .rar or
//! .7z: emu/archive), titles from their No-Intro or Redump
//! names. The web panel (web.rs) and the box art (covers.rs) read them.

use std::fs;
use std::path::{Path, PathBuf};

pub fn root() -> PathBuf {
    std::env::var_os("SOL_GAMES").map_or_else(|| PathBuf::from("/games"), PathBuf::from)
}

/// The card's games folder for what writes there (folders, games.tsv,
/// pictures): none while /games is not mounted, as while the card is a
/// computer's USB disk (sold usb disk), when it would be the bare mount point
/// on the read-only root. SOL_GAMES's folder, for tests on a PC, is as it is.
pub fn mounted_root() -> Result<PathBuf, String> {
    if std::env::var_os("SOL_GAMES").is_none() && crate::usb::mounted("/games").is_none() {
        return Err("the card's games are not mounted (is the card a USB disk?)".into());
    }
    Ok(root())
}

/// The consoles Sol has active: those whose cores in the game host run
/// games (docs/sold.md), with their folders on the card, the one made
/// first, and their games' files (solui's games.rs). A .bin uploaded is a
/// disc's track when a .cue names it, else the console is asked for (place).
/// A PICO-8 cartridge has two extensions, .p8.png (a plain .png is none). A
/// console's own extension is first: the Game Boys read each other's files,
/// and an upload goes to the console it is the first of (web.rs).
pub const CONSOLES: [(&str, &[&str], &[&str]); 32] = [
    ("nes", &["nes", "famicom"], &["nes"]),
    ("snes", &["snes", "sfc", "superfamicom"], &["sfc", "smc", "swc", "fig", "st", "bs"]),
    ("md", &["md", "megadrive", "genesis"], &["md", "gen", "smd", "bin"]),
    ("sms", &["sms", "mastersystem", "master-system"], &["sms"]),
    ("gb", &["gb", "gameboy"], &["gb", "sgb", "gbc"]),
    ("gbc", &["gbc", "gameboycolor"], &["gbc", "cgb", "gb"]),
    ("gba", &["gba", "gameboyadvance"], &["gba", "agb"]),
    ("gg", &["gg", "gamegear", "game-gear"], &["gg"]),
    ("nds", &["nds"], &["nds", "srl"]),
    ("ps1", &["ps1", "psx", "playstation"], &["chd", "cue", "pbp", "m3u", "iso", "img", "mdf"]),
    ("ps2", &["ps2", "playstation2", "playstation 2"], &["iso", "chd", "elf"]),
    ("psp", &["psp"], &["iso"]),
    ("n64", &["n64"], &["z64", "n64", "v64", "u64"]),
    ("pce", &["pce", "pcengine", "tg16"], &["pce"]),
    ("saturn", &["saturn", "segasaturn"], &["iso", "bin", "chd"]),
    ("gamecube", &["gamecube", "gc", "ngc"], &["gcm", "rvz", "iso"]),
    ("xbox", &["xbox"], &["xbe", "iso", "xiso"]),
    ("dc", &["dc", "dreamcast"], &["chd"]),
    ("sg1000", &["sg1000", "sg-1000"], &["sg"]),
    ("sgx", &["sgx", "supergrafx"], &["sgx"]),
    ("a2600", &["a2600", "atari2600", "atari-2600"], &["a26"]),
    ("segacd", &["segacd", "mega-cd", "megacd", "sega-cd"], &["scd", "iso", "bin", "img"]),
    ("mars", &["mars", "32x", "sega32x"], &["32x", "bin"]),
    ("pcecd", &["pcecd", "pcenginecd", "tgcd", "pce-cd"], &["pcecd", "iso"]),
    ("neogeo", &["neogeo", "neo-geo", "aes"], &["neo"]),
    ("a7800", &["a7800", "atari7800", "atari-7800"], &["a78"]),
    ("lynx", &["lynx", "atarilynx", "atari-lynx"], &["lyx", "o"]),
    ("ws", &["ws", "wsc", "wonderswan", "wonderswancolor"], &["ws", "wsc"]),
    ("vb", &["vb", "virtualboy", "virtual-boy"], &["vb", "vboy"]),
    ("n3ds", &["n3ds", "3ds", "nintendo3ds"], &["3dsx"]),
    ("wii", &["wii", "nintendowii", "nintendo-wii"], &["dol"]),
    ("pico8", &["pico8", "pico-8", "p8"], &["p8.png", "p8"]),
];

/// Whether a file is a game of a console with these extensions: by the end
/// of its name, so a .p8.png is one and a plain .png is not.
pub fn is_game(exts: &[&str], file: &str) -> bool {
    let file = file.to_lowercase();
    exts.iter().any(|e| file.len() > e.len() + 1 && file.ends_with(e) && file.as_bytes()[file.len() - e.len() - 1] == b'.')
}

/// Whether a file on the card is a game of this console: by its extension, or
/// an archive, when the console's games can be in one. What is in the archive
/// is looked at when the game starts, as a name is all a scan reads.
pub fn is_game_of(sys: &str, exts: &[&str], file: &str) -> bool {
    !crate::data::shared_save(sys, stem(file))
        && (is_game(exts, file) || (archive::extensions(sys).is_some() && archive::is_archive(file)))
}

/// The files a console folder's .cue files name, its discs' tracks, by their file names.
fn named_tracks(dir: &Path, files: &[(String, u64)]) -> Vec<String> {
    let cues = files.iter().filter(|(file, _)| extension(file) == "cue");
    cues.flat_map(|(file, _)| track_names(&dir.join(file))).collect()
}

/// Whether a file in the PlayStation's folder is a disc all by itself, a .bin
/// that no .cue names and whose name does not say it is a track. The card does not tell `Game.bin` from
/// `GAME.BIN`, and a cue does not care which it wrote.
fn lone_bin(file: &str, named: &[String]) -> bool {
    let track = file.to_lowercase().contains("(track ") || named.iter().any(|t| t.eq_ignore_ascii_case(file));
    extension(file) == "bin" && !track
}

/// The consoles' names in the card's guide (prepare).
const NAMES: [(&str, &str); CONSOLES.len()] = [
    ("nes", "NES i Famicom"),
    ("snes", "SNES i Super Famicom"),
    ("md", "Mega Drive i Genesis"),
    ("sms", "Master System"),
    ("gb", "Game Boy"),
    ("gbc", "Game Boy Color"),
    ("gba", "Game Boy Advance"),
    ("gg", "Game Gear"),
    ("nds", "Nintendo DS"),
    ("ps1", "PlayStation"),
    ("ps2", "PlayStation 2"),
    ("psp", "PlayStation Portable"),
    ("n64", "Nintendo 64"),
    ("pce", "PC Engine"),
    ("saturn", "Sega Saturn"),
    ("gamecube", "Nintendo GameCube"),
    ("xbox", "Xbox"),
    ("dc", "Dreamcast"),
    ("sg1000", "SG-1000"),
    ("sgx", "SuperGrafx"),
    ("a2600", "Atari 2600"),
    ("segacd", "Sega CD"),
    ("mars", "Sega 32X"),
    ("pcecd", "PC Engine CD"),
    ("neogeo", "Neo Geo"),
    ("a7800", "Atari 7800"),
    ("lynx", "Atari Lynx"),
    ("ws", "WonderSwan"),
    ("vb", "Virtual Boy"),
    ("n3ds", "Nintendo 3DS"),
    ("wii", "Wii"),
    ("pico8", "PICO-8"),
];

/// The guide to the card's folders, next to them, in the console's
/// language: Polish, or English.
pub const GUIDE: &str = "Jak dodać gry.txt";
pub const GUIDE_EN: &str = "How to add games.txt";

/// Makes the card's folders for the games, a console each where the card
/// has none under any of its names, and the guide to them in the console's
/// language: where a console's games go, in which files. The guide in the
/// other language goes, unless someone changed it. A console comes to the
/// frontend with its first game, not with its folder.
pub fn prepare(games: &Path, english: bool) -> std::io::Result<()> {
    if !games.is_dir() {
        return Ok(());
    }
    for &(sys, ..) in &CONSOLES {
        fs::create_dir_all(games.join(folder(games, sys).unwrap_or_default()))?;
    }
    let (name, guide, other, other_guide) = if english {
        (GUIDE_EN, guide_en(games), GUIDE, guide_pl(games))
    } else {
        (GUIDE, guide_pl(games), GUIDE_EN, guide_en(games))
    };
    if fs::read_to_string(games.join(name)).ok().as_deref() != Some(&guide) {
        crate::data::replace(&games.join(name), guide.as_bytes())?;
    }
    if fs::read_to_string(games.join(other)).ok().as_deref() == Some(&other_guide) {
        fs::remove_file(games.join(other))?;
    }
    Ok(())
}

/// The guide's rows: each console's folder, its name and its files.
fn folder_rows(games: &Path) -> String {
    let mut rows = String::new();
    let dirs: Vec<String> = CONSOLES.iter().map(|&(sys, ..)| folder(games, sys).unwrap_or_default()).collect();
    let width = dirs.iter().map(|d| d.len() + 1).max().unwrap_or(0).max(8);
    for (&(sys, _, exts), dir) in CONSOLES.iter().zip(&dirs) {
        let name = NAMES.iter().find(|(s, _)| *s == sys).map_or(sys, |(_, name)| name);
        let exts: Vec<String> = exts.iter().map(|e| format!(".{e}")).collect();
        rows.push_str(&format!("  {dir:<width$}{name:<22}{}\n", exts.join(" ")));
    }
    rows
}

fn guide_pl(games: &Path) -> String {
    let rows = folder_rows(games);
    let ps1 = folder(games, "ps1").unwrap_or_default();
    let nes = folder(games, "nes").unwrap_or_default();
    format!(
        "Gry dla konsoli Sol\n\n\
         Gry wrzuca się do folderu ich konsoli. Konsola pokazuje platformę dopiero\n\
         wtedy, gdy w jej folderze jest choć jedna gra.\n\n\
         {rows}\n\
         Gry Super Game Boy (.sgb) trafiają do folderu Game Boya. Możesz dołączyć\n\
         sgb.rom. Gry Sufami Turbo (.st) i Satellaview (.bs) trafiają do SNES.\n\
         Obok gry lub archiwum umieść odpowiednio sufami.rom lub bsx.rom.\n\
         Drugi kartridż do Gra.st nazwij Gra.slot-b.\n\n\
         Gry z kartridży mogą leżeć też w archiwach .zip, .rar i .7z, po jednej\n\
         grze w archiwum. Gry Nintendo DS i obrazy płyt muszą być rozpakowane.\n\n\
         Płyty PlayStation .cue leżą razem ze swoimi plikami .bin. Gra na kilku\n\
         płytach dostaje własny folder w {ps1}, z płytami i plikiem .m3u, który je\n\
         wymienia, np. {ps1}/Final Fantasy VII/Final Fantasy VII (Europe).m3u.\n\n\
         Najlepiej, gdy pliki mają nazwy z No-Intro albo Redump, np.\n\
         \"Super Mario Bros. 3 (USA).nes\". Inne nazwy też działają: konsola\n\
         rozpozna grę po zawartości pliku, a nierozpoznaną można dopasować na\n\
         samej konsoli.\n\n\
         Własną okładkę wrzuca się do media/boxart w folderze konsoli, jako PNG\n\
         albo WebP o nazwie pliku gry, np.\n\
         {nes}/media/boxart/Super Mario Bros. 3 (USA).png. Resztę folderu media\n\
         konsola zapisuje sama.\n"
    )
}

fn guide_en(games: &Path) -> String {
    let rows = folder_rows(games);
    let ps1 = folder(games, "ps1").unwrap_or_default();
    let nes = folder(games, "nes").unwrap_or_default();
    format!(
        "Games for the Sol console\n\n\
         Games go into their console's folder. The console shows a platform only\n\
         once its folder has at least one game.\n\n\
         {rows}\n\
         Put Super Game Boy games (.sgb) and optional sgb.rom in the Game Boy\n\
         folder. Sufami Turbo (.st) and Satellaview (.bs) go in the SNES folder.\n\
         Put sufami.rom or bsx.rom respectively beside the game or its archive.\n\
         For a second cartridge with Game.st, use Game.slot-b.\n\n\
         Cartridge games may also be in .zip, .rar and .7z archives, one game to\n\
         an archive. Unpack Nintendo DS games and disc images before copying them to the card.\n\n\
         PlayStation .cue discs sit next to their .bin files. A game on several\n\
         discs gets a folder of its own in {ps1}, with the discs and an .m3u file\n\
         listing them, e.g. {ps1}/Final Fantasy VII/Final Fantasy VII (Europe).m3u.\n\n\
         Files named as No-Intro or Redump name them work best, e.g.\n\
         \"Super Mario Bros. 3 (USA).nes\". Other names work too: the console\n\
         knows a game by what is in its file, and one it does not know can be\n\
         matched on the console itself.\n\n\
         Your own cover goes into media/boxart in the console's folder, as a PNG\n\
         or WebP named as the game's file, e.g.\n\
         {nes}/media/boxart/Super Mario Bros. 3 (USA).png. The console writes the\n\
         rest of the media folder itself.\n"
    )
}

/// Where files wait for a console to be chosen for them.
pub const UNSORTED: &str = "unsorted";

/// A game file: its console, the folder it is in, its name and size.
pub struct Found {
    pub sys: &'static str,
    pub dir: String,
    pub file: String,
    pub size: u64,
}

/// The card's files that are not dot files, with their sizes.
pub fn files(dir: &Path) -> Vec<(String, u64)> {
    let mut found: Vec<(String, u64)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let meta = e.metadata().ok().filter(fs::Metadata::is_file)?;
            (!name.starts_with('.')).then_some((name, meta.len()))
        })
        .collect();
    found.sort();
    found
}

/// The console a folder of the card is, by any of its names.
pub fn console_of(dir: &str) -> Option<&'static str> {
    let dir = dir.to_lowercase();
    CONSOLES.iter().find(|(_, dirs, _)| dirs.contains(&dir.as_str())).map(|&(sys, ..)| sys)
}

pub fn extension(file: &str) -> String {
    file.rsplit_once('.').map_or(String::new(), |(_, ext)| ext.to_lowercase())
}

/// A console's folder on the card: the one there under any of its names,
/// else the first.
pub fn folder(games: &Path, sys: &str) -> Option<String> {
    let (_, dirs, _) = CONSOLES.iter().find(|(s, ..)| *s == sys)?;
    let there = fs::read_dir(games).into_iter().flatten().flatten().filter_map(|e| e.file_name().into_string().ok());
    Some(there.into_iter().find(|d| console_of(d) == Some(sys) && games.join(d).is_dir()).unwrap_or(dirs[0].into()))
}

/// A game's title from its file's No-Intro or Redump name (solui's
/// games::title_of): the tags in brackets cut, "Zelda, The - X" as
/// "The Zelda: X".
pub fn title(file: &str) -> String {
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    // A PICO-8 cartridge's name is "Celeste.p8.png".
    let stem = stem.strip_suffix(".p8").or_else(|| stem.strip_suffix(".P8")).unwrap_or(stem);
    let cut = [" (", " ["].iter().filter_map(|tag| stem.find(tag)).min().unwrap_or(stem.len());
    let name = stem[..cut].trim();
    let (main, rest) = name.split_once(" - ").map_or((name, None), |(main, rest)| (main, Some(rest)));
    let main = main.strip_suffix(", The").map_or(main.to_owned(), |base| format!("The {base}"));
    rest.map_or(main.clone(), |rest| format!("{main}: {rest}"))
}

/// The games on the card, and the files waiting in unsorted/.
pub fn scan(games: &Path) -> (Vec<Found>, Vec<(String, u64)>) {
    let mut found = Vec::new();
    for entry in fs::read_dir(games).into_iter().flatten().flatten() {
        let Ok(dir) = entry.file_name().into_string() else { continue };
        let Some(sys) = console_of(&dir) else { continue };
        let exts = CONSOLES.iter().find(|(s, ..)| *s == sys).map_or(&[][..], |(_, _, exts)| exts);
        let listed = files(&entry.path());
        let named = if sys == "ps1" { named_tracks(&entry.path(), &listed) } else { Vec::new() };
        for (file, size) in listed {
            if is_game_of(sys, exts, &file) || (sys == "ps1" && lone_bin(&file, &named)) {
                // A .cue's game is as big as its tracks.
                let tracks = if extension(&file) == "cue" { tracks(&entry.path().join(&file)) } else { Vec::new() };
                let size = size + tracks.iter().filter_map(|t| fs::metadata(entry.path().join(t)).ok()).map(|m| m.len()).sum::<u64>();
                found.push(Found { sys, dir: dir.clone(), file, size });
            }
        }
    }
    (found, files(&games.join(UNSORTED)))
}

/// The PlayStation's games kept a folder each in its console's folder, as
/// multi-disc games are (solui's games.rs): each by its file there, the
/// folder's .m3u, else its first .cue or .chd, with the folder's name in front
/// (`Final Fantasy VII/Final Fantasy VII (Europe).m3u`).
pub fn disc_folders(games: &Path) -> Vec<Found> {
    let mut found = Vec::new();
    for entry in fs::read_dir(games).into_iter().flatten().flatten() {
        let Ok(dir) = entry.file_name().into_string() else { continue };
        if console_of(&dir) != Some("ps1") {
            continue;
        }
        for game in fs::read_dir(entry.path()).into_iter().flatten().flatten() {
            let Ok(folder) = game.file_name().into_string() else { continue };
            if folder.starts_with('.') || folder == "media" || !game.path().is_dir() {
                continue;
            }
            let discs = files(&game.path());
            let of = |ext: &str| discs.iter().find(|(file, _)| extension(file) == ext);
            let plain = || ["pbp", "iso", "img", "mdf"].iter().find_map(|ext| of(ext));
            if let Some((file, size)) = of("m3u").or_else(|| of("cue")).or_else(|| of("chd")).or_else(plain) {
                found.push(Found { sys: "ps1", dir: dir.clone(), file: format!("{folder}/{file}"), size: *size });
            }
        }
    }
    found
}

/// A game's file name without its folder and extension, as its pictures and
/// what one has said it is are kept by.
pub fn stem(file: &str) -> &str {
    let name = file.rsplit('/').next().unwrap_or(file);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

/// The files a .cue names (`FILE "x.bin" BINARY`), as it writes them. The keyword is read in any case, as the
/// game host does.
fn cue_files(cue: &Path) -> Vec<String> {
    let text = fs::read(cue).map(|b| String::from_utf8_lossy(&b[..b.len().min(64 << 10)]).into_owned()).unwrap_or_default();
    let file = |line: &str| line.get(..5).filter(|word| word.eq_ignore_ascii_case("FILE ")).map(|_| line[5..].to_owned());
    text.lines().map(str::trim).filter_map(file).filter_map(|l| l.split('"').nth(1).map(String::from)).collect()
}

/// The names of the files a .cue names, each by its last part (a cue made on a computer may put the folder it was
/// made in in front, `C:\dumps\Game.bin`) and only those that can be files of a card's folder, for telling whether
/// a file is a track of it (with `eq_ignore_ascii_case`: the card does not tell `Game.bin` from `GAME.BIN`).
pub fn track_names(cue: &Path) -> Vec<String> {
    cue_files(cue).iter().filter_map(|f| safe(f.rsplit(['/', '\\']).next()?)).map(String::from).collect()
}

/// The .bin tracks a .cue names (`FILE "x.bin" BINARY`), those that are files of this folder.
pub fn tracks(cue: &Path) -> Vec<String> {
    cue_files(cue).into_iter().filter(|f| safe(f).is_some()).collect()
}

/// A file name the card can take, with no way out of its folder.
pub fn safe(name: &str) -> Option<&str> {
    let bad = |c: char| c.is_control() || "/\\:*?\"<>|".contains(c);
    (!name.is_empty() && name.len() <= 255 && !name.starts_with('.') && !name.contains(bad)).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The card gets a folder for each active console.
    #[test]
    fn the_card_has_folders_for_the_active_consoles_only() {
        let games = crate::data::scratch("games-prepare");
        fs::create_dir_all(games.join("psx")).unwrap();
        fs::create_dir_all(games.join("megadrive")).unwrap();
        fs::write(games.join("megadrive/Sonic The Hedgehog (USA, Europe).md"), b"").unwrap();
        prepare(&games, false).unwrap();
        let dirs = fs::read_dir(&games).unwrap().flatten().filter(|e| e.path().is_dir());
        let mut dirs: Vec<String> = dirs.map(|e| e.file_name().into_string().unwrap()).collect();
        dirs.sort();
        assert_eq!(dirs, ["a2600", "a7800", "dc", "gamecube", "gb", "gba", "gbc", "gg", "lynx", "mars", "megadrive", "n3ds", "n64", "nds", "neogeo", "nes", "pce", "pcecd", "pico8", "ps2", "psp", "psx", "saturn", "segacd", "sg1000", "sgx", "sms", "snes", "vb", "wii", "ws", "xbox"]);
        let guide = fs::read_to_string(games.join(GUIDE)).unwrap();
        assert!(guide.contains("\n  nds       Nintendo DS           .nds .srl\n"), "{guide}");
        assert!(guide.contains("\n  psp       PlayStation Portable  .iso\n"), "{guide}");
        assert!(guide.contains("\n  pce       PC Engine             .pce\n"), "{guide}");
        assert!(guide.contains("\n  gamecube  Nintendo GameCube     .gcm .rvz .iso\n"), "{guide}");
        assert!(guide.contains("\n  dc        Dreamcast             .chd\n"), "{guide}");
        // The Mega Drive's folder is the one the card has, megadrive, and the column grows to hold it.
        assert!(guide.contains("\n  psx       PlayStation") && guide.contains("\n  megadrive Mega Drive i Genesis"), "{guide}");
        // In English: the English guide, and the Polish one gone, unchanged as it was.
        prepare(&games, true).unwrap();
        assert!(fs::read_to_string(games.join(GUIDE_EN)).unwrap().starts_with("Games for the Sol console"));
        assert!(!games.join(GUIDE).exists());
        // The other language's one, changed by someone, stays.
        fs::write(games.join(GUIDE), "notes").unwrap();
        prepare(&games, true).unwrap();
        assert_eq!(fs::read_to_string(games.join(GUIDE)).unwrap(), "notes");
        // The Mega Drive is active: the game in its folder, under the name the card has, is found.
        let found: Vec<String> = scan(&games).0.into_iter().map(|g| format!("{}/{}", g.sys, g.file)).collect();
        assert_eq!(found, ["md/Sonic The Hedgehog (USA, Europe).md"]);
        fs::remove_dir_all(&games).unwrap();
    }

    #[test]
    fn nds_scans_unpacked_cards_only() {
        let games = crate::data::scratch("nds-scan");
        let dir = games.join("NDS");
        fs::create_dir_all(&dir).unwrap();
        for file in ["A.NDS", "B.srl", "C.zip", "D.rar", "E.7z", "F.sav"] {
            fs::write(dir.join(file), b"").unwrap();
        }
        let (found, _) = scan(&games);
        assert!(found.iter().all(|g| g.sys == "nds"));
        assert_eq!(found.iter().map(|g| g.file.as_str()).collect::<Vec<_>>(), ["A.NDS", "B.srl"]);
        fs::remove_dir_all(&games).unwrap();
    }

    #[test]
    fn only_playable_adapter_files_appear_in_the_library() {
        let games = crate::data::scratch("games-adapters");
        prepare(&games, false).unwrap();
        for f in ["gb/TV.sgb", "gb/sgb.rom", "snes/Duo.ST", "snes/Duo.slot-b", "snes/sufami.rom",
                  "snes/Pack.bs", "snes/bsx.rom", "snes/Player.msu", "snes/Player-1.pcm"] {
            fs::write(games.join(f), b"").unwrap();
        }
        let mut found: Vec<String> = scan(&games).0.into_iter().map(|g| format!("{}/{}", g.sys, g.file)).collect();
        found.sort();
        assert_eq!(found, ["gb/TV.sgb", "snes/Duo.ST", "snes/Pack.bs"]);
        fs::remove_dir_all(&games).unwrap();
    }

    /// A PICO-8 cartridge is a .p8.png or a .p8; its title has neither.
    #[test]
    fn pico8_cartridges_are_known_by_both_extensions() {
        let exts = CONSOLES.iter().find(|(s, ..)| *s == "pico8").unwrap().2;
        for (file, game) in [("Celeste.p8.png", true), ("Celeste.P8.PNG", true), ("Celeste.p8", true), ("Celeste.png", false), ("p8", false)] {
            assert_eq!(is_game(exts, file), game, "{file}");
        }
        assert_eq!(title("Celeste Classic.p8.png"), "Celeste Classic");
        assert_eq!(title("Dank Tomb.p8"), "Dank Tomb");
        let games = crate::data::scratch("games-pico8");
        fs::create_dir_all(games.join("pico8")).unwrap();
        for f in ["Celeste.p8.png", "Tomb.p8", "cover.png"] {
            fs::write(games.join("pico8").join(f), b"").unwrap();
        }
        let mut found: Vec<String> = scan(&games).0.into_iter().map(|g| format!("{}/{}", g.sys, g.file)).collect();
        found.sort();
        assert_eq!(found, ["pico8/Celeste.p8.png", "pico8/Tomb.p8"]);
        fs::remove_dir_all(&games).unwrap();
    }

    /// A cartridge console's game may be in an archive, a disc's not; the later
    /// parts of a set are no games of their own.
    #[test]
    fn archives_are_games_of_cartridge_consoles() {
        let games = crate::data::scratch("games-archives");
        fs::create_dir_all(games.join("snes")).unwrap();
        fs::create_dir_all(games.join("ps1")).unwrap();
        for f in ["snes/Mario.zip", "snes/Zelda.RAR", "snes/Metroid.7z", "snes/Big.part1.rar", "snes/Big.part2.rar", "snes/Hack.fig", "ps1/Crash.zip"] {
            fs::write(games.join(f), b"").unwrap();
        }
        let mut found: Vec<String> = scan(&games).0.into_iter().map(|g| format!("{}/{}", g.sys, g.file)).collect();
        found.sort();
        assert_eq!(found, ["snes/Big.part1.rar", "snes/Hack.fig", "snes/Mario.zip", "snes/Metroid.7z", "snes/Zelda.RAR"]);
        fs::remove_dir_all(&games).unwrap();
    }

    /// A disc may be a plain image or an EBOOT, and a .bin alone is one when no .cue names it.
    #[test]
    fn plain_disc_images_are_games() {
        let games = crate::data::scratch("games-plain-discs");
        fs::create_dir_all(games.join("ps1/Tekken (USA)")).unwrap();
        for f in ["Crash.iso", "Spyro.img", "Doom.pbp", "Alone.bin", "Quake.bin", "Wipeout (Track 2).bin", "Tekken (USA)/Tekken (USA).pbp"] {
            fs::write(games.join("ps1").join(f), b"").unwrap();
        }
        fs::write(games.join("ps1/Quake.cue"), "FILE \"Quake.bin\" BINARY\n").unwrap();
        let mut found: Vec<String> = scan(&games).0.into_iter().map(|g| g.file).collect();
        found.sort();
        assert_eq!(found, ["Alone.bin", "Crash.iso", "Doom.pbp", "Quake.cue", "Spyro.img"]);
        let folders: Vec<String> = disc_folders(&games).into_iter().map(|g| g.file).collect();
        assert_eq!(folders, ["Tekken (USA)/Tekken (USA).pbp"]);
        fs::remove_dir_all(&games).unwrap();
    }

    /// A cue names its track as it likes: in other letters, or with the folder it was made in. The card does not
    /// tell the letters apart, so it is the same track.
    #[test]
    fn a_track_a_cue_names_in_other_letters_is_no_disc_of_its_own() {
        let games = crate::data::scratch("games-cue-case");
        fs::create_dir_all(games.join("ps1")).unwrap();
        for f in ["Game.bin", "Windows.bin", "Other.bin", "Alone.bin", "Game.cue", "Windows.cue", "Unix.bin", "Unix.cue"] {
            fs::write(games.join("ps1").join(f), b"x").unwrap();
        }
        fs::write(games.join("ps1/Game.cue"), "FILE \"GAME.BIN\" BINARY\n").unwrap();
        fs::write(games.join("ps1/Windows.cue"), "FILE \"C:\\dumps\\WINDOWS.bin\" BINARY\n").unwrap();
        fs::write(games.join("ps1/Unix.cue"), "file \"../ps1/unix.BIN\" binary\n").unwrap();
        let mut found: Vec<String> = scan(&games).0.into_iter().map(|g| g.file).collect();
        found.sort();
        assert_eq!(found, ["Alone.bin", "Game.cue", "Other.bin", "Unix.cue", "Windows.cue"]);
        assert_eq!(track_names(&games.join("ps1/Windows.cue")), ["WINDOWS.bin"]);
        assert_eq!(track_names(&games.join("ps1/Unix.cue")), ["unix.BIN"]);
        fs::remove_dir_all(&games).unwrap();
    }

    #[test]
    fn ps2_takes_unpacked_disc_images_and_elf_programs() {
        let games = crate::data::scratch("ps2-scan");
        for dir in ["PS2", "PlayStation2", "PlayStation 2"] {
            assert_eq!(console_of(dir), Some("ps2"));
        }
        let dir = games.join("PlayStation 2");
        fs::create_dir_all(&dir).unwrap();
        prepare(&games, true).unwrap();
        assert!(!games.join("ps2").exists());
        for file in ["A.ISO", "B.chd", "C.Elf", "D.zip", "E.cue", "F.bin", "G.ps2"] {
            fs::write(dir.join(file), b"").unwrap();
        }
        let found = scan(&games).0;
        assert!(found.iter().all(|g| g.sys == "ps2"));
        assert_eq!(found.iter().map(|g| g.file.as_str()).collect::<Vec<_>>(), ["A.ISO", "B.chd", "C.Elf"]);
        fs::remove_dir_all(games).unwrap();
    }

    #[test]
    fn psp_takes_unpacked_isos_only() {
        let games = crate::data::scratch("psp-scan");
        fs::create_dir_all(games.join("PSP")).unwrap();
        for file in ["Game.ISO", "Game.zip", "Game.cso", "Game.pbp", "Game.bin", "memory-stick.iso", "Console-Key.ISO"] {
            fs::write(games.join("PSP").join(file), b"").unwrap();
        }
        let found = scan(&games).0;
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].sys, found[0].file.as_str()), ("psp", "Game.ISO"));
        fs::remove_dir_all(games).unwrap();
    }

    #[test]
    fn gamecube_takes_its_discs_under_any_folder_alias() {
        let games = crate::data::scratch("gamecube-scan");
        for dir in ["GameCube", "GC", "ngc"] {
            assert_eq!(console_of(dir), Some("gamecube"));
        }
        fs::create_dir_all(games.join("GC")).unwrap();
        prepare(&games, true).unwrap();
        assert!(!games.join("gamecube").exists());
        for file in ["A.ISO", "B.gcm", "C.RvZ", "D.zip", "E.wia", "F.dol", "Card-A.RAW.iso"] {
            fs::write(games.join("GC").join(file), b"").unwrap();
        }
        let found = scan(&games).0;
        assert!(found.iter().all(|g| g.sys == "gamecube"));
        assert_eq!(found.iter().map(|g| g.file.as_str()).collect::<Vec<_>>(), ["A.ISO", "B.gcm", "C.RvZ"]);
        fs::remove_dir_all(games).unwrap();
    }

    #[test]
    fn dreamcast_scans_only_unpacked_chds() {
        let games = crate::data::scratch("dreamcast-scan");
        fs::create_dir_all(games.join("Dreamcast")).unwrap();
        prepare(&games, true).unwrap();
        assert!(!games.join("dc").exists());
        for file in ["Game.CHD", "Game.gdi", "Game.zip", "Game.iso"] {
            fs::write(games.join("Dreamcast").join(file), b"").unwrap();
        }
        let found = scan(&games).0;
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].sys, found[0].file.as_str()), ("dc", "Game.CHD"));
        fs::remove_dir_all(games).unwrap();
    }

    /// The archive crate picks a game by the same files the card's scan takes.
    #[test]
    fn the_archive_crate_knows_the_same_files() {
        for (sys, _, exts) in CONSOLES {
            if sys == "gg" {
                // Wider on purpose: a Game Gear card is a Master System card, so its archive may
                // hold a dump tagged ".sms", while a loose ".sms" stays a Master System file.
                assert_eq!(archive::extensions(sys), Some(["gg", "sms"].as_slice()));
                continue;
            }
            match archive::extensions(sys) {
                Some(known) => assert_eq!(known, exts, "{sys}"),
                None => assert!(matches!(sys, "ps1" | "nds" | "ps2" | "xbox" | "psp" | "saturn" | "gamecube" | "dc" | "segacd" | "pcecd")),
            }
        }
    }
}
