//! Pliki: the card (/games) and the profile's saves (/data/users/ID/saves) as trees, for the web page: a folder's list,
//! download of a file, or of folders as a .tar, rename, move, delete, a new folder. Every step of a path
//! passes safe() and is no link, so nothing leads out of the two roots. What the console writes itself
//! (media/, a game's frames and time) can be read and not changed; a game's name is what its saves and
//! pictures are kept by, so they follow it.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::net::TcpStream;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::{Answer, Request, Web, attachment, failed, favourites, q, say, send_file};
use crate::data;
use crate::games::{CONSOLES, UNSORTED, console_of, extension, is_game_of, safe, stem, track_names};

const KARTA: &str = "karta";
const ZAPISY: &str = "zapisy";

const BAD_PATH: (u16, &str) = (400, "Zła ścieżka");

fn base(web: &Web, root: &str) -> Result<PathBuf, (u16, String)> {
    match root {
        KARTA => Ok(web.games.clone()),
        ZAPISY => Ok(data::saves()),
        _ => Err((400, "Nie ma takiego miejsca".into())),
    }
}

/// A path's steps, each a name with no way out of its folder; "" is the root itself.
fn steps(path: &str) -> Result<Vec<&str>, (u16, String)> {
    if path.is_empty() {
        return Ok(Vec::new());
    }
    path.split('/').map(|s| safe(s).ok_or((BAD_PATH.0, BAD_PATH.1.to_owned()))).collect()
}

/// A step as the card reads it: exFAT takes no notice of case and drops trailing dots and spaces, so `MEDIA`,
/// `media.` and `Media ` are all the folder the console keeps, and `nes.` is the NES folder.
fn plain(step: &str) -> &str {
    step.trim_end_matches(['.', ' '])
}

/// Whether a step of a path is a name the console keeps for itself, whichever way it is written.
fn is(step: &str, reserved: &str) -> bool {
    plain(step).to_uppercase() == reserved.to_uppercase()
}

/// The console a folder of the card is, written whichever way the card reads it.
fn console(step: &str) -> Option<&'static str> {
    console_of(plain(step))
}

/// Whether two paths are one file. On the card, which takes no notice of case, `mario.nes` and `Mario.nes` are.
fn same_file(a: &Path, b: &Path) -> bool {
    match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

/// A path under its root, refused where any step is a link (the data partition can hold them).
fn resolve(root: &Path, parts: &[&str]) -> Result<PathBuf, (u16, String)> {
    let mut at = root.to_path_buf();
    for part in parts {
        at.push(part);
        if fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err((BAD_PATH.0, BAD_PATH.1.to_owned()));
        }
    }
    Ok(at)
}

/// What can be done to a file or folder, and why not.
#[derive(Debug, Default, PartialEq)]
struct Can {
    del: bool,
    ren: bool,
    mv: bool,
    why: &'static str,
}

fn locked(why: &'static str) -> Can {
    Can { why, ..Can::default() }
}

/// The extensions of a console, by its folder.
fn console_exts(dir: &str) -> Option<(&'static str, &'static [&'static str])> {
    let sys = console(dir)?;
    CONSOLES.iter().find(|(s, ..)| *s == sys).map(|&(sys, _, exts)| (sys, exts))
}

/// Whether a file in a console's folder is a track a .cue beside it names. The card does not tell `Game.bin` from
/// `GAME.BIN`, so neither does this.
fn is_track(dir: &Path, file: &str) -> bool {
    extension(file) == "bin"
        && crate::games::files(dir).iter().any(|(f, _)| extension(f) == "cue" && track_names(&dir.join(f)).iter().any(|t| t.eq_ignore_ascii_case(file)))
}

/// Whether box art in a console's media is one's own: sold covers notes what it fetched.
fn own_picture(media: &Path, picture: &str) -> bool {
    let stem = picture.rsplit_once('.').map_or(picture, |(s, _)| s);
    let row = format!("boxart\t{stem}\t");
    !fs::read_to_string(media.join("fetched.tsv")).unwrap_or_default().lines().any(|l| l.starts_with(&row))
}

/// What the rules say of a path on the card.
fn can_card(games: &Path, parts: &[&str], dir: bool) -> Can {
    let Some((&top, rest)) = parts.split_first() else { return Can::default() };
    if rest.is_empty() {
        return match () {
            () if is(top, UNSORTED) => locked("tu konsola odkłada pliki, których nie poznała"),
            () if dir && console(top).is_some() => locked("folder konsoli, konsola go zakłada"),
            () => Can { del: true, ren: true, ..Can::default() },
        };
    }
    if is(top, UNSORTED) {
        return if rest.len() == 1 && !dir { Can { del: true, ren: true, mv: true, why: "" } } else { Can { del: true, ..Can::default() } };
    }
    let Some((sys, exts)) = console_exts(top) else { return Can { del: true, ren: true, ..Can::default() } };
    if is(rest[0], "media") {
        // One's own box art can go; everything else there is the console's.
        if rest.len() == 3 && is(rest[1], "boxart") && !dir && own_picture(&games.join(top).join("media"), plain(rest[2])) {
            return Can { del: true, ..Can::default() };
        }
        return locked("okładki i dane, które konsola pisze sama");
    }
    if rest.len() == 1 {
        let path = games.join(top);
        return match () {
            () if dir => Can { del: true, why: "nazwa folderu to tytuł gry z płytami", ..Can::default() },
            () if is_track(&path, rest[0]) => locked("ścieżka płyty, idzie razem ze swoim plikiem .cue"),
            () if is_game_of(sys, exts, rest[0]) || sys == "ps1" => Can { del: true, ren: true, mv: true, why: "" },
            () => Can { del: true, ren: true, ..Can::default() },
        };
    }
    locked("część gry z płytami; usuwa się cały jej folder")
}

/// What the rules say of a path among the saves: <console>/<game>/<file>.
fn can_saves(parts: &[&str], dir: bool) -> Can {
    match (parts, dir) {
        ([sys, name, ..], _) if data::shared_save(sys, name) => {
            locked(if sys.eq_ignore_ascii_case("psp") { "wspólne dane gier PSP" } else { "wspólna karta pamięci GameCube" })
        }
        ([_], true) => locked("folder konsoli, konsola go zakłada"),
        ([_, _], true) => Can { del: true, ..Can::default() },
        ([_, _, f], false) if *f == "time" => locked("czas gry, pisze go konsola"),
        ([_, _, f], false) if f.ends_with(".ppm") => locked("kadr, idzie razem ze swoim zapisem"),
        ([_, _, _], false) => Can { del: true, ..Can::default() },
        _ => locked("tego konsola nie zapisała"),
    }
}

fn can(web: &Web, root: &str, parts: &[&str], dir: bool) -> Can {
    if root == KARTA { can_card(&web.games, parts, dir) } else { can_saves(parts, dir) }
}

/// Files under a folder, and their bytes.
fn tally(dir: &Path) -> (u64, u64) {
    fs::read_dir(dir).into_iter().flatten().flatten().fold((0, 0), |(n, size), e| match e.metadata() {
        Ok(m) if m.is_dir() => {
            let (more, bytes) = tally(&e.path());
            (n + more, size + bytes)
        }
        Ok(m) => (n + 1, size + m.len()),
        Err(_) => (n, size),
    })
}

fn time_of(meta: &fs::Metadata) -> u64 {
    meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs())
}

/// A folder's list: {"items":[{name, dir, size, count, time, del, ren, move, why}, ...]}.
pub(super) fn list(web: &Web, req: &Request) -> Answer {
    let root = req.query.get("root").map_or("", String::as_str);
    let path = req.query.get("path").map_or("", String::as_str);
    let parts = steps(path)?;
    let dir = resolve(&base(web, root)?, &parts)?;
    let entries = fs::read_dir(&dir).map_err(|_| (404, "Nie ma takiego folderu".to_owned()))?;
    let mut items: Vec<String> = Vec::new();
    for e in entries.flatten() {
        let Ok(name) = e.file_name().into_string() else { continue };
        let Ok(meta) = fs::symlink_metadata(e.path()) else { continue };
        if safe(&name).is_none() || meta.file_type().is_symlink() {
            continue;
        }
        let is_dir = meta.is_dir();
        let (count, size) = if is_dir { tally(&e.path()) } else { (1, meta.len()) };
        let mut at = parts.clone();
        at.push(&name);
        let c = can(web, root, &at, is_dir);
        items.push(format!(
            "{{\"name\":{},\"dir\":{is_dir},\"size\":{size},\"count\":{count},\"time\":{},\"del\":{},\"ren\":{},\"move\":{},\"why\":{}}}",
            q(&name),
            time_of(&meta),
            c.del,
            c.ren,
            c.mv,
            q(c.why)
        ));
    }
    let (free, total) = super::space(&dir);
    Ok(format!("{{\"free\":{free},\"total\":{total},\"items\":[{}]}}", items.join(",")))
}

/// The paths of a download, one a line. A form's browser writes the line ends as CRLF, which `safe()` would refuse.
fn path_lines(paths: &str) -> Vec<&str> {
    paths.split('\n').map(|p| p.trim_end_matches('\r')).filter(|p| !p.is_empty()).collect()
}

/// To the computer: one file as it is, a folder or several as a .tar.
pub(super) fn get(web: &Web, req: &Request, stream: &mut TcpStream) -> io::Result<()> {
    let root = req.query.get("root").map_or("", String::as_str);
    let paths = req.query.get("paths").map_or("", String::as_str);
    let found: Result<Vec<(PathBuf, String)>, _> = path_lines(paths)
        .into_iter()
        .map(|p| {
            let parts = steps(p)?;
            let at = resolve(&base(web, root)?, &parts)?;
            let name = parts.last().ok_or((BAD_PATH.0, BAD_PATH.1.to_owned()))?.to_string();
            Ok::<_, (u16, String)>((at, name))
        })
        .collect();
    let found = match found {
        Ok(found) if !found.is_empty() => found,
        Ok(_) => return failed(stream, 400, BAD_PATH.1),
        Err((status, why)) => return failed(stream, status, &why),
    };
    if found.iter().any(|(p, _)| !p.exists()) {
        return failed(stream, 404, "Nie ma takiego pliku");
    }
    if let [(path, name)] = &found[..]
        && path.is_file()
    {
        return send_file(stream, path, name);
    }
    let name = if let [(_, one)] = &found[..] { format!("{one}.tar") } else { "sol-pliki.tar".to_owned() };
    let head =
        format!("HTTP/1.1 200 OK\r\nContent-Type: application/x-tar\r\n{}Cache-Control: no-store\r\nConnection: close\r\n\r\n", attachment(&name));
    stream.write_all(head.as_bytes())?;
    let mut tar = tar::Builder::new(BufWriter::new(stream));
    tar.follow_symlinks(false);
    for (path, name) in &found {
        if path.is_dir() { tar.append_dir_all(name, path)? } else { tar.append_path_with_name(path, name)? }
    }
    tar.into_inner()?.flush()
}

/// The path a form names under its root: its steps and where it is; whether it is a folder.
fn named<'a>(web: &Web, form: &'a BTreeMap<String, String>) -> Result<(&'a str, Vec<&'a str>, PathBuf, bool), (u16, String)> {
    let root = form.get("root").map_or("", String::as_str);
    let parts = steps(form.get("path").map_or("", String::as_str))?;
    let at = resolve(&base(web, root)?, &parts)?;
    let meta = fs::symlink_metadata(&at).map_err(|_| (404, "Nie ma takiego pliku".to_owned()))?;
    Ok((root, parts, at, meta.is_dir()))
}

/// A line of a list under /data (console, name) carried to a game's new console and name.
fn carry_line(list: &Path, from: (&str, &str), to: (&str, &str)) {
    let Ok(text) = fs::read_to_string(list) else { return };
    let prefix = format!("{}\t{}", from.0, from.1);
    let kept: String = text
        .lines()
        .map(|l| match l.strip_prefix(&prefix) {
            Some(rest) if rest.is_empty() || rest.starts_with('\t') => format!("{}\t{}{rest}\n", to.0, to.1),
            _ => format!("{l}\n"),
        })
        .collect();
    if kept != text {
        let _ = data::replace(list, kept.as_bytes());
    }
}

/// A game's console, its console's folder and its file's name without the extension.
type Where<'a> = (&'a str, &'a str, &'a str);

const SAVES_THERE: &str = "Zapisy gry o tej nazwie już są na konsoli. Usuń je w Plikach, w Zapisach, albo wybierz inną nazwę";

/// Whether a game's saves cannot follow it to its new name, as saves are already kept under that name (they outlive
/// a deleted game): they stay behind, and the game would take the others'. Each is a console and a name.
fn saves_clash(saves: &Path, from: (&str, &str), to: (&str, &str)) -> bool {
    let (was, now) = (saves.join(from.0).join(from.1), saves.join(to.0).join(to.1));
    was != now && was.is_dir() && now.exists()
}

/// The directory of every profile on the console (data::user_dir()'s kind), the current one among them.
fn profile_dirs() -> Vec<PathBuf> {
    profiles_in(&data::root().join("users"))
}

fn profiles_in(users: &Path) -> Vec<PathBuf> {
    let people = fs::read_dir(users).into_iter().flatten().flatten();
    let mut dirs: Vec<PathBuf> = people
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| e.file_name().to_str().is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
        .map(|e| e.path())
        .collect();
    dirs.sort();
    dirs
}

/// What is kept by a game's file name follows it: the saves of every profile, its pictures, and the lists it is in.
/// The profiles are given by their directories, `me` the one the panel works on, whose favourites the frontend
/// holds and is told of; the others' favourites are carried here, as the frontend reads them when it switches.
fn carry_files(games: &Path, data_root: &Path, profiles: &[PathBuf], me: &Path, from: Where, to: Where) {
    let (from_sys, from_dir, from_stem) = from;
    let (to_sys, to_dir, to_stem) = to;
    for profile in profiles {
        let saves = profile.join("saves");
        let was = saves.join(from_sys).join(from_stem);
        let now = saves.join(to_sys).join(to_stem);
        if !data::shared_save(from_sys, from_stem) && !data::shared_save(to_sys, to_stem) && was.is_dir() && !now.exists() {
            let _ = fs::create_dir_all(saves.join(to_sys)).and_then(|_| fs::rename(&was, &now));
        }
        if profile != me {
            carry_line(&profile.join("favourites"), (from_sys, from_stem), (to_sys, to_stem));
        }
    }
    let from_media = games.join(from_dir).join("media");
    let to_media = games.join(to_dir).join("media");
    for kind in crate::covers::KINDS.iter().map(|(k, _)| *k) {
        for ext in ["png", "webp"] {
            let (src, dst) = (from_media.join(kind).join(format!("{from_stem}.{ext}")), to_media.join(kind).join(format!("{to_stem}.{ext}")));
            if !src.is_file() {
                continue;
            }
            let fetched = !own_picture(&from_media, &format!("{from_stem}.{ext}"));
            // Another console's folder has its own pack and art: what was fetched does not go with the game.
            if fetched && from_dir != to_dir {
                let _ = fs::remove_file(&src);
            } else {
                let _ = fs::create_dir_all(to_media.join(kind)).and_then(|_| fs::rename(&src, &dst));
            }
        }
    }
    if from_dir == to_dir {
        let path = from_media.join("fetched.tsv");
        if let Ok(text) = fs::read_to_string(&path) {
            let moved: String = text.lines().map(|l| {
                let mut f = l.splitn(3, '\t');
                match (f.next(), f.next(), f.next()) {
                    (Some(kind), Some(file), Some(rest)) if file == from_stem => format!("{kind}\t{to_stem}\t{rest}\n"),
                    _ => format!("{l}\n"),
                }
            }).collect();
            if moved != text {
                let _ = data::replace(&path, moved.as_bytes());
            }
        }
    }
    carry_line(&data_root.join("hidden"), (from_sys, from_stem), (to_sys, to_stem));
    carry_line(&data_root.join("matches"), (from_sys, from_stem), (to_sys, to_stem));
    carry_line(&data_root.join("edits"), (from_sys, from_stem), (to_sys, to_stem));
}

/// A game's file moved or renamed: what is kept by its name follows, its table is written again, and the
/// frontend reads the card. The current profile's favourites are the frontend's own, so it is told the old is off and
/// the new on.
fn carry(web: &Web, from: Where, to: Where) {
    let fav = favourites().iter().any(|(s, n)| s == from.0 && n == from.2);
    {
        let _held = web.lists.lock().unwrap();
        carry_files(&web.games, &data::root(), &profile_dirs(), &data::user_dir(), from, to);
    }
    // The frontend takes a file's name and cuts its extension.
    let (off, on) = (format!("fav off {} {}.x", from.0, from.2), format!("fav on {} {}.x", to.0, to.2));
    let lists = web.lists.clone();
    std::thread::spawn(move || {
        if fav {
            say(&off);
        }
        {
            let _held = lists.lock().unwrap();
            let _ = super::run_sold(&["games"]);
        }
        say("hidden");
        if fav {
            say(&on);
        }
    });
}

/// A new name. A game keeps its extension, by which the console knows it.
pub(super) fn rename(web: &Web, form: &BTreeMap<String, String>) -> Answer {
    let (root, parts, at, dir) = named(web, form)?;
    let c = can(web, root, &parts, dir);
    if !c.ren {
        return Err((403, if c.why.is_empty() { "Tego nie można przemianować".to_owned() } else { c.why.to_owned() }));
    }
    let name = form.get("name").and_then(|n| safe(n.trim())).ok_or((400, "Tej nazwy karta nie przyjmie".to_owned()))?;
    let target = at.with_file_name(name);
    // Only a name that is already taken by another file; the same file under another case is a new spelling.
    if target.exists() && !same_file(&at, &target) {
        return Err((409, "Taka nazwa już tu jest".into()));
    }
    let exts = parts.first().and_then(|d| console_exts(d));
    let game = parts.len() == 2 && exts.is_some();
    if game && !dir {
        let (old, new) = (parts[1], name);
        let keep = |n: &str| if n.to_lowercase().ends_with(".p8.png") { "p8.png".to_owned() } else { extension(n) };
        if keep(old) != keep(new) {
            return Err((400, format!("Po rozszerzeniu konsola poznaje grę, więc zostaje: .{}", keep(old))));
        }
        if let Some((sys, _)) = exts {
            if matches!(sys, "psp" | "ps2" | "xbox" | "gamecube" | "dc") {
                super::check_destination(sys, new)?;
            }
            if saves_clash(&data::saves(), (sys, stem(old)), (sys, stem(new))) {
                return Err((409, SAVES_THERE.into()));
            }
        }
    }
    fs::rename(&at, &target).map_err(|e| (500, e.to_string()))?;
    if let (true, Some((sys, _))) = (game && !dir, exts) {
        carry(web, (sys, parts[0], stem(parts[1])), (sys, parts[0], stem(name)));
    } else if parts.first().is_some_and(|d| is(d, UNSORTED)) {
        say("hidden");
    }
    Ok("{}".into())
}

/// To a console's folder, or a file from unsorted/ there. A game goes only where its console's extensions are
/// read; a game does not go to unsorted/.
pub(super) fn shift(web: &Web, form: &BTreeMap<String, String>) -> Answer {
    let (root, parts, at, dir) = named(web, form)?;
    let c = can(web, root, &parts, dir);
    if !c.mv {
        return Err((403, if c.why.is_empty() { "Ten plik zostaje na swoim miejscu".to_owned() } else { c.why.to_owned() }));
    }
    let to = form.get("to").and_then(|t| safe(t)).ok_or((400, "Nie ma takiego folderu".to_owned()))?;
    let name = *parts.last().ok_or((BAD_PATH.0, BAD_PATH.1.to_owned()))?;
    if is(to, UNSORTED) {
        return Err((400, "Gra zostaje w folderze konsoli; do unsorted/ trafiają tylko pliki, których konsola nie poznała".into()));
    }
    let (sys, exts) = console_exts(to).ok_or((400, "Nie ma takiej konsoli".to_owned()))?;
    if is(parts[0], UNSORTED) {
        let mut moved = BTreeMap::new();
        moved.insert("file".to_owned(), name.to_owned());
        moved.insert("sys".to_owned(), sys.to_owned());
        return super::moved(web, &moved);
    }
    if matches!(sys, "psp" | "ps2" | "xbox" | "gamecube" | "dc") {
        super::check_destination(sys, name)?;
    }
    if !(is_game_of(sys, exts, name) || (sys == "ps1" && extension(name) == "bin")) {
        return Err((400, format!("Ta konsola nie czyta plików .{}", extension(name))));
    }
    let target = web.games.join(to).join(name);
    if target.exists() {
        return Err((409, "Taka nazwa już tu jest".into()));
    }
    let (from_sys, _) = console_exts(parts[0]).ok_or((BAD_PATH.0, BAD_PATH.1.to_owned()))?;
    if saves_clash(&data::saves(), (from_sys, stem(name)), (sys, stem(name))) {
        return Err((409, SAVES_THERE.into()));
    }
    let cue = if extension(name) == "cue" { track_names(&at) } else { Vec::new() };
    fs::create_dir_all(web.games.join(to)).and_then(|_| fs::rename(&at, &target)).map_err(|e| (500, e.to_string()))?;
    for track in cue {
        let _ = fs::rename(web.games.join(parts[0]).join(&track), web.games.join(to).join(&track));
    }
    carry(web, (from_sys, parts[0], stem(name)), (sys, to, stem(name)));
    Ok("{}".into())
}

/// Off the card or the console. A game's saves stay; a save in the cloud goes with the next sync.
pub(super) fn delete(web: &Web, form: &BTreeMap<String, String>) -> Answer {
    let (root, parts, at, dir) = named(web, form)?;
    let c = can(web, root, &parts, dir);
    if !c.del {
        return Err((403, if c.why.is_empty() { "Tego nie można usunąć".to_owned() } else { c.why.to_owned() }));
    }
    if root == ZAPISY {
        return match &parts[..] {
            [_, _] => super::saves::remove(&at, "all").map(|()| "{}".to_owned()),
            [_, _, slot] => super::saves::remove(at.parent().unwrap(), slot).map(|()| "{}".to_owned()),
            _ => Err((BAD_PATH.0, BAD_PATH.1.to_owned())),
        };
    }
    if !dir && parts.len() == 2 && console(parts[0]).is_some() {
        let mut game = BTreeMap::new();
        game.insert("dir".to_owned(), plain(parts[0]).to_owned());
        game.insert("file".to_owned(), parts[1].to_owned());
        return super::delete(web, &game);
    }
    if dir { fs::remove_dir_all(&at) } else { fs::remove_file(&at) }.map_err(|e| (500, format!("Nie usunięto: {e}")))?;
    if parts.len() == 2 && console(parts[0]).is_some() {
        web.note("removed", console(parts[0]).unwrap_or(""), parts[1], "");
        say(&format!("removed {} {}", console(parts[0]).unwrap_or(UNSORTED), parts[1]));
    }
    Ok("{}".into())
}

/// A new folder on the card, anywhere but in what the console writes.
pub(super) fn mkdir(web: &Web, form: &BTreeMap<String, String>) -> Answer {
    if form.get("root").map(String::as_str) != Some(KARTA) {
        return Err((403, "Zapisy układa konsola".into()));
    }
    let parts = steps(form.get("path").map_or("", String::as_str))?;
    if parts.iter().any(|p| is(p, "media")) {
        return Err((403, "okładki i dane, które konsola pisze sama".into()));
    }
    let name = form.get("name").and_then(|n| safe(n.trim())).ok_or((400, "Tej nazwy karta nie przyjmie".to_owned()))?;
    let at = resolve(&web.games, &parts)?.join(name);
    if at.exists() {
        return Err((409, "Taka nazwa już tu jest".into()));
    }
    fs::create_dir(&at).map_err(|e| (500, e.to_string()))?;
    Ok("{}".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside_their_roots() {
        assert_eq!(steps("").unwrap(), Vec::<&str>::new());
        assert_eq!(steps("snes/Mario (USA).sfc").unwrap(), ["snes", "Mario (USA).sfc"]);
        for bad in ["..", "snes/../..", "/etc/passwd", "a//b", "snes/.hidden", "a\\b"] {
            assert!(steps(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_paths_of_a_download_are_lines_in_any_line_ending() {
        assert_eq!(path_lines("nes/A.nes\nnes/B.nes"), ["nes/A.nes", "nes/B.nes"]);
        // What a browser's form sends for the same two lines.
        assert_eq!(path_lines("nes/A.nes\r\nnes/B.nes\r\n"), ["nes/A.nes", "nes/B.nes"]);
        assert!(path_lines("\r\n\n").is_empty());
        for line in path_lines("nes/A.nes\r\nnes/B.nes") {
            assert!(steps(line).is_ok(), "{line:?}");
        }
        assert!(steps("nes/A.nes\r").is_err(), "a stray CR is no part of a name");
    }

    /// A cue names its track as it likes: in other letters than the file has, or with the folder it was made in. The
    /// card does not tell the letters apart, so it is the disc's track and goes with it, not a game of its own.
    #[test]
    fn a_track_a_cue_names_in_other_letters_goes_with_its_cue() {
        let games = data::scratch("web-files-cue-case");
        fs::create_dir_all(games.join("psx")).unwrap();
        for f in ["Game.bin", "Windows.bin", "Unix.bin", "Alone.bin"] {
            fs::write(games.join("psx").join(f), b"x").unwrap();
        }
        fs::write(games.join("psx/Game.cue"), "FILE \"GAME.BIN\" BINARY\n").unwrap();
        fs::write(games.join("psx/Windows.cue"), "FILE \"C:\\dumps\\WINDOWS.bin\" BINARY\n").unwrap();
        fs::write(games.join("psx/Unix.cue"), "FILE \"../psx/unix.BIN\" BINARY\n").unwrap();
        let dir = games.join("psx");
        assert_eq!(track_names(&dir.join("Windows.cue")), ["WINDOWS.bin"]);
        assert_eq!(track_names(&dir.join("Unix.cue")), ["unix.BIN"]);
        for track in ["Game.bin", "Windows.bin", "Unix.bin"] {
            assert!(is_track(&dir, track), "{track}");
            assert!(!can_card(&games, &["psx", track], false).del, "{track}: goes with its .cue");
        }
        assert!(!is_track(&dir, "Alone.bin") && can_card(&games, &["psx", "Alone.bin"], false).del);
        fs::remove_dir_all(games).unwrap();
    }

    #[test]
    fn a_link_is_not_followed() {
        let root = data::scratch("web-files-link");
        std::os::unix::fs::symlink("/etc", root.join("out")).unwrap();
        assert!(resolve(&root, &["out", "passwd"]).is_err());
        fs::create_dir(root.join("in")).unwrap();
        assert!(resolve(&root, &["in", "file"]).is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn what_the_console_writes_is_read_only() {
        let games = data::scratch("web-files-rules");
        fs::create_dir_all(games.join("nes/media/boxart")).unwrap();
        fs::create_dir_all(games.join("psx/Tekken")).unwrap();
        fs::write(games.join("nes/media/fetched.tsv"), "kind\tfile\tgame\tsize\tsha256\nboxart\tFetched\tgame\t1\tab\n").unwrap();
        fs::write(games.join("psx/Crash.cue"), "FILE \"Crash.bin\" BINARY\n").unwrap();
        fs::write(games.join("psx/Crash.bin"), b"").unwrap();
        let card = |parts: &[&str], dir| can_card(&games, parts, dir);
        assert!(!card(&["nes"], true).del, "a console's folder");
        assert!(!card(&["unsorted"], true).ren);
        assert_eq!(card(&["snes", "A.sfc"], false), Can { del: true, ren: true, mv: true, why: "" });
        assert_eq!(card(&["unsorted", "x.bin"], false), Can { del: true, ren: true, mv: true, why: "" });
        assert!(!card(&["nes", "media"], true).del);
        assert!(!card(&["nes", "media", "games.tsv"], false).del);
        assert!(!card(&["nes", "media", "boxart", "Fetched.png"], false).del, "the console's");
        assert!(card(&["nes", "media", "boxart", "Mine.png"], false).del, "one's own");
        assert!(card(&["psx", "Tekken"], true).del && !card(&["psx", "Tekken"], true).ren);
        assert!(!card(&["psx", "Tekken", "disc.cue"], false).del);
        assert!(!card(&["psx", "Crash.bin"], false).del, "a named track goes with its .cue");
        assert!(card(&["psx", "Crash.cue"], false).mv);
        assert!(can_saves(&["snes", "Mario", "sram"], false).del);
        assert!(!can_saves(&["snes", "Mario", "qr.ppm"], false).del);
        assert!(!can_saves(&["snes", "Mario", "time"], false).del);
        assert!(can_saves(&["snes", "Mario"], true).del);
        assert!(!can_saves(&["psp", "memory-stick"], true).del);
        assert!(!can_saves(&["psp", "memory-stick", "sram"], false).del);
        assert!(!can_saves(&["psp", "console-key"], false).del);
        assert!(!can_saves(&["snes"], true).del);
        assert!(!can_saves(&["gamecube", "card-a.raw"], false).del);
        assert!(can_saves(&["gamecube", "Game", "state-1"], false).del);
        fs::remove_dir_all(games).unwrap();
    }

    /// The card is exFAT: it reads `MEDIA`, `media.` and `Media ` as the folder the console keeps, so the rules must.
    #[test]
    fn a_reserved_name_is_read_as_the_card_reads_it() {
        let games = data::scratch("web-files-reserved");
        fs::create_dir_all(games.join("nes/media/boxart")).unwrap();
        fs::write(games.join("nes/media/fetched.tsv"), "boxart\tFetched\tgame\t1\tab\n").unwrap();
        let card = |parts: &[&str], dir| can_card(&games, parts, dir);
        for media in ["MEDIA", "Media", "media.", "media ", "Media. ."] {
            assert!(!card(&["nes", media], true).del, "{media:?}");
            assert!(!card(&["nes", media], true).ren, "{media:?}");
            assert!(!card(&["nes", media, "games.tsv"], false).del, "{media:?}");
            assert!(!card(&["nes", media, "BoxArt", "Fetched.png"], false).del, "{media:?}: the console's picture");
            assert!(card(&["nes", media, "BOXART", "Mine.png"], false).del, "{media:?}: one's own");
        }
        assert!(!card(&["nes", "media", "boxart", "Fetched.png."], false).del, "a trailing dot is the same picture");
        assert!(card(&["nes", "media", "boxart", "Mine.png."], false).del);
        for unsorted in ["unsorted", "UNSORTED", "Unsorted.", "unsorted "] {
            assert!(!card(&[unsorted], true).del && !card(&[unsorted], true).ren, "{unsorted:?}");
            assert_eq!(card(&[unsorted, "x.bin"], false), Can { del: true, ren: true, mv: true, why: "" }, "{unsorted:?}");
            assert!(!card(&[unsorted, "folder"], true).mv, "{unsorted:?}");
        }
        for nes in ["nes", "NES", "nes.", "Nes "] {
            assert!(!card(&[nes], true).del, "{nes:?}: a console's folder");
            assert_eq!(card(&[nes, "A.nes"], false), Can { del: true, ren: true, mv: true, why: "" }, "{nes:?}");
        }
        // A name that only looks like one stays what it is.
        assert!(card(&["nes", "medias"], true).del && card(&["nes", ".media"], true).del);
        assert!(card(&["other"], true).del, "a folder that is no console's");
        let web = Web::new("1234".into(), games.clone());
        for path in ["nes/MEDIA", "nes/media.", "nes/Media/boxart", "UNSORTED/media"] {
            let mut form = BTreeMap::new();
            for (k, v) in [("root", KARTA), ("path", path), ("name", "new")] {
                form.insert(k.to_owned(), v.to_owned());
            }
            let denied = mkdir(&web, &form).unwrap_err();
            assert_eq!(denied.0, 403, "{path:?}");
        }
        fs::remove_dir_all(games).unwrap();
    }

    /// The card takes no notice of case, so a game renamed from `mario.nes` to `Mario.nes` finds its target there:
    /// the file itself. Another file by that name is still a clash. (Here a hard link stands in for the card's
    /// lookup, which finds one file under both names.)
    #[test]
    fn a_name_in_another_case_is_the_same_file_and_may_be_taken() {
        let top = data::scratch("web-files-case");
        fs::create_dir_all(top.join("docs")).unwrap();
        fs::write(top.join("docs/readme.txt"), b"a").unwrap();
        fs::write(top.join("docs/other.txt"), b"b").unwrap();
        fs::hard_link(top.join("docs/readme.txt"), top.join("docs/Readme.txt")).unwrap();
        assert!(same_file(&top.join("docs/readme.txt"), &top.join("docs/Readme.txt")));
        assert!(!same_file(&top.join("docs/readme.txt"), &top.join("docs/other.txt")));
        assert!(!same_file(&top.join("docs/readme.txt"), &top.join("docs/none.txt")));
        let web = Web::new("1234".into(), top.clone());
        let ask = |path: &str, name: &str| {
            let form: BTreeMap<String, String> = [("root", KARTA), ("path", path), ("name", name)].map(|(k, v)| (k.to_owned(), v.to_owned())).into();
            rename(&web, &form)
        };
        assert!(ask("docs/readme.txt", "Readme.txt").is_ok());
        assert_eq!(ask("docs/readme.txt", "other.txt").unwrap_err().0, 409);
        fs::remove_dir_all(top).unwrap();
    }

    /// Saves outlive a deleted game; a game renamed to that name could not take its own along, and said nothing.
    #[test]
    fn a_game_is_not_renamed_onto_saves_that_are_already_there() {
        let saves = data::scratch("web-files-clash");
        fs::create_dir_all(saves.join("nes/Old")).unwrap();
        assert!(!saves_clash(&saves, ("nes", "Old"), ("nes", "New")), "nothing is in the way");
        fs::create_dir_all(saves.join("nes/New")).unwrap();
        assert!(saves_clash(&saves, ("nes", "Old"), ("nes", "New")));
        assert!(!saves_clash(&saves, ("nes", "Nope"), ("nes", "New")), "a game with no saves loses none");
        assert!(!saves_clash(&saves, ("nes", "Old"), ("nes", "Old")), "the same folder is not in the way of itself");
        assert!(!saves_clash(&saves, ("nes", "Old"), ("snes", "Old")), "no saves under the other console");
        fs::create_dir_all(saves.join("snes/Old")).unwrap();
        assert!(saves_clash(&saves, ("nes", "Old"), ("snes", "Old")), "moved to a console that has saves by that name");
        fs::remove_dir_all(saves).unwrap();
    }

    /// The profiles are the numbered folders under users/, and nothing else that lies there.
    #[test]
    fn the_profiles_are_the_numbered_folders() {
        let users = data::scratch("web-files-profiles");
        for dir in ["1", "2", "10", "x", "1a", "+3", ".4"] {
            fs::create_dir_all(users.join(dir)).unwrap();
        }
        fs::write(users.join("5"), b"a file").unwrap();
        let names: Vec<String> = profiles_in(&users).iter().map(|p| p.file_name().unwrap().to_str().unwrap().to_owned()).collect();
        assert_eq!(names, ["1", "10", "2"]);
        assert!(profiles_in(&users.join("missing")).is_empty());
        fs::remove_dir_all(users).unwrap();
    }

    #[test]
    fn a_list_line_follows_its_game() {
        let dir = data::scratch("web-files-carry");
        let list = dir.join("hidden");
        fs::write(&list, "nes\tOld\nnes\tOld two\nsnes\tOld\n").unwrap();
        carry_line(&list, ("nes", "Old"), ("gb", "New"));
        assert_eq!(fs::read_to_string(&list).unwrap(), "gb\tNew\nnes\tOld two\nsnes\tOld\n");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn renaming_a_reserved_iso_leaves_the_psp_memory_stick_in_place() {
        let top = data::scratch("web-psp-rename");
        let profile = top.join("users/1");
        let stick = profile.join("saves/psp/memory-stick");
        fs::create_dir_all(&stick).unwrap();
        carry_files(&top, &top, std::slice::from_ref(&profile), &profile, ("psp", "psp", "memory-stick"), ("psp", "psp", "Game"));
        assert!(stick.is_dir());
        fs::remove_dir_all(top).unwrap();
    }

    /// A game renamed takes its saves, its picture and its fetched row along; moved to another console, what
    /// was fetched for it stays behind and one's own picture goes with it.
    #[test]
    fn a_game_renamed_keeps_what_is_kept_by_its_name() {
        let top = data::scratch("web-files-rename");
        let (games, root) = (top.join("games"), top.join("data"));
        let (mine, other) = (root.join("users/1"), root.join("users/2"));
        let profiles = [mine.clone(), other.clone()];
        fs::create_dir_all(games.join("nes/media/boxart")).unwrap();
        fs::create_dir_all(mine.join("saves/nes/Old")).unwrap();
        fs::create_dir_all(other.join("saves/nes/Old")).unwrap();
        fs::write(mine.join("favourites"), "nes\tOld\n").unwrap();
        fs::write(other.join("favourites"), "snes\tOld\nnes\tOld\n").unwrap();
        fs::write(games.join("nes/media/boxart/Old.png"), b"p").unwrap();
        fs::write(games.join("nes/media/fetched.tsv"), "boxart\tOld\tGame\t1\tab\n").unwrap();
        fs::write(root.join("hidden"), "nes\tOld\n").unwrap();
        fs::write(root.join("matches"), "nes\tOld\tGame (USA)\n").unwrap();
        fs::write(root.join("edits"), "nes\tOld\ttitle\tMine\nnes\tOld\tyear\t1999\n").unwrap();
        carry_files(&games, &root, &profiles, &mine, ("nes", "nes", "Old"), ("nes", "nes", "New"));
        for profile in &profiles {
            assert!(profile.join("saves/nes/New").is_dir() && !profile.join("saves/nes/Old").exists(), "{profile:?}");
        }
        // The current profile's favourites are the frontend's to move, the others' are carried.
        assert_eq!(fs::read_to_string(mine.join("favourites")).unwrap(), "nes\tOld\n");
        assert_eq!(fs::read_to_string(other.join("favourites")).unwrap(), "snes\tOld\nnes\tNew\n");
        assert!(games.join("nes/media/boxart/New.png").is_file() && !games.join("nes/media/boxart/Old.png").exists());
        assert_eq!(fs::read_to_string(games.join("nes/media/fetched.tsv")).unwrap(), "boxart\tNew\tGame\t1\tab\n");
        assert_eq!(fs::read_to_string(root.join("hidden")).unwrap(), "nes\tNew\n");
        assert_eq!(fs::read_to_string(root.join("matches")).unwrap(), "nes\tNew\tGame (USA)\n");
        assert_eq!(fs::read_to_string(root.join("edits")).unwrap(), "nes\tNew\ttitle\tMine\nnes\tNew\tyear\t1999\n");
        // To another console: the fetched picture stays behind, its saves go along.
        carry_files(&games, &root, &profiles, &mine, ("nes", "nes", "New"), ("gb", "gb", "New"));
        assert!(mine.join("saves/gb/New").is_dir() && !mine.join("saves/nes/New").exists());
        assert!(!games.join("nes/media/boxart/New.png").exists() && !games.join("gb/media/boxart/New.png").exists());
        // One's own picture goes with it.
        fs::create_dir_all(games.join("gb/media/boxart")).unwrap();
        fs::write(games.join("gb/media/boxart/New.webp"), b"mine").unwrap();
        carry_files(&games, &root, &profiles, &mine, ("gb", "gb", "New"), ("gbc", "gbc", "New"));
        assert_eq!(fs::read(games.join("gbc/media/boxart/New.webp")).unwrap(), b"mine");
        fs::remove_dir_all(top).unwrap();
    }
}
