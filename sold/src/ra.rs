//! sold ra: RetroAchievements (docs/cheevos.md), with sold the console's only way to its
//! server. The game host judges a set's achievements offline, from what sold keeps on /data, and
//! writes each unlock to a queue there before anything is sent; sold sends the queue when a network
//! is up and keeps what the server has not taken.
//!
//!   sold ra login USER        the password on the input, one line; it goes to RetroAchievements
//!                             only, and the card keeps the token (`ra USER POINTS`). A refusal
//!                             returns a local error message. Logging in under another name
//!                             clears the last player's unlocks, history and points.
//!   sold ra logout            the account and its unlocks forgotten; the sets stay (`ra -`)
//!   sold ra set SYS FILE      a game's set as sold keeps it, for the frontend's page: `cheevo ON
//!                             POINTS TITLE<TAB>DESCRIPTION` for each, ON 1 for one unlocked or
//!                             queued, then `cheevos N`; `noset` for a dump RetroAchievements
//!                             has nothing for, `unfetched` for one not asked yet
//!   sold ra status            `ra USER POINTS` or `ra -`, then `queue N` (the unlocks waiting)
//!   sold ra fetch             the card's games known again with their hashes, then each new
//!                             hash's set (a cached one again after a week) and the player's
//!                             unlocks in each game with one:
//!                             `fetch I N` as it goes, `fetched SETS WITHOUT` at the end
//!   sold ra send              the queue sent: `sent N LEFT`
//!
//! The sets belong to the console, the account to a profile (docs/ui.md). /data/ra holds what every
//! profile shares:
//!
//!   games/HASH.json           the server's achievementsets answer for a hash (game 0: none)
//!
//! and the profile's own is in /data/users/ID/ra (`dir()`), where the game host looks beside the saves:
//!
//!   account                   USER<TAB>TOKEN (mode 600)
//!   points                    the player's softcore points as the server last said them
//!   unlocks/GAME              the achievements the player has unlocked in a game, a line each
//!   queue, queue.lock         unlocks to send (cheevos::queue)
//!   history                   the unlocks sent from here, oldest first, for the web page: WHEN<TAB>HASH<TAB>ACHIEVEMENT,
//!                             WHEN 0 when the clock was not set; the server keeps no time the console can ask for
//!
//! Every function below that reads or writes a file is given the two directories (`sets`, `player`), so a
//! test can put them anywhere.

use std::collections::{BTreeSet, HashMap};
use std::error::Error;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cheevos::api;
use cheevos::queue::{self, Unlock};

use crate::{data, games, gamedb, ntp};

type Res<T> = Result<T, Box<dyn Error>>;

/// A set's answer is asked again after this long, to take what RetroAchievements has revised since (conditions
/// fixed, achievements added or demoted).
const SET_AGAIN: Duration = Duration::from_secs(7 * 24 * 3600);

/// The answer for a hash without a set (none known, or a game with no achievements yet) is asked again after this
/// long.
const NO_SET_AGAIN: Duration = Duration::from_secs(7 * 24 * 3600);

/// A clock before this has not been set (the Zero 2 W has no battery clock).
const SET_CLOCK: u64 = 1_700_000_000;

/// The unlocks the history keeps at most.
const HISTORY: usize = 500;

/// A login refused for its name or password, and one that reached no server: what the frontend and the web
/// panel say in their own words.
pub const WRONG_PASSWORD: &str = "wrong-password";
pub const NO_NETWORK: &str = "no-network";

/// The player's side of the profile this run works on: the account, its points, unlocks and history, and the
/// queue of unlocks to send, which the game host shares.
pub fn dir() -> PathBuf {
    data::user_dir().join("ra")
}

/// What the console keeps for every profile: the sets, in games/ below it.
fn sets_dir() -> PathBuf {
    data::root().join("ra")
}

/// Where a hash's cached answer lives. None for text that is not a RetroAchievements hash: a hash is a file name
/// here and a field of a request, and some of what reaches it is read from files a computer can edit (the games
/// the web panel lists, the queue, the history), so `../x` or an absolute path must lead nowhere.
fn cache_path(sets: &Path, hash: &str) -> Option<PathBuf> {
    gamedb::is_ra_hash(hash).then(|| sets.join("games").join(format!("{hash}.json")))
}

/// The player logged in: name and token.
fn account(player: &Path) -> Option<(String, String)> {
    read_login(player, |user, token| (user.to_owned(), token.to_owned()))
}

pub fn is_logged_in(player: &Path) -> bool {
    read_login(player, |_, _| ()).is_some()
}

fn player_name(player: &Path) -> Option<String> {
    read_login(player, |user, _| user.to_owned())
}

fn read_login<T>(player: &Path, select: impl FnOnce(&str, &str) -> T) -> Option<T> {
    let text = fs::read_to_string(player.join("account")).ok()?;
    let (user, token) = text.trim_end_matches(['\r', '\n']).split_once('\t')?;
    (valid_login_field(user) && valid_login_field(token)).then(|| select(user, token))
}

fn valid_login_field(field: &str) -> bool {
    !field.is_empty() && !field.chars().any(char::is_control)
}

/// What sends a request to RetroAchievements: a POST of a form, the answer's text.
pub trait Server {
    fn post(&self, form: &str, core: &str) -> Result<String, String>;
}

/// The real one, over HTTPS.
struct Https {
    agent: ureq::Agent,
    version: String,
    board: String,
}

impl Https {
    fn new() -> Res<Https> {
        // HTTPS needs the time.
        ntp::ensure()?;
        let agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_global(Some(Duration::from_secs(30)))
            .build()
            .into();
        Ok(Https { agent, version: version(), board: crate::update::running_board() })
    }
}

impl Server for Https {
    /// A request tried three times when the connection fails (the console's Wi-Fi shares its radio with
    /// the pad's Bluetooth: a reset connection, a name not resolved for a moment were seen on the Zero 2 W).
    fn post(&self, form: &str, core: &str) -> Result<String, String> {
        let agent = user_agent(&self.version, &self.board, core);
        let send = || {
            self.agent
                .post(api::URL)
                .header("User-Agent", &agent)
                .header("Content-Type", "application/x-www-form-urlencoded")
                .send(form)
        };
        let mut tries = 0;
        let reply = loop {
            tries += 1;
            match send() {
                Ok(reply) => break reply,
                Err(e) if tries < 3 => {
                    eprintln!("sold: RetroAchievements: {e}, again");
                    std::thread::sleep(Duration::from_secs(tries));
                }
                Err(e) => return Err(e.to_string()),
            }
        };
        let status = reply.status().as_u16();
        let mut text = String::new();
        reply.into_body().into_reader().take(16 << 20).read_to_string(&mut text).map_err(|e| e.to_string())?;
        usable(status, text)
    }
}

/// A reply's text, when it can be the API's answer (cheevos::api reads it and decides). The API answers its own
/// errors in JSON, some with a 4xx status; a server error, a rate limit (429: try again later) and any other
/// status with something that is not JSON are no answer.
fn usable(status: u16, text: String) -> Result<String, String> {
    if status == 429 {
        return Err("RetroAchievements asks to try again later (429)".into());
    }
    if status >= 500 || (status != 200 && !text.trim_start().starts_with('{')) {
        return Err(format!("RetroAchievements answered {status}"));
    }
    Ok(text)
}

/// The system's version as a number that grows with each build (/etc/sol-version's "Sol 0.1.1305 · ..."),
/// as RetroAchievements asks of a client.
fn version() -> String {
    let text = fs::read_to_string("/etc/sol-version").unwrap_or_default();
    let v = text.strip_prefix("Sol ").and_then(|t| t.split_whitespace().next()).unwrap_or("0.1");
    if v.split('.').count() >= 3 { v.to_owned() } else { format!("{v}.0") }
}

/// RetroAchievements' form of a user agent: Sol/0.1.1305 (Linux; zero2w) nes/0.1.0, the core's part only
/// for what a game did.
fn user_agent(version: &str, board: &str, core: &str) -> String {
    let core = if core.is_empty() { format!("sold/{version}") } else { core.to_owned() };
    format!("Sol/{version} (Linux; {board}) {core}")
}

pub fn login(user: &str) -> Res<()> {
    let mut password = String::new();
    io::stdin().read_line(&mut password)?;
    let password = password.trim_end_matches(['\r', '\n']);
    let (user, points) = login_now(user, password)?;
    println!("ra {user} {points}");
    Ok(())
}

/// Logs in now (sold ra login, the web panel's form): the name as the server spells it and the
/// player's softcore points, which Sol's unlocks count for.
pub fn login_now(user: &str, password: &str) -> Res<(String, u32)> {
    let player = dir();
    login_with(&Https::new().map_err(|_| NO_NETWORK)?, &player, user, password)?;
    logged(&player).ok_or_else(|| "no account after logging in".into())
}

/// Who is logged in and their points.
pub fn logged(player: &Path) -> Option<(String, u32)> {
    let user = player_name(player)?;
    let points = fs::read_to_string(player.join("points")).ok().and_then(|p| p.trim().parse().ok()).unwrap_or(0);
    Some((user, points))
}

fn login_with(server: &dyn Server, player: &Path, user: &str, password: &str) -> Res<(u32, u32)> {
    if user.is_empty() || password.is_empty() {
        return Err(WRONG_PASSWORD.into());
    }
    let answer = server.post(&api::login_password(user, password), "").map_err(|_| NO_NETWORK)?;
    let login = api::login(&answer).map_err(|r| match r.code.as_str() {
        "invalid_credentials" => WRONG_PASSWORD,
        _ if !r.answered => NO_NETWORK,
        _ => "RetroAchievements refused the login",
    })?;
    // The server's spelling of the name, which unlocks are signed with.
    let user = if login.user.is_empty() { user } else { &login.user };
    if !valid_login_field(user) || !valid_login_field(&login.token) {
        return Err("RetroAchievements returned invalid login details".into());
    }
    // The unlocks, the history and the points belong to the player who earned them: another name starts with
    // none of them (the sets are the console's, not the player's, and stay). The account goes first, so a fetch or
    // a send still running for the last player finds it gone and writes nothing more under the new one.
    if player_name(player).is_some_and(|last| last != user) {
        logout_in(player)?;
    }
    data::replace_mode(&player.join("account"), format!("{user}\t{}\n", login.token).as_bytes(), 0o600)?;
    data::replace(&player.join("points"), format!("{}\n", login.softcore_score).as_bytes())?;
    Ok((login.score, login.softcore_score))
}

/// Whether the account is still the one a fetch or a send began with: while its request was out, the player
/// may have logged out, or in as someone else.
fn same_account(player: &Path, user: &str, token: &str) -> bool {
    read_login(player, |u, t| u == user && t == token).unwrap_or(false)
}

pub fn logout() -> Res<()> {
    logout_in(&dir())?;
    println!("ra -");
    Ok(())
}

/// sold ra set: a game's set for the frontend. A file sold games has hashed is not read again.
pub fn set(sys: &str, file: &str) -> Res<()> {
    let path = Path::new(file);
    let hash = gamedb::ra_of(sys, path).or_else(|| cheevos::hash::file(sys, path).ok().flatten());
    print!("{}", set_lines(&sets_dir(), &dir(), hash.as_deref()));
    Ok(())
}

/// A hash's set as lines (sold ra set's): what is unlocked by the server's list and the queue.
fn set_lines(sets: &Path, player: &Path, hash: Option<&str>) -> String {
    let Some((hash, path)) = hash.and_then(|h| Some((h, cache_path(sets, h)?))) else { return "unfetched\n".into() };
    let Ok(text) = fs::read_to_string(path) else { return "unfetched\n".into() };
    let Ok(game) = api::game(&text) else { return "unfetched\n".into() };
    let mut done = read_ids(&player.join("unlocks").join(game.id.to_string()));
    if let (Some(user), Ok(waiting)) = (player_name(player), queued(player)) {
        done.extend(waiting.iter().filter(|u| u.user == user && u.hash == hash).map(|u| u.achievement));
    }
    let flat = |text: &str| text.replace(['\t', '\n', '\r'], " ");
    let set: Vec<_> = game.achievements.iter().filter(|a| a.promoted && !a.warning()).collect();
    if set.is_empty() {
        return "noset\n".into();
    }
    let mut out = String::new();
    for a in &set {
        let on = u8::from(done.contains(&a.id));
        out += &format!("cheevo {on} {} {}\t{}\n", a.points, flat(&a.title), flat(&a.description));
    }
    out + &format!("cheevos {}\n", set.len())
}

/// How many unlocks wait to be sent for the player logged in, for the web page.
pub fn waiting() -> usize {
    let player = dir();
    let Some(user) = player_name(&player) else { return 0 };
    queued(&player).map_or(0, |q| q.iter().filter(|u| u.user == user).count())
}

/// A JSON string. Line breaks and tabs become a space (a title or a description is one line on the page); any
/// other control character, which JSON does not allow bare, is written as \u00XX.
fn q(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' | '\t' => out.push(' '),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A hash's achievements as the page shows them, what is unlocked by the server's list and what by the queue
/// apart: 1 and 2. None when the hash has no answer cached yet; an empty list when it has no set.
fn page_set(sets: &Path, player: &Path, hash: &str, waiting: &[Unlock]) -> Option<Vec<(String, String, u32, u8)>> {
    let text = fs::read_to_string(cache_path(sets, hash)?).ok()?;
    let game = api::game(&text).ok()?;
    let done = read_ids(&player.join("unlocks").join(game.id.to_string()));
    let set = game.achievements.iter().filter(|a| a.promoted && !a.warning());
    Some(set.map(|a| {
        let queued = waiting.iter().any(|u| u.hash == hash && u.achievement == a.id);
        (a.title.clone(), a.description.clone(), a.points, if queued { 2 } else { u8::from(done.contains(&a.id)) })
    }).collect())
}

/// The queue's unlocks of the player logged in.
fn waiting_unlocks(player: &Path) -> Vec<Unlock> {
    let user = player_name(player).unwrap_or_default();
    queued(player).map_or(Vec::new(), |q| q.into_iter().filter(|u| u.user == user).collect())
}

/// A game's set for the web page: {"state":"set","list":[{title,description,points,on},...]}; "none" for a dump
/// RetroAchievements has nothing for, "unfetched" for one not asked yet. Its hash comes from sold games' table
/// when it has it, so a large disc is not read again.
pub fn set_json(sys: &str, file: &Path) -> String {
    let (sets, player) = (sets_dir(), dir());
    let hash = gamedb::ra_of(sys, file).or_else(|| cheevos::hash::file(sys, file).ok().flatten());
    let waiting = waiting_unlocks(&player);
    let Some(set) = hash.and_then(|h| page_set(&sets, &player, &h, &waiting)) else { return "{\"state\":\"unfetched\"}".into() };
    if set.is_empty() {
        return "{\"state\":\"none\"}".into();
    }
    let list: Vec<String> = set.iter().map(|(t, d, p, on)| format!("{{\"title\":{},\"description\":{},\"points\":{p},\"on\":{on}}}", q(t), q(d))).collect();
    format!("{{\"state\":\"set\",\"list\":[{}]}}", list.join(","))
}

/// RetroAchievements over the whole card for the web page, from what is cached: each game (folder, file, hash)
/// with its progress, and the unlocks waiting to be sent. Reads no game.
pub fn overview(games: &[(String, String, String)]) -> String {
    overview_in(&sets_dir(), &dir(), games)
}

fn overview_in(sets: &Path, player: &Path, games: &[(String, String, String)]) -> String {
    let waiting = waiting_unlocks(player);
    let mut rows = Vec::new();
    let mut pending: Vec<String> = Vec::new();
    let (mut no_set, mut unfetched) = (0, 0);
    for (folder, file, hash) in games {
        let set = if hash.is_empty() { None } else { page_set(sets, player, hash, &waiting) };
        let Some(set) = set else {
            unfetched += 1;
            continue;
        };
        if set.is_empty() {
            no_set += 1;
            continue;
        }
        let (got, all): (Vec<_>, Vec<_>) = (set.iter().filter(|c| c.3 > 0).collect(), set.iter().collect());
        for c in set.iter().filter(|c| c.3 == 2) {
            pending.push(format!("{{\"dir\":{},\"file\":{},\"title\":{},\"points\":{}}}", q(folder), q(file), q(&c.0), c.2));
        }
        rows.push(format!(
            "{{\"dir\":{},\"file\":{},\"got\":{},\"total\":{},\"points\":{},\"pointsAll\":{}}}",
            q(folder),
            q(file),
            got.len(),
            all.len(),
            got.iter().map(|c| c.2).sum::<u32>(),
            all.iter().map(|c| c.2).sum::<u32>()
        ));
    }
    format!("{{\"games\":[{}],\"pending\":[{}],\"noSet\":{no_set},\"unfetched\":{unfetched}}}", rows.join(","), pending.join(","))
}

/// A set's achievements by id, as the cache has them: title and points.
fn titles(sets: &Path, hash: &str) -> HashMap<u32, (String, u32)> {
    let text = cache_path(sets, hash).and_then(|path| fs::read_to_string(path).ok());
    let game = text.and_then(|t| api::game(&t).ok());
    game.map_or_else(HashMap::new, |g| g.achievements.into_iter().map(|a| (a.id, (a.title, a.points))).collect())
}

/// The unlocks sent from this console, the newest first, of the games on the card (folder, file, hash), for the web
/// page: [{dir,file,when,title,points},...], when 0 for one earned before the clock was set.
pub fn history(games: &[(String, String, String)]) -> String {
    history_in(&sets_dir(), &dir(), games)
}

fn history_in(sets: &Path, player: &Path, games: &[(String, String, String)]) -> String {
    let text = fs::read_to_string(player.join("history")).unwrap_or_default();
    let mut cached: HashMap<&str, HashMap<u32, (String, u32)>> = HashMap::new();
    let mut out = Vec::new();
    for line in text.lines().rev() {
        let mut f = line.split('\t');
        let (Some(when), Some(hash), Some(id)) = (f.next(), f.next(), f.next()) else { continue };
        let (Ok(when), Ok(id)) = (when.parse::<u64>(), id.parse::<u32>()) else { continue };
        if !gamedb::is_ra_hash(hash) {
            continue;
        }
        let Some((folder, file, _)) = games.iter().find(|g| g.2 == hash) else { continue };
        let set = cached.entry(hash).or_insert_with(|| titles(sets, hash));
        let Some((title, points)) = set.get(&id) else { continue };
        out.push(format!("{{\"dir\":{},\"file\":{},\"when\":{when},\"title\":{},\"points\":{points}}}", q(folder), q(file), q(title)));
    }
    format!("[{}]", out.join(","))
}

fn logout_in(player: &Path) -> Res<()> {
    for path in [player.join("account"), player.join("points"), player.join("history")] {
        match fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    match fs::remove_dir_all(player.join("unlocks")) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

pub fn status() -> Res<()> {
    let player = dir();
    let user = match logged(&player) {
        Some((user, points)) => {
            println!("ra {user} {points}");
            user
        }
        None => {
            println!("ra -");
            String::new()
        }
    };
    println!("queue {}", queued(&player)?.iter().filter(|u| u.user == user).count());
    Ok(())
}

/// The queue as it is.
fn queued(player: &Path) -> io::Result<Vec<Unlock>> {
    let held = queue::lock(player)?;
    Ok(queue::read(player, &held)?.0)
}

pub fn send() -> Res<()> {
    let player = dir();
    if !is_logged_in(&player) || queued(&player)?.is_empty() {
        println!("sent 0 {}", queued(&player)?.len());
        return Ok(());
    }
    let (sent, left) = send_with(&Https::new()?, &sets_dir(), &player, now())?;
    println!("sent {sent} {left}");
    Ok(())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Sends the player's unlocks in the queue, oldest first, each taken off once the server has it (or
/// had it already); stops at the first the server cannot take for a reason that holds for the rest
/// (no network, a token it refuses). Returns how many went and how many wait.
fn send_with(server: &dyn Server, sets: &Path, player: &Path, now: u64) -> Res<(usize, usize)> {
    let Some((user, token)) = account(player) else { return Err("not logged in to RetroAchievements".into()) };
    let waiting: Vec<Unlock> = queued(player)?.into_iter().filter(|u| u.user == user).collect();
    let mut sent = Vec::new();
    let mut failed: Option<String> = None;
    for unlock in &waiting {
        if !same_account(player, &user, &token) {
            failed = Some("the account changed".into());
            break;
        }
        let ago = if unlock.when >= SET_CLOCK && now >= SET_CLOCK { now.saturating_sub(unlock.when) } else { 0 };
        // The hash is optional in the request: one that is not a hash (a queue edited by hand) goes as none.
        let hash = if gamedb::is_ra_hash(&unlock.hash) { unlock.hash.as_str() } else { "" };
        let form = api::award(&user, &token, unlock.achievement, unlock.hardcore, hash, ago);
        let answer = match server.post(&form, &unlock.core) {
            Ok(answer) => answer,
            Err(why) => {
                failed = Some(why);
                break;
            }
        };
        match api::awarded(&answer, unlock.achievement) {
            Ok(awarded) => {
                // The server has it whoever is logged in now, so it leaves the queue; what is kept of it on
                // /data is the logged-in player's, and the account may have changed while the request was out.
                sent.push(unlock.clone());
                if !same_account(player, &user, &token) {
                    failed = Some("the account changed".into());
                    break;
                }
                if awarded.softcore_score > 0 {
                    data::replace(&player.join("points"), format!("{}\n", awarded.softcore_score).as_bytes())?;
                }
                remember(sets, player, &unlock.hash, unlock.achievement)?;
                if let Err(e) = note_unlock(player, unlock) {
                    eprintln!("sold: RetroAchievements: the history: {e}");
                }
            }
            // A reply that is not the API's answer (a proxy's, a rate limit, an empty body) says nothing of
            // this unlock: it stays, and so does every one after it.
            Err(r) if !r.answered => {
                failed = Some(r.error);
                break;
            }
            // An achievement the server no longer has, or one it will never take, is dropped rather
            // than sent forever.
            Err(r) if r.code.is_empty() && !r.error.contains("token") => {
                eprintln!("sold: RetroAchievements refused achievement {}: {}", unlock.achievement, r.error);
                sent.push(unlock.clone());
            }
            Err(r) => {
                failed = Some(r.error);
                break;
            }
        }
    }
    // Taken off under the lock, as read again: the game host may have added since.
    let held = queue::lock(player)?;
    let (now_queued, raw) = queue::read(player, &held)?;
    let mut rest: Vec<Unlock> = Vec::new();
    let mut gone = sent.clone();
    for u in now_queued {
        match gone.iter().position(|s| *s == u) {
            Some(i) => {
                gone.remove(i);
            }
            None => rest.push(u),
        }
    }
    let text: String = raw.into_iter().chain(rest.iter().map(Unlock::line)).collect();
    data::replace(&player.join("queue"), text.as_bytes())?;
    let left = rest.iter().filter(|u| u.user == user).count();
    match failed {
        Some(why) if sent.is_empty() => Err(why.into()),
        Some(why) => {
            eprintln!("sold: RetroAchievements: {why}");
            Ok((sent.len(), left))
        }
        None => Ok((sent.len(), left)),
    }
}

/// An unlock the server took goes into the history: the queue forgets it, and with it when it was earned.
fn note_unlock(player: &Path, unlock: &Unlock) -> io::Result<()> {
    // No game of the card has a hash that is none, so such a line could never be shown.
    if !gamedb::is_ra_hash(&unlock.hash) {
        return Ok(());
    }
    let path = player.join("history");
    let text = fs::read_to_string(&path).unwrap_or_default();
    let tail = format!("\t{}\t{}", unlock.hash, unlock.achievement);
    if text.lines().any(|l| l.ends_with(&tail)) {
        return Ok(());
    }
    let line = format!("{}{tail}", if unlock.when >= SET_CLOCK { unlock.when } else { 0 });
    let mut lines: Vec<&str> = text.lines().collect();
    lines.push(&line);
    let from = lines.len().saturating_sub(HISTORY);
    data::replace(&path, (lines[from..].join("\n") + "\n").as_bytes())
}

/// Notes an unlock the server took among the player's unlocks of its game.
fn remember(sets: &Path, player: &Path, hash: &str, achievement: u32) -> io::Result<()> {
    let Some(game) = cached_game(sets, hash) else { return Ok(()) };
    let path = player.join("unlocks").join(game.to_string());
    let mut ids = read_ids(&path);
    if ids.insert(achievement) {
        write_ids(&path, &ids)?;
    }
    Ok(())
}

fn read_ids(path: &Path) -> BTreeSet<u32> {
    fs::read_to_string(path).unwrap_or_default().lines().filter_map(|l| l.trim().parse().ok()).collect()
}

fn write_ids(path: &Path, ids: &BTreeSet<u32>) -> io::Result<()> {
    let text: String = ids.iter().map(|id| format!("{id}\n")).collect();
    data::replace(path, text.as_bytes())
}

/// A hash's game in the cache: its id, None when not cached or without a set.
fn cached_game(sets: &Path, hash: &str) -> Option<u32> {
    let text = fs::read_to_string(cache_path(sets, hash)?).ok()?;
    api::game(&text).ok().map(|g| g.id).filter(|&id| id > 0)
}

pub fn fetch() -> Res<()> {
    let player = dir();
    if !is_logged_in(&player) {
        return Err("not logged in to RetroAchievements".into());
    }
    // The card's games again, now with their hashes (sold games hashes them while one is logged in).
    let root = games::mounted_root()?;
    let known = gamedb::update(&root, &gamedb::tables(), &gamedb::choices(&gamedb::matches()), |_, _| {})?;
    let hashes = gamedb::ra_hashes(&root, &known);
    let (sets, without) = fetch_with(&Https::new()?, &sets_dir(), &player, &hashes, now(), |i, n| println!("fetch {i} {n}"))?;
    println!("fetched {sets} {without}");
    Ok(())
}

/// Whether a hash's cached answer is young enough to go on with (by the file's age at `now`).
fn fresh(path: &Path, game: &api::Game, now: u64) -> bool {
    let has_set = game.achievements.iter().any(|a| a.promoted && !a.warning());
    let again = if has_set { SET_AGAIN } else { NO_SET_AGAIN };
    fs::metadata(path).and_then(|m| m.modified()).ok().is_some_and(|t| {
        let age = now.saturating_sub(t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()));
        age < again.as_secs()
    })
}

/// Each hash's set asked unless it is cached and young enough (SET_AGAIN; NO_SET_AGAIN for a hash without
/// a set), then the player's unlocks in each game the hashes have. Returns how many hashes have a set and
/// how many not.
fn fetch_with(
    server: &dyn Server,
    sets: &Path,
    player: &Path,
    hashes: &[String],
    now: u64,
    progress: impl Fn(usize, usize),
) -> Res<(usize, usize)> {
    let Some((user, token)) = account(player) else { return Err("not logged in to RetroAchievements".into()) };
    let mut games = BTreeSet::new();
    let (mut with, mut without) = (0, 0);
    let still_theirs = || -> Res<()> {
        if same_account(player, &user, &token) { Ok(()) } else { Err("the account changed".into()) }
    };
    for (i, hash) in hashes.iter().enumerate() {
        still_theirs()?;
        progress(i + 1, hashes.len());
        // Not a hash: no file and no request, and not a failure of the others either.
        let Some(path) = cache_path(sets, hash) else {
            eprintln!("sold: RetroAchievements: {hash:?} is not a hash, skipped");
            continue;
        };
        let cached = fs::read_to_string(&path).ok().and_then(|t| api::game(&t).ok());
        let game = match cached {
            Some(game) if fresh(&path, &game, now) => game,
            old => {
                // A refresh that fails (no network, no answer, a refusal) leaves the cached copy as it is.
                let answer = server.post(&api::sets(&user, &token, hash), "")?;
                match api::game(&answer) {
                    // Only the API's own answer is kept: a set, or its word that the hash has none.
                    Ok(game) => {
                        data::replace(&path, answer.as_bytes())?;
                        game
                    }
                    // A reply that is no answer (a rate limit, a proxy) and a token the server refuses hold for
                    // every hash; anything else, for this one.
                    Err(r) if !r.answered || r.code.contains("token") || r.code.contains("credentials") => {
                        return Err(r.error.into());
                    }
                    Err(r) => match old {
                        Some(old) => {
                            eprintln!("sold: RetroAchievements refused the set of {hash}, the cached one stays: {}", r.error);
                            old
                        }
                        None => {
                            eprintln!("sold: RetroAchievements has no set for {hash}: {}", r.error);
                            without += 1;
                            continue;
                        }
                    },
                }
            }
        };
        if game.id > 0 {
            with += 1;
            games.insert(game.id);
        } else {
            without += 1;
        }
    }
    for game in games {
        still_theirs()?;
        let answer = server.post(&api::unlocks(&user, &token, game, false), "")?;
        let ids = api::user_unlocks(&answer).map_err(|r| r.error)?;
        // The unlocks are the player's: not written for one who has logged out or been replaced while the
        // request was out.
        still_theirs()?;
        write_ids(&player.join("unlocks").join(game.to_string()), &ids.into_iter().collect())?;
    }
    Ok((with, without))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A scratch console: its top directory, the sets every profile shares and one profile's player directory.
    fn console(name: &str) -> (PathBuf, PathBuf, PathBuf) {
        let top = data::scratch(name);
        let (sets, player) = (top.join("ra"), top.join("users/1/ra"));
        (top, sets, player)
    }

    /// Hashes as cheevos writes them: 32 lowercase hexadecimal digits.
    const ABC: &str = "abcabcabcabcabcabcabcabcabcabcab";
    const DEF: &str = "defdefdefdefdefdefdefdefdefdefde";
    const FFF: &str = "ffffffffffffffffffffffffffffffff";
    const NEW: &str = "0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e";

    /// RetroAchievements as a script: each request's form noted, answered by the first rule whose
    /// text the form contains.
    struct Fake {
        rules: Vec<(&'static str, Result<String, String>)>,
        asked: RefCell<Vec<String>>,
    }

    impl Server for Fake {
        fn post(&self, form: &str, core: &str) -> Result<String, String> {
            self.asked.borrow_mut().push(format!("{form} [{core}]"));
            self.rules.iter().find(|(want, _)| form.contains(want)).map_or(Err("no network".into()), |(_, a)| a.clone())
        }
    }

    fn fake(rules: Vec<(&'static str, Result<String, String>)>) -> Fake {
        Fake { rules, asked: RefCell::new(Vec::new()) }
    }

    fn fixture_password() -> String {
        let bytes = ring::rand::generate::<[u8; 16]>(&ring::rand::SystemRandom::new()).unwrap().expose();
        format!("{:032x}", u128::from_be_bytes(bytes))
    }

    #[test]
    fn invalid_account_records_are_ignored() {
        let (top, _, player) = console("ra-account");
        fs::create_dir_all(&player).unwrap();
        for record in ["\tvalue\n", "Player\t\n", "Player\nqueue 42\tvalue\n", "Player\tvalue\textra\n"] {
            fs::write(player.join("account"), record).unwrap();
            assert!(!is_logged_in(&player));
            assert_eq!(logged(&player), None);
            assert_eq!(account(&player), None);
        }
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn login_keeps_only_the_token() {
        let (top, _, player) = console("ra-login");
        let server = fake(vec![("r=login2", Ok(r#"{"Success":true,"User":"Player","Token":"t0k","Score":5,"SoftcoreScore":7}"#.into()))]);
        let password = fixture_password();
        assert_eq!(login_with(&server, &player, "player", &password).unwrap(), (5, 7));
        assert_eq!(server.asked.borrow().as_slice(), [format!("r=login2&u=player&p={password} []")]);
        assert_eq!(account(&player), Some(("Player".into(), "t0k".into())));
        assert_eq!(logged(&player), Some(("Player".into(), 7)));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(fs::metadata(player.join("account")).unwrap().permissions().mode() & 0o777, 0o600);
        assert!(!fs::read_to_string(player.join("account")).unwrap().contains(&password));
        let refused = fake(vec![("r=login2", Ok(r#"{"Success":false,"Error":"Invalid User/Password combination.","Code":"invalid_credentials"}"#.into()))]);
        assert!(login_with(&refused, &player, "player", &fixture_password()).is_err());
        let malformed = fake(vec![("r=login2", Ok(r#"{"Success":true,"User":"Other\nqueue 999","Token":"new-token"}"#.into()))]);
        assert!(login_with(&malformed, &player, "other", &fixture_password()).is_err());
        assert_eq!(account(&player), Some(("Player".into(), "t0k".into())));
        logout_in(&player).unwrap();
        assert_eq!(account(&player), None);
        assert!(!player.join("points").exists());
        fs::remove_dir_all(top).unwrap();
    }

    fn unlock(user: &str, achievement: u32, when: u64) -> Unlock {
        Unlock { user: user.into(), achievement, hardcore: false, hash: ABC.into(), when, core: "nes/0.1.0".into() }
    }

    /// The server's answer to the unlock of an achievement.
    fn awarded(id: u32) -> String {
        format!(r#"{{"Success":true,"Score":0,"SoftcoreScore":10,"AchievementID":{id},"AchievementsRemaining":3}}"#)
    }

    /// A server that takes the unlocks of achievements 11 and 13.
    fn takes_11_and_13() -> Fake {
        fake(vec![("&a=11&", Ok(awarded(11))), ("&a=13&", Ok(awarded(13)))])
    }

    /// What the server took is remembered with when it was earned, once, and goes with the account.
    #[test]
    fn what_was_sent_is_remembered_with_its_time() {
        let (top, sets, player) = console("ra-history");
        data::replace(&player.join("account"), b"Player\tt0k\n").unwrap();
        let set = concat!(
            r#"{"Success":true,"GameId":42,"Sets":[{"Achievements":["#,
            r#"{"ID":11,"Title":"First","MemAddr":"0=1","Points":10,"Flags":3},"#,
            r#"{"ID":13,"Title":"Żółw","MemAddr":"0=1","Points":5,"Flags":3}]}]}"#
        );
        data::replace(&sets.join(format!("games/{ABC}.json")), set.as_bytes()).unwrap();
        let now = 1_800_000_000;
        queue::enqueue(&player, &unlock("Player", 11, now - 60)).unwrap();
        queue::enqueue(&player, &unlock("Player", 13, 5)).unwrap();
        let server = takes_11_and_13();
        assert_eq!(send_with(&server, &sets, &player, now).unwrap(), (2, 0));
        let path = player.join("history");
        assert_eq!(fs::read_to_string(&path).unwrap(), format!("{}\t{ABC}\t11\n0\t{ABC}\t13\n", now - 60));
        // Sent again (the server had it already): noted once.
        note_unlock(&player, &unlock("Player", 11, now)).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap().lines().count(), 2);
        let games = [("nes".to_owned(), "Game.nes".to_owned(), ABC.to_owned())];
        let list = cheevos::json::parse(&history_in(&sets, &player, &games)).unwrap();
        let list = list.array();
        assert_eq!(list.len(), 2);
        assert_eq!((list[0].get("title").str(), list[0].get("when").u32()), (Some("Żółw"), Some(0)), "the newest first");
        assert_eq!(list[1].get("points").u32(), Some(10));
        assert_eq!(list[1].get("file").str(), Some("Game.nes"));
        assert_eq!(history_in(&sets, &player, &[]), "[]", "a game gone from the card");
        logout_in(&player).unwrap();
        assert!(!path.exists());
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn the_queue_goes_once_the_server_has_it() {
        let (top, sets, player) = console("ra-send");
        data::replace(&player.join("account"), b"Player\tt0k\n").unwrap();
        fs::create_dir_all(sets.join("games")).unwrap();
        fs::write(sets.join(format!("games/{ABC}.json")), r#"{"Success":true,"GameId":42,"Sets":[]}"#).unwrap();
        let now = 1_800_000_000;
        queue::enqueue(&player, &unlock("Player", 11, now - 60)).unwrap();
        queue::enqueue(&player, &unlock("Other", 12, now - 60)).unwrap();
        queue::enqueue(&player, &unlock("Player", 13, 5)).unwrap();
        fs::write(player.join("queue"), fs::read_to_string(player.join("queue")).unwrap() + "not a line\n").unwrap();

        // No network: nothing goes, nothing is lost.
        assert!(send_with(&fake(vec![]), &sets, &player, now).is_err());
        assert_eq!(queued(&player).unwrap().len(), 3);

        let server = takes_11_and_13();
        assert_eq!(send_with(&server, &sets, &player, now).unwrap(), (2, 0));
        let asked = server.asked.borrow();
        // A minute ago, said as such; a time from a clock not yet set, not.
        assert!(asked[0].contains(&format!("a=11&h=0&m={ABC}&o=60&v=")) && asked[0].ends_with("[nes/0.1.0]"), "{}", asked[0]);
        assert!(asked[1].contains(&format!("a=13&h=0&m={ABC}&v=")), "{}", asked[1]);
        // Another player's unlock and a line it cannot read stay.
        assert_eq!(queued(&player).unwrap(), vec![unlock("Other", 12, now - 60)]);
        assert!(fs::read_to_string(player.join("queue")).unwrap().contains("not a line"));
        assert_eq!(read_ids(&player.join("unlocks/42")), [11, 13].into());
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn a_refused_token_keeps_the_queue() {
        let (top, sets, player) = console("ra-token");
        data::replace(&player.join("account"), b"Player\told\n").unwrap();
        queue::enqueue(&player, &unlock("Player", 11, 0)).unwrap();
        let expired = r#"{"Success":false,"Error":"The access token has expired.","Code":"expired_token"}"#;
        assert!(send_with(&fake(vec![("r=awardachievement", Ok(expired.into()))]), &sets, &player, 0).is_err());
        assert_eq!(queued(&player).unwrap().len(), 1);
        // An unlock the server already had is taken off.
        let had = r#"{"Success":false,"Error":"User already has this achievement awarded."}"#;
        assert_eq!(send_with(&fake(vec![("r=awardachievement", Ok(had.into()))]), &sets, &player, 0).unwrap(), (1, 0));
        fs::remove_dir_all(top).unwrap();
    }

    /// A reply that is not the API's answer (a proxy's or a framework's JSON, an empty body, a page) says nothing
    /// of the unlock: it stays in the queue and is written nowhere. Only the server's own no drops it.
    #[test]
    fn a_reply_that_is_not_the_apis_keeps_the_queue() {
        let (top, sets, player) = console("ra-proxy");
        data::replace(&player.join("account"), b"Player\tt0k\n").unwrap();
        fs::create_dir_all(sets.join("games")).unwrap();
        fs::write(sets.join(format!("games/{ABC}.json")), r#"{"Success":true,"GameId":42,"Sets":[]}"#).unwrap();
        queue::enqueue(&player, &unlock("Player", 11, 0)).unwrap();
        queue::enqueue(&player, &unlock("Player", 13, 0)).unwrap();
        let replies = [
            r#"{"message":"Too Many Attempts."}"#,
            "",
            "<html>busy</html>",
            r#"{"Success":false}"#,
            r#"{"Success":true}"#,
            // The answer to another unlock.
            r#"{"Success":true,"Score":0,"SoftcoreScore":10,"AchievementID":99,"AchievementsRemaining":3}"#,
        ];
        for text in replies {
            let server = fake(vec![("r=awardachievement", Ok(text.into()))]);
            assert!(send_with(&server, &sets, &player, 0).is_err(), "{text}");
            assert_eq!(server.asked.borrow().len(), 1, "it stops at the first: {text}");
            assert_eq!(queued(&player).unwrap().len(), 2, "{text}");
        }
        for name in ["unlocks", "history", "points"] {
            assert!(!player.join(name).exists(), "{name}");
        }
        // The server saying no in its own words, with no code, is final: dropped, and not written as unlocked.
        let gone = r#"{"Success":false,"Error":"Achievement not found"}"#;
        assert_eq!(send_with(&fake(vec![("r=awardachievement", Ok(gone.into()))]), &sets, &player, 0).unwrap(), (2, 0));
        assert!(queued(&player).unwrap().is_empty());
        assert!(!player.join("unlocks").exists() && !player.join("history").exists());
        fs::remove_dir_all(top).unwrap();
    }

    /// The same for a fetch: a reply that is not the API's answer is cached as nothing and replaces nothing.
    #[test]
    fn a_reply_that_is_not_the_apis_changes_nothing_in_a_fetch() {
        let (top, sets, player) = console("ra-fetch-proxy");
        data::replace(&player.join("account"), b"Player\tt0k\n").unwrap();
        let set = r#"{"Success":true,"GameId":42,"Title":"A Game","Sets":[{"Achievements":[{"ID":11,"MemAddr":"0xH0010=5","Flags":3}]}]}"#;
        let good = fake(vec![("r=achievementsets", Ok(set.into())), ("r=unlocks", Ok(r#"{"Success":true,"UserUnlocks":[11]}"#.into()))]);
        assert_eq!(fetch_with(&good, &sets, &player, &[ABC.to_owned()], now(), |_, _| {}).unwrap(), (1, 0));

        for text in [r#"{"message":"Too Many Attempts."}"#, "", "<html>busy</html>", r#"{"Success":true}"#] {
            // A hash not asked yet: nothing is cached for it, no set and no "no set".
            let proxy = fake(vec![("r=achievementsets", Ok(text.into()))]);
            assert!(fetch_with(&proxy, &sets, &player, &[NEW.to_owned()], now(), |_, _| {}).is_err(), "{text}");
            assert!(!sets.join(format!("games/{NEW}.json")).exists(), "{text}");
            assert_eq!(proxy.asked.borrow().len(), 1, "it stops there: {text}");
            // The player's unlocks are not replaced by nothing.
            let proxy = fake(vec![("r=achievementsets", Ok(set.into())), ("r=unlocks", Ok(text.into()))]);
            assert!(fetch_with(&proxy, &sets, &player, &[ABC.to_owned()], now(), |_, _| {}).is_err(), "{text}");
            assert_eq!(read_ids(&player.join("unlocks/42")), [11].into(), "{text}");
        }
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn a_rate_limit_is_no_answer() {
        let limited = r#"{"message":"Too Many Attempts."}"#;
        assert!(usable(429, limited.into()).is_err());
        assert!(usable(429, String::new()).is_err());
        assert!(usable(503, "{}".into()).is_err());
        assert!(usable(404, "<html>not found</html>".into()).is_err());
        // The API's own refusals come with a 4xx status too, and an empty 200 is left to the API's reader.
        let denied = r#"{"Success":false,"Error":"Access denied.","Code":"access_denied"}"#;
        assert_eq!(usable(403, denied.into()).unwrap(), denied);
        assert_eq!(usable(200, String::new()).unwrap(), "");
    }

    #[test]
    fn sets_are_cached_and_unlocks_fetched() {
        let (top, sets, player) = console("ra-fetch");
        data::replace(&player.join("account"), b"Player\tt0k\n").unwrap();
        let set = r#"{"Success":true,"GameId":42,"Title":"A Game","Sets":[{"Achievements":[{"ID":11,"MemAddr":"0xH0010=5","Flags":3}]}]}"#;
        let server = fake(vec![
            ("r=achievementsets", Ok(set.into())),
            ("r=unlocks", Ok(r#"{"Success":true,"UserUnlocks":[11]}"#.into())),
        ]);
        let hashes = vec![ABC.to_owned(), DEF.to_owned()];
        assert_eq!(fetch_with(&server, &sets, &player, &hashes, now(), |_, _| {}).unwrap(), (2, 0));
        assert!(sets.join(format!("games/{ABC}.json")).is_file());
        assert_eq!(read_ids(&player.join("unlocks/42")), [11].into());
        // Again: the sets come from the cache, only the unlocks are asked.
        let asked = server.asked.borrow().len();
        fetch_with(&server, &sets, &player, &hashes, now(), |_, _| {}).unwrap();
        assert_eq!(server.asked.borrow().len(), asked + 1);
        // A hash without a set is asked again only after a week.
        let none = fake(vec![("r=achievementsets", Ok(r#"{"Success":false,"Error":"Unknown game.","Code":"not_found"}"#.into()))]);
        assert_eq!(fetch_with(&none, &sets, &player, &[FFF.to_owned()], now(), |_, _| {}).unwrap(), (0, 1));
        fetch_with(&none, &sets, &player, &[FFF.to_owned()], now(), |_, _| {}).unwrap();
        assert_eq!(none.asked.borrow().len(), 1);
        fetch_with(&none, &sets, &player, &[FFF.to_owned()], now() + 8 * 24 * 3600, |_, _| {}).unwrap();
        assert_eq!(none.asked.borrow().len(), 2);
        fs::remove_dir_all(top).unwrap();
    }

    fn login_as(player: &Path, user: &str, token: &str, softcore: u32) {
        let answer = format!(r#"{{"Success":true,"User":"{user}","Token":"{token}","Score":0,"SoftcoreScore":{softcore}}}"#);
        login_with(&fake(vec![("r=login2", Ok(answer))]), player, &user.to_lowercase(), &fixture_password()).unwrap();
    }

    /// The unlocks, the history and the points go with the player: another name starts with none of them, the
    /// sets stay, and the first player's queued unlocks stay theirs.
    #[test]
    fn another_player_starts_with_nothing_of_the_last() {
        let (top, sets, player) = console("ra-switch");
        login_as(&player, "Player", "t0k", 7);
        data::replace(&sets.join(format!("games/{ABC}.json")), br#"{"Success":true,"GameId":42,"Sets":[]}"#).unwrap();
        write_ids(&player.join("unlocks/42"), &[11].into()).unwrap();
        data::replace(&player.join("history"), format!("5\t{ABC}\t11\n").as_bytes()).unwrap();
        queue::enqueue(&player, &unlock("Player", 12, 0)).unwrap();

        // The same player logging in again, with a new token, loses nothing.
        login_as(&player, "Player", "t1", 8);
        assert_eq!(account(&player), Some(("Player".into(), "t1".into())));
        assert_eq!(read_ids(&player.join("unlocks/42")), [11].into());
        assert!(player.join("history").is_file());

        login_as(&player, "Other", "o", 3);
        assert_eq!(logged(&player), Some(("Other".into(), 3)));
        assert!(!player.join("unlocks").exists());
        assert!(!player.join("history").exists());
        assert!(sets.join(format!("games/{ABC}.json")).is_file());
        assert_eq!(waiting_unlocks(&player), vec![]);
        assert_eq!(queued(&player).unwrap(), vec![unlock("Player", 12, 0)]);
        fs::remove_dir_all(top).unwrap();
    }

    /// A server that, when a request with `on` in it goes out, has the account changed meanwhile.
    struct Mid<'a> {
        player: &'a Path,
        on: &'static str,
        then: fn(&Path),
        server: Fake,
    }

    impl Server for Mid<'_> {
        fn post(&self, form: &str, core: &str) -> Result<String, String> {
            let answer = self.server.post(form, core);
            if form.contains(self.on) {
                (self.then)(self.player);
            }
            answer
        }
    }

    fn other_logs_in(player: &Path) {
        data::replace(&player.join("account"), b"Other\to\n").unwrap();
    }

    fn logs_out(player: &Path) {
        logout_in(player).unwrap();
    }

    /// A send that is still running when the account changes writes nothing for the new one: the server has the
    /// unlock, so it leaves the queue, but it is not noted among the new player's unlocks, history or points.
    #[test]
    fn a_send_stops_when_the_account_changes() {
        for then in [other_logs_in as fn(&Path), logs_out] {
            let (top, sets, player) = console("ra-send-switch");
            data::replace(&player.join("account"), b"Player\tt0k\n").unwrap();
            data::replace(&sets.join(format!("games/{ABC}.json")), br#"{"Success":true,"GameId":42,"Sets":[]}"#).unwrap();
            queue::enqueue(&player, &unlock("Player", 11, 0)).unwrap();
            queue::enqueue(&player, &unlock("Player", 13, 0)).unwrap();
            let server = Mid { player: &player, on: "r=awardachievement", then, server: takes_11_and_13() };
            assert_eq!(send_with(&server, &sets, &player, 0).unwrap(), (1, 1));
            assert_eq!(server.server.asked.borrow().len(), 1, "no second request for the old player");
            assert_eq!(queued(&player).unwrap(), vec![unlock("Player", 13, 0)]);
            for name in ["unlocks", "history", "points"] {
                assert!(!player.join(name).exists(), "{name}");
            }
            fs::remove_dir_all(top).unwrap();
        }
    }

    /// And so does a fetch: the sets it asked for are kept (they are not the player's), their unlocks not.
    #[test]
    fn a_fetch_stops_when_the_account_changes() {
        for (on, then) in [("r=unlocks", other_logs_in as fn(&Path)), ("r=unlocks", logs_out), ("r=achievementsets", other_logs_in)] {
            let (top, sets, player) = console("ra-fetch-switch");
            data::replace(&player.join("account"), b"Player\tt0k\n").unwrap();
            let set = r#"{"Success":true,"GameId":42,"Sets":[{"Achievements":[{"ID":11,"MemAddr":"0=1","Flags":3}]}]}"#;
            let rules = vec![("r=achievementsets", Ok(set.into())), ("r=unlocks", Ok(r#"{"Success":true,"UserUnlocks":[11]}"#.into()))];
            let server = Mid { player: &player, on, then, server: fake(rules) };
            assert!(fetch_with(&server, &sets, &player, &[ABC.to_owned()], now(), |_, _| {}).is_err(), "{on}");
            assert!(!player.join("unlocks").exists(), "{on}");
            assert!(sets.join(format!("games/{ABC}.json")).is_file(), "{on}");
            fs::remove_dir_all(top).unwrap();
        }
    }

    fn sets_asked(server: &Fake) -> usize {
        server.asked.borrow().iter().filter(|f| f.starts_with("r=achievementsets")).count()
    }

    /// A set is asked again once the cached one is a week old, so a revised set arrives; a refresh that fails
    /// leaves the cached one.
    #[test]
    fn a_revised_set_arrives_after_a_week() {
        let (top, sets, player) = console("ra-revised");
        data::replace(&player.join("account"), b"Player\tt0k\n").unwrap();
        let old = r#"{"Success":true,"GameId":42,"Sets":[{"Achievements":[{"ID":11,"MemAddr":"0xH0010=5","Flags":3}]}]}"#;
        let new = concat!(
            r#"{"Success":true,"GameId":42,"Sets":[{"Achievements":[{"ID":11,"MemAddr":"0xH0010=6","Flags":3},"#,
            r#"{"ID":12,"MemAddr":"0xH0011=1","Flags":3}]}]}"#
        );
        let unlocks = r#"{"Success":true,"UserUnlocks":[]}"#;
        let hashes = [ABC.to_owned()];
        let week = 7 * 24 * 3600;
        let server = fake(vec![("r=achievementsets", Ok(old.into())), ("r=unlocks", Ok(unlocks.into()))]);
        fetch_with(&server, &sets, &player, &hashes, now(), |_, _| {}).unwrap();
        fetch_with(&server, &sets, &player, &hashes, now() + week - 3600, |_, _| {}).unwrap();
        assert_eq!(sets_asked(&server), 1, "not before the week is out");

        // A refresh that fails keeps the copy the host judges by: no network, no answer, a refusal.
        let later = now() + week + 3600;
        let proxy = r#"{"message":"Too Many Attempts."}"#;
        let denied = r#"{"Success":false,"Error":"Access denied.","Code":"access_denied"}"#;
        for answer in [Err("no network".to_owned()), Ok(String::new()), Ok(proxy.into())] {
            let server = fake(vec![("r=achievementsets", answer)]);
            assert!(fetch_with(&server, &sets, &player, &hashes, later, |_, _| {}).is_err());
            assert_eq!(fs::read_to_string(sets.join(format!("games/{ABC}.json"))).unwrap(), old);
        }
        let server = fake(vec![("r=achievementsets", Ok(denied.into())), ("r=unlocks", Ok(unlocks.into()))]);
        assert_eq!(fetch_with(&server, &sets, &player, &hashes, later, |_, _| {}).unwrap(), (1, 0));
        assert_eq!(fs::read_to_string(sets.join(format!("games/{ABC}.json"))).unwrap(), old);

        let server = fake(vec![("r=achievementsets", Ok(new.into())), ("r=unlocks", Ok(unlocks.into()))]);
        assert_eq!(fetch_with(&server, &sets, &player, &hashes, later, |_, _| {}).unwrap(), (1, 0));
        assert_eq!(sets_asked(&server), 1);
        assert_eq!(fs::read_to_string(sets.join(format!("games/{ABC}.json"))).unwrap(), new);
        fs::remove_dir_all(top).unwrap();
    }

    /// A game that had no achievements yet when it was first asked, and one with only the server's warning, are
    /// "no set" on the same schedule as a hash it does not know.
    #[test]
    fn a_game_without_achievements_yet_is_asked_again() {
        let (top, sets, player) = console("ra-no-achievements");
        data::replace(&player.join("account"), b"Player\tt0k\n").unwrap();
        let empty = r#"{"Success":true,"GameId":43,"Sets":[{"Achievements":[]}]}"#;
        let warning = r#"{"Success":true,"GameId":44,"Sets":[{"Achievements":[{"ID":101000001,"MemAddr":"1=1","Flags":3}]}]}"#;
        let set = r#"{"Success":true,"GameId":43,"Sets":[{"Achievements":[{"ID":11,"MemAddr":"0=1","Flags":3}]}]}"#;
        let unlocks = r#"{"Success":true,"UserUnlocks":[]}"#;
        let week = NO_SET_AGAIN.as_secs();
        for first in [empty, warning] {
            let hashes = [ABC.to_owned()];
            let _ = fs::remove_file(sets.join(format!("games/{ABC}.json")));
            let server = fake(vec![("r=achievementsets", Ok(first.into())), ("r=unlocks", Ok(unlocks.into()))]);
            fetch_with(&server, &sets, &player, &hashes, now(), |_, _| {}).unwrap();
            fetch_with(&server, &sets, &player, &hashes, now() + week - 3600, |_, _| {}).unwrap();
            assert_eq!(sets_asked(&server), 1);
            // Then the game has its set.
            let server = fake(vec![("r=achievementsets", Ok(set.into())), ("r=unlocks", Ok(unlocks.into()))]);
            fetch_with(&server, &sets, &player, &hashes, now() + week + 3600, |_, _| {}).unwrap();
            assert_eq!(sets_asked(&server), 1);
            assert_eq!(fs::read_to_string(sets.join(format!("games/{ABC}.json"))).unwrap(), set);
        }
        fs::remove_dir_all(top).unwrap();
    }

    /// What the proxy bug left in the cache (a reply with no Success, kept as a hash with no set) is not a
    /// cached answer: it is asked for again.
    #[test]
    fn a_cached_reply_that_was_no_answer_is_asked_again() {
        let (top, sets, player) = console("ra-bad-cache");
        data::replace(&player.join("account"), b"Player\tt0k\n").unwrap();
        data::replace(&sets.join(format!("games/{ABC}.json")), br#"{"message":"Too Many Attempts."}"#).unwrap();
        let set = r#"{"Success":true,"GameId":42,"Sets":[{"Achievements":[{"ID":11,"MemAddr":"0=1","Flags":3}]}]}"#;
        let server = fake(vec![("r=achievementsets", Ok(set.into())), ("r=unlocks", Ok(r#"{"Success":true,"UserUnlocks":[]}"#.into()))]);
        assert_eq!(fetch_with(&server, &sets, &player, &[ABC.to_owned()], now(), |_, _| {}).unwrap(), (1, 0));
        assert_eq!(fs::read_to_string(sets.join(format!("games/{ABC}.json"))).unwrap(), set);
        fs::remove_dir_all(top).unwrap();
    }

    /// Whatever a title or a description holds, the page's JSON stays JSON.
    #[test]
    fn json_strings_hold_every_character() {
        let all: String = (0u8..0x80).map(char::from).collect::<String>() + "Żółw 🚶";
        let text = format!("[{}]", q(&all));
        // The parser here takes a bare control character; JSON does not.
        let strict = |text: &str| assert!(text.chars().all(|c| c >= ' '), "a bare control character in {text:?}");
        strict(&text);
        let parsed = cheevos::json::parse(&text).unwrap_or_else(|| panic!("not JSON: {text:?}"));
        let want: String = all.chars().map(|c| if matches!(c, '\n' | '\r' | '\t') { ' ' } else { c }).collect();
        assert_eq!(parsed.array()[0].str(), Some(want.as_str()));
        assert_eq!(q("a\u{1}\u{1f}\"\\"), "\"a\\u0001\\u001f\\\"\\\\\"");

        // The history the page asks for, with control characters in a title and a file name.
        let (top, sets, player) = console("ra-control");
        let set = r#"{"Success":true,"GameId":42,"Sets":[{"Achievements":[{"ID":11,"Title":"Bell\u0007 \u001b[0m","Description":"a\u0000b\u000bc\u001fd","MemAddr":"0=1","Points":10,"Flags":3}]}]}"#;
        data::replace(&sets.join(format!("games/{ABC}.json")), set.as_bytes()).unwrap();
        data::replace(&player.join("history"), format!("5\t{ABC}\t11\n").as_bytes()).unwrap();
        let games = [("nes".to_owned(), "Game\u{1}.nes".to_owned(), ABC.to_owned())];
        let history = history_in(&sets, &player, &games);
        strict(&history);
        let list = cheevos::json::parse(&history).expect("the history is JSON");
        assert_eq!(list.array()[0].get("title").str(), Some("Bell\u{7} \u{1b}[0m"));
        assert_eq!(list.array()[0].get("file").str(), Some("Game\u{1}.nes"));
        fs::remove_dir_all(top).unwrap();
    }

    /// Text that is not a hash (a path up out of games/, an absolute one) is never joined to a path or sent as a
    /// hash: it is a game with no hash, skipped without failing the run.
    #[test]
    fn what_is_not_a_hash_is_never_a_path_or_a_request() {
        let (top, sets, player) = console("ra-bad-hash");
        data::replace(&player.join("account"), b"Player\tt0k\n").unwrap();
        let set = r#"{"Success":true,"GameId":42,"Sets":[{"Achievements":[{"ID":11,"Title":"T","MemAddr":"0=1","Points":1,"Flags":3}]}]}"#;
        // A set that "../secret" and the absolute path reach from games/.
        data::replace(&sets.join("secret.json"), set.as_bytes()).unwrap();
        let absolute = format!("{}/secret", sets.display());
        let bad = ["../secret", absolute.as_str(), "../../x", "", "ABCABCABCABCABCABCABCABCABCABCAB", "abc"];
        for hash in bad {
            assert_eq!(set_lines(&sets, &player, Some(hash)), "unfetched\n", "{hash}");
            assert!(page_set(&sets, &player, hash, &[]).is_none(), "{hash}");
            assert!(titles(&sets, hash).is_empty(), "{hash}");
            assert_eq!(cached_game(&sets, hash), None, "{hash}");
        }
        // The same set under a real hash is read.
        data::replace(&sets.join(format!("games/{ABC}.json")), set.as_bytes()).unwrap();
        assert!(set_lines(&sets, &player, Some(ABC)).starts_with("cheevo 0 1 T"));
        assert_eq!(cached_game(&sets, ABC), Some(42));

        // The history of a game the panel listed under such a hash shows nothing.
        let history: String = bad.iter().map(|h| format!("5\t{h}\t11\n")).collect();
        data::replace(&player.join("history"), history.as_bytes()).unwrap();
        let games: Vec<_> = bad.iter().map(|h| ("nes".to_owned(), "G.nes".to_owned(), (*h).to_owned())).collect();
        assert_eq!(history_in(&sets, &player, &games), "[]");

        // A fetch skips them: no request for them, nothing written outside games/, the others fetched.
        let server = fake(vec![
            ("r=achievementsets", Ok(set.into())),
            ("r=unlocks", Ok(r#"{"Success":true,"UserUnlocks":[11]}"#.into())),
        ]);
        let hashes: Vec<String> = bad.iter().map(|h| (*h).to_owned()).chain([DEF.to_owned()]).collect();
        assert_eq!(fetch_with(&server, &sets, &player, &hashes, now(), |_, _| {}).unwrap(), (1, 0));
        let asked = server.asked.borrow();
        assert_eq!(asked.iter().filter(|f| f.starts_with("r=achievementsets")).count(), 1);
        assert!(asked[0].contains(&format!("m={DEF}")), "{}", asked[0]);
        assert!(!top.join("x.json").exists());
        assert!(sets.join(format!("games/{DEF}.json")).is_file());
        drop(asked);

        // An unlock queued under such a hash is sent without it, and noted nowhere under it.
        fs::remove_dir_all(player.join("unlocks")).unwrap();
        fs::remove_file(player.join("history")).unwrap();
        for hash in ["../secret", absolute.as_str()] {
            queue::enqueue(&player, &Unlock { hash: hash.into(), ..unlock("Player", 11, 0) }).unwrap();
        }
        let server = takes_11_and_13();
        assert_eq!(send_with(&server, &sets, &player, 0).unwrap(), (2, 0));
        for form in server.asked.borrow().iter() {
            assert!(form.contains("&a=11&") && !form.contains("&m="), "{form}");
        }
        assert!(!player.join("unlocks").exists() && !player.join("history").exists());
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn a_games_set_for_the_frontend() {
        let (top, sets, player) = console("ra-set");
        data::replace(&player.join("account"), b"Player\tt0k\n").unwrap();
        assert_eq!(set_lines(&sets, &player, None), "unfetched\n");
        assert_eq!(set_lines(&sets, &player, Some(ABC)), "unfetched\n");
        let set = concat!(
            r#"{"Success":true,"GameId":42,"Sets":[{"Achievements":["#,
            r#"{"ID":101000001,"Title":"Warning","MemAddr":"1=1","Points":0,"Flags":3},"#,
            r#"{"ID":11,"Title":"First","Description":"Do\tit","MemAddr":"0=1","Points":10,"Flags":3},"#,
            r#"{"ID":12,"Title":"Second","Description":"Then","MemAddr":"0=1","Points":5,"Flags":3},"#,
            r#"{"ID":13,"Title":"Third","Description":"Last","MemAddr":"0=1","Points":1,"Flags":3},"#,
            r#"{"ID":14,"Title":"Test","MemAddr":"0=1","Points":1,"Flags":5}]}]}"#
        );
        data::replace(&sets.join(format!("games/{ABC}.json")), set.as_bytes()).unwrap();
        write_ids(&player.join("unlocks/42"), &[11].into()).unwrap();
        let unlock = Unlock { user: "Player".into(), achievement: 13, hardcore: false, hash: ABC.into(), when: 0, core: String::new() };
        queue::enqueue(&player, &unlock).unwrap();
        assert_eq!(set_lines(&sets, &player, Some(ABC)), "cheevo 1 10 First\tDo it\ncheevo 0 5 Second\tThen\ncheevo 1 1 Third\tLast\ncheevos 3\n");
        // A hash RetroAchievements does not know, and a version it does not support, have nothing to show.
        data::replace(&sets.join(format!("games/{DEF}.json")), br#"{"Success":false,"Error":"Unknown game.","Code":"not_found"}"#).unwrap();
        assert_eq!(set_lines(&sets, &player, Some(DEF)), "noset\n");
        let warning = r#"{"Success":true,"GameId":1100002482,"Sets":[{"Achievements":[{"ID":101000001,"Title":"W","MemAddr":"1=1","Flags":3}]}]}"#;
        data::replace(&sets.join(format!("games/{FFF}.json")), warning.as_bytes()).unwrap();
        assert_eq!(set_lines(&sets, &player, Some(FFF)), "noset\n");
        fs::remove_dir_all(top).unwrap();
    }

    /// The profile's side sits beside its saves, where the game host looks for it, and the sets are not under it.
    #[test]
    fn the_players_files_are_the_profiles_and_the_sets_the_consoles() {
        assert_eq!(dir(), data::user_dir().join("ra"));
        assert_eq!(dir().parent(), data::saves().parent());
        assert_eq!(sets_dir(), data::root().join("ra"));
        assert!(dir().starts_with(data::root().join("users")) && !dir().starts_with(sets_dir()));
        let path = cache_path(&sets_dir(), ABC).unwrap();
        assert_eq!(path, data::root().join(format!("ra/games/{ABC}.json")));
        assert!(!path.starts_with(dir()));
    }

    /// Two profiles on one console see the same cached sets and nothing else of each other: each has its own
    /// account, unlocks, points, history and queue, and logging one out or sending its queue touches only its own.
    #[test]
    fn two_profiles_share_the_sets_and_keep_their_own_accounts() {
        let top = data::scratch("ra-profiles");
        let sets = top.join("ra");
        let (first, second) = (top.join("users/1/ra"), top.join("users/2/ra"));
        login_as(&first, "Player", "t1", 7);
        login_as(&second, "Other", "t2", 3);
        assert_eq!((account(&first), account(&second)), (Some(("Player".into(), "t1".into())), Some(("Other".into(), "t2".into()))));
        assert_eq!((logged(&first), logged(&second)), (Some(("Player".into(), 7)), Some(("Other".into(), 3))));

        // The first profile's fetch asks for the set; the second finds it cached and asks only for its own unlocks.
        let set = concat!(
            r#"{"Success":true,"GameId":42,"Title":"A Game","Sets":[{"Achievements":["#,
            r#"{"ID":11,"Title":"First","MemAddr":"0=1","Points":10,"Flags":3},"#,
            r#"{"ID":12,"Title":"Second","MemAddr":"0=1","Points":5,"Flags":3}]}]}"#
        );
        let hashes = [ABC.to_owned()];
        let one = fake(vec![("r=achievementsets", Ok(set.into())), ("r=unlocks", Ok(r#"{"Success":true,"UserUnlocks":[11]}"#.into()))]);
        assert_eq!(fetch_with(&one, &sets, &first, &hashes, now(), |_, _| {}).unwrap(), (1, 0));
        assert_eq!(sets_asked(&one), 1);
        let two = fake(vec![("r=achievementsets", Ok(set.into())), ("r=unlocks", Ok(r#"{"Success":true,"UserUnlocks":[12]}"#.into()))]);
        assert_eq!(fetch_with(&two, &sets, &second, &hashes, now(), |_, _| {}).unwrap(), (1, 0));
        assert_eq!(sets_asked(&two), 0, "the set is the console's: cached for the first profile, cached for the second");
        assert_eq!(read_ids(&first.join("unlocks/42")), [11].into());
        assert_eq!(read_ids(&second.join("unlocks/42")), [12].into());

        // Where things are: the sets under the shared directory only, the player's under the profile's.
        assert!(sets.join(format!("games/{ABC}.json")).is_file());
        assert_eq!(fs::read_dir(&sets).unwrap().count(), 1, "nothing but games/ is shared");
        for player in [&first, &second] {
            assert!(!player.join("games").exists());
            for name in ["account", "points", "unlocks"] {
                assert!(player.join(name).exists(), "{name}");
            }
        }

        // What each profile's page shows from the same set.
        let games = [("nes".to_owned(), "Game.nes".to_owned(), ABC.to_owned())];
        let progress = |player: &Path| {
            let overview = cheevos::json::parse(&overview_in(&sets, player, &games)).unwrap();
            let row = &overview.get("games").array()[0];
            (row.get("got").u32(), row.get("points").u32())
        };
        assert_eq!((progress(&first), progress(&second)), ((Some(1), Some(10)), (Some(1), Some(5))));
        assert!(set_lines(&sets, &first, Some(ABC)).contains("cheevo 1 10 First"));
        assert!(set_lines(&sets, &first, Some(ABC)).contains("cheevo 0 5 Second"));
        assert!(set_lines(&sets, &second, Some(ABC)).contains("cheevo 0 10 First"));
        assert!(set_lines(&sets, &second, Some(ABC)).contains("cheevo 1 5 Second"));

        // The queue is the profile's: the other's unlocks are not sent, shown or counted.
        queue::enqueue(&first, &unlock("Player", 12, 0)).unwrap();
        assert_eq!(waiting_unlocks(&first).len(), 1);
        assert_eq!(waiting_unlocks(&second), vec![]);
        assert_eq!(queued(&second).unwrap(), vec![]);
        assert!(set_lines(&sets, &first, Some(ABC)).contains("cheevo 1 5 Second"));
        let server = fake(vec![("r=awardachievement", Ok(awarded(12)))]);
        assert_eq!(send_with(&server, &sets, &second, 0).unwrap(), (0, 0));
        assert!(server.asked.borrow().is_empty());
        assert_eq!(queued(&first).unwrap().len(), 1);
        let server = fake(vec![("&a=12&", Ok(awarded(12)))]);
        assert_eq!(send_with(&server, &sets, &first, 0).unwrap(), (1, 0));
        assert_eq!(fs::read_to_string(first.join("history")).unwrap(), format!("0\t{ABC}\t12\n"));
        assert!(!second.join("history").exists());

        // One logging out takes its own account, unlocks, history and points, and leaves the other and the sets.
        logout_in(&first).unwrap();
        assert!(account(&first).is_none() && !first.join("unlocks").exists() && !first.join("history").exists());
        assert_eq!(logged(&second), Some(("Other".into(), 3)));
        assert_eq!(read_ids(&second.join("unlocks/42")), [12].into());
        assert!(sets.join(format!("games/{ABC}.json")).is_file());
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn refused_logins_in_words_the_frontend_knows() {
        let (top, _, player) = console("ra-refused");
        let wrong = fake(vec![("r=login2", Ok(r#"{"Success":false,"Error":"Invalid User/Password combination.","Code":"invalid_credentials"}"#.into()))]);
        let password = fixture_password();
        assert_eq!(login_with(&wrong, &player, "player", &password).unwrap_err().to_string(), WRONG_PASSWORD);
        assert_eq!(login_with(&fake(vec![]), &player, "player", &password).unwrap_err().to_string(), NO_NETWORK);
        let refused = fake(vec![("r=login2", Ok(format!(
            r#"{{"Success":false,"Error":"Login refused for {password}","Code":"refused"}}"#,
        )))]);
        let error = login_with(&refused, &player, "player", &password).unwrap_err();
        assert_eq!(error.to_string(), "RetroAchievements refused the login");
        fs::remove_dir_all(top).unwrap();
    }

    #[test]
    fn user_agents() {
        assert_eq!(user_agent("0.1.1305", "zero2w", "nes/0.1.0"), "Sol/0.1.1305 (Linux; zero2w) nes/0.1.0");
        assert_eq!(user_agent("0.1.1305", "zero2w", ""), "Sol/0.1.1305 (Linux; zero2w) sold/0.1.1305");
    }
}
