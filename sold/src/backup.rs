//! Backups in the cloud: the settings and every profile's own files in one tar
//! file. Only what docs/cloud.md lists goes in, and only that comes back out: a
//! backup returns from the cloud, so it must not be able to write the token, the
//! pads' keys or anything else on the card.

use std::error::Error;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::cloud::Client;
use crate::data;

type Res<T> = Result<T, Box<dyn Error>>;

/// A backup is all the saves at once, on Wi-Fi that may be slow.
const BACKUP_TIMEOUT: Duration = Duration::from_secs(600);

/// The files of a profile that a backup holds (docs/ui.md): who it is, its favourites and its journal.
/// Its saves go in too. Left out: the cloud's record of what it synced (it belongs to the cloud linked, not to
/// the backup), and the RetroAchievements account (its token), whose unlocks and points the server has and whose
/// queue of unlocks to send a backup could only replace with an older one.
const PROFILE_FILES: [&str; 3] = ["profile", "favourites", "activity"];

/// Whether a name is a profile's id as the frontend writes it: a decimal number from 1, with nothing else.
fn profile_id(name: &str) -> bool {
    name.parse::<u32>().is_ok_and(|id| id > 0 && id.to_string() == name)
}

/// Whether a path in a backup is one it may hold: settings, a profile file, the shared card or a save as the
/// cloud takes them (users/<id>/saves/console/game/file, no dot files, no .cloud).
fn allowed(path: &Path) -> bool {
    let parts: Option<Vec<&str>> =
        path.components().map(|c| if let Component::Normal(s) = c { s.to_str() } else { None }).collect();
    match parts.as_deref() {
        Some(["settings"]) => true,
        Some(["users", id, rest @ ..]) if profile_id(id) => match rest {
            [file] => PROFILE_FILES.contains(file),
            ["saves", "gamecube", "card-a.raw"] => true,
            ["saves", save @ ..] => {
                save.len() == 3 && !data::shared_save(save[0], save[1])
                    && save.iter().all(|s| !s.starts_with('.')) && !save[2].ends_with(".cloud")
            }
            _ => false,
        },
        _ => false,
    }
}

/// A file's modification time, in a backup or from the cloud, is kept only if it is one a console could have
/// written: the game host works out the clock of a cartridge from its state file's age, and Home orders the
/// games by the age of their play time. A board that had no clock yet wrote 1970 (and a corrupted header
/// anything), and that is no date to restore.
pub(crate) fn sane(secs: u64) -> Option<SystemTime> {
    const FROM_2020: u64 = 1_577_836_800;
    // What a 32-bit time_t holds (the Zero 2 W runs a 32-bit userspace).
    const TO_2038: u64 = i32::MAX as u64;
    (FROM_2020..TO_2038).contains(&secs).then(|| UNIX_EPOCH + Duration::from_secs(secs))
}

/// The profiles on the card, by id.
fn profiles(root: &Path) -> io::Result<Vec<u32>> {
    let mut ids = Vec::new();
    match fs::read_dir(root.join("users")) {
        Ok(entries) => {
            for entry in entries {
                let entry = entry?;
                let name = entry.file_name();
                if let Some(id) = name.to_str().filter(|n| profile_id(n)).and_then(|n| n.parse().ok()) {
                    if entry.file_type()?.is_dir() {
                        ids.push(id);
                    }
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    ids.sort_unstable();
    Ok(ids)
}

/// The tar of the data under root: the settings, then each profile's files and saves.
fn pack(root: &Path) -> Res<Vec<u8>> {
    let mut paths = Vec::new();
    if root.join("settings").is_file() {
        paths.push("settings".to_owned());
    }
    for id in profiles(root)? {
        let user = format!("users/{id}");
        paths.extend(PROFILE_FILES.iter().map(|f| format!("{user}/{f}")).filter(|p| root.join(p).is_file()));
        let saves = data::walk_saves(&root.join(&user).join("saves"), true)?;
        paths.extend(saves.into_iter().map(|p| format!("{user}/saves/{p}")));
    }
    let mut tar = tar::Builder::new(Vec::new());
    for path in paths {
        debug_assert!(allowed(Path::new(&path)));
        let body = fs::read(root.join(&path))?;
        let modified = fs::metadata(root.join(&path))?.modified().ok();
        let mut header = tar::Header::new_gnu();
        header.set_size(body.len() as u64);
        header.set_mode(0o644);
        header.set_mtime(modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs()));
        header.set_entry_type(tar::EntryType::Regular);
        tar.append_data(&mut header, &path, &body[..])?;
    }
    Ok(tar.into_inner()?)
}

/// data::replace, with the file dated as the backup or the cloud had it: the time is set on the new file before
/// it is renamed into place, so the file is never there with the time of the restore or the download.
pub(crate) fn replace_dated(path: &Path, bytes: &[u8], modified: Option<SystemTime>) -> io::Result<()> {
    let Some(modified) = modified else { return data::replace(path, bytes) };
    let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let (temporary, mut file) = data::temporary(dir, 0o644)?;
    let result = (|| {
        file.write_all(bytes)?;
        // The date is a kindness: a file system that cannot hold this one still gets the save.
        let _ = file.set_modified(modified);
        file.sync_all()?;
        data::rename(&temporary, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Puts a backup's files back under root, each written atomically and dated as it was; returns
/// how many, and the entries left out.
fn unpack(root: &Path, tar: &[u8]) -> Res<(usize, Vec<String>)> {
    let mut restored = 0;
    let mut skipped = Vec::new();
    for entry in tar::Archive::new(tar).entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if !entry.header().entry_type().is_file() || !allowed(&path) {
            skipped.push(path.display().to_string());
            continue;
        }
        let modified = entry.header().mtime().ok().and_then(sane);
        let mut body = Vec::new();
        entry.read_to_end(&mut body)?;
        replace_dated(&root.join(&path), &body, modified)?;
        restored += 1;
    }
    Ok((restored, skipped))
}

pub fn create() -> Res<()> {
    let tar = pack(&data::root())?;
    let name = Client::connect(BACKUP_TIMEOUT)?.put_backup(&tar)?;
    println!("sold: backup {name} sent ({} KB)", tar.len().div_ceil(1024));
    Ok(())
}

pub fn list() -> Res<()> {
    for (name, size) in Client::connect(BACKUP_TIMEOUT)?.backups()? {
        println!("{name}\t{} KB", size.div_ceil(1024));
    }
    Ok(())
}

/// Restored saves differ from what the last sync recorded, so the next sync
/// of their profile sends them, as changes made on the card.
pub fn restore(name: &str) -> Res<()> {
    let tar = Client::connect(BACKUP_TIMEOUT)?.fetch_backup(name)?;
    let (restored, skipped) = unpack(&data::root(), &tar)?;
    for s in &skipped {
        eprintln!("sold: left out of the backup: {s}");
    }
    println!("sold: {restored} files restored from {name}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, body: &[u8]) {
        let p = root.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, body).unwrap();
    }

    fn names(tar: &[u8]) -> Vec<String> {
        tar::Archive::new(tar).entries().unwrap().map(|e| e.unwrap().path().unwrap().display().to_string()).collect()
    }

    #[test]
    fn packs_the_settings_and_every_profile() {
        let root = data::scratch("pack");
        write(&root, "settings", b"video.scaling=fill\n");
        write(&root, "users/2/saves/snes/Super Mario World/sram", b"bob's");
        write(&root, "users/2/favourites", b"snes\tSuper Mario World.sfc\n");
        write(&root, "users/10/profile", b"name=Ania\nkey=ania\n");
        write(&root, "users/1/profile", b"name=Bob\n");
        write(&root, "users/1/favourites", b"nes\tDuck Hunt.nes\n");
        write(&root, "users/1/activity", b"1\t60\tnes\tDuck Hunt\n");
        write(&root, "users/1/saves/snes/Super Mario World/sram", b"sram");
        write(&root, "users/1/saves/snes/Super Mario World/sram.cloud", b"theirs");
        write(&root, "users/1/saves/snes/Super Mario World/.sram.tmp", b"half");
        // What a backup leaves out: the cloud's record, the RetroAchievements account and its queue, and the
        // console's own files.
        write(&root, "users/1/cloud/synced", b"hash\tsnes/Super Mario World/sram\n");
        write(&root, "users/1/cloud/conflicts", b"");
        write(&root, "users/1/ra/account", b"ania\ttoken\n");
        write(&root, "users/1/ra/queue", b"unlock");
        write(&root, "users/1/ra/unlocks/1", b"7\n");
        write(&root, "cloud/config", b"token=secret\n");
        write(&root, "bluetooth/keys", b"keys");
        write(&root, "user", b"2\n");
        write(&root, "hidden", b"nes\tX.nes\n");
        // Not profiles: not an id, not as a number is written, not a directory; and the layout before profiles.
        write(&root, "users/x/profile", b"name=x\n");
        write(&root, "users/01/profile", b"name=01\n");
        write(&root, "users/0/profile", b"name=0\n");
        write(&root, "users/3", b"a file");
        write(&root, "saves/snes/Super Mario World/sram", b"old layout");
        let tar = pack(&root).unwrap();
        assert_eq!(names(&tar), [
            "settings",
            "users/1/profile", "users/1/favourites", "users/1/activity", "users/1/saves/snes/Super Mario World/sram",
            "users/2/favourites", "users/2/saves/snes/Super Mario World/sram",
            "users/10/profile",
        ]);

        let back = data::scratch("pack-back");
        assert_eq!(unpack(&back, &tar).unwrap(), (8, vec![]));
        assert_eq!(fs::read(back.join("users/1/saves/snes/Super Mario World/sram")).unwrap(), b"sram");
        assert_eq!(fs::read(back.join("users/2/saves/snes/Super Mario World/sram")).unwrap(), b"bob's");
        assert_eq!(fs::read(back.join("users/10/profile")).unwrap(), b"name=Ania\nkey=ania\n");
        assert_eq!(fs::read(back.join("users/1/activity")).unwrap(), b"1\t60\tnes\tDuck Hunt\n");
        assert!(!back.join("users/1/cloud").exists() && !back.join("users/1/ra").exists());
    }

    #[test]
    fn gamecube_card_is_backed_up_once_beside_the_games() {
        let root = data::scratch("gc-pack");
        let card = "users/1/saves/gamecube/card-a.raw";
        let state = "users/1/saves/gamecube/Game/qr";
        write(&root, card, b"card");
        write(&root, state, b"state");
        write(&root, "users/1/saves/gamecube/stray.raw", b"unrelated");
        let tar = pack(&root).unwrap();
        assert_eq!(names(&tar), [state, card]);
        let back = data::scratch("gc-back");
        assert_eq!(unpack(&back, &tar).unwrap(), (2, vec![]));
        assert_eq!(fs::read(back.join(card)).unwrap(), b"card");
        assert_eq!(fs::read(back.join(state)).unwrap(), b"state");
        assert!(!allowed(Path::new("users/1/saves/gamecube/card-a.raw/qr")));
        assert!(!allowed(Path::new("users/1/saves/gamecube/stray.raw")));
        fs::remove_dir_all(root).unwrap();
        fs::remove_dir_all(back).unwrap();
    }

    #[test]
    fn a_card_with_no_profile_yet_packs_what_it_has() {
        let root = data::scratch("pack-none");
        assert_eq!(names(&pack(&root).unwrap()), Vec::<String>::new());
        write(&root, "settings", b"system.lang=en\n");
        write(&root, "users/1/profile", b"");
        assert_eq!(names(&pack(&root).unwrap()), ["settings", "users/1/profile"]);
    }

    /// Dates a file as a game host or Home would have found it.
    fn date(root: &Path, path: &str, secs: u64) {
        let file = fs::OpenOptions::new().write(true).open(root.join(path)).unwrap();
        file.set_modified(UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
    }

    fn secs(root: &Path, path: &str) -> u64 {
        fs::metadata(root.join(path)).unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_secs()
    }

    #[test]
    fn files_come_back_with_the_time_they_had() {
        let root = data::scratch("dated");
        write(&root, "settings", b"video.scaling=fill\n");
        write(&root, "users/2/saves/gb/Pokemon Red/qr", b"state");
        write(&root, "users/2/saves/gb/Pokemon Red/time", b"60");
        date(&root, "settings", 1_700_000_000);
        date(&root, "users/2/saves/gb/Pokemon Red/qr", 1_714_953_600);
        date(&root, "users/2/saves/gb/Pokemon Red/time", 1_714_953_660);
        let tar = pack(&root).unwrap();
        let times: Vec<u64> =
            tar::Archive::new(&tar[..]).entries().unwrap().map(|e| e.unwrap().header().mtime().unwrap()).collect();
        assert_eq!(times, [1_700_000_000, 1_714_953_600, 1_714_953_660]);
        let back = data::scratch("dated-back");
        assert_eq!(unpack(&back, &tar).unwrap().0, 3);
        assert_eq!(secs(&back, "settings"), 1_700_000_000);
        assert_eq!(secs(&back, "users/2/saves/gb/Pokemon Red/qr"), 1_714_953_600);
        assert_eq!(secs(&back, "users/2/saves/gb/Pokemon Red/time"), 1_714_953_660);
        // Over a file that is there already, and with nothing left beside it.
        write(&back, "users/2/saves/gb/Pokemon Red/qr", b"newer");
        assert_eq!(unpack(&back, &tar).unwrap().0, 3);
        assert_eq!(fs::read(back.join("users/2/saves/gb/Pokemon Red/qr")).unwrap(), b"state");
        assert_eq!(secs(&back, "users/2/saves/gb/Pokemon Red/qr"), 1_714_953_600);
        assert_eq!(fs::read_dir(back.join("users/2/saves/gb/Pokemon Red")).unwrap().count(), 2);
    }

    #[test]
    fn a_time_that_is_no_date_is_not_restored() {
        let mut tar = tar::Builder::new(Vec::new());
        for (path, mtime) in [("users/1/saves/a/b/epoch", 0), ("users/1/saves/a/b/early", 1_500_000_000),
                              ("users/1/saves/a/b/far", u64::MAX), ("users/1/profile", 1_800_000_000)]
        {
            let mut h = tar::Header::new_gnu();
            h.set_size(1);
            h.set_mode(0o644);
            h.set_mtime(mtime);
            tar.append_data(&mut h, path, &b"x"[..]).unwrap();
        }
        let root = data::scratch("undated");
        assert_eq!(unpack(&root, &tar.into_inner().unwrap()).unwrap().0, 4);
        for name in ["epoch", "early", "far"] {
            assert!(secs(&root, &format!("users/1/saves/a/b/{name}")) >= 1_577_836_800, "{name}");
        }
        assert_eq!(secs(&root, "users/1/profile"), 1_800_000_000);
    }

    #[test]
    fn a_long_game_name_survives() {
        let root = data::scratch("long");
        let long = format!("users/3/saves/ps1/{}/card1", "Castlevania - Symphony of the Night (USA) ".repeat(4).trim());
        write(&root, &long, b"card");
        let back = data::scratch("long-back");
        assert_eq!(unpack(&back, &pack(&root).unwrap()).unwrap().0, 1);
        assert_eq!(fs::read(back.join(&long)).unwrap(), b"card");
    }

    #[test]
    fn restores_nothing_outside_the_profiles_files_and_the_settings() {
        let mut tar = tar::Builder::new(Vec::new());
        let mut add = |path: &str, kind: tar::EntryType| {
            let mut h = tar::Header::new_gnu();
            h.set_size(if kind.is_file() { 1 } else { 0 });
            h.set_entry_type(kind);
            h.set_mode(0o644);
            if kind.is_symlink() {
                h.set_link_name("/data/cloud/config").unwrap();
            }
            // Raw names, as a planted tar would have them; append_data refuses "..".
            h.as_gnu_mut().unwrap().name[..path.len()].copy_from_slice(path.as_bytes());
            h.set_cksum();
            tar.append(&h, if kind.is_file() { &b"x"[..] } else { &b""[..] }).unwrap();
        };
        add("cloud/config", tar::EntryType::Regular);
        add("bluetooth/x", tar::EntryType::Regular);
        add("saves/../cloud/config", tar::EntryType::Regular);
        add("users/1/saves/../../cloud/config", tar::EntryType::Regular);
        add("/etc/passwd", tar::EntryType::Regular);
        add("user", tar::EntryType::Regular);
        // The layout before profiles.
        add("saves/a/b/sram", tar::EntryType::Regular);
        // A profile's own files that a backup does not hold.
        add("users/1/ra/account", tar::EntryType::Regular);
        add("users/1/ra/queue", tar::EntryType::Regular);
        add("users/1/cloud/synced", tar::EntryType::Regular);
        add("users/1/cloud/config", tar::EntryType::Regular);
        add("users/1/profile/extra", tar::EntryType::Regular);
        add("users/1/activity.tmp", tar::EntryType::Regular);
        // Not a profile.
        for id in ["0", "01", "x", "-1", "+1", "4294967296", "1 ", ".1"] {
            add(&format!("users/{id}/profile"), tar::EntryType::Regular);
            add(&format!("users/{id}/saves/a/b/sram"), tar::EntryType::Regular);
        }
        add("users/1", tar::EntryType::Regular);
        add("users/profile", tar::EntryType::Regular);
        // Saves that are not a console's game's file.
        add("users/1/saves/a/b/.x.tmp", tar::EntryType::Regular);
        add("users/1/saves/a/b/c.cloud", tar::EntryType::Regular);
        add("users/1/saves/a/b", tar::EntryType::Regular);
        add("users/1/saves/a/b/c/d", tar::EntryType::Regular);
        add("users/1/saves/a/b/link", tar::EntryType::Symlink);
        add("users/1/profile", tar::EntryType::Symlink);
        // What it does take.
        add("users/1/saves/a/b/sram", tar::EntryType::Regular);
        add("users/1/profile", tar::EntryType::Regular);
        add("users/2/favourites", tar::EntryType::Regular);
        add("users/4294967295/activity", tar::EntryType::Regular);
        add("settings", tar::EntryType::Regular);
        let root = data::scratch("planted");
        let (restored, skipped) = unpack(&root, &tar.into_inner().unwrap()).unwrap();
        assert_eq!(restored, 5);
        assert_eq!(skipped.len(), 37);
        let kept = ["users/1/saves/a/b/sram", "users/1/profile", "users/2/favourites", "users/4294967295/activity",
                    "settings"];
        for file in kept {
            assert!(root.join(file).is_file(), "{file}");
        }
        // Nothing else was made: not a folder for a profile that is none, nor the cloud's or the account's.
        let mut found: Vec<String> =
            fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        found.sort();
        assert_eq!(found, ["settings", "users"]);
        assert_eq!(fs::read_dir(root.join("users")).unwrap().count(), 3);
        assert_eq!(fs::read_dir(root.join("users/1")).unwrap().count(), 2);
    }
}
