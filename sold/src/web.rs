//! sold web: the console's web panel (WebUI) on the home network, for as
//! long as the frontend's WebUI screen is open (docs/host.md, stage 4). The
//! frontend starts it, reads what happens from its output and closes its
//! input to stop it:
//!
//!   ready ADDRESS CODE    serving on port 80 at ADDRESS (- with none yet);
//!                         a browser gets in with CODE, shown on the TV
//!   client BROWSER        a browser got in ("Safari · iPhone")
//!   upload I N FILE       file I of N is coming
//!   progress PERCENT      of the file coming
//!   added SYS FILE        a game is in its console's folder
//!   track FILE            a disc's track is next to its .cue
//!   unsorted FILE         a file the console could not place, in unsorted/
//!   removed SYS FILE      a game was deleted
//!   fav on|off SYS FILE   a game starred or not (Galeria Sław), which the
//!                         frontend keeps in the profile's favourites
//!                         (/data/users/ID/favourites)
//!   hidden                /data/hidden changed: the games the frontend's
//!                         library leaves out, their files still on the card
//!   updated VERSION       a system update is in the other slot, which the
//!                         console starts on trial in a few seconds
//!                         (update.rs); its upload shows as a file's
//!   linked | unlinked     the cloud for the saves
//!   ra USER POINTS | ra -  logged in to RetroAchievements (ra.rs), or out
//!   set KEY 0|1           a switch of the console's settings changed on the
//!                         page, which the frontend keeps in /data/settings
//!
//! The page (sold/web, built in) is the WebUI as the mockup designed it, on the console's own
//! data: the games on the card and what is
//! known of them, their saves, the days of play, RetroAchievements, the card
//! as files, the board's resources, uploads, the cloud, a reboot. What is one
//! person's (the saves, the favourites, the journal, the RetroAchievements
//! account) is the console's current profile's (data::user_dir(), docs/ui.md),
//! the one this run began with; the rest is the console's. sol.local
//! answers through mDNS (mdns.rs). SOL_GAMES moves the games from /games and
//! SOLD_WEB_PORT the port from 80 (and leaves mDNS off), for tests on a PC.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::ffi::CString;
use std::fs;
use std::io::{self, BufWriter, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ring::rand::{SecureRandom, SystemRandom};

mod files;
mod job;
mod mcp;
mod saves;
mod stats;

use crate::games::{CONSOLES, UNSORTED, console_of, disc_folders, extension, files, folder, safe, scan, stem, title, track_names, tracks};
use crate::{cloud, data, mdns, wifi};

type Res<T> = Result<T, Box<dyn Error>>;

/// A JSON body, or the status and the message the page shows.
type Answer = Result<String, (u16, String)>;

/// Wrong codes taken before the panel takes no more: the TV's screen,
/// opened again, has a new one.
const TRIES: u32 = 10;

/// How long a login's few bytes may take to arrive, from the end of its header.
const LOGIN_BODY: Duration = Duration::from_secs(5);

/// How long a request's whole header may take to arrive, and a small form after it.
const HEADER_WITHIN: Duration = Duration::from_secs(10);
const FORM_WITHIN: Duration = Duration::from_secs(10);

/// The most a small form may be (url-encoded); a game's facts, whose description is up to 4000 characters of
/// up to six bytes each, may be more.
const MOST_FORM: u64 = 8 << 10;
const MOST_EDIT_FORM: u64 = 40 << 10;

/// The most a form of paths to download may be (url-encoded), and the time it has to arrive in: a header holds
/// only 16 KB, which a few hundred paths fill.
const MOST_PATHS_FORM: u64 = 1 << 20;
const PATHS_FORM_WITHIN: Duration = Duration::from_secs(30);

/// Said where something was sent that is longer than the console reads.
const TOO_LONG: &str = "To za długie";

/// How long one read of a body (an upload, say) or one write of an answer may wait: a connection that stops
/// for longer is given up. The whole transfer has no limit, as a game is a gigabyte over Wi-Fi.
const IDLE: Duration = Duration::from_secs(30);

/// Connections served at once, at most: each has a thread, and the Zero 2 W has 512 MB.
const MOST_CONNECTIONS: usize = 64;

/// What an upload leaves free on the card, for saves and the system's own.
const KEEP_FREE: u64 = 64 << 20;

/// The page and what it loads.
const PAGE: &[(&str, &str, &[u8])] = &[
    ("/", "text/html; charset=utf-8", include_bytes!("../web/index.html")),
    ("/webui.css", "text/css; charset=utf-8", include_bytes!("../web/webui.css")),
    ("/webui.js", "text/javascript; charset=utf-8", include_bytes!("../web/webui.js")),
    ("/en.js", "text/javascript; charset=utf-8", include_bytes!("../web/en.js")),
    ("/icons.js", "text/javascript; charset=utf-8", include_bytes!("../web/icons.js")),
    ("/logos.js", "text/javascript; charset=utf-8", include_bytes!("../web/logos.js")),
    ("/consoles.js", "text/javascript; charset=utf-8", include_bytes!("../web/consoles.js")),
    ("/Figtree.ttf", "font/ttf", include_bytes!("../web/Figtree.ttf")),
    ("/favicon.svg", "image/svg+xml", include_bytes!("../web/favicon.svg")),
    ("/img/nes.webp", "image/webp", include_bytes!("../web/img/nes.webp")),
    ("/img/snes.webp", "image/webp", include_bytes!("../web/img/snes.webp")),
    ("/img/md.webp", "image/webp", include_bytes!("../web/img/md.webp")),
    ("/img/gb.webp", "image/webp", include_bytes!("../web/img/gb.webp")),
    ("/img/gbc.webp", "image/webp", include_bytes!("../web/img/gbc.webp")),
    ("/img/gba.webp", "image/webp", include_bytes!("../web/img/gba.webp")),
    ("/img/nds.webp", "image/webp", include_bytes!("../web/img/nds.webp")),
    ("/img/ps1.webp", "image/webp", include_bytes!("../web/img/ps1.webp")),
    ("/img/ps2.webp", "image/webp", include_bytes!("../web/img/ps2.webp")),
    ("/img/xbox.webp", "image/webp", include_bytes!("../web/img/xbox.webp")),
    ("/img/psp.webp", "image/webp", include_bytes!("../web/img/psp.webp")),
    ("/img/n64.webp", "image/webp", include_bytes!("../web/img/n64.webp")),
    ("/img/saturn.webp", "image/webp", include_bytes!("../web/img/saturn.webp")),
    ("/img/pce.webp", "image/webp", include_bytes!("../web/img/pce.webp")),
    ("/img/gamecube.webp", "image/webp", include_bytes!("../web/img/gamecube.webp")),
    ("/img/dc.webp", "image/webp", include_bytes!("../web/img/dc.webp")),
    ("/img/sg1000.webp", "image/webp", include_bytes!("../web/img/sg1000.webp")),
    ("/img/sgx.webp", "image/webp", include_bytes!("../web/img/sgx.webp")),
    ("/img/a2600.webp", "image/webp", include_bytes!("../web/img/a2600.webp")),
    ("/img/segacd.webp", "image/webp", include_bytes!("../web/img/segacd.webp")),
    ("/img/mars.webp", "image/webp", include_bytes!("../web/img/mars.webp")),
    ("/img/pcecd.webp", "image/webp", include_bytes!("../web/img/pcecd.webp")),
    ("/img/neogeo.webp", "image/webp", include_bytes!("../web/img/neogeo.webp")),
    ("/img/a7800.webp", "image/webp", include_bytes!("../web/img/a7800.webp")),
    ("/img/lynx.webp", "image/webp", include_bytes!("../web/img/lynx.webp")),
    ("/img/ws.webp", "image/webp", include_bytes!("../web/img/ws.webp")),
    ("/img/vb.webp", "image/webp", include_bytes!("../web/img/vb.webp")),
    ("/img/n3ds.webp", "image/webp", include_bytes!("../web/img/n3ds.webp")),
    ("/img/wii.webp", "image/webp", include_bytes!("../web/img/wii.webp")),
    ("/img/pico8.webp", "image/webp", include_bytes!("../web/img/pico8.webp")),
];

/// A browser let in: its cookie, what it is ("Safari · iPhone") and when, in seconds of this server.
struct Session {
    token: String,
    browser: String,
    at: u64,
}

/// Something that happened since the screen opened, for the page's Dziennik.
struct Event {
    at: u64,
    kind: &'static str,
    sys: String,
    file: String,
    how: String,
}

struct Web {
    code: String,
    games: PathBuf,
    /// The browsers let in.
    sessions: Mutex<Vec<Session>>,
    tries: AtomicU32,
    /// Reboot may only signal init and return. Keep the update lock until this server exits.
    pending_update: Mutex<Option<crate::update::AppliedUpdate>>,
    started: Instant,
    /// What happened since the screen opened, the newest last.
    events: Mutex<Vec<Event>>,
    /// The dumps each console's table knows by CRC, read once one is asked of.
    crcs: Mutex<HashMap<&'static str, HashSet<u32>>>,
    /// A long task (sold covers, say) and how far it is.
    job: Arc<Mutex<job::Job>>,
    /// The board's resources, sampled every second.
    stats: Arc<Mutex<stats::Stats>>,
    /// MCP server state, including its switch, token and changes.
    mcp: Mutex<mcp::Mcp>,
    /// Held while one of the lists under /data that are read, changed and written whole (matches, edits, hidden)
    /// changes, and while the games' tables are written from them: requests come in threads of their own.
    lists: Arc<Mutex<()>>,
}

impl Web {
    fn new(code: String, games: PathBuf) -> Web {
        Web {
            code,
            games,
            sessions: Mutex::new(Vec::new()),
            tries: AtomicU32::new(0),
            pending_update: Mutex::new(None),
            started: Instant::now(),
            events: Mutex::new(Vec::new()),
            crcs: Mutex::new(HashMap::new()),
            job: Arc::default(),
            stats: Arc::default(),
            mcp: Mutex::new(mcp::Mcp::at(data::root())),
            lists: Arc::default(),
        }
    }

    /// Seconds since the screen opened: the board's clock may not be set, so the page counts from its own.
    fn up(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    fn note(&self, kind: &'static str, sys: &str, file: &str, how: &str) {
        let mut events = self.events.lock().unwrap();
        events.push(Event { at: self.up(), kind, sys: sys.into(), file: file.into(), how: how.into() });
        let extra = events.len().saturating_sub(100);
        events.drain(..extra);
    }
}

pub fn run() -> Res<()> {
    let port = std::env::var("SOLD_WEB_PORT").ok().and_then(|p| p.parse().ok());
    let listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port.unwrap_or(80)))?;
    let address = mdns::address();
    if let Some(ip) = address
        && port.is_none()
    {
        mdns::answer(ip);
    }
    let games = crate::games::root();
    let code = format!("{:04}", u32::from_le_bytes(random()?) % 10000);
    let web = Arc::new(Web::new(code, games));
    web.mcp.lock().unwrap().load();
    stats::sample(web.stats.clone());
    say(&format!("ready {} {}", address.map_or("-".into(), |ip| ip.to_string()), web.code));
    // What an earlier run left half-uploaded: listing the card's folders waits for nobody.
    let games = web.games.clone();
    let _ = std::thread::Builder::new().spawn(move || {
        sweep_folders(&games, &data::saves());
    });
    // Its input closed: the WebUI screen is, or the frontend is gone.
    std::thread::Builder::new().spawn(|| {
        let _ = io::copy(&mut io::stdin(), &mut io::sink());
        quit();
    })?;
    accept_loop(&listener, &web, MOST_CONNECTIONS);
    Ok(())
}

/// A place among the connections being served, given back when the connection ends.
struct Slot(Arc<AtomicUsize>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Serves each connection in a thread of its own, at most `most` at a time: one over that is closed at once.
fn accept_loop(listener: &TcpListener, web: &Arc<Web>, most: usize) {
    let open = Arc::new(AtomicUsize::new(0));
    // A pause where trying again at once would only fail again, in a loop that takes a core.
    let pause = || std::thread::sleep(Duration::from_millis(200));
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(stream) => stream,
            Err(e) => {
                eprintln!("sold web: accept: {e}");
                pause();
                continue;
            }
        };
        if open.fetch_add(1, Ordering::AcqRel) >= most {
            open.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        let (web, slot) = (web.clone(), Slot(open.clone()));
        // A thread the system will not give closes its connection (the closure goes with its stream and slot),
        // where thread::spawn would stop the server in the middle of someone's upload.
        let spawned = std::thread::Builder::new().spawn(move || {
            let _slot = slot;
            if let Err(e) = serve(&web, stream) {
                eprintln!("sold web: {e}");
            }
        });
        if let Err(e) = spawned {
            eprintln!("sold web: no thread for a connection: {e}");
            pause();
        }
    }
}

/// Ends the server. The files of the uploads still streaming go first: they are dot files the panel never
/// lists and `safe` never lets it name, so nothing else would remove them.
fn quit() -> ! {
    // Held until the process ends, so that no upload starts a new file meanwhile.
    let _parts = PARTS.discard();
    std::process::exit(0)
}

/// Removes the temporaries that earlier runs left in the card's console folders and unsorted/, and in each
/// game's folder under the saves (data::sweep); how many it removed.
fn sweep_folders(games: &Path, saves: &Path) -> usize {
    let folders = |dir: &Path| -> Vec<PathBuf> {
        let entries = fs::read_dir(dir).into_iter().flatten().flatten();
        entries.filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()
    };
    let mut removed = 0;
    for dir in folders(games) {
        let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if console_of(name).is_some() || name == UNSORTED {
            removed += data::sweep(&dir);
        }
    }
    for console in folders(saves) {
        let sys = console.file_name().and_then(|n| n.to_str()).unwrap_or("");
        for game in folders(&console) {
            let name = game.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !data::shared_save(sys, name) {
                removed += data::sweep(&game);
            }
        }
    }
    removed
}

/// The temporary files of the uploads in flight, by path: each is renamed over its game when whole, or removed
/// when it fails, and `quit` removes those that are neither yet.
struct Parts(Mutex<Vec<PathBuf>>);

static PARTS: Parts = Parts(Mutex::new(Vec::new()));

/// One upload's temporary, listed until this goes.
struct Part<'a> {
    parts: &'a Parts,
    path: PathBuf,
}

impl Parts {
    fn list(&self) -> MutexGuard<'_, Vec<PathBuf>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A new temporary in a folder (data::temporary), listed before anyone else can look.
    fn begin(&self, dir: &Path) -> io::Result<(Part<'_>, fs::File)> {
        let mut list = self.list();
        let (path, file) = data::temporary(dir, 0o644)?;
        list.push(path.clone());
        Ok((Part { parts: self, path }, file))
    }

    /// Removes the files of all of them, and hands back the list still locked.
    fn discard(&self) -> MutexGuard<'_, Vec<PathBuf>> {
        let mut list = self.list();
        for path in list.drain(..) {
            let _ = fs::remove_file(path);
        }
        list
    }
}

impl Drop for Part<'_> {
    fn drop(&mut self) {
        self.parts.list().retain(|path| *path != self.path);
    }
}

fn random<const N: usize>() -> Res<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new().fill(&mut bytes).map_err(|_| "no random numbers")?;
    Ok(bytes)
}

/// A line for the frontend.
fn say(line: &str) {
    let mut out = io::stdout().lock();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
}

/// One connection, from its request to its close.
fn serve(web: &Web, mut stream: TcpStream) -> Res<()> {
    stream.set_write_timeout(Some(IDLE))?;
    let result = handle(web, &mut stream);
    finish(&mut stream, DISCARD_BYTES, DISCARD_WITHIN);
    result
}

/// How much a client may go on sending after it has been answered, and for how long.
const DISCARD_BYTES: usize = 4 << 20;
const DISCARD_WITHIN: Duration = Duration::from_secs(2);

/// Closes the connection after its answer, as a browser can show the answer. The end of our side is told, and
/// what the client still sends is read and dropped, up to `most` bytes and a time: the body of a request that
/// was refused before it was read (no room on the card, a file of a kind the console does not take) is still
/// on its way, and a connection closed with unread data is reset, which can take the answer away with it.
/// Returns how much was dropped.
fn finish(stream: &mut TcpStream, most: usize, within: Duration) -> usize {
    if stream.shutdown(Shutdown::Write).is_err() {
        return 0;
    }
    let until = Instant::now() + within;
    let (mut buf, mut dropped) = ([0; 16 << 10], 0);
    while dropped < most {
        let Some(left) = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else { break };
        if stream.set_read_timeout(Some(left)).is_err() {
            break;
        }
        match stream.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => dropped += n,
        }
    }
    dropped
}

/// The request, and its answer.
fn handle(web: &Web, stream: &mut TcpStream) -> Res<()> {
    let req = match Request::read(stream) {
        Ok(Some(req)) => req,
        Ok(None) => return Ok(()),
        // The browser is told, where it would only see the connection drop.
        Err(e) if e.kind() == io::ErrorKind::InvalidData => return Ok(failed(stream, 431, TOO_LONG)?),
        Err(e) => return Err(e.into()),
    };
    if req.method == "GET"
        && let Some(&(_, kind, bytes)) = PAGE.iter().find(|(path, ..)| *path == req.path)
    {
        return Ok(cached(stream, &req, kind, bytes, &format!("{:016x}", fnv(bytes)))?);
    }
    // The console's language (Ustawienia › System › Język) and its screen, for the page before it
    // logs in too.
    if (req.method.as_str(), req.path.as_str()) == ("GET", "/lang.js") {
        let lang = lang_js(data::setting("system.lang").as_deref(), handheld());
        return Ok(send(stream, 200, "text/javascript; charset=utf-8", "", lang.as_bytes())?);
    }
    // MCP clients authenticate with a separate token.
    if req.path == "/mcp" {
        return Ok(mcp::serve(web, &req, stream)?);
    }
    if !req.path.starts_with("/api/") {
        return Ok(failed(stream, 404, "Nie ma takiej strony")?);
    }
    if (req.method.as_str(), req.path.as_str()) == ("POST", "/api/login") {
        return login(web, &req, stream);
    }
    if !web.let_in(&req) {
        let message = if handheld() { "Wpisz kod z ekranu konsoli" } else { "Wpisz kod z ekranu telewizora" };
        return Ok(failed(stream, 401, message)?);
    }
    let answer = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/state") => Ok(state(web, &req)),
        ("GET", "/api/game") => game(web, &req),
        ("POST", "/api/game/edit") => {
            req.form_capped(stream, MOST_EDIT_FORM, FORM_WITHIN).and_then(|f| game_edit(web, &f))
        }
        ("GET", "/api/mcp") => Ok(mcp::page_state(web)),
        ("POST", "/api/mcp") => req.form(stream).and_then(|f| mcp::page_do(web, &f)),
        ("GET", "/api/saves.tar") => return Ok(saves_tar(stream)?),
        ("GET", "/api/cover") => return Ok(cover(web, &req, stream)?),
        ("PUT", "/api/cover") => cover_put(web, &req, stream),
        ("POST", "/api/cover/remove") => req.form(stream).and_then(|f| cover_remove(web, &f)),
        ("GET", "/api/saves") => saves::list(&req),
        ("GET", "/api/frame") => return Ok(saves::frame(&req, stream)?),
        ("GET", "/api/save") => return Ok(saves::get(&req, stream)?),
        ("PUT", "/api/save") => saves::put(&req, stream),
        ("POST", "/api/save/delete") => req.form(stream).and_then(|f| saves::delete(&f)),
        ("GET", "/api/activity") => Ok(activity()),
        ("GET", "/api/ra/overview") => Ok(crate::ra::overview(&ra_hashes(web))),
        ("GET", "/api/ra/set") => ra_set(web, &req),
        ("GET", "/api/ra/history") => Ok(crate::ra::history(&ra_hashes(web))),
        ("GET", "/api/find") => find(&req),
        ("POST", "/api/match") => req.form(stream).and_then(|f| matched(web, &f)),
        ("POST", "/api/job") => req.form(stream).and_then(|f| job::start(web, &f)),
        ("GET", "/api/job") => Ok(job::state(web)),
        ("GET", "/api/pads") => Ok(pads()),
        ("GET", "/api/stats") => Ok(stats::json(web)),
        ("POST", "/api/setting") => req.form(stream).and_then(|f| setting(&f)),
        ("GET", "/api/fs") => files::list(web, &req),
        ("GET", "/api/fs/get") => return Ok(files::get(web, &req, stream)?),
        // The same, for the many paths that do not fit a header: the fields in a form, as the query holds them.
        ("POST", "/api/fs/get") => {
            let query = match req.form_capped(stream, MOST_PATHS_FORM, PATHS_FORM_WITHIN) {
                Ok(query) => query,
                Err((status, why)) => return Ok(failed(stream, status, &why)?),
            };
            let get = Request { method: "GET".into(), path: req.path.clone(), query, headers: req.headers.clone(), rest: Vec::new() };
            return Ok(files::get(web, &get, stream)?);
        }
        ("POST", "/api/fs/rename") => req.form(stream).and_then(|f| files::rename(web, &f)),
        ("POST", "/api/fs/move") => req.form(stream).and_then(|f| files::shift(web, &f)),
        ("POST", "/api/fs/delete") => req.form(stream).and_then(|f| files::delete(web, &f)),
        ("POST", "/api/fs/mkdir") => req.form(stream).and_then(|f| files::mkdir(web, &f)),
        ("PUT", "/api/upload") => upload(web, &req, stream),
        ("POST", "/api/move") => req.form(stream).and_then(|f| moved(web, &f)),
        ("POST", "/api/delete") => req.form(stream).and_then(|f| delete(web, &f)),
        ("POST", "/api/fav") => req.form(stream).and_then(|f| fav(&f)),
        ("POST", "/api/hide") => req.form(stream).and_then(|f| hide(web, &f)),
        ("PUT", "/api/update") => system_update(web, &req, stream),
        ("POST", "/api/cloud") => req.form(stream).and_then(|f| link(&f)),
        ("POST", "/api/cloud/unlink") => unlink(),
        ("POST", "/api/ra") => req.form(stream).and_then(|f| ra_login(web, &f)),
        ("POST", "/api/ra/logout") => ra_logout(web),
        ("POST", "/api/reboot") => reboot(),
        _ => Err((404, "Nie ma takiej strony".into())),
    };
    match answer {
        Ok(body) => send(stream, 200, "application/json", "", body.as_bytes())?,
        Err((status, message)) => failed(stream, status, &message)?,
    }
    Ok(())
}

impl Web {
    fn let_in(&self, req: &Request) -> bool {
        req.cookie("sol").is_some_and(|token| self.sessions.lock().unwrap().iter().any(|s| s.token == token))
    }
}

/// The code from the TV, or the handheld's screen: a cookie for the browser, and the frontend told.
fn login(web: &Web, req: &Request, stream: &mut TcpStream) -> Res<()> {
    // An attempt is counted before its code is read: counted after, a client could send the headers of hundreds
    // of logins first and a code on each later, and all would have passed the limit.
    if web.tries.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |t| (t < TRIES).then_some(t + 1)).is_err() {
        let message = if handheld() {
            "Za dużo prób. Otwórz WebUI na konsoli jeszcze raz: będzie nowy kod."
        } else {
            "Za dużo prób. Otwórz WebUI na telewizorze jeszcze raz: będzie nowy kod."
        };
        return Ok(failed(stream, 429, message)?);
    }
    let form = match req.form_capped(stream, MOST_FORM, LOGIN_BODY) {
        Ok(form) => form,
        Err((status, why)) => return Ok(failed(stream, status, &why)?),
    };
    if form.get("code").map(|c| c.trim()) != Some(&web.code) {
        let message =
            if handheld() { "To nie ten kod. Sprawdź go na konsoli." } else { "To nie ten kod. Sprawdź go na telewizorze." };
        return Ok(failed(stream, 401, message)?);
    }
    // The right code costs nothing.
    web.tries.fetch_sub(1, Ordering::Relaxed);
    let token: String = random::<16>()?.iter().map(|b| format!("{b:02x}")).collect();
    let who = browser(req.header("user-agent").unwrap_or(""));
    web.sessions.lock().unwrap().push(Session { token: token.clone(), browser: who.clone(), at: web.up() });
    web.note("client", "", &who, "");
    say(&format!("client {who}"));
    let cookie = format!("Set-Cookie: sol={token}; Path=/; HttpOnly; SameSite=Strict\r\n");
    Ok(send(stream, 200, "application/json", &cookie, b"{}")?)
}

/// "Safari · iPhone", from a browser's User-Agent.
fn browser(agent: &str) -> String {
    let device = [("iPhone", "iPhone"), ("iPad", "iPad"), ("Android", "Android"), ("Windows", "Windows")]
        .into_iter()
        .chain([("Macintosh", "Mac"), ("CrOS", "Chromebook"), ("Linux", "Linux")])
        .find(|(key, _)| agent.contains(key))
        .map_or("", |(_, name)| name);
    let name = [("Edg", "Edge"), ("OPR", "Opera"), ("SamsungBrowser", "Samsung Internet"), ("Firefox", "Firefox")]
        .into_iter()
        .chain([("FxiOS", "Firefox"), ("CriOS", "Chrome"), ("Chrome", "Chrome"), ("Safari", "Safari")])
        .find(|(key, _)| agent.contains(key))
        .map_or("", |(_, name)| name);
    match (name, device) {
        ("", "") => "Przeglądarka".into(),
        (one, "") | ("", one) => one.into(),
        (name, device) => format!("{name} · {device}"),
    }
}

// ---------- The games on the card ----------

/// External BIOS images for systems with a built-in replacement.
fn is_bios(file: &str) -> bool {
    let f = file.to_lowercase();
    (f.starts_with("scph") && f.ends_with(".bin"))
        || ["openbios.bin", "gba_bios.bin", "gb_bios.bin", "gbc_bios.bin"].contains(&f.as_str())
}

/// Where a file goes on the card, and how that was known.
#[derive(Debug, PartialEq)]
enum Place {
    Console(&'static str, &'static str),
    Track,
    /// A later part of a .rar set, beside its first in this console's folder.
    Part(&'static str),
    Bios,
    Unsorted,
}

/// Why a BIOS stays off the card: the page's own words (sold/web/panel.js).
const BIOS: &str = "To BIOS, a Sol go nie potrzebuje: plik nie trafił na kartę.";

/// Why a disc in an archive stays off the card: a game reads its disc sector by sector, which a
/// compressed archive cannot give (sold/web/panel.js has these words).
const ARCHIVED_DISC: &str = "Rozpakuj obraz płyty i wgraj .iso, .chd, .gcm, .rvz albo .cue z .bin.";

/// A large DS card is mapped from its file and must be unpacked.
const NDS_FILES: &str = "Wgraj rozpakowany plik Nintendo DS (.nds lub .srl).";

fn check_destination(sys: &str, file: &str) -> Result<(), (u16, String)> {
    if data::shared_save(sys, stem(file)) {
        let reason = if sys == "psp" {
            "Ta nazwa jest zarezerwowana dla PSP. Zmień nazwę pliku gry."
        } else {
            "Ta nazwa jest zarezerwowana dla GameCube. Zmień nazwę pliku gry."
        };
        return Err((400, reason.into()));
    }
    if sys == "xbox" && !matches!(extension(file).as_str(), "xbe" | "iso" | "xiso") {
        return Err((415, "Xbox obsługuje tylko pliki .xbe oraz obrazy .iso i .xiso.".into()));
    }
    if sys == "ps2" && !matches!(extension(file).as_str(), "iso" | "chd" | "elf") {
        return Err((415, "PS2 obsługuje tylko pliki .iso, .chd i .elf.".into()));
    }
    if sys == "psp" && extension(file) != "iso" {
        return Err((415, "PSP obsługuje tylko obrazy .iso.".into()));
    }
    if sys == "nds" && !crate::games::is_game(&["nds", "srl"], file) {
        return Err((415, NDS_FILES.into()));
    }
    if archive::is_archive(file) && archive::extensions(sys).is_none() {
        return Err((415, ARCHIVED_DISC.into()));
    }
    if sys == "dc" && extension(file) != "chd" {
        return Err((415, "Dreamcast obsługuje tylko obrazy .chd.".into()));
    }
    if sys == "segacd" && !matches!(extension(file).as_str(), "scd" | "iso" | "bin" | "img") {
        return Err((415, "Sega CD obsługuje ścieżki danych .scd, .iso, .bin i .img.".into()));
    }
    if sys == "pcecd" && !matches!(extension(file).as_str(), "pcecd" | "iso") {
        return Err((415, "PC Engine CD obsługuje ścieżki danych .pcecd i .iso.".into()));
    }
    if sys == "saturn" && !matches!(extension(file).as_str(), "iso" | "bin" | "chd") {
        return Err((415, "Sega Saturn obsługuje tylko obrazy .iso, .bin i .chd.".into()));
    }
    if sys == "gamecube" && !matches!(extension(file).as_str(), "gcm" | "rvz" | "iso") {
        return Err((415, "GameCube obsługuje tylko obrazy .gcm, .rvz i .iso.".into()));
    }
    Ok(())
}

fn place(games: &Path, file: &str) -> Place {
    if is_bios(file) {
        return Place::Bios;
    }
    // Keep adapter firmware and MSU streams beside the cartridge without
    // advertising these files as playable games to the card scanner.
    let lower = file.to_ascii_lowercase();
    if lower == "sgb.rom" {
        return Place::Console("gb", "rozszerzeniu");
    }
    if matches!(lower.as_str(), "sufami.rom" | "bsx.rom" | "st010.rom" | "st011.rom" | "st018.rom" | "dsp3.rom" | "dsp4.rom")
        || lower.ends_with(".slot-b") || lower.ends_with(".msu")
        || lower.strip_suffix(".pcm").and_then(|s| s.rsplit_once('-')).is_some_and(|(_, n)| n.parse::<u16>().is_ok())
    {
        return Place::Console("snes", "rozszerzeniu");
    }
    if let Some(first) = archive::first_volume(file) {
        let beside = CONSOLES.iter().find(|&&(sys, ..)| folder(games, sys).is_some_and(|dir| games.join(dir).join(&first).is_file()));
        return beside.map_or(Place::Unsorted, |&(sys, ..)| Place::Part(sys));
    }
    let ext = extension(file);
    // Shared extensions need a header check after the upload (place_disc).
    if ["o", "iso", "img", "mdf", "chd", "rvz"].contains(&ext.as_str()) {
        return Place::Unsorted;
    }
    if ext == "bin" {
        // A disc's track, when a .cue on the card names it (in any case: the card does not tell `Game.bin` from
        // `GAME.BIN`) or its name says so.
        let cues = folder(games, "ps1").into_iter().map(|d| games.join(d)).chain([games.join(UNSORTED)]);
        let named = cues.flat_map(|d| files(&d).into_iter().map(move |(f, _)| d.join(f))).any(|f| {
            extension(&f.to_string_lossy()) == "cue" && track_names(&f).iter().any(|t| t.eq_ignore_ascii_case(file))
        });
        return if named || file.to_lowercase().contains("(track ") { Place::Track } else { Place::Unsorted };
    }
    // A console's own extension before one it also reads: a .gbc to the Game Boy Color.
    let of = |first: bool| CONSOLES.iter().find(|(_, _, exts)| crate::games::is_game(if first { &exts[..1] } else { exts }, file));
    match of(true).or_else(|| of(false)) {
        Some(&(sys, ..)) if !data::shared_save(sys, stem(file)) => Place::Console(sys, "rozszerzeniu"),
        _ => Place::Unsorted,
    }
}

/// Where an archive that has just arrived in unsorted/ goes, by what is in it: to the console whose
/// game it holds. One holding a disc is refused and removed; one holding neither stays for a console
/// to be chosen.
fn place_archive(games: &Path, file: &str) -> Result<Place, (u16, String)> {
    let path = games.join(UNSORTED).join(file);
    let Ok(members) = archive::members(&path) else { return Ok(Place::Unsorted) };
    let holds = |exts: &[&str]| members.iter().any(|m| crate::games::is_game(exts, m.file_name()));
    let carts = || CONSOLES.iter().filter(|(sys, ..)| archive::extensions(sys).is_some());
    // A .bin is a Mega Drive cartridge as often as a disc's track or anything else's dump, so it does not
    // decide a console (a Mega Drive's own .md, .gen and .smd do).
    // A .o can be an unrelated object file. Only a loose BLL image is probed here.
    fn decisive<'a>(exts: &[&'a str]) -> Vec<&'a str> {
        exts.iter().copied().filter(|e| !matches!(*e, "bin" | "o")).collect()
    }
    if let Some(&(sys, ..)) =
        carts().find(|(_, _, exts)| holds(&exts[..1])).or_else(|| carts().find(|(_, _, exts)| holds(&decisive(exts))))
    {
        let dir = games.join(folder(games, sys).unwrap_or_default());
        let parts = archive::later_volumes(&path);
        fs::create_dir_all(&dir).and_then(|_| fs::rename(&path, dir.join(file))).map_err(|e| (500, e.to_string()))?;
        follow_parts(parts, &dir);
        return Ok(Place::Console(sys, "archiwum"));
    }
    if holds(&["nds", "srl"]) {
        let _ = fs::remove_file(&path);
        return Err((415, NDS_FILES.into()));
    }
    if holds(&["scd", "pcecd", "cue", "chd", "pbp", "iso", "img", "m3u", "mdf", "gcm", "rvz"]) {
        let _ = fs::remove_file(&path);
        return Err((415, ARCHIVED_DISC.into()));
    }
    Ok(Place::Unsorted)
}

/// The later parts of a .rar set, waiting in unsorted/, to where their first part went.
fn follow_parts(parts: Vec<PathBuf>, dir: &Path) {
    for part in parts {
        if let Some(name) = part.file_name().filter(|name| fs::rename(&part, dir.join(name)).is_ok()) {
            say(&format!("track {}", name.to_string_lossy()));
        }
    }
}

/// Only the first two sectors distinguish these add-ons. A shared suffix
/// alone cannot identify a track or a Mega Drive cartridge.
fn addon(path: &Path) -> Option<&'static str> {
    let mut file = fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let mut header = [0; 0x840];
    if size < 0x400 {
        return None;
    }
    let len = size.min(header.len() as u64) as usize;
    file.read_exact(&mut header[..len]).ok()?;
    let sega = |at: usize| header[at..].starts_with(b"SEGADISCSYSTEM");
    match extension(path.file_name()?.to_str()?).as_str() {
        "iso" | "img" | "bin" if size % 2048 == 0 && sega(0) => Some("segacd"),
        "bin" | "img" if size % 2352 == 0 && (sega(16) || sega(24)) => Some("segacd"),
        "iso" if size % 2048 == 0 && header[0x820..].starts_with(b"PC Engine CD-ROM SYSTEM") => Some("pcecd"),
        "bin" if (0x802..=0x40_0000).contains(&size) && size % 2 == 0
            && (header[0x100..0x110].windows(3).any(|s| s == b"32X") || &header[0x3c0..0x3c4] == b"MARS") => Some("mars"),
        _ => None,
    }
}

/// PlayStation, PSP, Saturn, GameCube and Dreamcast share extensions. Check the image before
/// moving it, including RVZ which can also contain a Wii disc.
fn place_disc(games: &Path, file: &str) -> Result<Place, (u16, String)> {
    let path = games.join(UNSORTED).join(file);
    let sys = match extension(file).as_str() {
        "o" => {
            let mut bll = [0; 11];
            let header = fs::File::open(&path).is_ok_and(|mut f| f.read_exact(&mut bll).is_ok());
            let start = u64::from(u16::from_be_bytes([bll[2], bll[3]]));
            let size = u64::from(u16::from_be_bytes([bll[4], bll[5]]));
            if !header || bll[..2] != [0x80, 8] || &bll[6..10] != b"BS93"
                || start >= 0xfc00 || start + size > 65536 + 10 || !path.metadata().is_ok_and(|m| m.len() == size)
            {
                return Ok(Place::Unsorted);
            }
            "lynx"
        }
        "iso" if crate::serial::xbox(&path) => "xbox",
        "iso" | "chd" if crate::serial::ps2_program(&path).is_some() => "ps2",
        "chd" if crate::serial::dreamcast(&path).is_some() => "dc",
        "iso" | "bin" | "chd" if fs::File::open(&path).is_ok_and(disc::is_saturn) => "saturn",
        "chd" => "ps1",
        "iso" if crate::serial::psp(&path).is_some() => "psp",
        "iso" | "rvz" if disc::gamecube::Disc::open(&path).is_ok() => "gamecube",
        "iso" | "img" | "mdf" | "bin" if crate::serial::ps1(&path).is_some() => "ps1",
        "iso" | "img" | "bin" => match addon(&path) {
            Some(sys) => sys,
            None => return Ok(Place::Unsorted),
        },
        _ => return Ok(Place::Unsorted),
    };
    if data::shared_save(sys, stem(file)) {
        return Ok(Place::Unsorted);
    }
    let dir = games.join(folder(games, sys).unwrap_or_default());
    fs::create_dir_all(&dir).and_then(|_| fs::rename(&path, dir.join(file))).map_err(|e| (500, e.to_string()))?;
    Ok(Place::Console(sys, "zawartości"))
}

/// Free and all bytes where the games are.
fn space(dir: &Path) -> (u64, u64) {
    let Ok(path) = CString::new(dir.as_os_str().as_bytes()) else { return (0, 0) };
    // SAFETY: statvfs fills the struct it is given.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut st) } != 0 {
        return (0, 0);
    }
    let block = st.f_frsize as u64;
    (st.f_bavail as u64 * block, st.f_blocks as u64 * block)
}

/// The bytes of the files under a folder.
fn used(dir: &Path) -> u64 {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| match e.metadata() {
            Ok(m) if m.is_dir() => used(&e.path()),
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

// ---------- Answers ----------

/// Everything the page shows.
/// lang.js: the page's language, English when the console's is, else Polish; and whether the
/// console is a handheld, whose WebUI screen is its own rather than the TV's.
fn lang_js(setting: Option<&str>, handheld: bool) -> String {
    format!("const LANG = '{}';\nconst HANDHELD = {handheld};\n", if setting == Some("en") { "en" } else { "pl" })
}

/// Whether the console is a handheld (FORM=handheld in /etc/sol-board, as solui's device.rs reads
/// it): what the page and its errors say is on its screen, not the TV's.
fn handheld() -> bool {
    fs::read_to_string("/etc/sol-board").is_ok_and(|t| t.lines().any(|l| l.trim() == "FORM=handheld"))
}

/// How a game is known: by its file alone (a PICO-8 cartridge), by what one chose, not at all, by its disc,
/// by its dump's CRC, by a dump's exact name, or only by a name that lost its tags, which is worth checking.
fn how_known(web: &Web, sys: &'static str, file: &str, known: Option<&BTreeMap<String, String>>) -> &'static str {
    let fact = |column: &str| known.and_then(|k| k.get(column)).map_or("", String::as_str);
    match () {
        () if sys == "pico8" => "cart",
        () if fact("chosen") == "1" => "chosen",
        () if fact("name").is_empty() => "none",
        () if matches!(sys, "ps1" | "ps2" | "psp" | "xbox" | "saturn" | "gamecube" | "dc" | "segacd" | "pcecd") => "disc",
        () if stem(file) == fact("name") => "named",
        () if u32::from_str_radix(fact("crc"), 16).is_ok_and(|crc| web.knows_crc(sys, crc)) => "crc",
        () => "name",
    }
}

impl Web {
    fn knows_crc(&self, sys: &'static str, crc: u32) -> bool {
        self.crcs.lock().unwrap().entry(sys).or_insert_with(|| table_crcs(sys)).contains(&crc)
    }
}

/// The CRCs in a console's table (sold/gamedb: a dump's crc column, several apart by spaces).
fn table_crcs(sys: &str) -> HashSet<u32> {
    let text = fs::read_to_string(crate::gamedb::tables().join(format!("{sys}.tsv"))).unwrap_or_default();
    let mut lines = text.lines().filter(|l| !l.starts_with('#'));
    let at = lines.next().and_then(|head| head.split('\t').position(|c| c == "crc"));
    let Some(at) = at else { return HashSet::new() };
    lines.filter_map(|l| l.split('\t').nth(at)).flat_map(|c| c.split(' ')).filter_map(|c| u32::from_str_radix(c, 16).ok()).collect()
}

/// A console folder's box art, by the game's file name without its extension: the picture's time, and
/// whether it is one's own (sold covers notes what it fetched in media/fetched.tsv).
fn pictures(media: &Path) -> HashMap<String, (u64, bool)> {
    let fetched = fs::read_to_string(media.join("fetched.tsv")).unwrap_or_default();
    let fetched: HashSet<&str> = fetched.lines().filter_map(|l| l.strip_prefix("boxart\t")?.split('\t').next()).collect();
    let boxart = fs::read_dir(media.join("boxart")).into_iter().flatten().flatten();
    boxart.filter_map(|e| {
        let name = e.file_name().into_string().ok()?;
        let (stem, ext) = name.rsplit_once('.')?;
        if name.starts_with('.') || !["png", "webp"].contains(&ext) {
            return None;
        }
        let time = e.metadata().ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
        Some((stem.to_owned(), (time.max(1), !fetched.contains(stem))))
    }).collect()
}

fn state(web: &Web, req: &Request) -> String {
    let (mut games, unsorted) = scan(&web.games);
    // The PlayStation's games kept in a folder each (Folder/File).
    games.extend(disc_folders(&web.games));
    let (free, total) = space(&web.games);
    let mut out = String::from("{\"games\":[");
    let mut tables: BTreeMap<String, BTreeMap<String, BTreeMap<String, String>>> = BTreeMap::new();
    let mut arts: BTreeMap<String, HashMap<String, (u64, bool)>> = BTreeMap::new();
    let (favs, hidden) = (favourites(), listed("hidden"));
    let cloud = cloud::Config::load().ok().flatten().map(|c| c.url);
    let kept = saves::all(cloud.is_some());
    let written = crate::gamedb::edits(&crate::gamedb::edits_path());
    let (mcp_on, mcp_wait) = mcp::waiting(web);
    let mut cloud_wait = 0;
    for (i, g) in games.iter().enumerate() {
        let comma = if i > 0 { "," } else { "" };
        // What the console's tables know of it (sold games), its title by the name they know.
        let known = tables.entry(g.dir.clone()).or_insert_with(|| known(&web.games.join(&g.dir))).get(&g.file);
        let fact = |column: &str| known.and_then(|k| k.get(column)).map_or("", String::as_str);
        // Unknown to the tables, a game in a folder of its own is the folder's name.
        let file_name = g.file.split_once('/').map_or(&g.file[..], |(folder, _)| folder);
        let name = if fact("name").is_empty() { file_name } else { fact("name") };
        let shown = if fact("title").is_empty() { title(name) } else { fact("title").to_owned() };
        let stem = stem(&g.file);
        let fav = favs.iter().any(|(s, n)| s == g.sys && n == stem);
        let hide = hidden.iter().any(|(s, n)| s == g.sys && n == stem);
        let art = arts.entry(g.dir.clone()).or_insert_with(|| pictures(&web.games.join(&g.dir).join("media")));
        // A PICO-8 cartridge's picture is the file itself.
        let (time, own) = art.get(stem).copied().unwrap_or((u64::from(g.file.to_lowercase().ends_with(".p8.png")), false));
        let save = kept.get(&(g.sys.to_owned(), stem.to_owned()));
        cloud_wait += save.map_or(0, |s| s.waiting);
        // A game in a folder of its own is the folder, its discs and their tracks, not the playlist found in it.
        let size = g.file.split_once('/').map_or(g.size, |(folder, _)| used(&web.games.join(&g.dir).join(folder)));
        out += &format!(
            "{comma}{{\"sys\":{},\"dir\":{},\"file\":{},\"title\":{},\"size\":{},\"name\":{},\"year\":{},\"developer\":{},\
             \"publisher\":{},\"genre\":{},\"players\":{},\"fav\":{fav},\"hidden\":{hide},\"how\":{},\"about\":{},\"ra\":{},\
             \"edited\":{},\"cover\":{time},\"own\":{own},\"played\":{},\"qr\":{},\"sram\":{},\"states\":{},\"wait\":{}}}",
            q(g.sys),
            q(&g.dir),
            q(&g.file),
            q(&shown),
            size,
            q(fact("name")),
            q(fact("year")),
            q(fact("developer")),
            q(fact("publisher")),
            q(fact("genre")),
            q(fact("players")),
            q(how_known(web, g.sys, &g.file, known)),
            !fact("about").is_empty(),
            !fact("ra").is_empty(),
            written.contains_key(&(g.sys.to_owned(), stem.to_owned())),
            save.map_or(0, |s| s.played),
            save.is_some_and(|s| s.qr),
            save.map_or(0, |s| s.sram),
            save.map_or(0, |s| s.states),
            save.map_or(0, |s| s.waiting),
        );
    }
    out += "],\"unsorted\":[";
    for (i, (file, size)) in unsorted.iter().enumerate() {
        out += &format!("{}{{\"file\":{},\"size\":{size}}}", if i > 0 { "," } else { "" }, q(file));
    }
    let games_size: u64 = games.iter().map(|g| g.file.split_once('/').map_or(g.size, |(folder, _)| used(&web.games.join(&g.dir).join(folder)))).sum();
    let media_size: u64 = CONSOLES.iter().filter_map(|&(sys, ..)| folder(&web.games, sys)).map(|d| used(&web.games.join(d).join("media"))).sum();
    let board = fs::read_to_string("/proc/device-tree/model").unwrap_or_default();
    let net = wifi::joined();
    let me = req.cookie("sol").unwrap_or("");
    let browsers: Vec<String> = web.sessions.lock().unwrap().iter().map(|s| {
        format!("{{\"name\":{},\"at\":{},\"me\":{}}}", q(&s.browser), s.at, s.token == me)
    }).collect();
    let events: Vec<String> = web.events.lock().unwrap().iter().map(|e| {
        format!("{{\"at\":{},\"kind\":{},\"sys\":{},\"file\":{},\"how\":{}}}", e.at, q(e.kind), q(&e.sys), q(&e.file), q(&e.how))
    }).collect();
    let gamecube_card = data::saves().join("gamecube/card-a.raw").is_file();
    let tv = |key: &str| data::setting(key).as_deref() != Some("off");
    out += &format!(
        "],\"free\":{free},\"total\":{total},\"gamesSize\":{games_size},\"mediaSize\":{media_size},\"savesSize\":{},\"version\":{},\
         \"pspStick\":{},\"gamecubeCard\":{gamecube_card},\"board\":{},\"wifi\":{},\"address\":{},\"cloud\":{},\"cloudWait\":{cloud_wait},\"ra\":{},\"raWait\":{},\"trial\":{},\
         \"mcpOn\":{mcp_on},\"mcpWait\":{mcp_wait},\"up\":{},\"browsers\":[{}],\"events\":[{}],\"tv\":{{\"wake\":{},\"sleep\":{},\"input\":{}}}}}",
        used(&data::saves()),
        q(env!("CARGO_PKG_VERSION")),
        data::saves().join("psp/memory-stick").is_dir(),
        q(board.trim_end_matches('\0')),
        net.as_ref().map_or("null".into(), |(ssid, _)| q(ssid)),
        mdns::address().map_or("null".into(), |ip| q(&ip.to_string())),
        cloud.as_deref().map_or("null".into(), q),
        ra_json(),
        crate::ra::waiting(),
        crate::update::on_trial(),
        web.up(),
        browsers.join(","),
        events.join(","),
        tv("tv.wake"),
        tv("tv.sleep"),
        tv("tv.input"),
    );
    out
}

/// The name a game is by in the request or form: its console's folder, its console and its file.
fn named_game<'a>(dir: Option<&'a String>, file: Option<&'a String>) -> Option<(&'a str, &'static str, &'a str)> {
    let dir = dir.and_then(|d| safe(d))?;
    Some((dir, console_of(dir)?, file.and_then(|f| game_file(f))?))
}

/// A game's description, which the table of games leaves out for its size.
fn game(web: &Web, req: &Request) -> Answer {
    let (dir, _, file) = named_game(req.query.get("dir"), req.query.get("file")).ok_or((400, "Nie ma takiej gry".to_owned()))?;
    let known = known(&web.games.join(dir));
    let about = known.get(file).and_then(|k| k.get("about")).map_or("", String::as_str);
    Ok(format!("{{\"about\":{}}}", q(about)))
}

/// What the owner writes over a game's facts on the page: the fields sent change, an empty one goes back to what
/// the tables say; reset takes all of them back.
fn game_edit(web: &Web, form: &BTreeMap<String, String>) -> Answer {
    let (_, sys, file) = named_game(form.get("dir"), form.get("file")).ok_or((400, "Nie ma takiej gry".to_owned()))?;
    let stem = stem(file);
    let _held = web.lists.lock().unwrap();
    let path = crate::gamedb::edits_path();
    let changes: Vec<(String, Option<String>)> = if form.contains_key("reset") {
        let was = crate::gamedb::edits(&path).remove(&(sys.to_owned(), stem.to_owned())).unwrap_or_default();
        was.into_keys().map(|f| (f, None)).collect()
    } else {
        let mut changes = Vec::new();
        for field in crate::gamedb::EDITABLE {
            if let Some(value) = form.get(field) {
                let value = mcp::checked_field(field, value).map_err(|why| (400, why))?;
                changes.push((field.to_owned(), (!value.is_empty()).then_some(value)));
            }
        }
        changes
    };
    crate::gamedb::write_edits(&path, sys, stem, &changes).map_err(|e| (500, e.to_string()))?;
    run_sold(&["games"])?;
    say("hidden");
    Ok("{}".into())
}

/// The sessions of the profile's activity log (activity beside its saves, the game host's): [end, seconds, console,
/// file name], 0 for an end the board's clock could not tell. The last 2000, oldest first.
fn activity() -> String {
    activity_in(&data::user_dir())
}

fn activity_in(profile: &Path) -> String {
    let text = fs::read_to_string(profile.join("activity")).unwrap_or_default();
    let line = |l: &str| {
        let mut f = l.split('\t');
        let (end, secs): (u64, u64) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?);
        Some(format!("[{end},{secs},{},{}]", q(f.next()?), q(f.next()?)))
    };
    let lines: Vec<String> = text.lines().filter_map(line).collect();
    format!("[{}]", lines[lines.len().saturating_sub(2000)..].join(","))
}

/// The card's games the tables have a RetroAchievements hash for: folder, file and hash.
fn ra_hashes(web: &Web) -> Vec<(String, String, String)> {
    let (mut games, _) = scan(&web.games);
    games.extend(disc_folders(&web.games));
    let mut tables: BTreeMap<String, BTreeMap<String, BTreeMap<String, String>>> = BTreeMap::new();
    games.iter().map(|g| {
        let known = tables.entry(g.dir.clone()).or_insert_with(|| known(&web.games.join(&g.dir)));
        let hash = known.get(&g.file).and_then(|k| k.get("ra")).cloned().unwrap_or_default();
        (g.dir.clone(), g.file.clone(), hash)
    }).collect()
}

/// A game's set for its page: {"state":"set","list":[...]}, "none" for a dump RetroAchievements has nothing
/// for, "unfetched" for one not asked yet.
fn ra_set(web: &Web, req: &Request) -> Answer {
    let (dir, sys, file) = named_game(req.query.get("dir"), req.query.get("file")).ok_or((400, "Nie ma takiej gry".to_owned()))?;
    Ok(crate::ra::set_json(sys, &web.games.join(dir).join(file)))
}

/// One of sold's own commands for the profile this panel works on: it would look the profile up for itself, and
/// the console may have been switched since this run did.
fn sold_command(exe: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new(exe);
    command.env("SOL_USER", data::user().to_string());
    command
}

/// sold's own commands, the way the frontend runs them: their output, or what they said went wrong.
fn run_sold(args: &[&str]) -> Result<String, (u16, String)> {
    let exe = std::env::current_exe().map_err(|e| (500, e.to_string()))?;
    let out = sold_command(exe).args(args).stdin(std::process::Stdio::null()).output().map_err(|e| (500, e.to_string()))?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        return Err((500, why.trim().trim_start_matches("sold: ").to_owned()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A console's table searched for words of a title, for Która to gra?
fn find(req: &Request) -> Answer {
    let sys = req.query.get("sys").filter(|s| CONSOLES.iter().any(|(id, ..)| id == s)).ok_or((400, "Nie ma takiej konsoli".to_owned()))?;
    let text = req.query.get("q").map_or("", String::as_str);
    let found = run_sold(&["games", "find", sys, text])?;
    let hits: Vec<String> = found.lines().filter_map(|l| l.strip_prefix("found ")).map(|l| {
        let mut f = l.split('\t');
        let mut next = || q(f.next().unwrap_or(""));
        format!("{{\"name\":{},\"year\":{},\"developer\":{},\"publisher\":{}}}", next(), next(), next(), next())
    }).collect();
    Ok(format!("[{}]", hits.join(",")))
}

/// What one says a game is: a table's name, "-" for none the tables know, nothing for what they find by
/// themselves again. The frontend's library follows.
fn matched(web: &Web, form: &BTreeMap<String, String>) -> Answer {
    let (_, sys, file) = named_game(form.get("dir"), form.get("file")).ok_or((400, "Nie ma takiej gry".to_owned()))?;
    let name = form.get("name").map_or("", String::as_str);
    let stem = stem(file);
    let _held = web.lists.lock().unwrap();
    if name.is_empty() { run_sold(&["games", "forget", sys, stem])? } else { run_sold(&["games", "choose", sys, stem, name])? };
    say("hidden");
    Ok("{}".into())
}

/// The pads connected over Bluetooth, each with its battery when it says it.
fn pads() -> String {
    let pads = crate::pad::connected().unwrap_or_default();
    let list: Vec<String> = pads.iter().map(|(name, battery)| {
        format!("{{\"name\":{},\"battery\":{}}}", q(name), battery.map_or("null".into(), |b| b.to_string()))
    }).collect();
    format!("[{}]", list.join(","))
}

/// A switch of the TV's settings from the page: the frontend keeps the settings, so it is told.
fn setting(form: &BTreeMap<String, String>) -> Answer {
    let key = form.get("key").map(String::as_str).filter(|k| ["tv.wake", "tv.sleep", "tv.input"].contains(k));
    let key = key.ok_or((400, "Nie ma takiego ustawienia".to_owned()))?;
    say(&format!("set {key} {}", u8::from(form.get("on").is_some_and(|v| v == "1"))));
    Ok("{}".into())
}

/// A console folder's media/games.tsv (sold games), by file: each game's
/// columns by their names on the first line.
fn known(folder: &Path) -> BTreeMap<String, BTreeMap<String, String>> {
    let text = fs::read_to_string(folder.join("media/games.tsv")).unwrap_or_default();
    // Only the lines before the column names are comments: a game's file name, the first column, may start with #.
    let mut lines = text.lines().skip_while(|l| l.starts_with('#') || l.trim().is_empty());
    let columns: Vec<String> = lines.next().map(|h| h.split('\t').map(String::from).collect()).unwrap_or_default();
    lines
        .filter(|l| !l.trim().is_empty())
        .map(|line| columns.iter().cloned().zip(line.split('\t').map(|f| f.trim().to_owned())).collect::<BTreeMap<_, _>>())
        .filter_map(|mut game| {
            // A hash is what names a file under /data/ra (games/<hash>.json): anything else is none.
            if game.get("ra").is_some_and(|hash| !crate::gamedb::is_ra_hash(hash)) {
                game.remove("ra");
            }
            Some((game.get("file")?.clone(), game))
        })
        .collect()
}

/// A game's box art from next to it on the card (sold covers, or one's
/// own), for the page; a PICO-8 cartridge's own picture when it has no other; 404 when it has none, and the
/// page draws its title instead.
fn cover(web: &Web, req: &Request, stream: &mut TcpStream) -> io::Result<()> {
    let dir = req.query.get("dir").and_then(|d| safe(d)).filter(|d| console_of(d).is_some());
    let file = req.query.get("file").and_then(|f| game_file(f));
    let (Some(dir), Some(file)) = (dir, file) else { return failed(stream, 404, "Nie ma takiej gry") };
    let stem = stem(file);
    let art = web.games.join(dir).join("media/boxart");
    let cart = web.games.join(dir).join(file);
    let found = [(art.join(format!("{stem}.png")), "image/png"), (art.join(format!("{stem}.webp")), "image/webp"), (cart, "image/png")];
    for (path, kind) in found {
        if path.ends_with(file) && !file.to_lowercase().ends_with(".p8.png") {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else { continue };
        let time = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
        let tag = format!("{:x}-{time:x}", meta.len());
        // The grid asks for every cover on every look at it: nothing is read for one it has already.
        if unchanged(req, &tag) {
            return cached(stream, req, kind, b"", &tag);
        }
        if let Ok(bytes) = fs::read(&path) {
            return cached(stream, req, kind, &bytes, &tag);
        }
    }
    failed(stream, 404, "Brak okładki")
}

/// A picture is one's own box art at most this big.
const MOST_COVER: u64 = 8 << 20;

/// The file's first bytes say what it is: the only pictures the console reads.
fn picture_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("webp")
    } else {
        None
    }
}

/// One's own box art: <console's folder>/media/boxart/<file name>.png or .webp, where solui looks first and
/// sold covers does not overwrite it.
fn cover_put(web: &Web, req: &Request, stream: &mut TcpStream) -> Answer {
    let (dir, _, file) = named_game(req.query.get("dir"), req.query.get("file")).ok_or((400, "Nie ma takiej gry".to_owned()))?;
    let length = req.header("content-length").and_then(|l| l.parse::<u64>().ok()).ok_or((411, "Brak długości pliku".to_owned()))?;
    if length > MOST_COVER {
        return Err((413, "Okładka może mieć najwyżej 8 MB".into()));
    }
    let mut bytes = Vec::with_capacity(length as usize);
    req.body(stream, length).read_to_end(&mut bytes).map_err(|e| (400, e.to_string()))?;
    let ext = picture_ext(&bytes).ok_or((415, "Konsola czyta okładki tylko w PNG i WebP".to_owned()))?;
    cover_write(web, dir, file, ext, &bytes)?;
    say("hidden");
    Ok("{\"own\":true}".into())
}

/// One's own box art on the card, in place of whatever the game had.
fn cover_write(web: &Web, dir: &str, file: &str, ext: &str, bytes: &[u8]) -> Result<(), (u16, String)> {
    let stem = stem(file);
    let media = web.games.join(dir).join("media");
    let art = media.join("boxart");
    data::replace(&art.join(format!("{stem}.{ext}")), bytes).map_err(|e| (500, e.to_string()))?;
    let other = if ext == "png" { "webp" } else { "png" };
    let _ = fs::remove_file(art.join(format!("{stem}.{other}")));
    unfetched(&media, stem);
    Ok(())
}

/// A picture sold covers fetched is no longer: media/fetched.tsv forgets it.
fn unfetched(media: &Path, stem: &str) {
    let path = media.join("fetched.tsv");
    let Ok(text) = fs::read_to_string(&path) else { return };
    let row = format!("boxart\t{stem}\t");
    if text.lines().any(|l| l.starts_with(&row)) {
        let kept: String = text.lines().filter(|l| !l.starts_with(&row)).map(|l| format!("{l}\n")).collect();
        let _ = data::replace(&path, kept.as_bytes());
    }
}

/// One's own box art gone: the pack's comes back with sold games, or the game has none.
fn cover_remove(web: &Web, form: &BTreeMap<String, String>) -> Answer {
    let (dir, _, file) = named_game(form.get("dir"), form.get("file")).ok_or((400, "Nie ma takiej gry".to_owned()))?;
    let stem = stem(file).to_owned();
    let art = web.games.join(dir).join("media/boxart");
    for ext in ["png", "webp"] {
        match fs::remove_file(art.join(format!("{stem}.{ext}"))) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err((500, e.to_string())),
            _ => {}
        }
    }
    let lists = web.lists.clone();
    std::thread::spawn(move || {
        {
            let _held = lists.lock().unwrap();
            let _ = run_sold(&["games"]);
        }
        say("hidden");
    });
    Ok("{}".into())
}

/// A file from the page, streamed to the card: a dot file first, renamed
/// once whole, so the frontend's scan never sees half a game.
fn upload(web: &Web, req: &Request, stream: &mut TcpStream) -> Answer {
    let bad = |m: &str| (400, m.to_owned());
    let file = req.query.get("name").and_then(|n| safe(n)).ok_or_else(|| bad("Tej nazwy pliku karta nie przyjmie"))?;
    let length = req.header("content-length").and_then(|l| l.parse::<u64>().ok()).ok_or((411, "Brak długości pliku".into()))?;
    let (free, _) = space(&web.games);
    if length.checked_add(KEEP_FREE).is_none_or(|needed| needed > free) {
        return Err((507, format!("Za mało miejsca na karcie: wolne {} MB", free >> 20)));
    }
    let place = match req.query.get("sys").filter(|s| !s.is_empty()) {
        Some(sys) => {
            let &(sys, ..) = CONSOLES.iter().find(|(s, ..)| s == sys).ok_or_else(|| bad("Nie ma takiej konsoli"))?;
            check_destination(sys, file)?;
            Place::Console(sys, "wyborze")
        }
        None => place(&web.games, file),
    };
    let dir = match place {
        Place::Console(sys, _) => folder(&web.games, sys),
        Place::Track => folder(&web.games, "ps1"),
        Place::Part(sys) => folder(&web.games, sys),
        // Refused before it is read, as the page refuses it before it is sent.
        Place::Bios => return Err((415, BIOS.into())),
        Place::Unsorted => Some(UNSORTED.into()),
    };
    let dir = web.games.join(dir.unwrap_or_default());
    let count = |key: &str| req.query.get(key).and_then(|v| v.parse::<u32>().ok()).unwrap_or(1);
    say(&format!("upload {} {} {file}", count("i"), count("n")));
    let kept = fs::create_dir_all(&dir).and_then(|_| PARTS.begin(&dir)).and_then(|(part, mut out)| {
        let result = write(&mut out, req.body(stream, length), length).and_then(|_| data::rename(&part.path, &dir.join(file)));
        if result.is_err() {
            let _ = fs::remove_file(&part.path);
        }
        result
    });
    if let Err(e) = kept {
        return Err((500, format!("Nie zapisano pliku {file}: {e}")));
    }
    let place = match place {
        Place::Unsorted if archive::is_archive(file) => place_archive(&web.games, file)?,
        Place::Unsorted => place_disc(&web.games, file)?,
        place => place,
    };
    Ok(placed(web, file, place))
}

/// Writes the body to the file, saying how far it got four times a second
/// at most.
fn write(file: &mut fs::File, mut body: impl Read, length: u64) -> io::Result<()> {
    let mut buf = vec![0; 256 << 10];
    let (mut done, mut said, mut at) = (0u64, 0u64, Instant::now());
    while done < length {
        let n = body.read(&mut buf)?;
        file.write_all(&buf[..n])?;
        done += n as u64;
        let percent = done * 100 / length;
        if percent != said && (at.elapsed() >= Duration::from_millis(250) || percent == 100) {
            say(&format!("progress {percent}"));
            (said, at) = (percent, Instant::now());
        }
    }
    file.sync_all()
}

/// The file is where it goes: the frontend told, a .cue's tracks waiting
/// in unsorted/ moved next to it, and the page answered.
fn placed(web: &Web, file: &str, place: Place) -> String {
    let (to, sys, how) = match place {
        Place::Console(sys, how) => {
            web.note("added", sys, file, how);
            say(&format!("added {sys} {file}"));
            if extension(file) == "cue"
                && let Some(dir) = folder(&web.games, sys)
            {
                for track in tracks(&web.games.join(&dir).join(file)) {
                    let waiting = web.games.join(UNSORTED).join(&track);
                    if waiting.is_file() && fs::rename(&waiting, web.games.join(&dir).join(&track)).is_ok() {
                        say(&format!("track {track}"));
                    }
                }
            }
            ("console", sys, how)
        }
        Place::Track => {
            say(&format!("track {file}"));
            ("track", "ps1", "")
        }
        Place::Part(sys) => {
            say(&format!("track {file}"));
            ("part", sys, "")
        }
        Place::Bios => unreachable!("a BIOS is refused before it is written"),
        Place::Unsorted => {
            say(&format!("unsorted {file}"));
            ("unsorted", "", "")
        }
    };
    format!("{{\"to\":{},\"sys\":{},\"title\":{},\"how\":{}}}", q(to), q(sys), q(&title(file)), q(how))
}

/// A file from unsorted/ to the console chosen for it on the page.
fn moved(web: &Web, form: &BTreeMap<String, String>) -> Answer {
    let file = form.get("file").and_then(|f| safe(f)).ok_or((400, "Zła nazwa pliku".into()))?;
    let sys = form.get("sys").and_then(|s| CONSOLES.iter().find(|(id, ..)| id == s)).map(|&(id, ..)| id);
    let sys = sys.ok_or((400, "Nie ma takiej konsoli".into()))?;
    check_destination(sys, file)?;
    let dir = web.games.join(folder(&web.games, sys).unwrap_or_default());
    let from = web.games.join(UNSORTED).join(file);
    let parts = archive::later_volumes(&from);
    fs::create_dir_all(&dir).and_then(|_| fs::rename(&from, dir.join(file))).map_err(|e| (500, e.to_string()))?;
    follow_parts(parts, &dir);
    Ok(placed(web, file, Place::Console(sys, "wyborze")))
}

/// A game starred or not on the page: the frontend keeps the favourites, so
/// it is told and writes them.
fn fav(form: &BTreeMap<String, String>) -> Answer {
    let sys = form.get("dir").and_then(|d| console_of(d));
    let file = form.get("file").and_then(|f| game_file(f));
    let (Some(sys), Some(file)) = (sys, file) else { return Err((400, "Nie ma takiej gry".into())) };
    let on = form.get("on").is_some_and(|v| v == "1");
    say(&format!("fav {} {sys} {}", if on { "on" } else { "off" }, file.rsplit('/').next().unwrap_or(file)));
    Ok(format!("{{\"fav\":{on}}}"))
}

/// A game's file as the page names it: a name in its console's folder, or
/// a PlayStation game's Folder/File; neither leads out of the folder.
fn game_file(file: &str) -> Option<&str> {
    match file.split_once('/') {
        Some((folder, name)) => (safe(folder).is_some() && safe(name).is_some()).then_some(file),
        None => safe(file),
    }
}

/// A system update from the page (make update's file): into the other slot
/// as it comes, then the console restarts into it on trial.
fn system_update(web: &Web, req: &Request, stream: &mut TcpStream) -> Answer {
    let length = req.header("content-length").and_then(|l| l.parse::<u64>().ok()).ok_or((411, "Brak długości pliku".into()))?;
    say("upload 1 1 Aktualizacja systemu");
    let (mut said, mut at) = (0, Instant::now());
    let update = crate::update::apply(req.body(stream, length), |percent| {
        if percent != said && (at.elapsed() >= Duration::from_millis(250) || percent == 100) {
            say(&format!("progress {percent}"));
            (said, at) = (percent, Instant::now());
        }
    })
    .map_err(|e| (400, format!("Aktualizacja nie weszła: {e}")))?;
    let version = update.version.clone();
    *web.pending_update.lock().unwrap() = Some(update);
    say(&format!("updated {version}"));
    // The answer gets out first, and the TV says so.
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(4));
        crate::update::reboot();
    });
    Ok(format!("{{\"version\":{}}}", q(&version)))
}

/// A game hidden from the frontend's library or shown again: /data/hidden,
/// console and file name without its extension a line, as the favourites.
fn hide(web: &Web, form: &BTreeMap<String, String>) -> Answer {
    let sys = form.get("dir").and_then(|d| console_of(d));
    let file = form.get("file").and_then(|f| game_file(f));
    let (Some(sys), Some(file)) = (sys, file) else { return Err((400, "Nie ma takiej gry".into())) };
    let stem = stem(file);
    let on = form.get("on").is_some_and(|v| v == "1");
    let _held = web.lists.lock().unwrap();
    let mut hidden: Vec<(String, String)> = listed("hidden").into_iter().filter(|(s, n)| !(s == sys && n == stem)).collect();
    if on {
        hidden.push((sys.to_owned(), stem.to_owned()));
    }
    let text: String = hidden.iter().map(|(s, n)| format!("{s}\t{n}\n")).collect();
    data::replace(&data::root().join("hidden"), text.as_bytes()).map_err(|e| (500, e.to_string()))?;
    say("hidden");
    Ok(format!("{{\"hidden\":{on}}}"))
}

/// The profile's favourites as the frontend keeps them (favourites beside its saves): console and file name
/// without its extension, a line each.
fn favourites() -> Vec<(String, String)> {
    favourites_in(&data::user_dir())
}

fn favourites_in(profile: &Path) -> Vec<(String, String)> {
    list_at(&profile.join("favourites"))
}

/// A list of games the console keeps under /data (hidden): console and file name, a tab apart.
fn listed(name: &str) -> Vec<(String, String)> {
    list_at(&data::root().join(name))
}

fn list_at(path: &Path) -> Vec<(String, String)> {
    let text = fs::read_to_string(path).unwrap_or_default();
    text.lines().filter_map(|l| l.split_once('\t')).map(|(s, n)| (s.to_owned(), n.to_owned())).collect()
}

/// Whether a folder's name is a console's media (covers, games.tsv): on the card's exFAT, "MEDIA" and "media. " are
/// that folder too.
fn is_media(folder: &str) -> bool {
    folder.trim_end_matches(['.', ' ']).eq_ignore_ascii_case("media")
}

/// A game off the card, with a .cue's tracks; its saves stay.
fn delete(web: &Web, form: &BTreeMap<String, String>) -> Answer {
    let dir = form.get("dir").and_then(|d| safe(d)).filter(|d| console_of(d).is_some() || *d == UNSORTED);
    let file = form.get("file").and_then(|f| game_file(f));
    let (Some(dir), Some(file)) = (dir, file) else { return Err((400, "Nie ma takiej gry".into())) };
    // A game in a folder of its own goes with its folder: its discs and their tracks.
    if let Some((folder, _)) = file.split_once('/') {
        // Not the folder of what the console writes itself (the file manager's rule too).
        if is_media(folder) {
            return Err((403, "okładki i dane, które konsola pisze sama".into()));
        }
        fs::remove_dir_all(web.games.join(dir).join(folder)).map_err(|e| (404, format!("Nie usunięto {folder}: {e}")))?;
        say(&format!("removed {} {file}", console_of(dir).unwrap_or(UNSORTED)));
        return Ok("{}".into());
    }
    let path = web.games.join(dir).join(file);
    let tracks = if extension(file) == "cue" { tracks(&path) } else { Vec::new() };
    fs::remove_file(&path).map_err(|e| (404, format!("Nie usunięto {file}: {e}")))?;
    for track in tracks {
        let _ = fs::remove_file(web.games.join(dir).join(track));
    }
    web.note("removed", console_of(dir).unwrap_or(UNSORTED), file, "");
    say(&format!("removed {} {file}", console_of(dir).unwrap_or(UNSORTED)));
    Ok("{}".into())
}

fn link(form: &BTreeMap<String, String>) -> Answer {
    let (Some(url), Some(token)) = (form.get("url"), form.get("token")) else {
        return Err((400, "Wpisz adres i token".into()));
    };
    cloud::link(url.trim(), token.trim()).map_err(|e| (400, format!("Chmura nie odpowiedziała: {e}")))?;
    say("linked");
    Ok(format!("{{\"cloud\":{}}}", q(url.trim().trim_end_matches('/'))))
}

/// Who is logged in to RetroAchievements, for the page: {"user":…,"points":…} or null.
fn ra_json() -> String {
    crate::ra::logged(&crate::ra::dir()).map_or("null".into(), |(user, points)| format!("{{\"user\":{},\"points\":{points}}}", q(&user)))
}

/// The page's RetroAchievements form: the password goes to RetroAchievements only, the token stays.
fn ra_login(web: &Web, form: &BTreeMap<String, String>) -> Answer {
    let (Some(user), Some(password)) = (form.get("user"), form.get("password")) else {
        return Err((400, "Wpisz login i hasło".into()));
    };
    // Not while a fetch or a send of the last account runs, nor a task starting meanwhile.
    let _changing = job::Account::change(web)?;
    let (user, points) = crate::ra::login_now(user.trim(), password).map_err(|e| {
        let e = e.to_string();
        let said = match &e[..] {
            crate::ra::WRONG_PASSWORD => "Zły login albo hasło".to_owned(),
            crate::ra::NO_NETWORK => "Brak połączenia z RetroAchievements".to_owned(),
            _ => format!("RetroAchievements: {e}"),
        };
        (400, said)
    })?;
    say(&format!("ra {user} {points}"));
    Ok(format!("{{\"ra\":{}}}", ra_json()))
}

fn ra_logout(web: &Web) -> Answer {
    let _changing = job::Account::change(web)?;
    crate::ra::logout().map_err(|e| (500, e.to_string()))?;
    say("ra -");
    Ok("{}".into())
}

fn unlink() -> Answer {
    cloud::unlink().map_err(|e| (500, e.to_string()))?;
    say("unlinked");
    Ok("{}".into())
}

/// The saves, Quick Resume and states in one tar, made as it is sent.
fn saves_tar(stream: &mut TcpStream) -> io::Result<()> {
    let head = "HTTP/1.1 200 OK\r\nContent-Type: application/x-tar\r\n\
                Content-Disposition: attachment; filename=\"sol-zapisy.tar\"\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
    stream.write_all(head.as_bytes())?;
    let mut tar = tar::Builder::new(BufWriter::new(stream));
    tar.follow_symlinks(false);
    if data::saves().is_dir() {
        tar.append_dir_all("zapisy", data::saves())?;
    }
    tar.into_inner()?.flush()
}

/// Reboots a second after answering, so the answer gets out.
fn reboot() -> Answer {
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(1));
        let _ = std::process::Command::new("reboot").status();
    });
    Ok("{}".into())
}

// ---------- HTTP ----------

struct Request {
    method: String,
    path: String,
    query: BTreeMap<String, String>,
    /// Names in lowercase.
    headers: Vec<(String, String)>,
    /// What came after the header in its last read: the body's start.
    rest: Vec<u8>,
}

impl Request {
    /// Reads a request's header; None when the connection closed first.
    fn read(stream: &mut TcpStream) -> io::Result<Option<Request>> {
        Request::read_within(stream, HEADER_WITHIN)
    }

    /// The header has to be all here within a time, not a time per read: a byte every so often would hold a
    /// thread for hours. The body after it waits per read (IDLE), as a long upload does.
    fn read_within(stream: &mut TcpStream, within: Duration) -> io::Result<Option<Request>> {
        let until = Instant::now() + within;
        let mut buf = Vec::with_capacity(4096);
        let mut chunk = [0; 4096];
        let end = loop {
            let found = buf.windows(4).position(|w| w == b"\r\n\r\n");
            if found.unwrap_or(buf.len()) > 16 << 10 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "the request's header is too long"));
            }
            if let Some(end) = found {
                break end;
            }
            let left = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero());
            stream.set_read_timeout(Some(left.ok_or(io::ErrorKind::TimedOut)?))?;
            let n = stream.read(&mut chunk)?;
            if n == 0 {
                return Ok(None);
            }
            buf.extend_from_slice(&chunk[..n]);
        };
        stream.set_read_timeout(Some(IDLE))?;
        let head = String::from_utf8_lossy(&buf[..end]).into_owned();
        let mut lines = head.split("\r\n");
        let mut first = lines.next().unwrap_or("").split(' ');
        let method = first.next().unwrap_or("").to_owned();
        let target = first.next().unwrap_or("/");
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let headers =
            lines.filter_map(|l| l.split_once(':')).map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().into())).collect();
        Ok(Some(Request { method, path: decode(path), query: form(query), headers, rest: buf[end + 4..].to_vec() }))
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
    }

    fn cookie(&self, name: &str) -> Option<&str> {
        let cookies = self.headers.iter().filter(|(k, _)| k == "cookie").flat_map(|(_, v)| v.split(';'));
        cookies.filter_map(|c| c.trim().split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v)
    }

    fn body<'a>(&'a self, stream: &'a mut TcpStream, length: u64) -> Body<'a> {
        Body { stream, rest: &self.rest, left: length, until: None }
    }

    /// A small form's fields (url-encoded, 8 KiB at most).
    fn form(&self, stream: &mut TcpStream) -> Result<BTreeMap<String, String>, (u16, String)> {
        self.form_capped(stream, MOST_FORM, FORM_WITHIN)
    }

    /// A form's fields, from a body of `most` bytes at most and within a time for all of it. A longer one is
    /// refused (413), not cut: a description stored cut in the middle of its text would be answered "saved".
    fn form_capped(&self, stream: &mut TcpStream, most: u64, within: Duration) -> Result<BTreeMap<String, String>, (u16, String)> {
        let length = self.header("content-length").and_then(|l| l.parse::<u64>().ok()).unwrap_or(0);
        if length > most {
            return Err((413, TOO_LONG.into()));
        }
        let mut text = Vec::new();
        let mut body = Body { until: Some(Instant::now() + within), ..self.body(stream, length) };
        body.read_to_end(&mut text).map_err(|e| (400, e.to_string()))?;
        Ok(form(&String::from_utf8_lossy(&text)))
    }
}

/// A body of a known length: what came with the header, then the rest.
struct Body<'a> {
    stream: &'a mut TcpStream,
    rest: &'a [u8],
    left: u64,
    /// When it has to be all here by, if it has to.
    until: Option<Instant>,
}

impl Read for Body<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        let want = (buf.len() as u64).min(self.left) as usize;
        let n = if self.rest.is_empty() {
            if let Some(until) = self.until {
                let left = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero());
                self.stream.set_read_timeout(Some(left.ok_or(io::ErrorKind::TimedOut)?))?;
            }
            self.stream.read(&mut buf[..want])?
        } else {
            let n = want.min(self.rest.len());
            buf[..n].copy_from_slice(&self.rest[..n]);
            self.rest = &self.rest[n..];
            n
        };
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.left -= n as u64;
        Ok(n)
    }
}

fn send(stream: &mut TcpStream, status: u16, kind: &str, more: &str, body: &[u8]) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        507 => "Insufficient Storage",
        _ => "Internal Server Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\n\
         Connection: close\r\n{more}\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)
}

/// An answer the browser may keep: it asks again each time (no-cache), and is told "as you have it" when the
/// tag is the same, so the page's half a megabyte does not cross the Wi-Fi it shares with the pad each time.
fn cached(stream: &mut TcpStream, req: &Request, kind: &str, bytes: &[u8], tag: &str) -> io::Result<()> {
    let more = format!("ETag: \"{tag}\"\r\n");
    if unchanged(req, tag) {
        return send(stream, 304, kind, &more, b"");
    }
    send(stream, 200, kind, &more, bytes)
}

/// Whether the browser already has this version of an answer.
fn unchanged(req: &Request, tag: &str) -> bool {
    req.header("if-none-match") == Some(&format!("\"{tag}\""))
}

/// FNV-1a: the page's files by what is in them.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3))
}

/// A file sent whole, to be saved under its name.
fn send_file(stream: &mut TcpStream, path: &Path, name: &str) -> io::Result<()> {
    let mut file = fs::File::open(path)?;
    let length = file.metadata()?.len();
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {length}\r\n{}Cache-Control: no-store\r\n\
         Connection: close\r\n\r\n",
        attachment(name)
    );
    stream.write_all(head.as_bytes())?;
    io::copy(&mut file, stream)?;
    Ok(())
}

/// The header that has a browser save a file, under a name that may not be plain ASCII.
fn attachment(name: &str) -> String {
    let plain: String = name.chars().map(|c| if c.is_ascii() && !"\"\\\r\n".contains(c) { c } else { '_' }).collect();
    let encoded: String = name.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    format!("Content-Disposition: attachment; filename=\"{plain}\"; filename*=UTF-8''{encoded}\r\n")
}

fn failed(stream: &mut TcpStream, status: u16, message: &str) -> io::Result<()> {
    send(stream, status, "application/json", "", format!("{{\"error\":{}}}", q(message)).as_bytes())
}

/// a=b&c=d, percent-decoded.
fn form(text: &str) -> BTreeMap<String, String> {
    text.split('&').filter_map(|kv| kv.split_once('=')).map(|(k, v)| (decode(k), decode(v))).collect()
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push((h * 16 + l) as u8);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A JSON string.
fn q(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn web(games: PathBuf) -> Web {
        Web::new("1234".into(), games)
    }

    fn sockets() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let sender = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let receiver = listener.accept().unwrap().0;
        receiver.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        (sender, receiver)
    }

    fn upload_request(length: u64, rest: Vec<u8>) -> Request {
        Request {
            method: "PUT".into(), path: "/api/upload".into(),
            query: [("name".into(), "One.nes".into())].into(),
            headers: vec![("content-length".into(), length.to_string())], rest,
        }
    }

    #[test]
    fn overlapping_uploads_keep_their_own_complete_files() {
        let games = data::scratch("web-upload-overlap");
        fs::create_dir_all(games.join("nes")).unwrap();
        let path = games.join("nes/One.nes");
        fs::write(&path, b"old game").unwrap();
        let (mut first_sender, mut first_receiver) = sockets();
        let first_web = web(games.clone());
        let first = std::thread::spawn(move || upload(&first_web, &upload_request(65536, Vec::new()), &mut first_receiver));
        first_sender.write_all(&vec![b'A'; 4096]).unwrap();
        let until = Instant::now() + Duration::from_secs(3);
        loop {
            let started = fs::read_dir(games.join("nes")).unwrap().flatten().any(|e| {
                e.file_name().to_string_lossy().starts_with('.') && e.metadata().is_ok_and(|m| m.len() == 4096)
            });
            if started { break; }
            assert!(Instant::now() < until, "the first upload never consumed its prefix");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(fs::read(&path).unwrap(), b"old game");
        let (_second_sender, mut second_receiver) = sockets();
        upload(&web(games.clone()), &upload_request(65536, vec![b'B'; 65536]), &mut second_receiver).unwrap();
        assert_eq!(fs::read(&path).unwrap(), vec![b'B'; 65536]);
        first_sender.write_all(&vec![b'A'; 65536 - 4096]).unwrap();
        first.join().unwrap().unwrap();
        assert_eq!(fs::read(&path).unwrap(), vec![b'A'; 65536]);
        assert_eq!(fs::read_dir(games.join("nes")).unwrap().count(), 1);
        fs::remove_dir_all(games).unwrap();
    }

    #[test]
    fn a_truncated_upload_preserves_the_previous_game() {
        let games = data::scratch("web-upload-short");
        fs::create_dir_all(games.join("nes")).unwrap();
        let path = games.join("nes/One.nes");
        fs::write(&path, b"old game").unwrap();
        let (sender, mut receiver) = sockets();
        drop(sender);
        assert!(upload(&web(games.clone()), &upload_request(10, b"short".to_vec()), &mut receiver).is_err());
        assert_eq!(fs::read(path).unwrap(), b"old game");
        assert_eq!(fs::read_dir(games.join("nes")).unwrap().count(), 1);
        fs::remove_dir_all(games).unwrap();
    }

    /// An archive goes to the console whose game it holds, one with a disc is refused and removed,
    /// and one with neither waits for a console to be chosen.
    #[test]
    fn an_archive_is_placed_by_what_it_holds() {
        let games = data::scratch("web-upload-archive");
        fs::create_dir_all(games.join(UNSORTED)).unwrap();
        let put = |file: &str, bytes: Vec<u8>| fs::write(games.join(UNSORTED).join(file), bytes).unwrap();
        put("Mario (USA).zip", archive::zip(&[("notes.txt", b"hi"), ("Mario (USA).sfc", b"rom")], false));
        assert_eq!(place_archive(&games, "Mario (USA).zip").unwrap(), Place::Console("snes", "archiwum"));
        assert!(games.join("snes/Mario (USA).zip").is_file() && !games.join(UNSORTED).join("Mario (USA).zip").exists());
        // A .gbc goes to the Game Boy Color, though the Game Boy reads it too.
        put("Zelda.zip", archive::zip(&[("Zelda.gbc", b"rom")], false));
        assert_eq!(place_archive(&games, "Zelda.zip").unwrap(), Place::Console("gbc", "archiwum"));
        // A Mega Drive cartridge goes by its own extensions; its .bin does not decide.
        put("Sonic.zip", archive::zip(&[("Sonic The Hedgehog (USA, Europe).md", b"rom")], false));
        assert_eq!(place_archive(&games, "Sonic.zip").unwrap(), Place::Console("md", "archiwum"));
        assert!(games.join("md/Sonic.zip").is_file());
        put("Streets.zip", archive::zip(&[("Streets of Rage.gen", b"rom")], false));
        assert_eq!(place_archive(&games, "Streets.zip").unwrap(), Place::Console("md", "archiwum"));
        assert_eq!(place(&games, "Sonic.md"), Place::Console("md", "rozszerzeniu"));
        assert_eq!(place(&games, "Sonic.bin"), Place::Unsorted);
        assert_eq!(place(&games, "Demo.PCE"), Place::Console("pce", "rozszerzeniu"));
        for (file, id) in [("Sega.SG", "sg1000"), ("Card.SGX", "sgx"), ("Game.A26", "a2600")] {
            assert_eq!(place(&games, file), Place::Console(id, "rozszerzeniu"));
        }
        put("Card.zip", archive::zip(&[("Demo.pce", b"card")], false));
        assert_eq!(place_archive(&games, "Card.zip").unwrap(), Place::Console("pce", "archiwum"));
        assert!(games.join("pce/Card.zip").is_file());
        for file in ["Game.NDS", "Game.srl"] {
            assert_eq!(place(&games, file), Place::Console("nds", "rozszerzeniu"));
            assert!(check_destination("nds", file).is_ok());
            put("Cards.zip", archive::zip(&[(file, b"card")], false));
            assert_eq!(place_archive(&games, "Cards.zip").unwrap_err(), (415, NDS_FILES.to_owned()));
            assert!(!games.join(UNSORTED).join("Cards.zip").exists());
        }
        for file in ["Game.zip", "Game.7z", "Game.dsi", "Game.sav"] {
            assert_eq!(check_destination("nds", file), Err((415, NDS_FILES.to_owned())));
        }
        put("Crash.zip", archive::zip(&[("Crash.cue", b"FILE"), ("Crash.bin", b"disc")], false));
        assert_eq!(place_archive(&games, "Crash.zip").unwrap_err(), (415, ARCHIVED_DISC.to_owned()));
        assert!(!games.join(UNSORTED).join("Crash.zip").exists());
        for file in ["Game.rvz", "Game.gcm"] {
            put("Game.zip", archive::zip(&[(file, b"disc")], false));
            assert_eq!(place_archive(&games, "Game.zip").unwrap_err().0, 415);
        }
        for (file, id) in [
            ("Demo.NEO", "neogeo"), ("Demo.a78", "a7800"), ("Demo.lyx", "lynx"),
            ("Mono.WS", "ws"), ("Colour.wsc", "ws"), ("Red.VB", "vb"), ("Red.vboy", "vb"),
            ("Upper.3DSX", "n3ds"), ("Test.DOL", "wii"),
        ] {
            assert_eq!(place(&games, file), Place::Console(id, "rozszerzeniu"));
            let zip = format!("{file}.zip");
            put(&zip, archive::zip(&[(file, b"homebrew")], false));
            assert_eq!(place_archive(&games, &zip).unwrap(), Place::Console(id, "archiwum"));
        }
        put("Object.zip", archive::zip(&[("Object.o", b"unrelated object")], false));
        assert_eq!(place_archive(&games, "Object.zip").unwrap(), Place::Unsorted);
        put("Stuff.zip", archive::zip(&[("dump.bin", b"what")], false));
        assert_eq!(place_archive(&games, "Stuff.zip").unwrap(), Place::Unsorted);
        // The later part of a set goes where its first did, whichever came first. A .zip's bytes
        // stand in for the first volume: an archive goes by what it is, not what it is called.
        put("Big.part2.rar", b"later".to_vec());
        put("Big.part1.rar", archive::zip(&[("Big.sfc", b"rom")], false));
        assert_eq!(place_archive(&games, "Big.part1.rar").unwrap(), Place::Console("snes", "archiwum"));
        assert!(games.join("snes/Big.part2.rar").is_file() && !games.join(UNSORTED).join("Big.part2.rar").exists());
        assert_eq!(place(&games, "Big.part3.rar"), Place::Part("snes"));
        assert_eq!(place(&games, "Other.part2.rar"), Place::Unsorted);
        put("Broken.zip", b"PK\x03\x04 and nothing".to_vec());
        assert_eq!(place_archive(&games, "Broken.zip").unwrap(), Place::Unsorted);
        fs::remove_dir_all(games).unwrap();
    }

    /// Quitting removes the files of the uploads still streaming; one that was renamed or removed is forgotten.
    #[test]
    fn the_files_of_uploads_in_flight_go_when_the_server_quits() {
        let dir = data::scratch("web-parts");
        let parts = Parts(Mutex::new(Vec::new()));
        let (flying, _file) = parts.begin(&dir).unwrap();
        let (whole, _file) = parts.begin(&dir).unwrap();
        let (failed, _file) = parts.begin(&dir).unwrap();
        assert_eq!(parts.list().len(), 3);
        data::rename(&whole.path, &dir.join("Whole.nes")).unwrap();
        drop(whole);
        fs::remove_file(&failed.path).unwrap();
        drop(failed);
        assert_eq!(*parts.list(), [flying.path.clone()]);
        assert!(flying.path.is_file());
        drop(parts.discard());
        assert!(!flying.path.exists());
        assert!(dir.join("Whole.nes").is_file(), "a finished upload is not touched");
        drop(flying);
        assert!(parts.list().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    /// The journal and the favourites the page shows are the profile's: two profiles on one console have their own,
    /// and one with none shows none.
    #[test]
    fn the_journal_and_the_favourites_are_the_profiles() {
        let top = data::scratch("web-profiles");
        let (first, second) = (top.join("users/1"), top.join("users/2"));
        data::replace(&first.join("activity"), b"1800000100\t60\tsnes\tMario\n").unwrap();
        data::replace(&first.join("favourites"), b"snes\tMario\n").unwrap();
        data::replace(&second.join("activity"), b"1800000200\t30\tgba\tGolden Sun\n9\tnot a number\n").unwrap();
        data::replace(&second.join("favourites"), b"gba\tGolden Sun\nnes\tMetroid\n").unwrap();
        assert_eq!(activity_in(&first), "[[1800000100,60,\"snes\",\"Mario\"]]");
        assert_eq!(activity_in(&second), "[[1800000200,30,\"gba\",\"Golden Sun\"]]");
        assert_eq!(activity_in(&top.join("users/3")), "[]");
        assert_eq!(favourites_in(&first), [("snes".to_owned(), "Mario".to_owned())]);
        assert_eq!(favourites_in(&second).len(), 2);
        assert!(favourites_in(&top.join("users/3")).is_empty());
        fs::remove_dir_all(top).unwrap();
    }

    /// The panel's own sold commands (the tasks of its page) work for the profile it does, not for whichever one the
    /// console has been switched to since.
    #[test]
    fn the_panels_commands_run_for_its_profile() {
        let command = sold_command("sold");
        let user = command.get_envs().find(|(name, _)| *name == "SOL_USER").and_then(|(_, value)| value);
        assert_eq!(user, Some(std::ffi::OsStr::new(&data::user().to_string())));
    }

    /// A .bin that a .cue on the card names is a disc's track, in whatever letters or folder the cue spells it in,
    /// and one no cue names is not.
    #[test]
    fn a_bin_a_cue_names_in_other_letters_is_a_track() {
        let games = data::scratch("web-place-track");
        fs::create_dir_all(games.join("psx")).unwrap();
        fs::write(games.join("psx/Game.cue"), "FILE \"C:\\dumps\\DISC A.BIN\" BINARY\n").unwrap();
        assert_eq!(place(&games, "Disc A.bin"), Place::Track);
        assert_eq!(place(&games, "Other.bin"), Place::Unsorted);
        fs::remove_dir_all(games).unwrap();
    }

    /// What a server that ended in the middle of uploads left is swept at the next start, from the console
    /// folders, unsorted/ and the games' saves, and from nowhere else.
    #[test]
    fn the_start_sweeps_the_card_and_the_saves() {
        let dir = data::scratch("web-sweep");
        let (games, saves) = (dir.join("games"), dir.join("saves"));
        let dead = format!(".sol-{}-3.tmp", u32::MAX);
        let live = format!(".sol-{}-3.tmp", std::process::id());
        let swept = ["games/psx", "games/nes", "games/unsorted", "saves/snes/Mario", "saves/gba/Golden Sun"];
        let kept = ["games/media", "games/Other Folder", "games", "saves", "saves/snes", "saves/snes/Mario/deeper", "saves/psp/memory-stick"];
        for folder in swept.iter().chain(&kept) {
            fs::create_dir_all(dir.join(folder)).unwrap();
            fs::write(dir.join(folder).join(&dead), b"partial").unwrap();
        }
        fs::write(games.join("nes").join(&live), b"streaming").unwrap();
        assert_eq!(sweep_folders(&games, &saves), swept.len());
        for folder in swept {
            assert!(!dir.join(folder).join(&dead).exists(), "{folder}");
        }
        for folder in kept {
            assert!(dir.join(folder).join(&dead).exists(), "{folder}");
        }
        assert!(games.join("nes").join(&live).exists(), "this server's own upload stays");
        fs::remove_dir_all(dir).unwrap();
    }

    fn login_request(length: usize) -> Request {
        Request {
            method: "POST".into(), path: "/api/login".into(), query: BTreeMap::new(),
            headers: vec![("content-length".into(), length.to_string())], rest: Vec::new(),
        }
    }

    /// What a client that sent a whole request and then closed its end reads back.
    fn answered(mut sender: TcpStream) -> String {
        let mut bytes = Vec::new();
        sender.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        // A reset after the answer is not part of it.
        let _ = sender.read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// Ten logins that have sent only their headers use up the ten tries: the eleventh is refused before any of
    /// them has said a code, and the wrong codes that follow cannot take it further.
    #[test]
    fn logins_are_counted_before_their_codes_arrive() {
        let web = Arc::new(web(data::scratch("web-login")));
        let mut waiting = Vec::new();
        for _ in 0..TRIES {
            let (sender, mut receiver) = sockets();
            let web = web.clone();
            let handle = std::thread::spawn(move || login(&web, &login_request(9), &mut receiver).map_err(|e| e.to_string()));
            waiting.push((sender, handle));
        }
        let until = Instant::now() + Duration::from_secs(5);
        while web.tries.load(Ordering::Relaxed) < TRIES {
            assert!(Instant::now() < until, "the logins were not counted while their codes were awaited");
            std::thread::sleep(Duration::from_millis(5));
        }
        let (sender, mut receiver) = sockets();
        login(&web, &login_request(9), &mut receiver).unwrap();
        drop(receiver);
        assert!(answered(sender).starts_with("HTTP/1.1 429 "));
        for (mut sender, handle) in waiting {
            sender.write_all(b"code=0000").unwrap();
            handle.join().unwrap().unwrap();
            assert!(answered(sender).starts_with("HTTP/1.1 401 "));
        }
        assert_eq!(web.tries.load(Ordering::Relaxed), TRIES);
        assert!(web.sessions.lock().unwrap().is_empty());
        // Even the right code is refused now.
        let (sender, mut receiver) = sockets();
        let mut request = login_request(9);
        request.rest = b"code=1234".to_vec();
        login(&web, &request, &mut receiver).unwrap();
        drop(receiver);
        assert!(answered(sender).starts_with("HTTP/1.1 429 "));
        assert!(web.sessions.lock().unwrap().is_empty());
    }

    #[test]
    fn the_right_code_gives_its_try_back() {
        let web = web(data::scratch("web-login-right"));
        web.tries.store(3, Ordering::Relaxed);
        let (sender, mut receiver) = sockets();
        let mut request = login_request(9);
        request.rest = b"code=1234".to_vec();
        login(&web, &request, &mut receiver).unwrap();
        drop(receiver);
        let reply = answered(sender);
        assert!(reply.starts_with("HTTP/1.1 200 ") && reply.contains("Set-Cookie: sol="), "{reply}");
        assert_eq!(web.tries.load(Ordering::Relaxed), 3);
        assert_eq!(web.sessions.lock().unwrap().len(), 1);
    }

    /// A form that drips in does not keep a thread: the time is for all of it.
    #[test]
    fn a_form_that_arrives_slowly_is_given_up() {
        let (mut sender, mut receiver) = sockets();
        let request = login_request(9);
        let slow = std::thread::spawn(move || {
            for byte in b"code=1234" {
                if sender.write_all(&[*byte]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(150));
            }
            sender
        });
        let began = Instant::now();
        let error = request.form_capped(&mut receiver, MOST_FORM, Duration::from_millis(400)).unwrap_err();
        assert_eq!(error.0, 400, "{error:?}");
        assert!(began.elapsed() < Duration::from_secs(2));
        drop(receiver);
        let _ = slow.join();
        let (mut sender, mut receiver) = sockets();
        sender.write_all(b"code=1234").unwrap();
        let form = request.form_capped(&mut receiver, MOST_FORM, Duration::from_secs(5)).unwrap();
        assert_eq!(form.get("code").map(String::as_str), Some("1234"));
    }

    /// A header that drips in is given up on a time for all of it, and the body after it may wait as long as
    /// an upload needs.
    #[test]
    fn a_header_has_one_time_for_all_of_it() {
        let (mut sender, mut receiver) = sockets();
        let slow = std::thread::spawn(move || {
            for byte in b"GET /api/state HTTP/1.1\r\nHost: sol\r\n" {
                if sender.write_all(&[*byte]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            sender
        });
        let began = Instant::now();
        let error = Request::read_within(&mut receiver, Duration::from_millis(500)).err().unwrap();
        assert!(matches!(error.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock), "{error:?}");
        assert!(began.elapsed() < Duration::from_secs(3));
        drop(receiver);
        let _ = slow.join();
        let (mut sender, mut receiver) = sockets();
        sender.write_all(b"PUT /api/upload?name=a HTTP/1.1\r\nContent-Length: 3\r\n\r\nab").unwrap();
        let req = Request::read(&mut receiver).unwrap().unwrap();
        assert_eq!((req.method.as_str(), req.rest.as_slice()), ("PUT", &b"ab"[..]));
        assert_eq!(receiver.read_timeout().unwrap(), Some(IDLE));
    }

    /// Connections over the limit are closed at once, the others are served, and one that ends makes room.
    #[test]
    fn connections_are_served_up_to_a_limit() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let web = Arc::new(web(data::scratch("web-connections")));
        std::thread::spawn(move || accept_loop(&listener, &web, 2));
        let first = TcpStream::connect(address).unwrap();
        let _second = TcpStream::connect(address).unwrap();
        let mut third = TcpStream::connect(address).unwrap();
        third.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut byte = [0; 1];
        match third.read(&mut byte) {
            Ok(0) => {}
            Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
            other => panic!("the third connection was not closed: {other:?}"),
        }
        let mut held = first.try_clone().unwrap();
        held.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        assert!(held.read(&mut byte).is_err(), "the first connection was closed with the third");
        drop(first);
        drop(held);
        let until = Instant::now() + Duration::from_secs(5);
        loop {
            let mut fourth = TcpStream::connect(address).unwrap();
            fourth.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let _ = fourth.write_all(b"GET /nothing HTTP/1.1\r\n\r\n");
            let mut text = String::new();
            let _ = fourth.read_to_string(&mut text);
            if text.starts_with("HTTP/1.1 404 ") {
                break;
            }
            assert!(Instant::now() < until, "the place of the first connection was never given back");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Sends a request to `serve` and returns what it answered.
    fn served(web: &Web, request: &[u8]) -> String {
        let (mut sender, receiver) = sockets();
        sender.write_all(request).unwrap();
        std::thread::scope(|scope| {
            let server = scope.spawn(|| serve(web, receiver).map_err(|e| e.to_string()));
            // The end of the answer is the server telling its end is closed; the client closing its own lets it go.
            let reply = answered(sender);
            server.join().unwrap().unwrap();
            reply
        })
    }

    /// The path of a download that fits no header goes in a form, and what is sent back is the same as for the
    /// query; a header that is too long is answered, not dropped.
    #[test]
    fn many_paths_are_downloaded_by_form() {
        let games = data::scratch("web-get-form");
        fs::create_dir_all(games.join("nes")).unwrap();
        let names: Vec<String> = (0..800).map(|n| format!("nes/Game number {n:04} (USA).nes")).collect();
        for name in &names {
            fs::write(games.join(name), b"rom").unwrap();
        }
        let web = web(games.clone());
        web.sessions.lock().unwrap().push(Session { token: "abc".into(), browser: "test".into(), at: 0 });
        let body = format!("root=karta&paths={}", names.join("\n").replace(' ', "%20").replace('\n', "%0A"));
        assert!(body.len() > 16 << 10);
        let request = format!(
            "POST /api/fs/get HTTP/1.1\r\nCookie: sol=abc\r\nContent-Type: application/x-www-form-urlencoded\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let reply = served(&web, request.as_bytes());
        assert!(reply.starts_with("HTTP/1.1 200 OK"), "{}", &reply[..reply.len().min(200)]);
        assert!(reply.contains("filename=\"sol-pliki.tar\""));
        assert!(reply.contains("Game number 0799 (USA).nes"));
        // One path, by query, as before.
        let one = served(&web, b"GET /api/fs/get?root=karta&paths=nes%2FGame%20number%200003%20(USA).nes HTTP/1.1\r\nCookie: sol=abc\r\n\r\n");
        assert!(one.starts_with("HTTP/1.1 200 OK") && one.ends_with("rom"), "{one}");
        // A form over its limit is refused with a reason, and so is a header over its own.
        let big = format!("POST /api/fs/get HTTP/1.1\r\nCookie: sol=abc\r\nContent-Length: {}\r\n\r\n", MOST_PATHS_FORM + 1);
        assert!(served(&web, big.as_bytes()).starts_with("HTTP/1.1 413 "));
        let long = format!("GET /api/fs/get?paths={} HTTP/1.1\r\nCookie: sol=abc\r\n\r\n", "a".repeat(17000));
        let reply = served(&web, long.as_bytes());
        assert!(reply.starts_with("HTTP/1.1 431 ") && reply.contains("\"error\""), "{reply}");
        fs::remove_dir_all(games).unwrap();
    }

    /// A game in a folder of its own goes with its folder, but the console's media is no game's folder, by
    /// whatever name the card knows it.
    #[test]
    fn the_media_folder_is_not_deleted_as_a_games_folder() {
        let games = data::scratch("web-delete-media");
        fs::create_dir_all(games.join("nes/media/boxart")).unwrap();
        fs::write(games.join("nes/media/games.tsv"), b"file\n").unwrap();
        fs::create_dir_all(games.join("psx/Crash")).unwrap();
        fs::write(games.join("psx/Crash/Crash.cue"), b"FILE").unwrap();
        let web = web(games.clone());
        let delete = |dir: &str, file: &str| delete(&web, &[("dir".into(), dir.into()), ("file".into(), file.into())].into());
        for file in ["media/games.tsv", "media/x", "MEDIA/x", "Media/x", "media./x", "media /x", "media. . /x"] {
            assert_eq!(delete("nes", file).unwrap_err().0, 403, "{file}");
        }
        assert!(games.join("nes/media/games.tsv").is_file() && games.join("nes/media/boxart").is_dir());
        delete("psx", "Crash/Crash.cue").unwrap();
        assert!(!games.join("psx/Crash").exists());
        fs::remove_dir_all(games).unwrap();
    }

    /// A form is read whole or refused: a description cut at the limit would be stored and answered "saved".
    #[test]
    fn a_form_over_its_limit_is_refused_not_cut() {
        let web = web(data::scratch("web-form-limit"));
        web.sessions.lock().unwrap().push(Session { token: "abc".into(), browser: "test".into(), at: 0 });
        let post = |path: &str, body: &str| {
            let request = format!("POST {path} HTTP/1.1\r\nCookie: sol=abc\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            served(&web, request.as_bytes())
        };
        let padded = |length: usize| format!("key=tv.wake&on=1&pad={}", "x".repeat(length - "key=tv.wake&on=1&pad=".len()));
        assert!(post("/api/setting", &padded(MOST_FORM as usize)).starts_with("HTTP/1.1 200 "));
        let refused = post("/api/setting", &padded(MOST_FORM as usize + 1));
        assert!(refused.starts_with("HTTP/1.1 413 ") && refused.contains("To za długie"), "{refused}");
        assert!(post("/api/login", &padded(MOST_FORM as usize + 1)).starts_with("HTTP/1.1 413 "));
        assert!(post("/api/game/edit", &padded(MOST_EDIT_FORM as usize + 1)).starts_with("HTTP/1.1 413 "));

        // The largest description, in Polish letters of two bytes each, goes past the small forms' limit whole.
        let about = "ż".repeat(4000);
        let body = format!("dir=nes&file=A.nes&about={}", about.bytes().map(|b| format!("%{b:02X}")).collect::<String>());
        assert!(body.len() > MOST_FORM as usize && body.len() <= MOST_EDIT_FORM as usize, "{}", body.len());
        let (mut sender, mut receiver) = sockets();
        sender.write_all(body.as_bytes()).unwrap();
        let mut request = login_request(body.len());
        request.path = "/api/game/edit".into();
        assert_eq!(request.form(&mut receiver).unwrap_err().0, 413);
        let form = request.form_capped(&mut receiver, MOST_EDIT_FORM, FORM_WITHIN).unwrap();
        assert_eq!(form.get("about"), Some(&about));
    }

    /// An upload refused before its body is read still has the reason arrive: the server reads what the client is
    /// still sending, where closing on it would reset the connection and the browser would drop the answer.
    #[test]
    fn a_refusal_is_read_by_a_client_still_sending() {
        let games = data::scratch("web-refusal");
        let web = web(games.clone());
        web.sessions.lock().unwrap().push(Session { token: "abc".into(), browser: "test".into(), at: 0 });
        let (mut sender, receiver) = sockets();
        // A fixed 1 TiB can fit on a large test volume. Exceed its entire
        // capacity so changes in free space cannot affect the response.
        let length = space(&games).1.saturating_add(1);
        let request = format!("PUT /api/upload?name=Big.nes HTTP/1.1\r\nCookie: sol=abc\r\nContent-Length: {length}\r\n\r\n");
        std::thread::scope(|scope| {
            let server = scope.spawn(|| serve(&web, receiver).map_err(|e| e.to_string()));
            sender.write_all(request.as_bytes()).unwrap();
            let chunk = vec![0u8; 64 << 10];
            for _ in 0..32 {
                sender.write_all(&chunk).expect("the server closed on a client still sending");
            }
            sender.shutdown(Shutdown::Write).unwrap();
            let mut reply = Vec::new();
            sender.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            sender.read_to_end(&mut reply).expect("the answer was reset");
            let reply = String::from_utf8_lossy(&reply);
            assert!(reply.starts_with("HTTP/1.1 507 ") && reply.contains("Za mało miejsca"), "{reply}");
            server.join().unwrap().unwrap();
        });
        fs::remove_dir_all(games).unwrap();
    }

    /// What is read after an answer is bounded in bytes and in time.
    #[test]
    fn what_a_client_goes_on_sending_after_the_answer_is_read_only_so_far() {
        let (mut sender, mut receiver) = sockets();
        let streaming = std::thread::spawn(move || {
            let chunk = vec![0u8; 64 << 10];
            while sender.write_all(&chunk).is_ok() {}
        });
        let began = Instant::now();
        let dropped = finish(&mut receiver, 1 << 20, Duration::from_secs(5));
        assert!((1 << 20..2 << 20).contains(&dropped), "{dropped}");
        assert!(began.elapsed() < Duration::from_secs(2));
        drop(receiver);
        streaming.join().unwrap();
        // A client that sends nothing and does not close is waited for no longer than the time.
        let (_silent, mut receiver) = sockets();
        let began = Instant::now();
        assert_eq!(finish(&mut receiver, 1 << 20, Duration::from_millis(300)), 0);
        assert!((250..2000).contains(&began.elapsed().as_millis()), "{:?}", began.elapsed());
    }

    #[test]
    fn an_overflowing_upload_length_is_refused_before_writing() {
        let games = data::scratch("web-upload-length");
        let (_sender, mut receiver) = sockets();
        assert_eq!(upload(&web(games.clone()), &upload_request(u64::MAX, Vec::new()), &mut receiver).unwrap_err().0, 507);
        assert_eq!(fs::read_dir(&games).unwrap().count(), 0);
        fs::remove_dir_all(games).unwrap();
    }

    /// The page's language follows the console's, Polish unless English; and it knows a handheld.
    #[test]
    fn the_pages_language() {
        assert_eq!(lang_js(Some("en"), false), "const LANG = 'en';\nconst HANDHELD = false;\n");
        assert_eq!(lang_js(Some("pl"), false), "const LANG = 'pl';\nconst HANDHELD = false;\n");
        assert_eq!(lang_js(None, true), "const LANG = 'pl';\nconst HANDHELD = true;\n");
    }

    #[test]
    fn names_decode_and_stay_in_their_folder() {
        assert_eq!(decode("Chrono%20Trigger+(USA).sfc"), "Chrono Trigger (USA).sfc");
        assert_eq!(decode("%C5%BC%C3%B3%C5%82w"), "żółw");
        assert_eq!(decode("50%"), "50%");
        assert_eq!(decode("%4"), "%4");
        assert_eq!(safe("Golden Sun (USA, Europe).gba"), Some("Golden Sun (USA, Europe).gba"));
        for bad in ["", ".hidden", "../x.sfc", "a/b.sfc", "a\\b", "Zelda: X.sfc", "a\nb"] {
            assert_eq!(safe(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn dreamcast_uploads_use_ip_bin_to_distinguish_chd_files() {
        let games = data::scratch("web-place-dc");
        assert!(check_destination("dc", "Demo.CHD").is_ok());
        assert!(check_destination("dc", "Demo.zip").is_err());
        assert!(check_destination("dc", "Demo.iso").is_err());
        assert_eq!(place(&games, "Demo.chd"), Place::Unsorted);
        fs::create_dir_all(games.join(UNSORTED)).unwrap();
        fs::write(games.join(UNSORTED).join("Demo.chd"), crate::serial::tests::dreamcast_image()).unwrap();
        assert_eq!(place_disc(&games, "Demo.chd").unwrap(), Place::Console("dc", "zawartości"));
        assert!(games.join("dc/Demo.chd").is_file());
        fs::remove_dir_all(games).unwrap();
    }

    #[test]
    fn ps2_uploads_use_boot2_for_disc_images_and_accept_elf_programs() {
        let games = data::scratch("web-place-ps2");
        let waiting = games.join(UNSORTED);
        fs::create_dir_all(&waiting).unwrap();
        fs::create_dir_all(games.join("PlayStation 2")).unwrap();
        assert_eq!(place(&games, "Game.chd"), Place::Unsorted);
        assert_eq!(place(&games, "Demo.ELF"), Place::Console("ps2", "rozszerzeniu"));
        for (file, cnf) in [("Game.iso", "BOOT2 = cdrom0:\\SLUS_202.65;1"), ("Demo.ISO", "BOOT2=cdrom0:\\DEMO.ELF;1")] {
            assert_eq!(place(&games, file), Place::Unsorted);
            fs::write(waiting.join(file), crate::serial::tests::iso(b"SYSTEM.CNF;1", cnf.as_bytes())).unwrap();
            assert_eq!(place_disc(&games, file).unwrap(), Place::Console("ps2", "zawartości"));
            assert!(games.join("PlayStation 2").join(file).is_file());
        }
        for file in ["Game.iso", "Game.CHD", "Demo.elf"] {
            assert!(check_destination("ps2", file).is_ok());
        }
        for file in ["Game.zip", "Game.bin", "Game.cue", "Game.ps2"] {
            assert!(check_destination("ps2", file).is_err());
        }
        fs::remove_dir_all(games).unwrap();
    }

    #[test]
    fn only_a_bll_program_claims_a_shared_object_suffix() {
        let games = data::scratch("lynx-bll");
        let waiting = games.join(UNSORTED);
        fs::create_dir_all(&waiting).unwrap();
        assert_eq!(place(&games, "Demo.o"), Place::Unsorted);
        fs::write(waiting.join("Demo.o"), b"\x7fELF object").unwrap();
        assert_eq!(place_disc(&games, "Demo.o").unwrap(), Place::Unsorted);
        fs::write(waiting.join("Demo.o"), b"\x80\x08\x02\x00\x00\x0bBS93\xea").unwrap();
        assert_eq!(place_disc(&games, "Demo.o").unwrap(), Place::Console("lynx", "zawartości"));
        fs::remove_dir_all(games).unwrap();
    }

    #[test]
    fn add_ons_share_extensions_with_other_systems() {
        let games = data::scratch("add-on-media");
        let waiting = games.join(UNSORTED);
        fs::create_dir_all(&waiting).unwrap();
        for (file, id) in [("CD.SCD", "segacd"), ("CD.PCECD", "pcecd"), ("D.32X", "mars")] {
            assert_eq!(place(&games, file), Place::Console(id, "rozszerzeniu"));
        }
        for (file, size, offset, tag, id) in [
            ("MD.iso", 4096, 0, "SEGADISCSYSTEM", "segacd"),
            ("Raw.bin", 4704, 16, "SEGADISCSYSTEM", "segacd"),
            ("Track.img", 4704, 24, "SEGADISCSYSTEM", "segacd"),
            ("SCD.iso", 4096, 0x820, "PC Engine CD-ROM SYSTEM", "pcecd"),
            ("Shooter.bin", 8192, 0x100, "SEGA 32X", "mars"),
        ] {
            let mut disc = vec![0; size];
            disc[offset..offset+tag.len()].copy_from_slice(tag.as_bytes());
            fs::write(waiting.join(file), &disc[..size-1]).unwrap();
            assert_eq!(place_disc(&games, file).unwrap(), Place::Unsorted);
            fs::write(waiting.join(file), &disc).unwrap();
            assert_eq!(place_disc(&games, file).unwrap(), Place::Console(id, "zawartości"));
        }
        fs::remove_dir_all(games).unwrap();
    }

    #[test]
    fn xbox_uploads_check_both_signatures_for_a_shared_iso_extension() {
        let games = data::scratch("web-place-xbox");
        let waiting = games.join(UNSORTED);
        fs::create_dir_all(&waiting).unwrap();
        assert_eq!(place(&games, "Demo.XBE"), Place::Console("xbox", "rozszerzeniu"));
        assert_eq!(place(&games, "Game.xiso"), Place::Console("xbox", "rozszerzeniu"));
        assert_eq!(place(&games, "Game.iso"), Place::Unsorted);
        let mut disc = vec![0; 0x10800];
        let magic = b"MICROSOFT*XBOX*MEDIA";
        disc[0x10000..0x10014].copy_from_slice(magic);
        fs::write(waiting.join("Game.iso"), &disc).unwrap();
        assert_eq!(place_disc(&games, "Game.iso").unwrap(), Place::Unsorted);
        disc[0x107ec..].copy_from_slice(magic);
        fs::write(waiting.join("Game.iso"), &disc).unwrap();
        assert_eq!(place_disc(&games, "Game.iso").unwrap(), Place::Console("xbox", "zawartości"));
        assert!(games.join("xbox/Game.iso").is_file());
        assert!(check_destination("xbox", "Demo.xbe").is_ok());
        assert!(check_destination("xbox", "Game.zip").is_err());
        assert!(check_destination("xbox", "Game.chd").is_err());
        fs::remove_dir_all(games).unwrap();
    }

    #[test]
    fn gamecube_uploads_respect_the_disc_header_and_shared_card() {
        let games = data::scratch("web-place-gc");
        let waiting = games.join(UNSORTED);
        fs::create_dir_all(&waiting).unwrap();
        fs::create_dir_all(games.join("NGC")).unwrap();
        let mut disc = crate::serial::tests::gamecube_image(b"GALE", 0, 2);
        for file in ["Game.iso", "Game.RVZ"] {
            assert_eq!(place(&games, file), Place::Unsorted);
            fs::write(waiting.join(file), &disc).unwrap();
            assert_eq!(place_disc(&games, file).unwrap(), Place::Console("gamecube", "zawartości"));
            assert!(games.join("NGC").join(file).is_file());
        }
        fs::write(waiting.join("card-a.raw.iso"), &disc).unwrap();
        assert_eq!(place_disc(&games, "card-a.raw.iso").unwrap(), Place::Unsorted);
        disc[0x18..0x1c].copy_from_slice(&0x5d1c_9ea3u32.to_be_bytes());
        fs::write(waiting.join("Wii.iso"), &disc).unwrap();
        assert_eq!(place_disc(&games, "Wii.iso").unwrap(), Place::Unsorted);
        assert_eq!(place(&games, "Game.GCM"), Place::Console("gamecube", "rozszerzeniu"));
        assert_eq!(place(&games, "CARD-A.RAW.gcm"), Place::Unsorted);
        for file in ["Game.zip", "Game.wia", "Game.bin", "Card-A.Raw.rvz"] {
            assert!(check_destination("gamecube", file).is_err());
        }
        for file in ["Game.GCM", "Game.rvz", "Game.iso"] {
            assert!(check_destination("gamecube", file).is_ok());
        }
        fs::remove_dir_all(games).unwrap();
    }

    #[test]
    fn files_find_their_consoles() {
        let games = data::scratch("web-place");
        fs::create_dir_all(games.join("psx")).unwrap();
        fs::write(games.join("psx/Crash (USA).cue"), "FILE \"Crash (USA).bin\" BINARY\n  TRACK 01 MODE2/2352\n").unwrap();
        assert_eq!(place(&games, "Chrono Trigger (USA).sfc"), Place::Console("snes", "rozszerzeniu"));
        for name in ["game.st", "GAME.BS", "game.slot-b", "bsx.rom", "sufami.rom", "st018.rom", "game.msu", "game-2.pcm"] {
            assert_eq!(place(&games, name), Place::Console("snes", "rozszerzeniu"), "{name}");
        }
        for name in ["game.sgb", "sgb.rom"] {
            assert_eq!(place(&games, name), Place::Console("gb", "rozszerzeniu"));
        }
        assert_eq!(place(&games, "unknown.rom"), Place::Unsorted);
        assert_eq!(place(&games, "speech.pcm"), Place::Unsorted);
        assert_eq!(place(&games, "Crash (USA).bin"), Place::Track);
        assert_eq!(place(&games, "Wipeout (Europe) (Track 2).bin"), Place::Track);
        assert_eq!(place(&games, "moja_gra_v2.bin"), Place::Unsorted);
        assert_eq!(place(&games, "SCPH5501.BIN"), Place::Bios);
        assert_eq!(place(&games, "notes.txt"), Place::Unsorted);
        assert_eq!(place(&games, "Celeste Classic.p8.png"), Place::Console("pico8", "rozszerzeniu"));
        assert_eq!(place(&games, "screenshot.png"), Place::Unsorted);
        // A console's own extension wins over one it also reads; an archive waits to be looked into.
        assert_eq!(place(&games, "Tetris DX (World).gbc"), Place::Console("gbc", "rozszerzeniu"));
        assert_eq!(place(&games, "Tetris (World).gb"), Place::Console("gb", "rozszerzeniu"));
        assert_eq!(place(&games, "Mario (USA).zip"), Place::Unsorted);
        assert_eq!(place(&games, "Crash (USA).iso"), Place::Unsorted);
        assert_eq!(place(&games, "Crash (USA).pbp"), Place::Console("ps1", "rozszerzeniu"));
        // The PlayStation's folder already on the card is its folder.
        assert_eq!(folder(&games, "ps1").as_deref(), Some("psx"));
        assert_eq!(folder(&games, "gba").as_deref(), Some("gba"));
    }

    #[test]
    fn uploaded_isos_go_to_their_own_consoles_or_wait_for_a_choice() {
        use crate::serial::tests::iso;
        let games = data::scratch("web-place-iso");
        let waiting = games.join(UNSORTED);
        fs::create_dir_all(&waiting).unwrap();
        fs::create_dir_all(games.join("psx")).unwrap();
        fs::write(waiting.join("one.ISO"), iso(b"UMD_DATA.BIN", b"ULUS-10080|more")).unwrap();
        fs::write(waiting.join("two.iso"), iso(b"SYSTEM.CNF;1", b"BOOT = cdrom:\\SCUS_941.54;1")).unwrap();
        fs::write(waiting.join("three.iso"), iso(b"UMD_DATA.BIN", b"bad serial")).unwrap();
        let mut saturn = vec![0; 2048 * 32];
        saturn[..16].copy_from_slice(b"SEGA SEGASATURN ");
        fs::write(waiting.join("four.iso"), saturn).unwrap();
        assert_eq!(place_disc(&games, "four.iso").unwrap(), Place::Console("saturn", "zawartości"));
        assert!(games.join("saturn/four.iso").is_file());
        let mut track = vec![0; 2352 * 32];
        track[1..11].fill(0xff);
        track[15] = 1;
        track[16..32].copy_from_slice(b"SEGA SEGASATURN ");
        fs::write(waiting.join("track.BIN"), track).unwrap();
        assert_eq!(place(&games, "track.BIN"), Place::Unsorted);
        assert_eq!(place_disc(&games, "track.BIN").unwrap(), Place::Console("saturn", "zawartości"));
        assert!(check_destination("saturn", "Game.rvz").is_err());
        assert!(check_destination("saturn", "Game.CHD").is_ok());
        fs::copy(waiting.join("one.ISO"), waiting.join("Memory-Stick.iso")).unwrap();
        assert_eq!(place_disc(&games, "one.ISO").unwrap(), Place::Console("psp", "zawartości"));
        assert_eq!(place_disc(&games, "two.iso").unwrap(), Place::Console("ps1", "zawartości"));
        assert_eq!(place_disc(&games, "three.iso").unwrap(), Place::Unsorted);
        assert_eq!(place_disc(&games, "Memory-Stick.iso").unwrap(), Place::Unsorted);
        assert!(check_destination("psp", "Memory-Stick.iso").is_err());
        assert!(check_destination("psp", "console-key.iso").is_err());
        assert!(check_destination("psp", "Game.cso").is_err());
        assert!(check_destination("psp", "Game.zip").is_err());
        assert!(check_destination("psp", "Game.ISO").is_ok());
        assert!(games.join("psp/one.ISO").is_file());
        assert!(games.join("psx/two.iso").is_file());
        assert!(waiting.join("three.iso").is_file());
        fs::remove_dir_all(games).unwrap();
    }

    /// A .bin is a disc's track for a .cue that names it in other letters or with the folder it was made in.
    #[test]
    fn a_cue_names_its_tracks_in_any_letters_and_with_any_folder() {
        let games = data::scratch("web-place-tracks");
        fs::create_dir_all(games.join("psx")).unwrap();
        let cue = "FILE \"GAME.BIN\" BINARY\n  TRACK 01 MODE2/2352\nFILE \"C:\\dumps\\Two.bin\" BINARY\nFILE \"dir/Three.bin\" BINARY\n";
        fs::write(games.join("psx/Game.cue"), cue).unwrap();
        for track in ["Game.bin", "GAME.BIN", "two.BIN", "Two.bin", "Three.bin"] {
            assert_eq!(place(&games, track), Place::Track, "{track}");
        }
        for stray in ["Gam.bin", "Four.bin", "Game.bin.bin"] {
            assert_eq!(place(&games, stray), Place::Unsorted, "{stray}");
        }
        fs::remove_dir_all(games).unwrap();
    }

    /// A game whose file name starts with # is in the table like any other; only the lines before the column
    /// names are comments. A value that is no RetroAchievements hash is none.
    #[test]
    fn a_table_has_games_whose_names_start_with_a_hash() {
        let games = data::scratch("web-known");
        fs::create_dir_all(games.join("nes/media")).unwrap();
        let hash = "0123456789abcdef0123456789abcdef";
        let table = format!(
            "# sold games\n\nfile\tname\tra\n#1 Hit (USA).nes\tHit\t{hash}\nB.nes\tB\t../../etc/passwd\nC.nes\tC\t{}\n\nD.nes\tD\t\n",
            hash.to_uppercase()
        );
        fs::write(games.join("nes/media/games.tsv"), table).unwrap();
        let known = known(&games.join("nes"));
        assert_eq!(known.keys().collect::<Vec<_>>(), ["#1 Hit (USA).nes", "B.nes", "C.nes", "D.nes"]);
        assert_eq!(known["#1 Hit (USA).nes"].get("ra").map(String::as_str), Some(hash));
        assert_eq!(known["#1 Hit (USA).nes"].get("name").map(String::as_str), Some("Hit"));
        for file in ["B.nes", "C.nes", "D.nes"] {
            assert_eq!(known[file].get("ra").map_or("", String::as_str), "", "{file}");
        }
        fs::remove_dir_all(games).unwrap();
    }

    #[test]
    fn titles_and_browsers() {
        assert_eq!(title("Legend of Zelda, The - A Link to the Past (USA).sfc"), "The Legend of Zelda: A Link to the Past");
        assert_eq!(title("Golden Sun (USA, Europe).gba"), "Golden Sun");
        let iphone = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 Version/17.0 Mobile/15E148 Safari/604.1";
        assert_eq!(browser(iphone), "Safari · iPhone");
        let android = "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 Chrome/120.0 Mobile Safari/537.36";
        assert_eq!(browser(android), "Chrome · Android");
        assert_eq!(browser("curl/8.0"), "Przeglądarka");
        assert_eq!(q("a\"b\\c\n"), "\"a\\\"b\\\\c\\u000a\"");
    }
}
