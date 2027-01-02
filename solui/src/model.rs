//! What the UI shows and remembers: the consoles, the library and the state
//! of the screens, as the mockup keeps them (SYSTEMS, HOME_RECENT and S in
//! makieta.js). The games are the mockup's (fixture.rs) until the console
//! reads its own from /games.


use std::collections::VecDeque;

use crate::fixture::{GAMES, Game};

/// A console of the library. epic is the name shown big; name the official
/// one, kept small so nobody has to guess.
pub struct System {
    pub id: &'static str,
    pub name: &'static str,
    pub short: &'static str,
    pub epic: &'static str,
    pub tagline: &'static str,
    pub hue: u32,
    /// A game's frame size, when it has no screenshot of its own.
    pub res: (u16, u16),
    /// The height of a grid tile 216 wide, the shape of the console's boxes:
    /// portrait (NES), square (handhelds, PS1), landscape (SNES, N64).
    pub tile: f32,
    /// What the official name leaves out (the arcade's boards).
    pub sub: &'static str,
    /// Only part of its games run on the target hardware.
    pub partial: bool,
    /// Its games are in libretro's tables, so one can be matched by hand
    /// (PICO-8's are not: a cartridge's name and picture are its own).
    pub tables: bool,
}

const fn system(
    id: &'static str,
    name: &'static str,
    short: &'static str,
    epic: &'static str,
    tagline: &'static str,
    hue: u32,
    res: (u16, u16),
    tile: f32,
) -> System {
    System { id, name, short, epic, tagline, hue, res, tile, sub: "", partial: false, tables: true }
}

/// The consoles the game host runs (host/src/core.rs CONSOLES), in their order.
pub static SYSTEMS: [System; 32] = [
    system("nes", "NES", "NES", "Ośmiobitowy Pionier", "Tu wszystko się zaczęło.", 0x964944, (256, 240), 288.0),
    system("snes", "SNES", "SNES", "Król 16 Bitów", "Złota era kartridży.", 0x715293, (256, 224), 152.0),
    system("md", "Mega Drive", "MD", "Błękitna Błyskawica", "Szybkość ponad wszystko.", 0x116b98, (320, 224), 288.0),
    system("sms", "Master System", "SMS", "Automat w Salonie", "Hity z salonów gier na domowym ekranie.", 0x9a5a2e, (256, 192), 288.0),
    system("gb", "Game Boy", "GB", "Zielony Weteran", "Cztery odcienie zieleni, tysiące godzin.", 0x65690f, (160, 144), 216.0),
    system("gbc", "Game Boy Color", "GBC", "Kieszonkowa Tęcza", "Kolor trafił do kieszeni.", 0x047270, (160, 144), 216.0),
    system("gba", "Game Boy Advance", "GBA", "Kieszonkowy Tytan", "32 bity w dłoni.", 0x4f5e9f, (240, 160), 216.0),
    system("gg", "Game Gear", "GG", "Kieszonkowy Rywal", "Kolorowy ekran, zanim to było normą.", 0x3a7627, (160, 144), 216.0),
    System {
        partial: true,
        ..system("nds", "Nintendo DS", "DS", "Podwójny Ekran", "Dwa ekrany, rysik i dotyk.", 0x844b80, (256, 384), 216.0)
    },
    system("ps1", "PlayStation", "PS1", "Rewolucja na Płycie", "Trzeci wymiar na srebrnym krążku.", 0x576476, (320, 240), 216.0),
    System {
        partial: true,
        ..system("ps2", "PlayStation 2", "PS2", "Niebieska Dwójka", "Gry z płyt CD i DVD.", 0x244b94, (640, 480), 288.0)
    },
    System {
        partial: true,
        ..system("psp", "PlayStation Portable", "PSP", "PlayStation w Kieszeni", "Gry z płyt UMD na szerokim ekranie.", 0x336789, (480, 272), 360.0)
    },
    System {
        partial: true,
        ..system("n64", "Nintendo 64", "N64", "Potęga 64 Bitów", "Cztery pady, jeden kanapowy turniej.", 0x2f7442, (320, 240), 152.0)
    },
    System {
        tables: false,
        ..system("pce", "PC Engine", "PCE", "Kieszonkowy Salon Gier", "Gry z kart HuCard.", 0x216f68, (256, 240), 216.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("saturn", "Sega Saturn", "SAT", "Dwa procesory", "Gry z płyt CD.", 0x494f91, (320, 224), 216.0)
    },
    System {
        partial: true,
        ..system("gamecube", "Nintendo GameCube", "GC", "Fioletowa Kostka", "Gry Nintendo na małych płytach.", 0x554794, (640, 480), 288.0)
    },
    System {
        partial: true,
        ..system("xbox", "Xbox", "Xbox", "Zielony Iks", "Pierwsza konsola Microsoftu.", 0x327339, (720, 480), 288.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("dc", "Dreamcast", "DC", "Ostatnia Sega", "Gry z automatów w Twoim salonie.", 0xa74942, (640, 480), 216.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("sg1000", "SG-1000", "SG", "Pierwsza Sega", "Gry z kartridży SG-1000.", 0x295c92, (256, 192), 216.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("sgx", "SuperGrafx", "SGX", "Dwie warstwy obrazu", "Karty HuCard dla SuperGrafx.", 0x365c70, (256, 240), 216.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("a2600", "Atari 2600", "2600", "Joystick i przycisk", "Kartridże Atari VCS.", 0x91502c, (160, 192), 216.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("segacd", "Sega CD", "SCD", "Mega Drive z napędem CD", "Obrazy ścieżek danych Mega-CD.", 0x365595, (320, 224), 216.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("mars", "Sega 32X", "32X", "Dwa procesory SH-2", "Kartridże rozszerzenia 32X.", 0x774b8b, (320, 224), 216.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("pcecd", "PC Engine CD", "PCE CD", "Płyty dla PC Engine", "Ścieżki danych CD-ROM².", 0x984031, (256, 240), 216.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("neogeo", "Neo Geo", "NG", "Salon gier w domu", "Kartridże Neo Geo AES w formacie NEO.", 0x826326, (320, 224), 216.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("a7800", "Atari 7800", "7800", "Dwa przyciski akcji", "Kartridże ProSystem w standardzie NTSC.", 0x6c5058, (320, 240), 216.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("lynx", "Atari Lynx", "Lynx", "Kolorowy ekran Atari", "Programy BLL z nagłówkiem BS93.", 0x405686, (160, 102), 216.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("ws", "WonderSwan", "WS", "Dwa zestawy kierunków", "Kartridże WonderSwan i WonderSwan Color.", 0x485c89, (224, 144), 216.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("vb", "Virtual Boy", "VB", "Czerwony obraz", "Obraz z lewego wyświetlacza Virtual Boy.", 0xaf322b, (384, 224), 216.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("n3ds", "Nintendo 3DS", "3DS", "Dwa ekrany 3DS", "Programy homebrew w formacie 3DSX.", 0x8a3853, (400, 480), 216.0)
    },
    System {
        partial: true,
        tables: false,
        ..system("wii", "Wii", "Wii", "Cztery kontrolery", "Programy homebrew w formacie DOL.", 0x306887, (320, 240), 216.0)
    },
    // A cartridge's picture is its box: 160x205.
    System {
        tables: false,
        ..system("pico8", "PICO-8", "P8", "Fantazyjna Konsola", "128 na 128 pikseli i szesnaście kolorów.", 0x8f4869, (128, 128), 276.0)
    },
];

pub fn system_by_id(id: &str) -> &'static System {
    SYSTEMS.iter().find(|s| s.id == id).unwrap_or_else(|| panic!("no system {id}"))
}

/// Only registered consoles have a host capable of restoring a game.
pub fn supports_states(sys: &str) -> bool {
    SYSTEMS.iter().any(|system| system.id == sys)
}

/// Each console's mark, the chip on its covers (solui's marks: its logo in one colour, white, cut down to what
/// reads that small): the size it is drawn at, its file twice that.
const MARKS: [(&str, (u16, u16)); 32] = [
    ("nes", (83, 20)),
    ("snes", (83, 14)),
    ("md", (81, 18)),
    ("sms", (70, 26)),
    ("gb", (85, 16)),
    ("gbc", (58, 26)),
    ("gba", (79, 24)),
    ("gg", (78, 26)),
    ("nds", (61, 26)),
    ("ps1", (33, 26)),
    ("ps2", (78, 14)),
    ("psp", (82, 14)),
    ("n64", (29, 26)),
    ("pce", (72, 20)),
    ("saturn", (80, 20)),
    ("gamecube", (36, 26)),
    ("xbox", (86, 26)),
    ("dc", (86, 18)),
    ("sg1000", (80, 20)),
    ("sgx", (80, 20)),
    ("a2600", (80, 20)),
    ("segacd", (80, 20)),
    ("mars", (80, 20)),
    ("pcecd", (80, 20)),
    ("neogeo", (80, 20)),
    ("a7800", (80, 20)),
    ("lynx", (80, 20)),
    ("ws", (80, 20)),
    ("vb", (80, 20)),
    ("n3ds", (80, 20)),
    ("wii", (80, 20)),
    ("pico8", (78, 14)),
];

/// A console's mark's size on its chip.
pub fn mark(id: &str) -> (f32, f32) {
    let &(_, (w, h)) = MARKS.iter().find(|m| m.0 == id).unwrap_or_else(|| panic!("no mark for {id}"));
    (f32::from(w), f32::from(h))
}

/// The games the screens show: the mockup's (the fixture) until the card's
/// are read (games.rs).
#[derive(Clone)]
pub struct Catalog {
    /// Each console's games, by its id.
    pub systems: Vec<(&'static str, &'static [Game])>,
    /// The games added last, newest first: for Start before anything was
    /// played (title, console).
    pub new: Vec<(&'static str, &'static str)>,
    /// Each game's file, for the game host: (console, title, path). The
    /// mockup's games have none.
    pub files: Vec<(&'static str, &'static str, std::path::PathBuf)>,
    /// The games played, last first (Start's rail, once anything was): the
    /// mockup's, or those the game host keeps saves of (games::recent). A list kept for the run,
    /// as the games' lists are, since the screens hold the cards of Start by reference.
    pub recent: &'static [Recent],
    /// The card's free and whole size in bytes, once a console's run has
    /// read it.
    pub space: Option<(u64, u64)>,
    /// Every game played and its seconds (the game host's `time`), and the
    /// sessions of the console's activity log, for play time by period.
    pub played: Vec<(&'static str, &'static str, u64)>,
    pub activity: Vec<Session>,
}

/// A session of play as the game host logs it (/data/activity): its game,
/// its end in Unix time (0 when the clock could not tell), its seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Session {
    pub sys: &'static str,
    pub title: &'static str,
    pub end: u64,
    pub secs: u64,
}

/// A clock before this (2026-01-01) is surely wrong: the board has none and
/// starts in 1970 until the network sets it. Periods need a right one.
pub const SANE: u64 = 1_767_225_600;

/// The time now, in Unix seconds.
pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// The local time now as (hour, minute), or None when the system clock has not been set (before 2026).
pub fn local_time() -> Option<(u8, u8)> {
    let now = now();
    if now < SANE {
        return None;
    }
    unsafe {
        let t = now as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        Some((tm.tm_hour as u8, tm.tm_min as u8))
    }
}

/// Formatted local date and time for settings (e.g. "20:45 · 07.11.2026").
pub fn format_date_time() -> String {
    let now = now();
    if now < SANE {
        return tr("Nieustawiony").to_string();
    }
    unsafe {
        let t = now as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        format!("{:02}:{:02} · {:02}.{:02}.{}", tm.tm_hour, tm.tm_min, tm.tm_mday, tm.tm_mon + 1, tm.tm_year + 1900)
    }
}

/// The periods play time is shown by (Czas gry in the Library), the
/// shortest first; the last ones days, with a clock that can tell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Period {
    Week,
    Month,
    Year,
    All,
}

impl Period {
    /// Its name in the mockup's state (libPeriod), and its short one for
    /// the bar between LT and RT.
    pub fn id(self) -> &'static str {
        match self {
            Period::Week => "week",
            Period::Month => "month",
            Period::Year => "year",
            Period::All => "all",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Period::Week => "7 dni",
            Period::Month => "30 dni",
            Period::Year => "Rok",
            Period::All => "Od początku",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Period::Week => "Ostatnie 7 dni",
            Period::Month => "Ostatnie 30 dni",
            Period::Year => "Ostatni rok",
            Period::All => "Od początku",
        }
    }

    /// Its days back from now, None for all of them.
    fn days(self) -> Option<u64> {
        match self {
            Period::Week => Some(7),
            Period::Month => Some(30),
            Period::Year => Some(365),
            Period::All => None,
        }
    }
}

/// The periods there are now: by days only with a clock that can tell (the
/// mockup's always can).
pub fn periods() -> Vec<Period> {
    if now() >= SANE { vec![Period::Week, Period::Month, Period::Year, Period::All] } else { vec![Period::All] }
}

/// The games played in a period, the most first: console, title, seconds.
/// From the start, the game host's totals (also of play before the log);
/// by days, the sessions dated in them.
pub fn time_in(period: Period) -> Vec<(&'static str, &'static str, u64)> {
    let mut list: Vec<(&'static str, &'static str, u64)> = match period.days() {
        None => catalog().played.iter().filter(|p| p.2 > 0).copied().collect(),
        Some(days) => {
            let since = now().saturating_sub(days * 86_400);
            let mut sums: Vec<(&'static str, &'static str, u64)> = Vec::new();
            for x in catalog().activity.iter().filter(|x| x.end > 0 && x.end >= since) {
                match sums.iter_mut().find(|p| p.0 == x.sys && p.1 == x.title) {
                    Some(p) => p.2 += x.secs,
                    None => sums.push((x.sys, x.title, x.secs)),
                }
            }
            sums
        }
    };
    let rank = |sys: &str, title: &str| game(sys, title).map_or(u16::MAX, |g| g.rank);
    list.sort_by(|a, b| b.2.cmp(&a.2).then(rank(a.0, a.1).cmp(&rank(b.0, b.1))));
    list
}

/// A game's whole play time in seconds, when it was played.
pub fn time_of(sys: &str, title: &str) -> Option<u64> {
    catalog().played.iter().find(|p| p.0 == sys && p.1 == title).map(|p| p.2).filter(|&s| s > 0)
}

/// How many days ago a game was last played, by its sessions dated.
pub fn days_since(sys: &str, title: &str) -> Option<u64> {
    let end = catalog().activity.iter().filter(|x| x.sys == sys && x.title == title && x.end > 0).map(|x| x.end).max()?;
    Some(now().saturating_sub(end) / 86_400)
}

/// Play time short, for a cover's chip beside its badges: minutes, then
/// hours to a tenth ("48 min", "3,2 h").
pub fn played_short(secs: u64) -> String {
    if secs < 3600 { played(secs) } else { format!("{} h", fmt(((secs + 180) / 360) as f32 / 10.0)) }
}

/// Days ago as the game's page says them: dziś, wczoraj, 5 dni temu.
pub fn ago(days: u64) -> String {
    match days {
        0 => tr("dziś").into(),
        1 => tr("wczoraj").into(),
        2..30 => trf("{0} dni temu", &[&days.to_string()]),
        30..365 => trf("{0} mies. temu", &[&(days / 30).to_string()]),
        _ => tr("ponad rok temu").into(),
    }
}

/// Seconds as the mockup's play times write them: "3 h 12 min", "48 min".
fn secs_of(play: &str) -> u64 {
    let n = |s: &str| s.trim().parse::<u64>().unwrap_or(0);
    match play.strip_suffix(" min").map(|p| p.split_once(" h ")) {
        Some(Some((h, m))) => (n(h) * 60 + n(m)) * 60,
        Some(None) => n(&play[..play.len() - 4]) * 60,
        None => 0,
    }
}

/// The mockup's activity (ACTIVITY in makieta.js): sessions of its games
/// played, days ago, and their seconds; ended an hour into that day back.
pub static ACTIVITY: [(&str, &str, u64, u64); 8] = [
    ("snes", "Super Mario World", 0, 2400),
    ("snes", "Super Mario World", 2, 3600),
    ("ps1", "Castlevania: Symphony of the Night", 1, 5400),
    ("ps1", "Castlevania: Symphony of the Night", 12, 7200),
    ("nes", "Super Mario Bros. 3", 4, 1800),
    ("gba", "Metroid Fusion", 20, 3600),
    ("gb", "Tetris", 90, 2700),
    ("nes", "Mega Man 2", 200, 1500),
];

/// The mockup's play: every game of HOME_RECENT with its time, and ACTIVITY.
fn mockup_play(keep: impl Fn(&str) -> bool) -> (Vec<(&'static str, &'static str, u64)>, Vec<Session>) {
    let played = HOME_RECENT.iter().filter(|r| keep(r.sys)).map(|r| (r.sys, r.title, secs_of(r.play))).collect();
    let now = now();
    let session = |&(sys, title, days, secs): &(&'static str, &'static str, u64, u64)| Session {
        sys,
        title,
        end: now.saturating_sub(days * 86_400 + 3_600),
        secs,
    };
    (played, ACTIVITY.iter().filter(|a| keep(a.0)).map(session).collect())
}

/// The games played, last first.
pub fn recent() -> &'static [Recent] {
    catalog().recent
}

/// A game's file on the card.
pub fn file_of(sys: &str, title: &str) -> Option<std::path::PathBuf> {
    catalog().files.iter().find(|(s, t, _)| *s == sys && *t == title).map(|(_, _, path)| path.clone())
}

/// A game to run in the game host: the frame loop hands it the display.
/// letters: the pad's A and B are the console's A and B (Settings › Pady i
/// gracze › Przyciski w grach), not the buttons where the console has them.
#[derive(Clone, Debug, PartialEq)]
pub struct Play {
    pub sys: &'static str,
    pub title: &'static str,
    pub file: std::path::PathBuf,
    pub letters: bool,
    pub start: Start,
    /// How large the picture is (Settings › Obraz › Skalowanie, SCALINGS)
    /// and its shape (Proporcje, ASPECTS); how its pixels are drawn (Wygląd
    /// obrazu); and the part of it the TV shows, in percent (Krawędzie obrazu).
    pub scale: &'static str,
    pub aspect: &'static str,
    /// What is around the picture (Tło, BACKGROUNDS).
    pub background: &'static str,
    pub shader: &'static str,
    pub edges: f32,
    /// Leaving saves where the game is (Zapisy i chmura › Quick Resume).
    pub quick_resume: bool,
    /// A European game at 60 frames a second rather than its 50 (Obraz ›
    /// Gry PAL: Zawsze 60 Hz).
    pub pal_60: bool,
    /// The game may rumble the pads (Pady i gracze › Wibracje).
    pub rumble: bool,
    /// Seconds with nothing touched before the console sleeps in the game
    /// too (System › Usypiaj po bezczynności); None: never.
    pub sleep_after: Option<u32>,
    /// How many players the game takes, as the console's tables say (0: not
    /// known): the game host plugs a PlayStation Multitap in only for a game
    /// that takes more than two (SOLHOST_GAME_PLAYERS).
    pub players: u8,
    /// Licznik wydajności over the game (Obraz › Licznik wydajności, SOLHOST_PERF).
    pub perf: bool,
    /// The language the game host writes its corner in (System › Język, SOLHOST_LANG).
    pub english: bool,
    /// States may be saved (none in RetroAchievements' hardcore): the Xbox button with LB saves one
    /// without the menu (SOLHOST_STATES).
    pub states: bool,
    /// An achievement unlocked is said in the corner (RetroAchievements › Powiadomienia, SOLHOST_RA_NOTIFY).
    pub ra_notify: bool,
}

/// Where a game starts: its Quick Resume, its cartridge's save alone (a new
/// session of it), or a state saved by hand.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Start {
    Resume,
    Fresh,
    State(u32),
}

impl Start {
    /// As the game host takes it (SOLHOST_START).
    pub fn word(self) -> String {
        match self {
            Start::Resume => "resume".into(),
            Start::Fresh => "fresh".into(),
            Start::State(n) => format!("state-{n}"),
        }
    }
}

static CATALOG: std::sync::RwLock<Option<std::sync::Arc<Catalog>>> = std::sync::RwLock::new(None);

/// The games shown now. Whoever holds this keeps that catalog: the next one does not free it under them.
pub fn catalog() -> std::sync::Arc<Catalog> {
    if let Some(c) = &*CATALOG.read().unwrap() {
        return std::sync::Arc::clone(c);
    }
    static FIXTURE: std::sync::OnceLock<std::sync::Arc<Catalog>> = std::sync::OnceLock::new();
    let fixture = FIXTURE.get_or_init(|| {
        std::sync::Arc::new(Catalog {
            systems: GAMES.to_vec(),
            new: HOME_NEW.to_vec(),
            files: Vec::new(),
            recent: &HOME_RECENT,
            space: None,
            played: mockup_play(|_| true).0,
            activity: mockup_play(|_| true).1,
        })
    });
    std::sync::Arc::clone(fixture)
}

/// Shows a catalog read from the card instead of the one before, which is freed when nothing holds it any
/// more. What stays for the run is what the screens hold by reference: the games' lists and their texts
/// (games.rs reuses them while they are the same) and Start's list of the games played.
pub fn set_catalog(c: Catalog) {
    *CATALOG.write().unwrap() = Some(std::sync::Arc::new(c));
}

/// A system's games.
pub fn games_of(id: &str) -> &'static [Game] {
    catalog().systems.iter().find(|(sys, _)| *sys == id).map_or(&[], |&(_, games)| games)
}

pub fn game(sys: &str, title: &str) -> Option<&'static Game> {
    games_of(sys).iter().find(|g| g.title == title)
}

/// The consoles with games on the card.
pub fn consoles() -> usize {
    catalog().systems.iter().filter(|(_, games)| !games.is_empty()).count()
}

/// Every game on the card.
pub fn total() -> usize {
    catalog().systems.iter().map(|(_, games)| games.len()).sum()
}

/// What the library shows (LIB_ENTRIES in makieta.js): all the games, the
/// favourites, then each console.
pub struct Entry {
    pub id: &'static str,
    pub name: &'static str,
    /// For the console bar of the game browser; the name when there is none.
    pub short: Option<&'static str>,
    pub epic: &'static str,
    pub tagline: &'static str,
    pub hue: u32,
    pub system: Option<&'static System>,
}

/// The consoles the card has games for, in SYSTEMS' order (shown in
/// makieta.js): a console shows only once its folder has a game.
pub fn shown_systems() -> Vec<&'static System> {
    SYSTEMS.iter().filter(|s| !games_of(s.id).is_empty()).collect()
}

/// The mockup's card with one console's games on it (S.only): its own,
/// the rest of the fixture's gone.
pub fn only(sys: &str) {
    let keep = |id: &str| id == sys;
    set_catalog(Catalog {
        systems: GAMES.iter().filter(|(id, _)| keep(id)).copied().collect(),
        new: HOME_NEW.iter().filter(|(_, id)| keep(id)).copied().collect(),
        files: Vec::new(),
        recent: Box::leak(HOME_RECENT.iter().filter(|r| keep(r.sys)).copied().collect::<Vec<_>>().into_boxed_slice()),
        space: None,
        played: mockup_play(keep).0,
        activity: mockup_play(keep).1,
    });
}

/// The Library's entries once anything was played: Cały Skarbiec, Galeria
/// Sław, Kronika gracza, then the consoles with games.
pub fn entries() -> Vec<Entry> {
    entries_of(true)
}

/// The Library's entries; Kronika gracza (play time) only once a game was
/// played (State::history).
pub fn entries_of(history: bool) -> Vec<Entry> {
    let mut list = vec![
        Entry {
            id: "all",
            name: "Wszystkie gry",
            short: Some("A–Ż"),
            epic: "Cały Skarbiec",
            tagline: "Każda gra z karty w jednym miejscu, od A do Ż.",
            hue: 0x2f6f7a,
            system: None,
        },
        Entry {
            id: "fav",
            name: "Ulubione",
            short: None,
            epic: "Galeria Sław",
            tagline: "Gry z gwiazdką. Gwiazdkę dodaje X w przeglądarce gier.",
            hue: 0x9a6a1f,
            system: None,
        },
    ];
    if history && !time_in(Period::All).is_empty() {
        list.push(Entry {
            id: "time",
            name: "Czas gry",
            short: None,
            epic: "Kronika gracza",
            tagline: "Ile grasz i w co: z ostatnich dni albo od początku. LT i RT zmieniają okres.",
            hue: 0x5b4b9a,
            system: None,
        });
    }
    list.extend(shown_systems().into_iter().map(|s| Entry {
        id: s.id,
        name: s.name,
        short: Some(s.short),
        epic: s.epic,
        tagline: s.tagline,
        hue: s.hue,
        system: Some(s),
    }));
    list
}

/// The favourites the library starts with.
pub static FAVS: [(&str, &str); 5] = [
    ("Super Mario World", "snes"),
    ("Castlevania: Symphony of the Night", "ps1"),
    ("Super Metroid", "snes"),
    ("Super Mario 64", "n64"),
    ("Metroid Fusion", "gba"),
];

/// N64 runs only part of the library on a Zero 2 W; these two are the heavy ones.
pub static SLOW: [(&str, &str); 2] = [("GoldenEye 007", "n64"), ("The Legend of Zelda: Ocarina of Time", "n64")];

/// DS, PSP, GameCube and Dreamcast titles can slow down on either device. The listed N64 titles only get a warning on the TV.
pub fn slow_game(handheld: bool, sys: &str, title: &str) -> Option<&'static str> {
    (matches!(sys, "nds" | "psp" | "ps2" | "xbox" | "gamecube" | "dc") || (!handheld && SLOW.contains(&(title, sys)))).then(|| tr("Może zwalniać na tej konsoli"))
}

/// A game in a library list: by its system and title, and the fixture's.
#[derive(Clone, Copy)]
pub struct LibGame {
    pub sys: &'static str,
    pub title: &'static str,
    pub game: &'static Game,
}

/// An entry's games, in Polish alphabetical order (gamesOf in makieta.js).
pub fn games_of_entry(id: &str, favs: &[(&'static str, &'static str)]) -> Vec<LibGame> {
    // Kronika gracza: the games played, the most first, from the start.
    if id == "time" {
        return time_in(Period::All).into_iter().filter_map(|(sys, title, _)| Some(LibGame { sys, title, game: game(sys, title)? })).collect();
    }
    let mut list: Vec<LibGame> = match id {
        // The games starred, as X stars them (the mockup's game.fav).
        "fav" => favs.iter().filter_map(|&(sys, title)| game(sys, title).map(|g| LibGame { sys, title, game: g })).collect(),
        "all" => catalog()
            .systems
            .iter()
            .flat_map(|&(sys, games)| games.iter().map(move |g| LibGame { sys, title: g.title, game: g }))
            .collect(),
        _ => games_of(id).iter().map(|g| LibGame { sys: system_by_id(id).id, title: g.title, game: g }).collect(),
    };
    list.sort_by_key(|g| g.game.rank);
    list
}

/// Year, studio, genre and players, the fields there are (gameMeta).
pub fn game_meta(g: &Game) -> String {
    let players = match g.players {
        0 => String::new(),
        1 => tr("1 gracz").into(),
        p => trf("do {0} graczy", &[&p.to_string()]),
    };
    let year = if g.year > 0 { g.year.to_string() } else { String::new() };
    let studio = if g.dev.is_empty() { g.publisher } else { g.dev };
    [year.as_str(), studio, tr(g.genre), players.as_str()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
}

/// A title's first letter, as the letter bar groups them.
pub fn letter_of(title: &str) -> String {
    title.chars().next().map_or(String::new(), |c| c.to_uppercase().collect())
}

/// A game on Start: suspended (Quick Resume) or played before.
#[derive(Clone, Copy, Debug)]
pub struct Recent {
    pub title: &'static str,
    pub sys: &'static str,
    pub qr: bool,
    /// Waits in RAM, so it resumes at once.
    pub ram: bool,
    pub play: &'static str,
    /// How long it takes from the card, when it is not in RAM.
    pub load: &'static str,
    /// The same in milliseconds, and the stand-in frame of its Quick Resume.
    pub ms: u32,
    pub seed: u8,
    /// Its Quick Resume's frame on the card, and that frame's size (the
    /// game host's saves), instead of a stand-in.
    pub frame: Option<(&'static str, (u16, u16))>,
}

const fn recent_game(title: &'static str, sys: &'static str, play: &'static str) -> Recent {
    Recent { title, sys, qr: false, ram: false, play, load: "", ms: 0, seed: 0, frame: None }
}

/// Start after some play: suspended games first, then recently played.
pub static HOME_RECENT: [Recent; 7] = [
    Recent { qr: true, ram: true, load: "poniżej 1 s", ms: 600, seed: 3, ..recent_game("Super Mario World", "snes", "3 h 12 min") },
    Recent { qr: true, load: "ok. 1 s", ms: 1000, seed: 5, ..recent_game("Super Mario Bros. 3", "nes", "48 min") },
    Recent { qr: true, load: "ok. 4 s", ms: 4000, seed: 8, ..recent_game("Castlevania: Symphony of the Night", "ps1", "11 h 05 min") },
    Recent { qr: true, load: "poniżej 1 s", ms: 700, seed: 2, ..recent_game("Metroid Fusion", "gba", "2 h 40 min") },
    recent_game("Mega Man 2", "nes", "25 min"),
    recent_game("Tetris", "gb", "1 h 30 min"),
    recent_game("Pokemon: Gold Version", "gbc", "15 min"),
];

/// Start right after setup: nothing played yet.
pub static HOME_NEW: [(&str, &str); 7] = [
    ("Chrono Trigger", "snes"),
    ("Super Mario 64", "n64"),
    ("Golden Sun", "gba"),
    ("Wario Land 3", "gbc"),
    ("Pokemon: Red Version", "gb"),
    ("Mega Man 3", "nes"),
    ("Crash Bandicoot", "ps1"),
];

/// What a setting is: a choice among values (◂ ▸ or A step through them, the
/// index of the first; each by its id in /data/settings, then as shown), a
/// switch (on at first or not), read-only, or an action under A.
pub enum Kind {
    Choice(&'static [(&'static str, &'static str)], usize),
    Toggle(bool),
    Info,
    Action,
}

/// What A does on an action row: open a screen, the Wi-Fi networks, the
/// cloud or the account (or say they are set up), send the saves; by
/// default a notification that the mockup has no screen behind it.
#[derive(Clone, Copy, PartialEq)]
pub enum OnA {
    Notify,
    Go(Screen),
    Wifi,
    Cloud,
    SendNow,
    RaAccount,
    /// The card's games read again (the mockup's only says so).
    Rescan,
    /// The games' box art fetched (the mockup's only says so).
    Covers,
    /// Restarting or powering off, after asking (a modal).
    Ask(Modal),
    /// Pairing a new pad (the console's own run; the mockup only says so).
    Pair,
    Party,
    /// Ustaw graczy (Modal::Players).
    Players,
    /// Settings › Podkręcanie (screens::overclock): asked first, as it may cost a start.
    Overclock,
    /// Settings › System › Data i czas: sync system time via NTP.
    TimeSync,
    /// Settings › Profile (screens::settings): the profile in the nth row switched to; a new one made,
    /// with its name typed; the current one renamed; the pad that pressed made to choose it or let go;
    /// the current one deleted, after asking.
    Profile(usize),
    ProfileAdd,
    ProfileRename,
    ProfilePad,
    ProfileDelete,
}

/// What the screens ask of the profiles on the card (App::user_cmd does it: the screens hold no files).
#[derive(Clone, Debug, PartialEq)]
pub enum UserCmd {
    /// Switch to the profile with this id.
    Switch(u32),
    /// Make a profile of this name, the current one.
    Add(String),
    /// Give the current profile this name.
    Rename(String),
    /// The pad with this id chooses the current profile, or no longer chooses any.
    Bind(String),
    Unbind(String),
    /// Delete the current profile and switch to the lowest left.
    Remove,
}

/// One row of a settings page (SETTINGS[].opts in makieta.js). id: its name
/// in /data/settings (docs/ui.md), the same in every language. value: what
/// the row shows on its right, from the state; help: the line under the
/// list when the row has focus; warn: drawn in the accent; danger: in red,
/// it cannot be undone; cec: needs HDMI-CEC, unavailable without it.
pub struct Setting {
    pub id: &'static str,
    pub key: &'static str,
    pub kind: Kind,
    pub value: fn(&State) -> String,
    pub help: &'static str,
    pub warn: fn(&State) -> bool,
    pub danger: bool,
    pub cec: bool,
    pub on_a: OnA,
}

pub struct Category {
    pub name: &'static str,
    pub icon: &'static str,
    pub desc: &'static str,
    pub opts: &'static [Setting],
}

fn nothing(_: &State) -> String {
    String::new()
}

fn never(_: &State) -> bool {
    false
}

const fn setting(id: &'static str, key: &'static str, kind: Kind, help: &'static str) -> Setting {
    Setting { id, key, kind, value: nothing, help, warn: never, danger: false, cec: false, on_a: OnA::Notify }
}

/// The rows of Gry, the same on every machine.
static GAME_ROWS: [Setting; 4] = [
    Setting {
        value: |_| tr("USB albo karta SD").into(),
        on_a: OnA::Go(Screen::Games),
        ..setting("games.add", "Dodaj gry", Kind::Action, "Ta sama instrukcja co w konfiguracji.")
    },
    Setting {
        value: |_| tr("Pobierz").into(),
        on_a: OnA::Covers,
        ..setting(
            "games.covers",
            "Okładki i opisy",
            Kind::Action,
            "Wi-Fi włączy się na czas pobierania z libretro-thumbnails, potem się wyłączy. Pad może wtedy reagować wolniej.",
        )
    },
    Setting {
        // The console's own says nothing it could not read, not the mockup's numbers.
        value: |s| match catalog().space {
            Some((free, all)) => trf("{0} wolne z {1}", &[&gb(free), &gb(all)]),
            None if s.console => String::new(),
            None => "41 GB wolne z 59 GB".into(),
        },
        ..setting("games.space", "Miejsce na karcie", Kind::Info, "")
    },
    Setting {
        on_a: OnA::Rescan,
        ..setting(
            "games.rescan",
            "Przeszukaj ponownie",
            Kind::Action,
            "Gdy gry są na karcie, a konsola ich nie widzi.",
        )
    },
];

/// The rows of Sieć i aktualizacje, the same on every machine.
static NET_ROWS: [Setting; 4] = [
    Setting {
        on_a: OnA::Go(Screen::Webpanel),
        ..setting(
            "net.webui",
            "WebUI konsoli",
            Kind::Action,
            "Gry, okładki i opisy z przeglądarki w sieci domowej. Działa, dopóki ekran WebUI jest otwarty.",
        )
    },
    Setting {
        value: |s| s.wifi_net.clone().unwrap_or_else(|| tr("Nieustawiona").into()),
        on_a: OnA::Wifi,
        ..setting(
            "net.wifi",
            "Sieć Wi-Fi",
            Kind::Action,
            "Sieć dla WebUI, okładek i aktualizacji. Hasło wpiszesz padem na klawiaturze ekranowej.",
        )
    },
    // Updates come as a file (make update), uploaded in the WebUI.
    Setting {
        on_a: OnA::Go(Screen::Webpanel),
        ..setting(
            "net.update",
            "Aktualizacja systemu",
            Kind::Action,
            "Plik aktualizacji wgrywasz w WebUI, w zakładce Konsola. Konsola uruchomi nowy system na próbę.",
        )
    },
    Setting {
        value: |s| s.version.clone().unwrap_or_else(|| if s.console { String::new() } else { "Sol 0.3".into() }),
        ..setting("net.version", "Wersja systemu", Kind::Info, "")
    },
];

/// The rows of Zapisy i chmura, the same on every machine.
static SAVE_ROWS: [Setting; 4] = [
    setting(
        "saves.quick-resume",
        "Quick Resume",
        Kind::Toggle(true),
        "Wyjście z gry zapisuje jej stan, a następne uruchomienie wraca w to samo miejsce. Ostatnia gra czeka w pamięci i wraca od razu.",
    ),
    Setting {
        value: |s| s.cloud.clone().unwrap_or_else(|| tr("Wyłączona").into()),
        on_a: OnA::Cloud,
        ..setting(
            "saves.cloud",
            "Chmura",
            Kind::Action,
            "Kopia zapisów poza kartą: własna chmura na Cloudflare albo folder na serwerze w sieci domowej (NAS), ustawiane w WebUI.",
        )
    },
    setting(
        "saves.upload",
        "Wysyłaj zapisy",
        Kind::Choice(&[("after-game", "Po każdej grze"), ("manual", "Tylko ręcznie")], 0),
        "Po wyjściu z gry Wi-Fi włącza się na kilka sekund i wysyła nowe zapisy. Zapisy z innych konsol pobiera przy budzeniu.",
    ),
    Setting {
        // The console's own knows how the last sync went, not what waits.
        value: |s| match (&s.cloud, s.saves_waiting) {
            (None, _) => String::new(),
            (Some(_), _) if s.net => s.synced.clone().unwrap_or_default(),
            (Some(_), 0) => tr("Wszystko w chmurze").into(),
            (Some(_), n) => czeka(n),
        },
        on_a: OnA::SendNow,
        ..setting("saves.send-now", "Wyślij teraz", Kind::Action, "Włączy Wi-Fi na chwilę.")
    },
];

/// The rows of RetroAchievements, the same on every machine.
static RA_ROWS: [Setting; 4] = [
    Setting {
        value: |s| s.ra.as_ref().map_or_else(|| tr("Niezalogowano").into(), |(user, _)| user.clone()),
        on_a: OnA::RaAccount,
        ..setting(
            "ra.account",
            "Konto",
            Kind::Action,
            "Login i hasło wpiszesz na telefonie przez WebUI albo padem na klawiaturze ekranowej.",
        )
    },
    setting(
        "ra.mode",
        "Tryb",
        Kind::Choice(&[("normal", "Zwykły"), ("hardcore", "Hardcore")], 0),
        "Hardcore liczy się do rankingów, jak gra na oryginalnej konsoli: w grach z osiągnięciami nie ma Quick Resume ani stanów, a Wi-Fi zostaje włączone w trakcie gry, więc pad może reagować wolniej.",
    ),
    setting(
        "ra.notify",
        "Powiadomienia",
        Kind::Toggle(true),
        "Odblokowane osiągnięcie pokazuje się w rogu ekranu. Gra się nie zatrzymuje.",
    ),
    Setting {
        value: |s| match (&s.ra, s.ra_queue) {
            (None, _) => String::new(),
            (Some(_), 0) => tr("Wszystko wysłane").into(),
            (Some(_), n) => czeka(n),
        },
        ..setting(
            "ra.queue",
            "Zaległe odblokowania",
            Kind::Info,
            "W trybie zwykłym gra nie potrzebuje sieci: odblokowania czekają i wysyłają się po wyjściu z gry, razem z zapisami.",
        )
    },
];

/// The shaders for a game's picture (Settings › Obraz › Wygląd obrazu,
/// SOLHOST_SHADER), and what the in-game menu's row says under each.
/// Skalowanie: the whole height, as many whole times as fit, or 2 to 6
/// times; as the game host takes them (SOLHOST_SCALE).
pub static SCALINGS: [(&str, &str); 7] = [
    ("pixel", "Auto"),
    ("whole", "Równe piksele"),
    ("2x", "2×"),
    ("3x", "3×"),
    ("4x", "4×"),
    ("5x", "5×"),
    ("6x", "6×"),
];
const SCALING_HELP: &str = "Auto: cała wysokość ekranu, piksele ostre, a ich styki wygładzone na jeden piksel ekranu. Równe piksele: największa całkowita wielokrotność, która się mieści, każdy piksel tej samej wielkości, w ramce. 2×–6×: mniejszy obraz w ramce; jeśli się nie zmieści, największy, jaki się mieści.";

/// Proporcje: the console's pixels as its TV showed them, square, stretched
/// to the screen's width, or a panorama; as the game host takes them
/// (SOLHOST_ASPECT).
pub static ASPECTS: [(&str, &str); 4] = [
    ("console", "Jak na konsoli"),
    ("square", "Kwadratowe piksele"),
    ("stretch", "Rozciągnięte"),
    ("panorama", "Panorama"),
];
const ASPECT_HELP: &str = "Jak na konsoli: kształt z telewizora tamtych lat. Kwadratowe piksele: NES i SNES nieco węższe, każdy piksel równy. Rozciągnięte: na całą szerokość ekranu, wszystko szersze. Panorama: też na całą szerokość, ale środek zostaje jak na konsoli, rozciągają się tylko boki.";

/// Tło: black around the picture, or the game itself blurred and dimmed; as
/// the game host takes them (SOLHOST_BACKGROUND).
pub static BACKGROUNDS: [(&str, &str); 2] = [("black", "Czarne"), ("blur", "Rozmyte z gry")];
const BACKGROUND_HELP: &str = "Czarne: wokół obrazu czarne pasy. Rozmyte z gry: pasy wypełnia rozmyty, przyciemniony obraz gry, a ich kolory płynnie idą za tym, co dzieje się na ekranie.";

pub static SHADERS: [(&str, &str); 4] = [
    ("clean", "Czyste piksele"),
    ("upscale", "Gładkie krawędzie"),
    ("crt", "Kineskop CRT"),
    ("lcd", "Matryca LCD"),
];
pub static SHADER_LINES: [&str; 4] = [
    "Czyste piksele · obraz prosto z konsoli",
    "Gładkie krawędzie · wygładzone ukośne linie",
    "Kineskop CRT · linie i luminofor telewizora",
    "Matryca LCD · siatka pikseli przenośnej konsoli",
];

/// Przyspieszenie in the game's menu: the game at its console's speed, or up to two or four times
/// as fast, or as fast as the machine runs it; as the game host takes them (pace::Speed), with the
/// badge it shows over the game while fast, and the menu's line under each: off, how to run fast
/// only while held (Input::fast_forward; SPEED_HELD_HANDHELD on a handheld).
pub static SPEEDS: [(&str, &str); 4] = [("1", ""), ("2", "2×"), ("4", "4×"), ("max", "Bez limitu")];
pub static SPEED_HELD_HANDHELD: &str = "Wyłączone · Menu + R1 przyspiesza, póki trzymasz";
pub static SPEED_LINES: [&str; 4] = [
    "Wyłączone · Xbox + RB przyspiesza, póki trzymasz",
    "2× · gra dwa razy szybciej",
    "4× · gra cztery razy szybciej",
    "Bez limitu · tak szybko, jak pozwoli konsola",
];

/// Licznik wydajności, in Obraz (Ekran i dźwięk on a handheld) and in the game's menu.
const PERF_HELP: &str = "W lewym górnym rogu gry: klatki na sekundę, prędkość względem konsoli (100 % to jej własne tempo) i czas emulacji jednej klatki. Przełączysz go też w menu gry.";

/// The rows of Podkręcanie (Oc; screens::overclock), on a board that offers an overclock: the
/// clock, and what it asks of the board, each in the accent when it is short of it.
static OC_ROWS: [Setting; 3] = [
    Setting {
        value: |s| {
            let oc = &s.oc;
            let mhz = if oc.mhz > 0 { oc.mhz } else { OWN_MHZ };
            let state = match () {
                _ if oc.trial() => tr("Na próbę"),
                _ if oc.on() => tr("Podkręcony"),
                _ if oc.not_taken() => tr("Nie działa"),
                _ => tr("Fabrycznie"),
            };
            format!("{state} · {}", ghz(mhz))
        },
        warn: |s| s.oc.on() || s.oc.not_taken(),
        on_a: OnA::Overclock,
        ..setting(
            "oc.cpu",
            "Procesor",
            Kind::Action,
            "Podkręcony procesor przyspiesza gry, którym brakuje mocy, nawet o 30 %. Grzeje się wtedy mocniej, więc \
             potrzebuje radiatora, najlepiej z wentylatorem. Zanim zostanie, konsola sprawdza go przez minutę na próbę.",
        )
    },
    Setting {
        value: |s| s.oc.temp.map_or_else(String::new, |t| format!("{} °C", t.round())),
        warn: |s| s.oc.temp.is_some_and(|t| t >= OC_WARM),
        ..setting(
            "oc.temp",
            "Temperatura",
            Kind::Info,
            "Przy 85 °C procesor sam zwalnia i podkręcenie przestaje działać. Bez radiatora podkręcony procesor \
             szybko dochodzi do tej granicy.",
        )
    },
    Setting {
        value: |s| match (s.oc.low_power, s.oc.mv) {
            (true, _) => tr("Za słabe").into(),
            (false, Some(mv)) => trf("W porządku · {0} V", &[&format!("{:.2}", mv as f32 / 1000.0).replace('.', ",")]),
            (false, None) => String::new(),
        },
        warn: |s| s.oc.low_power,
        ..setting(
            "oc.power",
            "Zasilanie",
            Kind::Info,
            "Napięcie procesora i to, czy zasilacz nadąża. Gdy napięcie spada, procesor zwalnia, a podkręcony może \
             się zawiesić. Podkręcony potrzebuje zasilacza 5 V co najmniej 2,5 A i krótkiego kabla.",
        )
    },
];

/// The settings: nine categories, each a page of real controls (Podkręcanie only on a board that
/// offers an overclock).
/// How many profiles Settings › Profile lists, a row each (Dodaj profil is not offered past them).
pub const PROFILES_MAX: usize = 8;

/// The row of the nth profile: its name is its label (screens::settings), "Aktywny" its value while it is
/// the current one; A switches to it.
macro_rules! profile_row {
    ($id:literal, $n:literal) => {
        Setting {
            value: |s| match s.profiles.get($n) {
                Some(p) if p.id == s.user => tr("Aktywny").into(),
                _ => String::new(),
            },
            on_a: OnA::Profile($n),
            ..setting($id, "Profil", Kind::Action, "")
        }
    };
}

/// The rows of Profile, the same on every machine. Some do not show (screens::settings::shown_opt), and A
/// on them does nothing: the rows of profiles there are not, Dodaj profil once as many as fit are, Ten pad
/// wybiera ten profil when the press was not a pad's, and Usuń profil while there is only one.
const PROFILE_ROWS: [Setting; PROFILES_MAX + 4] = [
    profile_row!("user.1", 0),
    profile_row!("user.2", 1),
    profile_row!("user.3", 2),
    profile_row!("user.4", 3),
    profile_row!("user.5", 4),
    profile_row!("user.6", 5),
    profile_row!("user.7", 6),
    profile_row!("user.8", 7),
    Setting { on_a: OnA::ProfileAdd, ..setting("user.add", "Dodaj profil", Kind::Action, "") },
    Setting { on_a: OnA::ProfileRename, ..setting("user.rename", "Zmień nazwę", Kind::Action, "") },
    Setting {
        value: |s| {
            let bound = s.pressed_by.as_deref().is_some_and(|pad| crate::screens::pad_bound(s, pad));
            tr(if bound { "Tak" } else { "Nie" }).into()
        },
        on_a: OnA::ProfilePad,
        ..setting(
            "user.pad",
            "Ten pad wybiera ten profil",
            Kind::Action,
            "Konsola włączona tym padem otwiera ten profil.",
        )
    },
    Setting { danger: true, on_a: OnA::ProfileDelete, ..setting("user.delete", "Usuń profil", Kind::Action, "") },
];

/// Profile: one person's data on the console (docs/ui.md). Shown where the card has profiles.
const PROFILES: Category = Category {
    name: "Profile",
    icon: "user",
    desc: "Zapisy, ulubione i dziennik każdej osoby osobno.",
    opts: &PROFILE_ROWS,
};

pub static SETTINGS: [Category; 10] = [
    Category {
        name: "Obraz",
        icon: "frame",
        desc: "Jak gra wypełnia ekran i jak wygląda na tym telewizorze.",
        opts: &[
            setting("video.scaling", "Skalowanie", Kind::Choice(&SCALINGS, 0), SCALING_HELP),
            setting("video.aspect", "Proporcje", Kind::Choice(&ASPECTS, 0), ASPECT_HELP),
            setting("video.background", "Tło", Kind::Choice(&BACKGROUNDS, 0), BACKGROUND_HELP),
            setting(
                "video.shader",
                "Wygląd obrazu",
                Kind::Choice(&SHADERS, 0),
                "Czyste piksele: obraz prosto z konsoli. Gładkie krawędzie: wygładza ukośne linie bez rozmywania pikseli. Kineskop CRT: linie i luminofor dawnego telewizora. Matryca LCD: siatka pikseli z przenośnej konsoli.",
            ),
            Setting {
                value: |s| trf("obraz {0} %", &[&fmt(s.cal)]),
                on_a: OnA::Go(Screen::EdgesFit),
                ..setting(
                    "video.edges",
                    "Krawędzie ekranu",
                    Kind::Action,
                    "Zmniejsz obraz, jeśli telewizor ucina brzegi. Lepiej najpierw włączyć w telewizorze tryb „Just Scan” albo „1:1”.",
                )
            },
            setting(
                "video.resolution",
                "Rozdzielczość",
                Kind::Choice(&[("1080p", "1080p"), ("720p", "720p")], 0),
                "Zmiana to 1–3 s czarnego ekranu, dlatego tylko tutaj. 720p, gdy telewizor ma taki panel.",
            ),
            setting(
                "video.pal",
                "Gry PAL (50 Hz)",
                Kind::Choice(&[("auto", "Automatycznie"), ("60hz", "Zawsze 60 Hz")], 0),
                "Europejskie wersje gier działają w 50 Hz, tak jak na oryginalnej konsoli.",
            ),
            setting("video.perf", "Licznik wydajności", Kind::Toggle(false), PERF_HELP),
        ],
    },
    Category {
        name: "Pady i gracze",
        icon: "pad",
        desc: "Parowanie nowych padów i przypisanie graczy.",
        opts: &[
            Setting {
                on_a: OnA::Pair,
                ..setting(
                    "pad.pair",
                    "Sparuj nowy pad",
                    Kind::Action,
                    "Przytrzymaj przycisk parowania na nowym padzie. Obecny pad zostaje Graczem 1.",
                )
            },
            Setting {
                on_a: OnA::Party,
                ..setting("pad.party", "Tryb imprezy", Kind::Action, "Sparuj do czterech padów i wybierz kolejność graczy.")
            },
            Setting {
                value: |s| crate::screens::players::row(s, 0),
                warn: |s| crate::screens::players::warn(s, 0),
                ..setting(
                    "pad.player-1",
                    "Gracz 1",
                    Kind::Info,
                    "Kolejne pady dostają kolejne numery w chwili połączenia.",
                )
            },
            Setting {
                value: |s| crate::screens::players::row(s, 1),
                warn: |s| crate::screens::players::warn(s, 1),
                ..setting("pad.player-2", "Gracz 2", Kind::Info, "Kolejne pady dostają kolejne numery w chwili połączenia.")
            },
            Setting {
                value: |s| crate::screens::players::row(s, 2),
                warn: |s| crate::screens::players::warn(s, 2),
                ..setting("pad.player-3", "Gracz 3", Kind::Info, "Kolejne pady dostają kolejne numery w chwili połączenia.")
            },
            Setting {
                value: |s| crate::screens::players::row(s, 3),
                warn: |s| crate::screens::players::warn(s, 3),
                ..setting("pad.player-4", "Gracz 4", Kind::Info, "Kolejne pady dostają kolejne numery w chwili połączenia.")
            },
            Setting {
                on_a: OnA::Players,
                ..setting(
                    "pad.seat",
                    "Ustaw graczy",
                    Kind::Action,
                    "Każdy po kolei naciska A na swoim padzie: pierwszy będzie Graczem 1, drugi Graczem 2. Numery \
                     zostają też po ponownym włączeniu konsoli.",
                )
            },
            Setting {
                value: |s| plural(s.pads, "pad", "pady", "padów"),
                ..setting(
                    "pad.connected",
                    "Pady połączone",
                    Kind::Info,
                    "Każdy gracz ma własny pad. Na PlayStation i Saturnie zagrają dwie osoby, a na NES, SNES, \
                     N64, GameCube, Dreamcast, PC Engine i PICO-8 do czterech, jeśli gra na to pozwala.",
                )
            },
            setting(
                "pad.rumble",
                "Wibracje",
                Kind::Toggle(true),
                "Gry, które ich używają, wibrują padem. Potwierdzenie parowania wibruje zawsze.",
            ),
            setting(
                "pad.buttons",
                "Przyciski w grach",
                Kind::Choice(&[("console", "Jak na konsoli"), ("xbox", "Jak na padzie Xbox")], 0),
                "Opcja „Jak na konsoli” odwzorowuje układ oryginalnego pada. A jest po prawej na SNES i na \
                 dole na GameCube. Opcja „Jak na padzie Xbox” przypisuje A do A i B do B.",
            ),
        ],
    },
    PROFILES,
    Category {
        name: "Telewizor",
        icon: "tv",
        desc: "Sterowanie telewizorem przez HDMI-CEC.",
        opts: &[
            Setting {
                cec: true,
                ..setting(
                    "tv.wake",
                    "Włączaj telewizor z konsolą",
                    Kind::Toggle(true),
                    "Gdy pad budzi konsolę, telewizor włącza się sam.",
                )
            },
            Setting {
                cec: true,
                ..setting(
                    "tv.sleep",
                    "Usypiaj telewizor z konsolą",
                    Kind::Toggle(true),
                    "Uśpienie konsoli usypia też telewizor.",
                )
            },
            Setting {
                cec: true,
                ..setting(
                    "tv.input",
                    "Przełączaj wejście HDMI",
                    Kind::Toggle(true),
                    "Telewizor przełącza się na konsolę, nawet gdy oglądasz coś innego.",
                )
            },
        ],
    },
    Category {
        name: "Gry",
        icon: "cards",
        desc: "Dodawanie gier kablem USB albo przez kartę SD i miejsce na karcie.",
        opts: &GAME_ROWS,
    },
    Category {
        name: "Sieć i aktualizacje",
        icon: "wifiOff",
        desc: "Wi-Fi zakłóca łączność z padem, więc jest wyłączone i włącza się tylko na czas pobierania.",
        opts: &NET_ROWS,
    },
    Category {
        name: "Zapisy i chmura",
        icon: "save",
        desc: "Quick Resume, zapisy stanów i ich kopia poza kartą.",
        opts: &SAVE_ROWS,
    },
    Category {
        name: "RetroAchievements",
        icon: "trophy",
        desc: "Osiągnięcia z retroachievements.org: odblokowujesz je grając, a punkty trafiają na konto.",
        opts: &RA_ROWS,
    },
    Category {
        name: "Podkręcanie",
        icon: "bolt",
        desc: "Szybszy procesor dla cięższych gier. Grzeje się mocniej i potrzebuje dobrego zasilania, dlatego \
               konsola najpierw sprawdza go na próbę.",
        opts: &OC_ROWS,
    },
    Category {
        name: "System",
        icon: "gear",
        desc: "Język, usypianie i informacje o konsoli.",
        opts: &[
            setting("system.lang", "Język", Kind::Choice(&[("pl", "Polski"), ("en", "English")], 0), ""),
            Setting {
                value: |_| format_date_time(),
                on_a: OnA::TimeSync,
                ..setting(
                    "system.time",
                    "Data i czas",
                    Kind::Action,
                    "Zegar systemowy dla zapisów gier, statystyk czasu i emulatorów z RTC. Naciśnij A, aby zsynchronizować przez Wi-Fi.",
                )
            },
            setting(
                "system.sleep",
                "Usypiaj po bezczynności",
                Kind::Choice(&[("15m", "15 min"), ("30m", "30 min"), ("1h", "1 h"), ("never", "Nigdy")], 1),
                "Gra czeka w pamięci, pad budzi konsolę.",
            ),
            Setting { on_a: OnA::Ask(Modal::SysRestart), ..setting("system.restart", "Uruchom ponownie", Kind::Action, "") },
            Setting {
                danger: true,
                on_a: OnA::Ask(Modal::SysOff),
                ..setting(
                    "system.off",
                    "Wyłącz całkowicie",
                    Kind::Action,
                    "Pad jej nie obudzi, trzeba będzie odłączyć zasilanie. Na co dzień przytrzymaj przycisk Xbox: konsola zaśnie.",
                )
            },
            // The games' names and facts come from libretro-database, whose licence asks for this line.
            Setting {
                value: |_| "libretro-database".into(),
                ..setting(
                    "system.gamedb",
                    "Dane o grach",
                    Kind::Info,
                    "Dane gier: libretro-database (CC BY-SA 4.0), GameTDB, LaunchBox i Wikidata (CC0). Okładki: libretro-thumbnails.",
                )
            },
        ],
    },
];

/// The handheld's screen brightness (Hardware::set_brightness's levels), its volume in fives
/// (Hardware::set_volume's 0 to 20), and its stick lights' brightness.
static BRIGHTNESS: [(&str, &str); 10] = [
    ("10", "10 %"),
    ("20", "20 %"),
    ("30", "30 %"),
    ("40", "40 %"),
    ("50", "50 %"),
    ("60", "60 %"),
    ("70", "70 %"),
    ("80", "80 %"),
    ("90", "90 %"),
    ("100", "100 %"),
];
static VOLUME: [(&str, &str); 21] = [
    ("0", "Wyciszone"),
    ("5", "5 %"),
    ("10", "10 %"),
    ("15", "15 %"),
    ("20", "20 %"),
    ("25", "25 %"),
    ("30", "30 %"),
    ("35", "35 %"),
    ("40", "40 %"),
    ("45", "45 %"),
    ("50", "50 %"),
    ("55", "55 %"),
    ("60", "60 %"),
    ("65", "65 %"),
    ("70", "70 %"),
    ("75", "75 %"),
    ("80", "80 %"),
    ("85", "85 %"),
    ("90", "90 %"),
    ("95", "95 %"),
    ("100", "100 %"),
];
static LIGHT: [(&str, &str); 4] = [("25", "25 %"), ("50", "50 %"), ("75", "75 %"), ("100", "100 %")];

/// The settings of a handheld, the TrimUI Smart Pro (docs/ui.md): its own screen, sound and stick
/// lights, its built-in pad as Player 1, its battery and power button; none of the TV's. Rows the TV
/// has too keep its ids and choices, so the game host and the card's settings file read them the same.
pub static HANDHELD: [Category; 9] = [
    Category {
        name: "Ekran i dźwięk",
        icon: "sun",
        desc: "Jasność ekranu, głośność i to, jak gra wypełnia ekran.",
        opts: &[
            setting(
                "video.brightness",
                "Jasność",
                Kind::Choice(&BRIGHTNESS, 5),
                "Szybciej: przytrzymaj Menu i naciśnij przycisk głośności.",
            ),
            setting(
                "sound.volume",
                "Głośność",
                Kind::Choice(&VOLUME, 8),
                "Przyciski głośności na górnej krawędzi zmieniają ją wszędzie, też w grze.",
            ),
            setting(
                "sound.headphones",
                "Słuchawki",
                Kind::Choice(&VOLUME, 6),
                "Głośność w słuchawkach, osobna od głośników. Gdy są podłączone, zmieniają ją przyciski głośności.",
            ),
            setting(
                "screen.dim",
                "Przygaszaj ekran",
                Kind::Choice(&[("30s", "Po 30 s"), ("1m", "Po minucie"), ("5m", "Po 5 min"), ("never", "Nigdy")], 1),
                "Gdy nic nie naciskasz w menu, ekran ciemnieje, żeby oszczędzać baterię. Pierwszy przycisk tylko go rozjaśnia.",
            ),
            setting("video.scaling", "Skalowanie", Kind::Choice(&SCALINGS, 0), SCALING_HELP),
            setting("video.aspect", "Proporcje", Kind::Choice(&ASPECTS, 0), ASPECT_HELP),
            setting("video.background", "Tło", Kind::Choice(&BACKGROUNDS, 0), BACKGROUND_HELP),
            setting(
                "video.shader",
                "Wygląd obrazu",
                Kind::Choice(&SHADERS, 0),
                "Czyste piksele: obraz prosto z konsoli. Gładkie krawędzie: wygładza ukośne linie bez rozmywania pikseli. Kineskop CRT: linie i luminofor dawnego telewizora. Matryca LCD: siatka pikseli z przenośnej konsoli.",
            ),
            setting(
                "video.pal",
                "Gry PAL (50 Hz)",
                Kind::Choice(&[("auto", "Automatycznie"), ("60hz", "Zawsze 60 Hz")], 0),
                "Europejskie wersje gier działają w 50 Hz, tak jak na oryginalnej konsoli.",
            ),
            setting("video.perf", "Licznik wydajności", Kind::Toggle(false), PERF_HELP),
        ],
    },
    Category {
        name: "Światło",
        icon: "bulb",
        desc: "Pierścienie wokół gałek.",
        opts: &[
            setting(
                "lights.color",
                "Kolor",
                Kind::Choice(
                    &[("console", "Kolor konsoli"), ("sol", "Pomarańczowy"), ("white", "Biały"), ("off", "Wyłączone")],
                    0,
                ),
                "Kolor konsoli: w menu tej, którą wybierasz, w grze tej, w którą grasz.",
            ),
            setting("lights.brightness", "Jasność światła", Kind::Choice(&LIGHT, 1), ""),
            setting(
                "lights.battery",
                "Słaba bateria",
                Kind::Toggle(true),
                "Poniżej 15 % pierścienie pulsują na pomarańczowo, nawet gdy światło jest wyłączone.",
            ),
        ],
    },
    Category {
        name: "Pady i gracze",
        icon: "pad",
        desc: "Wbudowane przyciski to Gracz 1. Pady Bluetooth dołączają jako kolejni gracze.",
        opts: &[
            Setting {
                on_a: OnA::Pair,
                ..setting(
                    "pad.pair",
                    "Sparuj pad",
                    Kind::Action,
                    "Pad Bluetooth dla kolejnego gracza: przytrzymaj na nim przycisk parowania.",
                )
            },
            Setting {
                value: |s| crate::screens::players::row(s, 0),
                warn: |s| crate::screens::players::warn(s, 0),
                ..setting("pad.player-1", "Gracz 1", Kind::Info, "Pady dostają kolejne numery w chwili połączenia.")
            },
            Setting {
                value: |s| crate::screens::players::row(s, 1),
                warn: |s| crate::screens::players::warn(s, 1),
                ..setting("pad.player-2", "Gracz 2", Kind::Info, "Pady dostają kolejne numery w chwili połączenia.")
            },
            Setting {
                value: |s| crate::screens::players::row(s, 2),
                warn: |s| crate::screens::players::warn(s, 2),
                ..setting("pad.player-3", "Gracz 3", Kind::Info, "Pady dostają kolejne numery w chwili połączenia.")
            },
            Setting {
                value: |s| crate::screens::players::row(s, 3),
                warn: |s| crate::screens::players::warn(s, 3),
                ..setting("pad.player-4", "Gracz 4", Kind::Info, "Pady dostają kolejne numery w chwili połączenia.")
            },
            Setting {
                on_a: OnA::Players,
                ..setting(
                    "pad.seat",
                    "Ustaw graczy",
                    Kind::Action,
                    "Każdy po kolei naciska A: pierwszy będzie Graczem 1. Konsolę może wtedy dostać inny gracz.",
                )
            },
            setting(
                "pad.rumble",
                "Wibracje",
                Kind::Toggle(true),
                "Gry, które ich używają, wibrują konsolą i padami.",
            ),
            setting(
                "pad.buttons",
                "Przyciski w grach",
                Kind::Choice(&[("console", "Jak na konsoli"), ("xbox", "Według liter")], 0),
                "Dla układu konsoli liczy się położenie przycisku. A jest po prawej na SNES i na dole na \
                 GameCube. Opcja „Według liter” przypisuje A do A i B do B.",
            ),
        ],
    },
    PROFILES,
    Category { name: "Gry", icon: "cards", desc: "Dodawanie gier kablem USB albo przez kartę SD i miejsce na karcie.", opts: &GAME_ROWS },
    Category {
        name: "Sieć i aktualizacje",
        // Its Wi-Fi joined while a network is saved, as the console's; its own buttons on no radio.
        icon: "wifi",
        desc: "Sieć domowa dla WebUI, okładek, chmury i aktualizacji.",
        opts: &NET_ROWS,
    },
    Category { name: "Zapisy i chmura", icon: "save", desc: "Quick Resume, zapisy stanów i ich kopia poza kartą.", opts: &SAVE_ROWS },
    Category {
        name: "RetroAchievements",
        icon: "trophy",
        desc: "Osiągnięcia z retroachievements.org: odblokowujesz je grając, a punkty trafiają na konto.",
        opts: &RA_ROWS,
    },
    Category {
        name: "System",
        icon: "gear",
        desc: "Język, bateria, usypianie i zasilanie.",
        opts: &[
            setting("system.lang", "Język", Kind::Choice(&[("pl", "Polski"), ("en", "English")], 0), ""),
            Setting {
                value: |_| format_date_time(),
                on_a: OnA::TimeSync,
                ..setting(
                    "system.time",
                    "Data i czas",
                    Kind::Action,
                    "Zegar systemowy dla zapisów gier, statystyk czasu i emulatorów z RTC. Naciśnij A, aby zsynchronizować przez Wi-Fi.",
                )
            },
            Setting {
                value: |s| match s.cell {
                    Some(b) if b.charging => trf("{0} % · ładuje się", &[&b.percent.to_string()]),
                    Some(b) => format!("{} %", b.percent),
                    None => String::new(),
                },
                warn: |s| s.cell.is_some_and(|b| b.percent <= 15 && !b.charging),
                ..setting("system.battery", "Bateria", Kind::Info, "Ładuje się kablem USB-C na dolnej krawędzi, też w czasie gry.")
            },
            setting(
                "system.sleep",
                "Usypiaj po bezczynności",
                Kind::Choice(&[("15m", "15 min"), ("30m", "30 min"), ("1h", "1 h"), ("never", "Nigdy")], 0),
                "Gra czeka w pamięci, a przycisk zasilania budzi konsolę. Krótkie naciśnięcie usypia ją od razu.",
            ),
            Setting { on_a: OnA::Ask(Modal::SysRestart), ..setting("system.restart", "Uruchom ponownie", Kind::Action, "") },
            Setting {
                on_a: OnA::Ask(Modal::SysOff),
                ..setting(
                    "system.off",
                    "Wyłącz całkowicie",
                    Kind::Action,
                    "Włączysz ją, przytrzymując przycisk zasilania. Na co dzień wystarczy krótkie naciśnięcie: konsola zaśnie, a gra poczeka.",
                )
            },
            Setting {
                value: |_| "TrimUI Smart Pro".into(),
                ..setting("system.device", "Urządzenie", Kind::Info, "")
            },
            Setting {
                value: |_| "libretro-database".into(),
                ..setting(
                    "system.gamedb",
                    "Dane o grach",
                    Kind::Info,
                    "Dane gier: libretro-database (CC BY-SA 4.0), GameTDB, LaunchBox i Wikidata (CC0). Okładki: libretro-thumbnails.",
                )
            },
        ],
    },
];

/// The settings of the machine the state is for: the TV's, or the handheld's.
pub fn settings(s: &State) -> &'static [Category] {
    if s.handheld { &HANDHELD } else { &SETTINGS }
}

/// Each setting's first value, as a list of categories has them.
pub fn defaults(cats: &[Category]) -> Vec<Vec<usize>> {
    let first = |o: &Setting| match o.kind {
        Kind::Choice(_, i) => i,
        Kind::Toggle(on) => usize::from(on),
        _ => 0,
    };
    cats.iter().map(|c| c.opts.iter().map(first).collect()).collect()
}

/// A game's box art: the mockup's, by its name in the assets, or one sold
/// covers fetched to the card, by its whole path (games.rs).
pub fn boxart(img: &str) -> String {
    if img.starts_with('/') { img.to_owned() } else { format!("boxart/{img}.webp") }
}

/// Bytes as the card's space is told: whole gigabytes from 10 on, else one
/// decimal ("7,5 GB"), megabytes under one.
pub fn gb(bytes: u64) -> String {
    let g = bytes as f64 / 1e9;
    match g {
        10.0.. => format!("{} GB", g.round()),
        1.0.. => format!("{} GB", fmt(g as f32)),
        _ => format!("{} MB", (bytes as f64 / 1e6).round()),
    }
}

/// A number as Polish writes it, to one decimal: 97,5.
pub fn fmt(v: f32) -> String {
    let rounded = (v * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 { format!("{rounded}") } else { format!("{rounded:.1}").replace('.', ",") }
}

/// The screens, by the mockup's names for them (SCREENS in makieta.js):
/// the first run, then the sections under LB and RB.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Screen {
    Boot,
    Pair,
    PairConnecting,
    PairDone,
    Lang,
    /// "screen": are all four corners on the TV?
    Edges,
    /// "screen-cal": shrinking the picture until they are.
    EdgesFit,
    Sleep,
    Games,
    GamesUsbWait,
    GamesUsb,
    GamesSd,
    GamesSdOff,
    Off,
    /// Powering off from Settings, after asking.
    PowerOff,
    /// Asleep: the screen dark until the pad's Xbox button wakes it.
    Asleep,
    /// Counting the games found, after the disk or the card is back.
    GamesScan,
    GamesDone,
    /// No pad came after a cold start.
    PairLost,
    /// A game's page: about it, its saves, its achievements.
    Game,
    /// A game loading: its art, its title, a bar.
    Launch,
    Home,
    Library,
    Settings,
    /// Choosing a network and typing its password with the pad.
    Wifi,
    /// The console's web panel ("webpanel"): its address, a QR and a code.
    Webpanel,
    /// Linking the saves' own cloud on Cloudflare, its address and token
    /// typed on a phone through the web panel.
    CloudLink,
    /// Logging in to RetroAchievements, on a phone.
    RaLogin,
    /// A game running: on the console the game host shows it; the mockup
    /// shows its frame, standing still.
    Play,
    /// The menu under the Xbox button in a game, over its still frame.
    InGame,
    /// Which game of the console's tables a file is, chosen with the pad.
    Match,
    /// Typing a profile's name with the pad (Settings › Profile).
    ProfileName,
}

impl Screen {
    pub const NAMES: [(Screen, &'static str); 32] = [
        (Screen::Boot, "boot"),
        (Screen::Pair, "pair"),
        (Screen::PairConnecting, "pair-connecting"),
        (Screen::PairDone, "pair-done"),
        (Screen::Lang, "lang"),
        (Screen::Edges, "screen"),
        (Screen::EdgesFit, "screen-cal"),
        (Screen::Sleep, "sleep"),
        (Screen::Games, "games"),
        (Screen::GamesUsbWait, "games-usb-wait"),
        (Screen::GamesUsb, "games-usb"),
        (Screen::GamesSd, "games-sd"),
        (Screen::GamesSdOff, "games-sd-off"),
        (Screen::Off, "off"),
        (Screen::PowerOff, "power-off"),
        (Screen::Asleep, "asleep"),
        (Screen::Match, "match"),
        (Screen::GamesScan, "games-scan"),
        (Screen::GamesDone, "games-done"),
        (Screen::PairLost, "pair-lost"),
        (Screen::Game, "game"),
        (Screen::Launch, "launch"),
        (Screen::Home, "home"),
        (Screen::Library, "library"),
        (Screen::Settings, "settings"),
        (Screen::Wifi, "wifi"),
        (Screen::Webpanel, "webpanel"),
        (Screen::CloudLink, "cloud-link"),
        (Screen::RaLogin, "ra-login"),
        (Screen::Play, "play"),
        (Screen::InGame, "ingame"),
        (Screen::ProfileName, "profile-name"),
    ];

    pub fn named(name: &str) -> Option<Screen> {
        Self::NAMES.iter().find(|(_, n)| *n == name).map(|(s, _)| *s)
    }
}

/// The copy of the screens before a language is chosen: Polish, or English
/// when the TV did not report its language (PAIR in makieta.js).
pub struct PairCopy {
    pub title: &'static str,
    pub lead: &'static str,
    pub steps: [&'static str; 3],
    pub seeking: &'static str,
    pub err: &'static str,
    pub foot: &'static str,
    pub more_title: &'static str,
    pub more: [&'static str; 3],
    pub dim: [&'static str; 2],
    pub connecting: &'static str,
}

pub static PAIR: [PairCopy; 2] = [
    PairCopy {
        title: "Połącz pad",
        lead: "Wybierz instrukcję dla swojego pada. Konsola już go szuka.",
        steps: [
            "Xbox · Włącz pad i przytrzymaj przycisk parowania przez 3 sekundy.",
            "PS4 · Na wyłączonym padzie przytrzymaj SHARE i PS, aż pasek zamiga.",
            "PS5 · Na wyłączonym padzie przytrzymaj Create i PS, aż pasek zamiga.",
        ],
        seeking: "Szukam pada",
        err: "Nie udało się połączyć. Włącz ponownie tryb parowania.",
        foot: "Znany pad włącz przyciskiem Xbox lub PS. Przy parowaniu nowego odłącz kabel USB.",
        more_title: "Wciąż nic?",
        more: [
            "Wymień baterie albo podłącz pad do ładowania. Przy słabej baterii pad nie paruje.",
            "Podejdź bliżej konsoli.",
            "Odłącz kabel USB, zanim zaczniesz parowanie Bluetooth.",
        ],
        dim: ["Połącz pad: przytrzymaj przycisk parowania.", "Ekran przygaszony, żeby chronić telewizor."],
        connecting: "Łączę z padem",
    },
    PairCopy {
        title: "Connect a controller",
        lead: "Follow the instructions for your pad. The console is already searching.",
        steps: [
            "Xbox · Turn on the pad and hold the pair button for 3 seconds.",
            "PS4 · With the pad off, hold SHARE and PS until the light bar flashes.",
            "PS5 · With the pad off, hold Create and PS until the light bar flashes.",
        ],
        seeking: "Looking for a controller",
        err: "Connection failed. Put the pad back in pairing mode.",
        foot: "Press Xbox or PS on a known pad. Unplug the USB cable before pairing a new pad.",
        more_title: "Still nothing?",
        more: [
            "Replace the batteries or plug the controller in to charge. It won’t pair on a weak battery.",
            "Move closer to the console.",
            "Unplug the USB cable before pairing over Bluetooth.",
        ],
        dim: ["Connect a controller: hold the pair button.", "Screen dimmed to protect the TV."],
        connecting: "Connecting",
    },
];

/// The pad's first screen (DONE in makieta.js), and the names of the
/// buttons that are not A, by the mockup's names for them.
pub struct DoneCopy {
    pub title: &'static str,
    pub lead: &'static str,
    pub press: &'static str,
    pub wrong: (&'static str, &'static str),
    pub names: [(&'static str, &'static str); 11],
}

pub static DONE: [DoneCopy; 2] = [
    DoneCopy {
        title: "Pad połączony",
        lead: "Krótka wibracja to potwierdzenie. Ten pad to Gracz 1.",
        press: "Naciśnij A, aby przejść dalej",
        wrong: ("To był ", ". A to przycisk z zieloną literą, na dole po prawej stronie pada."),
        names: [
            ("b", "B"),
            ("x", "X"),
            ("y", "Y"),
            ("lb", "LB"),
            ("rb", "RB"),
            ("lt", "LT"),
            ("rt", "RT"),
            ("view", "View"),
            ("menu", "Menu"),
            ("guide", "przycisk Xbox"),
            ("dir", "krzyżak"),
        ],
    },
    DoneCopy {
        title: "Controller connected",
        lead: "The short rumble confirms it. This controller is Player 1.",
        press: "Press A to continue",
        wrong: ("That was ", ". A is the button with the green letter, bottom right."),
        names: [
            ("b", "B"),
            ("x", "X"),
            ("y", "Y"),
            ("lb", "LB"),
            ("rb", "RB"),
            ("lt", "LT"),
            ("rt", "RT"),
            ("view", "View"),
            ("menu", "Menu"),
            ("guide", "the Xbox button"),
            ("dir", "the D-pad"),
        ],
    },
];

/// A notification (toast() in makieta.js): a glyph, or a game's box art, a
/// title and a line, in the corner the status pill is in.
#[derive(Clone, Debug)]
pub struct Toast {
    pub art: Art,
    pub title: String,
    pub sub: String,
    pub tone: Tone,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Art {
    Icon(&'static str),
    /// A game, by system and title: its box art.
    Game(&'static str, &'static str),
}

/// What a notification's glyph says: nothing special, needs attention, or
/// failed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Plain,
    Accent,
    Danger,
}

/// A notification shows this long, then closes back into the pill.
/// What the handheld's keys just changed, shown over the screen for OSD_SHOWN seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Osd {
    Volume,
    Brightness,
}

pub const OSD_SHOWN: f32 = 1.5;

pub const TOAST_SHOWN: f32 = 3.5;
pub const TOAST_CLOSING: f32 = 0.32;

/// What happens a while after an event, in the background (the mockup's
/// later() calls outside a screen's own timer).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Later {
    /// The covers are downloaded: Wi-Fi off again.
    WifiOff,
    /// The saves and unlocks are sent.
    Sent,
    /// The web panel's upload goes on by a tenth.
    Upload,
    /// The console's Wi-Fi saw no network: it looks again.
    Rescan,
    /// The console's Wi-Fi was still joining its network: it is asked again.
    Status,
    /// The mockup's box art has come.
    Covered,
    /// The mockup's search for a game has found what it finds.
    Found,
}

/// The networks in reach, and their signal from 1 to 3 bars (NETWORKS).
pub const NETWORKS: [(&str, usize); 3] = [("Dom", 3), ("Dom_5G", 3), ("Sąsiedzi", 1)];

/// A network in reach: its name, its signal from 1 to 3 bars, and whether
/// it asks for no password.
#[derive(Clone, Debug, PartialEq)]
pub struct Network {
    pub name: String,
    pub bars: usize,
    pub open: bool,
    /// The network the console keeps (sold wifi scan's `saved`): joined again without a password.
    pub saved: bool,
}

/// The mockup's networks, all with a password.
pub fn networks() -> Vec<Network> {
    NETWORKS.iter().map(|&(name, bars)| Network { name: name.into(), bars, open: false, saved: false }).collect()
}

/// What the screens ask of the console's Wi-Fi (net.rs), on a console's own
/// run: the networks in reach, joining one, whether one is joined; the
/// saves synced with the cloud (after a game, or asked for), the clock set.
#[derive(Clone, Debug, PartialEq)]
pub enum NetAsk {
    Scan,
    Join(String, Option<String>),
    /// The join that runs given up (its sold is told to stop and puts the network back); one that waits for it
    /// is not started.
    GiveUpJoin,
    Status,
    Sync { after_game: bool },
    Time,
    /// The games' box art fetched (sold covers).
    Covers,
    /// The card's games known from the console's tables (sold games): their
    /// names and facts in each folder's media/games.tsv.
    Games,
    /// Saves in conflict with the cloud's settled (sold cloud resolve): the
    /// card's kept and sent, or the cloud's taken; the other stays a copy.
    Resolve { paths: Vec<String>, keep_local: bool },
    /// The tables' games for a text (sold games find).
    Find { sys: String, text: String },
    /// A game's file set to a game of the tables, to none of them ("-"), or
    /// back to what they find (None: sold games forget).
    Choose { sys: String, stem: String, name: Option<String> },
    /// The TV over HDMI-CEC (sold cec).
    Cec(Cec),
    /// The pads' charge (sold pad battery).
    Battery,
    /// Logging in to RetroAchievements (sold ra login, the password on its input).
    RaLogin { user: String, pass: String },
    /// The unlocks the game host queued sent to RetroAchievements (sold ra send).
    RaSend,
    /// Who is logged in and how many unlocks wait (sold ra status).
    RaStatus,
    /// The sets of the card's games and the player's unlocks in them kept for the game host (sold ra
    /// fetch).
    RaFetch,
    /// A game's set as sold keeps it, for its page (sold ra set).
    RaSet { sys: &'static str, title: &'static str, file: std::path::PathBuf },
    /// The account forgotten (sold ra logout).
    RaLogout,
}

impl NetAsk {
    /// Whether it is for the person at the console (their saves, their RetroAchievements account) rather
    /// than for the console: what a switch to another profile does not carry over.
    pub fn personal(&self) -> bool {
        matches!(
            self,
            NetAsk::Sync { .. }
                | NetAsk::Resolve { .. }
                | NetAsk::RaLogin { .. }
                | NetAsk::RaSend
                | NetAsk::RaStatus
                | NetAsk::RaFetch
                | NetAsk::RaSet { .. }
                | NetAsk::RaLogout
        )
    }
}

/// What the TV is asked over HDMI-CEC: whether it answers; to turn on, and
/// show the console when the input is to be switched; to sleep.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Cec {
    Status,
    Wake { input: bool },
    Standby,
}

/// The on-screen keyboard's state (screens/keyboard.rs, which holds its keys): the key in focus
/// (row, column), Shift for the next character, Caps Lock, the cursor (a character's index in the
/// text; past its end, as usize::MAX, at the end), a password shown in full, and whether the
/// character just typed is to be seen in a password's dots.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Kb {
    pub row: usize,
    pub col: usize,
    pub shift: bool,
    pub caps: bool,
    pub cur: usize,
    pub show: bool,
    pub fresh: bool,
}

impl Default for Kb {
    /// On q, at the end of the text, nothing held, a password in dots.
    fn default() -> Kb {
        Kb { row: 1, col: 0, shift: false, caps: false, cur: usize::MAX, show: false, fresh: false }
    }
}

/// The consoles whose achievements the game host judges (its ra.rs): the others have no Osiągnięcia on the
/// console's own run, which shows only what works. The Game Boy Color since its work RAM and cartridge RAM are
/// read whole (gb::Gb::work_ram, cart_ram) where RetroAchievements places them, not as the game banked them;
/// the Nintendo 64 with its RDRAM as a little-endian host sees it (host core.rs, n64_rdram); the PlayStation
/// with its RAM and scratchpad, its disc hashed through its file system (cheevos::disc).
pub const RA_CONSOLES: [&str; 8] = ["nes", "snes", "gb", "gbc", "gba", "nds", "n64", "ps1"];

/// The RetroAchievements login with the pad: not typing (the screen's QR to the web panel), the
/// name, the password, logging in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RaTyping {
    Off,
    User,
    Pass,
    Wait,
}

/// Where the Wi-Fi screen is: the networks, a password, joining.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WifiStep {
    List,
    Pass,
    Join,
}

/// What the web panel uploads in the demo: one game each from a cartridge,
/// a handheld and a disc (PANEL_FILES): the file, its game, its console.
pub const PANEL_FILES: [(&str, &str, &str); 3] = [
    ("Chrono Trigger (USA).sfc", "Chrono Trigger", "snes"),
    ("Golden Sun (USA, Europe).gba", "Golden Sun", "gba"),
    ("Crash Bandicoot (USA).chd", "Crash Bandicoot", "ps1"),
];

/// The web panel while its screen is open: waiting for a browser, one
/// open, or files coming (S.panel). The upload's share is a double, as the
/// mockup's sum of tenths is. The console's own (sold web) also has its
/// address, the browser in, and the file coming of how many: the mockup's
/// are PANEL_FILES.
#[derive(Clone, Debug, PartialEq)]
pub struct Panel {
    pub state: PanelState,
    pub code: String,
    pub p: f64,
    pub done: usize,
    pub ip: String,
    pub client: String,
    pub file: String,
    pub total: usize,
    /// The console's own QR, once sold web gives the code: its picture and
    /// side (net::qr); the mockup's is an icon.
    pub qr: Option<(String, u32)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PanelState {
    Wait,
    Client,
    Upload,
}

impl Panel {
    pub fn new() -> Panel {
        Panel {
            state: PanelState::Wait,
            code: "4821".into(),
            p: 0.0,
            done: 0,
            ip: "192.168.1.42".into(),
            client: "Safari · iPhone".into(),
            file: String::new(),
            total: PANEL_FILES.len(),
            qr: None,
        }
    }
}

/// Bluetooth discovery in the TV's party window. A bond may precede the input device.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Party {
    Searching,
    Connecting,
    Waiting(f32),
    Retry,
    Offline,
}

/// The modals over a screen; the screen under them dims.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Modal {
    PadOff,
    /// The cloud has another save of this game, from another console.
    SaveConflict,
    /// Deleting the save in focus on the game's page.
    SaveDelete,
    /// Starting the game over, from its menu.
    IgReset,
    /// Restarting the console, or powering it off, from Settings.
    SysRestart,
    SysOff,
    /// Logging out of RetroAchievements, from Settings.
    RaOut,
    /// Deleting the current profile and all it holds, from Settings › Profile.
    ProfileDelete,
    Party(Party),
    /// Ustaw graczy: each pad presses A in turn for its number.
    Players,
    /// Settings › Obraz › Rozdzielczość: switching, asked first, and once
    /// switched, whether to keep it, back to the one before on its own after
    /// RES_KEEP seconds (a TV that shows nothing in it).
    ResChange,
    ResKeep,
    /// Starting a game over from its page, while it has a Quick Resume that
    /// leaving it would replace.
    GameFresh,
    /// Settings › Podkręcanie (screens::overclock): turning the overclock on, which starts the
    /// console on trial; the trial start's stability test; keeping what passed it; a trial that
    /// failed (Oc::fail says how); turning it off.
    OcOn,
    OcTest,
    OcKeep,
    OcFailed,
    OcOff,
}

/// Settings › Podkręcanie on a board that offers an overclock (sol-board's OC_MHZ, sol-oc; the
/// console's side in overclock.rs). offer: its clock in MHz, 0 on a board with none (the category
/// hidden). How the board runs now, read while the page or one of its modals shows: the ARM's
/// clock in MHz (0 before it is read), the SoC's temperature in °C, the core's voltage in mV, and
/// whether the supply's voltage is too low (the firmware slows the board then). kept: the clock
/// oc.txt keeps for the next starts (sol-oc status; 0 for none), None until asked. The stability
/// test of a trial start: the seconds it has left, the hottest it got, and why it, or the trial,
/// failed. cmd: what the console is to do, until the frame loop takes it (App::overclock).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Oc {
    pub offer: u32,
    pub mhz: u32,
    pub temp: Option<f32>,
    pub mv: Option<u32>,
    pub low_power: bool,
    pub kept: Option<u32>,
    pub test_left: Option<f32>,
    pub peak: f32,
    pub fail: Option<OcFail>,
    pub cmd: Option<OcCmd>,
}

/// The board's own clock, which the overclock is offered over: the Zero 2 W's, the one board that
/// offers one.
pub const OWN_MHZ: u32 = 1000;

/// How long a trial start's stability test runs, in seconds.
pub const OC_TEST: f32 = 60.0;

/// The temperature at which the firmware slows the board (temp_limit, 85 °C), and the one from which
/// the rows warn of it.
pub const OC_HOT: f32 = 85.0;
pub const OC_WARM: f32 = 75.0;

impl Oc {
    /// Running at the overclock now.
    pub fn on(&self) -> bool {
        self.offer > 0 && self.mhz >= self.offer
    }

    /// Running at it on trial: not kept in oc.txt for the next start.
    pub fn trial(&self) -> bool {
        self.on() && self.kept == Some(0)
    }

    /// Kept in oc.txt, but not running: the firmware did not take it (or a supply too weak held
    /// the clock down).
    pub fn not_taken(&self) -> bool {
        self.offer > 0 && self.mhz > 0 && !self.on() && self.kept.is_some_and(|k| k > 0)
    }
}

/// Why a trial failed: the board did not come back from the trial start (it hung or was reset),
/// or the stability test found a wrong result, a supply too weak, or the SoC as hot as the firmware
/// allows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OcFail {
    Start,
    Wrong,
    Power,
    Heat,
}

/// What Podkręcanie asks of the console: the overclock for one start on trial, kept, or off (each by
/// sol-oc), the stability test stopped, a start at the board's own clock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OcCmd {
    Try,
    Keep,
    Off,
    Stop,
    Restart,
}

/// A clock in MHz as the screens say it, in GHz: 1 GHz, 1,3 GHz; the number and the unit on one
/// line (a no-break space).
pub fn ghz(mhz: u32) -> String {
    format!("{}\u{a0}GHz", fmt(mhz as f32 / 1000.0))
}

/// Seconds a resolution just switched to waits to be kept.
pub const RES_KEEP: f32 = 15.0;

/// A player's pad: its id (the Bluetooth address) and what the kernel calls
/// it (Input::seats).
#[derive(Clone, Debug, PartialEq)]
pub struct Seat {
    pub id: String,
    pub label: String,
}

/// Matching a game by hand (S.match): the search's text, its step, the row
/// in focus, whether the game was matched by hand already, what was found.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Match {
    pub q: String,
    pub step: MatchStep,
    pub sel: usize,
    pub chosen: bool,
    pub hits: Vec<Hit>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum MatchStep {
    #[default]
    List,
    /// The search's text on the keyboard.
    Type,
    /// Looking it up in the tables.
    Seek,
}

/// A game found: the name the tables know it by, its title, year and studio.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub name: String,
    pub title: String,
    pub year: String,
    pub dev: String,
}

/// The mockup's search (matchFind), as sold games find does it: the tags in
/// brackets and accents left out, a word of 3 letters or more matching a
/// word's start; the games with the most words first, up to 20.
pub fn match_find(sys: &str, q: &str) -> Vec<Hit> {
    fn words(s: &str) -> Vec<String> {
        let mut plain = String::new();
        let mut depth = 0;
        for c in s.chars() {
            match c {
                '(' | '[' => depth += 1,
                ')' | ']' => depth = (depth - 1).max(0),
                _ if depth > 0 => {}
                c => plain.extend(c.to_lowercase()),
            }
        }
        let fold = |c: char| match c {
            'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ą' => 'a',
            'ç' | 'ć' => 'c',
            'è' | 'é' | 'ê' | 'ë' | 'ę' => 'e',
            'ì' | 'í' | 'î' | 'ï' => 'i',
            'ñ' | 'ń' => 'n',
            'ò' | 'ó' | 'ô' | 'õ' | 'ö' => 'o',
            'ù' | 'ú' | 'û' | 'ü' => 'u',
            'ś' => 's',
            'ź' | 'ż' => 'z',
            c => c,
        };
        let plain: String = plain.chars().map(fold).collect();
        plain.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).map(String::from).collect()
    }
    let want = words(q);
    let games = catalog().systems.iter().find(|(id, _)| *id == sys).map_or(&[][..], |&(_, games)| games);
    let mut scored: Vec<(usize, &crate::fixture::Game)> = games
        .iter()
        .map(|g| {
            let title = words(g.title);
            let hits = want.iter().filter(|w| title.iter().any(|x| x == *w || (w.len() >= 3 && x.starts_with(w.as_str())))).count();
            (hits, g)
        })
        .filter(|(n, _)| *n > 0)
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    let year = |y: u16| if y > 0 { y.to_string() } else { String::new() };
    scored.into_iter().take(20).map(|(_, g)| Hit { name: g.name.into(), title: g.title.into(), year: year(g.year), dev: g.dev.into() }).collect()
}

/// What the console's own run does to itself, once asked in Settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Power {
    Reboot,
    Off,
    /// Restarting with the firmware's tryboot flag: an overclock's trial start (sol-oc try).
    TryBoot,
}

/// A save of a game (SAVES in makieta.js): Quick Resume (made by leaving
/// the game), the game's own (as a cartridge battery keeps it), a state
/// saved by hand, or the copy left when two saves disagreed. at: play time
/// when saved (the board has no clock, so no dates); wait: not in the
/// cloud yet; seed: the stand-in frame's.
#[derive(Clone, Debug, PartialEq)]
pub struct Save {
    pub kind: SaveKind,
    pub at: String,
    pub seed: u8,
    pub size: &'static str,
    /// The game's own save is on a memory card (PlayStation).
    pub card: bool,
    pub wait: bool,
    pub from: String,
    /// Its frame on the card (the game host's saves), instead of a stand-in,
    /// and its file there, which deleting it deletes.
    pub frame: Option<String>,
    pub file: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SaveKind {
    Qr,
    Sram,
    State(u32),
    Copy,
}

impl Save {
    pub const fn new(kind: SaveKind) -> Save {
        Save {
            kind,
            at: String::new(),
            seed: 0,
            size: "",
            card: false,
            wait: false,
            from: String::new(),
            frame: None,
            file: None,
        }
    }

    /// How a notification or a question names it.
    pub fn name(&self) -> String {
        match self.kind {
            SaveKind::Qr => "Quick Resume".into(),
            SaveKind::Sram => tr("zapis z gry").into(),
            SaveKind::Copy => tr("kopię zapisu").into(),
            SaveKind::State(n) => trf("stan {0}", &[&n.to_string()]),
        }
    }
}

/// The saves a game starts with: on the card, for the card's games (the
/// game host's), else the mockup's.
pub fn saves_at_first(sys: &str, title: &str) -> Vec<Save> {
    if let Some(dir) = crate::games::saves_dir(sys, title) {
        return saves_on_card(sys, &dir);
    }
    let state = |n, at: &str, seed| Save { at: at.into(), seed, ..Save::new(SaveKind::State(n)) };
    let qr = |at: &str, seed| Save { at: at.into(), seed, ..Save::new(SaveKind::Qr) };
    let sram = |size, card| Save { size, card, ..Save::new(SaveKind::Sram) };
    match (sys, title) {
        ("snes", "Super Mario World") => {
            vec![qr("3 h 12 min", 3), sram("2 KB", false), Save { wait: true, ..state(2, "2 h 50 min", 11) }, state(1, "1 h 05 min", 7)]
        }
        ("nes", "Super Mario Bros. 3") => vec![qr("48 min", 5)],
        ("ps1", "Castlevania: Symphony of the Night") => vec![qr("11 h 05 min", 8), sram("1 blok", true)],
        ("gba", "Metroid Fusion") => vec![qr("2 h 40 min", 2), sram("32 KB", false)],
        ("nes", "Mega Man 2") => vec![state(1, "20 min", 4)],
        _ => Vec::new(),
    }
}

/// A game loading (S.launch): from a Quick Resume frame or new, and how long
/// it takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Launch {
    pub sys: &'static str,
    pub title: &'static str,
    pub qr: bool,
    pub seed: u8,
    pub ms: u32,
    /// A state saved by hand to go back to, rather than Quick Resume.
    pub state: Option<u32>,
}

/// The game running (S.play): its console, title, the stand-in frame's seed
/// and how long it has been played. In the game host: its frame (a file,
/// and its size) and its saves' directory.
#[derive(Clone, Debug, PartialEq)]
pub struct Playing {
    pub sys: &'static str,
    pub title: &'static str,
    pub seed: u8,
    pub at: String,
    pub frame: Option<(String, (u16, u16))>,
    pub dir: Option<std::path::PathBuf>,
}

/// What the game host gives with its menu open: the game's frame (a PPM
/// file) and its size, the game's saves' directory, the seconds played.
#[derive(Clone, Debug, PartialEq)]
pub struct GameMenu {
    pub frame: std::path::PathBuf,
    pub size: (u16, u16),
    pub dir: std::path::PathBuf,
    pub played: u64,
    /// One-based current disc and playlist length, only for multi-disc games.
    pub discs: Option<(usize, usize)>,
}

/// What the game's menu asks of the game host.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HostCmd {
    Resume,
    Save,
    Disc(usize),
    Load(u32),
    Reset,
    Shader(&'static str),
    /// Skalowanie, Proporcje and Tło, as State::picture has them.
    Picture(&'static str, &'static str, &'static str),
    /// Przyspieszenie, as SPEEDS names it.
    Speed(&'static str),
    /// Licznik wydajności on or off.
    Perf(bool),
    Quit,
}

impl HostCmd {
    /// As the host reads it, a line on its standard input.
    pub fn line(self) -> String {
        match self {
            HostCmd::Resume => "resume".into(),
            HostCmd::Save => "save".into(),
            HostCmd::Disc(n) => format!("disc\t{n}"),
            HostCmd::Load(n) => format!("load\t{n}"),
            HostCmd::Reset => "reset".into(),
            HostCmd::Shader(s) => format!("shader\t{s}"),
            HostCmd::Picture(size, aspect, background) => format!("picture\t{size}\t{aspect}\t{background}"),
            HostCmd::Speed(word) => format!("speed\t{word}"),
            HostCmd::Perf(on) => format!("perf\t{}", u8::from(on)),
            HostCmd::Quit => "quit".into(),
        }
    }
}

/// "48 min", "3 h 12 min": time played, as the saves say it.
pub fn played(secs: u64) -> String {
    let min = (secs / 60).max(1);
    if min < 60 { format!("{min} min") } else { format!("{} h {:02} min", min / 60, min % 60) }
}

/// A frame the game host keeps (a binary PPM): its size, and the seconds
/// played when it was taken (its header's "# played N").
pub fn ppm_head(path: &std::path::Path) -> Option<((u16, u16), Option<u64>)> {
    use std::io::Read;
    let mut head = [0u8; 96];
    let n = std::fs::File::open(path).ok()?.read(&mut head).ok()?;
    let text = String::from_utf8_lossy(&head[..n]);
    let mut played = None;
    let mut fields = Vec::new();
    for line in text.lines().skip(1) {
        if let Some(secs) = line.strip_prefix("# played ") {
            played = secs.trim().parse().ok();
        } else if !line.starts_with('#') {
            fields.extend(line.split_whitespace().take(2 - fields.len().min(2)));
            if fields.len() >= 2 {
                break;
            }
        }
    }
    Some(((fields.first()?.parse().ok()?, fields.get(1)?.parse().ok()?), played))
}

/// A game's saves on the card, as the game host keeps them (docs/ui.md):
/// Quick Resume, the cartridge's own save, the states, each with its frame
/// and the time played then.
pub fn saves_on_card(sys: &str, dir: &std::path::Path) -> Vec<Save> {
    let frame = |name: &str| {
        let path = dir.join(format!("{name}.ppm"));
        let (_, secs) = ppm_head(&path)?;
        Some((path.display().to_string(), played(secs?)))
    };
    let file = |name: &str| Some(dir.join(name).display().to_string());
    let mut saves = Vec::new();
    if dir.join("qr").exists() {
        let (frame, at) = frame("qr").map_or((None, String::new()), |(f, at)| (Some(f), at));
        saves.push(Save { at, frame, file: file("qr"), ..Save::new(SaveKind::Qr) });
    }
    if let Ok(meta) = std::fs::metadata(dir.join("sram")) {
        let size = crate::games::intern(&format!("{} KB", meta.len().div_ceil(1024)));
        saves.push(Save { size, card: matches!(sys, "ps2" | "dc"), file: file("sram"), ..Save::new(SaveKind::Sram) });
    }
    let mut states: Vec<u32> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|f| f.ok()?.file_name().to_str()?.strip_prefix("state-")?.parse().ok())
        .collect();
    states.sort_unstable_by(|a, b| b.cmp(a));
    for n in states {
        let (frame, at) = frame(&format!("state-{n}")).map_or((None, String::new()), |(f, at)| (Some(f), at));
        saves.push(Save { at, frame, file: file(&format!("state-{n}")), ..Save::new(SaveKind::State(n)) });
    }
    saves
}

/// The game's menu (S.ig): its row in focus, the list of states open (or
/// not) and the state in focus there.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Ig {
    pub idx: usize,
    pub discs: Option<(usize, usize)>,
    /// The highlighted number. Only A puts that disc in the drive.
    pub selected_disc: usize,
    pub load: bool,
    pub li: usize,
    /// The list of states past the newest (FEATURED_STATES) open, rather
    /// than the newest and Starsze stany.
    pub older: bool,
}

/// A game keeps every state saved; its menu shows the newest this many
/// first, the older ones behind Starsze stany (a window of OLDER_ROWS).
pub const FEATURED_STATES: usize = 4;
pub const OLDER_ROWS: usize = 6;

/// The game a page is open on (S.game): where B goes back to, its tab, and
/// the row or badge in focus.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GameView {
    pub sys: &'static str,
    pub title: &'static str,
    pub back: Screen,
    pub tab: usize,
    pub idx: usize,
}

/// A RetroAchievements achievement: name, what it asks, points.
pub type Cheevo = (&'static str, &'static str, u32);

/// Super Mario World's set, and which are unlocked. Made up for the mockup:
/// real names, descriptions and points come from the RA API, in English.
pub static RA_SMW: [(Cheevo, bool); 16] = [
    (("First Steps on Yoshi's Island", "Clear Yoshi's Island 1", 2), true),
    (("Dino Rider", "Find Yoshi", 3), true),
    (("Caped Crusader", "Get a Cape Feather", 5), true),
    (("Iggy Down", "Defeat Iggy Koopa", 5), true),
    (("Yellow Pressed", "Press the yellow switch", 5), true),
    (("Morton Down", "Defeat Morton Koopa", 10), true),
    (("Off the Beaten Path", "Find a secret exit in the Donut Plains", 10), false),
    (("Lemmy Down", "Defeat Lemmy Koopa", 10), false),
    (("Ghost Buster", "Clear the Donut Secret House", 10), false),
    (("Ludwig Down", "Defeat Ludwig von Koopa", 10), false),
    (("Lost in the Woods", "Clear the Forest of Illusion", 10), false),
    (("Roy Down", "Defeat Roy Koopa", 10), false),
    (("Wendy Down", "Defeat Wendy O. Koopa", 10), false),
    (("Larry Down", "Defeat Larry Koopa", 10), false),
    (("Star Road", "Reach the Star Road", 25), false),
    (("Special Zone", "Clear all eight Special Zone levels", 50), false),
];

/// The names any other game's set takes.
pub static RA_GENERIC: [Cheevo; 14] = [
    ("First Steps", "Clear the first stage", 3),
    ("Warming Up", "Reach the second area", 5),
    ("Boss Slayer", "Defeat the first boss", 10),
    ("Treasure Hunter", "Find a hidden item", 5),
    ("Untouchable", "Clear a stage without taking damage", 25),
    ("Halfway There", "Reach the halfway point", 10),
    ("Collector", "Collect 100 items", 10),
    ("Speed Demon", "Clear a stage under the par time", 25),
    ("Secret Finder", "Find a secret area", 10),
    ("Survivor", "Clear a stage on the last life", 10),
    ("Explorer", "Visit every area", 25),
    ("Perfectionist", "Get the best rank on a stage", 25),
    ("Veteran", "Play to the final stage", 10),
    ("The End", "Beat the game", 50),
];

/// The mockup's hashOf: what is made up about a game comes from its name.
pub fn hash_of(text: &str) -> u32 {
    text.chars().fold(7u32, |h, c| h.wrapping_mul(31).wrapping_add(c as u32))
}

/// A game's achievements as the mockup makes them up (raSetOf): Super Mario
/// World's list, or ten to fourteen generic ones, a few unlocked if played.
pub fn ra_set_at_first(sys: &str, title: &str) -> Vec<(Cheevo, bool)> {
    if (sys, title) == ("snes", "Super Mario World") {
        return RA_SMW.to_vec();
    }
    let h = hash_of(&format!("{sys}|{title}"));
    let played = recent().iter().any(|r| r.sys == sys && r.title == title);
    let n = 10 + (h % 5) as usize;
    let done = if played { 2 + (h % 4) as usize } else { 0 };
    (0..n).map(|i| (RA_GENERIC[(i + (h % 3) as usize) % RA_GENERIC.len()], i < done)).collect()
}

/// Region and revision from a No-Intro or Redump name: "(USA, Europe) (Rev 1)".
pub fn version_of(name: &str) -> String {
    let regions = [("USA", "USA"), ("Europe", "Europa"), ("Japan", "Japonia"), ("World", "świat"), ("Korea", "Korea")];
    let tags: Vec<&str> = name.split('(').skip(1).filter_map(|t| t.split_once(')').map(|(t, _)| t)).collect();
    let pl = |r: &str| regions.iter().find(|(k, _)| *k == r).map(|(_, v)| *v);
    let region = tags.iter().find(|t| t.split(", ").all(|r| pl(r).is_some()));
    let rev = tags.iter().find(|t| t.strip_prefix("Rev ").is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit())));
    let region = region.map(|t| t.split(", ").filter_map(pl).collect::<Vec<_>>().join(", "));
    let rev = rev.map(|t| t.replace("Rev", "rewizja"));
    [region, rev].into_iter().flatten().collect::<Vec<_>>().join(", ")
}

/// The setup's steps, for its progress.
pub const PROGRESS: [&str; 4] = ["Język", "Ekran", "Usypianie", "Gry"];
/// A handheld's first run: no pad to pair, no TV's edges; its power and Menu buttons instead.
pub const PROGRESS_HANDHELD: [&str; 3] = ["Język", "Przyciski", "Gry"];

/// The first run's steps on this machine.
pub fn progress(s: &State) -> &'static [&'static str] {
    if s.handheld { &PROGRESS_HANDHELD } else { &PROGRESS }
}

pub const TABS: [(Screen, &str); 3] = [(Screen::Home, "Start"), (Screen::Library, "Biblioteka"), (Screen::Settings, "Ustawienia")];

/// The mockup's S, as far as the screens ported so far use it.
pub struct State {
    pub screen: Screen,
    pub paired: bool,
    pub pad_on: bool,
    /// How many pads are connected, a player each (the console's from its
    /// input devices; the mockup's one).
    pub pads: usize,
    /// The pads' charge in per cent, the lowest, when known (the status
    /// pill's): the console's from sold pad battery, the mockup's its own.
    pub battery: Option<u8>,
    /// Each player's pad, as the console seats them (Input::seats), the
    /// mockup's one Xbox pad as the first; and each pad's charge, by id.
    pub seats: [Option<Seat>; crate::input::PLAYERS],
    pub charges: Vec<(String, u8)>,
    /// Ustaw graczy (Modal::Players, screens::players): the pads that took a
    /// number, in turn; the pad of the press handled now, by id; the seating
    /// chosen, until the frame loop gives it to Input and the game host; the
    /// pads to buzz as they take theirs.
    pub seating: Vec<String>,
    pub pressed_by: Option<String>,
    pub reseat: Option<Vec<String>>,
    pub buzz: Vec<String>,
    /// The pad paired last (sold pad pair), by its address in lowercase.
    pub paired_pad: Option<String>,
    pub wifi: bool,
    /// Games were played: Start shows them, else the newly added.
    pub history: bool,
    /// No games on the card at all.
    pub empty: bool,
    /// The last game waits in RAM (lost on a power cut).
    pub in_ram: bool,
    /// Box art downloaded (VIEW.covers).
    pub covers: bool,
    pub tabs_focus: bool,
    pub home_row: usize,
    pub home_idx: usize,
    pub home_con: usize,
    /// The TV answers HDMI-CEC.
    pub cec: bool,
    /// The picture's size, in percent of the screen (overscan).
    pub cal: f32,
    pub wifi_net: Option<String>,
    /// The cloud the saves go to, by its name.
    pub cloud: Option<String>,
    /// The RetroAchievements account: user and points.
    pub ra: Option<(String, u32)>,
    pub ra_queue: usize,
    /// Saves not in the cloud yet (SAVES in makieta.js has one).
    pub saves_waiting: usize,
    /// Settings: the category in focus, and the row when its page has it.
    pub set_idx: usize,
    pub in_page: bool,
    pub set_opt: usize,
    /// Each setting's value: a choice's index, a switch's 0 or 1.
    pub values: Vec<Vec<usize>>,
    /// The library: in the games of an entry (or among the consoles), the
    /// entry in focus, each entry's game in focus, the favourites.
    pub lib_games: bool,
    pub lib_sys: usize,
    pub lib_game: std::collections::HashMap<&'static str, usize>,
    /// The period Kronika gracza shows (libPeriod), LT and RT step through.
    pub lib_period: Period,
    /// An entry with no games, as most consoles have on a card at first (the
    /// mockup's S.bare: its own games are all there).
    pub bare: Option<String>,
    pub favs: Vec<(&'static str, &'static str)>,
    /// The favourites whose game the card's games do not hold at the moment (hidden, the games
    /// partition away or not read), console and file name: kept for /data/favourites, which cannot
    /// be made again, and back among favs when a scan finds their game.
    pub favs_parked: Vec<(String, String)>,
    /// The console's profiles, lowest id first, and the current one's id (users.rs; docs/ui.md): on
    /// the console's own run, whose card holds them (App::use_console). The mockup has none.
    pub profiles: Vec<crate::users::Profile>,
    pub user: u32,
    /// What Settings › Profile asked of them, until App takes it; the name being typed (Screen::ProfileName)
    /// and whether it is the current profile's new name rather than a new profile's.
    pub user_cmd: Option<UserCmd>,
    pub profile_name: String,
    pub profile_renames: bool,
    /// The first pad to connect or press when the console starts, or wakes, chooses the profile it is
    /// bound to: true until one has (App::pad_chose).
    pub pad_chooses: bool,
    /// The system menu's Profil row, chosen over a game waiting in the host: the game is left, and the
    /// list opens when it has ended (App::played).
    pub profiles_next: bool,
    /// The TV reported its language over CEC; or a language was chosen.
    pub cec_lang: bool,
    pub lang_chosen: bool,
    pub first_boot: bool,
    pub setup_done: bool,
    /// The step of the setup reached, which a power cut returns to.
    pub setup_step: Option<Screen>,
    /// Where the boot screen goes on to.
    pub after_boot: Option<Screen>,
    pub pair_hints: bool,
    pub pair_error: bool,
    /// After ten minutes without a pad, dimmed, the message moving about.
    pub pair_dim: bool,
    pub dim_pos: usize,
    /// The menus dimmed after five idle minutes (screens::DIM_AFTER), the
    /// message moving about as the pairing screen's; and the seconds the
    /// screen has been open, for the pairing screen's own hints and dimming.
    pub dimmed: bool,
    pub shown_for: f32,
    pub lost: bool,
    /// Pairing opened from Settings, not the first run: back to its row when
    /// done.
    pub pair_settings: bool,
    /// The button pressed instead of A on the pad's first screen, by its name
    /// in DONE.names.
    pub wrong_btn: Option<String>,
    /// The row in focus of a setup list.
    pub focus: usize,
    pub cal_draft: f32,
    /// A screen that moves on by itself (the boot, pairing's connection,
    /// powering off): seconds left, of how many.
    pub timer: Option<(f32, f32, crate::screens::Then)>,
    /// The "searching" dots' step, and the time since it was taken.
    pub seek_step: usize,
    pub seek_clock: f32,
    /// The notification showing, for how long, and those waiting; each new
    /// one has a number of its own, to open from the pill again.
    pub toast: Option<Toast>,
    pub toast_clock: f32,
    pub toast_serial: usize,
    pub toasts: VecDeque<Toast>,
    /// Events to come in the background: seconds left, and what.
    pub later: Vec<(f32, Later)>,
    pub modal: Option<Modal>,
    /// The system menu open (S.sys), and its row in focus.
    pub sys_menu: Option<usize>,
    /// The card shows on a computer as a USB drive (Kablem USB): the
    /// mockup's, and the console's where its port can be a USB device; else
    /// it offers the card and the WebUI.
    pub usb_disk: bool,
    /// The computer let go of the disk; the card is being checked and
    /// mounted again (sold usb disk), then read: the event that says so,
    /// usb-yank when the computer left it unclean.
    pub disk_gone: Option<&'static str>,
    /// The game page's game, its saves and achievements as they are now (the
    /// mockup's copies, so a deletion or an unlock lasts), and whether this
    /// dump of it has no achievement set.
    pub game: Option<GameView>,
    pub saves: std::collections::HashMap<(&'static str, &'static str), Vec<Save>>,
    pub ra_sets: std::collections::HashMap<(&'static str, &'static str), Vec<(Cheevo, bool)>>,
    pub ra_no_set: bool,
    /// On the console: the open game's set was not fetched yet, and sold's next fetch will tell.
    pub ra_unfetched: bool,
    /// A login's first fetch of the card's sets is told when it ends.
    pub ra_told: bool,
    /// The login was opened from a game's page, which it goes back to.
    pub ra_from_game: bool,
    pub launch: Option<Launch>,
    /// The game running, its menu, and whether the menu's notification
    /// has been shown once.
    pub playing: Option<Playing>,
    pub ig: Ig,
    pub play_hinted: bool,
    /// Przyspieszenie in the game's menu, an index in SPEEDS: the game's own speed at each start.
    pub speed: usize,
    /// What the game's menu asks of the game host, in the order it was asked, until the frame loop
    /// takes it; and whether the menu ended the game (with Quick Resume).
    pub host_cmds: std::collections::VecDeque<HostCmd>,
    pub left_game: bool,
    /// A game host runs games on this console (its own run, not the
    /// mockup's), and the game it is to run next.
    pub host: bool,
    pub play: Option<Play>,
    /// The consoles the game host runs, when it says (solhost --consoles).
    pub runs: Option<Vec<String>>,
    /// The Wi-Fi screen: its step, the network in focus, the password
    /// typed, and the screen it goes back to; the keyboard, which the game
    /// search shares.
    pub wifi_step: WifiStep,
    pub wifi_sel: usize,
    pub wifi_pass: String,
    pub kb: Kb,
    pub wifi_back: Screen,
    /// The RetroAchievements login typed with the pad on its screen (network.rs): the step, the
    /// name, the password, which goes to sold ra login and is forgotten.
    pub ra_typing: RaTyping,
    pub ra_user: String,
    pub ra_pass: String,
    /// The screen the web panel goes back to: the one that opened it (Start
    /// with no games, the step of the games, a settings row), not the Wi-Fi
    /// it may have needed on the way.
    pub panel_back: Screen,
    /// The networks in reach (the mockup's, or the console's own scan),
    /// and whether a scan is looking for them with none found yet.
    pub networks: Vec<Network>,
    pub wifi_scan: bool,
    /// The console's Wi-Fi is real (sold): the screens ask it (net_asks)
    /// rather than act the mockup's. Its address once joined, and how many
    /// times it was asked whether it has joined since the console started.
    pub net: bool,
    pub net_asks: Vec<NetAsk>,
    pub wifi_ip: Option<String>,
    pub status_tries: u8,
    /// The console's own system version (/etc/sol-version), and how its
    /// last sync with the cloud went.
    pub version: Option<String>,
    pub synced: Option<String>,
    /// The game matching screen's, while it is open.
    pub matching: Option<Match>,
    /// The game's saves in conflict with the cloud's, while its modal asks
    /// which to keep (games::conflicts).
    pub conflict: Vec<String>,
    /// The console's own run (App::use_console): Settings' power rows act
    /// on the console, by power, rather than only show it.
    pub console: bool,
    /// A handheld (device.rs, State::use_handheld): its own settings (HANDHELD), screen, pad as
    /// Player 1, speakers and battery; no pairing to start, no lost pad's screen, no TV.
    pub handheld: bool,
    /// The handheld's battery, as last read.
    pub cell: Option<crate::handheld::Battery>,
    /// Headphones in the handheld's jack (Action::JackIn): the volume is theirs (sound.headphones).
    pub jack: bool,
    /// The handheld's volume or brightness just changed by its keys, shown over the screen, and the
    /// seconds it stays.
    pub osd: Option<(Osd, f32)>,
    pub power: Option<Power>,
    /// A resolution being tried (the console's /data/resolution.try, kept
    /// across the restart into it), and the seconds left to keep it.
    pub res_try: bool,
    pub res_left: Option<f32>,
    /// Settings › Podkręcanie, on a board that offers an overclock.
    pub oc: Oc,
    /// The screen sleep came from, which waking goes back to; and the
    /// seconds since the last press, for Usypiaj po bezczynności.
    pub wake_to: Screen,
    pub idle: f32,
    pub panel: Option<Panel>,
    /// The games counted so far while scanning, and whether the disk was
    /// pulled out without ejecting it (scanNote "fsck"), which checks it first.
    pub scan_count: usize,
    pub scan_fsck: bool,
    /// The wall-clock minute, to redraw after minute changes or clock corrections.
    pub clock_min: Option<u64>,
}

impl State {
    /// The mockup's dailyState(): after setup and some play.
    pub fn daily() -> State {
        State {
            screen: Screen::Home,
            paired: true,
            pad_on: true,
            pads: 1,
            battery: Some(80),
            seats: [Some(Seat { id: "mockup".into(), label: "Xbox Wireless Controller".into() }), None, None, None],
            charges: Vec::new(),
            seating: Vec::new(),
            pressed_by: None,
            reseat: None,
            buzz: Vec::new(),
            paired_pad: None,
            wifi: false,
            history: true,
            empty: false,
            in_ram: true,
            covers: true,
            tabs_focus: false,
            home_row: 0,
            home_idx: 0,
            home_con: 0,
            cec: true,
            cal: 100.0,
            cec_lang: true,
            lang_chosen: true,
            first_boot: false,
            setup_done: true,
            setup_step: None,
            after_boot: None,
            pair_hints: false,
            pair_error: false,
            pair_dim: false,
            dim_pos: 0,
            dimmed: false,
            shown_for: 0.0,
            lost: false,
            pair_settings: false,
            wrong_btn: None,
            focus: 0,
            cal_draft: 100.0,
            timer: None,
            seek_step: 0,
            seek_clock: 0.0,
            toast: None,
            toast_clock: 0.0,
            toast_serial: 0,
            toasts: VecDeque::new(),
            later: Vec::new(),
            modal: None,
            sys_menu: None,
            usb_disk: true,
            disk_gone: None,
            game: None,
            saves: std::collections::HashMap::new(),
            ra_sets: std::collections::HashMap::new(),
            ra_no_set: false,
            ra_unfetched: false,
            ra_told: false,
            ra_from_game: false,
            launch: None,
            playing: None,
            ig: Ig::default(),
            play_hinted: false,
            speed: 0,
            host_cmds: std::collections::VecDeque::new(),
            left_game: false,
            host: false,
            play: None,
            runs: None,
            wifi_step: WifiStep::List,
            wifi_sel: 0,
            wifi_pass: String::new(),
            kb: Kb::default(),
            wifi_back: Screen::Settings,
            ra_typing: RaTyping::Off,
            ra_user: String::new(),
            ra_pass: String::new(),
            panel_back: Screen::Settings,
            networks: networks(),
            wifi_scan: false,
            net: false,
            net_asks: Vec::new(),
            wifi_ip: None,
            status_tries: 0,
            version: None,
            synced: None,
            conflict: Vec::new(),
            matching: None,
            console: false,
            handheld: false,
            cell: None,
            jack: false,
            osd: None,
            power: None,
            res_try: false,
            res_left: None,
            oc: Oc::default(),
            wake_to: Screen::Home,
            idle: 0.0,
            panel: None,
            scan_count: 0,
            scan_fsck: false,
            clock_min: None,
            wifi_net: None,
            cloud: Some("Cloudflare".into()),
            ra: Some(("sol_gracz".into(), 1240)),
            ra_queue: 0,
            saves_waiting: 1,
            set_idx: 0,
            in_page: false,
            set_opt: 0,
            lib_games: false,
            // NES, after Cały Skarbiec, Galeria Sław and Kronika gracza (the mockup's libIdx('nes')).
            lib_sys: 3,
            lib_game: std::collections::HashMap::new(),
            lib_period: Period::All,
            bare: None,
            favs: FAVS.iter().map(|&(title, sys)| (sys, title)).collect(),
            favs_parked: Vec::new(),
            profiles: Vec::new(),
            user: 1,
            user_cmd: None,
            profile_name: String::new(),
            profile_renames: false,
            pad_chooses: false,
            profiles_next: false,
            values: defaults(&SETTINGS),
        }
    }
}

impl State {
    /// The mockup's freshState(): a console turned on for the first time,
    /// at its boot screen, then pairing.
    pub fn fresh() -> State {
        State {
            screen: Screen::Boot,
            paired: false,
            pad_on: false,
            first_boot: true,
            setup_done: false,
            lang_chosen: false,
            cloud: None,
            ra: None,
            saves_waiting: 0,
            after_boot: Some(Screen::Pair),
            ..State::daily()
        }
    }

    /// A game's saves as they are now.
    pub fn saves_of(&mut self, sys: &'static str, title: &'static str) -> &mut Vec<Save> {
        self.saves.entry((sys, title)).or_insert_with(|| saves_at_first(sys, title))
    }

    pub fn saves(&self, sys: &str, title: &str) -> Vec<Save> {
        self.saves.iter().find(|((s, t), _)| *s == sys && *t == title).map_or_else(|| saves_at_first(sys, title), |(_, v)| v.clone())
    }

    pub fn ra_set(&self, sys: &str, title: &str) -> Vec<(Cheevo, bool)> {
        self.ra_sets.iter().find(|((s, t), _)| *s == sys && *t == title).map_or_else(|| ra_set_at_first(sys, title), |(_, v)| v.clone())
    }

    /// A setting's value (a choice's index, a switch's 0 or 1), by its id.
    pub fn setting(&self, id: &str) -> Option<usize> {
        let found = |(c, v): (&Category, &Vec<usize>)| c.opts.iter().position(|o| o.id == id).and_then(|o| v.get(o).copied());
        settings(self).iter().zip(&self.values).find_map(found)
    }

    /// Skalowanie, Proporcje and Tło as the game host takes them (SOLHOST_SCALE, SOLHOST_ASPECT,
    /// SOLHOST_BACKGROUND).
    pub fn picture(&self) -> (&'static str, &'static str, &'static str) {
        let word = |id, table: &'static [(&'static str, &str)]| table[self.setting(id).unwrap_or(0).min(table.len() - 1)].0;
        (word("video.scaling", &SCALINGS), word("video.aspect", &ASPECTS), word("video.background", &BACKGROUNDS))
    }

    /// Makes it a handheld's (device.rs): its own settings at their first values, before the card's
    /// are read; no TV to ask.
    pub fn use_handheld(&mut self) {
        self.handheld = true;
        self.values = defaults(&HANDHELD);
        (self.cec, self.cec_lang) = (false, false);
        // Its own pad is Player 1 (the console's seats follow its input devices; the mockup's).
        self.seats[0] = Some(Seat { id: crate::input::BUILTIN.into(), label: "TrimUI Smart Pro".into() });
        // Its first run starts with the language: its own pad needs no pairing.
        if self.after_boot == Some(Screen::Pair) {
            self.after_boot = Some(Screen::Lang);
        }
    }

    /// Sets a setting's value, by its id.
    pub fn set_setting(&mut self, id: &str, value: usize) {
        let found = settings(self).iter().zip(&mut self.values).find_map(|(c, v)| Some((c.opts.iter().position(|o| o.id == id)?, v)));
        if let Some((o, v)) = found {
            v[o] = value;
        }
    }

    /// Hardcore: logged in, and the mode set to it.
    pub fn ra_hardcore(&self) -> bool {
        self.ra.is_some() && self.setting("ra.mode") == Some(1)
    }

    /// Shows a notification, or queues it behind the one showing.
    pub fn toast(&mut self, art: Art, title: &str, sub: &str, tone: Tone) {
        self.toasts.push_back(Toast { art, title: title.to_owned(), sub: sub.to_owned(), tone });
        if self.toast.is_none() {
            self.next_toast();
        }
    }

    /// The next notification in the queue, if any, opening.
    pub fn next_toast(&mut self) {
        self.toast = self.toasts.pop_front();
        self.toast_clock = 0.0;
        self.toast_serial += 1;
    }

    /// How far a timed screen is, 0 to 1, for its loading bar.
    pub fn timer_share(&self) -> f32 {
        self.timer.map_or(0.0, |(left, total, _)| 1.0 - left / total)
    }

    /// The pre-language screens speak English only when the TV did not
    /// report a language.
    pub fn en(&self) -> bool {
        !self.cec_lang && !self.lang_chosen
    }

    /// Sets a field by its name in the mockup's S, from its value as the mockup's
    /// shot tool writes it (true, 3, home, null). False when the field is not
    /// ported yet, or the value is not one this port has (a screen not yet
    /// ported).
    pub fn set(&mut self, key: &str, value: &str) -> bool {
        let flag = |v: &str| match v {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        };
        let number = |v: &str| v.parse::<usize>().ok();
        let done = match key {
            // The mockup's S starts with it: the state the rest is set on.
            "scenario" => Some(*self = if value == "first" { State::fresh() } else { State::daily() }),
            // Not the mockup's: a setting by its id, to the index of its choice (setting.system.lang=1).
            _ if key.starts_with("setting.") => number(value).map(|v| self.set_setting(&key["setting.".len()..], v)),
            "screen" => Screen::named(value).map(|s| self.screen = s),
            "cecLang" => flag(value).map(|v| self.cec_lang = v),
            "langChosen" => flag(value).map(|v| self.lang_chosen = v),
            "firstBoot" => flag(value).map(|v| self.first_boot = v),
            "setupDone" => flag(value).map(|v| self.setup_done = v),
            "setupStep" => Some(self.setup_step = Screen::named(value)),
            // A function in the mockup, which its dump leaves out: only its null shows.
            "afterBoot" if value == "null" => Some(self.after_boot = None),
            "pairHints" => flag(value).map(|v| self.pair_hints = v),
            "pairError" => flag(value).map(|v| self.pair_error = v),
            "pairDim" => flag(value).map(|v| self.pair_dim = v),
            "dimPos" => number(value).map(|v| self.dim_pos = v),
            "dimmed" => flag(value).map(|v| self.dimmed = v),
            "resLeft" => number(value).map(|v| self.res_left = Some(v as f32)),
            // The console's, not the mockup's: Podkręcanie as a board that offers this clock shows it.
            "oc" => value.parse().ok().map(|v| self.oc.offer = v),
            "oc.mhz" => value.parse().ok().map(|v| self.oc.mhz = v),
            "oc.kept" => value.parse().ok().map(|v| self.oc.kept = Some(v)),
            "oc.temp" => value.parse().ok().map(|v| self.oc.temp = Some(v)),
            "oc.mv" => value.parse().ok().map(|v| self.oc.mv = Some(v)),
            "oc.lowPower" => flag(value).map(|v| self.oc.low_power = v),
            "oc.left" => value.parse().ok().map(|v| self.oc.test_left = Some(v)),
            "oc.peak" => value.parse().ok().map(|v| self.oc.peak = v),
            "oc.fail" => {
                let fail = [("start", OcFail::Start), ("wrong", OcFail::Wrong), ("power", OcFail::Power), ("heat", OcFail::Heat)];
                fail.iter().find(|(name, _)| *name == value).map(|&(_, f)| self.oc.fail = Some(f))
            }
            "lost" => flag(value).map(|v| self.lost = v),
            "wrongBtn" => Some(self.wrong_btn = (value != "null").then(|| value.to_owned())),
            "focus" => number(value).map(|v| self.focus = v),
            "calDraft" => value.parse().ok().map(|v| self.cal_draft = v),
            "libLevel" => Some(self.lib_games = value == "games"),
            "libSys" => number(value).map(|v| self.lib_sys = v),
            "libPeriod" => [Period::Week, Period::Month, Period::Year, Period::All]
                .into_iter()
                .find(|p| p.id() == value)
                .map(|p| self.lib_period = p),
            "bare" => Some(self.bare = (value != "null").then(|| value.to_owned())),
            _ if key.starts_with("libGame.") => {
                let id = &key["libGame.".len()..];
                let id = entries_of(self.history).into_iter().find(|e| e.id == id).map(|e| e.id);
                id.zip(number(value)).map(|(id, n)| {
                    self.lib_game.insert(id, n);
                })
            }
            "only" if value != "null" => Some(only(value)),
            "match" if value == "null" => Some(self.matching = None),
            // The mockup's finds what its text does: the port finds it again.
            "match.q" => {
                let sys = self.game.map_or("gb", |g| g.sys);
                let hits = match_find(sys, value);
                let m = self.matching.get_or_insert_with(Match::default);
                (m.q, m.hits) = (value.to_owned(), hits);
                Some(())
            }
            "match.step" => {
                let step = match value {
                    "list" => Some(MatchStep::List),
                    "type" => Some(MatchStep::Type),
                    "seek" => Some(MatchStep::Seek),
                    _ => None,
                };
                step.map(|step| self.matching.get_or_insert_with(Match::default).step = step)
            }
            "match.sel" => number(value).map(|v| self.matching.get_or_insert_with(Match::default).sel = v),
            "match.chosen" => flag(value).map(|v| self.matching.get_or_insert_with(Match::default).chosen = v),
            "modal" => match value {
                "null" => Some(self.modal = None),
                "pad-off" => Some(self.modal = Some(Modal::PadOff)),
                "save-conflict" => Some(self.modal = Some(Modal::SaveConflict)),
                "save-delete" => Some(self.modal = Some(Modal::SaveDelete)),
                "ig-reset" => Some(self.modal = Some(Modal::IgReset)),
                "sys-restart" => Some(self.modal = Some(Modal::SysRestart)),
                "sys-off" => Some(self.modal = Some(Modal::SysOff)),
                "players" => Some(self.modal = Some(Modal::Players)),
                "res-change" => Some(self.modal = Some(Modal::ResChange)),
                "res-keep" => Some(self.modal = Some(Modal::ResKeep)),
                "game-fresh" => Some(self.modal = Some(Modal::GameFresh)),
                "oc-on" => Some(self.modal = Some(Modal::OcOn)),
                "oc-test" => Some(self.modal = Some(Modal::OcTest)),
                "oc-keep" => Some(self.modal = Some(Modal::OcKeep)),
                "oc-failed" => Some(self.modal = Some(Modal::OcFailed)),
                "oc-off" => Some(self.modal = Some(Modal::OcOff)),
                _ => None,
            },
            "raNoSet" => flag(value).map(|v| self.ra_no_set = v),
            "launch" if value == "null" => Some(self.launch = None),
            "launch.sys" => SYSTEMS.iter().find(|s| s.id == value).map(|s| {
                self.launch = Some(Launch { sys: s.id, ..self.launch.unwrap_or(Launch { sys: s.id, title: "", qr: false, seed: 0, ms: 1200, state: None }) })
            }),
            // The title may come before the system: it brings its own.
            "launch.title" => catalog()
                .systems
                .iter()
                .flat_map(|(sys, games)| games.iter().map(move |g| (*sys, g)))
                .find(|(_, g)| g.title == value)
                .map(|(sys, g)| {
                    let base = self.launch.unwrap_or(Launch { sys, title: "", qr: false, seed: 0, ms: 1200, state: None });
                    self.launch = Some(Launch { title: g.title, ..base });
                }),
            "launch.qr" => flag(value).zip(self.launch.as_mut()).map(|(v, l)| l.qr = v),
            "launch.seed" => value.parse().ok().zip(self.launch.as_mut()).map(|(v, l)| l.seed = v),
            "launch.ms" => value.parse().ok().zip(self.launch.as_mut()).map(|(v, l)| l.ms = v),
            "play" if value == "null" => Some(self.playing = None),
            "play.sys" => SYSTEMS.iter().find(|s| s.id == value).map(|s| {
                let empty = Playing { sys: s.id, title: "", seed: 0, at: String::new(), frame: None, dir: None };
                let base = self.playing.take().unwrap_or(empty);
                self.playing = Some(Playing { sys: s.id, ..base });
            }),
            "play.title" => {
                let catalog = catalog();
                let mut all = catalog.systems.iter().flat_map(|(_, games)| games.iter());
                let found = all.find(|g| g.title == value).map(|g| g.title);
                found.zip(self.playing.as_mut()).map(|(title, p)| p.title = title)
            }
            "play.seed" => value.parse().ok().zip(self.playing.as_mut()).map(|(v, p)| p.seed = v),
            "play.at" => self.playing.as_mut().map(|p| p.at = value.to_owned()),
            "playHinted" => flag(value).map(|v| self.play_hinted = v),
            "ig" if value == "null" => Some(self.ig = Ig::default()),
            "sys" if value == "null" => Some(self.sys_menu = None),
            "sys.idx" => number(value).map(|v| self.sys_menu = Some(v)),
            "ig.idx" => number(value).map(|v| self.ig.idx = v),
            "ig.pane" => Some((self.ig.load, self.ig.older) = (value == "load" || value == "older", value == "older")),
            "ig.li" => number(value).map(|v| self.ig.li = v),
            "game" if value == "null" => Some(self.game = None),
            "game.sys" => {
                let sys = SYSTEMS.iter().find(|s| s.id == value).map(|s| s.id);
                sys.map(|sys| self.game = Some(GameView { sys, ..self.game.unwrap_or(GameView { sys, title: "", back: Screen::Home, tab: 0, idx: 0 }) }))
            }
            "game.title" => {
                let catalog = catalog();
                let mut all = catalog.systems.iter().flat_map(|(_, games)| games.iter());
                let found = all.find(|g| g.title == value).map(|g| g.title);
                found.zip(self.game.as_mut()).map(|(title, g)| g.title = title)
            }
            "game.back" => Screen::named(value).zip(self.game.as_mut()).map(|(back, g)| g.back = back),
            "game.tab" => number(value).zip(self.game.as_mut()).map(|(tab, g)| g.tab = tab),
            "game.idx" => number(value).zip(self.game.as_mut()).map(|(idx, g)| g.idx = idx),
            "paired" => flag(value).map(|v| self.paired = v),
            "padOn" => flag(value).map(|v| self.pad_on = v),
            "battery" => value.parse().ok().map(|v| self.battery = Some(v)),
            // The console's, not the mockup's: this many Xbox pads seated, for a look at the players' rows.
            "pads" => number(value).map(|n| {
                self.pads = n;
                let pad = |p: usize| Seat { id: format!("mockup-{p}"), label: "Xbox Wireless Controller".into() };
                self.seats = std::array::from_fn(|p| (p < n).then(|| pad(p)));
            }),
            // Preview the glyphs of a particular controller, also in a mixed group.
            "padLabel" => self.seats[0].as_mut().map(|pad| pad.label = value.to_owned()),
            "wifi" => flag(value).map(|v| self.wifi = v),
            "history" => flag(value).map(|v| self.history = v),
            "library" => Some(self.empty = value == "empty"),
            "inRam" => flag(value).map(|v| self.in_ram = v),
            "covers" => flag(value).map(|v| self.covers = v),
            "tabsFocus" => flag(value).map(|v| self.tabs_focus = v),
            "homeRow" => number(value).map(|v| self.home_row = v),
            "homeIdx" => number(value).map(|v| self.home_idx = v),
            "homeCon" => number(value).map(|v| self.home_con = v),
            "cec" => flag(value).map(|v| self.cec = v),
            "cal" => value.parse().ok().map(|v| self.cal = v),
            "wifiNet" => Some(self.wifi_net = (value != "null").then(|| value.to_owned())),
            "wifiStep" => match value {
                "list" => Some(self.wifi_step = WifiStep::List),
                "pass" => Some(self.wifi_step = WifiStep::Pass),
                "join" => Some(self.wifi_step = WifiStep::Join),
                _ => None,
            },
            "wifiSel" => number(value).map(|v| self.wifi_sel = v),
            "wifiScan" => flag(value).map(|v| self.wifi_scan = v),
            "wifiPass" => Some(self.wifi_pass = value.to_owned()),
            // The mockup's capitals and symbols' layers: Caps Lock and Shift here.
            "kbUpper" => flag(value).map(|v| self.kb.caps = v),
            "kbSym" => flag(value).map(|v| self.kb.shift = v),
            "wifiBack" => Screen::named(value).map(|v| self.wifi_back = v),
            "panelBack" => Screen::named(value).map(|v| self.panel_back = v),
            "wakeTo" => Screen::named(value).map(|v| self.wake_to = v),
            "panel" if value == "null" => Some(self.panel = None),
            "panel.state" => {
                let state = match value {
                    "wait" => Some(PanelState::Wait),
                    "client" => Some(PanelState::Client),
                    "upload" => Some(PanelState::Upload),
                    _ => None,
                };
                state.map(|state| self.panel = Some(Panel { state, ..self.panel.take().unwrap_or_else(Panel::new) }))
            }
            "panel.code" => self.panel.as_mut().map(|p| p.code = value.to_owned()),
            "panel.p" => value.parse().ok().zip(self.panel.as_mut()).map(|(v, p)| p.p = v),
            "panel.done" => number(value).zip(self.panel.as_mut()).map(|(v, p)| p.done = v),
            "scanCount" => number(value).map(|v| self.scan_count = v),
            "scanNote" => Some(self.scan_fsck = value == "fsck"),
            "cloud" if value == "null" => Some(self.cloud = None),
            "cloud.name" => Some(self.cloud = Some(value.to_owned())),
            "ra" if value == "null" => Some(self.ra = None),
            "ra.user" => Some(self.ra = Some((value.to_owned(), self.ra.as_ref().map_or(0, |r| r.1)))),
            "ra.pts" => value.parse().ok().map(|v| self.ra = Some((self.ra.take().map_or_else(String::new, |r| r.0), v))),
            "raQueue" => number(value).map(|v| self.ra_queue = v),
            "setIdx" => number(value).map(|v| self.set_idx = v),
            "setPane" => Some(self.in_page = value == "opts"),
            "setOpt" => number(value).map(|v| self.set_opt = v),
            _ => match key.strip_prefix("set.").and_then(|k| k.split_once('.')) {
                Some((c, o)) => match (c.parse::<usize>(), o.parse::<usize>(), value) {
                    (Ok(c), Ok(o), "true" | "false") => self.values.get_mut(c).and_then(|v| v.get_mut(o)).map(|v| *v = usize::from(value == "true")),
                    (Ok(c), Ok(o), _) => number(value).and_then(|n| self.values.get_mut(c).and_then(|v| v.get_mut(o)).map(|v| *v = n)),
                    _ => None,
                },
                None => None,
            },
        };
        done.is_some()
    }
}

/// "1 gra", "2 gry", "5 gier": Polish counts take the noun's form from the
/// last digits.
pub fn gier(n: usize) -> String {
    plural(n, "gra", "gry", "gier")
}

pub fn konsol(n: usize) -> String {
    plural(n, "konsola", "konsole", "konsol")
}

pub fn zapisy(n: usize) -> String {
    plural(n, "zapis", "zapisy", "zapisów")
}

/// "na 1 konsoli", "na 4 konsolach": where the games are.
pub fn na_konsolach(n: usize) -> String {
    plural(n, "konsoli", "konsolach", "konsolach")
}

/// "1 czeka", "2 czekają", "5 czeka": the verb follows the noun's form.
pub fn czeka(n: usize) -> String {
    plural(n, "czeka", "czekają", "czeka")
}

/// A count and its word: Polish one, few (2 to 4, but not 12 to 14) and
/// many; in English, 1 takes the first one's English, any other number the
/// many's (plural in makieta.js).
pub fn plural(n: usize, one: &str, few: &str, many: &str) -> String {
    if english() {
        return format!("{n} {}", tr(if n == 1 { one } else { many }));
    }
    let word = if n == 1 {
        one
    } else if (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)) {
        few
    } else {
        many
    };
    format!("{n} {word}")
}

thread_local! {
    /// The UI in English (Ustawienia › System › Język), as the screen built
    /// last has it; the screens are built on one thread.
    static ENGLISH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn set_english(on: bool) {
    ENGLISH.set(on);
}

pub fn english() -> bool {
    ENGLISH.get()
}

/// A text of the UI in its language (T in makieta.js): its English when
/// en.js has it (lang.rs), else as written.
pub fn tr(pl: &str) -> &str {
    if !english() {
        return pl;
    }
    crate::lang::EN.binary_search_by_key(&pl, |&(k, _)| k).map_or(pl, |i| crate::lang::EN[i].1)
}

/// A text with what it puts in for {0}, {1}, in order.
pub fn trf(pl: &str, args: &[&str]) -> String {
    args.iter().enumerate().fold(tr(pl).to_owned(), |s, (i, a)| s.replace(&format!("{{{i}}}"), a))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every console has a mark, its file under solui's marks twice the size MARKS draws it at.
    #[test]
    fn marks_are_their_files_halved() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/marks");
        for sys in &SYSTEMS {
            let file = std::fs::File::open(format!("{dir}/{}.webp", sys.id)).unwrap();
            let decoder = image_webp::WebPDecoder::new(std::io::BufReader::new(file)).unwrap();
            let (w, h) = mark(sys.id);
            assert_eq!(decoder.dimensions(), (2 * w as u32, 2 * h as u32), "{}", sys.id);
        }
    }

    /// The English has a text for each of these, by the same Polish, and
    /// counts take its words.
    #[test]
    fn english_by_the_polish() {
        set_english(true);
        assert_eq!(tr("Biblioteka"), "Library");
        assert_eq!(trf("Grano {0}", &["48 min"]), "Played 48 min");
        assert_eq!((gier(1), gier(3), gier(112), na_konsolach(7)), ("1 game".into(), "3 games".into(), "112 games".into(), "7 consoles".into()));
        assert_eq!(tr("Nie ma tego w słowniku"), "Nie ma tego w słowniku");
        set_english(false);
        assert_eq!(gier(3), "3 gry");
        assert!(crate::lang::EN.windows(2).all(|w| w[0].0 < w[1].0), "sorted, once each");
    }

    /// The game host's saves on the card: Quick Resume and the states with
    /// their frames and the time played then, newest state first.
    #[test]
    fn saves_come_from_the_card() {
        let dir = std::env::temp_dir().join(format!("solui-saves-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (file, data) in [
            ("qr", &b"q"[..]),
            ("qr.ppm", b"P6\n# played 11520\n1 1\n255\n\0\0\0"),
            ("sram", &[0; 2048]),
            ("state-1", b"1"),
            ("state-1.ppm", b"P6\n# played 2880\n1 1\n255\n\0\0\0"),
            ("state-2", b"2"),
            ("time", b"11520\n"),
        ] {
            std::fs::write(dir.join(file), data).unwrap();
        }
        let saves = saves_on_card("snes", &dir);
        std::fs::remove_dir_all(&dir).unwrap();
        let kinds: Vec<SaveKind> = saves.iter().map(|x| x.kind).collect();
        assert_eq!(kinds, [SaveKind::Qr, SaveKind::Sram, SaveKind::State(2), SaveKind::State(1)]);
        assert_eq!((saves[0].at.as_str(), saves[1].size, saves[3].at.as_str()), ("3 h 12 min", "2 KB", "48 min"));
        assert!(saves[0].frame.as_ref().is_some_and(|f| f.ends_with("qr.ppm")) && saves[2].frame.is_none());
        assert_eq!((played(30), played(4500)), ("1 min".to_owned(), "1 h 15 min".to_owned()));
    }

    #[test]
    fn states_above_255_remain_visible() {
        let dir = std::env::temp_dir().join(format!("solui-many-states-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("state-256"), b"state").unwrap();
        let saves = saves_on_card("snes", &dir);
        assert_eq!(saves.len(), 1, "the 256th state must remain available to load");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn counts_as_the_mockup_writes_them() {
        let forms: Vec<String> = [1, 2, 4, 5, 11, 12, 14, 21, 22, 25, 112, 122, 150].map(gier).into();
        assert_eq!(
            forms,
            [
                "1 gra", "2 gry", "4 gry", "5 gier", "11 gier", "12 gier", "14 gier", "21 gier", "22 gry", "25 gier",
                "112 gier", "122 gry", "150 gier"
            ]
        );
        assert_eq!(konsol(10), "10 konsol");
        assert_eq!(konsol(3), "3 konsole");
        assert_eq!(czeka(3), "3 czekają");
        assert_eq!(czeka(13), "13 czeka");
    }

    #[test]
    fn systems_have_their_games() {
        assert_eq!(total(), 112);
        assert_eq!(games_of("snes").len(), 38);
        assert!(HOME_RECENT.iter().all(|r| game(r.sys, r.title).is_some()));
        assert!(HOME_NEW.iter().all(|&(title, sys)| game(sys, title).is_some()));
    }

    /// Play time by period, as Czas gry in the Library shows it: from the
    /// start the games' totals, by days their sessions dated; the days since
    /// a game was last played.
    #[test]
    fn play_time_by_period() {
        let all = time_in(Period::All);
        assert_eq!((all.len(), all[0].1, all[0].2), (7, "Castlevania: Symphony of the Night", 39_900));
        let week: Vec<(&str, u64)> = time_in(Period::Week).iter().map(|p| (p.1, p.2)).collect();
        assert_eq!(week, [("Super Mario World", 6000), ("Castlevania: Symphony of the Night", 5400), ("Super Mario Bros. 3", 1800)]);
        assert_eq!(time_in(Period::Year).len(), 6, "Mega Man 2 played 200 days ago, not in a year");
        assert_eq!((days_since("snes", "Super Mario World"), days_since("nes", "Mega Man 3")), (Some(0), None));
        assert_eq!((secs_of("3 h 12 min"), secs_of("48 min")), (11_520, 2_880));
        assert!(ACTIVITY.iter().all(|a| game(a.0, a.1).is_some()));
    }
}
