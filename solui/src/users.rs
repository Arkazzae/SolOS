//! The console's profiles (docs/ui.md): one person's data each, under /data/users/<id>. A profile
//! is a numbered directory; its `profile` file holds `name`, `key` and `pads` as key=value lines (as
//! /data/settings has them), and the lines this build makes nothing of are kept. /data/user names the
//! current one, which this frontend alone writes and sold and the game host read.
//!
//! Every function takes the data directory (the console's /data), so tests use a temporary one. What
//! comes from the files is never trusted: an id is a plain decimal number, so nothing built from the
//! files leads out of users/.

use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::model::trf;
use crate::store::write_atomic;

/// The most characters of a name the screens show.
pub const NAME_CHARS: usize = 24;
/// The longest key: the profile's name in the cloud.
pub const KEY_CHARS: usize = 32;
/// More of a profile's file than this is not read; /data/user is a number.
const FILE_MAX: u64 = 16 * 1024;

/// A profile as its file holds it, with the defaults of what the file lacks.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub id: u32,
    /// What the screens show; empty for a profile nobody named (display_name).
    pub name: String,
    /// The profile's name in the cloud: 1 to 32 of a-z, 0-9 and -. Never changes after it is made.
    pub key: String,
    /// The pads that choose this profile, by id (the Bluetooth address, as /data/pads has it).
    pub pads: Vec<String>,
    /// The lines of the file this build makes nothing of, as they were.
    rest: Vec<String>,
}

/// A profile's directory.
pub fn dir(data: &Path, id: u32) -> PathBuf {
    data.join("users").join(id.to_string())
}

/// The profile's saves, where the game host and sold put them.
pub fn saves(data: &Path, id: u32) -> PathBuf {
    dir(data, id).join("saves")
}

/// What a profile nobody named is called, and the key it has until it is made one.
fn default_key(id: u32) -> String {
    format!("p{id}")
}

/// What the screens call a profile: its name, or "Profil N".
pub fn display_name(p: &Profile) -> String {
    if p.name.is_empty() { trf("Profil {0}", &[&p.id.to_string()]) } else { p.name.clone() }
}

/// The id a directory's name stands for: a plain decimal number from 1, so that no two names are one
/// profile and no name is a path.
fn id_of(name: &str) -> Option<u32> {
    let id: u32 = name.parse().ok()?;
    (id > 0 && id.to_string() == name).then_some(id)
}

/// The profiles on the card, lowest id first: a numbered directory is one even with no file in it. A
/// link is not a directory here, whatever it points at.
pub fn ids(data: &Path) -> Vec<u32> {
    let mut ids: Vec<u32> = fs::read_dir(data.join("users"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| id_of(e.file_name().to_str()?))
        .collect();
    ids.sort_unstable();
    ids
}

/// The first bytes of a file as text, the rest ignored; none for a file that cannot be read.
fn read_text(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    fs::File::open(path).ok()?.take(FILE_MAX).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// What /data/user says: a number from 1, whether or not such a profile is there.
fn named(data: &Path) -> Option<u32> {
    read_text(&data.join("user"))?.trim().parse().ok().filter(|&id| id > 0)
}

/// The current profile: the one /data/user names; when it is missing, or names none that is on the
/// card, the first.
pub fn current(data: &Path) -> u32 {
    named(data).filter(|id| ids(data).contains(id)).unwrap_or(1)
}

/// The start: the current profile, with its directory made if it is not there and /data/user saying
/// so, as sold takes the profile from it without looking. What a removal left aside is swept.
pub fn open(data: &Path) -> u32 {
    let id = current(data);
    if let Err(e) = fs::create_dir_all(dir(data, id)) {
        eprintln!("solui: {}: {e}", dir(data, id).display());
    }
    if named(data) != Some(id)
        && let Err(e) = write_atomic(&data.join("user"), format!("{id}\n").as_bytes())
    {
        eprintln!("solui: {}: {e}", data.join("user").display());
    }
    for entry in fs::read_dir(data.join("users")).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with(".gone-") {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
    id
}

/// Makes the profile the current one.
pub fn set_current(data: &Path, id: u32) -> io::Result<()> {
    if !ids(data).contains(&id) {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("no profile {id}")));
    }
    write_atomic(&data.join("user"), format!("{id}\n").as_bytes())
}

/// A name as the screens keep it: no control characters or line separators (so no line break), the
/// ends trimmed, up to NAME_CHARS characters.
pub fn clean_name(text: &str) -> String {
    let name: String = text.chars().filter(|&c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}')).collect();
    name.trim().chars().take(NAME_CHARS).collect::<String>().trim_end().to_owned()
}

/// A pad's id as a profile can hold it: it has to be told apart in a comma-separated line.
fn clean_pad(id: &str) -> Option<String> {
    let id = id.trim();
    (!id.is_empty() && !id.contains(',') && !id.chars().any(char::is_control)).then(|| id.to_owned())
}

fn is_key(text: &str) -> bool {
    let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    (1..=KEY_CHARS).contains(&text.len()) && text.bytes().all(plain)
}

/// The profile a file's text describes. A line for a key it knows that means nothing (a key of the
/// wrong shape) is dropped; the later of two lines for one key counts.
fn parse(id: u32, text: &str) -> Profile {
    let mut p = Profile { id, name: String::new(), key: default_key(id), pads: Vec::new(), rest: Vec::new() };
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let known = line.split_once('=').filter(|_| !line.starts_with('#'));
        match known.map(|(k, v)| (k.trim(), v.trim())) {
            Some(("name", value)) => p.name = clean_name(value),
            Some(("key", value)) if is_key(value) => p.key = value.to_owned(),
            Some(("key", _)) => {}
            Some(("pads", value)) => {
                p.pads.clear();
                for pad in value.split(',').filter_map(clean_pad) {
                    if !p.pads.iter().any(|have| have.eq_ignore_ascii_case(&pad)) {
                        p.pads.push(pad);
                    }
                }
            }
            _ => p.rest.push(line.to_owned()),
        }
    }
    p
}

fn serialize(p: &Profile) -> String {
    let mut text = format!("name={}\nkey={}\n", p.name, p.key);
    if !p.pads.is_empty() {
        text += &format!("pads={}\n", p.pads.join(","));
    }
    for line in &p.rest {
        text += line;
        text.push('\n');
    }
    text
}

/// A profile as its file holds it; a profile with no file, or none that can be read, has the defaults.
pub fn read(data: &Path, id: u32) -> Profile {
    parse(id, &read_text(&dir(data, id).join("profile")).unwrap_or_default())
}

/// Every profile on the card, lowest id first.
pub fn list(data: &Path) -> Vec<Profile> {
    ids(data).into_iter().map(|id| read(data, id)).collect()
}

/// Writes the profile's file, whole or not at all. The profile's directory has to be there.
fn write(data: &Path, p: &Profile) -> io::Result<()> {
    write_atomic(&dir(data, p.id).join("profile"), serialize(p).as_bytes())
}

/// A name as a key: lower case, the Polish letters as their plain ones, anything else a dash, runs of
/// dashes one, none at the ends. Nothing is left of a name with no letters or digits.
fn slug(name: &str) -> String {
    let mut key = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        let plain = match c {
            'ą' => 'a',
            'ć' => 'c',
            'ę' => 'e',
            'ł' => 'l',
            'ń' => 'n',
            'ó' => 'o',
            'ś' => 's',
            'ź' | 'ż' => 'z',
            c => c,
        };
        if plain.is_ascii_lowercase() || plain.is_ascii_digit() {
            key.push(plain);
        } else if !key.is_empty() && !key.ends_with('-') {
            key.push('-');
        }
    }
    key.truncate(key.trim_end_matches('-').len());
    key
}

/// The key a new profile of this name has: the name's, or p<id> when it leaves nothing, with -2, -3
/// added while another profile has it.
fn key_for(name: &str, id: u32, taken: &[String]) -> String {
    let base = match slug(name) {
        key if key.is_empty() => default_key(id),
        key => key,
    };
    (1u32..)
        .map(|n| {
            if n == 1 {
                return base.chars().take(KEY_CHARS).collect::<String>().trim_end_matches('-').to_owned();
            }
            let suffix = format!("-{n}");
            let room = KEY_CHARS - suffix.len();
            format!("{}{suffix}", base.chars().take(room).collect::<String>().trim_end_matches('-'))
        })
        .find(|key| !taken.contains(key))
        .unwrap_or_else(|| default_key(id))
}

/// Makes a profile: the next id (the highest on the card plus one), its key from the name, a
/// directory and a file. An empty name is allowed. The new id.
pub fn create(data: &Path, name: &str) -> io::Result<u32> {
    let all = list(data);
    let id = all.iter().map(|p| p.id).max().unwrap_or(0).checked_add(1).ok_or_else(|| io::Error::other("no id left"))?;
    let name = clean_name(name);
    let taken: Vec<String> = all.into_iter().map(|p| p.key).collect();
    let profile = Profile { id, key: key_for(&name, id, &taken), name, pads: Vec::new(), rest: Vec::new() };
    fs::create_dir_all(data.join("users"))?;
    fs::create_dir(dir(data, id))?;
    write(data, &profile)?;
    Ok(id)
}

/// Gives the profile another name. Its key stays, so its saves stay where they are in the cloud.
pub fn rename(data: &Path, id: u32, name: &str) -> io::Result<()> {
    if !ids(data).contains(&id) {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("no profile {id}")));
    }
    let mut profile = read(data, id);
    profile.name = clean_name(name);
    write(data, &profile)
}

/// Removes a profile and all it holds, never the only one. The current profile removed, the lowest of
/// those left becomes the current one first. The directory is moved aside before it is emptied, so a
/// power cut leaves a whole profile or none (open sweeps what is left aside).
pub fn remove(data: &Path, id: u32) -> io::Result<()> {
    let all = ids(data);
    if !all.contains(&id) {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("no profile {id}")));
    }
    let Some(next) = all.iter().copied().find(|&other| other != id) else {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "the only profile stays"));
    };
    if current(data) == id {
        set_current(data, next)?;
    }
    let aside = data.join("users").join(format!(".gone-{id}"));
    let _ = fs::remove_dir_all(&aside);
    fs::rename(dir(data, id), &aside)?;
    fs::remove_dir_all(aside)
}

/// Makes the pad choose this profile; it is taken from the profile that had it, a pad being in one
/// profile at most. The pad's id is the Bluetooth address, as /data/pads has it; one that cannot be
/// told apart in the file's line (empty, with a comma) is refused.
pub fn bind_pad(data: &Path, id: u32, pad: &str) -> io::Result<()> {
    let Some(pad) = clean_pad(pad) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "not a pad's id"));
    };
    if !ids(data).contains(&id) {
        return Err(io::Error::new(io::ErrorKind::NotFound, format!("no profile {id}")));
    }
    // Let go of first: a power cut between the two leaves the pad choosing none.
    unbind_pad(data, &pad)?;
    let mut profile = read(data, id);
    profile.pads.push(pad);
    write(data, &profile)
}

/// Lets the pad go from whichever profile it chooses.
pub fn unbind_pad(data: &Path, pad: &str) -> io::Result<()> {
    for mut profile in list(data) {
        let before = profile.pads.len();
        profile.pads.retain(|have| !have.eq_ignore_ascii_case(pad.trim()));
        if profile.pads.len() != before {
            write(data, &profile)?;
        }
    }
    Ok(())
}

/// The profile a pad chooses, if it chooses one.
pub fn profile_of(data: &Path, pad: &str) -> Option<u32> {
    list(data).into_iter().find(|p| p.pads.iter().any(|have| have.eq_ignore_ascii_case(pad.trim()))).map(|p| p.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A card of its own for a test, empty.
    fn card(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("solui-users-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn file(data: &Path, id: u32) -> String {
        fs::read_to_string(dir(data, id).join("profile")).unwrap()
    }

    #[test]
    fn a_card_with_no_profile_has_the_first() {
        let data = card("first");
        assert_eq!((current(&data), ids(&data)), (1, vec![]), "nothing is made by looking");
        assert_eq!(open(&data), 1);
        assert_eq!(ids(&data), [1], "its directory is made");
        assert_eq!(fs::read_to_string(data.join("user")).unwrap(), "1\n", "sold finds it in /data/user");
        let first = read(&data, 1);
        assert_eq!((first.name.as_str(), first.key.as_str(), first.pads.len()), ("", "p1", 0));
        assert_eq!(display_name(&first), "Profil 1", "a profile nobody named");
        crate::model::set_english(true);
        assert_eq!(display_name(&first), "Profile 1");
        crate::model::set_english(false);
        assert!(!dir(&data, 1).join("profile").exists(), "no file is needed");
        let _ = fs::remove_dir_all(&data);
    }

    #[test]
    fn keys_are_made_from_names_and_stay_unique() {
        let data = card("keys");
        let key = |name: &str| read(&data, create(&data, name).unwrap()).key;
        assert_eq!(key("Ania"), "ania");
        assert_eq!(key("Łukasz Żółw"), "lukasz-zolw");
        assert_eq!(key("!!!"), "p3", "a name that leaves nothing has p<id>");
        assert_eq!(key(""), "p4");
        assert_eq!(key("Ania"), "ania-2");
        assert_eq!(key("  ANIA "), "ania-3");
        assert_eq!(key("ania"), "ania-4");
        assert_eq!(key("-- Zażółć  gęślą -- jaźń --"), "zazolc-gesla-jazn");
        assert_eq!(key("Ąę ćńóś"), "ae-cnos");
        assert_eq!(key("Ünï 7"), "n-7", "other accents are anything else");
        // The longest name leaves room for a suffix, and every key is a key.
        let long = "a".repeat(NAME_CHARS);
        let keys: Vec<String> = (0..12).map(|_| key(&long)).collect();
        assert_eq!(keys[0], "a".repeat(NAME_CHARS));
        assert_eq!(keys[1], format!("{}-2", "a".repeat(NAME_CHARS)));
        let all: Vec<String> = list(&data).into_iter().map(|p| p.key).collect();
        assert!(all.iter().all(|key| is_key(key)), "{all:?}");
        let mut unique = all.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), all.len());
        // A key that would overflow is cut to fit with its suffix.
        let taken = vec!["a".repeat(KEY_CHARS)];
        let next = key_for(&"a".repeat(40), 9, &taken);
        assert_eq!((next.len(), next.ends_with("-2")), (KEY_CHARS, true));
        let _ = fs::remove_dir_all(&data);
    }

    #[test]
    fn a_new_profile_takes_the_highest_id_plus_one() {
        let data = card("ids");
        open(&data);
        assert_eq!(create(&data, "Ania").unwrap(), 2);
        assert_eq!(create(&data, "Bartek").unwrap(), 3);
        remove(&data, 2).unwrap();
        assert_eq!(ids(&data), [1, 3]);
        assert_eq!(create(&data, "Celina").unwrap(), 4);
        remove(&data, 4).unwrap();
        assert_eq!(create(&data, "").unwrap(), 4, "an id is not used again only while a higher one exists");
        assert_eq!(file(&data, 4), "name=\nkey=p4\n");
        let _ = fs::remove_dir_all(&data);
    }

    #[test]
    fn a_rename_keeps_the_key_and_the_lines_it_does_not_know() {
        let data = card("rename");
        let ania = create(&data, "Ania").unwrap();
        fs::write(
            dir(&data, ania).join("profile"),
            "# written by a newer build\nname=Ania\ntheme = blue\nkey=ania\npads=aa:bb, cc:dd\nstray line\n",
        )
        .unwrap();
        rename(&data, ania, "  Anna\n Maria\u{7} Wiśniewska-Kowalczyk-Nowak  ").unwrap();
        let p = read(&data, ania);
        assert_eq!(p.name, "Anna Maria Wiśniewska-Ko", "no line break or control character, 24 characters");
        assert_eq!((p.key.as_str(), p.pads.as_slice()), ("ania", ["aa:bb".to_owned(), "cc:dd".to_owned()].as_slice()));
        let text = file(&data, ania);
        for line in ["# written by a newer build", "theme = blue", "stray line"] {
            assert!(text.lines().any(|l| l == line), "{line} is kept in {text:?}");
        }
        assert_eq!(text.lines().filter(|l| l.starts_with("name=")).count(), 1);
        rename(&data, ania, "").unwrap();
        assert_eq!(display_name(&read(&data, ania)), format!("Profil {ania}"));
        assert!(rename(&data, 77, "x").is_err(), "a profile that is not there");
        assert!(!dir(&data, 77).exists());
        let _ = fs::remove_dir_all(&data);
    }

    #[test]
    fn a_profile_is_removed_whole_and_never_the_only_one() {
        let data = card("remove");
        open(&data);
        assert_eq!(remove(&data, 1).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(remove(&data, 9).unwrap_err().kind(), io::ErrorKind::NotFound);
        let (ania, bartek) = (create(&data, "Ania").unwrap(), create(&data, "Bartek").unwrap());
        for id in [1, ania, bartek] {
            fs::create_dir_all(saves(&data, id).join("snes/Game")).unwrap();
            fs::write(saves(&data, id).join("snes/Game/sram"), format!("save {id}")).unwrap();
            fs::write(dir(&data, id).join("favourites"), "snes\tGame (USA).sfc\n").unwrap();
        }
        set_current(&data, ania).unwrap();
        // Another profile's removal leaves the current one be.
        remove(&data, bartek).unwrap();
        assert_eq!((current(&data), ids(&data)), (ania, vec![1, ania]));
        assert!(!dir(&data, bartek).exists());
        // The current one's: the lowest left is current before its directory goes.
        remove(&data, ania).unwrap();
        assert_eq!((current(&data), ids(&data)), (1, vec![1]));
        assert_eq!(fs::read_to_string(data.join("user")).unwrap(), "1\n");
        assert_eq!(fs::read(saves(&data, 1).join("snes/Game/sram")).unwrap(), b"save 1", "the other is untouched");
        let hidden = |e: &fs::DirEntry| e.file_name().to_string_lossy().starts_with('.');
        assert!(!fs::read_dir(data.join("users")).unwrap().flatten().any(|e| hidden(&e)));
        // What a power cut left aside is swept at the next start.
        fs::create_dir_all(data.join("users/.gone-5/saves")).unwrap();
        open(&data);
        assert!(!data.join("users/.gone-5").exists());
        let _ = fs::remove_dir_all(&data);
    }

    #[test]
    fn the_current_profile_is_the_one_user_names() {
        let data = card("current");
        open(&data);
        let ania = create(&data, "Ania").unwrap();
        assert_eq!(current(&data), 1, "a new profile is not current by itself");
        set_current(&data, ania).unwrap();
        assert_eq!((current(&data), fs::read_to_string(data.join("user")).unwrap()), (ania, "2\n".to_owned()));
        assert_eq!(set_current(&data, 9).unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(fs::read_to_string(data.join("user")).unwrap(), "2\n", "a profile that is not there is not written");
        // Naming none that is on the card is the first, and the start says so in the file.
        fs::write(data.join("user"), "9\n").unwrap();
        assert_eq!(current(&data), 1);
        assert_eq!(open(&data), 1);
        assert_eq!(fs::read_to_string(data.join("user")).unwrap(), "1\n");
        // The file with spaces or no line break is read as a number.
        fs::write(data.join("user"), "  2 ").unwrap();
        assert_eq!(current(&data), ania);
        assert_eq!(open(&data), ania);
        assert_eq!(fs::read_to_string(data.join("user")).unwrap(), "  2 ", "a file that names it is left be");
        let _ = fs::remove_dir_all(&data);
    }

    #[test]
    fn a_pad_chooses_one_profile_at_most() {
        let data = card("pads");
        open(&data);
        let ania = create(&data, "Ania").unwrap();
        assert_eq!(profile_of(&data, "aa:bb:cc:dd:ee:ff"), None);
        bind_pad(&data, 1, "aa:bb:cc:dd:ee:ff").unwrap();
        bind_pad(&data, ania, "11:22:33:44:55:66").unwrap();
        assert_eq!(profile_of(&data, "aa:bb:cc:dd:ee:ff"), Some(1));
        assert_eq!(profile_of(&data, "AA:BB:CC:DD:EE:FF"), Some(1), "an address is any case");
        // Taken from the other by binding it here.
        bind_pad(&data, ania, "aa:bb:cc:dd:ee:ff").unwrap();
        assert_eq!(profile_of(&data, "aa:bb:cc:dd:ee:ff"), Some(ania));
        assert!(read(&data, 1).pads.is_empty());
        assert_eq!(read(&data, ania).pads, ["11:22:33:44:55:66", "aa:bb:cc:dd:ee:ff"]);
        bind_pad(&data, ania, "AA:BB:CC:DD:EE:FF").unwrap();
        assert_eq!(read(&data, ania).pads.len(), 2, "bound twice is bound once");
        unbind_pad(&data, "aa:bb:cc:dd:ee:ff").unwrap();
        assert_eq!(profile_of(&data, "aa:bb:cc:dd:ee:ff"), None);
        assert_eq!(read(&data, ania).pads, ["11:22:33:44:55:66"]);
        // What cannot be told apart in a line, or goes to a profile that is not there, is refused.
        for bad in ["", "  ", "a,b", "a\nb"] {
            assert_eq!(bind_pad(&data, 1, bad).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{bad:?}");
        }
        assert_eq!(bind_pad(&data, 9, "x").unwrap_err().kind(), io::ErrorKind::NotFound);
        assert_eq!(profile_of(&data, "x"), None);
        assert!(read(&data, 1).pads.is_empty());
        let _ = fs::remove_dir_all(&data);
    }

    /// What the files hold is whatever is in them: nothing panics, and no id leads out of users/.
    #[test]
    fn hostile_files_make_nothing_of_themselves() {
        let data = card("hostile");
        open(&data);
        let ania = create(&data, "Ania").unwrap();
        let profile = dir(&data, ania).join("profile");
        let hostile: Vec<Vec<u8>> = vec![
            b"name=\xff\xfe\x00\x01\nkey=\xff\npads=\xff,\x00\n".to_vec(),
            "name=a\u{2028}b\u{2029}c\u{85}d\n".as_bytes().to_vec(),
            b"key=../../etc\nname=../../..\npads=../..,/etc/passwd\n".to_vec(),
            b"=\n==\n=name\nname\nkey=\npads=\n,,,\n".to_vec(),
            b"key=ABC\nkey=a b\nkey=".to_vec(),
            format!("key={}\n", "a".repeat(33)).into_bytes(),
            format!("name={}\n", "ż".repeat(100_000)).into_bytes(),
            vec![b'x'; 5_000_000],
            "name=a\r\nname=b\rname=c\u{2028}d\n".as_bytes().to_vec(),
            Vec::new(),
        ];
        for bytes in hostile {
            fs::write(&profile, &bytes).unwrap();
            let p = read(&data, ania);
            assert!(p.name.chars().count() <= NAME_CHARS && !p.name.chars().any(char::is_control), "{:?}", p.name);
            assert!(is_key(&p.key), "{:?}", p.key);
            assert!(p.pads.iter().all(|pad| !pad.is_empty() && !pad.contains(',')));
            // It can be rewritten, and what comes back is the same profile.
            rename(&data, ania, "Ania").unwrap();
            bind_pad(&data, ania, "aa:bb").unwrap();
            let again = read(&data, ania);
            assert_eq!((again.name.as_str(), again.pads.contains(&"aa:bb".to_owned())), ("Ania", true));
            assert!(is_key(&again.key));
        }
        // A directory of the profile's name where the file should be is a profile with no file.
        fs::remove_file(&profile).unwrap();
        fs::create_dir(&profile).unwrap();
        assert_eq!(read(&data, ania).key, "p2");
        let _ = fs::remove_dir_all(&data);
    }

    /// Only a plain number names a profile: no path, no second spelling of one, no link, no file.
    #[test]
    fn only_numbered_directories_are_profiles() {
        let data = card("names");
        let outside = card("names-outside");
        fs::create_dir_all(outside.join("saves")).unwrap();
        fs::write(outside.join("saves/precious"), b"x").unwrap();
        let users = data.join("users");
        for name in ["1", "3", "007", "+5", "-4", "0", "x", "1e3", " 6", "4294967296", ".gone-8", "２"] {
            fs::create_dir_all(users.join(name)).unwrap();
        }
        fs::write(users.join("9"), b"a file").unwrap();
        std::os::unix::fs::symlink(&outside, users.join("2")).unwrap();
        assert_eq!(ids(&data), [1, 3]);
        for text in ["../2", "2/../../x", "-3", "99999999999", "2\n3", "", "0", "007", "+3", "3 3", "٣", "\u{0}"] {
            fs::write(data.join("user"), text).unwrap();
            let id = current(&data);
            assert!([1, 3].contains(&id), "{text:?} gave {id}");
            assert!(dir(&data, id).starts_with(&users));
        }
        fs::write(data.join("user"), "3 \n").unwrap();
        assert_eq!(current(&data), 3);
        // Neither a link nor an id that is not a profile can be removed, bound to or renamed.
        for id in [2, 9, 7, 0] {
            assert!(remove(&data, id).is_err() && set_current(&data, id).is_err() && rename(&data, id, "x").is_err());
            assert!(bind_pad(&data, id, "pad").is_err());
        }
        assert!(outside.join("saves/precious").exists());
        // A huge user file is cut, not read whole.
        fs::write(data.join("user"), vec![b'1'; 1_000_000]).unwrap();
        assert_eq!(current(&data), 1);
        let _ = fs::remove_dir_all(&data);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn a_profile_is_written_whole_or_not_at_all() {
        let data = card("atomic");
        let ania = create(&data, "Ania").unwrap();
        rename(&data, ania, "Anna").unwrap();
        let temporary = |e: io::Result<fs::DirEntry>| e.unwrap().file_name().to_string_lossy().ends_with(".tmp");
        assert!(!fs::read_dir(dir(&data, ania)).unwrap().any(temporary), "no temporary file left");
        assert_eq!(file(&data, ania), "name=Anna\nkey=ania\n");
        let _ = fs::remove_dir_all(&data);
    }
}
