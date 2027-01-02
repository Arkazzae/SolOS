//! sold covers [KIND...]: pictures of the card's games. Box art first from the
//! owner's cloud when one is linked: a console folder without the pack the
//! cloud keeps for it (a fresh card) gets it, and its games their pictures.
//! The folder's text pack comes the same way (gamedb.rs), and the games are
//! known again with it; so do its title screens and frames of play, when the
//! kinds ask for them.
//! Then from libretro-thumbnails (thumbnails.libretro.com), box art unless the kinds
//! (KINDS: boxart, snap, title, logo) say otherwise; found by the No-Intro,
//! Redump or FBNeo name sold games knows each by (gamedb.rs), else another
//! region's of the same game, else the file's own name; kept next to them on
//! the card, <console's folder>/media/<kind>/<file's name>.png, where solui
//! looks for them (games.rs) and where one's own can go from a computer. A
//! game that has one already, fetched or one's own, is skipped, so it only
//! fetches what is new. It prints `cover I N` as it goes through the games
//! (each kind's in turn) and `covers GOT MISSING` at the end: pictures
//! fetched, pictures libretro has none of (a hack, a game no table knows, an
//! arcade game's logo), or that could not be asked for: a request that fails is
//! tried again a few times, then counts as a miss, and the run ends (after
//! that line, with an error) only when the network is gone for several games.

use std::collections::HashMap;
use std::error::Error;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use crate::gamedb::{self, Entry, Table};
use crate::{cloud, data, games, ntp};

type Res<T> = Result<T, Box<dyn Error>>;

const BASE: &str = "https://thumbnails.libretro.com";

/// Each console's directory in libretro-thumbnails. PICO-8 uses the
/// cartridge's own .p8.png image. Sega PICO is a different system.
const SYSTEMS: &[(&str, &str)] = &[
    ("nes", "Nintendo - Nintendo Entertainment System"),
    ("snes", "Nintendo - Super Nintendo Entertainment System"),
    ("md", "Sega - Mega Drive - Genesis"),
    ("sms", "Sega - Master System - Mark III"),
    ("gb", "Nintendo - Game Boy"),
    ("gbc", "Nintendo - Game Boy Color"),
    ("gba", "Nintendo - Game Boy Advance"),
    ("gg", "Sega - Game Gear"),
    ("nds", "Nintendo - Nintendo DS"),
    ("ps1", "Sony - PlayStation"),
    ("ps2", "Sony - PlayStation 2"),
    ("xbox", "Microsoft - Xbox"),
    ("psp", "Sony - PlayStation Portable"),
    ("n64", "Nintendo - Nintendo 64"),
    ("gamecube", "Nintendo - GameCube"),
    ("dc", "Sega - Dreamcast"),
    ("sg1000", "Sega - SG-1000"),
    ("sgx", "NEC - PC Engine SuperGrafx"),
    ("a2600", "Atari - 2600"),
    ("segacd", "Sega - Mega-CD - Sega CD"),
    ("mars", "Sega - 32X"),
    ("pcecd", "NEC - PC Engine CD - TurboGrafx-CD"),
    ("neogeo", "SNK - Neo Geo"),
    ("a7800", "Atari - 7800"),
    ("lynx", "Atari - Lynx"),
    ("ws", "Bandai - WonderSwan"),
    ("vb", "Nintendo - Virtual Boy"),
    ("n3ds", "Nintendo - Nintendo 3DS"),
    ("wii", "Nintendo - Wii"),
    ("pce", "NEC - PC Engine - TurboGrafx 16"),
    ("saturn", "Sega - Saturn"),
];

fn thumbnail_system(sys: &str, file: &str) -> Option<&'static str> {
    // The Color model shares the shelf but has a separate thumbnail library.
    if sys == "ws" && games::is_game(&["wsc"], file) {
        return Some("Bandai - WonderSwan Color");
    }
    SYSTEMS.iter().find(|(id, _)| *id == sys).map(|&(_, name)| name)
}

/// The kinds of pictures, as the card's folders and libretro-thumbnails'
/// name them: box art, a frame of the game, its title screen, its logo (on a
/// transparent ground; none for arcade games).
pub const KINDS: [(&str, &str); 4] =
    [("boxart", "Named_Boxarts"), ("snap", "Named_Snaps"), ("title", "Named_Titles"), ("logo", "Named_Logos")];

/// A box art is a few hundred kilobytes; more than this is not one.
const MOST: u64 = 4 << 20;

/// A game's names tried at most: its dump's and its other dumps', likelier
/// first.
const TRIES: usize = 4;

/// A request is made this many times before the picture counts as a miss: a reset connection or a failed DNS
/// lookup is what the Zero 2 W's Wi-Fi does now and then (see ra.rs).
const ATTEMPTS: u32 = 3;

/// The wait before a request is made again, once, and twice as long before the next time.
const PAUSE: Duration = Duration::from_millis(700);

/// This many games in a row that could not be asked about at all, and the network is taken to be gone: a
/// request can take 20 s, and a thousand games would take hours to give up one by one.
const LOST: usize = 5;

pub fn run(kinds: &[&str]) -> Res<()> {
    let kinds: Vec<(&str, &str)> = match kinds {
        [] => vec![KINDS[0]],
        kinds => {
            let kind = |k: &&str| KINDS.iter().find(|(kind, _)| kind == k).copied().ok_or(format!("no such kind: {k}"));
            kinds.iter().map(kind).collect::<Result<_, _>>()?
        }
    };
    // HTTPS needs the time.
    ntp::ensure()?;
    let agent: ureq::Agent =
        ureq::Agent::config_builder().http_status_as_error(false).timeout_global(Some(Duration::from_secs(20))).build().into();
    let root = games::mounted_root()?;
    let tables = gamedb::tables();
    let choices = gamedb::choices(&gamedb::matches());
    // What this reads from the card and writes to it again beside other runs (the games, the notes of the
    // pictures, a picture itself) it does under the lock, and not while it waits for the network.
    let known = gamedb::update(&root, &tables, &choices, |_, _| {})?;
    let mut loaded: HashMap<&str, Table> = HashMap::new();
    let (mut got, texts) = from_cloud(&root, &known, &kinds);
    // What came with a text pack goes into games.tsv.
    let known = if texts { gamedb::update(&root, &tables, &choices, |_, _| {})? } else { known };
    let mut fetches = gamedb::Fetches::default();
    let (mut missing, mut lost) = (0, 0);
    let mut gave_up = None;
    let each = kinds.iter().flat_map(|&kind| known.iter().map(move |game| (kind, game)));
    for (i, ((kind, folder), (game, entry))) in each.enumerate() {
        println!("cover {} {}", i + 1, kinds.len() * known.len());
        let stem = games::stem(&game.file);
        let media = root.join(&game.dir).join("media");
        let dir = media.join(kind);
        if ["png", "webp"].iter().any(|ext| dir.join(format!("{stem}.{ext}")).exists()) {
            continue;
        }
        let Some(system) = thumbnail_system(game.sys, &game.file) else { continue };
        let table = loaded.entry(game.sys).or_insert_with(|| Table::load(&tables, game.sys));
        let names = entry.as_ref().map_or_else(|| vec![stem], |e| table.names_of(&e.name));
        match fetch(&agent, system, folder, &names) {
            Ok(Some(png)) => {
                lost = 0;
                let _held = gamedb::lock();
                // One that came while this waited, from a pack or another run, stays.
                if gamedb::picture(&media, kind, stem).is_some() {
                    continue;
                }
                data::replace(&dir.join(format!("{stem}.png")), &png)?;
                fetches.note(&media, kind, stem, entry.as_ref().map_or("", |e| &e.name), &png);
                if fetches.due() {
                    fetches.save()?;
                }
                got += 1;
            }
            Ok(None) => (missing, lost) = (missing + 1, 0),
            Err(why) => {
                eprintln!("sold: {stem}: {why}");
                (missing, lost) = (missing + 1, lost + 1);
                if lost == LOST {
                    gave_up = Some(why);
                    break;
                }
            }
        }
    }
    fetches.save()?;
    println!("covers {got} {missing}");
    match gave_up {
        Some(why) => Err(format!("no network for {LOST} games in a row: {why}").into()),
        None => Ok(()),
    }
}

/// A console's picture from a folder of libretro-thumbnails, under the
/// first of names it has it under (a disc's without "(Disc 1)" too), trying
/// TRIES of them. None when libretro has none; an error when a request could not be made, after ATTEMPTS
/// tries, and then the other names are not tried.
fn fetch(agent: &ureq::Agent, system: &str, folder: &str, names: &[&str]) -> Res<Option<Vec<u8>>> {
    let mut tried: Vec<String> = Vec::new();
    for name in names.iter().flat_map(|n| [n.to_string(), n.replace(" (Disc 1)", "")]) {
        if tried.contains(&name) {
            continue;
        }
        if tried.len() == TRIES {
            break;
        }
        let url = format!("{BASE}/{}/{folder}/{}.png", encode(system), encode(&libretro_name(&name)));
        tried.push(name);
        if let Some(png) = retrying(ATTEMPTS, PAUSE, || ask(agent, &url))? {
            return Ok(Some(png));
        }
    }
    Ok(None)
}

/// One request for a picture.
fn ask(agent: &ureq::Agent, url: &str) -> Res<Option<Vec<u8>>> {
    let reply = agent.get(url).call()?;
    picture(reply.status().as_u16(), reply.into_body().into_reader())
}

/// What a reply is: a PNG picture, or none when libretro has no such file or what came is no cover. An error
/// for what may be right the next time, a server's trouble or a body that broke off.
fn picture(status: u16, body: impl Read) -> Res<Option<Vec<u8>>> {
    if status == 429 || status >= 500 {
        return Err(format!("the server said {status}").into());
    }
    if status != 200 {
        return Ok(None);
    }
    let mut png = Vec::new();
    body.take(MOST + 1).read_to_end(&mut png)?;
    // A body over the cap was cut at it and cannot be decoded.
    Ok((png.len() as u64 <= MOST && png.starts_with(b"\x89PNG")).then_some(png))
}

/// What once makes, made again after a pause (longer each time) while it fails, up to attempts times in all;
/// the last failure when none went through.
fn retrying<T>(attempts: u32, pause: Duration, mut once: impl FnMut() -> Res<T>) -> Res<T> {
    let mut tried = 1;
    loop {
        match once() {
            Err(_) if tried < attempts => {
                std::thread::sleep(pause * tried);
                tried += 1;
            }
            done => return done,
        }
    }
}

/// How long a pack may take to come: a PlayStation's is over 100 MB, over Wi-Fi.
const PACK_TIME: Duration = Duration::from_secs(1200);

/// The packs the card's console folders lack and the linked cloud keeps, then the pictures they bring: how
/// many, and whether a text pack came. No cloud, or one out of reach, leaves it to libretro-thumbnails.
fn from_cloud(root: &Path, known: &[(games::Found, Option<Entry>)], kinds: &[(&str, &str)]) -> (usize, bool) {
    let Ok(client) = cloud::Client::connect(PACK_TIME) else { return (0, false) };
    let kept = client.packs().unwrap_or_else(|why| {
        eprintln!("sold: packs in the cloud: {why}");
        Vec::new()
    });
    let (mut came, mut texts) = (false, false);
    let mut seen: Vec<&str> = Vec::new();
    for (game, _) in known {
        if seen.contains(&&game.dir[..]) {
            continue;
        }
        seen.push(&game.dir);
        let media = root.join(&game.dir).join("media");
        let one = |name: String, to: &str, check: fn(&Path) -> io::Result<()>| -> bool {
            let Some(&(_, size)) = kept.iter().find(|(n, _)| *n == name) else { return false };
            if std::fs::metadata(media.join(to)).is_ok_and(|m| m.len() == size) {
                return false;
            }
            println!("pack {name}");
            take(&client, &name, size, &media, to, check).map_err(|why| eprintln!("sold: pack {name}: {why}")).is_ok()
        };
        came |= one(format!("{}.pack", game.sys), PACK, |path| Pack::open(path).map(drop));
        for kind in PACKED.iter().filter(|k| **k != "boxart" && kinds.iter().any(|(asked, _)| asked == *k)) {
            came |= one(format!("{}{kind}.pack", game.sys), &format!("{kind}.pack"), |path| Pack::open(path).map(drop));
        }
        texts |= one(format!("{}db.pack", game.sys), gamedb::GAMEDB, gamedb::gamedb_check);
    }
    if !came {
        return (0, texts);
    }
    // The downloads are done: this is local and quick, and the pictures are noted beside other runs.
    let unpacked = {
        let _held = gamedb::lock();
        unpack(root, known)
    };
    let pictures = unpacked.unwrap_or_else(|why| {
        eprintln!("sold: box art from a pack: {why}");
        0
    });
    (pictures, texts)
}

/// A pack from the cloud into a folder's media, whole and a pack, or not at all.
fn take(client: &cloud::Client, name: &str, size: u64, media: &Path, to: &str, check: fn(&Path) -> io::Result<()>) -> Res<()> {
    std::fs::create_dir_all(media)?;
    let (part, mut file) = data::temporary(media, 0o644)?;
    let result = (|| -> Res<()> {
        let got = client.pack(name, &mut file)?;
        file.sync_all()?;
        if got != size {
            return Err(format!("{got} of {size} bytes").into());
        }
        check(&part)?;
        Ok(data::rename(&part, &media.join(to))?)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    result
}

/// A console folder's own box art, without a network: sold/tools/covers.py
/// makes it from libretro-thumbnails, a picture for each dump the console's
/// table knows (one per game, WebP), and it is copied to the card. Text,
/// then the pictures:
///
///   SOL BOXART 1
///   console nes
///   source libretro-thumbnails/<repository> <commit>
///   pictures N
///   <empty line>
///   NAME<TAB>OFFSET<TAB>LENGTH     a line per dump, sorted by name
///   <empty line>
///   the pictures, OFFSET counting from here
pub const PACK: &str = "boxart.pack";

/// The kinds of pictures that come in packs, <kind>.pack in a console
/// folder's media, the same format: box art, title screens, frames of play.
const PACKED: [&str; 3] = ["boxart", "title", "snap"];

/// A pack's index and where its pictures start.
struct Pack {
    file: File,
    index: HashMap<String, (u64, u64)>,
    data: u64,
}

impl Pack {
    fn open(path: &Path) -> io::Result<Pack> {
        let mut reader = BufReader::new(File::open(path)?);
        let mut line = String::new();
        let mut read = 0u64;
        let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {why}", path.display()));
        let mut next = |reader: &mut BufReader<File>, line: &mut String| -> io::Result<bool> {
            line.clear();
            // A dump name and its two numbers fit comfortably in one bounded text line.
            let n = reader.by_ref().take(8193).read_line(line)?;
            if n == 0 || n > 8192 || !line.ends_with('\n') {
                return Err(bad("incomplete or oversized header/index line"));
            }
            read += n as u64;
            Ok(line != "\n")
        };
        if !next(&mut reader, &mut line)? || line != "SOL BOXART 1\n" {
            return Err(bad("not a pack of box art"));
        }
        while next(&mut reader, &mut line)? {}
        let mut index = HashMap::new();
        while next(&mut reader, &mut line)? {
            let mut fields = line.trim_end_matches('\n').split('\t');
            let (Some(name), Some(offset), Some(length)) = (fields.next(), fields.next(), fields.next()) else {
                return Err(bad("an index line without its offset and length"));
            };
            let (Ok(offset), Ok(length)) = (offset.parse::<u64>(), length.parse::<u64>()) else { return Err(bad("an index line's numbers")) };
            index.insert(name.to_owned(), (offset, length));
        }
        let mut file = reader.into_inner();
        let size = file.metadata()?.len();
        for &(offset, length) in index.values() {
            let end = read.checked_add(offset).and_then(|at| at.checked_add(length));
            if length > MOST || end.is_none_or(|end| end > size) {
                return Err(bad("a picture outside the pack"));
            }
        }
        file.seek(SeekFrom::Start(read))?;
        Ok(Pack { file, index, data: read })
    }

    /// A dump's picture, when the pack has one.
    fn picture(&mut self, name: &str) -> io::Result<Option<Vec<u8>>> {
        let Some(&(offset, length)) = self.index.get(name) else { return Ok(None) };
        if length > MOST {
            return Ok(None);
        }
        self.file.seek(SeekFrom::Start(self.data + offset))?;
        let mut bytes = vec![0; length as usize];
        self.file.read_exact(&mut bytes)?;
        Ok((bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP")).then_some(bytes))
    }
}

/// Each known game gets the pictures it lacks from its console folder's
/// packs, those the folder has: <folder>/media/<kind>/<file's name>.webp,
/// noted as fetched so that they go when the game turns out to be another.
/// Returns how many it took; a pack it cannot read is said on stderr and left
/// alone. The caller holds the lock (gamedb::lock).
pub fn unpack(root: &Path, known: &[(games::Found, Option<Entry>)]) -> io::Result<usize> {
    let mut packs: HashMap<(&str, &str), Option<Pack>> = HashMap::new();
    let mut fetches = gamedb::Fetches::default();
    let mut took = 0;
    for (game, entry) in known {
        let Some(entry) = entry else { continue };
        let media = root.join(&game.dir).join("media");
        let stem = games::stem(&game.file);
        for kind in PACKED {
            if gamedb::picture(&media, kind, stem).is_some() {
                continue;
            }
            let pack = packs.entry((&game.dir, kind)).or_insert_with(|| {
                let path = media.join(format!("{kind}.pack"));
                path.is_file().then(|| Pack::open(&path)).and_then(|p| p.map_err(|why| eprintln!("sold: {why}")).ok())
            });
            let Some(pack) = pack else { continue };
            if let Some(webp) = pack.picture(&entry.name)? {
                data::replace(&media.join(kind).join(format!("{stem}.webp")), &webp)?;
                fetches.note(&media, kind, stem, &entry.name, &webp);
                took += 1;
                if fetches.due() {
                    fetches.save()?;
                }
            }
        }
    }
    fetches.save()?;
    Ok(took)
}

/// A name as libretro-thumbnails files it: the characters a file name cannot
/// have on every system become underscores.
fn libretro_name(name: &str) -> String {
    name.chars().map(|c| if "&*/:`<>?\\|\"".contains(c) { '_' } else { c }).collect()
}

/// Percent-encoded for a URL's path, all but the unreserved characters.
fn encode(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_console_except_pico8_has_one_default_thumbnail_directory() {
        for (sys, ..) in games::CONSOLES {
            let folders = SYSTEMS.iter().filter(|(s, _)| *s == sys).count();
            assert_eq!(folders, usize::from(sys != "pico8"), "{sys}");
        }
        assert!(SYSTEMS.contains(&("pce", "NEC - PC Engine - TurboGrafx 16")));
        assert!(SYSTEMS.contains(&("saturn", "Sega - Saturn")));
        assert_eq!(thumbnail_system("ws", "Mono.ws"), Some("Bandai - WonderSwan"));
        assert_eq!(thumbnail_system("ws", "Colour.WSC"), Some("Bandai - WonderSwan Color"));
    }

    /// A pack as tools/covers.py makes it, of pictures by dump name.
    fn pack(pictures: &[(&str, &[u8])]) -> Vec<u8> {
        let mut names: Vec<&(&str, &[u8])> = pictures.iter().collect();
        names.sort_by_key(|(n, _)| n.as_bytes());
        let (mut index, mut data) = (String::new(), Vec::new());
        for (name, bytes) in names {
            index.push_str(&format!("{name}\t{}\t{}\n", data.len(), bytes.len()));
            data.extend_from_slice(bytes);
        }
        let head = format!("SOL BOXART 1\nconsole nes\nsource test 0\npictures {}\n\n", pictures.len());
        [head.as_bytes(), index.as_bytes(), b"\n", &data].concat()
    }

    fn webp(tag: &[u8]) -> Vec<u8> {
        [b"RIFF\0\0\0\0WEBP", tag].concat()
    }

    #[test]
    fn box_art_from_the_folders_pack() {
        use crate::gamedb::{update, Choices};
        use std::fs;
        let root = data::scratch("covers-pack");
        let tables = root.join("tables");
        fs::create_dir_all(&tables).unwrap();
        let table = "name\tcrc\tdeveloper\nTetris (USA)\t44444444\tNintendo\nTetris (USA) (Tengen)\t55555555\tAtari Games\n\
            Mario (USA)\t66666666\tNintendo\n";
        fs::write(tables.join("nes.tsv"), table).unwrap();
        let media = root.join("nes/media");
        fs::create_dir_all(&media).unwrap();
        let (nintendo, tengen) = (webp(b"Nintendo's"), webp(b"Tengen's"));
        let packed = pack(&[("Tetris (USA)", &nintendo), ("Tetris (USA) (Tengen)", &tengen), ("Mario (USA)", b"not WebP")]);
        fs::write(media.join(PACK), packed).unwrap();
        for file in ["Tetris (USA).nes", "Mario (USA).nes", "mine.nes"] {
            fs::write(root.join("nes").join(file), file).unwrap();
        }
        fs::create_dir_all(media.join("boxart")).unwrap();
        fs::write(media.join("boxart/mine.png"), b"one's own").unwrap();

        update(&root, &tables, &Choices::new(), |_, _| {}).unwrap();
        assert_eq!(fs::read(media.join("boxart/Tetris (USA).webp")).unwrap(), nintendo);
        // What is not a WebP picture is not taken; one's own stays.
        assert!(!media.join("boxart/Mario (USA).webp").exists());
        assert_eq!(fs::read(media.join("boxart/mine.png")).unwrap(), b"one's own");

        // It turns out to be Tengen's: Nintendo's picture goes and Tengen's comes.
        let mut choices = Choices::new();
        choices.insert(("nes".into(), "Tetris (USA)".into()), "Tetris (USA) (Tengen)".into());
        update(&root, &tables, &choices, |_, _| {}).unwrap();
        assert_eq!(fs::read(media.join("boxart/Tetris (USA).webp")).unwrap(), tengen);

        // A pack that is not one leaves the games as they are.
        fs::write(media.join(PACK), b"something else").unwrap();
        fs::remove_file(media.join("boxart/Tetris (USA).webp")).unwrap();
        update(&root, &tables, &choices, |_, _| {}).unwrap();
        assert!(!media.join("boxart/Tetris (USA).webp").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn title_screens_and_frames_from_their_packs() {
        use crate::gamedb::{update, Choices};
        use std::fs;
        let root = data::scratch("covers-shots");
        let tables = root.join("tables");
        fs::create_dir_all(&tables).unwrap();
        fs::write(tables.join("nes.tsv"), "name\tcrc\nTetris (USA)\t44444444\nMario (USA)\t66666666\n").unwrap();
        let media = root.join("nes/media");
        fs::create_dir_all(&media).unwrap();
        for file in ["Tetris (USA).nes", "Mario (USA).nes"] {
            fs::write(root.join("nes").join(file), file).unwrap();
        }
        let (title, frame) = (webp(b"title"), webp(b"frame"));
        fs::write(media.join("title.pack"), pack(&[("Tetris (USA)", &title)])).unwrap();
        fs::write(media.join("snap.pack"), pack(&[("Tetris (USA)", &frame)])).unwrap();
        fs::create_dir_all(media.join("title")).unwrap();
        fs::write(media.join("title/Mario (USA).png"), b"one's own").unwrap();
        update(&root, &tables, &Choices::new(), |_, _| {}).unwrap();
        assert_eq!(fs::read(media.join("title/Tetris (USA).webp")).unwrap(), title);
        assert_eq!(fs::read(media.join("snap/Tetris (USA).webp")).unwrap(), frame);
        // A game a pack does not have, one's own picture, and no pack of box art at all.
        assert!(!media.join("snap/Mario (USA).webp").exists());
        assert_eq!(fs::read(media.join("title/Mario (USA).png")).unwrap(), b"one's own");
        assert!(!media.join("boxart/Tetris (USA).webp").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    /// Reads some bytes, then fails, as a connection reset in a body does.
    struct Breaks(&'static [u8]);

    impl Read for Breaks {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.0.is_empty() {
                return Err(io::Error::from(io::ErrorKind::ConnectionReset));
            }
            let n = self.0.len().min(buf.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    #[test]
    fn a_reply_is_a_cover_a_miss_or_worth_asking_again() {
        let png = |extra: usize| [b"\x89PNG".as_slice(), &vec![0; extra]].concat();
        assert_eq!(picture(200, png(100).as_slice()).unwrap(), Some(png(100)));
        // A file libretro does not have, and what is not a picture, are misses.
        assert!(picture(404, png(100).as_slice()).unwrap().is_none());
        assert!(picture(200, &b"<html>"[..]).unwrap().is_none());
        // The cap: a body of as many bytes is a cover, a longer one was cut and is none.
        assert!(picture(200, png(MOST as usize - 4).as_slice()).unwrap().is_some());
        assert!(picture(200, png(MOST as usize - 3).as_slice()).unwrap().is_none());
        // What may be better the next time is an error, not a miss.
        assert!(picture(503, png(100).as_slice()).is_err());
        assert!(picture(429, png(100).as_slice()).is_err());
        assert!(picture(200, Breaks(b"\x89PNG half of it")).is_err());
    }

    #[test]
    fn a_request_that_fails_is_made_again_a_few_times() {
        let mut calls = 0;
        let late = retrying(3, Duration::ZERO, || {
            calls += 1;
            if calls < 3 { Err("reset".into()) } else { Ok(calls) }
        });
        assert_eq!((late.unwrap(), calls), (3, 3));
        let mut calls = 0;
        let never: Res<()> = retrying(3, Duration::ZERO, || {
            calls += 1;
            Err(format!("miss {calls}").into())
        });
        assert_eq!((never.unwrap_err().to_string(), calls), ("miss 3".to_owned(), 3));
        // One that goes through the first time is made once.
        let mut calls = 0;
        assert_eq!(retrying(3, Duration::ZERO, || { calls += 1; Ok(calls) }).unwrap(), 1);
    }

    #[test]
    fn names_as_libretro_has_them() {
        assert_eq!(libretro_name("Mario & Luigi - Superstar Saga (USA)"), "Mario _ Luigi - Superstar Saga (USA)");
        assert_eq!(encode("Nintendo - Game Boy"), "Nintendo%20-%20Game%20Boy");
        assert_eq!(encode("Pokémon (USA)"), "Pok%C3%A9mon%20%28USA%29");
    }

    #[test]
    fn a_bad_pack_does_not_stop_other_folders() {
        let root = data::scratch("covers-bad-index");
        let mut known = Vec::new();
        let picture = webp(b"valid cover");
        for (sys, name, bytes) in [
            ("nes", "Broken", format!("SOL BOXART 1\n\nBroken\t{}\t12\n\nRIFF0000WEBP", u64::MAX).into_bytes()),
            ("gba", "Good", pack(&[("Good", &picture)])),
        ] {
            let media = root.join(sys).join("media");
            std::fs::create_dir_all(&media).unwrap();
            std::fs::write(media.join(PACK), bytes).unwrap();
            known.push((
                games::Found { sys, dir: sys.into(), file: format!("{name}.rom"), size: 0 },
                Some(Entry { name: name.into(), ..Entry::default() }),
            ));
        }
        assert_eq!(unpack(&root, &known).unwrap(), 1);
        assert_eq!(std::fs::read(root.join("gba/media/boxart/Good.webp")).unwrap(), picture);
        assert!(!root.join("nes/media/boxart/Broken.webp").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_pack_requires_a_complete_index_with_in_bounds_pictures() {
        let root = data::scratch("covers-invalid-pack");
        let path = root.join(PACK);
        for bytes in [
            b"SOL BOXART 1\n".to_vec(),
            b"SOL BOXART 1\n\nGame\t0\t12\n".to_vec(),
            b"SOL BOXART 1\n\nGame\t0\t13\n\nRIFF0000WEBP".to_vec(),
            b"SOL BOXART 1\n\nGame\t8\t12\n\nRIFF0000WEBP".to_vec(),
        ] {
            std::fs::write(&path, bytes).unwrap();
            assert!(Pack::open(&path).is_err(), "incomplete pack was accepted");
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
