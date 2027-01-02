//! Games kept inside archives, for Sol OS: a .zip, .rar or .7z on the card stands for the cartridge
//! in it, read whole into memory when the game starts (a cartridge is read whole anyway). The saves,
//! covers and titles go by the archive's name, as they would by the file's.
//!
//! Only the consoles whose games are read whole are here. A disc's image is read sector by sector
//! as the game asks, which a compressed stream cannot do, so it stays unpacked on the card.

mod zip;

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use rars::{Archive, ArchiveReadOptions, ArchiveReader as RarReader};
use sevenz_rust2::{ArchiveReader, Password};

/// The most a cartridge may unpack to; the Zero 2 W has 512 MB in all.
pub const MOST: u64 = 128 << 20;

/// The most a solid .rar may decode to reach its member, whose bytes before it are thrown away.
const SOLID_MOST: u64 = 2 << 30;

/// The largest dictionary a .rar may ask for.
const RAR_DICTIONARY: u64 = 256 << 20;

const KINDS: [&str; 3] = [".zip", ".rar", ".7z"];

/// Whether a file is an archive, by its name: a later part of a set (x.part2.rar) is not one, its
/// first part stands for it.
pub fn is_archive(file: &str) -> bool {
    let file = file.to_lowercase();
    KINDS.iter().any(|kind| file.len() > kind.len() && file.ends_with(kind)) && !later_part(&file)
}

fn later_part(file: &str) -> bool {
    let part = file.strip_suffix(".rar").and_then(part_number);
    part.is_some_and(|(_, part)| part.parse::<u32>().is_ok_and(|n| n > 1))
}

/// A .rar's name without its extension as the name before .partN and N's digits.
fn part_number(stem: &str) -> Option<(&str, &str)> {
    let at = stem.to_ascii_lowercase().rfind(".part")?;
    let digits = &stem[at + 5..];
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some((&stem[..at], digits))
}

/// The first volume of the .rar set a later volume belongs to, by name: x.part2.rar's x.part1.rar,
/// x.r00's x.rar. None for any other file.
pub fn first_volume(file: &str) -> Option<String> {
    let (stem, extension) = file.rsplit_once('.')?;
    if extension.eq_ignore_ascii_case("rar") {
        let (base, digits) = part_number(stem).filter(|_| later_part(&file.to_ascii_lowercase()))?;
        return Some(format!("{base}.part{:0width$}.rar", 1, width = digits.len()));
    }
    let number = extension.strip_prefix(['r', 'R'])?;
    (number.len() == 2 && number.bytes().all(|b| b.is_ascii_digit())).then(|| format!("{stem}.rar"))
}

/// The later volumes of a .rar set that are beside its first: x.part1.rar's x.part2.rar on, or
/// x.rar's x.r00 on. None for any other file.
pub fn later_volumes(path: &Path) -> Vec<PathBuf> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let Some(stem) = name.len().checked_sub(4).filter(|&at| name.get(at..).is_some_and(|e| e.eq_ignore_ascii_case(".rar"))).map(|at| &name[..at])
    else {
        return Vec::new();
    };
    let part = part_number(stem);
    let named = |n: usize| match part {
        Some((base, digits)) => format!("{base}.part{:0width$}.rar", n + 2, width = digits.len()),
        None => format!("{stem}.r{n:02}"),
    };
    (0..100).map(|n| path.with_file_name(named(n))).take_while(|p| p.is_file()).collect()
}

/// The files a cartridge console's game comes in, as the console tables list them; None for a
/// console whose games cannot be in an archive.
pub fn extensions(sys: &str) -> Option<&'static [&'static str]> {
    Some(match sys {
        "nes" => &["nes"],
        "snes" => &["sfc", "smc", "swc", "fig", "st", "bs"],
        "md" => &["md", "gen", "smd", "bin"],
        // The console's id says which a cartridge is for. No-Intro's Game Gear set names the cartridges of the
        // Game Gear's Master System mode .sms.
        "sms" => &["sms"],
        "gg" => &["gg", "sms"],
        "sg1000" => &["sg"],
        "sgx" => &["sgx"],
        "a2600" => &["a26"],
        "mars" => &["32x", "bin"],
        "neogeo" => &["neo"],
        "a7800" => &["a78"],
        "lynx" => &["lyx", "o"],
        "ws" => &["ws", "wsc"],
        "vb" => &["vb", "vboy"],
        "n3ds" => &["3dsx"],
        "wii" => &["dol"],
        "pce" => &["pce"],
        // One core for both, which goes by the cartridge's header.
        "gb" => &["gb", "sgb", "gbc"],
        "gbc" => &["gbc", "cgb", "gb"],
        "gba" => &["gba", "agb"],
        "n64" => &["z64", "n64", "v64", "u64"],
        "pico8" => &["p8.png", "p8"],
        _ => return None,
    })
}

/// Whether a file name ends in one of these extensions.
fn has_extension(extensions: &[&str], file: &str) -> bool {
    let file = file.to_lowercase();
    extensions.iter().any(|e| file.len() > e.len() + 1 && file.ends_with(e) && file.as_bytes()[file.len() - e.len() - 1] == b'.')
}

/// A file in an archive.
#[derive(Clone, Debug, PartialEq)]
pub struct Member {
    /// Its path in the archive, with / between folders.
    pub name: String,
    pub size: u64,
    /// Where it is among the archive's members, as the format counts them.
    index: usize,
}

impl Member {
    /// Its name without its folders.
    pub fn file_name(&self) -> &str {
        self.name.rsplit('/').next().unwrap_or(&self.name)
    }

    /// What a Mac's archiver adds, a folder of its own and files named with a dot.
    fn hidden(&self) -> bool {
        self.name.starts_with("__MACOSX/") || self.file_name().starts_with('.')
    }

    /// What comes with a game and is not it: notes, pictures, checksums and the like.
    fn aside(&self) -> bool {
        const ASIDE: [&str; 21] = [
            "txt", "nfo", "diz", "url", "htm", "html", "pdf", "doc", "rtf", "jpg", "jpeg", "png", "gif", "bmp", "sfv", "md5",
            "sha1", "ini", "cfg", "exe", "dll",
        ];
        self.hidden() || has_extension(&ASIDE, self.file_name())
    }
}

enum Kind {
    Zip,
    Rar,
    SevenZip,
}

/// An archive's kind by its first bytes, so a .zip that is really a .rar still opens.
fn kind(path: &Path) -> Result<Kind, String> {
    let mut head = [0; 6];
    File::open(path).and_then(|mut f| f.read_exact(&mut head)).map_err(|e| format!("{}: {e}", path.display()))?;
    match &head {
        [b'P', b'K', 3, 4, ..] | [b'P', b'K', 5, 6, ..] => Ok(Kind::Zip),
        [b'R', b'a', b'r', b'!', ..] | [b'R', b'E', b'~', b'^', ..] => Ok(Kind::Rar),
        [b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c] => Ok(Kind::SevenZip),
        _ => Err(format!("{}: not an archive read here", path.display())),
    }
}

fn zip_of(path: &Path) -> Result<(File, Vec<zip::Entry>), String> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let entries = zip::entries(&mut file)?;
    Ok((file, entries))
}

/// A .rar and the later volumes of its set beside it.
fn rar_of(path: &Path) -> Result<Vec<Archive>, String> {
    let volumes = std::iter::once(path.to_owned()).chain(later_volumes(path));
    volumes.map(|p| RarReader::read_path(p).map_err(|e| e.to_string())).collect()
}

fn sevenz_of(path: &Path) -> Result<ArchiveReader<File>, String> {
    let file = File::open(path).map_err(|e| e.to_string())?;
    ArchiveReader::new(file, Password::empty()).map_err(|e| e.to_string())
}

/// The files in an archive, in its order.
pub fn members(path: &Path) -> Result<Vec<Member>, String> {
    let named = |e: String| format!("{}: {e}", path.display());
    Ok(match kind(path)? {
        Kind::Zip => zip_of(path).map_err(named)?.1.into_iter().map(|e| e.member).collect(),
        Kind::Rar => {
            let volumes = rar_of(path).map_err(named)?;
            let members = rars::volume_members(&volumes).map_err(|e| named(e.to_string()))?;
            let listed = members.iter().enumerate().filter(|(_, m)| !m.meta.is_directory && !m.meta.is_redirection);
            listed.map(|(index, m)| Member { name: m.meta.name_lossy().replace('\\', "/"), size: m.meta.unpacked_size, index }).collect()
        }
        Kind::SevenZip => {
            let reader = sevenz_of(path).map_err(named)?;
            let files = reader.archive().files.iter().enumerate().filter(|(_, f)| f.has_stream && !f.is_directory);
            files.map(|(index, f)| Member { name: f.name.clone(), size: f.size, index }).collect()
        }
    })
}

/// One file of an archive, whole, its checksum verified.
pub fn read(path: &Path, member: &Member) -> Result<Vec<u8>, String> {
    let named = |e: String| format!("{} in {}: {e}", member.name, path.display());
    if member.size > MOST {
        return Err(named("too big for a cartridge".into()));
    }
    match kind(path)? {
        Kind::Zip => {
            let (mut file, entries) = zip_of(path).map_err(named)?;
            let entry = entries.get(member.index).ok_or_else(|| named("gone from the archive".into()))?;
            zip::read(&mut file, entry).map_err(named)
        }
        Kind::Rar => {
            let volumes = rar_of(path).map_err(named)?;
            let options = ArchiveReadOptions::new()
                .with_max_member_output_bytes(MOST)
                .with_max_total_output_bytes(SOLID_MOST)
                .with_rar50_dictionary_size_limit(RAR_DICTIONARY);
            let bytes = match &volumes[..] {
                [archive] => archive.read_member_at_with_options(member.index, options),
                set => rars::read_volume_member_at_with_options(set, member.index, options),
            };
            let bytes = bytes.map_err(|e| named(e.to_string()))?;
            bytes.ok_or_else(|| named("gone from the archive".into()))
        }
        Kind::SevenZip => sevenz_of(path).map_err(named)?.read_file(&member.name).map_err(|e| named(e.to_string())),
    }
}

/// Which of an archive's files is a console's game: of those with one of its extensions the best dump
/// (`preference`; the first of equals), else the only file that is not a note or a picture (the folder it
/// sits in says which console it is for; the core checks it). None for a console whose games cannot be in
/// an archive. The game host plays this file and the game library knows the game by it, so the library names
/// what plays.
pub fn game_in<'m>(members: &'m [Member], sys: &str) -> Option<&'m Member> {
    let extensions = extensions(sys)?;
    let named = members
        .iter()
        .filter(|m| !m.hidden() && has_extension(extensions, m.file_name()))
        .min_by_key(|m| preference(m.file_name()));
    let mut others = members.iter().filter(|m| !m.aside());
    named.or_else(|| others.next().filter(|_| others.next().is_none()))
}

/// How good a dump a file is by its name's tags, the better first, for an archive with several dumps of a game
/// (a GoodTools set: "Castle of Illusion (J) [S][!].gg", "... (J) [S][h1].gg", "... (U) [S][!].gg"): a sound
/// dump before a bad, hacked, overdumped, trained, fixed or pirate one ([b1], [h1], [o1], [t1], [f1], [p1]) and
/// before a beta, prototype, demo, sample, hack or pirate release; a verified one ([!]) before the others; then
/// the USA's, the world's and Europe's before the rest (No-Intro's words or GoodTools' letters: U, W, E), as
/// the game library ranks a game's dumps.
fn preference(name: &str) -> (bool, bool, u8) {
    const ODD: [&str; 7] = ["Beta", "Proto", "Demo", "Sample", "Pirate", "Hack", "Unl"];
    let (mut odd, mut verified, mut region) = (false, false, 3u8);
    let mut rest = name;
    while let Some(open) = rest.find(['(', '[']) {
        let close = if rest[open..].starts_with('(') { ')' } else { ']' };
        let Some(len) = rest[open + 1..].find(close) else { break };
        let tag = &rest[open + 1..open + 1 + len];
        rest = &rest[open + 2 + len..];
        if close == ']' {
            verified |= tag == "!";
            odd |= tag.starts_with(['b', 'h', 'o', 't', 'f', 'p']);
            continue;
        }
        let words: Vec<&str> = tag.split([',', ' ']).filter(|w| !w.is_empty()).collect();
        odd |= words.iter().any(|w| ODD.contains(w));
        let goodtools = !tag.is_empty() && tag.chars().all(|c| "JUEWB".contains(c));
        for (at, (word, letter)) in [("USA", 'U'), ("World", 'W'), ("Europe", 'E')].into_iter().enumerate() {
            if words.contains(&word) || (goodtools && tag.contains(letter)) {
                region = region.min(at as u8);
            }
        }
    }
    (odd, !verified, region)
}

/// The game of a console in an archive, whole.
pub fn read_game(path: &Path, sys: &str) -> Result<Vec<u8>, String> {
    let members = members(path)?;
    let game = game_in(&members, sys).ok_or_else(|| format!("{}: no {sys} game in it", path.display()))?;
    read(path, game)
}

/// A .zip of these files, deflated when asked, as an archiver would write it: for the tests of the
/// crates that open archives.
pub fn zip(files: &[(&str, &[u8])], deflated: bool) -> Vec<u8> {
    let (mut out, mut directory) = (Vec::new(), Vec::new());
    for &(name, bytes) in files {
        let offset = out.len() as u32;
        let packed = if deflated { miniz_oxide::deflate::compress_to_vec(bytes, 6) } else { bytes.to_vec() };
        let method: u16 = if deflated { 8 } else { 0 };
        let common = |out: &mut Vec<u8>| {
            out.extend(20u16.to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(method.to_le_bytes());
            out.extend([0; 4]);
            out.extend(crc32fast::hash(bytes).to_le_bytes());
            out.extend((packed.len() as u32).to_le_bytes());
            out.extend((bytes.len() as u32).to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
        };
        out.extend(0x0403_4b50u32.to_le_bytes());
        common(&mut out);
        out.extend(0u16.to_le_bytes());
        out.extend(name.as_bytes());
        out.extend(&packed);
        directory.extend(0x0201_4b50u32.to_le_bytes());
        directory.extend(20u16.to_le_bytes());
        common(&mut directory);
        directory.extend([0; 12]);
        directory.extend(offset.to_le_bytes());
        directory.extend(name.as_bytes());
    }
    let start = out.len() as u32;
    out.extend(&directory);
    out.extend(0x0605_4b50u32.to_le_bytes());
    out.extend([0; 4]);
    out.extend((files.len() as u16).to_le_bytes());
    out.extend((files.len() as u16).to_le_bytes());
    out.extend((directory.len() as u32).to_le_bytes());
    out.extend(start.to_le_bytes());
    out.extend(0u16.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn data(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)
    }

    fn written(name: &str, bytes: &[u8]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("sol-archive-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn archives_by_name_and_a_set_by_its_first_part() {
        for (file, is) in [
            ("Game (USA).zip", true),
            ("Game.RAR", true),
            ("Game.7z", true),
            ("Game.part1.rar", true),
            ("Game.part01.rar", true),
            ("Game.part2.rar", false),
            ("Game.part12.rar", false),
            ("Game.r00", false),
            ("Game.nes", false),
            (".zip", false),
        ] {
            assert_eq!(is_archive(file), is, "{file}");
        }
    }

    #[test]
    fn a_sets_first_volume_and_later_ones() {
        for (file, first) in [
            ("Game.part2.rar", Some("Game.part1.rar")),
            ("Game.part02.rar", Some("Game.part01.rar")),
            ("Game.PART3.RAR", Some("Game.part1.rar")),
            ("Game.r00", Some("Game.rar")),
            ("Game.part1.rar", None),
            ("Game.rar", None),
            ("Game.rom", None),
            ("Game.nes", None),
        ] {
            assert_eq!(first_volume(file).as_deref(), first, "{file}");
        }
        let names = |path: &Path| -> Vec<String> { later_volumes(path).iter().map(|p| p.file_name().unwrap().to_string_lossy().into_owned()).collect() };
        assert_eq!(names(&data("multivol.part1.rar")), ["multivol.part2.rar", "multivol.part3.rar"]);
        let old = data("compressed_multivol_prng_rar300.rar");
        assert_eq!(names(&old).len(), 4);
        assert!(names(&data("game.7z")).is_empty() && names(&data("solid.rar")).is_empty());
    }

    #[test]
    fn a_zip_stored_or_deflated_and_its_game() {
        let rom = vec![7u8; 40_000];
        for deflated in [false, true] {
            let archive = zip(&[("readme.txt", b"notes"), ("roms/Game (USA).sfc", &rom)], deflated);
            let path = written(&format!("g{deflated}.zip"), &archive);
            let found = members(&path).unwrap();
            assert_eq!(found.len(), 2);
            let game = game_in(&found, "snes").unwrap();
            assert_eq!((game.name.as_str(), game.file_name(), game.size), ("roms/Game (USA).sfc", "Game (USA).sfc", 40_000));
            assert_eq!(read_game(&path, "snes").unwrap(), rom);
        }
    }

    #[test]
    fn a_damaged_zip_is_said_to_be() {
        let mut archive = zip(&[("Game.gba", b"cartridge")], false);
        archive[30 + "Game.gba".len()] ^= 1;
        let path = written("damaged.zip", &archive);
        assert!(read_game(&path, "gba").unwrap_err().contains("CRC"));
    }

    #[test]
    fn the_game_among_an_archives_files() {
        let member = |name: &str| Member { name: name.into(), size: 1, index: 0 };
        let found = [member("__MACOSX/._Game.nes"), member("info.nfo"), member("Game.nes"), member("Game (Rev A).nes")];
        assert_eq!(game_in(&found, "nes").unwrap().name, "Game.nes");
        // A file by any name, when it is the only one that could be the game.
        assert_eq!(game_in(&[member("info.txt"), member("dump.bin")], "gba").unwrap().name, "dump.bin");
        assert_eq!(game_in(&[member("a.bin"), member("b.bin")], "gba"), None);
        assert_eq!(game_in(&[member("info.txt")], "gba"), None);
        // A cartridge's PICO-8 picture is a game, a Game Boy's other kind too.
        assert_eq!(game_in(&[member("Celeste.p8.png")], "pico8").unwrap().name, "Celeste.p8.png");
        assert_eq!(game_in(&[member("Game.gbc")], "gb").unwrap().name, "Game.gbc");
        for (sys, cart) in [("snes", "Duo.st"), ("snes", "Pack.BS"), ("gb", "Game.sgb")] {
            let files = [member("Duo.slot-b"), member("bsx.rom"), member(cart)];
            assert_eq!(game_in(&files, sys).unwrap().name, cart);
        }
        // Several dumps of one game: a sound one before a hack, a verified one, the USA's before Japan's.
        let goodtools = ["C (J) [S][!].gg", "C (J) [S][h1].gg", "C (U) [S][h1].gg", "C (U) [S][!].gg"].map(member);
        assert_eq!(game_in(&goodtools, "gg").unwrap().name, "C (U) [S][!].gg");
        let no_intro = ["Game (Japan).sms", "Game (Europe) (Beta).sms", "Game (Europe).sms", "Game (USA, Europe).sms"];
        assert_eq!(game_in(&no_intro.map(member), "sms").unwrap().name, "Game (USA, Europe).sms");
        assert_eq!(game_in(&["Game (E) [b1].sms", "Game (E).sms"].map(member), "sms").unwrap().name, "Game (E).sms");
        // Of equals the first: a revision is no worse a dump.
        assert_eq!(game_in(&["Game (Rev 1).nes", "Game.nes"].map(member), "nes").unwrap().name, "Game (Rev 1).nes");
        // The Game Gear's folder takes a Master System dump of a cartridge of its Master System mode.
        let castle = "Castle of Illusion (USA, Europe, Brazil) (En).sms";
        assert_eq!(game_in(&[member(castle)], "gg").unwrap().name, castle);
        // Discs are not read from archives.
        assert_eq!(game_in(&[member("Game.cue"), member("Game.bin")], "ps1"), None);
    }

    /// RAR 5 and RAR 3, solid and compressed, written by WinRAR itself (rars' Apache-2.0 fixtures),
    /// and a .7z from 7-Zip, of what each holds.
    #[test]
    fn real_rar_and_7z_archives() {
        let solid = data("solid.rar");
        let found = members(&solid).unwrap();
        assert_eq!(found.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(), ["hello.txt", "tiny.txt"]);
        // tiny.txt is solid: it needs hello.txt decoded first.
        let tiny = read(&solid, &found[1]).unwrap();
        assert_eq!((tiny.len(), crc32fast::hash(&tiny)), (9, 0xD27B_5891));
        // RAR 3's strongest method with its RGB filter, the sums as unrar gives them.
        let filtered = data("filtered.rar");
        let found = members(&filtered).unwrap();
        assert_eq!(found[0].name, "rgb_gradient_24bit.bmp");
        let bytes = read(&filtered, &found[0]).unwrap();
        assert_eq!((bytes.len(), crc32fast::hash(&bytes)), (196_662, 0xBF03_AA49));
        // Sets over several volumes, named both ways, the sums unrar's.
        for (first, sum) in [("multivol.part1.rar", 0xB9C5_4415), ("compressed_multivol_prng_rar300.rar", 0x96DE_2BEF)] {
            let found = members(&data(first)).unwrap();
            assert_eq!((found.len(), found[0].size), (1, 4096), "{first}");
            let bytes = read(&data(first), &found[0]).unwrap();
            assert_eq!((bytes.len(), crc32fast::hash(&bytes)), (4096, sum), "{first}");
        }
        let seven = data("game.7z");
        let found = members(&seven).unwrap();
        let game = game_in(&found, "gba").unwrap();
        assert_eq!(game.file_name(), "Game (USA).gba");
        let bytes = read(&seven, game).unwrap();
        assert_eq!((bytes.len(), crc32fast::hash(&bytes)), (200_000, 0xDD5E_C6B0));
    }
}
