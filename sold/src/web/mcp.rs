//! AI over MCP: a Model Context Protocol server at /mcp for as long as the WebUI screen is open and the owner
//! has switched it on (Dane gier, on the page). The console calls no one: the owner's own assistant connects to it,
//! with a bearer token, over MCP's Streamable HTTP, and tidies the games' data by itself. Its tools read the games
//! and the tables and change what is known of a game: which game it is, its facts, its cover. It has no tool to
//! delete or move a file, or to touch a save, an account or a setting. Every change is listed on the page and can be
//! undone; saved at once, or waiting for approval, as the owner chose. The list stays on the card (/data/mcp-log, the
//! covers it needs in /data/mcp-covers), so a change can be undone after the screen was closed; one the game has
//! moved on from since is refused, as undoing it would lose what came later.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};

use cheevos::json::{self, Value};

use super::{Answer, Request, Web, cover_write, failed, how_known, known, pictures, q, random, run_sold, say};
use crate::data;
use crate::games::{CONSOLES, disc_folders, folder, scan, stem, title};
use crate::gamedb;

/// A request is at most this big: a cover in base64.
const MOST: u64 = 16 << 20;

/// The protocol's versions this server speaks, the newest first.
const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// What the list keeps at most: the changes, and the bytes of the covers it holds. The oldest go first, and what
/// still waits for the owner stays.
const KEEP: usize = 300;
const KEEP_COVERS: u64 = 32 << 20;

/// How many changes may wait for the owner at once. The list never drops one that waits, so without a limit an
/// assistant could grow it (and the covers it holds) as far as the card allows.
const MOST_WAITING: usize = 100;

/// Why a change is not undone.
const LATER: &str = "Ta gra zmieniła się później. Najpierw cofnij nowsze zmiany.";

#[derive(Clone)]
enum Kind {
    /// A table's name, "-" for none the tables know, nothing for what they find again.
    Match(String),
    Edit(Vec<(String, String)>),
    /// A picture's type and SHA-256; its bytes wait in a file of the list until it is applied.
    Cover(String, String),
}

#[derive(Clone)]
enum Undo {
    Match(Option<String>),
    Edit(Vec<(String, Option<String>)>),
    /// The type of the picture it replaced, kept in a file of the list, and the lines sold covers had in
    /// media/fetched.tsv for it (a picture from the pack): writing one's own forgets them, taking it back must not.
    Cover(Option<String>, Option<String>),
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    Wait,
    Done,
    Undone,
    Rejected,
}

struct Change {
    id: u32,
    dir: String,
    sys: &'static str,
    file: String,
    why: String,
    kind: Kind,
    undo: Option<Undo>,
    state: State,
}

#[derive(Default)]
pub(super) struct Mcp {
    /// The data partition.
    root: PathBuf,
    on: bool,
    /// Saved at once, or waiting for approval.
    wait: bool,
    token: String,
    client: Option<String>,
    log: Vec<Change>,
    next: u32,
}

impl Mcp {
    pub(super) fn at(root: PathBuf) -> Mcp {
        Mcp { root, ..Mcp::default() }
    }

    fn log_path(&self) -> PathBuf {
        self.root.join("mcp-log")
    }

    /// A cover of a change: "new" waiting to be applied, "old" the one it replaced.
    fn cover_file(&self, id: u32, what: &str, ext: &str) -> PathBuf {
        self.root.join("mcp-covers").join(format!("{id}.{what}.{ext}"))
    }

    /// The files a change still needs.
    fn files_of(&self, c: &Change) -> Vec<PathBuf> {
        match (&c.kind, &c.undo, c.state) {
            (Kind::Cover(ext, _), _, State::Wait) => vec![self.cover_file(c.id, "new", ext)],
            (_, Some(Undo::Cover(Some(ext), _)), State::Done) => vec![self.cover_file(c.id, "old", ext)],
            _ => Vec::new(),
        }
    }

    /// The changes kept from the times before.
    pub(super) fn load(&mut self) {
        let text = fs::read_to_string(self.log_path()).unwrap_or_default();
        self.log = text.lines().filter_map(from_line).collect();
        self.next = self.log.iter().map(|c| c.id).max().unwrap_or(0);
    }

    /// The list written whole, a change a line, what is over the limits gone first.
    fn save(&mut self) {
        let mut bytes = 0;
        let mut over: Vec<u32> = Vec::new();
        for (age, c) in self.log.iter().rev().enumerate() {
            bytes += self.files_of(c).iter().filter_map(|f| fs::metadata(f).ok()).map(|m| m.len()).sum::<u64>();
            if c.state != State::Wait && (age >= KEEP || bytes > KEEP_COVERS) {
                over.push(c.id);
            }
        }
        for file in self.log.iter().filter(|c| over.contains(&c.id)).flat_map(|c| self.files_of(c)) {
            let _ = fs::remove_file(file);
        }
        self.log.retain(|c| !over.contains(&c.id));
        let text: String = self.log.iter().map(|c| to_line(c) + "\n").collect();
        if let Err(e) = data::replace(&self.log_path(), text.as_bytes()) {
            eprintln!("sold web: {}: {e}", self.log_path().display());
        }
    }
}

fn state_name(state: State) -> &'static str {
    match state {
        State::Wait => "wait",
        State::Done => "done",
        State::Undone => "undone",
        State::Rejected => "rejected",
    }
}

/// A change as a line of the list.
fn to_line(c: &Change) -> String {
    let or_null = |v: &Option<String>| v.as_deref().map_or("null".to_owned(), q);
    let kind = match &c.kind {
        Kind::Match(name) => format!("\"kind\":\"match\",\"name\":{}", q(name)),
        Kind::Edit(fields) => {
            let list: Vec<String> = fields.iter().map(|(f, v)| format!("[{},{}]", q(f), q(v))).collect();
            format!("\"kind\":\"edit\",\"fields\":[{}]", list.join(","))
        }
        Kind::Cover(ext, sha) => format!("\"kind\":\"cover\",\"ext\":{},\"sha\":{}", q(ext), q(sha)),
    };
    let undo = match &c.undo {
        None => "null".to_owned(),
        Some(Undo::Match(name)) => format!("{{\"name\":{}}}", or_null(name)),
        Some(Undo::Edit(fields)) => {
            let list: Vec<String> = fields.iter().map(|(f, v)| format!("[{},{}]", q(f), or_null(v))).collect();
            format!("{{\"fields\":[{}]}}", list.join(","))
        }
        Some(Undo::Cover(ext, fetched)) => format!("{{\"ext\":{},\"fetched\":{}}}", or_null(ext), or_null(fetched)),
    };
    format!(
        "{{\"id\":{},\"state\":{},\"sys\":{},\"dir\":{},\"file\":{},\"why\":{},{kind},\"undo\":{undo}}}",
        c.id,
        q(state_name(c.state)),
        q(c.sys),
        q(&c.dir),
        q(&c.file),
        q(&c.why)
    )
}

/// A line of the list; None for one a power cut or another version left.
fn from_line(line: &str) -> Option<Change> {
    let v = json::parse(line)?;
    let text = |value: &Value| value.str().map(str::to_owned);
    let name = v.get("sys").str()?;
    let sys = CONSOLES.iter().find(|(s, ..)| *s == name).map(|&(s, ..)| s)?;
    let state = [State::Wait, State::Done, State::Undone, State::Rejected].into_iter().find(|s| v.get("state").str() == Some(state_name(*s)))?;
    let pairs = |value: &Value| -> Vec<(String, Value)> {
        value.array().iter().filter_map(|p| Some((p.array().first()?.str()?.to_owned(), p.array().get(1)?.clone()))).collect()
    };
    let kind = match v.get("kind").str()? {
        "match" => Kind::Match(text(v.get("name"))?),
        "edit" => Kind::Edit(pairs(v.get("fields")).iter().map(|(f, x)| Some((f.clone(), text(x)?))).collect::<Option<_>>()?),
        "cover" => Kind::Cover(text(v.get("ext"))?, text(v.get("sha"))?),
        _ => return None,
    };
    let was = v.get("undo");
    let undo = match (&kind, matches!(was, Value::Null)) {
        (_, true) => None,
        (Kind::Match(_), _) => Some(Undo::Match(text(was.get("name")))),
        (Kind::Edit(_), _) => Some(Undo::Edit(pairs(was.get("fields")).iter().map(|(f, x)| (f.clone(), text(x))).collect())),
        (Kind::Cover(..), _) => Some(Undo::Cover(text(was.get("ext")), text(was.get("fetched")))),
    };
    Some(Change { id: v.get("id").u32()?, dir: text(v.get("dir"))?, sys, file: text(v.get("file"))?, why: text(v.get("why"))?, kind, undo, state })
}

fn token_path() -> std::path::PathBuf {
    data::root().join("mcp-token")
}

/// The token kept on the card, so an assistant set up once works the next time; a new one when there is none.
fn token(fresh: bool) -> io::Result<String> {
    if !fresh && let Ok(text) = fs::read_to_string(token_path()) {
        let text = text.trim();
        if !text.is_empty() {
            return Ok(text.to_owned());
        }
    }
    let bytes = random::<18>().map_err(|e| io::Error::other(e.to_string()))?;
    let made: String = format!("sol_{}", bytes.iter().map(|b| format!("{b:02x}")).collect::<String>());
    data::replace_mode(&token_path(), format!("{made}\n").as_bytes(), 0o600)?;
    Ok(made)
}

/// Equal strings, in a time that does not say how much of them is.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

/// Whether a browser's page asks from elsewhere: MCP's rule against a site reaching a server on the home network.
fn foreign(req: &Request) -> bool {
    let Some(origin) = req.header("origin") else { return false };
    let host = origin.split("://").nth(1).unwrap_or(origin);
    req.header("host") != Some(host)
}

fn plain(stream: &mut TcpStream, status: u16, more: &str) -> io::Result<()> {
    super::send(stream, status, "application/json", more, b"")
}

/// /mcp, for the assistant.
pub(super) fn serve(web: &Web, req: &Request, stream: &mut TcpStream) -> io::Result<()> {
    if foreign(req) {
        return failed(stream, 403, "Origin");
    }
    let (on, want) = {
        let m = web.mcp.lock().unwrap();
        (m.on, m.token.clone())
    };
    if !on {
        return failed(stream, 404, "MCP is off: switch it on in the console's WebUI, under Game data");
    }
    let bearer = req.header("authorization").and_then(|a| a.strip_prefix("Bearer ")).unwrap_or("");
    if want.is_empty() || !same(bearer, &want) {
        return failed_auth(stream);
    }
    if req.method != "POST" {
        // No stream from the server to the client, and no sessions to end.
        return plain(stream, 405, "Allow: POST\r\n");
    }
    let length = req.header("content-length").and_then(|l| l.parse::<u64>().ok()).unwrap_or(0);
    if length > MOST {
        return failed(stream, 413, "Too large");
    }
    let mut text = String::new();
    if req.body(stream, length).read_to_string(&mut text).is_err() {
        return failed(stream, 400, "Not text");
    }
    let Some(message) = json::parse(&text) else {
        return reply(stream, &rpc_error("null", -32700, "Parse error"));
    };
    let id = message.get("id");
    let method = message.get("method").str().unwrap_or("");
    // A notification has no id and gets no answer.
    if matches!(id, Value::Null) {
        return plain(stream, 202, "");
    }
    let id = id_json(id);
    let params = message.get("params");
    let answer = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").str().unwrap_or("");
            let version = VERSIONS.iter().find(|v| **v == asked).unwrap_or(&VERSIONS[0]);
            web.mcp.lock().unwrap().client = params.get("clientInfo").get("name").str().map(str::to_owned);
            Ok(format!(
                "{{\"protocolVersion\":{},\"capabilities\":{{\"tools\":{{}}}},\"serverInfo\":{{\"name\":\"sol\",\"version\":{}}},\"instructions\":{}}}",
                q(version),
                q(env!("CARGO_PKG_VERSION")),
                q("Sol is a game console. These tools tidy what it knows of the games on its card: which game a file is, its facts, its cover. Do not guess: when you are not sure, leave the game as it is.")
            ))
        }
        "ping" => Ok("{}".to_owned()),
        "tools/list" => Ok(format!("{{\"tools\":{TOOLS}}}")),
        "tools/call" => Ok(call(web, params)),
        _ => Err((-32601, "Method not found")),
    };
    match answer {
        Ok(result) => reply(stream, &format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{result}}}")),
        Err((code, why)) => reply(stream, &rpc_error(&id, code, why)),
    }
}

fn failed_auth(stream: &mut TcpStream) -> io::Result<()> {
    let body = b"{\"error\":\"Bad token\"}";
    super::send(stream, 401, "application/json", "WWW-Authenticate: Bearer\r\n", body)
}

fn reply(stream: &mut TcpStream, body: &str) -> io::Result<()> {
    super::send(stream, 200, "application/json", "", body.as_bytes())?;
    stream.flush()
}

fn rpc_error(id: &str, code: i32, why: &str) -> String {
    format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"error\":{{\"code\":{code},\"message\":{}}}}}", q(why))
}

fn id_json(id: &Value) -> String {
    match id {
        Value::Number(n) if n.fract() == 0.0 => format!("{}", *n as i64),
        Value::Number(n) => n.to_string(),
        Value::String(s) => q(s),
        _ => "null".to_owned(),
    }
}

const TOOLS: &str = r#"[
{"name":"list_games","description":"The games on the card: console, file, title, how the console knows it (crc, named, disc, cart: by the file; name: only by the file's name, worth checking; chosen: by hand; none: not in the tables), the facts, and whether it has a cover and a description. Paged.","inputSchema":{"type":"object","properties":{"console":{"type":"string","description":"nes, snes, md, gb, gbc, gba, ps1, n64 or pico8; all of them when left out"},"only_to_check":{"type":"boolean","description":"Only the games not in the tables or known only by their file's name"},"offset":{"type":"integer"},"limit":{"type":"integer","description":"At most 500; 200 when left out"}}}},
{"name":"get_game","description":"One game's facts and its description.","inputSchema":{"type":"object","properties":{"console":{"type":"string"},"file":{"type":"string"}},"required":["console","file"]}},
{"name":"search_database","description":"Searches the console's own game table (from libretro-database) by words of a title. What identify_game takes is the name from here.","inputSchema":{"type":"object","properties":{"console":{"type":"string"},"text":{"type":"string"}},"required":["console","text"]}},
{"name":"identify_game","description":"Says which game of the table a file is: it takes the title, year, studio and cover the table has. Use a name from search_database. Only when you are sure.","inputSchema":{"type":"object","properties":{"console":{"type":"string"},"file":{"type":"string"},"database_name":{"type":"string","description":"The exact name from search_database; \"-\" when the game is not in the table"},"reason":{"type":"string","description":"Why, in a short sentence the owner reads"}},"required":["console","file","database_name","reason"]}},
{"name":"edit_game","description":"Writes over a game's facts: for a game the table does not have (a hack, say), a title that reads badly, a missing description. Fields left out stay as they are; an empty one goes back to what the table says. Write the description in the language the owner asked for.","inputSchema":{"type":"object","properties":{"console":{"type":"string"},"file":{"type":"string"},"title":{"type":"string"},"year":{"type":"string","description":"Four digits"},"developer":{"type":"string"},"publisher":{"type":"string"},"genre":{"type":"string"},"players":{"type":"string"},"about":{"type":"string","description":"The description, a few sentences on one line"},"reason":{"type":"string"}},"required":["console","file","reason"]}},
{"name":"set_cover","description":"Sets a game's cover, which the console will not overwrite. A PNG or WebP, base64, at most 8 MB.","inputSchema":{"type":"object","properties":{"console":{"type":"string"},"file":{"type":"string"},"image_base64":{"type":"string"},"reason":{"type":"string"}},"required":["console","file","image_base64","reason"]}},
{"name":"list_changes","description":"What you have changed so far in this session, and what still waits for the owner's approval.","inputSchema":{"type":"object","properties":{}}}
]"#;

fn tool_result(text: &str, error: bool) -> String {
    format!("{{\"content\":[{{\"type\":\"text\",\"text\":{}}}],\"isError\":{error}}}", q(text))
}

fn call(web: &Web, params: &Value) -> String {
    let args = params.get("arguments");
    let result = match params.get("name").str().unwrap_or("") {
        "list_games" => list_games(web, args),
        "get_game" => get_game(web, args),
        "search_database" => search(args),
        "identify_game" => identify(web, args),
        "edit_game" => edit(web, args),
        "set_cover" => set_cover(web, args),
        "list_changes" => Ok(log_json(&web.mcp.lock().unwrap())),
        _ => Err("No such tool".to_owned()),
    };
    match result {
        Ok(text) => tool_result(&text, false),
        Err(why) => tool_result(&why, true),
    }
}

/// A console's id from the assistant's words.
fn console(args: &Value) -> Result<&'static str, String> {
    let name = args.get("console").str().unwrap_or("");
    CONSOLES.iter().find(|(s, ..)| *s == name).map(|&(s, ..)| s).ok_or_else(|| format!("No such console: {name}"))
}

/// A game named by console and file: its folder.
fn game(web: &Web, args: &Value) -> Result<(&'static str, String, String), String> {
    let sys = console(args)?;
    let file = args.get("file").str().unwrap_or("").to_owned();
    let dir = folder(&web.games, sys).ok_or("No such console")?;
    if super::game_file(&file).is_none() || !web.games.join(&dir).join(&file).is_file() {
        return Err(format!("No such game: {file}"));
    }
    Ok((sys, dir, file))
}

fn reason(args: &Value) -> String {
    args.get("reason").str().unwrap_or("").replace(['\t', '\n', '\r'], " ").chars().take(240).collect()
}

fn list_games(web: &Web, args: &Value) -> Result<String, String> {
    let only = args.get("console").str();
    let check = args.get("only_to_check").bool().unwrap_or(false);
    let offset = args.get("offset").u32().unwrap_or(0) as usize;
    let limit = args.get("limit").u32().unwrap_or(200).min(500) as usize;
    let (mut games, _) = scan(&web.games);
    games.extend(disc_folders(&web.games));
    games.sort_by(|a, b| (a.sys, &a.file).cmp(&(b.sys, &b.file)));
    let mut tables: BTreeMap<String, BTreeMap<String, BTreeMap<String, String>>> = BTreeMap::new();
    let mut arts: BTreeMap<String, std::collections::HashMap<String, (u64, bool)>> = BTreeMap::new();
    let mut out = Vec::new();
    let mut total = 0;
    for g in &games {
        if only.is_some_and(|s| s != g.sys) {
            continue;
        }
        let k = tables.entry(g.dir.clone()).or_insert_with(|| known(&web.games.join(&g.dir))).get(&g.file);
        let how = how_known(web, g.sys, &g.file, k);
        if check && !["none", "name"].contains(&how) {
            continue;
        }
        total += 1;
        if total <= offset || out.len() >= limit {
            continue;
        }
        let fact = |c: &str| k.and_then(|m| m.get(c)).map_or("", String::as_str);
        let name = if fact("title").is_empty() { title(if fact("name").is_empty() { &g.file } else { fact("name") }) } else { fact("title").to_owned() };
        let art = arts.entry(g.dir.clone()).or_insert_with(|| pictures(&web.games.join(&g.dir).join("media")));
        out.push(format!(
            "{{\"console\":{},\"file\":{},\"title\":{},\"known\":{},\"database_name\":{},\"year\":{},\"developer\":{},\"publisher\":{},\"genre\":{},\"players\":{},\"has_description\":{},\"has_cover\":{}}}",
            q(g.sys), q(&g.file), q(&name), q(how), q(fact("name")), q(fact("year")), q(fact("developer")), q(fact("publisher")), q(fact("genre")), q(fact("players")),
            !fact("about").is_empty(), art.contains_key(stem(&g.file))
        ));
    }
    Ok(format!("{{\"total\":{total},\"offset\":{offset},\"games\":[{}]}}", out.join(",")))
}

fn get_game(web: &Web, args: &Value) -> Result<String, String> {
    let (sys, dir, file) = game(web, args)?;
    let tsv = known(&web.games.join(&dir));
    let k = tsv.get(&file);
    let fact = |c: &str| k.and_then(|m| m.get(c)).map_or("", String::as_str);
    Ok(format!(
        "{{\"console\":{},\"file\":{},\"known\":{},\"database_name\":{},\"title\":{},\"year\":{},\"developer\":{},\"publisher\":{},\"genre\":{},\"players\":{},\"description\":{}}}",
        q(sys), q(&file), q(how_known(web, sys, &file, k)), q(fact("name")), q(fact("title")), q(fact("year")), q(fact("developer")), q(fact("publisher")), q(fact("genre")), q(fact("players")), q(fact("about"))
    ))
}

fn search(args: &Value) -> Result<String, String> {
    let sys = console(args)?;
    let found = run_sold(&["games", "find", sys, args.get("text").str().unwrap_or("")]).map_err(|e| e.1)?;
    let hits: Vec<String> = found.lines().filter_map(|l| l.strip_prefix("found ")).map(|l| {
        let mut f = l.split('\t');
        let mut next = || q(f.next().unwrap_or(""));
        format!("{{\"database_name\":{},\"year\":{},\"developer\":{},\"publisher\":{}}}", next(), next(), next(), next())
    }).collect();
    Ok(format!("[{}]", hits.join(",")))
}

/// A change from the assistant: saved at once, or left for the owner. A cover's bytes wait in a file of the list.
fn submit(web: &Web, sys: &'static str, dir: String, file: String, why: String, kind: Kind, cover: Option<&[u8]>) -> Result<String, String> {
    let (id, auto) = {
        let mut m = web.mcp.lock().unwrap();
        if m.wait && m.log.iter().filter(|c| c.state == State::Wait).count() >= MOST_WAITING {
            return Err("Too many changes are waiting for the owner's approval".to_owned());
        }
        m.next += 1;
        let id = m.next;
        if let (Kind::Cover(ext, _), Some(bytes)) = (&kind, cover) {
            data::replace(&m.cover_file(id, "new", ext), bytes).map_err(|e| e.to_string())?;
        }
        m.log.push(Change { id, dir, sys, file, why, kind, undo: None, state: State::Wait });
        m.save();
        (id, !m.wait)
    };
    if auto {
        if let Err((_, why)) = apply(web, id) {
            // Left waiting it would offer the owner an approval that fails the same way, for ever.
            reject(&mut web.mcp.lock().unwrap(), id);
            return Err(why);
        }
        return Ok(format!("Saved (change {id}). The owner can undo it."));
    }
    Ok(format!("Waiting for the owner's approval (change {id})."))
}

fn identify(web: &Web, args: &Value) -> Result<String, String> {
    let (sys, dir, file) = game(web, args)?;
    let name = args.get("database_name").str().filter(|n| !n.is_empty()).ok_or("database_name is empty")?;
    submit(web, sys, dir, file, reason(args), Kind::Match(name.to_owned()), None)
}

/// What a form or the assistant may write: the value as a line, a year's and players' digits.
pub(super) fn checked_field(field: &str, value: &str) -> Result<String, String> {
    let value = value.replace(['\t', '\n', '\r'], " ").trim().to_owned();
    let digits = |n: usize| value.len() <= n && value.bytes().all(|b| b.is_ascii_digit());
    match field {
        "year" if !digits(4) => Err("Rok to cztery cyfry".to_owned()),
        "players" if !digits(2) => Err("Liczba graczy to cyfry".to_owned()),
        "about" if value.chars().count() > 4000 => Err("Opis może mieć najwyżej 4000 znaków".to_owned()),
        "about" => Ok(value),
        _ if value.chars().count() > 200 => Err("To za długie".to_owned()),
        _ => Ok(value),
    }
}

fn edit(web: &Web, args: &Value) -> Result<String, String> {
    let (sys, dir, file) = game(web, args)?;
    let mut fields = Vec::new();
    for field in gamedb::EDITABLE {
        if let Some(value) = args.get(field).str() {
            fields.push((field.to_owned(), checked_field(field, value)?));
        }
    }
    if fields.is_empty() {
        return Err("No field to change".to_owned());
    }
    submit(web, sys, dir, file, reason(args), Kind::Edit(fields), None)
}

fn set_cover(web: &Web, args: &Value) -> Result<String, String> {
    let (sys, dir, file) = game(web, args)?;
    let bytes = base64(args.get("image_base64").str().unwrap_or("")).ok_or("Not base64")?;
    let ext = super::picture_ext(&bytes).ok_or("Not a PNG or WebP")?;
    if bytes.len() as u64 > super::MOST_COVER {
        return Err("More than 8 MB".to_owned());
    }
    let waiting: u64 = {
        let m = web.mcp.lock().unwrap();
        m.log.iter().filter(|c| c.state == State::Wait).flat_map(|c| m.files_of(c)).filter_map(|f| fs::metadata(f).ok()).map(|f| f.len()).sum()
    };
    if waiting + bytes.len() as u64 > KEEP_COVERS {
        return Err("Too many covers are waiting for the owner's approval".to_owned());
    }
    let kind = Kind::Cover(ext.to_owned(), data::sha256(&bytes));
    submit(web, sys, dir, file, reason(args), kind, Some(&bytes))
}

fn base64(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    };
    let clean: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace() && *b != b'=').collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for group in clean.chunks(4) {
        let mut bits = 0u32;
        for &c in group {
            bits = bits << 6 | u32::from(value(c)?);
        }
        bits <<= 6 * (4 - group.len());
        out.extend_from_slice(&bits.to_be_bytes()[1..group.len()]);
    }
    Some(out)
}

/// Does what a change says, and notes how to take it back.
fn apply(web: &Web, id: u32) -> Result<(), (u16, String)> {
    let _held = web.lists.lock().unwrap();
    let (sys, dir, file, kind) = {
        let m = web.mcp.lock().unwrap();
        let c = m.log.iter().find(|c| c.id == id && c.state == State::Wait).ok_or((404, "Nie ma takiej zmiany".to_owned()))?;
        (c.sys, c.dir.clone(), c.file.clone(), c.kind.clone())
    };
    // It may have waited for days.
    if !web.games.join(&dir).join(&file).is_file() {
        return Err((404, "Tej gry nie ma już na karcie".into()));
    }
    let name = stem(&file).to_owned();
    let key = (sys.to_owned(), name.clone());
    let mut chosen = None;
    let undo = match kind {
        Kind::Match(ref choice) => {
            let before = gamedb::choices(&gamedb::matches()).remove(&key);
            choose(sys, &name, choice)?;
            // As the table spells it, which is what the list of choices now holds.
            chosen = gamedb::choices(&gamedb::matches()).remove(&key);
            Undo::Match(before)
        }
        Kind::Edit(ref fields) => {
            let path = gamedb::edits_path();
            let was = gamedb::edits(&path).remove(&key).unwrap_or_default();
            let before = fields.iter().map(|(f, _)| (f.clone(), was.get(f).cloned())).collect();
            let changes: Vec<(String, Option<String>)> = fields.iter().map(|(f, v)| (f.clone(), (!v.is_empty()).then(|| v.clone()))).collect();
            gamedb::write_edits(&path, sys, &name, &changes).map_err(|e| (500, e.to_string()))?;
            run_sold(&["games"])?;
            Undo::Edit(before)
        }
        Kind::Cover(ref ext, _) => {
            let media = web.games.join(&dir).join("media");
            let art = media.join("boxart");
            let before = ["png", "webp"].iter().find_map(|e| Some((*e, fs::read(art.join(format!("{name}.{e}"))).ok()?)));
            // Writing a picture forgets that sold covers fetched the one it replaces; undoing must remember it.
            let fetched = before.as_ref().and_then(|_| fetched_rows(&media, &name));
            let (new, old) = {
                let m = web.mcp.lock().unwrap();
                (m.cover_file(id, "new", ext), before.as_ref().map(|(e, _)| m.cover_file(id, "old", e)))
            };
            if let (Some(path), Some((_, bytes))) = (&old, &before) {
                data::replace(path, bytes).map_err(|e| (500, e.to_string()))?;
            }
            let written = fs::read(&new).map_err(|e| (500, e.to_string())).and_then(|bytes| cover_write(web, &dir, &file, ext, &bytes));
            if let Err(e) = written {
                // Nothing was replaced, so no change owns the copy of the old picture: it would stay for ever.
                if let Some(path) = &old {
                    let _ = fs::remove_file(path);
                }
                return Err(e);
            }
            let _ = fs::remove_file(&new);
            Undo::Cover(before.map(|(e, _)| e.to_owned()), fetched)
        }
    };
    say("hidden");
    let mut m = web.mcp.lock().unwrap();
    if let Some(c) = m.log.iter_mut().find(|c| c.id == id) {
        c.undo = Some(undo);
        c.state = State::Done;
        if let (Kind::Match(name), Some(chosen)) = (&mut c.kind, chosen) {
            *name = chosen;
        }
    }
    m.save();
    Ok(())
}

/// A change that waits, turned down: by the owner, or because it could not be applied. Its picture goes, the line stays.
fn reject(m: &mut Mcp, id: u32) {
    let files: Vec<PathBuf> = m.log.iter().filter(|c| c.id == id && c.state == State::Wait).flat_map(|c| m.files_of(c)).collect();
    for file in files {
        let _ = fs::remove_file(file);
    }
    if let Some(c) = m.log.iter_mut().find(|c| c.id == id && c.state == State::Wait) {
        c.state = State::Rejected;
    }
    m.save();
}

/// The lines of media/fetched.tsv that note a game's box art as fetched by sold covers.
fn fetched_rows(media: &Path, stem: &str) -> Option<String> {
    let text = fs::read_to_string(media.join("fetched.tsv")).ok()?;
    let start = format!("boxart\t{stem}\t");
    let rows: Vec<&str> = text.lines().filter(|l| l.starts_with(&start)).collect();
    (!rows.is_empty()).then(|| rows.join("\n"))
}

/// Those lines put back, unless the game has one by now.
fn note_fetched(media: &Path, stem: &str, rows: &str) {
    let path = media.join("fetched.tsv");
    let mut text = fs::read_to_string(&path).unwrap_or_default();
    if text.lines().any(|l| l.starts_with(&format!("boxart\t{stem}\t"))) {
        return;
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text += &format!("{rows}\n");
    if let Err(e) = data::replace(&path, text.as_bytes()) {
        eprintln!("sold web: {}: {e}", path.display());
    }
}

fn choose(sys: &str, stem: &str, name: &str) -> Result<(), (u16, String)> {
    if name.is_empty() { run_sold(&["games", "forget", sys, stem])? } else { run_sold(&["games", "choose", sys, stem, name])? };
    Ok(())
}

/// Whether what a change wrote is still what the game has.
fn still_there(web: &Web, sys: &str, dir: &str, file: &str, kind: &Kind) -> bool {
    let name = stem(file);
    let key = (sys.to_owned(), name.to_owned());
    match kind {
        Kind::Match(choice) => gamedb::choices(&gamedb::matches()).get(&key) == Some(choice),
        Kind::Edit(fields) => {
            let now = gamedb::edits(&gamedb::edits_path()).remove(&key).unwrap_or_default();
            fields.iter().all(|(f, v)| now.get(f).map_or("", String::as_str) == v)
        }
        Kind::Cover(ext, sha) => {
            data::sha256_file(&web.games.join(dir).join("media/boxart").join(format!("{name}.{ext}"))).is_ok_and(|now| now == *sha)
        }
    }
}

/// Takes a change back, unless the game has moved on since: that would lose what came later.
fn undo(web: &Web, id: u32) -> Result<(), (u16, String)> {
    let _held = web.lists.lock().unwrap();
    let (sys, dir, file, kind, before) = {
        let m = web.mcp.lock().unwrap();
        let c = m.log.iter().find(|c| c.id == id && c.state == State::Done).ok_or((404, "Nie ma takiej zmiany".to_owned()))?;
        (c.sys, c.dir.clone(), c.file.clone(), c.kind.clone(), c.undo.clone())
    };
    if !still_there(web, sys, &dir, &file, &kind) {
        return Err((409, LATER.into()));
    }
    let name = stem(&file).to_owned();
    match before {
        Some(Undo::Match(before)) => choose(sys, &name, before.as_deref().unwrap_or(""))?,
        Some(Undo::Edit(before)) => {
            gamedb::write_edits(&gamedb::edits_path(), sys, &name, &before).map_err(|e| (500, e.to_string()))?;
            run_sold(&["games"])?;
        }
        Some(Undo::Cover(Some(ext), fetched)) => {
            let path = web.mcp.lock().unwrap().cover_file(id, "old", &ext);
            let bytes = fs::read(&path).map_err(|e| (500, e.to_string()))?;
            cover_write(web, &dir, &file, &ext, &bytes)?;
            // The picture was the pack's: it is again, and sold covers may refresh it.
            if let Some(rows) = fetched {
                note_fetched(&web.games.join(&dir).join("media"), &name, &rows);
            }
            let _ = fs::remove_file(path);
        }
        // What the pack has comes back.
        Some(Undo::Cover(None, _)) => {
            let art = web.games.join(&dir).join("media/boxart");
            for e in ["png", "webp"] {
                let _ = fs::remove_file(art.join(format!("{name}.{e}")));
            }
            run_sold(&["games"])?;
        }
        None => {}
    }
    say("hidden");
    let mut m = web.mcp.lock().unwrap();
    if let Some(c) = m.log.iter_mut().find(|c| c.id == id) {
        c.undo = None;
        c.state = State::Undone;
    }
    m.save();
    Ok(())
}

fn log_json(m: &Mcp) -> String {
    let items: Vec<String> = m.log.iter().map(|c| {
        let state = state_name(c.state);
        let (kind, detail) = match &c.kind {
            Kind::Match(name) => ("match", q(name)),
            Kind::Edit(fields) => ("edit", format!("{{{}}}", fields.iter().map(|(f, v)| format!("{}:{}", q(f), q(v))).collect::<Vec<_>>().join(","))),
            Kind::Cover(ext, _) => ("cover", q(ext)),
        };
        format!(
            "{{\"id\":{},\"state\":{},\"kind\":{},\"detail\":{detail},\"dir\":{},\"file\":{},\"why\":{}}}",
            c.id, q(state), q(kind), q(&c.dir), q(&c.file), q(&c.why)
        )
    }).collect();
    format!("[{}]", items.join(","))
}

/// For the page: {on, wait (the mode), token, client, log}.
pub(super) fn page_state(web: &Web) -> String {
    let m = web.mcp.lock().unwrap();
    format!(
        "{{\"on\":{},\"wait\":{},\"token\":{},\"client\":{},\"log\":{}}}",
        m.on,
        m.wait,
        q(&m.token),
        m.client.as_deref().map_or("null".to_owned(), q),
        log_json(&m)
    )
}

/// What waits for the owner, for the page's Teraz.
pub(super) fn waiting(web: &Web) -> (bool, usize) {
    let m = web.mcp.lock().unwrap();
    (m.on, m.log.iter().filter(|c| c.state == State::Wait).count())
}

/// The page's switches and answers.
pub(super) fn page_do(web: &Web, form: &BTreeMap<String, String>) -> Answer {
    let what = form.get("do").map_or("", String::as_str);
    let id = form.get("id").and_then(|i| i.parse::<u32>().ok()).unwrap_or(0);
    let ids = |state: State| -> Vec<u32> { web.mcp.lock().unwrap().log.iter().filter(|c| c.state == state).map(|c| c.id).collect() };
    match what {
        "on" | "token" => {
            let made = token(what == "token").map_err(|e| (500, e.to_string()))?;
            let mut m = web.mcp.lock().unwrap();
            m.on = true;
            m.token = made;
            // The old token no longer works, so whoever held it is gone.
            if what == "token" {
                m.client = None;
            }
        }
        "off" => {
            let mut m = web.mcp.lock().unwrap();
            m.on = false;
            m.client = None;
        }
        "auto" => web.mcp.lock().unwrap().wait = false,
        "wait" => web.mcp.lock().unwrap().wait = true,
        "apply" => apply(web, id)?,
        "undo" => undo(web, id)?,
        "reject" => reject(&mut web.mcp.lock().unwrap(), id),
        // One that fails stays waiting (its own Approve says why); the others go through.
        "apply-all" => {
            let mut failed = 0;
            for id in ids(State::Wait) {
                if apply(web, id).is_err() {
                    failed += 1;
                }
            }
            if failed > 0 {
                return Err((409, format!("Nie dało się zatwierdzić zmian: {failed}")));
            }
        }
        // The last change first, as each took back what stood before it.
        "undo-all" => {
            let mut later = 0;
            for id in ids(State::Done).into_iter().rev() {
                match undo(web, id) {
                    Err((409, _)) => later += 1,
                    other => other?,
                }
            }
            if later > 0 {
                return Err((409, "Część zmian została: te gry zmieniły się później".into()));
            }
        }
        _ => return Err((400, "Nie ma takiego polecenia".into())),
    }
    Ok(page_state(web))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decodes_with_and_without_padding() {
        assert_eq!(base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64("aGVsbG8").unwrap(), b"hello");
        assert_eq!(base64("aGk=\n").unwrap(), b"hi");
        assert_eq!(base64("Zm9v").unwrap(), b"foo");
        assert!(base64("a$b").is_none());
    }

    #[test]
    fn a_token_is_compared_whole() {
        assert!(same("sol_abc", "sol_abc"));
        assert!(!same("sol_abc", "sol_abd"));
        assert!(!same("sol_ab", "sol_abc"));
    }

    #[test]
    fn fields_are_lines_and_a_year_is_digits() {
        assert_eq!(checked_field("title", " A\tB\n").unwrap(), "A B");
        assert_eq!(checked_field("year", "1994").unwrap(), "1994");
        assert_eq!(checked_field("year", "").unwrap(), "");
        assert!(checked_field("year", "19x4").is_err());
        assert!(checked_field("year", "19945").is_err());
        assert!(checked_field("players", "many").is_err());
        assert!(checked_field("title", &"x".repeat(201)).is_err());
    }

    #[test]
    fn the_tools_are_valid_json() {
        let tools = json::parse(TOOLS).expect("TOOLS is JSON");
        let names: Vec<&str> = tools.array().iter().filter_map(|t| t.get("name").str()).collect();
        assert_eq!(names, ["list_games", "get_game", "search_database", "identify_game", "edit_game", "set_cover", "list_changes"]);
        for tool in tools.array() {
            assert_eq!(tool.get("inputSchema").get("type").str(), Some("object"));
        }
    }

    fn change(id: u32, kind: Kind, undo: Option<Undo>, state: State) -> Change {
        Change { id, dir: "nes".into(), sys: "nes", file: "Game \"1\" żółw.nes".into(), why: "Bo tak\\".into(), kind, undo, state }
    }

    /// Every kind of change comes back from its line as it was.
    #[test]
    fn a_change_is_kept_as_a_line() {
        let fields = vec![("title".to_owned(), "Żółw".to_owned()), ("year".to_owned(), String::new())];
        let before = vec![("title".to_owned(), None), ("year".to_owned(), Some("1999".to_owned()))];
        let changes = [
            change(1, Kind::Match("Name (USA)".into()), None, State::Wait),
            change(2, Kind::Match("-".into()), Some(Undo::Match(None)), State::Done),
            change(3, Kind::Match("B".into()), Some(Undo::Match(Some("A".into()))), State::Done),
            change(4, Kind::Edit(fields), Some(Undo::Edit(before)), State::Done),
            change(5, Kind::Cover("png".into(), "ab12".into()), Some(Undo::Cover(Some("webp".into()), Some("boxart\tGame \"1\"\tx\t1\tab\nboxart\tGame \"1\"\ty".into()))), State::Done),
            change(6, Kind::Cover("webp".into(), "cd".into()), Some(Undo::Cover(None, None)), State::Undone),
            change(7, Kind::Match("C".into()), None, State::Rejected),
        ];
        for c in &changes {
            let line = to_line(c);
            assert!(!line.contains('\n'), "{line}");
            assert_eq!(to_line(&from_line(&line).unwrap()), line);
        }
        let back = from_line(&to_line(&changes[3])).unwrap();
        let Some(Undo::Edit(fields)) = back.undo else { panic!("no undo") };
        assert_eq!(fields[0], ("title".to_owned(), None));
        assert_eq!(fields[1], ("year".to_owned(), Some("1999".to_owned())));
        assert_eq!(back.file, "Game \"1\" żółw.nes");
        assert!(from_line("half a li").is_none());
        assert!(from_line(r#"{"id":1,"state":"done","sys":"amiga"}"#).is_none());
    }

    fn scratch_web(top: &std::path::Path) -> Web {
        let web = Web::new("1234".into(), top.join("games"));
        *web.mcp.lock().unwrap() = Mcp::at(top.join("data"));
        web
    }

    /// A cover is undone after the screen was closed and opened again, and not once something came after it.
    #[test]
    fn a_cover_comes_back_after_the_screen_was_closed() {
        let top = data::scratch("web-mcp-log");
        let art = top.join("games/nes/media/boxart");
        fs::create_dir_all(&art).unwrap();
        fs::write(top.join("games/nes/Game.nes"), b"rom").unwrap();
        let old = b"\x89PNG\r\n\x1a\n old".to_vec();
        let new = b"RIFF\0\0\0\0WEBP new".to_vec();
        fs::write(art.join("Game.png"), &old).unwrap();
        // The old picture is the pack's: sold covers noted it as fetched, which makes it not one's own.
        let media = top.join("games/nes/media");
        let row = "boxart\tGame\tGame (USA)\t9\tcd";
        fs::write(media.join("fetched.tsv"), format!("boxart\tOther\tx\t1\tab\n{row}\n")).unwrap();
        assert!(!pictures(&media)["Game"].1);
        let cover = Kind::Cover("webp".into(), data::sha256(&new));
        let web = scratch_web(&top);
        submit(&web, "nes", "nes".into(), "Game.nes".into(), "why".into(), cover, Some(&new)).unwrap();
        assert_eq!(fs::read(art.join("Game.webp")).unwrap(), new);
        assert!(!art.join("Game.png").exists());
        assert!(pictures(&media)["Game"].1, "the new one is one's own");
        assert_eq!(fs::read_to_string(media.join("fetched.tsv")).unwrap(), "boxart\tOther\tx\t1\tab\n");

        let again = scratch_web(&top);
        again.mcp.lock().unwrap().load();
        assert_eq!(again.mcp.lock().unwrap().log.len(), 1);
        // Someone's own picture came after it: undoing it would lose that one.
        fs::write(art.join("Game.webp"), b"RIFF\0\0\0\0WEBP mine").unwrap();
        assert_eq!(undo(&again, 1).unwrap_err().0, 409);
        fs::write(art.join("Game.webp"), &new).unwrap();
        undo(&again, 1).unwrap();
        assert_eq!(fs::read(art.join("Game.png")).unwrap(), old);
        assert!(!art.join("Game.webp").exists());
        assert_eq!(fs::read_to_string(media.join("fetched.tsv")).unwrap(), format!("boxart\tOther\tx\t1\tab\n{row}\n"));
        assert!(!pictures(&media)["Game"].1, "the pack's picture is the pack's again");
        assert_eq!(fs::read_dir(top.join("data/mcp-covers")).unwrap().count(), 0, "no file left behind");
        assert!(undo(&again, 1).is_err(), "undone once");
        fs::remove_dir_all(top).unwrap();
    }

    /// A picture that cannot be written leaves nothing of the change behind: the copy of the old one is deleted and
    /// the change still waits, so the owner can try again or turn it down.
    #[test]
    fn a_cover_that_cannot_be_written_leaves_no_copy_of_the_old_one() {
        let top = data::scratch("web-mcp-orphan");
        let art = top.join("games/nes/media/boxart");
        fs::create_dir_all(&art).unwrap();
        fs::write(top.join("games/nes/Game.nes"), b"rom").unwrap();
        fs::write(art.join("Game.png"), b"\x89PNG\r\n\x1a\n old").unwrap();
        let new = b"RIFF\0\0\0\0WEBP new".to_vec();
        let web = scratch_web(&top);
        web.mcp.lock().unwrap().wait = true;
        let cover = Kind::Cover("webp".into(), data::sha256(&new));
        submit(&web, "nes", "nes".into(), "Game.nes".into(), "why".into(), cover, Some(&new)).unwrap();
        // The waiting picture is gone (a full or failing card is the same to apply).
        fs::remove_file(top.join("data/mcp-covers/1.new.webp")).unwrap();
        assert_eq!(apply(&web, 1).unwrap_err().0, 500);
        assert_eq!(files_in(&top.join("data/mcp-covers")), 0, "no copy of the old picture is left");
        assert!(art.join("Game.png").is_file());
        assert_eq!(waiting(&web).1, 1);
        fs::remove_dir_all(top).unwrap();
    }

    fn files_in(dir: &std::path::Path) -> usize {
        fs::read_dir(dir).map_or(0, |d| d.count())
    }

    /// In "save at once" mode a change that cannot be applied is turned down, not left waiting with an Approve
    /// button, and the picture it held does not count against the cap of covers waiting.
    #[test]
    fn an_automatic_change_that_fails_is_turned_down() {
        let top = data::scratch("web-mcp-failed");
        fs::create_dir_all(top.join("games/nes")).unwrap();
        let web = scratch_web(&top);
        let new = b"RIFF\0\0\0\0WEBP new".to_vec();
        let cover = Kind::Cover("webp".into(), data::sha256(&new));
        // The game is not on the card: applying says so.
        let why = submit(&web, "nes", "nes".into(), "Gone.nes".into(), "why".into(), cover, Some(&new)).unwrap_err();
        assert_eq!(why, "Tej gry nie ma już na karcie");
        {
            let m = web.mcp.lock().unwrap();
            assert_eq!(m.log.len(), 1);
            assert!(m.log[0].state == State::Rejected);
        }
        assert_eq!(waiting(&web), (false, 0));
        assert_eq!(files_in(&top.join("data/mcp-covers")), 0, "the picture went with it");
        fs::remove_dir_all(top).unwrap();
    }

    /// Approving all goes past a change that fails, and says how many did.
    #[test]
    fn approving_all_goes_on_past_a_change_that_fails() {
        let top = data::scratch("web-mcp-all");
        fs::create_dir_all(top.join("games/nes/media/boxart")).unwrap();
        fs::write(top.join("games/nes/One.nes"), b"rom").unwrap();
        fs::write(top.join("games/nes/Two.nes"), b"rom").unwrap();
        let web = scratch_web(&top);
        web.mcp.lock().unwrap().wait = true;
        let new = b"RIFF\0\0\0\0WEBP new".to_vec();
        for file in ["One.nes", "Gone.nes", "Two.nes"] {
            let cover = Kind::Cover("webp".into(), data::sha256(&new));
            submit(&web, "nes", "nes".into(), file.into(), "why".into(), cover, Some(&new)).unwrap();
        }
        assert_eq!(waiting(&web).1, 3);
        let mut form = BTreeMap::new();
        form.insert("do".to_owned(), "apply-all".to_owned());
        let (status, said) = page_do(&web, &form).unwrap_err();
        assert_eq!((status, said.as_str()), (409, "Nie dało się zatwierdzić zmian: 1"));
        let states: Vec<bool> = web.mcp.lock().unwrap().log.iter().map(|c| c.state == State::Done).collect();
        assert_eq!(states, [true, false, true]);
        assert!(top.join("games/nes/media/boxart/One.webp").is_file() && top.join("games/nes/media/boxart/Two.webp").is_file());
        assert_eq!(waiting(&web).1, 1, "the one that failed still waits");
        fs::remove_dir_all(top).unwrap();
    }

    /// An assistant cannot make the list (and the covers it keeps) grow without bound while the owner is away.
    #[test]
    fn the_changes_waiting_for_the_owner_are_capped() {
        let top = data::scratch("web-mcp-cap");
        let web = scratch_web(&top);
        web.mcp.lock().unwrap().wait = true;
        for n in 0..MOST_WAITING {
            submit(&web, "nes", "nes".into(), "A.nes".into(), "why".into(), Kind::Match(format!("Name {n}")), None).unwrap();
        }
        let refused = submit(&web, "nes", "nes".into(), "A.nes".into(), "why".into(), Kind::Match("One more".into()), None);
        assert!(refused.is_err());
        assert_eq!(web.mcp.lock().unwrap().log.len(), MOST_WAITING);
        // Once the owner turns one down there is room again.
        reject(&mut web.mcp.lock().unwrap(), 1);
        submit(&web, "nes", "nes".into(), "A.nes".into(), "why".into(), Kind::Match("One more".into()), None).unwrap();
        fs::remove_dir_all(top).unwrap();
    }

    /// The oldest changes go over the limit; one waiting for the owner stays.
    #[test]
    fn the_list_keeps_what_it_can() {
        let top = data::scratch("web-mcp-keep");
        let mut m = Mcp::at(top.clone());
        m.log.push(change(1, Kind::Match("waits".into()), None, State::Wait));
        for id in 2..=(KEEP as u32 + 10) {
            m.log.push(change(id, Kind::Match("x".into()), Some(Undo::Match(None)), State::Done));
        }
        m.save();
        assert_eq!(m.log.len(), KEEP + 1);
        assert_eq!(m.log[0].id, 1);
        assert_eq!(m.log[1].id, 11);
        let mut read = Mcp::at(top.clone());
        read.load();
        assert_eq!((read.log.len(), read.next), (KEEP + 1, KEEP as u32 + 10));
        fs::remove_dir_all(top).unwrap();
    }

    fn request(headers: &[(&str, &str)]) -> Request {
        Request {
            method: "POST".into(),
            path: "/mcp".into(),
            query: BTreeMap::new(),
            headers: headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect(),
            rest: Vec::new(),
        }
    }

    #[test]
    fn a_page_from_elsewhere_is_refused() {
        assert!(!foreign(&request(&[("host", "sol.local")])), "an assistant sends no Origin");
        assert!(!foreign(&request(&[("host", "sol.local"), ("origin", "http://sol.local")])));
        assert!(foreign(&request(&[("host", "sol.local"), ("origin", "https://evil.example")])));
    }
}
