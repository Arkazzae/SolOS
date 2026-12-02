//! The console's Wi-Fi, through sold's commands (sold/src/wifi.rs): the
//! networks in reach, joining one, whether one is joined; and the network's
//! other jobs, the saves synced with the cloud (cloud.rs) and the clock set
//! (ntp.rs). Each runs in a thread of its own, since a scan takes seconds and
//! joining half a minute;
//! what they answer comes back to the frame loop (App::passed) as Heard.
//! And the web panel (sold web, sold/src/web.rs) while the WebUI screen is
//! open: what it says happened comes back the same way, line by line.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::model::{Cec, NetAsk, Network};

/// What sold answered.
#[derive(Debug, PartialEq)]
pub enum Heard {
    /// The networks in reach, the strongest first.
    Networks(Vec<Network>),
    /// The network asked for is joined, at this address. The name travels with the answer: the screen may be
    /// on another network or another screen by the time it comes.
    Joined { net: String, ip: String },
    /// It was not: wrong-password, not-found, no-address, timeout; the network it was tried on.
    Failed { net: String, why: String },
    /// The network joined and the address, none with the radio off, or
    /// still joining.
    Status(Status),
    /// sold itself did not run or answered nothing it says.
    Broken(String),
    /// The saves were synced: how many went each way, or why not. A sync that failed on some saves has
    /// done the others, and says what it did before it fails: that is `partial`.
    Synced { after_game: bool, result: Result<Tally, String>, partial: Option<Tally> },
    /// The clock was set from the network, or not.
    Timed(Result<(), String>),
    /// The box art fetched: how many covers came and how many games libretro
    /// has none of, or why not.
    Covers(Result<(usize, usize), String>),
    /// The games' facts written (sold games): the card is read again.
    Games,
    /// The saves in conflict settled, the card's version kept or not; or why not.
    Resolved(Result<bool, String>),
    /// The tables' games for a text (sold games find), or why not.
    Found(Result<Vec<crate::model::Hit>, String>),
    /// Whether a TV answers over HDMI-CEC (sold cec status); None once it
    /// was asked to wake or sleep.
    Cec(Option<bool>),
    /// Each pad's charge in per cent, by its Bluetooth address (lowercase,
    /// as Input knows the pad), of those that tell it (sold pad battery).
    Battery(Vec<(String, u8)>),
    /// The card as a disk on a computer (sold usb disk).
    Disk(Disk),
    /// Logged in to RetroAchievements: the name as the server spells it and the points; or why not.
    RaLogin(Result<(String, u32), String>),
    /// Unlocks sent to RetroAchievements and how many still wait; or why none went.
    RaSent(Result<(usize, usize), String>),
    /// Who is logged in to RetroAchievements (name, points) and how many of their unlocks wait.
    RaStatus(Option<(String, u32)>, usize),
    /// The card's games' sets fetched: how many games have one and how many not; or why not.
    RaFetched(Result<(usize, usize), String>),
    /// A game's set for its page.
    RaSet { sys: &'static str, title: &'static str, set: RaSet },
    /// The account forgotten.
    RaOut,
    /// The web panel's news.
    Web(Web),
}

/// A game's set as sold keeps it (sold ra set): each achievement's title, description, points and whether it is
/// unlocked; a dump RetroAchievements has nothing for; one not asked of it yet.
#[derive(Debug, PartialEq)]
pub enum RaSet {
    Cheevos(Vec<(String, String, u32, bool)>),
    None,
    Unfetched,
}

/// What the web panel says happened (web.rs's lines).
#[derive(Debug, PartialEq)]
pub enum Web {
    /// Serving, at this address when it has one, with this code.
    Ready(Option<String>, String),
    /// A browser got in: "Safari · iPhone".
    Client(String),
    /// File I of N is coming.
    Upload(usize, usize, String),
    Progress(u32),
    /// A game is in its console's folder: the console, the file.
    Added(String, String),
    /// A disc's track, a file the console could not place (a BIOS it refuses: Sol needs none).
    Track(String),
    Unsorted(String),
    Removed(String, String),
    /// A game starred on the page or not: on, its console, its file.
    Fav(bool, String, String),
    /// The games hidden from the library changed (/data/hidden).
    Hidden,
    /// A system update is in the other slot; the console restarts into it.
    Updated(String),
    Linked,
    Unlinked,
    /// Logged in to RetroAchievements on the page (name, points), or out.
    Ra(Option<(String, u32)>),
    /// A switch of the settings changed on the page: its key, and 0 or 1.
    Set(String, usize),
    /// sold web stopped by itself, or never started.
    Ended,
}

/// What sold usb disk says: the disk offered, a computer took it, ejected
/// it or let go of the port (a desktop's "safely remove" cuts the port),
/// left the card unclean (not unmounted), the card checked and back in the
/// console; or it ended, and why when it failed.
#[derive(Debug, PartialEq)]
pub enum Disk {
    Ready,
    Attached,
    Ejected,
    Unplugged,
    Unclean,
    Back,
    Ended(Option<String>),
}

/// What a sync did (cloud.rs's last line).
#[derive(Debug, Default, PartialEq)]
pub struct Tally {
    pub sent: usize,
    pub fetched: usize,
    pub conflicts: usize,
}

#[derive(Debug, PartialEq)]
pub enum Status {
    Off,
    Searching,
    Connected(String, String),
}

/// A command that never runs twice at once: asked while it runs, it runs once more when it ends, so that what
/// happened after it started is read too. A batch of uploads asks for a scan of the card (and of the games'
/// achievement sets, which go to RetroAchievements) for every file.
#[derive(Debug, Default)]
struct Once {
    running: bool,
    again: bool,
}

impl Once {
    /// Whether to start the command now. If it runs already, it is marked to run once more.
    fn ask(&mut self) -> bool {
        if self.running {
            self.again = true;
            return false;
        }
        self.running = true;
        true
    }

    /// The run ended: whether it is to run once more. If not, the next ask starts it.
    fn ended(&mut self) -> bool {
        self.running = std::mem::take(&mut self.again);
        self.running
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How long a `sold wifi join` told to stop has to put the network back (it takes half a second, five at the
/// most) before it is killed outright.
const JOIN_GRACE: Duration = Duration::from_secs(5);

/// The `sold wifi join` that was started last: its child, to be stopped when the join is given up or another one
/// starts (two on one wpa_supplicant undo each other, and the first one's late failure would end the second
/// attempt); when it was told to, as the time by which it is killed, for its thread to say nothing then and to
/// do the killing; and whether the thread has seen it end.
struct Joining {
    child: Arc<Mutex<Child>>,
    killed_after: Arc<Mutex<Option<Instant>>>,
    ended: Arc<AtomicBool>,
}

pub struct Net {
    sold: PathBuf,
    to: Sender<(u32, Heard)>,
    from: Receiver<(u32, Heard)>,
    /// The commands still running, and the answers not yet taken.
    busy: Arc<AtomicUsize>,
    /// sold games and sold ra fetch, each one at a time.
    games: Arc<Mutex<Once>>,
    fetch: Arc<Mutex<Once>>,
    join: Option<Joining>,
    /// The join told to stop, until its sold has gone, and the join that waits for that: sold puts the network
    /// back as it stops, which must not meet a new join's changes.
    stopping: Option<Joining>,
    next_join: Option<NetAsk>,
    /// How long a join told to stop has before it is killed.
    grace: Duration,
    /// sold web while it runs, and how many were started: what an earlier
    /// one says once stopped is not news.
    web: Option<(Child, ChildStdin)>,
    serial: u32,
    /// sold usb disk's input while it runs: closed, it gives the card back.
    disk: Option<ChildStdin>,
}

impl Net {
    pub fn new(sold: &Path) -> Net {
        let (to, from) = channel();
        let (busy, games, fetch) = Default::default();
        let (join, stopping, next_join, grace) = (None, None, None, JOIN_GRACE);
        Net { sold: sold.to_owned(), to, from, busy, games, fetch, join, stopping, next_join, grace, web: None, serial: 0, disk: None }
    }

    pub fn serving(&self) -> bool {
        self.web.is_some()
    }

    /// Starts the web panel; false when it could not be.
    pub fn serve(&mut self) -> bool {
        self.serial += 1;
        let (serial, to) = (self.serial, self.to.clone());
        let child = Command::new(&self.sold).arg("web").stdin(Stdio::piped()).stdout(Stdio::piped()).spawn();
        let mut child = match child {
            Ok(child) => child,
            Err(e) => {
                eprintln!("solui: sold web: {e}");
                return false;
            }
        };
        let (Some(out), Some(input)) = (child.stdout.take(), child.stdin.take()) else { return false };
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                if let Some(news) = web(&line)
                    && to.send((serial, Heard::Web(news))).is_err()
                {
                    return;
                }
            }
            let _ = to.send((serial, Heard::Web(Web::Ended)));
        });
        self.web = Some((child, input));
        true
    }

    /// Offers the card to a computer as a disk; false when it could not be.
    pub fn disk(&mut self) -> bool {
        let mut command = Command::new(&self.sold);
        command.args(["usb", "disk"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => {
                eprintln!("solui: sold usb disk: {e}");
                return false;
            }
        };
        let (Some(out), Some(input)) = (child.stdout.take(), child.stdin.take()) else { return false };
        let to = self.to.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(out).lines().map_while(Result::ok) {
                let news = match line.trim() {
                    "ready" => Disk::Ready,
                    "attached" => Disk::Attached,
                    "ejected" => Disk::Ejected,
                    "unplugged" => Disk::Unplugged,
                    "unclean" => Disk::Unclean,
                    "back" => Disk::Back,
                    _ => continue,
                };
                if to.send((0, Heard::Disk(news))).is_err() {
                    return;
                }
            }
            let failed = child.wait_with_output().ok().filter(|o| !o.status.success());
            let why = failed.map(|o| String::from_utf8_lossy(&o.stderr).trim().trim_start_matches("sold: ").to_owned());
            let _ = to.send((0, Heard::Disk(Disk::Ended(why))));
        });
        self.disk = Some(input);
        true
    }

    /// Takes the card back: sold usb disk's input closed, it unshares and
    /// mounts the card, says so and ends.
    pub fn stop_disk(&mut self) {
        self.disk = None;
    }

    /// Stops the web panel: its input closed, it exits; it is waited for
    /// off the frame loop.
    pub fn stop(&mut self) {
        if let Some((mut child, input)) = self.web.take() {
            drop(input);
            std::thread::spawn(move || child.wait());
        }
    }

    /// Runs what the screens asked for, each in its own thread (sold games and sold ra fetch one at a time, Once).
    pub fn ask(&mut self, ask: NetAsk) {
        // The password on sold's input, never on its command line.
        if let NetAsk::RaLogin { user, pass } = &ask {
            let (sold, to, serial) = (self.sold.clone(), self.to.clone(), self.serial);
            let (user, pass) = (user.clone(), pass.clone());
            self.busy.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let run = || -> std::io::Result<std::process::Output> {
                    let mut child = Command::new(&sold)
                        .args(["ra", "login", &user])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .stderr(Stdio::piped())
                        .spawn()?;
                    if let Some(mut input) = child.stdin.take() {
                        use std::io::Write;
                        input.write_all(format!("{pass}\n").as_bytes())?;
                    }
                    child.wait_with_output()
                };
                let result = match run() {
                    Ok(out) if out.status.success() => {
                        let out = String::from_utf8_lossy(&out.stdout);
                        let last = out.lines().last().unwrap_or("");
                        last.strip_prefix("ra ").and_then(ra_account).ok_or_else(|| format!("sold ra login: {last}"))
                    }
                    Ok(out) => Err(String::from_utf8_lossy(&out.stderr).trim().trim_start_matches("sold: ").to_owned()),
                    Err(e) => Err(e.to_string()),
                };
                let _ = to.send((serial, Heard::RaLogin(result)));
            });
            return;
        }
        if matches!(ask, NetAsk::Join(..) | NetAsk::GiveUpJoin) {
            self.stop_join();
            self.next_join = Some(ask).filter(|ask| matches!(ask, NetAsk::Join(..)));
            self.start_join();
            return;
        }
        // Settling conflicts is a command a save.
        if let NetAsk::Resolve { paths, keep_local } = &ask {
            let which = if *keep_local { "local" } else { "cloud" };
            let runs: Vec<Vec<String>> = paths.iter().map(|p| vec!["cloud".into(), "resolve".into(), p.clone(), which.into()]).collect();
            let (sold, to, serial, keep_local) = (self.sold.clone(), self.to.clone(), self.serial, *keep_local);
            self.busy.fetch_add(1, Ordering::SeqCst);
            std::thread::spawn(move || {
                let mut result = Ok(keep_local);
                for args in runs {
                    match Command::new(&sold).args(&args).output() {
                        Ok(out) if out.status.success() => {}
                        Ok(out) => result = Err(String::from_utf8_lossy(&out.stderr).trim().trim_start_matches("sold: ").to_owned()),
                        Err(e) => result = Err(e.to_string()),
                    }
                }
                let _ = to.send((serial, Heard::Resolved(result)));
            });
            return;
        }
        let args: Vec<String> = match &ask {
            NetAsk::Scan => vec!["wifi".into(), "scan".into()],
            NetAsk::Join(..) | NetAsk::GiveUpJoin => unreachable!("run above"),
            NetAsk::Status => vec!["wifi".into(), "status".into()],
            NetAsk::Sync { after_game: false } => vec!["cloud".into(), "sync".into()],
            NetAsk::Sync { after_game: true } => vec!["cloud".into(), "sync".into(), "--after-game".into()],
            NetAsk::Time => vec!["time".into()],
            // What a game's page shows of it, frames of play aside for now; the logos are nowhere yet.
            NetAsk::Covers => ["covers", "boxart", "title"].map(String::from).to_vec(),
            NetAsk::Games => vec!["games".into()],
            NetAsk::Resolve { .. } => unreachable!("run above"),
            NetAsk::Find { sys, text } => {
                ["games", "find", sys].into_iter().map(String::from).chain(text.split_whitespace().map(String::from)).collect()
            }
            NetAsk::Choose { sys, stem, name: Some(name) } => vec!["games".into(), "choose".into(), sys.clone(), stem.clone(), name.clone()],
            NetAsk::Choose { sys, stem, name: None } => vec!["games".into(), "forget".into(), sys.clone(), stem.clone()],
            NetAsk::Cec(cec) => cec_args(*cec),
            NetAsk::Battery => vec!["pad".into(), "battery".into()],
            NetAsk::RaLogin { .. } => unreachable!("run above"),
            NetAsk::RaSend => vec!["ra".into(), "send".into()],
            NetAsk::RaStatus => vec!["ra".into(), "status".into()],
            NetAsk::RaFetch => vec!["ra".into(), "fetch".into()],
            NetAsk::RaSet { sys, file, .. } => vec!["ra".into(), "set".into(), (*sys).into(), file.display().to_string()],
            NetAsk::RaLogout => vec!["ra".into(), "logout".into()],
        };
        let once = match ask {
            NetAsk::Games => Some(Arc::clone(&self.games)),
            NetAsk::RaFetch => Some(Arc::clone(&self.fetch)),
            _ => None,
        };
        if once.as_ref().is_some_and(|once| !lock(once).ask()) {
            return;
        }
        let (sold, to, serial, busy) = (self.sold.clone(), self.to.clone(), self.serial, Arc::clone(&self.busy));
        busy.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            loop {
                let heard = match Command::new(&sold).args(&args).output() {
                    Ok(out) if out.status.success() => answer(&ask, &String::from_utf8_lossy(&out.stdout)),
                    Ok(out) => {
                        let why = String::from_utf8_lossy(&out.stderr).trim().trim_start_matches("sold: ").into();
                        failed_after(&ask, why, &String::from_utf8_lossy(&out.stdout))
                    }
                    Err(e) => failed(&ask, e.to_string()),
                };
                // Asked again meanwhile: counted before this answer goes, so the console is not idle between.
                let again = once.as_ref().is_some_and(|once| lock(once).ended());
                if again {
                    busy.fetch_add(1, Ordering::SeqCst);
                }
                let _ = to.send((serial, heard));
                if !again {
                    return;
                }
            }
        });
    }

    /// Starts the join that waits (next_join) once the one told to stop has gone.
    fn start_join(&mut self) {
        if self.stopping.as_ref().is_some_and(|join| !join.ended.load(Ordering::SeqCst)) {
            return;
        }
        self.stopping = None;
        if let Some(ask) = self.next_join.take() {
            self.join(ask);
        }
    }

    /// Joins a network. The child is kept, to be stopped (stop_join); the thread reads what it says and waits
    /// for it, and kills it if it was told to stop and has not gone by the end of its grace.
    fn join(&mut self, ask: NetAsk) {
        let NetAsk::Join(ssid, pass) = &ask else { return };
        let args: Vec<String> = ["wifi", "join", ssid].into_iter().chain(pass.as_deref()).map(String::from).collect();
        let spawned = Command::new(&self.sold).args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
        let mut child = match spawned {
            Ok(child) => child,
            Err(e) => {
                // Answered like any command that fails: by the frame loop's next look.
                self.busy.fetch_add(1, Ordering::SeqCst);
                let _ = self.to.send((self.serial, failed(&ask, e.to_string())));
                return;
            }
        };
        let (out, err) = (child.stdout.take(), child.stderr.take());
        let (child, killed_after, ended) = (Arc::new(Mutex::new(child)), Arc::new(Mutex::new(None)), Arc::new(AtomicBool::new(false)));
        let join = Joining { child: Arc::clone(&child), killed_after: Arc::clone(&killed_after), ended: Arc::clone(&ended) };
        self.join = Some(join);
        let (to, serial, busy) = (self.to.clone(), self.serial, Arc::clone(&self.busy));
        busy.fetch_add(1, Ordering::SeqCst);
        std::thread::spawn(move || {
            // Both pipes at once, as Command::output does: sold stops at a full one.
            let (stdout, stderr, status) = std::thread::scope(|scope| {
                let stdout = scope.spawn(move || read_all(out));
                let stderr = scope.spawn(move || read_all(err));
                // Waited for here: it is never left a zombie.
                let mut killed = false;
                let status = loop {
                    {
                        let mut child = lock(&child);
                        match child.try_wait() {
                            Ok(Some(status)) => break Ok(status),
                            Ok(None) => {}
                            Err(e) => break Err(e),
                        }
                        // Told to stop and still there at the end of its grace: killed outright.
                        if !killed && lock(&killed_after).is_some_and(|by| Instant::now() >= by) {
                            killed = true;
                            let _ = child.kill();
                        }
                    }
                    std::thread::sleep(Duration::from_millis(10));
                };
                (stdout.join().unwrap_or_default(), stderr.join().unwrap_or_default(), status)
            });
            // Given up: what it said (or the stopping made of it) is no one's news.
            let given_up = lock(&killed_after).is_some();
            ended.store(true, Ordering::SeqCst);
            if given_up {
                busy.fetch_sub(1, Ordering::SeqCst);
                return;
            }
            let heard = match status {
                Ok(status) if status.success() => answer(&ask, &String::from_utf8_lossy(&stdout)),
                Ok(_) => failed(&ask, String::from_utf8_lossy(&stderr).trim().trim_start_matches("sold: ").into()),
                Err(e) => failed(&ask, e.to_string()),
            };
            let _ = to.send((serial, heard));
        });
    }

    /// Gives up the join that runs: its sold is told to stop (SIGTERM), which makes it remove the network it
    /// added, choose the previous one again and save the configuration, and is killed only if it is still there
    /// after the grace. Nothing waits for it here: its thread does, and says nothing of the join.
    pub fn stop_join(&mut self) {
        let Some(join) = self.join.take() else { return };
        *lock(&join.killed_after) = Some(Instant::now() + self.grace);
        {
            let mut child = lock(&join.child);
            // Not yet waited for, so the pid is still its own.
            if matches!(child.try_wait(), Ok(None)) {
                // SAFETY: kill(2) on the pid of a child this process has not reaped touches no memory.
                unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
            }
        }
        self.stopping = Some(join);
    }

    /// What came back since the last call: the commands' answers, and the
    /// running web panel's news.
    pub fn heard(&mut self) -> Vec<Heard> {
        self.start_join();
        let mut heard = Vec::new();
        for (serial, h) in self.from.try_iter() {
            match h {
                Heard::Web(_) if serial != self.serial || self.web.is_none() => {}
                Heard::Web(_) => heard.push(h),
                Heard::Disk(Disk::Ended(_)) => {
                    self.disk = None;
                    heard.push(h);
                }
                Heard::Disk(_) => heard.push(h),
                h => {
                    self.busy.fetch_sub(1, Ordering::SeqCst);
                    heard.push(h);
                }
            }
        }
        heard
    }

    /// Whether an answer or news may still come.
    pub fn busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst) > 0 || self.web.is_some() || self.disk.is_some() || self.next_join.is_some()
    }
}

/// What a pipe holds until it closes.
fn read_all(pipe: Option<impl std::io::Read>) -> Vec<u8> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        let _ = pipe.read_to_end(&mut bytes);
    }
    bytes
}

/// sold's arguments for what the TV is asked.
pub fn cec_args(ask: Cec) -> Vec<String> {
    let args = match ask {
        Cec::Status => &["cec", "status"][..],
        Cec::Wake { input: false } => &["cec", "wake"],
        Cec::Wake { input: true } => &["cec", "wake", "--input"],
        Cec::Standby => &["cec", "standby"],
    };
    args.iter().map(|a| a.to_string()).collect()
}

/// The web panel's QR, which the TV shows to scan: the address with the
/// code in it, so the page gets in by itself. A PPM in /tmp, named by the
/// code, each module as many whole pixels as fit 200; its path and side.
pub fn qr(url: &str, code: &str) -> Option<(String, u32)> {
    let qr = qrcodegen::QrCode::encode_text(url, qrcodegen::QrCodeEcc::Medium).ok()?;
    let n = qr.size() as u32;
    let k = (200 / n).max(1);
    let side = n * k;
    let mut ppm = format!("P6\n{side} {side}\n255\n").into_bytes();
    for y in 0..side {
        for x in 0..side {
            // The mockup's QR: near-black modules on the card's near-white.
            let dark = qr.get_module((x / k) as i32, (y / k) as i32);
            ppm.extend_from_slice(if dark { &[0x0a, 0x0a, 0x0c] } else { &[0xfa, 0xfa, 0xf8] });
        }
    }
    let path = format!("/tmp/solui-qr-{code}.ppm");
    std::fs::write(&path, ppm).map_err(|e| eprintln!("solui: {path}: {e}")).ok()?;
    Some((path, side))
}

/// A line of sold web's.
fn web(line: &str) -> Option<Web> {
    let (what, rest) = line.split_once(' ').unwrap_or((line, ""));
    let two = || rest.split_once(' ').map(|(a, b)| (a.to_owned(), b.to_owned()));
    Some(match what {
        "ready" => {
            let (ip, code) = two()?;
            Web::Ready((ip != "-").then_some(ip), code)
        }
        "client" => Web::Client(rest.into()),
        "upload" => {
            let mut f = rest.splitn(3, ' ');
            Web::Upload(f.next()?.parse().ok()?, f.next()?.parse().ok()?, f.next()?.into())
        }
        "progress" => Web::Progress(rest.parse().ok()?),
        "added" => two().map(|(sys, file)| Web::Added(sys, file))?,
        "track" => Web::Track(rest.into()),
        "unsorted" => Web::Unsorted(rest.into()),
        "removed" => two().map(|(sys, file)| Web::Removed(sys, file))?,
        "fav" => {
            let mut f = rest.splitn(3, ' ');
            let on = f.next()? == "on";
            Web::Fav(on, f.next()?.into(), f.next()?.into())
        }
        "hidden" => Web::Hidden,
        "updated" => Web::Updated(rest.into()),
        "linked" => Web::Linked,
        "unlinked" => Web::Unlinked,
        "ra" => Web::Ra(ra_account(rest)),
        "set" => two().and_then(|(key, value)| Some(Web::Set(key, value.parse().ok()?)))?,
        _ => return None,
    })
}

/// sold ra set's lines: `cheevo ON POINTS TITLE<TAB>DESCRIPTION` for each, or noset or unfetched.
fn ra_set(out: &str) -> RaSet {
    if out.lines().any(|l| l == "noset") {
        return RaSet::None;
    }
    let cheevo = |line: &str| {
        let mut f = line.strip_prefix("cheevo ")?.splitn(3, ' ');
        let (on, points, rest) = (f.next()? == "1", f.next()?.parse().ok()?, f.next()?);
        let (title, about) = rest.split_once('\t').unwrap_or((rest, ""));
        Some((title.to_owned(), about.to_owned(), points, on))
    };
    let list: Vec<_> = out.lines().filter_map(cheevo).collect();
    if list.is_empty() { RaSet::Unfetched } else { RaSet::Cheevos(list) }
}

/// "USER POINTS" (sold ra's), None for "-".
fn ra_account(rest: &str) -> Option<(String, u32)> {
    let (user, points) = rest.trim().rsplit_once(' ')?;
    Some((user.to_owned(), points.parse().ok()?))
}

/// A command that failed, as what asked for it hears it.
fn failed(ask: &NetAsk, why: String) -> Heard {
    match *ask {
        NetAsk::Sync { after_game } => Heard::Synced { after_game, result: Err(why), partial: None },
        NetAsk::Time => Heard::Timed(Err(why)),
        NetAsk::Covers => Heard::Covers(Err(why)),
        NetAsk::Games => {
            eprintln!("solui: sold games: {why}");
            Heard::Games
        }
        NetAsk::Resolve { .. } => Heard::Resolved(Err(why)),
        NetAsk::Find { .. } => Heard::Found(Err(why)),
        // The card is read again all the same.
        NetAsk::Choose { .. } => {
            eprintln!("solui: sold games choose: {why}");
            Heard::Games
        }
        NetAsk::Battery => Heard::Battery(Vec::new()),
        NetAsk::RaSend => Heard::RaSent(Err(why)),
        NetAsk::RaFetch => Heard::RaFetched(Err(why)),
        // A TV that did not hear it is one to use with its remote.
        NetAsk::Cec(cec) => {
            eprintln!("solui: sold cec: {why}");
            Heard::Cec((cec == Cec::Status).then_some(false))
        }
        _ => Heard::Broken(why),
    }
}

/// What a sync's last line says (cloud.rs): the counts it names, none for one it does not.
fn tally(last: &str) -> Tally {
    let count = |what: &str| {
        let at = last.find(what)?;
        last[..at].trim_end().rsplit([' ', ',']).next()?.parse().ok()
    };
    Tally {
        sent: count(" sent").unwrap_or(0),
        fetched: count(" fetched").unwrap_or(0),
        conflicts: count(" in conflict").unwrap_or(0),
    }
}

/// A command that failed after it printed (a sync that could not do some of its saves prints what it did of the
/// others, and then fails), as what asked for it hears it.
fn failed_after(ask: &NetAsk, why: String, out: &str) -> Heard {
    match *ask {
        NetAsk::Sync { after_game } => {
            let last = out.lines().last().unwrap_or("");
            let partial = last.contains(" in conflict").then(|| tally(last));
            Heard::Synced { after_game, result: Err(why), partial }
        }
        _ => failed(ask, why),
    }
}

/// A command's output, by what it was (wifi.rs and cloud.rs print it).
fn answer(ask: &NetAsk, out: &str) -> Heard {
    let last = out.lines().last().unwrap_or("");
    match *ask {
        // The networks in reach, and which of them the console keeps (`saved SSID`).
        NetAsk::Scan => {
            let kept: Vec<&str> = out.lines().filter_map(|l| l.strip_prefix("saved ")).collect();
            let mark = |mut n: Network| {
                n.saved = kept.contains(&n.name.as_str());
                n
            };
            Heard::Networks(out.lines().filter_map(network).map(mark).collect())
        }
        // Not a command: Net::ask stops the join and runs nothing.
        NetAsk::GiveUpJoin => Heard::Broken("a join given up has no answer".into()),
        NetAsk::Join(ref net, _) => match last.split_once(' ') {
            Some(("connected", ip)) => Heard::Joined { net: net.clone(), ip: ip.into() },
            Some(("failed", why)) => Heard::Failed { net: net.clone(), why: why.into() },
            _ => Heard::Broken(format!("sold wifi join: {last}")),
        },
        // "sold: cloud: 2 sent, 1 fetched, 0 removed, 0 in conflict, 0 for the next sync"; with
        // saves.upload=manual after a game, nothing.
        NetAsk::Sync { after_game } => Heard::Synced { after_game, result: Ok(tally(last)), partial: None },
        NetAsk::Time => Heard::Timed(Ok(())),
        // "covers GOT MISSING", the last line.
        NetAsk::Covers => {
            let mut n = last.split(' ').skip(1).map(|n| n.parse().unwrap_or(0));
            Heard::Covers(Ok((n.next().unwrap_or(0), n.next().unwrap_or(0))))
        }
        NetAsk::Games => Heard::Games,
        NetAsk::Resolve { keep_local, .. } => Heard::Resolved(Ok(keep_local)),
        // "found NAME\tYEAR\tDEVELOPER\tPUBLISHER" a game, then "finds N".
        NetAsk::Find { .. } => Heard::Found(Ok(out
            .lines()
            .filter_map(|l| l.strip_prefix("found "))
            .map(|l| {
                let mut f = l.split('\t');
                let name = f.next().unwrap_or("").to_owned();
                let (year, dev) = (f.next().unwrap_or("").to_owned(), f.next().unwrap_or("").to_owned());
                crate::model::Hit { title: crate::games::title_of(&name), name, year, dev }
            })
            .collect())),
        NetAsk::Choose { .. } => Heard::Games,
        // "cec yes A.B.C.D" or "cec no".
        NetAsk::Cec(Cec::Status) => Heard::Cec(Some(last.starts_with("cec yes"))),
        NetAsk::Cec(_) => Heard::Cec(None),
        // "battery ADDRESS PERCENT" a pad, or "battery -".
        NetAsk::RaLogin { .. } => {
            last.strip_prefix("ra ").and_then(ra_account).map_or_else(|| Heard::RaLogin(Err(last.into())), |a| Heard::RaLogin(Ok(a)))
        }
        // "sent N LEFT".
        NetAsk::RaSend => match last.strip_prefix("sent ").and_then(|r| r.split_once(' ')) {
            Some((sent, left)) => Heard::RaSent(Ok((sent.parse().unwrap_or(0), left.trim().parse().unwrap_or(0)))),
            None => Heard::RaSent(Err(format!("sold ra send: {last}"))),
        },
        // "fetched SETS WITHOUT".
        NetAsk::RaFetch => match last.strip_prefix("fetched ").and_then(|r| r.split_once(' ')) {
            Some((with, without)) => Heard::RaFetched(Ok((with.parse().unwrap_or(0), without.trim().parse().unwrap_or(0)))),
            None => Heard::RaFetched(Err(format!("sold ra fetch: {last}"))),
        },
        NetAsk::RaSet { sys, title, .. } => Heard::RaSet { sys, title, set: ra_set(out) },
        NetAsk::RaLogout => Heard::RaOut,
        // "ra USER POINTS" or "ra -", then "queue N".
        NetAsk::RaStatus => {
            let account = out.lines().find_map(|l| l.strip_prefix("ra ")).and_then(ra_account);
            let queue = out.lines().find_map(|l| l.strip_prefix("queue ")).and_then(|n| n.trim().parse().ok()).unwrap_or(0);
            Heard::RaStatus(account, queue)
        }
        NetAsk::Battery => Heard::Battery(
            out.lines()
                .filter_map(|l| {
                    let (address, percent) = l.strip_prefix("battery ")?.split_once(' ')?;
                    Some((address.to_lowercase(), percent.trim().parse().ok()?))
                })
                .collect(),
        ),
        NetAsk::Status => match last.split(' ').collect::<Vec<_>>()[..] {
            ["off"] => Heard::Status(Status::Off),
            ["searching"] => Heard::Status(Status::Searching),
            // The network's name may have spaces; the address is last.
            ["connected", .., ip] => {
                let ssid = &last["connected ".len()..last.len() - ip.len() - 1];
                Heard::Status(Status::Connected(ssid.into(), ip.into()))
            }
            _ => Heard::Broken(format!("sold wifi status: {last}")),
        },
    }
}

/// `network SIGNAL SECURITY SSID`: the signal in dBm, as the 1 to 3 bars
/// the screen shows.
fn network(line: &str) -> Option<Network> {
    let mut f = line.splitn(4, ' ');
    let (Some("network"), Some(signal), Some(security), Some(name)) = (f.next(), f.next(), f.next(), f.next()) else {
        return None;
    };
    let signal: i32 = signal.parse().ok()?;
    let bars = match signal {
        -60.. => 3,
        -72..=-61 => 2,
        _ => 1,
    };
    Some(Network { name: name.into(), bars, open: security == "open", saved: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tests that write a script and run it one at a time: a process another test starts at that moment
    /// holds the script open for writing, and running it then fails with "text file busy".
    static SCRIPTS: Mutex<()> = Mutex::new(());

    #[test]
    fn answers_read() {
        let scan = "network -48 wpa Dom\nnetwork -66 open Kawiarnia z wifi\nnetwork -80 wpa Sąsiedzi\nsaved Sąsiedzi\n";
        let Heard::Networks(nets) = answer(&NetAsk::Scan, scan) else { panic!() };
        let seen: Vec<_> = nets.iter().map(|n| (n.name.as_str(), n.bars, n.open, n.saved)).collect();
        assert_eq!(seen, [("Dom", 3, false, false), ("Kawiarnia z wifi", 2, true, false), ("Sąsiedzi", 1, false, true)]);
        let join = NetAsk::Join("Dom".into(), None);
        let on_dom = Heard::Joined { net: "Dom".into(), ip: "192.168.1.42".into() };
        assert_eq!(answer(&join, "joining\nconnected 192.168.1.42\n"), on_dom);
        let refused = |why: &str| Heard::Failed { net: "Dom".into(), why: why.into() };
        assert_eq!(answer(&join, "joining\nfailed wrong-password\n"), refused("wrong-password"));
        assert_eq!(answer(&join, "failed bad-password\n"), refused("bad-password"));
        let joined = Status::Connected("Dom 5G".into(), "10.0.0.7".into());
        assert_eq!(answer(&NetAsk::Status, "connected Dom 5G 10.0.0.7\n"), Heard::Status(joined));
        assert_eq!(answer(&NetAsk::Status, "searching\n"), Heard::Status(Status::Searching));
        assert_eq!(answer(&NetAsk::Status, "off\n"), Heard::Status(Status::Off));
        let two = "battery 44:16:22:6b:3a:0e 81\nbattery 98:7a:14:00:11:22 12\n";
        let charges = vec![("44:16:22:6b:3a:0e".into(), 81), ("98:7a:14:00:11:22".into(), 12)];
        assert_eq!(answer(&NetAsk::Battery, two), Heard::Battery(charges));
        assert_eq!(answer(&NetAsk::Battery, "battery -\n"), Heard::Battery(Vec::new()));
        let sync = NetAsk::Sync { after_game: true };
        let line = "sold: cloud: 2 sent, 1 fetched, 0 removed, 3 in conflict, 0 for the next sync\n";
        let tally = Tally { sent: 2, fetched: 1, conflicts: 3 };
        assert_eq!(answer(&sync, line), Heard::Synced { after_game: true, result: Ok(tally), partial: None });
        let manual = answer(&sync, "sold: saves.upload=manual, nothing sent\n");
        assert_eq!(manual, Heard::Synced { after_game: true, result: Ok(Tally::default()), partial: None });
        assert_eq!(answer(&NetAsk::Covers, "cover 1 2\ncover 2 2\ncovers 1 1\n"), Heard::Covers(Ok((1, 1))));
        let find = NetAsk::Find { sys: "nes".into(), text: "tetris".into() };
        let Heard::Found(Ok(hits)) = answer(&find, "found Tetris (USA)\t1989\tTengen\tTengen\nfound Tetris (USA)\t1989\tNintendo\tNintendo\nfinds 2\n") else { panic!() };
        let seen: Vec<_> = hits.iter().map(|h| (h.title.as_str(), h.year.as_str(), h.dev.as_str())).collect();
        assert_eq!(seen, [("Tetris", "1989", "Tengen"), ("Tetris", "1989", "Nintendo")]);
        let refused = failed(&NetAsk::Sync { after_game: false }, "the cloud is not linked".into());
        assert_eq!(refused, Heard::Synced { after_game: false, result: Err("the cloud is not linked".into()), partial: None });
    }

    /// A sync with a save that fails does the others, prints its tally (with the count of the failed) and
    /// exits non-zero: it is a failure, and the tally is not lost.
    #[test]
    fn a_sync_that_failed_on_some_saves_still_tells_what_it_did() {
        let sync = NetAsk::Sync { after_game: false };
        let out = "sold: cloud: 2 sent, 1 fetched, 0 removed, 3 in conflict, 1 for the next sync, 2 failed\n";
        let why = "cloud: gba/Advance Wars/save: 500\nsold: 2 saves could not be synced, the others are done (first: x)".to_owned();
        let tally = Tally { sent: 2, fetched: 1, conflicts: 3 };
        assert_eq!(
            failed_after(&sync, why.clone(), out),
            Heard::Synced { after_game: false, result: Err(why.clone()), partial: Some(tally) }
        );
        // The cloud did not answer at all: no tally, as sold prints none then.
        let silent = failed_after(&sync, "could not connect".into(), "");
        assert_eq!(silent, Heard::Synced { after_game: false, result: Err("could not connect".into()), partial: None });
        let manual = failed_after(&sync, "x".into(), "sold: saves.upload=manual, nothing sent\n");
        assert_eq!(manual, Heard::Synced { after_game: false, result: Err("x".into()), partial: None });
        // Another command's failure is as before.
        assert_eq!(failed_after(&NetAsk::Time, "no".into(), out), Heard::Timed(Err("no".into())));
    }

    /// The same through a sold that prints and then fails, as cloud.rs's sync does.
    #[test]
    fn a_sold_that_prints_and_fails_is_heard_with_both() {
        use std::os::unix::fs::PermissionsExt;
        let _scripts = lock(&SCRIPTS);
        let dir = std::env::temp_dir().join(format!("solui-partial-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sold = dir.join("sold");
        let script = "#!/bin/sh\necho 'sold: cloud: 1 sent, 0 fetched, 0 removed, 2 in conflict, 0 for the next sync, 1 failed'\n\
                      echo 'sold: cloud: gba/X/save: boom' >&2\n\
                      echo 'sold: 1 saves could not be synced, the others are done (first: gba/X/save: boom)' >&2\nexit 1\n";
        std::fs::write(&sold, script).unwrap();
        std::fs::set_permissions(&sold, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut net = Net::new(&sold);
        net.ask(NetAsk::Sync { after_game: true });
        let news = heard_to_the_end(&mut net);
        let why = "cloud: gba/X/save: boom\nsold: 1 saves could not be synced, the others are done (first: gba/X/save: boom)";
        let partial = Some(Tally { sent: 1, fetched: 0, conflicts: 2 });
        assert_eq!(news, [Heard::Synced { after_game: true, result: Err(why.into()), partial }]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_lines_read() {
        assert_eq!(web("ready 192.168.1.42 0715"), Some(Web::Ready(Some("192.168.1.42".into()), "0715".into())));
        assert_eq!(web("ready - 0715"), Some(Web::Ready(None, "0715".into())));
        assert_eq!(web("client Safari · iPhone"), Some(Web::Client("Safari · iPhone".into())));
        let up = Web::Upload(2, 3, "Crash Bandicoot (USA).chd".into());
        assert_eq!(web("upload 2 3 Crash Bandicoot (USA).chd"), Some(up));
        assert_eq!(web("progress 45"), Some(Web::Progress(45)));
        assert_eq!(web("added snes Chrono Trigger (USA).sfc"), Some(Web::Added("snes".into(), "Chrono Trigger (USA).sfc".into())));
        assert_eq!(web("linked"), Some(Web::Linked));
        assert_eq!(web("set tv.wake 0"), Some(Web::Set("tv.wake".into(), 0)));
        assert_eq!(web("ra arkazz 1240"), Some(Web::Ra(Some(("arkazz".into(), 1240)))));
        assert_eq!(web("ra -"), Some(Web::Ra(None)));
        assert_eq!(answer(&NetAsk::RaSend, "sent 2 1\n"), Heard::RaSent(Ok((2, 1))));
        assert_eq!(ra_set("cheevo 1 10 First one\tDo it\ncheevo 0 5 Second\t\ncheevos 2\n"), RaSet::Cheevos(vec![
            ("First one".into(), "Do it".into(), 10, true),
            ("Second".into(), String::new(), 5, false),
        ]));
        assert_eq!(ra_set("noset\n"), RaSet::None);
        assert_eq!(ra_set("unfetched\n"), RaSet::Unfetched);
        assert_eq!(answer(&NetAsk::RaFetch, "fetch 1 2\nfetch 2 2\nfetched 1 1\n"), Heard::RaFetched(Ok((1, 1))));
        assert_eq!(answer(&NetAsk::RaStatus, "ra arkazz 10\nqueue 3\n"), Heard::RaStatus(Some(("arkazz".into(), 10)), 3));
        assert_eq!(answer(&NetAsk::RaStatus, "ra -\nqueue 0\n"), Heard::RaStatus(None, 0));
        assert_eq!(web("fav on snes Chrono Trigger (USA).sfc"), Some(Web::Fav(true, "snes".into(), "Chrono Trigger (USA).sfc".into())));
        // The cloud's own words on the same output.
        assert_eq!(web("sold: linked to https://x as y"), None);
    }

    #[test]
    fn a_command_asked_while_it_runs_runs_once_more() {
        let mut once = Once::default();
        assert!(once.ask());
        // Three more uploads while the scan runs: one more scan, not three.
        assert!(!once.ask() && !once.ask() && !once.ask());
        assert!(once.ended(), "the last of them is followed by a run");
        assert!(!once.ended(), "and nothing is asked after that one");
        // Free again: the next ask runs at once.
        assert!(once.ask() && !once.ask());
    }

    /// A batch of uploads asks for a scan of the card for every file, and for a fetch of the sets for every
    /// scan: sold runs each of them once at a time, and once more after the last ask.
    #[test]
    fn a_batch_of_asks_runs_sold_twice_not_five_times() {
        let _scripts = lock(&SCRIPTS);
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("solui-once-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (sold, log) = (dir.join("sold"), dir.join("log"));
        // Each run notes its start and its end, takes a while, and answers as sold does.
        let script = format!(
            "#!/bin/sh\necho \"start $*\" >> {0}\nsleep 0.4\necho \"end $*\" >> {0}\n[ \"$1\" = ra ] && echo fetched 3 1\nexit 0\n",
            log.display()
        );
        std::fs::write(&sold, script).unwrap();
        std::fs::set_permissions(&sold, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut net = Net::new(&sold);
        for _ in 0..5 {
            net.ask(NetAsk::Games);
            net.ask(NetAsk::RaFetch);
        }
        let mut news = Vec::new();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while net.busy() && std::time::Instant::now() < until {
            news.extend(net.heard());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        news.extend(net.heard());
        let games = news.iter().filter(|h| **h == Heard::Games).count();
        let sets = news.iter().filter(|h| **h == Heard::RaFetched(Ok((3, 1)))).count();
        assert_eq!((games, sets, news.len()), (2, 2, 4));
        // Never two of the same kind at once; the second run starts after the last ask, once the first ended.
        let log = std::fs::read_to_string(&log).unwrap();
        for kind in ["games", "ra fetch"] {
            let lines: Vec<&str> = log.lines().filter(|l| l.ends_with(kind)).collect();
            let kinds: Vec<&str> = lines.iter().map(|l| l.split(' ').next().unwrap()).collect();
            assert_eq!(kinds, ["start", "end", "start", "end"], "{kind}: {log}");
        }
        assert!(!net.busy());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fake sold whose join to "Slow" never ends but, told to stop (SIGTERM), writes "cleaned" and ends with an
    /// error, as sold puts the network back; whose join to "Deaf" ignores it; and whose other joins answer at
    /// once. Every start and end goes in the log, and the pid of a join that does not end in a file.
    fn joining_sold(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(dir).unwrap();
        let (sold, log, pid) = (dir.join("sold"), dir.join("log"), dir.join("pid"));
        let script = format!(
            "#!/bin/sh\necho \"start $*\" >> {log}\n\
             if [ \"$3\" = Slow ]; then echo $$ > {pid}; trap 'echo cleaned >> {log}; exit 1' TERM; while :; do sleep 0.05; done; fi\n\
             if [ \"$3\" = Deaf ]; then echo $$ > {pid}; trap '' TERM; while :; do sleep 0.05; done; fi\n\
             echo \"end $*\" >> {log}\necho joining\necho connected 10.0.0.9\n",
            log = log.display(),
            pid = pid.display()
        );
        std::fs::write(&sold, script).unwrap();
        std::fs::set_permissions(&sold, std::fs::Permissions::from_mode(0o755)).unwrap();
        (sold, log, pid)
    }

    /// Waits for a file to have a line, and gives it.
    fn started(path: &Path, text: &str) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !std::fs::read_to_string(path).is_ok_and(|log| log.contains(text)) {
            assert!(std::time::Instant::now() < until, "sold never started: {text}");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// What the net says until it has nothing running (at most ten seconds).
    fn heard_to_the_end(net: &mut Net) -> Vec<Heard> {
        let mut news = Vec::new();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while net.busy() && std::time::Instant::now() < until {
            news.extend(net.heard());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        news.extend(net.heard());
        news
    }

    /// Another join starts while one runs: the first sold is told to stop and gets to put the network back,
    /// the second starts only when it has gone, and the second one is the only answer.
    #[test]
    fn a_second_join_waits_for_the_first_to_clean_up() {
        let _scripts = lock(&SCRIPTS);
        let dir = std::env::temp_dir().join(format!("solui-join-{}", std::process::id()));
        let (sold, log, pid) = joining_sold(&dir);
        let mut net = Net::new(&sold);
        net.ask(NetAsk::Join("Slow".into(), Some("zlehaslo".into())));
        started(&log, "start wifi join Slow");
        started(&pid, "\n");
        let pid = std::fs::read_to_string(&pid).unwrap().trim().to_owned();
        net.ask(NetAsk::Join("Fast".into(), None));
        assert!(net.busy(), "the second join waits");
        let news = heard_to_the_end(&mut net);
        assert_eq!(news, [Heard::Joined { net: "Fast".into(), ip: "10.0.0.9".into() }]);
        assert!(!net.busy());
        assert!(!Path::new(&format!("/proc/{pid}")).exists(), "the first sold was left running or a zombie");
        let log = std::fs::read_to_string(&log).unwrap();
        assert_eq!(log, "start wifi join Slow zlehaslo\ncleaned\nstart wifi join Fast\nend wifi join Fast\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// B on a join that runs: sold is told to stop and cleans up, no news of it comes, a failure least of
    /// all, and nothing is left running.
    #[test]
    fn giving_up_a_join_lets_sold_clean_up() {
        let _scripts = lock(&SCRIPTS);
        let dir = std::env::temp_dir().join(format!("solui-giveup-{}", std::process::id()));
        let (sold, log, pid) = joining_sold(&dir);
        let mut net = Net::new(&sold);
        net.ask(NetAsk::Join("Slow".into(), None));
        started(&log, "start wifi join Slow");
        started(&pid, "\n");
        let pid = std::fs::read_to_string(&pid).unwrap().trim().to_owned();
        assert!(Path::new(&format!("/proc/{pid}")).exists());
        net.ask(NetAsk::GiveUpJoin);
        assert_eq!(heard_to_the_end(&mut net), []);
        assert!(!net.busy());
        assert!(!Path::new(&format!("/proc/{pid}")).exists(), "the sold of the join given up was left running or a zombie");
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "start wifi join Slow\ncleaned\n", "it had its chance");
        // Nothing runs: giving up again, or joining anew, is as with none before.
        net.ask(NetAsk::GiveUpJoin);
        net.ask(NetAsk::Join("Fast".into(), None));
        assert_eq!(heard_to_the_end(&mut net), [Heard::Joined { net: "Fast".into(), ip: "10.0.0.9".into() }]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A join given up before the one it waits for has gone is not started.
    #[test]
    fn a_join_that_waits_is_dropped_when_given_up() {
        let _scripts = lock(&SCRIPTS);
        let dir = std::env::temp_dir().join(format!("solui-giveup-waits-{}", std::process::id()));
        let (sold, log, pid) = joining_sold(&dir);
        let mut net = Net::new(&sold);
        net.ask(NetAsk::Join("Slow".into(), None));
        started(&log, "start wifi join Slow");
        started(&pid, "\n");
        net.ask(NetAsk::Join("Fast".into(), None));
        net.ask(NetAsk::GiveUpJoin);
        assert_eq!(heard_to_the_end(&mut net), []);
        assert!(!net.busy());
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "start wifi join Slow\ncleaned\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A sold that ignores the stop is killed when its grace is over, and not before.
    #[test]
    fn a_join_that_ignores_the_stop_is_killed_after_the_grace() {
        let _scripts = lock(&SCRIPTS);
        let dir = std::env::temp_dir().join(format!("solui-deaf-{}", std::process::id()));
        let (sold, log, pid) = joining_sold(&dir);
        let mut net = Net::new(&sold);
        net.grace = std::time::Duration::from_millis(600);
        net.ask(NetAsk::Join("Deaf".into(), None));
        started(&log, "start wifi join Deaf");
        started(&pid, "\n");
        let pid = std::fs::read_to_string(&pid).unwrap().trim().to_owned();
        let begun = std::time::Instant::now();
        net.ask(NetAsk::GiveUpJoin);
        std::thread::sleep(std::time::Duration::from_millis(250));
        assert!(Path::new(&format!("/proc/{pid}")).exists(), "still there inside its grace");
        assert!(net.busy());
        assert_eq!(heard_to_the_end(&mut net), []);
        assert!(begun.elapsed() >= std::time::Duration::from_millis(600), "killed before its grace was over");
        assert!(!Path::new(&format!("/proc/{pid}")).exists(), "left running or a zombie");
        assert!(!net.busy());
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "start wifi join Deaf\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_qr_is_whole_modules() {
        let (path, side) = qr("http://192.168.1.42/?kod=0715", "test-0715").unwrap();
        // 29 modules (version 3) of 6 px.
        assert_eq!(side, 174);
        let ppm = std::fs::read(&path).unwrap();
        assert!(ppm.starts_with(b"P6\n174 174\n255\n"));
        assert_eq!(ppm.len(), "P6\n174 174\n255\n".len() + 174 * 174 * 3);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn web_news_come_while_it_runs() {
        let _scripts = lock(&SCRIPTS);
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("solui-net-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sold = dir.join("sold");
        // As sold web: news, then serving until its input closes, then one more line.
        let script = "#!/bin/sh\necho ready 10.0.0.2 1234\necho client Firefox · Linux\ncat > /dev/null\necho linked\n";
        std::fs::write(&sold, script).unwrap();
        std::fs::set_permissions(&sold, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut net = Net::new(&sold);
        assert!(net.serve());
        let mut news = Vec::new();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while news.len() < 2 && std::time::Instant::now() < until {
            news.extend(net.heard());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(news, [
            Heard::Web(Web::Ready(Some("10.0.0.2".into()), "1234".into())),
            Heard::Web(Web::Client("Firefox · Linux".into())),
        ]);
        assert!(net.busy());
        // Stopped: what it says on its way out is not news.
        net.stop();
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(net.heard().is_empty());
        assert!(!net.busy());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
