//! The queue of unlocks waiting for RetroAchievements, a file shared by the game host, which adds
//! each unlock as it happens, synced before it is shown, and the program that owns the account, which
//! sends them and takes off what the server has. Both hold
//! queue.lock (an exclusive file lock) while they read or write it. A line:
//!
//!   USER<TAB>ACHIEVEMENT<TAB>HARDCORE<TAB>HASH<TAB>WHEN<TAB>CORE
//!
//! HARDCORE 1 or 0; WHEN in Unix seconds, 0 when the clock was not set; CORE the game host's core as
//! name/version, for the user agent the unlock is sent with.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

/// An unlock waiting to be sent.
#[derive(Clone, Debug, PartialEq)]
pub struct Unlock {
    pub user: String,
    pub achievement: u32,
    pub hardcore: bool,
    pub hash: String,
    pub when: u64,
    pub core: String,
}

impl Unlock {
    pub fn line(&self) -> String {
        let h = if self.hardcore { 1 } else { 0 };
        format!("{}\t{}\t{h}\t{}\t{}\t{}\n", self.user, self.achievement, self.hash, self.when, self.core)
    }

    pub fn parse(line: &str) -> Option<Unlock> {
        let f: Vec<&str> = line.trim_end_matches('\n').split('\t').collect();
        let [user, achievement, hardcore, hash, when, core] = f[..] else { return None };
        Some(Unlock {
            user: user.to_owned(),
            achievement: achievement.parse().ok()?,
            hardcore: hardcore == "1",
            hash: hash.to_owned(),
            when: when.parse().unwrap_or(0),
            core: core.to_owned(),
        })
    }
}

/// queue.lock held, until this goes.
pub struct Lock {
    _file: File,
}

pub fn lock(dir: &Path) -> io::Result<Lock> {
    fs::create_dir_all(dir)?;
    let file = OpenOptions::new().create(true).append(true).open(dir.join("queue.lock"))?;
    file.lock()?;
    Ok(Lock { _file: file })
}

/// The queue's unlocks, and its lines that are not one (kept as they are when the queue is written
/// again). The caller holds the lock.
pub fn read(dir: &Path, _held: &Lock) -> io::Result<(Vec<Unlock>, Vec<String>)> {
    let text = match fs::read_to_string(dir.join("queue")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        other => other?,
    };
    let (mut ok, mut raw) = (Vec::new(), Vec::new());
    for line in text.lines().filter(|l| !l.is_empty()) {
        match Unlock::parse(line) {
            Some(u) => ok.push(u),
            None => raw.push(format!("{line}\n")),
        }
    }
    Ok((ok, raw))
}

/// Adds an unlock, on the card before it returns.
pub fn enqueue(dir: &Path, unlock: &Unlock) -> io::Result<()> {
    let _held = lock(dir)?;
    let mut file = OpenOptions::new().create(true).append(true).open(dir.join("queue"))?;
    file.write_all(unlock.line().as_bytes())?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_back_and_forth() {
        let dir = std::env::temp_dir().join(format!("cheevos-queue-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let u = Unlock { user: "Player".into(), achievement: 11, hardcore: false, hash: "abc".into(), when: 5, core: "nes/0.1.0".into() };
        enqueue(&dir, &u).unwrap();
        enqueue(&dir, &Unlock { achievement: 12, hardcore: true, ..u.clone() }).unwrap();
        fs::write(dir.join("queue"), fs::read_to_string(dir.join("queue")).unwrap() + "garbage\n").unwrap();
        let held = lock(&dir).unwrap();
        let (ok, raw) = read(&dir, &held).unwrap();
        assert_eq!(ok.len(), 2);
        assert_eq!(ok[0], u);
        assert!(ok[1].hardcore);
        assert_eq!(raw, ["garbage\n"]);
        assert_eq!(Unlock::parse(&u.line()), Some(u));
        fs::remove_dir_all(&dir).unwrap();
    }
}
