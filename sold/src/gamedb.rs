//! sold games: the card's games as libretro-database knows them, from each
//! console's table in the image (sold/gamedb, by tools/gamedb.py; in
//! /usr/share/sol/gamedb, or SOL_GAMEDB for tests on a PC). A game is what
//! one has said it is (/data/matches), else known by its file's No-Intro,
//! Redump or FBNeo name, else by what is in it: a cartridge by its CRC (an
//! N64 dump in any byte order, without an iNES or a copier's header), a DS
//! card by the game code in its header, a PlayStation disc by the serial its
//! SYSTEM.CNF boots, a PSP disc by UMD_DATA.BIN and a GameCube disc by its header
//! (serial.rs), a Saturn disc by the product number in IP.BIN, an arcade
//! set by its zip's name,
//! else by its name without the tags (a translation is its game). Its
//! description is its game's (<console>.about.tsv). A console folder's own
//! media/gamedb.pack (from the owner's cloud, sold/tools/enrich.py) fills in
//! what the tables do not have and changes nothing they do. What it finds
//! goes next to the games, <console's folder>/media/games.tsv, for solui
//! (games.rs) and the pictures (covers.rs):
//!
//!   file  size  mtime  crc  ra  ra_source  name  year  developer  publisher  genre  players
//!   franchise  released  esrb  rumble  analog  about  about_source  chosen  title
//!
//! tab-separated, a game a line, the columns named by the first line after
//! the comments, empty for what is not known: a game no table knows has only
//! its file, size, time and CRC; chosen is 1 for a game one has said what it
//! is; title and any fact are what the owner wrote over the tables (/data/edits),
//! about_source then own. A PlayStation game kept in a folder of its own is there by that folder
//! and its file (`Final Fantasy VII/Final Fantasy VII (Europe).m3u`), and
//! known by its file's name as its first disc, else by the folder's. A file
//! of the same size and time is not read for its CRC again. A picture sold
//! covers fetched for a game (media/fetched.tsv) goes when the game turns
//! out to be another; one's own stay.
//!
//!   sold games                       `game I N` as it goes through the
//!                                    games, `games KNOWN UNKNOWN` at the end
//!   sold games find SYS TEXT...      `found NAME YEAR DEVELOPER PUBLISHER`
//!                                    (tab-separated) for the games of the
//!                                    console's table with the most of
//!                                    TEXT's words in their titles, then
//!                                    `finds N`
//!   sold games choose SYS STEM NAME  the game whose file is STEM (its name
//!                                    without the extension) is NAME, or
//!                                    none the tables know for "-"; then as
//!                                    sold games
//!   sold games forget SYS STEM       what the tables find again; then as
//!                                    sold games
//!
//! Only one of sold games, choose and forget, sold covers and sold ra fetch
//! reads the card's games.tsv, fetched.tsv and pictures and writes them again
//! at a time, the others wait (lock). sold covers lets go of it while it waits
//! for the network.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::marker::PhantomData;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::UNIX_EPOCH;

use crate::{data, games};

type Res<T> = Result<T, Box<dyn Error>>;

/// What the tables say of a dump beyond its name, as games.tsv has it: the
/// genre in Polish, the release date as far as it is known (1996-09-09,
/// 1990-02), the ESRB's rating, 1 when it rumbles or takes analog sticks.
pub const FIELDS: [&str; 10] =
    ["year", "developer", "publisher", "genre", "players", "franchise", "released", "esrb", "rumble", "analog"];

/// A picker's games at most.
const FOUND: usize = 20;

/// What the tables know of a dump.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    /// Its No-Intro, Redump or FBNeo name.
    pub name: String,
    /// FIELDS', in their order.
    pub fields: Vec<String>,
    /// Its game's description, in English.
    pub about: String,
    /// Where the description is from: libretro, gametdb or launchbox.
    pub about_source: String,
}

impl Entry {
    pub fn field(&self, name: &str) -> &str {
        FIELDS.iter().position(|f| *f == name).and_then(|i| self.fields.get(i)).map_or("", String::as_str)
    }
}

/// A console's table, with the ways into it.
#[derive(Default)]
pub struct Table {
    entries: Vec<Entry>,
    names: HashMap<String, usize>,
    crcs: HashMap<u32, usize>,
    serials: HashMap<String, usize>,
    /// A GameCube game code and disc number can cover several regions and revisions.
    gamecube: HashMap<([u8; 4], u8), Vec<usize>>,
    zips: HashMap<String, usize>,
    /// Every dump of a game, by its name without the tags.
    games: HashMap<String, Vec<usize>>,
    /// Descriptions and where they are from, by a game's name without the tags.
    about: HashMap<String, (String, String)>,
}

/// A console folder's text pack, in its media (tools/enrich.py): what the
/// tables do not know of its games. Text:
///
///   SOL GAMEDB 1
///   console nes
///   source LaunchBox 2026-11-09     what it was made from, a line each
///   <empty line>
///   game  year  developer  ...      the columns named on the first line, tab-separated
///   a game's name without the tags, then its values
pub const GAMEDB: &str = "gamedb.pack";

/// A text pack's first line.
const GAMEDB_HEAD: &str = "SOL GAMEDB 1";

/// The text pack's lines, if it is one.
fn gamedb_body(text: &str) -> Result<&str, String> {
    let (head, body) = text.split_once("\n\n").ok_or("no end to its header")?;
    if head.lines().next() != Some(GAMEDB_HEAD) || !body.starts_with("game\t") {
        return Err("not a game data pack".to_owned());
    }
    Ok(body)
}

/// Whether a file is a text pack, before it takes the place of the last one.
pub fn gamedb_check(path: &Path) -> io::Result<()> {
    let text = fs::read_to_string(path)?;
    gamedb_body(&text).map(drop).map_err(io::Error::other)
}

/// The tables' folder.
pub fn tables() -> PathBuf {
    std::env::var_os("SOL_GAMEDB").map_or_else(|| PathBuf::from("/usr/share/sol/gamedb"), PathBuf::from)
}

impl Table {
    /// A console's table from the tables' folder, with its descriptions; an
    /// empty one without it.
    pub fn load(dir: &Path, sys: &str) -> Table {
        let read = |file: String| fs::read_to_string(dir.join(file)).unwrap_or_default();
        let sys = if sys == "dc" { "dreamcast" } else { sys };
        let mut table = Table::parse(&read(format!("{sys}.tsv")));
        table.describe(&read(format!("{sys}.about.tsv")));
        table
    }

    /// Takes the descriptions of a <console>.about.tsv: game, about.
    fn describe(&mut self, text: &str) {
        let (head, rows) = tsv(text);
        let at = |column: &str| head.iter().position(|h| *h == column);
        let [game, about] = ["game", "about"].map(at);
        for row in rows {
            let get = |i: Option<usize>| i.and_then(|i| row.get(i)).copied().unwrap_or("");
            if !get(about).is_empty() {
                self.about.insert(base(get(game)), (get(about).to_owned(), "libretro".to_owned()));
            }
        }
    }

    /// A dump with its game's description, when there is one.
    fn described(&self, mut entry: Entry) -> Entry {
        if let Some((about, source)) = self.about.get(&base(&entry.name)) {
            entry.about.clone_from(about);
            entry.about_source.clone_from(source);
        }
        entry
    }

    /// A console's table with what its folder's text pack adds; a pack
    /// that cannot be read is said on stderr and leaves the table as it is.
    fn on_card(dir: &Path, sys: &str, media: &Path) -> Table {
        let mut table = Table::load(dir, sys);
        let path = media.join(GAMEDB);
        if path.exists() {
            let added = fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|text| table.enrich(&text));
            if let Err(why) = added {
                eprintln!("sold: {}: {why}", path.display());
            }
        }
        table
    }

    /// Takes a text pack: for each game it names, each of the game's dumps
    /// gets the values it lacks and the game a description if it has none.
    fn enrich(&mut self, text: &str) -> Result<(), String> {
        let (head, rows) = tsv(gamedb_body(text)?);
        let at = |column: &str| head.iter().position(|h| *h == column);
        let game = at("game").ok_or("no game column")?;
        let [about, source] = ["about", "about_source"].map(at);
        let fields = FIELDS.map(at);
        for row in rows {
            let get = |i: Option<usize>| i.and_then(|i| row.get(i)).copied().unwrap_or("");
            let Some(&name) = row.get(game) else { continue };
            let Some(dumps) = self.games.get(name) else { continue };
            for &i in dumps {
                for (value, &column) in self.entries[i].fields.iter_mut().zip(&fields) {
                    if value.is_empty() {
                        value.push_str(get(column));
                    }
                }
            }
            if !get(about).is_empty() {
                self.about.entry(name.to_owned()).or_insert_with(|| (get(about).to_owned(), get(source).to_owned()));
            }
        }
        Ok(())
    }

    fn parse(text: &str) -> Table {
        let (head, rows) = tsv(text);
        let at = |column: &str| head.iter().position(|h| *h == column);
        let [name, crc, serial, zip] = ["name", "crc", "serial", "zip"].map(at);
        let fields = FIELDS.map(at);
        let mut table = Table::default();
        for row in rows {
            let get = |i: Option<usize>| i.and_then(|i| row.get(i)).copied().unwrap_or("");
            if get(name).is_empty() {
                continue;
            }
            let i = table.entries.len();
            table.names.entry(get(name).to_lowercase()).or_insert(i);
            table.games.entry(base(get(name))).or_default().push(i);
            for crc in get(crc).split(' ').filter_map(|c| u32::from_str_radix(c, 16).ok()) {
                table.crcs.entry(crc).or_insert(i);
            }
            for zip in get(zip).split(' ').filter(|z| !z.is_empty()) {
                table.zips.entry(zip.to_lowercase()).or_insert(i);
            }
            for serial in get(serial).split(' ').filter(|s| !s.is_empty()) {
                if let Some(key) = gamecube_key(serial) {
                    let rows = table.gamecube.entry(key).or_default();
                    if rows.last() != Some(&i) {
                        rows.push(i);
                    }
                } else {
                    table.serials.entry(serial.to_owned()).or_insert(i);
                }
            }
            let fields = fields.iter().map(|&f| get(f).to_owned()).collect();
            table.entries.push(Entry { name: get(name).to_owned(), fields, ..Entry::default() });
        }
        table
    }

    pub fn named(&self, name: &str) -> Option<&Entry> {
        self.names.get(&name.to_lowercase()).map(|&i| &self.entries[i])
    }

    fn crc(&self, crc: u32) -> Option<&Entry> {
        self.crcs.get(&crc).map(|&i| &self.entries[i])
    }

    /// A dump by its serial: a DS card's game code (its region's), a
    /// PlayStation disc's (SCUS-94154).
    fn serial(&self, serial: &str) -> Option<&Entry> {
        self.serials.get(serial).map(|&i| &self.entries[i])
    }

    fn gamecube_disc(&self, id: crate::serial::GameCube) -> Option<&Entry> {
        let dumps = self.gamecube.get(&(id.code, id.disc))?;
        let revision = format!("(Rev {})", id.revision);
        dumps.iter().map(|&i| &self.entries[i]).min_by_key(|e| (!e.name.contains(&revision), rank(&e.name)))
    }

    fn zip(&self, set: &str) -> Option<&Entry> {
        self.zips.get(&set.to_lowercase()).map(|&i| &self.entries[i])
    }

    /// The names a game's box art may be under, its dump's own first, then
    /// its other dumps', the likelier first (rank).
    pub fn names_of<'a>(&'a self, name: &'a str) -> Vec<&'a str> {
        let dumps = self.games.get(&base(name)).into_iter().flatten();
        let mut others: Vec<&str> = dumps.map(|&i| &self.entries[i].name[..]).collect();
        others.sort_by_key(|n| rank(n));
        std::iter::once(name).chain(others.into_iter().filter(|n| *n != name)).collect()
    }

    /// A game's likeliest dump (rank), by its name without the tags: a
    /// translation's or a GoodTools name's game.
    fn game(&self, name: &str) -> Option<&Entry> {
        let dumps = self.games.get(&base(name))?;
        dumps.iter().map(|&i| &self.entries[i]).min_by_key(|e| rank(&e.name))
    }

    /// A picker's games for text: the likeliest dump (rank) of each game,
    /// told apart by its title and its studio (Tetris on the NES is
    /// Nintendo's and Tengen's; a dump the tables know no studio of is the
    /// game's), whose title has words of text, those with the most of them
    /// first, then those with the fewest others; at most most.
    fn find(&self, text: &str, most: usize) -> Vec<&Entry> {
        let want = words(text);
        let mut found: Vec<(usize, usize, &Entry)> = Vec::new();
        for dumps in self.games.values() {
            let all = dumps.iter().map(|&i| &self.entries[i]);
            let (known, unknown): (Vec<&Entry>, Vec<&Entry>) = all.partition(|e| !e.field("developer").is_empty());
            let mut studios: Vec<&Entry> = Vec::new();
            for e in if known.is_empty() { unknown } else { known } {
                match studios.iter_mut().find(|s| s.field("developer") == e.field("developer")) {
                    Some(s) if rank(&e.name) < rank(&s.name) => *s = e,
                    Some(_) => {}
                    None => studios.push(e),
                }
            }
            for e in studios {
                let has = words(&base(&e.name));
                let hit = |w: &&String| has.iter().any(|h| h == *w || (w.len() >= 3 && h.starts_with(w.as_str())));
                let hits = want.iter().filter(hit).count();
                if hits > 0 {
                    found.push((hits, has.len().saturating_sub(hits), e));
                }
            }
        }
        let order = |e: &Entry| (rank(&e.name), e.name.clone());
        found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)).then_with(|| order(a.2).cmp(&order(b.2))));
        found.into_iter().take(most).map(|(.., e)| e).collect()
    }
}

/// Redump serials such as DL-DOL-GALE-USA and DL-DOL-GKBE-1-USA include the four-byte
/// code and, for multi-disc sets, a zero-based disc number before the region.
fn gamecube_key(serial: &str) -> Option<([u8; 4], u8)> {
    let serial = serial.strip_prefix("DL-DOL-").or_else(|| serial.strip_prefix("BB-BMP-"))?;
    let (code, rest) = serial.split_once('-')?;
    let disc = rest.split('-').next()?.parse().unwrap_or(0);
    Some((code.as_bytes().try_into().ok()?, disc))
}

/// A name as the dumps of one game share it: without its tags in brackets,
/// "Zelda, The - X" as "the zelda: x".
fn base(name: &str) -> String {
    let cut = [" (", " ["].iter().filter_map(|tag| name.find(tag)).min().unwrap_or(name.len());
    let name = name[..cut].trim();
    let (main, rest) = name.split_once(" - ").map_or((name, None), |(main, rest)| (main, Some(rest)));
    let main = main.strip_suffix(", The").map_or(main.to_owned(), |main| format!("The {main}"));
    rest.map_or(main.clone(), |rest| format!("{main}: {rest}")).to_lowercase()
}

/// A text's words as titles are searched by: without its tags in brackets,
/// in lowercase, without accents (the TV's keyboard has none), letters and
/// digits only.
fn words(text: &str) -> Vec<String> {
    let (mut plain, mut depth) = (String::new(), 0u32);
    for c in text.chars() {
        match c {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => plain.extend(c.to_lowercase().map(fold)),
            _ => {}
        }
    }
    plain.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect()
}

/// A Latin letter without its accent: é is e, ł is l.
fn fold(c: char) -> char {
    const FROM: &str = "àáâãäåąćçèéêëęìíîïłńñòóôõöøśùúûüýÿźż";
    const TO: &str = "aaaaaaacceeeeeiiiilnnoooooosuuuuyyzz";
    FROM.chars().position(|f| f == c).and_then(|i| TO.chars().nth(i)).unwrap_or(c)
}

/// How likely libretro is to have a dump's box art, the likelier first: a
/// release before a prototype, a demo or a hack; the USA's, the world's,
/// Europe's, then the rest; before a revision or a later disc; the shorter
/// name.
fn rank(name: &str) -> (bool, u8, bool, bool, usize) {
    let odd = ["Beta", "Proto", "Demo", "Sample", "Pirate", "Hack", "Unl", "Aftermarket", "Virtual Console"];
    let region = ["USA", "World", "Europe"].iter().position(|r| name.contains(r)).unwrap_or(3) as u8;
    let later_disc = name.contains("(Disc") && !name.contains("(Disc 1");
    (odd.iter().any(|w| name.contains(w)), region, name.contains("(Rev"), later_disc, name.len())
}

/// A table's lines after the comments: the first names the columns. Only the lines before it are comments: a
/// game's file name may start with #, and it is the first column of games.tsv.
fn tsv(text: &str) -> (Vec<&str>, impl Iterator<Item = Vec<&str>>) {
    let mut lines = text.lines().skip_while(|l| l.starts_with('#') || l.is_empty());
    let head = lines.next().map_or_else(Vec::new, |l| l.split('\t').collect());
    (head, lines.filter(|l| !l.is_empty()).map(|l| l.split('\t').collect()))
}

/// What one has said the games are, by console and file name without its
/// extension: a table's name, or "-" for a game no table has.
pub type Choices = HashMap<(String, String), String>;

/// Where the choices are, a game a line, console, file name and the choice
/// apart by tabs: kept as the favourites (solui's store.rs) and the hidden
/// games (web.rs) are, next to them.
pub fn matches() -> PathBuf {
    data::root().join("matches")
}

/// Overrides to a game's metadata from the web panel or an MCP client, by console and
/// file name without its extension: each field's value.
pub type Edits = HashMap<(String, String), BTreeMap<String, String>>;

/// The fields that can be written over: a title goes over the one the game's name gives, the others over their
/// columns.
pub const EDITABLE: [&str; 7] = ["title", "year", "developer", "publisher", "genre", "players", "about"];

/// Where they are, a value a line: console, file name, field and value apart by tabs.
pub fn edits_path() -> PathBuf {
    data::root().join("edits")
}

pub fn edits(path: &Path) -> Edits {
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut all = Edits::new();
    for line in text.lines() {
        let mut f = line.splitn(4, '\t');
        if let (Some(sys), Some(stem), Some(field), Some(value)) = (f.next(), f.next(), f.next(), f.next())
            && EDITABLE.contains(&field)
        {
            all.entry((sys.to_owned(), stem.to_owned())).or_default().insert(field.to_owned(), value.to_owned());
        }
    }
    all
}

/// Writes one game's fields: Some sets a value, None gives the field back to the tables. A value keeps to a
/// line, as the files it goes into do.
pub fn write_edits(path: &Path, sys: &str, stem: &str, changes: &[(String, Option<String>)]) -> io::Result<()> {
    let mut all = edits(path);
    let key = (sys.to_owned(), stem.to_owned());
    let fields = all.entry(key.clone()).or_default();
    for (field, value) in changes {
        match value {
            Some(value) => fields.insert(field.clone(), value.replace(['\t', '\n', '\r'], " ").trim().to_owned()),
            None => fields.remove(field),
        };
    }
    if fields.is_empty() {
        all.remove(&key);
    }
    let mut lines: Vec<String> = all
        .iter()
        .flat_map(|((sys, stem), fields)| fields.iter().map(move |(f, v)| format!("{sys}\t{stem}\t{f}\t{v}\n")))
        .collect();
    lines.sort();
    data::replace(path, lines.concat().as_bytes())
}

pub fn choices(path: &Path) -> Choices {
    let text = fs::read_to_string(path).unwrap_or_default();
    let choice = |line: &str| {
        let mut f = line.split('\t');
        let (sys, stem, name) = (f.next()?, f.next()?, f.next()?);
        (!name.is_empty()).then(|| ((sys.to_owned(), stem.to_owned()), name.to_owned()))
    };
    text.lines().filter_map(choice).collect()
}

pub fn run() -> Res<()> {
    let root = games::mounted_root()?;
    games::prepare(&root, crate::data::setting("system.lang").as_deref() == Some("en"))?;
    tally(&update(&root, &tables(), &choices(&matches()), |i, n| println!("game {i} {n}"))?);
    Ok(())
}

fn tally(known: &[(games::Found, Option<Entry>)]) {
    let found = known.iter().filter(|(_, entry)| entry.is_some()).count();
    println!("games {found} {}", known.len() - found);
}

/// sold games find: a picker's games of a console's table for text.
pub fn find(sys: &str, text: &str) -> Res<()> {
    // The picker's years and studios as a game's page will show them.
    let media = games::mounted_root().ok().and_then(|root| Some(root.join(games::folder(&root, sys)?).join("media")));
    let table = media.map_or_else(|| Table::load(&tables(), sys), |media| Table::on_card(&tables(), sys, &media));
    let found = table.find(text, FOUND);
    for e in &found {
        println!("found {}\t{}\t{}\t{}", e.name, e.field("year"), e.field("developer"), e.field("publisher"));
    }
    println!("finds {}", found.len());
    Ok(())
}

/// sold games choose and forget: what the game whose file is stem is (a
/// table's name, "-" for none the tables know), or what the tables find
/// again with None; then the card's games again.
pub fn choose(sys: &str, stem: &str, name: Option<&str>) -> Res<()> {
    if !games::CONSOLES.iter().any(|(s, ..)| *s == sys) {
        return Err(format!("no such console: {sys}").into());
    }
    let root = games::mounted_root()?;
    // The choices are read and written whole: two at once would lose one.
    let _lock = lock();
    let tables = tables();
    let name = match name {
        Some("-") => Some("-".to_owned()),
        Some(name) => {
            let table = Table::load(&tables, sys);
            Some(table.named(name).ok_or(format!("the {sys} table has no {name}"))?.name.clone())
        }
        None => None,
    };
    let path = matches();
    let mut choices = choices(&path);
    let key = (sys.to_owned(), stem.to_owned());
    match name {
        Some(name) => choices.insert(key, name),
        None => choices.remove(&key),
    };
    let mut lines: Vec<String> = choices.iter().map(|((sys, stem), name)| format!("{sys}\t{stem}\t{name}\n")).collect();
    lines.sort();
    data::replace(&path, lines.concat().as_bytes())?;
    tally(&update(&root, &tables, &choices, |_, _| {})?);
    Ok(())
}

/// Where the lock is, /run/sol-games.lock (SOL_GAMES_LOCK for tests on a PC).
fn lock_path() -> PathBuf {
    std::env::var_os("SOL_GAMES_LOCK").map_or_else(|| PathBuf::from("/run/sol-games.lock"), PathBuf::from)
}

thread_local! {
    /// How many locks this thread holds. A run takes the lock again for what it calls (an update inside a
    /// choice, a save inside an update): only the first of them waits for other processes.
    static HELD: Cell<usize> = const { Cell::new(0) };
}

/// What a run holds while it reads the card's games.tsv, fetched.tsv and pictures and writes them again, so
/// that a second run (sold games beside sold covers, from the frontend and the web panel) waits for the first
/// and does not write over what it wrote. The kernel lets it go when the process ends, however it ends.
pub struct Lock {
    _file: Option<File>,
    /// The count of locks is the thread's.
    _thread: PhantomData<*const ()>,
}

impl Lock {
    fn new(file: Option<File>) -> Lock {
        HELD.set(HELD.get() + 1);
        Lock { _file: file, _thread: PhantomData }
    }

    /// Waits for the lock at path, then holds it; at once for a thread that holds it already.
    fn at(path: &Path) -> io::Result<Lock> {
        if HELD.get() > 0 {
            return Ok(Lock::new(None));
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        file.lock()?;
        Ok(Lock::new(Some(file)))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        HELD.set(HELD.get().saturating_sub(1));
    }
}

/// Waits for the lock. A lock that cannot be had at all (no /run) is said once and not waited for: the games
/// are still better scanned than not.
pub fn lock() -> Lock {
    let path = lock_path();
    Lock::at(&path).unwrap_or_else(|why| {
        static SAID: Once = Once::new();
        SAID.call_once(|| eprintln!("sold: {}: {why}", path.display()));
        Lock::new(None)
    })
}

/// The card's games, each with what the tables know of it, written next to
/// them folder by folder (only where that changed), and the pictures fetched
/// for games that turned out to be others gone. progress hears each game's
/// place in all of them. A game's RetroAchievements hash is worked out while
/// one is logged in to it (sold ra), so the card is not read for those who
/// are not. It holds the lock from start to end.
pub fn update(
    root: &Path,
    tables: &Path,
    choices: &Choices,
    progress: impl Fn(usize, usize),
) -> Res<Vec<(games::Found, Option<Entry>)>> {
    let _lock = lock();
    let hash = crate::ra::is_logged_in(&crate::ra::dir());
    update_with(root, tables, choices, hash, progress)
}

/// update, hashing the games for RetroAchievements or not.
pub fn update_with(
    root: &Path,
    tables: &Path,
    choices: &Choices,
    hash: bool,
    progress: impl Fn(usize, usize),
) -> Res<Vec<(games::Found, Option<Entry>)>> {
    sweep_card(root);
    let (mut found, _) = games::scan(root);
    found.extend(games::disc_folders(root));
    let written = edits(&edits_path());
    // A console folder's games together, the PlayStation's in folders too.
    found.sort_by(|a, b| a.dir.cmp(&b.dir));
    let total = found.len();
    let mut loaded: HashMap<&str, Table> = HashMap::new();
    let mut known: Vec<(games::Found, Option<Entry>)> = Vec::new();
    let mut dirs: Vec<_> = found.iter().map(|g| (g.dir.clone(), g.sys)).collect();
    dirs.dedup();
    let mut found = found.into_iter().peekable();
    for (dir, sys) in dirs {
        let media = root.join(&dir).join("media");
        let before = fs::read_to_string(media.join("games.tsv")).unwrap_or_default();
        let table = loaded.entry(sys).or_insert_with(|| Table::on_card(tables, sys, &media));
        // Before the HuCard table shipped, every cached PCE CRC included
        // any copier header. Recheck those dumps once, including archives.
        const HUCARD: &str = "# PC Engine CRCs checked against the HuCard table.\n";
        let hucard = sys == "pce" && !table.crcs.is_empty();
        let refresh_crcs = hucard && !before.starts_with(HUCARD);
        let cached = cache(&before);
        let mut text = String::from(
            "# sold games: the games of this folder as the tables (libretro-database, CC BY-SA 4.0) and its pack know them.\n",
        );
        if hucard {
            text.insert_str(0, HUCARD);
        }
        let head: Vec<&str> = ["file", "size", "mtime", "crc", "ra", "ra_source", "name"]
            .into_iter()
            .chain(FIELDS)
            .chain(["about", "about_source", "chosen", "title"])
            .collect();
        text.push_str(&(head.join("\t") + "\n"));
        let mut now: HashMap<String, String> = HashMap::new();
        while let Some(game) = found.next_if(|g| g.dir == dir) {
            progress(known.len() + 1, total);
            let file = root.join(&dir).join(&game.file);
            let stem = games::stem(&game.file).to_owned();
            let mtime = fs::metadata(&file).and_then(|m| m.modified()).ok();
            let mtime = mtime.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
            let same = cached.get(&game.file[..]).filter(|c| (c.0, c.1) == (game.size, mtime));
            let crc = if refresh_crcs { None } else { same.and_then(|c| c.2) };
            // Disc descriptors can stay unchanged while their BIN/CHD is replaced.
            let source =
                if game.sys == "ps1" { cheevos::disc::fingerprint(&file).unwrap_or_default() } else { String::new() };
            let ra_same = same.filter(|c| game.sys != "ps1" || (!source.is_empty() && c.4 == source));
            let ra = match ra_same.map(|c| c.3) {
                Some(ra) if !ra.is_empty() => ra.to_owned(),
                _ if hash => cheevos::hash::file(game.sys, &file).ok().flatten().unwrap_or_default(),
                _ => String::new(),
            };
            let chosen = choices.get(&(game.sys.to_owned(), stem.clone()));
            let (entry, crc) = match chosen {
                Some(name) => (table.named(name), crc),
                None => identify(table, game.sys, &file, crc),
            };
            let entry = entry.map(|e| table.described(e.clone()));
            let e = entry.clone().unwrap_or_default();
            let crc = crc.map_or(String::new(), |c| format!("{c:08X}"));
            let (size, mtime) = (game.size.to_string(), mtime.to_string());
            // What the owner wrote goes over what the tables know.
            let own = written.get(&(game.sys.to_owned(), stem.clone()));
            let own = |field: &str| own.and_then(|o| o.get(field)).map(String::as_str);
            let fields = FIELDS.iter().enumerate().map(|(i, f)| own(f).unwrap_or(e.fields.get(i).map_or("", String::as_str)));
            let chosen = if chosen.is_some() { "1" } else { "" };
            let row = [&game.file[..], &size, &mtime, &crc, &ra, &source, &e.name].into_iter().chain(fields);
            let (about, about_source) = match own("about") {
                Some(about) => (about, "own"),
                None => (&e.about[..], &e.about_source[..]),
            };
            let row: Vec<&str> = row.chain([about, about_source, chosen, own("title").unwrap_or("")]).collect();
            text.push_str(&(row.join("\t") + "\n"));
            now.insert(stem, e.name.clone());
            known.push((game, entry));
        }
        if text != before {
            data::replace(&media.join("games.tsv"), text.as_bytes())?;
        }
        forget_others(&media, &now)?;
    }
    // Box art from the folders' packs, without a network; a pack that
    // cannot be read leaves the games as they were.
    if let Err(why) = crate::covers::unpack(root, &known) {
        eprintln!("sold: box art from a pack: {why}");
    }
    Ok(known)
}

/// Removes the temporary files that writes a process was killed in left in the card's folders (data::sweep):
/// in its root, each console's folder, the folder's media and the folders of its pictures. A pack comes into
/// media through one, up to a hundred megabytes.
fn sweep_card(root: &Path) {
    let mut dirs = vec![root.to_path_buf()];
    for &(sys, ..) in &games::CONSOLES {
        let Some(folder) = games::folder(root, sys) else { continue };
        let folder = root.join(folder);
        let media = folder.join("media");
        dirs.extend(crate::covers::KINDS.iter().map(|(kind, _)| media.join(kind)));
        dirs.extend([media, folder]);
    }
    for dir in &dirs {
        data::sweep(dir);
    }
}

/// A games.tsv's files as it last saw them: size, time, CRC and
/// RetroAchievements hash ("" when it has none) and its disc cache key.
fn cache(text: &str) -> HashMap<&str, (u64, u64, Option<u32>, &str, &str)> {
    let (head, rows) = tsv(text);
    let at = |column: &str| head.iter().position(|h| *h == column);
    let [file, size, mtime, crc, ra, source] = ["file", "size", "mtime", "crc", "ra", "ra_source"].map(at);
    rows.filter_map(|row| {
        let get = |i: Option<usize>| i.and_then(|i| row.get(i)).copied();
        let number = |i| get(i)?.parse().ok();
        let crc = get(crc).and_then(|c| u32::from_str_radix(c, 16).ok());
        // The hash is a file name in sold ra's cache and goes to its server, and this file can be edited on a
        // computer: what is not a hash counts as none, so that it is worked out again.
        let ra = get(ra).filter(|hash| is_ra_hash(hash)).unwrap_or("");
        Some((get(file)?, (number(size)?, number(mtime)?, crc, ra, get(source).unwrap_or(""))))
    })
    .collect()
}

/// Whether text is a RetroAchievements hash the way cheevos writes one: 32 lowercase hexadecimal digits.
pub fn is_ra_hash(text: &str) -> bool {
    text.len() == 32 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// A game file's cached RetroAchievements hash, with disc dependencies still unchanged.
pub fn ra_of(sys: &str, file: &Path) -> Option<String> {
    let source = if sys == "ps1" { Some(cheevos::disc::fingerprint(file)?) } else { None };
    // Multi-disc games are indexed in the console's media folder by Game/game.m3u.
    for dir in file.parent()?.ancestors().take(if sys == "ps1" { 2 } else { 1 }) {
        let Some(name) = file.strip_prefix(dir).ok().and_then(Path::to_str) else { continue };
        let Ok(text) = fs::read_to_string(dir.join("media/games.tsv")) else { continue };
        let cached = cache(&text);
        let Some(c) = cached.get(name) else { continue };
        if !c.3.is_empty() && source.as_ref().is_none_or(|source| !c.4.is_empty() && c.4 == source) {
            return Some(c.3.to_owned());
        }
    }
    None
}

/// The RetroAchievements hashes of the card's games, as sold games last
/// wrote them in the folders where it found them, each once.
pub fn ra_hashes(root: &Path, known: &[(games::Found, Option<Entry>)]) -> Vec<String> {
    let mut dirs: Vec<&str> = known.iter().map(|(g, _)| &g.dir[..]).collect();
    dirs.sort();
    dirs.dedup();
    let mut hashes: Vec<String> = Vec::new();
    for dir in dirs {
        let text = fs::read_to_string(root.join(dir).join("media/games.tsv")).unwrap_or_default();
        hashes.extend(cache(&text).into_values().map(|c| c.3.to_owned()).filter(|h| !h.is_empty()));
    }
    hashes.sort();
    hashes.dedup();
    hashes
}

/// A picture sold covers fetched into a folder's media/<kind>/<file>.png, or
/// sold games took from the folder's pack into <file>.webp:
/// for which game (a table's name, "" for one none has), its size and hash, so
/// that it goes only while it is the one fetched.
#[derive(Clone, Debug, PartialEq)]
struct Fetched {
    kind: String,
    file: String,
    game: String,
    size: u64,
    /// Older indexes only recorded size, which cannot prove an image is still ours.
    sha256: Option<String>,
}

fn fetched_list(media: &Path) -> Vec<Fetched> {
    let text = fs::read_to_string(media.join("fetched.tsv")).unwrap_or_default();
    let (head, rows) = tsv(&text);
    let at = |column: &str| head.iter().position(|h| *h == column);
    let [kind, file, game, size, sha256] = ["kind", "file", "game", "size", "sha256"].map(at);
    rows.filter_map(|row| {
        let get = |i: Option<usize>| i.and_then(|i| row.get(i)).copied();
        let [kind, file, game] = [get(kind)?, get(file)?, get(game).unwrap_or("")].map(String::from);
        if !crate::covers::KINDS.iter().any(|(known, _)| *known == kind) || games::safe(&file).is_none() {
            return None;
        }
        let sha256 = get(sha256).filter(|hash| !hash.is_empty()).map(str::to_owned);
        Some(Fetched { kind, file, game, size: get(size)?.parse().ok()?, sha256 })
    })
    .collect()
}

fn write_fetched(media: &Path, list: &[Fetched]) -> io::Result<()> {
    let mut lines: Vec<String> =
        list.iter().map(|f| format!("{}\t{}\t{}\t{}\t{}\n", f.kind, f.file, f.game, f.size, f.sha256.as_deref().unwrap_or(""))).collect();
    lines.sort();
    let head = "# sold covers: the pictures it fetched here, for which game.\nkind\tfile\tgame\tsize\tsha256\n";
    let text = head.to_owned() + &lines.concat();
    data::replace(&media.join("fetched.tsv"), text.as_bytes())
}

/// A folder's picture of a kind for a game's file name without the
/// extension, as a PNG (fetched from libretro, or one's own) or a WebP (from
/// the folder's pack, or one's own), when there is one.
pub fn picture(media: &Path, kind: &str, file: &str) -> Option<PathBuf> {
    ["png", "webp"].iter().map(|ext| media.join(kind).join(format!("{file}.{ext}"))).find(|p| p.is_file())
}

/// Pictures sold covers or sold games has saved into folders' media, to be noted in the folders' fetched.tsv
/// together: it is read and written once for them all, not for each (a first scan after a pack has come saves
/// a thousand), and the pictures are hashed as they are in memory. A caller saves them in batches (due), so that
/// a power cut leaves few unnoted (such a picture is taken for one's own, which stays), and the rest are saved
/// when this goes away.
#[derive(Default)]
pub struct Fetches {
    added: BTreeMap<PathBuf, BTreeMap<(String, String), Fetched>>,
    unsaved: usize,
}

/// Notes are due after this many pictures.
const SAVE_EVERY: usize = 200;

impl Fetches {
    /// Notes a picture just saved into a folder's media (for kind, its game's file name without the extension),
    /// for its game as it is now. Nothing is written until save.
    pub fn note(&mut self, media: &Path, kind: &str, file: &str, game: &str, picture: &[u8]) {
        let sha256 = Some(data::sha256(picture));
        let size = picture.len() as u64;
        let fetched = Fetched { kind: kind.into(), file: file.into(), game: game.into(), size, sha256 };
        self.added.entry(media.to_owned()).or_default().insert((kind.into(), file.into()), fetched);
        self.unsaved += 1;
    }

    /// Whether enough are noted to be saved.
    pub fn due(&self) -> bool {
        self.unsaved >= SAVE_EVERY
    }

    /// Writes what is noted, a folder's list once. Under the lock, the list is read again and the notes are
    /// put into it: what another run wrote or took out of it since is as it left it. A picture that is gone
    /// or is of another size by now is not noted.
    pub fn save(&mut self) -> io::Result<()> {
        if self.added.is_empty() {
            return Ok(());
        }
        let _lock = lock();
        self.unsaved = 0;
        for (media, mut added) in std::mem::take(&mut self.added) {
            added.retain(|_, f| still_there(&media, f));
            if added.is_empty() {
                continue;
            }
            let mut list = fetched_list(&media);
            list.retain(|f| !added.contains_key(&(f.kind.clone(), f.file.clone())));
            list.extend(added.into_values());
            write_fetched(&media, &list)?;
        }
        Ok(())
    }
}

impl Drop for Fetches {
    fn drop(&mut self) {
        if let Err(why) = self.save() {
            eprintln!("sold: fetched.tsv: {why}");
        }
    }
}

/// Whether a picture is in its folder, in either format, of the size it was noted with.
fn still_there(media: &Path, f: &Fetched) -> bool {
    ["png", "webp"].iter().any(|ext| {
        fs::metadata(media.join(&f.kind).join(format!("{}.{ext}", f.file))).is_ok_and(|m| m.is_file() && m.len() == f.size)
    })
}

/// The pictures fetched for the games of a folder that are now others (now:
/// each file's game) go, while they are as fetched: one's own picture put in
/// their place stays.
fn forget_others(media: &Path, now: &HashMap<String, String>) -> io::Result<()> {
    let list = fetched_list(media);
    let (stale, kept): (Vec<Fetched>, Vec<Fetched>) =
        list.into_iter().partition(|f| now.get(&f.file).is_some_and(|game| *game != f.game));
    if stale.is_empty() {
        return Ok(());
    }
    for f in &stale {
        // A size-only legacy record cannot distinguish a custom replacement. Keep its image.
        let Some(sha256) = &f.sha256 else { continue };
        for ext in ["png", "webp"] {
            let picture = media.join(&f.kind).join(format!("{}.{ext}", f.file));
            if fs::metadata(&picture).is_ok_and(|m| m.is_file() && m.len() == f.size)
                && data::sha256_file(&picture).is_ok_and(|hash| hash == *sha256)
            {
                fs::remove_file(&picture)?;
            }
        }
    }
    write_fetched(media, &kept)
}

/// What a game is, by its file's name, an arcade set by its zip's, a
/// cartridge by its CRC (crc, else read now), else by its name without the
/// tags (a translation is its game); and its CRC, when it has one.
fn identify<'t>(table: &'t Table, sys: &str, file: &Path, crc: Option<u32>) -> (Option<&'t Entry>, Option<u32>) {
    let name = file.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    let stem = name.rsplit_once('.').map_or(&name[..], |(stem, _)| stem);
    let named = match sys {
        "arcade" => table.named(stem).or_else(|| table.zip(stem)),
        // A playlist of discs is named as its first disc, without "(Disc 1)".
        "ps1" => table.named(stem).or_else(|| table.named(&format!("{stem} (Disc 1)"))),
        _ => table.named(stem),
    };
    if named.is_some() {
        return (named, crc);
    }
    if sys == "arcade" {
        return (table.game(stem), crc);
    }
    // A DS card's game code is in its header (at 0x0C): no CRC read of up to
    // 512 MB, and a trimmed dump is known too.
    if sys == "nds" {
        let code = game_code(file);
        return (code.as_deref().and_then(|c| table.serial(c)).or_else(|| table.game(stem)), crc);
    }
    // Neither Xbox nor PICO-8 has a cartridge CRC table. A PICO-8 cartridge
    // can supply its own artwork without any metadata lookup.
    if sys == "xbox" || (sys == "pico8" && table.crcs.is_empty()) {
        return (table.game(stem), None);
    }
    if matches!(sys, "ps2" | "psp") {
        // The serial avoids reading a whole disc for a CRC the tables don't use.
        let serial = if sys == "ps2" { crate::serial::ps2(file) } else { crate::serial::psp(file) };
        // A Greatest Hits pressing can be the table's only entry. Its GH
        // suffix is on the label, while BOOT2 keeps the original serial.
        let entry = serial.and_then(|s| {
            table.serial(&s).or_else(|| {
                if sys == "ps2" { table.serial(&format!("{s}GH")) } else { None }
            })
        });
        return (entry.or_else(|| table.game(stem)), crc);
    }
    if sys == "saturn" {
        let entry = saturn_disc(table, file);
        return (entry.or_else(|| table.game(stem)), None);
    }
    if sys == "dc" {
        // US discs can include an MK- prefix omitted in the Redump table.
        let entry = crate::serial::dreamcast(file).and_then(|id| {
            table.serial(&id).or_else(|| table.serial(id.strip_prefix("MK-")?))
        });
        return (entry.or_else(|| table.game(stem)), None);
    }
    if sys == "gamecube" {
        let entry = crate::serial::gamecube(file).and_then(|id| table.gamecube_disc(id));
        return (entry.or_else(|| table.game(stem)), crc);
    }
    if sys == "ps1" {
        // The disc's serial, whatever the file is called.
        if let Some(entry) = crate::serial::ps1(file).and_then(|s| table.serial(&s)) {
            return (Some(entry), crc);
        }
        // A game in a folder of its own, by the folder's name too.
        let folder = file.parent().and_then(Path::file_name).map(|f| f.to_string_lossy());
        let by_folder = || folder.as_deref().and_then(|f| table.named(f).or_else(|| table.game(f)));
        return (table.game(stem).or_else(by_folder), crc);
    }
    let crcs = match crc {
        Some(crc) => vec![crc],
        None => crcs(file, sys).unwrap_or_default(),
    };
    match crcs.iter().find_map(|&c| table.crc(c).map(|e| (e, c))) {
        Some((entry, crc)) => (Some(entry), Some(crc)),
        None => (table.game(stem), crcs.first().copied()),
    }
}

/// IP.BIN occupies the start of the first data sector. The ten-byte
/// product number at 0x20 excludes the following version number.
fn saturn_disc<'t>(table: &'t Table, path: &Path) -> Option<&'t Entry> {
    let mut image = disc::cd_image(File::open(path).ok()?).ok()?;
    let mut raw = [0; 2352];
    if !image.read(0, &mut raw) {
        return None;
    }
    let ip = &raw[if raw[15] == 2 { 24 } else { 16 }..];
    if !ip.starts_with(b"SEGA SEGASATURN ") {
        return None;
    }
    let product = std::str::from_utf8(&ip[0x20..0x2a]).ok()?.trim_matches([' ', '\0']);
    if product.is_empty() || !product.is_ascii() {
        return None;
    }
    // IP.BIN counts discs from one ("CD-3/4"). Redump also records
    // zero-based disc suffixes alongside a shared product number.
    let number = match &ip[0x38..0x3e] {
        [b'C', b'D', b'-', n @ b'1'..=b'9', b'/', total @ b'2'..=b'9'] if n <= total => Some(n - b'1'),
        _ => None,
    };
    let lookup = |id: &str| {
        number.and_then(|n| table.serial(&format!("{id}-{n}"))).or_else(|| table.serial(id))
    };
    if let Some(entry) = lookup(product) {
        return Some(entry);
    }
    // First-party USA and Europe editions can have the same MK-xxxxx
    // internal code. Select the corresponding label only for that region.
    let code = product.strip_prefix("MK-")?;
    if code.len() != 5 || !code.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let areas = &ip[0x40..0x4a];
    match (areas.contains(&b'U'), areas.contains(&b'E')) {
        (true, false) => lookup(code),
        (false, true) => lookup(&format!("MK{code}-50")).or_else(|| lookup(&format!("{code}-50"))),
        _ => None,
    }
}

/// A DS card's game code, the four letters at 0x0C of its header (BKAJ).
fn game_code(path: &Path) -> Option<String> {
    let mut head = [0u8; 16];
    File::open(path).ok()?.read_exact(&mut head).ok()?;
    let code = &head[12..16];
    code.iter().all(u8::is_ascii_alphanumeric).then(|| String::from_utf8_lossy(code).into_owned())
}

/// A cartridge's CRCs, as a table may list it: the whole file, then without
/// an iNES header (NES; the tables list No-Intro's header) and without a
/// copier's 512 bytes (a size of 1024n + 512); an N64 dump in big-endian
/// order (.z64) whatever order it is in.
fn crcs(path: &Path, sys: &str) -> io::Result<Vec<u32>> {
    let archived = path.file_name().is_some_and(|name| archive::is_archive(&name.to_string_lossy()));
    let (mut file, size): (Box<dyn Read>, u64) = if archived {
        let rom = archive::read_game(path, sys).map_err(io::Error::other)?;
        let size = rom.len() as u64;
        (Box::new(io::Cursor::new(rom)), size)
    } else {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        (Box::new(file), size)
    };
    let mut skips = vec![0u64];
    if sys == "nes" {
        skips.push(16);
    }
    if size % 1024 == 512 {
        skips.push(512);
    }
    let mut sums: Vec<Crc> = skips.iter().map(|_| Crc::new()).collect();
    let mut buf = vec![0u8; 1 << 16];
    let (mut at, mut order) = (0u64, [0u8; 4]);
    loop {
        let n = fill(&mut *file, &mut buf)?;
        if n == 0 {
            break;
        }
        let chunk = &mut buf[..n];
        if sys == "n64" {
            if at == 0 && n >= 4 {
                order.copy_from_slice(&chunk[..4]);
            }
            big_endian(chunk, order);
        }
        for (sum, &skip) in sums.iter_mut().zip(&skips) {
            if at + n as u64 > skip {
                sum.update(&chunk[skip.saturating_sub(at) as usize..]);
            }
        }
        at += n as u64;
    }
    Ok(sums.into_iter().map(Crc::value).collect())
}

/// Reads until buf is full or the file ends: how much it read. A chunk is
/// whole words for the N64's byte orders but the last.
fn fill(file: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match file.read(&mut buf[n..])? {
            0 => break,
            got => n += got,
        }
    }
    Ok(n)
}

/// An N64 dump's words in big-endian order (.z64), from the order its first
/// word (80 37 12 40) shows: byte-swapped (.v64) or little-endian (.n64).
fn big_endian(chunk: &mut [u8], first: [u8; 4]) {
    match first {
        [0x37, 0x80, 0x40, 0x12] => chunk.chunks_exact_mut(2).for_each(|w| w.swap(0, 1)),
        [0x40, 0x12, 0x37, 0x80] => chunk.chunks_exact_mut(4).for_each(|w| w.reverse()),
        _ => {}
    }
}

/// CRC-32 (IEEE), as the DATs list it.
struct Crc(u32);

static CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

impl Crc {
    fn new() -> Crc {
        Crc(!0)
    }

    fn update(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = CRC_TABLE[((self.0 ^ b as u32) & 0xFF) as usize] ^ (self.0 >> 8);
        }
    }

    fn value(self) -> u32 {
        !self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "# a test\nname\tcrc\tzip\tyear\tdeveloper\tpublisher\tgenre\tplayers\tfranchise\treleased\n\
        Super Mario Bros. 3 (USA)\t661019C6 A0B0B742\t\t1990\tNintendo R&D4\tNintendo\tPlatformówka\t2\tSuper Mario Bros\t1990-02\n\
        Super Mario Bros. 3 (Europe)\t11111111\t\t1991\tNintendo R&D4\t\t\t\t\t\n\
        Super Mario Bros. 3 (USA) (Rev 1)\t22222222\t\t\tNintendo R&D4\t\t\t\t\t\n\
        Super Mario Bros. 3 (Japan) (Proto)\t33333333\t\t\tNintendo R&D4\t\t\t\t\t\n\
        Tetris (USA)\t44444444\t\t1989\tNintendo\tNintendo\tLogiczna\t1\t\t\n\
        Tetris (USA) (Tengen)\t55555555\t\t1989\tAtari Games\tTengen\tLogiczna\t2\t\t\n\
        Pokemon - Red Version (USA, Europe)\t66666666\t\t1998\tGame Freak\tNintendo\tRPG\t1\tPokémon\t\n\
        Street Fighter II: The World Warrior (World 910522)\t\tsf2\t1991\t\tCapcom\t\t\t\t\n";

    /// Notes a picture on the card as sold covers does when it has saved it.
    fn fetched(media: &Path, kind: &str, file: &str, game: &str) -> io::Result<()> {
        let picture = picture(media, kind, file).ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let mut fetches = Fetches::default();
        fetches.note(media, kind, file, game, &fs::read(picture)?);
        fetches.save()
    }

    fn crc(bytes: &[u8]) -> u32 {
        let mut c = Crc::new();
        c.update(bytes);
        c.value()
    }

    #[test]
    fn crc_32_as_the_dats_have_it() {
        assert_eq!(crc(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn a_fetched_index_cannot_remove_a_picture_outside_media() {
        let root = data::scratch("fetched-path");
        let media = root.join("nes/media");
        fs::create_dir_all(&media).unwrap();
        fs::create_dir_all(root.join("outside")).unwrap();
        let outside = root.join("outside/One.png");
        fs::write(&outside, b"one's own").unwrap();
        let hash = data::sha256(b"one's own");
        fs::write(media.join("fetched.tsv"), format!("kind\tfile\tgame\tsize\tsha256\n../../outside\tOne\tOld name\t9\t{hash}\n")).unwrap();
        forget_others(&media, &HashMap::from([("One".into(), "New name".into())])).unwrap();
        assert_eq!(fs::read(outside).unwrap(), b"one's own");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn fetched_pictures_are_noted_together_with_their_hashes() {
        let root = data::scratch("fetched-batch");
        let media = root.join("nes/media");
        fs::create_dir_all(media.join("boxart")).unwrap();
        fs::create_dir_all(media.join("snap")).unwrap();
        fs::create_dir_all(media.join("title")).unwrap();
        let put = |kind: &str, file: &str, bytes: &[u8]| {
            fs::write(media.join(kind).join(format!("{file}.png")), bytes).unwrap();
        };
        let index = media.join("fetched.tsv");
        let mut fetches = Fetches::default();
        // An older record, which a new one of the same kind and file replaces, and another kind's which stays.
        let old = Fetched { kind: "boxart".into(), file: "A".into(), game: "Old".into(), size: 1, sha256: None };
        write_fetched(&media, &[old.clone(), Fetched { kind: "snap".into(), file: "A".into(), ..old.clone() }]).unwrap();
        put("snap", "A", b"x");
        for (i, file) in ["A", "B", "C", "D", "E"].into_iter().enumerate() {
            let bytes = format!("picture {i}");
            put("boxart", file, bytes.as_bytes());
            fetches.note(&media, "boxart", file, "New", bytes.as_bytes());
        }
        // Nothing is read or written for each picture.
        assert_eq!(fetched_list(&media).len(), 2);
        fetches.save().unwrap();
        let list = fetched_list(&media);
        assert_eq!(list.len(), 6);
        let a = list.iter().find(|f| f.kind == "boxart" && f.file == "A").unwrap();
        assert_eq!((&a.game[..], a.size, a.sha256.as_deref()), ("New", 9, Some(&data::sha256(b"picture 0")[..])));
        assert!(list.iter().any(|f| f.kind == "snap" && f.file == "A" && f.game == "Old"));
        // The ones not saved yet are saved when it goes away.
        put("title", "A", b"on its way");
        fetches.note(&media, "title", "A", "New", b"on its way");
        drop(fetches);
        assert_eq!(fetched_list(&media).len(), 7);
        // A long run has them due in batches.
        fs::remove_file(&index).unwrap();
        let mut fetches = Fetches::default();
        for i in 0..SAVE_EVERY {
            assert!(!fetches.due(), "{i}");
            put("boxart", &i.to_string(), b"x");
            fetches.note(&media, "boxart", &i.to_string(), "New", b"x");
        }
        assert!(fetches.due() && !index.exists());
        fetches.save().unwrap();
        assert!(!fetches.due());
        assert_eq!(fetched_list(&media).len(), SAVE_EVERY);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn runs_noting_into_one_folder_neither_lose_nor_bring_back_what_another_did() {
        let root = data::scratch("fetched-merge");
        let media = root.join("nes/media");
        fs::create_dir_all(media.join("boxart")).unwrap();
        let picture = |file: &str| media.join("boxart").join(format!("{file}.png"));
        for file in ["a", "b", "c", "d", "e"] {
            fs::write(picture(file), file).unwrap();
        }
        let files = || -> Vec<String> {
            let mut files: Vec<String> = fetched_list(&media).into_iter().map(|f| f.file).collect();
            files.sort();
            files
        };
        let (mut one, mut two) = (Fetches::default(), Fetches::default());
        one.note(&media, "boxart", "a", "G", b"a");
        two.note(&media, "boxart", "b", "G", b"b");
        // Each reads the list as the other left it, and adds to it.
        two.save().unwrap();
        one.save().unwrap();
        assert_eq!(files(), ["a", "b"]);
        // Another run takes a picture and its record away (its game turned out to be another): a save of
        // the first, with a new note, does not bring the record back.
        let kept: Vec<Fetched> = fetched_list(&media).into_iter().filter(|f| f.file != "a").collect();
        write_fetched(&media, &kept).unwrap();
        fs::remove_file(picture("a")).unwrap();
        one.note(&media, "boxart", "c", "G", b"c");
        one.save().unwrap();
        assert_eq!(files(), ["b", "c"]);
        // A record the other wrote while this one waited with a note stays.
        two.note(&media, "boxart", "d", "G", b"d");
        one.note(&media, "boxart", "e", "G", b"e");
        two.save().unwrap();
        one.save().unwrap();
        assert_eq!(files(), ["b", "c", "d", "e"]);
        // A note for a picture taken away since, or put in the place of by another of another size, is not
        // written, and the record of what was there stays as it was.
        let before = fetched_list(&media);
        one.note(&media, "boxart", "d", "H", b"d");
        one.note(&media, "boxart", "b", "H", b"b");
        fs::remove_file(picture("d")).unwrap();
        fs::write(picture("b"), "the owner's own, longer").unwrap();
        one.save().unwrap();
        two.save().unwrap();
        assert_eq!(fetched_list(&media), before);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_second_run_waits_for_the_first_to_let_go() {
        let dir = data::scratch("gamedb-lock");
        let path = dir.join("lock");
        let first = Lock::at(&path).unwrap();
        let (told, heard) = std::sync::mpsc::channel();
        let second = {
            let path = path.clone();
            std::thread::spawn(move || {
                let _lock = Lock::at(&path).unwrap();
                told.send(()).unwrap();
            })
        };
        assert!(heard.recv_timeout(std::time::Duration::from_millis(300)).is_err(), "taken while it was held");
        drop(first);
        heard.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        second.join().unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_run_may_take_the_lock_again_for_what_it_calls() {
        let dir = data::scratch("gamedb-lock-again");
        let path = dir.join("lock");
        let first = Lock::at(&path).unwrap();
        // The same thread is not made to wait for itself, and the lock stays until the first lets go.
        let inner = Lock::at(&path).unwrap();
        drop(inner);
        let (told, heard) = std::sync::mpsc::channel();
        let other = {
            let path = path.clone();
            std::thread::spawn(move || {
                let _lock = Lock::at(&path).unwrap();
                told.send(()).unwrap();
            })
        };
        assert!(heard.recv_timeout(std::time::Duration::from_millis(300)).is_err(), "taken while it was held");
        drop(first);
        heard.recv_timeout(std::time::Duration::from_secs(20)).unwrap();
        other.join().unwrap();
        assert_eq!(HELD.get(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_same_size_custom_picture_survives_rematching() {
        let root = data::scratch("fetched-custom");
        let media = root.join("media");
        fs::create_dir_all(media.join("boxart")).unwrap();
        let picture = media.join("boxart/Game.png");
        fs::write(&picture, b"fetched").unwrap();
        fetched(&media, "boxart", "Game", "Old name").unwrap();
        fs::write(&picture, b"own art").unwrap(); // Exactly as many bytes as the fetched picture.
        forget_others(&media, &HashMap::from([("Game".into(), "New name".into())])).unwrap();
        assert_eq!(fs::read(&picture).unwrap(), b"own art");
        // A legacy size-only record cannot prove a replacement is still the downloaded image.
        fs::write(media.join("fetched.tsv"), "kind\tfile\tgame\tsize\nboxart\tGame\tOld name\t7\n").unwrap();
        forget_others(&media, &HashMap::from([("Game".into(), "New name".into())])).unwrap();
        assert_eq!(fs::read(picture).unwrap(), b"own art");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn known_by_name_zip_or_crc() {
        let t = Table::parse(TABLE);
        let dir = data::scratch("gamedb-identify");
        let name = |e: Option<&Entry>| e.map(|e| e.name.clone());
        let smb3 = Some("Super Mario Bros. 3 (USA)".to_owned());
        let (entry, crc) = identify(&t, "nes", &dir.join("Super Mario Bros. 3 (USA).nes"), None);
        assert_eq!((name(entry), crc), (smb3.clone(), None));
        assert_eq!(entry.map(|e| (e.field("franchise"), e.field("released"))), Some(("Super Mario Bros", "1990-02")));
        let (entry, _) = identify(&t, "arcade", &dir.join("sf2.zip"), None);
        assert_eq!(name(entry).as_deref(), Some("Street Fighter II: The World Warrior (World 910522)"));
        // A file of one's own name, known by the CRC a table has, without
        // reading it.
        let (entry, crc) = identify(&t, "nes", &dir.join("mario3.nes"), Some(0x661019C6));
        assert_eq!((name(entry), crc), (smb3.clone(), Some(0x661019C6)));
        let (entry, crc) = identify(&t, "nes", &dir.join("other.nes"), Some(0x12345678));
        assert_eq!((name(entry), crc), (None, Some(0x12345678)));
        // A translation, or a GoodTools name, is its game: the likeliest dump.
        let translated = dir.join("Super Mario Bros. 3 (Japan) [T-En by Someone v1.0].nes");
        let (entry, crc) = identify(&t, "nes", &translated, Some(0x12345678));
        assert_eq!((name(entry), crc), (smb3.clone(), Some(0x12345678)));
        let (entry, _) = identify(&t, "arcade", &dir.join("Street Fighter II - The World Warrior.zip"), None);
        assert_eq!(name(entry).as_deref(), Some("Street Fighter II: The World Warrior (World 910522)"));
        assert_eq!(base("Legend of Zelda, The - Majora's Mask (USA) [!]"), "the legend of zelda: majora's mask");
        assert_eq!(base("The Legend of Zelda - Majora's Mask (USA)"), "the legend of zelda: majora's mask");
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A dump in an archive has the CRCs its file would, and is known by them.
    #[test]
    fn crcs_of_a_dump_in_an_archive() {
        let dir = data::scratch("gamedb-archive");
        let rom: Vec<u8> = (0..4096u32).map(|i| (i * 7 + 3) as u8).collect();
        let nes = [b"NES\x1a\x08\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x07".as_slice(), &rom].concat();
        fs::write(dir.join("a.zip"), archive::zip(&[("readme.txt", b"notes"), ("a.nes", &nes)], true)).unwrap();
        assert_eq!(crcs(&dir.join("a.zip"), "nes").unwrap(), [crc(&nes), crc(&rom)]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn crcs_of_a_dump_in_its_other_shapes() {
        let dir = data::scratch("gamedb-crcs");
        let rom: Vec<u8> = (0..4096u32).map(|i| (i * 7 + 3) as u8).collect();
        // An iNES header other than No-Intro's: the dump without it.
        let nes = [b"NES\x1a\x08\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x07".as_slice(), &rom].concat();
        fs::write(dir.join("a.nes"), &nes).unwrap();
        assert_eq!(crcs(&dir.join("a.nes"), "nes").unwrap(), [crc(&nes), crc(&rom)]);
        // A copier's header.
        let smc = [vec![0u8; 512], rom.clone()].concat();
        fs::write(dir.join("a.smc"), &smc).unwrap();
        assert_eq!(crcs(&dir.join("a.smc"), "snes").unwrap(), [crc(&smc), crc(&rom)]);
        // An N64 dump in all three orders.
        let z64 = [[0x80u8, 0x37, 0x12, 0x40].as_slice(), &rom].concat();
        let v64: Vec<u8> = z64.chunks(2).flat_map(|w| [w[1], w[0]]).collect();
        let n64: Vec<u8> = z64.chunks(4).flat_map(|w| [w[3], w[2], w[1], w[0]]).collect();
        for (file, bytes) in [("a.z64", &z64), ("a.v64", &v64), ("a.n64", &n64)] {
            fs::write(dir.join(file), bytes).unwrap();
            assert_eq!(crcs(&dir.join(file), "n64").unwrap(), [crc(&z64)], "{file}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn box_art_names_the_likelier_first() {
        let t = Table::parse(TABLE);
        assert_eq!(
            t.names_of("Super Mario Bros. 3 (Europe)"),
            [
                "Super Mario Bros. 3 (Europe)",
                "Super Mario Bros. 3 (USA)",
                "Super Mario Bros. 3 (USA) (Rev 1)",
                "Super Mario Bros. 3 (Japan) (Proto)"
            ]
        );
    }

    #[test]
    fn a_picker_finds_games_by_words_of_their_titles() {
        let t = Table::parse(TABLE);
        let names = |text: &str| t.find(text, FOUND).iter().map(|e| e.name.clone()).collect::<Vec<_>>();
        // One line a game: its likeliest dump.
        assert_eq!(names("mario 3"), ["Super Mario Bros. 3 (USA)"]);
        // Two games of one title, by their studios.
        let mut tetris = names("tetris");
        tetris.sort();
        assert_eq!(tetris, ["Tetris (USA)", "Tetris (USA) (Tengen)"]);
        // From a file's own name: its tags left out, accents too, a word of
        // three letters or more as the start of one.
        assert_eq!(names("Pokémon Unbound (v2.1.1.1)"), ["Pokemon - Red Version (USA, Europe)"]);
        assert_eq!(names("pok red"), ["Pokemon - Red Version (USA, Europe)"]);
        assert!(names("zzz").is_empty());
        assert_eq!(words("Ćma & Łódź [T-En]"), ["cma", "lodz"]);
    }

    #[test]
    fn the_card_known_and_written_next_to_its_games() {
        let root = data::scratch("gamedb-update");
        let tables = root.join("tables");
        fs::create_dir_all(&tables).unwrap();
        fs::write(tables.join("nes.tsv"), TABLE).unwrap();
        fs::write(tables.join("nes.about.tsv"), "game\tabout\nSuper Mario Bros. 3\tThe third one.\n").unwrap();
        fs::create_dir_all(root.join("nes")).unwrap();
        fs::write(root.join("nes/Super Mario Bros. 3 (USA).nes"), b"named").unwrap();
        fs::write(root.join("nes/mine.nes"), b"not in the table").unwrap();
        fs::create_dir_all(root.join("gba")).unwrap();
        fs::write(root.join("gba/Golden Sun (USA, Europe).gba"), b"no table").unwrap();
        let none = Choices::new();
        let known = update(&root, &tables, &none, |_, _| {}).unwrap();
        let names: Vec<_> = known.iter().map(|(g, e)| (g.file.as_str(), e.as_ref().map(|e| e.field("year")))).collect();
        assert_eq!(names.len(), 3);
        assert!(names.contains(&("Super Mario Bros. 3 (USA).nes", Some("1990"))));
        assert!(names.contains(&("mine.nes", None)));
        let text = fs::read_to_string(root.join("nes/media/games.tsv")).unwrap();
        let head = "\nfile\tsize\tmtime\tcrc\tra\tra_source\tname\tyear\tdeveloper\tpublisher\tgenre\tplayers\tfranchise\treleased\t";
        assert!(text.contains(head));
        let mine = "mine.nes\t16\t";
        let line = text.lines().find(|l| l.starts_with(mine)).unwrap();
        assert!(line.ends_with(&format!("\t{:08X}{}", crc(b"not in the table"), "\t".repeat(17))), "{line}");
        let smb3 = "\tSuper Mario Bros. 3 (USA)\t1990\tNintendo R&D4\tNintendo\tPlatformówka\t2\tSuper Mario Bros\t1990-02\t\t\t\t\
            The third one.\tlibretro\t\t\n";
        assert!(text.contains(smb3), "{text}");
        // Again, the same: the file stays as it is.
        let when = fs::metadata(root.join("nes/media/games.tsv")).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        update(&root, &tables, &none, |_, _| {}).unwrap();
        assert_eq!(fs::metadata(root.join("nes/media/games.tsv")).unwrap().modified().unwrap(), when);
        assert_eq!(cache(&text).get("mine.nes").map(|c| c.2), Some(Some(crc(b"not in the table"))));
        fs::remove_dir_all(&root).unwrap();
    }

    /// What the owner writes over a game's facts is kept a value a line, and a field given back leaves no line.
    #[test]
    fn the_owners_edits_are_kept_a_field_a_line() {
        let dir = data::scratch("gamedb-edits");
        let path = dir.join("edits");
        let set = |f: &str, v: Option<&str>| (f.to_owned(), v.map(str::to_owned));
        write_edits(&path, "nes", "Hack", &[set("title", Some(" My\tGame\n")), set("year", Some("1999"))]).unwrap();
        write_edits(&path, "snes", "Other", &[set("about", Some("Words."))]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "nes\tHack\ttitle\tMy Game\nnes\tHack\tyear\t1999\nsnes\tOther\tabout\tWords.\n");
        let read = edits(&path);
        assert_eq!(read[&("nes".to_owned(), "Hack".to_owned())]["title"], "My Game");
        write_edits(&path, "nes", "Hack", &[set("title", None), set("year", None)]).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "snes\tOther\tabout\tWords.\n");
        // A field the file should not have is not read.
        fs::write(&path, "nes\tHack\tname\tX\n").unwrap();
        assert!(edits(&path).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_folder_s_pack_fills_in_what_the_tables_lack() {
        let root = data::scratch("gamedb-pack");
        let tables = root.join("tables");
        fs::create_dir_all(&tables).unwrap();
        fs::write(tables.join("nes.tsv"), "name\tyear\tdeveloper\nGood (USA)\t1990\t\nGood (Europe)\t\t\nOther (USA)\t\t\n").unwrap();
        fs::write(tables.join("nes.about.tsv"), "game\tabout\nOther\tFrom the tables.\n").unwrap();
        let media = root.join("nes/media");
        fs::create_dir_all(&media).unwrap();
        for file in ["Good (USA).nes", "Good (Europe).nes", "Other (USA).nes"] {
            fs::write(root.join("nes").join(file), b"x").unwrap();
        }
        let pack = "SOL GAMEDB 1\nconsole nes\n\ngame\tyear\tdeveloper\tabout\tabout_source\n\
                    good\t1999\tStudio\tA box's words.\tgametdb\nother\t\tHis\tNot taken.\tlaunchbox\nnobody\t1\t2\t3\t4\n";
        fs::write(media.join(GAMEDB), pack).unwrap();
        let known = update(&root, &tables, &Choices::new(), |_, _| {}).unwrap();
        let entry = |name: &str| known.iter().find(|(g, _)| g.file.starts_with(name)).and_then(|(_, e)| e.clone()).unwrap();
        // A value of the tables stays, what they lack comes, and every dump of the game gets it.
        assert_eq!((entry("Good (USA)").field("year"), entry("Good (USA)").field("developer")), ("1990", "Studio"));
        assert_eq!((entry("Good (Europe)").field("year"), entry("Good (Europe)").field("developer")), ("1999", "Studio"));
        assert_eq!((&entry("Good (USA)").about[..], &entry("Good (USA)").about_source[..]), ("A box's words.", "gametdb"));
        // A description of the tables is not replaced.
        assert_eq!((&entry("Other").about[..], &entry("Other").about_source[..]), ("From the tables.", "libretro"));
        let text = fs::read_to_string(media.join("games.tsv")).unwrap();
        assert!(text.lines().any(|l| l.contains("about\tabout_source\tchosen")), "{text}");
        assert!(text.contains("A box's words.\tgametdb\t"), "{text}");
        // Something else in its place is said and leaves the tables as they are.
        fs::write(media.join(GAMEDB), "not a pack\n\ngame\tyear\ngood\t1999\n").unwrap();
        let known = update(&root, &tables, &Choices::new(), |_, _| {}).unwrap();
        let europe = known.iter().find(|(g, _)| g.file.starts_with("Good (Europe)")).and_then(|(_, e)| e.clone()).unwrap();
        assert_eq!((europe.field("year"), &europe.about[..]), ("", ""));
        assert!(gamedb_check(&media.join(GAMEDB)).is_err());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_game_is_what_one_said_and_its_old_pictures_go() {
        let root = data::scratch("gamedb-choose");
        let tables = root.join("tables");
        fs::create_dir_all(&tables).unwrap();
        fs::write(tables.join("nes.tsv"), TABLE).unwrap();
        let media = root.join("nes/media");
        fs::create_dir_all(media.join("boxart")).unwrap();
        fs::write(root.join("nes/Tetris (USA).nes"), b"named Nintendo's").unwrap();
        fs::write(root.join("nes/mine.nes"), b"not in the table").unwrap();
        update(&root, &tables, &Choices::new(), |_, _| {}).unwrap();
        // sold covers fetched Nintendo's box art, and one put one's own for
        // the other game.
        fs::write(media.join("boxart/Tetris (USA).png"), b"fetched").unwrap();
        fetched(&media, "boxart", "Tetris (USA)", "Tetris (USA)").unwrap();
        fs::write(media.join("boxart/mine.png"), b"one's own").unwrap();
        // It is Tengen's, and the other is no game the tables know.
        let mut choices = Choices::new();
        choices.insert(("nes".into(), "Tetris (USA)".into()), "Tetris (USA) (Tengen)".into());
        choices.insert(("nes".into(), "mine".into()), "-".into());
        let known = update(&root, &tables, &choices, |_, _| {}).unwrap();
        let publisher = |e: &Option<Entry>| e.as_ref().map(|e| e.field("publisher").to_owned());
        let names: Vec<_> = known.iter().map(|(g, e)| (g.file.as_str(), publisher(e))).collect();
        assert!(names.contains(&("Tetris (USA).nes", Some("Tengen".to_owned()))), "{names:?}");
        assert!(names.contains(&("mine.nes", None)));
        let text = fs::read_to_string(media.join("games.tsv")).unwrap();
        assert!(text.lines().filter(|l| l.ends_with("\t1\t")).count() == 2, "{text}");
        assert!(!media.join("boxart/Tetris (USA).png").exists());
        assert!(media.join("boxart/mine.png").exists());
        assert!(fetched_list(&media).is_empty());
        // A picture fetched again for the game as it is now stays.
        fs::write(media.join("boxart/Tetris (USA).png"), b"Tengen's").unwrap();
        fetched(&media, "boxart", "Tetris (USA)", "Tetris (USA) (Tengen)").unwrap();
        update(&root, &tables, &choices, |_, _| {}).unwrap();
        assert!(media.join("boxart/Tetris (USA).png").exists());
        // One's own picture in a fetched one's place stays too.
        fs::write(media.join("boxart/Tetris (USA).png"), b"one's own, of another size").unwrap();
        update(&root, &tables, &Choices::new(), |_, _| {}).unwrap();
        assert!(media.join("boxart/Tetris (USA).png").exists());
        assert_eq!(fs::read_to_string(media.join("boxart/Tetris (USA).png")).unwrap(), "one's own, of another size");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn what_a_killed_write_left_in_the_cards_folders_is_swept() {
        let root = data::scratch("gamedb-sweep");
        let tables = root.join("tables");
        fs::create_dir_all(&tables).unwrap();
        fs::create_dir_all(root.join("nes/media/boxart")).unwrap();
        fs::write(root.join("nes/Game.nes"), b"x").unwrap();
        // A pid that no process has, one that is ours, and files that only look like the temporaries.
        let dead = ".sol-4000000000-3.tmp";
        let ours = format!(".sol-{}-3.tmp", std::process::id());
        let left = ["", "nes", "nes/media", "nes/media/boxart"];
        let kept = [ours.as_str(), "x.tmp", ".sol-4000000000-3.part"];
        for dir in left {
            for name in kept.iter().chain(&[dead]) {
                fs::write(root.join(dir).join(name), b"half").unwrap();
            }
        }
        update_with(&root, &tables, &Choices::new(), false, |_, _| {}).unwrap();
        for dir in left {
            assert!(!root.join(dir).join(dead).exists(), "{dir}");
            assert!(kept.iter().all(|name| root.join(dir).join(name).exists()), "{dir}");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_game_whose_file_starts_with_a_hash_is_read_back() {
        let root = data::scratch("gamedb-hash-name");
        let tables = root.join("tables");
        fs::create_dir_all(&tables).unwrap();
        fs::write(tables.join("nes.tsv"), TABLE).unwrap();
        fs::create_dir_all(root.join("nes")).unwrap();
        fs::write(root.join("nes/#1 Hit.nes"), b"not in the table").unwrap();
        update_with(&root, &tables, &Choices::new(), false, |_, _| {}).unwrap();
        let text = fs::read_to_string(root.join("nes/media/games.tsv")).unwrap();
        let cached = cache(&text);
        assert_eq!(cached.get("#1 Hit.nes").map(|c| c.2), Some(Some(crc(b"not in the table"))), "{text}");
        // The comments before the column names are still comments, and so are the table's.
        assert_eq!(cached.len(), 1);
        assert_eq!(Table::parse(TABLE).entries.len(), 8);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_column_that_is_not_a_hash_is_taken_for_none() {
        let root = data::scratch("gamedb-ra-column");
        let tables = root.join("tables");
        fs::create_dir_all(&tables).unwrap();
        fs::write(tables.join("nes.tsv"), TABLE).unwrap();
        fs::create_dir_all(root.join("nes")).unwrap();
        let rom: Vec<u8> = [&b"NES\x1a"[..], &[0; 12], &[7; 32]].concat();
        let file = root.join("nes/Tetris (USA).nes");
        fs::write(&file, &rom).unwrap();
        let good = cheevos::hash::bytes("nes", &rom).unwrap();
        let known = update_with(&root, &tables, &Choices::new(), true, |_, _| {}).unwrap();
        let index = root.join("nes/media/games.tsv");
        let honest = fs::read_to_string(&index).unwrap();
        assert_eq!(ra_of("nes", &file), Some(good.clone()));
        let column = || cache(&fs::read_to_string(&index).unwrap()).get("Tetris (USA).nes").unwrap().3.to_owned();
        let bad = ["../../x", "/etc/cron.d/x", &good.to_uppercase(), &good[1..], &format!("{good}0"), &format!("{}/", &good[1..])];
        for bad in bad {
            // The size and time are the file's, so the row is trusted but for the hash.
            fs::write(&index, honest.replace(&good, bad)).unwrap();
            assert_eq!(ra_of("nes", &file), None, "{bad}");
            assert!(ra_hashes(&root, &known).is_empty(), "{bad}");
            update_with(&root, &tables, &Choices::new(), false, |_, _| {}).unwrap();
            assert_eq!(column(), "", "{bad}");
            fs::write(&index, honest.replace(&good, bad)).unwrap();
            update_with(&root, &tables, &Choices::new(), true, |_, _| {}).unwrap();
            assert_eq!(column(), good, "{bad}");
        }
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn retroachievements_hashes_while_logged_in() {
        let root = data::scratch("gamedb-ra");
        let tables = root.join("tables");
        fs::create_dir_all(&tables).unwrap();
        fs::write(tables.join("nes.tsv"), TABLE).unwrap();
        fs::create_dir_all(root.join("nes")).unwrap();
        let rom: Vec<u8> = [&b"NES\x1a"[..], &[0; 12], &[7; 32]].concat();
        fs::write(root.join("nes/Tetris (USA).nes"), &rom).unwrap();
        let column = |root: &Path| {
            let text = fs::read_to_string(root.join("nes/media/games.tsv")).unwrap();
            let (head, mut rows) = tsv(&text);
            let at = head.iter().position(|h| *h == "ra").unwrap();
            rows.next().unwrap()[at].to_owned()
        };
        update_with(&root, &tables, &Choices::new(), false, |_, _| {}).unwrap();
        assert_eq!(column(&root), "");
        let known = update_with(&root, &tables, &Choices::new(), true, |_, _| {}).unwrap();
        let want = cheevos::hash::bytes("nes", &rom).unwrap();
        assert_eq!(column(&root), want);
        assert_eq!(ra_hashes(&root, &known), [want.clone()]);
        // Kept for the same file without being logged in.
        update_with(&root, &tables, &Choices::new(), false, |_, _| {}).unwrap();
        assert_eq!(column(&root), want);
        fs::remove_dir_all(&root).unwrap();
    }

    /// A small raw Mode 2 disc with PSX.EXE in its ISO root. BYTE changes the boot program,
    /// leaving the CUE and the BIN's size intact.
    fn psx_disc(byte: u8) -> Vec<u8> {
        let mut raw = vec![0; 2352 * 20];
        for sector in raw.chunks_exact_mut(2352) {
            sector[15] = 2;
        }
        let volume = &mut raw[16 * 2352 + 24..][..2048];
        volume[..6].copy_from_slice(b"\x01CD001");
        volume[128..130].copy_from_slice(&2048u16.to_le_bytes());
        volume[158..162].copy_from_slice(&17u32.to_le_bytes());
        volume[166..170].copy_from_slice(&2048u32.to_le_bytes());
        let root = &mut raw[17 * 2352 + 24..][..2048];
        root[0] = 42;
        root[2..6].copy_from_slice(&18u32.to_le_bytes());
        root[10..14].copy_from_slice(&2048u32.to_le_bytes());
        root[32] = 9;
        root[33..42].copy_from_slice(b"PSX.EXE;1");
        raw[18 * 2352 + 24..18 * 2352 + 24 + 2048].fill(byte);
        raw
    }

    #[test]
    fn a_disc_cache_follows_changes_to_bin_files_and_playlist_targets() {
        for nested in [false, true] {
            let root = data::scratch(if nested { "gamedb-ra-playlist" } else { "gamedb-ra-cue" });
            let tables = root.join("tables");
            fs::create_dir_all(&tables).unwrap();
            let dir = if nested { root.join("psx/Game") } else { root.join("psx") };
            fs::create_dir_all(&dir).unwrap();
            let bin = dir.join("game.bin");
            let write_disc = |byte, time| {
                fs::write(&bin, psx_disc(byte)).unwrap();
                fs::File::options()
                    .write(true)
                    .open(&bin)
                    .unwrap()
                    .set_times(fs::FileTimes::new().set_modified(UNIX_EPOCH + std::time::Duration::from_secs(time)))
                    .unwrap();
            };
            write_disc(0x11, 1_800_000_000);
            fs::write(dir.join("game.cue"), "FILE \"game.bin\" BINARY\nTRACK 01 MODE2/2352\nINDEX 01 00:00:00\n")
                .unwrap();
            fs::write(dir.join("game.m3u"), "game.cue\n").unwrap();
            let file = dir.join(if nested { "game.m3u" } else { "game.cue" });
            let key = if nested { "Game/game.m3u" } else { "game.cue" };
            update_with(&root, &tables, &Choices::new(), true, |_, _| {}).unwrap();
            let old = cheevos::hash::file("ps1", &file).unwrap().unwrap();
            let column = || {
                let text = fs::read_to_string(root.join("psx/media/games.tsv")).unwrap();
                cache(&text).get(key).unwrap().3.to_owned()
            };
            assert_eq!(column(), old);
            assert_eq!(ra_of("ps1", &file), Some(old.clone()));
            // Older indexes have no dependency key: never reuse their possibly stale disc hash.
            let index = root.join("psx/media/games.tsv");
            let text = fs::read_to_string(&index).unwrap();
            let source_at = tsv(&text).0.iter().position(|h| *h == "ra_source").unwrap();
            let legacy: String = text
                .lines()
                .map(|line| {
                    let mut fields: Vec<_> = line.split('\t').collect();
                    if !line.starts_with('#') {
                        fields.remove(source_at);
                    }
                    fields.join("\t") + "\n"
                })
                .collect();
            fs::write(&index, legacy).unwrap();
            assert_eq!(ra_of("ps1", &file), None);
            update_with(&root, &tables, &Choices::new(), true, |_, _| {}).unwrap();
            assert_eq!(ra_of("ps1", &file), Some(old));
            // An unchanged disc retains its hash on a scan without an RA account.
            update_with(&root, &tables, &Choices::new(), false, |_, _| {}).unwrap();
            assert!(!column().is_empty());
            write_disc(0x22, 1_800_000_001);
            let new = cheevos::hash::file("ps1", &file).unwrap().unwrap();
            assert_ne!(column(), new);
            assert_eq!(ra_of("ps1", &file), None, "a set request must not reuse the stale cache either");
            update_with(&root, &tables, &Choices::new(), false, |_, _| {}).unwrap();
            assert_eq!(column(), "", "changed discs are invalidated even without hashing enabled");
            update_with(&root, &tables, &Choices::new(), true, |_, _| {}).unwrap();
            assert_eq!(column(), new, "the CUE/playlist itself did not change, but its disc did");
            assert_eq!(ra_of("ps1", &file), Some(new));
            fs::remove_file(&bin).unwrap();
            assert_eq!(ra_of("ps1", &file), None);
            update_with(&root, &tables, &Choices::new(), true, |_, _| {}).unwrap();
            assert_eq!(column(), "", "a missing track cannot keep an old game identity");
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn the_playstation_s_games_in_folders_of_their_own() {
        let root = data::scratch("gamedb-discs");
        let tables = root.join("tables");
        fs::create_dir_all(&tables).unwrap();
        let ps1 = "name\tserial\tyear\tdeveloper\n\
            Final Fantasy VII (Europe) (Disc 1)\tSCES-00867\t1997\tSquare\n\
            Final Fantasy VIII (USA) (Disc 1)\tSLUS-00892\t1999\tSquare\n";
        fs::write(tables.join("ps1.tsv"), ps1).unwrap();
        let put = |path: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"").unwrap();
        };
        put("psx/Final Fantasy VII/Final Fantasy VII (Europe) (Disc 1).cue");
        put("psx/Final Fantasy VII/Final Fantasy VII (Europe).m3u");
        put("psx/Final Fantasy VIII/ff8 disc one.chd");
        put("psx/media/boxart/x.png");
        put("psx/Crash Bandicoot (USA).chd");
        let known = update(&root, &tables, &Choices::new(), |_, _| {}).unwrap();
        let name = |e: &Option<Entry>| e.as_ref().map(|e| e.name.clone());
        let mut names: Vec<_> = known.iter().map(|(g, e)| (g.file.as_str(), name(e))).collect();
        names.sort();
        let ff7_name = Some("Final Fantasy VII (Europe) (Disc 1)".to_owned());
        let ff7 = ("Final Fantasy VII/Final Fantasy VII (Europe).m3u", ff7_name);
        let ff8 = ("Final Fantasy VIII/ff8 disc one.chd", Some("Final Fantasy VIII (USA) (Disc 1)".into()));
        assert_eq!(names, [("Crash Bandicoot (USA).chd", None), ff7, ff8]);
        let text = fs::read_to_string(root.join("psx/media/games.tsv")).unwrap();
        assert!(text.contains("\nFinal Fantasy VII/Final Fantasy VII (Europe).m3u\t0\t"), "{text}");
        assert_eq!(games::stem("Final Fantasy VII/Final Fantasy VII (Europe).m3u"), "Final Fantasy VII (Europe)");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn ps2_falls_back_to_greatest_hits_only_when_the_boot_serial_is_missing() {
        let dir = data::scratch("gamedb-ps2-gh");
        let path = dir.join("renamed.iso");
        fs::write(&path, crate::serial::tests::iso(b"SYSTEM.CNF;1", b"BOOT2 = cdrom0:\\SLUS_213.00;1\r\n")).unwrap();
        let gh = "name\tserial\nReissue\tSLUS-21300GH\n";
        for (extra, expected) in [("", "Reissue"), ("Original\tSLUS-21300\n", "Original")] {
            let t = Table::parse(&format!("{gh}{extra}"));
            let (entry, crc) = identify(&t, "ps2", &path, None);
            assert_eq!((entry.map(|e| e.name.as_str()), crc), (Some(expected), None));
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ps2_identifies_a_renamed_disc_by_boot2_without_crc() {
        let t = Table::parse("name\tserial\nGame (USA)\tSLUS-20265\nGame (Europe)\tSLES-50539\n");
        let dir = data::scratch("gamedb-ps2");
        let path = dir.join("renamed.ISO");
        fs::write(&path, crate::serial::tests::iso(b"SYSTEM.CNF;1", b"boot2 = cdrom0:\\sles_505.39;1\r\n")).unwrap();
        assert_eq!(crate::serial::ps1(&path), None);
        let (entry, crc) = identify(&t, "ps2", &path, None);
        assert_eq!((entry.map(|e| e.name.as_str()), crc), (Some("Game (Europe)"), None));
        let path = dir.join("demo.elf");
        fs::write(&path, b"homebrew").unwrap();
        let (entry, crc) = identify(&t, "ps2", &path, None);
        assert!(entry.is_none() && crc.is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_psp_iso_is_identified_by_umd_serial_without_a_crc() {
        let t = Table::parse("name\tserial\nGame (USA)\tULUS-10080\nGame (Europe)\tULES-00288\n");
        let dir = data::scratch("gamedb-psp");
        let path = dir.join("renamed.iso");
        fs::write(&path, crate::serial::tests::iso(b"UMD_DATA.BIN;1", b"ULES-00288|other data")).unwrap();
        let (entry, crc) = identify(&t, "psp", &path, None);
        assert_eq!((entry.map(|e| e.name.as_str()), crc), (Some("Game (Europe)"), None));
        let path = dir.join("Game (USA) [modified].iso");
        fs::write(&path, b"no UMD data").unwrap();
        let (entry, crc) = identify(&t, "psp", &path, None);
        assert_eq!((entry.map(|e| e.name.as_str()), crc), (Some("Game (USA)"), None));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pc_engine_recognizes_the_card_under_a_copier_header_even_after_an_upgrade() {
        let shipped = Path::new(env!("CARGO_MANIFEST_DIR")).join("gamedb");
        assert_eq!(Table::load(&shipped, "pce").crc(0xfde08d6d).unwrap().name, "1943 Kai (Japan)");
        let root = data::scratch("gamedb-pce");
        let tables = root.join("tables");
        let games = root.join("tg16");
        fs::create_dir_all(&tables).unwrap();
        fs::create_dir_all(&games).unwrap();
        let card = vec![0x42; 8192];
        let image = [vec![0xab; 512], card.clone()].concat();
        fs::write(games.join("a.pce"), &image).unwrap();
        fs::write(games.join("b.zip"), archive::zip(&[("a.pce", &image)], true)).unwrap();
        // An older image cached the CRC of the whole dump without a PCE table.
        let scan = || update_with(&root, &tables, &Choices::new(), false, |_, _| {}).unwrap();
        let first = scan();
        assert_eq!(first.len(), 2);
        assert!(first.iter().all(|(_, e)| e.is_none()));
        fs::write(tables.join("pce.tsv"), format!("name\tcrc\nCard (USA)\t{:08X}\n", crc(&card))).unwrap();
        for _ in 0..2 {
            let known = scan();
            assert_eq!(known.len(), 2);
            let text = fs::read_to_string(games.join("media/games.tsv")).unwrap();
            let index = cache(&text);
            for (game, entry) in known {
                assert_eq!(entry.unwrap().name, "Card (USA)");
                assert_eq!(index[game.file.as_str()].2, Some(crc(&card)));
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pico8_does_not_need_a_cartridge_crc() {
        let dir = data::scratch("gamedb-pico8");
        let cart = dir.join("demo.p8.png");
        fs::write(&cart, b"cartridge").unwrap();
        assert_eq!(identify(&Table::default(), "pico8", &cart, None), (None, None));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn saturn_uses_the_header_region_and_disc_number_without_a_crc() {
        let tables = Path::new(env!("CARGO_MANIFEST_DIR")).join("gamedb");
        let table = Table::load(&tables, "saturn");
        let dir = data::scratch("gamedb-saturn");
        let mut iso = vec![0; 2048];
        iso[..16].copy_from_slice(b"SEGA SEGASATURN ");
        iso[0x20..0x2a].copy_from_slice(b"MK-81307  ");
        iso[0x38..0x40].copy_from_slice(b"CD-3/4  ");
        iso[0x40] = b'U';
        let check = |file: &str, data: &[u8], expected| {
            let path = dir.join(file);
            fs::write(&path, data).unwrap();
            let (entry, crc) = identify(&table, "saturn", &path, None);
            assert_eq!((entry.map(|e| e.name.as_str()), crc), (expected, None), "{file}");
        };
        check("renamed.iso", &iso, Some("Panzer Dragoon Saga (USA) (Disc 3)"));
        iso[0x40] = b'E';
        let mut raw = vec![0; 2352];
        raw[15] = 1;
        raw[16..16 + 2048].copy_from_slice(&iso);
        check("raw.BIN", &raw, Some("Panzer Dragoon Saga (Europe) (Disc 3)"));
        // Reuse the two-track CHD fixture with a CD track list and a Saturn IP at LBA 0.
        let mut chd = crate::serial::tests::dreamcast_image();
        for at in 128..512 {
            if &chd[at..at + 4] == b"CHGD" {
                chd[at..at + 4].copy_from_slice(b"CHT2");
            }
        }
        let hunk = 8 * 2448;
        chd[hunk..hunk + raw.len()].copy_from_slice(&raw);
        check("compressed.chd", &chd, Some("Panzer Dragoon Saga (Europe) (Disc 3)"));
        iso[0x20..0x2a].copy_from_slice(b"GS-9013   ");
        iso[0x38..0x40].copy_from_slice(b"CD-1/1  ");
        iso[0x40] = b'J';
        check("japan.iso", &iso, Some("Daytona USA (Japan)"));
        iso[0] = 0;
        check("foreign.iso", &iso, None);
        check("truncated.iso", &raw[..17], None);
        check("Daytona USA [modified].iso", &iso, Some("Daytona USA (USA)"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dreamcast_matches_a_renamed_disc_without_a_crc() {
        let table = Table::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("gamedb"), "dc");
        let dir = data::scratch("gamedb-dc");
        let file = dir.join("renamed.chd");
        fs::write(&file, crate::serial::tests::dreamcast_image()).unwrap();
        let (entry, crc) = identify(&table, "dc", &file, None);
        assert!(entry.unwrap().name.starts_with("Crazy Taxi (USA)"));
        assert_eq!(crc, None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn gamecube_identifies_a_renamed_disc_by_code_number_and_revision_without_crc() {
        let t = Table::parse("name\tserial\nGame (Korea)\tDL-DOL-GALE-KOR\nGame (USA)\tDL-DOL-GALE-USA\n\
                              Game (USA) (Rev 2)\tDL-DOL-GALE-USA\nOther (Disc 1)\tDL-DOL-GKBE-0-USA\n\
                              Other (Disc 2)\tDL-DOL-GKBE-1-USA DL-DOL-GKBE-1-USA-1\n");
        let dir = data::scratch("gamedb-gamecube");
        let path = dir.join("renamed.gcm");
        for (code, disc, revision, want) in [
            (b"GALE", 0, 0, "Game (USA)"),
            (b"GALE", 0, 2, "Game (USA) (Rev 2)"),
            (b"GKBE", 1, 0, "Other (Disc 2)"),
        ] {
            fs::write(&path, crate::serial::tests::gamecube_image(code, disc, revision)).unwrap();
            let (entry, crc) = identify(&t, "gamecube", &path, None);
            assert_eq!((entry.map(|e| e.name.as_str()), crc), (Some(want), None));
        }
        let path = dir.join("Game [modified].rvz");
        fs::write(&path, b"bad header").unwrap();
        let (entry, crc) = identify(&t, "gamecube", &path, None);
        assert_eq!((entry.map(|e| e.name.as_str()), crc), (Some("Game (USA)"), None));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_ds_card_known_by_the_game_code_in_its_header() {
        let t = Table::parse(
            "name\tcrc\tserial\n\
            Mario Kart DS (USA, Australia)\t11111111\tAMCE\n\
            Mario Kart DS (Europe)\t22222222\tAMCP\n",
        );
        let dir = data::scratch("gamedb-nds");
        let mut card = vec![0u8; 512];
        card[..12].copy_from_slice(b"MARIOKARTDS\0");
        card[12..16].copy_from_slice(b"AMCP");
        fs::write(dir.join("mkds trimmed.nds"), &card).unwrap();
        let (entry, crc) = identify(&t, "nds", &dir.join("mkds trimmed.nds"), None);
        assert_eq!((entry.map(|e| e.name.as_str()), crc), (Some("Mario Kart DS (Europe)"), None));
        fs::write(dir.join("Mario Kart DS (USA, Australia) [hack].nds"), b"no header").unwrap();
        let (entry, _) = identify(&t, "nds", &dir.join("Mario Kart DS (USA, Australia) [hack].nds"), None);
        assert_eq!(entry.map(|e| e.name.as_str()), Some("Mario Kart DS (USA, Australia)"));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn choices_as_their_file_has_them() {
        let dir = data::scratch("gamedb-choices");
        fs::write(dir.join("matches"), "nes\tmine\t-\nsnes\tSMW (hack)\tSuper Mario World (USA)\nbad line\n").unwrap();
        let c = choices(&dir.join("matches"));
        assert_eq!(c.len(), 2);
        assert_eq!(c.get(&("snes".into(), "SMW (hack)".into())).map(String::as_str), Some("Super Mario World (USA)"));
        assert_eq!(fold('ż'), 'z');
        let (from, to) = ("àáâãäåąćçèéêëęìíîïłńñòóôõöøśùúûüýÿźż", "aaaaaaacceeeeeiiiilnnoooooosuuuuyyzz");
        assert_eq!(from.chars().count(), to.len());
        fs::remove_dir_all(&dir).unwrap();
    }
}
