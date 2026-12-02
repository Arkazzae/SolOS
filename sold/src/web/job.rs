//! A long task from the page: sold's own commands (box art, the games known again, the saves sent to the
//! cloud, RetroAchievements), one at a time, the page asking how far it got. What changes the games the
//! frontend then reads again ("hidden": it reads the card).

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use super::{Answer, Web, q, say};

#[derive(Default)]
pub(super) struct Job {
    kind: String,
    running: bool,
    /// How far: item i of n.
    i: u64,
    n: u64,
    /// Its last line, what the page says when it ends; or what went wrong.
    said: String,
    failed: bool,
    /// The RetroAchievements account is being logged in or out (Account).
    account: bool,
}

/// The commands, and whether what they change is the frontend's to read again.
const JOBS: [(&str, &[&str], bool); 5] = [
    ("covers", &["covers", "boxart"], true),
    ("games", &["games"], true),
    ("sync", &["cloud", "sync"], false),
    ("rafetch", &["ra", "fetch"], true),
    ("rasend", &["ra", "send"], false),
];

/// "cover 3 40", "game 3 40", "fetch 3 40": the numbers, from a progress line.
fn progress(line: &str) -> Option<(u64, u64)> {
    let mut f = line.split(' ');
    if !["cover", "game", "fetch"].contains(&f.next()?) {
        return None;
    }
    Some((f.next()?.parse().ok()?, f.next()?.parse().ok()?))
}

/// The tasks that work for the logged-in RetroAchievements account: they read it once, at their start.
fn for_account(kind: &str) -> bool {
    matches!(kind, "rafetch" | "rasend")
}

const BUSY: &str = "Konsola jest teraz zajęta innym zadaniem";

/// A login or logout of the RetroAchievements account in progress. While one task of the account runs, no other
/// account is let in: it would go on writing points, history and unlocks for the last one. And while this is held
/// no such task starts.
pub(super) struct Account(Arc<Mutex<Job>>);

impl Account {
    pub(super) fn change(web: &Web) -> Result<Account, (u16, String)> {
        let mut job = web.job.lock().unwrap();
        if job.account || (job.running && for_account(&job.kind)) {
            return Err((409, BUSY.into()));
        }
        job.account = true;
        Ok(Account(web.job.clone()))
    }
}

impl Drop for Account {
    fn drop(&mut self) {
        self.0.lock().unwrap().account = false;
    }
}

pub(super) fn start(web: &Web, form: &BTreeMap<String, String>) -> Answer {
    let kind = form.get("kind").map_or("", String::as_str);
    let &(kind, args, reread) = JOBS.iter().find(|(k, ..)| *k == kind).ok_or((400, "Nie ma takiego zadania".to_owned()))?;
    {
        let mut job = web.job.lock().unwrap();
        if job.running || (job.account && for_account(kind)) {
            return Err((409, BUSY.into()));
        }
        *job = Job { kind: kind.into(), running: true, account: job.account, ..Job::default() };
    }
    let (job, lists) = (web.job.clone(), web.lists.clone());
    std::thread::spawn(move || run(kind, args, reread, &job, &lists));
    Ok("{}".into())
}

fn run(kind: &str, args: &[&str], reread: bool, job: &Arc<Mutex<Job>>, lists: &Arc<Mutex<()>>) {
    // Writing the games' tables is this task's whole work: a change to what they are written from waits for it.
    let held = (kind == "games").then(|| lists.lock().unwrap());
    let exe = std::env::current_exe().map_err(|e| e.to_string());
    let child = exe.and_then(|e| {
        super::sold_command(e).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| e.to_string())
    });
    let (status, why) = match child {
        Ok(mut child) => {
            let out = child.stdout.take();
            let err = child.stderr.take();
            let errs = std::thread::spawn(move || {
                let mut text = String::new();
                if let Some(err) = err {
                    for line in BufReader::new(err).lines().map_while(Result::ok) {
                        text = line;
                    }
                }
                text
            });
            for line in out.into_iter().flat_map(|out| BufReader::new(out).lines().map_while(Result::ok)) {
                let mut job = job.lock().unwrap();
                match progress(&line) {
                    Some((i, n)) => (job.i, job.n) = (i, n),
                    None => job.said = line,
                }
            }
            (child.wait().is_ok_and(|s| s.success()), errs.join().unwrap_or_default())
        }
        Err(why) => (false, why),
    };
    drop(held);
    // The others take minutes and read the lists at their start: the tables written again hold what changed since.
    if reread && kind != "games" {
        let _held = lists.lock().unwrap();
        let _ = super::run_sold(&["games"]);
    }
    let mut job = job.lock().unwrap();
    job.running = false;
    if !status {
        job.failed = true;
        job.said = why.trim_start_matches("sold: ").to_owned();
    }
    drop(job);
    if reread {
        say("hidden");
    }
}

pub(super) fn state(web: &Web) -> String {
    let job = web.job.lock().unwrap();
    format!(
        "{{\"kind\":{},\"running\":{},\"i\":{},\"n\":{},\"said\":{},\"failed\":{}}}",
        q(&job.kind),
        job.running,
        job.i,
        job.n,
        q(&job.said),
        job.failed
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running(web: &Web, kind: &str) {
        *web.job.lock().unwrap() = Job { kind: kind.into(), running: true, ..Job::default() };
    }

    fn form(kind: &str) -> BTreeMap<String, String> {
        [("kind".to_owned(), kind.to_owned())].into()
    }

    /// A login or logout waits for the task that works for the account, and the task for the login.
    #[test]
    fn the_account_is_not_changed_while_its_tasks_run() {
        let web = Web::new("1234".into(), std::path::PathBuf::new());
        for kind in ["rafetch", "rasend"] {
            running(&web, kind);
            assert_eq!(Account::change(&web).err().map(|e| e.0), Some(409), "{kind}");
        }
        // The page's login and logout are refused the same.
        running(&web, "rasend");
        let who: BTreeMap<String, String> = [("user".into(), "Player".into()), ("password".into(), "secret".into())].into();
        assert_eq!(crate::web::ra_login(&web, &who).unwrap_err().0, 409);
        assert_eq!(crate::web::ra_logout(&web).unwrap_err().0, 409);
        // Another task does not use the account.
        running(&web, "covers");
        let held = Account::change(&web).unwrap();
        assert_eq!(Account::change(&web).err().map(|e| e.0), Some(409), "two changes at once");
        // The task running is refused, whatever is running, and the changing goes on.
        assert_eq!(start(&web, &form("rafetch")).unwrap_err().0, 409);
        assert!(web.job.lock().unwrap().account);
        web.job.lock().unwrap().running = false;
        assert_eq!(start(&web, &form("rasend")).unwrap_err().0, 409, "no task of the account starts meanwhile");
        assert_eq!(start(&web, &form("nothing")).unwrap_err().0, 400);
        drop(held);
        assert!(Account::change(&web).is_ok());
    }

    #[test]
    fn progress_lines_are_read() {
        assert_eq!(progress("cover 3 40"), Some((3, 40)));
        assert_eq!(progress("game 1 2"), Some((1, 2)));
        assert_eq!(progress("fetch 7 9"), Some((7, 9)));
        assert_eq!(progress("covers 3 40"), None);
        assert_eq!(progress("cover x y"), None);
    }
}
