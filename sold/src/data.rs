//! The console's data partition (docs/sold.md): where things are in it, and
//! writing them so that a power cut leaves the old file or the new one, never
//! half of either.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use ring::digest;

/// /data, or SOL_DATA for tests on a PC.
pub fn root() -> PathBuf {
    std::env::var_os("SOL_DATA").map_or_else(|| PathBuf::from("/data"), PathBuf::from)
}

/// The profile this run works on (docs/ui.md): the console's current one (/data/user, which the
/// frontend writes when it switches), or SOL_USER in its place, else the first. Looked up once: a run that
/// began for one person goes on for that person if the console is switched to another meanwhile.
pub fn user() -> u32 {
    static USER: OnceLock<u32> = OnceLock::new();
    *USER.get_or_init(|| user_in(&root(), std::env::var("SOL_USER").ok().as_deref()))
}

fn user_in(root: &Path, given: Option<&str>) -> u32 {
    let id = |text: &str| text.trim().parse::<u32>().ok().filter(|&id| id > 0);
    given.and_then(id).or_else(|| fs::read_to_string(root.join("user")).ok().as_deref().and_then(id)).unwrap_or(1)
}

/// What is one person's on the console: the profile's saves, favourites, journal, RetroAchievements
/// account and cloud state. The rest of /data is the console's.
pub fn user_dir() -> PathBuf {
    root().join("users").join(user().to_string())
}

/// The profile's saves, as the game host lays them out: console/game/file below it (docs/sold.md).
pub fn saves() -> PathBuf {
    user_dir().join("saves")
}

/// Replaces the file with these bytes: a new sibling is written and synced,
/// renamed over it, and the directory synced. Its directories are made first.
pub fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_mode(path, bytes, 0o644)
}

/// replace, with the file's permissions (0o600 for one that holds a token).
pub fn replace_mode(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    path.file_name().ok_or_else(|| io::Error::other("the path has no file name"))?;
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let (temporary, mut file) = temporary(dir, mode)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// An exclusively created temporary in an existing directory. The caller owns its path and
/// must rename or remove it. Its short name also fits beside a maximum-length game filename.
pub fn temporary(dir: &Path, mode: u32) -> io::Result<(PathBuf, fs::File)> {
    // A dot first: the cloud and backups skip such files. Each writer owns its temporary;
    // a thread or a previous process with the same PID must never block or share it.
    static NEXT: AtomicU64 = AtomicU64::new(0);
    loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let temporary = dir.join(format!(".sol-{}-{n}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).mode(mode).open(&temporary) {
            Ok(file) => return Ok((temporary, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

/// Removes the temporaries `temporary` made that a process which has since ended left in this
/// directory (not below it): regular files named `.sol-<pid>-<n>.tmp` whose pid is not running.
/// Nothing hides them from a listing's dot filter and nothing else would ever delete them, yet
/// an interrupted upload leaves up to a whole disc image. Our own pid is never touched.
/// Returns how many it removed; errors are ignored.
pub fn sweep(dir: &Path) -> usize {
    let Ok(entries) = fs::read_dir(dir) else { return 0 };
    let me = std::process::id();
    let mut removed = 0;
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(temporary_pid) else { continue };
        if pid == me || Path::new("/proc").join(pid.to_string()).exists() {
            continue;
        }
        if entry.file_type().is_ok_and(|t| t.is_file()) && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// The pid in a name `temporary` makes: `.sol-<pid>-<n>.tmp`, both numbers plain decimal.
fn temporary_pid(name: &str) -> Option<u32> {
    let (pid, n) = name.strip_prefix(".sol-")?.strip_suffix(".tmp")?.split_once('-')?;
    let decimal = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if !decimal(pid) || !decimal(n) {
        return None;
    }
    pid.parse().ok()
}

/// Renames within the data partition, then syncs the directory.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)?;
    fs::File::open(to.parent().unwrap_or(Path::new(".")))?.sync_all()
}

/// A key=value file (/data/settings, /data/cloud/config): # starts a comment.
/// A file that is not there has no keys.
pub fn read_keys(path: &Path) -> io::Result<BTreeMap<String, String>> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(e),
    };
    Ok(parse_keys(&text))
}

fn parse_keys(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .filter(|(k, _)| !k.is_empty())
        .collect()
}

/// A setting from /data/settings, or None for its default.
pub fn setting(key: &str) -> Option<String> {
    read_keys(&root().join("settings")).ok()?.remove(key)
}

/// SHA-256, in lowercase hex, as the cloud names versions.
pub fn sha256(bytes: &[u8]) -> String {
    digest::digest(&digest::SHA256, bytes).as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// Fingerprint an image without loading a potentially user-replaced file into memory whole.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut bytes = [0; 65536];
    loop {
        let n = file.read(&mut bytes)?;
        if n == 0 { break; }
        hash.update(&bytes[..n]);
    }
    Ok(hash.finish().as_ref().iter().map(|b| format!("{b:02x}")).collect())
}

/// Shared profile storage must never be treated as an individual game's folder.
pub fn shared_save(console: &str, name: &str) -> bool {
    (console.eq_ignore_ascii_case("psp") && (name.eq_ignore_ascii_case("memory-stick") || name.eq_ignore_ascii_case("console-key")))
        || (console.eq_ignore_ascii_case("gamecube") && name.eq_ignore_ascii_case("card-a.raw"))
}

/// The saves under a profile's saves directory (saves()), as console/game/file paths: exactly three
/// levels, regular files only, none starting with a dot (temporary files)
/// and none ending in .cloud (a version waiting in a conflict).
/// Only a full profile backup takes the GameCube's shared card alongside those files.
pub fn walk_saves(saves: &Path, include_card: bool) -> io::Result<Vec<String>> {
    fn entries(dir: &Path) -> io::Result<Vec<(String, fs::FileType)>> {
        let mut out = Vec::new();
        match fs::read_dir(dir) {
            Ok(rd) => {
                for e in rd {
                    let e = e?;
                    if let Ok(name) = e.file_name().into_string() {
                        if !name.starts_with('.') {
                            out.push((name, e.file_type()?));
                        }
                    }
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out)
    }
    let mut paths = Vec::new();
    for (console, t) in entries(saves)? {
        if !t.is_dir() {
            continue;
        }
        for (game, t) in entries(&saves.join(&console))? {
            if include_card && console == "gamecube" && game == "card-a.raw" && t.is_file() {
                paths.push(format!("{console}/{game}"));
            }
            if !t.is_dir() || shared_save(&console, &game) {
                continue;
            }
            for (file, t) in entries(&saves.join(&console).join(&game))? {
                if t.is_file() && !file.ends_with(".cloud") {
                    paths.push(format!("{console}/{game}/{file}"));
                }
            }
        }
    }
    Ok(paths)
}

#[cfg(test)]
pub fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("sold-test-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profile_is_the_one_given_then_the_consoles_then_the_first() {
        let dir = scratch("user");
        assert_eq!(user_in(&dir, None), 1);
        assert_eq!(user_in(&dir, Some("3")), 3);
        fs::write(dir.join("user"), "2\n").unwrap();
        assert_eq!(user_in(&dir, None), 2);
        assert_eq!(user_in(&dir, Some(" 4\n")), 4);
        // What names no profile is as if it were not there.
        for given in ["", "0", "-1", "two", "1/../2"] {
            assert_eq!(user_in(&dir, Some(given)), 2, "{given:?}");
        }
        fs::write(dir.join("user"), "../1\n").unwrap();
        assert_eq!(user_in(&dir, None), 1);
    }

    #[test]
    fn replace_leaves_the_new_file_and_nothing_else() {
        let dir = scratch("replace");
        let path = dir.join("a/b/sram");
        replace(&path, b"one").unwrap();
        replace(&path, b"two").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"two");
        assert_eq!(fs::read_dir(dir.join("a/b")).unwrap().count(), 1);
    }

    #[test]
    fn a_leftover_temporary_does_not_block_replacement() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("replace-leftover");
        let path = dir.join("account");
        let leftover = dir.join(format!(".account.{}.tmp", std::process::id()));
        fs::write(&leftover, b"interrupted write").unwrap();
        replace_mode(&path, b"new account", 0o600).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new account");
        assert_eq!(fs::read(&leftover).unwrap(), b"interrupted write", "another writer's file must not be reused");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_replacements_publish_only_complete_files() {
        let dir = scratch("replace-concurrent");
        let path = dir.join("settings");
        let start = std::sync::Arc::new(std::sync::Barrier::new(8));
        std::thread::scope(|scope| {
            let writers: Vec<_> = (1..=8).map(|byte| {
                let start = start.clone();
                let path = &path;
                scope.spawn(move || {
                    start.wait();
                    replace(path, &vec![byte; 65536])
                })
            }).collect();
            for writer in writers { writer.join().unwrap().unwrap(); }
        });
        let bytes = fs::read(path).unwrap();
        assert_eq!(bytes.len(), 65536);
        assert!((1..=8).contains(&bytes[0]));
        assert!(bytes.iter().all(|&byte| byte == bytes[0]), "writes were mixed");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "temporary files were left behind");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sweep_removes_only_temporaries_of_processes_that_ended() {
        let dir = scratch("sweep");
        let me = std::process::id();
        // No pid is as large as this one, so no such process is running.
        let dead = u32::MAX;
        let doomed = [format!(".sol-{dead}-0.tmp"), format!(".sol-{dead}-1234567.tmp")];
        let kept = [
            format!(".sol-{me}-0.tmp"),
            ".sol-1-0.tmp".to_owned(),
            format!(".sol-{dead}-.tmp"),
            ".sol--5.tmp".to_owned(),
            format!(".sol-{dead}-5.tmp.keep"),
            format!(".sol-{dead}-5-6.tmp"),
            format!(".sol-+{dead}-5.tmp"),
            format!("sol-{dead}-5.tmp"),
            "game.sfc".to_owned(),
        ];
        for name in doomed.iter().chain(&kept) {
            fs::write(dir.join(name), b"partial").unwrap();
        }
        fs::create_dir(dir.join(format!(".sol-{dead}-9.tmp"))).unwrap();
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join(format!("sub/.sol-{dead}-2.tmp")), b"deeper").unwrap();

        assert_eq!(sweep(&dir), 2);
        for name in &doomed {
            assert!(!dir.join(name).exists(), "{name} should be gone");
        }
        for name in &kept {
            assert!(dir.join(name).exists(), "{name} should stay");
        }
        assert!(dir.join(format!(".sol-{dead}-9.tmp")).is_dir(), "a directory is not a temporary");
        assert!(dir.join(format!("sub/.sol-{dead}-2.tmp")).exists(), "the sweep does not descend");
        assert_eq!(sweep(&dir), 0);
        assert_eq!(sweep(&dir.join("missing")), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn keys_skip_comments_and_lines_without_a_value() {
        let keys = parse_keys("# Sol OS\nvideo.scaling = fill\n\ngarbage\n  # x=y\nurl=https://a/b?c=d\n=empty\n");
        let want: Vec<(&str, &str)> = vec![("url", "https://a/b?c=d"), ("video.scaling", "fill")];
        assert_eq!(keys.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect::<Vec<_>>(), want);
    }

    #[test]
    fn sha256_is_lowercase_hex() {
        assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let dir = scratch("hash-file");
        let file = dir.join("image");
        fs::write(&file, b"abc").unwrap();
        assert_eq!(sha256_file(&file).unwrap(), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        let bytes = vec![0xa5; 131077];
        fs::write(&file, &bytes).unwrap();
        assert_eq!(sha256_file(&file).unwrap(), sha256(&bytes));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn walk_takes_console_game_file_and_skips_the_rest() {
        let dir = scratch("walk");
        for p in ["snes/Super Mario World/sram", "snes/Super Mario World/qr", "snes/Super Mario World/sram.cloud",
            "snes/Super Mario World/.sram.1.tmp", "gba/Golden Sun/state-1", "gba/Golden Sun/deeper/x", "gba/stray",
            "stray", ".hidden/g/f", "psp/console-key", "psp/memory-stick/file", "psp/Game/time",
            "gamecube/card-a.raw", "gamecube/Game/qr"]
        {
            let path = dir.join(p);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"x").unwrap();
        }
        let mut want = vec!["gamecube/Game/qr", "gba/Golden Sun/state-1", "psp/Game/time", "snes/Super Mario World/qr", "snes/Super Mario World/sram"];
        assert_eq!(walk_saves(&dir, false).unwrap(), want);
        want.insert(1, "gamecube/card-a.raw");
        assert_eq!(walk_saves(&dir, true).unwrap(), want);
        assert!(walk_saves(&dir.join("missing"), false).unwrap().is_empty());
    }
}
