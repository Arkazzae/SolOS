//! Saves in the cloud: a server of the console owner's own, spoken to by the
//! cloud protocol in docs/cloud.md (API v2). A save is
//! kept in the cloud under its profile's key, on the card under the profile's
//! directory; a path in this file is <console>/<game>/<file> either way.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use ureq::RequestBuilder;
use ureq::http::Response;

use crate::backup::{replace_dated, sane};
use crate::{data, ntp};

type Res<T> = Result<T, Box<dyn Error>>;

/// What a sync's body may take whatever its size (a list, a small save); a larger one gets more, by SLOWEST.
const SYNC_TIMEOUT: Duration = Duration::from_secs(30);

/// How long connecting may take (name, TCP, TLS), and how long the cloud may take to answer a request, and
/// a transfer may stand still: a hung connection must not hold Wi-Fi on, but a slow one is not a hung one.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const PATIENCE: Duration = Duration::from_secs(60);

/// The slowest link, in bytes a second, on which a body still has to arrive: its time is the client's base
/// and its size at this rate. The Zero 2 W's Wi-Fi did 1 MB/s; a weak signal does a tenth of that.
const SLOWEST: u64 = 16 * 1024;

#[derive(Clone)]
pub struct Config {
    pub url: String,
    pub token: String,
    /// The console's id in the cloud, which notes who wrote what.
    pub console: String,
}

/// The link to the cloud (its address, token and the console's id), which every profile shares.
fn link_dir() -> PathBuf {
    data::root().join("cloud")
}

/// What the syncs of the current profile remember (synced, conflicts).
fn state_dir() -> PathBuf {
    data::user_dir().join("cloud")
}

/// Whether this is a profile's name in the cloud (docs/ui.md): 1 to 32 of a-z, 0-9 and -.
fn valid_key(key: &str) -> bool {
    (1..=32).contains(&key.len()) && key.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The key of the profile whose directory this is: the `key` line of its `profile` file when it is a valid one,
/// else p<id>, as a profile with no file or no line has it.
fn key_in(dir: &Path, id: u32) -> String {
    let given = data::read_keys(&dir.join("profile")).ok().and_then(|mut keys| keys.remove("key"));
    given.filter(|key| valid_key(key)).unwrap_or_else(|| format!("p{id}"))
}

/// The key of the profile this run works on.
pub fn profile_key() -> String {
    key_in(&data::user_dir(), data::user())
}

impl Config {
    pub fn load() -> Res<Option<Config>> {
        let mut keys = data::read_keys(&link_dir().join("config"))?;
        let mut take = |k: &str| keys.remove(k).filter(|v| !v.is_empty());
        Ok(match (take("url"), take("token"), take("console")) {
            (Some(url), Some(token), Some(console)) => Some(Config { url, token, console }),
            _ => None,
        })
    }

    fn save(&self) -> io::Result<()> {
        let text = format!("# Sol OS cloud (docs/cloud.md)\nurl={}\ntoken={}\nconsole={}\n", self.url, self.token, self.console);
        data::replace_mode(&link_dir().join("config"), text.as_bytes(), 0o600)
    }
}

pub fn linked() -> Res<Config> {
    Config::load()?.ok_or_else(|| "the cloud is not linked (sold cloud link URL TOKEN)".into())
}

/// A save in the cloud, as a line of its list gives it.
#[derive(Clone, Debug, PartialEq)]
pub struct Remote {
    /// None when the save was deleted (the cloud keeps its versions).
    pub sha256: Option<String>,
    pub size: u64,
    pub by: String,
    /// When the save was written on the console that sent it, in Unix seconds; 0 when that is not known.
    pub mtime: u64,
}

/// Remote names are later joined to the data directory. Reject aliases and control bytes
/// before they can become local paths or fields in the sync records.
fn relative_path(path: &str) -> bool {
    !path.is_empty() && path.len() <= 512 && !path.chars().any(char::is_control)
        && path.split('/').all(|part| !part.is_empty() && !part.starts_with('.'))
}

fn check_save_path(path: &str) -> Res<()> {
    let mut parts = path.split('/');
    let game = matches!((parts.next(), parts.next(), parts.next(), parts.next()),
        (Some(sys), Some(name), Some(_), None) if !data::shared_save(sys, name));
    if !relative_path(path) || !game || path.ends_with(".cloud") {
        return Err(format!("invalid save path: {path:?}").into());
    }
    Ok(())
}

/// A line of the list of saves: hash (- for deleted), size, console, time, path.
pub fn parse_line(line: &str) -> Option<(String, Remote)> {
    let mut f = line.splitn(5, '\t');
    let (sha256, size, by, mtime, path) = (f.next()?, f.next()?, f.next()?, f.next()?, f.next()?);
    if !relative_path(path)
        || (sha256 != "-" && (sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))))
        || by.is_empty() || by.len() > 32 || !by.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return None;
    }
    let sha256 = (sha256 != "-").then(|| sha256.to_owned());
    Some((path.to_owned(), Remote { sha256, size: size.parse().ok()?, by: by.to_owned(), mtime: mtime.parse().ok()? }))
}

fn parse_list(body: &str) -> Res<Vec<(String, Remote)>> {
    body.lines().filter(|line| !line.is_empty()).map(|line| {
        parse_line(line).ok_or_else(|| "invalid entry in the cloud's list".into())
    }).collect()
}

/// A line of the list of backups, which keeps API v1's four columns: hash, size, console, name. The name and
/// the size.
fn parse_backup(line: &str) -> Option<(String, u64)> {
    let mut f = line.splitn(4, '\t');
    let (_hash, size, _by, name) = (f.next()?, f.next()?, f.next()?, f.next()?);
    relative_path(name).then_some(())?;
    Some((name.to_owned(), size.parse().ok()?))
}

/// What the cloud said to a write: done, or another version is there now
/// (409: a conflict, or another console got there first).
#[derive(Debug, PartialEq)]
pub enum Written {
    Done,
    Refused(Option<Remote>),
}

/// A path for the URL: each segment percent-encoded, all but the unreserved
/// characters (RFC 3986), so the cloud gets back exactly these bytes.
fn encode(path: &str) -> String {
    let segment = |s: &str| -> String {
        s.bytes()
            .map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") })
            .collect()
    };
    path.split('/').map(segment).collect::<Vec<_>>().join("/")
}

/// A request that got no answer, or lost it on the way: the network failed, not the one save it was about.
#[derive(Debug)]
struct Unreachable(String);

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for Unreachable {}

fn net(e: ureq::Error) -> Box<dyn Error> {
    let msg = e.to_string();
    if msg.to_lowercase().contains("certificate") {
        Box::new(Unreachable(format!("{msg} (is the clock right? sold time sets it)")))
    } else {
        Box::new(Unreachable(msg))
    }
}

/// What a Worker that has no API v2 (a 404 for a route that must exist; a 410) gets said to it.
const OLDER: &str = "the Worker is older than this console (it has no API v2): deploy cloud/ again";

fn refused(status: u16, body: &str) -> Box<dyn Error> {
    match status {
        401 => "the cloud refused the token".into(),
        503 => "the cloud has no token set (SOL_TOKEN)".into(),
        410 => OLDER.into(),
        // Not ours, perhaps: a web page's first line is enough to tell.
        _ => format!("the cloud answered {status}: {:.120}", body.trim().lines().next().unwrap_or("")).into(),
    }
}

/// refused, for a route a Worker with API v2 always has: a 404 there is an older Worker.
fn refused_route(status: u16, body: &str) -> Box<dyn Error> {
    if status == 404 { OLDER.into() } else { refused(status, body) }
}

fn text(mut r: Response<ureq::Body>) -> Res<String> {
    Ok(r.body_mut().read_to_string().map_err(net)?)
}

/// The whole body, however large (a backup can pass ureq's 10 MB default).
fn bytes(r: Response<ureq::Body>) -> Res<Vec<u8>> {
    let mut out = Vec::new();
    r.into_body().into_reader().read_to_end(&mut out).map_err(|e| Unreachable(e.to_string()))?;
    Ok(out)
}

/// A save as the cloud gives it.
#[derive(Debug, PartialEq)]
pub struct Fetched {
    pub sha256: String,
    pub body: Vec<u8>,
    /// When it was written on the console that sent it, in Unix seconds; 0 when that is not known.
    pub mtime: u64,
}

pub struct Client {
    agent: ureq::Agent,
    cfg: Config,
    /// The profile's name in the cloud, which its saves are kept under.
    key: String,
    /// What a body may take whatever its size; see budget.
    base: Duration,
}

impl Client {
    /// base is the time a body may take whatever its size (a transfer of known size gets more). No timeout
    /// spans the whole request, which a save of tens of MB on a weak link could never keep: connecting, the
    /// answer and a standstill have their own, and a body its budget.
    pub fn new(cfg: Config, base: Duration, key: String) -> Res<Client> {
        if cfg.url.starts_with("https:") {
            ntp::ensure()?;
        }
        // 409 and 404 are answers here, not failures.
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_resolve(Some(CONNECT_TIMEOUT))
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(PATIENCE))
            .timeout_per_read(Some(PATIENCE))
            .timeout_per_write(Some(PATIENCE))
            .timeout_send_body(Some(base))
            .timeout_recv_body(Some(base))
            .build()
            .into();
        Ok(Client { agent, cfg, key, base })
    }

    /// The time a body of this many bytes may take to cross.
    fn budget(&self, size: u64) -> Duration {
        self.base + Duration::from_secs(size / SLOWEST)
    }

    /// A request that sends or receives a body of about this size.
    fn sized<B>(&self, request: RequestBuilder<B>, size: u64) -> RequestBuilder<B> {
        let budget = self.budget(size);
        request.config().timeout_send_body(Some(budget)).timeout_recv_body(Some(budget)).build()
    }

    pub fn connect(base: Duration) -> Res<Client> {
        Client::new(linked()?, base, profile_key())
    }

    fn url(&self, route: &str) -> String {
        format!("{}/v2/{route}", self.cfg.url)
    }

    /// A save's route: under the profile's key. The path is encoded, the key has nothing to encode.
    fn save_route(&self, path: &str) -> String {
        format!("saves/{}/{}", self.key, encode(path))
    }

    fn auth<B>(&self, b: RequestBuilder<B>) -> RequestBuilder<B> {
        b.header("authorization", format!("Bearer {}", self.cfg.token)).header("x-sol-console", &self.cfg.console)
    }

    pub fn ping(&self) -> Res<()> {
        let r = self.auth(self.agent.get(self.url("ping"))).call().map_err(net)?;
        let status = r.status().as_u16();
        let body = text(r)?;
        if status == 200 && body.trim() == "ok" { Ok(()) } else { Err(refused_route(status, &body)) }
    }

    /// The body of a list the Worker keeps.
    fn list(&self, route: &str) -> Res<String> {
        let r = self.auth(self.agent.get(self.url(route))).call().map_err(net)?;
        let status = r.status().as_u16();
        let body = text(r)?;
        if status != 200 {
            return Err(refused_route(status, &body));
        }
        Ok(body)
    }

    /// The box art packs the cloud keeps: file name and size.
    pub fn packs(&self) -> Res<Vec<(String, u64)>> {
        let body = self.list("packs")?;
        Ok(body.lines().filter_map(|l| l.split_once(' ')).filter_map(|(n, s)| Some((n.to_owned(), s.parse().ok()?))).collect())
    }

    /// A pack into out, as it comes (a PlayStation's is over 100 MB); its size.
    pub fn pack(&self, name: &str, out: &mut dyn std::io::Write) -> Res<u64> {
        let r = self.auth(self.agent.get(self.url(&format!("packs/{}", encode(name))))).call().map_err(net)?;
        let status = r.status().as_u16();
        if status != 200 {
            return Err(refused(status, &text(r)?));
        }
        Ok(std::io::copy(&mut r.into_body().into_reader(), out)?)
    }

    /// Every save of the profile in the cloud, deleted ones included. A name that is not a save's is left out,
    /// with a message: the other saves still sync.
    pub fn saves(&self) -> Res<BTreeMap<String, Remote>> {
        let saves = parse_list(&self.list(&format!("saves?user={}", self.key))?)?;
        let named = |(path, _): &(String, Remote)| {
            check_save_path(path).map_err(|why| eprintln!("sold: cloud: {why}, left alone")).is_ok()
        };
        Ok(saves.into_iter().filter(named).collect())
    }

    /// A save's current version, its hash checked and the time it was written; None when there is none. size is
    /// what the list says it is, for the time it may take to come.
    pub fn fetch(&self, path: &str, size: u64) -> Res<Option<Fetched>> {
        let get = self.auth(self.agent.get(self.url(&self.save_route(path))));
        let r = self.sized(get, size).call().map_err(net)?;
        match r.status().as_u16() {
            200 => {}
            404 => return Ok(None),
            status => return Err(refused(status, &text(r)?)),
        }
        let header = |name: &str| r.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        let sha256 = header("x-sol-sha256").unwrap_or_default();
        let mtime = header("x-sol-mtime").and_then(|v| v.parse().ok()).unwrap_or(0);
        let body = bytes(r)?;
        if data::sha256(&body) != sha256 {
            return Err(format!("{path} came from the cloud damaged").into());
        }
        Ok(Some(Fetched { sha256, body, mtime }))
    }

    fn written(r: Response<ureq::Body>) -> Res<Written> {
        let status = r.status().as_u16();
        let body = text(r)?;
        match status {
            200 => Ok(Written::Done),
            409 => Ok(Written::Refused(body.lines().next().and_then(parse_line).map(|(_, r)| r))),
            _ => Err(refused_route(status, &body)),
        }
    }

    /// Writes a save over base, the version last seen in the cloud. mtime is when it was written, in Unix
    /// seconds (0 when that is not known).
    pub fn put(&self, path: &str, body: &[u8], base: Option<&str>, mtime: u64) -> Res<Written> {
        let r = self
            .sized(self.auth(self.agent.put(self.url(&self.save_route(path)))), body.len() as u64)
            .header("x-sol-sha256", data::sha256(body))
            .header("x-sol-base", base.unwrap_or("none"))
            .header("x-sol-mtime", mtime.to_string())
            .send(body)
            .map_err(net)?;
        Client::written(r)
    }

    pub fn delete(&self, path: &str, base: Option<&str>) -> Res<Written> {
        let r = self
            .auth(self.agent.delete(self.url(&self.save_route(path))))
            .header("x-sol-base", base.unwrap_or("none"))
            .call()
            .map_err(net)?;
        Client::written(r)
    }

    /// Sends a backup; the cloud names it.
    pub fn put_backup(&self, body: &[u8]) -> Res<String> {
        let r = self
            .sized(self.auth(self.agent.put(self.url("backups"))), body.len() as u64)
            .header("x-sol-sha256", data::sha256(body))
            .send(body)
            .map_err(net)?;
        let status = r.status().as_u16();
        let answer = text(r)?;
        if status != 201 {
            return Err(refused_route(status, &answer));
        }
        Ok(answer.trim().to_owned())
    }

    /// The backups the cloud keeps, every console's: name and size.
    pub fn backups(&self) -> Res<Vec<(String, u64)>> {
        self.list("backups")?.lines().filter(|line| !line.is_empty()).map(|line| {
            parse_backup(line).ok_or_else(|| "invalid entry in the cloud's list of backups".into())
        }).collect()
    }

    pub fn fetch_backup(&self, name: &str) -> Res<Vec<u8>> {
        let r = self.auth(self.agent.get(self.url(&format!("backups/{}", encode(name))))).call().map_err(net)?;
        let status = r.status().as_u16();
        if status != 200 {
            return Err(refused(status, &text(r)?));
        }
        let sha256 = r.headers().get("x-sol-sha256").and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
        let body = bytes(r)?;
        if data::sha256(&body) != sha256 {
            return Err(format!("the backup {name} came from the cloud damaged").into());
        }
        Ok(body)
    }
}

/// The versions of the saves at the last sync (S in docs/cloud.md):
/// "<sha256>\t<path>" lines.
fn load_synced(cloud: &Path) -> Res<BTreeMap<String, String>> {
    let text = match fs::read_to_string(cloud.join("synced")) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    Ok(text.lines().filter_map(|l| l.split_once('\t')).map(|(sha, path)| (path.to_owned(), sha.to_owned())).collect())
}

fn save_synced(cloud: &Path, synced: &BTreeMap<String, String>) -> io::Result<()> {
    let text: String = synced.iter().map(|(path, sha)| format!("{sha}\t{path}\n")).collect();
    data::replace(&cloud.join("synced"), text.as_bytes())
}

/// The saves waiting for the UI to ask which version stays, a path a line.
pub fn load_conflicts(cloud: &Path) -> Res<BTreeSet<String>> {
    match fs::read_to_string(cloud.join("conflicts")) {
        Ok(t) => Ok(t.lines().filter(|l| !l.is_empty()).map(str::to_owned).collect()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(e) => Err(e.into()),
    }
}

fn save_conflicts(cloud: &Path, conflicts: &BTreeSet<String>) -> io::Result<()> {
    let text: String = conflicts.iter().map(|p| format!("{p}\n")).collect();
    data::replace(&cloud.join("conflicts"), text.as_bytes())
}

/// What a sync does with a save, from its version on the card (local), at
/// the last sync (synced) and in the cloud (remote); None is no file.
#[derive(Debug, PartialEq)]
enum Action {
    Nothing,
    /// Both sides agree already: only the record of the last sync changes.
    Record,
    Download,
    RemoveLocal,
    Upload,
    DeleteRemote,
    Conflict,
}

/// The table in docs/cloud.md.
fn decide(local: Option<&str>, synced: Option<&str>, remote: Option<&str>) -> Action {
    if local == remote {
        return if synced == local { Action::Nothing } else { Action::Record };
    }
    if local == synced {
        return if remote.is_some() { Action::Download } else { Action::RemoveLocal };
    }
    if remote == synced {
        return if local.is_some() { Action::Upload } else { Action::DeleteRemote };
    }
    // Both changed. A deletion on one side loses to a change on the other.
    match (local, remote) {
        (Some(_), Some(_)) => Action::Conflict,
        (None, _) => Action::Download,
        (_, None) => Action::Upload,
    }
}

fn with_suffix(file: &Path, suffix: &str) -> PathBuf {
    let mut name = file.file_name().unwrap_or_default().to_owned();
    name.push(suffix);
    file.with_file_name(name)
}

#[derive(Default)]
struct Tally {
    sent: usize,
    fetched: usize,
    removed: usize,
    conflicts: usize,
    /// Left for the next sync: another console wrote first, a game is being played, or the file changed
    /// while the sync ran.
    raced: usize,
    /// Saves a sync could not do anything with, the others went on: what was wrong with the first.
    failed: usize,
    first_failure: Option<String>,
}

/// What a sync needs of the cloud besides its list, so that its rules can be tried without one.
trait Store {
    fn fetch(&self, path: &str, size: u64) -> Res<Option<Fetched>>;
    fn put(&self, path: &str, body: &[u8], base: Option<&str>, mtime: u64) -> Res<Written>;
    fn delete(&self, path: &str, base: Option<&str>) -> Res<Written>;
}

impl Store for Client {
    fn fetch(&self, path: &str, size: u64) -> Res<Option<Fetched>> {
        Client::fetch(self, path, size)
    }

    fn put(&self, path: &str, body: &[u8], base: Option<&str>, mtime: u64) -> Res<Written> {
        Client::put(self, path, body, base, mtime)
    }

    fn delete(&self, path: &str, base: Option<&str>) -> Res<Written> {
        Client::delete(self, path, base)
    }
}

/// Where a sync works: the saves, the directory of its records (synced, conflicts) and the marker the game
/// host keeps while a game is loaded.
struct Places {
    saves: PathBuf,
    cloud: PathBuf,
    playing: PathBuf,
}

impl Places {
    fn here() -> Places {
        let playing = std::env::var_os("SOL_PLAYING").map_or_else(|| PathBuf::from("/run/sol-playing"), PathBuf::from);
        Places { saves: data::saves(), cloud: state_dir(), playing }
    }
}

/// The save directory (console/game, relative to the saves) of the game being played: the host's marker holds
/// one line, "<pid>\t<console>/<game>". No marker, one that cannot be read, or a process that is gone (a crash
/// leaves the file) means nobody is playing.
fn playing(marker: &Path) -> Option<String> {
    let text = fs::read_to_string(marker).ok()?;
    let (pid, game) = text.lines().next()?.split_once('\t')?;
    let pid: u32 = pid.trim().parse().ok()?;
    let game = game.trim_matches('/');
    // A game is a console and a name: a marker that names less would hold back every game of a console.
    let named = game.split_once('/').is_some_and(|(console, name)| {
        !console.is_empty() && !name.is_empty() && !name.contains('/')
    });
    if !named || !Path::new("/proc").join(pid.to_string()).exists() {
        return None;
    }
    Some(game.to_owned())
}

/// The hash of a save on the card now; None when it is not there.
fn on_card(file: &Path) -> Res<Option<String>> {
    match data::sha256_file(file) {
        Ok(sha) => Ok(Some(sha)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// A save's bytes and the time to tell the cloud it was written: its file's modification time, if that is one a
/// console could have written (the Zero 2 W has no clock until it has the time from the network), else 0.
fn read_dated(file: &Path) -> io::Result<(Vec<u8>, u64)> {
    let mut file = fs::File::open(file)?;
    let modified = file.metadata()?.modified().ok();
    let secs = modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs());
    let mut body = Vec::new();
    file.read_to_end(&mut body)?;
    Ok((body, if sane(secs).is_some() { secs } else { 0 }))
}

/// What became of a save in a sync.
enum Outcome {
    /// Done, or nothing to do: it is not in conflict.
    Settled,
    /// Both sides changed; the cloud's version waits as <file>.cloud for the UI to ask.
    Conflict,
    /// Not touched, with its record and its conflict, if it has one.
    Left,
}

/// One sync's state: what the card had when it began (local), and what it has decided since.
struct Run<'a> {
    store: &'a dyn Store,
    places: &'a Places,
    remote: &'a BTreeMap<String, Remote>,
    local: BTreeMap<String, String>,
    synced: BTreeMap<String, String>,
    /// The saves waiting for a decision: those of the last sync, less the ones this one settled.
    conflicts: BTreeSet<String>,
    tally: Tally,
}

impl Run<'_> {
    /// Whether the game being played owns this save. The marker is read at each use: a game can start at
    /// any moment, also while a save is on its way.
    fn left_alone(&self, path: &str) -> bool {
        playing(&self.places.playing)
            .is_some_and(|game| path.strip_prefix(game.as_str()).is_some_and(|rest| rest.starts_with('/')))
    }

    fn leave(&mut self) -> Res<Outcome> {
        self.tally.raced += 1;
        Ok(Outcome::Left)
    }

    /// One save. An error leaves everything about it as it was.
    fn path(&mut self, path: &str) -> Res<()> {
        match self.act(path)? {
            Outcome::Left => {}
            Outcome::Conflict => {
                self.conflicts.insert(path.to_owned());
            }
            Outcome::Settled => {
                if self.conflicts.remove(path) {
                    let _ = fs::remove_file(with_suffix(&self.places.saves.join(path), ".cloud"));
                }
            }
        }
        Ok(())
    }

    fn act(&mut self, path: &str) -> Res<Outcome> {
        let l = self.local.get(path).cloned();
        let known = self.remote.contains_key(path);
        let r = self.remote.get(path).and_then(|r| r.sha256.clone());
        let size = self.remote.get(path).map_or(0, |r| r.size);
        // Not in the cloud at all, not even deleted: it lost the save (a new bucket, say), so it counts as
        // never sent, not as deleted.
        let s = if known { self.synced.get(path).cloned() } else { None };
        let action = decide(l.as_deref(), s.as_deref(), r.as_deref());
        // A game being played has loaded its saves and writes them again when it ends: whatever the sync
        // changed now would be lost to it or would replace what it wrote.
        if action != Action::Nothing && self.left_alone(path) {
            return self.leave();
        }
        if !known {
            self.synced.remove(path);
        }
        let file = self.places.saves.join(path);
        let theirs = with_suffix(&file, ".cloud");
        match action {
            Action::Nothing => {}
            Action::Record => {
                match l {
                    Some(sha) => self.synced.insert(path.to_owned(), sha),
                    None => self.synced.remove(path),
                };
            }
            Action::Download => {
                if let Some(Fetched { sha256: sha, body, mtime }) = self.store.fetch(path, size)? {
                    // The body took a while to come, and the file or the game may have changed since the
                    // start. Look again right before the file is replaced: what is there then is decided
                    // as when the card had changed all along (the card's version stays, the cloud's waits
                    // as <file>.cloud).
                    let now = on_card(&file)?;
                    if self.left_alone(path) {
                        return self.leave();
                    }
                    let again =
                        if now == l { Action::Download } else { decide(now.as_deref(), s.as_deref(), Some(&sha)) };
                    match again {
                        Action::Download => {
                            replace_dated(&file, &body, sane(mtime))?;
                            self.synced.insert(path.to_owned(), sha);
                            self.tally.fetched += 1;
                        }
                        Action::Record => {
                            self.synced.insert(path.to_owned(), sha);
                        }
                        _ => {
                            replace_dated(&theirs, &body, sane(mtime))?;
                            self.tally.conflicts += 1;
                            return Ok(Outcome::Conflict);
                        }
                    }
                }
            }
            Action::RemoveLocal => {
                // What is there now is not what the cloud deleted: it is a change on the card, which the
                // next sync sends.
                if on_card(&file)? == l {
                    fs::remove_file(&file)?;
                    self.synced.remove(path);
                    self.tally.removed += 1;
                } else {
                    self.tally.raced += 1;
                }
            }
            Action::Upload => {
                // Hashed again from the bytes sent, in case the file changed since.
                let (body, mtime) = read_dated(&file)?;
                match self.store.put(path, &body, r.as_deref(), mtime)? {
                    Written::Done => {
                        self.synced.insert(path.to_owned(), data::sha256(&body));
                        self.tally.sent += 1;
                    }
                    Written::Refused(_) => self.tally.raced += 1,
                }
            }
            Action::DeleteRemote => {
                // A save that came back is not one to delete.
                if on_card(&file)?.is_some() {
                    self.tally.raced += 1;
                } else {
                    match self.store.delete(path, r.as_deref())? {
                        Written::Done => {
                            self.synced.remove(path);
                            self.tally.removed += 1;
                        }
                        Written::Refused(_) => self.tally.raced += 1,
                    }
                }
            }
            Action::Conflict => {
                let have = fs::read(&theirs).ok().map(|b| data::sha256(&b));
                if have != r {
                    if let Some(fetched) = self.store.fetch(path, size)? {
                        replace_dated(&theirs, &fetched.body, sane(fetched.mtime))?;
                    }
                }
                self.tally.conflicts += 1;
                return Ok(Outcome::Conflict);
            }
        }
        Ok(Outcome::Settled)
    }
}

/// A save that failed: said at once, counted, and the first kept for the error the sync ends with.
fn failed(tally: &mut Tally, path: &str, why: &dyn std::fmt::Display) {
    eprintln!("sold: cloud: {path}: {why}");
    tally.failed += 1;
    tally.first_failure.get_or_insert_with(|| format!("{path}: {why}"));
}

/// How many saves in a row may fail for want of a network before a sync gives up on the rest: each waits
/// out its timeouts, and a connection that is gone does not come back for the next save.
const UNREACHABLE_IN_A_ROW: usize = 3;

/// One list from the cloud (remote), then only what differs. A save that fails is reported and the others go
/// on; the failures are in the tally. The record of the last sync is written once, at the end: a power cut
/// before that leaves saves already sent or fetched, which the next sync finds equal on both sides and only
/// records.
fn sync_with(store: &dyn Store, remote: &BTreeMap<String, Remote>, places: &Places) -> Res<Tally> {
    let synced = load_synced(&places.cloud)?;
    let was_in_conflict = load_conflicts(&places.cloud)?;
    let mut tally = Tally::default();
    let mut local = BTreeMap::new();
    let mut unread = BTreeSet::new();
    for path in data::walk_saves(&places.saves, false)? {
        // Without its hash a save is neither on the card nor off it: it waits for the next sync.
        match fs::read(places.saves.join(&path)) {
            Ok(bytes) => {
                local.insert(path, data::sha256(&bytes));
            }
            Err(why) => {
                failed(&mut tally, &path, &why);
                unread.insert(path);
            }
        }
    }
    let known = local.keys().chain(remote.keys()).chain(synced.keys()).chain(&was_in_conflict);
    let paths: BTreeSet<String> = known.cloned().collect();
    // Names that are not a save's, remembered ones too, are left alone with a message: no save is replaced
    // or removed by a name that could reach beyond the saves.
    let paths: Vec<&String> = paths
        .iter()
        .filter(|path| !unread.contains(*path))
        .filter(|path| check_save_path(path).map_err(|why| eprintln!("sold: cloud: {why}, left alone")).is_ok())
        .collect();
    let mut run = Run { store, places, remote, local, synced, conflicts: was_in_conflict, tally };
    let mut unreachable = 0;
    for (n, path) in paths.iter().enumerate() {
        match run.path(path) {
            Ok(()) => unreachable = 0,
            Err(why) => {
                failed(&mut run.tally, path, &why);
                unreachable = if why.is::<Unreachable>() { unreachable + 1 } else { 0 };
                if unreachable == UNREACHABLE_IN_A_ROW {
                    let left = paths.len() - n - 1;
                    eprintln!("sold: cloud: the cloud does not answer, {left} saves left for the next sync");
                    run.tally.raced += left;
                    break;
                }
            }
        }
    }
    save_synced(&places.cloud, &run.synced)?;
    save_conflicts(&places.cloud, &run.conflicts)?;
    Ok(run.tally)
}

/// sold cloud sync.
pub fn sync(after_game: bool) -> Res<()> {
    if after_game && data::setting("saves.upload").as_deref() == Some("manual") {
        println!("sold: saves.upload=manual, nothing sent");
        return Ok(());
    }
    let client = Client::connect(SYNC_TIMEOUT)?;
    let remote = client.saves()?;
    let tally = sync_with(&client, &remote, &Places::here())?;
    let Tally { sent, fetched, removed, conflicts, raced, failed, first_failure } = tally;
    let failures = if failed > 0 { format!(", {failed} failed") } else { String::new() };
    println!("sold: cloud: {sent} sent, {fetched} fetched, {removed} removed, {conflicts} in conflict, \
              {raced} for the next sync{failures}");
    match first_failure {
        Some(first) => Err(format!("{failed} saves could not be synced, the others are done (first: {first})").into()),
        None => Ok(()),
    }
}

/// sold cloud resolve: keeps the card's version of a save in conflict (sent
/// to the cloud) or the cloud's; the other stays as <file>.copy.
pub fn resolve(path: &str, keep_local: bool) -> Res<()> {
    check_save_path(path)?;
    let cloud = state_dir();
    let mut conflicts = load_conflicts(&cloud)?;
    if !conflicts.contains(path) {
        return Err(format!("{path} is not in conflict").into());
    }
    let file = data::saves().join(path);
    let theirs = with_suffix(&file, ".cloud");
    let copy = with_suffix(&file, ".copy");
    let theirs_sha = data::sha256(&fs::read(&theirs)?);
    let mut synced = load_synced(&cloud)?;
    if keep_local {
        let (mine, mtime) = read_dated(&file)?;
        if let Written::Refused(_) = Client::connect(SYNC_TIMEOUT)?.put(path, &mine, Some(&theirs_sha), mtime)? {
            return Err("the cloud's version changed again: sync, then resolve".into());
        }
        data::rename(&theirs, &copy)?;
        synced.insert(path.to_owned(), data::sha256(&mine));
    } else {
        if file.exists() {
            data::rename(&file, &copy)?;
        }
        data::rename(&theirs, &file)?;
        synced.insert(path.to_owned(), theirs_sha);
    }
    conflicts.remove(path);
    save_synced(&cloud, &synced)?;
    save_conflicts(&cloud, &conflicts)?;
    println!("sold: {path}: kept the {} version, the other is {}", if keep_local { "card's" } else { "cloud's" },
        copy.file_name().unwrap_or_default().to_string_lossy());
    Ok(())
}

fn new_id() -> Res<String> {
    let mut b = [0u8; 4];
    fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(format!("sol-{}", b.iter().map(|b| format!("{b:02x}")).collect::<String>()))
}

/// What the last syncs knew, for a cloud that is not the one linked any more: of every profile on the card,
/// not only the current one, which the link is shared with.
fn forget() -> io::Result<()> {
    forget_in(&data::root())
}

fn forget_in(root: &Path) -> io::Result<()> {
    let users = match fs::read_dir(root.join("users")) {
        Ok(users) => users,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    for user in users {
        let user = user?;
        if !user.file_type()?.is_dir() {
            continue;
        }
        for f in ["synced", "conflicts"] {
            match fs::remove_file(user.path().join("cloud").join(f)) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
    }
    Ok(())
}

/// sold cloud link: checks the address and token, then keeps them.
pub fn link(url: &str, token: &str) -> Res<()> {
    let url = url.trim_end_matches('/').to_owned();
    if !url.starts_with("https://") && !url.starts_with("http://") {
        return Err("the address must start with https://".into());
    }
    let old = Config::load()?;
    let console = match &old {
        Some(c) => c.console.clone(),
        None => new_id()?,
    };
    let cfg = Config { url, token: token.to_owned(), console };
    Client::new(cfg.clone(), SYNC_TIMEOUT, profile_key())?.ping()?;
    if old.is_none_or(|o| o.url != cfg.url) {
        forget()?;
    }
    cfg.save()?;
    println!("sold: linked to {} as {}", cfg.url, cfg.console);
    Ok(())
}

pub fn unlink() -> Res<()> {
    forget()?;
    match fs::remove_file(link_dir().join("config")) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    println!("sold: the cloud is unlinked; the saves stay on the card");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::*;
    use std::cell::{Cell, RefCell};
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};

    #[test]
    fn decides_by_the_table() {
        let (a, b, c) = (Some("a"), Some("b"), Some("c"));
        // L = C
        assert_eq!(decide(a, a, a), Nothing);
        assert_eq!(decide(None, None, None), Nothing);
        assert_eq!(decide(a, None, a), Record);
        assert_eq!(decide(a, b, a), Record);
        assert_eq!(decide(None, a, None), Record);
        // L = S, C changed or deleted
        assert_eq!(decide(a, a, b), Download);
        assert_eq!(decide(None, None, a), Download);
        assert_eq!(decide(a, a, None), RemoveLocal);
        // C = S, L changed or deleted
        assert_eq!(decide(b, a, a), Upload);
        assert_eq!(decide(a, None, None), Upload);
        assert_eq!(decide(None, a, a), DeleteRemote);
        // both changed
        assert_eq!(decide(b, a, c), Conflict);
        assert_eq!(decide(a, None, b), Conflict);
        assert_eq!(decide(None, a, b), Download);
        assert_eq!(decide(b, a, None), Upload);
    }

    #[test]
    fn a_power_cut_before_the_record_is_written_heals() {
        // Sent, then the power went before synced was written: L = C, S old.
        assert_eq!(decide(Some("new"), Some("old"), Some("new")), Record);
        // Fetched, the same.
        assert_eq!(decide(Some("theirs"), Some("old"), Some("theirs")), Record);
        // Removed on the card after the cloud deleted it, or deleted in the cloud.
        assert_eq!(decide(None, Some("old"), None), Record);
    }

    #[test]
    fn encodes_every_byte_but_the_unreserved() {
        assert_eq!(encode("snes/Super Mario World/sram"), "snes/Super%20Mario%20World/sram");
        assert_eq!(encode("ps1/Pokémon: a~b_c.d/state-1"), "ps1/Pok%C3%A9mon%3A%20a~b_c.d/state-1");
        assert_eq!(encode("a/50%/b"), "a/50%25/b");
    }

    #[test]
    fn reads_lines_of_the_lists() {
        let sha = "ab".repeat(32);
        let remote = Remote { sha256: Some(sha.clone()), size: 8, by: "sol-a".into(), mtime: 1_714_953_600 };
        assert_eq!(
            parse_line(&format!("{sha}\t8\tsol-a\t1714953600\tsnes/Super Mario World/sram")),
            Some(("snes/Super Mario World/sram".into(), remote))
        );
        let deleted = parse_line("-\t0\tsol-b\t0\tgba/Golden Sun/qr").unwrap().1;
        assert_eq!((deleted.sha256, deleted.mtime), (None, 0));
        assert_eq!(parse_line("garbage"), None);
        assert_eq!(parse_line("x\tnot a size\tsol-a\t0\tp"), None);
        // The time is a column of its own: API v1's four are not a list of this one, and a time is a number.
        assert_eq!(parse_line(&format!("{sha}\t8\tsol-a\tsnes/Super Mario World/sram")), None);
        for time in ["", "soon", "-5", "1.5"] {
            assert_eq!(parse_line(&format!("{sha}\t8\tsol-a\t{time}\tsnes/G/sram")), None, "{time:?}");
        }
    }

    #[test]
    fn reads_lines_of_the_list_of_backups() {
        let line = |name: &str| format!("{}\t6\tsol-a\t{name}", "ab".repeat(32));
        let name = "sol-a/2026-11-08T12-00-00-000Z.tar";
        assert_eq!(parse_backup(&line(name)), Some((name.into(), 6)));
        // A backup's hash is not looked at, and a name that could leave the folder is refused.
        assert_eq!(parse_backup("\t9\tsol-a\tsol-a/x.tar"), Some(("sol-a/x.tar".into(), 9)));
        for bad in ["garbage", "x\tnot a size\tsol-a\tsol-a/x.tar", &line("../x.tar"), &line("")] {
            assert_eq!(parse_backup(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_profile_s_key_is_its_key_line_when_that_is_a_name_the_cloud_takes() {
        let dir = data::scratch("cloud-key");
        // No file, no line: the id.
        assert_eq!(key_in(&dir, 3), "p3");
        let key = |text: &str| {
            fs::write(dir.join("profile"), text).unwrap();
            key_in(&dir, 7)
        };
        assert_eq!(key("name=Ania\n"), "p7");
        assert_eq!(key("name=Ania\nkey=ania\npads=aa:bb\n"), "ania");
        assert_eq!(key("# a comment\nkey = ania-2\n"), "ania-2");
        assert_eq!(key(&format!("key={}\n", "x".repeat(32))), "x".repeat(32));
        assert_eq!(key("key=-\n"), "-");
        // Not 1 to 32 of a-z, 0-9 and -: as if the line were not there.
        for bad in ["", "Ania", "ania_2", "ania.2", "an ia", "a/b", "../x", "zażółć", &"x".repeat(33)] {
            assert_eq!(key(&format!("key={bad}\n")), "p7", "{bad:?}");
        }
        // A profile file that cannot be read as text is no help either.
        fs::write(dir.join("profile"), [0xff, 0xfe, b'\n']).unwrap();
        assert_eq!(key_in(&dir, 7), "p7");
        fs::remove_file(dir.join("profile")).unwrap();
        fs::create_dir(dir.join("profile")).unwrap();
        assert_eq!(key_in(&dir, 7), "p7");
    }

    #[test]
    fn cloud_lists_cannot_supply_absolute_or_traversing_paths() {
        let sha = "ab".repeat(32);
        for path in ["", "/etc/passwd", "../cloud/config", "snes/G/../clock", "snes//sram", "snes/G/./sram",
                     "snes/G/sram\tsettings", "snes/G/sram\0", ".hidden/Game/sram"] {
            assert_eq!(parse_line(&format!("{sha}\t8\tsol-a\t0\t{path}")), None, "{path:?}");
        }
    }

    #[test]
    fn invalid_entries_do_not_become_a_partial_manifest() {
        let line = format!("{}\t8\tsol-a\t0\tsnes/Super Mario World/sram", "ab".repeat(32));
        assert_eq!(parse_list(&line).unwrap().len(), 1);
        assert!(parse_list(&format!("{line}\ngarbage")).is_err());
        assert!(parse_list(&line.replace(&"ab".repeat(32), "bad hash")).is_err());
        assert!(check_save_path("snes/G/sram").is_ok());
        assert!(check_save_path("psp/Game/time").is_ok());
        assert!(check_save_path("gamecube/Game/state-1").is_ok());
        for path in ["snes/G/sram.cloud", "snes/G/sram/extra", "snes/G", "/etc/passwd", "../cloud/config",
            "psp/memory-stick/save", "psp/console-key/sram", "gamecube/card-a.raw", "gamecube/CARD-A.RAW/qr"] {
            assert!(check_save_path(path).is_err(), "{path}");
        }
    }

    #[test]
    fn suffixes_go_after_the_whole_name() {
        assert_eq!(with_suffix(Path::new("/d/snes/G. B/sram"), ".cloud"), Path::new("/d/snes/G. B/sram.cloud"));
    }

    /// A cloud that lives in memory and answers a sync as the Worker does (None is a deleted save).
    #[derive(Default)]
    struct Fake {
        saves: RefCell<BTreeMap<String, Option<Vec<u8>>>>,
        /// When each save was written, as its console told the cloud (0 when it did not).
        times: RefCell<BTreeMap<String, u64>>,
        /// Runs as a body is fetched: the card changing while it comes.
        during_fetch: RefCell<Option<Box<dyn FnMut(&str)>>>,
        fetched: RefCell<Vec<String>>,
        sent: RefCell<Vec<String>>,
        /// The time each upload told the cloud.
        sent_times: RefCell<Vec<(String, u64)>>,
        /// Saves whose transfers fail, as a Worker's 500 does.
        broken: RefCell<Vec<String>>,
        /// Every transfer fails for want of a network.
        down: Cell<bool>,
    }

    impl Fake {
        fn with(saves: &[(&str, Option<&str>)]) -> Fake {
            let fake = Fake::default();
            let kept = saves.iter().map(|(p, b)| (p.to_string(), b.map(|b| b.as_bytes().to_vec())));
            *fake.saves.borrow_mut() = kept.collect();
            fake
        }

        fn trouble(&self, path: &str) -> Res<()> {
            if self.down.get() {
                return Err(Box::new(Unreachable("timed out".into())));
            }
            if self.broken.borrow().iter().any(|p| p == path) {
                return Err("the cloud answered 500".into());
            }
            Ok(())
        }

        fn list(&self) -> BTreeMap<String, Remote> {
            let remote = |p: &str, b: &Option<Vec<u8>>| Remote {
                sha256: b.as_deref().map(data::sha256),
                size: b.as_ref().map_or(0, |b| b.len() as u64),
                by: "sol-b".into(),
                mtime: self.times.borrow().get(p).copied().unwrap_or(0),
            };
            self.saves.borrow().iter().map(|(p, b)| (p.clone(), remote(p, b))).collect()
        }
    }

    impl Store for Fake {
        fn fetch(&self, path: &str, _size: u64) -> Res<Option<Fetched>> {
            self.fetched.borrow_mut().push(path.to_owned());
            self.trouble(path)?;
            if let Some(during) = self.during_fetch.borrow_mut().as_mut() {
                during(path);
            }
            let mtime = self.times.borrow().get(path).copied().unwrap_or(0);
            let body = self.saves.borrow().get(path).cloned().flatten();
            Ok(body.map(|body| Fetched { sha256: data::sha256(&body), body, mtime }))
        }

        fn put(&self, path: &str, body: &[u8], base: Option<&str>, mtime: u64) -> Res<Written> {
            self.trouble(path)?;
            let mut saves = self.saves.borrow_mut();
            let now = saves.get(path).cloned().flatten().map(|b| data::sha256(&b));
            if now.as_deref() != base {
                return Ok(Written::Refused(None));
            }
            saves.insert(path.to_owned(), Some(body.to_vec()));
            self.times.borrow_mut().insert(path.to_owned(), mtime);
            self.sent.borrow_mut().push(path.to_owned());
            self.sent_times.borrow_mut().push((path.to_owned(), mtime));
            Ok(Written::Done)
        }

        fn delete(&self, path: &str, base: Option<&str>) -> Res<Written> {
            self.trouble(path)?;
            let mut saves = self.saves.borrow_mut();
            let now = saves.get(path).cloned().flatten().map(|b| data::sha256(&b));
            if now.as_deref() != base {
                return Ok(Written::Refused(None));
            }
            saves.insert(path.to_owned(), None);
            Ok(Written::Done)
        }
    }

    fn card(name: &str) -> Places {
        let root = data::scratch(name);
        Places { saves: root.join("saves"), cloud: root.join("cloud"), playing: root.join("playing") }
    }

    fn write(places: &Places, path: &str, body: &str) {
        let file = places.saves.join(path);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, body).unwrap();
    }

    fn read(places: &Places, path: &str) -> String {
        fs::read_to_string(places.saves.join(path)).unwrap_or_else(|e| format!("({e})"))
    }

    /// The record of the last sync: these saves, with these bodies.
    fn remember(places: &Places, saves: &[(&str, &str)]) {
        let synced = saves.iter().map(|(p, b)| (p.to_string(), data::sha256(b.as_bytes()))).collect();
        save_synced(&places.cloud, &synced).unwrap();
    }

    fn synced(places: &Places) -> Vec<(String, String)> {
        load_synced(&places.cloud).unwrap().into_iter().collect()
    }

    fn conflicts(places: &Places) -> Vec<String> {
        load_conflicts(&places.cloud).unwrap().into_iter().collect()
    }

    fn run(fake: &Fake, places: &Places) -> Tally {
        sync_with(fake, &fake.list(), places).unwrap()
    }

    fn sha(body: &str) -> String {
        data::sha256(body.as_bytes())
    }

    #[test]
    fn a_save_that_changes_while_the_cloud_s_comes_stays_and_the_cloud_s_waits() {
        let places = card("cloud-changed");
        write(&places, "snes/G/sram", "old");
        remember(&places, &[("snes/G/sram", "old")]);
        let fake = Fake::with(&[("snes/G/sram", Some("new"))]);
        // The game resumes after the first hash and writes its save while the cloud's body is on its way.
        let file = places.saves.join("snes/G/sram");
        *fake.during_fetch.borrow_mut() = Some(Box::new(move |_| fs::write(&file, "played").unwrap()));
        let tally = run(&fake, &places);
        assert_eq!((tally.fetched, tally.conflicts), (0, 1));
        assert_eq!(read(&places, "snes/G/sram"), "played");
        assert_eq!(read(&places, "snes/G/sram.cloud"), "new");
        assert_eq!(conflicts(&places), ["snes/G/sram"]);
        assert_eq!(synced(&places), [("snes/G/sram".to_owned(), sha("old"))]);
        // The next sync leaves it waiting for the UI, and sends nothing.
        *fake.during_fetch.borrow_mut() = None;
        let tally = run(&fake, &places);
        assert_eq!((tally.sent, tally.fetched, tally.conflicts), (0, 0, 1));
        assert_eq!(fake.fetched.borrow().len(), 1);
        assert_eq!(read(&places, "snes/G/sram"), "played");
    }

    #[test]
    fn a_save_that_changes_while_the_sync_runs_is_not_removed() {
        let places = card("cloud-not-removed");
        write(&places, "snes/A/sram", "old a");
        write(&places, "snes/B/sram", "old b");
        remember(&places, &[("snes/A/sram", "old a"), ("snes/B/sram", "old b")]);
        // A comes first and takes a while; B was deleted in the cloud, and is written meanwhile.
        let fake = Fake::with(&[("snes/A/sram", Some("new a")), ("snes/B/sram", None)]);
        let file = places.saves.join("snes/B/sram");
        *fake.during_fetch.borrow_mut() = Some(Box::new(move |_| fs::write(&file, "played b").unwrap()));
        let tally = run(&fake, &places);
        assert_eq!((tally.fetched, tally.removed, tally.raced), (1, 0, 1));
        assert_eq!(read(&places, "snes/A/sram"), "new a");
        assert_eq!(read(&places, "snes/B/sram"), "played b");
        assert_eq!(synced(&places)[1], ("snes/B/sram".to_owned(), sha("old b")));
        // Now the card's change is the only one, and it goes to the cloud.
        *fake.during_fetch.borrow_mut() = None;
        let tally = run(&fake, &places);
        assert_eq!((tally.sent, tally.removed), (1, 0));
        assert_eq!(fake.saves.borrow()["snes/B/sram"].as_deref(), Some(&b"played b"[..]));
    }

    #[test]
    fn a_game_being_played_is_not_touched() {
        let places = card("cloud-playing");
        fs::write(&places.playing, format!("{}\tsnes/Game\n", std::process::id())).unwrap();
        write(&places, "snes/Game/sram", "old");
        write(&places, "snes/Game/qr", "mine");
        write(&places, "snes/Game/state-1", "a");
        write(&places, "snes/Game/state-1.cloud", "c");
        write(&places, "snes/Game 2/sram", "old");
        remember(&places, &[("snes/Game/sram", "old"), ("snes/Game/state-1", "b"), ("snes/Game 2/sram", "old")]);
        save_conflicts(&places.cloud, &["snes/Game/state-1".to_owned()].into()).unwrap();
        let fake = Fake::with(&[
            ("snes/Game/sram", Some("new")),
            ("snes/Game/state-1", Some("c")),
            ("snes/Game 2/sram", Some("new")),
        ]);
        let of_game = |all: Vec<(String, String)>| -> Vec<(String, String)> {
            all.into_iter().filter(|(p, _)| p.starts_with("snes/Game/")).collect()
        };
        let before = of_game(synced(&places));
        let tally = run(&fake, &places);
        // Not downloaded, not sent (qr is new on the card), not decided; the record and the conflict stay.
        assert_eq!((tally.fetched, tally.sent, tally.removed, tally.conflicts), (1, 0, 0, 0));
        assert_eq!(*fake.fetched.borrow(), ["snes/Game 2/sram"]);
        assert!(fake.sent.borrow().is_empty());
        assert_eq!(read(&places, "snes/Game/sram"), "old");
        assert_eq!(read(&places, "snes/Game/qr"), "mine");
        assert_eq!(read(&places, "snes/Game/state-1.cloud"), "c");
        assert_eq!(conflicts(&places), ["snes/Game/state-1"]);
        assert_eq!(of_game(synced(&places)), before);
        // A game next to it with a name that only starts alike is not the one being played.
        assert_eq!(read(&places, "snes/Game 2/sram"), "new");
        // The game ends: its marker goes, and the next sync catches up.
        fs::remove_file(&places.playing).unwrap();
        let tally = run(&fake, &places);
        assert_eq!((tally.fetched, tally.sent, tally.conflicts), (1, 1, 1));
        assert_eq!(read(&places, "snes/Game/sram"), "new");
    }

    #[test]
    fn a_game_that_starts_while_its_save_comes_is_not_touched() {
        let places = card("cloud-starts");
        write(&places, "snes/G/sram", "old");
        remember(&places, &[("snes/G/sram", "old")]);
        let fake = Fake::with(&[("snes/G/sram", Some("new"))]);
        let marker = places.playing.clone();
        *fake.during_fetch.borrow_mut() =
            Some(Box::new(move |_| fs::write(&marker, format!("{}\tsnes/G\n", std::process::id())).unwrap()));
        let tally = run(&fake, &places);
        assert_eq!((tally.fetched, tally.raced), (0, 1));
        assert_eq!(read(&places, "snes/G/sram"), "old");
        assert!(!places.saves.join("snes/G/sram.cloud").exists());
        assert_eq!(synced(&places), [("snes/G/sram".to_owned(), sha("old"))]);
    }

    #[test]
    fn a_save_that_fails_does_not_stop_the_ones_after_it() {
        let places = card("cloud-failing");
        for p in ["snes/A/sram", "snes/B/sram", "snes/C/sram"] {
            write(&places, p, "old");
        }
        write(&places, "snes/D/state", "x");
        write(&places, "snes/D/state.cloud", "stale");
        let old = [("snes/A/sram", "old"), ("snes/B/sram", "old"), ("snes/C/sram", "old"), ("snes/D/state", "y")];
        remember(&places, &old);
        save_conflicts(&places.cloud, &["snes/D/state".to_owned()].into()).unwrap();
        let fake = Fake::with(&[
            ("snes/A/sram", Some("new")),
            ("snes/B/sram", Some("new")),
            ("snes/C/sram", Some("new")),
            ("snes/D/state", Some("z")),
        ]);
        *fake.broken.borrow_mut() = vec!["snes/B/sram".into(), "snes/D/state".into()];
        let tally = run(&fake, &places);
        assert_eq!((tally.fetched, tally.failed), (2, 2));
        assert!(tally.first_failure.unwrap().starts_with("snes/B/sram: "));
        let bodies: Vec<String> = ["A", "B", "C"].iter().map(|g| read(&places, &format!("snes/{g}/sram"))).collect();
        assert_eq!(bodies, ["new", "old", "new"]);
        let want = [("snes/A/sram", "new"), ("snes/B/sram", "old"), ("snes/C/sram", "new")];
        assert_eq!(synced(&places)[..3], want.map(|(p, b)| (p.to_owned(), sha(b))));
        // The save whose cloud version could not be fetched is still waiting for a decision.
        assert_eq!(conflicts(&places), ["snes/D/state"]);
        assert_eq!(read(&places, "snes/D/state.cloud"), "stale");
    }

    #[test]
    fn a_cloud_that_does_not_answer_ends_the_sync_and_keeps_what_was_waiting() {
        let places = card("cloud-down");
        let names: Vec<String> = (1..=6).map(|n| format!("snes/G{n}/sram")).collect();
        let mut kept: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "old")).collect();
        for (n, _) in &kept {
            write(&places, n, "old");
        }
        write(&places, "snes/Z/state", "x");
        write(&places, "snes/Z/state.cloud", "z");
        kept.push(("snes/Z/state", "y"));
        remember(&places, &kept);
        save_conflicts(&places.cloud, &["snes/Z/state".to_owned()].into()).unwrap();
        let mut remote: Vec<(&str, Option<&str>)> = names.iter().map(|n| (n.as_str(), Some("new"))).collect();
        remote.push(("snes/Z/state", Some("z")));
        let fake = Fake::with(&remote);
        fake.down.set(true);
        let before = synced(&places);
        let tally = run(&fake, &places);
        // Three in a row and the sync stops, instead of waiting out the timeouts of every save.
        assert_eq!((tally.failed, tally.raced, tally.fetched), (3, 4, 0));
        assert_eq!(fake.fetched.borrow().len(), 3);
        assert_eq!(synced(&places), before);
        assert_eq!(conflicts(&places), ["snes/Z/state"]);
        assert_eq!(read(&places, "snes/Z/state.cloud"), "z");
        assert_eq!(read(&places, "snes/G1/sram"), "old");
        // Back on line, the same sync finishes it.
        fake.down.set(false);
        let tally = run(&fake, &places);
        assert_eq!((tally.fetched, tally.failed, tally.conflicts), (6, 0, 1));
    }

    #[test]
    fn a_conflict_stays_until_its_save_is_settled() {
        let places = card("cloud-settled");
        for (p, body) in [("snes/H/sram", "x"), ("snes/J/sram", "a")] {
            write(&places, p, body);
            write(&places, &format!("{p}.cloud"), "c");
        }
        remember(&places, &[("snes/H/sram", "w"), ("snes/J/sram", "b")]);
        save_conflicts(&places.cloud, &["snes/H/sram".to_owned(), "snes/J/sram".to_owned()].into()).unwrap();
        // H was settled on another console, to what the card has; J is still undecided.
        let fake = Fake::with(&[("snes/H/sram", Some("x")), ("snes/J/sram", Some("c"))]);
        let tally = run(&fake, &places);
        assert_eq!((tally.conflicts, tally.failed), (1, 0));
        assert_eq!(conflicts(&places), ["snes/J/sram"]);
        assert!(!places.saves.join("snes/H/sram.cloud").exists());
        assert!(places.saves.join("snes/J/sram.cloud").exists());
        assert_eq!(synced(&places)[0], ("snes/H/sram".to_owned(), sha("x")));
    }

    #[test]
    fn a_name_that_is_not_a_save_s_is_skipped_and_the_rest_syncs() {
        let places = card("cloud-names");
        write(&places, "snes/Odd\u{1}/sram", "x");
        write(&places, "snes/A/sram", "old");
        remember(&places, &[("snes/A/sram", "old")]);
        let mut text = fs::read_to_string(places.cloud.join("synced")).unwrap();
        text.push_str(&format!("{}\t../cloud/config\n", sha("token")));
        fs::write(places.cloud.join("synced"), text).unwrap();
        let fake = Fake::with(&[("snes/A/sram", Some("new"))]);
        let tally = run(&fake, &places);
        assert_eq!((tally.fetched, tally.failed), (1, 0));
        assert_eq!(read(&places, "snes/A/sram"), "new");
        assert_eq!(read(&places, "snes/Odd\u{1}/sram"), "x");
        assert!(fake.fetched.borrow().iter().all(|p| p == "snes/A/sram"));
    }

    /// Dates a file as the game host or a download would have.
    fn date(file: &Path, secs: u64) {
        let file = fs::OpenOptions::new().write(true).open(file).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
    }

    fn secs(file: &Path) -> u64 {
        fs::metadata(file).unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_secs()
    }

    #[test]
    fn a_save_comes_with_the_time_it_was_written() {
        let places = card("cloud-dated-down");
        for g in ["A", "B", "C", "D"] {
            write(&places, &format!("snes/{g}/sram"), "old");
        }
        write(&places, "snes/E/sram", "mine");
        remember(&places, &[("snes/A/sram", "old"), ("snes/B/sram", "old"), ("snes/C/sram", "old"),
                            ("snes/D/sram", "old"), ("snes/E/sram", "base")]);
        let fake = Fake::with(&[
            ("snes/A/sram", Some("new")), ("snes/B/sram", Some("new")), ("snes/C/sram", Some("new")),
            ("snes/D/sram", Some("new")), ("snes/E/sram", Some("theirs")), ("snes/F/sram", Some("brand new")),
        ]);
        // A time a console could have written; none; one before 2020 and one after 2038 (a board with no
        // clock, a corrupted answer), which the file does not get.
        for (p, t) in [("A", 1_714_953_600), ("B", 0), ("C", 1_000_000), ("D", 4_000_000_000), ("E", 1_700_000_000),
                       ("F", 1_800_000_000)] {
            fake.times.borrow_mut().insert(format!("snes/{p}/sram"), t);
        }
        let tally = run(&fake, &places);
        assert_eq!((tally.fetched, tally.conflicts, tally.failed), (5, 1, 0));
        assert_eq!(secs(&places.saves.join("snes/A/sram")), 1_714_953_600);
        assert_eq!(secs(&places.saves.join("snes/F/sram")), 1_800_000_000);
        for g in ["B", "C", "D"] {
            assert!(secs(&places.saves.join(format!("snes/{g}/sram"))) >= 1_577_836_800, "{g}");
            assert_ne!(secs(&places.saves.join(format!("snes/{g}/sram"))), 4_000_000_000);
        }
        assert_eq!(read(&places, "snes/A/sram"), "new");
        // The cloud's side of a conflict is dated as well, so that choosing it keeps the time.
        assert_eq!(read(&places, "snes/E/sram.cloud"), "theirs");
        assert_eq!(secs(&places.saves.join("snes/E/sram.cloud")), 1_700_000_000);
        assert_eq!(read(&places, "snes/E/sram"), "mine");
        // Nothing but the saves is left in their folders.
        assert_eq!(fs::read_dir(places.saves.join("snes/A")).unwrap().count(), 1);
    }

    #[test]
    fn a_save_goes_with_the_time_of_its_file() {
        let places = card("cloud-dated-up");
        for (g, t) in [("A", 1_714_953_600), ("B", 1_000_000), ("C", 4_000_000_000), ("D", 0)] {
            write(&places, &format!("snes/{g}/sram"), g);
            date(&places.saves.join(format!("snes/{g}/sram")), t);
        }
        // Not touched since it was written: the time of the write is the file's.
        write(&places, "snes/E/sram", "e");
        let written = secs(&places.saves.join("snes/E/sram"));
        let fake = Fake::default();
        let tally = run(&fake, &places);
        assert_eq!((tally.sent, tally.failed), (5, 0));
        let sent = fake.sent_times.borrow();
        let time = |g: &str| sent.iter().find(|(p, _)| *p == format!("snes/{g}/sram")).unwrap().1;
        assert_eq!((time("A"), time("B"), time("C"), time("D")), (1_714_953_600, 0, 0, 0));
        assert_eq!(time("E"), written);
        assert!(written >= 1_577_836_800);
    }

    #[test]
    fn a_link_to_another_cloud_makes_every_profile_forget() {
        let root = data::scratch("cloud-forget");
        for f in ["users/1/cloud/synced", "users/1/cloud/conflicts", "users/2/cloud/synced", "users/3/cloud/conflicts",
                  "users/2/saves/snes/G/sram", "users/4", "cloud/config", "cloud/synced", "settings"] {
            fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            fs::write(root.join(f), "x").unwrap();
        }
        fs::create_dir_all(root.join("users/5")).unwrap();
        forget_in(&root).unwrap();
        for gone in ["users/1/cloud/synced", "users/1/cloud/conflicts", "users/2/cloud/synced",
                     "users/3/cloud/conflicts"] {
            assert!(!root.join(gone).exists(), "{gone}");
        }
        // The link, the saves and everything else stay: the cloud's own state is only the profiles'.
        for kept in ["users/2/saves/snes/G/sram", "users/4", "cloud/config", "cloud/synced", "settings"] {
            assert!(root.join(kept).exists(), "{kept}");
        }
        forget_in(&root).unwrap();
        forget_in(&root.join("nobody")).unwrap();
    }

    #[test]
    fn a_body_may_take_longer_the_larger_it_is() {
        let cfg = Config { url: "http://127.0.0.1:1".into(), token: "t".into(), console: "sol-a".into() };
        let client = Client::new(cfg, Duration::from_secs(30), "p1".into()).unwrap();
        assert_eq!(client.budget(0), Duration::from_secs(30));
        // 25 MB at the slowest link the sync allows for, not at the 1 MB/s the Zero 2 W does.
        assert_eq!(client.budget(25 << 20), Duration::from_secs(30 + 1600));
        assert!(client.budget(100 << 20) > client.budget(25 << 20));
    }

    /// What the fake Worker below holds: a save by its profile's key and its path, with its bytes and the time it
    /// was sent with.
    type Held = Arc<Mutex<BTreeMap<String, (Vec<u8>, u64)>>>;

    /// The Worker's calls a sync makes, on a socket: ping, a profile's list, a save in and out. Everything under
    /// /v2/; the requests it saw, "METHOD target", go to seen.
    fn serve(saves: Held, seen: Arc<Mutex<Vec<String>>>) -> String {
        type Saves = Mutex<BTreeMap<String, (Vec<u8>, u64)>>;
        fn answer(mut stream: TcpStream, saves: &Saves, seen: &Mutex<Vec<String>>) -> io::Result<()> {
            let mut reader = BufReader::new(stream.try_clone()?);
            let mut line = String::new();
            reader.read_line(&mut line)?;
            let mut words = line.split(' ');
            let (method, target) = (words.next().unwrap_or("").to_owned(), words.next().unwrap_or("").to_owned());
            seen.lock().unwrap().push(format!("{method} {target}"));
            let (mut length, mut mtime) = (0, None);
            loop {
                line.clear();
                reader.read_line(&mut line)?;
                let header = line.trim_end();
                if header.is_empty() {
                    break;
                }
                match header.split_once(": ") {
                    Some(("content-length", n)) => length = n.parse().unwrap_or(0),
                    Some(("x-sol-mtime", n)) => mtime = n.parse().ok(),
                    _ => {}
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body)?;
            let route = target.strip_prefix("/v2/").unwrap_or("").replace("%20", " ");
            let mut saves = saves.lock().unwrap();
            let (status, headers, out) = match (method.as_str(), route.as_str()) {
                ("GET", "ping") => (200, String::new(), b"ok".to_vec()),
                ("GET", r) if r.starts_with("saves?user=") => {
                    let own = format!("{}/", &r["saves?user=".len()..]);
                    let line = |(p, (b, t)): (&String, &(Vec<u8>, u64))| {
                        format!("{}\t{}\tsol-b\t{t}\t{}\n", data::sha256(b), b.len(), &p[own.len()..])
                    };
                    let list: String = saves.iter().filter(|(p, _)| p.starts_with(&own)).map(line).collect();
                    (200, String::new(), list.into_bytes())
                }
                ("GET", r) => match r.strip_prefix("saves/").and_then(|p| saves.get(p)) {
                    Some((b, t)) => {
                        (200, format!("x-sol-sha256: {}\r\nx-sol-mtime: {t}\r\n", data::sha256(b)), b.clone())
                    }
                    None => (404, String::new(), Vec::new()),
                },
                ("PUT", r) => {
                    saves.insert(r.strip_prefix("saves/").unwrap_or(r).to_owned(), (body, mtime.unwrap_or(0)));
                    (200, String::new(), Vec::new())
                }
                _ => (500, String::new(), Vec::new()),
            };
            let length = out.len();
            let head = format!("HTTP/1.1 {status} X\r\ncontent-length: {length}\r\nconnection: close\r\n{headers}\r\n");
            stream.write_all(head.as_bytes())?;
            stream.write_all(&out)
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = answer(stream, &saves, &seen);
            }
        });
        url
    }

    /// A Worker that answers every call with this status and no more (an older one answers 404 to /v2).
    fn serve_status(status: u16) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                let mut length = 0;
                while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
                    if let Some(("content-length", n)) = line.trim_end().split_once(": ") {
                        length = n.parse().unwrap_or(0);
                    }
                    if line.trim_end().is_empty() {
                        break;
                    }
                    line.clear();
                }
                let _ = reader.read_exact(&mut vec![0; length]);
                let body = "not found\n";
                let length = body.len();
                let head = format!("HTTP/1.1 {status} X\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n");
                let head = head + body;
                let _ = stream.write_all(head.as_bytes());
            }
        });
        url
    }

    #[test]
    fn the_client_moves_saves_with_the_timeouts_it_sets() {
        let saves: Held = Arc::new(Mutex::new(BTreeMap::new()));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let cfg = Config { url: serve(saves.clone(), seen.clone()), token: "t".into(), console: "sol-a".into() };
        let client = Client::new(cfg, Duration::from_secs(30), "ania".into()).unwrap();
        client.ping().unwrap();
        let body = vec![7u8; 300_000];
        assert_eq!(client.put("snes/Super Mario World/sram", &body, None, 1_714_953_600).unwrap(), Written::Done);
        // The save is kept under the profile's key, with the time it was written.
        assert_eq!(saves.lock().unwrap()["ania/snes/Super Mario World/sram"], (body.clone(), 1_714_953_600));
        // Another profile's save is not in this one's list.
        saves.lock().unwrap().insert("bob/snes/Other/sram".into(), (b"x".to_vec(), 5));
        let list = client.saves().unwrap();
        assert_eq!(list.keys().collect::<Vec<_>>(), ["snes/Super Mario World/sram"]);
        assert_eq!(list["snes/Super Mario World/sram"].size, 300_000);
        assert_eq!(list["snes/Super Mario World/sram"].mtime, 1_714_953_600);
        let fetched = Fetched { sha256: data::sha256(&body), body, mtime: 1_714_953_600 };
        assert_eq!(client.fetch("snes/Super Mario World/sram", 300_000).unwrap(), Some(fetched));
        assert_eq!(client.fetch("snes/G/none", 0).unwrap(), None);
        assert_eq!(client.fetch("snes/Other/sram", 1).unwrap(), None);
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0], "GET /v2/ping");
        assert_eq!(seen[1], "PUT /v2/saves/ania/snes/Super%20Mario%20World/sram");
        assert_eq!(seen[2], "GET /v2/saves?user=ania");
        assert_eq!(seen[3], "GET /v2/saves/ania/snes/Super%20Mario%20World/sram");
    }

    #[test]
    fn a_worker_without_v2_is_said_to_be_older() {
        for status in [404, 410] {
            let cfg = Config { url: serve_status(status), token: "t".into(), console: "sol-a".into() };
            let client = Client::new(cfg, Duration::from_secs(30), "p1".into()).unwrap();
            let said = |why: Box<dyn Error>| why.to_string();
            for why in [
                said(client.ping().unwrap_err()),
                said(client.saves().unwrap_err()),
                said(client.put("snes/G/sram", b"x", None, 0).unwrap_err()),
                said(client.delete("snes/G/sram", None).unwrap_err()),
                said(client.put_backup(b"x").unwrap_err()),
                said(client.backups().unwrap_err()),
            ] {
                assert!(why.contains("Worker is older") && why.contains("deploy cloud/"), "{status}: {why}");
            }
            // A save that is not there is still only that, and a backup too.
            if status == 404 {
                assert_eq!(client.fetch("snes/G/sram", 0).unwrap(), None);
                assert!(client.fetch_backup("sol-a/x.tar").unwrap_err().to_string().contains("answered 404"));
            }
        }
        let cfg = Config { url: serve_status(401), token: "t".into(), console: "sol-a".into() };
        let client = Client::new(cfg, Duration::from_secs(30), "p1".into()).unwrap();
        assert_eq!(client.ping().unwrap_err().to_string(), "the cloud refused the token");
    }

    #[test]
    fn a_marker_that_names_nobody_means_nobody_is_playing() {
        let dir = data::scratch("cloud-marker");
        let marker = dir.join("sol-playing");
        let alive = std::process::id();
        assert_eq!(playing(&marker), None);
        let gone = u32::MAX - 1;
        let nobody = [String::new(), "\n".into(), "garbage\n".into(), format!("{alive}"), format!("{alive}\n"),
                      "x\tsnes/G\n".into(), format!("{alive}\t\n"), format!("{alive}\t/\n"),
                      format!("{alive}\tsnes\n"), format!("{alive}\tsnes/G/sram\n"), format!("{alive}\tsnes//\n"),
                      format!("{gone}\tsnes/G\n"), "0\tsnes/G\n".into()];
        for text in nobody {
            fs::write(&marker, &text).unwrap();
            assert_eq!(playing(&marker), None, "{text:?}");
        }
        fs::write(&marker, format!("{alive}\tsnes/Super Mario World\n")).unwrap();
        assert_eq!(playing(&marker).as_deref(), Some("snes/Super Mario World"));
    }
}
